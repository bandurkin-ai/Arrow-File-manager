#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! «Стрела» с интерфейсом на Slint. Логика панелей и файловые операции —
//! из общего ядра `strela-core`, здесь только связка с UI.

mod cmds;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::Key;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use strela_core::{
    format_size, format_time, list_drives, Conflict, Drive, Entry, JobKind, JobManager, JobState, LoadRequest,
    LoadResult, PanelModel, SortKey,
};

use cmds::{fuzzy_score, latin, COMMANDS};

slint::include_modules!();

enum Dialog {
    Transfer { kind: JobKind, sources: Vec<PathBuf> },
    Remove { sources: Vec<PathBuf>, permanent: bool },
    Rename { path: PathBuf },
    MkDir { dir: PathBuf },
    Shortcuts,
}

#[derive(Clone)]
enum PItem {
    Cmd(&'static str),
    Go(PathBuf),
}

struct App {
    ui: MainWindow,
    panels: [PanelModel; 2],
    rows: [Rc<VecModel<Row>>; 2],
    scroll: [i32; 2],
    filter_open: [bool; 2],
    path_edit: [bool; 2],
    active: usize,
    jobs: JobManager,
    jobs_model: Rc<VecModel<JobItem>>,
    last_gen: u64,
    show_hidden: bool,
    dialog: Option<Dialog>,
    palette: Option<(String, usize, Vec<PItem>)>,
    palette_model: Rc<VecModel<PaletteItem>>,
    toasts: Vec<(String, bool, Instant)>,
    toasts_model: Rc<VecModel<ToastItem>>,
    drives: Vec<Drive>,
    drives_at: Instant,
    started: Instant,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

fn key_is(text: &str, k: Key) -> bool {
    text == SharedString::from(k).as_str()
}

fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" }))
}

fn config_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    base.join("Strela").join("strela-slint.txt")
}

fn crumb_label(p: &Path) -> String {
    match p.file_name() {
        Some(n) => n.to_string_lossy().into_owned(),
        None => {
            let s = p.display().to_string();
            let s = s.trim_end_matches(['\\', '/']).to_string();
            if s.is_empty() { "/".into() } else { s }
        }
    }
}

fn describe_sources(sources: &[PathBuf]) -> String {
    if sources.len() == 1 {
        let name = sources[0]
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| sources[0].display().to_string());
        format!("«{name}»")
    } else {
        let n = sources.len();
        let word = match (n % 10, n % 100) {
            (1, x) if x != 11 => "объект",
            (2..=4, x) if !(12..=14).contains(&x) => "объекта",
            _ => "объектов",
        };
        format!("{n} {word}")
    }
}

fn make_row(e: &Entry, marked: bool) -> Row {
    let parent = e.name == "..";
    let (icon, color) = if parent {
        ("\u{E01E}", slint::Color::from_rgb_u8(0x8E, 0x92, 0x9C))
    } else if e.is_dir {
        ("\u{E24A}", slint::Color::from_rgb_u8(0xF2, 0xC1, 0x4E))
    } else {
        cmds::file_icon(&e.ext)
    };
    let name = if e.is_dir || e.ext.is_empty() {
        e.name.clone()
    } else {
        let stem = e.name.strip_suffix(&format!(".{}", e.ext)).unwrap_or(&e.name);
        if stem.is_empty() { e.name.clone() } else { stem.to_string() }
    };
    Row {
        name: name.into(),
        ext: if e.is_dir { SharedString::new() } else { e.ext.clone().into() },
        size: if parent {
            SharedString::new()
        } else if e.is_dir {
            "Папка".into()
        } else {
            format_size(e.size).into()
        },
        date: format_time(e.modified).into(),
        icon: icon.into(),
        icon_color: color,
        folder: e.is_dir && !parent,
        parent,
        marked,
        hidden: e.hidden,
    }
}

impl App {
    fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    fn other(&self) -> usize {
        1 - self.active
    }

    fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toasts.push((text.into(), error, Instant::now()));
        self.sync_toasts();
    }

    fn sync_toasts(&mut self) {
        let items: Vec<ToastItem> = self
            .toasts
            .iter()
            .map(|(t, e, _)| ToastItem { text: t.into(), error: *e })
            .collect();
        self.toasts_model.set_vec(items);
    }

    // ---------- загрузка ----------

    fn load(&mut self, side: usize, req: LoadRequest) {
        self.sync_info(side);
        std::thread::spawn(move || {
            let r: LoadResult = req.run();
            let _ = slint::invoke_from_event_loop(move || {
                with_app(|a| a.loaded(side, r));
            });
        });
    }

    fn loaded(&mut self, side: usize, r: LoadResult) {
        if self.panels[side].finish_load(r) {
            self.sync_rows(side);
        }
    }

    fn reload(&mut self, side: usize) {
        let req = self.panels[side].begin_load();
        self.load(side, req);
    }

    fn navigate(&mut self, side: usize, path: PathBuf, select: Option<String>) {
        self.filter_open[side] = false;
        self.path_edit[side] = false;
        let req = self.panels[side].navigate(path, select);
        self.load(side, req);
    }

    // ---------- синхронизация с UI ----------

    fn sync_rows(&mut self, side: usize) {
        let p = &self.panels[side];
        let rows: Vec<Row> = p.rows().map(|e| make_row(e, p.marked.contains(&e.path))).collect();
        self.rows[side].set_vec(rows);
        self.sync_cursor(side);
    }

    /// Обновить отметки (только изменившиеся строки), курсор и статус.
    fn sync_cursor(&mut self, side: usize) {
        let p = &self.panels[side];
        let model = &self.rows[side];
        for i in 0..model.row_count().min(p.len()) {
            let m = p.is_marked(i);
            if let Some(mut r) = model.row_data(i) {
                if r.marked != m {
                    r.marked = m;
                    model.set_row_data(i, r);
                }
            }
        }
        let c = p.cursor as i32;
        self.scroll[side] += 1;
        if side == 0 {
            self.ui.set_left_cursor(c);
            self.ui.set_left_scroll(self.scroll[0]);
        } else {
            self.ui.set_right_cursor(c);
            self.ui.set_right_scroll(self.scroll[1]);
        }
        self.sync_info(side);
    }

    fn sync_info(&mut self, side: usize) {
        let p = &self.panels[side];
        let width = self.ui.window().size().width as f32 / self.ui.window().scale_factor().max(0.5);
        let avail = (width / 2.0 - 140.0).max(120.0);
        let ancestors: Vec<PathBuf> = p.path.ancestors().map(Path::to_path_buf).collect();
        let mut used = 0.0;
        let mut shown = Vec::new();
        for (i, a) in ancestors.iter().enumerate() {
            let label = crumb_label(a);
            let w = label.chars().count() as f32 * 7.6 + 24.0;
            if used + w > avail && !shown.is_empty() {
                break;
            }
            used += w;
            shown.push(Crumb { label: label.into(), index: i as i32 });
        }
        let truncated = shown.len() < ancestors.len();
        shown.reverse();

        let (dirs, files, marked, size) = p.stats();
        let status = if marked > 0 {
            format!("Выделено {marked} · {}", format_size(size))
        } else {
            format!("Папок: {dirs} · Файлов: {files}")
        };
        let space = match p.space {
            (Some(f), Some(t)) => format!("Свободно {} из {}", format_size(f), format_size(t)),
            _ => String::new(),
        };
        let info = PanelInfo {
            crumbs: ModelRc::new(VecModel::from(shown)),
            truncated,
            status: status.into(),
            status_marked: marked > 0,
            space: space.into(),
            error: p.error.clone().unwrap_or_default().into(),
            loading: p.loading,
            sort: match p.sort {
                SortKey::Name => 0,
                SortKey::Ext => 1,
                SortKey::Size => 2,
                SortKey::Modified => 3,
            },
            desc: p.desc,
            filter: p.filter.clone().into(),
            filter_open: self.filter_open[side],
            path_edit: self.path_edit[side],
            path_text: p.path.display().to_string().into(),
        };
        if side == 0 {
            self.ui.set_left_info(info);
        } else {
            self.ui.set_right_info(info);
        }
        self.ui.set_active(self.active as i32);
        self.sync_drives(false);
    }

    fn sync_drives(&mut self, refresh: bool) {
        if refresh || self.drives.is_empty() || self.drives_at.elapsed() > Duration::from_secs(3) {
            self.drives = list_drives();
            self.drives_at = Instant::now();
        }
        let cur = &self.panels[self.active].path;
        let items: Vec<DriveItem> = self
            .drives
            .iter()
            .map(|d| DriveItem {
                label: d.label.clone().into(),
                current: cur.starts_with(&d.root),
                tip: match (d.free, d.total) {
                    (Some(f), Some(t)) => format!("Свободно {} из {}", format_size(f), format_size(t)).into(),
                    _ => SharedString::new(),
                },
            })
            .collect();
        self.ui.set_drives(ModelRc::new(VecModel::from(items)));
        self.ui.set_show_hidden(self.show_hidden);
    }

    fn focus_main(&self) {
        self.ui.invoke_focus_main();
    }

    // ---------- команды ----------

    fn run(&mut self, cmd: &str) {
        let a = self.active;
        match cmd {
            "open" => self.open_cursor(a),
            "up" => {
                if let Some(r) = self.panels[a].up() {
                    self.load(a, r);
                }
            }
            "back" => {
                if let Some(r) = self.panels[a].back() {
                    self.load(a, r);
                }
            }
            "forward" => {
                if let Some(r) = self.panels[a].forward() {
                    self.load(a, r);
                }
            }
            "home" => self.navigate(a, home_dir(), None),
            "copy" | "move" => {
                let sources = self.panels[a].targets();
                if sources.is_empty() {
                    return;
                }
                let kind = if cmd == "copy" { JobKind::Copy } else { JobKind::Move };
                let dest = self.panels[self.other()].path.display().to_string();
                self.ui.set_dialog_title(if kind == JobKind::Copy { "Копирование" } else { "Перемещение" }.into());
                self.ui.set_dialog_text(describe_sources(&sources).into());
                self.ui.set_dialog_input(dest.clone().into());
                self.ui.set_dialog_conflict(0);
                self.dialog = Some(Dialog::Transfer { kind, sources });
                self.check_conflicts(&dest);
                self.ui.set_dialog_kind(1);
            }
            "trash" | "delete" => {
                let sources = self.panels[a].targets();
                if sources.is_empty() {
                    return;
                }
                let permanent = cmd == "delete";
                self.ui.set_dialog_title(if permanent { "Удалить навсегда?" } else { "Удалить в корзину?" }.into());
                self.ui.set_dialog_text(describe_sources(&sources).into());
                self.dialog = Some(Dialog::Remove { sources, permanent });
                self.ui.set_dialog_kind(if permanent { 3 } else { 2 });
            }
            "rename" => {
                let Some(e) = self.panels[a].cursor_entry().filter(|e| e.name != "..") else {
                    return;
                };
                let name = e.name.clone();
                // Выделяем имя без расширения (смещение в байтах UTF-8).
                let end = if e.is_dir {
                    name.len()
                } else {
                    match name.rfind('.') {
                        Some(pos) if pos > 0 => pos,
                        _ => name.len(),
                    }
                };
                self.dialog = Some(Dialog::Rename { path: e.path.clone() });
                self.ui.set_dialog_title("Переименовать".into());
                self.ui.set_dialog_text(SharedString::new());
                self.ui.set_dialog_input(name.into());
                self.ui.set_dialog_sel_end(end as i32);
                self.ui.set_dialog_kind(4);
            }
            "mkdir" => {
                self.dialog = Some(Dialog::MkDir { dir: self.panels[a].path.clone() });
                self.ui.set_dialog_title("Новая папка".into());
                self.ui.set_dialog_text(SharedString::new());
                self.ui.set_dialog_input(SharedString::new());
                self.ui.set_dialog_kind(5);
            }
            "shortcuts" => {
                let mut rows = vec![
                    ("\u{E08E}", "↑ ↓ PgUp PgDn Home End", "Перемещение по списку"),
                    ("\u{E5DC}", "Enter / двойной щелчок", "Открыть"),
                    ("\u{E186}", "Space / Insert", "Отметить файл"),
                    ("\u{E186}", "Shift+стрелки / щелчок", "Отметить диапазон"),
                    ("\u{E186}", "Ctrl+щелчок", "Отметить один"),
                    ("\u{E48A}", "Буквы", "Быстрый переход по имени"),
                    ("\u{E4F6}", "Esc", "Сбросить фильтр / выделение"),
                ];
                rows.extend(COMMANDS.iter().map(|c| (c.icon, c.keys, c.title)));
                let items: Vec<KeyRow> = rows
                    .into_iter()
                    .map(|(i, k, t)| KeyRow { icon: i.into(), keys: k.into(), title: t.into() })
                    .collect();
                self.ui.set_key_rows(ModelRc::new(VecModel::from(items)));
                self.ui.set_dialog_title("Горячие клавиши".into());
                self.ui.set_dialog_text(SharedString::new());
                self.dialog = Some(Dialog::Shortcuts);
                self.ui.set_dialog_kind(6);
            }
            "refresh" => {
                self.reload(0);
                self.reload(1);
            }
            "hidden" => {
                self.show_hidden = !self.show_hidden;
                for side in 0..2 {
                    self.panels[side].show_hidden = self.show_hidden;
                    self.reload(side);
                }
                let t = if self.show_hidden { "Скрытые файлы показаны" } else { "Скрытые файлы спрятаны" };
                self.toast(t, false);
            }
            "switch" => {
                self.active = self.other();
                self.sync_info(0);
                self.sync_info(1);
            }
            "swap" => {
                self.panels.swap(0, 1);
                self.filter_open.swap(0, 1);
                self.path_edit.swap(0, 1);
                self.active = self.other();
                self.sync_rows(0);
                self.sync_rows(1);
            }
            "same" => {
                let p = self.panels[a].path.clone();
                let o = self.other();
                self.navigate(o, p, None);
            }
            "filter" => {
                self.filter_open[a] = true;
                self.sync_info(a);
            }
            "path" => {
                self.path_edit[a] = true;
                self.sync_info(a);
            }
            "select-all" => {
                self.panels[a].select_all();
                self.sync_cursor(a);
            }
            "invert" => {
                self.panels[a].invert_selection();
                self.sync_cursor(a);
            }
            "deselect" => {
                self.panels[a].marked.clear();
                self.sync_cursor(a);
            }
            "sort-name" | "sort-ext" | "sort-size" | "sort-time" => {
                let k = match cmd {
                    "sort-name" => SortKey::Name,
                    "sort-ext" => SortKey::Ext,
                    "sort-size" => SortKey::Size,
                    _ => SortKey::Modified,
                };
                self.panels[a].resort(k);
                self.sync_rows(a);
            }
            "copy-path" => {
                let t: Vec<String> = self.panels[a].targets().iter().map(|p| p.display().to_string()).collect();
                let text = if t.is_empty() { self.panels[a].path.display().to_string() } else { t.join("\r\n") };
                match set_clipboard(&text) {
                    Ok(()) => self.toast("Путь скопирован", false),
                    Err(e) => self.toast(format!("Буфер обмена: {e}"), true),
                }
            }
            "explorer" => {
                let target = self.panels[a].cursor_entry().filter(|e| e.name != "..").map(|e| e.path.clone());
                if let Err(e) = open_in_explorer(&self.panels[a].path, target.as_deref()) {
                    self.toast(format!("Проводник: {e}"), true);
                }
            }
            "terminal" => {
                if let Err(e) = open_terminal(&self.panels[a].path) {
                    self.toast(format!("Терминал: {e}"), true);
                }
            }
            "palette" => self.open_palette(),
            _ => {}
        }
    }

    fn open_cursor(&mut self, side: usize) {
        let Some(e) = self.panels[side].cursor_entry().cloned() else { return };
        if e.name == ".." {
            if let Some(r) = self.panels[side].up() {
                self.load(side, r);
            }
        } else if e.is_dir {
            self.navigate(side, e.path, None);
        } else if let Err(err) = open::that_detached(&e.path) {
            self.toast(format!("Не удалось открыть «{}»: {err}", e.name), true);
        }
    }

    /// Клавиши главного окна. true — обработано.
    fn key(&mut self, text: &str, ctrl: bool, shift: bool, alt: bool) -> bool {
        if self.palette.is_some() || self.dialog.is_some() {
            return false;
        }
        let a = self.active;
        let k = |key: Key| key_is(text, key);
        let letter = if ctrl { latin(text) } else { String::new() };

        let cmd: Option<&str> = if k(Key::Delete) && shift {
            Some("delete")
        } else if k(Key::Delete) || k(Key::F8) {
            Some("trash")
        } else if k(Key::F2) {
            Some("rename")
        } else if ctrl && k(Key::F3) {
            Some("sort-name")
        } else if ctrl && k(Key::F4) {
            Some("sort-ext")
        } else if ctrl && k(Key::F5) {
            Some("sort-time")
        } else if ctrl && k(Key::F6) {
            Some("sort-size")
        } else if k(Key::F5) {
            Some("copy")
        } else if k(Key::F6) {
            Some("move")
        } else if k(Key::F7) {
            Some("mkdir")
        } else if k(Key::F1) {
            Some("shortcuts")
        } else if ctrl && k(Key::Home) {
            Some("home")
        } else if ctrl {
            match (letter.as_str(), shift) {
                ("p", _) => Some("palette"),
                ("r", _) => Some("refresh"),
                ("h", _) => Some("hidden"),
                ("u", _) => Some("swap"),
                ("e", true) => Some("explorer"),
                ("e", false) => Some("same"),
                ("f", _) => Some("filter"),
                ("l", _) => Some("path"),
                ("a", _) => Some("select-all"),
                ("i", _) => Some("invert"),
                ("d", _) => Some("deselect"),
                ("c", true) => Some("copy-path"),
                ("`", _) => Some("terminal"),
                _ => None,
            }
        } else if alt && k(Key::LeftArrow) {
            Some("back")
        } else if alt && k(Key::RightArrow) {
            Some("forward")
        } else if (alt && k(Key::UpArrow)) || k(Key::Backspace) {
            Some("up")
        } else if k(Key::Tab) {
            Some("switch")
        } else if k(Key::Return) {
            Some("open")
        } else {
            None
        };
        if let Some(c) = cmd {
            self.run(c);
            return true;
        }
        if ctrl || alt {
            return false;
        }

        let page = ((self.ui.window().size().height as f32 / self.ui.window().scale_factor().max(0.5) - 220.0)
            / 26.0)
            .max(1.0) as isize;
        let nav = [
            (Key::DownArrow, 1isize),
            (Key::UpArrow, -1),
            (Key::PageDown, page),
            (Key::PageUp, -page),
            (Key::End, 1 << 30),
            (Key::Home, -(1 << 30)),
        ];
        for (key, d) in nav {
            if k(key) {
                self.panels[a].move_cursor(d, shift);
                self.sync_cursor(a);
                return true;
            }
        }
        if k(Key::Insert) || text == " " {
            let c = self.panels[a].cursor;
            self.panels[a].toggle_mark(c);
            self.panels[a].move_cursor(1, false);
            self.sync_cursor(a);
            return true;
        }
        if k(Key::Escape) {
            if self.filter_open[a] || !self.panels[a].filter.is_empty() {
                self.filter_open[a] = false;
                self.panels[a].set_filter(String::new());
                self.sync_rows(a);
            } else {
                self.panels[a].marked.clear();
                self.sync_cursor(a);
            }
            self.focus_main();
            return true;
        }
        // Быстрый переход по имени: печатные символы.
        let printable = !text.is_empty() && text.chars().all(|c| !c.is_control() && !('\u{E000}'..='\u{F8FF}').contains(&c));
        if printable && !text.trim().is_empty() {
            let now = self.now();
            self.panels[a].typeahead(text, now);
            self.sync_cursor(a);
            return true;
        }
        false
    }

    // ---------- палитра ----------

    fn open_palette(&mut self) {
        self.palette = Some((String::new(), 0, Vec::new()));
        self.update_palette("");
        self.ui.set_palette_open(true);
    }

    fn close_palette(&mut self) {
        self.palette = None;
        self.ui.set_palette_open(false);
        self.focus_main();
    }

    fn update_palette(&mut self, q: &str) {
        let mut items: Vec<(i64, PItem, String, &'static str, String, bool)> = Vec::new();
        let q = q.trim();
        if !q.is_empty() {
            let p = PathBuf::from(q.trim_matches('"'));
            if p.is_absolute() && p.is_dir() {
                items.push((i64::MAX, PItem::Go(p.clone()), format!("Перейти: {}", p.display()), "\u{E01A}", String::new(), false));
            }
        }
        for c in COMMANDS {
            if let Some(s) = fuzzy_score(q, &format!("{} {}", c.title, c.aliases)) {
                items.push((s, PItem::Cmd(c.id), c.title.into(), c.icon, c.keys.into(), true));
            }
        }
        for d in &self.drives {
            let title = format!("Диск {}", d.label);
            if let Some(s) = fuzzy_score(q, &format!("{title} drive go перейти")) {
                let extra = match (d.free, d.total) {
                    (Some(f), Some(t)) => format!("{} своб. из {}", format_size(f), format_size(t)),
                    _ => String::new(),
                };
                items.push((s - 1, PItem::Go(d.root.clone()), title, "\u{E29E}", extra, false));
            }
        }
        let home = home_dir();
        for (name, sub) in [
            ("Домашняя папка", ""),
            ("Рабочий стол", "Desktop"),
            ("Документы", "Documents"),
            ("Загрузки", "Downloads"),
            ("Изображения", "Pictures"),
        ] {
            let p = if sub.is_empty() { home.clone() } else { home.join(sub) };
            if p.is_dir() {
                if let Some(s) = fuzzy_score(q, &format!("{name} {sub} перейти go")) {
                    items.push((s - 2, PItem::Go(p), name.into(), "\u{E25A}", String::new(), false));
                }
            }
        }
        if !q.is_empty() {
            items.sort_by_key(|b| std::cmp::Reverse(b.0));
        }
        let model: Vec<PaletteItem> = items
            .iter()
            .map(|(_, _, t, i, k, c)| PaletteItem { icon: (*i).into(), title: t.into(), keys: k.into(), is_cmd: *c })
            .collect();
        self.palette_model.set_vec(model);
        if let Some(p) = &mut self.palette {
            p.0 = q.to_string();
            p.1 = 0;
            p.2 = items.into_iter().map(|x| x.1).collect();
        }
        self.ui.set_palette_sel(0);
    }

    fn palette_key(&mut self, text: &str) -> bool {
        let Some((_, sel, items)) = &mut self.palette else { return false };
        let n = items.len();
        if key_is(text, Key::Escape) {
            self.close_palette();
            return true;
        }
        if key_is(text, Key::DownArrow) && n > 0 {
            *sel = (*sel + 1) % n;
        } else if key_is(text, Key::UpArrow) && n > 0 {
            *sel = (*sel + n - 1) % n;
        } else if key_is(text, Key::Return) {
            let s = *sel;
            self.palette_run(s);
            return true;
        } else {
            return false;
        }
        let s = *sel as i32;
        self.ui.set_palette_sel(s);
        true
    }

    fn palette_run(&mut self, i: usize) {
        let item = self.palette.as_ref().and_then(|p| p.2.get(i).cloned());
        self.close_palette();
        match item {
            Some(PItem::Cmd(c)) => self.run(c),
            Some(PItem::Go(p)) => {
                let a = self.active;
                self.navigate(a, p, None);
            }
            None => {}
        }
    }

    // ---------- диалоги ----------

    fn check_conflicts(&mut self, dest: &str) {
        if let Some(Dialog::Transfer { sources, .. }) = &self.dialog {
            let d = PathBuf::from(dest.trim());
            let n = sources.iter().filter(|s| s.file_name().is_some_and(|n| d.join(n).exists())).count();
            self.ui.set_dialog_conflicts(n as i32);
        }
    }

    fn close_dialog(&mut self) {
        self.dialog = None;
        self.ui.set_dialog_kind(0);
        self.focus_main();
    }

    fn dialog_ok(&mut self) {
        let Some(dialog) = self.dialog.take() else { return };
        let input = self.ui.get_dialog_input().to_string();
        let a = self.active;
        let done = match &dialog {
            Dialog::Transfer { kind, sources } => {
                let d = PathBuf::from(input.trim().trim_matches('"'));
                if !d.is_dir() {
                    self.toast(format!("Папка не найдена: {}", d.display()), true);
                    false
                } else {
                    let conflict = match self.ui.get_dialog_conflict() {
                        1 => Conflict::Overwrite,
                        2 => Conflict::Skip,
                        _ => Conflict::Rename,
                    };
                    self.jobs.start(*kind, sources.clone(), Some(d), conflict);
                    self.panels[a].marked.clear();
                    self.sync_cursor(a);
                    true
                }
            }
            Dialog::Remove { sources, permanent } => {
                let kind = if *permanent { JobKind::Delete } else { JobKind::Trash };
                self.jobs.start(kind, sources.clone(), None, Conflict::Rename);
                self.panels[a].marked.clear();
                self.sync_cursor(a);
                true
            }
            Dialog::Rename { path } => {
                let name = input.trim();
                if name.is_empty() || name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
                    self.toast("Недопустимое имя", true);
                    false
                } else {
                    let target = path.with_file_name(name);
                    let case_only = target.to_string_lossy().to_lowercase() == path.to_string_lossy().to_lowercase();
                    if target == *path {
                        true
                    } else if target.exists() && !case_only {
                        self.toast(format!("«{name}» уже существует"), true);
                        false
                    } else {
                        match std::fs::rename(path, &target) {
                            Ok(()) => {
                                self.panels[a].select_name(name);
                                self.reload(a);
                                let o = self.other();
                                if self.panels[o].path == self.panels[a].path {
                                    self.reload(o);
                                }
                                true
                            }
                            Err(e) => {
                                self.toast(format!("Не удалось переименовать: {e}"), true);
                                false
                            }
                        }
                    }
                }
            }
            Dialog::MkDir { dir } => {
                let name = input.trim();
                if name.is_empty() {
                    false
                } else {
                    match std::fs::create_dir_all(dir.join(name)) {
                        Ok(()) => {
                            let first = Path::new(name)
                                .components()
                                .next()
                                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                                .unwrap_or_default();
                            self.panels[a].select_name(&first);
                            self.reload(a);
                            true
                        }
                        Err(e) => {
                            self.toast(format!("Не удалось создать папку: {e}"), true);
                            false
                        }
                    }
                }
            }
            Dialog::Shortcuts => true,
        };
        if done {
            self.close_dialog();
        } else {
            self.dialog = Some(dialog);
        }
    }

    // ---------- мышь и панели ----------

    fn row_pointer(&mut self, side: usize, i: usize, ctrl: bool, shift: bool, right: bool) {
        self.active = side;
        let p = &mut self.panels[side];
        if ctrl {
            p.cursor = i;
            p.toggle_mark(i);
        } else if shift {
            let (lo, hi) = if i >= p.cursor { (p.cursor, i) } else { (i, p.cursor) };
            for k in lo..=hi {
                p.set_mark(k, true);
            }
            p.cursor = i;
        } else {
            if !right {
                p.marked.clear();
            }
            p.cursor = i;
        }
        self.sync_cursor(side);
        self.sync_info(1 - side);
        if !self.filter_open[side] && !self.path_edit[side] {
            self.focus_main();
        }
    }

    // ---------- таймер ----------

    fn tick(&mut self) {
        let gen = self.jobs.finished_generation();
        if gen != self.last_gen {
            self.last_gen = gen;
            self.reload(0);
            self.reload(1);
            let failed: Vec<String> = self
                .jobs
                .jobs()
                .iter()
                .filter_map(|j| match j.progress().state {
                    JobState::Failed(e) => Some(e),
                    _ => None,
                })
                .collect();
            for e in failed {
                self.toast(e, true);
            }
        }
        self.jobs.prune(4.0);
        let items: Vec<JobItem> = self
            .jobs
            .jobs()
            .iter()
            .map(|j| {
                let p = j.progress();
                let (state, icon) = match &p.state {
                    JobState::Done if p.errors.is_empty() => (1, "\u{E184}"),
                    JobState::Done | JobState::Failed(_) => (2, "\u{E4E0}"),
                    JobState::Cancelled => (3, "\u{E4F8}"),
                    _ => (
                        0,
                        match j.kind {
                            JobKind::Copy => "\u{E1CA}",
                            JobKind::Move => "\u{E0A0}",
                            _ => "\u{E4A6}",
                        },
                    ),
                };
                let status = match &p.state {
                    JobState::Scanning => "Подсчёт…".to_string(),
                    JobState::Running => {
                        let secs = j.started.elapsed().as_secs_f64().max(0.1);
                        if p.total_bytes > 0 {
                            format!(
                                "{} из {} · {}/с",
                                format_size(p.done_bytes),
                                format_size(p.total_bytes),
                                format_size((p.done_bytes as f64 / secs) as u64)
                            )
                        } else {
                            format!("{} из {}", p.done_items, p.total_items)
                        }
                    }
                    JobState::Done if p.errors.is_empty() => "Готово".into(),
                    JobState::Done => format!("Готово, ошибок: {}", p.errors.len()),
                    JobState::Cancelled => "Отменено".into(),
                    JobState::Failed(e) => format!("Ошибка: {e}"),
                };
                JobItem {
                    id: j.id as i32,
                    title: j.title.clone().into(),
                    status: status.into(),
                    current: p.current.clone().into(),
                    progress: p.fraction(),
                    state,
                    icon: icon.into(),
                    errors: p.errors.first().cloned().unwrap_or_default().into(),
                }
            })
            .collect();
        if items.len() != self.jobs_model.row_count() || !items.is_empty() {
            self.jobs_model.set_vec(items);
        }
        let before = self.toasts.len();
        self.toasts
            .retain(|(_, err, at)| at.elapsed() < Duration::from_millis(if *err { 6000 } else { 2500 }));
        if self.toasts.len() != before {
            self.sync_toasts();
        }
        if self.drives_at.elapsed() > Duration::from_secs(3) {
            self.sync_drives(true);
        }
    }

    fn save(&self) {
        let text = format!(
            "left={}\nright={}\nactive={}\nhidden={}\n",
            self.panels[0].path.display(),
            self.panels[1].path.display(),
            self.active,
            self.show_hidden as u8
        );
        let p = config_path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(p, text);
    }
}

