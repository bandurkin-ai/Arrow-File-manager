//! Фоновая проверка назначения для копирования и перемещения.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use egui::Context;
use strela_core::CopyOptions;

use super::disks_line;

const DEBOUNCE: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TransferCheckResult {
    pub generation: u64,
    pub destination: String,
    pub conflicts: Option<usize>,
    pub disks: String,
    pub destination_is_dir: bool,
}

struct Request {
    generation: u64,
    destination: String,
    options: CopyOptions,
}

enum Message {
    Check(Request),
    Stop,
}

/// Один диспетчер на диалог. Пока путь меняется, обрабатываем только последний запрос.
/// Зависший системный вызов ограничиваем по времени для всей партии, а не каждого имени.
pub(super) struct TransferChecks {
    sender: mpsc::Sender<Message>,
    latest: Arc<AtomicU64>,
    result: Arc<Mutex<Option<TransferCheckResult>>>,
    generation: u64,
}

impl TransferChecks {
    pub fn new(ctx: &Context, sources: Arc<Vec<PathBuf>>) -> Self {
        let (sender, receiver) = mpsc::channel();
        let latest = Arc::new(AtomicU64::new(0));
        let result = Arc::new(Mutex::new(None));
        let worker_latest = latest.clone();
        let worker_result = result.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || worker(receiver, worker_latest, worker_result, sources, ctx));
        Self {
            sender,
            latest,
            result,
            generation: 0,
        }
    }

    pub fn request(&mut self, destination: &str, options: &CopyOptions) {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.latest.store(self.generation, Ordering::Release);
        let request = Request {
            generation: self.generation,
            destination: destination.to_owned(),
            options: options.clone(),
        };
        let _ = self.sender.send(Message::Check(request));
    }

    pub fn current_result(&self) -> Option<TransferCheckResult> {
        let result = self.result.lock().unwrap().clone()?;
        (result.generation == self.generation).then_some(result)
    }
}

impl Drop for TransferChecks {
    fn drop(&mut self) {
        self.latest.store(u64::MAX, Ordering::Release);
        let _ = self.sender.send(Message::Stop);
    }
}

fn worker(
    receiver: mpsc::Receiver<Message>,
    latest: Arc<AtomicU64>,
    result: Arc<Mutex<Option<TransferCheckResult>>>,
    sources: Arc<Vec<PathBuf>>,
    ctx: Context,
) {
    while let Ok(message) = receiver.recv() {
        let Message::Check(mut request) = message else { break };
        // Не обращаемся к диску, пока пользователь печатает.
        loop {
            match receiver.recv_timeout(DEBOUNCE) {
                Ok(Message::Check(newer)) => request = newer,
                Ok(Message::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => break,
            }
        }
        if latest.load(Ordering::Acquire) != request.generation {
            continue;
        }
        let destination = PathBuf::from(request.destination.trim().trim_matches('"'));
        let destination_is_dir = super::dir_ok(&destination);
        if latest.load(Ordering::Acquire) != request.generation {
            continue;
        }
        let (conflicts, disks) = if destination_is_dir {
            // Медленное перечисление конфликтов не должно блокировать доступ к самому тому.
            // При тайм-ауте оставляем подсказку неопределённой. Ядро проверит имена при записи.
            let key = format!("transfer-hints:{}", strela_core::guard::volume_key(&destination));
            let batch_sources = Arc::clone(&sources);
            let generation = request.generation;
            let active = Arc::clone(&latest);
            strela_core::guard::run(&key, super::PROBE, move || {
                let count = conflict_count(&batch_sources, &destination, &active, generation);
                let disks = if active.load(Ordering::Acquire) == generation {
                    disks_line(&batch_sources, &destination, &request.options)
                } else {
                    String::new()
                };
                (count, disks)
            })
            .unwrap_or_default()
        } else {
            (None, String::new())
        };
        if latest.load(Ordering::Acquire) == request.generation {
            *result.lock().unwrap() = Some(TransferCheckResult {
                generation: request.generation,
                destination: request.destination,
                conflicts,
                disks,
                destination_is_dir,
            });
            ctx.request_repaint();
        }
    }
}

fn conflict_count(sources: &[PathBuf], destination: &Path, latest: &AtomicU64, generation: u64) -> Option<usize> {
    if latest.load(Ordering::Acquire) != generation {
        return None;
    }
    let started = std::time::Instant::now();
    let mut conflicts = 0;
    for source in sources {
        if latest.load(Ordering::Acquire) != generation || started.elapsed() >= super::PROBE {
            return None;
        }
        let Some(name) = source.file_name() else { continue };
        match destination.join(name).try_exists() {
            Ok(true) => conflicts += 1,
            Ok(false) => {}
            Err(_) => return None,
        }
    }
    if latest.load(Ordering::Acquire) != generation {
        return None;
    }
    Some(conflicts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflict_count_checks_all_source_names_as_a_batch() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(root.join("present.txt"), b"x").unwrap();
        let sources = [
            PathBuf::from("/source/present.txt"),
            PathBuf::from("/source/missing.txt"),
        ];
        assert_eq!(conflict_count(&sources, &root, &AtomicU64::new(1), 1), Some(1));
    }

    #[test]
    fn older_result_is_not_used_after_a_destination_change() {
        let (sender, _receiver) = mpsc::channel();
        let checks = TransferChecks {
            sender,
            latest: Arc::new(AtomicU64::new(2)),
            result: Arc::new(Mutex::new(Some(TransferCheckResult {
                generation: 1,
                destination: "old destination".into(),
                conflicts: Some(3),
                disks: "".into(),
                destination_is_dir: true,
            }))),
            generation: 2,
        };
        assert!(checks.current_result().is_none());
    }

    #[test]
    fn edits_are_coalesced_and_only_the_latest_result_is_shown() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().to_string_lossy().into_owned();
        std::fs::write(temp.path().join("match.txt"), b"test").unwrap();
        let mut checks = TransferChecks::new(&Context::default(), Arc::new(vec!["match.txt".into()]));
        checks.request("unrelated", &CopyOptions::default());
        checks.request(&path, &CopyOptions::default());
        let until = std::time::Instant::now() + Duration::from_secs(6);
        let result = loop {
            if let Some(result) = checks.current_result() {
                break result;
            }
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(result.destination, path);
        assert_eq!(result.conflicts, Some(1));
        assert!(result.destination_is_dir);
    }

    #[test]
    fn fast_confirm_sees_pending_check_without_waiting_on_io() {
        let ctx = Context::default();
        let mut checks = TransferChecks::new(&ctx, Arc::default());
        checks.request("/not-yet-checked", &CopyOptions::default());
        // The confirm path reads this state and returns to the UI while the worker
        // performs the debounced filesystem checks.
        assert!(checks.current_result().is_none());
    }
}
