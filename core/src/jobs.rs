//! Файловые операции в фоновых потоках: копирование, перемещение, удаление
//! (в корзину, навсегда в фоне, с затиранием). Очередь с паузой и приоритетом,
//! ограничение скорости и потоков, проверка копии по xxHash, окно конфликтов,
//! продолжение после сбоя, журнал и отмена.
//!
//! Главное правило: файлы не теряются. Копия пишется во временный файл рядом и только
//! целиком (и после проверки) получает настоящее имя; существующий файл заменяется
//! одним переименованием; источник перемещения удаляется только после успешной копии.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::journal::{Pending, Store};
use crate::sys::{self, move_noreplace, DiskKind};
use crate::throttle::{Limiter, Scheduler};
use crate::undo::UndoOp;
use crate::util::{format_size, unique_name_with};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobKind {
    Copy,
    Move,
    Trash,
    Delete,
    /// Удаление с затиранием содержимого.
    Wipe,
    Robocopy,
    /// Передача по FTP/SFTP (скачивание, загрузка, удаление на сервере).
    Remote,
    /// Распаковка из архива.
    Extract,
    /// Упаковка в архив.
    Pack,
}

impl JobKind {
    pub fn verb(self) -> &'static str {
        match self {
            JobKind::Copy => "Копирование",
            JobKind::Move => "Перемещение",
            JobKind::Trash => "В корзину",
            JobKind::Delete => "Удаление",
            JobKind::Wipe => "Затирание",
            JobKind::Robocopy => "Robocopy",
            JobKind::Remote => "Передача",
            JobKind::Extract => "Распаковка",
            JobKind::Pack => "Упаковка",
        }
    }
}

/// Что делать, если файл с таким именем уже есть.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Conflict {
    Overwrite,
    Skip,
    #[default]
    Rename,
    /// Заменить, только если копируемый файл новее.
    OverwriteOlder,
    /// Спросить (окно с выбором «для всех»).
    Ask,
}

impl Conflict {
    pub fn title(self) -> &'static str {
        match self {
            Conflict::Overwrite => "Заменить",
            Conflict::Skip => "Пропустить",
            Conflict::Rename => "Сохранить оба",
            Conflict::OverwriteOlder => "Заменить старые",
            Conflict::Ask => "Спросить",
        }
    }
}

/// Приоритет ввода-вывода.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum IoPriority {
    #[default]
    Normal,
    /// Всегда фоновый (как Windows Update).
    Low,
    /// Фоновый, только пока ПК занят: человек работает в другой программе или процессор загружен.
    Auto,
}

/// Настройки операции.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CopyOptions {
    /// Ограничить потоки и частоту уведомлений, сохранив обычные настройки.
    pub economy: bool,
    pub conflict: Conflict,
    /// Сверить копию с оригиналом по xxHash3 до того, как она получит настоящее имя.
    pub verify: bool,
    /// Байт в секунду на задание; 0 — без ограничения.
    pub speed_limit: u64,
    /// Потоков копирования; 0 — по типу диска.
    pub threads: usize,
    /// Тип диска вручную; None — определить.
    pub disk: Option<DiskKind>,
    /// Файлы от этого размера копируются мимо кеша Windows; 0 — никогда.
    pub no_cache_from: u64,
    pub priority: IoPriority,
    /// Затирание: 1 проход (случайные данные) или 3 (нули, единицы, случайные).
    pub wipe_passes: u8,
    /// Сразу, вне очереди.
    pub immediate: bool,
}

impl Default for CopyOptions {
    fn default() -> Self {
        Self {
            economy: false,
            conflict: Conflict::Rename,
            verify: false,
            speed_limit: 0,
            threads: 0,
            disk: None,
            no_cache_from: 1 << 30,
            priority: IoPriority::Normal,
            wipe_passes: 1,
            immediate: false,
        }
    }
}

/// Что сделать: всё, что нужно, чтобы запустить (и перезапустить после сбоя) задание.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobSpec {
    pub kind: JobKind,
    pub sources: Vec<PathBuf>,
    pub dest: Option<PathBuf>,
    pub opts: CopyOptions,
    /// Готовые пары (источник, цель). Копирование/перемещение: цели уже выбраны
    /// (продолжение после сбоя, отмена перемещения). Фоновое удаление: (спрятанное, исходное имя).
    #[serde(default)]
    pub pairs: Option<Vec<(PathBuf, PathBuf)>>,
    /// Продолжение: файл назначения того же размера и времени считается уже скопированным.
    #[serde(default)]
    pub resume: bool,
    /// Удаление навсегда в фоне: объекты сразу прячутся и пропадают из списка.
    #[serde(default)]
    pub background: bool,
    /// Повторная попытка для отдельных файлов с ошибкой.
    #[serde(default)]
    pub retry_failed: bool,
}

