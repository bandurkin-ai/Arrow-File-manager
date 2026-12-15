//! Одна файловая панель: состояние, навигация с клавиатуры, отрисовка.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use egui::text::{LayoutJob, TextWrapping};
use egui::{Align2, Color32, CornerRadius, FontId, Key, Modifiers, Rect, RichText, Sense, Stroke, Ui};
use strela_core::listing::sort_entries;
use strela_core::{drives, format_size, format_time, list_dir, DirSize, Entry, SizeQueue, SortKey};

use std::sync::{Arc, Mutex};

use strela_core::archive::{self, Archive};
use strela_core::remote::{self, Pool, RemoteItem};

use crate::commands::Cmd;
use crate::theme;

/// Путь, список, место на диске и — если путь оказался закрытой ссылкой — куда она ведёт.
type LoadResult = (
    PathBuf,
    std::io::Result<Vec<Entry>>,
    (Option<u64>, Option<u64>),
    Option<PathBuf>,
);

/// Панель показывает папку на сервере (FTP/FTPS/SFTP), а не на диске.
#[derive(Clone)]
pub struct RemoteLoc {
    pub pool: Pool,
    pub rpath: String,
    pub title: String,
}

/// Панель показывает папку внутри архива (только чтение).
#[derive(Clone)]
pub struct ArchiveLoc {
    /// Путь архива в панели.
    pub file: PathBuf,
    disk_file: PathBuf,
    scratch: Option<Arc<tempfile::TempDir>>,
    password: Option<Arc<str>>,
    parent: Option<Box<ArchiveLoc>>,
    /// Папка внутри архива: `a/b`, корень — `""`.
    pub inner: String,
    /// Оглавление: читается в фоне при входе и перечитывается, если архив изменился.
    index: Arc<Mutex<Option<Arc<Archive>>>>,
}

impl ArchiveLoc {
    /// Оглавление, если уже прочитано.
    pub fn archive(&self) -> Option<Arc<Archive>> {
        self.index.lock().unwrap().clone()
    }
}

const MAX_ARCHIVE_DEPTH: usize = 4;

type PendingOpen = (egui::Context, PathBuf, Receiver<Result<OpenFile, String>>);
enum OpenFile {
    Archive {
        disk_file: PathBuf,
        scratch: Option<tempfile::TempDir>,
    },
    External {
        path: PathBuf,
        scratch: Option<tempfile::TempDir>,
    },
}

