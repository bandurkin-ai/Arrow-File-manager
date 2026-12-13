//! Сравнение и синхронизация двух папок (как «Синхронизировать каталоги» в Total Commander).
//!
//! `compare` обходит обе папки и для каждого имени говорит, где оно есть и какое новее.
//! `default_action` предлагает, что сделать (по режиму), человек может поменять,
//! а `plan` превращает выбранное в пары для очереди копирования и список на удаление.
//! Само копирование делает обычная очередь (`JobSpec::pairs`), удаление — в корзину.

use std::cmp::Ordering as CmpOrd;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use crate::search::NameMatcher;
use serde::{Deserialize, Serialize};

/// Разница во времени изменения, которую не считаем разницей: FAT/exFAT хранят время с шагом 2 с.
pub const TIME_TOLERANCE: Duration = Duration::from_secs(2);

/// Насколько глубоко спускаться (защита от петель и безумных деревьев).
const MAX_DEPTH: usize = 64;

/// Как сравнивать.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmpOptions {
    /// Заходить во вложенные папки.
    pub subdirs: bool,
    /// Файлы одного размера сравнивать побайтово (время тогда не важно).
    pub by_content: bool,
    /// Не смотреть на время: одинаковы, если совпал размер (и содержимое, если `by_content`).
    pub ignore_time: bool,
    /// Только файлы под маску: `*.jpg;*.png`. Пусто — все. Папки не фильтруются.
    pub mask: String,
}

impl Default for CmpOptions {
    fn default() -> Self {
        Self {
            subdirs: true,
            by_content: false,
            ignore_time: false,
            mask: String::new(),
        }
    }
}

/// Размер и время одной стороны.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Meta {
    pub is_dir: bool,
    /// Файл — его размер; папка, которая есть только с одной стороны, — размер всего внутри.
    pub size: u64,
    /// Файлов внутри (для папки с одной стороны), иначе 1.
    pub files: u64,
    pub modified: Option<SystemTime>,
}

/// Чем отличаются стороны.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum State {
    Same,
    LeftNewer,
    RightNewer,
    /// Различаются, а какой новее — не понять (одно время, разный размер или содержимое).
    Differ,
    OnlyLeft,
    OnlyRight,
    /// Слева файл, справа папка (или наоборот): автоматически не синхронизировать.
    KindMismatch,
}

impl State {
    pub fn title(self) -> &'static str {
        match self {
            State::Same => "одинаковые",
            State::LeftNewer => "новее слева",
            State::RightNewer => "новее справа",
            State::Differ => "различаются",
            State::OnlyLeft => "только слева",
            State::OnlyRight => "только справа",
            State::KindMismatch => "файл и папка",
        }
    }
}

/// Что сделать с элементом.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SyncAction {
    Skip,
    ToRight,
    ToLeft,
    DeleteLeft,
    DeleteRight,
}

impl SyncAction {
    pub fn title(self) -> &'static str {
        match self {
            SyncAction::Skip => "не трогать",
            SyncAction::ToRight => "копировать вправо",
            SyncAction::ToLeft => "копировать влево",
            SyncAction::DeleteLeft => "удалить слева",
            SyncAction::DeleteRight => "удалить справа",
        }
    }
}

/// Направление синхронизации.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Mode {
    /// В обе стороны: новое и недостающее — туда, где его нет; ничего не удаляется.
    #[default]
    TwoWay,
    /// Только слева направо: недостающее и новое — вправо; справа ничего не удаляется.
    ToRight,
    /// Только справа налево.
    ToLeft,
    /// Зеркало: правая становится копией левой (лишнее справа — в корзину).
    MirrorToRight,
    /// Зеркало: левая становится копией правой.
    MirrorToLeft,
}

