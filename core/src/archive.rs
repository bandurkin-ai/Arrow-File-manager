//! Архивы как папки: оглавление читается один раз, содержимое распаковывается заданием
//! общей очереди (пауза, отмена, журнал — как у копирования).
//!
//! Пути внутри архива — строки с «/» без начальной косой черты: `папка/файл.txt`. Корень — `""`.
//! Опасные имена (`..`, абсолютные пути, диски) при чтении оглавления отбрасываются: распаковка
//! никогда не пишет за пределы выбранной папки.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use crate::jobs::{Conflict, Ctx, JobKind, JobManager};
use crate::CopyOptions;

mod external;
mod formats;
mod rar;
mod streams;
mod winrar;
pub use formats::{detect, format_of, Format};
const MAX_BYTES: u64 = 64 << 30;
const MAX_ITEMS: usize = 200_000;
fn limit_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Превышен лимит архива (64 ГиБ или 200 000 элементов)",
    )
}

/// Один элемент оглавления.
#[derive(Clone, Debug)]
pub struct Item {
    /// Путь внутри архива: `a/b/c.txt`.
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub encrypted: bool,
    /// Номер записи в архиве; у папок, которых в архиве нет явно, — `None`.
    index: Option<usize>,
}

impl Item {
    pub fn name(&self) -> &str {
        file_name(&self.path)
    }
}

/// Элемент папки внутри архива, как его показывает панель.
#[derive(Clone, Debug, PartialEq)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// Оглавление архива.
pub struct Archive {
    password: Option<zeroize::Zeroizing<String>>,
    scratch: Option<Arc<tempfile::TempDir>>,
    duplicate_files: bool,
    pub path: PathBuf,
    pub format: Format,
    /// Отсортировано по пути; папки, которые в архиве только подразумеваются, добавлены.
    items: Vec<Item>,
    /// Размер и время файла архива, когда читали оглавление: чтобы заметить, что его заменили.
    stamp: (u64, Option<SystemTime>),
}

impl std::fmt::Debug for Archive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Archive")
            .field("path", &self.path)
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

fn stamp_of(path: &Path) -> io::Result<(u64, Option<SystemTime>)> {
    let md = fs::metadata(path)?;
    Ok((md.len(), md.modified().ok()))
}

/// Последний компонент пути внутри архива.
pub fn file_name(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

/// Папка выше: `a/b/c` → `a/b`, `a` → `""`.
pub fn parent(p: &str) -> &str {
    p.rfind('/').map_or("", |i| &p[..i])
}

/// `dir` + `name` с «/».
pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// Безопасный путь внутри архива или `None`, если имя пытается выйти наружу.
fn clean(raw: &str) -> Option<String> {
    let raw = raw.replace('\\', "/");
    if raw.starts_with('/')
        || raw.contains(':')
        || raw.len() > 4096
        || raw.contains('\0')
        || raw.matches('/').count() > 128
    {
        return None;
    }
    let mut parts = Vec::new();
    for c in raw.split('/') {
        match c {
            "" | "." => {}
            ".." => return None,
            _ => parts.push(c),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Имя из ZIP: UTF-8, а если байты им не являются — кодовая страница DOS (cp866). Архивы,
/// собранные Проводником на русской Windows, хранят имена именно так.
fn zip_name(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        Err(_) => encoding_rs::IBM866.decode_without_bom_handling(raw).0.into_owned(),
    }
}

fn zip_time(t: zip::DateTime) -> Option<SystemTime> {
    // Время в ZIP — местное, без пояса.
    let days = days_from_civil(t.year() as i64, t.month() as u32, t.day() as u32);
    let secs = days * 86_400 + t.hour() as i64 * 3600 + t.minute() as i64 * 60 + t.second() as i64
        - crate::util::local_offset();
    u64::try_from(secs)
        .ok()
        .map(|s| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(s))
}

// Алгоритм Говарда Хиннанта: (год, месяц, день) → дни с 1970-01-01.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn zip_err(e: zip::result::ZipError) -> io::Error {
    use zip::result::ZipError;
    match e {
        ZipError::Io(e) => e,
        ZipError::InvalidPassword => io::Error::new(io::ErrorKind::PermissionDenied, "Неверный пароль архива"),
        ZipError::UnsupportedArchive(m) if m == ZipError::PASSWORD_REQUIRED => io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Файл в архиве зашифрован: требуется правильный пароль",
        ),
        ZipError::CompressionMethodNotSupported(m) => io::Error::new(
            io::ErrorKind::Unsupported,
            format!("Метод сжатия {m} не поддерживается"),
        ),
        e => io::Error::new(io::ErrorKind::InvalidData, format!("Архив повреждён: {e}")),
    }
}

fn sz_err(e: sevenz_rust2::Error) -> io::Error {
    use sevenz_rust2::Error as E;
    match e {
        E::Io(e, _) | E::FileOpen(e, _) => e,
        E::PasswordRequired | E::MaybeBadPassword(_) => io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Архив зашифрован: требуется правильный пароль",
        ),
        e => io::Error::new(io::ErrorKind::InvalidData, format!("Архив 7z: {e}")),
    }
}

