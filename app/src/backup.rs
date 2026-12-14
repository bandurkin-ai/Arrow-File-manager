//! Одно ежедневное расписание на пользователя. Проверяем часы и после выхода из сна.
use chrono::{Local, NaiveDate, NaiveDateTime, Timelike};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant};
use strela_core::backup::{last_recorded_success, snapshot, stale_stages, validate};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Schedule {
    pub enabled: bool,
    pub source: String,
    pub destination: String,
    pub hour: u8,
    pub minute: u8,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            enabled: false,
            source: String::new(),
            destination: String::new(),
            hour: 18,
            minute: 0,
        }
    }
}

impl Schedule {
    fn due(&self, now: NaiveDateTime, attempted: Option<NaiveDate>) -> bool {
        self.enabled
            && attempted != Some(now.date())
            && (now.hour(), now.minute()) >= (self.hour.into(), self.minute.into())
    }

    fn check(&self) -> io::Result<()> {
        if self.hour > 23 || self.minute > 59 {
            return Err(io::Error::other("Неверное время запуска"));
        }
        if self.enabled && (!Path::new(&self.source).is_absolute() || !Path::new(&self.destination).is_absolute()) {
            return Err(io::Error::other("Укажите полные пути к двум папкам"));
        }
        Ok(())
    }

    fn read(path: &Path) -> io::Result<Self> {
        let bytes = match std::fs::read(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            r => r?,
        };
        let schedule: Self = serde_json::from_slice(&bytes)?;
        schedule.check()?;
        Ok(schedule)
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        self.check()?;
        if self.enabled {
            validate(Path::new(&self.source), Path::new(&self.destination))?;
        }
        let dir = path.parent().ok_or_else(|| io::Error::other("Нет папки настроек"))?;
        std::fs::create_dir_all(dir)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut temp, self)?;
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        Ok(())
    }
}

struct Running {
    cancel: Arc<AtomicBool>,
    result: mpsc::Receiver<io::Result<PathBuf>>,
}

fn retry_delay(error: &io::Error, attempts: u8) -> Option<Duration> {
    if attempts >= 5 {
        return None;
    }
    match error.kind() {
        io::ErrorKind::WouldBlock
        | io::ErrorKind::NotFound
        | io::ErrorKind::PermissionDenied
        | io::ErrorKind::TimedOut
        | io::ErrorKind::WriteZero
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::NotConnected
        | io::ErrorKind::StorageFull
        | io::ErrorKind::Other => Some(Duration::from_secs(30 * (1u64 << attempts))),
        _ => None,
    }
}

type SettingsResult = io::Result<(Schedule, Option<(Option<PathBuf>, usize)>)>;

#[derive(Default)]
pub struct Scheduler {
    schedule: Schedule,
    attempted: Option<NaiveDate>,
    running: Option<Running>,
    next: Option<Instant>,
    pub status: String,
    settings: Option<mpsc::Receiver<SettingsResult>>,
    pub saving: bool,
    pub loaded: bool,
    retries: u8,
    retry_at: Option<Instant>,
    retry_day: Option<NaiveDate>,
    last_success: Option<PathBuf>,
    stages: usize,
}

fn config() -> io::Result<PathBuf> {
    strela_core::journal::data_dir()
        .map(|p| p.join("backup.json"))
        .ok_or_else(|| io::Error::other("Нет папки настроек"))
}

impl Scheduler {
    pub fn draft(&mut self, source: &Path, destination: &Path) -> Schedule {
        let mut s = self.schedule.clone();
        if s.source.is_empty() {
            s.source = source.display().to_string();
        }
        if s.destination.is_empty() {
            s.destination = destination.display().to_string();
        }
        s
    }

    // Диски и папка настроек могут быть недоступны. Не ждём их в потоке окна.
    pub fn settings_io(&mut self, ctx: &egui::Context, update: Option<Schedule>) -> io::Result<()> {
        if self.running() || self.saving {
            return Err(io::Error::other("Дождитесь завершения текущей операции"));
        }
        let saving = update.is_some();
        let inspect_history = !self.loaded || saving;
        let previous_schedule = self.schedule.clone();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("backup-settings".into())
            .spawn(move || {
                let result = config().and_then(|path| {
                    if let Some(s) = update {
                        s.save(&path)?;
                    }
                    let schedule = Schedule::read(&path)?;
                    let history = if schedule.enabled
                        && (inspect_history || schedule != previous_schedule)
                        && !schedule.source.is_empty()
                        && !schedule.destination.is_empty()
                    {
                        let last = last_recorded_success(Path::new(&schedule.source), Path::new(&schedule.destination))
                            .ok()
                            .flatten();
                        let stages = stale_stages(Path::new(&schedule.destination))
                            .map(|s| s.len())
                            .unwrap_or(0);
                        Some((last, stages))
                    } else {
                        None
                    };
                    Ok((schedule, history))
                });
                let _ = tx.send(result);
                ctx.request_repaint();
            })?;
        self.settings = Some(rx);
        self.saving = saving;
        if saving {
            self.status = "Проверяю папки и сохраняю расписание…".into();
        }
        Ok(())
    }

