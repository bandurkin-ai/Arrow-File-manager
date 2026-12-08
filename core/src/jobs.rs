//! Файловые операции в фоновых потоках: копирование, перемещение,
//! удаление в корзину и навсегда. Прогресс и отмена через общий стейт.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use std::collections::HashSet;

use crate::util::unique_name_with;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    Copy,
    Move,
    Trash,
    Delete,
    Robocopy,
}

impl JobKind {
    pub fn verb(self) -> &'static str {
        match self {
            JobKind::Copy => "Копирование",
            JobKind::Move => "Перемещение",
            JobKind::Trash => "В корзину",
            JobKind::Delete => "Удаление",
            JobKind::Robocopy => "Robocopy",
        }
    }
}

/// Что делать, если файл с таким именем уже есть.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Conflict {
    Overwrite,
    Skip,
    #[default]
    Rename,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum JobState {
    #[default]
    Scanning,
    Running,
    Done,
    Cancelled,
    Failed(String),
}

impl JobState {
    pub fn is_finished(&self) -> bool {
        !matches!(self, JobState::Scanning | JobState::Running)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub state: JobState,
    /// Когда закончился подсчёт и началась сама работа — от этого момента считается скорость.
    pub running_since: Option<Instant>,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub total_items: u64,
    pub done_items: u64,
    pub current: String,
    pub errors: Vec<String>,
    /// Robocopy: процент копирования текущего файла.
    pub file_percent: Option<f32>,
    /// Итог одной строкой (Robocopy: расшифровка кода возврата).
    pub note: String,
}

impl Progress {
    /// Средняя скорость, байт/с (пока задача идёт и успела что-то скопировать).
    pub fn speed(&self) -> Option<f64> {
        let secs = self.running_since?.elapsed().as_secs_f64();
        (self.state == JobState::Running && secs > 0.2 && self.done_bytes > 0).then(|| self.done_bytes as f64 / secs)
    }

    /// Сколько осталось при текущей скорости.
    pub fn eta(&self) -> Option<Duration> {
        let left = self.total_bytes.checked_sub(self.done_bytes)?;
        Some(Duration::from_secs_f64(left as f64 / self.speed()?))
    }

