//! Переносимые инструменты: контрольные суммы, сравнение, отбор по условиям, создание файла.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use sha2::Digest;

use super::Sink;
use crate::util::format_size;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HashAlgo {
    Md5,
    Sha1,
    Sha256,
    Sha512,
}

impl HashAlgo {
    pub const ALL: [HashAlgo; 4] = [HashAlgo::Md5, HashAlgo::Sha1, HashAlgo::Sha256, HashAlgo::Sha512];

    pub fn title(self) -> &'static str {
        match self {
            HashAlgo::Md5 => "MD5",
            HashAlgo::Sha1 => "SHA-1",
            HashAlgo::Sha256 => "SHA-256",
            HashAlgo::Sha512 => "SHA-512",
        }
    }
}

fn digest_stream<D: Digest>(
    path: &Path,
    cancel: &dyn Fn() -> bool,
    on_bytes: &mut dyn FnMut(u64),
) -> io::Result<String> {
    let mut f = File::open(path)?;
    let mut d = D::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if cancel() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Отменено"));
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        d.update(&buf[..n]);
        on_bytes(n as u64);
    }
    Ok(d.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Контрольная сумма файла в шестнадцатеричном виде.
pub fn hash_file(path: &Path, algo: HashAlgo, cancel: &dyn Fn() -> bool) -> io::Result<String> {
    hash_file_progress(path, algo, cancel, &mut |_| {})
}

/// То же, но сообщает, сколько байт прочитано (для индикатора).
pub fn hash_file_progress(
    path: &Path,
    algo: HashAlgo,
    cancel: &dyn Fn() -> bool,
    on_bytes: &mut dyn FnMut(u64),
) -> io::Result<String> {
    match algo {
        HashAlgo::Md5 => digest_stream::<md5::Md5>(path, cancel, on_bytes),
        HashAlgo::Sha1 => digest_stream::<sha1::Sha1>(path, cancel, on_bytes),
        HashAlgo::Sha256 => digest_stream::<sha2::Sha256>(path, cancel, on_bytes),
        HashAlgo::Sha512 => digest_stream::<sha2::Sha512>(path, cancel, on_bytes),
    }
}

fn files_under(root: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 64 {
        return;
    }
    let Ok(rd) = fs::read_dir(root) else { return };
    for e in rd.flatten() {
        let Ok(t) = e.file_type() else { continue };
        if t.is_dir() {
            files_under(&e.path(), out, depth + 1);
        } else {
            out.push(e.path());
        }
    }
}

pub(super) fn run_hashes(paths: &[PathBuf], algos: &[HashAlgo], sink: &Sink) -> io::Result<()> {
    let algos: Vec<HashAlgo> = if algos.is_empty() {
        vec![HashAlgo::Sha256]
    } else {
        algos.to_vec()
    };
    let mut files = Vec::new();
    for p in paths {
        if p.is_dir() {
            files_under(p, &mut files, 0);
        } else {
            files.push(p.clone());
        }
    }
    let cancel = || sink.cancelled();
    let total: u64 = files
        .iter()
        .map(|f| fs::metadata(f).map(|m| m.len()).unwrap_or(0))
        .sum::<u64>()
        * algos.len() as u64;
    let mut read = 0u64;
    let mut done = 0;
    for f in &files {
        if sink.cancelled() {
            sink.line("Отменено");
            break;
        }
        sink.line(format!("{}", f.display()));
        sink.set_stage(format!("Файл {} из {}: {}", done + 1, files.len(), f.display()));
        for a in &algos {
            let base = read;
            let mut file_read = 0u64;
            let mut on = |n: u64| {
                file_read += n;
                sink.set_steps(base + file_read, total);
            };
            let res = hash_file_progress(f, *a, &cancel, &mut on);
            read = base + file_read;
            match res {
                Ok(h) => sink.line(format!("   {:<8} {h}", a.title())),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(()),
                Err(e) => {
                    sink.line(format!("   {:<8} ошибка: {e}", a.title()));
                    break;
                }
            }
        }
        done += 1;
    }
    sink.line(format!("Готово: файлов {done}"));
    Ok(())
}

/// Первое различие двух потоков: `None` — одинаковы.
pub fn first_difference(a: &Path, b: &Path, cancel: &dyn Fn() -> bool) -> io::Result<Option<u64>> {
    let (mut fa, mut fb) = (File::open(a)?, File::open(b)?);
    let (mut ba, mut bb) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    let mut offset = 0u64;
    loop {
        if cancel() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Отменено"));
        }
        let na = read_full(&mut fa, &mut ba)?;
        let nb = read_full(&mut fb, &mut bb)?;
        let n = na.min(nb);
        if let Some(i) = (0..n).find(|&i| ba[i] != bb[i]) {
            return Ok(Some(offset + i as u64));
        }
        if na != nb {
            return Ok(Some(offset + n as u64));
        }
        if na == 0 {
            return Ok(None);
        }
        offset += n as u64;
    }
}

