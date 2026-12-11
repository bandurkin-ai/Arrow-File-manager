//! «Что удалить»: поиск мусора по дереву анализа места и поиск дубликатов.
//!
//! Мусор ищется по известным местам (временные папки, кеши браузеров и видеокарты,
//! дампы, корзина, папки сборок, старые загрузки) — только по именам в дереве, без
//! обращений к диску. Дубликаты — по размеру, потом по хешу начала и конца, потом по
//! полному хешу; это читает файлы и идёт в фоне.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use crate::diskmap::Tree;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    Temp,
    BrowserCache,
    GpuCache,
    Dumps,
    RecycleBin,
    WindowsUpdate,
    BuildDirs,
    OldDownloads,
    Duplicates,
}

impl Category {
    pub const ALL: [Category; 9] = [
        Category::Temp,
        Category::BrowserCache,
        Category::GpuCache,
        Category::Dumps,
        Category::RecycleBin,
        Category::WindowsUpdate,
        Category::BuildDirs,
        Category::OldDownloads,
        Category::Duplicates,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Category::Temp => "Временные файлы",
            Category::BrowserCache => "Кеши браузеров",
            Category::GpuCache => "Кеш шейдеров видеокарты",
            Category::Dumps => "Дампы памяти",
            Category::RecycleBin => "Корзина",
            Category::WindowsUpdate => "Загрузки Windows Update",
            Category::BuildDirs => "Папки сборок и зависимостей",
            Category::OldDownloads => "Старые загрузки",
            Category::Duplicates => "Дубликаты",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Category::Temp => "%TEMP% и Windows\\Temp: программы создают их и забывают",
            Category::BrowserCache => "Chrome, Edge, Яндекс, Opera, Firefox: страницы скачаются снова",
            Category::GpuCache => "NVIDIA, AMD, DirectX: шейдеры пересоберутся при запуске игр",
            Category::Dumps => "*.dmp, CrashDumps, Minidump: нужны только для разбора сбоев",
            Category::RecycleBin => "Уже удалённое: отсюда — насовсем",
            Category::WindowsUpdate => "SoftwareDistribution\\Download: уже установленные обновления",
            Category::BuildDirs => "node_modules, target, .venv, __pycache__: восстанавливаются сборкой",
            Category::OldDownloads => "Файлы в «Загрузках», не менявшиеся больше полугода",
            Category::Duplicates => "Одинаковые файлы от 1 МБ: одна копия (самая старая) остаётся",
        }
    }

    /// Отмечать ли категорию сразу: только то, что точно можно удалить без потерь.
    pub fn safe(self) -> bool {
        matches!(
            self,
            Category::Temp | Category::BrowserCache | Category::GpuCache | Category::Dumps
        )
    }
}

/// Что нашлось в категории: объекты дерева (файлы и папки) и их общий размер.
#[derive(Clone, Debug)]
pub struct Found {
    pub cat: Category,
    pub items: Vec<u32>,
    pub bytes: u64,
}

/// Сколько дней без изменений, чтобы загрузка считалась старой.
pub const OLD_DAYS: u64 = 180;

fn lower(t: &Tree, id: u32) -> String {
    t.name(id).to_lowercase()
}

/// Имена предков снизу вверх, в нижнем регистре (у корня анализа — последняя часть пути).
fn ancestors(t: &Tree, id: u32, n: usize) -> Vec<String> {
    let mut out = Vec::with_capacity(n);
    let mut cur = t.parent(id);
    while let Some(p) = cur {
        if out.len() == n {
            break;
        }
        if p == Tree::ROOT {
            // У корня анализа имя — весь путь: берём только последнюю часть.
            if let Some(name) = t.root_path().file_name() {
                out.push(name.to_string_lossy().to_lowercase());
            }
            break;
        }
        out.push(lower(t, p));
        cur = t.parent(p);
    }
    out
}

const BROWSERS: [&str; 6] = [
    "chrome",
    "edge",
    "yandexbrowser",
    "opera stable",
    "firefox",
    "brave-browser",
];

