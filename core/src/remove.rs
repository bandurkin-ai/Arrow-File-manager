//! Удаление: в корзину, навсегда (в несколько потоков, в фоне) и с затиранием содержимого.
//! Ссылки и точки соединения удаляются как ссылки — внутрь них удаление не заходит никогда.

use std::fs;
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;

use crate::jobs::{file_name, remove_file_force, reset_priority, Ctx, JobSpec, JobState};
use crate::sys::{self, move_noreplace, DiskKind};
use crate::undo::UndoOp;
use crate::util::unique_name;

pub(crate) fn run_trash(ctx: &Ctx, sources: &[PathBuf]) -> io::Result<Option<UndoOp>> {
    ctx.update(|p| {
        p.state = JobState::Running;
        p.total_items = sources.len() as u64;
    });
    let mut trashed = Vec::new();
    for src in sources {
        if ctx.cancelled() {
            break;
        }
        ctx.update(|p| p.current = file_name(src));
        match trash::delete(src) {
            Ok(()) => trashed.push(src.clone()),
            Err(e) => ctx.error(format!("{}: {e}", src.display())),
        }
        ctx.update(|p| p.done_items += 1);
    }
    Ok(Some(UndoOp::Trash(trashed)))
}

/// Choose hidden names without moving anything: persist these pairs before hiding.
pub(crate) fn plan_hide(sources: &[PathBuf]) -> Vec<(PathBuf, PathBuf)> {
    static N: AtomicU64 = AtomicU64::new(0);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    sources
        .iter()
        .map(|src| {
            let hidden = loop {
                let candidate = src.with_file_name(format!(
                    ".strela-del-{}-{stamp}-{}",
                    std::process::id(),
                    N.fetch_add(1, Ordering::Relaxed)
                ));
                if candidate.symlink_metadata().is_err() {
                    break candidate;
                }
            };
            (hidden, src.clone())
        })
        .collect()
}