fn read_full(f: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        let n = f.read(&mut buf[got..])?;
        if n == 0 {
            break;
        }
        got += n;
    }
    Ok(got)
}

/// Результат сравнения двух файлов или папок.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Diff {
    pub only_a: Vec<String>,
    pub only_b: Vec<String>,
    pub different: Vec<String>,
    pub same: usize,
}

fn tree(root: &Path) -> BTreeMap<String, PathBuf> {
    let mut v = Vec::new();
    files_under(root, &mut v, 0);
    v.into_iter()
        .filter_map(|p| {
            let rel = p.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
            Some((rel, p))
        })
        .collect()
}

/// Сравнивает два файла или две папки по содержимому.
pub fn compare_paths(a: &Path, b: &Path, cancel: &dyn Fn() -> bool) -> io::Result<Diff> {
    let mut d = Diff::default();
    match (a.is_dir(), b.is_dir()) {
        (false, false) => {
            if first_difference(a, b, cancel)?.is_some() {
                d.different.push(
                    a.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                );
            } else {
                d.same = 1;
            }
        }
        (true, true) => {
            let (ta, tb) = (tree(a), tree(b));
            for (rel, pa) in &ta {
                match tb.get(rel) {
                    None => d.only_a.push(rel.clone()),
                    Some(pb) => {
                        let (la, lb) = (fs::metadata(pa)?.len(), fs::metadata(pb)?.len());
                        if la != lb || first_difference(pa, pb, cancel)?.is_some() {
                            d.different.push(rel.clone());
                        } else {
                            d.same += 1;
                        }
                    }
                }
            }
            d.only_b = tb.keys().filter(|k| !ta.contains_key(*k)).cloned().collect();
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Сравнивать можно файл с файлом или папку с папкой",
            ))
        }
    }
    Ok(d)
}

pub(super) fn run_compare(a: &Path, b: &Path, sink: &Sink) -> io::Result<()> {
    sink.set_stage(format!("Сравниваю «{}» и «{}»…", a.display(), b.display()));
    sink.set_fraction(None);
    let cancel = || sink.cancelled();
    if a.is_file() && b.is_file() {
        match first_difference(a, b, &cancel) {
            Ok(None) => sink.line(format!("Файлы одинаковы ({} байт)", fs::metadata(a)?.len())),
            Ok(Some(off)) => sink.line(format!(
                "Файлы РАЗЛИЧАЮТСЯ: первое отличие на байте {off} (0x{off:X}); размеры {} и {} байт",
                fs::metadata(a)?.len(),
                fs::metadata(b)?.len()
            )),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => sink.line("Отменено"),
            Err(e) => return Err(e),
        }
        return Ok(());
    }
    let d = match compare_paths(a, b, &cancel) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::Interrupted => {
            sink.line("Отменено");
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    for (title, list) in [
        ("Только в первой", &d.only_a),
        ("Только во второй", &d.only_b),
        ("Различаются", &d.different),
    ] {
        for x in list.iter().take(500) {
            sink.line(format!("{title}: {x}"));
        }
        if list.len() > 500 {
            sink.line(format!("{title}: … и ещё {}", list.len() - 500));
        }
    }
    sink.line(format!(
        "Итог: одинаковых {}, различаются {}, только в первой {}, только во второй {}",
        d.same,
        d.different.len(),
        d.only_a.len(),
        d.only_b.len()
    ));
    Ok(())
}

/// Условия отбора файлов (как у `forfiles`).
#[derive(Clone, Debug, Default)]
pub struct Filter {
    /// Маски через `;` или `,`: `*.tmp;*.log`. Пусто — любые.
    pub mask: String,
    /// Старше стольких дней (по дате изменения).
    pub older_days: Option<u32>,
    /// Новее стольких дней.
    pub newer_days: Option<u32>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    pub recurse: bool,
}

impl Filter {
    /// Задано ли хоть одно условие (иначе «удалить всё» — опасная ошибка).
    pub fn is_restrictive(&self) -> bool {
        // «*», «*.*» и нули не ограничивают ничего: это «удалить всё».
        self.masks().iter().any(|m| !matches!(m.as_str(), "*" | "*.*"))
            || self.older_days.is_some_and(|d| d > 0)
            || self.newer_days.is_some()
            || self.min_size.is_some_and(|s| s > 0)
            || self.max_size.is_some()
    }

    fn masks(&self) -> Vec<String> {
        self.mask
            .split([';', ','])
            .map(|m| m.trim().to_lowercase())
            .filter(|m| !m.is_empty())
            .collect()
    }
}

fn mask_ok(masks: &[String], name: &str) -> bool {
    if masks.is_empty() {
        return true;
    }
    let lname = name.to_lowercase();
    masks.iter().any(|m| {
        if m.contains(['*', '?']) {
            crate::search::NameMatcher::new(m).matches(name)
        } else {
            *m == lname
        }
    })
}

const SELECT_LIMIT: usize = 200_000;

/// Файлы в `root`, подходящие под `f`. Ссылки на папки не обходятся.
pub fn select(root: &Path, f: &Filter) -> Vec<PathBuf> {
    let masks = f.masks();
    let now = SystemTime::now();
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            if out.len() >= SELECT_LIMIT {
                return out;
            }
            let Ok(t) = e.file_type() else { continue };
            if t.is_symlink() {
                continue;
            }
            if t.is_dir() {
                if f.recurse && depth < 64 {
                    stack.push((e.path(), depth + 1));
                }
                continue;
            }
            let Ok(md) = e.metadata() else { continue };
            let name = e.file_name().to_string_lossy().into_owned();
            if !mask_ok(&masks, &name) {
                continue;
            }
            let age = md
                .modified()
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .unwrap_or(Duration::ZERO);
            let days = age.as_secs() / 86_400;
            if f.older_days.is_some_and(|d| days < d as u64) || f.newer_days.is_some_and(|d| days >= d as u64) {
                continue;
            }
            if f.min_size.is_some_and(|s| md.len() < s) || f.max_size.is_some_and(|s| md.len() > s) {
                continue;
            }
            out.push(e.path());
        }
    }
    out.sort();
    out
}