impl Archive {
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::open_with_password(path, None)
    }
    pub fn keep_scratch(&mut self, dir: Arc<tempfile::TempDir>) {
        self.scratch = Some(dir)
    }
    fn password(&self) -> Option<&str> {
        self.password.as_ref().map(|p| p.as_str())
    }
    pub fn open_with_password(path: &Path, password: Option<&str>) -> io::Result<Self> {
        let stamp = stamp_of(path)?;
        let format = detect(path)
            .or_else(|| format_of(path))
            .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "Неизвестный формат архива"))?;
        let raw = match format {
            Format::Zip => read_zip(path)?,
            Format::SevenZ => read_7z(path, password)?,
            Format::Rar => rar::list(path, password)?,
            f if Format::WRITABLE.contains(&f) => streams::list(path, format)?,
            _ => external::list(path, format)?,
        };
        let mut map = BTreeMap::new();
        let mut total = 0u64;
        let mut duplicate_files = false;
        if raw.len() > MAX_ITEMS {
            return Err(limit_error());
        }
        for it in raw {
            if it.encrypted && !matches!(format, Format::Zip | Format::SevenZ | Format::Rar) {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Шифрование этого формата не поддерживается",
                ));
            }
            if it.encrypted && password.is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Требуется пароль архива",
                ));
            }
            total = total.checked_add(it.size).ok_or_else(limit_error)?;
            if total > MAX_BYTES {
                return Err(limit_error());
            }
            let mut d = parent(&it.path);
            while !d.is_empty() && !map.contains_key(d) {
                map.insert(
                    d.to_owned(),
                    Item {
                        path: d.to_owned(),
                        is_dir: true,
                        size: 0,
                        modified: None,
                        encrypted: false,
                        index: None,
                    },
                );
                d = parent(d);
            }
            if let Some(previous) = map.insert(it.path.clone(), it) {
                duplicate_files |= !previous.is_dir;
            }
            if map.len() > MAX_ITEMS {
                return Err(limit_error());
            }
        }
        Ok(Archive {
            password: password.map(|p| zeroize::Zeroizing::new(p.to_owned())),
            scratch: None,
            duplicate_files,
            path: path.to_path_buf(),
            format,
            items: map.into_values().collect(),
            stamp,
        })
    }

    /// Файл архива изменился с тех пор, как читали оглавление.
    pub fn is_stale(&self) -> bool {
        stamp_of(&self.path).map_or(true, |s| s != self.stamp)
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// Есть ли такая папка (`""` — корень).
    pub fn has_dir(&self, dir: &str) -> bool {
        dir.is_empty() || self.items.iter().any(|i| i.is_dir && i.path == dir)
    }

    /// Содержимое папки `dir` (`""` — корень).
    pub fn list(&self, dir: &str) -> io::Result<Vec<DirEntry>> {
        if !self.has_dir(dir) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("В архиве нет папки «{dir}»"),
            ));
        }
        Ok(self
            .items
            .iter()
            .filter(|i| parent(&i.path) == dir)
            .map(|i| DirEntry {
                name: i.name().to_string(),
                is_dir: i.is_dir,
                size: i.size,
                modified: i.modified,
            })
            .collect())
    }

    /// Элементы для распаковки `selected` (пути внутри архива, папки — со всем содержимым).
    /// Возвращает пары (элемент, путь относительно `base`).
    fn plan(&self, base: &str, selected: &[String]) -> Vec<(&Item, String)> {
        let roots: HashSet<_> = selected.iter().map(String::as_str).collect();
        self.items
            .iter()
            .filter_map(|it| {
                let mut ancestor = it.path.as_str();
                while !roots.contains(ancestor) {
                    if ancestor.is_empty() {
                        return None;
                    }
                    ancestor = parent(ancestor);
                }
                let rel = if base.is_empty() {
                    it.path.as_str()
                } else {
                    it.path.strip_prefix(base)?.strip_prefix('/')?
                };
                Some((it, rel.to_owned()))
            })
            .collect()
    }
}

