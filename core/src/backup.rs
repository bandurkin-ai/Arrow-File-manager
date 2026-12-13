//! Verified, daily snapshots of local folders.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use sha2::{Digest, Sha256};

static NEXT_STAGE: AtomicU64 = AtomicU64::new(1);
const BUFFER_SIZE: usize = 256 * 1024;

/// Check that both existing roots are directories, local on Windows, and do not
/// resolve to equal or nested physical paths.
pub fn validate(source: &Path, destination: &Path) -> io::Result<()> {
    validate_root(source)?;
    validate_root(destination)?;
    let source = fs::canonicalize(source)?;
    let destination = fs::canonicalize(destination)?;
    if overlaps(&source, &destination) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Исходная папка пересекается с папкой резервных копий",
        ));
    }
    #[cfg(windows)]
    if is_remote_volume(&source) || is_remote_volume(&destination) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Ежедневная копия поддерживает только локальные папки",
        ));
    }
    Ok(())
}

/// Create a verified snapshot at `destination/Strela-YYYY-MM-DD`.
///
/// The source tree is copied into a unique sibling staging directory. A shared
/// exclusive lock prevents simultaneous runs from racing; the staged
/// directory is renamed into place only after all files have been copied and
/// checked. Existing snapshots are never replaced.
pub fn snapshot(source: &Path, destination: &Path, day: &str, cancel: &AtomicBool) -> io::Result<PathBuf> {
    validate_day(day)?;
    validate(source, destination)?;

    let source = fs::canonicalize(source)?;
    let destination = fs::canonicalize(destination)?;
    let name = format!("Strela-{day}");
    let final_path = destination.join(&name);

    if fs::symlink_metadata(&final_path).is_ok() {
        return Err(already_exists(&final_path));
    }

    let lock_path = destination.join(".strela-backup.lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(&lock_path)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Уже создаётся другая резервная копия",
            ));
        }
        Err(std::fs::TryLockError::Error(e)) => return Err(e),
    }

    // Check again after acquiring the destination lock. This also handles a snapshot
    // published by another implementation that does not use our lock file.
    if fs::symlink_metadata(&final_path).is_ok() {
        return Err(already_exists(&final_path));
    }

    let stage_path = create_stage_dir(&destination, &name)?;
    let mut stage = RemoveOnDrop::new(stage_path.clone());
    copy_directory_contents(&source, &stage_path, cancel, 0).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            io::Error::other(format!("Конфликт имён внутри копии: {e}"))
        } else {
            e
        }
    })?;
    verify_tree(&source, &stage_path, cancel)?;
    check_cancel(cancel)?;

    // The lock serializes our own publishers. Rechecking immediately before the
    // rename ensures a pre-existing empty snapshot is not mistaken for our stage.
    if fs::symlink_metadata(&final_path).is_ok() {
        return Err(already_exists(&final_path));
    }
    match fs::rename(&stage_path, &final_path) {
        Ok(()) => {
            stage.disarm();
            Ok(final_path)
        }
        Err(_e) if fs::symlink_metadata(&final_path).is_ok() => Err(already_exists(&final_path)),
        Err(e) => Err(e),
    }
}

fn validate_root(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if is_link_or_reparse(&metadata) || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Это не обычная папка: {}", path.display()),
        ));
    }
    #[cfg(windows)]
    if is_remote_volume(path) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Ежедневная копия поддерживает только локальные папки",
        ));
    }
    Ok(())
}

fn overlaps(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        let a: Vec<_> = a
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect();
        let b: Vec<_> = b
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect();
        return component_prefix(&a, &b) || component_prefix(&b, &a);
    }
    #[cfg(not(windows))]
    {
        a.starts_with(b) || b.starts_with(a)
    }
}

#[cfg(windows)]
fn component_prefix(a: &[String], b: &[String]) -> bool {
    a.len() <= b.len() && a.iter().zip(b).all(|(x, y)| x == y)
}

fn validate_day(day: &str) -> io::Result<()> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Дата должна иметь вид ГГГГ-ММ-ДД и быть корректной",
        )
    };
    if day.len() != 10 || !day.is_ascii() || day.as_bytes()[4] != b'-' || day.as_bytes()[7] != b'-' {
        return Err(invalid());
    }
    let year = day[0..4].parse::<u32>().map_err(|_| invalid())?;
    let month = day[5..7].parse::<u32>().map_err(|_| invalid())?;
    let date = day[8..10].parse::<u32>().map_err(|_| invalid())?;
    if !day
        .bytes()
        .enumerate()
        .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
    {
        return Err(invalid());
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let max_date = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return Err(invalid()),
    };
    if year == 0 || date == 0 || date > max_date {
        return Err(invalid());
    }
    Ok(())
}