pub(super) fn run_select(root: &Path, f: &Filter, sink: &Sink) -> io::Result<()> {
    sink.set_stage(format!("Поиск в «{}»…", root.display()));
    sink.set_fraction(None);
    let found = select(root, f);
    let mut total = 0u64;
    for p in found.iter().take(2000) {
        let size = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        total += size;
        sink.line(format!("{}  ({})", p.display(), format_size(size)));
    }
    if found.len() > 2000 {
        sink.line(format!("… и ещё {} файлов", found.len() - 2000));
    }
    sink.line(format!(
        "Найдено файлов: {} · размер {}",
        found.len(),
        format_size(total)
    ));
    Ok(())
}

pub(super) fn run_delete_by_filter(root: &Path, f: &Filter, sink: &Sink) -> io::Result<()> {
    if !f.is_restrictive() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Задайте хотя бы одно условие (маску, возраст или размер): без условий удалилось бы всё",
        ));
    }
    sink.set_stage("Ищу файлы по условиям…");
    sink.set_fraction(None);
    let found = select(root, f);
    let (mut ok, mut failed, mut bytes) = (0usize, 0usize, 0u64);
    for (i, p) in found.iter().enumerate() {
        if sink.cancelled() {
            sink.line("Отменено");
            break;
        }
        sink.set_stage(format!("Удаляю {} из {}: {}", i + 1, found.len(), p.display()));
        sink.set_steps(i as u64, found.len() as u64);
        let size = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        match super::win::remove_file_force(p) {
            Ok(()) => {
                ok += 1;
                bytes += size;
            }
            Err(e) => {
                failed += 1;
                sink.line(format!("{}: {e}", p.display()));
            }
        }
    }
    sink.line(format!(
        "Удалено файлов: {ok} ({}), не удалось: {failed}",
        format_size(bytes)
    ));
    Ok(())
}

pub(super) fn run_create_file(path: &Path, size: u64, sparse: bool, sink: &Sink) -> io::Result<()> {
    if path.exists() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Такой файл уже есть"));
    }
    let f = File::options().write(true).create_new(true).open(path)?;
    if sparse {
        // Признак надо поставить до выделения места.
        drop(f);
        super::win::set_sparse(path, true, sink)?;
        let f = File::options().write(true).open(path)?;
        f.set_len(size)?;
    } else {
        f.set_len(size)?;
    }
    sink.line(format!(
        "Создан файл «{}»: {} байт{}",
        path.display(),
        size,
        if sparse { ", разреженный" } else { "" }
    ));
    Ok(())
}
