//! Same-volume staging for downloads and local copies. Ownership starts only
//! after the exclusive create succeeds. CopyFileExW performs its own create.
use crate::sys;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) struct LocalStage {
    path: PathBuf,
    id: Option<(u64, u64)>,
}

impl LocalStage {
    pub fn create(target: &Path) -> io::Result<(Self, File)> {
        Self::exclusive(target, |p| {
            File::options().create_new(true).write(true).read(true).open(p)
        })
    }

    pub fn exclusive<T>(target: &Path, mut create: impl FnMut(&Path) -> io::Result<T>) -> io::Result<(Self, T)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..256 {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = target.with_file_name(format!(".strela-{}-{n}.tmp", std::process::id()));
            if path == target {
                continue;
            }
            match create(&path) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
                Ok(value) => {
                    let id = sys::file_id(&path).map(|v| v.0);
                    return Ok((Self { path, id }, value));
                }
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Нет свободного временного имени",
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn disarm(&mut self) {
        self.id = None;
    }
}

impl Drop for LocalStage {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            if sys::file_id(&self.path).is_some_and(|v| v.0 == id) {
                let _ = crate::jobs::remove_file_force(&self.path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn collision_and_cleanup_never_touch_another_file() {
        let dir = tempfile::tempdir().unwrap();
        let dst = dir.path().join("target");
        let mut occupied = None;
        let (stage, file) = LocalStage::exclusive(&dst, |path| {
            if occupied.is_none() {
                fs::write(path, b"existing")?;
                occupied = Some(path.to_owned());
            }
            File::create_new(path)
        })
        .unwrap();
        drop(file);
        let temp = stage.path().to_owned();
        fs::rename(&temp, &dst).unwrap();
        fs::write(&temp, b"replacement").unwrap();
        drop(stage);
        assert_eq!(fs::read(occupied.unwrap()).unwrap(), b"existing");
        assert_eq!(fs::read(temp).unwrap(), b"replacement");
    }
    #[test]
    fn concurrent_local_stages_are_isolated() {
        let dir = tempfile::tempdir().unwrap();
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..16)
                .map(|_| s.spawn(|| LocalStage::create(&dir.path().join("same")).unwrap()))
                .collect();
            let stages: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
            assert_eq!(dir.path().read_dir().unwrap().count(), stages.len());
        });
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }
}
