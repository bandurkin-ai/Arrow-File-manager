//! Скачивание, загрузка и удаление на сервере как задания общей очереди: пауза, отмена, лимит
//! скорости и журнал те же, что у обычного копирования.
//!
//! Правила сохранности файлов:
//! * данные сначала пишутся во временный файл рядом с целью и получают настоящее имя, только когда
//!   получены целиком и размер совпал;
//! * существующий файл заменяется в самом конце; если замена не удалась, новая копия остаётся под
//!   временным именем, а в журнале написано, где она лежит;
//! * источник при «Переместить» удаляется только после успешной передачи **всех** файлов.

use std::collections::{HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;

use super::{file_name, join, safe_name, Pool, RemoteEntry, Session};
use crate::jobs::{Conflict, Ctx, JobKind, JobManager};
use crate::CopyOptions;

/// Что передавать: путь на сервере и его свойства из списка папки.
#[derive(Clone, Debug)]
pub struct RemoteItem {
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

struct Task {
    remote: String,
    local: PathBuf,
    size: u64,
    modified: Option<SystemTime>,
}

static NEXT_TMP: AtomicU64 = AtomicU64::new(1);

fn remote_stage(target: &str) -> String {
    let n = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    join(
        &super::parent(target),
        &format!(".strela-{}-{nonce}-{n}.part", std::process::id()),
    )
}

fn valid_remote_path(path: &str) -> io::Result<()> {
    if path.is_empty() || path == "/" || path.split('/').filter(|s| !s.is_empty()).any(|n| !safe_name(n)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Недопустимый путь на сервере",
        ));
    }
    Ok(())
}

fn local_link(md: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        md.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        md.file_type().is_symlink()
    }
}

fn local_parents(path: &Path) -> io::Result<()> {
    for p in path.ancestors().skip(1) {
        if p.as_os_str().is_empty() {
            continue;
        }
        match fs::symlink_metadata(p) {
            Ok(md) if local_link(&md) || !md.is_dir() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Недопустимая родительская папка на диске",
                ))
            }
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn remote_parent_safe(sess: &mut Session, path: &str) -> io::Result<()> {
    valid_remote_path(path)?;
    let mut prefix = if path.starts_with('/') {
        "/".to_string()
    } else {
        String::new()
    };
    let parts: Vec<_> = path.split('/').filter(|n| !n.is_empty()).collect();
    for name in parts.iter().take(parts.len().saturating_sub(1)) {
        let e = sess
            .list(if prefix.is_empty() { "." } else { &prefix })?
            .into_iter()
            .find(|e| &e.name == name)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Родительская папка на сервере исчезла"))?;
        if e.is_symlink || !e.is_dir {
            return Err(io::Error::other("Недопустимая родительская папка на сервере"));
        }
        prefix = join(&prefix, name);
    }
    Ok(())
}

fn remote_regular(sess: &mut Session, path: &str) -> io::Result<RemoteEntry> {
    remote_parent_safe(sess, path)?;
    let entry = sess
        .list(&super::parent(path))?
        .into_iter()
        .find(|e| e.name == file_name(path))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Источник на сервере исчез"))?;
    if entry.is_symlink {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Ссылки на сервере не передаются",
        ));
    }
    Ok(entry)
}

