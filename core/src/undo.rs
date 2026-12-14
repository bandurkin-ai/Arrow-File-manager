//! Отмена (Ctrl+Z): переименование, перемещение, копирование, удаление в корзину.

use std::path::{Path, PathBuf};
use std::{io, time::SystemTime};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileVersion {
    pub id: (u64, u64),
    pub directory: bool,
    size: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
}

impl FileVersion {
    pub fn read(path: &Path) -> io::Result<Self> {
        let md = path.symlink_metadata()?;
        if !(md.is_file() || md.is_dir()) {
            return Err(io::Error::other("Объект не является файлом или каталогом"));
        }
        #[cfg(windows)]
        if std::os::windows::fs::MetadataExt::file_attributes(&md) & 0x400 != 0 {
            return Err(io::Error::other("Точка повторной обработки"));
        }
        let id = crate::sys::file_id(path)
            .ok_or_else(|| io::Error::other("Недоступен идентификатор файла"))?
            .0;
        Ok(Self {
            id,
            directory: md.is_dir(),
            size: md.len(),
            modified: md.modified()?,
            created: md.created().ok(),
        })
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Guards {
    pub files: Vec<FileVersion>,
    pub created_dirs: Vec<(PathBuf, (u64, u64))>,
    pub removed_dirs: Vec<PathBuf>,
}

impl Guards {
    pub fn check(&self, i: usize, path: &Path) -> io::Result<()> {
        if self
            .files
            .get(i)
            .is_some_and(|v| FileVersion::read(path).as_ref().ok() == Some(v))
        {
            return Ok(());
        }
        Err(io::Error::other(format!(
            "Объект изменился или недоступен. Отмена остановлена: {}",
            path.display()
        )))
    }
}

/// Что можно откатить. Пары — (где сейчас, где было).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoOp {
    Rename(Vec<(PathBuf, PathBuf)>),
    /// Отмена — перенести обратно (на том же диске мгновенно, иначе копированием).
    Move(Vec<(PathBuf, PathBuf)>),
    /// Созданные копии: отмена — убрать их в корзину.
    Copy(Vec<PathBuf>),
    /// Удалённое в корзину: отмена — восстановить.
    Trash(Vec<PathBuf>),
    /// Новая папка или файл: отмена — убрать в корзину.
    Create(PathBuf),
}

#[derive(Clone, Debug)]
pub struct UndoEntry {
    pub title: String,
    pub op: UndoOp,
    pub(crate) guards: Guards,
}

/// Стек отмены: последние 50 действий.
#[derive(Default)]
pub struct UndoStack {
    entries: Vec<UndoEntry>,
}

impl UndoStack {
    const MAX: usize = 50;

    pub fn push(&mut self, title: impl Into<String>, op: UndoOp) {
        self.push_checked(title.into(), op, Guards::default());
    }

    pub(crate) fn push_checked(&mut self, title: String, op: UndoOp, guards: Guards) {
        let empty = match &op {
            UndoOp::Rename(v) | UndoOp::Move(v) => v.is_empty(),
            UndoOp::Copy(v) | UndoOp::Trash(v) => v.is_empty(),
            UndoOp::Create(_) => false,
        };
        if empty && guards.created_dirs.is_empty() && guards.removed_dirs.is_empty() {
            return;
        }
        self.entries.push(UndoEntry { title, op, guards });
        if self.entries.len() > Self::MAX {
            self.entries.remove(0);
        }
    }

    pub fn pop(&mut self) -> Option<UndoEntry> {
        self.entries.pop()
    }

    pub fn last(&self) -> Option<&UndoEntry> {
        self.entries.last()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Отмена переименования: имена возвращаются; при сбое уже сделанное откатывается.
pub fn undo_rename(pairs: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    crate::rename::rename_pairs(pairs).map(|_| ())
}

/// Восстановить из Корзины Windows. Возвращает, сколько восстановлено.
pub fn restore_from_trash(paths: &[PathBuf]) -> Result<usize, String> {
    #[cfg(windows)]
    {
        use std::collections::HashMap;
        let items = trash::os_limited::list().map_err(|e| e.to_string())?;
        let want: std::collections::HashSet<String> =
            paths.iter().map(|p| p.to_string_lossy().to_lowercase()).collect();
        // Если в корзине несколько одноимённых — берём удалённый последним.
        let mut best: HashMap<String, trash::TrashItem> = HashMap::new();
        for it in items {
            let key = it.original_path().to_string_lossy().to_lowercase();
            if !want.contains(&key) {
                continue;
            }
            match best.get(&key) {
                Some(b) if b.time_deleted >= it.time_deleted => {}
                _ => {
                    best.insert(key, it);
                }
            }
        }
        let n = best.len();
        if n == 0 {
            return Err("в Корзине этих файлов уже нет".into());
        }
        if let Some(p) = best.values().map(|i| i.original_path()).find(|p| p.exists()) {
            return Err(format!("на месте уже есть {}", p.display()));
        }
        trash::os_limited::restore_all(best.into_values()).map_err(|e| e.to_string())?;
        Ok(n)
    }
    #[cfg(not(windows))]
    {
        let _ = paths;
        Err("восстановление из корзины доступно только в Windows".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_keeps_last_fifty_and_skips_empty() {
        let mut s = UndoStack::default();
        s.push("пусто", UndoOp::Copy(vec![]));
        assert!(s.is_empty());
        for i in 0..60 {
            s.push(format!("{i}"), UndoOp::Create(PathBuf::from(format!("{i}"))));
        }
        assert_eq!(s.len(), 50);
        assert_eq!(s.pop().unwrap().title, "59");
    }

    #[test]
    fn rename_is_undone() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a.txt"), t.path().join("b.txt"));
        std::fs::write(&b, b"x").unwrap();
        undo_rename(&[(b.clone(), a.clone())]).unwrap();
        assert!(a.exists() && !b.exists());
    }
}