fn load_config() -> (Option<PathBuf>, Option<PathBuf>, usize, bool) {
    let text = std::fs::read_to_string(config_path()).unwrap_or_default();
    let mut r = (None, None, 0, false);
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            match k {
                "left" => r.0 = Some(PathBuf::from(v)),
                "right" => r.1 = Some(PathBuf::from(v)),
                "active" => r.2 = v.parse().unwrap_or(0).min(1),
                "hidden" => r.3 = v == "1",
                _ => {}
            }
        }
    }
    r
}

#[cfg(windows)]
fn set_clipboard(text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // clip.exe понимает UTF-16 LE с BOM.
    let mut child = std::process::Command::new("clip.exe")
        .stdin(std::process::Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let mut bytes = vec![0xFF, 0xFE];
    for u in text.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    child.stdin.take().unwrap().write_all(&bytes)?;
    child.wait()?;
    Ok(())
}

#[cfg(not(windows))]
fn set_clipboard(text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut child = std::process::Command::new("xclip")
        .args(["-selection", "clipboard"])
        .stdin(std::process::Stdio::piped())
        .spawn()?;
    child.stdin.take().unwrap().write_all(text.as_bytes())?;
    child.wait()?;
    Ok(())
}

fn open_in_explorer(dir: &Path, select: Option<&Path>) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut c = std::process::Command::new("explorer.exe");
        match select {
            Some(p) => {
                c.raw_arg(format!("/select,\"{}\"", p.display()));
            }
            None => {
                c.arg(dir);
            }
        }
        c.spawn().map(|_| ())
    }
    #[cfg(not(windows))]
    {
        let _ = select;
        open::that_detached(dir)
    }
}