impl Mode {
    pub const ALL: [Mode; 5] = [
        Mode::TwoWay,
        Mode::ToRight,
        Mode::ToLeft,
        Mode::MirrorToRight,
        Mode::MirrorToLeft,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Mode::TwoWay => "В обе стороны",
            Mode::ToRight => "Слева направо",
            Mode::ToLeft => "Справа налево",
            Mode::MirrorToRight => "Зеркало вправо",
            Mode::MirrorToLeft => "Зеркало влево",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Mode::TwoWay => "Недостающее и более новое копируется в обе стороны. Ничего не удаляется.",
            Mode::ToRight => "Недостающее и более новое — из левой панели в правую. Ничего не удаляется.",
            Mode::ToLeft => "Недостающее и более новое — из правой панели в левую. Ничего не удаляется.",
            Mode::MirrorToRight => "Правая панель станет точной копией левой: лишнее справа уйдёт в корзину.",
            Mode::MirrorToLeft => "Левая панель станет точной копией правой: лишнее слева уйдёт в корзину.",
        }
    }
}

/// Одна строка сравнения.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Путь от корня через `/`: `Фото/2026/a.jpg`.
    pub rel: String,
    pub left: Option<Meta>,
    pub right: Option<Meta>,
    pub state: State,
}

impl Item {
    pub fn is_dir(&self) -> bool {
        self.left.or(self.right).is_some_and(|m| m.is_dir)
    }

    /// Какие действия имеют смысл для этой строки (первое — «не трогать»).
    pub fn choices(&self) -> Vec<SyncAction> {
        use SyncAction::*;
        match self.state {
            State::Same | State::KindMismatch => vec![Skip],
            State::OnlyLeft => vec![Skip, ToRight, DeleteLeft],
            State::OnlyRight => vec![Skip, ToLeft, DeleteRight],
            State::LeftNewer | State::RightNewer | State::Differ => vec![Skip, ToRight, ToLeft],
        }
    }
}

/// Что предложить по умолчанию.
pub fn default_action(state: State, mode: Mode) -> SyncAction {
    use SyncAction::*;
    match (mode, state) {
        (_, State::Same | State::KindMismatch) => Skip,
        (Mode::TwoWay, State::OnlyLeft | State::LeftNewer) => ToRight,
        (Mode::TwoWay, State::OnlyRight | State::RightNewer) => ToLeft,
        (Mode::TwoWay, State::Differ) => Skip,
        (Mode::ToRight, State::OnlyLeft | State::LeftNewer) => ToRight,
        (Mode::ToRight, _) => Skip,
        (Mode::ToLeft, State::OnlyRight | State::RightNewer) => ToLeft,
        (Mode::ToLeft, _) => Skip,
        (Mode::MirrorToRight, State::OnlyRight) => DeleteRight,
        (Mode::MirrorToRight, _) => ToRight,
        (Mode::MirrorToLeft, State::OnlyLeft) => DeleteLeft,
        (Mode::MirrorToLeft, _) => ToLeft,
    }
}

/// Одна маска: с `*`/`?` — шаблон, без них — точное имя.
enum Mask {
    Glob(NameMatcher),
    Exact(String),
}

fn mask_list(mask: &str) -> Vec<Mask> {
    mask.split([';', ','])
        .map(str::trim)
        .filter(|m| !m.is_empty() && !matches!(*m, "*" | "*.*"))
        .map(|m| {
            if m.contains(['*', '?']) {
                Mask::Glob(NameMatcher::new(m))
            } else {
                Mask::Exact(m.to_lowercase())
            }
        })
        .collect()
}

fn mask_ok(masks: &[Mask], name: &str) -> bool {
    masks.is_empty()
        || masks.iter().any(|m| match m {
            Mask::Glob(g) => g.matches(name),
            Mask::Exact(e) => name.to_lowercase() == *e,
        })
}