fn read_zip(path: &Path) -> io::Result<Vec<Item>> {
    let mut z = zip::ZipArchive::new(File::open(path)?).map_err(zip_err)?;
    if z.len() > MAX_ITEMS {
        return Err(limit_error());
    }
    let mut out = Vec::with_capacity(z.len());
    for i in 0..z.len() {
        let f = z.by_index_raw(i).map_err(zip_err)?;
        if f.is_symlink() {
            continue;
        }
        let Some(p) = clean(&zip_name(f.name_raw())) else {
            continue;
        };
        out.push(Item {
            path: p,
            is_dir: f.is_dir(),
            size: if f.is_dir() { 0 } else { f.size() },
            modified: f.last_modified().and_then(zip_time),
            encrypted: f.encrypted(),
            index: Some(i),
        });
    }
    Ok(out)
}

fn read_7z(path: &Path, password: Option<&str>) -> io::Result<Vec<Item>> {
    let a =
        sevenz_rust2::Archive::open_with_password(path, &sevenz_rust2::Password::from(password.unwrap_or_default()))
            .map_err(sz_err)?;
    if a.files.len() > MAX_ITEMS {
        return Err(limit_error());
    }
    let mut out = Vec::with_capacity(a.files.len());
    for (i, f) in a.files.iter().enumerate() {
        if f.is_anti_item {
            continue;
        }
        let Some(p) = clean(&f.name) else { continue };
        out.push(Item {
            path: p,
            is_dir: f.is_directory,
            size: if f.is_directory { 0 } else { f.size },
            modified: f.has_last_modified_date.then(|| SystemTime::from(f.last_modified_date)),
            encrypted: a.is_file_encrypted(i),
            index: Some(i),
        });
    }
    Ok(out)
}

// ---------- распаковка ----------

/// Имя, которое Windows примет: запрещённые знаки заменяются на «_», хвостовые точки и пробелы
/// убираются.
fn win_safe(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let t = s.trim_end_matches(['.', ' ']);
    if t.is_empty() {
        return "_".into();
    }
    let stem = t
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            });
    if device {
        format!("_{t}")
    } else {
        t.to_string()
    }
}

fn local_path(dest: &Path, rel: &str) -> PathBuf {
    let mut p = dest.to_path_buf();
    for c in rel.split('/') {
        p.push(win_safe(c));
    }
    p
}

fn is_link_or_reparse(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn checked_dir(path: &Path, create: bool) -> io::Result<()> {
    let ancestors: Vec<_> = path.ancestors().collect();
    for dir in ancestors.into_iter().rev().filter(|p| !p.as_os_str().is_empty()) {
        let metadata = match fs::symlink_metadata(dir) {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                match fs::create_dir(dir) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
                fs::symlink_metadata(dir)?
            }
            result => result?,
        };
        if !metadata.is_dir() || is_link_or_reparse(&metadata) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Недопустимый каталог: {}", dir.display()),
            ));
        }
    }
    Ok(())
}

/// Куда писать файл, или `None` — пропустить.
fn target_for(path: &Path, conflict: Conflict, src_time: Option<SystemTime>) -> Option<(PathBuf, bool)> {
    let Ok(md) = fs::symlink_metadata(path) else {
        return Some((path.to_path_buf(), false));
    };
    if md.is_dir() {
        // Файл не может заменить папку: кладём рядом под новым именем.
        let name = path.file_name()?.to_string_lossy().into_owned();
        return Some((
            crate::util::unique_name_with(path.parent()?, &name, |p| fs::symlink_metadata(p).is_ok()),
            false,
        ));
    }
    match conflict {
        Conflict::Skip => None,
        Conflict::Overwrite => Some((path.to_path_buf(), true)),
        Conflict::OverwriteOlder => match (src_time, md.modified().ok()) {
            (Some(s), Some(d)) if s > d => Some((path.to_path_buf(), true)),
            _ => None,
        },
        // «Спросить» в распаковке пока не задаётся: безопасный вариант — сохранить оба файла.
        _ => {
            let name = path.file_name()?.to_string_lossy().into_owned();
            Some((
                crate::util::unique_name_with(path.parent()?, &name, |p| fs::symlink_metadata(p).is_ok()),
                false,
            ))
        }
    }
}