/// Мусор в дереве по категориям (без дубликатов). Пустые категории не возвращаются.
pub fn find_junk(t: &Tree, now: SystemTime) -> Vec<Found> {
    let mut by: HashMap<Category, Vec<u32>> = HashMap::new();
    let old = now
        .checked_sub(Duration::from_secs(OLD_DAYS * 24 * 3600))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    // Обход папок сверху вниз; внутрь найденного не заходим.
    let mut stack = vec![Tree::ROOT];
    while let Some(id) = stack.pop() {
        for c in t.children(id) {
            if t.is_link(c) {
                continue;
            }
            let name = lower(t, c);
            if !t.is_dir(c) {
                if matches!(t.ext(c).as_str(), "dmp" | "mdmp" | "hdmp") {
                    by.entry(Category::Dumps).or_default().push(c);
                }
                continue;
            }
            let up = ancestors(t, c, 6);
            let parent = up.first().map(String::as_str).unwrap_or("");
            let contents = |cat: Category, by: &mut HashMap<Category, Vec<u32>>| {
                by.entry(cat)
                    .or_default()
                    .extend(t.children(c).filter(|&x| !t.is_link(x)));
            };
            let in_browser = up.iter().any(|a| BROWSERS.iter().any(|b| a == b))
                && up.iter().any(|a| a == "user data" || a == "profiles");
            match name.as_str() {
                "temp" if parent == "local" || parent == "windows" => contents(Category::Temp, &mut by),
                "cache" | "cache2" | "code cache" | "gpucache" | "service worker" if in_browser => {
                    contents(Category::BrowserCache, &mut by)
                }
                "dxcache" | "glcache" if parent == "nvidia" || parent == "amd" => contents(Category::GpuCache, &mut by),
                "d3dscache" if parent == "local" => contents(Category::GpuCache, &mut by),
                "crashdumps" if parent == "local" => contents(Category::Dumps, &mut by),
                "minidump" if parent == "windows" => contents(Category::Dumps, &mut by),
                "$recycle.bin" if t.parent(c) == Some(Tree::ROOT) && is_volume_root(t) => {
                    contents(Category::RecycleBin, &mut by)
                }
                "download" if parent == "softwaredistribution" => contents(Category::WindowsUpdate, &mut by),
                "node_modules" | "__pycache__" => by.entry(Category::BuildDirs).or_default().push(c),
                "target" if has_child(t, id, "cargo.toml") => by.entry(Category::BuildDirs).or_default().push(c),
                ".venv" | "venv" if has_child(t, c, "pyvenv.cfg") => by.entry(Category::BuildDirs).or_default().push(c),
                "downloads" if up.get(1).is_some_and(|u| u == "users") || is_users_child(t, id) => {
                    let olds = t
                        .children(c)
                        .filter(|&x| !t.is_link(x) && t.mtime(x).is_some_and(|m| m < old));
                    by.entry(Category::OldDownloads).or_default().extend(olds);
                }
                _ => {
                    stack.push(c);
                    continue;
                }
            }
        }
    }
    let mut out: Vec<Found> = Category::ALL
        .iter()
        .filter_map(|&cat| {
            let mut items = by.remove(&cat)?;
            items.sort_by_key(|&i| std::cmp::Reverse(t.size(i)));
            let bytes = items.iter().map(|&i| t.size(i)).sum();
            (!items.is_empty()).then_some(Found { cat, items, bytes })
        })
        .collect();
    out.retain(|f| f.bytes > 0);
    out
}

fn has_child(t: &Tree, dir: u32, name: &str) -> bool {
    t.children(dir).any(|c| t.name(c).eq_ignore_ascii_case(name))
}

/// Корень анализа — корень диска (только там корзина — системная).
fn is_volume_root(t: &Tree) -> bool {
    t.root_path().parent().is_none()
}

/// `dir` — папка пользователя, когда анализ начат прямо с `C:\Users\<имя>`.
fn is_users_child(t: &Tree, dir: u32) -> bool {
    if dir != Tree::ROOT {
        return false;
    }
    t.root_path()
        .parent()
        .and_then(|p| p.file_name())
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("users"))
}

// ---------- дубликаты ----------

/// Мельче этого дубликаты не ищем: выигрыш мал, а файлов много.
pub const DUP_MIN: u64 = 1 << 20;
/// Сколько байт хешировать в начале и в конце на втором шаге.
const EDGE: u64 = 64 * 1024;

/// Группа одинаковых файлов: первый — оставить (самый старый), остальные — лишние копии.
#[derive(Clone, Debug)]
pub struct DupGroup {
    pub size: u64,
    pub files: Vec<u32>,
}

impl DupGroup {
    pub fn wasted(&self) -> u64 {
        self.size * (self.files.len() as u64 - 1)
    }
}