/// Compare streams without keeping the remote file in memory. Unknown sizes forbid moves.
fn verify_content(ctx: &Ctx, sess: &mut Session, remote: &str, local: &Path, size: u64) -> io::Result<()> {
    local_parents(local)?;
    let md = fs::symlink_metadata(local)?;
    if !md.is_file() || local_link(&md) || md.len() != size || remote_regular(sess, remote)?.is_dir {
        return Err(io::Error::other("Источник изменился перед переносом"));
    }
    if sess.run(|fs| Ok(fs.size(remote)))? != Some(size) {
        return Err(io::Error::other("Не удалось подтвердить размер на сервере"));
    }
    struct Compare {
        file: File,
        count: u64,
    }
    impl Write for Compare {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            let mut buf = [0u8; 65536];
            for chunk in data.chunks(buf.len()) {
                self.file.read_exact(&mut buf[..chunk.len()])?;
                if &buf[..chunk.len()] != chunk {
                    return Err(io::Error::other("Содержимое изменилось перед переносом"));
                }
            }
            self.count += data.len() as u64;
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    sess.run(|fs| {
        let mut out = Compare {
            file: File::open(local)?,
            count: 0,
        };
        fs.download(remote, &mut out, 0, &mut |_| ctx.checkpoint().is_ok())?;
        if out.count != size || out.file.read(&mut [0u8; 1])? != 0 {
            return Err(io::Error::other("Размер содержимого изменился"));
        }
        Ok(())
    })?;
    let after = fs::symlink_metadata(local)?;
    if after.len() != md.len()
        || after.modified().ok() != md.modified().ok()
        || local_link(&after)
        || sess.run(|fs| Ok(fs.size(remote)))? != Some(size)
    {
        return Err(io::Error::other("Файл изменился во время проверки"));
    }
    ctx.checkpoint()
}

/// «имя (2).ext» рядом с занятым `target`.
fn unique_target(target: &Path) -> PathBuf {
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    crate::util::unique_name(dir, &name)
}

fn effective(c: Conflict) -> Conflict {
    // Вопрос «что делать» в передачах по сети пока не задаётся: безопасный вариант — оба файла.
    if c == Conflict::Ask {
        Conflict::Rename
    } else {
        c
    }
}

/// Что делать с файлом назначения.
enum Plan {
    Write { target: PathBuf, replace: bool },
    Skip,
}

fn plan_local(target: &Path, conflict: Conflict, src_time: Option<SystemTime>) -> Plan {
    if fs::symlink_metadata(target).is_err() {
        return Plan::Write {
            target: target.to_path_buf(),
            replace: false,
        };
    }
    match effective(conflict) {
        Conflict::Skip => Plan::Skip,
        Conflict::Overwrite => Plan::Write {
            target: target.to_path_buf(),
            replace: true,
        },
        Conflict::OverwriteOlder => {
            let dst_time = fs::metadata(target).and_then(|m| m.modified()).ok();
            match (src_time, dst_time) {
                (Some(s), Some(d)) if s > d => Plan::Write {
                    target: target.to_path_buf(),
                    replace: true,
                },
                _ => Plan::Skip,
            }
        }
        _ => Plan::Write {
            target: unique_target(target),
            replace: false,
        },
    }
}

fn fail(ctx: &Ctx, name: &str, e: &io::Error) {
    ctx.update(|p| p.errors.push(format!("{name}: {e}")));
}

/// Запускает `workers` потоков, которые разбирают очередь задач.
fn run_workers<T: Send>(ctx: &Ctx, pool: &Pool, tasks: Vec<T>, work: impl Fn(&mut Session, T) + Sync) {
    let limit = if ctx.opts.economy { 2 } else { 16 };
    let workers = pool.profile().connections.clamp(1, limit).min(tasks.len().max(1));
    let queue = Mutex::new(VecDeque::from(tasks));
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                let mut sess = pool.take();
                loop {
                    if ctx.cancelled() {
                        break;
                    }
                    let Some(t) = queue.lock().unwrap().pop_front() else {
                        break;
                    };
                    work(&mut sess, t);
                }
                pool.give(sess);
            });
        }
    });
}

// ---------- скачивание ----------

/// Обходит папки на сервере: возвращает файлы, пустые папки (для создания) и общий размер.
fn scan_remote(ctx: &Ctx, sess: &mut Session, items: &[RemoteItem], dest: &Path) -> (Vec<Task>, Vec<PathBuf>) {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for it in items {
        let name = file_name(&it.path).to_string();
        if let Err(e) = valid_remote_path(&it.path).and_then(|_| remote_regular(sess, &it.path).map(|_| ())) {
            fail(ctx, &it.path, &e);
            continue;
        }
        if !it.is_dir {
            files.push(Task {
                remote: it.path.clone(),
                local: dest.join(&name),
                size: it.size,
                modified: it.modified,
            });
            continue;
        }
        // Ширина в глубину; ссылки-циклы отсекает множество посещённых путей и предел глубины.
        let mut stack = vec![(it.path.clone(), dest.join(&name), 0usize)];
        while let Some((rdir, ldir, depth)) = stack.pop() {
            if ctx.cancelled() {
                break;
            }
            if depth > 64 || !seen.insert(rdir.clone()) {
                fail(
                    ctx,
                    &rdir,
                    &io::Error::other("Превышена глубина вложенности или обнаружен цикл"),
                );
                continue;
            }
            dirs.push(ldir.clone());
            match sess.list(&rdir) {
                Ok(list) => {
                    for e in list {
                        if !safe_name(&e.name) {
                            fail(
                                ctx,
                                &e.name,
                                &io::Error::new(io::ErrorKind::InvalidData, "Недопустимое имя на сервере, пропущено"),
                            );
                            continue;
                        }
                        let rp = join(&rdir, &e.name);
                        let lp = ldir.join(&e.name);
                        if e.is_symlink {
                            // В ссылки на папки не заходим: там может быть что угодно и цикл.
                            fail(ctx, &rp, &io::Error::other("Ссылка на сервере пропущена"));
                            continue;
                        }
                        if e.is_dir {
                            stack.push((rp, lp, depth + 1));
                        } else {
                            files.push(Task {
                                remote: rp,
                                local: lp,
                                size: e.size,
                                modified: e.modified,
                            });
                        }
                    }
                }
                Err(e) => fail(ctx, &rdir, &e),
            }
        }
    }
    (files, dirs)
}