impl JobSpec {
    pub fn new(kind: JobKind, sources: Vec<PathBuf>, dest: Option<PathBuf>, opts: CopyOptions) -> Self {
        Self {
            kind,
            sources,
            dest,
            opts,
            pairs: None,
            resume: false,
            background: false,
            retry_failed: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum JobState {
    /// Ждёт своей очереди.
    Queued,
    #[default]
    Scanning,
    Running,
    Done,
    Cancelled,
    Failed(String),
}

impl JobState {
    pub fn is_finished(&self) -> bool {
        !matches!(self, JobState::Queued | JobState::Scanning | JobState::Running)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub state: JobState,
    /// Когда закончился подсчёт и началась сама работа.
    pub running_since: Option<Instant>,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub total_items: u64,
    pub done_items: u64,
    pub current: String,
    pub errors: Vec<String>,
    /// Robocopy: процент копирования текущего файла.
    pub file_percent: Option<f32>,
    /// Итог одной строкой.
    pub note: String,
    pub paused: bool,
    /// Сглаженная скорость, байт/с.
    speed_bps: f64,
    sample: Option<(Instant, u64)>,
    /// Пропущено из-за конфликтов имён.
    pub skipped: u64,
}

impl Progress {
    /// Текущая скорость, байт/с (сглаженная за последние секунды).
    pub fn speed(&self) -> Option<f64> {
        (self.state == JobState::Running && !self.paused && self.speed_bps > 1.0).then_some(self.speed_bps)
    }

    /// Сколько осталось при текущей скорости.
    pub fn eta(&self) -> Option<Duration> {
        let left = self.total_bytes.checked_sub(self.done_bytes)?;
        Some(Duration::from_secs_f64(left as f64 / self.speed()?))
    }

    pub fn fraction(&self) -> f32 {
        if self.total_bytes > 0 {
            (self.done_bytes as f64 / self.total_bytes as f64).min(1.0) as f32
        } else if self.total_items > 0 {
            (self.done_items as f64 / self.total_items as f64).min(1.0) as f32
        } else if self.state.is_finished() {
            1.0
        } else {
            0.0
        }
    }

    fn sample_speed(&mut self) {
        let now = Instant::now();
        match self.sample {
            None => self.sample = Some((now, self.done_bytes)),
            Some((t, b)) => {
                let dt = now.duration_since(t).as_secs_f64();
                if dt >= 0.5 {
                    let v = self.done_bytes.saturating_sub(b) as f64 / dt;
                    // Первый замер — как есть, дальше сглаживаем.
                    self.speed_bps = if self.speed_bps <= 0.0 {
                        v
                    } else {
                        self.speed_bps * 0.7 + v * 0.3
                    };
                    self.sample = Some((now, self.done_bytes));
                }
            }
        }
    }
}

/// Вопрос «файл уже есть — что делать?».
#[derive(Clone, Debug)]
pub struct Question {
    /// Номер вопроса: ответ на устаревший вопрос отбрасывается.
    pub id: u64,
    pub src: PathBuf,
    pub dst: PathBuf,
    pub is_dir: bool,
    pub src_size: u64,
    pub dst_size: u64,
    pub src_time: Option<SystemTime>,
    pub dst_time: Option<SystemTime>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    /// На какой вопрос (`Question::id`).
    pub question: u64,
    /// Overwrite, Skip, Rename или OverwriteOlder.
    pub action: Conflict,
    /// Применить ко всем следующим конфликтам этого задания.
    pub all: bool,
}

#[derive(Default)]
struct Asker {
    question: Mutex<Option<Question>>,
    answer: Mutex<Option<Answer>>,
    cv: Condvar,
}

/// Итог завершённого задания — для уведомления.
#[derive(Clone, Debug)]
pub struct Finished {
    /// Для обычной локальной копии известна единственная папка назначения.
    /// Сложные операции могут затронуть произвольные каталоги.
    pub copy_destination: Option<PathBuf>,
    pub id: u64,
    pub kind: JobKind,
    pub title: String,
    pub state: JobState,
    pub errors: usize,
    pub bytes: u64,
    pub items: u64,
    pub duration: Duration,
}

pub struct Job {
    pub id: u64,
    pub kind: JobKind,
    pub title: String,
    pub dest: Option<PathBuf>,
    pub started: Instant,
    progress: Arc<Mutex<Progress>>,
    failed_copy_pairs: Arc<Mutex<Option<Vec<(PathBuf, PathBuf)>>>>,
    opts: CopyOptions,
    cancel: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    log: Arc<Mutex<Vec<String>>>,
    limiter: Arc<Limiter>,
    asker: Arc<Asker>,
    sched: Arc<Scheduler>,
    undo: Arc<Mutex<Option<UndoOp>>>,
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
    /// Number of failed local copy pairs available for a one-time retry.
    pub fn failed_copy_count(&self) -> usize {
        self.failed_copy_pairs.lock().unwrap().as_ref().map_or(0, Vec::len)
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        // Разбудить задание, ждущее ответа на вопрос.
        self.asker.cv.notify_all();
    }
    pub fn is_finished(&self) -> bool {
        self.progress.lock().unwrap().state.is_finished()
    }
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }
    pub fn set_paused(&self, on: bool) {
        self.paused.store(on, Ordering::Relaxed);
        self.sched.set_paused(self.id, on);
        let mut p = self.progress.lock().unwrap();
        p.paused = on;
        p.sample = None;
    }
    pub fn speed_limit(&self) -> u64 {
        self.limiter.limit()
    }
    pub fn set_speed_limit(&self, bps: u64) {
        self.limiter.set_limit(bps);
    }
    /// Место в очереди (1 — следующее), если ещё ждёт.
    pub fn queue_position(&self) -> Option<usize> {
        self.sched.position(self.id)
    }
    /// Вопрос о конфликте имён, если задание ждёт ответа.
    pub fn question(&self) -> Option<Question> {
        self.asker.question.lock().unwrap().clone()
    }
    pub fn answer(&self, a: Answer) {
        *self.asker.answer.lock().unwrap() = Some(a);
        self.asker.cv.notify_all();
    }
}

type Notify = Arc<dyn Fn() + Send + Sync>;

pub struct JobManager {
    jobs: Vec<Job>,
    next_id: u64,
    notify: Notify,
    /// Растёт при каждом завершении задачи — GUI по нему обновляет панели.
    finished_gen: Arc<AtomicU64>,
    sched: Arc<Scheduler>,
    store: Option<Arc<Store>>,
    finished: Arc<Mutex<Vec<Finished>>>,
}

impl JobManager {
    pub fn new(notify: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            jobs: Vec::new(),
            next_id: 1,
            notify: Arc::new(notify),
            finished_gen: Arc::new(AtomicU64::new(0)),
            sched: Arc::new(Scheduler::default()),
            store: None,
            finished: Arc::default(),
        }
    }

    /// Хранить незавершённые задания и журнал операций в этой папке.
    pub fn with_store(mut self, store: Store) -> Self {
        self.store = Some(Arc::new(store));
        self
    }

    pub fn store(&self) -> Option<&Store> {
        self.store.as_deref()
    }

    pub fn jobs(&self) -> &[Job] {
        &self.jobs
    }

    pub fn job(&self, id: u64) -> Option<&Job> {
        self.jobs.iter().find(|j| j.id == id)
    }

    pub fn finished_generation(&self) -> u64 {
        self.finished_gen.load(Ordering::Relaxed)
    }

    pub fn has_active(&self) -> bool {
        self.jobs.iter().any(|j| !j.is_finished())
    }

    pub fn cancel(&self, id: u64) {
        if let Some(j) = self.job(id) {
            j.cancel();
        }
    }

    /// Retry only the failed source-to-target pairs from a completed local copy.
    /// Each completed job can be retried once; another failure creates a new job
    /// with its own retry set.
    pub fn retry_failed_copy(&mut self, id: u64) -> Option<u64> {
        let (pairs, dest, opts) = {
            let job = self.job(id)?;
            if job.kind != JobKind::Copy || job.progress().state != JobState::Done {
                return None;
            }
            let pairs = job.failed_copy_pairs.lock().unwrap().take()?;
            if pairs.is_empty() {
                return None;
            }
            (pairs, job.dest.clone()?, job.opts.clone())
        };
        let sources = pairs.iter().map(|(src, _)| src.clone()).collect();
        let mut spec = JobSpec::new(JobKind::Copy, sources, Some(dest), opts);
        spec.pairs = Some(pairs);
        spec.retry_failed = true;
        Some(self.start_spec(spec))
    }

    pub fn set_paused(&self, id: u64, on: bool) {
        if let Some(j) = self.job(id) {
            j.set_paused(on);
        }
    }

    pub fn move_first(&self, id: u64) {
        self.sched.move_first(id);
    }

    pub fn move_up(&self, id: u64) {
        self.sched.move_up(id);
    }

    /// Сколько тяжёлых заданий выполнять одновременно (по умолчанию 1).
    pub fn set_max_parallel(&self, n: usize) {
        self.sched.set_max_parallel(n);
    }

    /// Первое задание, ждущее ответа на вопрос о конфликте.
    pub fn pending_question(&self) -> Option<(u64, Question)> {
        self.jobs.iter().find_map(|j| j.question().map(|q| (j.id, q)))
    }

    /// Действия для отмены из завершившихся заданий (каждое отдаётся один раз).
    pub fn take_undo(&self) -> Vec<(String, UndoOp)> {
        self.jobs
            .iter()
            .filter(|j| j.is_finished())
            .filter_map(|j| j.undo.lock().unwrap().take().map(|op| (j.title.clone(), op)))
            .collect()
    }

    /// Итоги заданий, завершившихся с прошлого вызова.
    pub fn take_finished(&self) -> Vec<Finished> {
        std::mem::take(&mut *self.finished.lock().unwrap())
    }

    /// Убирает завершённые без ошибок задачи старше `secs` секунд.
    /// Robocopy остаётся, пока его не скроют: в нём журнал.
    pub fn prune(&mut self, secs: f32) {
        self.jobs.retain(|j| {
            let p = j.progress();
            let undo_left = j.undo.lock().unwrap().is_some();
            j.kind == JobKind::Robocopy
                || undo_left
                || !(p.state == JobState::Done && p.errors.is_empty() && j.started.elapsed().as_secs_f32() > secs)
        });
    }

    pub fn dismiss(&mut self, id: u64) {
        self.jobs
            .retain(|j| j.id != id || !j.is_finished() || j.undo.lock().unwrap().is_some());
    }

    /// Запуск с настройками по умолчанию.
    pub fn start(&mut self, kind: JobKind, sources: Vec<PathBuf>, dest: Option<PathBuf>, conflict: Conflict) -> u64 {
        let opts = CopyOptions {
            conflict,
            ..Default::default()
        };
        self.start_spec(JobSpec::new(kind, sources, dest, opts))
    }

    /// Незавершённые задания с прошлого запуска.
    pub fn pending(&self) -> Vec<Pending> {
        self.store.as_ref().map(|s| s.pending()).unwrap_or_default()
    }

    /// Продолжить незавершённые задания.
    pub fn resume_pending(&mut self, list: Vec<Pending>) {
        for p in list {
            if let Some(s) = &self.store {
                s.remove(p.key);
            }
            let mut spec = p.spec;
            if spec.pairs.is_some() {
                spec.resume = true;
            }
            self.start_spec(spec);
        }
    }

    /// Отказаться от незавершённых заданий. Спрятанное для фонового удаления возвращается на место.
    pub fn discard_pending(&self, list: Vec<Pending>) {
        for p in list {
            if p.spec.background {
                if let Some(pairs) = &p.spec.pairs {
                    let _ = crate::remove::unhide_all(pairs);
                }
            }
            if let Some(s) = &self.store {
                s.remove(p.key);
            }
        }
    }

    pub fn start_spec(&mut self, mut spec: JobSpec) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let kind = spec.kind;
        // Фоновое удаление: сразу прячем, чтобы объекты пропали из списка, даже если задание ждёт очереди.
        if matches!(kind, JobKind::Delete) && spec.background && spec.pairs.is_none() {
            spec.pairs = Some(crate::remove::hide_all(&spec.sources));
        }
        let title = describe(kind, &spec.sources, spec.dest.as_deref());
        let heavy = kind != JobKind::Trash;
        let progress = Arc::new(Mutex::new(Progress {
            state: if heavy { JobState::Queued } else { JobState::Scanning },
            ..Default::default()
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let failed_copy_pairs = Arc::new(Mutex::new(None));
        let paused = Arc::new(AtomicBool::new(false));
        let limiter = Arc::new(Limiter::new(spec.opts.speed_limit));
        let asker = Arc::new(Asker::default());
        let undo: Arc<Mutex<Option<UndoOp>>> = Arc::default();
        let ctx = Ctx {
            progress: progress.clone(),
            cancel: cancel.clone(),
            paused: paused.clone(),
            notify: self.notify.clone(),
            last_notify: Mutex::new(Instant::now()),
            limiter: limiter.clone(),
            asker: asker.clone(),
            conflict: Mutex::new(spec.opts.conflict),
            opts: spec.opts.clone(),
        };
        // Ключ записи о незавершённом задании: уникален и между запусками.
        let key = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
            ^ id;
        let store = self.store.clone();
        let persist = kind != JobKind::Trash;
        if let (Some(s), true) = (&store, persist) {
            s.save(Pending {
                key,
                title: title.clone(),
                spec: spec.clone(),
            });
        }
        if heavy {
            self.sched.enqueue(id);
        }
        let failed_copy_worker = failed_copy_pairs.clone();
        let job_opts = spec.opts.clone();
        let (gen, notify, sched, finished) = (
            self.finished_gen.clone(),
            self.notify.clone(),
            self.sched.clone(),
            self.finished.clone(),
        );
        let (title2, undo2) = (title.clone(), undo.clone());
        let dest = spec.dest.clone();
        thread::Builder::new()
            .name(format!("job-{id}"))
            .spawn(move || {
                let started = Instant::now();
                let res = if heavy && !sched.acquire(id, spec.opts.immediate, &ctx.cancel) {
                    // Отменено, не дождавшись очереди: спрятанное для удаления — вернуть.
                    if let (true, Some(pairs)) = (spec.background, &spec.pairs) {
                        for p in crate::remove::unhide_all(pairs) {
                            ctx.error(format!("Не удалось вернуть прежнее имя: осталось как {}", p.display()));
                        }
                    }
                    Ok(None)
                } else {
                    ctx.update(|p| p.state = JobState::Scanning);
                    let save_pairs = |pairs: &[(PathBuf, PathBuf)]| {
                        if let Some(s) = &store {
                            let mut sp = spec.clone();
                            sp.pairs = Some(pairs.to_vec());
                            sp.resume = true;
                            s.save(Pending {
                                key,
                                title: title2.clone(),
                                spec: sp,
                            });
                        }
                    };
                    let r = match kind {
                        JobKind::Copy | JobKind::Move => {
                            run_copy(&ctx, &spec, kind == JobKind::Move, &save_pairs, &failed_copy_worker)
                        }
                        JobKind::Trash => crate::remove::run_trash(&ctx, &spec.sources),
                        JobKind::Delete => crate::remove::run_delete(&ctx, &spec),
                        JobKind::Wipe => crate::remove::run_wipe(&ctx, &spec.sources),
                        JobKind::Robocopy | JobKind::Remote | JobKind::Extract | JobKind::Pack => {
                            Err(io::Error::other("Это задание запускается отдельным вызовом"))
                        }
                    };
                    if heavy {
                        sched.release(id);
                    }
                    r
                };
                let state = {
                    let mut p = ctx.progress.lock().unwrap().clone();
                    p.current.clear();
                    p.paused = false;
                    p.state = match &res {
                        _ if ctx.cancelled() => JobState::Cancelled,
                        Ok(_) => JobState::Done,
                        Err(e) => JobState::Failed(e.to_string()),
                    };
                    p
                };
                if let Ok(Some(op)) = res {
                    if state.state != JobState::Cancelled || matches!(op, UndoOp::Move(_) | UndoOp::Copy(_)) {
                        *undo2.lock().unwrap() = Some(op);
                    }
                }
                if let Some(s) = &store {
                    s.remove(key);
                    s.log(&journal_lines(&title2, &state, started.elapsed()));
                }
                let mut completed = finished.lock().unwrap();
                completed.push(Finished {
                    copy_destination: if kind == JobKind::Copy && spec.pairs.is_none() {
                        spec.dest.clone().filter(|p| p.is_absolute())
                    } else {
                        None
                    },
                    id,
                    kind,
                    title: title2,
                    state: state.state.clone(),
                    errors: state.errors.len(),
                    bytes: state.done_bytes,
                    items: state.done_items,
                    duration: started.elapsed(),
                });
                // Завершение видно только после записи журнала и подготовки результата.
                *ctx.progress.lock().unwrap() = state;
                drop(completed);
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
            failed_copy_pairs,
            opts: job_opts,
            cancel,
            paused,
            log: Arc::default(),
            limiter,
            asker,
            sched: self.sched.clone(),
            undo,
        });
        id
    }

    /// Запускает произвольную работу в своём потоке (передача по сети): пауза, отмена, скорость и
    /// журнал — как у остальных заданий. Очередь копирования её не задерживает.
    pub(crate) fn start_custom(
        &mut self,
        kind: JobKind,
        title: String,
        dest: Option<PathBuf>,
        opts: CopyOptions,
        run: impl FnOnce(&Ctx) -> io::Result<()> + Send + 'static,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let progress = Arc::new(Mutex::new(Progress {
            state: JobState::Running,
            running_since: Some(Instant::now()),
            ..Default::default()
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let paused: Arc<AtomicBool> = Arc::default();
        let limiter = Arc::new(Limiter::new(opts.speed_limit));
        let ctx = Ctx {
            progress: progress.clone(),
            cancel: cancel.clone(),
            paused: paused.clone(),
            notify: self.notify.clone(),
            last_notify: Mutex::new(Instant::now()),
            limiter: limiter.clone(),
            asker: Arc::default(),
            conflict: Mutex::new(opts.conflict),
            opts,
        };
        let (gen, notify, store, finished) = (
            self.finished_gen.clone(),
            self.notify.clone(),
            self.store.clone(),
            self.finished.clone(),
        );
        let title2 = title.clone();
        thread::Builder::new()
            .name(format!("remote-{id}"))
            .spawn(move || {
                let started = Instant::now();
                // Паника в сетевом коде не должна ронять окно: задание просто завершается сбоем.
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&ctx)))
                    .unwrap_or_else(|_| Err(io::Error::other("Внутренняя ошибка при передаче")));
                let state = {
                    let mut p = ctx.progress.lock().unwrap().clone();
                    p.current.clear();
                    p.state = match res {
                        _ if ctx.cancelled() => JobState::Cancelled,
                        Ok(()) => JobState::Done,
                        Err(e) => JobState::Failed(e.to_string()),
                    };
                    p
                };
                if let Some(s) = &store {
                    s.log(&journal_lines(&title2, &state, started.elapsed()));
                }
                let mut completed = finished.lock().unwrap();
                completed.push(Finished {
                    copy_destination: None,
                    id,
                    kind,
                    title: title2,
                    state: state.state.clone(),
                    errors: state.errors.len(),
                    bytes: state.done_bytes,
                    items: state.done_items,
                    duration: started.elapsed(),
                });
                // Завершение видно только после записи журнала и подготовки результата.
                *ctx.progress.lock().unwrap() = state;
                drop(completed);
                gen.fetch_add(1, Ordering::Relaxed);
                notify();
            })
            .expect("spawn remote thread");
        self.jobs.push(Job {
            id,
            kind,
            title,
            dest,
            started: Instant::now(),
            progress,
            failed_copy_pairs: Arc::new(Mutex::new(None)),
            opts: CopyOptions::default(),
            cancel,
            paused,
            log: Arc::default(),
            limiter,
            asker: Arc::default(),
            sched: self.sched.clone(),
            undo: Arc::default(),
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
            paused: Arc::default(),
            notify: self.notify.clone(),
            last_notify: Mutex::new(Instant::now()),
            limiter: Arc::default(),
            asker: Arc::default(),
            conflict: Mutex::new(Conflict::Rename),
            opts: CopyOptions::default(),
        };
        let (gen, notify, store, finished) = (
            self.finished_gen.clone(),
            self.notify.clone(),
            self.store.clone(),
            self.finished.clone(),
        );
        let log2 = log.clone();
        let title2 = title.clone();
        thread::Builder::new()
            .name(format!("robocopy-{id}"))
            .spawn(move || {
                let started = Instant::now();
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
                let state = {
                    let mut p = ctx.progress.lock().unwrap().clone();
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
                    p
                };
                if let Some(s) = &store {
                    s.log(&journal_lines(&title2, &state, started.elapsed()));
                }
                let mut completed = finished.lock().unwrap();
                completed.push(Finished {
                    copy_destination: None,
                    id,
                    kind: JobKind::Robocopy,
                    title: title2,
                    state: state.state.clone(),
                    errors: state.errors.len(),
                    bytes: 0,
                    items: state.done_items,
                    duration: started.elapsed(),
                });
                // Завершение видно только после записи журнала и подготовки результата.
                *ctx.progress.lock().unwrap() = state;
                drop(completed);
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
            failed_copy_pairs: Arc::new(Mutex::new(None)),
            opts: CopyOptions::default(),
            cancel,
            paused: Arc::default(),
            log,
            limiter: Arc::default(),
            asker: Arc::default(),
            sched: self.sched.clone(),
            undo: Arc::default(),
        });
        id
    }
}

/// Строки журнала операций для завершённого задания.
fn journal_lines(title: &str, p: &Progress, took: Duration) -> Vec<String> {
    let status = match &p.state {
        JobState::Done if p.errors.is_empty() => "готово".to_string(),
        JobState::Done => format!("готово, ошибок: {}", p.errors.len()),
        JobState::Cancelled => "отменено".into(),
        JobState::Failed(e) => format!("сбой: {e}"),
        _ => "?".into(),
    };
    let mut what = Vec::new();
    if p.done_bytes > 0 {
        what.push(format_size(p.done_bytes));
    }
    if p.done_items > 0 {
        what.push(format!("{} шт.", p.done_items));
    }
    if p.skipped > 0 {
        what.push(format!("пропущено {}", p.skipped));
    }
    what.push(format!("{:.1} с", took.as_secs_f64()));
    if !p.note.is_empty() {
        what.push(p.note.clone());
    }
    let mut out = vec![format!(
        "{} | {title} | {status} | {}",
        crate::journal::now_stamp(),
        what.join(" · ")
    )];
    for e in p.errors.iter().take(20) {
        out.push(format!("    ! {e}"));
    }
    if p.errors.len() > 20 {
        out.push(format!("    … и ещё {}", p.errors.len() - 20));
    }
    out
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

pub(crate) struct Ctx {
    pub(crate) progress: Arc<Mutex<Progress>>,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) paused: Arc<AtomicBool>,
    pub(crate) notify: Notify,
    pub(crate) last_notify: Mutex<Instant>,
    pub(crate) limiter: Arc<Limiter>,
    asker: Arc<Asker>,
    conflict: Mutex<Conflict>,
    pub(crate) opts: CopyOptions,
}

thread_local! {
    /// Текущий поток уже в фоновом режиме ввода-вывода.
    static BACKGROUND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl Ctx {
    /// Ctx без очереди заданий: для коротких работ вне неё (распаковать файл, чтобы открыть).
    pub(crate) fn detached() -> Self {
        Ctx {
            progress: Arc::default(),
            cancel: Arc::default(),
            paused: Arc::default(),
            notify: Arc::new(|| {}),
            last_notify: Mutex::new(Instant::now()),
            limiter: Arc::default(),
            asker: Arc::default(),
            conflict: Mutex::new(Conflict::Rename),
            opts: CopyOptions::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(cancel: bool) -> Self {
        Ctx {
            progress: Arc::default(),
            cancel: Arc::new(AtomicBool::new(cancel)),
            paused: Arc::default(),
            notify: Arc::new(|| {}),
            last_notify: Mutex::new(Instant::now()),
            limiter: Arc::default(),
            asker: Arc::default(),
            conflict: Mutex::new(Conflict::Rename),
            opts: CopyOptions::default(),
        }
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub(crate) fn update(&self, f: impl FnOnce(&mut Progress)) {
        {
            let mut p = self.progress.lock().unwrap();
            f(&mut p);
            if p.state == JobState::Running && !p.paused {
                p.sample_speed();
            }
        }
        // В экономичном режиме достаточно четырёх обновлений в секунду.
        let mut last = self.last_notify.lock().unwrap();
        if last.elapsed().as_millis() >= (if self.opts.economy { 250 } else { 33 }) {
            *last = Instant::now();
            (self.notify)();
        }
    }

    pub(crate) fn error(&self, msg: String) {
        self.progress.lock().unwrap().errors.push(msg);
    }

    /// Пауза и отмена: ждёт, пока задание на паузе; ошибка `Interrupted` — если отменено.
    pub(crate) fn checkpoint(&self) -> io::Result<()> {
        while self.paused.load(Ordering::Relaxed) && !self.cancelled() {
            thread::sleep(Duration::from_millis(100));
        }
        if self.cancelled() {
            Err(cancelled_err())
        } else {
            Ok(())
        }
    }

    /// Учесть переданные байты: лимит скорости и пауза.
    pub(crate) fn throttle(&self, n: u64) {
        self.limiter.consume(n, &self.cancel);
        while self.paused.load(Ordering::Relaxed) && !self.cancelled() {
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Приоритет ввода-вывода текущего потока по настройке.
    pub(crate) fn apply_priority(&self) {
        let want = match self.opts.priority {
            IoPriority::Normal => false,
            IoPriority::Low => true,
            IoPriority::Auto => sys::pc_busy(),
        };
        BACKGROUND.with(|b| {
            if b.get() != want && sys::set_background_io(want) {
                b.set(want);
            }
        });
    }

    /// Задать вопрос интерфейсу и ждать ответа. None — задание отменили.
    fn ask(&self, mut q: Question) -> Option<Answer> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        q.id = id;
        *self.asker.answer.lock().unwrap() = None;
        *self.asker.question.lock().unwrap() = Some(q);
        (self.notify)();
        let mut a = self.asker.answer.lock().unwrap();
        let res = loop {
            if self.cancelled() {
                break None;
            }
            match a.take() {
                Some(x) if x.question == id => break Some(x),
                _ => {}
            }
            a = self.asker.cv.wait_timeout(a, Duration::from_millis(200)).unwrap().0;
        };
        // Вопрос снимается под тем же замком, что и ответ: окно не увидит его после ответа.
        *self.asker.question.lock().unwrap() = None;
        drop(a);
        res
    }
}

/// Сбросить фоновый режим потока (перед выходом из рабочего потока).
pub(crate) fn reset_priority() {
    BACKGROUND.with(|b| {
        if b.get() {
            sys::set_background_io(false);
            b.set(false);
        }
    });
}

pub(crate) fn cancelled_err() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "отменено")
}

/// Ключ для сравнения путей: в Windows регистр букв не различается.
fn path_key(p: &Path) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(p.to_string_lossy().to_lowercase())
    } else {
        p.to_path_buf()
    }
}

pub(crate) fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `dest` лежит внутри `src` (с учётом других путей к той же папке).
fn inside_by_identity(src: &Path, dest: &Path) -> bool {
    let Some((id, _)) = sys::file_id(src) else { return false };
    dest.ancestors().any(|a| sys::file_id(a).is_some_and(|(x, _)| x == id))
}

/// Содержимое двух файлов совпадает (xxHash3).
fn same_content(a: &Path, b: &Path) -> bool {
    fn hash(p: &Path) -> Option<u128> {
        use std::io::Read;
        let mut f = fs::File::open(p).ok()?;
        let mut h = xxhash_rust::xxh3::Xxh3::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            match f.read(&mut buf).ok()? {
                0 => break,
                n => h.update(&buf[..n]),
            }
        }
        Some(h.digest128())
    }
    matches!((hash(a), hash(b)), (Some(x), Some(y)) if x == y)
}

/// Решение по конфликту имён.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    /// Заменить файл / объединить папки.
    Replace,
    Skip,
    /// Сохранить оба: новое имя.
    Rename,
}

/// Одинаковые ли файлы (размер и время изменения с точностью FAT в 2 с).
fn identical(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    if a.is_dir() || b.is_dir() || a.len() != b.len() {
        return false;
    }
    match (a.modified(), b.modified()) {
        (Ok(x), Ok(y)) => {
            let d = x.duration_since(y).or_else(|_| y.duration_since(x)).unwrap_or_default();
            d <= Duration::from_secs(2)
        }
        _ => false,
    }
}

fn decide(c: Conflict, src: &fs::Metadata, dst: &fs::Metadata) -> Action {
    // Файл и папку друг другом не заменяем никогда.
    if src.is_dir() != dst.is_dir() {
        return match c {
            Conflict::Skip => Action::Skip,
            _ => Action::Rename,
        };
    }
    match c {
        Conflict::Overwrite => Action::Replace,
        Conflict::Skip => Action::Skip,
        Conflict::Rename | Conflict::Ask => Action::Rename,
        Conflict::OverwriteOlder => {
            if src.is_dir() {
                return Action::Replace; // папки объединяем, решают файлы внутри
            }
            match (src.modified(), dst.modified()) {
                (Ok(s), Ok(d)) if s > d + Duration::from_secs(2) => Action::Replace,
                _ => Action::Skip,
            }
        }
    }
}

impl Ctx {
    /// Что делать с конфликтом: по политике задания или спросить. None — задание отменено.
    fn resolve(&self, src: &Path, dst: &Path, smd: &fs::Metadata, dmd: &fs::Metadata) -> Option<Action> {
        let policy = *self.conflict.lock().unwrap();
        if policy != Conflict::Ask {
            return Some(decide(policy, smd, dmd));
        }
        let q = Question {
            id: 0,
            src: src.to_path_buf(),
            dst: dst.to_path_buf(),
            is_dir: smd.is_dir() && dmd.is_dir(),
            src_size: smd.len(),
            dst_size: dmd.len(),
            src_time: smd.modified().ok(),
            dst_time: dmd.modified().ok(),
        };
        let a = self.ask(q)?;
        let action = if a.action == Conflict::Ask {
            Conflict::Rename
        } else {
            a.action
        };
        if a.all {
            *self.conflict.lock().unwrap() = action;
        }
        Some(decide(action, smd, dmd))
    }
}

/// Один шаг плана копирования.
enum Step {
    Dir {
        src: PathBuf,
        dst: PathBuf,
    },
    File {
        src: PathBuf,
        dst: PathBuf,
        size: u64,
        replace: bool,
    },
    /// Уже скопирован (продолжение после сбоя): у перемещения источник можно удалять.
    Done {
        src: PathBuf,
        dst: PathBuf,
        size: u64,
    },
}

struct Planner<'a> {
    ctx: &'a Ctx,
    is_move: bool,
    retry_failed: bool,
    resume: bool,
    /// Мгновенный перенос невозможен (другой том) — больше не пробуем.
    cross: bool,
    steps: Vec<Step>,
    failed_copy_pairs: HashSet<(PathBuf, PathBuf)>,
    /// Имена, уже занятые этим заданием.
    reserved: HashSet<PathBuf>,
}