    fn apply(&mut self, s: Schedule) {
        if self.schedule != s {
            self.schedule = s;
            self.attempted = None;
            self.retries = 0;
            self.retry_at = None;
            self.retry_day = None;
            if !self.running() {
                self.status.clear();
            }
        }
        if self.status.is_empty() {
            self.status = if self.schedule.enabled {
                format!(
                    "Запуск каждый день в {:02}:{:02} по местному времени",
                    self.schedule.hour, self.schedule.minute
                )
            } else {
                "Расписание отключено".into()
            };
        }
    }

    fn annotate_status(&mut self) {
        if let Some(path) = &self.last_success {
            self.status
                .push_str(&format!(". Последняя успешная копия: {}", path.display()));
        }
        if self.stages > 0 {
            self.status
                .push_str(&format!(". Временных папок для проверки: {} (сохранены)", self.stages));
        }
    }

    fn schedule_retry(&mut self, error: &io::Error) -> bool {
        if let Some(delay) = retry_delay(error, self.retries) {
            self.retries += 1;
            self.retry_at = Some(Instant::now() + delay);
            self.attempted = None;
            self.status = format!(
                "Ошибка копирования: {error}. Повтор {}/5 через {} с",
                self.retries,
                delay.as_secs()
            );
            true
        } else {
            false
        }
    }

    pub fn running(&self) -> bool {
        self.running.is_some()
    }
    pub fn stop(&mut self) {
        if let Some(r) = &self.running {
            r.cancel.store(true, Ordering::Relaxed);
            self.status = "Остановка копирования…".into();
        }
    }