/// Пишет поток `src` в файл `rel` внутри `dest`: сначала во временный файл, потом под настоящим
/// именем. Возвращает итоговый путь (`None` — пропущен).
fn write_one(
    ctx: &Ctx,
    dest: &Path,
    rel: &str,
    it: &Item,
    src: &mut dyn Read,
    conflict: Conflict,
) -> io::Result<Option<PathBuf>> {
    let want = local_path(dest, rel);
    let dir = want
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    checked_dir(dir, true)?;
    let Some((target, replace)) = target_for(&want, conflict, it.modified) else {
        ctx.update(|p| {
            p.skipped += 1;
            p.done_bytes += it.size;
            p.done_items += 1;
        });
        return Ok(None);
    };
    let mut out = tempfile::Builder::new().prefix(".strela-").tempfile_in(dir)?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut got = 0u64;
    loop {
        ctx.checkpoint()?;
        let n = (buf.len() as u64).min((it.size - got).saturating_add(1)) as usize;
        let k = src.read(&mut buf[..n])?;
        if k == 0 {
            break;
        }
        if k as u64 > it.size - got {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Размер распакованных данных превышает заявленный размер",
            ));
        }
        out.write_all(&buf[..k])?;
        got += k as u64;
        ctx.update(|p| p.done_bytes += k as u64);
        ctx.throttle(k as u64);
    }
    if got != it.size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("распаковано {got} из {} байт", it.size),
        ));
    }
    if let Some(t) = it.modified {
        let _ = out.as_file().set_modified(t);
    }
    checked_dir(dir, false)?;
    if replace {
        out.persist(&target).map_err(|e| e.error)?;
    } else {
        out.persist_noclobber(&target).map_err(|e| e.error)?;
    }
    ctx.update(|p| p.done_items += 1);
    Ok(Some(target))
}

/// Распаковывает `selected` (пути внутри архива) из папки архива `base` в `dest`.
/// Возвращает пути распакованных файлов.
pub(crate) fn extract(
    ctx: &Ctx,
    arc: &Archive,
    base: &str,
    selected: &[String],
    dest: &Path,
) -> io::Result<Vec<PathBuf>> {
    let plan = arc.plan(base, selected);
    let files: Vec<&(&Item, String)> = plan.iter().filter(|(i, _)| !i.is_dir).collect();
    ctx.update(|p| {
        p.total_bytes = files.iter().map(|(i, _)| i.size).sum();
        p.total_items = files.len() as u64;
    });
    checked_dir(dest, true)?;
    for (it, rel) in plan.iter().filter(|(i, _)| i.is_dir) {
        let d = local_path(dest, rel);
        if let Err(e) = checked_dir(&d, true) {
            ctx.error(format!("{}: {e}", it.path));
        }
    }
    let conflict = match ctx.opts.conflict {
        Conflict::Ask => Conflict::Rename,
        c => c,
    };
    let mut written = Vec::new();
    let put = |it: &Item, rel: &str, src: &mut dyn Read| -> io::Result<()> {
        ctx.update(|p| p.current = it.name().to_string());
        match write_one(ctx, dest, rel, it, src, conflict) {
            Ok(Some(p)) => written.push(p),
            Ok(None) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
            Err(e) => ctx.error(format!("{}: {e}", it.path)),
        }
        Ok(())
    };
    decode(ctx, arc, &files, put)?;
    Ok(written)
}