/// Путь внутри архива по пути вида `C:\x\a.zip\b\c`; `None`, если путь не в архиве.
fn inner_of(file: &Path, p: &Path) -> Option<String> {
    let rel = p.strip_prefix(file).ok()?;
    Some(
        rel.components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

fn arc_path(file: &Path, inner: &str) -> PathBuf {
    let mut p = file.to_path_buf();
    for c in inner.split('/').filter(|c| !c.is_empty()) {
        p.push(c);
    }
    p
}

pub struct Panel {
    /// Папка на диске. Пока открыт сервер или архив, тут остаётся последняя папка диска.
    pub path: PathBuf,
    pub remote: Option<RemoteLoc>,
    pub archive: Option<ArchiveLoc>,
    entries: Arc<Vec<Entry>>,
    order: Vec<usize>,
    sorting: Option<Receiver<(SortKey, bool, Vec<usize>)>>,
    /// Индексы `entries`, видимые после фильтра. Индекс 0 может быть «..».
    view: Vec<usize>,
    pub cursor: usize,
    marked: HashSet<PathBuf>,
    pub sort: SortKey,
    pub desc: bool,
    pub filter: String,
    pub filter_open: bool,
    pub path_edit: Option<String>,
    history: Vec<PathBuf>,
    hist_pos: usize,
    pub error: Option<String>,
    loading: Option<Receiver<LoadResult>>,
    /// Когда началась текущая загрузка и какая папка показана на экране сейчас.
    loading_since: Option<std::time::Instant>,
    /// Порядок, в котором фоновая загрузка уже отсортировала список.
    load_sort: (SortKey, bool),
    loaded_path: PathBuf,
    pending_select: Option<String>,
    scroll_to_cursor: bool,
    /// Смещение прокрутки списка с прошлого кадра: по нему ставим новое сразу, без анимации.
    list_offset: f32,
    typeahead: String,
    typeahead_at: f64,
    pub space: (Option<u64>, Option<u64>),
    pub show_hidden: bool,
    focus_filter: bool,
    focus_path: bool,
    /// Когда путь папки скопирован кнопкой в строке пути (для «Скопировано»).
    path_copied_at: Option<f64>,
    /// Текущая папка в избранном (выставляет приложение перед отрисовкой).
    pub is_favorite: bool,
    /// Внизу панели открыт встроенный терминал (подсветить кнопку «cmd»).
    pub term_open: bool,
    /// Посчитанные размеры папок: (размер, подсчёт закончен).
    sizes: HashMap<PathBuf, (DirSize, bool)>,
    size_queue: Option<SizeQueue>,
    /// Идёт перетаскивание файлов (выставляет приложение): панель подсвечивает цель.
    pub drag_pos: Option<egui::Pos2>,
    /// Папка под указателем во время перетаскивания.
    pub drop_hover: Option<PathBuf>,
    /// Прямоугольник панели в последнем кадре.
    pub rect: Rect,
    /// Высота подвала в прошлом кадре: список занимает всё остальное.
    footer_h: f32,
    /// Статистика подвала пересчитывается только после изменения списка/отметок.
    stats_cache: Option<(usize, usize, usize, u64)>,
    max_size_cache: Option<u64>,
    /// Сколько отметок снято из-за фильтра; показываем это в подвале.
    filtered_marks_notice: Option<usize>,
    opening: Option<PendingOpen>,
    archive_password_needed: bool,
    /// Уникальный номер панели: состояние egui (прокрутка, поля ввода) у каждой вкладки своё.
    uid: u64,
    /// Приложение выставляет этот флаг после файловых операций.
    pub needs_reload: bool,
}

/// Что панель просит сделать приложение.
pub enum PanelAction {
    Activate,
    Cmd(Cmd),
    /// Системное меню Проводника: для выделения или для фона папки.
    ShellMenu {
        background: bool,
    },
    /// Начато перетаскивание выделенного (или строки под указателем).
    DragStart,
    /// Открыть папку в новой вкладке (средняя кнопка).
    OpenInTab(PathBuf),
    /// Переход к записи истории (из меню стрелок назад/вперёд).
    History(usize),
}

fn parent_entry(parent: &Path) -> Entry {
    Entry {
        name: "..".into(),
        path: parent.to_path_buf(),
        is_dir: true,
        size: 0,
        modified: None,
        hidden: false,
        ext: String::new(),
    }
}

impl Panel {
    pub fn new(ctx: &egui::Context, path: PathBuf, show_hidden: bool) -> Self {
        let mut p = Self::new_lazy(path, show_hidden);
        p.reload(ctx);
        p
    }

    /// Создать панель без начала чтения каталога. Приложение может отложить загрузку.
    pub fn new_lazy(path: PathBuf, show_hidden: bool) -> Self {
        let p = Self {
            path: path.clone(),
            remote: None,
            archive: None,
            entries: Arc::default(),
            order: Vec::new(),
            sorting: None,
            view: Vec::new(),
            cursor: 0,
            marked: HashSet::new(),
            sort: SortKey::Name,
            desc: false,
            filter: String::new(),
            filter_open: false,
            path_edit: None,
            history: vec![path],
            hist_pos: 0,
            error: None,
            loading: None,
            loading_since: None,
            load_sort: (SortKey::Name, false),
            loaded_path: PathBuf::new(),
            pending_select: None,
            scroll_to_cursor: true,
            list_offset: 0.0,
            typeahead: String::new(),
            typeahead_at: 0.0,
            space: (None, None),
            show_hidden,
            focus_filter: false,
            focus_path: false,
            path_copied_at: None,
            is_favorite: false,
            term_open: false,
            sizes: HashMap::new(),
            size_queue: None,
            drag_pos: None,
            drop_hover: None,
            rect: Rect::NOTHING,
            footer_h: 30.0,
            stats_cache: None,
            max_size_cache: None,
            filtered_marks_notice: None,
            opening: None,
            archive_password_needed: false,
            uid: {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            needs_reload: true,
        };
        p
    }

    // ---------- данные ----------

    pub fn is_loading(&self) -> bool {
        self.loading.is_some() || self.sorting.is_some() || self.opening.is_some()
    }

    pub fn reload(&mut self, ctx: &egui::Context) {
        self.needs_reload = false;
        self.archive_password_needed = false;
        if self.pending_select.is_none() {
            self.pending_select = self.cursor_entry().map(|e| e.name.clone());
        }
        let (tx, rx) = mpsc::channel();
        let path = self.cur();
        let hidden = self.show_hidden;
        let (sort, desc) = (self.sort, self.desc);
        self.load_sort = (sort, desc);
        if let Some(r) = &self.remote {
            let (pool, rpath) = (r.pool.clone(), r.rpath.clone());
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let mut sess = pool.take();
                let listed = sess.list(&rpath);
                pool.give(sess);
                let res = listed.map(|list| {
                    let mut v: Vec<Entry> = list
                        .into_iter()
                        .filter(|e| hidden || !e.name.starts_with('.'))
                        .map(|e| Entry {
                            path: PathBuf::from(remote::join(&rpath, &e.name)),
                            is_dir: e.is_dir,
                            size: e.size,
                            modified: e.modified,
                            hidden: e.name.starts_with('.'),
                            ext: if e.is_dir {
                                String::new()
                            } else {
                                Path::new(&e.name)
                                    .extension()
                                    .map(|x| x.to_string_lossy().to_lowercase())
                                    .unwrap_or_default()
                            },
                            name: e.name,
                        })
                        .collect();
                    sort_entries(&mut v, sort, desc);
                    v
                });
                let _ = tx.send((PathBuf::from(&rpath), res, (None, None), None));
                ctx.request_repaint();
            });
            self.loading = Some(rx);
            self.loading_since = Some(std::time::Instant::now());
            return;
        }
        if let Some(a) = &mut self.archive {
            let file = a.file.clone();
            let disk_file = a.disk_file.clone();
            let inner = a.inner.clone();
            let index = a.index.clone();
            let password = a.password.take();
            let scratch = a.scratch.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let res = (|| {
                    let cached = index.lock().unwrap().clone();
                    let arc = match cached {
                        Some(a) if !a.is_stale() => a,
                        _ => {
                            let mut a = Archive::open_with_password(&disk_file, password.as_deref())?;
                            if let Some(scratch) = scratch {
                                a.keep_scratch(scratch);
                            }
                            let a = Arc::new(a);
                            *index.lock().unwrap() = Some(a.clone());
                            a
                        }
                    };
                    let mut v: Vec<Entry> = arc
                        .list(&inner)?
                        .into_iter()
                        .map(|e| Entry {
                            path: arc_path(&file, &archive::join(&inner, &e.name)),
                            is_dir: e.is_dir,
                            size: e.size,
                            modified: e.modified,
                            hidden: false,
                            ext: if e.is_dir {
                                String::new()
                            } else {
                                Path::new(&e.name)
                                    .extension()
                                    .map(|x| x.to_string_lossy().to_lowercase())
                                    .unwrap_or_default()
                            },
                            name: e.name,
                        })
                        .collect();
                    sort_entries(&mut v, sort, desc);
                    Ok(v)
                })();
                let _ = tx.send((arc_path(&file, &inner), res, (None, None), None));
                ctx.request_repaint();
            });
            self.loading = Some(rx);
            self.loading_since = Some(std::time::Instant::now());
            return;
        }
        // Том недавно не отвечал: не плодим зависшие потоки, отвечаем сразу.
        if strela_core::guard::is_hung(&strela_core::guard::volume_key(&path)) {
            let err = std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "Путь не отвечает. Повторите позже (Ctrl+R)",
            );
            let _ = tx.send((path, Err(err), (None, None), None));
            self.loading = Some(rx);
            self.loading_since = Some(std::time::Instant::now());
            return;
        }
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            // Сортировка тоже в фоне: на ста тысячах файлов это десятки миллисекунд.
            let mut r = list_dir(&path, hidden);
            // Закрытая ссылка (системные «Моя музыка», «Мои рисунки» в Documents): идём по ней.
            let mut redirect = None;
            if r.as_ref()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
            {
                if let Some(t) = strela_core::listing::link_target_dir(&path) {
                    if let Ok(v) = list_dir(&t, hidden) {
                        r = Ok(v);
                        redirect = Some(t);
                    }
                }
            }
            let r = r.map(|mut v| {
                sort_entries(&mut v, sort, desc);
                v
            });
            let sp = drives::space(redirect.as_deref().unwrap_or(&path));
            let _ = tx.send((path, r, sp, redirect));
            ctx.request_repaint();
        });
        self.loading = Some(rx);
        self.loading_since = Some(std::time::Instant::now());
    }

    /// Пока вкладка загружается, старые строки недоступны. Отметки сверим с новым списком.
    pub fn reload_deferred(&mut self, ctx: &egui::Context) {
        if self.pending_select.is_none() {
            self.pending_select = self.cursor_entry().map(|e| e.name.clone());
        }
        self.replace_entries(Vec::new());
        self.view.clear();
        self.cursor = 0;
        self.invalidate_stats();
        self.reload(ctx);
    }

    /// Загрузка идёт дольше трёх секунд — вероятно, сеть не отвечает.
    pub fn load_is_slow(&self) -> bool {
        self.loading.is_some() && self.loading_since.is_some_and(|t| t.elapsed().as_secs_f32() > 3.0)
    }

    /// Отменить долгую загрузку и вернуться к показанной папке; путь помечается не отвечающим.
    pub fn cancel_load(&mut self, ctx: &egui::Context) {
        if self.loading.take().is_none() {
            return;
        }
        self.loading_since = None;
        if let Some(r) = &mut self.remote {
            if !self.loaded_path.as_os_str().is_empty() {
                r.rpath = remote_str(&self.loaded_path);
            }
            self.pending_select = None;
            self.error = Some("Загрузка отменена: сервер не отвечает".into());
            return;
        }
        if self.archive.is_some() {
            self.pending_select = None;
            if self.archive.as_ref().is_some_and(|loc| loc.parent.is_some()) {
                self.leave_archive(ctx);
            } else {
                self.leave_archive_to_disk();
            }
            self.error = Some("Чтение архива отменено".into());
            return;
        }
        strela_core::guard::report_hung(&strela_core::guard::volume_key(&self.path));
        if !self.loaded_path.as_os_str().is_empty() {
            self.path = self.loaded_path.clone();
        }
        self.pending_select = None;
        self.error = Some("Загрузка отменена: путь не отвечает".into());
    }

    /// Забирает результаты фоновой работы: чтение каталога и размеры папок.
    pub fn poll(&mut self) {
        self.poll_sort();
        if self.sorting.is_none() {
            self.poll_sizes();
        }
        if let Some((ctx, file, rx)) = &self.opening {
            let result = rx.try_recv();
            if let Ok(result) = result {
                let (ctx, file) = (ctx.clone(), file.clone());
                self.opening = None;
                match result {
                    Ok(OpenFile::Archive { disk_file, scratch }) => {
                        let parent = self.archive.take().map(Box::new);
                        self.set_archive(&ctx, file, disk_file, scratch.map(Arc::new), parent);
                    }
                    Ok(OpenFile::External { path, scratch }) => match open::that_detached(&path) {
                        Ok(()) => {
                            if let Some(scratch) = scratch {
                                let _ = scratch.keep();
                            }
                        }
                        Err(e) => self.error = Some(format!("Не удалось открыть «{}»: {e}", path.display())),
                    },
                    Err(e) => self.error = Some(e),
                }
            } else if matches!(result, Err(mpsc::TryRecvError::Disconnected)) {
                self.opening = None;
            }
        }
        let Some(rx) = &self.loading else { return };
        let Ok((mut path, result, space, redirect)) = rx.try_recv() else {
            return;
        };
        self.loading = None;
        self.loading_since = None;
        if path != self.cur() {
            return;
        }
        if let Some(t) = redirect {
            // Панель переходит туда, куда ведёт ссылка; в истории — тоже цель.
            if let Some(h) = self.history.get_mut(self.hist_pos).filter(|h| **h == path) {
                *h = t.clone();
            }
            self.path = t.clone();
            path = t;
        }
        self.loaded_path = path.clone();
        self.space = space;
        let mut resort = false;
        match result {
            Ok(mut list) => {
                self.error = None;
                // Посчитанные размеры папок переживают перечитывание — и участвуют в сортировке.
                let mut resize = false;
                for e in list.iter_mut().filter(|e| e.is_dir) {
                    if let Some((s, _)) = self.sizes.get(&e.path) {
                        e.size = s.bytes;
                        resize = true;
                    }
                }
                // Порядок могли сменить, пока список читался; или поменялись размеры папок.
                resort = (resize && self.sort == SortKey::Size) || self.load_sort != (self.sort, self.desc);
                if let Some(parent) = self.parent_of_cur() {
                    list.insert(0, parent_entry(&parent));
                }
                self.replace_entries(list);
                if !self.marked.is_empty() {
                    let alive: HashSet<_> = self.entries.iter().map(|e| &e.path).collect();
                    self.marked.retain(|p| alive.contains(p));
                }
                self.invalidate_stats();
            }
            Err(e) => {
                self.archive_password_needed = self.archive.is_some()
                    && e.kind() == std::io::ErrorKind::PermissionDenied
                    && e.to_string().to_lowercase().contains("парол");
                self.error = Some(e.to_string());
                self.replace_entries(self.parent_of_cur().map(|p| vec![parent_entry(&p)]).unwrap_or_default());
                self.marked.clear();
                self.invalidate_stats();
            }
        }
        self.rebuild_view();
        let sel = self.pending_select.take();
        self.cursor = sel
            .and_then(|n| {
                self.view
                    .iter()
                    .position(|&i| self.entries[i].name.eq_ignore_ascii_case(&n))
            })
            .unwrap_or(0)
            .min(self.view.len().saturating_sub(1));
        self.scroll_to_cursor = true;
        if resort {
            self.sort_keeping_cursor();
        }
    }

    fn poll_sizes(&mut self) {
        let Some(q) = &mut self.size_queue else { return };
        let updates = q.poll();
        if updates.is_empty() {
            return;
        }
        let mut finished = false;
        // Индексируем только обновившиеся папки, а не все файлы каталога.
        let mut changed = HashMap::with_capacity(updates.len());
        for u in &updates {
            finished |= u.done;
            changed.insert(u.path.as_path(), u.size.bytes);
        }
        for e in Arc::make_mut(&mut self.entries).iter_mut().filter(|e| e.is_dir) {
            if let Some(bytes) = changed.remove(e.path.as_path()) {
                e.size = bytes;
                if changed.is_empty() {
                    break;
                }
            }
        }
        for u in updates {
            self.sizes.insert(u.path, (u.size, u.done));
        }
        self.invalidate_stats();
        // Размер папки изменился — порядок «по размеру» мог устареть.
        if finished && self.sort == SortKey::Size {
            self.sort_keeping_cursor();
        }
    }

    /// Размер папки, если его считали: (размер, подсчёт закончен).
    #[cfg(test)]
    pub fn dir_size(&self, path: &Path) -> Option<(DirSize, bool)> {
        self.sizes.get(path).copied()
    }

    /// Сколько папок ещё считается.
    pub fn sizes_pending(&self) -> usize {
        self.size_queue.as_ref().map_or(0, SizeQueue::pending)
    }

    fn request_size(&mut self, ctx: &egui::Context, path: PathBuf) {
        // Размер папки на сервере не считаем: это сотни запросов по сети.
        if self.is_virtual() || self.sizes.contains_key(&path) {
            return;
        }
        self.sizes.insert(path.clone(), (DirSize::default(), false));
        let ctx = ctx.clone();
        self.size_queue
            .get_or_insert_with(|| SizeQueue::new(move || ctx.request_repaint()))
            .request(path);
    }

    /// Пробел, как в Total Commander: отметить файл, а для папки ещё и посчитать размер.
    pub fn mark_and_measure(&mut self, ctx: &egui::Context) {
        self.toggle_mark_cursor();
        if let Some(e) = self.cursor_entry().filter(|e| e.is_dir && e.name != "..") {
            let path = e.path.clone();
            self.request_size(ctx, path);
        }
    }

    /// Посчитать размеры всех папок в панели.
    pub fn measure_all(&mut self, ctx: &egui::Context) {
        let dirs: Vec<PathBuf> = self
            .entries
            .iter()
            .filter(|e| e.is_dir && e.name != "..")
            .map(|e| e.path.clone())
            .collect();
        for d in dirs {
            self.request_size(ctx, d);
        }
    }

    /// Забыть посчитанные размеры (при явном обновлении они пересчитываются заново).
    pub fn forget_sizes(&mut self) {
        self.sizes.clear();
        self.size_queue = None;
        // При обновлении список заменится целиком. Не копируем его, пока идёт сортировка.
    }

    fn replace_entries(&mut self, entries: Vec<Entry>) {
        self.sorting = None;
        self.order = Vec::new();
        self.entries = Arc::new(entries);
    }

    fn sort_keeping_cursor(&mut self) {
        // Не запускаем ещё один поток при повторных нажатиях на заголовок.
        if self.sorting.is_some() {
            return;
        }
        let entries = self.entries.clone();
        let (key, desc) = (self.sort, self.desc);
        let sort = move || {
            let mut order: Vec<_> = (0..entries.len()).collect();
            let first = usize::from(entries.first().is_some_and(|e| e.name == ".."));
            order[first..].sort_by(|&i, &j| strela_core::listing::compare_entries(&entries[i], &entries[j], key, desc));
            drop(entries);
            order
        };
        if self.entries.len() >= 10_000 {
            let (tx, rx) = mpsc::channel();
            self.sorting = Some(rx);
            std::thread::spawn(move || {
                let _ = tx.send((key, desc, sort()));
            });
        } else {
            self.apply_order(sort());
        }
    }

    fn poll_sort(&mut self) {
        let Some(rx) = &self.sorting else { return };
        let result = rx.try_recv();
        if matches!(result, Err(mpsc::TryRecvError::Empty)) {
            return;
        }
        self.sorting = None;
        match result {
            Ok((key, desc, order)) if (key, desc) == (self.sort, self.desc) => self.apply_order(order),
            Ok(_) => self.sort_keeping_cursor(),
            Err(_) => self.error = Some("Не удалось отсортировать список".into()),
        }
    }

    fn apply_order(&mut self, order: Vec<usize>) {
        // За время сортировки могли поменяться и фильтр, и текущая строка.
        let current = self.view.get(self.cursor).copied();
        self.order = order;
        self.rebuild_view();
        if let Some(i) = current {
            self.cursor = self.view.iter().position(|&j| j == i).unwrap_or(0);
            self.scroll_to_cursor = true;
        }
    }

    fn rebuild_view(&mut self) {
        if self.order.is_empty() {
            self.view.clear();
            self.view.extend(0..self.entries.len());
        } else {
            self.view.clone_from(&self.order);
        }
        if !self.filter.trim().is_empty() {
            let f = strela_core::search::NameFilter::new(&self.filter);
            self.view
                .retain(|&i| self.entries[i].name == ".." || f.matches(&self.entries[i].name));
        }
        self.cursor = self.cursor.min(self.view.len().saturating_sub(1));
    }

    pub fn resort(&mut self, key: SortKey) {
        if self.sort == key {
            self.desc = !self.desc;
        } else {
            self.sort = key;
            self.desc = false;
        }
        self.sort_keeping_cursor();
    }

    pub fn set_filter(&mut self, f: String) {
        // Уточнение простой подстроки может только сократить предыдущий результат.
        let narrower =
            !self.filter.trim().is_empty() && !f.contains(['*', '?']) && f.starts_with(&self.filter) && f.is_ascii();
        self.filter = f;
        if narrower {
            let matcher = strela_core::search::NameFilter::new(&self.filter);
            self.view
                .retain(|&i| self.entries[i].name == ".." || matcher.matches(&self.entries[i].name));
            self.cursor = self.cursor.min(self.view.len().saturating_sub(1));
        } else {
            self.rebuild_view();
        }
        self.filtered_marks_notice = None;
        if !self.marked.is_empty() && !self.filter.trim().is_empty() {
            let matcher = strela_core::search::NameFilter::new(&self.filter);
            let before = self.marked.len();
            self.marked
                .retain(|p| p.file_name().is_some_and(|n| matcher.matches(&n.to_string_lossy())));
            let removed = before - self.marked.len();
            if removed > 0 {
                self.filtered_marks_notice = Some(removed);
                self.invalidate_stats();
            }
        }
        self.scroll_to_cursor = true;
    }

    pub fn select_name(&mut self, name: &str) {
        if let Some(pos) = self.view.iter().position(|&i| self.entries[i].name == name) {
            self.cursor = pos;
            self.scroll_to_cursor = true;
        } else {
            self.pending_select = Some(name.to_string());
        }
    }

    pub fn cursor_entry(&self) -> Option<&Entry> {
        self.view.get(self.cursor).map(|&i| &self.entries[i])
    }

    /// Выделенные файлы, а если их нет — файл под курсором.
    pub fn targets(&self) -> Vec<PathBuf> {
        if !self.marked.is_empty() {
            let v: Vec<PathBuf> = self
                .view
                .iter()
                .map(|&i| &self.entries[i])
                .filter(|e| self.marked.contains(&e.path))
                .map(|e| e.path.clone())
                .collect();
            return v;
        }
        self.cursor_entry()
            .filter(|e| e.name != "..")
            .map(|e| vec![e.path.clone()])
            .unwrap_or_default()
    }

    fn invalidate_stats(&mut self) {
        self.stats_cache = None;
        self.max_size_cache = None;
    }

    pub fn clear_marks(&mut self) {
        if !self.marked.is_empty() {
            self.marked.clear();
            if let Some((_, _, count, size)) = &mut self.stats_cache {
                *count = 0;
                *size = 0;
            }
        }
    }

    pub fn stats(&mut self) -> (usize, usize, usize, u64) {
        if let Some(stats) = self.stats_cache {
            return stats;
        }
        let mut dirs = 0;
        let mut files = 0;
        let mut marked_size = 0u64;
        for e in self.entries.iter() {
            if !e.is_dir {
                files += 1;
            } else if e.name != ".." {
                dirs += 1;
            }
            if !self.marked.is_empty() && self.marked.contains(&e.path) {
                marked_size = marked_size.saturating_add(e.size);
            }
        }
        let stats = (dirs, files, self.marked.len(), marked_size);
        self.stats_cache = Some(stats);
        stats
    }

    // ---------- навигация ----------

    pub fn navigate(&mut self, ctx: &egui::Context, path: PathBuf, select: Option<String>) {
        if let Some(a) = &self.archive {
            match inner_of(&a.file, &path) {
                Some(inner) => self.navigate_archive(ctx, inner, select),
                None => {
                    let mut parent = a.parent.as_deref();
                    while let Some(loc) = parent {
                        if let Some(inner) = inner_of(&loc.file, &path) {
                            self.archive = Some(loc.clone());
                            self.reset_view();
                            self.loaded_path = PathBuf::new();
                            self.navigate_archive(ctx, inner, select);
                            return;
                        }
                        parent = loc.parent.as_deref();
                    }
                    self.go_local(ctx, path, select);
                }
            }
            return;
        }
        if self.remote.is_some() {
            // Выход из корня сервера (строка «..» с пустым путём) — назад на диск.
            if path.as_os_str().is_empty() {
                self.leave_remote(ctx);
            } else {
                self.navigate_remote(ctx, remote_str(&path), select);
            }
            return;
        }
        self.go(ctx, path, select, true);
    }

    /// Перейти в папку на диске. Если открыт сервер — сначала отключиться от него.
    pub fn go_local(&mut self, ctx: &egui::Context, path: PathBuf, select: Option<String>) {
        let was_remote = self.remote.take().is_some();
        if self.archive.take().is_some() || was_remote {
            // Идущая загрузка списка с сервера больше не нужна: поток доработает сам.
            self.loading = None;
            self.loading_since = None;
            self.loaded_path = PathBuf::new();
            self.reset_view();
        }
        self.path_edit = None;
        self.go(ctx, path, select, true);
    }

    pub fn is_remote(&self) -> bool {
        self.remote.is_some()
    }

    pub fn is_archive(&self) -> bool {
        self.archive.is_some()
    }

    /// Панель показывает не папку на диске (сервер или архив).
    pub fn is_virtual(&self) -> bool {
        self.remote.is_some() || self.archive.is_some()
    }

    /// Куда смотрит панель: путь на диске, на сервере или внутри архива.
    pub fn cur(&self) -> PathBuf {
        if let Some(a) = &self.archive {
            return arc_path(&a.file, &a.inner);
        }
        match &self.remote {
            Some(r) => PathBuf::from(&r.rpath),
            None => self.path.clone(),
        }
    }

    /// Папка выше текущей; на сервере у корня «родитель» пустой — это выход с сервера.
    fn parent_of_cur(&self) -> Option<PathBuf> {
        if let Some(a) = &self.archive {
            return if a.inner.is_empty() {
                a.file.parent().map(Path::to_path_buf)
            } else {
                Some(arc_path(&a.file, archive::parent(&a.inner)))
            };
        }
        match &self.remote {
            Some(r) if r.rpath.trim_matches('/').is_empty() => Some(PathBuf::new()),
            Some(r) => Some(PathBuf::from(remote::parent(&r.rpath))),
            None => self.path.parent().map(Path::to_path_buf),
        }
    }

    /// Открыть сервер в этой панели.
    pub fn connect_remote(&mut self, ctx: &egui::Context, pool: Pool, start: String, title: String) {
        self.archive = None;
        self.remote = Some(RemoteLoc {
            pool,
            rpath: start,
            title,
        });
        self.reset_view();
        self.loaded_path = PathBuf::new();
        self.path_edit = None;
        self.pending_select = None;
        self.error = None;
        self.reload(ctx);
    }

    /// Закрыть сервер и вернуться к папке на диске.
    pub fn leave_remote(&mut self, ctx: &egui::Context) {
        if self.remote.take().is_some() {
            self.loading = None;
            self.loaded_path = PathBuf::new();
            self.path_edit = None;
            self.reset_view();
            self.pending_select = None;
            self.error = None;
            self.reload(ctx);
        }
    }

    pub fn navigate_remote(&mut self, ctx: &egui::Context, rpath: String, select: Option<String>) {
        let Some(r) = &mut self.remote else { return };
        if r.rpath != rpath {
            r.rpath = rpath;
            self.reset_view();
        }
        self.pending_select = select;
        self.error = None;
        self.reload(ctx);
    }

    /// Открыть архив как папку.
    pub fn enter_archive(&mut self, ctx: &egui::Context, file: PathBuf) {
        // Архив в папке на диске: эта папка остаётся «домашней» панели, пока архив открыт.
        if let Some(dir) = file.parent() {
            if self.remote.is_none() {
                self.path = dir.to_path_buf();
            }
        }
        self.remote = None;
        self.set_archive(ctx, file.clone(), file, None, None);
    }

    fn set_archive(
        &mut self,
        ctx: &egui::Context,
        file: PathBuf,
        disk_file: PathBuf,
        scratch: Option<Arc<tempfile::TempDir>>,
        parent: Option<Box<ArchiveLoc>>,
    ) {
        self.archive = Some(ArchiveLoc {
            file,
            disk_file,
            scratch,
            parent,
            password: None,
            inner: String::new(),
            index: Arc::default(),
        });
        self.reset_view();
        self.loaded_path = PathBuf::new();
        self.path_edit = None;
        self.pending_select = None;
        self.error = None;
        self.reload(ctx);
    }

    pub fn needs_archive_password(&self) -> bool {
        self.archive.is_some() && self.archive_password_needed
    }

    pub fn retry_archive_password(&mut self, ctx: &egui::Context, password: String) {
        if !self.needs_archive_password() {
            return;
        }
        if let Some(a) = &mut self.archive {
            a.password = Some(Arc::from(password));
            a.index = Arc::default();
            self.error = None;
            self.reload(ctx);
        }
    }

    pub fn navigate_archive(&mut self, ctx: &egui::Context, inner: String, select: Option<String>) {
        let Some(a) = &mut self.archive else { return };
        if a.inner != inner {
            a.inner = inner;
            self.reset_view();
        }
        self.pending_select = select;
        self.error = None;
        self.reload(ctx);
    }

    /// Закрыть архив и вернуться в папку, где он лежит, с курсором на нём.
    pub fn leave_archive(&mut self, ctx: &egui::Context) {
        let Some(a) = &mut self.archive else { return };
        let name = a.file.file_name().map(|n| n.to_string_lossy().into_owned());
        if let Some(parent) = a.parent.take() {
            self.archive = Some(*parent);
            self.reset_view();
            self.loaded_path = PathBuf::new();
            self.path_edit = None;
            self.pending_select = name;
            self.error = None;
            self.reload(ctx);
            return;
        }
        let dir = a
            .file
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.path.clone());
        self.go_local(ctx, dir, name);
    }

    /// Закрыть архив без перечитывания (чтение отменено).
    fn leave_archive_to_disk(&mut self) {
        if self.archive.take().is_some() {
            self.loaded_path = PathBuf::new();
            self.reset_view();
            if let Some(p) = self.parent_of_cur() {
                self.replace_entries(vec![parent_entry(&p)]);
                self.rebuild_view();
            }
        }
    }

    /// Файл под курсором для быстрого просмотра.
    pub fn archive_preview(&self) -> Option<(Arc<Archive>, String)> {
        let a = self.archive.as_ref()?;
        let entry = self.cursor_entry()?;
        if entry.is_dir {
            return None;
        }
        Some((a.archive()?, inner_of(&a.file, &entry.path)?))
    }

    /// Выделенное в архиве (или под курсором): (оглавление, показанная папка, пути внутри архива).
    pub fn archive_selection(&self) -> Option<(Arc<Archive>, String, Vec<String>)> {
        let a = self.archive.as_ref()?;
        let arc = a.archive()?;
        let items: Vec<String> = self
            .targets()
            .iter()
            .filter_map(|p| inner_of(&a.file, p))
            .filter(|s| !s.is_empty())
            .collect();
        Some((arc, a.inner.clone(), items))
    }

    fn reset_view(&mut self) {
        self.opening = None;
        self.sizes.clear();
        self.size_queue = None;
        self.clear_marks();
        self.filter.clear();
        self.filtered_marks_notice = None;
        self.filter_open = false;
        self.cursor = 0;
        self.replace_entries(Vec::new());
        self.view.clear();
        self.invalidate_stats();
    }

    /// Объекты с этими путями (точное совпадение, регистр важен).
    pub fn remote_items_for(&self, paths: &[PathBuf]) -> Vec<RemoteItem> {
        let paths: HashSet<_> = paths.iter().collect();
        self.entries
            .iter()
            .filter(|e| paths.contains(&e.path))
            .map(|e| RemoteItem {
                path: remote_str(&e.path),
                is_dir: e.is_dir,
                size: e.size,
                modified: e.modified,
            })
            .collect()
    }

    /// Выделенное (или под курсором) на сервере, со свойствами для передачи.
    pub fn remote_items(&self) -> Vec<RemoteItem> {
        let pick = |e: &Entry| RemoteItem {
            path: remote_str(&e.path),
            is_dir: e.is_dir,
            size: e.size,
            modified: e.modified,
        };
        if !self.marked.is_empty() {
            return self
                .view
                .iter()
                .map(|&i| &self.entries[i])
                .filter(|e| self.marked.contains(&e.path))
                .map(pick)
                .collect();
        }
        self.cursor_entry()
            .filter(|e| e.name != "..")
            .map(|e| vec![pick(e)])
            .unwrap_or_default()
    }

    fn go(&mut self, ctx: &egui::Context, path: PathBuf, select: Option<String>, record: bool) {
        self.opening = None;
        if record {
            self.history.truncate(self.hist_pos + 1);
            if self.history.last() != Some(&path) {
                self.history.push(path.clone());
            }
            self.hist_pos = self.history.len() - 1;
        }
        if path != self.path {
            self.sizes.clear();
            self.size_queue = None;
            self.clear_marks();
            self.filter.clear();
            self.filtered_marks_notice = None;
            self.filter_open = false;
            self.cursor = 0;
        }
        self.path = path;
        self.pending_select = select;
        self.error = None;
        self.reload(ctx);
    }

    pub fn back(&mut self, ctx: &egui::Context) {
        if self.is_virtual() {
            return self.up(ctx);
        }
        if self.hist_pos > 0 {
            self.hist_pos -= 1;
            let p = self.history[self.hist_pos].clone();
            self.go(ctx, p, None, false);
        }
    }

    pub fn forward(&mut self, ctx: &egui::Context) {
        if self.is_virtual() {
            return;
        }
        if self.hist_pos + 1 < self.history.len() {
            self.hist_pos += 1;
            let p = self.history[self.hist_pos].clone();
            self.go(ctx, p, None, false);
        }
    }

    pub fn up(&mut self, ctx: &egui::Context) {
        if let Some(a) = &self.archive {
            if a.inner.is_empty() {
                return self.leave_archive(ctx);
            }
            let name = archive::file_name(&a.inner).to_string();
            let parent = archive::parent(&a.inner).to_string();
            return self.navigate_archive(ctx, parent, Some(name));
        }
        if let Some(r) = &self.remote {
            if r.rpath.trim_matches('/').is_empty() {
                return self.leave_remote(ctx);
            }
            let name = remote::file_name(&r.rpath).to_string();
            let parent = remote::parent(&r.rpath);
            return self.navigate_remote(ctx, parent, Some(name));
        }
        if let Some(parent) = self.path.parent().map(Path::to_path_buf) {
            let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned());
            self.navigate(ctx, parent, name);
        }
    }

    /// Enter: зайти в папку или открыть файл системным приложением.
    pub fn open_cursor(&mut self, ctx: &egui::Context) -> Result<(), String> {
        let Some(e) = self.cursor_entry().cloned() else {
            return Ok(());
        };
        if e.name == ".." {
            self.up(ctx);
        } else if e.is_dir {
            self.navigate(ctx, e.path, None);
        } else if self.remote.is_some() {
            return Err(format!("«{}» лежит на сервере: F5 — скачать в другую панель", e.name));
        } else if self.archive.is_none() && archive::format_of(&e.path).is_some() {
            self.enter_archive(ctx, e.path);
        } else {
            let source = if let Some(a) = &self.archive {
                let Some(arc) = a.archive() else { return Ok(()) };
                let Some(inner) = inner_of(&a.file, &e.path) else {
                    return Ok(());
                };
                let mut depth = 1;
                let mut parent = a.parent.as_deref();
                while let Some(loc) = parent {
                    depth += 1;
                    parent = loc.parent.as_deref();
                }
                Some((arc, inner, depth))
            } else {
                None
            };
            let (tx, rx) = mpsc::channel();
            let file = e.path;
            let path = file.clone();
            let worker_ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = (|| {
                    let (disk_file, scratch) = if let Some((arc, inner, _)) = &source {
                        let (scratch, path) = archive::extract_to_scratch(arc, inner)
                            .map_err(|err| format!("Не удалось распаковать «{inner}»: {err}"))?;
                        (path, Some(scratch))
                    } else {
                        (path, None)
                    };
                    if archive::format_of(&disk_file).is_some() || archive::detect(&disk_file).is_some() {
                        if source.as_ref().is_some_and(|(_, _, depth)| *depth >= MAX_ARCHIVE_DEPTH) {
                            return Err(format!("Допустимая глубина вложенности архивов: {MAX_ARCHIVE_DEPTH}"));
                        }
                        Ok(OpenFile::Archive { disk_file, scratch })
                    } else {
                        Ok(OpenFile::External {
                            path: disk_file,
                            scratch,
                        })
                    }
                })();
                let _ = tx.send(result);
                worker_ctx.request_repaint();
            });
            self.opening = Some((ctx.clone(), file, rx));
        }
        Ok(())
    }

    pub fn toggle_mark_cursor(&mut self) {
        let Some(&i) = self.view.get(self.cursor) else { return };
        self.change_mark(i, true);
    }

    /// При изменении отметок не обходим каталог заново ради одной строки.
    fn change_mark(&mut self, i: usize, toggle: bool) {
        let entry = &self.entries[i];
        if entry.name == ".." {
            return;
        }
        let removed = toggle && self.marked.remove(&entry.path);
        if !removed && !self.marked.insert(entry.path.clone()) {
            return;
        }
        if let Some((_, _, count, bytes)) = &mut self.stats_cache {
            *count = self.marked.len();
            if removed && *bytes == u64::MAX {
                self.stats_cache = None;
            } else if removed {
                *bytes = bytes.saturating_sub(entry.size);
            } else {
                *bytes = bytes.saturating_add(entry.size);
            }
        }
    }

    pub fn select_all(&mut self) {
        self.marked.reserve(self.view.len().saturating_sub(self.marked.len()));
        for row in 0..self.view.len() {
            self.change_mark(self.view[row], false);
        }
    }

    pub fn invert_selection(&mut self) {
        for row in 0..self.view.len() {
            self.change_mark(self.view[row], true);
        }
    }

    fn move_cursor(&mut self, delta: isize, mark: bool) {
        if self.view.is_empty() {
            return;
        }
        let max = self.view.len() as isize - 1;
        let new = (self.cursor as isize + delta).clamp(0, max) as usize;
        if mark {
            let (a, b) = if new >= self.cursor {
                (self.cursor, new)
            } else {
                (new + 1, self.cursor + 1)
            };
            for idx in a..b.min(self.view.len()) {
                self.cursor = idx;
                self.toggle_mark_cursor();
            }
        }
        self.cursor = new;
        self.scroll_to_cursor = true;
    }

    /// Можно ли сейчас назад / вперёд по истории.
    fn can_go(&self) -> (bool, bool) {
        if self.is_virtual() {
            return (true, false);
        }
        (self.hist_pos > 0, self.hist_pos + 1 < self.history.len())
    }

    /// Переход к записи истории под номером `pos`.
    pub fn go_history(&mut self, ctx: &egui::Context, pos: usize) {
        if self.is_virtual() || pos >= self.history.len() || pos == self.hist_pos {
            return;
        }
        self.hist_pos = pos;
        let p = self.history[pos].clone();
        self.go(ctx, p, None, false);
    }

    /// Правый клик по стрелке — список папок назад (или вперёд) по истории.
    fn history_menu(&self, r: &egui::Response, back: bool, actions: &mut Vec<PanelAction>) {
        if self.is_virtual() {
            return;
        }
        let items: Vec<usize> = if back {
            (0..self.hist_pos).rev().take(15).collect()
        } else {
            (self.hist_pos + 1..self.history.len()).take(15).collect()
        };
        if items.is_empty() {
            return;
        }
        r.context_menu(|ui| {
            for k in items {
                let p = &self.history[k];
                let name = p
                    .file_name()
                    .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
                let b = ui.button(theme::icon_job(
                    egui_phosphor::regular::FOLDER_SIMPLE,
                    &name,
                    13.0,
                    theme::folder(),
                    theme::text(),
                ));
                if b.on_hover_text(p.display().to_string()).clicked() {
                    actions.push(PanelAction::History(k));
                    ui.close();
                }
            }
        });
    }

    /// Поле фильтра в шапке панели, справа от пути.
    fn header_filter(&mut self, ui: &mut Ui, id: &str, width: f32) {
        use egui_phosphor::regular as ic;
        let active = !self.filter.is_empty();
        let edit_id = egui::Id::unique((id, "filter"));
        let mut f = self.filter.clone();
        let frame_c = if active { theme::accent() } else { theme::border() };
        egui::Frame::new()
            .fill(theme::surface())
            .stroke(Stroke::new(1.0, frame_c))
            .corner_radius(6.0)
            .inner_margin(egui::Margin {
                left: 6,
                right: 4,
                top: 0,
                bottom: 0,
            })
            .show(ui, |ui| {
                ui.set_width(width - 10.0);
                ui.set_height(24.0);
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let icon_c = if active { theme::accent() } else { theme::text_faint() };
                    ui.label(theme::icon(ic::FUNNEL).size(theme::fs(13.0)).color(icon_c));
                    let clear_w = if active { 18.0 } else { 0.0 };
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut f)
                            .id(edit_id)
                            .frame(egui::Frame::NONE)
                            .hint_text("Фильтр")
                            .margin(egui::Margin::ZERO)
                            .align(egui::Align2::LEFT_CENTER)
                            .min_size(egui::vec2(0.0, 22.0))
                            .desired_width((ui.available_width() - clear_w).max(20.0)),
                    );
                    let r = r.on_hover_text(
                        "Фильтр по имени (Ctrl+F): часть имени или маски «*.rs; *.toml»\nEsc — сбросить",
                    );
                    if self.focus_filter {
                        r.request_focus();
                        self.focus_filter = false;
                    }
                    if r.has_focus() {
                        let (esc, down, enter) = ui.input(|i| {
                            (
                                i.key_pressed(Key::Escape),
                                i.key_pressed(Key::ArrowDown),
                                i.key_pressed(Key::Enter),
                            )
                        });
                        if esc {
                            f.clear();
                            r.surrender_focus();
                        } else if down || enter {
                            r.surrender_focus();
                        }
                    }
                    if active {
                        let x = egui::Button::new(theme::icon(ic::X).size(theme::fs(12.0)).color(theme::text_dim()))
                            .frame(false)
                            .min_size(egui::vec2(16.0, 16.0));
                        if ui.add(x).on_hover_text("Сбросить фильтр (Esc)").clicked() {
                            f.clear();
                        }
                    }
                });
            });
        if f != self.filter {
            self.set_filter(f);
        }
    }

    pub fn open_filter(&mut self) {
        self.filter_open = true;
        self.focus_filter = true;
    }

    pub fn open_path_edit(&mut self) {
        self.path_edit = Some(match &self.remote {
            Some(r) => r.rpath.clone(),
            None => self.cur().display().to_string(),
        });
        self.focus_path = true;
    }

    /// Навигационные клавиши. Вызывается только для активной панели без фокуса ввода.
    pub fn handle_keys(&mut self, ctx: &egui::Context, page: usize) -> Option<Cmd> {
        let mut cmd = None;
        let mut cancel = false;
        let page = page.max(1) as isize;
        ctx.input_mut(|i| {
            let shift = i.modifiers.shift;
            let plain = !i.modifiers.ctrl && !i.modifiers.alt && !i.modifiers.command;
            if !plain {
                return;
            }
            let keys = [
                (Key::ArrowDown, 1isize),
                (Key::ArrowUp, -1),
                (Key::PageDown, page),
                (Key::PageUp, -page),
                (Key::End, 1 << 30),
                (Key::Home, -(1 << 30)),
            ];
            for (k, d) in keys {
                let m = if shift { Modifiers::SHIFT } else { Modifiers::NONE };
                while i.consume_key(m, k) {
                    self.move_cursor(d, shift);
                }
            }
            if i.consume_key(Modifiers::NONE, Key::Enter) {
                cmd = Some(Cmd::Open);
            }
            if i.consume_key(Modifiers::NONE, Key::Insert) {
                self.toggle_mark_cursor();
                self.move_cursor(1, false);
            }
            if i.consume_key(Modifiers::NONE, Key::Space) {
                cmd = Some(Cmd::MarkMeasure);
            }
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                if self.load_is_slow() {
                    cancel = true;
                } else if !self.filter.is_empty() || self.filter_open {
                    self.filter_open = false;
                    self.set_filter(String::new());
                } else {
                    self.clear_marks();
                }
            }
            // Быстрый переход по первым буквам имени.
            let now = i.time;
            let mut typed = String::new();
            i.events.retain(|e| match e {
                egui::Event::Text(t) if !t.trim().is_empty() => {
                    typed.push_str(t);
                    false
                }
                _ => true,
            });
            if !typed.is_empty() {
                if now - self.typeahead_at > 1.0 {
                    self.typeahead.clear();
                }
                self.typeahead_at = now;
                self.typeahead.push_str(&typed.to_lowercase());
                self.jump_typeahead();
            }
        });
        if cancel {
            self.cancel_load(ctx);
        }
        cmd
    }

    fn jump_typeahead(&mut self) {
        let q = &self.typeahead;
        let pos = self
            .view
            .iter()
            .position(|&i| self.entries[i].name.to_lowercase().starts_with(q.as_str()))
            .or_else(|| {
                self.view
                    .iter()
                    .position(|&i| self.entries[i].name.to_lowercase().contains(q.as_str()))
            });
        if let Some(p) = pos {
            self.cursor = p;
            self.scroll_to_cursor = true;
        }
    }

    // ---------- отрисовка ----------

    /// Рисует панель в заданном прямоугольнике родительского `ui`.
    pub fn show_in_rect(&mut self, ui: &mut Ui, rect: Rect, active: bool) -> Vec<PanelAction> {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt(("panel", self.uid)));
        let id = format!("panel-{}", self.uid);
        self.ui(&mut child, active, &id)
    }

    fn ui(&mut self, ui: &mut Ui, active: bool, id: &str) -> Vec<PanelAction> {
        let mut actions = Vec::new();
        let columns = crate::columns::Columns::from_context(ui.ctx());
        let stroke = if active {
            Stroke::new(1.0, theme::accent().gamma_multiply(0.65))
        } else {
            Stroke::new(1.0, theme::border())
        };
        let frame = egui::Frame::new()
            .fill(theme::surface())
            .stroke(stroke)
            .corner_radius(CornerRadius::same(14))
            .inner_margin(egui::Margin::same(0));
        let resp = frame
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 0.0);
                self.path_bar(ui, id, &mut actions);
                self.column_header(ui, &columns);
                self.rows(ui, active, id, &columns, &mut actions);
                self.footer(ui, id, &mut actions);
            })
            .response;
        self.rect = resp.rect;
        if resp.contains_pointer() {
            use egui::PointerButton::{Extra1, Extra2};
            let (any, back, forward) = ui.input(|i| {
                let p = &i.pointer;
                (p.any_pressed(), p.button_pressed(Extra1), p.button_pressed(Extra2))
            });
            if any {
                actions.insert(0, PanelAction::Activate);
            }
            // Боковые кнопки мыши — назад и вперёд, как в Проводнике и браузере.
            if back {
                actions.push(PanelAction::Cmd(Cmd::Back));
            }
            if forward {
                actions.push(PanelAction::Cmd(Cmd::Forward));
            }
        }
        actions
    }

    fn path_bar(&mut self, ui: &mut Ui, id: &str, actions: &mut Vec<PanelAction>) {
        use egui_phosphor::regular as ic;
        egui::Frame::new()
            .inner_margin(egui::Margin {
                left: 8,
                right: 8,
                top: 8,
                bottom: 6,
            })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    let small = |ui: &mut Ui, icon: &str, tip: &str| {
                        ui.add(
                            egui::Button::new(theme::icon(icon).size(theme::fs(15.0)).color(theme::text_dim()))
                                .frame(false)
                                .min_size(egui::vec2(26.0, 26.0)),
                        )
                        .on_hover_text(tip)
                    };
                    if small(ui, ic::ARROW_LEFT, "Назад (Alt+←)").clicked() {
                        actions.push(PanelAction::Cmd(Cmd::Back));
                    }
                    if small(ui, ic::ARROW_UP, "Папка выше (Backspace)").clicked() {
                        actions.push(PanelAction::Cmd(Cmd::Up));
                    }
                    if self.remote.is_some()
                        && ui
                            .add(
                                egui::Button::new(theme::icon_job(
                                    ic::PLUGS,
                                    "Отключиться",
                                    12.5,
                                    theme::danger(),
                                    theme::text(),
                                ))
                                .min_size(egui::vec2(0.0, 26.0)),
                            )
                            .on_hover_text("Закрыть соединение и вернуться к дискам")
                            .clicked()
                    {
                        actions.push(PanelAction::Cmd(Cmd::Disconnect));
                    }
                    if self.archive.is_some()
                        && ui
                            .add(
                                egui::Button::new(theme::icon_job(
                                    ic::X,
                                    "Закрыть архив",
                                    12.5,
                                    theme::text_dim(),
                                    theme::text(),
                                ))
                                .min_size(egui::vec2(0.0, 26.0)),
                            )
                            .on_hover_text("Вернуться в папку, где лежит архив")
                            .clicked()
                    {
                        actions.push(PanelAction::Cmd(Cmd::Disconnect));
                    }
                    ui.add_space(4.0);

                    let edit_id = egui::Id::unique((id, "path-edit"));
                    if let Some(text) = &mut self.path_edit {
                        let r = ui.add(
                            egui::TextEdit::singleline(text)
                                .id(edit_id)
                                .desired_width(f32::INFINITY)
                                .font(egui::TextStyle::Body),
                        );
                        if self.focus_path {
                            r.request_focus();
                            self.focus_path = false;
                        }
                        if r.lost_focus() {
                            let entered = ui.input(|i| i.key_pressed(Key::Enter));
                            let t = text.trim().trim_matches('"').to_string();
                            self.path_edit = None;
                            let winpath = t.get(1..2) == Some(":") || t.starts_with("\\\\");
                            if entered && winpath && self.remote.is_some() && crate::app::dir_ok(Path::new(&t)) {
                                self.go_local(ui.ctx(), PathBuf::from(&t), None);
                            } else if entered && !t.is_empty() && self.remote.is_some() {
                                self.navigate_remote(ui.ctx(), t.replace('\\', "/"), None);
                            } else if entered && !t.is_empty() {
                                let p = PathBuf::from(&t);
                                let in_arc = self.archive.as_ref().is_some_and(|a| inner_of(&a.file, &p).is_some());
                                if in_arc {
                                    self.navigate(ui.ctx(), p, None);
                                } else if p.is_file() && archive::format_of(&p).is_some() {
                                    self.enter_archive(ui.ctx(), p);
                                } else if crate::app::dir_ok(&p) {
                                    self.navigate(ui.ctx(), p, None);
                                } else if p.is_file() {
                                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
                                    if let Some(parent) = p.parent() {
                                        self.navigate(ui.ctx(), parent.to_path_buf(), name);
                                    }
                                } else {
                                    self.error = Some(format!("Путь не найден: {t}"));
                                }
                            }
                        }
                        return;
                    }

                    if ui.available_width() < 390.0 {
                        // Не позволяем длинному имени папки расширять таблицу за край панели.
                        let path = self.cur();
                        let width = ui.available_width();
                        let filter_w = (width * 0.36).clamp(80.0, 132.0);
                        let show_filter = width > 155.0 || self.filter_open || !self.filter.is_empty();
                        let name_w = width - if show_filter { filter_w + 6.0 } else { 0.0 };
                        if name_w > 25.0 {
                            let name = crumb_label(&path, self.remote.as_ref().map(|r| r.title.as_str()));
                            if ui
                                .add_sized([name_w, 26.], egui::Button::new(name).truncate().frame(false))
                                .on_hover_text(path.display().to_string())
                                .clicked()
                            {
                                self.open_path_edit();
                            }
                        }
                        if show_filter {
                            self.header_filter(ui, id, filter_w.min(width.max(60.)));
                        }
                        return;
                    }

                    // «Скопировано» держится полторы секунды после нажатия.
                    let now = ui.input(|i| i.time);
                    let copied = self.path_copied_at.is_some_and(|t| now - t < COPIED_SECS);
                    let copied_font = FontId::proportional(theme::fs(12.0));
                    let copied_w = if copied {
                        ui.fonts_mut(|f| {
                            f.layout_no_wrap(COPIED_TEXT.into(), copied_font.clone(), Color32::WHITE)
                                .size()
                                .x
                        }) + 4.0
                    } else {
                        0.0
                    };
                    // Справа: фильтр, назад/вперёд, копировать путь, звезда, новая вкладка.
                    let filter_w = ((ui.available_width() - 200.0) * 0.35).clamp(theme::fs(104.), 200.0);
                    let right_w = 84.0 + 56.0 + filter_w + 8.0 + copied_w;

                    // Хлебные крошки.
                    let crumbs: Vec<PathBuf> = self.cur().ancestors().map(Path::to_path_buf).collect();
                    let server = self.remote.as_ref().map(|r| r.title.clone());
                    let avail = ui.available_width() - right_w - 2.0;
                    let mut shown: Vec<PathBuf> = Vec::new();
                    let mut width = 0.0;
                    let font = FontId::proportional(theme::fs(13.5));
                    for p in &crumbs {
                        let label = crumb_label(p, server.as_deref());
                        let w = ui.fonts_mut(|f| f.layout_no_wrap(label, font.clone(), Color32::WHITE).size().x) + 22.0;
                        if width + w > avail && !shown.is_empty() {
                            break;
                        }
                        width += w;
                        shown.push(p.clone());
                    }
                    let truncated = shown.len() < crumbs.len();
                    if truncated {
                        ui.label(RichText::new("…").color(theme::text_faint()));
                    }
                    let n = shown.len();
                    for (k, p) in shown.into_iter().rev().enumerate() {
                        let last = k + 1 == n;
                        let text = RichText::new(crumb_label(&p, server.as_deref())).color(if last {
                            theme::text()
                        } else {
                            theme::text_dim()
                        });
                        let text = if last { text.family(theme::semibold()) } else { text };
                        let r = ui.add(egui::Button::new(text).frame(false));
                        if r.clicked() {
                            if last {
                                self.open_path_edit();
                            } else {
                                self.navigate(ui.ctx(), p, None);
                            }
                        }
                        if !last {
                            ui.label(
                                theme::icon(ic::CARET_RIGHT)
                                    .size(theme::fs(11.0))
                                    .color(theme::text_faint()),
                            );
                        }
                    }
                    // Пустое место справа — клик открывает ввод пути.
                    let rest = ui.allocate_response(
                        egui::vec2((ui.available_width() - right_w).max(0.0), 26.0),
                        Sense::click(),
                    );
                    if rest.clicked() {
                        self.open_path_edit();
                    }
                    rest.on_hover_text("Ввести путь (Ctrl+L)");
                    self.header_filter(ui, id, filter_w);
                    ui.add_space(6.0);
                    let (can_back, can_fwd) = self.can_go();
                    let nav = |ui: &mut Ui, icon: &str, tip: &str, on: bool| {
                        let c = if on {
                            theme::text_dim()
                        } else {
                            theme::text_faint().gamma_multiply(0.5)
                        };
                        ui.add_enabled(
                            on,
                            egui::Button::new(theme::icon(icon).size(theme::fs(15.0)).color(c))
                                .frame(false)
                                .min_size(egui::vec2(26.0, 26.0)),
                        )
                        .on_hover_text(tip)
                    };
                    let rb = nav(
                        ui,
                        ic::CARET_LEFT,
                        "Назад (Alt+←, кнопка мыши X1)\nПравый клик — история",
                        can_back,
                    );
                    if rb.clicked() {
                        actions.push(PanelAction::Cmd(Cmd::Back));
                    }
                    self.history_menu(&rb, true, actions);
                    let rf = nav(
                        ui,
                        ic::CARET_RIGHT,
                        "Вперёд (Alt+→, кнопка мыши X2)\nПравый клик — история",
                        can_fwd,
                    );
                    if rf.clicked() {
                        actions.push(PanelAction::Cmd(Cmd::Forward));
                    }
                    self.history_menu(&rf, false, actions);
                    if copied {
                        ui.label(RichText::new(COPIED_TEXT).font(copied_font).color(theme::success()));
                        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(
                            COPIED_SECS - (now - self.path_copied_at.unwrap_or(now)),
                        ));
                    } else {
                        self.path_copied_at = None;
                    }
                    let (icon, color) = if copied {
                        (ic::CHECK, theme::success())
                    } else {
                        (ic::COPY, theme::text_dim())
                    };
                    let b = egui::Button::new(theme::icon(icon).size(theme::fs(15.0)).color(color))
                        .frame(false)
                        .min_size(egui::vec2(26.0, 26.0));
                    if ui.add(b).on_hover_text("Копировать путь папки").clicked() {
                        ui.ctx().copy_text(self.cur().display().to_string());
                        self.path_copied_at = Some(now);
                    }
                    let (star, color, tip) = if self.is_favorite {
                        (ic::STAR, theme::mark(), "Убрать из избранного (Ctrl+B)")
                    } else {
                        (ic::STAR, theme::text_faint(), "Добавить в избранное (Ctrl+B)")
                    };
                    let text = if self.is_favorite {
                        RichText::new(star)
                            .family(theme::fill_family())
                            .size(theme::fs(15.0))
                            .color(color)
                    } else {
                        theme::icon(star).size(theme::fs(15.0)).color(color)
                    };
                    let b = egui::Button::new(text).frame(false).min_size(egui::vec2(26.0, 26.0));
                    if ui.add(b).on_hover_text(tip).clicked() {
                        actions.push(PanelAction::Cmd(Cmd::Favorite));
                    }
                    if small(ui, ic::PLUS, "Новая вкладка (Ctrl+T)").clicked() {
                        actions.push(PanelAction::Cmd(Cmd::NewTab));
                    }
                });
            });
    }

    fn column_header(&mut self, ui: &mut Ui, settings: &crate::columns::Columns) {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 24.0), Sense::hover());
        let cols = ColumnRects::new(rect, settings);
        let painter = ui.painter();
        painter.line_segment(
            [rect.left_bottom(), rect.right_bottom()],
            Stroke::new(1.0, theme::border()),
        );
        let font = FontId::proportional(theme::fs(12.0));
        let mut header = |r: Rect, label: &str, key: SortKey, align: Align2| {
            if r.width() < 1.0 {
                return;
            }
            let resp = ui.interact(r, ui.scope_id().with(("hdr", label)), Sense::click());
            let active = self.sort == key;
            let color = if active || resp.hovered() {
                theme::text()
            } else {
                theme::text_dim()
            };
            let arrow = if active {
                if self.desc {
                    " ↓"
                } else {
                    " ↑"
                }
            } else {
                ""
            };
            let pos = match align {
                Align2::RIGHT_CENTER => r.right_center() - egui::vec2(10.0, 0.0),
                _ => r.left_center() + egui::vec2(10.0, 0.0),
            };
            ui.painter()
                .text(pos, align, format!("{label}{arrow}"), font.clone(), color);
            if resp.clicked() {
                self.resort(key);
            }
        };
        let _ = painter;
        header(cols.name, "Имя", SortKey::Name, Align2::LEFT_CENTER);
        if settings.show_type {
            header(cols.ext, "Тип", SortKey::Ext, Align2::LEFT_CENTER);
        }
        if settings.show_size {
            header(cols.size, "Размер", SortKey::Size, Align2::RIGHT_CENTER);
        }
        if settings.show_modified {
            header(cols.date, "Изменён", SortKey::Modified, Align2::LEFT_CENTER);
        }
    }

    fn rows(
        &mut self,
        ui: &mut Ui,
        active: bool,
        id: &str,
        columns: &crate::columns::Columns,
        actions: &mut Vec<PanelAction>,
    ) {
        let height = (ui.available_height() - self.footer_h).max(40.0);
        let total = self.view.len();
        let mut clicked: Option<(usize, Modifiers, bool, bool)> = None;
        let mut background_menu = false;
        let native_menu = cfg!(windows);

        if let Some(err) = &self.error {
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.label(theme::icon_job(
                    egui_phosphor::regular::WARNING,
                    err,
                    13.5,
                    theme::danger(),
                    theme::danger(),
                ));
            });
        }

        let scroll_to = std::mem::take(&mut self.scroll_to_cursor).then_some(self.cursor);
        let list_rect = Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), height));
        let pointer = self.drag_pos.filter(|p| list_rect.contains(*p));
        // Полоски размера показываем при сортировке по размеру: видно, кто занимает место.
        let max_size = if self.sort == SortKey::Size {
            *self
                .max_size_cache
                .get_or_insert_with(|| self.entries.iter().map(|e| e.size).max().unwrap_or(0))
        } else {
            0
        };
        let mut drop_hover = None;
        let mut drag_row = None;
        let mut open_in_tab = None;
        // Курсор показываем, выставляя смещение до кадра: `scroll_to_rect` срабатывает лишь
        // со следующего кадра и ещё и анимирует прокрутку — при выходе из папки список
        // сначала мелькал со старым смещением, а потом «доезжал» до нужной строки.
        let mut area = egui::ScrollArea::vertical();
        if let Some(c) = scroll_to {
            let row_h = theme::row_h();
            let (top, bottom) = (c as f32 * row_h, (c + 1) as f32 * row_h);
            let mut off = self.list_offset;
            if top < off {
                off = top;
            } else if bottom > off + height {
                off = bottom - height;
            }
            let max = (total as f32 * row_h - height).max(0.0);
            area = area.vertical_scroll_offset(off.clamp(0.0, max));
        }
        let mut view_top = self.list_offset;
        area.id_salt((id, "rows"))
            .max_height(height)
            .min_scrolled_height(height)
            .auto_shrink([false, false])
            .show_viewport(ui, |ui, viewport| {
                ui.set_height(theme::row_h() * total as f32);
                view_top = viewport.min.y;
                // Фон списка (под строками): правый щелчок — меню папки.
                // Только в пределах своей панели: clip_rect по горизонтали не обрезан, и фон
                // правой панели перехватывал бы щелчки по левой.
                let bg = ui.interact(list_rect, ui.scope_id().with("bg"), Sense::click());
                if bg.secondary_clicked() {
                    background_menu = true;
                }
                let top = ui.min_rect().top();
                let left = ui.min_rect().left();
                let width = ui.available_width().max(ui.min_rect().width());
                let first = (viewport.min.y / theme::row_h()).floor().max(0.0) as usize;
                let last = ((viewport.max.y / theme::row_h()).ceil() as usize + 1).min(total);
                for row in first..last {
                    let rect = Rect::from_min_size(
                        egui::pos2(left, top + row as f32 * theme::row_h()),
                        egui::vec2(width, theme::row_h()),
                    );
                    let resp = ui.interact(rect, ui.scope_id().with(row), Sense::click_and_drag());
                    let e = &self.entries[self.view[row]];
                    let is_parent = e.name == "..";
                    let drop_here = e.is_dir && pointer.is_some_and(|p| rect.contains(p));
                    if drop_here {
                        drop_hover = Some(e.path.clone());
                    }
                    let look = RowLook {
                        cursor: row == self.cursor,
                        active,
                        marked: self.marked.contains(&e.path),
                        hovered: resp.hovered() && self.drag_pos.is_none(),
                        drop_target: drop_here,
                        dir_size: if e.is_dir {
                            self.sizes.get(&e.path).copied()
                        } else {
                            None
                        },
                        max_size,
                    };
                    paint_row(ui, rect, e, &look, columns);
                    if resp.clicked() || resp.secondary_clicked() {
                        clicked = Some((row, ui.input(|i| i.modifiers), false, resp.secondary_clicked()));
                    }
                    if resp.double_clicked() {
                        clicked = Some((row, Modifiers::NONE, true, false));
                    }
                    if resp.drag_started_by(egui::PointerButton::Primary) && !is_parent {
                        drag_row = Some(row);
                    }
                    if resp.middle_clicked() && e.is_dir {
                        open_in_tab = Some(e.path.clone());
                    }
                    if native_menu {
                        continue;
                    }
                    resp.context_menu(|ui| {
                        if is_parent {
                            if ui.button("Папка выше").clicked() {
                                actions.push(PanelAction::Cmd(Cmd::Up));
                                ui.close();
                            }
                            return;
                        }
                        context_items(ui, actions);
                    });
                }
            });
        self.list_offset = view_top;
        self.drop_hover = drop_hover;
        if let Some(p) = open_in_tab {
            actions.push(PanelAction::OpenInTab(p));
        }
        if let Some(row) = drag_row {
            // Как в Проводнике: тянем всё отмеченное, а неотмеченную строку — только её.
            if !self.marked.contains(&self.entries[self.view[row]].path) {
                self.clear_marks();
            }
            self.cursor = row;
            actions.push(PanelAction::Activate);
            actions.push(PanelAction::DragStart);
        }

        if let Some((row, mods, double, secondary)) = clicked {
            actions.push(PanelAction::Activate);
            if double {
                self.cursor = row;
                actions.push(PanelAction::Cmd(Cmd::Open));
            } else if mods.command {
                self.cursor = row;
                self.toggle_mark_cursor();
            } else if mods.shift {
                let (a, b) = if row >= self.cursor {
                    (self.cursor, row)
                } else {
                    (row, self.cursor)
                };
                for idx in a..=b {
                    self.change_mark(self.view[idx], false);
                }
                self.cursor = row;
            } else {
                // Как в Проводнике: правый щелчок по отмеченному сохраняет выделение,
                // по неотмеченному — работает только с ним.
                let path = &self.entries[self.view[row]].path;
                if !secondary || !self.marked.contains(path) {
                    self.clear_marks();
                }
                self.cursor = row;
            }
            if secondary && native_menu {
                let parent = self.entries[self.view[row]].name == "..";
                actions.push(PanelAction::ShellMenu { background: parent });
            }
        } else if background_menu {
            actions.push(PanelAction::Activate);
            if native_menu {
                actions.push(PanelAction::ShellMenu { background: true });
            }
        }
    }

    fn footer(&mut self, ui: &mut Ui, _id: &str, actions: &mut Vec<PanelAction>) {
        let rect = ui.available_rect_before_wrap();
        ui.painter()
            .line_segment([rect.left_top(), rect.right_top()], Stroke::new(1.0, theme::border()));
        let frame = egui::Frame::new()
            .inner_margin(egui::Margin {
                left: 12,
                right: 12,
                top: 6,
                bottom: 6,
            })
            .show(ui, |ui| {
                let (dirs, files, marked, size) = self.stats();
                ui.horizontal(|ui| {
                    // «cmd» — PowerShell внизу этой панели, в её папке.
                    let color = if self.term_open {
                        theme::accent()
                    } else {
                        theme::text_dim()
                    };
                    let label = theme::icon_job(egui_phosphor::regular::TERMINAL_WINDOW, "cmd", 12.0, color, color);
                    let b = ui
                        .add_enabled(
                            !self.is_virtual(),
                            egui::Button::new(label).frame(self.term_open).small(),
                        )
                        .on_hover_text("Терминал PowerShell внизу панели, в этой папке (Ctrl+`)");
                    if b.clicked() {
                        actions.push(PanelAction::Cmd(Cmd::Terminal));
                    }
                    ui.add_space(4.0);
                    let t = if marked > 0 {
                        format!("Выделено {marked} · {}", format_size(size))
                    } else if !self.filter.trim().is_empty() {
                        {
                            let parent = usize::from(self.entries.first().is_some_and(|e| e.name == ".."));
                            format!(
                                "Показано {} из {}",
                                self.view.len().saturating_sub(parent),
                                dirs + files
                            )
                        }
                    } else {
                        format!("Папок: {dirs} · Файлов: {files}")
                    };
                    let color = if marked > 0 { theme::mark() } else { theme::text_dim() };
                    ui.label(RichText::new(t).size(theme::fs(12.0)).color(color));
                    if self.is_loading() {
                        ui.add(egui::Spinner::new().size(theme::fs(12.0)));
                    }
                    if self.load_is_slow() {
                        ui.label(
                            RichText::new("не отвечает… Esc — отмена")
                                .size(theme::fs(12.0))
                                .color(theme::mark()),
                        );
                    }
                    if self.sizes_pending() > 0 {
                        ui.add(egui::Spinner::new().size(theme::fs(12.0)));
                        ui.label(
                            RichText::new("считаю размер папок…")
                                .size(theme::fs(12.0))
                                .color(theme::accent()),
                        );
                    }
                    if !self.filter.is_empty() && !self.filter_open {
                        ui.label(
                            RichText::new(format!("· фильтр «{}»", self.filter))
                                .size(theme::fs(12.0))
                                .color(theme::accent()),
                        );
                    }
                    if let Some(count) = self.filtered_marks_notice {
                        ui.label(
                            RichText::new(format!("Снято отметок вне фильтра: {count}"))
                                .size(theme::fs(12.0))
                                .color(theme::mark()),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let (Some(free), Some(total)) = self.space {
                            // Полоска заполненности диска.
                            let (bar, _) = ui.allocate_exact_size(egui::vec2(56.0, 4.0), Sense::hover());
                            let used = 1.0 - free as f32 / total.max(1) as f32;
                            ui.painter().rect_filled(bar, 2.0, theme::surface_3());
                            let fill = if used > 0.9 { theme::danger() } else { theme::accent() };
                            let mut filled = bar;
                            filled.set_width(bar.width() * used.clamp(0.0, 1.0));
                            ui.painter().rect_filled(filled, 2.0, fill);
                            ui.label(
                                RichText::new(format!("Свободно {} из {}", format_size(free), format_size(total)))
                                    .size(theme::fs(12.0))
                                    .color(theme::text_dim()),
                            );
                        }
                    });
                });
            });
        self.footer_h = frame.response.rect.height();
    }
}

