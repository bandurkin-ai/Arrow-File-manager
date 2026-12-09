//! Защита окна от зависших путей. Обращение к недоступному сетевому диску или серверу на Windows
//! может блокироваться на десятки секунд, а окно при этом не должно замирать.
//!
//! Блокирующий вызов выполняется в отдельном потоке, и ему даётся ограниченное время. Если время
//! вышло, путь («том») на какое-то время считается зависшим: следующие обращения к нему сразу
//! получают отказ, а не копят зависшие потоки и не мучают окно новыми ожиданиями.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Сколько путь считается зависшим после тайм-аута.
const COOLDOWN: Duration = Duration::from_secs(20);

static HUNG: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

/// Ключ тома: `C:`, `\\сервер\ресурс` или `/` — по нему копится «зависший» статус.
pub fn volume_key(p: &Path) -> String {
    use std::path::Component;
    match p.components().next() {
        Some(Component::Prefix(x)) => x.as_os_str().to_string_lossy().to_lowercase(),
        _ => "/".to_string(),
    }
}

/// Тайм-аут недавно истёк для этого тома?
pub fn is_hung(key: &str) -> bool {
    let mut g = HUNG.lock().unwrap();
    let Some(map) = g.as_mut() else { return false };
    match map.get(key) {
        Some(t) if t.elapsed() < COOLDOWN => true,
        Some(_) => {
            map.remove(key);
            false
        }
        None => false,
    }
}

/// Пометить том зависшим (например, когда пользователь отменил долгую загрузку).
pub fn report_hung(key: &str) {
    mark(key, true);
}

fn mark(key: &str, hung: bool) {
    let mut g = HUNG.lock().unwrap();
    let map = g.get_or_insert_with(HashMap::new);
    if hung {
        map.insert(key.to_string(), Instant::now());
    } else {
        map.remove(key);
    }
}

/// Выполняет `f` не дольше `limit`. `None` — не успел (поток остаётся доживать в фоне) либо том
/// недавно уже не отвечал.
pub fn run<T: Send + 'static>(key: &str, limit: Duration, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    if is_hung(key) {
        return None;
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    match rx.recv_timeout(limit) {
        Ok(v) => {
            mark(key, false);
            Some(v)
        }
        Err(_) => {
            mark(key, true);
            None
        }
    }
}

/// Папка ли это. `None` — путь не отвечает.
pub fn is_dir(p: &Path, limit: Duration) -> Option<bool> {
    let q = p.to_path_buf();
    run(&volume_key(p), limit, move || q.is_dir())
}

/// Есть ли такой путь. `None` — не отвечает.
pub fn exists(p: &Path, limit: Duration) -> Option<bool> {
    let q = p.to_path_buf();
    run(&volume_key(p), limit, move || q.exists())
}

/// Проверяет много папок сразу, одним общим ожиданием. Не ответившие считаются отсутствующими.
pub fn dirs_exist(paths: &[PathBuf], limit: Duration) -> Vec<bool> {
    let (tx, rx) = mpsc::channel();
    let mut asked = 0;
    let mut out = vec![false; paths.len()];
    for (i, p) in paths.iter().enumerate() {
        if is_hung(&volume_key(p)) {
            continue;
        }
        let (tx, q) = (tx.clone(), p.clone());
        std::thread::spawn(move || {
            let _ = tx.send((i, q.is_dir()));
        });
        asked += 1;
    }
    drop(tx);
    let end = Instant::now() + limit;
    let mut answered = vec![false; paths.len()];
    for _ in 0..asked {
        let left = end.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok((i, ok)) => {
                out[i] = ok;
                answered[i] = true;
                mark(&volume_key(&paths[i]), false);
            }
            Err(_) => break,
        }
    }
    for (i, p) in paths.iter().enumerate() {
        if !answered[i] && !is_hung(&volume_key(p)) {
            mark(&volume_key(p), true);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_call_returns_and_slow_one_times_out_then_is_refused_quickly() {
        let key = "test-volume-a";
        assert_eq!(run(key, Duration::from_secs(1), || 7), Some(7));
        let t = Instant::now();
        let r = run(key, Duration::from_millis(60), || {
            std::thread::sleep(Duration::from_millis(600));
            1
        });
        assert_eq!(r, None);
        assert!(t.elapsed() < Duration::from_millis(400));
        // Том помечен зависшим: следующий вызов даже не стартует.
        let t = Instant::now();
        assert_eq!(run(key, Duration::from_secs(5), || 2), None);
        assert!(t.elapsed() < Duration::from_millis(50));
        assert!(is_hung(key));
        // Другие тома не затронуты.
        assert_eq!(run("test-volume-b", Duration::from_secs(1), || 3), Some(3));
    }

    #[test]
    fn real_paths_are_answered() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(is_dir(t.path(), Duration::from_secs(2)), Some(true));
        assert_eq!(exists(&t.path().join("нет"), Duration::from_secs(2)), Some(false));
        let v = dirs_exist(&[t.path().to_path_buf(), t.path().join("нет")], Duration::from_secs(2));
        assert_eq!(v, [true, false]);
    }
}