fn create_stage_dir(destination: &Path, name: &str) -> io::Result<PathBuf> {
    for _ in 0..128 {
        let id = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
        let path = destination.join(format!(".{name}.tmp-{}-{id}", std::process::id()));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "Не удалось зарезервировать временную папку для копии",
    ))
}

fn copy_directory_contents(source: &Path, destination: &Path, cancel: &AtomicBool, depth: usize) -> io::Result<()> {
    if depth > 256 {
        return Err(io::Error::other("Вложенность папок превышает 256 уровней"));
    }
    check_cancel(cancel)?;
    let metadata = fs::symlink_metadata(source)?;
    reject_link_or_reparse(source, &metadata)?;
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Источник должен быть папкой",
        ));
    }
    for item in fs::read_dir(source)? {
        check_cancel(cancel)?;
        let item = item?;
        let source_path = item.path();
        let target_path = destination.join(item.file_name());
        let metadata = fs::symlink_metadata(&source_path)?;
        reject_link_or_reparse(&source_path, &metadata)?;
        if metadata.is_dir() {
            fs::create_dir(&target_path)?;
            copy_directory_contents(&source_path, &target_path, cancel, depth + 1)?;
        } else if metadata.is_file() {
            copy_file(&source_path, &target_path, cancel)?;
        } else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("Неподдерживаемый объект файловой системы: {}", source_path.display()),
            ));
        }
    }
    Ok(())
}

fn copy_file(source: &Path, destination: &Path, cancel: &AtomicBool) -> io::Result<()> {
    check_cancel(cancel)?;
    let source_metadata = fs::symlink_metadata(source)?;
    reject_link_or_reparse(source, &source_metadata)?;
    let mut input = File::open(source)?;
    if !input.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Источник не является обычным файлом",
        ));
    }
    let mut output = OpenOptions::new().write(true).create_new(true).open(destination)?;
    let mut buffer = vec![0u8; BUFFER_SIZE];
    loop {
        check_cancel(cancel)?;
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        output.write_all(&buffer[..count])?;
    }
    output.set_modified(source_metadata.modified()?)?;
    output.sync_all()?;
    Ok(())
}

fn verify_tree(source: &Path, destination: &Path, cancel: &AtomicBool) -> io::Result<()> {
    check_cancel(cancel)?;
    let source_meta = fs::symlink_metadata(source)?;
    let target_meta = fs::symlink_metadata(destination)?;
    reject_link_or_reparse(source, &source_meta)?;
    reject_link_or_reparse(destination, &target_meta)?;
    if source_meta.is_dir() != target_meta.is_dir() || source_meta.is_file() != target_meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Дерево копии не совпадает с источником",
        ));
    }
    if source_meta.is_dir() {
        let source_names = read_names(source, cancel)?;
        let target_names = read_names(destination, cancel)?;
        if source_names != target_names {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Содержимое папки копии не совпадает с источником",
            ));
        }
        for name in source_names {
            check_cancel(cancel)?;
            verify_tree(&source.join(&name), &destination.join(name), cancel)?;
        }
    } else if source_meta.is_file() {
        if hash_file(source, cancel)? != hash_file(destination, cancel)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Не удалось проверить содержимое копии: {}", source.display()),
            ));
        }
    } else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Неподдерживаемый объект файловой системы",
        ));
    }
    Ok(())
}

fn read_names(path: &Path, cancel: &AtomicBool) -> io::Result<HashSet<OsString>> {
    let mut names = HashSet::new();
    for entry in fs::read_dir(path)? {
        check_cancel(cancel)?;
        names.insert(entry?.file_name());
    }
    Ok(names)
}

fn hash_file(path: &Path, cancel: &AtomicBool) -> io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; BUFFER_SIZE];
    loop {
        check_cancel(cancel)?;
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(hash.finalize().into())
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Создание резервной копии отменено",
        ))
    } else {
        Ok(())
    }
}

fn reject_link_or_reparse(path: &Path, metadata: &fs::Metadata) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x4000 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("Копирование объектов EFS без шифрования отключено: {}", path.display()),
            ));
        }
    }
    if is_link_or_reparse(metadata) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("Ссылки и точки повторной обработки не копируются: {}", path.display()),
        ));
    }
    Ok(())
}