fn decode(
    ctx: &Ctx,
    arc: &Archive,
    files: &[&(&Item, String)],
    mut put: impl FnMut(&Item, &str, &mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    if arc.is_stale() {
        return Err(io::Error::other("Архив изменился. Откройте его заново"));
    }
    match arc.format {
        Format::Rar => rar::extract(ctx, arc, files, &mut put)?,
        Format::Zip => {
            let mut z = zip::ZipArchive::new(File::open(&arc.path)?).map_err(zip_err)?;
            for (it, rel) in files {
                ctx.checkpoint()?;
                let Some(i) = it.index else { continue };
                match if let Some(pass) = arc.password() {
                    z.by_index_decrypt(i, pass.as_bytes())
                } else {
                    z.by_index(i)
                } {
                    Ok(mut f) => put(it, rel, &mut f)?,
                    Err(e) => return Err(zip_err(e)),
                }
            }
        }
        Format::SevenZ => {
            use sevenz_rust2::{ArchiveReader, EntryDecision, Password};
            // Номер записи → куда её писать. В «сплошном» 7z данные идут одним потоком, поэтому
            // читаем всё по порядку и останавливаемся, когда нужные файлы закончились.
            let mut want: std::collections::HashMap<usize, (&Item, &str)> = files
                .iter()
                .filter_map(|(it, rel)| Some((it.index?, (*it, rel.as_str()))))
                .collect();
            if !want.is_empty() {
                let mut r = ArchiveReader::open(&arc.path, Password::from(arc.password().unwrap_or_default()))
                    .map_err(sz_err)?;
                let mut index = std::collections::HashMap::new();
                for (i, f) in r.archive().files.iter().enumerate() {
                    index.insert(f as *const _ as usize, i);
                }
                let mut stop: Option<io::Error> = None;
                let res = r.for_each_entries_with_decision(|entry, data| {
                    if ctx.cancelled() {
                        return Ok(EntryDecision::Stop);
                    }
                    let Some(i) = index.get(&(entry as *const _ as usize)).copied() else {
                        return Ok(EntryDecision::Continue);
                    };
                    if let Some((it, rel)) = want.remove(&i) {
                        if let Err(e) = put(it, rel, data) {
                            stop = Some(e);
                            return Ok(EntryDecision::Stop);
                        }
                    }
                    Ok(if want.is_empty() {
                        EntryDecision::Stop
                    } else {
                        EntryDecision::Continue
                    })
                });
                if let Some(e) = stop {
                    return Err(e);
                }
                ctx.checkpoint()?;
                res.map_err(sz_err)?;
                if !want.is_empty() {
                    return Err(io::Error::other("Не все записи найдены в 7z"));
                }
            }
        }
        f if Format::WRITABLE.contains(&f) => streams::extract(ctx, arc, files, &mut put)?,
        _ => external::extract(ctx, arc, files, &mut put)?,
    }
    ctx.checkpoint()
}

fn verify(ctx: &Ctx, arc: &Archive) -> io::Result<()> {
    if arc.duplicate_files {
        return Err(io::Error::other("Невозможно проверить все файлы с одинаковыми путями"));
    }
    let plan: Vec<_> = arc
        .items
        .iter()
        .filter(|it| !it.is_dir)
        .map(|it| (it, it.path.clone()))
        .collect();
    let files: Vec<_> = plan.iter().collect();
    ctx.update(|p| {
        p.total_items = files.len() as u64;
        p.total_bytes = plan.iter().map(|(it, _)| it.size).sum();
    });
    let mut buf = vec![0; 131072];
    decode(ctx, arc, &files, |it, _, src| {
        ctx.update(|p| p.current = it.path.clone());
        let mut n = 0;
        loop {
            ctx.checkpoint()?;
            let got = src.read(&mut buf)?;
            if got == 0 {
                break;
            }
            n += got as u64;
            if n > it.size {
                return Err(limit_error());
            }
            ctx.update(|p| p.done_bytes += got as u64);
        }
        if n != it.size {
            return Err(io::Error::other(format!("Ошибка размера {}", it.path)));
        }
        ctx.update(|p| p.done_items += 1);
        Ok(())
    })
}

/// Задание «распаковать»: `selected` — пути внутри архива, `base` — папка архива, которая
/// показана в панели (её содержимое ложится прямо в `dest`).
pub fn start_extract(
    jobs: &mut JobManager,
    arc: std::sync::Arc<Archive>,
    base: String,
    selected: Vec<String>,
    dest: PathBuf,
    opts: CopyOptions,
) -> u64 {
    let what = if selected.len() == 1 {
        format!("«{}»", file_name(&selected[0]))
    } else {
        format!("{} объектов", selected.len())
    };
    let arc_name = arc
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let title = format!("Распаковка {what} из «{arc_name}» → {}", dest.display());
    let d = dest.clone();
    jobs.start_custom(JobKind::Extract, title, Some(dest), opts, move |ctx| {
        extract(ctx, &arc, &base, &selected, &d).map(|_| ())
    })
}

/// Куда распаковать весь архив в `dest`: если в корне архива одна папка — прямо в `dest`, иначе
/// в подпапку с именем архива (чтобы не высыпать сотню файлов в чужую папку).
pub fn unpack_dir(arc: &Archive, dest: &Path) -> PathBuf {
    let roots = arc.items.iter().filter(|i| !i.path.contains('/')).count();
    let single_dir = roots == 1 && arc.items.iter().any(|i| i.is_dir && !i.path.contains('/'));
    if single_dir {
        return dest.to_path_buf();
    }
    let stem = arc
        .path
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "архив".into());
    crate::util::unique_name(dest, &win_safe(&stem))
}

