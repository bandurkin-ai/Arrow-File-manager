//! Подсчёт размера папок в фоне (как по пробелу в Total Commander).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirSize {
    pub bytes: u64,
    pub files: u64,
    /// Вложенные папки (сама папка не считается).
    pub dirs: u64,
}

/// Размер содержимого папки. По ссылкам и точкам соединения не ходит.
/// `progress` получает промежуточный итог несколько раз в секунду.
/// `None` — подсчёт отменён.
pub fn dir_size(root: &Path, cancel: &AtomicBool, mut progress: impl FnMut(DirSize)) -> Option<DirSize> {
    let mut total = DirSize::default();
    let mut stack = vec![root.to_path_buf()];
    let mut last = Instant::now();
    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        // Недоступные папки пропускаем: считаем то, что видно.
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for item in rd.flatten() {
            let Ok(ft) = item.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                total.dirs += 1;
                stack.push(item.path());
            } else {
                total.files += 1;
                // На Windows метаданные приходят вместе с элементом каталога — без лишних обращений к диску.
                total.bytes += item.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
        if last.elapsed() >= Duration::from_millis(120) {
            last = Instant::now();
            progress(total);
        }
    }
    Some(total)
}

/// Сообщение очереди: промежуточный (`done == false`) или окончательный размер.
#[derive(Clone, Debug)]
pub struct SizeUpdate {
    pub path: PathBuf,
    pub size: DirSize,
    pub done: bool,
}

/// Очередь подсчёта: папки считаются по одной в фоновом потоке.
/// При уничтожении очереди незаконченный подсчёт отменяется.
pub struct SizeQueue {
    tx: Sender<PathBuf>,
    rx: Receiver<SizeUpdate>,
    cancel: Arc<AtomicBool>,
    pending: Arc<AtomicUsize>,
}

impl SizeQueue {
    /// `notify` вызывается из фонового потока, когда есть что забрать через [`Self::poll`].
    pub fn new(notify: impl Fn() + Send + 'static) -> Self {
        let (tx, jobs) = mpsc::channel::<PathBuf>();
        let (out, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let pending = Arc::new(AtomicUsize::new(0));
        let (c, p) = (cancel.clone(), pending.clone());
        thread::Builder::new()
            .name("dir-size".into())
            .spawn(move || {
                for path in jobs {
                    let size = dir_size(&path, &c, |size| {
                        let _ = out.send(SizeUpdate {
                            path: path.clone(),
                            size,
                            done: false,
                        });
                        notify();
                    });
                    // Сначала результат, потом счётчик: увидев pending == 0, читатель уже может забрать итог.
                    let sent = size.is_some_and(|size| out.send(SizeUpdate { path, size, done: true }).is_ok());
                    p.fetch_sub(1, Ordering::Relaxed);
                    if !sent {
                        return;
                    }
                    notify();
                }
            })
            .expect("spawn dir-size thread");
        Self {
            tx,
            rx,
            cancel,
            pending,
        }
    }

    pub fn request(&mut self, path: PathBuf) {
        self.pending.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send(path);
    }

    /// Сколько папок ещё не досчитано.
    pub fn pending(&self) -> usize {
        self.pending.load(Ordering::Relaxed)
    }

    pub fn poll(&mut self) -> Vec<SizeUpdate> {
        self.rx.try_iter().collect()
    }
}

impl Drop for SizeQueue {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    fn tree(root: &Path) {
        fs::create_dir_all(root.join("a/b/c")).unwrap();
        fs::write(root.join("a/x.bin"), vec![0u8; 1000]).unwrap();
        fs::write(root.join("a/b/y.bin"), vec![0u8; 20_000]).unwrap();
        fs::write(root.join("a/b/c/z.bin"), vec![0u8; 300_000]).unwrap();
    }

    #[test]
    fn sums_nested_files_and_counts_items() {
        let t = tempfile::tempdir().unwrap();
        tree(t.path());
        let s = dir_size(&t.path().join("a"), &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(
            s,
            DirSize {
                bytes: 321_000,
                files: 3,
                dirs: 2
            }
        );
    }

    #[test]
    fn cancelled_walk_returns_none() {
        let t = tempfile::tempdir().unwrap();
        tree(t.path());
        assert_eq!(dir_size(t.path(), &AtomicBool::new(true), |_| {}), None);
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_symlinks() {
        let t = tempfile::tempdir().unwrap();
        tree(t.path());
        // Ссылка на родителя: при обходе по ссылкам получился бы бесконечный цикл.
        std::os::unix::fs::symlink(t.path().join("a"), t.path().join("a/b/loop")).unwrap();
        let s = dir_size(&t.path().join("a"), &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(s.bytes, 321_000);
    }

    #[test]
    fn queue_reports_final_size_for_each_request() {
        let t = tempfile::tempdir().unwrap();
        tree(t.path());
        let mut q = SizeQueue::new(|| {});
        q.request(t.path().join("a"));
        q.request(t.path().join("a/b"));
        assert_eq!(q.pending(), 2);
        let mut done = Vec::new();
        for _ in 0..500 {
            let idle = q.pending() == 0;
            done.extend(q.poll().into_iter().filter(|u| u.done));
            if idle {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        done.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(done.len(), 2);
        assert_eq!(done[0].size.bytes, 321_000);
        assert_eq!(done[1].size.bytes, 320_000);
    }
}