    pub fn fraction(&self) -> f32 {
        if self.total_bytes > 0 {
            (self.done_bytes as f64 / self.total_bytes as f64) as f32
        } else if self.total_items > 0 {
            (self.done_items as f64 / self.total_items as f64) as f32
        } else if self.state.is_finished() {
            1.0
        } else {
            0.0
        }
    }
}

pub struct Job {
    pub id: u64,
    pub kind: JobKind,
    pub title: String,
    pub dest: Option<PathBuf>,
    pub started: Instant,
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
    log: Arc<Mutex<Vec<String>>>,
}

impl Job {
    /// Число строк журнала (он есть только у Robocopy).
    pub fn log_len(&self) -> usize {
        self.log.lock().unwrap().len()
    }
    /// Строки журнала из диапазона; выход за конец обрезается.
    pub fn log_lines(&self, range: std::ops::Range<usize>) -> Vec<String> {
        let log = self.log.lock().unwrap();
        let end = range.end.min(log.len());
        log[range.start.min(end)..end].to_vec()
    }
    pub fn log_text(&self) -> String {
        self.log.lock().unwrap().join("\r\n")
    }
    pub fn progress(&self) -> Progress {
        self.progress.lock().unwrap().clone()
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn is_finished(&self) -> bool {
        self.progress.lock().unwrap().state.is_finished()
    }
}

type Notify = Arc<dyn Fn() + Send + Sync>;

pub struct JobManager {
    jobs: Vec<Job>,
    next_id: u64,
    notify: Notify,
    /// Растёт при каждом завершении задачи — GUI по нему обновляет панели.
    finished_gen: Arc<AtomicU64>,
}

impl JobManager {
    pub fn new(notify: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            jobs: Vec::new(),
            next_id: 1,
            notify: Arc::new(notify),
            finished_gen: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn jobs(&self) -> &[Job] {
        &self.jobs
    }

    pub fn finished_generation(&self) -> u64 {
        self.finished_gen.load(Ordering::Relaxed)
    }

    pub fn has_active(&self) -> bool {
        self.jobs.iter().any(|j| !j.is_finished())
    }

    pub fn cancel(&self, id: u64) {
        if let Some(j) = self.jobs.iter().find(|j| j.id == id) {
            j.cancel();
        }
    }

    /// Убирает завершённые без ошибок задачи старше `secs` секунд.
    /// Robocopy остаётся, пока его не скроют: в нём журнал.
    pub fn prune(&mut self, secs: f32) {
        self.jobs.retain(|j| {
            let p = j.progress();
            j.kind == JobKind::Robocopy
                || !(p.state == JobState::Done && p.errors.is_empty() && j.started.elapsed().as_secs_f32() > secs)
        });
    }

    pub fn dismiss(&mut self, id: u64) {
        self.jobs.retain(|j| j.id != id || !j.is_finished());
    }

    pub fn start(&mut self, kind: JobKind, sources: Vec<PathBuf>, dest: Option<PathBuf>, conflict: Conflict) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let title = describe(kind, &sources, dest.as_deref());
        let progress = Arc::new(Mutex::new(Progress::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let ctx = Ctx {
            progress: progress.clone(),
            cancel: cancel.clone(),
            notify: self.notify.clone(),
            last_notify: Mutex::new(Instant::now()),
        };
        let gen = self.finished_gen.clone();
        let notify = self.notify.clone();
        let dest2 = dest.clone();
        thread::Builder::new()
            .name(format!("job-{id}"))
            .spawn(move || {
                let res = match kind {
                    JobKind::Copy => run_copy(&ctx, &sources, dest2.as_deref().unwrap(), conflict, false),
                    JobKind::Move => run_copy(&ctx, &sources, dest2.as_deref().unwrap(), conflict, true),
                    JobKind::Trash => run_trash(&ctx, &sources),
                    JobKind::Delete => run_delete(&ctx, &sources),
                    JobKind::Robocopy => Err(io::Error::other("Robocopy запускается через start_robocopy")),
                };
                {
                    let mut p = ctx.progress.lock().unwrap();
                    p.current.clear();
                    p.state = match res {
                        Ok(()) if ctx.cancelled() => JobState::Cancelled,
                        Ok(()) => JobState::Done,
                        Err(e) => JobState::Failed(e.to_string()),
                    };
                }
                gen.fetch_add(1, Ordering::Relaxed);
                notify();
            })
            .expect("spawn job thread");
        self.jobs.push(Job {
            id,
            kind,
            title,
            dest,
            started: Instant::now(),
            progress,
            cancel,
            log: Arc::default(),
        });
        id
    }

    /// Запускает вызовы Robocopy по очереди; вывод попадает в журнал задачи.
    pub fn start_robocopy(&mut self, title: String, calls: Vec<Vec<String>>, dest: Option<PathBuf>) -> u64 {
        use crate::robocopy::{self, Event};
        /// Журнал длиннее не храним: старое начало отбрасывается.
        const MAX_LOG: usize = 50_000;
        let id = self.next_id;
        self.next_id += 1;
        let progress = Arc::new(Mutex::new(Progress {
            state: JobState::Running,
            running_since: Some(Instant::now()),
            total_items: calls.len() as u64,
            ..Default::default()
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let log: Arc<Mutex<Vec<String>>> = Arc::default();
        let ctx = Ctx {
            progress: progress.clone(),
            cancel: cancel.clone(),
            notify: self.notify.clone(),
            last_notify: Mutex::new(Instant::now()),
        };
        let gen = self.finished_gen.clone();
        let notify = self.notify.clone();
        let log2 = log.clone();
        thread::Builder::new()
            .name(format!("robocopy-{id}"))
            .spawn(move || {
                let res = robocopy::run(&calls, &ctx.cancel, |e| match e {
                    Event::Started(_) => ctx.update(|p| p.file_percent = None),
                    Event::Percent(pc) => ctx.update(|p| {
                        // 100% приходит один раз на файл — по нему и считаем файлы.
                        if pc >= 100.0 && p.file_percent.is_some_and(|x| x < 100.0)
                            || pc >= 100.0 && p.file_percent.is_none()
                        {
                            p.done_items += 1;
                        }
                        p.file_percent = Some(pc);
                    }),
                    Event::Line(l) => {
                        let shown = l.split_whitespace().collect::<Vec<_>>().join(" ");
                        {
                            let mut log = log2.lock().unwrap();
                            if log.len() >= MAX_LOG {
                                log.drain(..MAX_LOG / 5);
                            }
                            log.push(l);
                        }
                        ctx.update(|p| {
                            p.current = shown;
                            p.file_percent = None;
                        });
                    }
                });
                {
                    let mut p = ctx.progress.lock().unwrap();
                    p.current.clear();
                    p.file_percent = None;
                    p.state = match res {
                        _ if ctx.cancelled() => JobState::Cancelled,
                        Ok(code) => {
                            let (text, failed) = robocopy::describe_exit(code);
                            if failed {
                                p.errors.push(format!("{text} (код {code}). Подробности в журнале."));
                            }
                            p.note = text;
                            JobState::Done
                        }
                        Err(e) => JobState::Failed(e.to_string()),
                    };
                }
                gen.fetch_add(1, Ordering::Relaxed);
                notify();
            })
            .expect("spawn robocopy thread");
        self.jobs.push(Job {
            id,
            kind: JobKind::Robocopy,
            title,
            dest,
            started: Instant::now(),
            progress,
            cancel,
            log,
        });
        id
    }
}

fn describe(kind: JobKind, sources: &[PathBuf], dest: Option<&Path>) -> String {
    let what = if sources.len() == 1 {
        format!(
            "«{}»",
            sources[0]
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| sources[0].display().to_string())
        )
    } else {
        format!("{} объектов", sources.len())
    };
    match dest {
        Some(d) => format!("{} {what} → {}", kind.verb(), d.display()),
        None => format!("{} {what}", kind.verb()),
    }
}

struct Ctx {
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
    notify: Notify,
    last_notify: Mutex<Instant>,
}

impl Ctx {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    fn update(&self, f: impl FnOnce(&mut Progress)) {
        f(&mut self.progress.lock().unwrap());
        // Не чаще ~30 раз в секунду будим GUI.
        let mut last = self.last_notify.lock().unwrap();
        if last.elapsed().as_millis() >= 33 {
            *last = Instant::now();
            (self.notify)();
        }
    }
    fn error(&self, msg: String) {
        self.progress.lock().unwrap().errors.push(msg);
    }
}

fn cancelled_err() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "отменено")
}

/// Один шаг плана копирования.
enum Step {
    Dir { src: PathBuf, dst: PathBuf },
    File { src: PathBuf, dst: PathBuf, size: u64 },
}

struct Plan {
    steps: Vec<Step>,
}

/// Ключ для сравнения путей: в Windows регистр букв не различается.
fn path_key(p: &Path) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(p.to_string_lossy().to_lowercase())
    } else {
        p.to_path_buf()
    }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn run_copy(ctx: &Ctx, sources: &[PathBuf], dest: &Path, conflict: Conflict, is_move: bool) -> io::Result<()> {
    if !dest.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("папка назначения не найдена: {}", dest.display()),
        ));
    }
    let mut plan = Plan { steps: Vec::new() };
    // Имена, уже занятые этой задачей: два источника не должны получить одно имя назначения.
    let mut reserved: HashSet<PathBuf> = HashSet::new();
    let dest_key = path_key(dest);
    for src in sources {
        if ctx.cancelled() {
            return Ok(());
        }
        let name = file_name(src);
        if name.is_empty() {
            continue;
        }
        let src_dir = src.parent().map(Path::to_path_buf);
        let same_dir = src_dir.as_deref().map(path_key).as_ref() == Some(&dest_key);
        if src.is_dir() && dest_key.starts_with(path_key(src)) {
            ctx.error(format!("Нельзя скопировать «{name}» внутрь самой себя"));
            continue;
        }
        if is_move && same_dir {
            continue; // перемещать в ту же папку нечего
        }
        let mut target = dest.join(&name);
        let exists = target.exists() || same_dir;
        if (exists && (conflict == Conflict::Rename || same_dir)) || reserved.contains(&path_key(&target)) {
            target = unique_name_with(dest, &name, |p| p.exists() || reserved.contains(&path_key(p)));
        }
        reserved.insert(path_key(&target));
        let target_exists = target.exists();

        // Быстрый путь перемещения: rename в пределах тома.
        if is_move && !target_exists {
            ctx.update(|p| p.current = name.clone());
            if fs::rename(src, &target).is_ok() {
                ctx.update(|p| {
                    p.done_items += 1;
                    p.total_items += 1;
                });
                continue;
            }
        }
        if !target_exists || src.is_dir() || conflict == Conflict::Overwrite {
            match scan(ctx, src, &target, conflict, &mut plan) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(()),
                // Один недоступный источник не срывает всю задачу.
                Err(e) => ctx.error(format!("{}: {e}", src.display())),
                Ok(()) => {}
            }
        }
        // Иначе файл существует и политика «пропустить».
    }

    let mut files: Vec<(&Path, &Path, u64)> = Vec::new();
    for step in &plan.steps {
        match step {
            // Папки создаём заранее и по порядку: родитель в плане всегда раньше вложенных.
            Step::Dir { dst, .. } => {
                if let Err(e) = fs::create_dir_all(dst) {
                    ctx.error(format!("{}: {e}", dst.display()));
                }
            }
            Step::File { src, dst, size } => files.push((src, dst, *size)),
        }
    }
    let bytes: u64 = files.iter().map(|f| f.2).sum();
    ctx.update(|p| {
        p.state = JobState::Running;
        p.running_since = Some(Instant::now());
        p.total_bytes = bytes;
        p.total_items += files.len() as u64;
    });
    let copied = copy_files(ctx, &files);
    if ctx.cancelled() {
        return Ok(());
    }

    if is_move {
        // Удаляем только успешно скопированное; пропущенное и сбойное остаётся.
        for i in copied {
            let src = files[i].0;
            if let Err(e) = remove_file_force(src) {
                ctx.error(format!("Не удалось удалить источник {}: {e}", src.display()));
            }
        }
        for step in plan.steps.iter().rev() {
            if let Step::Dir { src, .. } = step {
                let _ = fs::remove_dir(src); // только пустые
            }
        }
    }
    Ok(())
}