impl Planner<'_> {
    fn record_failed_copy(&mut self, src: &Path, dst: &Path) {
        record_failed_copy(&mut self.failed_copy_pairs, src, dst);
    }

    fn unique(&mut self, dst: &Path) -> PathBuf {
        let dir = dst.parent().unwrap_or(Path::new(""));
        let name = file_name(dst);
        let reserved = &self.reserved;
        let p = unique_name_with(dir, &name, |p| {
            p.symlink_metadata().is_ok() || reserved.contains(&path_key(p))
        });
        self.reserved.insert(path_key(&p));
        p
    }

    /// Мгновенный перенос в пределах тома. true — сделано.
    fn try_rename(&mut self, src: &Path, dst: &Path) -> bool {
        if !self.is_move || self.cross {
            return false;
        }
        match move_noreplace(src, dst) {
            Ok(()) => {
                self.ctx.update(|p| {
                    p.done_items += 1;
                    p.total_items += 1;
                    p.current = file_name(src);
                });
                true
            }
            Err(e) => {
                if sys::is_cross_device(&e) {
                    self.cross = true;
                }
                false
            }
        }
    }

    /// `decided` — конфликт на этом уровне уже решён в пользу замены/объединения.
    fn scan(&mut self, src: &Path, dst: &Path, decided: bool) -> io::Result<()> {
        if self.ctx.cancelled() {
            return Err(cancelled_err());
        }
        let smd = match fs::symlink_metadata(src) {
            Ok(m) => m,
            Err(e) => {
                if !self.is_move {
                    self.record_failed_copy(src, dst);
                }
                return Err(e);
            }
        };
        // Повтор не должен начать обход папки, появившейся вместо файла.
        if self.retry_failed && !smd.is_file() {
            return Err(io::Error::other("Для повтора требуется обычный файл"));
        }
        let mut dst = dst.to_path_buf();
        match fs::symlink_metadata(&dst) {
            Err(_) => {
                if self.try_rename(src, &dst) {
                    return Ok(());
                }
            }
            Ok(dmd) => {
                // Тот же файл под другим путём (junction, subst, сетевой диск): заменять его
                // самим собой, а потом удалять «источник» — значит потерять его.
                if sys::same_file(src, &dst) {
                    self.ctx.error(format!(
                        "{}: источник и назначение — один и тот же объект",
                        src.display()
                    ));
                    return Ok(());
                }
                // Продолжение: такой же файл уже в назначении. У перемещения источник потом удаляется —
                // поэтому сверяем содержимое, а не только размер и время.
                if self.resume && identical(&smd, &dmd) && (!self.is_move || same_content(src, &dst)) {
                    self.steps.push(Step::Done {
                        src: src.to_path_buf(),
                        dst: dst.clone(),
                        size: smd.len(),
                    });
                    return Ok(());
                }
                // Вложенные папки при объединении объединяются без вопросов; решают файлы внутри.
                let action = if decided || (smd.is_dir() && dmd.is_dir()) {
                    decide(Conflict::Overwrite, &smd, &dmd)
                } else {
                    match self.ctx.resolve(src, &dst, &smd, &dmd) {
                        Some(a) => a,
                        None => return Err(cancelled_err()),
                    }
                };
                match action {
                    Action::Skip => {
                        self.ctx.update(|p| p.skipped += 1);
                        return Ok(());
                    }
                    Action::Rename => {
                        dst = self.unique(&dst);
                        if self.try_rename(src, &dst) {
                            return Ok(());
                        }
                    }
                    Action::Replace => {
                        if !smd.is_dir() {
                            self.steps.push(Step::File {
                                src: src.to_path_buf(),
                                dst,
                                size: smd.len(),
                                replace: true,
                            });
                            return Ok(());
                        }
                    }
                }
            }
        }
        if smd.is_dir() {
            self.steps.push(Step::Dir {
                src: src.to_path_buf(),
                dst: dst.clone(),
            });
            let rd = match fs::read_dir(src) {
                Ok(rd) => rd,
                Err(e) => {
                    self.ctx.error(format!("{}: {e}", src.display()));
                    return Ok(());
                }
            };
            for item in rd {
                let item = match item {
                    Ok(i) => i,
                    Err(e) => {
                        // Непрочитанный элемент — ошибка, а не молчаливый пропуск: иначе перемещение
                        // сочло бы папку пустой.
                        self.ctx.error(format!("{}: {e}", src.display()));
                        continue;
                    }
                };
                let child = item.path();
                match self.scan(&child, &dst.join(item.file_name()), false) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                    Err(e) => self.ctx.error(format!("{}: {e}", child.display())),
                    Ok(()) => {}
                }
            }
            self.ctx.update(|p| p.current = file_name(src));
        } else {
            self.steps.push(Step::File {
                src: src.to_path_buf(),
                dst,
                size: smd.len(),
                replace: false,
            });
        }
        Ok(())
    }
}

