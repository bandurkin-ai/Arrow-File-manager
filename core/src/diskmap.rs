//! Анализ места на диске: быстрый обход папки в несколько потоков в компактное дерево.
//!
//! Дерево хранится плоско: узлы в одном векторе, имена — в одной строке. Дети папки
//! лежат подряд (их добавляет один поток одним куском), поэтому у узла есть только
//! «первый ребёнок» и «сколько их». Порядок «крупные сверху» — отдельная перестановка.
//! По ссылкам и точкам соединения обход не ходит: место считается один раз.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::sys::{self, DiskKind};

/// «Нет узла».
pub const NONE: u32 = u32::MAX;

const DIR: u8 = 1;
/// Ссылка или точка соединения: внутрь не заходим.
const LINK: u8 = 2;
/// Папку не удалось прочитать (нет прав).
const DENIED: u8 = 4;
/// Удалено из анализа (после удаления с диска).
const REMOVED: u8 = 8;

#[derive(Clone, Copy, Debug)]
struct Node {
    parent: u32,
    name_off: u32,
    name_len: u32,
    first: u32,
    count: u32,
    size: u64,
    files: u32,
    dirs: u32,
    /// Время изменения, секунды Unix. У папки — самое позднее внутри.
    mtime: i64,
    flags: u8,
}

/// Итог обхода.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScanStats {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    /// Сколько папок не удалось прочитать.
    pub denied: u64,
    pub elapsed: Duration,
    pub threads: usize,
    /// Как читали: `true` — напрямую из MFT тома (NTFS, права администратора).
    pub mft: bool,
}

/// Результат обхода: дерево папки.
pub struct Tree {
    nodes: Vec<Node>,
    names: String,
    /// `order[first..first+count]` — дети узла, крупные сверху.
    order: Vec<u32>,
    root: PathBuf,
    pub stats: ScanStats,
}

impl Tree {
    pub const ROOT: u32 = 0;

    pub fn root_path(&self) -> &Path {
        &self.root
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    fn n(&self, id: u32) -> &Node {
        &self.nodes[id as usize]
    }

    pub fn name(&self, id: u32) -> &str {
        let n = self.n(id);
        &self.names[n.name_off as usize..(n.name_off + n.name_len) as usize]
    }

    /// Расширение в нижнем регистре (без точки), для папок — пусто.
    pub fn ext(&self, id: u32) -> String {
        if self.is_dir(id) {
            return String::new();
        }
        let name = self.name(id);
        match name.rfind('.') {
            Some(i) if i > 0 => name[i + 1..].to_lowercase(),
            _ => String::new(),
        }
    }

    pub fn size(&self, id: u32) -> u64 {
        self.n(id).size
    }

    /// Файлов внутри (для файла — 1).
    pub fn files(&self, id: u32) -> u32 {
        self.n(id).files
    }

    /// Вложенных папок (сама папка не считается).
    pub fn dirs(&self, id: u32) -> u32 {
        self.n(id).dirs
    }

    pub fn mtime(&self, id: u32) -> Option<SystemTime> {
        let t = self.n(id).mtime;
        (t > 0).then(|| UNIX_EPOCH + Duration::from_secs(t as u64))
    }

    pub fn is_dir(&self, id: u32) -> bool {
        self.n(id).flags & DIR != 0
    }

    pub fn is_link(&self, id: u32) -> bool {
        self.n(id).flags & LINK != 0
    }

    pub fn is_denied(&self, id: u32) -> bool {
        self.n(id).flags & DENIED != 0
    }

    pub fn is_removed(&self, id: u32) -> bool {
        self.n(id).flags & REMOVED != 0
    }

    pub fn parent(&self, id: u32) -> Option<u32> {
        let p = self.n(id).parent;
        (p != NONE).then_some(p)
    }

    /// Есть ли у узла (не удалённые) дети.
    pub fn has_children(&self, id: u32) -> bool {
        self.children(id).next().is_some()
    }

    /// Дети узла, крупные сверху.
    pub fn children(&self, id: u32) -> impl Iterator<Item = u32> + '_ {
        let n = self.n(id);
        let (a, b) = (n.first as usize, (n.first + n.count) as usize);
        let range = if n.count == 0 { &[][..] } else { &self.order[a..b] };
        range.iter().copied().filter(move |&c| !self.is_removed(c))
    }