    fn start(&mut self, ctx: &egui::Context, day: NaiveDate) -> io::Result<()> {
        if self.retry_day != Some(day) {
            self.retry_day = Some(day);
            self.retries = 0;
        }
        self.retry_at = None;
        self.attempted = Some(day);
        let s = self.schedule.clone();
        let (tx, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let ctx = ctx.clone();
        std::thread::Builder::new().name("daily-backup".into()).spawn(move || {
            let r = snapshot(Path::new(&s.source), Path::new(&s.destination), &day.to_string(), &flag);
            let _ = tx.send(r);
            ctx.request_repaint();
        })?;
        self.running = Some(Running { cancel, result });
        self.status = format!("Идёт резервное копирование за {day}…");
        self.annotate_status();
        Ok(())
    }

    /// Окна используют общий файл настроек. При ошибке чтения старое задание не запускаем.
    pub fn tick(&mut self, ctx: &egui::Context) -> Option<bool> {
        if let Some(r) = &self.running {
            ctx.request_repaint_after(Duration::from_secs(1));
            let result = match r.result.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(_) => Err(io::Error::other("Поток копирования прерван")),
                Ok(result) => result,
            };
            let result = if r.cancel.load(Ordering::Relaxed) && result.is_err() {
                Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Создание резервной копии отменено",
                ))
            } else {
                result
            };
            self.running = None;
            let mut error = false;
            self.status = match result {
                Ok(p) => {
                    self.last_success = Some(p.clone());
                    self.retries = 0;
                    self.retry_at = None;
                    format!("Копия готова: {}", p.display())
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    if let Some(day) = self.retry_day {
                        self.last_success = Some(Path::new(&self.schedule.destination).join(format!("Strela-{day}")));
                    }
                    self.retries = 0;
                    self.retry_at = None;
                    self.status = "Копия за сегодня проверена".into();
                    self.annotate_status();
                    return None;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => "Копирование отменено".into(),
                Err(e) => {
                    error = true;
                    if self.schedule_retry(&e) {
                        self.status.clone()
                    } else {
                        format!("Ошибка копирования: {e}")
                    }
                }
            };
            self.annotate_status();
            return Some(error);
        }
        let Some(rx) = &self.settings else {
            if let Some(next) = self.next.filter(|t| *t > Instant::now()) {
                ctx.request_repaint_after(next.saturating_duration_since(Instant::now()));
            } else if let Err(e) = self.settings_io(ctx, None) {
                self.next = Some(Instant::now() + Duration::from_secs(30));
                self.status = format!("Ошибка запуска: {e}");
                self.loaded = true;
                ctx.request_repaint_after(Duration::from_secs(30));
                return Some(true);
            }
            return None;
        };
        let result = match rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(_) => Err(io::Error::other("Чтение настроек прервано")),
            Ok(r) => r,
        };
        self.settings = None;
        self.loaded = true;
        let saving = std::mem::take(&mut self.saving);
        let interval = Duration::from_secs(30);
        self.next = Some(Instant::now() + interval);
        ctx.request_repaint_after(interval);
        match result {
            Ok((schedule, history)) => {
                if let Some((last, stages)) = history {
                    self.last_success = last;
                    self.stages = stages;
                }
                if saving || self.status.starts_with("Ошибка чтения расписания") {
                    self.status.clear();
                }
                if saving {
                    self.attempted = None;
                }
                let old_status = self.status.clone();
                self.apply(schedule);
                if old_status != self.status {
                    self.annotate_status();
                }
            }
            Err(e) => {
                let message = if saving {
                    format!("Ошибка сохранения: {e}")
                } else {
                    format!("Ошибка чтения расписания: {e}")
                };
                if self.status == message {
                    return None;
                }
                self.status = message;
                return Some(true);
            }
        }
        let now = Local::now().naive_local();
        let retry_ready = self.retry_day != Some(now.date()) || self.retry_at.is_none_or(|t| Instant::now() >= t);
        if retry_ready && self.schedule.due(now, self.attempted) {
            if let Err(e) = self.start(ctx, now.date()) {
                if !self.schedule_retry(&e) {
                    self.status = format!("Ошибка запуска: {e}");
                }
                self.annotate_status();
                return Some(true);
            }
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retries_are_bounded_and_cancellation_is_terminal() {
        assert!(retry_delay(&io::Error::from(io::ErrorKind::WouldBlock), 0).is_some());
        assert!(retry_delay(&io::Error::from(io::ErrorKind::StorageFull), 0).is_some());
        assert!(retry_delay(&io::Error::from(io::ErrorKind::NotFound), 1).is_some());
        assert!(retry_delay(&io::Error::from(io::ErrorKind::Interrupted), 0).is_none());
        assert!(retry_delay(&io::Error::from(io::ErrorKind::WouldBlock), 5).is_none());
        assert!(retry_delay(&io::Error::from(io::ErrorKind::InvalidData), 0).is_none());
    }

    #[test]
    fn transient_result_retries_but_stop_prevents_retry() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        let ctx = egui::Context::default();
        for stopped in [false, true] {
            let (tx, rx) = mpsc::channel();
            tx.send(Err(io::Error::from(io::ErrorKind::WouldBlock))).unwrap();
            let mut scheduler = Scheduler {
                attempted: Some(day),
                retry_day: Some(day),
                running: Some(Running {
                    cancel: Arc::new(AtomicBool::new(stopped)),
                    result: rx,
                }),
                ..Default::default()
            };
            scheduler.tick(&ctx);
            assert_eq!(scheduler.retry_at.is_some(), !stopped);
            assert_eq!(scheduler.attempted, if stopped { Some(day) } else { None });
        }
    }

    #[test]
    fn due_once_daily_with_catch_up() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        let at = |h, m| day.and_hms_opt(h, m, 0).unwrap();
        let mut s = Schedule::default();
        assert!(!s.due(at(18, 0), None));
        s.enabled = true;
        assert!(!s.due(at(17, 59), None));
        assert!(s.due(at(18, 0), None));
        assert!(s.due(at(23, 59), day.pred_opt()));
        assert!(!s.due(at(23, 59), Some(day)));
        assert!(!s.due(at(1, 0), day.pred_opt()));
    }

    #[test]
    fn worker_finishes_once_and_preserves_existing_backup() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let dst = dir.path().join("dst");
        std::fs::create_dir(&src).unwrap();
        std::fs::create_dir(&dst).unwrap();
        std::fs::write(src.join("текст"), "v1").unwrap();
        let ctx = egui::Context::default();
        let day = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        let mut runner = Scheduler::default();
        runner.apply(Schedule {
            enabled: true,
            source: src.display().to_string(),
            destination: dst.display().to_string(),
            ..Default::default()
        });
        for pass in 0..2 {
            runner.start(&ctx, day).unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut outcome = None;
            while runner.running() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
                outcome = runner.tick(&ctx);
            }
            assert_eq!(outcome, if pass == 0 { Some(false) } else { None }, "{}", runner.status);
            assert_eq!(
                std::fs::read_to_string(dst.join("Strela-2026-12-13/текст")).unwrap(),
                "v1"
            );
            std::fs::write(src.join("текст"), "v2").unwrap();
        }
    }

    #[test]
    fn invalid_edit_preserves_schedule_and_disabled_paths_can_be_offline() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("source");
        let dst = dir.path().join("destination");
        std::fs::create_dir(&src).unwrap();
        std::fs::create_dir(&dst).unwrap();
        let path = dir.path().join("schedule.json");
        let mut s = Schedule {
            enabled: true,
            source: src.display().to_string(),
            destination: dst.display().to_string(),
            ..Default::default()
        };
        s.save(&path).unwrap();
        let original = s.clone();
        s.source = s.destination.clone();
        assert!(s.save(&path).is_err());
        assert_eq!(Schedule::read(&path).unwrap(), original);
        s.enabled = false;
        s.source.clear();
        s.save(&path).unwrap();
        assert_eq!(Schedule::read(&path).unwrap(), s);
    }
}
