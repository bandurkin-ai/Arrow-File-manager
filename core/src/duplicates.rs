//! Read-only duplicate-file discovery.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};

const SAMPLE_BYTES: usize = 4096;
const BUFFER_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug, Default)]
pub struct ScanProgress {
    pub files: u64,
    pub bytes: u64,
    pub skipped: u64,
    pub current: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateGroup {
    pub size: u64,
    pub paths: Vec<PathBuf>,
}

#[derive(Clone, Debug, Default)]
pub struct ScanReport {
    pub files: u64,
    pub bytes: u64,
    pub skipped: u64,
    pub groups: Vec<DuplicateGroup>,
    pub cancelled: bool,
}

/// Walk `root` without following symlinks. Candidates pass size, prefix, full
/// SHA-256, and byte-for-byte checks before they are reported as duplicates.
pub fn scan(root: &Path, cancel: &AtomicBool, mut progress: impl FnMut(ScanProgress)) -> ScanReport {
    let mut report = ScanReport::default();
    if fs::symlink_metadata(root).is_ok_and(|m| is_link_or_reparse(&m)) {
        report.skipped = 1;
        return report;
    }
    let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            return report;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => {
                report.skipped += 1;
                continue;
            }
        };
        for entry in entries {
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                return report;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    report.skipped += 1;
                    continue;
                }
            };
            let path = entry.path();
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(_) => {
                    report.skipped += 1;
                    continue;
                }
            };
            if is_link_or_reparse(&meta) {
                report.skipped += 1;
            } else if meta.is_dir() {
                dirs.push(path);
            } else if meta.is_file() {
                report.files += 1;
                if report.files % 256 == 0 {
                    progress(ScanProgress {
                        files: report.files,
                        skipped: report.skipped,
                        current: Some(path.clone()),
                        ..Default::default()
                    });
                }
                by_size.entry(meta.len()).or_default().push(path);
            }
        }
    }
    let mut by_size_and_sample = Vec::new();
    for (size, paths) in by_size.into_iter().filter(|(_, paths)| paths.len() > 1) {
        let mut prefixes: HashMap<[u8; 32], Vec<PathBuf>> = HashMap::new();
        for path in paths {
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                return report;
            }
            match sample(&path) {
                Ok((prefix, bytes)) => {
                    report.bytes += bytes;
                    prefixes.entry(prefix).or_default().push(path.clone());
                }
                Err(_) => report.skipped += 1,
            }
            progress(ScanProgress {
                files: report.files,
                bytes: report.bytes,
                skipped: report.skipped,
                current: Some(path),
            });
        }
        by_size_and_sample.extend(
            prefixes
                .into_iter()
                .filter(|(_, paths)| paths.len() > 1)
                .map(|(_, paths)| (size, paths)),
        );
    }

    let mut by_hash = Vec::new();
    for (size, paths) in by_size_and_sample {
        let mut hashes: HashMap<[u8; 32], Vec<PathBuf>> = HashMap::new();
        for path in paths {
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                return report;
            }
            match full_hash(&path, cancel, &mut report.bytes) {
                Ok(hash) => hashes.entry(hash).or_default().push(path.clone()),
                Err(_) if cancel.load(Ordering::Relaxed) => {
                    report.cancelled = true;
                    return report;
                }
                Err(_) => report.skipped += 1,
            }
            progress(ScanProgress {
                files: report.files,
                bytes: report.bytes,
                skipped: report.skipped,
                current: Some(path),
            });
        }
        by_hash.extend(
            hashes
                .into_iter()
                .filter(|(_, paths)| paths.len() > 1)
                .map(|(_, paths)| (size, paths)),
        );
    }

    for (size, paths) in by_hash {
        let mut hardlinks = HashSet::new();
        let mut verified: Vec<Vec<PathBuf>> = Vec::new();
        'path: for path in paths {
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                return report;
            }
            if let Some((id, links)) = crate::sys::file_id(&path) {
                if links > 1 && !hardlinks.insert(id) {
                    report.skipped += 1;
                    continue;
                }
            }
            let mut read_error = false;
            for group in &mut verified {
                match same_bytes(&path, &group[0], size, cancel, &mut report.bytes) {
                    Ok(true) => {
                        group.push(path.clone());
                        continue 'path;
                    }
                    Ok(false) => {}
                    Err(_) if cancel.load(Ordering::Relaxed) => {
                        report.cancelled = true;
                        return report;
                    }
                    Err(_) => {
                        read_error = true;
                        break;
                    }
                }
            }
            if read_error {
                report.skipped += 1;
            } else {
                verified.push(vec![path]);
            }
        }
        report.groups.extend(
            verified
                .into_iter()
                .filter(|p| p.len() > 1)
                .map(|paths| DuplicateGroup { size, paths }),
        );
    }
    report.groups.sort_by(|a, b| a.paths[0].cmp(&b.paths[0]));
    report
}