/// Содержимое одной папки: имя → (путь, метаданные без перехода по ссылкам).
fn read_side(dir: &Path) -> io::Result<BTreeMap<String, (PathBuf, fs::Metadata)>> {
    let mut out = BTreeMap::new();
    // Неполный список нельзя считать пустой папкой при зеркальной синхронизации.
    let context = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", dir.display()));
    for e in fs::read_dir(dir).map_err(context)? {
        let e = e.map_err(context)?;
        let name = e.file_name().into_string().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Не удалось прочитать имя в {}", dir.display()),
            )
        })?;
        let path = e.path();
        let md =
            fs::symlink_metadata(&path).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        if out.insert(key(&name), (path, md)).is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Неоднозначное имя в {}: {name}", dir.display()),
            ));
        }
    }
    Ok(out)
}

/// Ключ имени: в Windows регистр не важен, `Фото` и `фото` — одна папка.
fn key(name: &str) -> String {
    if cfg!(windows) {
        name.to_lowercase()
    } else {
        name.to_string()
    }
}

/// Папка — настоящая папка, не ссылка (по ссылкам не ходим, копируются они как есть).
fn real_dir(md: &fs::Metadata) -> bool {
    md.is_dir() && !md.file_type().is_symlink()
}

/// Размер и число файлов внутри папки.
fn tree_size(dir: &Path, cancel: &dyn Fn() -> bool, depth: usize) -> (u64, u64) {
    let (mut size, mut files) = (0, 0);
    if depth > MAX_DEPTH || cancel() {
        return (0, 0);
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return (0, 0);
    };
    for e in rd.flatten() {
        let Ok(md) = fs::symlink_metadata(e.path()) else {
            continue;
        };
        if real_dir(&md) {
            let (s, f) = tree_size(&e.path(), cancel, depth + 1);
            size += s;
            files += f;
        } else {
            size += md.len();
            files += 1;
        }
    }
    (size, files)
}

fn meta(md: &fs::Metadata, path: &Path, cancel: &dyn Fn() -> bool, deep: bool) -> Meta {
    let is_dir = real_dir(md);
    let (size, files) = if is_dir {
        if deep {
            tree_size(path, cancel, 0)
        } else {
            (0, 0)
        }
    } else {
        (md.len(), 1)
    };
    Meta {
        is_dir,
        size,
        files,
        modified: md.modified().ok(),
    }
}

/// Какое время новее, с допуском в 2 секунды.
fn newer(a: Option<SystemTime>, b: Option<SystemTime>) -> CmpOrd {
    match (a, b) {
        (Some(a), Some(b)) => match a.duration_since(b) {
            Ok(d) if d > TIME_TOLERANCE => CmpOrd::Greater,
            Ok(_) => CmpOrd::Equal,
            Err(e) if e.duration() > TIME_TOLERANCE => CmpOrd::Less,
            Err(_) => CmpOrd::Equal,
        },
        _ => CmpOrd::Equal,
    }
}

fn file_state(
    lp: &Path,
    rp: &Path,
    l: &Meta,
    r: &Meta,
    opts: &CmpOptions,
    cancel: &dyn Fn() -> bool,
) -> io::Result<State> {
    let by_time = || match newer(l.modified, r.modified) {
        CmpOrd::Greater => State::LeftNewer,
        CmpOrd::Less => State::RightNewer,
        CmpOrd::Equal => State::Differ,
    };
    if l.size != r.size {
        return Ok(by_time());
    }
    if opts.by_content {
        return Ok(match crate::tools::first_difference(lp, rp, cancel)? {
            None => State::Same,
            Some(_) => by_time(),
        });
    }
    if opts.ignore_time {
        return Ok(State::Same);
    }
    Ok(match by_time() {
        State::Differ => State::Same,
        s => s,
    })
}

/// Ход сравнения.
#[derive(Default)]
pub struct Counter {
    pub files: AtomicUsize,
    pub current: Mutex<String>,
}