fn context_items(ui: &mut Ui, actions: &mut Vec<PanelAction>) {
    use crate::commands::info;
    for (cmd, sep) in [
        (Cmd::Open, false),
        (Cmd::Copy, true),
        (Cmd::Move, false),
        (Cmd::Rename, false),
        (Cmd::CopyPath, false),
        (Cmd::Trash, true),
        (Cmd::Delete, false),
    ] {
        if sep {
            ui.separator();
        }
        let i = info(cmd);
        let color = if cmd == Cmd::Delete {
            theme::danger()
        } else {
            theme::text()
        };
        let b =
            egui::Button::new(theme::icon_job(i.icon, i.title, 13.5, theme::text_dim(), color)).shortcut_text(i.keys);
        if ui.add(b).clicked() {
            actions.push(PanelAction::Cmd(cmd));
            ui.close();
        }
    }
}

/// Путь на сервере как строка с «/» (в `PathBuf` на Windows могут оказаться «\\»).
fn remote_str(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    if s.is_empty() {
        "/".into()
    } else {
        s
    }
}

const COPIED_TEXT: &str = "Скопировано";
const COPIED_SECS: f64 = 1.5;

fn crumb_label(p: &Path, server: Option<&str>) -> String {
    if let Some(title) = server {
        if p.file_name().is_none() {
            return format!("{} {title}", egui_phosphor::regular::CLOUD);
        }
    }
    match p.file_name() {
        Some(n) => n.to_string_lossy().into_owned(),
        None => {
            let s = p.display().to_string();
            let s = s.trim_end_matches(['\\', '/']).to_string();
            if s.is_empty() {
                "/".into()
            } else {
                s
            }
        }
    }
}