fn download_one(
    ctx: &Ctx,
    sess: &mut Session,
    t: &Task,
    conflict: Conflict,
    moving: bool,
    done: &Mutex<Vec<(String, PathBuf, u64)>>,
) {
    let name = file_name(&t.remote).to_string();
    let (target, replace) = match plan_local(&t.local, conflict, t.modified) {
        Plan::Skip => {
            ctx.update(|p| {
                p.skipped += 1;
                p.done_items += 1;
                p.done_bytes += t.size;
            });
            return;
        }
        Plan::Write { target, replace } => (target, replace),
    };
    ctx.update(|p| p.current = name.clone());
    let result = (|| -> io::Result<PathBuf> {
        local_parents(&target)?;
        let (mut stage, mut f) = crate::staging::LocalStage::create(&target)?;
        let mut attempts = 0;
        sess.run(|fs| {
            attempts += 1;
            // После обрыва продолжаем с того места, где остановились.
            let have = f.metadata()?.len();
            f.seek(SeekFrom::Start(have))?;
            fs.download(&t.remote, &mut f, have, &mut |n| {
                ctx.update(|p| p.done_bytes += n);
                ctx.throttle(n);
                !ctx.cancelled()
            })
        })?;
        let got = f.metadata()?.len();
        if got != t.size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Получено {got} из {} байт", t.size),
            ));
        }
        if let Some(m) = t.modified {
            let _ = f.set_modified(m);
        }
        f.sync_all()?;
        drop(f);
        if moving || ctx.opts.verify || attempts > 1 {
            verify_content(ctx, sess, &t.remote, stage.path(), t.size)?;
        }
        ctx.checkpoint()?;
        let published = finish_local(stage.path(), &target, replace)?;
        stage.disarm();
        Ok(published)
    })();
    match result {
        Ok(published) => {
            ctx.update(|p| p.done_items += 1);
            if moving {
                done.lock().unwrap().push((t.remote.clone(), published, t.size));
            }
        }
        Err(e) => {
            if e.kind() != io::ErrorKind::Interrupted {
                fail(ctx, &name, &e);
            }
        }
    }
}

/// Временный файл → настоящее имя. Чужой файл без разрешения не затирается.
fn finish_local(tmp: &Path, target: &Path, replace: bool) -> io::Result<PathBuf> {
    if replace {
        return fs::rename(tmp, target).map(|_| target.to_path_buf());
    }
    match crate::sys::move_noreplace(tmp, target) {
        Ok(()) => Ok(target.to_path_buf()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            // Имя заняли, пока качали: кладём рядом под новым именем.
            let other = unique_target(target);
            crate::sys::move_noreplace(tmp, &other).map(|_| other)
        }
        Err(e) => Err(e),
    }
}

fn run_download(ctx: &Ctx, pool: &Pool, items: &[RemoteItem], dest: &Path, delete_source: bool) -> io::Result<()> {
    let mut sess = pool.take();
    let (files, dirs) = scan_remote(ctx, &mut sess, items, dest);
    let mut cleanup_dirs = ctx.progress.lock().unwrap().errors.is_empty();
    pool.give(sess);
    ctx.checkpoint()?;
    for d in &dirs {
        ctx.checkpoint()?;
        if let Err(e) = local_parents(&d.join("placeholder"))
            .or_else(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    Ok(())
                } else {
                    Err(e)
                }
            })
            .and_then(|_| fs::create_dir_all(d))
        {
            cleanup_dirs = false;
            fail(ctx, &d.display().to_string(), &e);
        }
    }
    let total: u64 = files.iter().map(|t| t.size).sum();
    ctx.update(|p| {
        p.total_bytes = total;
        p.total_items = files.len() as u64;
    });
    let conflict = ctx.opts.conflict;
    let done: Mutex<Vec<(String, PathBuf, u64)>> = Mutex::new(Vec::new());
    run_workers(ctx, pool, files, |sess, t| {
        if ctx.checkpoint().is_ok() {
            download_one(ctx, sess, &t, conflict, delete_source, &done);
        }
    });
    ctx.checkpoint()?;
    if delete_source {
        // Удаляем на сервере только то, что точно скачано; пропущенное и новое остаётся.
        let done = done.into_inner().unwrap();
        let mut sess = pool.take();
        for (p, local, size) in &done {
            if let Err(e) =
                verify_content(ctx, &mut sess, p, local, *size).and_then(|_| sess.run_once(|fs| fs.remove_file(p)))
            {
                if e.kind() != io::ErrorKind::NotFound {
                    fail(ctx, file_name(p), &e);
                }
            }
        }
        // Only the directories recorded by the scan may be removed.
        for d in dirs.iter().rev().filter(|_| cleanup_dirs) {
            if ctx.checkpoint().is_err() {
                break;
            }
            if let Ok(relative) = d.strip_prefix(dest) {
                if let Some(root) = relative.components().next().and_then(|c| c.as_os_str().to_str()) {
                    if let Some(it) = items.iter().find(|i| i.is_dir && file_name(&i.path) == root) {
                        let suffix = relative
                            .components()
                            .skip(1)
                            .map(|c| c.as_os_str().to_string_lossy())
                            .collect::<Vec<_>>()
                            .join("/");
                        let path = if suffix.is_empty() {
                            it.path.clone()
                        } else {
                            join(&it.path, &suffix)
                        };
                        if remote_regular(&mut sess, &path).is_ok_and(|e| e.is_dir) {
                            let _ = sess.run_once(|fs| fs.remove_dir(&path));
                        }
                    }
                }
            }
        }
        pool.give(sess);
        if ctx.progress.lock().unwrap().skipped > 0 || !ctx.progress.lock().unwrap().errors.is_empty() {
            ctx.update(|p| p.note = "На сервере остались файлы, которые не скачаны".into());
        }
    }
    Ok(())
}