fn scan(ctx: &Ctx, src: &Path, dst: &Path, conflict: Conflict, plan: &mut Plan) -> io::Result<()> {
    if ctx.cancelled() {
        return Err(cancelled_err());
    }
    let md = fs::symlink_metadata(src)?;
    if md.is_dir() {
        plan.steps.push(Step::Dir {
            src: src.to_path_buf(),
            dst: dst.to_path_buf(),
        });
        let rd = match fs::read_dir(src) {
            Ok(rd) => rd,
            Err(e) => {
                ctx.error(format!("{}: {e}", src.display()));
                return Ok(());
            }
        };
        for item in rd.flatten() {
            let child = item.path();
            match scan(ctx, &child, &dst.join(item.file_name()), conflict, plan) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                Err(e) => ctx.error(format!("{}: {e}", child.display())),
                Ok(()) => {}
            }
        }
        ctx.update(|p| p.current = file_name(src));
    } else {
        if dst.exists() && conflict == Conflict::Skip {
            return Ok(());
        }
        plan.steps.push(Step::File {
            src: src.to_path_buf(),
            dst: dst.to_path_buf(),
            size: md.len(),
        });
    }
    Ok(())
}

/// Файлы от этого размера копируются по одному: параллельная запись больших файлов диску только мешает.
const BIG_FILE: u64 = 16 << 20;
/// Мелкие файлы копируются в несколько потоков — на SSD и по сети это в разы быстрее.
const MAX_WORKERS: usize = 4;