/// Задание «распаковать архив целиком» (Alt+F9): оглавление читается уже в задании.
pub fn start_unpack(jobs: &mut JobManager, file: PathBuf, dest: PathBuf, opts: CopyOptions) -> u64 {
    start_read(jobs, file, dest, opts, None, false)
}
pub fn start_read(
    jobs: &mut JobManager,
    file: PathBuf,
    dest: PathBuf,
    opts: CopyOptions,
    password: Option<String>,
    test: bool,
) -> u64 {
    let password = password.map(zeroize::Zeroizing::new);
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let title = if test {
        format!("Проверка «{name}»")
    } else {
        format!("Распаковка «{name}» → {}", dest.display())
    };
    jobs.start_custom(
        JobKind::Extract,
        title,
        (!test).then(|| dest.clone()),
        opts,
        move |ctx| {
            let arc = Archive::open_with_password(&file, password.as_ref().map(|s| s.as_str()))?;
            if test {
                return verify(ctx, &arc);
            }
            let roots: Vec<String> = arc
                .items
                .iter()
                .filter(|i| !i.path.contains('/'))
                .map(|i| i.path.clone())
                .collect();
            let target = unpack_dir(&arc, &dest);
            extract(ctx, &arc, "", &roots, &target).map(|_| ())
        },
    )
}

/// Распаковывает один файл во временную папку (чтобы открыть его программой). Блокирующий вызов:
/// зовите из фонового потока.
pub fn extract_to_temp(arc: &Archive, inner: &str) -> io::Result<PathBuf> {
    let (dir, path) = extract_to_scratch(arc, inner)?;
    let _ = dir.keep();
    Ok(path)
}
fn private_temp() -> tempfile::Builder<'static, 'static> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".strela-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder
}

pub fn extract_to_scratch(arc: &Archive, inner: &str) -> io::Result<(tempfile::TempDir, PathBuf)> {
    extract_preview(arc, inner, Arc::default())
}

pub fn extract_preview(
    arc: &Archive,
    inner: &str,
    cancel: Arc<std::sync::atomic::AtomicBool>,
) -> io::Result<(tempfile::TempDir, PathBuf)> {
    let mut ctx = Ctx::detached();
    ctx.cancel = cancel;
    ctx.checkpoint()?;
    let index = arc
        .items
        .binary_search_by(|it| it.path.as_str().cmp(inner))
        .map_err(|_| io::Error::new(io::ErrorKind::NotFound, format!("В архиве нет файла «{inner}»")))?;
    let item = &arc.items[index];
    if item.is_dir || item.size > 1 << 30 {
        return Err(io::Error::other("Для просмотра нужен файл до 1 ГиБ"));
    }
    let dir = private_temp().tempdir()?;
    let mut written = None;
    // Выбираем одну запись по индексу, даже если есть другие пути с таким же префиксом.
    decode(&ctx, arc, &[&(item, item.name().to_owned())], |it, rel, src| {
        written = write_one(&ctx, dir.path(), rel, it, src, Conflict::Rename)?;
        Ok(())
    })?;
    written
        .map(|p| (dir, p))
        .ok_or_else(|| io::Error::other("Не удалось извлечь файл для просмотра"))
}

// ---------- упаковка ----------

/// Насколько сильно сжимать.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Level {
    /// Без сжатия: только сложить в один файл.
    Store,
    Fast,
    #[default]
    Normal,
    Max,
}

impl Level {
    pub const ALL: [Level; 4] = [Level::Store, Level::Fast, Level::Normal, Level::Max];

    pub fn title(self) -> &'static str {
        match self {
            Level::Store => "Без сжатия",
            Level::Fast => "Быстрое",
            Level::Normal => "Обычное",
            Level::Max => "Максимальное",
        }
    }
}

/// Файл или папка, которые лягут в архив.
struct Source {
    local: PathBuf,
    name: String,
    is_dir: bool,
    size: u64,
    modified: Option<SystemTime>,
}