fn open_terminal(dir: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        if std::process::Command::new("wt.exe").arg("-d").arg(dir).spawn().is_ok() {
            return Ok(());
        }
        std::process::Command::new("powershell.exe")
            .arg("-NoExit")
            .current_dir(dir)
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
            .map(|_| ())
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("x-terminal-emulator").current_dir(dir).spawn().map(|_| ())
    }
}

fn save_png(path: &Path, buf: &slint::SharedPixelBuffer<slint::Rgba8Pixel>) -> Result<(), Box<dyn std::error::Error>> {
    let file = std::fs::File::create(path)?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), buf.width(), buf.height());
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(buf.as_bytes())?;
    Ok(())
}

fn main() -> Result<(), slint::PlatformError> {
    let mut args = std::env::args().skip(1);
    let mut positional = Vec::new();
    let mut screenshot: Option<PathBuf> = None;
    let mut palette = false;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--screenshot" => screenshot = args.next().map(PathBuf::from),
            "--palette" => palette = true,
            _ => positional.push(PathBuf::from(a)),
        }
    }
    let (cl, cr, cactive, chidden) = if screenshot.is_some() { (None, None, 0, false) } else { load_config() };
    let valid = |p: Option<PathBuf>| p.filter(|p| p.is_dir());
    let home = home_dir();
    let mut pos = positional.into_iter();
    let left = valid(pos.next()).or_else(|| valid(cl)).unwrap_or_else(|| home.clone());
    let right = valid(pos.next()).or_else(|| valid(cr)).unwrap_or_else(|| {
        let dl = home.join("Downloads");
        if dl.is_dir() { dl } else { home.clone() }
    });

    let ui = MainWindow::new()?;
    let rows = [Rc::new(VecModel::<Row>::default()), Rc::new(VecModel::<Row>::default())];
    ui.set_left_rows(ModelRc::from(rows[0].clone()));
    ui.set_right_rows(ModelRc::from(rows[1].clone()));
    let jobs_model = Rc::new(VecModel::<JobItem>::default());
    ui.set_jobs(ModelRc::from(jobs_model.clone()));
    let palette_model = Rc::new(VecModel::<PaletteItem>::default());
    ui.set_palette_items(ModelRc::from(palette_model.clone()));
    let toasts_model = Rc::new(VecModel::<ToastItem>::default());
    ui.set_toasts(ModelRc::from(toasts_model.clone()));

    let app = App {
        ui: ui.clone_strong(),
        panels: [PanelModel::new(left, chidden), PanelModel::new(right, chidden)],
        rows,
        scroll: [0, 0],
        filter_open: [false, false],
        path_edit: [false, false],
        active: cactive,
        jobs: JobManager::new(|| {}),
        jobs_model,
        last_gen: 0,
        show_hidden: chidden,
        dialog: None,
        palette: None,
        palette_model,
        toasts: Vec::new(),
        toasts_model,
        drives: Vec::new(),
        drives_at: Instant::now(),
        started: Instant::now(),
    };
    APP.with(|a| *a.borrow_mut() = Some(app));
    with_app(|a| {
        a.reload(0);
        a.reload(1);
        a.sync_drives(true);
        if palette {
            a.open_palette();
        }
    });

    // ---------- обработчики ----------
    ui.on_key(|t, c, s, al| with_app(|a| a.key(&t, c, s, al)).unwrap_or(false));
    ui.on_command(|c| {
        with_app(|a| a.run(&c));
    });
    ui.on_drive(|i| {
        with_app(|a| {
            if let Some(d) = a.drives.get(i as usize).map(|d| d.root.clone()) {
                let s = a.active;
                a.navigate(s, d, None);
            }
        });
    });
    ui.on_panel_activate(|s| {
        with_app(|a| {
            if a.active != s as usize {
                a.active = s as usize;
                a.sync_info(0);
                a.sync_info(1);
            }
        });
    });
    ui.on_panel_row(|s, i, c, sh, r| {
        with_app(|a| a.row_pointer(s as usize, i as usize, c, sh, r));
    });
    ui.on_panel_double(|s, i| {
        with_app(|a| {
            a.active = s as usize;
            a.panels[s as usize].cursor = i as usize;
            a.open_cursor(s as usize);
        });
    });
    ui.on_panel_crumb(|s, idx| {
        with_app(|a| {
            let s = s as usize;
            a.active = s;
            if let Some(p) = a.panels[s].path.ancestors().nth(idx as usize).map(Path::to_path_buf) {
                a.navigate(s, p, None);
            }
        });
    });
    ui.on_panel_header(|s, k| {
        with_app(|a| {
            let s = s as usize;
            a.active = s;
            let key = match k {
                1 => SortKey::Ext,
                2 => SortKey::Size,
                3 => SortKey::Modified,
                _ => SortKey::Name,
            };
            a.panels[s].resort(key);
            a.sync_rows(s);
        });
    });
    ui.on_panel_nav(|s, n| {
        with_app(|a| {
            a.active = s as usize;
            a.run(&n);
        });
    });
    ui.on_panel_command(|s, c| {
        with_app(|a| {
            a.active = s as usize;
            a.run(&c);
        });
    });
    ui.on_panel_filter(|s, t| {
        with_app(|a| {
            let s = s as usize;
            a.panels[s].set_filter(t.to_string());
            a.sync_rows(s);
        });
    });
    ui.on_panel_filter_closed(|s| {
        with_app(|a| {
            let s = s as usize;
            a.filter_open[s] = false;
            a.sync_info(s);
            a.focus_main();
        });
    });
    ui.on_panel_path_edit(|s| {
        with_app(|a| {
            let s = s as usize;
            a.active = s;
            a.path_edit[s] = true;
            a.sync_info(s);
        });
    });
    ui.on_panel_path_closed(|s| {
        with_app(|a| {
            let s = s as usize;
            a.path_edit[s] = false;
            a.sync_info(s);
            a.focus_main();
        });
    });
    ui.on_panel_path(|s, t| {
        with_app(|a| {
            let s = s as usize;
            a.path_edit[s] = false;
            let t = t.trim().trim_matches('"').to_string();
            let p = PathBuf::from(&t);
            if p.is_dir() {
                a.navigate(s, p, None);
            } else if p.is_file() {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
                if let Some(parent) = p.parent() {
                    a.navigate(s, parent.to_path_buf(), name);
                }
            } else {
                a.toast(format!("Путь не найден: {t}"), true);
                a.sync_info(s);
            }
            a.focus_main();
        });
    });
    ui.on_palette_query(|q| {
        with_app(|a| a.update_palette(&q));
    });
    ui.on_palette_key(|t| with_app(|a| a.palette_key(&t)).unwrap_or(false));
    ui.on_palette_run(|i| {
        with_app(|a| a.palette_run(i as usize));
    });
    ui.on_palette_close(|| {
        with_app(|a| a.close_palette());
    });
    ui.on_dialog_ok(|| {
        with_app(|a| a.dialog_ok());
    });
    ui.on_dialog_cancel(|| {
        with_app(|a| a.close_dialog());
    });
    ui.on_dialog_edited(|t| {
        with_app(|a| a.check_conflicts(&t));
    });
    ui.on_job_action(|id| {
        with_app(|a| {
            let id = id as u64;
            if a.jobs.jobs().iter().any(|j| j.id == id && !j.is_finished()) {
                a.jobs.cancel(id);
            } else {
                a.jobs.dismiss(id);
            }
            a.tick();
        });
    });

    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), || {
        with_app(|a| a.tick());
    });

    let shot_timer = slint::Timer::default();
    if let Some(path) = screenshot {
        let weak = ui.as_weak();
        shot_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(2500), move || {
            if let Some(ui) = weak.upgrade() {
                match ui.window().take_snapshot() {
                    Ok(buf) => {
                        if let Err(e) = save_png(&path, &buf) {
                            eprintln!("screenshot: {e}");
                        }
                    }
                    Err(e) => eprintln!("screenshot: {e}"),
                }
            }
            let _ = slint::quit_event_loop();
        });
    }

    ui.run()?;
    with_app(|a| a.save());
    Ok(())
}
