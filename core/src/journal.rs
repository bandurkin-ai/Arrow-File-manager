//! Журнал операций (текстовый файл) и незавершённые задания — для продолжения после сбоя.

use std::fs;
use std::io::{self, Write};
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

    pub(crate) fn pending_path(&self) -> PathBuf {
        if self.slot == 0 {
            self.dir.join("pending.json")
        } else {
            self.dir.join(format!("pending-{}.json", self.slot))
        }
    }

    pub fn pending(&self) -> Vec<Pending> {
        self.pending_result().unwrap_or_default()
    }

    /// Read failures must not be treated as an empty journal by mutations.
    pub fn pending_result(&self) -> io::Result<Vec<Pending>> {
        let _g = self.lock.lock().unwrap();
        self.read_pending()
    }

    fn read_pending(&self) -> io::Result<Vec<Pending>> {
        if !self.enabled() {
            return Err(io::Error::other("Не удалось открыть слот журнала заданий"));
        }
        let bytes = match fs::read(self.pending_path()) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    fn write_pending(&self, list: &[Pending]) -> io::Result<()> {
        if !self.enabled() {
            return Err(io::Error::other("Не удалось открыть слот журнала заданий"));
        }
        fs::create_dir_all(&self.dir)?;
        let bytes = serde_json::to_vec_pretty(list).map_err(io::Error::other)?;
        atomic_write(&self.pending_path(), &bytes)
    }

    /// Persist a new record or replace a resumed record in one atomic update.
    pub fn replace(&self, old_key: u64, p: Pending) -> io::Result<()> {
        let _g = self.lock.lock().unwrap();
        let mut list = self.read_pending()?;
        list.retain(|x| x.key != old_key && x.key != p.key);
        list.push(p);
        self.write_pending(&list)
    }

    pub fn save(&self, p: Pending) -> io::Result<()> {
        self.replace(p.key, p)
    }

    pub fn remove(&self, key: u64) -> io::Result<()> {
        let _g = self.lock.lock().unwrap();
        let mut list = self.read_pending()?;
        let before = list.len();
        list.retain(|x| x.key != key);
        if list.len() != before {
            self.write_pending(&list)?;
        }
        Ok(())
    }

    pub fn clear(&self) -> io::Result<()> {
        let _g = self.lock.lock().unwrap();
        self.write_pending(&[])
    }

    /// Append and sync the operation journal; rotation also uses atomic replacement.
    pub fn log(&self, lines: &[String]) -> io::Result<()> {
        let _g = self.lock.lock().unwrap();
        fs::create_dir_all(&self.dir)?;
        // All window slots append to the same log; serialize rotation across processes.
        let log_owner = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.dir.join("journal.lock"))?;
        log_owner.lock()?;
        let path = self.log_path();
        if fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG) {
            let text = fs::read_to_string(&path)?;
            let cut = text.floor_char_boundary(text.len() / 2);
            let start = text[cut..].find('\n').map_or(text.len(), |i| cut + i + 1);
            atomic_write(&path, &text.as_bytes()[start..])?;
        }
        let mut f = fs::OpenOptions::new().create(true).append(true).open(&path)?;
        for line in lines {
            f.write_all(line.as_bytes())?;
            f.write_all(b"\n")?;
        }
        f.sync_all()?;
        sync_dir(&self.dir)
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

/// Sync data before atomic replacement and sync the directory entry afterwards.
fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let (mut stage, mut f) = crate::staging::LocalStage::create(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    replace_file(stage.path(), path)?;
    stage.disarm();
    sync_dir(path.parent().unwrap_or(Path::new(".")))
}

#[cfg(not(windows))]
fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

#[cfg(windows)]
fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH};
    let from: Vec<_> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<_> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(unix)]
fn sync_dir(path: &Path) -> io::Result<()> {
    fs::File::open(path)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_path: &Path) -> io::Result<()> {
    Ok(()) // Windows replacement uses MOVEFILE_WRITE_THROUGH.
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

    fn pending_item(key: u64) -> Pending {
        Pending {
            key,
            title: "test".into(),
            spec: JobSpec::new(
                JobKind::Copy,
                vec!["source".into()],
                Some("dest".into()),
                CopyOptions::default(),
            ),
        }
    }

    #[test]
    fn failed_resume_replacement_preserves_old_pending() {
        let t = tempfile::tempdir().unwrap();
        let s = Store::new(t.path().into());
        s.save(pending_item(1)).unwrap();
        // Windows keeps the store directory locked while its instance file is open.
        let path = s.pending_path();
        let backup = t.path().join("saved");
        fs::rename(&path, &backup).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(s.replace(1, pending_item(2)).is_err());
        fs::remove_dir(&path).unwrap();
        fs::rename(backup, path).unwrap();
        assert_eq!(s.pending()[0].key, 1);
    }

    #[test]
    fn malformed_pending_is_reported_and_never_overwritten() {
        let t = tempfile::tempdir().unwrap();
        let s = Store::new(t.path().into());
        fs::write(s.pending_path(), b"broken").unwrap();
        assert!(s.pending_result().is_err());
        assert!(s.save(pending_item(1)).is_err());
        assert_eq!(fs::read(s.pending_path()).unwrap(), b"broken");
    }

    #[test]
    fn log_write_errors_are_returned() {
        let t = tempfile::tempdir().unwrap();
        let s = Store::new(t.path().into());
        fs::create_dir(s.log_path()).unwrap();
        assert!(s.log(&["entry".into()]).is_err());
    }

    #[test]
    fn unavailable_slot_refuses_persistence() {
        let t = tempfile::tempdir().unwrap();
        let stores: Vec<_> = (0..SLOTS).map(|_| Store::new(t.path().into())).collect();
        let extra = Store::new(t.path().into());
        assert!(extra.save(pending_item(1)).is_err());
        drop(stores);
    }

    #[test]
    fn rotates_utf8_log_when_midpoint_splits_a_character() {
        let t = tempfile::tempdir().unwrap();
        let s = Store::new(t.path().into());
        let mut body = "я".repeat(MAX_LOG as usize / 2 + 1);
        body.push_str("\nabc\n");
        assert!(!body.is_char_boundary(body.len() / 2));
        fs::write(s.log_path(), body).unwrap();
        s.log(&["новая запись".into()]).unwrap();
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
        })
        .unwrap();
        s.save(Pending {
            key: 2,
            title: "y".into(),
            spec,
        })
        .unwrap();
        // Второе окно при живом первом не видит его задания.
        let second = Store::new(t.path().join("data"));
        assert!(second.pending().is_empty());
        drop(second);
        drop(s);
        // После «сбоя» первого окна следующее окно получает его слот и его задания.
        let again = Store::new(t.path().join("data"));
        assert_eq!(again.pending().len(), 2);
        again.remove(1).unwrap();
        assert_eq!(again.pending().iter().map(|p| p.key).collect::<Vec<_>>(), [2]);
        let s = again;
        s.log(&["one".into(), "two".into()]).unwrap();
        s.log(&["three".into()]).unwrap();
        assert_eq!(s.log_tail(2), ["two", "three"]);
        assert_eq!(now_stamp().len(), 19);
    }
}