fn is_link_or_reparse(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink() || is_reparse(metadata)
}

#[cfg(windows)]
fn is_reparse(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse(_metadata: &fs::Metadata) -> bool {
    false
}

#[cfg(windows)]
fn is_remote_volume(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumePathNameW};
    const DRIVE_REMOTE: u32 = 4;
    const DRIVE_UNKNOWN: u32 = 0;
    const DRIVE_NO_ROOT_DIR: u32 = 1;

    let raw = path.to_string_lossy();
    if raw.starts_with("\\\\") && !raw.starts_with("\\\\?\\") || raw.starts_with("\\\\?\\UNC\\") {
        return true;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut root = vec![0u16; 1024];
    // Resolve the actual volume root first; GetDriveTypeW expects a root path.
    let resolved = unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
    if resolved == 0 {
        return true;
    }
    let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
    kind == DRIVE_REMOTE || kind == DRIVE_UNKNOWN || kind == DRIVE_NO_ROOT_DIR
}

struct RemoveOnDrop {
    path: PathBuf,
    armed: bool,
}

impl RemoveOnDrop {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn already_exists(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("Резервная копия уже существует: {}", path.display()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn nested_source_and_destination_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let destination = source.join("backups");
        fs::create_dir_all(&destination).unwrap();
        assert_eq!(
            validate(&source, &destination).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            validate(&destination, &source).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn snapshot_copies_nested_tree_and_refuses_overwrite() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let destination = temp.path().join("backups");
        fs::create_dir_all(source.join("subdir")).unwrap();
        fs::create_dir(&destination).unwrap();
        fs::write(source.join("root.txt"), b"root contents").unwrap();
        fs::write(source.join("subdir/child.txt"), b"nested contents").unwrap();

        let snapshot_path = snapshot(&source, &destination, "2026-12-13", &AtomicBool::new(false)).unwrap();
        assert_eq!(fs::read(snapshot_path.join("root.txt")).unwrap(), b"root contents");
        assert_eq!(
            fs::read(snapshot_path.join("subdir/child.txt")).unwrap(),
            b"nested contents"
        );
        assert_eq!(
            snapshot(&source, &destination, "2026-12-13", &AtomicBool::new(false))
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(snapshot_path.join("root.txt")).unwrap(), b"root contents");
    }

    #[test]
    fn cancellation_cleans_stage_and_allows_retry_on_another_day() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let destination = temp.path().join("backups");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&destination).unwrap();
        fs::write(source.join("data.bin"), vec![7u8; 1024 * 1024]).unwrap();

        let cancelled = AtomicBool::new(true);
        assert_eq!(
            snapshot(&source, &destination, "2026-12-13", &cancelled)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        assert!(fs::read_dir(&destination)
            .unwrap()
            .all(|entry| { !entry.unwrap().file_name().to_string_lossy().contains(".tmp-") }));

        let first = snapshot(&source, &destination, "2026-12-13", &AtomicBool::new(false)).unwrap();
        let second = snapshot(&source, &destination, "2026-12-14", &AtomicBool::new(false)).unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read(first.join("data.bin")).unwrap().len(), 1024 * 1024);
    }

    #[cfg(unix)]
    #[test]
    fn links_abort_before_publishing() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("data");
        let dst = t.path().join("out");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        std::os::unix::fs::symlink(&dst, src.join("link")).unwrap();
        assert_eq!(
            snapshot(&src, &dst, "2026-01-01", &AtomicBool::new(false))
                .unwrap_err()
                .kind(),
            io::ErrorKind::Unsupported
        );
        assert!(!dst.join("Strela-2026-01-01").exists());
    }

    #[test]
    fn another_window_cannot_start_while_locked() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        let dst = t.path().join("dst");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        let lock = File::create(dst.join(".strela-backup.lock")).unwrap();
        lock.try_lock().unwrap();
        assert_eq!(
            snapshot(&src, &dst, "2026-01-01", &AtomicBool::new(false))
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn rejects_invalid_calendar_dates() {
        for day in ["2026-2-01", "2026-02-29", "2025-13-01", "2025-01-00", "2025/01/01"] {
            assert_eq!(
                validate_day(day).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{day}"
            );
        }
        assert!(validate_day("2024-02-29").is_ok());
    }
}