fn record_failed_copy(failures: &mut HashSet<(PathBuf, PathBuf)>, src: &Path, dst: &Path) {
    failures.insert((src.to_path_buf(), dst.to_path_buf()));
}

/// Сколько потоков копировать: из настроек или по типу дисков.
fn workers_for(opts: &CopyOptions, src: Option<&Path>, dest: &Path) -> usize {
    if opts.economy {
        return 1;
    }
    if opts.threads > 0 {
        return opts.threads.min(32);
    }
    let kind = opts.disk.unwrap_or_else(|| {
        let s = src.and_then(Path::parent).map(sys::disk_kind).unwrap_or_default();
        DiskKind::slowest(s, sys::disk_kind(dest))
    });
    kind.workers()
}

/// Сохранить выбранные цели (для продолжения после сбоя).
type SavePairs<'a> = dyn Fn(&[(PathBuf, PathBuf)]) + 'a;

fn run_copy(
    ctx: &Ctx,
    spec: &JobSpec,
    is_move: bool,
    save_pairs: &SavePairs<'_>,
    failed_copy_pairs: &Mutex<Option<Vec<(PathBuf, PathBuf)>>>,
) -> io::Result<Option<UndoOp>> {
    let dest = spec
        .dest
        .as_deref()
        .ok_or_else(|| io::Error::other("не указана папка назначения"))?;
    if !dest.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("папка назначения не найдена: {}", dest.display()),
        ));
    }
    let mut planner = Planner {
        ctx,
        is_move,
        retry_failed: spec.retry_failed,
        resume: spec.resume,
        cross: false,
        steps: Vec::new(),
        failed_copy_pairs: HashSet::new(),
        reserved: HashSet::new(),
    };
    // 1. Верхний уровень: выбрать цель для каждого источника.
    let mut decided: HashSet<usize> = HashSet::new();
    let pairs: Vec<(PathBuf, PathBuf)> = match &spec.pairs {
        Some(p) => p.clone(),
        None => {
            let mut pairs = Vec::new();
            let dest_key = path_key(dest);
            for src in &spec.sources {
                if ctx.cancelled() {
                    return Ok(None);
                }
                let name = file_name(src);
                if name.is_empty() {
                    continue;
                }
                let smd = match fs::symlink_metadata(src) {
                    Ok(m) => m,
                    Err(e) => {
                        ctx.error(format!("{}: {e}", src.display()));
                        if !is_move {
                            planner.record_failed_copy(src, &dest.join(&name));
                        }
                        continue;
                    }
                };
                let same_dir = src.parent().map(path_key).as_ref() == Some(&dest_key)
                    || src.parent().is_some_and(|p| sys::same_file(p, dest));
                if smd.is_dir() && (dest_key.starts_with(path_key(src)) || inside_by_identity(src, dest)) {
                    ctx.error(format!("Нельзя скопировать «{name}» внутрь самой себя"));
                    continue;
                }
                if is_move && same_dir {
                    continue; // перемещать в ту же папку нечего
                }
                let mut target = dest.join(&name);
                if same_dir || planner.reserved.contains(&path_key(&target)) {
                    target = planner.unique(&target);
                } else if let Ok(dmd) = fs::symlink_metadata(&target) {
                    match ctx.resolve(src, &target, &smd, &dmd) {
                        None => return Ok(None),
                        Some(Action::Skip) => {
                            ctx.update(|p| p.skipped += 1);
                            continue;
                        }
                        Some(Action::Rename) => target = planner.unique(&target),
                        Some(Action::Replace) => {
                            decided.insert(pairs.len());
                        }
                    }
                }
                planner.reserved.insert(path_key(&target));
                pairs.push((src.clone(), target));
            }
            pairs
        }
    };
    if spec.retry_failed {
        planner.reserved.extend(pairs.iter().map(|(_, dst)| path_key(dst)));
    } else {
        save_pairs(&pairs);
    }
    let existed: Vec<bool> = pairs.iter().map(|(_, t)| t.symlink_metadata().is_ok()).collect();

    // 2. План: что копировать; в пределах тома перемещение — мгновенное переименование.
    for (i, (src, target)) in pairs.iter().enumerate() {
        if spec.resume && src.symlink_metadata().is_err() {
            continue; // уже перенесено до сбоя
        }
        match planner.scan(src, target, decided.contains(&i)) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(None),
            // Один недоступный источник не срывает всю задачу.
            Err(e) => ctx.error(format!("{}: {e}", src.display())),
            Ok(()) => {}
        }
    }

    // 3. Папки — заранее и по порядку: родитель в плане всегда раньше вложенных.
    let verify = ctx.opts.verify;
    let mut files: Vec<(&Path, &Path, u64, bool)> = Vec::new();
    let mut done_bytes = 0u64;
    let mut done_srcs: Vec<(&Path, &Path)> = Vec::new();
    // Папки, которые не удалось создать: их источники при перемещении не трогаем.
    let mut failed_dirs: HashSet<&Path> = HashSet::new();
    for step in &planner.steps {
        match step {
            Step::Dir { src, dst } => {
                if let Err(e) = fs::create_dir_all(dst) {
                    ctx.error(format!("{}: {e}", dst.display()));
                    failed_dirs.insert(src);
                }
            }
            Step::File {
                src,
                dst,
                size,
                replace,
            } => files.push((src, dst, *size, *replace)),
            Step::Done { src, dst, size } => {
                done_bytes += size;
                done_srcs.push((src, dst));
            }
        }
    }
    let mult = if verify { 2 } else { 1 };
    let bytes: u64 = files.iter().map(|f| f.2).sum::<u64>() * mult + done_bytes;
    ctx.update(|p| {
        p.state = JobState::Running;
        p.running_since = Some(Instant::now());
        p.total_bytes = bytes;
        p.done_bytes = done_bytes;
        p.total_items += (files.len() + done_srcs.len()) as u64;
        p.done_items += done_srcs.len() as u64;
    });
    if spec.retry_failed {
        // A failed file may have been blocked by a parent directory that could not be
        // created in the original run. Recreate parents without touching successful siblings.
        for (_, dst, _, _) in &files {
            if let Some(parent) = dst.parent() {
                let _ = fs::create_dir_all(parent);
            }
        }
    }
    let retry_undo = spec.retry_failed.then(|| {
        let pairs: Vec<_> = files
            .iter()
            .map(|(src, dst, _, _)| ((*src).to_path_buf(), (*dst).to_path_buf()))
            .collect();
        let existed = files
            .iter()
            .map(|(_, dst, _, _)| dst.symlink_metadata().is_ok())
            .collect::<Vec<_>>();
        save_pairs(&pairs);
        (pairs, existed)
    });
    let workers = workers_for(&ctx.opts, pairs.first().map(|p| p.0.as_path()), dest);
    let copied: HashSet<usize> = copy_files(ctx, &files, workers).into_iter().collect();
    if ctx.cancelled() {
        // Уже перенесённое при отмене остаётся перенесённым — его тоже можно вернуть.
        let (undo_pairs, undo_existed) = retry_undo
            .as_ref()
            .map_or((&pairs[..], &existed[..]), |(p, e)| (p.as_slice(), e.as_slice()));
        return Ok(undo_for(is_move, undo_pairs, undo_existed));
    }
    if !is_move {
        for (i, (src, dst, _, _)) in files.iter().enumerate() {
            if !copied.contains(&i) {
                record_failed_copy(&mut planner.failed_copy_pairs, src, dst);
            }
        }
    }

    // 4. Перемещение: удаляем только то, что точно есть в назначении.
    if is_move {
        let sources = copied
            .iter()
            .map(|&i| (files[i].0, files[i].1))
            .chain(done_srcs.iter().copied());
        for (src, dst) in sources {
            // Последняя проверка: копия на месте и это не сам источник под другим именем.
            if dst.symlink_metadata().is_err() || sys::same_file(src, dst) {
                ctx.error(format!("{}: копия не найдена — источник оставлен", src.display()));
                continue;
            }
            if let Err(e) = remove_file_force(src) {
                ctx.error(format!("Не удалось удалить источник {}: {e}", src.display()));
            }
        }
        for step in planner.steps.iter().rev() {
            if let Step::Dir { src, .. } = step {
                if !failed_dirs.contains(src.as_path()) {
                    let _ = fs::remove_dir(src); // только пустые
                }
            }
        }
    }
    if !is_move {
        let failed = if planner.failed_copy_pairs.is_empty() {
            Vec::new()
        } else {
            let mut successful_targets: HashSet<PathBuf> = copied.iter().map(|&i| path_key(files[i].1)).collect();
            for step in &planner.steps {
                if let Step::Dir { dst, .. } | Step::Done { dst, .. } = step {
                    successful_targets.insert(path_key(dst));
                }
            }
            // При неоднозначном назначении выбор файла остаётся за пользователем.
            let mut seen = HashSet::new();
            for (_, dst) in &planner.failed_copy_pairs {
                let key = path_key(dst);
                if !seen.insert(key.clone()) {
                    successful_targets.insert(key);
                }
            }
            planner
                .failed_copy_pairs
                .into_iter()
                .filter(|(_, dst)| !successful_targets.contains(&path_key(dst)))
                .collect()
        };
        *failed_copy_pairs.lock().unwrap() = Some(failed);
    }
    let (undo_pairs, undo_existed) = retry_undo
        .as_ref()
        .map_or((&pairs[..], &existed[..]), |(p, e)| (p.as_slice(), e.as_slice()));
    Ok(undo_for(is_move, undo_pairs, undo_existed))
}