/// Обходит `sources`: имена в архиве — относительно папки, где лежит каждый источник.
fn scan_sources(ctx: &Ctx, sources: &[PathBuf], skip: &Path) -> io::Result<Vec<Source>> {
    let mut out = Vec::new();
    let mut stack: Vec<(PathBuf, String)> = Vec::new();
    for s in sources {
        let name = s
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "диск".into());
        stack.push((s.clone(), name));
    }
    while let Some((p, name)) = stack.pop() {
        ctx.checkpoint()?;
        if p == skip {
            continue;
        }
        let md = fs::symlink_metadata(&p)?;
        if is_link_or_reparse(&md) || !(md.is_file() || md.is_dir()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Нельзя упаковать ссылку или специальный файл «{}»", p.display()),
            ));
        }
        if md.is_dir() {
            for entry in fs::read_dir(&p)? {
                let e = entry?;
                let n = e.file_name().to_string_lossy().into_owned();
                if !crate::util::is_service_name(&n) {
                    stack.push((e.path(), format!("{name}/{n}")));
                }
            }
        }
        out.push(Source {
            local: p,
            name,
            is_dir: md.is_dir(),
            size: if md.is_dir() { 0 } else { md.len() },
            modified: md.modified().ok(),
        });
    }
    // Папки раньше своего содержимого, порядок стабилен.
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Читает файл с учётом прогресса, паузы и отмены. Файл открывается при первом чтении: в «сплошной»
/// 7z передаются сразу все источники, а держать открытыми тысячи файлов нельзя.
struct Feed<'a> {
    ctx: &'a Ctx,
    path: PathBuf,
    name: String,
    file: Option<File>,
    finished: bool,
    remaining: u64,
}

impl<'a> Feed<'a> {
    fn new(ctx: &'a Ctx, it: &Source) -> Self {
        Self {
            ctx,
            path: it.local.clone(),
            name: it.name.clone(),
            file: None,
            remaining: it.size,
            finished: false,
        }
    }
}
impl Read for Feed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished || buf.is_empty() {
            return Ok(0);
        }
        // io::copy повторяет Interrupted. Отмена должна завершить чтение.
        self.ctx.checkpoint().map_err(io::Error::other)?;
        if self.file.is_none() {
            self.ctx.update(|p| p.current = self.name.clone());
            let md = fs::symlink_metadata(&self.path)?;
            if is_link_or_reparse(&md) || !md.is_file() || md.len() != self.remaining {
                return Err(io::Error::other(format!(
                    "Исходный файл изменился: {}",
                    self.path.display()
                )));
            }
            self.file = Some(File::open(&self.path)?);
        }
        let n = self.file.as_mut().unwrap().read(buf)?;
        if (n == 0 && self.remaining != 0) || n as u64 > self.remaining {
            return Err(io::Error::other(format!(
                "Размер файла изменился: {}",
                self.path.display()
            )));
        }
        self.remaining -= n as u64;
        if n == 0 {
            self.file = None;
            self.finished = true;
            self.ctx.update(|p| p.done_items += 1);
        } else {
            self.ctx.update(|p| p.done_bytes += n as u64);
            self.ctx.throttle(n as u64);
        }
        Ok(n)
    }
}

fn zip_datetime(t: Option<SystemTime>) -> Option<zip::DateTime> {
    let secs = t?.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs() as i64 + crate::util::local_offset();
    let (y, m, d) = crate::util::civil_from_days(secs.div_euclid(86_400));
    let r = secs.rem_euclid(86_400);
    zip::DateTime::from_date_and_time(
        u16::try_from(y).ok()?,
        m as u8,
        d as u8,
        (r / 3600) as u8,
        ((r % 3600) / 60) as u8,
        (r % 60) as u8,
    )
    .ok()
}

fn write_zip(ctx: &Ctx, items: &[Source], out: File, level: Level) -> io::Result<()> {
    use zip::write::SimpleFileOptions;
    use zip::CompressionMethod;
    let mut w = zip::ZipWriter::new(io::BufWriter::with_capacity(1 << 20, out));
    let base = match level {
        Level::Store => SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        Level::Fast => SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(1)),
        Level::Normal => SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6)),
        Level::Max => SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(9)),
    };
    for it in items {
        ctx.checkpoint()?;
        let mut o = base.large_file(it.size >= 0xFFFF_0000);
        if let Some(t) = zip_datetime(it.modified) {
            o = o.last_modified_time(t);
        }
        if it.is_dir {
            w.add_directory(format!("{}/", it.name), o).map_err(zip_err)?;
            continue;
        }
        w.start_file(it.name.as_str(), o).map_err(zip_err)?;
        let mut feed = Feed::new(ctx, it);
        io::copy(&mut feed, &mut w)?;
    }
    w.finish()
        .map_err(zip_err)?
        .into_inner()
        .map_err(|e| e.into_error())?
        .sync_all()
}