/// Копирует файлы пулом потоков. Возвращает номера успешно скопированных.
fn copy_files(ctx: &Ctx, files: &[(&Path, &Path, u64)]) -> Vec<usize> {
    let next = AtomicUsize::new(0);
    let big = Mutex::new(());
    let copied = Mutex::new(Vec::with_capacity(files.len()));
    let worker = || loop {
        if ctx.cancelled() {
            break;
        }
        let i = next.fetch_add(1, Ordering::Relaxed);
        let Some(&(src, dst, size)) = files.get(i) else { break };
        let _one_at_a_time = (size >= BIG_FILE).then(|| big.lock().unwrap());
        ctx.update(|p| p.current = file_name(src));
        match copy_file(ctx, src, dst, size) {
            Ok(()) => {
                copied.lock().unwrap().push(i);
                ctx.update(|p| p.done_items += 1);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => break,
            Err(e) => ctx.error(format!("{}: {e}", src.display())),
        }
    };
    let workers = MAX_WORKERS.min(files.len());
    if workers <= 1 {
        worker();
    } else {
        thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(worker);
            }
        });
    }
    copied.into_inner().unwrap()
}

/// Копирует один файл, продвигая `done_bytes`. `size` — размер из плана: при ошибке
/// прогресс всё равно дотягивается до него, чтобы полоса дошла до конца.
///
/// Существующий файл заменяется только целиком: копия пишется во временный файл рядом
/// и переименовывается поверх старого. Отмена или сбой посреди копии старый файл не трогают.
fn copy_file(ctx: &Ctx, src: &Path, dst: &Path, size: u64) -> io::Result<()> {
    if ctx.cancelled() {
        return Err(cancelled_err());
    }
    let replace = dst.exists();
    let target = if replace { temp_sibling(dst) } else { dst.to_path_buf() };
    let mut done = 0u64;
    let mut res = copy_file_os(ctx, src, &target, size, &mut done);
    if res.is_ok() && replace {
        // Снимаем «только чтение», иначе замена упадёт.
        let _ = clear_readonly(dst);
        res = fs::rename(&target, dst);
    }
    match &res {
        Ok(()) => {}
        // Файл с таким именем появился, пока шла задача: он чужой, не удаляем.
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(_) => {
            let _ = remove_file_force(&target);
        }
    }
    if !matches!(&res, Err(e) if e.kind() == io::ErrorKind::Interrupted) {
        ctx.update(|p| p.done_bytes = (p.done_bytes + size).saturating_sub(done));
    }
    res
}