/// Что откатывать: перенесённое целиком или созданные копии.
fn undo_for(is_move: bool, pairs: &[(PathBuf, PathBuf)], existed: &[bool]) -> Option<UndoOp> {
    if is_move {
        // Объединённое с уже существовавшей папкой не возвращаем: ушли бы и чужие файлы.
        let back: Vec<(PathBuf, PathBuf)> = pairs
            .iter()
            .zip(existed)
            .filter(|((s, t), ex)| !**ex && s.symlink_metadata().is_err() && t.symlink_metadata().is_ok())
            .map(|((s, t), _)| (t.clone(), s.clone()))
            .collect();
        Some(UndoOp::Move(back))
    } else {
        let created: Vec<PathBuf> = pairs
            .iter()
            .zip(existed)
            .filter(|((_, t), ex)| !**ex && t.symlink_metadata().is_ok())
            .map(|((_, t), _)| t.clone())
            .collect();
        Some(UndoOp::Copy(created))
    }
}

/// Файлы от этого размера копируются по одному: параллельная запись больших файлов диску только мешает.
const BIG_FILE: u64 = 16 << 20;

/// Копирует файлы пулом потоков. Возвращает номера успешно скопированных.
fn copy_files(ctx: &Ctx, files: &[(&Path, &Path, u64, bool)], workers: usize) -> Vec<usize> {
    let next = AtomicUsize::new(0);
    let big = Mutex::new(());
    let copied = Mutex::new(Vec::with_capacity(files.len()));
    let worker = || {
        loop {
            if ctx.checkpoint().is_err() {
                break;
            }
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(&(src, dst, size, replace)) = files.get(i) else {
                break;
            };
            let _one_at_a_time = (size >= BIG_FILE).then(|| big.lock().unwrap());
            ctx.apply_priority();
            ctx.update(|p| p.current = file_name(src));
            match copy_file(ctx, src, dst, size, replace) {
                Ok(()) => {
                    copied.lock().unwrap().push(i);
                    ctx.update(|p| p.done_items += 1);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => break,
                Err(e) => ctx.error(format!("{}: {e}", src.display())),
            }
        }
        reset_priority();
    };
    let workers = workers.max(1).min(files.len());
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

/// Копирует один файл, продвигая `done_bytes`.
///
/// Копия пишется во временный файл рядом (тот же том) и только целиком — и после проверки,
/// если она включена, — переименовывается в настоящее имя. Существующий файл (`replace`)
/// заменяется одним переименованием; без `replace` чужой файл, появившийся за время копирования,
/// не затирается. Отмена, сбой или ошибка проверки оставляют всё как было.
fn copy_file(ctx: &Ctx, src: &Path, dst: &Path, size: u64, replace: bool) -> io::Result<()> {
    ctx.checkpoint()?;
    let expect = if ctx.opts.verify { size * 2 } else { size };
    let temp = temp_sibling(dst);
    let mut done = 0u64;
    let mut res = copy_file_os(ctx, src, &temp, size, &mut done);
    if res.is_ok() && ctx.opts.verify {
        ctx.update(|p| p.current = format!("Проверка: {}", file_name(src)));
        res = verify_copy(ctx, src, &temp, &mut done);
    }
    if res.is_ok() {
        res = if replace {
            // Снимаем «только чтение», иначе замена упадёт.
            let _ = clear_readonly(dst);
            fs::rename(&temp, dst)
        } else {
            move_noreplace(&temp, dst).map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "файл с таким именем появился во время копирования — не заменён",
                    )
                } else {
                    e
                }
            })
        };
    }
    if res.is_err() {
        let _ = remove_file_force(&temp);
    }
    if !matches!(&res, Err(e) if e.kind() == io::ErrorKind::Interrupted) {
        // При ошибке прогресс всё равно дотягивается до размера файла, чтобы полоса дошла до конца.
        ctx.update(|p| p.done_bytes = (p.done_bytes + expect).saturating_sub(done));
    }
    res
}