// ---------- загрузка ----------

struct UpTask {
    local: PathBuf,
    remote: String,
    size: u64,
    modified: Option<SystemTime>,
}

fn scan_local(ctx: &Ctx, sources: &[PathBuf], dest: &str) -> (Vec<UpTask>, Vec<String>, Vec<PathBuf>) {
    let mut local_dirs = Vec::new();
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for src in sources {
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !safe_name(&name) {
            fail(ctx, &name, &io::Error::other("Недопустимое имя источника"));
            continue;
        }
        if let Err(e) = local_parents(src) {
            fail(ctx, &name, &e);
            continue;
        }
        let Ok(md) = fs::symlink_metadata(src) else {
            fail(ctx, &name, &io::Error::new(io::ErrorKind::NotFound, "Файл недоступен"));
            continue;
        };
        if local_link(&md) || (!md.is_file() && !md.is_dir()) {
            fail(ctx, &name, &io::Error::other("Передаются только обычные файлы и папки"));
            continue;
        }
        if !md.is_dir() {
            files.push(UpTask {
                local: src.clone(),
                remote: join(dest, &name),
                size: md.len(),
                modified: md.modified().ok(),
            });
            continue;
        }
        let mut stack = vec![(src.clone(), join(dest, &name), 0usize)];
        while let Some((ldir, rdir, depth)) = stack.pop() {
            if ctx.cancelled() {
                break;
            }
            if depth > 64 {
                fail(ctx, &rdir, &io::Error::other("Превышена глубина вложенности"));
                continue;
            }
            if let Err(e) = local_parents(&ldir.join("placeholder")) {
                fail(ctx, &ldir.display().to_string(), &e);
                continue;
            }
            local_dirs.push(ldir.clone());
            dirs.push(rdir.clone());
            let Ok(rd) = fs::read_dir(&ldir) else {
                fail(ctx, &ldir.display().to_string(), &io::Error::other("Папка недоступна"));
                continue;
            };
            for result in rd {
                let e = match result {
                    Ok(e) => e,
                    Err(e) => {
                        fail(ctx, &ldir.display().to_string(), &e);
                        continue;
                    }
                };
                let n = e.file_name().to_string_lossy().into_owned();
                if crate::util::is_service_name(&n) {
                    continue;
                }
                if !safe_name(&n) {
                    fail(ctx, &n, &io::Error::other("Недопустимое имя источника"));
                    continue;
                }
                let ft = match e.file_type() {
                    Ok(ft) => ft,
                    Err(err) => {
                        fail(ctx, &n, &err);
                        continue;
                    }
                };
                let metadata = match fs::symlink_metadata(e.path()) {
                    Ok(md) => md,
                    Err(err) => {
                        fail(ctx, &n, &err);
                        continue;
                    }
                };
                if local_link(&metadata) || ft.is_symlink() || (!ft.is_file() && !ft.is_dir()) {
                    fail(ctx, &n, &io::Error::other("Ссылка или специальный файл пропущен"));
                    continue;
                }
                if ft.is_dir() {
                    stack.push((e.path(), join(&rdir, &n), depth + 1));
                } else {
                    match fs::symlink_metadata(e.path()) {
                        Ok(md) if md.is_file() && !local_link(&md) => files.push(UpTask {
                            local: e.path(),
                            remote: join(&rdir, &n),
                            size: md.len(),
                            modified: md.modified().ok(),
                        }),
                        Ok(_) => fail(ctx, &n, &io::Error::other("Источник изменился во время обхода")),
                        Err(err) => fail(ctx, &n, &err),
                    }
                }
            }
        }
    }
    (files, dirs, local_dirs)
}

/// Создаёт папку на сервере; «уже есть» — не ошибка.
fn ensure_remote_dir(sess: &mut Session, path: &str) -> io::Result<()> {
    remote_parent_safe(sess, path)?;
    if let Some(e) = sess
        .list(&super::parent(path))?
        .iter()
        .find(|e| e.name == file_name(path))
    {
        if e.is_symlink || !e.is_dir {
            return Err(io::Error::other("Недопустимая папка на сервере"));
        }
        return Ok(());
    }
    if sess.run_once(|fs| fs.mkdir(path)).is_ok() {
        return Ok(());
    }
    // Не вышло: возможно, папка уже есть. Проверим, прочитав её.
    sess.list(path).map(|_| ())
}