    /// Глубина узла (корень — 0).
    pub fn depth(&self, mut id: u32) -> usize {
        let mut d = 0;
        while let Some(p) = self.parent(id) {
            d += 1;
            id = p;
        }
        d
    }

    /// Полный путь узла.
    pub fn path(&self, id: u32) -> PathBuf {
        let mut chain = Vec::new();
        let mut cur = id;
        while let Some(p) = self.parent(cur) {
            chain.push(cur);
            cur = p;
        }
        let mut path = self.root.clone();
        for &c in chain.iter().rev() {
            path.push(self.name(c));
        }
        path
    }

    /// Узел по пути (путь должен лежать внутри корня).
    pub fn find(&self, path: &Path) -> Option<u32> {
        let rel = path.strip_prefix(&self.root).ok()?;
        let mut cur = Self::ROOT;
        for comp in rel.components() {
            let want = comp.as_os_str().to_string_lossy();
            cur = self.children(cur).find(|&c| {
                let name = self.name(c);
                name == want || (cfg!(windows) && name.eq_ignore_ascii_case(&want))
            })?;
        }
        Some(cur)
    }

    /// Самые крупные файлы, крупные сверху.
    pub fn largest_files(&self, limit: usize) -> Vec<u32> {
        if limit == 0 {
            return Vec::new();
        }
        let mut heap: BinaryHeap<Reverse<(u64, u32)>> = BinaryHeap::with_capacity(limit + 1);
        for (i, n) in self.nodes.iter().enumerate() {
            if n.flags & (DIR | REMOVED | LINK) != 0 {
                continue;
            }
            if heap.len() < limit {
                heap.push(Reverse((n.size, i as u32)));
            } else if heap.peek().is_some_and(|m| m.0 .0 < n.size) {
                heap.pop();
                heap.push(Reverse((n.size, i as u32)));
            }
        }
        let mut v: Vec<(u64, u32)> = heap.into_iter().map(|r| r.0).collect();
        v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        v.into_iter().map(|x| x.1).collect()
    }

    /// Убрать узел из дерева (его удалили с диска): размеры предков уменьшаются.
    pub fn remove(&mut self, id: u32) {
        if id == Self::ROOT || self.is_removed(id) {
            return;
        }
        let n = *self.n(id);
        let (size, files, dirs) = (n.size, n.files, n.dirs + (n.flags & DIR != 0) as u32);
        // Отметить всё поддерево: обход «крупных файлов» идёт по всем узлам подряд.
        let mut stack = vec![id];
        while let Some(x) = stack.pop() {
            let node = &mut self.nodes[x as usize];
            node.flags |= REMOVED;
            let (a, b) = (node.first as usize, (node.first + node.count) as usize);
            if node.count > 0 {
                stack.extend_from_slice(&self.order[a..b]);
            }
        }
        let mut cur = n.parent;
        while cur != NONE {
            let p = &mut self.nodes[cur as usize];
            p.size = p.size.saturating_sub(size);
            p.files = p.files.saturating_sub(files);
            p.dirs = p.dirs.saturating_sub(dirs);
            cur = p.parent;
        }
        self.stats.bytes = self.stats.bytes.saturating_sub(size);
        self.stats.files = self.stats.files.saturating_sub(files as u64);
        self.stats.dirs = self.stats.dirs.saturating_sub(dirs as u64);
        // Порядок «крупные сверху» у предков мог нарушиться — пересортировать.
        let mut cur = n.parent;
        while cur != NONE {
            self.sort_children(cur);
            cur = self.n(cur).parent;
        }
    }

