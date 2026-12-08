//! Файловые операции в фоновых потоках: копирование, перемещение,
//! удаление в корзину и навсегда. Прогресс и отмена через общий стейт.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use crate::util::unique_name;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    Copy,
    Move,
    Trash,
    Delete,
}

impl JobKind {
    pub fn verb(self) -> &'static str {
        match self {
            JobKind::Copy => "Копирование",
            JobKind::Move => "Перемещение",
            JobKind::Trash => "В корзину",
            JobKind::Delete => "Удаление",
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobState {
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

#[derive(Clone, Debug)]
pub struct Progress {
    pub state: JobState,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub total_items: u64,
    pub done_items: u64,
    pub current: String,
    pub errors: Vec<String>,
}

impl Progress {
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
}

impl Job {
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
    pub fn prune(&mut self, secs: f32) {
        self.jobs.retain(|j| {
            let p = j.progress();
            !(p.state == JobState::Done
                && p.errors.is_empty()
                && j.started.elapsed().as_secs_f32() > secs)
        });
    }

    pub fn dismiss(&mut self, id: u64) {
        self.jobs.retain(|j| j.id != id || !j.is_finished());
    }

    pub fn start(
        &mut self,
        kind: JobKind,
        sources: Vec<PathBuf>,
        dest: Option<PathBuf>,
        conflict: Conflict,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let title = describe(kind, &sources, dest.as_deref());
        let progress = Arc::new(Mutex::new(Progress {
            state: JobState::Scanning,
            total_bytes: 0,
            done_bytes: 0,
            total_items: 0,
            done_items: 0,
            current: String::new(),
            errors: Vec::new(),
        }));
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

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn run_copy(
    ctx: &Ctx,
    sources: &[PathBuf],
    dest: &Path,
    conflict: Conflict,
    is_move: bool,
) -> io::Result<()> {
    if !dest.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("папка назначения не найдена: {}", dest.display()),
        ));
    }
    let mut plan = Plan { steps: Vec::new() };
    for src in sources {
        if ctx.cancelled() {
            return Ok(());
        }
        let name = file_name(src);
        if name.is_empty() {
            continue;
        }
        let src_dir = src.parent().map(Path::to_path_buf);
        let same_dir = src_dir.as_deref() == Some(dest);
        if src.is_dir() && dest.starts_with(src) {
            ctx.error(format!("Нельзя скопировать «{name}» внутрь самой себя"));
            continue;
        }
        if is_move && same_dir {
            continue; // перемещать в ту же папку нечего
        }
        let mut target = dest.join(&name);
        let exists = target.exists() || same_dir;
        if exists && (conflict == Conflict::Rename || same_dir) {
            target = unique_name(dest, &name);
        }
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
            scan(ctx, src, &target, conflict, &mut plan)?;
        }
        // Иначе файл существует и политика «пропустить».
    }

    let (bytes, files) = plan.steps.iter().fold((0u64, 0u64), |(b, f), s| match s {
        Step::File { size, .. } => (b + size, f + 1),
        Step::Dir { .. } => (b, f),
    });
    ctx.update(|p| {
        p.state = JobState::Running;
        p.total_bytes = bytes;
        p.total_items += files;
    });

    let mut buf = vec![0u8; 1 << 20];
    let mut copied: Vec<&Path> = Vec::new();
    for step in &plan.steps {
        if ctx.cancelled() {
            return Ok(());
        }
        match step {
            Step::Dir { dst, .. } => {
                if let Err(e) = fs::create_dir_all(dst) {
                    ctx.error(format!("{}: {e}", dst.display()));
                }
            }
            Step::File { src, dst, size } => {
                ctx.update(|p| p.current = file_name(src));
                match copy_file(ctx, src, dst, &mut buf) {
                    Ok(()) => {
                        copied.push(src);
                        ctx.update(|p| p.done_items += 1);
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                        let _ = fs::remove_file(dst);
                        return Ok(());
                    }
                    Err(e) => {
                        ctx.error(format!("{}: {e}", src.display()));
                        ctx.update(|p| p.done_bytes = p.done_bytes.saturating_add(*size));
                    }
                }
            }
        }
    }

    if is_move {
        // Удаляем только успешно скопированное; пропущенное и сбойное остаётся.
        for src in copied {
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
            scan(ctx, &child, &dst.join(item.file_name()), conflict, plan)?;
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

fn copy_file(ctx: &Ctx, src: &Path, dst: &Path, buf: &mut [u8]) -> io::Result<()> {
    let mut input = File::open(src)?;
    let md = input.metadata()?;
    if dst.exists() {
        // Снимаем «только чтение», иначе перезапись упадёт.
        let _ = clear_readonly(dst);
    }
    let mut output = File::create(dst)?;
    loop {
        if ctx.cancelled() {
            return Err(cancelled_err());
        }
        let n = input.read(buf)?;
        if n == 0 {
            break;
        }
        output.write_all(&buf[..n])?;
        ctx.update(|p| p.done_bytes += n as u64);
    }
    if let Ok(t) = md.modified() {
        let _ = output.set_modified(t);
    }
    drop(output);
    if md.permissions().readonly() {
        let _ = fs::set_permissions(dst, md.permissions());
    }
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
    use std::time::Duration;

    fn wait(m: &JobManager) {
        for _ in 0..500 {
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
        m.start(JobKind::Copy, vec![src.join("a/x.txt")], Some(src.join("a")), Conflict::Overwrite);
        wait(&m);
        assert!(src.join("a/x (2).txt").exists());

        // Внутрь самой себя — ошибка, а не бесконечная рекурсия.
        m.start(JobKind::Copy, vec![src.join("a")], Some(src.join("a/b")), Conflict::Rename);
        wait(&m);
        assert!(!m.jobs().last().unwrap().progress().errors.is_empty());

        // Перемещение.
        let moved = t.path().join("moved");
        fs::create_dir_all(&moved).unwrap();
        m.start(JobKind::Move, vec![dst.join("a")], Some(moved.clone()), Conflict::Rename);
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
        m.start(JobKind::Copy, vec![a.join("f.txt")], Some(b.clone()), Conflict::Overwrite);
        wait(&m);
        assert_eq!(fs::read(b.join("f.txt")).unwrap(), b"new");
    }
}