fn upload_one(
    ctx: &Ctx,
    sess: &mut Session,
    t: &UpTask,
    existing: &Mutex<std::collections::HashMap<String, Vec<RemoteEntry>>>,
    conflict: Conflict,
    moving: bool,
    done: &Mutex<Vec<(PathBuf, String, u64)>>,
) {
    let name = file_name(&t.remote).to_string();
    let dir = super::parent(&t.remote);
    if dir != "/" && dir != "." {
        if let Err(e) = remote_regular(sess, &dir).and_then(|e| {
            if e.is_dir {
                Ok(())
            } else {
                Err(io::Error::other("Назначение не является папкой"))
            }
        }) {
            fail(ctx, &name, &e);
            return;
        }
    }
    // Что уже лежит в папке назначения — читаем один раз на папку.
    // Решение об имени принимаем под замком: выбранные имена сразу резервируются.
    let cached = existing.lock().unwrap().contains_key(&dir);
    if !cached {
        match sess.list(&dir) {
            Ok(l) => {
                existing.lock().unwrap().entry(dir.clone()).or_insert(l);
            }
            Err(e) => {
                fail(ctx, &name, &e);
                return;
            }
        }
    }
    let mut g = existing.lock().unwrap();
    let listing = g.get_mut(&dir).expect("listed");
    let found = listing.iter().find(|e| e.name == name).cloned();
    let mut target = t.remote.clone();
    let mut replace = false;
    if let Some(e) = &found {
        if e.is_dir || e.is_symlink {
            drop(g);
            fail(ctx, &name, &io::Error::other("Недопустимое назначение на сервере"));
            return;
        }
        match effective(conflict) {
            Conflict::Skip => {
                ctx.update(|p| {
                    p.skipped += 1;
                    p.done_items += 1;
                    p.done_bytes += t.size;
                });
                return;
            }
            Conflict::Overwrite => replace = true,
            Conflict::OverwriteOlder => match (t.modified, e.modified) {
                (Some(s), Some(d)) if s > d => replace = true,
                _ => {
                    ctx.update(|p| {
                        p.skipped += 1;
                        p.done_items += 1;
                        p.done_bytes += t.size;
                    });
                    return;
                }
            },
            _ => {
                let taken: HashSet<&str> = listing.iter().map(|e| e.name.as_str()).collect();
                target = join(&dir, &unique_remote_name(&name, &taken));
            }
        }
    }
    if !replace {
        listing.push(RemoteEntry {
            name: file_name(&target).to_string(),
            is_dir: false,
            is_symlink: false,
            size: t.size,
            modified: None,
        });
    }
    drop(g);
    ctx.update(|p| p.current = name.clone());
    let part = remote_stage(&target);
    let result = (|| -> io::Result<()> {
        local_parents(&t.local)?;
        if moving {
            crate::sys::ensure_single_stream(&t.local)?;
        }
        let md = fs::symlink_metadata(&t.local)?;
        if !md.is_file() || local_link(&md) || md.len() != t.size {
            return Err(io::Error::other("Локальный источник изменился"));
        }
        let mut attempt = 0;
        sess.run(|fs| {
            let mut file = File::open(&t.local)?;
            let mut offset = 0;
            if attempt > 0 {
                // После обрыва смотрим, сколько уже лежит на сервере.
                if let Some(s) = fs.size(&part) {
                    if s <= t.size {
                        offset = s;
                    }
                }
            }
            attempt += 1;
            file.seek(SeekFrom::Start(offset))?;
            fs.upload(&part, &mut file, offset, &mut |n| {
                ctx.update(|p| p.done_bytes += n);
                ctx.throttle(n);
                !ctx.cancelled()
            })
        })?;
        if sess.run(|fs| Ok(fs.size(&part)))? != Some(t.size) {
            return Err(io::Error::other(
                "Не удалось подтвердить размер временного файла на сервере",
            ));
        }
        if moving || ctx.opts.verify || attempt > 1 {
            verify_content(ctx, sess, &part, &t.local, t.size)?;
        }
        ctx.checkpoint()?;
        if let Some(backup) = publish_remote(sess, &part, &target, replace)? {
            verify_content(ctx, sess, &target, &t.local, t.size)
                .map_err(|e| io::Error::new(e.kind(), format!("{e}; старая копия сохранена как {backup}")))?;
            ctx.checkpoint()?;
            sess.run_once(|fs| fs.remove_file(&backup))?;
        }
        Ok(())
    })();
    match result {
        Ok(()) => {
            ctx.update(|p| p.done_items += 1);
            if moving {
                done.lock().unwrap().push((t.local.clone(), target, t.size));
            }
        }
        Err(e) => {
            if e.kind() == io::ErrorKind::Interrupted {
                let _ = sess.run_once(|fs| fs.remove_file(&part));
            } else {
                fail(ctx, &name, &e);
            }
        }
    }
}