/// Сравнить две папки. Строки идут в порядке обхода: папка, затем её содержимое.
/// Одинаковые папки в список не попадают (только их содержимое).
pub fn compare(
    left: &Path,
    right: &Path,
    opts: &CmpOptions,
    cancel: &dyn Fn() -> bool,
    counter: &Counter,
) -> io::Result<Vec<Item>> {
    for (side, p) in [("Левая", left), ("Правая", right)] {
        if !p.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{side} папка недоступна: {}", p.display()),
            ));
        }
    }
    if crate::sys::same_file(left, right) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "В обеих панелях одна и та же папка",
        ));
    }
    let lc = fs::canonicalize(left)?;
    let rc = fs::canonicalize(right)?;
    if lc.starts_with(&rc)
        || rc.starts_with(&lc)
        || lc.ancestors().skip(1).any(|p| crate::sys::same_file(p, &rc))
        || rc.ancestors().skip(1).any(|p| crate::sys::same_file(p, &lc))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Нельзя синхронизировать папку с её подпапкой",
        ));
    }
    let masks = mask_list(&opts.mask);
    let mut out = Vec::new();
    walk(left, right, "", opts, &masks, cancel, counter, 0, &mut out)?;
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn walk(
    ldir: &Path,
    rdir: &Path,
    prefix: &str,
    opts: &CmpOptions,
    masks: &[Mask],
    cancel: &dyn Fn() -> bool,
    counter: &Counter,
    depth: usize,
    out: &mut Vec<Item>,
) -> io::Result<()> {
    if cancel() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "Отменено"));
    }
    if let Ok(mut c) = counter.current.lock() {
        *c = if prefix.is_empty() {
            ".".into()
        } else {
            prefix.to_string()
        };
    }
    let (ls, rs) = (read_side(ldir)?, read_side(rdir)?);
    let mut keys: Vec<&String> = ls.keys().chain(rs.keys()).collect();
    keys.sort();
    keys.dedup();
    let mut subdirs = Vec::new();
    for k in keys {
        let (l, r) = (ls.get(k), rs.get(k));
        let name = l
            .or(r)
            .and_then(|(p, _)| p.file_name())
            .map(|n| n.to_string_lossy().into_owned());
        let Some(name) = name else { continue };
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let is_dir = l.or(r).is_some_and(|(_, md)| real_dir(md));
        if !is_dir && !mask_ok(masks, &name) {
            continue;
        }
        counter.files.fetch_add(1, Ordering::Relaxed);
        let lm = l.map(|(p, md)| meta(md, p, cancel, r.is_none()));
        let rm = r.map(|(p, md)| meta(md, p, cancel, l.is_none()));
        let state = match (&lm, &rm) {
            (Some(_), None) => State::OnlyLeft,
            (None, Some(_)) => State::OnlyRight,
            (Some(a), Some(b)) if a.is_dir != b.is_dir => State::KindMismatch,
            (Some(a), Some(_)) if a.is_dir => {
                if opts.subdirs && depth < MAX_DEPTH {
                    subdirs.push((l.unwrap().0.clone(), r.unwrap().0.clone(), rel));
                }
                continue;
            }
            (Some(a), Some(b)) => {
                let (lp, rp) = (&l.unwrap().0, &r.unwrap().0);
                match file_state(lp, rp, a, b, opts, cancel) {
                    Ok(s) => s,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                    // Нечитаемый файл: пусть человек посмотрит сам.
                    Err(_) => State::Differ,
                }
            }
            (None, None) => continue,
        };
        // Папка только с одной стороны: если маска задана и внутри ничего подходящего — пропускаем.
        if is_dir && !masks.is_empty() {
            let root = l.or(r).map(|(p, _)| p.clone()).unwrap_or_default();
            if !has_matching(&root, masks, 0) {
                continue;
            }
        }
        out.push(Item {
            rel,
            left: lm,
            right: rm,
            state,
        });
    }
    for (l, r, rel) in subdirs {
        walk(&l, &r, &rel, opts, masks, cancel, counter, depth + 1, out)?;
    }
    Ok(())
}

