//! Verified, daily snapshots of local folders.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

static NEXT_STAGE: AtomicU64 = AtomicU64::new(1);
const BUFFER_SIZE: usize = 256 * 1024;
const MANIFEST: &str = ".strela-manifest.json";

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Entry {
    #[serde(with = "manifest_path")]
    path: PathBuf,
    size: u64,
    hash: Option<[u8; 32]>,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    version: u32,
    #[serde(with = "manifest_path")]
    source: PathBuf,
    day: String,
    total_bytes: u64,
    entries: Vec<Entry>,
}

// Keep readable paths where possible and preserve non-Unicode filesystem names.
mod manifest_path {
    use super::*;
    use serde::{Deserializer, Serializer};
    pub fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
        if let Some(text) = path.to_str() {
            return serializer.serialize_str(text);
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            path.as_os_str().as_bytes().serialize(serializer)
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            path.as_os_str().encode_wide().collect::<Vec<_>>().serialize(serializer)
        }
        #[cfg(not(any(unix, windows)))]
        Err(serde::ser::Error::custom("Неподдерживаемое имя файла"))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PathBuf, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Encoded {
            Text(String),
            Raw(Vec<u32>),
        }
        match Encoded::deserialize(deserializer)? {
            Encoded::Text(text) => Ok(PathBuf::from(text)),
            Encoded::Raw(raw) => {
                #[cfg(unix)]
                {
                    use std::os::unix::ffi::OsStringExt;
                    let bytes = raw
                        .into_iter()
                        .map(u8::try_from)
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(serde::de::Error::custom)?;
                    Ok(std::ffi::OsString::from_vec(bytes).into())
                }
                #[cfg(windows)]
                {
                    use std::os::windows::ffi::OsStringExt;
                    let wide = raw
                        .into_iter()
                        .map(u16::try_from)
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(serde::de::Error::custom)?;
                    Ok(std::ffi::OsString::from_wide(&wide).into())
                }
                #[cfg(not(any(unix, windows)))]
                Err(serde::de::Error::custom("Неподдерживаемое имя файла"))
            }
        }
    }
}

/// List abandoned staging candidates for review. Never deletes user data.
/// A candidate may still belong to an active worker in another process.
pub fn stale_stages(destination: &Path) -> io::Result<Vec<PathBuf>> {
    let mut stages = Vec::new();
    for entry in fs::read_dir(destination)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".Strela-") && name.contains(".tmp-") {
            let meta = fs::symlink_metadata(entry.path())?;
            if meta.is_dir() && !is_link_or_reparse(&meta) {
                stages.push(entry.path());
            }
        }
    }
    stages.sort();
    Ok(stages)
}