/// Имя временного файла рядом с `dst` (на том же томе — чтобы переименование было мгновенным).
fn temp_sibling(dst: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    dst.with_file_name(format!(".{}.strela-{}-{n}.tmp", file_name(dst), std::process::id()))
}

fn add_bytes(ctx: &Ctx, done: &mut u64, n: u64) {
    *done += n;
    ctx.update(|p| p.done_bytes += n);
}

/// Windows: системный `CopyFileExW` — тот же путь, что у Проводника: крупные блоки,
/// сохранение дат, атрибутов и потоков NTFS. Очень большие файлы идут мимо кеша.
#[cfg(windows)]
fn copy_file_os(ctx: &Ctx, src: &Path, dst: &Path, size: u64, done: &mut u64) -> io::Result<()> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{ERROR_REQUEST_ABORTED, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::CopyFileExW;

    const COPY_FILE_FAIL_IF_EXISTS: u32 = 0x1;
    const COPY_FILE_NO_BUFFERING: u32 = 0x1000;
    const NO_BUFFERING_FROM: u64 = 256 << 20;
    const PROGRESS_CONTINUE: u32 = 0;
    const PROGRESS_CANCEL: u32 = 1;

    struct State<'a> {
        ctx: &'a Ctx,
        done: &'a mut u64,
    }

    unsafe extern "system" fn on_progress(
        _total: i64,
        transferred: i64,
        _stream_size: i64,
        _stream_transferred: i64,
        _stream: u32,
        _reason: u32,
        _src: HANDLE,
        _dst: HANDLE,
        data: *const c_void,
    ) -> u32 {
        // SAFETY: `data` — указатель на `State`, живущий всё время вызова CopyFileExW.
        let st = unsafe { &mut *(data as *mut State) };
        let transferred = transferred.max(0) as u64;
        if transferred > *st.done {
            let n = transferred - *st.done;
            add_bytes(st.ctx, st.done, n);
        }
        if st.ctx.cancelled() {
            PROGRESS_CANCEL
        } else {
            PROGRESS_CONTINUE
        }
    }

    // Цель — всегда новое имя: существующие файлы заменяются через временный файл.
    let mut flags = COPY_FILE_FAIL_IF_EXISTS;
    if size >= NO_BUFFERING_FROM {
        flags |= COPY_FILE_NO_BUFFERING;
    }
    let (from, to) = (wide_path(src), wide_path(dst));
    let mut state = State { ctx, done };
    // SAFETY: строки завершены нулём, `state` переживает вызов, колбэк вызывается в этом же потоке.
    let ok = unsafe {
        CopyFileExW(
            from.as_ptr(),
            to.as_ptr(),
            Some(on_progress),
            &mut state as *mut State as *const c_void,
            std::ptr::null_mut(),
            flags,
        )
    };
    if ok != 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(ERROR_REQUEST_ABORTED as i32) {
        return Err(cancelled_err());
    }
    Err(err)
}