/// Reconcile durable hide intents, including a crash before any/all renames.
pub(crate) fn hide_planned(pairs: &[(PathBuf, PathBuf)]) -> io::Result<()> {
    for (hidden, orig) in pairs {
        if hidden == orig {
            continue;
        }
        match hidden.symlink_metadata() {
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        match orig.symlink_metadata() {
            Ok(_) => {
                move_noreplace(orig, hidden)?;
                sys::set_hidden(hidden);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {} // already deleted
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Hide without a journal. Callers needing crash recovery must persist plan_hide first.
pub fn hide_all(sources: &[PathBuf]) -> Vec<(PathBuf, PathBuf)> {
    let pairs = plan_hide(sources);
    pairs
        .into_iter()
        .map(|(hidden, orig)| {
            if move_noreplace(&orig, &hidden).is_ok() {
                sys::set_hidden(&hidden);
                (hidden, orig)
            } else {
                (orig.clone(), orig)
            }
        })
        .collect()
}

/// Identity of the directory entry itself, never the target of a link.
pub(crate) fn delete_identity(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let md = path.symlink_metadata().ok()?;
        Some((md.dev(), md.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::*;
        let path: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            let h = CreateFileW(
                path.as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_DELETE | FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            );
            if h == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            let ok = GetFileInformationByHandle(h, &mut info) != 0;
            CloseHandle(h);
            ok.then_some((
                info.dwVolumeSerialNumber as u64,
                ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64,
            ))
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

/// On recovery only touch hidden entries whose persisted identity still matches.
/// Never re-hide an original name: it may already refer to a newly created object.
pub(crate) fn verify_hidden(spec: &JobSpec) -> io::Result<()> {
    if let Some(pairs) = &spec.pairs {
        for (i, (hidden, orig)) in pairs.iter().enumerate() {
            if hidden == orig {
                return Err(io::Error::other("Нельзя безопасно продолжить удаление исходного имени"));
            }
            match hidden.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    let expected = spec.delete_identities.get(i).copied().flatten();
                    if expected.is_some() && delete_identity(orig) == expected {
                        return Err(io::Error::other(format!(
                            "Удаление не началось, исходный объект сохранён: {}",
                            orig.display()
                        )));
                    }
                    continue;
                }
                Err(e) => return Err(e),
                Ok(_) => {}
            }
            let expected = spec.delete_identities.get(i).copied().flatten();
            if expected.is_none() || delete_identity(hidden) != expected {
                return Err(io::Error::other(format!(
                    "Не подтверждена принадлежность скрытого объекта: {}",
                    hidden.display()
                )));
            }
        }
    }
    Ok(())
}

pub(crate) fn restore_spec(spec: &JobSpec) -> Vec<PathBuf> {
    let Some(pairs) = &spec.pairs else {
        return Vec::new();
    };
    let mut failed = Vec::new();
    for (i, pair) in pairs.iter().enumerate() {
        if pair.0 == pair.1 {
            continue;
        }
        if pair
            .0
            .symlink_metadata()
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            continue;
        }
        let expected = spec.delete_identities.get(i).copied().flatten();
        if expected.is_none() || delete_identity(&pair.0) != expected {
            failed.push(pair.0.clone());
        } else {
            failed.extend(unhide_all(std::slice::from_ref(pair)));
        }
    }
    failed
}

/// Вернуть спрятанное на место (отмена фонового удаления). Если исходное имя занято — «имя (2)».
/// Возвращает спрятанное, которое вернуть не удалось (путь, где оно осталось).
pub fn unhide_all(pairs: &[(PathBuf, PathBuf)]) -> Vec<PathBuf> {
    let mut failed = Vec::new();
    for (hidden, orig) in pairs {
        if hidden == orig {
            continue;
        }
        match hidden.symlink_metadata() {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                failed.push(hidden.clone());
                continue;
            }
        }
        let target = if orig.symlink_metadata().is_ok() {
            let dir = orig.parent().unwrap_or(Path::new(""));
            unique_name(dir, &file_name(orig))
        } else {
            orig.clone()
        };
        if move_noreplace(hidden, &target).is_ok() {
            sys::clear_hidden(&target);
        } else {
            failed.push(hidden.clone());
        }
    }
    failed
}

/// Дерево для удаления: файлы (и ссылки) отдельно, папки — с глубиной.
#[derive(Default)]
struct Tree {
    files: Vec<(PathBuf, u64)>,
    dirs: Vec<(usize, PathBuf)>,
}

fn walk(ctx: &Ctx, p: &Path, depth: usize, tree: &mut Tree) -> io::Result<()> {
    if ctx.cancelled() {
        return Err(crate::jobs::cancelled_err());
    }
    let md = fs::symlink_metadata(p)?;
    if md.is_dir() && !md.file_type().is_symlink() && !is_reparse(&md) {
        tree.dirs.push((depth, p.to_path_buf()));
        for item in fs::read_dir(p)? {
            match item {
                Ok(i) => {
                    if let Err(e) = walk(ctx, &i.path(), depth + 1, tree) {
                        if e.kind() == io::ErrorKind::Interrupted {
                            return Err(e);
                        }
                        ctx.error(format!("{}: {e}", i.path().display()));
                    }
                }
                Err(e) => ctx.error(format!("{}: {e}", p.display())),
            }
        }
        if tree.dirs.len().is_multiple_of(64) {
            let n = (tree.files.len() + tree.dirs.len()) as u64;
            ctx.update(|pr| {
                pr.total_items = n;
                pr.current = format!("Подсчёт: {}", file_name(p));
            });
        }
    } else {
        tree.files
            .push((p.to_path_buf(), if md.is_file() { md.len() } else { 0 }));
    }
    Ok(())
}

/// Точка соединения / ссылка Windows: в неё не заходим.
#[cfg(windows)]
fn is_reparse(md: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    md.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
}

#[cfg(not(windows))]
fn is_reparse(_md: &fs::Metadata) -> bool {
    false
}

/// Удалить ссылку/файл. Ссылка на папку в Windows удаляется как папка.
fn remove_entry(p: &Path) -> io::Result<()> {
    match remove_file_force(p) {
        Ok(()) => Ok(()),
        Err(e) => {
            let md = fs::symlink_metadata(p);
            if md
                .as_ref()
                .is_ok_and(|m| m.is_dir() || m.file_type().is_symlink() || is_reparse(m))
            {
                fs::remove_dir(p)
            } else {
                Err(e)
            }
        }
    }
}

/// Удаление навсегда: сначала обход, потом файлы в несколько потоков, потом папки от глубоких к верхним.
pub(crate) fn run_delete(ctx: &Ctx, spec: &JobSpec) -> io::Result<Option<UndoOp>> {
    if spec.background {
        verify_hidden(spec)?;
    }
    let pairs: Vec<(PathBuf, PathBuf)> = match &spec.pairs {
        Some(p) => p.clone(),
        None => spec.sources.iter().map(|s| (s.clone(), s.clone())).collect(),
    };
    let mut tree = Tree::default();
    for (target, orig) in &pairs {
        match walk(ctx, target, 0, &mut tree) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => break,
            Err(e) if e.kind() == io::ErrorKind::NotFound && spec.resume => {}
            Err(e) => ctx.error(format!("{}: {e}", orig.display())),
            Ok(()) => {}
        }
    }
    if !ctx.cancelled() {
        ctx.update(|p| {
            p.state = JobState::Running;
            p.total_items = (tree.files.len() + tree.dirs.len()) as u64;
        });
        let kind = pairs.first().map(|(t, _)| sys::disk_kind(t)).unwrap_or_default();
        let workers = if ctx.opts.economy {
            1
        } else if kind == DiskKind::Hdd {
            2
        } else {
            8
        };
        let next = AtomicUsize::new(0);
        let files = &tree.files;
        let work = || {
            loop {
                if ctx.checkpoint().is_err() {
                    break;
                }
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some((f, _)) = files.get(i) else { break };
                ctx.apply_priority();
                if let Err(e) = remove_entry(f) {
                    ctx.error(format!("{}: {e}", f.display()));
                }
                ctx.update(|p| {
                    p.done_items += 1;
                    p.current = file_name(f);
                });
            }
            reset_priority();
        };
        let workers = workers.min(files.len()).max(1);
        thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(work);
            }
        });
        if !ctx.cancelled() {
            remove_dirs(ctx, &mut tree.dirs);
        }
    }
    // Что не удалилось (отмена, ошибки) — вернуть под прежним именем.
    for p in restore_spec(spec) {
        ctx.error(format!(
            "Не удалось вернуть прежнее имя: осталось как {} (видно при показе скрытых, Ctrl+H)",
            p.display()
        ));
    }
    Ok(None)
}