// Match the path returned by snapshot(), including Windows verbatim prefixes.
fn history_candidates(destination: &Path, cancel: &AtomicBool) -> io::Result<Vec<(String, PathBuf)>> {
    validate_root(destination)?;
    let destination = fs::canonicalize(destination)?;
    let mut candidates = Vec::new();
    for entry in fs::read_dir(destination)? {
        check_cancel(cancel)?;
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(day) = name.strip_prefix("Strela-") {
            if validate_day(day).is_ok() {
                candidates.push((day.to_owned(), entry.path()));
            }
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(candidates)
}

/// Find the latest fully verified snapshot belonging to this source.
pub fn last_success(source: &Path, destination: &Path, cancel: &AtomicBool) -> io::Result<Option<PathBuf>> {
    let source = fs::canonicalize(source)?;
    for (day, path) in history_candidates(destination, cancel)? {
        match verify_snapshot(&source, &path, &day, cancel) {
            Ok(()) => return Ok(Some(path)),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
            Err(_) => continue,
        }
    }
    Ok(None)
}

/// Read the latest success record without hashing snapshot contents.
/// This is historical status; a new run fully verifies an existing daily copy.
pub fn last_recorded_success(source: &Path, destination: &Path) -> io::Result<Option<PathBuf>> {
    #[derive(Deserialize)]
    struct Header {
        version: u32,
        #[serde(with = "manifest_path")]
        source: PathBuf,
        day: String,
    }
    let source = fs::canonicalize(source)?;
    for (day, path) in history_candidates(destination, &AtomicBool::new(false))? {
        if validate_root(&path).is_err() {
            continue;
        }
        let Ok(file) = open_regular(&path.join(MANIFEST)) else {
            continue;
        };
        if file.metadata()?.len() > 64 * 1024 * 1024 {
            continue;
        }
        let Ok(header) = serde_json::from_reader::<_, Header>(file) else {
            continue;
        };
        if header.version == 1 && header.source == source && header.day == day {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn invalid_manifest() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Папка копии посторонняя или повреждена; данные сохранены",
    )
}

fn verify_snapshot(source: &Path, path: &Path, day: &str, cancel: &AtomicBool) -> io::Result<()> {
    let verify = || -> io::Result<()> {
        validate_root(path)?;
        let manifest_path = path.join(MANIFEST);
        reject_link_or_reparse(&manifest_path, &fs::symlink_metadata(&manifest_path)?)?;
        let manifest: Manifest = serde_json::from_reader(open_regular(&manifest_path)?)?;
        if manifest.version != 1 || manifest.source != source || manifest.day != day {
            return Err(invalid_manifest());
        }
        let mut buffer = vec![0; BUFFER_SIZE];
        let entries = inventory(path, cancel, &mut buffer, true)?;
        let total = entries
            .iter()
            .try_fold(0u64, |sum, e| sum.checked_add(e.size))
            .ok_or_else(invalid_manifest)?;
        if manifest.entries != entries || manifest.total_bytes != total {
            return Err(invalid_manifest());
        }
        Ok(())
    };
    verify().map_err(|e| match e.kind() {
        io::ErrorKind::NotFound
        | io::ErrorKind::InvalidInput
        | io::ErrorKind::InvalidData
        | io::ErrorKind::Unsupported => invalid_manifest(),
        _ => e,
    })
}

fn inventory(root: &Path, cancel: &AtomicBool, buffer: &mut [u8], skip_manifest: bool) -> io::Result<Vec<Entry>> {
    fn walk(
        root: &Path,
        dir: &Path,
        cancel: &AtomicBool,
        buffer: &mut [u8],
        entries: &mut Vec<Entry>,
        depth: usize,
        skip: bool,
    ) -> io::Result<()> {
        if depth > 256 {
            return Err(io::Error::other("Вложенность папок превышает 256 уровней"));
        }
        let dir_meta = fs::symlink_metadata(dir)?;
        reject_link_or_reparse(dir, &dir_meta)?;
        if !dir_meta.is_dir() {
            return Err(invalid_manifest());
        }
        for item in fs::read_dir(dir)? {
            check_cancel(cancel)?;
            let path = item?.path();
            if skip && dir == root && path.file_name() == Some(std::ffi::OsStr::new(MANIFEST)) {
                continue;
            }
            let meta = fs::symlink_metadata(&path)?;
            reject_link_or_reparse(&path, &meta)?;
            let relative = path.strip_prefix(root).map_err(io::Error::other)?.to_path_buf();
            if meta.is_dir() {
                entries.push(Entry {
                    path: relative,
                    size: 0,
                    hash: None,
                });
                walk(root, &path, cancel, buffer, entries, depth + 1, skip)?;
            } else if meta.is_file() {
                entries.push(Entry {
                    path: relative,
                    size: meta.len(),
                    hash: Some(hash_file_with_buffer(&path, cancel, buffer)?),
                });
            } else {
                return Err(io::Error::new(io::ErrorKind::Unsupported, "Неподдерживаемый объект"));
            }
        }
        Ok(())
    }
    let mut entries = Vec::new();
    walk(root, root, cancel, buffer, &mut entries, 0, skip_manifest)?;
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}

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
    snapshot_inner(source, destination, day, cancel).map_err(|error| {
        // Only our typed, fully verified final-path result means daily success.
        if error.kind() == io::ErrorKind::AlreadyExists
            && !error.get_ref().is_some_and(|inner| inner.is::<VerifiedExisting>())
        {
            io::Error::other(error)
        } else {
            error
        }
    })
}

fn snapshot_inner(source: &Path, destination: &Path, day: &str, cancel: &AtomicBool) -> io::Result<PathBuf> {
    check_cancel(cancel)?;
    validate_day(day)?;
    validate(source, destination)?;

    let source = fs::canonicalize(source)?;
    let destination = fs::canonicalize(destination)?;
    let name = format!("Strela-{day}");
    let final_path = destination.join(&name);

    if fs::symlink_metadata(&final_path).is_ok() {
        verify_snapshot(&source, &final_path, day, cancel)?;
        return Err(already_exists(&final_path));
    }

    let lock_path = destination.join(".strela-backup.lock");
    if let Ok(meta) = fs::symlink_metadata(&lock_path) {
        reject_link_or_reparse(&lock_path, &meta)?;
        if !meta.is_file() {
            return Err(invalid_manifest());
        }
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    reject_link_or_reparse(&lock_path, &fs::symlink_metadata(&lock_path)?)?;
    ensure_same_file(&fs::symlink_metadata(&lock_path)?, &lock.metadata()?)?;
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
        verify_snapshot(&source, &final_path, day, cancel)?;
        return Err(already_exists(&final_path));
    }

    let stage_path = create_stage_dir(&destination, &name)?;
    let mut stage = RemoveOnDrop::new(stage_path.clone())?;
    if fs::symlink_metadata(source.join(MANIFEST)).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Имя .strela-manifest.json зарезервировано для проверки копии",
        ));
    }
    let mut buffer = vec![0u8; BUFFER_SIZE];
    let before = inventory(&source, cancel, &mut buffer, false)?;
    copy_directory_contents(&source, &stage_path, cancel, 0, &mut buffer).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            io::Error::other(format!("Конфликт имён внутри копии: {e}"))
        } else {
            e
        }
    })?;
    let after = inventory(&source, cancel, &mut buffer, false)?;
    if before != after {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Источник изменился во время копирования",
        ));
    }
    drop(before);
    let copied = inventory(&stage_path, cancel, &mut buffer, false)?;
    if after != copied {
        return Err(invalid_manifest());
    }
    drop(after);
    let total_bytes = copied
        .iter()
        .try_fold(0u64, |sum, e| sum.checked_add(e.size))
        .ok_or_else(invalid_manifest)?;
    let manifest = Manifest {
        version: 1,
        source: source.clone(),
        day: day.to_owned(),
        total_bytes,
        entries: copied,
    };
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(stage_path.join(MANIFEST))?;
    serde_json::to_writer(&mut file, &manifest)?;
    file.sync_all()?;
    drop(file);
    check_cancel(cancel)?;

    // The lock serializes our own publishers. Rechecking immediately before the
    // rename ensures a pre-existing empty snapshot is not mistaken for our stage.
    if fs::symlink_metadata(&final_path).is_ok() {
        verify_snapshot(&source, &final_path, day, cancel)?;
        return Err(already_exists(&final_path));
    }
    stage.verify_identity()?;
    match publish_stage(&stage_path, &final_path) {
        Ok(()) => {
            stage.disarm();
            Ok(final_path)
        }
        Err(_e) if fs::symlink_metadata(&final_path).is_ok() => {
            verify_snapshot(&source, &final_path, day, cancel)?;
            Err(already_exists(&final_path))
        }
        Err(e) => Err(e),
    }
}