    fn sort_children(&mut self, id: u32) {
        let n = self.nodes[id as usize];
        if n.count < 2 {
            return;
        }
        let (a, b) = (n.first as usize, (n.first + n.count) as usize);
        let nodes = &self.nodes;
        let names = &self.names;
        self.order[a..b].sort_unstable_by(|&x, &y| {
            let (nx, ny) = (&nodes[x as usize], &nodes[y as usize]);
            ny.size.cmp(&nx.size).then_with(|| {
                let sx = &names[nx.name_off as usize..(nx.name_off + nx.name_len) as usize];
                let sy = &names[ny.name_off as usize..(ny.name_off + ny.name_len) as usize];
                sx.cmp(sy)
            })
        });
    }
}

/// Нельзя удалять: Windows, файлы подкачки и гибернации, служебные папки тома.
pub fn is_protected(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if matches!(
        name.as_str(),
        "pagefile.sys" | "hiberfil.sys" | "swapfile.sys" | "system volume information" | "$recycle.bin"
    ) {
        return true;
    }
    if path.parent().is_none() {
        return true;
    }
    if let Some(win) = std::env::var_os("SystemRoot") {
        let win = PathBuf::from(win);
        let lower = |p: &Path| p.to_string_lossy().to_lowercase();
        let (p, w) = (lower(path), lower(&win));
        if p == w || p.starts_with(&(w.clone() + "\\")) {
            return true;
        }
        // Program Files, Users и сам корень диска с Windows — тоже не трогаем целиком.
        if let Some(drive) = win.parent() {
            for top in ["program files", "program files (x86)", "programdata", "users"] {
                if p == lower(&drive.join(top)) {
                    return true;
                }
            }
        }
    }
    false
}

/// Читать ли MFT для этой папки: том читается целиком, поэтому выгодно только для
/// корня диска и папок до второго уровня (`C:\\Users\\Mike`). Глубже обычный обход быстрее.
/// Нужны ещё права администратора и NTFS — их проверяет само чтение.
pub fn uses_mft(root: &Path) -> bool {
    mft::split_volume(root).is_some_and(|(_, rel)| rel.len() <= 2)
}

/// Промежуточное состояние обхода.
#[derive(Clone, Debug, Default)]
pub struct ScanProgress {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    pub elapsed: Duration,
    pub current: String,
}

struct Counters {
    files: AtomicU64,
    dirs: AtomicU64,
    bytes: AtomicU64,
    current: Mutex<String>,
}

/// Сколько потоков читать каталоги: HDD не любит много одновременных запросов.
pub fn threads_for(path: &Path) -> usize {
    let cpus = thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    match sys::disk_kind(path) {
        DiskKind::Hdd => 2,
        DiskKind::Network => 8,
        _ => cpus.clamp(4, 16),
    }
}

struct Entry {
    name: String,
    flags: u8,
    size: u64,
    mtime: i64,
}