/// Путь для Win32 API; длинные абсолютные пути получают префикс `\\?\`, снимающий предел в 260 символов.
#[cfg(windows)]
fn wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let s = p.as_os_str();
    let long = s.len() >= 240
        && p.is_absolute()
        && !s.to_string_lossy().starts_with("\\\\")
        && !s.to_string_lossy().contains('/')
        && !p.components().any(|c| matches!(c, std::path::Component::ParentDir));
    let prefix: &[u16] = if long { &[92, 92, 63, 92] } else { &[] };
    prefix.iter().copied().chain(s.encode_wide()).chain(Some(0)).collect()
}

#[cfg(not(windows))]
fn copy_file_os(ctx: &Ctx, src: &Path, dst: &Path, _size: u64, done: &mut u64) -> io::Result<()> {
    use std::fs::File;
    use std::io::{Read, Write};
    let mut input = File::open(src)?;
    let md = input.metadata()?;
    let mut output = File::create_new(dst)?;
    let mut buf = vec![0u8; md.len().clamp(64 << 10, 4 << 20) as usize];
    loop {
        if ctx.cancelled() {
            return Err(cancelled_err());
        }
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        output.write_all(&buf[..n])?;
        add_bytes(ctx, done, n as u64);
    }
    if let Ok(t) = md.modified() {
        let _ = output.set_modified(t);
    }
    drop(output);
    let _ = fs::set_permissions(dst, md.permissions());
    Ok(())
}

fn clear_readonly(p: &Path) -> io::Result<()> {
    let mut perm = fs::metadata(p)?.permissions();
    if perm.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        fs::set_permissions(p, perm)?;
    }
    Ok(())
}

fn remove_file_force(p: &Path) -> io::Result<()> {
    match fs::remove_file(p) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            clear_readonly(p)?;
            fs::remove_file(p)
        }
        r => r,
    }
}

fn run_trash(ctx: &Ctx, sources: &[PathBuf]) -> io::Result<()> {
    ctx.update(|p| {
        p.state = JobState::Running;
        p.total_items = sources.len() as u64;
    });
    for src in sources {
        if ctx.cancelled() {
            return Ok(());
        }
        ctx.update(|p| p.current = file_name(src));
        if let Err(e) = trash::delete(src) {
            ctx.error(format!("{}: {e}", src.display()));
        }
        ctx.update(|p| p.done_items += 1);
    }
    Ok(())
}