fn publish_remote(sess: &mut Session, part: &str, target: &str, replace: bool) -> io::Result<Option<String>> {
    let dir = super::parent(target);
    if replace {
        // Preserve the old destination until publication is confirmed.
        let backup = remote_stage(target);
        sess.run_once(|fs| fs.rename(target, &backup)).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("{e}; старая копия может находиться в {backup}; новая копия в {part}"),
            )
        })?;
        if let Err(e) = sess.run_once(|fs| fs.rename(part, target)) {
            // An error can mean the rename succeeded but its reply was lost. Never retry it.
            let _ = rollback_remote(sess, target, &backup);
            return Err(io::Error::new(
                e.kind(),
                format!("{e}; резервная копия в {backup}; загруженная копия может находиться в {part}"),
            ));
        }
        return Ok(Some(backup));
    } else {
        if sess.list(&dir)?.iter().any(|e| e.name == file_name(target)) {
            return Err(io::Error::other(format!(
                "Имя назначения занято; новая копия сохранена в {part}"
            )));
        }
        sess.run_once(|fs| fs.rename(part, target))?;
    }
    Ok(None)
}

fn rollback_remote(sess: &mut Session, target: &str, backup: &str) -> io::Result<()> {
    let listing = sess.list(&super::parent(target))?;
    if !listing.iter().any(|e| e.name == file_name(target)) && listing.iter().any(|e| e.name == file_name(backup)) {
        sess.run_once(|fs| fs.rename(backup, target))?;
    }
    Ok(())
}

/// «имя (2).ext», если «имя.ext» занято.
fn unique_remote_name(name: &str, taken: &HashSet<&str>) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..)
        .map(|n| format!("{stem} ({n}){ext}"))
        .find(|c| !taken.contains(c.as_str()))
        .expect("endless range")
}

fn run_upload(ctx: &Ctx, pool: &Pool, sources: &[PathBuf], dest: &str, delete_source: bool) -> io::Result<()> {
    let (files, dirs, local_dirs) = scan_local(ctx, sources, dest);
    let mut cleanup_dirs = ctx.progress.lock().unwrap().errors.is_empty();
    ctx.checkpoint()?;
    let mut sess = pool.take();
    for d in &dirs {
        ctx.checkpoint()?;
        if let Err(e) = ensure_remote_dir(&mut sess, d) {
            cleanup_dirs = false;
            fail(ctx, d, &e);
        }
    }
    pool.give(sess);
    let total: u64 = files.iter().map(|t| t.size).sum();
    ctx.update(|p| {
        p.total_bytes = total;
        p.total_items = files.len() as u64;
    });
    let existing = Mutex::new(std::collections::HashMap::new());
    let done: Mutex<Vec<(PathBuf, String, u64)>> = Mutex::new(Vec::new());
    let conflict = ctx.opts.conflict;
    run_workers(ctx, pool, files, |sess, t| {
        if ctx.checkpoint().is_ok() {
            upload_one(ctx, sess, &t, &existing, conflict, delete_source, &done);
        }
    });
    ctx.checkpoint()?;
    if delete_source {
        // Стираем только файлы, которые точно легли на сервер; остальное остаётся на месте.
        let done = done.into_inner().unwrap();
        let mut sess = pool.take();
        for (f, remote, size) in &done {
            if let Err(e) = crate::sys::ensure_single_stream(f)
                .and_then(|_| verify_content(ctx, &mut sess, remote, f, *size))
                .and_then(|_| crate::sys::ensure_single_stream(f))
                .and_then(|_| fs::remove_file(f))
            {
                fail(ctx, &f.display().to_string(), &e);
            }
        }
        pool.give(sess);
        for d in local_dirs.iter().rev().filter(|_| cleanup_dirs) {
            ctx.checkpoint()?;
            if local_parents(&d.join("placeholder")).is_ok() {
                let _ = fs::remove_dir(d);
            }
        }
        if ctx.progress.lock().unwrap().skipped > 0 || !ctx.progress.lock().unwrap().errors.is_empty() {
            ctx.update(|p| p.note = "Часть файлов не перенесена и осталась на месте".into());
        }
    }
    Ok(())
}

// ---------- удаление на сервере ----------

fn remove_tree(ctx: &Ctx, sess: &mut Session, path: &str, depth: usize) -> io::Result<()> {
    ctx.checkpoint()?;
    if depth > 64 {
        return Err(io::Error::other("Слишком глубокая вложенность"));
    }
    for e in sess.list(path)? {
        ctx.checkpoint()?;
        let p = join(path, &e.name);
        if e.is_dir && !e.is_symlink {
            remove_tree(ctx, sess, &p, depth + 1)?;
        } else {
            sess.run_once(|fs| fs.remove_file(&p))?;
            ctx.update(|p| p.done_items += 1);
        }
    }
    ctx.checkpoint()?;
    sess.run_once(|fs| fs.remove_dir(path))
}