fn publish_stage(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        unsafe extern "C" {
            fn renameat2(
                old_dir: i32,
                old: *const std::ffi::c_char,
                new_dir: i32,
                new: *const std::ffi::c_char,
                flags: u32,
            ) -> i32;
        }
        let source = std::ffi::CString::new(source.as_os_str().as_bytes())?;
        let destination = std::ffi::CString::new(destination.as_os_str().as_bytes())?;
        // RENAME_NOREPLACE also protects an empty final directory created after our check.
        if unsafe { renameat2(-100, source.as_ptr(), -100, destination.as_ptr(), 1) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(target_os = "linux"))]
    fs::rename(source, destination)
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
    Err(io::Error::other("Не удалось зарезервировать временную папку для копии"))
}

fn copy_directory_contents(
    source: &Path,
    destination: &Path,
    cancel: &AtomicBool,
    depth: usize,
    buffer: &mut [u8],
) -> io::Result<()> {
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
            copy_directory_contents(&source_path, &target_path, cancel, depth + 1, buffer)?;
        } else if metadata.is_file() {
            copy_file(&source_path, &target_path, cancel, buffer)?;
        } else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("Неподдерживаемый объект файловой системы: {}", source_path.display()),
            ));
        }
    }
    Ok(())
}

fn copy_file(source: &Path, destination: &Path, cancel: &AtomicBool, buffer: &mut [u8]) -> io::Result<()> {
    check_cancel(cancel)?;
    let source_metadata = fs::symlink_metadata(source)?;
    reject_link_or_reparse(source, &source_metadata)?;
    let mut input = open_regular(source)?;
    if !input.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Источник не является обычным файлом",
        ));
    }
    let mut output = OpenOptions::new().write(true).create_new(true).open(destination)?;
    ensure_same_file(&source_metadata, &input.metadata()?)?;
    loop {
        check_cancel(cancel)?;
        let count = input.read(buffer)?;
        if count == 0 {
            break;
        }
        output.write_all(&buffer[..count])?;
    }
    ensure_same_file(&source_metadata, &input.metadata()?)?;
    ensure_same_file(&source_metadata, &fs::symlink_metadata(source)?)?;
    ensure_handle_identity(&input, source)?;
    output.set_modified(source_metadata.modified()?)?;
    output.sync_all()?;
    Ok(())
}