/// Сверить копию с оригиналом по xxHash3. Несовпадение — ошибка.
fn verify_copy(ctx: &Ctx, src: &Path, copy: &Path, done: &mut u64) -> io::Result<()> {
    use std::io::Read;
    use xxhash_rust::xxh3::Xxh3;
    let mut a = fs::File::open(src)?;
    let mut b = fs::File::open(copy)?;
    let (mut ha, mut hb) = (Xxh3::new(), Xxh3::new());
    let mut buf_a = vec![0u8; 1 << 20];
    let mut buf_b = vec![0u8; 1 << 20];
    loop {
        ctx.checkpoint()?;
        let n = read_full(&mut a, &mut buf_a)?;
        let m = read_full(&mut b, &mut buf_b)?;
        ha.update(&buf_a[..n]);
        hb.update(&buf_b[..m]);
        *done += n as u64;
        ctx.update(|p| p.done_bytes += n as u64);
        if n == 0 && m == 0 {
            break;
        }
        if n != m {
            break;
        }
    }
    fn read_full(f: &mut fs::File, buf: &mut [u8]) -> io::Result<usize> {
        let mut got = 0;
        while got < buf.len() {
            match f.read(&mut buf[got..])? {
                0 => break,
                n => got += n,
            }
        }
        Ok(got)
    }
    if ha.digest() != hb.digest() || fs::metadata(src)?.len() != fs::metadata(copy)?.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "копия не совпала с оригиналом (xxHash) — файл не записан",
        ));
    }
    Ok(())
}