fn run_delete(ctx: &Ctx, pool: &Pool, items: &[RemoteItem]) -> io::Result<()> {
    let mut sess = pool.take();
    for it in items {
        ctx.checkpoint()?;
        ctx.update(|p| p.current = file_name(&it.path).to_string());
        if let Err(e) = remote_parent_safe(&mut sess, &it.path) {
            fail(ctx, &it.path, &e);
            continue;
        }
        let entry = match sess.list(&super::parent(&it.path)) {
            Ok(l) => l.into_iter().find(|e| e.name == file_name(&it.path)),
            Err(e) => {
                fail(ctx, &it.path, &e);
                continue;
            }
        };
        let Some(entry) = entry else {
            continue;
        };
        let is_link = entry.is_symlink;
        let r = if is_link {
            sess.run_once(|fs| fs.remove_file(&it.path))
                .map(|_| ctx.update(|p| p.done_items += 1))
        } else if it.is_dir {
            remove_tree(ctx, &mut sess, &it.path, 0)
        } else {
            sess.run_once(|fs| fs.remove_file(&it.path))
                .map(|_| ctx.update(|p| p.done_items += 1))
        };
        if let Err(e) = r {
            if e.kind() == io::ErrorKind::Interrupted {
                break;
            }
            fail(ctx, file_name(&it.path), &e);
        }
    }
    pool.give(sess);
    Ok(())
}

// ---------- запуск заданий ----------

fn title_of(verb: &str, names: &[String], target: &str) -> String {
    let what = if names.len() == 1 {
        format!("«{}»", names[0])
    } else {
        format!("{} объектов", names.len())
    };
    if target.is_empty() {
        format!("{verb} {what}")
    } else {
        format!("{verb} {what} → {target}")
    }
}

/// Скачать `items` в локальную папку `dest`. `delete_source` — «Переместить».
pub fn start_download(
    jobs: &mut JobManager,
    pool: Pool,
    items: Vec<RemoteItem>,
    dest: PathBuf,
    opts: CopyOptions,
    delete_source: bool,
) -> u64 {
    let names: Vec<String> = items.iter().map(|i| file_name(&i.path).to_string()).collect();
    let verb = if delete_source {
        "Перенос с сервера"
    } else {
        "Скачивание"
    };
    let title = title_of(verb, &names, &dest.display().to_string());
    let d = dest.clone();
    jobs.start_custom(JobKind::Remote, title, Some(dest), opts, move |ctx| {
        run_download(ctx, &pool, &items, &d, delete_source)
    })
}