fn open_regular(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Open the reparse point itself; deny concurrent writers/deleters while reading.
        options.custom_flags(0x0020_0000).share_mode(1);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    reject_link_or_reparse(path, &metadata)?;
    if !metadata.is_file() {
        return Err(invalid_manifest());
    }
    Ok(file)
}

fn ensure_handle_identity(file: &File, path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
        let identity = |file: &File| -> io::Result<(u32, u32, u32)> {
            let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
        };
        if identity(file)? != identity(&open_regular(path)?)? {
            return Err(invalid_manifest());
        }
    }
    #[cfg(not(windows))]
    ensure_same_file(&file.metadata()?, &fs::symlink_metadata(path)?)?;
    Ok(())
}

fn ensure_same_file(before: &fs::Metadata, after: &fs::Metadata) -> io::Result<()> {
    #[cfg(unix)]
    let identity_matches = {
        use std::os::unix::fs::MetadataExt;
        before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.ctime() == after.ctime()
            && before.ctime_nsec() == after.ctime_nsec()
    };
    #[cfg(windows)]
    let identity_matches = {
        use std::os::windows::fs::MetadataExt;
        before.creation_time() == after.creation_time() && before.file_attributes() == after.file_attributes()
    };
    #[cfg(not(any(unix, windows)))]
    let identity_matches = true;
    if !identity_matches
        || is_link_or_reparse(after)
        || !after.is_file()
        || before.len() != after.len()
        || before.modified()? != after.modified()?
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Файл изменился во время чтения",
        ));
    }
    Ok(())
}

fn hash_file_with_buffer(path: &Path, cancel: &AtomicBool, buffer: &mut [u8]) -> io::Result<[u8; 32]> {
    let before = fs::symlink_metadata(path)?;
    reject_link_or_reparse(path, &before)?;
    let mut file = open_regular(path)?;
    ensure_same_file(&before, &file.metadata()?)?;
    let mut hash = Sha256::new();
    loop {
        check_cancel(cancel)?;
        let count = file.read(buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    ensure_same_file(&before, &file.metadata()?)?;
    ensure_same_file(&before, &fs::symlink_metadata(path)?)?;
    ensure_handle_identity(&file, path)?;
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
    id: (u64, u64),
    armed: bool,
}

impl RemoveOnDrop {
    fn new(path: PathBuf) -> io::Result<Self> {
        let meta = fs::symlink_metadata(&path)?;
        reject_link_or_reparse(&path, &meta)?;
        let id = crate::sys::file_id(&path)
            .ok_or_else(|| io::Error::other("Не удалось проверить временную папку"))?
            .0;
        Ok(Self { path, id, armed: true })
    }

    fn verify_identity(&self) -> io::Result<()> {
        let meta = fs::symlink_metadata(&self.path)?;
        reject_link_or_reparse(&self.path, &meta)?;
        if !meta.is_dir() || !crate::sys::file_id(&self.path).is_some_and(|id| id.0 == self.id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Временная папка была заменена; содержимое сохранено",
            ));
        }
        Ok(())
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if !self.armed || self.verify_identity().is_err() {
            return;
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug)]
struct VerifiedExisting(PathBuf);

impl std::fmt::Display for VerifiedExisting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Проверенная резервная копия уже существует: {}", self.0.display())
    }
}

impl std::error::Error for VerifiedExisting {}

