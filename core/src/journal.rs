//! Журнал операций (текстовый файл) и незавершённые задания — для продолжения после сбоя.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::jobs::JobSpec;

/// Папка данных программы: `%APPDATA%\Strela` (или `~/.config/strela`).
pub fn data_dir() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join(if cfg!(windows) { "Strela" } else { "strela" }))
}

/// Незавершённое задание на диске.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pending {
    /// Уникален в пределах файла.
    pub key: u64,
    pub title: String,
    pub spec: JobSpec,
}

/// Файл `pending.json` и `journal.log` в папке данных.
pub struct Store {
    dir: PathBuf,
    lock: Mutex<()>,
    /// Номер слота этого окна. Каждое запущенное окно держит свой слот (`instance-N.lock`) и свой
    /// список незавершённых заданий: второе окно не видит и не продолжает задания первого.
    slot: usize,
    _owner: Option<fs::File>,
}

/// Сколько окон одновременно ведут свои списки незавершённых заданий.
const SLOTS: usize = 16;

/// Журнал не растёт бесконечно: при превышении остаётся последняя половина.
const MAX_LOG: u64 = 2 << 20;

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&dir);
        let mut owner = None;
        let mut slot = SLOTS;
        for k in 0..SLOTS {
            let Ok(f) = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(dir.join(format!("instance-{k}.lock")))
            else {
                continue;
            };
            if f.try_lock().is_ok() {
                owner = Some(f);
                slot = k;
                break;
            }
        }
        Self {
            dir,
            lock: Mutex::new(()),
            slot,
            _owner: owner,
        }
    }

    /// Слот не достался (открыто слишком много окон) — список заданий не ведётся.
    fn enabled(&self) -> bool {
        self.slot < SLOTS
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn log_path(&self) -> PathBuf {
        self.dir.join("journal.log")
    }

    fn pending_path(&self) -> PathBuf {
        if self.slot == 0 {
            self.dir.join("pending.json")
        } else {
            self.dir.join(format!("pending-{}.json", self.slot))
        }
    }

    pub fn pending(&self) -> Vec<Pending> {
        let _g = self.lock.lock().unwrap();
        self.read_pending()
    }

    fn read_pending(&self) -> Vec<Pending> {
        if !self.enabled() {
            return Vec::new();
        }
        let Ok(bytes) = fs::read(self.pending_path()) else {
            return Vec::new();
        };
        match serde_json::from_slice(&bytes) {
            Ok(list) => list,
            Err(_) => {
                // Испорченный файл не затираем: откладываем для разбора.
                let mut bad = self.pending_path().into_os_string();
                bad.push(".bad");
                let _ = fs::rename(self.pending_path(), bad);
                Vec::new()
            }
        }
    }

    fn write_pending(&self, list: &[Pending]) {
        if !self.enabled() {
            return;
        }
        let _ = fs::create_dir_all(&self.dir);
        if list.is_empty() {
            let _ = fs::remove_file(self.pending_path());
            return;
        }
        // Пишем во временный файл и переименовываем: при сбое старый список не портится.
        let mut tmp = self.pending_path().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        if let Ok(b) = serde_json::to_vec_pretty(list) {
            if fs::write(&tmp, b).is_ok() {
                let _ = fs::rename(&tmp, self.pending_path());
            }
        }
    }

    /// Запомнить (или обновить) незавершённое задание.
    pub fn save(&self, p: Pending) {
        let _g = self.lock.lock().unwrap();
        let mut list = self.read_pending();
        list.retain(|x| x.key != p.key);
        list.push(p);
        self.write_pending(&list);
    }

    pub fn remove(&self, key: u64) {
        let _g = self.lock.lock().unwrap();
        let mut list = self.read_pending();
        let before = list.len();
        list.retain(|x| x.key != key);
        if list.len() != before {
            self.write_pending(&list);
        }
    }

    pub fn clear(&self) {
        let _g = self.lock.lock().unwrap();
        self.write_pending(&[]);
    }

    /// Дописать строки в журнал операций.
    pub fn log(&self, lines: &[String]) {
        let _g = self.lock.lock().unwrap();
        let _ = fs::create_dir_all(&self.dir);
        let path = self.log_path();
        if fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG) {
            if let Ok(text) = fs::read_to_string(&path) {
                let cut = text.floor_char_boundary(text.len() / 2);
                let start = text[cut..].find('\n').map_or(text.len(), |i| cut + i + 1);
                let _ = fs::write(&path, &text[start..]);
            }
        }
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
            for l in lines {
                let _ = f.write_all(l.as_bytes());
                let _ = f.write_all(b"\n");
            }
        }
    }

    /// Последние `n` строк журнала.
    pub fn log_tail(&self, n: usize) -> Vec<String> {
        let text = fs::read_to_string(self.log_path()).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(n)..]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }
}

/// Текущее местное время строкой «2026-12-09 07:16:01».
pub fn now_stamp() -> String {
    let now = std::time::SystemTime::now();
    let secs = now
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
        + crate::util::local_offset();
    let (y, m, d) = crate::util::civil_from_days(secs.div_euclid(86_400));
    let s = secs.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        s / 3600,
        s % 3600 / 60,
        s % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{CopyOptions, JobKind};

    #[test]
    fn rotates_utf8_log_when_midpoint_splits_a_character() {
        let t = tempfile::tempdir().unwrap();
        let s = Store::new(t.path().into());
        let mut body = "я".repeat(MAX_LOG as usize / 2 + 1);
        body.push_str("\nabc\n");
        assert!(!body.is_char_boundary(body.len() / 2));
        fs::write(s.log_path(), body).unwrap();
        s.log(&["новая запись".into()]);
        assert_eq!(s.log_tail(2), ["abc", "новая запись"]);
    }

    #[test]
    fn pending_survive_and_log_appends() {
        let t = tempfile::tempdir().unwrap();
        let s = Store::new(t.path().join("data"));
        assert!(s.pending().is_empty());
        let spec = JobSpec::new(
            JobKind::Copy,
            vec!["a".into()],
            Some("b".into()),
            CopyOptions::default(),
        );
        s.save(Pending {
            key: 1,
            title: "x".into(),
            spec: spec.clone(),
        });
        s.save(Pending {
            key: 2,
            title: "y".into(),
            spec,
        });
        // Второе окно при живом первом не видит его задания.
        let second = Store::new(t.path().join("data"));
        assert!(second.pending().is_empty());
        drop(second);
        drop(s);
        // После «сбоя» первого окна следующее окно получает его слот и его задания.
        let again = Store::new(t.path().join("data"));
        assert_eq!(again.pending().len(), 2);
        again.remove(1);
        assert_eq!(again.pending().iter().map(|p| p.key).collect::<Vec<_>>(), [2]);
        let s = again;
        s.log(&["one".into(), "two".into()]);
        s.log(&["three".into()]);
        assert_eq!(s.log_tail(2), ["two", "three"]);
        assert_eq!(now_stamp().len(), 19);
    }
}