struct ColumnRects {
    name: Rect,
    ext: Rect,
    size: Rect,
    date: Rect,
}

impl ColumnRects {
    /// Узкая панель: сначала прячется «Тип», затем «Изменён», затем «Размер».
    fn new(r: Rect, settings: &crate::columns::Columns) -> Self {
        let name_min = 170.0;
        let avail = (r.width() - name_min).max(0.0);
        let mut date_w = if settings.show_modified {
            theme::fs(144.).max(132.)
        } else {
            0.0
        };
        let mut size_w = if settings.show_size {
            theme::fs(92.).max(92.)
        } else {
            0.0
        };
        let mut ext_w = if settings.show_type { 62.0 } else { 0.0 };
        if size_w + date_w + ext_w > avail {
            ext_w = 0.0;
        }
        if size_w + date_w + ext_w > avail {
            date_w = 0.0;
        }
        if size_w + date_w + ext_w > avail {
            size_w = 0.0;
        }
        let date = Rect::from_min_max(egui::pos2(r.right() - date_w, r.top()), r.max);
        let size = Rect::from_min_max(
            egui::pos2(date.left() - size_w, r.top()),
            egui::pos2(date.left(), r.bottom()),
        );
        let ext = Rect::from_min_max(
            egui::pos2(size.left() - ext_w, r.top()),
            egui::pos2(size.left(), r.bottom()),
        );
        let name = Rect::from_min_max(r.min, egui::pos2(ext.left(), r.bottom()));
        Self { name, ext, size, date }
    }
}