fn already_exists(path: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, VerifiedExisting(path.to_path_buf()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn history_uses_the_same_absolute_paths_as_snapshot() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("source");
        let dst = t.path().join("backups");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        let cancel = AtomicBool::new(false);
        let path = snapshot(&src, &dst, "2026-12-13", &cancel).unwrap();
        let alias = src.join("..").join("backups");
        assert_eq!(last_recorded_success(&src, &alias).unwrap(), Some(path.clone()));
        assert_eq!(last_success(&src, &alias, &cancel).unwrap(), Some(path));
    }

    #[test]
    fn existing_snapshot_requires_valid_manifest_and_matching_source() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        let dst = t.path().join("dst");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("data"), b"original").unwrap();
        let cancel = AtomicBool::new(false);
        let path = snapshot(&src, &dst, "2026-12-13", &cancel).unwrap();
        fs::write(path.join("data"), b"tampered").unwrap();
        // Historical status reads only the success record; a new run checks contents.
        assert_eq!(last_recorded_success(&src, &dst).unwrap(), Some(path.clone()));
        assert_eq!(
            snapshot(&src, &dst, "2026-12-13", &cancel).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        fs::create_dir(dst.join("Strela-2026-12-14")).unwrap();
        assert_eq!(
            snapshot(&src, &dst, "2026-12-14", &cancel).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[cfg(unix)]
    #[test]
    fn manifest_preserves_non_unicode_names() {
        use std::os::unix::ffi::OsStringExt;
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join(std::ffi::OsString::from_vec(vec![b's', 255]));
        let dst = t.path().join("dst");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join(std::ffi::OsString::from_vec(vec![255])), b"contents").unwrap();
        let cancel = AtomicBool::new(false);
        let path = snapshot(&src, &dst, "2026-12-13", &cancel).unwrap();
        assert_eq!(last_success(&src, &dst, &cancel).unwrap(), Some(path));
    }

    #[test]
    fn manifest_fields_and_complete_inventory_are_checked() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        let dst = t.path().join("dst");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("data"), b"original").unwrap();
        let cancel = AtomicBool::new(false);
        let path = snapshot(&src, &dst, "2026-12-13", &cancel).unwrap();
        let manifest_path = path.join(MANIFEST);
        let original = fs::read(&manifest_path).unwrap();
        for field in ["version", "day", "total_bytes", "source", "entries"] {
            let mut json: serde_json::Value = serde_json::from_slice(&original).unwrap();
            json[field] = match field {
                "version" | "total_bytes" => serde_json::json!(999),
                "entries" => serde_json::json!([]),
                _ => serde_json::json!("unrelated"),
            };
            fs::write(&manifest_path, serde_json::to_vec(&json).unwrap()).unwrap();
            assert_eq!(
                snapshot(&src, &dst, "2026-12-13", &cancel).unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "{field}"
            );
        }
        fs::write(&manifest_path, original).unwrap();
        fs::create_dir(path.join("unexpected-empty-directory")).unwrap();
        assert_eq!(
            snapshot(&src, &dst, "2026-12-13", &cancel).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(last_success(&src, &dst, &cancel).unwrap(), None);
        fs::remove_dir(path.join("unexpected-empty-directory")).unwrap();
        assert_eq!(last_success(&src, &dst, &cancel).unwrap(), Some(path));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn publication_never_replaces_an_existing_empty_directory() {
        let t = tempfile::tempdir().unwrap();
        let stage = t.path().join("stage");
        let final_path = t.path().join("final");
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("data"), b"contents").unwrap();
        fs::create_dir(&final_path).unwrap();
        assert_eq!(
            publish_stage(&stage, &final_path).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(stage.join("data").exists());
        assert_eq!(fs::read_dir(final_path).unwrap().count(), 0);
    }

    #[test]
    fn replaced_stage_is_not_published_or_removed() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("stage");
        fs::create_dir(&path).unwrap();
        let stage = RemoveOnDrop::new(path.clone()).unwrap();
        fs::rename(&path, t.path().join("original")).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("user-data"), b"keep").unwrap();
        assert!(stage.verify_identity().is_err());
        drop(stage);
        assert_eq!(fs::read(path.join("user-data")).unwrap(), b"keep");
    }

    #[test]
    fn stale_stages_are_reported_and_preserved() {
        let t = tempfile::tempdir().unwrap();
        let stale = t.path().join(".Strela-2026-12-13.tmp-123-1");
        fs::create_dir(&stale).unwrap();
        fs::write(stale.join("valuable"), b"keep").unwrap();
        assert_eq!(stale_stages(t.path()).unwrap(), vec![stale.clone()]);
        assert!(stale.join("valuable").exists());
    }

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