fn has_matching(dir: &Path, masks: &[Mask], depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    let Ok(rd) = fs::read_dir(dir) else { return false };
    rd.flatten().any(|e| {
        let Ok(md) = fs::symlink_metadata(e.path()) else {
            return false;
        };
        if real_dir(&md) {
            has_matching(&e.path(), masks, depth + 1)
        } else {
            mask_ok(masks, &e.file_name().to_string_lossy())
        }
    })
}

/// Что запустить, чтобы выполнить выбранное.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Пары (источник, цель) слева направо.
    pub to_right: Vec<(PathBuf, PathBuf)>,
    pub to_left: Vec<(PathBuf, PathBuf)>,
    /// Что отправить в корзину (с обеих сторон).
    pub delete: Vec<PathBuf>,
    pub bytes_right: u64,
    pub bytes_left: u64,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.to_right.is_empty() && self.to_left.is_empty() && self.delete.is_empty()
    }
}

fn join_rel(root: &Path, rel: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    for part in rel.split('/') {
        p.push(part);
    }
    p
}

/// Превратить выбранные действия в пары для очереди. `actions[i]` — для `items[i]`.
/// Если папка уходит целиком, то её содержимое отдельно не добавляется.
pub fn plan(left: &Path, right: &Path, items: &[Item], actions: &[SyncAction]) -> Plan {
    let mut p = Plan::default();
    // Папки, которые уже скопированы или удалены целиком.
    let mut covered: Vec<String> = Vec::new();
    for (it, &a) in items.iter().zip(actions) {
        if covered.iter().any(|c| it.rel.starts_with(c.as_str())) {
            continue;
        }
        let (lp, rp) = (join_rel(left, &it.rel), join_rel(right, &it.rel));
        match a {
            SyncAction::Skip => continue,
            SyncAction::ToRight => {
                p.bytes_right += it.left.map_or(0, |m| m.size);
                p.to_right.push((lp, rp));
            }
            SyncAction::ToLeft => {
                p.bytes_left += it.right.map_or(0, |m| m.size);
                p.to_left.push((rp, lp));
            }
            SyncAction::DeleteLeft => p.delete.push(lp),
            SyncAction::DeleteRight => p.delete.push(rp),
        }
        if it.is_dir() {
            covered.push(format!("{}/", it.rel));
        }
    }
    p
}

/// Итог фонового сравнения.
pub enum Outcome {
    Running,
    Done(Vec<Item>),
    Failed(String),
    Cancelled,
}

/// Сравнение в фоновом потоке.
pub struct Comparison {
    pub left: PathBuf,
    pub right: PathBuf,
    cancel: Arc<AtomicBool>,
    pub counter: Arc<Counter>,
    result: Arc<Mutex<Option<io::Result<Vec<Item>>>>>,
}

impl Comparison {
    pub fn start(left: PathBuf, right: PathBuf, opts: CmpOptions, notify: impl Fn() + Send + 'static) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let counter = Arc::new(Counter::default());
        let result = Arc::new(Mutex::new(None));
        let (c, k, r) = (cancel.clone(), counter.clone(), result.clone());
        let (l2, r2) = (left.clone(), right.clone());
        thread::spawn(move || {
            let res = compare(&l2, &r2, &opts, &|| c.load(Ordering::Relaxed), &k);
            if let Ok(mut g) = r.lock() {
                *g = Some(res);
            }
            notify();
        });
        Self {
            left,
            right,
            cancel,
            counter,
            result,
        }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Забрать результат, когда готов (один раз).
    pub fn poll(&self) -> Outcome {
        let Ok(mut g) = self.result.lock() else {
            return Outcome::Failed("ошибка потока сравнения".into());
        };
        match g.take() {
            None => Outcome::Running,
            Some(Ok(v)) => Outcome::Done(v),
            Some(Err(e)) if e.kind() == io::ErrorKind::Interrupted => Outcome::Cancelled,
            Some(Err(e)) => Outcome::Failed(e.to_string()),
        }
    }
}

impl Drop for Comparison {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
#[path = "dircmp_tests.rs"]
mod tests;