/// Найти дубликаты среди файлов дерева. `paths` — пути файлов (их строит вызывающий:
/// дерево не делится между потоками). Возвращает группы, крупные потери сверху.
pub fn find_dups(
    files: Vec<(u32, u64, Option<SystemTime>, PathBuf)>,
    cancel: &AtomicBool,
    progress: &AtomicU64,
) -> Option<Vec<DupGroup>> {
    // 1. По размеру.
    let mut by_size: HashMap<u64, Vec<(u32, Option<SystemTime>, PathBuf)>> = HashMap::new();
    for (id, size, mtime, path) in files {
        if size >= DUP_MIN {
            by_size.entry(size).or_default().push((id, mtime, path));
        }
    }
    let mut groups = Vec::new();
    for (size, list) in by_size {
        if list.len() < 2 {
            continue;
        }
        // Жёсткие ссылки на один файл — не дубликаты.
        let mut seen = std::collections::HashSet::new();
        let list: Vec<_> = list
            .into_iter()
            .filter(|(_, _, p)| match crate::sys::file_id(p) {
                Some((id, _)) => seen.insert(id),
                None => true,
            })
            .collect();
        if list.len() < 2 {
            continue;
        }
        // 2. По хешу начала и конца; 3. по полному хешу.
        for part in split_by(list, cancel, progress, |p| edge_hash(p, size))? {
            if size <= 2 * EDGE {
                groups.push((size, part));
                continue;
            }
            for full in split_by(part, cancel, progress, full_hash)? {
                groups.push((size, full));
            }
        }
    }
    let mut out: Vec<DupGroup> = groups
        .into_iter()
        .map(|(size, mut list)| {
            list.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.cmp(&b.2)));
            DupGroup {
                size,
                files: list.into_iter().map(|x| x.0).collect(),
            }
        })
        .collect();
    out.sort_by_key(|g| std::cmp::Reverse(g.wasted()));
    Some(out)
}

type Item = (u32, Option<SystemTime>, PathBuf);

fn split_by(
    list: Vec<Item>,
    cancel: &AtomicBool,
    progress: &AtomicU64,
    hash: impl Fn(&PathBuf) -> Option<u64>,
) -> Option<Vec<Vec<Item>>> {
    let mut by: HashMap<u64, Vec<Item>> = HashMap::new();
    for it in list {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        // Нечитаемые файлы пропускаем.
        if let Some(h) = hash(&it.2) {
            by.entry(h).or_default().push(it);
        }
        progress.fetch_add(1, Ordering::Relaxed);
    }
    Some(by.into_values().filter(|v| v.len() > 1).collect())
}

fn edge_hash(p: &PathBuf, size: u64) -> Option<u64> {
    let mut f = File::open(p).ok()?;
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    let mut buf = vec![0u8; EDGE.min(size) as usize];
    f.read_exact(&mut buf).ok()?;
    h.update(&buf);
    if size > EDGE {
        let tail = EDGE.min(size - EDGE);
        f.seek(SeekFrom::Start(size - tail)).ok()?;
        buf.resize(tail as usize, 0);
        f.read_exact(&mut buf).ok()?;
        h.update(&buf);
    }
    Some(h.digest())
}

fn full_hash(p: &PathBuf) -> Option<u64> {
    let mut f = File::open(p).ok()?;
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Some(h.digest())
}

/// Поиск дубликатов в фоне.
pub struct DupSearch {
    cancel: Arc<AtomicBool>,
    pub checked: Arc<AtomicU64>,
    pub total: u64,
    result: Arc<Mutex<Option<Vec<DupGroup>>>>,
    done: Arc<AtomicBool>,
}

impl DupSearch {
    /// Начать поиск по файлам дерева от `DUP_MIN`.
    pub fn start(t: &Tree, notify: impl Fn() + Send + 'static) -> DupSearch {
        let mut counts: HashMap<u64, u32> = HashMap::new();
        for id in 0..t.len() as u32 {
            if !t.is_dir(id) && !t.is_link(id) && !t.is_removed(id) && t.size(id) >= DUP_MIN {
                *counts.entry(t.size(id)).or_default() += 1;
            }
        }
        // Пути строим только для файлов, у которых есть пара по размеру.
        let files: Vec<_> = (0..t.len() as u32)
            .filter(|&id| {
                !t.is_dir(id)
                    && !t.is_link(id)
                    && !t.is_removed(id)
                    && t.size(id) >= DUP_MIN
                    && counts.get(&t.size(id)).is_some_and(|&n| n > 1)
            })
            .map(|id| (id, t.size(id), t.mtime(id), t.path(id)))
            .collect();
        let total = files.len() as u64;
        let s = DupSearch {
            cancel: Arc::new(AtomicBool::new(false)),
            checked: Arc::new(AtomicU64::new(0)),
            total,
            result: Arc::new(Mutex::new(None)),
            done: Arc::new(AtomicBool::new(false)),
        };
        let (cancel, checked, result, done) = (s.cancel.clone(), s.checked.clone(), s.result.clone(), s.done.clone());
        thread::spawn(move || {
            let r = find_dups(files, &cancel, &checked);
            *result.lock().unwrap() = r;
            done.store(true, Ordering::Release);
            notify();
        });
        s
    }

    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    pub fn take(&self) -> Option<Vec<DupGroup>> {
        if !self.is_done() {
            return None;
        }
        self.result.lock().unwrap().take()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for DupSearch {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
#[path = "cleanup_tests.rs"]
mod tests;