pub fn truncated(ui: &Ui, text: &str, font: FontId, color: Color32, width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = TextWrapping::truncate_at_width(width.max(10.0));
    ui.fonts_mut(|f| f.layout_job(job))
}

/// Как рисовать строку списка.
struct RowLook {
    cursor: bool,
    active: bool,
    marked: bool,
    hovered: bool,
    /// Папка под указателем при перетаскивании.
    drop_target: bool,
    dir_size: Option<(DirSize, bool)>,
    /// Наибольший размер в панели (0 — полоски размера не нужны).
    max_size: u64,
}

fn paint_row(ui: &Ui, rect: Rect, e: &Entry, look: &RowLook, settings: &crate::columns::Columns) {
    let &RowLook {
        cursor,
        active,
        marked,
        hovered,
        ..
    } = look;
    let painter = ui.painter_at(rect);
    let inner = rect.shrink2(egui::vec2(4.0, 1.0));
    if cursor && active {
        painter.rect_filled(inner, 6.0, theme::cursor_bg());
        painter.rect_filled(
            Rect::from_min_size(inner.min + egui::vec2(0.0, 5.0), egui::vec2(3.0, inner.height() - 10.0)),
            2.0,
            theme::accent(),
        );
    } else if cursor {
        painter.rect_stroke(
            inner,
            6.0,
            Stroke::new(1.0, theme::cursor_idle()),
            egui::StrokeKind::Inside,
        );
    } else if marked {
        painter.rect_filled(inner, 6.0, theme::mark_bg());
    } else if hovered {
        painter.rect_filled(inner, 6.0, theme::surface_2());
    }
    if look.drop_target {
        painter.rect_stroke(inner, 6.0, Stroke::new(1.5, theme::accent()), egui::StrokeKind::Inside);
    }

    let cols = ColumnRects::new(rect, settings);
    let ext_color = (!e.is_dir).then(|| settings.color_for_extension(&e.ext)).flatten();
    let text_color = if marked {
        theme::mark()
    } else if e.hidden {
        theme::text_dim()
    } else if let Some(color) = ext_color {
        color
    } else if cursor && active && !theme::is_dark() {
        theme::accent()
    } else {
        theme::text()
    };
    let font = FontId::new(
        theme::fs(14.),
        if cursor && active {
            theme::semibold()
        } else {
            egui::FontFamily::Proportional
        },
    );
    let y = rect.center().y;

    // Иконка.
    let icon_pos = egui::pos2(cols.name.left() + 22.0, y);
    if e.name == ".." {
        painter.text(
            icon_pos,
            Align2::CENTER_CENTER,
            egui_phosphor::regular::ARROW_BEND_LEFT_UP,
            FontId::new(theme::fs(16.0), theme::icons()),
            theme::text_dim(),
        );
    } else if e.is_dir {
        let c = if e.hidden {
            theme::folder().gamma_multiply(0.55)
        } else {
            theme::folder()
        };
        painter.text(
            icon_pos,
            Align2::CENTER_CENTER,
            egui_phosphor::fill::FOLDER,
            FontId::new(theme::fs(17.0), theme::fill_family()),
            c,
        );
    } else {
        let (icon, c) = theme::file_icon(&e.ext);
        let c = if e.hidden { c.gamma_multiply(0.55) } else { c };
        painter.text(
            icon_pos,
            Align2::CENTER_CENTER,
            icon,
            FontId::new(theme::fs(16.0), theme::icons()),
            c,
        );
    }

    // Имя: у файлов без расширения в колонке «Тип».
    let name_x = cols.name.left() + 38.0;
    let shown_name = if e.is_dir || e.ext.is_empty() || cols.ext.width() < 1.0 {
        e.name.as_str()
    } else {
        e.name.strip_suffix(&format!(".{}", e.ext)).unwrap_or(&e.name)
    };
    let shown_name = if shown_name.is_empty() {
        e.name.as_str()
    } else {
        shown_name
    };
    let g = truncated(
        ui,
        shown_name,
        font.clone(),
        text_color,
        cols.name.right() - name_x - 8.0,
    );
    painter.galley(egui::pos2(name_x, y - g.size().y / 2.0), g, text_color);

    let dim = if marked {
        theme::mark().gamma_multiply(0.8)
    } else if let Some(color) = ext_color {
        color.gamma_multiply(0.82)
    } else {
        theme::text_dim()
    };
    let small = FontId::proportional(theme::fs(12.5));
    if !e.is_dir && !e.ext.is_empty() && cols.ext.width() >= 1.0 {
        let g = truncated(ui, &e.ext, small.clone(), dim, cols.ext.width() - 14.0);
        painter.galley(egui::pos2(cols.ext.left() + 10.0, y - g.size().y / 2.0), g, dim);
    }
    let (size_text, size_color) = if e.name == ".." {
        (String::new(), dim)
    } else if !e.is_dir {
        (format_size(e.size), dim)
    } else {
        match look.dir_size {
            Some((s, true)) => (format_size(s.bytes), dim),
            // Ещё считается: показываем растущий промежуточный итог.
            Some((s, false)) => (format!("{}…", format_size(s.bytes)), theme::accent()),
            None => ("—".to_string(), theme::text_faint()),
        }
    };
    if look.max_size > 0 && e.size > 0 && cols.size.width() >= 1.0 {
        let full = cols.size.width() - 16.0;
        let w = (full * (e.size as f64 / look.max_size as f64) as f32).max(2.0);
        let bar = Rect::from_min_size(
            egui::pos2(cols.size.right() - 10.0 - w, rect.bottom() - 4.0),
            egui::vec2(w, 2.0),
        );
        painter.rect_filled(bar, 1.0, theme::accent().gamma_multiply(0.55));
    }
    if cols.size.width() >= 1.0 {
        painter.text(
            egui::pos2(cols.size.right() - 10.0, y),
            Align2::RIGHT_CENTER,
            size_text,
            small.clone(),
            size_color,
        );
    }
    if cols.date.width() >= 1.0 {
        painter.text(
            egui::pos2(cols.date.left() + 10.0, y),
            Align2::LEFT_CENTER,
            format_time(e.modified),
            small,
            dim,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, Pos2, RawInput};

    const W: f32 = 1000.0;
    const H: f32 = 600.0;

    #[test]
    fn column_visibility_keeps_name_and_hides_disabled_columns() {
        let config = crate::columns::Columns {
            show_type: false,
            show_size: false,
            show_modified: false,
            ..Default::default()
        };
        let rect = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 24.0));
        let cols = ColumnRects::new(rect, &config);
        assert!(cols.name.width() > 390.0);
        assert_eq!(cols.ext.width(), 0.0);
        assert_eq!(cols.size.width(), 0.0);
        assert_eq!(cols.date.width(), 0.0);
    }

    /// Две панели бок о бок, как в главном окне; возвращает действия панелей за кадр.
    fn frame(ctx: &egui::Context, panels: &mut [Panel; 2], events: Vec<Event>) -> Vec<Vec<PanelAction>> {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(W, H))),
            events,
            ..Default::default()
        };
        let mut out = Vec::new();
        let mut full = ctx.run_ui(input, |ui| {
            for (k, p) in panels.iter_mut().enumerate() {
                let r = Rect::from_min_size(egui::pos2(k as f32 * W / 2.0, 0.0), egui::vec2(W / 2.0 - 10.0, H));
                out.push(p.show_in_rect(ui, r, k == 0));
            }
        });
        full.textures_delta.clear();
        out
    }

    fn setup() -> (tempfile::TempDir, egui::Context, [Panel; 2]) {
        let t = tempfile::tempdir().unwrap();
        for d in ["l", "r"] {
            std::fs::create_dir_all(t.path().join(d).join("sub")).unwrap();
            std::fs::write(t.path().join(d).join("sub/data.bin"), vec![0u8; 1234]).unwrap();
            for i in 0..5 {
                std::fs::write(t.path().join(d).join(format!("f{i}.txt")), b"x").unwrap();
            }
        }
        let ctx = egui::Context::default();
        theme::setup_fonts(&ctx);
        theme::apply(&ctx);
        let mut panels = [
            Panel::new(&ctx, t.path().join("l"), false),
            Panel::new(&ctx, t.path().join("r"), false),
        ];
        for _ in 0..500 {
            panels.iter_mut().for_each(Panel::poll);
            if panels.iter().all(|p| !p.is_loading()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        for _ in 0..3 {
            frame(&ctx, &mut panels, vec![]);
        }
        (t, ctx, panels)
    }

    /// Щелчок левой кнопкой в точке `pos`.
    fn click(ctx: &egui::Context, panels: &mut [Panel; 2], pos: Pos2) {
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(ctx, panels, vec![Event::PointerMoved(pos)]);
        frame(ctx, panels, vec![button(true)]);
        frame(ctx, panels, vec![button(false)]);
        frame(ctx, panels, vec![]);
    }

    /// Середина строки `row` списка в панели `k` (шапка пути 40 + заголовок 24).
    fn row_pos(k: usize, row: usize) -> Pos2 {
        egui::pos2(k as f32 * W / 2.0 + 150.0, 64.0 + theme::row_h() * (row as f32 + 0.5))
    }

    fn settle(panels: &mut [Panel; 2]) {
        for _ in 0..1000 {
            panels.iter_mut().for_each(Panel::poll);
            if panels.iter().all(|p| !p.is_loading()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("панель не загрузилась");
    }

    fn names(p: &Panel) -> Vec<String> {
        p.view.iter().map(|&i| p.entries[i].name.clone()).collect()
    }

    /// Кнопка в строке пути копирует путь папки и показывает «Скопировано», не открывая ввод пути.
    #[test]
    fn copy_path_button() {
        let (_t, ctx, mut panels) = setup();
        // Справа налево: «+» (456..482), звезда (428..454), копирование (400..426).
        click(&ctx, &mut panels, egui::pos2(413.0, 21.0));
        assert!(panels[0].path_copied_at.is_some());
        assert!(panels[0].path_edit.is_none());
        assert!(panels[1].path_copied_at.is_none());
    }

    /// Архив открывается по Enter как папка: вход, подпапки, «..», выход на диск на сам архив.
    #[test]
    fn archive_behaves_like_a_folder() {
        use strela_core::archive::{pack_blocking, Level};
        let (_t, ctx, mut panels) = setup();
        let local = panels[0].path.clone();
        let src = local.join("sub");
        std::fs::create_dir_all(src.join("deep")).unwrap();
        std::fs::write(src.join("deep/a.txt"), b"hello").unwrap();
        std::fs::write(src.join("b.txt"), b"bb").unwrap();
        let file = local.join("пакет.7z");
        pack_blocking(std::slice::from_ref(&src), &file, Level::Fast).unwrap();
        panels[0].reload(&ctx);
        settle(&mut panels);
        panels[0].select_name("пакет.7z");
        panels[0].open_cursor(&ctx).unwrap();
        settle(&mut panels);
        assert!(panels[0].is_archive() && panels[0].is_virtual());
        assert_eq!(panels[0].error, None);
        assert_eq!(names(&panels[0]), vec!["..", "sub"]);
        assert_eq!(panels[0].cur(), file);

        panels[0].select_name("sub");
        panels[0].open_cursor(&ctx).unwrap();
        settle(&mut panels);
        assert_eq!(names(&panels[0]), vec!["..", "deep", "b.txt", "data.bin"]);
        assert_eq!(panels[0].cur(), file.join("sub"));
        frame(&ctx, &mut panels, vec![]);

        // Выделение — пути внутри архива.
        panels[0].select_name("b.txt");
        let (arc, base, items) = panels[0].archive_selection().unwrap();
        assert_eq!(base, "sub");
        assert_eq!(items, vec!["sub/b.txt".to_string()]);
        assert_eq!(arc.path, file);

        // Переход по пути (как из хлебных крошек) внутрь и наружу архива.
        panels[0].navigate(&ctx, file.join("sub").join("deep"), None);
        settle(&mut panels);
        assert_eq!(names(&panels[0]), vec!["..", "a.txt"]);
        panels[0].up(&ctx);
        settle(&mut panels);
        assert_eq!(panels[0].cursor_entry().unwrap().name, "deep");
        panels[0].up(&ctx);
        settle(&mut panels);
        assert_eq!(panels[0].cursor_entry().unwrap().name, "sub");

        // «..» в корне архива — на диск, курсор на архиве.
        panels[0].cursor = 0;
        panels[0].open_cursor(&ctx).unwrap();
        settle(&mut panels);
        assert!(!panels[0].is_archive());
        assert_eq!(panels[0].path, local);
        assert_eq!(panels[0].cursor_entry().unwrap().name, "пакет.7z");

        // Битый архив: ошибка в панели, выйти можно.
        std::fs::write(local.join("битый.zip"), b"not a zip").unwrap();
        panels[0].enter_archive(&ctx, local.join("битый.zip"));
        settle(&mut panels);
        assert!(panels[0].error.is_some());
        assert_eq!(names(&panels[0]), vec![".."]);
        panels[0].up(&ctx);
        settle(&mut panels);
        assert!(!panels[0].is_archive());
        frame(&ctx, &mut panels, vec![]);
    }

    #[test]
    fn nested_archive_uses_virtual_path_and_releases_scratch() {
        use strela_core::archive::{pack_blocking, Level};

        let (_t, ctx, mut panels) = setup();
        let local = panels[0].path.clone();
        let src = local.join("container");
        std::fs::create_dir(&src).unwrap();
        let item = local.join("payload.txt");
        std::fs::write(&item, b"hello").unwrap();
        let inner = src.join("inside.zip");
        pack_blocking(&[item], &inner, Level::Fast).unwrap();
        std::fs::rename(&inner, src.join("inside.data")).unwrap();

        let outer = local.join("outside.zip");
        pack_blocking(&[src], &outer, Level::Fast).unwrap();
        let renamed = local.join("outside.data");
        std::fs::rename(outer, &renamed).unwrap();
        panels[0].reload(&ctx);
        settle(&mut panels);
        panels[0].select_name("outside.data");
        panels[0].open_cursor(&ctx).unwrap();
        settle(&mut panels);
        assert!(panels[0].is_archive());
        panels[0].select_name("container");
        panels[0].open_cursor(&ctx).unwrap();
        settle(&mut panels);
        panels[0].select_name("inside.data");
        panels[0].open_cursor(&ctx).unwrap();
        settle(&mut panels);

        assert_eq!(panels[0].cur(), renamed.join("container/inside.data"));
        assert_eq!(names(&panels[0]), vec!["..", "payload.txt"]);
        let arc = panels[0].archive.as_ref().unwrap().archive().unwrap();
        let scratch_file = arc.path.clone();
        assert!(scratch_file.is_file());

        panels[0].up(&ctx);
        settle(&mut panels);
        assert_eq!(panels[0].cur(), renamed.join("container"));
        assert_eq!(panels[0].cursor_entry().unwrap().name, "inside.data");
        assert!(scratch_file.is_file());
        drop(arc);
        assert!(!scratch_file.exists());
    }

    /// Сервер открывается в панели как обычная папка: вход, выход, «..», выход на диск.
    #[test]
    fn remote_folder_behaves_like_a_folder() {
        use strela_core::remote::testserver::{sftp_server, PASS};
        let srv = sftp_server();
        std::fs::create_dir_all(srv.root.path().join("docs/deep")).unwrap();
        std::fs::write(srv.root.path().join("docs/a.txt"), b"hello").unwrap();
        std::fs::write(srv.root.path().join("top.txt"), b"x").unwrap();
        let (_t, ctx, mut panels) = setup();
        let local = panels[0].path.clone();
        let pool = Pool::new(srv.profile(), PASS.into());
        panels[0].connect_remote(&ctx, pool, "/".into(), "Тест".into());
        settle(&mut panels);
        assert!(panels[0].is_remote());
        assert_eq!(panels[0].error, None);
        let n = names(&panels[0]);
        assert_eq!(n, vec!["..", "docs", "top.txt"], "{n:?}");
        frame(&ctx, &mut panels, vec![]);

        // Войти в «docs».
        panels[0].cursor = 1;
        panels[0].open_cursor(&ctx).unwrap();
        settle(&mut panels);
        assert_eq!(panels[0].remote.as_ref().unwrap().rpath, "/docs");
        assert_eq!(names(&panels[0]), vec!["..", "deep", "a.txt"]);
        let items = panels[0].remote_items();
        assert!(items.is_empty() || items[0].path.starts_with("/docs"), "{items:?}");

        // Выбранный файл — это путь на сервере со слэшами.
        panels[0].cursor = 2;
        let items = panels[0].remote_items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, "/docs/a.txt");
        assert_eq!(items[0].size, 5);
        // Файл «открывается» подсказкой, а не системной программой.
        assert!(panels[0].open_cursor(&ctx).is_err());

        // Вверх — курсор встаёт на папку, из которой вышли.
        panels[0].up(&ctx);
        settle(&mut panels);
        assert_eq!(panels[0].remote.as_ref().unwrap().rpath, "/");
        assert_eq!(panels[0].cursor_entry().unwrap().name, "docs");

        // «..» в корне сервера возвращает на диск, в ту же папку.
        panels[0].cursor = 0;
        panels[0].open_cursor(&ctx).unwrap();
        settle(&mut panels);
        assert!(!panels[0].is_remote());
        assert_eq!(panels[0].path, local);
        assert!(names(&panels[0]).contains(&"sub".to_string()));
        frame(&ctx, &mut panels, vec![]);
    }

    /// Диск, избранное и «Домой» из панели с сервером отключают её от сервера сразу, даже во время загрузки.
    #[test]
    fn local_jump_leaves_server_even_while_loading() {
        use strela_core::remote::testserver::{sftp_server, PASS};
        let srv = sftp_server();
        let (_t, ctx, mut panels) = setup();
        let local = panels[0].path.clone();
        panels[0].connect_remote(&ctx, Pool::new(srv.profile(), PASS.into()), "/".into(), "Т".into());
        // Не ждём окончания загрузки списка.
        assert!(panels[0].is_remote());
        panels[0].go_local(&ctx, local.clone(), None);
        assert!(!panels[0].is_remote());
        settle(&mut panels);
        assert_eq!(panels[0].path, local);
        assert!(panels[0].error.is_none());
        assert!(names(&panels[0]).contains(&"sub".to_string()));
    }

    /// Сервер не отвечает: панель показывает ошибку, не виснет и умеет вернуться на диск.
    #[test]
    fn dead_remote_shows_error_and_can_leave() {
        let (_t, ctx, mut panels) = setup();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let profile = strela_core::remote::Profile {
            protocol: strela_core::remote::Protocol::Ftp,
            host: "127.0.0.1".into(),
            port,
            user: "u".into(),
            timeout_secs: 3,
            ..Default::default()
        };
        panels[0].connect_remote(&ctx, Pool::new(profile, "x".into()), "/".into(), "Мёртвый".into());
        for _ in 0..4000 {
            panels[0].poll();
            if !panels[0].is_loading() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(panels[0].error.is_some(), "должна быть ошибка");
        assert_eq!(names(&panels[0]), vec![".."]);
        frame(&ctx, &mut panels, vec![]);
        panels[0].up(&ctx);
        settle(&mut panels);
        assert!(!panels[0].is_remote());
    }

    #[test]
    fn click_selects_row_in_left_panel() {
        let (_t, ctx, mut panels) = setup();
        click(&ctx, &mut panels, row_pos(0, 3));
        assert_eq!(panels[0].cursor, 3);
    }

    #[test]
    fn click_selects_row_in_right_panel() {
        let (_t, ctx, mut panels) = setup();
        click(&ctx, &mut panels, row_pos(1, 2));
        assert_eq!(panels[1].cursor, 2);
        assert_eq!(panels[0].cursor, 0, "щелчок справа не должен двигать курсор слева");
    }

    #[test]
    fn deferred_reload_keeps_existing_marks_without_exposing_stale_targets() {
        let (_t, ctx, mut panels) = setup();
        let p = &mut panels[0];
        p.select_name("f0.txt");
        p.toggle_mark_cursor();
        p.select_name("f1.txt");
        p.toggle_mark_cursor();
        let remaining = p.path.join("f0.txt");
        std::fs::remove_file(p.path.join("f1.txt")).unwrap();
        p.reload_deferred(&ctx);
        assert!(p.targets().is_empty());
        settle(&mut panels);
        assert_eq!(panels[0].targets(), vec![remaining]);
        assert_eq!(panels[0].stats().2, 1);
    }

    #[test]
    fn large_sort_keeps_latest_direction_filter_cursor_and_marks() {
        let (_t, _ctx, mut panels) = setup();
        let p = &mut panels[0];
        let sample = p.entries.iter().find(|e| e.name == "f0.txt").unwrap().clone();
        let mut list = vec![p.entries[0].clone()];
        for i in 0..10_000 {
            let mut e = sample.clone();
            e.size = i;
            e.name = format!("row{i}");
            e.path = PathBuf::from(&e.name);
            list.push(e);
        }
        p.replace_entries(list);
        p.rebuild_view();
        p.resort(SortKey::Size);
        assert!(p.sorting.is_some());
        let snapshot = p.entries.clone();
        p.forget_sizes();
        assert!(Arc::ptr_eq(&snapshot, &p.entries));
        p.resort(SortKey::Size);
        p.set_filter("row12".into());
        p.select_name("row123");
        p.toggle_mark_cursor();
        settle(&mut panels);
        let p = &mut panels[0];
        assert_eq!(names(p)[..2], ["..", "row1299"]);
        assert_eq!(p.cursor_entry().unwrap().name, "row123");
        assert_eq!(p.targets(), vec![PathBuf::from("row123")]);
        p.set_filter(String::new());
        assert_eq!(names(p)[1], "row9999");
    }

    #[test]
    fn filtering_clears_hidden_marks_before_targets_are_built() {
        let (_t, _ctx, mut panels) = setup();
        let p = &mut panels[0];
        let visible = p.entries.iter().find(|e| e.name == "f0.txt").unwrap().path.clone();
        let hidden = p.entries.iter().find(|e| e.name == "f1.txt").unwrap().path.clone();
        p.marked.insert(visible.clone());
        p.marked.insert(hidden.clone());
        p.invalidate_stats();

        p.set_filter("f0".into());

        assert_eq!(p.marked, HashSet::from([visible.clone()]));
        assert_eq!(p.targets(), vec![visible]);
        assert_eq!(p.filtered_marks_notice, Some(1));
        assert_eq!(p.stats().2, 1);
    }

    #[test]
    fn stats_stay_correct_when_selection_changes_without_count_change() {
        let (_t, _ctx, mut panels) = setup();
        let p = &mut panels[0];
        let paths: Vec<_> = p
            .entries
            .iter()
            .filter(|e| !e.is_dir)
            .take(2)
            .map(|e| e.path.clone())
            .collect();
        Arc::make_mut(&mut p.entries)
            .iter_mut()
            .find(|e| e.path == paths[0])
            .unwrap()
            .size = 1;
        Arc::make_mut(&mut p.entries)
            .iter_mut()
            .find(|e| e.path == paths[1])
            .unwrap()
            .size = 2;
        p.set_filter("f0.txt; f1.txt*".into());
        p.select_name("f0.txt");
        p.toggle_mark_cursor();
        let first = p.stats();
        p.invert_selection();
        let second = p.stats();
        assert_eq!(first.2, second.2);
        assert_ne!(first.3, second.3);
        p.select_all();
        assert_eq!(p.stats().3, 3);
        p.clear_marks();
        assert_eq!(p.stats().3, 0);
    }
    #[test]
    fn space_marks_folder_and_measures_it() {
        let (_t, ctx, mut panels) = setup();
        let p = &mut panels[0];
        p.cursor = 1;
        let sub = p.cursor_entry().unwrap().path.clone();
        assert!(sub.ends_with("sub"));
        p.mark_and_measure(&ctx);
        for _ in 0..500 {
            p.poll();
            if p.dir_size(&sub).is_some_and(|(_, done)| done) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(p.dir_size(&sub).map(|(s, done)| (s.bytes, done)), Some((1234, true)));
        assert!(p.marked.contains(&sub));
        assert_eq!(p.stats().3, 1234, "размер отмеченного учитывает посчитанную папку");
    }

    #[test]
    fn external_drop_highlight_uses_drag_position_not_stale_mouse_events() {
        let (tmp, ctx, mut panels) = setup();
        panels[1].drag_pos = Some(row_pos(1, 1));
        frame(&ctx, &mut panels, vec![Event::PointerMoved(row_pos(0, 1))]);
        assert_eq!(panels[1].drop_hover, Some(tmp.path().join("r/sub")));
        assert!(panels[0].drop_hover.is_none());
        panels[1].drag_pos = Some(row_pos(1, 2));
        frame(&ctx, &mut panels, vec![]);
        assert!(panels[1].drop_hover.is_none());
        panels[1].drag_pos = None;
        frame(&ctx, &mut panels, vec![Event::PointerMoved(row_pos(1, 1))]);
        assert!(panels[1].drop_hover.is_none());
    }

    #[test]
    fn dragging_a_row_starts_a_drag_of_that_row() {
        let (_t, ctx, mut panels) = setup();
        let from = row_pos(0, 3);
        let press = Event::PointerButton {
            pos: from,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        };
        frame(&ctx, &mut panels, vec![Event::PointerMoved(from)]);
        frame(&ctx, &mut panels, vec![press]);
        let mut started = false;
        for step in 1..=4 {
            let acts = frame(
                &ctx,
                &mut panels,
                vec![Event::PointerMoved(from + egui::vec2(15.0 * step as f32, 4.0))],
            );
            started |= acts[0].iter().any(|a| matches!(a, PanelAction::DragStart));
        }
        assert!(started);
        assert_eq!(panels[0].cursor, 3);
    }

    #[test]
    fn mouse_back_button_goes_back_in_hovered_panel() {
        let (_t, ctx, mut panels) = setup();
        let pos = row_pos(1, 2);
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Extra1,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(&ctx, &mut panels, vec![Event::PointerMoved(pos)]);
        let mut acts = frame(&ctx, &mut panels, vec![button(true)]);
        acts.extend(frame(&ctx, &mut panels, vec![button(false)]));
        let back = |a: &Vec<PanelAction>| a.iter().any(|a| matches!(a, PanelAction::Cmd(Cmd::Back)));
        assert!(back(&acts[1]) || back(&acts[3]), "правая панель получает «Назад»");
        assert!(!back(&acts[0]) && !back(&acts[2]), "левая панель не затронута");
    }

    /// Сто тысяч файлов: кадр не должен зависеть от размера папки (рисуются только видимые строки).
    /// Для замера: `cargo test --release -p strela -- --ignored --nocapture huge_folder`.
    #[test]
    #[ignore]
    fn huge_folder_frame_time_stays_small() {
        use std::time::Instant;
        let t = tempfile::tempdir().unwrap();
        let big = t.path().join("big");
        std::fs::create_dir_all(&big).unwrap();
        for i in 0..100_000 {
            std::fs::write(big.join(format!("файл {i:06}.txt")), b"").unwrap();
        }
        let ctx = egui::Context::default();
        theme::setup_fonts(&ctx);
        theme::apply(&ctx);
        let load = Instant::now();
        let mut panels = [Panel::new(&ctx, big.clone(), false), Panel::new(&ctx, big, false)];
        while panels.iter().any(|p| p.is_loading()) {
            panels.iter_mut().for_each(Panel::poll);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        eprintln!("загрузка двух панелей по 100k: {:?}", load.elapsed());
        for _ in 0..3 {
            frame(&ctx, &mut panels, vec![]);
        }
        let s = Instant::now();
        for _ in 0..20 {
            frame(
                &ctx,
                &mut panels,
                vec![Event::Key {
                    key: Key::ArrowDown,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                }],
            );
        }
        let per = s.elapsed() / 20;
        eprintln!("кадр с 100k файлов: {per:?}");
        assert!(per < std::time::Duration::from_millis(40), "кадр {per:?}");

        let selection = Instant::now();
        panels[0].select_all();
        eprintln!("выделение 100k: {:?}", selection.elapsed());
        let first = Instant::now();
        assert_eq!(panels[0].stats().2, 100_000);
        eprintln!("статистика отмеченных 100k: {:?}", first.elapsed());
        let cached = Instant::now();
        for _ in 0..1000 {
            std::hint::black_box(panels[0].stats());
        }
        let per_cached = cached.elapsed() / 1000;
        eprintln!("кэшированная статистика 100k: {per_cached:?}");
        assert!(per_cached < std::time::Duration::from_micros(100));
        let selected = Instant::now();
        for _ in 0..20 {
            frame(&ctx, &mut panels, vec![]);
        }
        let per_selected = selected.elapsed() / 20;
        eprintln!("кадр с выделением 100k: {per_selected:?}");
        assert!(per_selected < std::time::Duration::from_millis(40));

        let sort = Instant::now();
        panels[0].resort(SortKey::Name);
        eprintln!("запуск сортировки 100k: {:?}", sort.elapsed());
        assert!(panels[0].sorting.is_some());
        settle(&mut panels);
        eprintln!("смена порядка 100k с ожиданием: {:?}", sort.elapsed());
        assert_eq!(panels[0].stats().2, 100_000);
        assert_eq!(panels[0].entries[panels[0].view[1]].name, "файл 099999.txt");
    }
}