fn sample(path: &Path) -> io::Result<([u8; 32], u64)> {
    let mut file = File::open(path)?.take(SAMPLE_BYTES as u64);
    let mut buf = Vec::with_capacity(SAMPLE_BYTES);
    file.read_to_end(&mut buf)?;
    Ok((Sha256::digest(&buf).into(), buf.len() as u64))
}

fn full_hash(path: &Path, cancel: &AtomicBool, total: &mut u64) -> io::Result<[u8; 32]> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; BUFFER_BYTES];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        *total += n as u64;
    }
    Ok(hasher.finalize().into())
}

fn same_bytes(a: &Path, b: &Path, size: u64, cancel: &AtomicBool, total: &mut u64) -> io::Result<bool> {
    if fs::metadata(a)?.len() != size || fs::metadata(b)?.len() != size {
        return Ok(false);
    }
    let mut left = File::open(a)?;
    let mut right = File::open(b)?;
    let mut x = vec![0; BUFFER_BYTES];
    let mut y = vec![0; BUFFER_BYTES];
    let mut remaining = size;
    while remaining != 0 {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = remaining.min(BUFFER_BYTES as u64) as usize;
        left.read_exact(&mut x[..n])?;
        right.read_exact(&mut y[..n])?;
        *total += 2 * n as u64;
        if x[..n] != y[..n] {
            return Ok(false);
        }
        remaining -= n as u64;
    }
    Ok(left.read(&mut x[..1])? == 0 && right.read(&mut y[..1])? == 0)
}

#[cfg(windows)]
fn is_link_or_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link_or_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_only_byte_identical_files_after_hashing() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("a"), b"same content").unwrap();
        fs::write(root.path().join("b"), b"same content").unwrap();
        fs::write(root.path().join("c"), b"same contenX").unwrap();
        let report = scan(root.path(), &AtomicBool::new(false), |_| {});
        assert_eq!(report.files, 3);
        assert_eq!(report.groups.len(), 1);
        assert_eq!(report.groups[0].size, 12);
        assert_eq!(report.groups[0].paths.len(), 2);
        assert!(report.bytes >= 12 * 3);
    }

    #[cfg(unix)]
    #[test]
    fn skips_symlinks() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let original = root.path().join("original");
        fs::write(&original, b"content").unwrap();
        symlink(&original, root.path().join("link")).unwrap();
        let report = scan(root.path(), &AtomicBool::new(false), |_| {});
        assert_eq!(report.files, 1);
        assert_eq!(report.skipped, 1);
        assert!(report.groups.is_empty());
    }

    #[test]
    fn hard_links_and_same_prefix_are_not_duplicates() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a");
        let mut bytes = vec![1; SAMPLE_BYTES + 1];
        fs::write(&a, &bytes).unwrap();
        fs::hard_link(&a, root.path().join("link")).unwrap();
        bytes[SAMPLE_BYTES] = 2;
        fs::write(root.path().join("different"), bytes).unwrap();
        let report = scan(root.path(), &AtomicBool::new(false), |_| {});
        assert!(report.groups.is_empty());
    }

    #[test]
    fn stops_when_cancelled() {
        let root = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(true);
        let report = scan(root.path(), &cancel, |_| {});
        assert!(report.cancelled);
    }
}