fn write_7z(ctx: &Ctx, items: &[Source], out: File, level: Level) -> io::Result<()> {
    use sevenz_rust2::encoder_options::{EncoderOptions, Lzma2Options};
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, SourceReader};
    let mut w = ArchiveWriter::new(out).map_err(sz_err)?;
    let method = match level {
        Level::Store => EncoderConfiguration::new(EncoderMethod::COPY),
        l => {
            let preset = match l {
                Level::Fast => 1,
                Level::Max => 9,
                _ => 6,
            };
            // Несколько потоков: куски по 4 словаря — почти без потери степени сжатия.
            let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 8) as u32;
            let opts = if threads > 1 {
                Lzma2Options::from_level_mt(preset, threads, 0)
            } else {
                Lzma2Options::from_level(preset)
            };
            EncoderConfiguration::new(EncoderMethod::LZMA2).with_options(EncoderOptions::Lzma2(opts))
        }
    };
    w.set_content_methods(vec![method]);
    let mut entries = Vec::new();
    let mut readers = Vec::new();
    for it in items {
        let mut e = ArchiveEntry::from_path(&it.local, it.name.clone());
        e.name = it.name.clone();
        if it.is_dir {
            w.push_archive_entry::<&[u8]>(e, None).map_err(sz_err)?;
        } else if it.size == 0 {
            // Пустые файлы — без потока данных, как их пишет 7-Zip.
            e.has_stream = false;
            w.push_archive_entry::<&[u8]>(e, None).map_err(sz_err)?;
            ctx.update(|p| p.done_items += 1);
        } else {
            entries.push(e);
            readers.push(SourceReader::new(Feed::new(ctx, it)));
        }
    }
    if !entries.is_empty() {
        w.push_archive_entries(entries, readers).map_err(sz_err)?;
    }
    ctx.checkpoint()?;
    w.finish()?.sync_all()
}

/// Упаковывает `sources` в новый архив `target` (формат — по расширению). Архив пишется во
/// временный файл и получает имя только целиком: прерванная упаковка не оставляет битых архивов.
pub(crate) fn pack(ctx: &Ctx, sources: &[PathBuf], target: &Path, level: Level) -> io::Result<()> {
    let format = format_of(target).unwrap_or(Format::Zip);
    if target.try_exists()? {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Архив уже существует"));
    }
    if format == Format::Rar {
        return winrar::pack(ctx, sources, target, level, false);
    }
    let items = scan_sources(ctx, sources, target)?;
    ctx.update(|p| {
        p.total_bytes = items.iter().map(|i| i.size).sum();
        p.total_items = items.iter().filter(|i| !i.is_dir).count() as u64;
    });
    let tmp = tempfile::NamedTempFile::new_in(target.parent().unwrap_or(Path::new(".")))?;
    let out = tmp.reopen()?;
    match format {
        Format::Zip => write_zip(ctx, &items, out, level)?,
        Format::SevenZ => write_7z(ctx, &items, out, level)?,
        _ => streams::pack(ctx, &items, out, format, level)?,
    }
    ctx.checkpoint()?;
    tmp.persist_noclobber(target).map_err(|e| e.error)?;
    Ok(())
}
pub fn start_update_rar(
    jobs: &mut JobManager,
    sources: Vec<PathBuf>,
    target: PathBuf,
    level: Level,
    opts: CopyOptions,
) -> u64 {
    jobs.start_custom(
        JobKind::Pack,
        format!("Обновление {}", target.display()),
        target.parent().map(Path::to_path_buf),
        opts,
        move |ctx| winrar::pack(ctx, &sources, &target, level, true),
    )
}

/// Упаковать без очереди заданий (для тестов и командной строки).
#[doc(hidden)]
pub fn pack_blocking(sources: &[PathBuf], target: &Path, level: Level) -> io::Result<()> {
    pack(&Ctx::detached(), sources, target, level)
}

/// Задание «упаковать `sources` в `target`».
pub fn start_pack(
    jobs: &mut JobManager,
    sources: Vec<PathBuf>,
    target: PathBuf,
    level: Level,
    opts: CopyOptions,
) -> u64 {
    let what = if sources.len() == 1 {
        format!(
            "«{}»",
            sources[0].file_name().map(|n| n.to_string_lossy()).unwrap_or_default()
        )
    } else {
        format!("{} объектов", sources.len())
    };
    let title = format!("Упаковка {what} → {}", target.display());
    let dest = target.parent().map(Path::to_path_buf);
    jobs.start_custom(JobKind::Pack, title, dest, opts, move |ctx| {
        pack(ctx, &sources, &target, level)
    })
}

#[cfg(test)]
#[path = "archive_tests.rs"]
mod tests;