fn run_delete(ctx: &Ctx, sources: &[PathBuf]) -> io::Result<()> {
    // Сначала считаем, чтобы был честный прогресс.
    fn count(p: &Path) -> u64 {
        match fs::symlink_metadata(p) {
            Ok(m) if m.is_dir() => {
                1 + fs::read_dir(p)
                    .map(|rd| rd.flatten().map(|i| count(&i.path())).sum())
                    .unwrap_or(0)
            }
            Ok(_) => 1,
            Err(_) => 0,
        }
    }
    let total: u64 = sources.iter().map(|s| count(s)).sum();
    ctx.update(|p| {
        p.state = JobState::Running;
        p.total_items = total;
    });
    fn del(ctx: &Ctx, p: &Path) -> io::Result<()> {
        if ctx.cancelled() {
            return Err(cancelled_err());
        }
        let md = fs::symlink_metadata(p)?;
        if md.is_dir() {
            for item in fs::read_dir(p)?.flatten() {
                if let Err(e) = del(ctx, &item.path()) {
                    if e.kind() == io::ErrorKind::Interrupted {
                        return Err(e);
                    }
                    ctx.error(format!("{}: {e}", item.path().display()));
                }
            }
            fs::remove_dir(p)?;
        } else {
            ctx.update(|pr| pr.current = file_name(p));
            remove_file_force(p)?;
        }
        ctx.update(|pr| pr.done_items += 1);
        Ok(())
    }
    for src in sources {
        match del(ctx, src) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(()),
            Err(e) => ctx.error(format!("{}: {e}", src.display())),
            Ok(()) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    fn wait(m: &JobManager) {
        for _ in 0..3000 {
            if !m.has_active() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("job timeout");
    }

    fn tree(root: &Path) {
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::write(root.join("a/x.txt"), b"hello").unwrap();
        fs::write(root.join("a/b/y.bin"), vec![7u8; 3_000_000]).unwrap();
    }

    #[test]
    fn copy_move_delete() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        let dst = t.path().join("dst");
        fs::create_dir_all(&dst).unwrap();
        tree(&src);
        let mut m = JobManager::new(|| {});

        m.start(JobKind::Copy, vec![src.join("a")], Some(dst.clone()), Conflict::Rename);
        wait(&m);
        let p = m.jobs()[0].progress();
        assert_eq!(p.state, JobState::Done, "{:?}", p.errors);
        assert_eq!(fs::read(dst.join("a/b/y.bin")).unwrap().len(), 3_000_000);
        assert_eq!(p.done_bytes, 3_000_005);

        // Повторное копирование с переименованием → «a (2)».
        m.start(JobKind::Copy, vec![src.join("a")], Some(dst.clone()), Conflict::Rename);
        wait(&m);
        assert!(dst.join("a (2)/x.txt").exists());

        // Копия в ту же папку → «x (2).txt».
        m.start(
            JobKind::Copy,
            vec![src.join("a/x.txt")],
            Some(src.join("a")),
            Conflict::Overwrite,
        );
        wait(&m);
        assert!(src.join("a/x (2).txt").exists());

        // Внутрь самой себя — ошибка, а не бесконечная рекурсия.
        m.start(
            JobKind::Copy,
            vec![src.join("a")],
            Some(src.join("a/b")),
            Conflict::Rename,
        );
        wait(&m);
        assert!(!m.jobs().last().unwrap().progress().errors.is_empty());

        // Перемещение.
        let moved = t.path().join("moved");
        fs::create_dir_all(&moved).unwrap();
        m.start(
            JobKind::Move,
            vec![dst.join("a")],
            Some(moved.clone()),
            Conflict::Rename,
        );
        wait(&m);
        assert!(moved.join("a/b/y.bin").exists());
        assert!(!dst.join("a").exists());

        // Удаление навсегда.
        m.start(JobKind::Delete, vec![moved.join("a")], None, Conflict::Rename);
        wait(&m);
        assert!(!moved.join("a").exists());
        assert!(m.finished_generation() >= 6);
    }

    #[test]
    fn skip_existing() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a");
        let b = t.path().join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("f.txt"), b"new").unwrap();
        fs::write(b.join("f.txt"), b"old").unwrap();
        let mut m = JobManager::new(|| {});
        m.start(JobKind::Copy, vec![a.join("f.txt")], Some(b.clone()), Conflict::Skip);
        wait(&m);
        assert_eq!(fs::read(b.join("f.txt")).unwrap(), b"old");
        m.start(
            JobKind::Copy,
            vec![a.join("f.txt")],
            Some(b.clone()),
            Conflict::Overwrite,
        );
        wait(&m);
        assert_eq!(fs::read(b.join("f.txt")).unwrap(), b"new");
    }
    #[test]
    fn copies_many_small_and_one_big_file_identically() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        let dst = t.path().join("dst");
        fs::create_dir_all(src.join("data/deep/er")).unwrap();
        fs::create_dir_all(&dst).unwrap();
        let mut total = 0u64;
        for i in 0..300u32 {
            let body: Vec<u8> = (0..(i * 37 % 5000)).map(|k| (k ^ i) as u8).collect();
            total += body.len() as u64;
            let dir = if i % 3 == 0 { "data/deep/er" } else { "data" };
            fs::write(src.join(dir).join(format!("f{i}.bin")), body).unwrap();
        }
        let big: Vec<u8> = (0..40_000_000u32)
            .map(|k| (k.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        total += big.len() as u64;
        fs::write(src.join("data/big.bin"), &big).unwrap();

        let mut m = JobManager::new(|| {});
        m.start(
            JobKind::Copy,
            vec![src.join("data")],
            Some(dst.clone()),
            Conflict::Rename,
        );
        wait(&m);
        let p = m.jobs()[0].progress();
        assert_eq!(p.state, JobState::Done, "{:?}", p.errors);
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!((p.done_bytes, p.total_bytes), (total, total));
        assert_eq!((p.done_items, p.total_items), (301, 301));
        assert!(fs::read(dst.join("data/big.bin")).unwrap() == big);
        for i in 0..300u32 {
            let dir = if i % 3 == 0 { "data/deep/er" } else { "data" };
            let rel = Path::new(dir).join(format!("f{i}.bin"));
            assert!(
                fs::read(src.join(&rel)).unwrap() == fs::read(dst.join(&rel)).unwrap(),
                "{rel:?}"
            );
        }
    }

    /// Замер: `STRELA_BENCH=<папка-источник> cargo test --release -p strela-core bench -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_copy() {
        let src = PathBuf::from(std::env::var("STRELA_BENCH").unwrap());
        let t = tempfile::tempdir_in(src.parent().unwrap()).unwrap();
        let mut m = JobManager::new(|| {});
        let start = Instant::now();
        m.start(JobKind::Copy, vec![src], Some(t.path().to_path_buf()), Conflict::Rename);
        while m.has_active() {
            thread::sleep(Duration::from_millis(5));
        }
        let p = m.jobs()[0].progress();
        let secs = start.elapsed().as_secs_f64();
        println!("BENCH {} files, {} MB in {secs:.2} s", p.done_items, p.done_bytes >> 20);
    }

    #[test]
    fn copy_keeps_modification_time() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("old.txt"), b"x").unwrap();
        let stamp = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        File::options()
            .write(true)
            .open(a.join("old.txt"))
            .unwrap()
            .set_modified(stamp)
            .unwrap();
        let mut m = JobManager::new(|| {});
        m.start(
            JobKind::Copy,
            vec![a.join("old.txt")],
            Some(b.clone()),
            Conflict::Rename,
        );
        wait(&m);
        assert_eq!(fs::metadata(b.join("old.txt")).unwrap().modified().unwrap(), stamp);
    }

    #[test]
    fn missing_source_is_reported_but_others_are_copied() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("ok.txt"), b"ok").unwrap();
        let mut m = JobManager::new(|| {});
        m.start(
            JobKind::Copy,
            vec![a.join("gone.txt"), a.join("ok.txt")],
            Some(b.clone()),
            Conflict::Rename,
        );
        wait(&m);
        let p = m.jobs()[0].progress();
        assert_eq!(p.state, JobState::Done);
        assert_eq!(p.errors.len(), 1, "{:?}", p.errors);
        assert_eq!(fs::read(b.join("ok.txt")).unwrap(), b"ok");
    }

    #[test]
    fn cancelled_copy_leaves_no_partial_file() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("s.bin");
        let dst = t.path().join("d.bin");
        fs::write(&src, vec![1u8; 100_000]).unwrap();
        let ctx = Ctx {
            progress: Arc::new(Mutex::new(Progress::default())),
            cancel: Arc::new(AtomicBool::new(true)),
            notify: Arc::new(|| {}),
            last_notify: Mutex::new(Instant::now()),
        };
        let err = copy_file(&ctx, &src, &dst, 100_000).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(!dst.exists());
    }
    #[test]
    fn two_sources_never_share_one_destination_name() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(b.join("a.txt"), b"old").unwrap();
        fs::write(a.join("a.txt"), b"AAA").unwrap();
        fs::write(a.join("a (2).txt"), b"BBB").unwrap();
        let mut m = JobManager::new(|| {});
        let sources = vec![a.join("a.txt"), a.join("a (2).txt")];
        m.start(JobKind::Copy, sources, Some(b.clone()), Conflict::Rename);
        wait(&m);
        let mut bodies: Vec<Vec<u8>> = fs::read_dir(&b)
            .unwrap()
            .map(|e| fs::read(e.unwrap().path()).unwrap())
            .collect();
        bodies.sort();
        assert_eq!(bodies, [b"AAA".to_vec(), b"BBB".to_vec(), b"old".to_vec()]);
    }

    #[test]
    fn cancelled_overwrite_keeps_the_old_file() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("s.bin");
        let dst = t.path().join("d.bin");
        fs::write(&src, vec![1u8; 12_000_000]).unwrap();
        fs::write(&dst, b"precious").unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let ctx = Ctx {
            progress: Arc::new(Mutex::new(Progress::default())),
            cancel,
            // Первое же сообщение о прогрессе отменяет задачу — посреди файла.
            notify: Arc::new(move || flag.store(true, Ordering::Relaxed)),
            last_notify: Mutex::new(Instant::now() - Duration::from_secs(1)),
        };
        let err = copy_file(&ctx, &src, &dst, 12_000_000).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert_eq!(fs::read(&dst).unwrap(), b"precious");
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 2, "временный файл убран");
    }
}