fn remove_dirs(ctx: &Ctx, dirs: &mut [(usize, PathBuf)]) {
    dirs.sort_by_key(|d| std::cmp::Reverse(d.0));
    for (_, d) in dirs.iter() {
        if ctx.cancelled() {
            break;
        }
        if let Err(e) = fs::remove_dir(d) {
            ctx.error(format!("{}: {e}", d.display()));
        }
        ctx.update(|p| p.done_items += 1);
    }
}

/// Простой генератор для затирания (не криптографический: цель — не оставить исходные байты).
struct XorShift(u64);

impl XorShift {
    fn fill(&mut self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            let b = x.to_le_bytes();
            chunk.copy_from_slice(&b[..chunk.len()]);
        }
    }
}

/// Затирание: содержимое каждого файла перезаписывается (1 проход — случайные данные,
/// 3 — нули, единицы, случайные) с записью на диск, затем файл усекается, получает
/// случайное имя и удаляется. На SSD из-за выравнивания износа гарантии нет:
/// там надёжнее шифрование диска (BitLocker) и TRIM, который Windows делает сама.
pub(crate) fn run_wipe(ctx: &Ctx, sources: &[PathBuf]) -> io::Result<Option<UndoOp>> {
    let passes = ctx.opts.wipe_passes.clamp(1, 3);
    let passes = if passes == 2 { 3 } else { passes } as u64;
    let mut tree = Tree::default();
    for s in sources {
        match walk(ctx, s, 0, &mut tree) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(None),
            Err(e) => ctx.error(format!("{}: {e}", s.display())),
            Ok(()) => {}
        }
    }
    let total: u64 = tree.files.iter().map(|f| f.1).sum::<u64>() * passes;
    ctx.update(|p| {
        p.state = JobState::Running;
        p.running_since = Some(std::time::Instant::now());
        p.total_bytes = total;
        p.total_items = (tree.files.len() + tree.dirs.len()) as u64;
    });
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15)
        | 1;
    let rng = Mutex::new(XorShift(seed));
    for (f, size) in &tree.files {
        if ctx.checkpoint().is_err() {
            return Ok(None);
        }
        ctx.apply_priority();
        ctx.update(|p| p.current = file_name(f));
        match wipe_file(ctx, f, *size, passes, &rng) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(None),
            Err(e) => ctx.error(format!("{}: {e}", f.display())),
        }
        ctx.update(|p| p.done_items += 1);
    }
    reset_priority();
    remove_dirs(ctx, &mut tree.dirs);
    Ok(None)
}

