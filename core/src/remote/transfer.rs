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
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;

use super::{file_name, join, Pool, RemoteEntry, Session};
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

fn tmp_sibling(target: &Path) -> PathBuf {
    let n = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    target.with_file_name(format!(".strela-{}-{n}.tmp", std::process::id()))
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
    let workers = pool.profile().connections.clamp(1, 16).min(tasks.len().max(1));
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
            if ctx.cancelled() || depth > 64 || !seen.insert(rdir.clone()) {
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
                        if e.is_dir && e.is_symlink {
                            // В ссылки на папки не заходим: там может быть что угодно и цикл.
                            ctx.update(|p| p.skipped += 1);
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

/// Имя с сервера годится как имя локального файла: без путей, дисков и «..».
fn safe_name(n: &str) -> bool {
    !n.is_empty() && n != "." && n != ".." && !n.contains(['/', '\\', ':', '\0'])
}

fn download_one(ctx: &Ctx, sess: &mut Session, t: &Task, conflict: Conflict, done: &Mutex<Vec<String>>) {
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
    let tmp = tmp_sibling(&target);
    let result = (|| -> io::Result<()> {
        let mut f = OpenOptions::new().create(true).write(true).truncate(true).open(&tmp)?;
        sess.run(|fs| {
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
        if t.size > 0 && got != t.size {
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
        finish_local(&tmp, &target, replace)
    })();
    match result {
        Ok(()) => {
            ctx.update(|p| p.done_items += 1);
            done.lock().unwrap().push(t.remote.clone());
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            if e.kind() != io::ErrorKind::Interrupted {
                fail(ctx, &name, &e);
            }
        }
    }
}

/// Временный файл → настоящее имя. Чужой файл без разрешения не затирается.
fn finish_local(tmp: &Path, target: &Path, replace: bool) -> io::Result<()> {
    if replace {
        return fs::rename(tmp, target);
    }
    match crate::sys::move_noreplace(tmp, target) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            // Имя заняли, пока качали: кладём рядом под новым именем.
            let other = unique_target(target);
            crate::sys::move_noreplace(tmp, &other)
        }
        Err(e) => Err(e),
    }
}

fn run_download(ctx: &Ctx, pool: &Pool, items: &[RemoteItem], dest: &Path, delete_source: bool) -> io::Result<()> {
    let mut sess = pool.take();
    let (files, dirs) = scan_remote(ctx, &mut sess, items, dest);
    pool.give(sess);
    ctx.checkpoint()?;
    for d in &dirs {
        if let Err(e) = fs::create_dir_all(d) {
            fail(ctx, &d.display().to_string(), &e);
        }
    }
    let total: u64 = files.iter().map(|t| t.size).sum();
    ctx.update(|p| {
        p.total_bytes = total;
        p.total_items = files.len() as u64;
    });
    let conflict = ctx.opts.conflict;
    let done: Mutex<Vec<String>> = Mutex::new(Vec::new());
    run_workers(ctx, pool, files, |sess, t| {
        if ctx.checkpoint().is_ok() {
            download_one(ctx, sess, &t, conflict, &done);
        }
    });
    ctx.checkpoint()?;
    if delete_source {
        // Удаляем на сервере только то, что точно скачано; пропущенное и новое остаётся.
        let done = done.into_inner().unwrap();
        let mut sess = pool.take();
        for p in &done {
            if let Err(e) = sess.run(|fs| fs.remove_file(p)) {
                if e.kind() != io::ErrorKind::NotFound {
                    fail(ctx, file_name(p), &e);
                }
            }
        }
        for it in items.iter().filter(|i| i.is_dir) {
            prune_remote(ctx, &mut sess, &it.path, 0);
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

fn scan_local(ctx: &Ctx, sources: &[PathBuf], dest: &str) -> (Vec<UpTask>, Vec<String>) {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for src in sources {
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Ok(md) = fs::metadata(src) else {
            fail(ctx, &name, &io::Error::new(io::ErrorKind::NotFound, "Файл недоступен"));
            continue;
        };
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
            if ctx.cancelled() || depth > 64 {
                continue;
            }
            dirs.push(rdir.clone());
            let Ok(rd) = fs::read_dir(&ldir) else {
                fail(ctx, &ldir.display().to_string(), &io::Error::other("Папка недоступна"));
                continue;
            };
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if crate::util::is_service_name(&n) {
                    continue;
                }
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_dir() {
                    stack.push((e.path(), join(&rdir, &n), depth + 1));
                } else if let Ok(md) = fs::metadata(e.path()) {
                    files.push(UpTask {
                        local: e.path(),
                        remote: join(&rdir, &n),
                        size: md.len(),
                        modified: md.modified().ok(),
                    });
                }
            }
        }
    }
    (files, dirs)
}

/// Создаёт папку на сервере; «уже есть» — не ошибка.
fn ensure_remote_dir(sess: &mut Session, path: &str) -> io::Result<()> {
    if sess.run(|fs| fs.mkdir(path)).is_ok() {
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
    done: &Mutex<Vec<PathBuf>>,
) {
    let name = file_name(&t.remote).to_string();
    let dir = super::parent(&t.remote);
    // Что уже лежит в папке назначения — читаем один раз на папку.
    // Решение об имени принимаем под замком: выбранные имена сразу резервируются.
    let mut g = existing.lock().unwrap();
    if !g.contains_key(&dir) {
        match sess.list(&dir) {
            Ok(l) => {
                g.insert(dir.clone(), l);
            }
            Err(e) => {
                // Не знаем, что лежит на сервере: не рискуем затереть чужое.
                drop(g);
                fail(ctx, &name, &e);
                return;
            }
        }
    }
    let listing = g.get_mut(&dir).expect("listed");
    let found = listing.iter().find(|e| e.name == name).cloned();
    let mut target = t.remote.clone();
    let mut replace = false;
    if let Some(e) = &found {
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
    let part = format!("{target}.strela-part");
    let result = (|| -> io::Result<()> {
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
        // Размер на сервере должен совпасть, прежде чем файл получит настоящее имя.
        if let Some(got) = sess.run(|fs| Ok(fs.size(&part)))? {
            if got != t.size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("На сервере {got} из {} байт", t.size),
                ));
            }
        }
        if replace {
            match sess.run(|fs| fs.remove_file(&target)) {
                Ok(()) => {}
                // Ответ на удаление мог потеряться при обрыве: файла уже нет — это то, что нужно.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        } else if sess.list(&dir)?.iter().any(|e| e.name == file_name(&target)) {
            // Пока грузили, имя заняли: FTP-серверы молча заменяют файл при переименовании.
            return Err(io::Error::other(format!(
                "Имя «{}» занято на сервере. Новая копия осталась как «{part}»",
                file_name(&target)
            )));
        }
        sess.run(|fs| fs.rename(&part, &target))
            .map_err(|e| io::Error::new(e.kind(), format!("{e}. Новая копия осталась на сервере как «{part}»")))
    })();
    match result {
        Ok(()) => {
            ctx.update(|p| p.done_items += 1);
            done.lock().unwrap().push(t.local.clone());
        }
        Err(e) => {
            if e.kind() == io::ErrorKind::Interrupted {
                let _ = sess.run(|fs| fs.remove_file(&part));
            } else {
                fail(ctx, &name, &e);
            }
        }
    }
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
    let (files, dirs) = scan_local(ctx, sources, dest);
    ctx.checkpoint()?;
    let mut sess = pool.take();
    for d in &dirs {
        if let Err(e) = ensure_remote_dir(&mut sess, d) {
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
    let done: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    let conflict = ctx.opts.conflict;
    run_workers(ctx, pool, files, |sess, t| {
        if ctx.checkpoint().is_ok() {
            upload_one(ctx, sess, &t, &existing, conflict, &done);
        }
    });
    ctx.checkpoint()?;
    if delete_source {
        // Стираем только файлы, которые точно легли на сервер; остальное остаётся на месте.
        let done = done.into_inner().unwrap();
        for f in &done {
            if let Err(e) = fs::remove_file(f) {
                fail(ctx, &f.display().to_string(), &e);
            }
        }
        for s in sources.iter().filter(|s| s.is_dir()) {
            prune_local(s, 0);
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
        let p = join(path, &e.name);
        if e.is_dir && !e.is_symlink {
            remove_tree(ctx, sess, &p, depth + 1)?;
        } else {
            sess.run(|fs| fs.remove_file(&p))?;
            ctx.update(|p| p.done_items += 1);
        }
    }
    sess.run(|fs| fs.remove_dir(path))
}

/// Убирает пустые папки на диске снизу вверх. Непустые остаются: `remove_dir` их не трогает.
fn prune_local(dir: &Path, depth: usize) {
    if depth > 64 {
        return;
    }
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                prune_local(&e.path(), depth + 1);
            }
        }
    }
    let _ = fs::remove_dir(dir);
}

/// То же на сервере; ссылки не трогаем.
fn prune_remote(ctx: &Ctx, sess: &mut Session, dir: &str, depth: usize) {
    if depth > 64 || ctx.cancelled() {
        return;
    }
    if let Ok(list) = sess.list(dir) {
        for e in list.iter().filter(|e| e.is_dir && !e.is_symlink) {
            prune_remote(ctx, sess, &join(dir, &e.name), depth + 1);
        }
    }
    let _ = sess.run(|fs| fs.remove_dir(dir));
}

fn run_delete(ctx: &Ctx, pool: &Pool, items: &[RemoteItem]) -> io::Result<()> {
    let mut sess = pool.take();
    for it in items {
        ctx.checkpoint()?;
        ctx.update(|p| p.current = file_name(&it.path).to_string());
        // Ссылка на папку: снимаем саму ссылку, содержимое цели не трогаем.
        let is_link = it.is_dir
            && sess
                .list(&super::parent(&it.path))
                .map(|l| l.iter().any(|e| e.name == file_name(&it.path) && e.is_symlink))
                .unwrap_or(false);
        let r = if is_link {
            sess.run(|fs| fs.remove_file(&it.path))
                .map(|_| ctx.update(|p| p.done_items += 1))
        } else if it.is_dir {
            remove_tree(ctx, &mut sess, &it.path, 0)
        } else {
            sess.run(|fs| fs.remove_file(&it.path))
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
        let taken = s
            .list(&super::parent(&to))
            .map(|l| l.iter().any(|e| e.name == file_name(&to)))
            .unwrap_or(false);
        let r = if taken {
            Err(io::Error::new(io::ErrorKind::AlreadyExists, "Такое имя уже есть"))
        } else {
            s.run(|fs| fs.rename(&from, &to))
        };
        pool.give(s);
        if let Err(e) = &r {
            fail(ctx, file_name(&from), e);
        }
        Ok(())
    })
}