fn secs(t: std::io::Result<SystemTime>) -> i64 {
    t.ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Прочитать один каталог. На Windows размер и время приходят вместе с элементом
/// каталога (FindFirstFileEx), лишних обращений к диску нет.
fn read_one(dir: &Path) -> Option<Vec<Entry>> {
    let rd = fs::read_dir(dir).ok()?;
    let mut out = Vec::new();
    for item in rd.flatten() {
        let Ok(ft) = item.file_type() else { continue };
        let name = item.file_name().to_string_lossy().into_owned();
        if ft.is_symlink() {
            // Ссылка на папку на Windows — тоже «папка», но внутрь не идём.
            out.push(Entry {
                name,
                flags: LINK,
                size: 0,
                mtime: 0,
            });
            continue;
        }
        let md = item.metadata().ok();
        let mtime = md.as_ref().map(|m| secs(m.modified())).unwrap_or(0);
        if ft.is_dir() {
            out.push(Entry {
                name,
                flags: DIR,
                size: 0,
                mtime,
            });
        } else {
            out.push(Entry {
                name,
                flags: 0,
                size: md.map(|m| m.len()).unwrap_or(0),
                mtime,
            });
        }
    }
    Some(out)
}

struct Build {
    nodes: Vec<Node>,
    names: String,
}

struct Queue {
    work: Vec<(u32, PathBuf)>,
    busy: usize,
}

/// Обойти папку. `None` — отменено.
pub fn scan(root: &Path, threads: usize, cancel: &AtomicBool) -> Option<Tree> {
    let c = Counters {
        files: AtomicU64::new(0),
        dirs: AtomicU64::new(0),
        bytes: AtomicU64::new(0),
        current: Mutex::new(String::new()),
    };
    scan_with(root, threads.max(1), cancel, &c)
}

fn scan_with(root: &Path, threads: usize, cancel: &AtomicBool, c: &Counters) -> Option<Tree> {
    let started = Instant::now();
    let root_name = root.to_string_lossy().into_owned();
    let build = Mutex::new(Build {
        nodes: vec![Node {
            parent: NONE,
            name_off: 0,
            name_len: root_name.len() as u32,
            first: 0,
            count: 0,
            size: 0,
            files: 0,
            dirs: 0,
            mtime: 0,
            flags: DIR,
        }],
        names: root_name,
    });
    let queue = Mutex::new(Queue {
        work: vec![(Tree::ROOT, root.to_path_buf())],
        busy: 0,
    });
    let wake = Condvar::new();

    let worker = || loop {
        let job = {
            let mut q = queue.lock().unwrap();
            loop {
                if cancel.load(Ordering::Relaxed) {
                    break None;
                }
                if let Some(j) = q.work.pop() {
                    q.busy += 1;
                    break Some(j);
                }
                if q.busy == 0 {
                    break None;
                }
                q = wake.wait(q).unwrap();
            }
        };
        let Some((id, path)) = job else {
            wake.notify_all();
            return;
        };
        if let Ok(mut cur) = c.current.try_lock() {
            cur.clear();
            cur.push_str(&path.to_string_lossy());
        }
        let entries = read_one(&path);
        let mut subdirs = Vec::new();
        {
            let mut b = build.lock().unwrap();
            match entries {
                None => b.nodes[id as usize].flags |= DENIED,
                Some(entries) => {
                    let first = b.nodes.len() as u32;
                    let (mut files, mut dirs, mut bytes) = (0, 0, 0);
                    for e in &entries {
                        let name_off = b.names.len() as u32;
                        b.names.push_str(&e.name);
                        let nid = b.nodes.len() as u32;
                        b.nodes.push(Node {
                            parent: id,
                            name_off,
                            name_len: e.name.len() as u32,
                            first: 0,
                            count: 0,
                            size: e.size,
                            files: (e.flags & (DIR | LINK) == 0) as u32,
                            dirs: 0,
                            mtime: e.mtime,
                            flags: e.flags,
                        });
                        if e.flags & DIR != 0 {
                            dirs += 1;
                            subdirs.push((nid, path.join(&e.name)));
                        } else if e.flags & LINK == 0 {
                            files += 1;
                            bytes += e.size;
                        }
                    }
                    let n = &mut b.nodes[id as usize];
                    n.first = first;
                    n.count = entries.len() as u32;
                    c.files.fetch_add(files, Ordering::Relaxed);
                    c.dirs.fetch_add(dirs, Ordering::Relaxed);
                    c.bytes.fetch_add(bytes, Ordering::Relaxed);
                }
            }
        }
        let mut q = queue.lock().unwrap();
        let more = !subdirs.is_empty();
        q.work.extend(subdirs);
        q.busy -= 1;
        let idle = q.busy == 0;
        drop(q);
        if more || idle {
            wake.notify_all();
        }
    };
    thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(worker);
        }
    });
    if cancel.load(Ordering::Relaxed) {
        return None;
    }

    let Build { nodes, names } = build.into_inner().unwrap();
    let mut stats = ScanStats {
        threads,
        ..Default::default()
    };
    stats.elapsed = started.elapsed();
    Some(finish(nodes, names, root.to_path_buf(), stats))
}