/// Имя временного файла рядом с `dst` (на том же томе — чтобы переименование было мгновенным).
/// Начинается с `.strela-` — в списках не показывается.
fn temp_sibling(dst: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    dst.with_file_name(format!(".strela-{}-{n}.tmp", std::process::id()))
}

fn add_bytes(ctx: &Ctx, done: &mut u64, n: u64) {
    *done += n;
    ctx.update(|p| p.done_bytes += n);
    ctx.throttle(n);
}

/// Windows: системный `CopyFileExW` — тот же путь, что у Проводника: крупные блоки,
/// сохранение дат, атрибутов и потоков NTFS. Большие файлы — мимо кеша.
#[cfg(windows)]
fn copy_file_os(ctx: &Ctx, src: &Path, dst: &Path, size: u64, done: &mut u64) -> io::Result<()> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{ERROR_REQUEST_ABORTED, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::CopyFileExW;

    const COPY_FILE_FAIL_IF_EXISTS: u32 = 0x1;
    const COPY_FILE_NO_BUFFERING: u32 = 0x1000;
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
            // Лимит скорости и пауза — здесь: колбэк вызывается в потоке копирования.
            add_bytes(st.ctx, st.done, n);
        }
        if st.ctx.cancelled() {
            PROGRESS_CANCEL
        } else {
            PROGRESS_CONTINUE
        }
    }

    // Цель — всегда новое (временное) имя.
    let mut flags = COPY_FILE_FAIL_IF_EXISTS;
    let from_cache = ctx.opts.no_cache_from;
    if from_cache > 0 && size >= from_cache {
        flags |= COPY_FILE_NO_BUFFERING;
    }
    let (from, to) = (sys::wide(src), sys::wide(dst));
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

#[cfg(not(windows))]
fn copy_file_os(ctx: &Ctx, src: &Path, dst: &Path, _size: u64, done: &mut u64) -> io::Result<()> {
    use std::fs::File;
    use std::io::{Read, Write};
    let mut input = File::open(src)?;
    let md = input.metadata()?;
    let mut output = File::create_new(dst)?;
    let mut buf = vec![0u8; md.len().clamp(64 << 10, 4 << 20) as usize];
    loop {
        ctx.checkpoint()?;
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

pub(crate) fn clear_readonly(p: &Path) -> io::Result<()> {
    let md = fs::symlink_metadata(p)?;
    if md.file_type().is_symlink() {
        return Ok(()); // атрибуты цели ссылки не трогаем
    }
    let mut perm = md.permissions();
    if perm.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        fs::set_permissions(p, perm)?;
    }
    Ok(())
}

pub(crate) fn remove_file_force(p: &Path) -> io::Result<()> {
    match fs::remove_file(p) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            clear_readonly(p)?;
            fs::remove_file(p)
        }
        r => r,
    }
}

#[cfg(test)]
#[path = "jobs_tests.rs"]
mod tests;