/// Загрузить локальные `sources` в папку `dest` на сервере.
pub fn start_upload(
    jobs: &mut JobManager,
    pool: Pool,
    sources: Vec<PathBuf>,
    dest: String,
    opts: CopyOptions,
    delete_source: bool,
) -> u64 {
    let names: Vec<String> = sources
        .iter()
        .map(|s| {
            s.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
        .collect();
    let verb = if delete_source {
        "Перенос на сервер"
    } else {
        "Загрузка"
    };
    let title = title_of(verb, &names, &format!("{}:{dest}", pool.profile().title()));
    jobs.start_custom(JobKind::Remote, title, None, opts, move |ctx| {
        run_upload(ctx, &pool, &sources, &dest, delete_source)
    })
}

/// Удалить `items` на сервере.
pub fn start_delete(jobs: &mut JobManager, pool: Pool, items: Vec<RemoteItem>) -> u64 {
    let names: Vec<String> = items.iter().map(|i| file_name(&i.path).to_string()).collect();
    let title = title_of("Удаление на сервере", &names, "");
    jobs.start_custom(JobKind::Remote, title, None, CopyOptions::default(), move |ctx| {
        run_delete(ctx, &pool, &items)
    })
}

/// Создать папку на сервере.
pub fn start_mkdir(jobs: &mut JobManager, pool: Pool, path: String) -> u64 {
    let title = format!("Новая папка «{}»", file_name(&path));
    jobs.start_custom(JobKind::Remote, title, None, CopyOptions::default(), move |ctx| {
        let mut s = pool.take();
        let r = ensure_remote_dir(&mut s, &path);
        pool.give(s);
        if let Err(e) = &r {
            fail(ctx, file_name(&path), e);
        }
        Ok(())
    })
}

/// Переименовать на сервере.
pub fn start_rename(jobs: &mut JobManager, pool: Pool, from: String, to: String) -> u64 {
    let title = format!("Переименование «{}» → «{}»", file_name(&from), file_name(&to));
    jobs.start_custom(JobKind::Remote, title, None, CopyOptions::default(), move |ctx| {
        let mut s = pool.take();
        // FTP-серверы молча заменяют существующий файл: сперва проверяем, свободно ли имя.
        let check = remote_parent_safe(&mut s, &from)
            .and_then(|_| remote_parent_safe(&mut s, &to))
            .and_then(|_| s.list(&super::parent(&to)))
            .map(|l| l.iter().any(|e| e.name == file_name(&to)));
        let r = if let Err(e) = check {
            Err(e)
        } else if check.unwrap_or(true) {
            Err(io::Error::new(io::ErrorKind::AlreadyExists, "Такое имя уже есть"))
        } else {
            s.run_once(|fs| fs.rename(&from, &to))
        };
        pool.give(s);
        if let Err(e) = &r {
            fail(ctx, file_name(&from), e);
        }
        Ok(())
    })
}

#[cfg(test)]
mod safety_tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;

    struct MemoryFs {
        files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
        renames: Arc<Mutex<Vec<(String, String)>>>,
        fail_publish: bool,
        commit_before_error: bool,
    }
    impl super::super::RemoteFs for MemoryFs {
        fn home(&mut self) -> io::Result<String> {
            Ok("/".into())
        }
        fn list(&mut self, _: &str) -> io::Result<Vec<RemoteEntry>> {
            Ok(self
                .files
                .lock()
                .unwrap()
                .iter()
                .map(|(p, v)| RemoteEntry {
                    name: file_name(p).into(),
                    size: v.len() as u64,
                    is_dir: false,
                    is_symlink: false,
                    modified: None,
                })
                .collect())
        }
        fn mkdir(&mut self, _: &str) -> io::Result<()> {
            unreachable!()
        }
        fn remove_file(&mut self, path: &str) -> io::Result<()> {
            self.files.lock().unwrap().remove(path);
            Ok(())
        }
        fn remove_dir(&mut self, _: &str) -> io::Result<()> {
            unreachable!()
        }
        fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
            self.renames.lock().unwrap().push((from.into(), to.into()));
            let fail = self.fail_publish && from == "/part";
            if !fail || self.commit_before_error {
                let mut files = self.files.lock().unwrap();
                let bytes = files
                    .remove(from)
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
                files.insert(to.into(), bytes);
            }
            if fail {
                Err(io::Error::new(io::ErrorKind::Interrupted, "injected lost reply"))
            } else {
                Ok(())
            }
        }
        fn size(&mut self, path: &str) -> Option<u64> {
            self.files.lock().unwrap().get(path).map(|v| v.len() as u64)
        }
        fn download(&mut self, _: &str, _: &mut dyn Write, _: u64, _: &mut dyn FnMut(u64) -> bool) -> io::Result<()> {
            unreachable!()
        }
        fn upload(&mut self, _: &str, _: &mut dyn Read, _: u64, _: &mut dyn FnMut(u64) -> bool) -> io::Result<()> {
            unreachable!()
        }
        fn keepalive(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn failed_replace_preserves_old_copy_and_rolls_back_after_reconnect() {
        check_failed_replace(false);
    }

    #[test]
    fn ambiguous_publish_is_not_replayed_or_rolled_back_over_new_target() {
        check_failed_replace(true);
    }

    fn check_failed_replace(commit: bool) {
        let files = Arc::new(Mutex::new(HashMap::from([
            ("/target".into(), b"old".to_vec()),
            ("/part".into(), b"new".to_vec()),
        ])));
        let renames = Arc::new(Mutex::new(Vec::new()));
        let make = |fail_publish| MemoryFs {
            files: files.clone(),
            renames: renames.clone(),
            fail_publish,
            commit_before_error: commit,
        };
        let mut sess = Session::with_fs(Box::new(make(true)));
        assert!(publish_remote(&mut sess, "/part", "/target", true).is_err());
        let backup = files
            .lock()
            .unwrap()
            .iter()
            .find(|(p, v)| p.as_str() != "/target" && v.as_slice() == b"old")
            .map(|(p, _)| p.clone())
            .unwrap();
        assert_eq!(
            renames
                .lock()
                .unwrap()
                .iter()
                .filter(|(from, _)| from == "/part")
                .count(),
            1
        );
        let mut reconnected = Session::with_fs(Box::new(make(false)));
        rollback_remote(&mut reconnected, "/target", &backup).unwrap();
        let state = files.lock().unwrap();
        assert_eq!(
            state.get("/target").unwrap().as_slice(),
            if commit { b"new" } else { b"old" }
        );
        if commit {
            assert_eq!(state.get(&backup).unwrap().as_slice(), b"old");
        } else {
            assert_eq!(state.get("/part").unwrap().as_slice(), b"new");
        }
    }

    #[test]
    fn staging_names_are_distinct_from_target_and_each_other() {
        let a = remote_stage("/target");
        let b = remote_stage("/target");
        assert_ne!(a, b);
        assert_ne!(a, "/target.strela-part");
        assert_eq!(super::super::parent(&a), "/");
    }
}