fn wipe_file(ctx: &Ctx, path: &Path, size: u64, passes: u64, rng: &Mutex<XorShift>) -> io::Result<()> {
    let md = fs::symlink_metadata(path)?;
    if !md.is_file() {
        // Ссылку затирать нельзя — это затёрло бы чужой файл. Удаляем только саму ссылку.
        return remove_entry(path);
    }
    // Жёсткая ссылка: содержимое общее с другими именами (возможно, вне удаляемой папки).
    if sys::file_id(path).is_some_and(|(_, links)| links > 1) {
        remove_entry(path)?;
        ctx.update(|p| p.done_bytes += size * passes);
        return Err(io::Error::other(
            "у файла есть другие имена (жёсткие ссылки) — содержимое не затёрто, удалено только это имя",
        ));
    }
    let _ = crate::jobs::clear_readonly(path);
    let mut opts = fs::OpenOptions::new();
    opts.write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x8000_0000); // FILE_FLAG_WRITE_THROUGH
    }
    let mut f = opts.open(path)?;
    let mut buf = vec![0u8; 1 << 20];
    for pass in 0..passes {
        f.seek(io::SeekFrom::Start(0))?;
        let fixed = match (passes, pass) {
            (3, 0) => Some(0x00u8),
            (3, 1) => Some(0xFF),
            _ => None,
        };
        if let Some(b) = fixed {
            buf.fill(b);
        }
        let mut left = size;
        while left > 0 {
            ctx.checkpoint()?;
            let n = left.min(buf.len() as u64) as usize;
            if fixed.is_none() {
                rng.lock().unwrap().fill(&mut buf[..n]);
            }
            f.write_all(&buf[..n])?;
            left -= n as u64;
            ctx.update(|p| p.done_bytes += n as u64);
            ctx.throttle(n as u64);
        }
        f.sync_all()?;
    }
    f.set_len(0)?;
    f.sync_all()?;
    drop(f);
    // Случайное имя, чтобы в записях файловой системы не осталось исходного.
    let anon = path.with_file_name(format!(".strela-wipe-{:016x}", rng.lock().unwrap().0));
    let victim = if fs::rename(path, &anon).is_ok() {
        anon
    } else {
        path.to_path_buf()
    };
    remove_file_force(&victim)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{CopyOptions, JobKind, JobManager};
    use std::time::Duration;

    fn wait(m: &JobManager) {
        for _ in 0..3000 {
            if !m.has_active() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("job timeout");
    }

    fn big_tree(root: &Path) -> usize {
        let mut n = 0;
        for d in 0..20 {
            let dir = root.join(format!("d{d}/sub"));
            fs::create_dir_all(&dir).unwrap();
            for f in 0..25 {
                fs::write(dir.join(format!("f{f}.txt")), b"data").unwrap();
                n += 1;
            }
        }
        n
    }

    #[test]
    fn resume_never_rehides_recreated_original() {
        let t = tempfile::tempdir().unwrap();
        let orig = t.path().join("original");
        fs::write(&orig, b"old").unwrap();
        let mut spec = JobSpec::new(JobKind::Delete, vec![orig.clone()], None, CopyOptions::default());
        spec.pairs = Some(plan_hide(&spec.sources));
        spec.delete_identities = vec![delete_identity(&orig)];
        hide_planned(spec.pairs.as_ref().unwrap()).unwrap();
        let old = fs::File::open(&spec.pairs.as_ref().unwrap()[0].0).unwrap();
        fs::remove_file(&spec.pairs.as_ref().unwrap()[0].0).unwrap();
        fs::write(&orig, b"new").unwrap();
        drop(old);
        spec.resume = true;
        verify_hidden(&spec).unwrap();
        let ctx = Ctx::for_test(false);
        run_delete(&ctx, &spec).unwrap();
        assert_eq!(fs::read(&orig).unwrap(), b"new");
    }

    #[test]
    fn resume_before_hide_reports_unresolved_and_preserves_original() {
        let t = tempfile::tempdir().unwrap();
        let orig = t.path().join("original");
        fs::write(&orig, b"old").unwrap();
        let mut spec = JobSpec::new(JobKind::Delete, vec![orig.clone()], None, CopyOptions::default());
        spec.pairs = Some(plan_hide(&spec.sources));
        spec.delete_identities = vec![delete_identity(&orig)];
        spec.resume = true;
        assert!(verify_hidden(&spec).is_err());
        assert_eq!(fs::read(orig).unwrap(), b"old");
    }

    #[test]
    fn recovery_rejects_foreign_hidden_entry() {
        let t = tempfile::tempdir().unwrap();
        let orig = t.path().join("original");
        fs::write(&orig, b"old").unwrap();
        let mut spec = JobSpec::new(JobKind::Delete, vec![orig.clone()], None, CopyOptions::default());
        spec.pairs = Some(plan_hide(&spec.sources));
        spec.delete_identities = vec![delete_identity(&orig)];
        fs::write(&spec.pairs.as_ref().unwrap()[0].0, b"foreign").unwrap();
        assert!(verify_hidden(&spec).is_err());
        assert_eq!(restore_spec(&spec).len(), 1);
        assert_eq!(fs::read(&orig).unwrap(), b"old");
    }

    #[test]
    fn discard_retains_record_when_restoration_fails() {
        let t = tempfile::tempdir().unwrap();
        let hidden = t.path().join("hidden");
        let blocked = t.path().join("not-a-directory");
        fs::write(&hidden, b"keep").unwrap();
        fs::write(&blocked, b"block").unwrap();
        let mut spec = JobSpec::new(
            JobKind::Delete,
            vec![blocked.join("original")],
            None,
            CopyOptions::default(),
        );
        spec.background = true;
        spec.pairs = Some(vec![(hidden.clone(), blocked.join("original"))]);
        spec.delete_identities = vec![delete_identity(&hidden)];
        let store = crate::journal::Store::new(t.path().join("journal"));
        store
            .save(crate::journal::Pending {
                key: 1,
                title: "delete".into(),
                spec,
            })
            .unwrap();
        let m = JobManager::new(|| {}).with_store(store);
        assert!(m.discard_pending(m.pending()).is_err());
        assert_eq!(m.pending().len(), 1);
        assert_eq!(fs::read(hidden).unwrap(), b"keep");
    }

    #[test]
    fn failed_resume_keeps_old_record_and_does_no_work() {
        let t = tempfile::tempdir().unwrap();
        let source = t.path().join("source");
        fs::write(&source, b"keep").unwrap();
        let store = crate::journal::Store::new(t.path().join("journal"));
        let destination = t.path().join("dest");
        fs::create_dir(&destination).unwrap();
        let spec = JobSpec::new(
            JobKind::Move,
            vec![source.clone()],
            Some(destination.clone()),
            CopyOptions::default(),
        );
        store
            .save(crate::journal::Pending {
                key: 7,
                title: "move".into(),
                spec,
            })
            .unwrap();
        let list = store.pending();
        let path = store.pending_path();
        let backup = t.path().join("saved-journal");
        fs::rename(&path, &backup).unwrap();
        fs::create_dir(&path).unwrap();
        let mut m = JobManager::new(|| {}).with_store(store);
        m.resume_pending(list);
        wait(&m);
        fs::remove_dir(&path).unwrap();
        fs::rename(backup, path).unwrap();
        assert_eq!(m.pending()[0].key, 7);
        assert!(!destination.join("source").exists());
        assert_eq!(fs::read(source).unwrap(), b"keep");
        assert!(!m.jobs()[0].progress().errors.is_empty());
    }

    #[test]
    fn unavailable_journal_does_not_hide_or_delete() {
        let t = tempfile::tempdir().unwrap();
        let victim = t.path().join("victim");
        fs::write(&victim, b"keep").unwrap();
        let blocked = t.path().join("blocked");
        fs::write(&blocked, b"file").unwrap();
        let mut m = JobManager::new(|| {}).with_store(crate::journal::Store::new(blocked));
        let mut spec = JobSpec::new(JobKind::Delete, vec![victim.clone()], None, CopyOptions::default());
        spec.background = true;
        m.start_spec(spec);
        wait(&m);
        assert_eq!(fs::read(&victim).unwrap(), b"keep");
        assert!(!m.jobs()[0].progress().errors.is_empty());
    }

    #[test]
    fn background_delete_hides_at_once_and_removes_everything() {
        let t = tempfile::tempdir().unwrap();
        let victim = t.path().join("огромная папка");
        big_tree(&victim);
        fs::write(t.path().join("keep.txt"), b"keep").unwrap();
        let journal = tempfile::tempdir().unwrap();
        let mut m = JobManager::new(|| {}).with_store(crate::journal::Store::new(journal.path().into()));
        let mut spec = JobSpec::new(JobKind::Delete, vec![victim.clone()], None, CopyOptions::default());
        spec.background = true;
        m.start_spec(spec);
        // Сразу после запуска папки под прежним именем уже нет.
        assert!(!victim.exists());
        wait(&m);
        let p = m.jobs()[0].progress();
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        let left: Vec<_> = fs::read_dir(t.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["keep.txt"]);
    }

    #[test]
    fn delete_does_not_follow_links() {
        let t = tempfile::tempdir().unwrap();
        let outside = t.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("precious.txt"), b"x").unwrap();
        let victim = t.path().join("victim");
        fs::create_dir(&victim).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, victim.join("link")).unwrap();
        let mut m = JobManager::new(|| {});
        m.start(JobKind::Delete, vec![victim.clone()], None, Default::default());
        wait(&m);
        assert!(!victim.exists());
        assert!(outside.join("precious.txt").exists());
    }

    #[test]
    fn discarded_background_delete_returns_the_folder() {
        let t = tempfile::tempdir().unwrap();
        let victim = t.path().join("папка");
        big_tree(&victim);
        let pairs = hide_all(std::slice::from_ref(&victim));
        assert!(!victim.exists());
        assert!(unhide_all(&pairs).is_empty());
        assert!(victim.join("d3/sub/f7.txt").exists());
    }

    #[test]
    fn wipe_overwrites_and_removes() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("secret");
        fs::create_dir_all(dir.join("in")).unwrap();
        fs::write(dir.join("in/a.bin"), vec![0x41u8; 3_000_000]).unwrap();
        fs::write(dir.join("b.txt"), b"password").unwrap();
        for passes in [1u8, 3] {
            let ctx = Ctx::for_test(false);
            let f = t.path().join(format!("w{passes}.bin"));
            fs::write(&f, vec![0x41u8; 100_000]).unwrap();
            // Проверяем перезапись: затираем без удаления — вызывая проход вручную нельзя,
            // поэтому смотрим на итог: файла нет, прогресс = размер × проходы.
            let mut c = ctx;
            c.opts.wipe_passes = passes;
            run_wipe(&c, std::slice::from_ref(&f)).unwrap();
            assert!(!f.exists());
            assert_eq!(c.progress.lock().unwrap().done_bytes, 100_000 * passes as u64);
        }
        let mut m = JobManager::new(|| {});
        m.start(JobKind::Wipe, vec![dir.clone()], None, Default::default());
        wait(&m);
        assert!(!dir.exists());
        assert!(m.jobs()[0].progress().errors.is_empty());
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 0);
    }

    #[test]
    fn random_fill_is_not_constant() {
        let mut r = XorShift(42);
        let mut b = [0u8; 64];
        r.fill(&mut b);
        assert!(b.iter().any(|&x| x != b[0]));
    }
}