/// Досчитать размеры папок снизу вверх и упорядочить детей. Узлы: корень первым,
/// дети каждого узла подряд и всегда после родителя.
fn finish(mut nodes: Vec<Node>, names: String, root: PathBuf, mut stats: ScanStats) -> Tree {
    // Дети всегда добавлены позже родителя: идём с конца и складываем в родителя.
    let mut denied = 0;
    for i in (1..nodes.len()).rev() {
        let n = nodes[i];
        if n.flags & DENIED != 0 {
            denied += 1;
        }
        let p = &mut nodes[n.parent as usize];
        p.size += n.size;
        p.files += n.files;
        p.dirs += n.dirs + (n.flags & DIR != 0) as u32;
        p.mtime = p.mtime.max(n.mtime);
    }
    if nodes[0].flags & DENIED != 0 {
        denied += 1;
    }
    let order: Vec<u32> = (0..nodes.len() as u32).collect();
    stats.files = nodes[0].files as u64;
    stats.dirs = nodes[0].dirs as u64;
    stats.bytes = nodes[0].size;
    stats.denied = denied;
    let mut tree = Tree {
        nodes,
        names,
        order,
        root,
        stats,
    };
    for i in 0..tree.nodes.len() as u32 {
        if tree.nodes[i as usize].count > 1 {
            tree.sort_children(i);
        }
    }
    tree
}

type Notify = Arc<dyn Fn() + Send + Sync>;

/// Обход в фоне: прогресс можно читать, результат забрать, когда готов.
pub struct Scan {
    root: PathBuf,
    started: Instant,
    cancel: Arc<AtomicBool>,
    counters: Arc<Counters>,
    result: Arc<Mutex<Option<Tree>>>,
    done: Arc<AtomicBool>,
}

impl Scan {
    pub fn start(root: PathBuf, notify: impl Fn() + Send + Sync + 'static) -> Scan {
        let notify: Notify = Arc::new(notify);
        let cancel = Arc::new(AtomicBool::new(false));
        let counters = Arc::new(Counters {
            files: AtomicU64::new(0),
            dirs: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            current: Mutex::new(String::new()),
        });
        let result = Arc::new(Mutex::new(None));
        let done = Arc::new(AtomicBool::new(false));
        {
            let (root, cancel, counters, result, done) = (
                root.clone(),
                cancel.clone(),
                counters.clone(),
                result.clone(),
                done.clone(),
            );
            thread::spawn(move || {
                let via_mft = if uses_mft(&root) {
                    mft::scan(&root, &cancel, &counters)
                } else {
                    None
                };
                let tree = match via_mft {
                    Some(t) => Some(t),
                    None if cancel.load(Ordering::Relaxed) => None,
                    None => scan_with(&root, threads_for(&root), &cancel, &counters),
                };
                *result.lock().unwrap() = tree;
                done.store(true, Ordering::Release);
                notify();
            });
        }
        Scan {
            root,
            started: Instant::now(),
            cancel,
            counters,
            result,
            done,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn progress(&self) -> ScanProgress {
        ScanProgress {
            files: self.counters.files.load(Ordering::Relaxed),
            dirs: self.counters.dirs.load(Ordering::Relaxed),
            bytes: self.counters.bytes.load(Ordering::Relaxed),
            elapsed: self.started.elapsed(),
            current: self.counters.current.lock().map(|c| c.clone()).unwrap_or_default(),
        }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    /// Готовое дерево (один раз). `None` — ещё идёт или отменено.
    pub fn take(&self) -> Option<Tree> {
        if !self.is_done() {
            return None;
        }
        self.result.lock().unwrap().take()
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[path = "mft.rs"]
mod mft;

#[cfg(test)]
#[path = "diskmap_tests.rs"]
mod tests;
