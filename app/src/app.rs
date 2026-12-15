//! Главное окно: две панели, команды, диалоги, палитра, задачи.

use std::path::{Path, PathBuf};

use egui::{Align2, Color32, CornerRadius, FontId, Key, Modifiers, RichText, Stroke, Ui};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use strela_core::{
    format_size, list_drives, Answer, Conflict, CopyOptions, Drive, JobKind, JobManager, JobSpec, JobState, Pending,
    Question, Search, SortKey, Store, UndoOp, UndoStack,
};

use crate::commands::{self, info, Cmd, COMMANDS};
use crate::disk_ui::{self, DiskView};
use crate::editor::{self, Editor};
use crate::ops_ui::{self, DeleteMode, OpsSettings, RenameDialog};
use crate::panel::{Panel, PanelAction};
use crate::preview::Preview;
use crate::remote_ui::{self, ConnDialog};
use crate::robo_ui::{self, RoboDialog};
use crate::sync_ui::{self, SyncDialog};
use crate::theme;
use crate::theme::ThemeMode;
use crate::tools_ui::{self, ToolsDialog};
use crate::workspaces::{Workspace, WorkspaceAction, Workspaces};
use egui_phosphor::regular as ic;
#[path = "transfer_checks.rs"]
mod transfer_checks;

/// Репозиторий проекта (ссылка в верхней строке).
const REPO_URL: &str = "https://github.com/bandurkin-ai/Arrow-File-manager";
use strela_core::archive;
use strela_core::remote::{self, Profile};
use strela_core::robocopy::RoboOptions;

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    left: Option<PathBuf>,
    right: Option<PathBuf>,
    active: usize,
    show_hidden: bool,
    favorites: Vec<PathBuf>,
    /// Доля ширины левой панели.
    split: f32,
    zoom: f32,
    /// Размер шрифта и плотность.
    view: theme::View,
    /// Вкладки сторон; `left`/`right` — их текущие папки.
    left_tabs: Vec<PathBuf>,
    right_tabs: Vec<PathBuf>,
    theme: ThemeMode,
    /// Ключи Robocopy с прошлого запуска.
    robocopy: Option<RoboOptions>,
    /// Настройки операций.
    ops: OpsSettings,
    sync_presets: sync_ui::SyncPresets,
    columns: crate::columns::Columns,
    hotkeys: crate::hotkeys::Hotkeys,
    workspaces: Workspaces,
    /// Последняя маска массового переименования.
    rename_rule: strela_core::rename::RenameRule,
    /// Сохранённые подключения FTP/FTPS/SFTP (пароли — в хранилище Windows).
    connections: Vec<Profile>,
    next_conn: u64,
    /// Редактор: перенос строк; Tab вставляет символ табуляции.
    editor_wrap: bool,
    editor_tab_char: bool,
}

impl Default for Saved {
    fn default() -> Self {
        let look = theme::Appearance::balance(1., 1.);
        Self {
            left: None,
            right: None,
            active: 0,
            show_hidden: false,
            favorites: Vec::new(),
            split: 0.5,
            zoom: look.zoom,
            view: look.view,
            left_tabs: Vec::new(),
            right_tabs: Vec::new(),
            theme: look.mode,
            robocopy: None,
            ops: OpsSettings::default(),
            sync_presets: Default::default(),
            columns: crate::columns::Columns {
                show_type: look.show_type,
                ..Default::default()
            },
            hotkeys: Default::default(),
            workspaces: Default::default(),
            rename_rule: Default::default(),
            connections: Vec::new(),
            next_conn: 1,
            editor_wrap: false,
            editor_tab_char: false,
        }
    }
}

/// Вкладки одной стороны окна.
struct Side {
    tabs: Vec<Panel>,
    cur: usize,
}

/// Обе стороны. `panels[k]` — открытая вкладка стороны `k`.
struct Panels {
    sides: [Side; 2],
}

impl std::ops::Index<usize> for Panels {
    type Output = Panel;
    fn index(&self, k: usize) -> &Panel {
        let s = &self.sides[k];
        &s.tabs[s.cur]
    }
}

impl std::ops::IndexMut<usize> for Panels {
    fn index_mut(&mut self, k: usize) -> &mut Panel {
        let s = &mut self.sides[k];
        &mut s.tabs[s.cur]
    }
}

impl Panels {
    /// Все вкладки обеих сторон.
    fn all_mut(&mut self) -> impl Iterator<Item = &mut Panel> {
        self.sides.iter_mut().flat_map(|s| s.tabs.iter_mut())
    }

    fn refresh(&mut self, ctx: &egui::Context, affected: impl Fn(&Panel) -> bool) {
        for side in &mut self.sides {
            for (i, panel) in side.tabs.iter_mut().enumerate() {
                if affected(panel) {
                    if i == side.cur {
                        panel.reload(ctx);
                    } else {
                        panel.needs_reload = true;
                    }
                }
            }
        }
    }

    fn load_visible(&mut self, ctx: &egui::Context) {
        for side in &mut self.sides {
            let panel = &mut side.tabs[side.cur];
            if panel.needs_reload {
                panel.reload_deferred(ctx);
            }
        }
    }

    fn workspace(&self, active: usize) -> Workspace {
        Workspace {
            tabs: [self.tab_paths(0), self.tab_paths(1)],
            current: [self.sides[0].cur, self.sides[1].cur],
            active,
        }
    }

    fn restore(ws: Workspace, show_hidden: bool) -> Option<(Self, usize)> {
        if ws.tabs.iter().any(Vec::is_empty) {
            return None;
        }
        let mut i = 0;
        let sides = ws.tabs.map(|paths| {
            let cur = ws.current[i].min(paths.len() - 1);
            i += 1;
            Side {
                tabs: paths
                    .into_iter()
                    .map(|path| Panel::new_lazy(path, show_hidden))
                    .collect(),
                cur,
            }
        });
        Some((Self { sides }, ws.active.min(1)))
    }

    fn tab_paths(&self, k: usize) -> Vec<PathBuf> {
        self.sides[k].tabs.iter().map(|p| p.path.clone()).collect()
    }
}

const ZOOM_MIN: f32 = 0.6;
const ZOOM_MAX: f32 = 2.5;
const SPLIT_MIN: f32 = 0.15;
const SPLIT_MAX: f32 = 0.85;
/// Высота полосы вкладок.
const TAB_H: f32 = 30.0;

pub struct Options {
    pub left: Option<PathBuf>,
    pub right: Option<PathBuf>,
    pub screenshot: Option<PathBuf>,
    pub palette: bool,
    /// Для скриншотов: светлая тема и быстрый просмотр сразу после запуска.
    pub light: bool,
    pub quick_view: bool,
    /// Поставить курсор левой панели на файл с этим именем.
    pub select: Option<String>,
    /// Демо для скриншота: фильтр в правой панели.
    pub filter: Option<String>,
    /// Сразу посчитать размеры папок и отсортировать по размеру.
    pub measure: bool,
    /// Сразу открыть диалог Robocopy.
    pub robocopy: bool,
    /// Открыть «Инструменты» на инструменте с этим номером (для скриншотов).
    pub tools: Option<usize>,
    /// Сразу открыть «Синхронизацию папок» (для скриншотов).
    pub sync: bool,
    /// Сразу открыть «Анализ места» для левой панели (для скриншотов).
    pub disk: bool,
    /// …и показать кольца вместо прямоугольников.
    pub disk_rings: bool,
    /// `--terminal`: открыть встроенный терминал в левой панели.
    pub terminal: bool,
    /// Для скриншотов: очередь заданий, массовое переименование, настройки, конфликт, удаление.
    pub demo_queue: bool,
    pub mass_rename: bool,
    pub settings: bool,
    pub conflict: bool,
    pub delete_dialog: bool,
    pub copy_dialog: bool,
    pub start_dialog: Option<Cmd>,
    /// Окно «Внешний вид» и временные значения для скриншотов (проценты; compact/normal/roomy).
    pub appearance: bool,
    /// Для скриншотов: открыть редактор на файле с этим именем из левой панели.
    pub editor: Option<String>,
    /// С `--editor`: сразу открыть поиск и замену с этим запросом.
    pub editor_find: Option<String>,
    /// Для скриншотов: окно «Подключения» с примерами.
    pub connections: bool,
    pub scale: Option<f32>,
    pub font: Option<f32>,
    pub density: Option<String>,
    pub compact: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArchiveMode {
    Pack,
    Unpack,
    Test,
}
enum Dialog {
    ArchivePassword {
        side: usize,
        password: String,
    },
    Transfer {
        source_panel: Option<usize>,
        kind: JobKind,
        sources: Arc<Vec<PathBuf>>,
        dest: String,
        opts: CopyOptions,
        checked_dest: String,
        checks: transfer_checks::TransferChecks,
    },
    Remove {
        sources: Vec<PathBuf>,
        permanent: bool,
        wipe: bool,
        passes: u8,
        /// Сведения показываются прямо из состояния панели, без запросов к серверу.
        remote: Option<(String, String)>,
        show_paths: bool,
    },
    Settings(Box<OpsSettings>),
    Appearance {
        look: theme::Appearance,
    },
    /// Задание `job` спрашивает про конфликт имён.
    Conflict {
        job: u64,
        q: Box<Question>,
        all: bool,
    },
    MassRename(Box<RenameDialog>),
    Journal(ops_ui::JournalView),
    Customization {
        columns: crate::columns::Columns,
        hotkeys: crate::hotkeys::Hotkeys,
        keys_tab: bool,
    },
    Backup(Option<crate::backup::Schedule>),
    Workspaces,
    Duplicates(Box<crate::duplicates::DuplicateDialog>),
    Resume(Vec<Pending>),
    Rename {
        path: PathBuf,
        name: String,
    },
    MkDir {
        dir: PathBuf,
        name: String,
    },
    NewFile {
        dir: PathBuf,
        name: String,
    },
    Search {
        root: PathBuf,
        query: String,
        /// Запрос, по которому идёт (или шёл) поиск.
        started: String,
        search: Option<Search>,
        selected: usize,
    },
    Shortcuts,
    Connections(Box<ConnDialog>),
    Robocopy(Box<RoboDialog>),
    Tools(Box<ToolsDialog>),
    Sync(Box<SyncDialog>),
    /// Журнал задачи Robocopy с этим номером.
    RoboLog(u64),
    /// Упаковать `sources` в архив в папке `dir`.
    Pack {
        mode: ArchiveMode,
        password: String,
        update: bool,
        sources: Vec<PathBuf>,
        dir: PathBuf,
        name: String,
        format: archive::Format,
        level: archive::Level,
    },
}

fn archive_ui(ui: &mut egui::Ui, dialog: &mut Dialog, fresh: bool, confirm: &mut bool, keep: &mut bool) {
    match dialog {
        Dialog::ArchivePassword { password, .. } => {
            heading(ui, ic::FILE_ZIP, "Пароль архива", theme::accent());
            let r = ui.add(
                egui::TextEdit::singleline(password)
                    .password(true)
                    .desired_width(f32::INFINITY),
            );
            if fresh {
                r.request_focus();
            }
            buttons(ui, "Открыть", false, confirm, keep);
        }
        Dialog::Pack {
            sources,
            dir,
            name,
            format,
            level,
            mode,
            password,
            update,
        } => {
            heading(ui, ic::FILE_ZIP, "Архивы", theme::accent());
            ui.horizontal(|ui| {
                ui.selectable_value(mode, ArchiveMode::Pack, "Упаковать");
                ui.selectable_value(mode, ArchiveMode::Unpack, "Распаковать");
                ui.selectable_value(mode, ArchiveMode::Test, "Проверить");
            });
            ui.add_space(6.0);
            ui.label(RichText::new(describe_sources(sources)).color(theme::text()));
            if *mode != ArchiveMode::Test {
                ui.add(
                    egui::Label::new(RichText::new(format!("В папку {}", dir.display())).color(theme::text_dim()))
                        .truncate(),
                );
            }
            if *mode == ArchiveMode::Pack {
                let r = ui.add(
                    egui::TextEdit::singleline(name)
                        .hint_text("Имя архива")
                        .desired_width(f32::INFINITY),
                );
                if fresh {
                    r.request_focus();
                }
                if r.changed() {
                    *update = false;
                }
                let before = *format;
                ui.horizontal(|ui| {
                    ui.label("Формат");
                    egui::ComboBox::from_id_salt("pack-format")
                        .selected_text(format.ext().to_uppercase())
                        .show_ui(ui, |ui| {
                            for f in archive::Format::WRITABLE {
                                ui.selectable_value(format, f, f.ext().to_uppercase());
                            }
                        });
                });
                if *format != before {
                    if *level == archive::Level::Store
                        && !matches!(
                            format,
                            archive::Format::Zip | archive::Format::SevenZ | archive::Format::Rar
                        )
                    {
                        *level = archive::Level::Normal;
                    }
                    *update = false;
                    let suffix = format!(".{}", before.ext());
                    let mut stem = name.strip_suffix(&suffix).unwrap_or(name).to_owned();
                    if format.single()
                        && !before.single()
                        && sources.len() == 1
                        && sources[0].file_stem().is_some_and(|s| s.to_string_lossy() == stem)
                    {
                        stem = sources[0]
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                    }
                    *name = format!("{stem}.{}", format.ext());
                }
                if format.single() {
                    ui.label("Один файл без папок. Для нескольких файлов выберите TAR со сжатием.");
                }
                if *format == archive::Format::Rar {
                    ui.label("Для записи нужен установленный WinRAR.");
                    ui.checkbox(update, "Обновить существующий RAR с заменой одноимённых файлов");
                }
                if !matches!(format, archive::Format::Tar | archive::Format::Lz4) {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Сжатие");
                        for l in archive::Level::ALL {
                            if l != archive::Level::Store
                                || matches!(
                                    format,
                                    archive::Format::Zip | archive::Format::SevenZ | archive::Format::Rar
                                )
                            {
                                ui.selectable_value(level, l, l.title());
                            }
                        }
                    });
                }
            } else {
                ui.add(
                    egui::TextEdit::singleline(password)
                        .hint_text("Пароль, если нужен")
                        .password(true)
                        .desired_width(f32::INFINITY),
                );
                if *mode == ArchiveMode::Test {
                    ui.label("Проверить чтение файлов без распаковки в папку.");
                }
            }
            buttons(
                ui,
                match mode {
                    ArchiveMode::Pack => "Упаковать",
                    ArchiveMode::Unpack => "Распаковать",
                    ArchiveMode::Test => "Проверить",
                },
                false,
                confirm,
                keep,
            );
        }
        _ => unreachable!(),
    }
}

/// Перетаскивание файлов мышью.
struct Drag {
    archive: Option<(Arc<archive::Archive>, String, Vec<String>)>,
    sources: Vec<PathBuf>,
}

const QUICK_DIRS: [(&str, &str, &str); 3] = [
    ("Домой", "", ic::HOUSE),
    ("Рабочий стол", "Desktop", ic::DESKTOP),
    ("Загрузки", "Downloads", ic::DOWNLOAD_SIMPLE),
];

/// Диски и доступность избранного: опрашиваются в фоне, чтобы спящий диск не подвешивал окно.
#[derive(Default)]
struct Volumes {
    drives: Arc<Mutex<Vec<Drive>>>,
    favorites_alive: Arc<Mutex<HashMap<PathBuf, bool>>>,
    busy: Arc<AtomicBool>,
    checked_at: Option<f64>,
}

impl Volumes {
    fn refresh(&mut self, ctx: &egui::Context, favorites: &[PathBuf]) {
        let now = ctx.input(|i| i.time);
        if self.checked_at.is_some_and(|t| now - t < 4.0) || self.busy.swap(true, Ordering::Relaxed) {
            return;
        }
        self.checked_at = Some(now);
        let (drives, alive, busy) = (self.drives.clone(), self.favorites_alive.clone(), self.busy.clone());
        let (favorites, ctx) = (favorites.to_vec(), ctx.clone());
        std::thread::spawn(move || {
            let list = list_drives();
            *drives.lock().unwrap() = list;
            let home = home_dir();
            let checked: HashMap<PathBuf, bool> = favorites
                .into_iter()
                .chain(QUICK_DIRS.iter().map(|(_, sub, _)| home.join(sub)))
                .map(|p| (p.is_dir(), p))
                .map(|(ok, p)| (p, ok))
                .collect();
            *alive.lock().unwrap() = checked;
            busy.store(false, Ordering::Relaxed);
            ctx.request_repaint();
        });
    }

    fn drives(&self) -> Vec<Drive> {
        self.drives.lock().unwrap().clone()
    }

    /// До первой проверки показываем только пользовательские закладки.
    fn favorite_alive(&self, p: &Path) -> Option<bool> {
        self.favorites_alive.lock().unwrap().get(p).copied()
    }
}

#[derive(Clone)]
enum PItem {
    Cmd(Cmd),
    Go(PathBuf),
    /// Подключиться к сохранённому серверу.
    Connect(u64),
}

struct Palette {
    query: String,
    selected: usize,
}

struct Toast {
    text: String,
    error: bool,
    at: f64,
}

pub struct StrelaApp {
    backup: crate::backup::Scheduler,
    panels: Panels,
    active: usize,
    jobs: JobManager,
    dialog: Option<Dialog>,
    dialog_fresh: bool,
    palette: Option<Palette>,
    palette_fresh: bool,
    toasts: Vec<Toast>,
    show_hidden: bool,
    was_focused: bool,
    frame: u64,
    screenshot: Option<PathBuf>,
    favorites: Vec<PathBuf>,
    /// Перетаскиваемая закладка (индекс в `favorites`).
    fav_drag: Option<usize>,
    split: f32,
    zoom: f32,
    view: theme::View,
    /// Отложенный показ системного меню: (панель, фон папки, Shift).
    shell_request: Option<(usize, bool, bool)>,
    /// Повторное обновление после команды оболочки (она может работать асинхронно).
    refresh_at: Option<f64>,
    theme_mode: ThemeMode,
    /// Быстрый просмотр: вместо неактивной панели — содержимое файла под курсором.
    quick_view: bool,
    preview: Preview,
    drag: Option<Drag>,
    volumes: Volumes,
    /// `--measure`: посчитать размеры папок, как только левая панель загрузится.
    measure_on_start: bool,
    robo_opts: RoboOptions,
    /// Последний выбор в окне «Упаковать».
    pack_format: archive::Format,
    pack_level: archive::Level,
    /// `--robocopy`: открыть диалог, как только загрузится левая панель.
    robo_on_start: bool,
    /// `--tools N`: открыть окно «Инструменты».
    tools_on_start: Option<usize>,
    /// `--sync`: открыть синхронизацию папок.
    sync_on_start: bool,
    /// `--disk-usage`: открыть анализ места.
    disk_on_start: bool,
    terminal_on_start: bool,
    /// Встроенные терминалы внизу левой и правой панели.
    terminals: [Option<Box<crate::terminal::Terminal>>; 2],
    /// Чей терминал сейчас получает клавиатуру.
    term_focus: Option<usize>,
    /// Доля высоты панели под терминалом (граница тянется мышью).
    term_frac: [f32; 2],
    /// «Анализ места»: пока открыт, занимает место панелей.
    disk: Option<Box<DiskView>>,
    /// `--disk-rings`: в анализе места сразу кольца.
    disk_rings: bool,
    /// Последние настройки синхронизации папок (на время работы программы).
    sync_opts: strela_core::dircmp::CmpOptions,
    sync_mode: strela_core::dircmp::Mode,
    ops: OpsSettings,
    sync_presets: sync_ui::SyncPresets,
    columns: crate::columns::Columns,
    hotkeys: crate::hotkeys::Hotkeys,
    workspaces: Workspaces,
    rename_rule: strela_core::rename::RenameRule,
    connections: Vec<Profile>,
    next_conn: u64,
    undo: UndoStack,
    /// Окно (для уведомлений Windows) и когда убрать значок уведомления.
    #[cfg_attr(not(windows), allow(dead_code))]
    hwnd: Option<isize>,
    notify_until: Option<f64>,
    /// Демонстрации для скриншотов CI — запускаются, когда загрузится левая панель.
    demo: Option<Options>,
    /// Встроенный редактор: пока он открыт, он занимает место панелей.
    editor: Option<Box<Editor>>,
    /// Редактор открыт кнопкой «Редактировать» из просмотра: он занимает место просмотра,
    /// а не обе панели.
    editor_in_panel: bool,
    editor_prefs: editor::Prefs,
    /// `--editor`: открыть файл с этим именем, как только загрузится левая панель.
    editor_on_start: Option<String>,
    editor_find: Option<String>,
}

fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" }))
}

/// Сколько ждём ответа от пути, прежде чем счесть его недоступным.
const PROBE: std::time::Duration = std::time::Duration::from_millis(1500);

/// Папка ли это. Зависший сетевой путь не вешает окно: он просто «недоступен».
pub(crate) fn dir_ok(p: &Path) -> bool {
    strela_core::guard::is_dir(p, PROBE).unwrap_or(false)
}

fn copy_affects(path: &Path, dest: &Path) -> bool {
    // Не обращаемся к диску из UI. При неоднозначном пути обновляем консервативно.
    if !path.is_absolute()
        || path
            .components()
            .chain(dest.components())
            .any(|c| c == std::path::Component::ParentDir)
    {
        return true;
    }
    #[cfg(windows)]
    let (path, dest) = (
        PathBuf::from(path.to_string_lossy().to_lowercase()),
        PathBuf::from(dest.to_string_lossy().to_lowercase()),
    );
    path.starts_with(&dest) || dest.starts_with(&path)
}

fn path_exists(p: &Path) -> bool {
    strela_core::guard::exists(p, PROBE).unwrap_or(false)
}

fn valid_dir(p: Option<PathBuf>) -> Option<PathBuf> {
    p.filter(|p| dir_ok(p))
}

impl StrelaApp {
    pub fn new(cc: &eframe::CreationContext<'_>, opts: Options) -> Self {
        theme::setup_fonts(&cc.egui_ctx);
        theme::apply(&cc.egui_ctx);
        let mut saved: Saved = cc
            .storage
            .and_then(|s| eframe::get_value(s, "strela"))
            .unwrap_or_default();
        if saved.hotkeys.validate().is_err() {
            saved.hotkeys = Default::default();
        }
        let home = home_dir();
        let args_given = (opts.left.is_some(), opts.right.is_some());
        let left = valid_dir(opts.left)
            .or_else(|| valid_dir(saved.left))
            .unwrap_or_else(|| home.clone());
        let right = valid_dir(opts.right)
            .or_else(|| valid_dir(saved.right))
            .unwrap_or_else(|| {
                let dl = home.join("Downloads");
                if dir_ok(&dl) {
                    dl
                } else {
                    home.clone()
                }
            });
        let ctx = cc.egui_ctx.clone();
        let repaint = cc.egui_ctx.clone();
        let show_hidden = saved.show_hidden;
        let mut zoom = if saved.zoom.is_finite() {
            saved.zoom.clamp(ZOOM_MIN, ZOOM_MAX)
        } else {
            1.0
        };
        if let Some(p) = opts.scale {
            zoom = (p / 100.0).clamp(ZOOM_MIN, ZOOM_MAX);
        }
        // Ctrl+= / Ctrl+− / Ctrl+0 обрабатываем сами: с подсказкой и сохранением.
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        cc.egui_ctx.set_zoom_factor(zoom);
        let split = if saved.split.is_finite() {
            saved.split.clamp(SPLIT_MIN, SPLIT_MAX)
        } else {
            0.5
        };
        let theme_mode = if opts.light { ThemeMode::Light } else { saved.theme };
        let mut view = saved.view.sane();
        view.compact |= opts.compact;
        saved.columns.apply(&cc.egui_ctx);
        if let Some(p) = opts.font {
            view.font = p / 100.0;
        }
        match opts.density.as_deref() {
            Some("compact") => view.density = theme::Density::Compact,
            Some("roomy") => view.density = theme::Density::Roomy,
            Some("normal") => view.density = theme::Density::Normal,
            _ => {}
        }
        let view = view.sane();
        theme::set_view(&cc.egui_ctx, view);
        theme::set_mode(&cc.egui_ctx, theme_mode);
        let side = |current: PathBuf, saved_tabs: Vec<PathBuf>, from_args: bool| {
            // Папки из командной строки важнее сохранённых вкладок.
            // Не опрашиваем диски неактивных вкладок, в том числе сетевые.
            let mut paths = if from_args { Vec::new() } else { saved_tabs };
            let cur = paths.iter().position(|p| *p == current).unwrap_or_else(|| {
                paths.push(current);
                paths.len() - 1
            });
            Side {
                tabs: paths
                    .into_iter()
                    .enumerate()
                    .map(|(i, p)| {
                        if i == cur {
                            Panel::new(&ctx, p, show_hidden)
                        } else {
                            Panel::new_lazy(p, show_hidden)
                        }
                    })
                    .collect(),
                cur,
            }
        };
        let mut sides = [
            side(left, saved.left_tabs, args_given.0),
            side(right, saved.right_tabs, args_given.1),
        ];
        if let Some(name) = &opts.select {
            sides[0].tabs[sides[0].cur].select_name(name);
        }
        if let Some(f) = &opts.filter {
            sides[1].tabs[sides[1].cur].set_filter(f.clone());
        }
        // Незавершённые задания и журнал — в папке данных; скриншоты CI их не трогают.
        let mut jobs = JobManager::new(move || repaint.request_repaint());
        if opts.screenshot.is_none() {
            if let Some(dir) = strela_core::journal::data_dir() {
                jobs = jobs.with_store(Store::new(dir));
            }
        }
        jobs.set_max_parallel(saved.ops.parallel_limit());
        let pending = jobs.store().map(Store::pending_result).transpose();
        let demo = Options {
            left: None,
            right: None,
            screenshot: None,
            palette: false,
            light: false,
            quick_view: false,
            select: None,
            filter: None,
            measure: false,
            robocopy: false,
            tools: None,
            sync: false,
            disk: false,
            terminal: false,
            disk_rings: false,
            demo_queue: opts.demo_queue,
            mass_rename: opts.mass_rename,
            settings: opts.settings,
            conflict: opts.conflict,
            delete_dialog: opts.delete_dialog,
            copy_dialog: opts.copy_dialog,
            start_dialog: opts.start_dialog,
            appearance: opts.appearance,
            editor: None,
            editor_find: None,
            connections: opts.connections,
            scale: None,
            font: None,
            density: None,
            compact: false,
        };
        let any_demo = demo.demo_queue
            || demo.mass_rename
            || demo.settings
            || demo.conflict
            || demo.delete_dialog
            || demo.copy_dialog
            || demo.start_dialog.is_some()
            || demo.appearance
            || demo.connections;
        let mut app = Self {
            panels: Panels { sides },
            measure_on_start: opts.measure,
            robo_opts: saved.robocopy.clone().unwrap_or_else(|| RoboOptions::preset("Копия")),
            robo_on_start: opts.robocopy,
            pack_format: archive::Format::Zip,
            pack_level: archive::Level::Normal,
            tools_on_start: opts.tools,
            sync_on_start: opts.sync,
            disk_on_start: opts.disk,
            terminal_on_start: opts.terminal,
            terminals: [None, None],
            term_focus: None,
            term_frac: [0.25; 2],
            disk: None,
            disk_rings: opts.disk_rings,
            sync_opts: Default::default(),
            sync_mode: Default::default(),
            active: if opts.select.is_some() || opts.measure {
                0
            } else {
                saved.active.min(1)
            },
            jobs,
            dialog: None,
            dialog_fresh: false,
            palette: opts.palette.then(|| Palette {
                query: String::new(),
                selected: 0,
            }),
            palette_fresh: opts.palette,
            toasts: Vec::new(),
            show_hidden,
            was_focused: true,
            frame: 0,
            screenshot: opts.screenshot,
            favorites: saved.favorites,
            fav_drag: None,
            split,
            zoom,
            view,
            shell_request: None,
            refresh_at: None,
            theme_mode,
            quick_view: opts.quick_view,
            preview: Preview::default(),
            drag: None,
            volumes: Volumes::default(),
            ops: saved.ops.clone(),
            sync_presets: saved.sync_presets,
            backup: Default::default(),
            columns: saved.columns,
            hotkeys: saved.hotkeys,
            workspaces: saved.workspaces,
            rename_rule: saved.rename_rule.clone(),
            connections: saved.connections.clone(),
            next_conn: saved
                .next_conn
                .max(saved.connections.iter().map(|p| p.id + 1).max().unwrap_or(1)),
            undo: UndoStack::default(),
            hwnd: None,
            notify_until: None,
            demo: any_demo.then_some(demo),
            editor: None,
            editor_in_panel: false,
            editor_prefs: editor::Prefs {
                wrap: saved.editor_wrap,
                tab_char: saved.editor_tab_char,
            },
            editor_on_start: opts.editor,
            editor_find: opts.editor_find,
        };
        match pending {
            Ok(Some(list)) if !list.is_empty() => app.open_dialog(Dialog::Resume(list)),
            Err(e) => app.toast(
                &cc.egui_ctx,
                format!("Не удалось прочитать незавершённые задания: {e}"),
                true,
            ),
            _ => {}
        }
        if app.screenshot.is_none() {
            if let Some(report) = strela_core::journal::data_dir().and_then(|d| crate::crash::take_report(&d)) {
                let ctx = cc.egui_ctx.clone();
                app.toast(
                    &ctx,
                    format!(
                        "Прошлый запуск завершился сбоем. Вкладки восстановлены. Отчёт: {}",
                        report.display()
                    ),
                    true,
                );
            }
        }
        app
    }

    fn toast(&mut self, ctx: &egui::Context, text: impl Into<String>, error: bool) {
        self.toasts.push(Toast {
            text: text.into(),
            error,
            at: ctx.input(|i| i.time),
        });
    }

    fn other(&self) -> usize {
        1 - self.active
    }

    fn open_dialog(&mut self, d: Dialog) {
        self.dialog = Some(d);
        self.dialog_fresh = true;
    }

    fn open_palette(&mut self) {
        self.palette = Some(Palette {
            query: String::new(),
            selected: 0,
        });
        self.palette_fresh = true;
    }

    // ---------- команды ----------

    /// Команды, которым нужна папка на диске: на сервере они недоступны.
    fn needs_local(cmd: Cmd) -> bool {
        matches!(
            cmd,
            Cmd::Robocopy
                | Cmd::Tools
                | Cmd::Duplicates
                | Cmd::DiskUsage
                | Cmd::MassRename
                | Cmd::Undo
                | Cmd::Explorer
                | Cmd::Terminal
                | Cmd::ExternalTerminal
                | Cmd::Favorite
                | Cmd::MarkMeasure
                | Cmd::MeasureAll
                | Cmd::Search
                | Cmd::NewFile
                | Cmd::CopyPath
        )
    }

    /// Кнопка «cmd» / Ctrl+`: открыть или закрыть терминал внизу панели `k`.
    fn toggle_terminal(&mut self, ctx: &egui::Context, k: usize) {
        if self.terminals[k].is_some() {
            if self.term_focus == Some(k) {
                self.terminals[k] = None;
                self.term_focus = None;
            } else {
                // Открыт, но клавиатура у панели — сначала перевести фокус в терминал.
                self.term_focus = Some(k);
            }
            return;
        }
        let dir = self.panels[k].path.clone();
        let repaint = ctx.clone();
        match crate::terminal::Terminal::spawn(&dir, move || repaint.request_repaint()) {
            Ok(t) => {
                self.terminals[k] = Some(Box::new(t));
                self.term_focus = Some(k);
                self.active = k;
            }
            Err(e) => self.toast(ctx, format!("Терминал: {e}"), true),
        }
    }

    /// F5/F6, когда одна из панелей — сервер.
    fn remote_transfer(&mut self, ctx: &egui::Context, delete_source: bool) {
        let (a, o) = (self.active, self.other());
        match (self.panels[a].remote.clone(), self.panels[o].remote.clone()) {
            (Some(_), Some(_)) => {
                self.toast(
                    ctx,
                    "Между двумя серверами не копируем: сначала скачайте файлы на диск",
                    true,
                );
            }
            (None, Some(dst)) => {
                let sources = self.panels[a].targets();
                if sources.is_empty() {
                    return;
                }
                let n = sources.len();
                remote::transfer::start_upload(
                    &mut self.jobs,
                    dst.pool,
                    sources,
                    dst.rpath,
                    self.ops.options(),
                    delete_source,
                );
                self.toast(
                    ctx,
                    format!("Загрузка на сервер: {n} шт. — ход в полосе заданий"),
                    false,
                );
            }
            (Some(src), None) => {
                let items = self.panels[a].remote_items();
                if items.is_empty() {
                    return;
                }
                let dest = self.panels[o].path.clone();
                if !dir_ok(&dest) {
                    self.toast(
                        ctx,
                        format!("Папка не найдена или не отвечает: {}", dest.display()),
                        true,
                    );
                    return;
                }
                let n = items.len();
                remote::transfer::start_download(
                    &mut self.jobs,
                    src.pool,
                    items,
                    dest,
                    self.ops.options(),
                    delete_source,
                );
                self.toast(
                    ctx,
                    format!("Скачивание с сервера: {n} шт. — ход в полосе заданий"),
                    false,
                );
            }
            (None, None) => {}
        }
    }

    /// F5 из архива: распаковать выделенное в папку другой панели.
    fn archive_transfer(&mut self, ctx: &egui::Context, cmd: Cmd) {
        let (a, o) = (self.active, self.other());
        if self.panels[o].is_archive() {
            self.toast(ctx, "В открытый архив не пишем: упакуйте файлы заново (Alt+F5)", true);
            return;
        }
        if !self.panels[a].is_archive() {
            return;
        }
        if cmd == Cmd::Move {
            self.toast(ctx, "Архив открыт только для чтения: распакуйте копию (F5)", true);
            return;
        }
        if self.panels[o].is_remote() {
            self.toast(ctx, "Сначала распакуйте на диск, потом загружайте на сервер", true);
            return;
        }
        let Some((arc, base, items)) = self.panels[a].archive_selection() else {
            return;
        };
        if items.is_empty() {
            return;
        }
        let dest = self.panels[o].path.clone();
        if !dir_ok(&dest) {
            self.toast(
                ctx,
                format!("Папка не найдена или не отвечает: {}", dest.display()),
                true,
            );
            return;
        }
        let n = items.len();
        archive::start_extract(&mut self.jobs, arc, base, items, dest, self.ops.options());
        self.panels[a].clear_marks();
        self.toast(ctx, format!("Распаковка: {n} шт. — ход в полосе заданий"), false);
    }

    /// Alt+F9: распаковать выделенные архивы целиком в папку другой панели.
    fn archive_dialog(&mut self, ctx: &egui::Context, mode: ArchiveMode) {
        let (a, o) = (self.active, self.other());
        if self.panels[a].is_archive() {
            return self.archive_transfer(ctx, Cmd::Copy);
        }
        let sources = self.panels[a].targets();
        if sources.is_empty() {
            self.toast(ctx, "Выберите файлы", true);
            return;
        }
        let dir = if self.panels[o].is_virtual() {
            self.panels[a].path.clone()
        } else {
            self.panels[o].path.clone()
        };
        let mut format = self.pack_format;
        if format.single() && (sources.len() != 1 || sources[0].is_dir()) {
            format = archive::Format::Zip
        }
        let stem = if sources.len() == 1 {
            let p = &sources[0];
            if p.is_dir() || format.single() {
                p.file_name()
            } else {
                p.file_stem()
            }
        } else {
            self.panels[a].path.file_name()
        }
        .unwrap_or_default()
        .to_string_lossy();
        let stem = if stem.is_empty() { "архив" } else { &stem };
        let name = format!("{stem}.{}", format.ext());
        self.open_dialog(Dialog::Pack {
            mode,
            sources,
            dir,
            name,
            format,
            level: self.pack_level,
            password: String::new(),
            update: false,
        });
    }

    fn run(&mut self, ctx: &egui::Context, cmd: Cmd) {
        let a = self.active;
        if self.panels[a].is_archive() {
            if matches!(
                cmd,
                Cmd::Edit | Cmd::Trash | Cmd::Delete | Cmd::Rename | Cmd::MkDir | Cmd::NewFile | Cmd::Pack
            ) || Self::needs_local(cmd)
            {
                let msg = if cmd == Cmd::Edit {
                    "Файл в архиве: распакуйте его (F5), потом редактируйте"
                } else {
                    "Архив открыт только для чтения: распакуйте нужное (F5)"
                };
                self.toast(ctx, msg, true);
                return;
            }
            if cmd == Cmd::Disconnect {
                self.panels[a].leave_archive(ctx);
                return;
            }
        }
        if matches!(cmd, Cmd::Copy | Cmd::Move)
            && (self.panels[a].is_archive() || self.panels[self.other()].is_archive())
        {
            self.archive_transfer(ctx, cmd);
            return;
        }
        if matches!(cmd, Cmd::Pack | Cmd::Unpack) && self.panels[a].is_remote() {
            self.toast(ctx, "Сначала скачайте файлы (F5) для работы с архивами", true);
            return;
        }
        if cmd == Cmd::Edit && self.panels[a].is_remote() {
            self.toast(ctx, "Скачайте файл (F5), потом редактируйте", true);
            return;
        }
        if self.panels[a].is_remote() && Self::needs_local(cmd) {
            self.toast(ctx, "Эта команда работает только с папками на диске", true);
            return;
        }
        if matches!(cmd, Cmd::Copy | Cmd::Move) && (self.panels[a].is_remote() || self.panels[self.other()].is_remote())
        {
            self.remote_transfer(ctx, cmd == Cmd::Move);
            return;
        }
        match cmd {
            Cmd::Open => {
                if let Err(e) = self.panels[a].open_cursor(ctx) {
                    self.toast(ctx, e, true);
                }
            }
            Cmd::Up => self.panels[a].up(ctx),
            Cmd::Back => self.panels[a].back(ctx),
            Cmd::Forward => self.panels[a].forward(ctx),
            Cmd::Home => self.panels[a].go_local(ctx, home_dir(), None),
            Cmd::Copy | Cmd::Move => {
                let sources = self.panels[a].targets();
                if sources.is_empty() {
                    return;
                }
                let kind = if cmd == Cmd::Copy { JobKind::Copy } else { JobKind::Move };
                let dest = self.panels[self.other()].path.display().to_string();
                self.open_transfer(ctx, sources, dest, kind, Some(a));
            }
            Cmd::DiskUsage => {
                let root = self.panels[a].cur();
                let mut d = DiskView::new(ctx, root);
                d.rings = self.disk_rings;
                self.disk = Some(Box::new(d));
                self.editor_in_panel = false;
            }
            Cmd::SyncDirs => {
                if self.panels[0].is_virtual() || self.panels[1].is_virtual() {
                    self.toast(
                        ctx,
                        "Синхронизация — только для папок на дисках, не на сервере и не в архиве",
                        true,
                    );
                    return;
                }
                let (l, r) = (self.panels[0].path.clone(), self.panels[1].path.clone());
                let mut d = SyncDialog::new(l, r, self.sync_opts.clone(), self.sync_mode);
                d.start(ctx);
                self.open_dialog(Dialog::Sync(Box::new(d)));
            }
            Cmd::Robocopy => {
                let sources = self.panels[a].targets();
                let src_dir = self.panels[a].path.clone();
                let dest = self.panels[self.other()].path.display().to_string();
                let d = RoboDialog::new(sources, src_dir, dest, self.robo_opts.clone());
                self.open_dialog(Dialog::Robocopy(Box::new(d)));
            }
            Cmd::Trash | Cmd::Delete => {
                let sources = self.panels[a].targets();
                let remote = self.panels[a].is_remote();
                if !sources.is_empty() {
                    self.open_dialog(Dialog::Remove {
                        sources,
                        // На сервере корзины нет: удаление всегда насовсем.
                        permanent: cmd == Cmd::Delete || remote,
                        wipe: self.ops.delete == DeleteMode::Wipe && !remote,
                        passes: self.ops.copy.wipe_passes,
                        remote: self.panels[a]
                            .remote
                            .as_ref()
                            .map(|r| (r.title.clone(), r.rpath.clone())),
                        show_paths: false,
                    });
                }
            }
            Cmd::Rename => {
                if let Some(e) = self.panels[a].cursor_entry().filter(|e| e.name != "..") {
                    let d = Dialog::Rename {
                        path: e.path.clone(),
                        name: e.name.clone(),
                    };
                    self.open_dialog(d);
                }
            }
            Cmd::MkDir => {
                let dir = self.panels[a].cur();
                self.open_dialog(Dialog::MkDir {
                    dir,
                    name: String::new(),
                });
            }
            Cmd::Refresh => {
                for p in self.panels.all_mut() {
                    // Явное обновление сбрасывает и посчитанные размеры: они могли устареть.
                    p.forget_sizes();
                }
                self.reload_all(ctx);
            }
            Cmd::ToggleHidden => {
                self.show_hidden = !self.show_hidden;
                for p in self.panels.all_mut() {
                    p.show_hidden = self.show_hidden;
                }
                self.reload_all(ctx);
                let t = if self.show_hidden {
                    "Скрытые файлы показаны"
                } else {
                    "Скрытые файлы спрятаны"
                };
                self.toast(ctx, t, false);
            }
            Cmd::SwitchPanel => self.active = self.other(),
            Cmd::SwapPanels => {
                self.panels.sides.swap(0, 1);
                self.active = self.other();
            }
            Cmd::SamePath => {
                let p = self.panels[a].path.clone();
                let o = self.other();
                self.panels[o].go_local(ctx, p, None);
            }
            Cmd::Filter => self.panels[a].open_filter(),
            Cmd::EditPath => self.panels[a].open_path_edit(),
            Cmd::SelectAll => self.panels[a].select_all(),
            Cmd::InvertSelection => self.panels[a].invert_selection(),
            Cmd::ClearSelection => self.panels[a].clear_marks(),
            Cmd::SortName => self.panels[a].resort(SortKey::Name),
            Cmd::SortExt => self.panels[a].resort(SortKey::Ext),
            Cmd::SortSize => self.panels[a].resort(SortKey::Size),
            Cmd::SortTime => self.panels[a].resort(SortKey::Modified),
            Cmd::CopyPath => {
                let t: Vec<String> = self.panels[a]
                    .targets()
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect();
                let text = if t.is_empty() {
                    self.panels[a].path.display().to_string()
                } else {
                    t.join("\r\n")
                };
                ctx.copy_text(text);
                self.toast(ctx, "Путь скопирован", false);
            }
            Cmd::Explorer => {
                let target = self.panels[a]
                    .cursor_entry()
                    .filter(|e| e.name != "..")
                    .map(|e| e.path.clone());
                if let Err(e) = open_in_explorer(&self.panels[a].path, target.as_deref()) {
                    self.toast(ctx, format!("Проводник: {e}"), true);
                }
            }
            Cmd::Terminal => self.toggle_terminal(ctx, a),
            Cmd::ExternalTerminal => {
                if let Err(e) = open_terminal(&self.panels[a].path) {
                    self.toast(ctx, format!("Терминал: {e}"), true);
                }
            }
            Cmd::Palette => self.open_palette(),
            Cmd::Shortcuts => self.open_dialog(Dialog::Shortcuts),
            Cmd::Favorite => {
                let p = self.panels[a].path.clone();
                self.toggle_favorite(ctx, p);
            }
            Cmd::ZoomIn => self.set_zoom(ctx, self.zoom + 0.1),
            Cmd::ZoomOut => self.set_zoom(ctx, self.zoom - 0.1),
            Cmd::ZoomReset => self.set_zoom(ctx, 1.0),
            Cmd::MarkMeasure => self.panels[a].mark_and_measure(ctx),
            Cmd::MeasureAll => self.panels[a].measure_all(ctx),
            Cmd::QuickView => {
                self.quick_view = !self.quick_view;
                if !self.quick_view {
                    self.preview.clear();
                }
            }
            Cmd::Duplicates => {
                let root = self.panels[a].path.clone();
                self.open_dialog(Dialog::Duplicates(Box::new(crate::duplicates::DuplicateDialog::new(
                    root, ctx,
                ))));
            }
            Cmd::Customization => self.open_dialog(Dialog::Customization {
                columns: self.columns.clone(),
                hotkeys: self.hotkeys.clone(),
                keys_tab: false,
            }),
            Cmd::Backup => self.open_dialog(Dialog::Backup(None)),
            Cmd::Workspaces => self.open_dialog(Dialog::Workspaces),
            Cmd::Edit => self.edit_cursor(ctx),
            Cmd::Search => {
                let root = self.panels[a].path.clone();
                self.open_dialog(Dialog::Search {
                    root,
                    query: String::new(),
                    started: String::new(),
                    search: None,
                    selected: 0,
                });
            }
            Cmd::NewFile => {
                let dir = self.panels[a].path.clone();
                self.open_dialog(Dialog::NewFile {
                    dir,
                    name: String::new(),
                });
            }
            Cmd::NewTab => {
                let p = self.panels[a].path.clone();
                self.new_tab(ctx, a, p);
            }
            Cmd::CloseTab => {
                let cur = self.panels.sides[a].cur;
                self.close_tab(a, cur);
            }
            Cmd::NextTab => {
                let s = &mut self.panels.sides[a];
                s.cur = (s.cur + 1) % s.tabs.len();
            }
            Cmd::Undo => self.undo_last(ctx),
            Cmd::MassRename => {
                let targets: Vec<PathBuf> = self.panels[a]
                    .targets()
                    .into_iter()
                    .filter(|p| p.file_name().is_some())
                    .collect();
                if targets.is_empty() {
                    self.toast(ctx, "Отметьте файлы для переименования", true);
                } else {
                    let d = RenameDialog::new(targets, self.rename_rule.clone());
                    self.open_dialog(Dialog::MassRename(Box::new(d)));
                }
            }
            Cmd::OpsSettings => {
                let s = Box::new(self.ops.clone());
                self.open_dialog(Dialog::Settings(s));
            }
            Cmd::Appearance => {
                let orig = self.appearance();
                self.open_dialog(Dialog::Appearance { look: orig });
            }
            Cmd::Connections => {
                let cur = self.panels[a]
                    .remote
                    .as_ref()
                    .and_then(|r| self.connections.iter().find(|p| p.title() == r.title).map(|p| p.id));
                let d = ConnDialog::new(&self.connections, cur);
                self.open_dialog(Dialog::Connections(Box::new(d)));
            }
            Cmd::Disconnect => {
                if self.panels[a].is_remote() {
                    self.panels[a].leave_remote(ctx);
                } else {
                    self.toast(ctx, "Сервер в этой панели не открыт", false);
                }
            }
            Cmd::Tools => {
                let sel = self.panels[a].targets();
                let dir = self.panels[a].path.clone();
                let other = self.panels[self.other()].path.clone();
                self.open_dialog(Dialog::Tools(Box::new(ToolsDialog::new(sel, dir, other))));
            }
            Cmd::Pack => self.archive_dialog(ctx, ArchiveMode::Pack),
            Cmd::Unpack => self.archive_dialog(ctx, ArchiveMode::Unpack),
            Cmd::Journal => {
                let lines = self.jobs.store().map(|s| s.log_tail(1000)).unwrap_or_default();
                self.open_dialog(Dialog::Journal(ops_ui::JournalView::new(lines)));
            }
            Cmd::Theme => {
                self.theme_mode = self.theme_mode.next();
                theme::set_mode(ctx, self.theme_mode);
                self.toast(ctx, format!("Тема: {}", self.theme_mode.title()), false);
            }
        }
    }

    /// F4: открыть файл под курсором во встроенном редакторе.
    fn edit_cursor(&mut self, ctx: &egui::Context) {
        let Some(e) = self.panels[self.active]
            .cursor_entry()
            .filter(|e| e.name != "..")
            .cloned()
        else {
            self.toast(ctx, "Выберите файл для редактирования", true);
            return;
        };
        if e.is_dir {
            self.toast(ctx, "Это папка: редактировать можно только файлы", true);
            return;
        }
        self.edit_file(ctx, &e.path);
    }

    fn edit_file(&mut self, ctx: &egui::Context, path: &Path) {
        let prefs = self.editor_prefs;
        let ed = self.editor.get_or_insert_with(|| Box::new(Editor::new(prefs)));
        let r = ed.open(path);
        let empty = ed.is_empty();
        if let Err(e) = r {
            if empty {
                self.editor = None;
            }
            self.toast(ctx, e, true);
        }
    }

    /// Демонстрации для скриншотов CI: запускаются, когда загрузится левая панель.
    fn demo_step(&mut self, ctx: &egui::Context) {
        if self.demo.is_none() || self.panels[0].is_loading() || self.panels[1].is_loading() {
            return;
        }
        let d = self.demo.take().unwrap();
        if let Some(cmd) = d.start_dialog {
            self.active = 0;
            self.run(ctx, cmd);
            return;
        }
        let left = self.panels[0].path.clone();
        let right = self.panels[1].path.clone();
        let mut files: Vec<PathBuf> = std::fs::read_dir(&left)
            .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect())
            .unwrap_or_default();
        files.sort();
        if d.demo_queue {
            // Три задания: идёт (с лимитом), на паузе и в очереди.
            let mut slow = self.ops.options();
            slow.speed_limit = 4 << 20;
            let tmp = std::env::temp_dir().join("strela-demo-queue");
            let _ = std::fs::remove_dir_all(&tmp);
            let _ = std::fs::create_dir_all(tmp.join("Архив"));
            let _ = std::fs::create_dir_all(tmp.join("Флешка"));
            self.jobs.start_spec(JobSpec::new(
                JobKind::Copy,
                files.clone(),
                Some(tmp.join("Архив")),
                slow.clone(),
            ));
            let id = self.jobs.start_spec(JobSpec::new(
                JobKind::Copy,
                files.clone(),
                Some(tmp.join("Флешка")),
                slow.clone(),
            ));
            let mut verify = slow;
            verify.verify = true;
            self.jobs
                .start_spec(JobSpec::new(JobKind::Copy, files.clone(), Some(tmp.clone()), verify));
            self.jobs.set_paused(id, true);
        }
        if d.mass_rename {
            self.panels[0].select_all();
            let rule = strela_core::rename::RenameRule {
                mask: "Проект [C] — [N].[E]".into(),
                case: strela_core::rename::Case::Lower,
                width: 2,
                ..Default::default()
            };
            let paths: Vec<PathBuf> = files;
            self.open_dialog(Dialog::MassRename(Box::new(RenameDialog::new(paths, rule))));
        }
        if d.settings {
            self.run(ctx, Cmd::OpsSettings);
        }
        if d.appearance {
            self.run(ctx, Cmd::Appearance);
        }
        if d.connections {
            let mk = |id, name: &str, protocol: remote::Protocol, host: &str, user: &str| Profile {
                id,
                name: name.into(),
                protocol,
                host: host.into(),
                port: protocol.default_port(),
                user: user.into(),
                host_key: if protocol == remote::Protocol::Sftp {
                    "SHA256:dGhpcyBpcyBhIGRlbW8ga2V5IGZpbmdlcnByaW50IDAx".into()
                } else {
                    String::new()
                },
                ..Profile::default()
            };
            self.connections = vec![
                mk(1, "Сайт компании", remote::Protocol::Sftp, "web.example.com", "deploy"),
                mk(2, "NAS дома", remote::Protocol::Ftps, "192.168.1.20", "mike"),
                mk(3, "Старый хостинг", remote::Protocol::Ftp, "ftp.example.org", "mike"),
            ];
            self.next_conn = 4;
            let d = ConnDialog::new(&self.connections, Some(1)).demo();
            self.open_dialog(Dialog::Connections(Box::new(d)));
        }
        if d.copy_dialog {
            self.active = 0;
            self.run(ctx, Cmd::Copy);
        }
        if d.delete_dialog {
            self.active = 0;
            self.run(ctx, Cmd::Delete);
        }
        if d.conflict {
            // Копия файла под курсором туда, где он уже есть, — с вопросом.
            if let Some(e) = self.panels[0].cursor_entry().filter(|e| e.name != "..") {
                let mut o = self.ops.options();
                o.conflict = Conflict::Ask;
                self.jobs
                    .start_spec(JobSpec::new(JobKind::Copy, vec![e.path.clone()], Some(right), o));
            }
        }
    }

    /// Перечитать все панели (после переименования, отмены и т. п.).
    fn reload_all(&mut self, ctx: &egui::Context) {
        self.panels.refresh(ctx, |_| true);
    }

    /// Ctrl+Z: откатить последнее действие.
    fn undo_last(&mut self, ctx: &egui::Context) {
        let Some(e) = self.undo.pop() else {
            self.toast(ctx, "Отменять нечего", false);
            return;
        };
        if matches!(e.op, UndoOp::Copy(_) | UndoOp::Move(_)) {
            match self.jobs.undo_transfer(e, self.ops.options()) {
                Ok(_) => self.toast(ctx, "Проверяю файлы и отменяю операцию…", false),
                Err(err) => self.toast(ctx, err.to_string(), true),
            }
            return;
        }
        let res: Result<String, String> = match e.op {
            UndoOp::Rename(pairs) => strela_core::undo::undo_rename(&pairs).map(|_| "Имена возвращены".into()),
            UndoOp::Move(_) | UndoOp::Copy(_) => unreachable!(),
            UndoOp::Trash(paths) => {
                strela_core::undo::restore_from_trash(&paths).map(|n| format!("Восстановлено из корзины: {n}"))
            }
            UndoOp::Create(path) => trash::delete(&path)
                .map(|_| "Созданное — в корзину".into())
                .map_err(|e| e.to_string()),
        };
        match res {
            Ok(t) => self.toast(ctx, format!("Отменено: {} · {t}", e.title), false),
            Err(err) => self.toast(ctx, format!("Не удалось отменить «{}»: {err}", e.title), true),
        }
        self.reload_all(ctx);
    }

    fn new_tab(&mut self, ctx: &egui::Context, k: usize, path: PathBuf) {
        let panel = Panel::new(ctx, path, self.show_hidden);
        let s = &mut self.panels.sides[k];
        s.tabs.insert(s.cur + 1, panel);
        s.cur += 1;
    }

    /// Последняя вкладка стороны не закрывается.
    fn close_tab(&mut self, k: usize, idx: usize) {
        let s = &mut self.panels.sides[k];
        if s.tabs.len() > 1 && idx < s.tabs.len() {
            s.tabs.remove(idx);
            if s.cur > idx || s.cur >= s.tabs.len() {
                s.cur -= 1;
            }
        }
    }

    fn toggle_favorite(&mut self, ctx: &egui::Context, p: PathBuf) {
        let name = folder_name(&p);
        if let Some(i) = self.favorites.iter().position(|f| *f == p) {
            self.favorites.remove(i);
            self.toast(ctx, format!("«{name}» убрана из избранного"), false);
        } else {
            self.favorites.push(p);
            self.toast(
                ctx,
                format!("«{name}» в избранном · Ctrl+{}", self.favorites.len().min(9)),
                false,
            );
        }
    }

    /// Шаг с клавиатуры: ровные 10 %.
    fn set_zoom(&mut self, ctx: &egui::Context, z: f32) {
        self.apply_zoom(ctx, (z * 10.0).round() / 10.0);
    }

    /// Масштаб без подсказки — для окна «Внешний вид», где он и так виден.
    fn appearance(&self) -> theme::Appearance {
        theme::Appearance {
            zoom: self.zoom,
            view: self.view,
            mode: self.theme_mode,
            show_type: self.columns.show_type,
        }
    }

    fn apply_appearance(&mut self, ctx: &egui::Context, look: theme::Appearance) {
        if (look.zoom - self.zoom).abs() > 0.001 {
            self.apply_zoom_quiet(ctx, look.zoom);
        }
        if look.view != self.view {
            self.view = look.view.sane();
            theme::set_view(ctx, self.view);
        }
        if look.mode != self.theme_mode {
            self.theme_mode = look.mode;
            theme::set_mode(ctx, look.mode);
        }
        if look.show_type != self.columns.show_type {
            self.columns.show_type = look.show_type;
            self.columns.apply(ctx);
        }
    }

    fn apply_zoom_quiet(&mut self, ctx: &egui::Context, z: f32) {
        self.zoom = z.clamp(ZOOM_MIN, ZOOM_MAX);
        ctx.set_zoom_factor(self.zoom);
    }

    fn apply_zoom(&mut self, ctx: &egui::Context, z: f32) {
        let z = z.clamp(ZOOM_MIN, ZOOM_MAX);
        if (z - self.zoom).abs() < 0.001 {
            return;
        }
        self.apply_zoom_quiet(ctx, z);
        let now = ctx.input(|i| i.time);
        // Одна подсказка на серию нажатий: обновляем текст последней.
        let text = format!("Масштаб {:.0}%  ·  Ctrl+0 — сбросить", z * 100.0);
        match self.toasts.iter_mut().find(|t| t.text.starts_with("Масштаб ")) {
            Some(t) => {
                t.text = text;
                t.at = now;
            }
            None => self.toast(ctx, text, false),
        }
    }

    /// Показать системное меню Проводника и выполнить выбранное.
    #[cfg(windows)]
    fn shell_menu(&mut self, ctx: &egui::Context, frame: &eframe::Frame, k: usize, background: bool, extended: bool) {
        use crate::shell_menu::{show, Choice, Target};
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Some(hwnd) = frame.window_handle().ok().and_then(|h| match h.as_raw() {
            RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
            _ => None,
        }) else {
            return;
        };
        let dir = self.panels[k].path.clone();
        let targets = if background {
            Vec::new()
        } else {
            self.panels[k].targets()
        };
        let background = background || targets.is_empty();
        let fav = self.favorites.contains(&dir);
        // Свои пункты сверху: id → команда.
        let mut own: Vec<crate::shell_menu::OwnItem> = Vec::new();
        let item = |id: u32, text: &str| Some((id, text.to_string()));
        if background {
            own.push(item(1, "Новая папка\tF7"));
            own.push(item(2, "Терминал здесь\tCtrl+`"));
            own.push(item(
                3,
                if fav {
                    "Убрать папку из избранного\tCtrl+B"
                } else {
                    "Добавить папку в избранное\tCtrl+B"
                },
            ));
            own.push(item(4, "Вставить путь в другую панель\tCtrl+E"));
        } else {
            own.push(item(10, "Копировать в другую панель\tF5"));
            own.push(item(11, "Переместить в другую панель\tF6"));
            own.push(item(12, "Переименовать\tF2"));
            own.push(item(13, "Копировать путь\tCtrl+Shift+C"));
            if targets.len() == 1 && dir_ok(&targets[0]) {
                let in_fav = self.favorites.contains(&targets[0]);
                own.push(item(
                    14,
                    if in_fav {
                        "Убрать из избранного"
                    } else {
                        "Добавить в избранное"
                    },
                ));
            }
        }
        let target = if background {
            Target::Background(&dir)
        } else {
            Target::Items(&targets)
        };
        match show(hwnd, target, &own, extended) {
            Ok(Choice::None) => {}
            Ok(Choice::Own(id)) => match id {
                1 => self.run(ctx, Cmd::MkDir),
                2 => self.run(ctx, Cmd::Terminal),
                3 => self.toggle_favorite(ctx, dir),
                4 => self.run(ctx, Cmd::SamePath),
                10 => self.run(ctx, Cmd::Copy),
                11 => self.run(ctx, Cmd::Move),
                12 => self.run(ctx, Cmd::Rename),
                13 => self.run(ctx, Cmd::CopyPath),
                14 => self.toggle_favorite(ctx, targets[0].clone()),
                _ => {}
            },
            Ok(Choice::Shell) => {
                self.reload_all(ctx);
                self.refresh_at = Some(ctx.input(|i| i.time) + 1.5);
                ctx.request_repaint_after(std::time::Duration::from_millis(1600));
            }
            Err(e) => self.toast(ctx, format!("Меню Проводника: {e}"), true),
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        // Глобальные сочетания работают, даже когда фокус в поле фильтра/пути.
        let text_focus = ctx.text_edit_focused();
        let mut fired = Vec::new();
        ctx.input_mut(|i| {
            // В Windows egui-winit преобразует Shift+Delete в Cut. Ctrl+X остаётся в буфере обмена.
            #[cfg(windows)]
            if !text_focus
                && i.modifiers.matches_exact(Modifiers::SHIFT)
                && i.events.iter().any(|e| matches!(e, egui::Event::Cut))
            {
                if let Some((_, _, cmd)) = self
                    .hotkeys
                    .bindings()
                    .find(|(m, k, _)| *m == Modifiers::SHIFT && *k == Key::Delete)
                {
                    fired.push(cmd);
                    i.events.retain(|e| !matches!(e, egui::Event::Cut));
                }
            }
            // Сопоставляем модификаторы точно, независимо от порядка строк в настройках.
            i.events.retain(|event| {
                let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = event
                else {
                    return true;
                };
                let Some((_, _, cmd)) = self
                    .hotkeys
                    .bindings()
                    .find(|(m, k, _)| k == key && modifiers.matches_exact(*m))
                else {
                    return true;
                };
                if text_focus
                    && !matches!(
                        cmd,
                        Cmd::Palette | Cmd::Filter | Cmd::EditPath | Cmd::ZoomIn | Cmd::ZoomOut | Cmd::ZoomReset
                    )
                {
                    return true;
                }
                if !fired.contains(&cmd) {
                    fired.push(cmd);
                }
                false
            });
        });
        for c in fired {
            self.run(ctx, c);
        }
        // Ctrl+1…9 — переход к избранному.
        const DIGITS: [Key; 9] = [
            Key::Num1,
            Key::Num2,
            Key::Num3,
            Key::Num4,
            Key::Num5,
            Key::Num6,
            Key::Num7,
            Key::Num8,
            Key::Num9,
        ];
        let jump = ctx.input_mut(|i| DIGITS.iter().position(|k| i.consume_key(Modifiers::COMMAND, *k)));
        if let Some(n) = jump {
            if let Some(p) = self.favorites.get(n).cloned() {
                let a = self.active;
                self.panels[a].go_local(ctx, p, None);
            }
        }
        if !ctx.text_edit_focused() {
            let a = self.active;
            // Страница — сколько строк помещается в списке (без шапки и подвала панели).
            let page = ((self.panels[a].rect.height() - 100.0) / theme::row_h()).max(1.0) as usize;
            if let Some(c) = self.panels[a].handle_keys(ctx, page) {
                self.run(ctx, c);
            }
        }
    }

    // ---------- отрисовка ----------

    fn drive_buttons(&mut self, ui: &mut Ui) {
        // Диски.
        for d in self.volumes.drives() {
            let a = self.active;
            let current = !self.panels[a].is_remote() && self.panels[a].path.starts_with(&d.root);
            let tc = if current { theme::text() } else { theme::text_dim() };
            let text = theme::icon_job(ic::HARD_DRIVE, &d.label, 12.5, theme::text_dim(), tc);
            let mut b = egui::Button::new(text).min_size(egui::vec2(0.0, 26.0));
            b = if current {
                b.fill(theme::surface_3())
            } else {
                b.fill(theme::surface())
            };
            let mut r = ui.add(b);
            if let (Some(f), Some(t)) = (d.free, d.total) {
                // Заполненность диска — тонкой полоской по нижнему краю кнопки.
                let used = (1.0 - f as f32 / t.max(1) as f32).clamp(0.0, 1.0);
                let track = egui::Rect::from_min_max(
                    egui::pos2(r.rect.left() + 8.0, r.rect.bottom() - 4.0),
                    egui::pos2(r.rect.right() - 8.0, r.rect.bottom() - 2.0),
                );
                let mut fill = track;
                fill.set_width(track.width() * used);
                ui.painter().rect_filled(track, 1.0, theme::surface_3());
                let color = if used > 0.9 { theme::danger() } else { theme::accent() };
                ui.painter().rect_filled(fill, 1.0, color);
                r = r.on_hover_text(format!("Свободно {} из {}", format_size(f), format_size(t)));
            }
            if r.clicked() {
                self.panels[a].go_local(ui.ctx(), d.root.clone(), None);
            }
        }
    }

    fn compact_chrome(&self, ui: &Ui) -> bool {
        self.view.compact || ui.ctx().content_rect().width() < theme::fs(880.0).max(880.)
    }

    fn top_bar(&mut self, ui: &mut Ui) {
        if self.compact_chrome(ui) {
            egui::Panel::top("compact_commands")
                .resizable(false)
                .frame(
                    egui::Frame::new()
                        .fill(theme::bg())
                        .inner_margin(egui::Margin::symmetric(6, 3)),
                )
                .show_separator_line(false)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.;
                        for group in [
                            &[Cmd::Palette, Cmd::Appearance, Cmd::Customization][..],
                            &[Cmd::Back, Cmd::Up, Cmd::Refresh, Cmd::Filter, Cmd::Search],
                            &[Cmd::QuickView, Cmd::Edit, Cmd::Copy, Cmd::Move, Cmd::MkDir, Cmd::Trash],
                            &[Cmd::Tools, Cmd::Connections, Cmd::Backup],
                        ] {
                            for &cmd in group {
                                let c = info(cmd);
                                if icon_button(ui, c.icon, &format!("{}  {}", c.title, self.hotkeys.label(cmd)))
                                    .clicked()
                                {
                                    self.run(ui.ctx(), cmd);
                                }
                            }
                            ui.add_space(6.);
                        }
                        project_link(ui, true);
                    });
                });
            return;
        }
        egui::Panel::top("top")
            .resizable(false)
            .frame(egui::Frame::new().fill(theme::bg()).inner_margin(egui::Margin {
                left: 18,
                right: 18,
                top: 6,
                bottom: 4,
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let width = ui.available_width();
                    let logo = ui
                        .add(
                            egui::Button::new(theme::icon(ic::ARROW_RIGHT).size(22.).color(Color32::WHITE))
                                .corner_radius(9.)
                                .fill(theme::accent())
                                .min_size(egui::vec2(32., 32.)),
                        )
                        .on_hover_text(format!(
                            "Стрела {} · © Mikhail Bandurkin · GitHub\n{REPO_URL}",
                            crate::VERSION
                        ));
                    if logo.clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(REPO_URL));
                    }
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.;
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Стрела").family(theme::semibold()).size(theme::fs(18.)));
                            ui.label(
                                RichText::new(crate::VERSION)
                                    .size(theme::fs(12.))
                                    .color(theme::text_dim()),
                            );
                        });
                        project_link(ui, false);
                    });
                    // При увеличенном масштабе оставляем место для двух дисков.
                    let search_limit = 2. * (ui.available_width() - 128.) - width;
                    let w = (width * 0.32)
                        .min(theme::fs(450.))
                        .min(search_limit.max(theme::fs(204.)));
                    let space = ui.available_width() - (width + w) * 0.5 - ui.spacing().item_spacing.x;
                    ui.allocate_ui(egui::vec2(space, 38.), |ui| {
                        egui::ScrollArea::horizontal()
                            .id_salt("drives")
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    self.drive_buttons(ui);
                                });
                            });
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let eye = if self.show_hidden { ic::EYE } else { ic::EYE_SLASH };
                        let mode = match self.theme_mode {
                            ThemeMode::Dark => ic::MOON,
                            ThemeMode::Light => ic::SUN,
                            ThemeMode::System => ic::CIRCLE_HALF,
                        };
                        for (cmd, icon) in [
                            (Cmd::Appearance, ic::GEAR),
                            (Cmd::Terminal, ic::TERMINAL_WINDOW),
                            (Cmd::Theme, mode),
                            (Cmd::QuickView, ic::SIDEBAR_SIMPLE),
                            (Cmd::Search, ic::BINOCULARS),
                            (Cmd::ToggleHidden, eye),
                            (Cmd::Shortcuts, ic::KEYBOARD),
                        ] {
                            if ui.available_width() < w + 42. {
                                break;
                            }
                            let title = if cmd == Cmd::Theme {
                                self.theme_mode.title()
                            } else {
                                info(cmd).title
                            };
                            if icon_button(ui, icon, &format!("{}  {}", title, self.hotkeys.label(cmd))).clicked() {
                                self.run(ui.ctx(), cmd);
                            }
                        }
                        ui.add_space((ui.available_width() - w - ui.spacing().item_spacing.x).max(0.));
                        let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 38.0), egui::Sense::click());
                        let hovered = resp.hovered();
                        ui.painter().rect(
                            rect,
                            8.0,
                            if hovered { theme::surface_2() } else { theme::surface() },
                            Stroke::new(1.0, theme::border()),
                            egui::StrokeKind::Inside,
                        );
                        ui.painter().text(
                            rect.left_center() + egui::vec2(12.0, 0.0),
                            Align2::LEFT_CENTER,
                            ic::MAGNIFYING_GLASS,
                            FontId::new(theme::fs(14.0), theme::icons()),
                            theme::text_dim(),
                        );
                        ui.painter().text(
                            rect.left_center() + egui::vec2(34.0, 0.0),
                            Align2::LEFT_CENTER,
                            if w < theme::fs(320.) {
                                "Команды"
                            } else {
                                "Команды и переходы"
                            },
                            FontId::proportional(theme::fs(13.0)),
                            theme::text_dim(),
                        );
                        kbd(
                            ui,
                            rect.right_center() - egui::vec2(10.0, 0.0),
                            self.hotkeys
                                .label(Cmd::Palette)
                                .split(" / ")
                                .min_by_key(|s| s.len())
                                .unwrap_or_default(),
                            Align2::RIGHT_CENTER,
                        );
                        if resp.clicked() {
                            self.open_palette();
                        }
                    });
                });
            });
    }

    fn favorites_bar(&mut self, ui: &mut Ui) {
        if self.compact_chrome(ui) {
            return;
        }
        if self.favorites.is_empty() {
            self.fav_drag = None;
        }
        enum Act {
            Go(usize, PathBuf),
            Remove(usize),
            Shift(usize, isize),
            Move(usize, usize),
        }
        let mut act = None;
        let mut rects: Vec<egui::Rect> = Vec::new();
        egui::Panel::top("favs")
            .resizable(false)
            .frame(egui::Frame::new().fill(theme::bg()).inner_margin(egui::Margin {
                left: 14,
                right: 14,
                top: 0,
                bottom: 6,
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                // Начинаем с одной строки. Высота прошлой раскладки с переносами
                // не должна оставлять пустое место после расширения окна.
                ui.set_max_height(38.);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    for (cmd, label) in [(Cmd::Copy, "Копировать"), (Cmd::MkDir, "Новая папка")] {
                        let primary = cmd == Cmd::Copy;
                        let color = if primary { Color32::WHITE } else { theme::text() };
                        let job = theme::icon_job(info(cmd).icon, label, theme::fs(14.), color, color);
                        let b = egui::Button::new(job)
                            .corner_radius(9.)
                            .min_size(egui::vec2(theme::fs(150.), 38.))
                            .fill(if primary { theme::accent() } else { theme::surface() });
                        if ui.add(b).on_hover_text(self.hotkeys.label(cmd)).clicked() {
                            self.run(ui.ctx(), cmd);
                        }
                    }
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), 38.),
                        egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true),
                        |ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(
                                if ui.available_width() >= theme::fs(620.) {
                                    24.
                                } else {
                                    10.
                                },
                                6.,
                            );
                            let a = self.active;
                            let star =
                                theme::icon_job(ic::STAR, "Избранное", theme::fs(14.), theme::accent(), theme::text());
                            if ui
                                .add(egui::Button::new(star).frame(false))
                                .on_hover_text(format!(
                                    "Добавить или убрать текущую папку ({}) · Ctrl+1…9 — перейти",
                                    self.hotkeys.label(Cmd::Favorite)
                                ))
                                .clicked()
                            {
                                self.run(ui.ctx(), Cmd::Favorite);
                            }
                            let home = home_dir();
                            for (name, sub, icon) in QUICK_DIRS {
                                let p = home.join(sub);
                                if self.favorites.contains(&p) || self.volumes.favorite_alive(&p) != Some(true) {
                                    continue;
                                }
                                let text = theme::icon_job(icon, name, theme::fs(14.), theme::accent(), theme::text());
                                let r = ui
                                    .add(egui::Button::new(text).frame(false))
                                    .on_hover_text(p.display().to_string());
                                if r.clicked() || r.middle_clicked() {
                                    act = Some(Act::Go(if r.middle_clicked() { 1 - a } else { a }, p));
                                }
                            }
                            let server = self.panels[a].remote.as_ref().map_or("Серверы", |r| r.title.as_str());
                            let job =
                                theme::icon_job(ic::CLOUD, server, theme::fs(14.), theme::accent(), theme::text());
                            if ui
                                .add(egui::Button::new(job).frame(false))
                                .on_hover_text(format!("FTP, FTPS, SFTP  {}", self.hotkeys.label(Cmd::Connections)))
                                .clicked()
                            {
                                self.run(ui.ctx(), Cmd::Connections);
                            }
                            ui.spacing_mut().item_spacing.x = 6.;
                            let n = self.favorites.len();
                            let dragging = self.fav_drag.filter(|d| *d < n);
                            for (k, p) in self.favorites.iter().enumerate() {
                                let exists = self.volumes.favorite_alive(p).unwrap_or(true);
                                let current = self.panels[a].path == *p;
                                let tc = if !exists {
                                    theme::text_faint()
                                } else if current {
                                    theme::text()
                                } else {
                                    theme::text_dim()
                                };
                                let icon_c = if exists { theme::folder() } else { theme::text_faint() };
                                let text = theme::icon_job(ic::FOLDER_SIMPLE, &folder_name(p), 12.5, icon_c, tc);
                                let mut b = egui::Button::new(text)
                                    .min_size(egui::vec2(0.0, 24.0))
                                    .sense(egui::Sense::click_and_drag());
                                b = if dragging == Some(k) {
                                    b.fill(theme::surface_3())
                                        .stroke(egui::Stroke::new(1.0, theme::accent()))
                                } else if current {
                                    b.fill(theme::surface_3())
                                } else {
                                    b.fill(theme::surface())
                                };
                                let mut tip = p.display().to_string();
                                if k < 9 {
                                    tip.push_str(&format!("\nCtrl+{} · средняя кнопка — в другой панели", k + 1));
                                }
                                tip.push_str("\nПеретащите, чтобы поменять порядок");
                                if !exists {
                                    tip.push_str("\nПапка недоступна");
                                }
                                let r = ui.add(b);
                                rects.push(r.rect);
                                if r.drag_started_by(egui::PointerButton::Primary) {
                                    self.fav_drag = Some(k);
                                }
                                let r = if dragging.is_some() { r } else { r.on_hover_text(tip) };
                                if r.clicked() {
                                    act = Some(Act::Go(a, p.clone()));
                                }
                                if r.middle_clicked() {
                                    act = Some(Act::Go(1 - a, p.clone()));
                                }
                                r.context_menu(|ui| {
                                    if ui
                                        .button(theme::icon_job(
                                            ic::SQUARE_SPLIT_HORIZONTAL,
                                            "Открыть в другой панели",
                                            13.0,
                                            theme::text_dim(),
                                            theme::text(),
                                        ))
                                        .clicked()
                                    {
                                        act = Some(Act::Go(1 - a, p.clone()));
                                        ui.close();
                                    }
                                    if k > 0
                                        && ui
                                            .button(theme::icon_job(
                                                ic::ARROW_LEFT,
                                                "Сдвинуть влево",
                                                13.0,
                                                theme::text_dim(),
                                                theme::text(),
                                            ))
                                            .clicked()
                                    {
                                        act = Some(Act::Shift(k, -1));
                                        ui.close();
                                    }
                                    if k + 1 < n
                                        && ui
                                            .button(theme::icon_job(
                                                ic::ARROW_RIGHT,
                                                "Сдвинуть вправо",
                                                13.0,
                                                theme::text_dim(),
                                                theme::text(),
                                            ))
                                            .clicked()
                                    {
                                        act = Some(Act::Shift(k, 1));
                                        ui.close();
                                    }
                                    ui.separator();
                                    if ui
                                        .button(theme::icon_job(
                                            ic::X,
                                            "Убрать из избранного",
                                            13.0,
                                            theme::text_dim(),
                                            theme::danger(),
                                        ))
                                        .clicked()
                                    {
                                        act = Some(Act::Remove(k));
                                        ui.close();
                                    }
                                });
                            }
                            if let Some(from) = dragging {
                                // Куда встанет закладка: перед ближайшей кнопкой или после неё.
                                let pos = ui.input(|i| i.pointer.interact_pos());
                                let target = pos.and_then(|pos| fav_drop_slot(&rects, pos));
                                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                                if let Some(slot) = target.filter(|s| *s != from && *s != from + 1) {
                                    let x = if slot < rects.len() {
                                        rects[slot].left() - 3.0
                                    } else {
                                        rects[slot - 1].right() + 3.0
                                    };
                                    let r = rects[slot.min(rects.len() - 1)];
                                    ui.painter().line_segment(
                                        [egui::pos2(x, r.top()), egui::pos2(x, r.bottom())],
                                        egui::Stroke::new(2.0, theme::accent()),
                                    );
                                }
                                if ui.input(|i| !i.pointer.primary_down()) {
                                    self.fav_drag = None;
                                    if let Some(slot) = target {
                                        act = Some(Act::Move(from, slot));
                                    }
                                }
                            }
                        },
                    );
                });
            });
        let ctx = ui.ctx().clone();
        match act {
            Some(Act::Go(k, p)) => {
                if dir_ok(&p) {
                    self.panels[k].go_local(&ctx, p, None);
                } else {
                    self.toast(&ctx, format!("Папка недоступна: {}", p.display()), true);
                }
            }
            Some(Act::Remove(k)) => {
                let p = self.favorites.remove(k);
                self.toast(&ctx, format!("«{}» убрана из избранного", folder_name(&p)), false);
            }
            Some(Act::Shift(k, d)) => {
                let j = (k as isize + d) as usize;
                self.favorites.swap(k, j);
            }
            Some(Act::Move(from, slot)) => fav_move(&mut self.favorites, from, slot),
            None => {}
        }
    }

    fn bottom_bar(&mut self, ui: &mut Ui) {
        if self.compact_chrome(ui) {
            return;
        }
        egui::Panel::bottom("fkeys")
            .frame(
                egui::Frame::new()
                    .fill(theme::surface())
                    .inner_margin(egui::Margin::symmetric(14, 10)),
            )
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let narrow = ui.available_width() < theme::fs(1070.);
                    let expected = if narrow { 620. } else { 1030. };
                    ui.spacing_mut().item_spacing.x =
                        ((ui.available_width() - theme::fs(expected)) / 8.).clamp(6., 56.);
                    for (key, cmd, label) in [
                        ("F2", Cmd::Rename, "Имя"),
                        ("F3", Cmd::QuickView, "Просмотр"),
                        ("F4", Cmd::Edit, "Правка"),
                        ("F5", Cmd::Copy, "Копировать"),
                        ("F6", Cmd::Move, "Переместить"),
                        ("F7", Cmd::MkDir, "Папка"),
                        ("F8", Cmd::Trash, "В корзину"),
                        ("F9", Cmd::Theme, "Тема"),
                        ("F10", Cmd::Tools, "Инструменты"),
                    ] {
                        let shortcuts = self.hotkeys.label(cmd);
                        let shown = shortcuts
                            .split(" / ")
                            .find(|s| *s == key)
                            .unwrap_or_else(|| shortcuts.split(" / ").next().unwrap_or_default());
                        let mut job = egui::text::LayoutJob::default();
                        if !shown.is_empty() {
                            job.append(
                                &format!("  {shown}  "),
                                0.,
                                egui::TextFormat {
                                    font_id: FontId::new(theme::fs(13.), theme::semibold()),
                                    color: theme::accent(),
                                    background: theme::cursor_bg(),
                                    ..Default::default()
                                },
                            );
                        }
                        job.append(
                            if narrow { info(cmd).icon } else { label },
                            7.,
                            egui::TextFormat {
                                font_id: if narrow {
                                    FontId::new(theme::fs(17.), theme::icons())
                                } else {
                                    FontId::proportional(theme::fs(14.))
                                },
                                color: theme::text(),
                                ..Default::default()
                            },
                        );
                        let b = egui::Button::new(job).frame(false).min_size(egui::vec2(0., 34.));
                        if ui.add(b).on_hover_text(info(cmd).title).clicked() {
                            self.run(ui.ctx(), cmd);
                        }
                    }
                });
            });
    }

    fn jobs_bar(&mut self, ui: &mut Ui) {
        if self.jobs.jobs().is_empty() {
            return;
        }
        let mut cancel = None;
        let mut dismiss = None;
        let mut show_log = None;
        let mut retry = None;
        let mut pause: Option<(u64, bool)> = None;
        let mut first = None;
        let mut speed: Option<(u64, u64)> = None;
        egui::Panel::bottom("jobs")
            .frame(egui::Frame::new().fill(theme::bg()).inner_margin(egui::Margin {
                left: 12,
                right: 12,
                top: 2,
                bottom: 2,
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                for job in self.jobs.jobs() {
                    let p = job.progress();
                    egui::Frame::new()
                        .fill(theme::surface())
                        .stroke(Stroke::new(1.0, theme::border()))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .outer_margin(egui::Margin {
                            left: 0,
                            right: 0,
                            top: 0,
                            bottom: 6,
                        })
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let (icon, color) = match &p.state {
                                    JobState::Done if p.errors.is_empty() => (ic::CHECK_CIRCLE, theme::success()),
                                    JobState::Done | JobState::Failed(_) => (ic::WARNING, theme::danger()),
                                    JobState::Cancelled => (ic::X_CIRCLE, theme::text_dim()),
                                    JobState::Queued => (ic::HOURGLASS_MEDIUM, theme::text_dim()),
                                    _ if p.paused => (ic::PAUSE_CIRCLE, theme::mark()),
                                    _ => match job.kind {
                                        JobKind::Copy => (ic::COPY, theme::accent()),
                                        JobKind::Move => (ic::ARROWS_LEFT_RIGHT, theme::accent()),
                                        JobKind::Robocopy => (ic::ROCKET_LAUNCH, theme::accent()),
                                        JobKind::Remote => (ic::CLOUD_ARROW_UP, theme::accent()),
                                        JobKind::Extract => (ic::PACKAGE, theme::accent()),
                                        JobKind::Pack => (ic::FILE_ZIP, theme::accent()),
                                        _ => (ic::TRASH, theme::accent()),
                                    },
                                };
                                ui.label(theme::icon(icon).size(theme::fs(16.0)).color(color));
                                let mut title = RichText::new(&job.title).color(theme::text());
                                if !p.state.is_finished() {
                                    title = title.family(theme::semibold());
                                }
                                ui.add(egui::Label::new(title).truncate());
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if p.state.is_finished() {
                                        let count = job.failed_copy_count();
                                        if count > 0
                                            && ui
                                                .button(format!("Повторить ошибки ({count})"))
                                                .on_hover_text(
                                                    "Снова скопировать только файлы с ошибками в те же места",
                                                )
                                                .clicked()
                                        {
                                            retry = Some(job.id);
                                        }
                                        if icon_button(ui, ic::X, "Скрыть").clicked() {
                                            dismiss = Some(job.id);
                                        }
                                    } else {
                                        if icon_button(ui, ic::STOP, "Отменить").clicked() {
                                            cancel = Some(job.id);
                                        }
                                        if job.kind != JobKind::Robocopy && job.kind != JobKind::Trash {
                                            let (i, tip) = if job.is_paused() {
                                                (ic::PLAY, "Продолжить")
                                            } else {
                                                (ic::PAUSE, "Пауза")
                                            };
                                            if icon_button(ui, i, tip).clicked() {
                                                pause = Some((job.id, !job.is_paused()));
                                            }
                                        }
                                        if p.state == JobState::Queued
                                            && job.queue_position().is_some_and(|n| n > 1)
                                            && icon_button(ui, ic::ARROW_LINE_UP, "Выполнить следующим").clicked()
                                        {
                                            first = Some(job.id);
                                        }
                                        if matches!(job.kind, JobKind::Copy | JobKind::Move | JobKind::Wipe) {
                                            let cur = job.speed_limit();
                                            let color = if cur > 0 { theme::mark() } else { theme::text_dim() };
                                            ui.menu_button(
                                                theme::icon(ic::GAUGE).size(theme::fs(16.0)).color(color),
                                                |ui| {
                                                    ui.label(
                                                        RichText::new("Ограничить скорость")
                                                            .size(theme::fs(12.0))
                                                            .color(theme::text_dim()),
                                                    );
                                                    for s in ops_ui::SPEEDS {
                                                        if ui
                                                            .selectable_label(cur == s, ops_ui::speed_label(s))
                                                            .clicked()
                                                        {
                                                            speed = Some((job.id, s));
                                                            ui.close();
                                                        }
                                                    }
                                                },
                                            )
                                            .response
                                            .on_hover_text(format!("Скорость: {}", ops_ui::speed_label(cur)));
                                        }
                                    }
                                    if job.kind == JobKind::Robocopy
                                        && icon_button(ui, ic::LIST_BULLETS, "Журнал Robocopy").clicked()
                                    {
                                        show_log = Some(job.id);
                                    }
                                    let status = match &p.state {
                                        JobState::Running if job.kind == JobKind::Robocopy => {
                                            let mut t = format!("идёт {}", format_eta(job.started.elapsed()));
                                            if p.done_items > 0 {
                                                t.push_str(&format!(" · файлов: {}", p.done_items));
                                            }
                                            if let Some(pc) = p.file_percent {
                                                t.push_str(&format!(" · текущий {pc:.0}%"));
                                            }
                                            t
                                        }
                                        JobState::Done if !p.note.is_empty() => p.note.clone(),
                                        JobState::Queued => match job.queue_position() {
                                            Some(n) if job.is_paused() => format!("в очереди №{n}, пауза"),
                                            Some(n) => format!("в очереди №{n}"),
                                            None => "в очереди".to_string(),
                                        },
                                        JobState::Scanning if p.paused => "Пауза".to_string(),
                                        JobState::Scanning if job.question().is_some() => {
                                            "Ждёт ответа: файл уже существует".to_string()
                                        }
                                        JobState::Scanning => "Подсчёт…".to_string(),
                                        JobState::Running => {
                                            if p.total_bytes > 0 {
                                                let mut t = format!(
                                                    "{:.0}% · {} из {}",
                                                    p.fraction() * 100.0,
                                                    format_size(p.done_bytes),
                                                    format_size(p.total_bytes),
                                                );
                                                if p.paused {
                                                    t.push_str(" · пауза");
                                                } else if let Some(speed) = p.speed() {
                                                    t.push_str(&format!(" · {}/с", format_size(speed as u64)));
                                                }
                                                if job.speed_limit() > 0 && !p.paused {
                                                    t.push_str(&format!(
                                                        " (лимит {})",
                                                        ops_ui::speed_label(job.speed_limit())
                                                    ));
                                                }
                                                if let Some(eta) = p.eta() {
                                                    t.push_str(&format!(" · осталось {}", format_eta(eta)));
                                                }
                                                t
                                            } else {
                                                format!("{} из {}", p.done_items, p.total_items)
                                            }
                                        }
                                        JobState::Done if p.errors.is_empty() && p.skipped > 0 => {
                                            format!("Готово, пропущено: {}", p.skipped)
                                        }
                                        JobState::Done if p.errors.is_empty() => "Готово".into(),
                                        JobState::Done => {
                                            format!("Готово, ошибок: {}", p.errors.len())
                                        }
                                        JobState::Cancelled => "Отменено".into(),
                                        JobState::Failed(e) => format!("Ошибка: {e}"),
                                    };
                                    let r =
                                        ui.label(RichText::new(status).size(theme::fs(12.0)).color(theme::text_dim()));
                                    if !p.errors.is_empty() {
                                        let list = p.errors.iter().take(15).cloned().collect::<Vec<_>>().join("\n");
                                        r.on_hover_text(list);
                                    }
                                });
                            });
                            if !p.state.is_finished() {
                                ui.add_space(4.0);
                                let fraction = if job.kind == JobKind::Robocopy {
                                    p.file_percent.unwrap_or(0.0) / 100.0
                                } else {
                                    p.fraction()
                                };
                                let bar = egui::ProgressBar::new(fraction)
                                    .desired_height(6.0)
                                    .fill(if p.paused { theme::mark() } else { theme::accent() })
                                    .corner_radius(CornerRadius::same(3));
                                ui.add(bar);
                                if !p.current.is_empty() {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&p.current)
                                                .size(theme::fs(11.5))
                                                .color(theme::text_faint()),
                                        )
                                        .truncate(),
                                    );
                                }
                            }
                        });
                }
            });
        if let Some(id) = cancel {
            self.jobs.cancel(id);
        }
        if let Some(id) = retry {
            if self.jobs.retry_failed_copy(id).is_some() {
                self.jobs.dismiss(id);
            }
        }
        if let Some(id) = dismiss {
            self.jobs.dismiss(id);
        }
        if let Some(id) = show_log {
            self.open_dialog(Dialog::RoboLog(id));
        }
        if let Some((id, on)) = pause {
            self.jobs.set_paused(id, on);
        }
        if let Some(id) = first {
            self.jobs.move_first(id);
        }
        if let Some((id, bps)) = speed {
            if let Some(j) = self.jobs.job(id) {
                j.set_speed_limit(bps);
            }
        }
    }

    fn editor_ui(&mut self, ui: &mut Ui) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let events = ed.show(ui);
        self.editor_prefs = ed.prefs;
        let ctx = ui.ctx().clone();
        for ev in events {
            match ev {
                editor::Event2::Leave => {
                    self.editor = None;
                    self.editor_in_panel = false;
                    self.reload_all(&ctx);
                }
                editor::Event2::Toast(t, err) => self.toast(&ctx, t, err),
                editor::Event2::Saved => self.refresh_at = Some(ctx.input(|i| i.time) + 0.2),
            }
        }
    }

    fn disk_ui(&mut self, ui: &mut Ui) {
        let keys = self.dialog.is_none() && self.palette.is_none();
        let Some(d) = self.disk.as_mut() else {
            return;
        };
        let events = d.show(ui, keys);
        let ctx = ui.ctx().clone();
        for ev in events {
            match ev {
                disk_ui::Event::Close => {
                    self.disk = None;
                    self.reload_all(&ctx);
                }
                disk_ui::Event::Toast(t, err) => self.toast(&ctx, t, err),
                disk_ui::Event::Delete { paths, permanent } => {
                    self.open_dialog(Dialog::Remove {
                        sources: paths,
                        permanent,
                        wipe: permanent && self.ops.delete == DeleteMode::Wipe,
                        passes: self.ops.copy.wipe_passes,
                        remote: None,
                        show_paths: false,
                    });
                }
                disk_ui::Event::Elevate(root) => {
                    #[cfg(windows)]
                    {
                        let other = self.panels[self.other()].path.display().to_string();
                        let args = vec![root.display().to_string(), other, "--disk-usage".to_string()];
                        if crate::jumplist::run_elevated(&args) {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }
                    #[cfg(not(windows))]
                    let _ = root;
                }
                disk_ui::Event::Reveal(path) => {
                    self.disk = None;
                    let a = self.active;
                    match (path.parent(), path.file_name()) {
                        (Some(dir), Some(name)) => {
                            let name = name.to_string_lossy().into_owned();
                            self.panels[a].go_local(&ctx, dir.to_path_buf(), Some(name));
                        }
                        _ => self.panels[a].go_local(&ctx, path, None),
                    }
                }
            }
        }
    }

    fn panels_ui(&mut self, ui: &mut Ui) {
        let frame = egui::Frame::new().fill(theme::bg());
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            let compact = self.compact_chrome(ui);
            let inset = if compact {
                egui::vec2(6., 3.)
            } else {
                egui::vec2(18., 10.)
            };
            let rect = ui.available_rect_before_wrap().shrink2(inset);
            let gap = if compact { 8. } else { 14. };
            let total = (rect.width() - gap).max(2.0);

            // Разделитель: тянуть мышью, двойной щелчок — пополам.
            let split_x = rect.left() + total * self.split;
            let handle = egui::Rect::from_min_max(
                egui::pos2(split_x, rect.top()),
                egui::pos2(split_x + gap, rect.bottom()),
            );
            let resp = ui.interact(handle, egui::Id::unique("splitter"), egui::Sense::click_and_drag());
            if resp.dragged() {
                if let Some(pos) = resp.interact_pointer_pos() {
                    self.split = ((pos.x - gap / 2.0 - rect.left()) / total).clamp(SPLIT_MIN, SPLIT_MAX);
                }
            }
            if resp.double_clicked() {
                self.split = 0.5;
            }
            let hot = resp.hovered() || resp.dragged();
            if hot {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            if resp.hovered() && !resp.dragged() {
                resp.on_hover_text_at_pointer("Потяните, чтобы изменить ширину · двойной щелчок — поровну");
            }
            let w0 = total * self.split;
            let widths = [w0, total - w0];
            let ctx = ui.ctx();
            let external = ctx.input(|i| !i.raw.hovered_files.is_empty() || !i.raw.dropped_files.is_empty());
            let (mut drag_pos, mut move_files) = (None, false);
            if (external || self.drag.is_some()) && self.dialog.is_none() && self.palette.is_none() {
                // OLE не сообщает egui об очередном движении указателя.
                ctx.request_repaint_after(std::time::Duration::from_millis(33));
                #[cfg(windows)]
                if let Some((pos, shift, held)) = self
                    .hwnd
                    .and_then(|h| crate::shell_menu::drag_pointer(h, ctx.pixels_per_point()))
                {
                    drag_pos = Some(pos);
                    move_files = shift;
                    if !external
                        && self.drag.as_ref().is_some_and(|d| d.archive.is_none())
                        && held
                        && !ctx.viewport_rect().contains(pos)
                        && !ctx.input(|i| i.key_pressed(Key::Escape))
                    {
                        self.export_drag(ctx, shift);
                        drag_pos = None;
                    }
                }
                #[cfg(not(windows))]
                {
                    (drag_pos, move_files) =
                        ctx.input(|i| (i.pointer.latest_pos(), i.modifiers.shift && !i.modifiers.ctrl));
                }
            }
            let mut actions = Vec::new();
            let mut visible = Vec::new();
            let mut edit_requested = false;
            let mut term_close = None;
            for (k, &w) in widths.iter().enumerate() {
                let x = if k == 0 { rect.left() } else { rect.left() + w0 + gap };
                let mut r = egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(w, rect.height()));
                if self.editor.is_some() && self.editor_in_panel && k != self.active {
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r).id_salt("editor-in-panel"));
                    child.set_clip_rect(r);
                    self.editor_ui(&mut child);
                    continue;
                }
                if self.quick_view && k != self.active {
                    // Файлы на сервере не просматриваем: их нет на диске.
                    let panel = &self.panels[self.active];
                    let member = panel.archive_preview();
                    let entry = if panel.is_remote() || (panel.is_archive() && member.is_none()) {
                        None
                    } else {
                        panel.cursor_entry().cloned()
                    };
                    if self.preview.show(ui, r, entry.as_ref(), member) {
                        edit_requested = true;
                    }
                    continue;
                }
                if self.panels.sides[k].tabs.len() > 1 {
                    let strip = egui::Rect::from_min_size(r.min, egui::vec2(r.width(), TAB_H));
                    self.tab_strip(ui, k, strip);
                    r.min.y += TAB_H + 4.0;
                }
                if self.terminals[k].is_some() {
                    // Терминал занимает нижнюю четверть панели.
                    let th = (r.height() * self.term_frac[k]).clamp(80.0, (r.height() - 120.0).max(80.0));
                    let tr = egui::Rect::from_min_max(egui::pos2(r.left(), r.bottom() - th), r.max);
                    // Граница между панелью и терминалом: тянуть мышью, двойной щелчок — четверть.
                    let handle = egui::Rect::from_min_max(
                        egui::pos2(r.left(), tr.top() - 7.0),
                        egui::pos2(r.right(), tr.top() + 1.0),
                    );
                    let hr = ui.interact(
                        handle,
                        egui::Id::unique(("term-splitter", k)),
                        egui::Sense::click_and_drag(),
                    );
                    if hr.dragged() {
                        if let Some(p) = hr.interact_pointer_pos() {
                            self.term_frac[k] = ((r.bottom() - p.y) / r.height()).clamp(0.1, 0.85);
                        }
                    }
                    if hr.double_clicked() {
                        self.term_frac[k] = 0.25;
                    }
                    let hot = hr.hovered() || hr.dragged();
                    if hot {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
                        let c = handle.center();
                        ui.painter().line_segment(
                            [c - egui::vec2(24.0, 0.0), c + egui::vec2(24.0, 0.0)],
                            Stroke::new(3.0, theme::accent()),
                        );
                    }
                    r.max.y = tr.top() - 6.0;
                    let focused = self.term_focus == Some(k) && self.palette.is_none() && self.dialog.is_none();
                    if let Some(t) = self.terminals[k].as_mut() {
                        let res = t.ui(ui, tr, k, focused);
                        if res.focus {
                            self.term_focus = Some(k);
                            self.active = k;
                            if let Some(id) = ui.memory(|m| m.focused()) {
                                ui.memory_mut(|m| m.surrender_focus(id));
                            }
                        } else if res.blur && self.term_focus == Some(k) {
                            self.term_focus = None;
                        }
                        if res.paste {
                            if let Some(text) = clipboard_text() {
                                t.paste(&text);
                            }
                        }
                        if res.close {
                            term_close = Some(k);
                        }
                    }
                }
                let active =
                    self.active == k && self.palette.is_none() && self.dialog.is_none() && self.term_focus != Some(k);
                self.panels[k].is_favorite = self.favorites.contains(&self.panels[k].path);
                self.panels[k].term_open = self.terminals[k].is_some();
                self.panels[k].drag_pos = drag_pos.filter(|_| !self.panels[k].is_virtual());
                let acts = self.panels[k].show_in_rect(ui, r, active);
                visible.push(k);
                actions.push((k, acts));
            }
            // Ручка разделителя поверх промежутка.
            let c = handle.center();
            let color = if hot { theme::accent() } else { theme::border() };
            let len = if hot { 48.0 } else { 28.0 };
            ui.painter().line_segment(
                [c - egui::vec2(0.0, len / 2.0), c + egui::vec2(0.0, len / 2.0)],
                Stroke::new(if hot { 3.0 } else { 2.0 }, color),
            );
            for (k, acts) in actions {
                for a in acts {
                    match a {
                        PanelAction::Activate => {
                            self.active = k;
                            self.term_focus = None;
                        }
                        PanelAction::History(pos) => {
                            self.active = k;
                            self.panels[k].go_history(ui.ctx(), pos);
                        }
                        PanelAction::Cmd(c) => {
                            self.active = k;
                            self.run(ui.ctx(), c);
                        }
                        PanelAction::ShellMenu { .. } if self.panels[k].is_virtual() => {
                            self.active = k;
                        }
                        PanelAction::ShellMenu { background } => {
                            self.active = k;
                            let shift = ui.input(|i| i.modifiers.shift);
                            self.shell_request = Some((k, background, shift));
                        }
                        PanelAction::DragStart if self.panels[k].is_remote() => {}
                        PanelAction::DragStart => {
                            let sources = self.panels[k].targets();
                            if !sources.is_empty() {
                                let archive = self.panels[k].archive_selection();
                                if !self.panels[k].is_archive() || archive.is_some() {
                                    self.drag = Some(Drag { sources, archive });
                                }
                                ui.ctx().request_repaint();
                            }
                        }
                        PanelAction::OpenInTab(_) if self.panels[k].is_virtual() => {}
                        PanelAction::OpenInTab(p) => {
                            self.active = k;
                            self.new_tab(ui.ctx(), k, p);
                        }
                    }
                }
            }
            if let Some(k) = term_close {
                self.terminals[k] = None;
                self.term_focus = None;
            }
            if self.dialog.is_some() || self.palette.is_some() {
                self.drag = None;
            } else if external {
                self.drag = None;
                let files = ui.input_mut(|i| std::mem::take(&mut i.raw.dropped_files));
                if !files.is_empty() {
                    if let Some(sources) = external_sources(files.iter().map(|f| f.path())) {
                        self.finish_drop(ui.ctx(), &visible, drag_pos, sources, move_files, None);
                    } else {
                        self.toast(ui.ctx(), "Перетащите файлы или папки с диска", true);
                    }
                }
            } else {
                self.drag_ui(ui.ctx(), &visible, drag_pos, move_files);
            }
            if edit_requested {
                self.run(ui.ctx(), Cmd::Edit);
                self.editor_in_panel = self.editor.is_some();
            }
        });
    }

    /// Полоса вкладок стороны `k` (показывается, когда вкладок больше одной).
    fn tab_strip(&mut self, ui: &mut Ui, k: usize, rect: egui::Rect) {
        enum Act {
            Switch(usize),
            Close(usize),
            New,
        }
        let mut act = None;
        let side = &self.panels.sides[k];
        let n = side.tabs.len();
        let plus = 30.0;
        let w = ((rect.width() - plus) / n as f32).min(190.0);
        let font = FontId::proportional(theme::fs(12.5));
        for (i, tab) in side.tabs.iter().enumerate() {
            let r = egui::Rect::from_min_size(
                egui::pos2(rect.left() + i as f32 * w, rect.top()),
                egui::vec2(w - 4.0, rect.height()),
            );
            let resp = ui.interact(r, egui::Id::unique(("tab", k, i)), egui::Sense::click());
            let close = egui::Rect::from_center_size(r.right_center() - egui::vec2(14.0, 0.0), egui::vec2(18.0, 18.0));
            let close_resp = ui.interact(close, egui::Id::unique(("tab-close", k, i)), egui::Sense::click());
            let current = i == side.cur;
            let hovered = resp.hovered() || close_resp.hovered();
            if current {
                ui.painter().rect(
                    r,
                    8.0,
                    theme::surface(),
                    Stroke::new(1.0, theme::border()),
                    egui::StrokeKind::Inside,
                );
                let y = r.bottom() - 1.5;
                let color = if k == self.active {
                    theme::accent()
                } else {
                    theme::text_faint()
                };
                ui.painter().line_segment(
                    [egui::pos2(r.left() + 10.0, y), egui::pos2(r.right() - 10.0, y)],
                    Stroke::new(2.0, color),
                );
            } else if hovered {
                ui.painter().rect_filled(r, 8.0, theme::surface_2());
            }
            let color = if current { theme::text() } else { theme::text_dim() };
            let tab_title = match (&tab.remote, &tab.archive) {
                (Some(r), _) => r.title.clone(),
                (None, Some(a)) => folder_name(&a.file),
                (None, None) => folder_name(&tab.path),
            };
            let g = crate::panel::truncated(ui, &tab_title, font.clone(), color, r.width() - 40.0);
            ui.painter()
                .galley(egui::pos2(r.left() + 12.0, r.center().y - g.size().y / 2.0), g, color);
            if hovered || current {
                if close_resp.hovered() {
                    ui.painter().rect_filled(close, 5.0, theme::surface_3());
                }
                ui.painter().text(
                    close.center(),
                    Align2::CENTER_CENTER,
                    ic::X,
                    FontId::new(theme::fs(11.0), theme::icons()),
                    theme::text_dim(),
                );
            }
            if close_resp.clicked() || resp.middle_clicked() {
                act = Some(Act::Close(i));
            } else if resp.clicked() {
                act = Some(Act::Switch(i));
            }
            resp.on_hover_text(format!("{}\nСредняя кнопка или Ctrl+W — закрыть", tab.path.display()));
        }
        let r = egui::Rect::from_min_size(
            egui::pos2(rect.left() + n as f32 * w, rect.top()),
            egui::vec2(plus - 4.0, rect.height()),
        );
        let resp = ui.interact(r, egui::Id::unique(("tab-new", k)), egui::Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(r, 8.0, theme::surface_2());
        }
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            ic::PLUS,
            FontId::new(theme::fs(13.0), theme::icons()),
            theme::text_dim(),
        );
        if resp.on_hover_text("Новая вкладка (Ctrl+T)").clicked() {
            act = Some(Act::New);
        }
        match act {
            Some(Act::Switch(i)) => {
                self.panels.sides[k].cur = i;
                self.active = k;
            }
            Some(Act::Close(i)) => self.close_tab(k, i),
            Some(Act::New) => {
                self.active = k;
                self.run(ui.ctx(), Cmd::NewTab);
            }
            None => {}
        }
    }

    /// Передаём управление оболочке только при выходе за границы окна.
    #[cfg(windows)]
    fn export_drag(&mut self, ctx: &egui::Context, move_files: bool) {
        let (Some(hwnd), Some(drag)) = (self.hwnd, self.drag.take()) else {
            return;
        };
        ctx.stop_dragging();
        let result = crate::shell_menu::drag_files(hwnd, &drag.sources, move_files);
        // Отпускание кнопки мог получить Проводник, а не наше окно.
        ctx.input_mut(|i| i.pointer = Default::default());
        if let Err(e) = result {
            self.toast(ctx, format!("Перетаскивание в Проводник: {e}"), true);
        } else if move_files {
            self.reload_all(ctx);
            self.refresh_at = Some(ctx.input(|i| i.time) + 1.5);
            ctx.request_repaint_after(std::time::Duration::from_millis(1600));
        }
        ctx.request_repaint();
    }

    fn drop_slots(&self, visible: &[usize]) -> Vec<DropSlot> {
        visible
            .iter()
            .map(|&k| {
                let p = &self.panels[k];
                // Серверы не принимают перетаскивание: копируйте через F5/F6.
                let rect = if p.is_virtual() { egui::Rect::NOTHING } else { p.rect };
                (rect, p.drop_hover.clone(), p.path.clone())
            })
            .collect()
    }

    fn finish_drop(
        &mut self,
        ctx: &egui::Context,
        visible: &[usize],
        pos: Option<egui::Pos2>,
        sources: Vec<PathBuf>,
        move_files: bool,
        source_panel: Option<usize>,
    ) {
        let Some(dest) = pos.and_then(|p| drop_target(p, &self.drop_slots(visible), &sources)) else {
            return;
        };
        let Some(dest) = dest.to_str() else {
            self.toast(ctx, "Невозможно отобразить путь назначения без потери символов", true);
            return;
        };
        let kind = if move_files { JobKind::Move } else { JobKind::Copy };
        self.open_transfer(ctx, sources, dest.to_owned(), kind, source_panel);
    }

    fn open_transfer(
        &mut self,
        ctx: &egui::Context,
        sources: Vec<PathBuf>,
        dest: String,
        kind: JobKind,
        source_panel: Option<usize>,
    ) {
        let sources = Arc::new(sources);
        let checks = transfer_checks::TransferChecks::new(ctx, sources.clone());
        self.open_dialog(Dialog::Transfer {
            source_panel,
            kind,
            sources,
            dest,
            opts: self.ops.options(),
            checked_dest: String::new(),
            checks,
        });
    }

    fn drag_ui(&mut self, ctx: &egui::Context, visible: &[usize], pos: Option<egui::Pos2>, shift: bool) {
        let Some(drag) = &self.drag else { return };
        let shift = shift && drag.archive.is_none();
        let (down, esc) = ctx.input(|i| (i.pointer.primary_down(), i.key_pressed(Key::Escape)));
        if esc {
            self.drag = None;
            return;
        }
        if down {
            let target = pos.and_then(|p| drop_target(p, &self.drop_slots(visible), &drag.sources));
            let what = describe_sources(&drag.sources);
            let (icon, text) = match &target {
                Some(d) => {
                    ctx.set_cursor_icon(if shift {
                        egui::CursorIcon::Move
                    } else {
                        egui::CursorIcon::Copy
                    });
                    let verb = if shift {
                        "Переместить"
                    } else {
                        "Копировать"
                    };
                    let icon = if shift { ic::ARROWS_LEFT_RIGHT } else { ic::COPY };
                    (icon, format!("{verb} {what} в «{}»", folder_name(d)))
                }
                None => {
                    ctx.set_cursor_icon(egui::CursorIcon::NoDrop);
                    (
                        ic::HAND_GRABBING,
                        format!("{what} — перетащите на папку или в другую панель"),
                    )
                }
            };
            if let Some(pos) = pos {
                egui::Area::new(egui::Id::unique("drag-chip"))
                    .order(egui::Order::Tooltip)
                    .fixed_pos(pos + egui::vec2(14.0, 18.0))
                    .interactable(false)
                    .show(ctx, |ui| {
                        egui::Frame::new()
                            .fill(theme::surface_3())
                            .stroke(Stroke::new(1.0, theme::accent()))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(egui::Margin::symmetric(10, 6))
                            .shadow(ctx.global_style().visuals.popup_shadow)
                            .show(ui, |ui| {
                                ui.label(theme::icon_job(icon, &text, 12.5, theme::accent(), theme::text()));
                                if target.is_some() && !shift && drag.archive.is_none() {
                                    ui.label(
                                        RichText::new("Shift — переместить · Esc — отмена")
                                            .size(theme::fs(11.0))
                                            .color(theme::text_faint()),
                                    );
                                }
                            });
                    });
            }
            return;
        }
        // Кнопку отпустили.
        let Some(drag) = self.drag.take() else { return };
        if let Some((arc, base, items)) = drag.archive {
            if let Some(dest) = pos.and_then(|p| drop_target(p, &self.drop_slots(visible), &drag.sources)) {
                archive::start_extract(&mut self.jobs, arc, base, items, dest, self.ops.options());
            }
            return;
        }
        self.finish_drop(ctx, visible, pos, drag.sources, shift, Some(self.active));
    }

    fn toasts_ui(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        self.toasts.retain(|t| now - t.at < if t.error { 6.0 } else { 2.5 });
        if self.toasts.is_empty() {
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(Align2::CENTER_BOTTOM, egui::vec2(0.0, -56.0))
            .order(egui::Order::Tooltip)
            .interactable(false)
            .show(ctx, |ui| {
                for t in &self.toasts {
                    egui::Frame::new()
                        .fill(theme::surface_3())
                        .stroke(Stroke::new(
                            1.0,
                            if t.error { theme::danger() } else { theme::border() },
                        ))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(14, 8))
                        .shadow(ctx.global_style().visuals.popup_shadow)
                        .show(ui, |ui| {
                            let icon = if t.error { ic::WARNING } else { ic::INFO };
                            let c = if t.error { theme::danger() } else { theme::accent() };
                            ui.horizontal(|ui| {
                                ui.label(theme::icon(icon).color(c));
                                ui.label(RichText::new(&t.text).color(theme::text()));
                            });
                        });
                    ui.add_space(6.0);
                }
            });
    }

    // ---------- палитра ----------

    fn palette_items(&self, query: &str) -> Vec<(PItem, String, &'static str, String)> {
        let mut items: Vec<(i64, PItem, String, &'static str, String)> = Vec::new();
        let q = query.trim();
        // Ввод пути.
        if !q.is_empty() {
            let p = PathBuf::from(q.trim_matches('"'));
            if p.is_absolute() && dir_ok(&p) {
                items.push((
                    i64::MAX,
                    PItem::Go(p.clone()),
                    format!("Перейти: {}", p.display()),
                    ic::ARROW_BEND_DOWN_RIGHT,
                    String::new(),
                ));
            }
        }
        for c in COMMANDS {
            let hay = format!("{} {}", c.title, c.aliases);
            if let Some(s) = commands::fuzzy_score(q, &hay) {
                items.push((
                    s,
                    PItem::Cmd(c.cmd),
                    c.title.to_string(),
                    c.icon,
                    self.hotkeys.label(c.cmd),
                ));
            }
        }
        for d in self.volumes.drives() {
            let title = format!("Диск {}", d.label);
            if let Some(s) = commands::fuzzy_score(q, &format!("{title} drive go перейти")) {
                let extra = match (d.free, d.total) {
                    (Some(f), Some(t)) => format!("{} своб. из {}", format_size(f), format_size(t)),
                    _ => String::new(),
                };
                items.push((s - 1, PItem::Go(d.root.clone()), title, ic::HARD_DRIVE, extra));
            }
        }
        for p in &self.connections {
            let title = format!("Сервер: {}", p.title());
            let hay = format!(
                "{title} {} {} ftp sftp ftps connect подключиться",
                p.host,
                p.protocol.title()
            );
            if let Some(s) = commands::fuzzy_score(q, &hay) {
                items.push((
                    s - 1,
                    PItem::Connect(p.id),
                    title,
                    ic::CLOUD,
                    p.protocol.title().to_string(),
                ));
            }
        }
        for (k, p) in self.favorites.iter().enumerate() {
            let title = format!("Избранное: {}", folder_name(p));
            if let Some(s) = commands::fuzzy_score(q, &format!("{title} {} favorite закладка", p.display())) {
                let keys = if k < 9 {
                    format!("Ctrl+{}", k + 1)
                } else {
                    String::new()
                };
                items.push((s - 1, PItem::Go(p.clone()), title, ic::STAR, keys));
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
            if !p.is_dir() {
                continue;
            }
            if let Some(s) = commands::fuzzy_score(q, &format!("{name} {sub} перейти go")) {
                items.push((s - 2, PItem::Go(p), name.to_string(), ic::FOLDER_SIMPLE, String::new()));
            }
        }
        if !q.is_empty() {
            items.sort_by_key(|b| std::cmp::Reverse(b.0));
        }
        items.into_iter().map(|(_, i, t, ic, k)| (i, t, ic, k)).collect()
    }

    fn palette_ui(&mut self, ctx: &egui::Context) {
        let Some(pal) = &self.palette else { return };
        let mut query = pal.query.clone();
        let prev_query = query.clone();
        let mut selected = pal.selected;
        let mut run: Option<PItem> = None;
        let mut close = false;

        // Затемнение фона.
        let screen = ctx.content_rect();
        egui::Area::new(egui::Id::unique("palette-dim"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let r = ui.allocate_rect(screen, egui::Sense::click());
                ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha(110));
                if r.clicked() {
                    close = true;
                }
            });

        let items = self.palette_items(&query);
        let width = (screen.width() * 0.5).clamp(420.0, 640.0);
        egui::Area::new(egui::Id::unique("palette"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_TOP, egui::vec2(0.0, 64.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme::surface())
                    .stroke(Stroke::new(1.0, theme::border()))
                    .corner_radius(CornerRadius::same(12))
                    .shadow(ctx.global_style().visuals.window_shadow)
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.horizontal(|ui| {
                            ui.add_space(6.0);
                            ui.label(
                                theme::icon(ic::MAGNIFYING_GLASS)
                                    .size(theme::fs(16.0))
                                    .color(theme::text_dim()),
                            );
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut query)
                                    .id(egui::Id::unique("palette-input"))
                                    .hint_text("Команда, диск или путь…")
                                    .frame(egui::Frame::NONE)
                                    .font(FontId::proportional(theme::fs(15.0)))
                                    .desired_width(f32::INFINITY),
                            );
                            if self.palette_fresh {
                                r.request_focus();
                                self.palette_fresh = false;
                            }
                        });
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(2.0);

                        let (up, down, enter, esc) = ui.input_mut(|i| {
                            (
                                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                                i.consume_key(Modifiers::NONE, Key::Enter),
                                i.consume_key(Modifiers::NONE, Key::Escape),
                            )
                        });
                        if query != prev_query {
                            selected = 0;
                        }
                        if down && !items.is_empty() {
                            selected = (selected + 1) % items.len();
                        }
                        if up && !items.is_empty() {
                            selected = (selected + items.len() - 1) % items.len();
                        }
                        selected = selected.min(items.len().saturating_sub(1));
                        if esc {
                            close = true;
                        }
                        if enter {
                            if let Some(it) = items.get(selected) {
                                run = Some(it.0.clone());
                            }
                        }

                        if items.is_empty() {
                            ui.add_space(8.0);
                            ui.label(RichText::new("Ничего не найдено").color(theme::text_dim()));
                            ui.add_space(8.0);
                        }
                        egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                            for (k, (item, title, icon, keys)) in items.iter().enumerate() {
                                let (rect, resp) = ui
                                    .allocate_exact_size(egui::vec2(ui.available_width(), 32.0), egui::Sense::click());
                                let sel = k == selected;
                                if sel {
                                    ui.painter().rect_filled(rect, 7.0, theme::cursor_bg());
                                    if down || up {
                                        ui.scroll_to_rect(rect, None);
                                    }
                                } else if resp.hovered() {
                                    ui.painter().rect_filled(rect, 7.0, theme::surface_2());
                                }
                                let icolor = if sel { theme::accent() } else { theme::text_dim() };
                                ui.painter().text(
                                    rect.left_center() + egui::vec2(16.0, 0.0),
                                    Align2::CENTER_CENTER,
                                    *icon,
                                    FontId::new(theme::fs(16.0), theme::icons()),
                                    icolor,
                                );
                                ui.painter().text(
                                    rect.left_center() + egui::vec2(36.0, 0.0),
                                    Align2::LEFT_CENTER,
                                    title,
                                    FontId::proportional(theme::fs(13.5)),
                                    theme::text(),
                                );
                                if !keys.is_empty() {
                                    if matches!(item, PItem::Cmd(_)) {
                                        kbd(
                                            ui,
                                            rect.right_center() - egui::vec2(10.0, 0.0),
                                            keys,
                                            Align2::RIGHT_CENTER,
                                        );
                                    } else {
                                        ui.painter().text(
                                            rect.right_center() - egui::vec2(12.0, 0.0),
                                            Align2::RIGHT_CENTER,
                                            keys,
                                            FontId::proportional(theme::fs(12.0)),
                                            theme::text_faint(),
                                        );
                                    }
                                }
                                if resp.clicked() {
                                    run = Some(item.clone());
                                }
                            }
                        });
                    });
            });

        if let Some(p) = &mut self.palette {
            p.query = query;
            p.selected = selected;
        }
        if close || run.is_some() {
            self.palette = None;
        }
        if let Some(item) = run {
            match item {
                PItem::Cmd(c) => self.run(ctx, c),
                PItem::Go(p) => {
                    let a = self.active;
                    self.panels[a].go_local(ctx, p, None);
                }
                PItem::Connect(id) => {
                    let mut d = ConnDialog::new(&self.connections, Some(id));
                    // Пароль уже в хранилище — подключаемся сразу, иначе спросим в окне.
                    d.connect_if_ready(ctx);
                    self.open_dialog(Dialog::Connections(Box::new(d)));
                }
            }
        }
    }

    // ---------- диалоги ----------

    fn dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let fresh = std::mem::take(&mut self.dialog_fresh);
        let mut keep = true;
        let mut confirm = false;
        let mut open_robo = false;
        let mut open_sync = false;
        let mut sync_plan = None;

        let modal = egui::Modal::new(egui::Id::unique(("dialog", std::mem::discriminant(&dialog))))
            .backdrop_color(Color32::from_black_alpha(110))
            .frame(
                egui::Frame::new()
                    .fill(theme::surface())
                    .stroke(Stroke::new(1.0, theme::border()))
                    .corner_radius(CornerRadius::same(12))
                    .shadow(ctx.global_style().visuals.window_shadow)
                    .inner_margin(egui::Margin::same(16)),
            );
        let enter = ctx.input(|i| i.key_pressed(Key::Enter));
        let resp = modal.show(ctx, |ui| {
            ui.set_width(match dialog {
                Dialog::Search { .. } => 680.0,
                Dialog::Robocopy(_) => 800.0,
                Dialog::Tools(_) => 900.0,
                Dialog::Sync(_) => (ctx.content_rect().width() - 80.0).clamp(640.0, 1100.0),
                Dialog::Connections(_) => 720.0,
                Dialog::RoboLog(_) => 860.0,
                Dialog::MassRename(_) => 760.0,
                Dialog::Journal(_) => (ctx.content_rect().width() - 60.0).clamp(360.0, 860.0),
                Dialog::Customization {..} => (ctx.content_rect().width()-70.).clamp(340.,680.),
                Dialog::Backup(_) => (ctx.content_rect().width()-70.).clamp(340.,580.),
                Dialog::Workspaces => 610.0,
                Dialog::Duplicates(_) => (ctx.content_rect().width() - 72.0).clamp(360.0, 810.0),
                Dialog::Settings(_) => 600.0,
                Dialog::Pack { .. } => (ctx.content_rect().width() - 70.0).clamp(340.0, 560.0),
                Dialog::Appearance { .. } => 560.0,
                Dialog::Transfer { .. } | Dialog::Conflict { .. } => 560.0,
                _ => 460.0,
            });
            ui.spacing_mut().item_spacing.y = 8.0;
            match &mut dialog {
                Dialog::Transfer {
                    source_panel,
                    kind,
                    sources,
                    dest,
                    opts,
                    checked_dest,
                    checks,
                } => {
                    let (icon, title) = if *kind == JobKind::Copy {
                        (ic::COPY, "Копирование")
                    } else {
                        (ic::ARROWS_LEFT_RIGHT, "Перемещение")
                    };
                    heading(ui, icon, title, theme::accent());
                    if source_panel.is_none() {
                        ui.horizontal(|ui| {
                            ui.radio_value(kind, JobKind::Copy, "Копировать");
                            ui.radio_value(kind, JobKind::Move, "Переместить");
                        });
                    }
                    ui.label(RichText::new(describe_sources(sources)).color(theme::text_dim()));
                    ui.label(RichText::new("Куда").size(theme::fs(12.0)).color(theme::text_dim()));
                    let r = ui.add(
                        egui::TextEdit::singleline(dest)
                            .id(egui::Id::unique("dlg-dest"))
                            .desired_width(f32::INFINITY),
                    );
                    if fresh {
                        r.request_focus();
                    }
                    if *checked_dest != *dest {
                        *checked_dest = dest.clone();
                        checks.request(dest, opts);
                    }
                    let check = checks.current_result().filter(|r| r.destination == *dest);
                    let conflicts = check.as_ref().and_then(|r| r.conflicts).unwrap_or_default();
                    let disks = check.as_ref().map_or("", |r| r.disks.as_str());
                    if check.is_none() {
                        ui.label(
                            RichText::new("Проверка назначения…")
                                .size(theme::fs(12.0))
                                .color(theme::text_dim()),
                        );
                    } else if check.as_ref().is_some_and(|r| !r.destination_is_dir) {
                        ui.colored_label(theme::danger(), "Папка назначения недоступна");
                    } else if check.as_ref().is_some_and(|r| r.conflicts.is_none()) {
                        ui.label(
                            RichText::new("Не удалось проверить существующие имена")
                                .size(theme::fs(12.0))
                                .color(theme::text_dim()),
                        );
                    } else if conflicts > 0 {
                        ui.label(theme::icon_job(
                            ic::WARNING,
                            &format!("Уже существует: {conflicts}. Что делать?"),
                            13.5,
                            theme::mark(),
                            theme::mark(),
                        ));
                    } else {
                        ui.label(
                            RichText::new("Если имя занято")
                                .size(theme::fs(12.0))
                                .color(theme::text_dim()),
                        );
                    }
                    ops_ui::conflict_row(ui, &mut opts.conflict);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Скорость").size(theme::fs(12.0)).color(theme::text_dim()));
                        ops_ui::speed_combo(ui, "dlg-speed", &mut opts.speed_limit);
                        ui.checkbox(&mut opts.verify, "Проверить копию (xxHash)");
                    });
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut opts.immediate, "Сразу, вне очереди");
                        if !disks.is_empty() {
                            ui.label(theme::icon_job(
                                ic::HARD_DRIVES,
                                disks,
                                12.0,
                                theme::text_faint(),
                                theme::text_dim(),
                            ));
                        }
                    });
                    let label = if *kind == JobKind::Copy {
                        "Копировать"
                    } else {
                        "Переместить"
                    };
                    buttons(ui, label, false, &mut confirm, &mut keep);
                }
                Dialog::Remove {
                    sources,
                    permanent,
                    wipe,
                    passes,
                    remote,
                    show_paths,
                } => {
                    if *permanent {
                        heading(ui, ic::WARNING, "Удалить навсегда?", theme::danger());
                        if let Some((server, path)) = remote {
                            ui.label(RichText::new(format!("Сервер: {server}")).color(theme::text()));
                            ui.label(RichText::new(format!("Папка: {path}")).color(theme::text_dim()));
                        }
                        ui.label(RichText::new(describe_sources(sources)).color(theme::text()));
                        if remote.is_none() {
                            ui.horizontal(|ui| {
                                ui.radio_value(wipe, false, "Быстро, в фоне");
                                ui.radio_value(wipe, true, "С затиранием");
                            });
                        }
                        if remote.is_none() && *wipe {
                            ui.horizontal(|ui| {
                                ui.selectable_value(passes, 1, "1 проход");
                                ui.selectable_value(passes, 3, "3 прохода");
                            });
                            ui.label(
                                RichText::new(
                                    "Содержимое перезаписывается и только потом удаляется. На SSD полной гарантии нет.",
                                )
                                .size(theme::fs(12.0))
                                .color(theme::text_dim()),
                            );
                        } else {
                            ui.label(
                                RichText::new(if remote.is_some() {
                                    "Объекты будут удалены с сервера без корзины."
                                } else {
                                    "Объекты сразу исчезнут из списка. Удаление продолжится в фоне."
                                })
                                .size(theme::fs(12.0))
                                .color(theme::text_dim()),
                            );
                        }
                        ui.label(
                            RichText::new("Будет удалено навсегда. Отменить это действие нельзя.")
                                .color(theme::danger()),
                        );
                    } else {
                        heading(ui, ic::TRASH, "Удалить в корзину?", theme::accent());
                        ui.label(RichText::new(describe_sources(sources)).color(theme::text()));
                        ui.label(RichText::new("Восстановить можно из Корзины Windows.").color(theme::text_dim()));
                    }
                    if !sources.is_empty() {
                        let label = if *show_paths {
                            "Скрыть пути"
                        } else {
                            "Показать все пути"
                        };
                        if ui.small_button(format!("{label} ({})", sources.len())).clicked() {
                            *show_paths = !*show_paths;
                        }
                        if *show_paths {
                            let row_h = 22.0;
                            egui::ScrollArea::vertical()
                                .max_height(220.0)
                                .auto_shrink([false, true])
                                .show_rows(ui, row_h, sources.len(), |ui, range| {
                                    for index in range {
                                        ui.add_sized(
                                            [ui.available_width(), row_h],
                                            egui::Label::new(sources[index].display().to_string()).truncate(),
                                        );
                                    }
                                });
                        }
                    }
                    let label = if *permanent && *wipe && remote.is_none() {
                        "Затереть"
                    } else if *permanent {
                        "Удалить навсегда"
                    } else {
                        "В корзину"
                    };
                    buttons(ui, label, *permanent, &mut confirm, &mut keep);
                    if enter {
                        confirm = true;
                    }
                }
                Dialog::Rename { path, name } => {
                    heading(ui, ic::PENCIL_SIMPLE, "Переименовать", theme::accent());
                    let id = egui::Id::unique("dlg-rename");
                    let r = ui.add(egui::TextEdit::singleline(name).id(id).desired_width(f32::INFINITY));
                    if fresh {
                        // Выделяем имя без расширения, как в Проводнике.
                        let stem_len = if path.is_dir() {
                            name.chars().count()
                        } else {
                            match name.rfind('.') {
                                Some(pos) if pos > 0 => name[..pos].chars().count(),
                                _ => name.chars().count(),
                            }
                        };
                        let mut st = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
                        st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                            egui::text::CCursor::new(0),
                            egui::text::CCursor::new(stem_len),
                        )));
                        st.store(ctx, id);
                        r.request_focus();
                    }
                    buttons(ui, "Переименовать", false, &mut confirm, &mut keep);
                }
                Dialog::MkDir { name, .. } => {
                    heading(ui, ic::FOLDER_PLUS, "Новая папка", theme::folder());
                    let r = ui.add(
                        egui::TextEdit::singleline(name)
                            .id(egui::Id::unique("dlg-mkdir"))
                            .hint_text("Имя папки (можно a\\b\\c)")
                            .desired_width(f32::INFINITY),
                    );
                    if fresh {
                        r.request_focus();
                    }
                    buttons(ui, "Создать", false, &mut confirm, &mut keep);
                }
                Dialog::ArchivePassword { .. } | Dialog::Pack { .. } => {
                    archive_ui(ui,&mut dialog,fresh,&mut confirm,&mut keep);
                }
                Dialog::NewFile { name, .. } => {
                    heading(ui, ic::FILE_PLUS, "Новый файл", theme::accent());
                    let r = ui.add(
                        egui::TextEdit::singleline(name)
                            .id(egui::Id::unique("dlg-newfile"))
                            .hint_text("Имя файла, например заметки.txt")
                            .desired_width(f32::INFINITY),
                    );
                    if fresh {
                        r.request_focus();
                    }
                    buttons(ui, "Создать", false, &mut confirm, &mut keep);
                }
                Dialog::Search {
                    root,
                    query,
                    started,
                    search,
                    selected,
                } => {
                    heading(ui, ic::BINOCULARS, "Поиск файлов", theme::accent());
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("В папке {} и всех вложенных", root.display()))
                                .size(theme::fs(12.0))
                                .color(theme::text_dim()),
                        )
                        .truncate(),
                    );
                    let r = ui.add(
                        egui::TextEdit::singleline(query)
                            .id(egui::Id::unique("dlg-search"))
                            .hint_text("Часть имени или маска: отчёт, *.jpg, фото_20??")
                            .desired_width(f32::INFINITY),
                    );
                    if fresh {
                        r.request_focus();
                    }
                    let running = search.as_mut().is_some_and(Search::poll);
                    let count = search.as_ref().map_or(0, |s| s.results.len());
                    let (up, down) = ui.input_mut(|i| {
                        (
                            i.consume_key(Modifiers::NONE, Key::ArrowUp),
                            i.consume_key(Modifiers::NONE, Key::ArrowDown),
                        )
                    });
                    if down && count > 0 {
                        *selected = (*selected + 1).min(count - 1);
                    }
                    if up {
                        *selected = selected.saturating_sub(1);
                    }
                    ui.horizontal(|ui| {
                        if running {
                            ui.add(egui::Spinner::new().size(theme::fs(13.0)));
                        }
                        let status = match search {
                            None => "Enter — искать".to_string(),
                            Some(_) if count >= strela_core::search::MAX_RESULTS => {
                                format!("Показаны первые {count} — уточните запрос")
                            }
                            Some(_) if running => format!("Найдено {count}, ищу дальше…"),
                            Some(_) if count == 0 => format!("По запросу «{started}» ничего не найдено"),
                            Some(_) => format!("Найдено {count} · ↑↓ — выбрать, Enter — перейти"),
                        };
                        ui.label(RichText::new(status).size(theme::fs(12.0)).color(theme::text_dim()));
                    });
                    let mut go = false;
                    if let Some(s) = search {
                        let row_h = 26.0;
                        egui::ScrollArea::vertical()
                            .max_height(340.0)
                            .auto_shrink([false, true])
                            .show_rows(ui, row_h, count, |ui, range| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                for k in range {
                                    let f = &s.results[k];
                                    let (rect, resp) = ui.allocate_exact_size(
                                        egui::vec2(ui.available_width(), row_h),
                                        egui::Sense::click(),
                                    );
                                    if k == *selected {
                                        ui.painter().rect_filled(rect, 6.0, theme::cursor_bg());
                                        if up || down {
                                            ui.scroll_to_rect(rect, None);
                                        }
                                    } else if resp.hovered() {
                                        ui.painter().rect_filled(rect, 6.0, theme::surface_2());
                                    }
                                    let name = folder_name(&f.path);
                                    let (icon, color) = if f.is_dir {
                                        (ic::FOLDER, theme::folder())
                                    } else {
                                        let ext = f.path.extension().map(|e| e.to_string_lossy().to_lowercase());
                                        theme::file_icon(ext.as_deref().unwrap_or(""))
                                    };
                                    ui.painter().text(
                                        rect.left_center() + egui::vec2(14.0, 0.0),
                                        Align2::CENTER_CENTER,
                                        icon,
                                        FontId::new(theme::fs(15.0), theme::icons()),
                                        color,
                                    );
                                    let half = rect.width() / 2.0;
                                    let g = crate::panel::truncated(
                                        ui,
                                        &name,
                                        FontId::proportional(theme::fs(13.0)),
                                        theme::text(),
                                        half - 36.0,
                                    );
                                    ui.painter().galley(
                                        egui::pos2(rect.left() + 30.0, rect.center().y - g.size().y / 2.0),
                                        g,
                                        theme::text(),
                                    );
                                    // Где лежит — относительно папки поиска.
                                    let place = f
                                        .path
                                        .parent()
                                        .and_then(|d| d.strip_prefix(&*root).ok())
                                        .map(|d| d.display().to_string())
                                        .unwrap_or_default();
                                    let g = crate::panel::truncated(
                                        ui,
                                        &place,
                                        FontId::proportional(theme::fs(12.0)),
                                        theme::text_faint(),
                                        half - 16.0,
                                    );
                                    ui.painter().galley(
                                        egui::pos2(rect.left() + half + 6.0, rect.center().y - g.size().y / 2.0),
                                        g,
                                        theme::text_faint(),
                                    );
                                    if resp.clicked() {
                                        *selected = k;
                                    }
                                    if resp.double_clicked() {
                                        *selected = k;
                                        go = true;
                                    }
                                }
                            });
                    }
                    let ok = if *started == query.trim() && count > 0 {
                        "Перейти"
                    } else {
                        "Искать"
                    };
                    buttons(ui, ok, false, &mut confirm, &mut keep);
                    confirm |= go;
                }
                Dialog::Robocopy(d) => {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    match d.ui(ui, fresh) {
                        robo_ui::Outcome::Run => confirm = true,
                        robo_ui::Outcome::Close => keep = false,
                        robo_ui::Outcome::Stay => {}
                    }
                }
                Dialog::Tools(d) => match d.ui(ui) {
                    tools_ui::Outcome::Close => keep = false,
                    tools_ui::Outcome::Robocopy => {
                        keep = false;
                        open_robo = true;
                    }
                    tools_ui::Outcome::Sync => {
                        keep = false;
                        open_sync = true;
                    }
                    tools_ui::Outcome::Stay => {}
                },
                Dialog::Sync(d) => match d.ui_with_presets(ui, &mut self.sync_presets) {
                    sync_ui::Outcome::Stay => {}
                    sync_ui::Outcome::Close => keep = false,
                    sync_ui::Outcome::Run(plan) => {
                        keep = false;
                        sync_plan = Some((plan, d.left.clone(), d.right.clone()));
                    }
                },
                Dialog::RoboLog(id) => match self.jobs.jobs().iter().find(|j| j.id == *id) {
                    Some(job) => {
                        if robo_ui::log_ui(ui, job) {
                            keep = false;
                        }
                    }
                    None => keep = false,
                },
                Dialog::Settings(st) => match ops_ui::settings_ui(ui, st) {
                    ops_ui::Outcome::Run => confirm = true,
                    ops_ui::Outcome::Close => keep = false,
                    ops_ui::Outcome::Stay => {}
                },
                Dialog::Appearance { look, .. } => match ops_ui::appearance_ui(ui, look) {
                    ops_ui::Outcome::Run => confirm = true,
                    ops_ui::Outcome::Close => keep = false,
                    ops_ui::Outcome::Stay => {}
                },
                Dialog::Connections(d) => match d.ui(ui, &mut self.connections, &mut self.next_conn) {
                    remote_ui::Event::Close => keep = false,
                    remote_ui::Event::Opened(o) => {
                        let a = self.active;
                        self.panels[a].connect_remote(ctx, o.pool, o.start, o.title);
                        keep = false;
                    }
                    remote_ui::Event::None => {}
                },
                Dialog::Conflict { job, q, all } => match ops_ui::conflict_ui(ui, q, all) {
                    Some(ops_ui::ConflictChoice::Answer(action)) => {
                        if let Some(j) = self.jobs.job(*job) {
                            j.answer(Answer {
                                question: q.id,
                                action,
                                all: *all,
                            });
                        }
                        keep = false;
                    }
                    Some(ops_ui::ConflictChoice::CancelJob) => {
                        self.jobs.cancel(*job);
                        keep = false;
                    }
                    None => {
                        // Задание отменили из полосы заданий — вопрос снят.
                        if self.jobs.job(*job).is_none_or(|j| j.question().is_none()) {
                            keep = false;
                        }
                    }
                },
                Dialog::MassRename(d) => match d.ui(ui, fresh) {
                    ops_ui::Outcome::Run => confirm = true,
                    ops_ui::Outcome::Close => keep = false,
                    ops_ui::Outcome::Stay => {}
                },
                Dialog::Duplicates(d) => {
                    if d.ui(ui) { keep = false; }
                }
                Dialog::Customization {columns,hotkeys,keys_tab} => {
                    heading(ui,ic::KEYBOARD,"Клавиши, столбцы и цвета",theme::accent());
                    ui.horizontal(|ui|{
                        ui.selectable_value(keys_tab,false,"Столбцы и цвета");
                        ui.selectable_value(keys_tab,true,"Горячие клавиши");
                    });
                    ui.separator();
                    egui::ScrollArea::both().id_salt(("customize", *keys_tab)).max_height((ctx.content_rect().height()-204.).clamp(90.,430.)).show(ui,|ui|{
                        ui.set_width(ui.available_width());
                        if *keys_tab {hotkeys.ui(ui);} else {columns.ui(ui);}
                    });
                    ui.separator();
                    ui.horizontal(|ui|{
                        if ui.button("Сбросить эту вкладку").clicked() {
                            if *keys_tab {*hotkeys=Default::default();}else{*columns=Default::default();}
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{
                            if ui.add_enabled(hotkeys.validate().is_ok(),egui::Button::new("Сохранить")).clicked(){
                                self.columns=columns.clone();
                                self.columns.apply(ctx);
                                self.hotkeys=hotkeys.clone();
                                keep=false;
                            }
                            if ui.button("Отмена").clicked(){keep=false;}
                        });
                    });
                }
                Dialog::Backup(draft) => {
                    use crate::backup_ui::{show, Action};
                    if self.backup.loaded || self.screenshot.is_some() {
                        let draft=draft.get_or_insert_with(||self.backup.draft(&self.panels[self.active].path,&self.panels[1-self.active].path));
                        let action=egui::ScrollArea::vertical().max_height((ctx.content_rect().height()-70.).max(180.)).show(ui, |ui|{
                            ui.add_enabled_ui(!self.backup.saving, |ui|show(ui,draft,&self.backup.status,self.backup.running())).inner
                        }).inner;
                        match action {
                            Action::Save => if let Err(e)=self.backup.settings_io(ctx,Some(draft.clone())){
                                self.backup.status=format!("Ошибка сохранения: {e}");
                            },
                            Action::Stop => self.backup.stop(),
                            Action::Cancel => keep = false,
                            Action::None => {}
                        }
                    } else {ui.spinner();}
                }
                Dialog::Workspaces => {
                    heading(ui, ic::FOLDERS, "Рабочие пространства", theme::accent());
                    ui.label("Сохраняются пути вкладок обеих панелей. Для серверов и архивов используется локальная папка. Открытие заменяет текущие вкладки.");
                    match self.workspaces.ui(ui, || self.panels.workspace(self.active)) {
                        WorkspaceAction::Stay => {}
                        WorkspaceAction::Close => keep = false,
                        WorkspaceAction::Open(ws) => {
                            if let Some((panels, active)) = Panels::restore(ws, self.show_hidden) {
                                self.panels = panels;
                                self.active = active;
                                self.preview.clear();
                                self.panels.load_visible(ctx);
                                keep = false;
                            } else {
                                self.toast(ctx, "В наборе отсутствуют вкладки одной из панелей", true);
                            }
                        }
                    }
                }
                Dialog::Journal(lines) => {
                    let path = self.jobs.store().map(|s| s.log_path());
                    if ops_ui::journal_ui(ui, lines, path.as_deref()) {
                        keep = false;
                    }
                }
                Dialog::Resume(list) => match ops_ui::resume_ui(ui, list) {
                    Some(true) => confirm = true,
                    Some(false) => {
                        if let Err(e)=self.jobs.discard_pending(std::mem::take(list)){self.toast(ctx,e.to_string(),true);}
                        keep = false;
                    }
                    None => {}
                },
                Dialog::Shortcuts => {
                    heading(ui, ic::KEYBOARD, "Горячие клавиши", theme::accent());
                    egui::ScrollArea::vertical().max_height(440.0).show(ui, |ui| {
                        egui::Grid::new("keys")
                            .num_columns(2)
                            .spacing([24.0, 6.0])
                            .show(ui, |ui| {
                                let nav = [
                                    ("↑ ↓ PgUp PgDn Home End", "Перемещение по списку"),
                                    ("Enter / двойной щелчок", "Открыть"),
                                    ("Insert", "Отметить файл и перейти к следующему"),
                                    (
                                        "Перетаскивание мышью",
                                        "Копировать в папку или другую панель (с Shift — переместить)",
                                    ),
                                    ("Средняя кнопка по папке", "Открыть в новой вкладке"),
                                    ("Боковые кнопки мыши", "Назад / вперёд"),
                                    ("Shift+стрелки / Shift+щелчок", "Отметить диапазон"),
                                    ("Ctrl+щелчок", "Отметить один"),
                                    ("Буквы", "Быстрый переход по имени"),
                                    ("Esc", "Сбросить фильтр / выделение"),
                                ];
                                for (k, t) in nav {
                                    kbd_label(ui, k);
                                    ui.label(RichText::new(t).color(theme::text()));
                                    ui.end_row();
                                }
                                for c in COMMANDS {
                                    kbd_label(ui, &self.hotkeys.label(c.cmd));
                                    ui.label(theme::icon_job(c.icon, c.title, 13.5, theme::text_dim(), theme::text()));
                                    ui.end_row();
                                }
                            });
                    });
                    theme::right_row(ui, |ui| {
                        if ui.button("Закрыть").clicked() {
                            keep = false;
                        }
                    });
                }
            }
        });
        // Esc в окне конфликта — не ответ: задание ждёт, окно остаётся.
        // Esc в окне продолжения — «потом»: записи останутся до следующего запуска.
        if resp.should_close() && !matches!(dialog, Dialog::Conflict { .. }) {
            keep = false;
        }
        // Enter в поле ввода подтверждает.
        // Robocopy запускается только кнопкой: случайный Enter в поле не должен начать зеркалирование.
        // Окна с выбором и настройки — только кнопками.
        if enter
            && !fresh
            && !matches!(
                dialog,
                Dialog::Shortcuts
                    | Dialog::Robocopy(_)
                    | Dialog::Tools(_)
                    | Dialog::Sync(_)
                    | Dialog::RoboLog(_)
                    | Dialog::Settings(_)
                    | Dialog::Appearance { .. }
                    | Dialog::Connections(_)
                    | Dialog::Conflict { .. }
                    | Dialog::MassRename(_)
                    | Dialog::Duplicates(_)
                    | Dialog::Customization { .. }
                    | Dialog::Backup(_)
                    | Dialog::Workspaces
                    | Dialog::Journal(_)
                    | Dialog::Resume(_)
            )
        {
            confirm = true;
        }

        if confirm {
            keep = !self.apply_dialog(ctx, &mut dialog);
        }
        if !keep {
            if let Dialog::ArchivePassword { side, .. } = &dialog {
                if !confirm {
                    self.panels[*side].leave_archive(ctx);
                }
            }
            if let Dialog::Tools(d) = &dialog {
                d.cancel();
            }
            if let Dialog::Sync(d) = &dialog {
                d.cancel();
                self.sync_opts = d.opts.clone();
                self.sync_mode = d.mode;
            }
        }
        if keep {
            self.dialog = Some(dialog);
        }
        if open_robo {
            self.run(ctx, Cmd::Robocopy);
        }
        if open_sync {
            self.run(ctx, Cmd::SyncDirs);
        }
        if let Some((plan, left, right)) = sync_plan {
            self.start_sync(ctx, plan, left, right);
        }
    }

    /// Синхронизация папок: копирование в обе стороны обычной очередью (с заменой), лишнее — в корзину.
    fn start_sync(&mut self, ctx: &egui::Context, plan: strela_core::dircmp::Plan, l: PathBuf, r: PathBuf) {
        let mut n = 0;
        for (pairs, dest) in [(plan.to_right, r), (plan.to_left, l)] {
            if pairs.is_empty() {
                continue;
            }
            let mut opts = self.ops.options();
            // Что заменять, человек уже выбрал в окне построчно.
            opts.conflict = Conflict::Overwrite;
            let sources = pairs.iter().map(|p| p.0.clone()).collect();
            let mut spec = JobSpec::new(JobKind::Copy, sources, Some(dest), opts);
            spec.pairs = Some(pairs);
            self.jobs.start_spec(spec);
            n += 1;
        }
        if !plan.delete.is_empty() {
            let mut opts = self.ops.options();
            opts.immediate = true;
            self.jobs
                .start_spec(JobSpec::new(JobKind::Trash, plan.delete, None, opts));
            n += 1;
        }
        if n > 0 {
            self.toast(ctx, "Синхронизация запущена: ход — в очереди заданий внизу", false);
        }
    }

    /// Возвращает true, если диалог можно закрыть.
    /// Подтверждение диалогов, когда активная панель — сервер.
    fn apply_remote_dialog(&mut self, ctx: &egui::Context, dialog: &Dialog) -> Option<bool> {
        let a = self.active;
        let loc = self.panels[a].remote.clone()?;
        match dialog {
            Dialog::Remove { sources, .. } => {
                // Ровно то, что показано в окне, а не то, где сейчас курсор.
                let items = self.panels[a].remote_items_for(sources);
                if !items.is_empty() {
                    remote::transfer::start_delete(&mut self.jobs, loc.pool, items);
                }
                self.panels[a].clear_marks();
                Some(true)
            }
            Dialog::Rename { path, name } => {
                let name = name.trim();
                if name.is_empty() || name.contains(['\\', '/']) {
                    self.toast(ctx, "Недопустимое имя", true);
                    return Some(false);
                }
                let from = path.to_string_lossy().replace('\\', "/");
                let to = remote::join(&remote::parent(&from), name);
                if to != from {
                    remote::transfer::start_rename(&mut self.jobs, loc.pool, from, to);
                }
                self.panels[a].select_name(name);
                Some(true)
            }
            Dialog::MkDir { dir, name } => {
                let name = name.trim().replace('\\', "/");
                let name = name.trim_matches('/');
                if name.is_empty() {
                    return Some(false);
                }
                let dir = dir.to_string_lossy().replace('\\', "/");
                remote::transfer::start_mkdir(&mut self.jobs, loc.pool, remote::join(&dir, name));
                let first = name.split('/').next().unwrap_or(name).to_string();
                self.panels[a].select_name(&first);
                Some(true)
            }
            _ => None,
        }
    }

    fn apply_dialog(&mut self, ctx: &egui::Context, dialog: &mut Dialog) -> bool {
        let a = self.active;
        if let Some(done) = self.apply_remote_dialog(ctx, dialog) {
            return done;
        }
        match dialog {
            Dialog::Connections(_) | Dialog::Tools(_) | Dialog::Sync(_) => true,
            Dialog::Transfer {
                source_panel,
                kind,
                sources,
                dest,
                opts,
                checks,
                ..
            } => {
                let d = PathBuf::from(dest.trim().trim_matches('"'));
                let check = checks.current_result().filter(|r| r.destination == *dest);
                if check.is_none() {
                    self.toast(ctx, "Проверка назначения ещё выполняется", false);
                    return false;
                }
                if !check.is_some_and(|r| r.destination_is_dir) {
                    self.toast(ctx, format!("Папка не найдена или не отвечает: {}", d.display()), true);
                    return false;
                }
                // Выбор в окне (кроме «вне очереди») запоминается как настройка по умолчанию.
                self.ops.copy.conflict = opts.conflict;
                self.ops.copy.verify = opts.verify;
                self.ops.copy.speed_limit = opts.speed_limit;
                self.jobs
                    .start_spec(JobSpec::new(*kind, sources.as_ref().clone(), Some(d), opts.clone()));
                if let Some(k) = *source_panel {
                    self.panels[k].clear_marks();
                }
                true
            }
            Dialog::Remove {
                sources,
                permanent,
                wipe,
                passes,
                ..
            } => {
                let kind = match (*permanent, *wipe) {
                    (false, _) => JobKind::Trash,
                    (true, false) => JobKind::Delete,
                    (true, true) => JobKind::Wipe,
                };
                let mut opts = self.ops.options();
                opts.wipe_passes = *passes;
                // Корзина и фоновое удаление — сразу, вне очереди копирования.
                opts.immediate = kind != JobKind::Wipe;
                let mut spec = JobSpec::new(kind, sources.clone(), None, opts);
                spec.background = kind == JobKind::Delete;
                self.jobs.start_spec(spec);
                if *permanent {
                    self.ops.delete = if *wipe {
                        DeleteMode::Wipe
                    } else {
                        DeleteMode::Background
                    };
                    self.ops.copy.wipe_passes = *passes;
                }
                self.reload_all(ctx);
                self.panels[a].clear_marks();
                true
            }
            Dialog::Rename { path, name } => {
                let name = name.trim();
                if name.is_empty() || name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
                    self.toast(ctx, "Недопустимое имя", true);
                    return false;
                }
                let target = path.with_file_name(name);
                if target == *path {
                    return true;
                }
                let case_only = target.to_string_lossy().to_lowercase() == path.to_string_lossy().to_lowercase();
                if path_exists(&target) && !case_only {
                    self.toast(ctx, format!("«{name}» уже существует"), true);
                    return false;
                }
                match strela_core::rename::rename_pairs(&[(path.clone(), target.clone())]) {
                    Ok(undo) => {
                        self.undo.push(format!("Переименование «{name}»"), UndoOp::Rename(undo));
                        self.panels[a].select_name(name);
                        self.panels[a].reload(ctx);
                        let o = self.other();
                        if self.panels[o].path == self.panels[a].path {
                            self.panels[o].reload(ctx);
                        }
                        true
                    }
                    Err(e) => {
                        self.toast(ctx, format!("Не удалось переименовать: {e}"), true);
                        false
                    }
                }
            }
            Dialog::MkDir { dir, name } => {
                let name = name.trim();
                if name.is_empty() {
                    return false;
                }
                let target = dir.join(name);
                // Отменять можно только созданную целиком: самая верхняя новая папка.
                let first_new = {
                    let mut p = target.clone();
                    let mut top = None;
                    while !p.exists() && p.starts_with(&*dir) && p != *dir {
                        top = Some(p.clone());
                        if !p.pop() {
                            break;
                        }
                    }
                    top
                };
                match std::fs::create_dir_all(&target) {
                    Ok(()) => {
                        if let Some(top) = first_new {
                            self.undo.push(format!("Новая папка «{name}»"), UndoOp::Create(top));
                        }
                        let first = Path::new(name)
                            .components()
                            .next()
                            .map(|c| c.as_os_str().to_string_lossy().into_owned())
                            .unwrap_or_default();
                        self.panels[a].select_name(&first);
                        self.panels[a].reload(ctx);
                        true
                    }
                    Err(e) => {
                        self.toast(ctx, format!("Не удалось создать папку: {e}"), true);
                        false
                    }
                }
            }
            Dialog::ArchivePassword { side, password } => {
                self.panels[*side].retry_archive_password(ctx, std::mem::take(password));
                true
            }
            Dialog::Pack {
                sources,
                dir,
                name,
                format,
                level,
                mode,
                password,
                update,
            } => {
                if *mode != ArchiveMode::Test && !dir_ok(dir) {
                    self.toast(ctx, "Папка назначения недоступна", true);
                    return false;
                }
                if *mode != ArchiveMode::Pack {
                    if sources.iter().any(|s| !s.is_file()) {
                        self.toast(ctx, "Выберите файлы архивов", true);
                        return false;
                    }
                    for file in sources.iter() {
                        archive::start_read(
                            &mut self.jobs,
                            file.clone(),
                            dir.clone(),
                            self.ops.options(),
                            (!password.is_empty()).then(|| password.clone()),
                            *mode == ArchiveMode::Test,
                        );
                    }
                    self.panels[a].clear_marks();
                    return true;
                }
                if format.single() && (sources.len() != 1 || !sources[0].is_file()) {
                    self.toast(ctx, "Этот формат рассчитан на один файл", true);
                    return false;
                }
                let name = name.trim();
                if name.is_empty() || name.contains(['\\', '/', ':']) {
                    self.toast(ctx, "Недопустимое имя архива", true);
                    return false;
                }
                let name = if archive::format_of(Path::new(name)) == Some(*format) {
                    name.to_string()
                } else {
                    format!("{name}.{}", format.ext())
                };
                let target = dir.join(&name);
                if *update && *format == archive::Format::Rar {
                    if !target.is_file() {
                        self.toast(ctx, "Укажите существующий архив RAR", true);
                        return false;
                    }
                    archive::start_update_rar(&mut self.jobs, sources.clone(), target, *level, self.ops.options());
                    self.panels[a].clear_marks();
                    return true;
                }
                if target.exists() {
                    self.toast(
                        ctx,
                        format!("«{name}» уже есть в этой папке: выберите другое имя"),
                        true,
                    );
                    return false;
                }
                self.pack_format = *format;
                self.pack_level = *level;
                archive::start_pack(&mut self.jobs, sources.clone(), target, *level, self.ops.options());
                self.panels[a].clear_marks();
                self.toast(ctx, format!("Упаковка в «{name}» — ход в полосе заданий"), false);
                true
            }
            Dialog::NewFile { dir, name } => {
                let name = name.trim();
                if name.is_empty() || name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
                    self.toast(ctx, "Недопустимое имя", true);
                    return false;
                }
                // create_new не перезапишет существующий файл.
                match std::fs::File::create_new(dir.join(name)) {
                    Ok(_) => {
                        self.undo
                            .push(format!("Новый файл «{name}»"), UndoOp::Create(dir.join(name)));
                        self.panels[a].select_name(name);
                        self.panels[a].reload(ctx);
                        true
                    }
                    Err(e) => {
                        self.toast(ctx, format!("Не удалось создать файл: {e}"), true);
                        false
                    }
                }
            }
            Dialog::Search {
                root,
                query,
                started,
                search,
                selected,
            } => {
                let q = query.trim().to_string();
                if q.is_empty() {
                    return false;
                }
                // Новый запрос — ищем; тот же — переходим к выбранному результату.
                if q != *started {
                    *started = q.clone();
                    *selected = 0;
                    let repaint = ctx.clone();
                    *search = Some(Search::start(root.clone(), &q, self.show_hidden, move || {
                        repaint.request_repaint()
                    }));
                    return false;
                }
                let Some(found) = search.as_ref().and_then(|s| s.results.get(*selected)) else {
                    return false;
                };
                let (Some(parent), Some(name)) = (found.path.parent(), found.path.file_name()) else {
                    return false;
                };
                let name = name.to_string_lossy().into_owned();
                self.panels[a].go_local(ctx, parent.to_path_buf(), Some(name));
                true
            }
            Dialog::Robocopy(d) => {
                let calls = d.calls();
                if calls.is_empty() {
                    self.toast(ctx, "Нечего копировать", true);
                    return false;
                }
                if d.dest.trim().is_empty() && !d.opts.is_on("/NODD") {
                    self.toast(ctx, "Укажите, куда копировать", true);
                    return false;
                }
                self.robo_opts = d.opts.clone();
                self.jobs.start_robocopy(d.title(), calls, Some(d.dest_path()));
                self.panels[a].clear_marks();
                true
            }
            Dialog::Settings(st) => {
                self.ops = (**st).clone();
                self.jobs.set_max_parallel(self.ops.parallel_limit());
                self.toast(ctx, "Настройки операций сохранены", false);
                true
            }
            Dialog::Appearance { look } => {
                self.apply_appearance(ctx, *look);
                self.toast(ctx, "Внешний вид сохранён", false);
                true
            }
            Dialog::MassRename(d) => {
                d.refresh();
                match strela_core::rename::apply(&d.planned) {
                    Ok(undo) => {
                        let n = undo.len();
                        self.rename_rule = d.rule.clone();
                        self.undo
                            .push(format!("Массовое переименование ({n})"), UndoOp::Rename(undo));
                        self.panels[a].clear_marks();
                        self.reload_all(ctx);
                        self.toast(ctx, format!("Переименовано: {n} · Ctrl+Z — вернуть"), false);
                        true
                    }
                    Err(e) => {
                        self.toast(ctx, format!("Ничего не переименовано: {e}"), true);
                        self.reload_all(ctx);
                        false
                    }
                }
            }
            Dialog::Resume(list) => {
                let n = list.len();
                self.jobs.resume_pending(std::mem::take(list));
                self.toast(ctx, format!("Продолжаю заданий: {n}"), false);
                true
            }
            Dialog::Duplicates(_)
            | Dialog::Customization { .. }
            | Dialog::Backup(_)
            | Dialog::Workspaces
            | Dialog::Shortcuts
            | Dialog::RoboLog(_)
            | Dialog::Conflict { .. }
            | Dialog::Journal(_) => true,
        }
    }
}

impl eframe::App for StrelaApp {
    /// Вкладки и настройки сохраняются часто: при сбое теряются секунды, а не сеанс.
    fn auto_save_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(5)
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.screenshot.is_none() {
            let saving = self.backup.saving;
            let outcome = self.backup.tick(ctx);
            if saving && !self.backup.saving && outcome.is_none() {
                self.toast(ctx, "Расписание сохранено", false);
                if matches!(self.dialog, Some(Dialog::Backup(_))) {
                    self.dialog = None;
                }
            }
            if let Some(error) = outcome {
                let message = self.backup.status.clone();
                if let Some(store) = self.jobs.store() {
                    let status = if error { "сбой: " } else { "" };
                    let time = strela_core::format_time(Some(std::time::SystemTime::now()));
                    if let Err(e) = store.log(&[format!("{time} | Резервное копирование | {status}{message}")])
                    {
                        self.toast(ctx, format!("Ошибка записи журнала: {e}"), true);
                    }
                }
                self.toast(ctx, message, error);
                if !error {
                    self.reload_all(ctx);
                }
            }
        }
        self.preview.set_economy(self.ops.copy.economy);
        self.panels.load_visible(ctx);
        for p in self.panels.all_mut() {
            p.poll();
        }
        if self.measure_on_start && !self.panels[0].is_loading() {
            self.measure_on_start = false;
            self.panels[0].measure_all(ctx);
            // Первый вызов включает сортировку по размеру, второй разворачивает: крупные сверху.
            self.panels[0].resort(SortKey::Size);
            self.panels[0].resort(SortKey::Size);
        }
        if let Some(n) = self.tools_on_start {
            if !self.panels[0].is_loading() {
                self.tools_on_start = None;
                self.run(ctx, Cmd::Tools);
                if let Some(Dialog::Tools(d)) = &mut self.dialog {
                    d.pick(tools_ui::Tool::by_index(n));
                }
            }
        }
        if self.terminal_on_start && !self.panels[0].is_loading() {
            self.terminal_on_start = false;
            self.active = 0;
            self.run(ctx, Cmd::Terminal);
        }
        for k in 0..2 {
            if self.terminals[k].as_mut().is_some_and(|t| t.has_exited()) {
                // Набрали `exit` — терминал закрывается сам.
                self.terminals[k] = None;
            }
        }
        if self.term_focus.is_some_and(|k| self.terminals[k].is_none()) || ctx.text_edit_focused() {
            self.term_focus = None;
        }
        if self.disk_on_start && !self.panels[0].is_loading() {
            self.disk_on_start = false;
            self.active = 0;
            self.run(ctx, Cmd::DiskUsage);
        }
        if self.sync_on_start && !self.panels[0].is_loading() && !self.panels[1].is_loading() {
            self.sync_on_start = false;
            self.run(ctx, Cmd::SyncDirs);
        }
        if self.robo_on_start && !self.panels[0].is_loading() {
            self.robo_on_start = false;
            self.run(ctx, Cmd::Robocopy);
        }
        self.demo_step(ctx);
        if self.editor_on_start.is_some() && !self.panels[0].is_loading() {
            if let Some(name) = self.editor_on_start.take() {
                self.active = 0;
                self.panels[0].select_name(&name);
                self.run(ctx, Cmd::Edit);
                // `--quick-view --editor`: как «Редактировать» из просмотра.
                self.editor_in_panel = self.quick_view && self.editor.is_some();
                if let (Some(q), Some(ed)) = (self.editor_find.take(), self.editor.as_mut()) {
                    ed.demo_find(&q, "let mut");
                }
            }
        }
        // Окно закрывают, а в редакторе есть несохранённое: не закрываем, а предупреждаем.
        if ctx.input(|i| i.viewport().close_requested()) && self.screenshot.is_none() {
            if self.backup.saving {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.toast(ctx, "Дождитесь сохранения расписания", false);
            }
            if self.backup.running() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.toast(
                    ctx,
                    "Идёт резервное копирование. Дождитесь завершения или остановите его в окне расписания.",
                    true,
                );
            }
            if let Some(ed) = self.editor.as_mut().filter(|e| e.has_unsaved()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ed.note_close_attempt();
            }
        }
        // Задание спрашивает про конфликт имён — показать окно (поверх ничего другого).
        if self.dialog.is_none() {
            if let Some((job, q)) = self.jobs.pending_question() {
                self.open_dialog(Dialog::Conflict {
                    job,
                    q: Box::new(q),
                    all: false,
                });
            }
        }
        self.jobs.drain_undo_into(&mut self.undo);
        let now = ctx.input(|i| i.time);
        let finished = self.jobs.take_finished();
        if !finished.is_empty() {
            self.panels.refresh(ctx, |panel| {
                finished.iter().any(|job| match &job.copy_destination {
                    None => true,
                    Some(_) if panel.is_remote() => false,
                    Some(dest) => copy_affects(&panel.path, dest),
                })
            });
            if let Some(d) = self.disk.as_mut() {
                d.settle();
            }
        }
        for f in finished {
            if let JobState::Failed(e) = &f.state {
                self.toast(ctx, e.clone(), true);
            }
            let long = self.ops.notify_after > 0 && f.duration.as_secs() >= self.ops.notify_after as u64;
            if !long || f.state == JobState::Cancelled {
                continue;
            }
            let ok = f.state == JobState::Done && f.errors == 0;
            let text = match &f.state {
                JobState::Done if f.errors == 0 => format!(
                    "{} · {}{}",
                    format_eta(f.duration),
                    if f.bytes > 0 {
                        format_size(f.bytes) + " · "
                    } else {
                        String::new()
                    },
                    "готово"
                ),
                JobState::Done => format!("Готово, ошибок: {} — подробности в журнале (Ctrl+J)", f.errors),
                JobState::Failed(e) => format!("Сбой: {e}"),
                _ => String::new(),
            };
            #[cfg(windows)]
            if let Some(h) = self.hwnd {
                if crate::notify::show(h, &f.title, &text, !ok) {
                    self.notify_until = Some(now + 12.0);
                }
            }
            #[cfg(not(windows))]
            let _ = (&text, ok);
        }
        if let Some(t) = self.notify_until {
            if now >= t {
                self.notify_until = None;
                #[cfg(windows)]
                if let Some(h) = self.hwnd {
                    crate::notify::remove(h);
                }
            } else {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(t - now + 0.1));
            }
        }
        self.jobs.prune(4.0);
        if self.jobs.has_active() {
            let interval = if self.ops.copy.economy { 250 } else { 100 };
            ctx.request_repaint_after(std::time::Duration::from_millis(interval));
        } else if !self.jobs.jobs().is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
        // Ctrl+колесо — масштаб.
        let zd = ctx.input(|i| i.zoom_delta());
        if (zd - 1.0).abs() > 0.0005 && self.palette.is_none() {
            // Плавно: колесо приходит долями за несколько кадров.
            if let Some(Dialog::Appearance { look }) = &mut self.dialog {
                look.zoom = (look.zoom * zd.powf(0.4)).clamp(ZOOM_MIN, ZOOM_MAX);
            } else {
                self.apply_zoom(ctx, self.zoom * zd.powf(0.4));
            }
        }
        if let Some(t) = self.refresh_at {
            if ctx.input(|i| i.time) >= t {
                self.refresh_at = None;
                self.reload_all(ctx);
            }
        }
        // Вернулись в окно — обновить содержимое.
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        if focused && !self.was_focused {
            self.reload_all(ctx);
        }
        self.was_focused = focused;

        // Кнопки не держат фокус: клавиатура принадлежит панелям.
        if !ctx.text_edit_focused() {
            if let Some(id) = ctx.memory(|m| m.focused()) {
                ctx.memory_mut(|m| m.surrender_focus(id));
            }
        }

        // Терминал в фокусе забирает клавиатуру себе (кроме Ctrl+`).
        let term_keys = self.palette.is_none() && self.dialog.is_none() && self.editor.is_none() && self.disk.is_none();
        if let (true, Some(k)) = (term_keys, self.term_focus) {
            if let Some(t) = self.terminals[k].as_mut() {
                t.handle_input(ctx);
            }
        }
        // В диалоге работают только Esc (через Modal) и Enter; при перетаскивании Esc его отменяет.
        if self.palette.is_none()
            && self.dialog.is_none()
            && self.drag.is_none()
            && self.editor.is_none()
            && self.disk.is_none()
        {
            self.handle_keys(ctx);
        }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        #[cfg(windows)]
        if self.hwnd.is_none() {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            self.hwnd = frame.window_handle().ok().and_then(|h| match h.as_raw() {
                RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
                _ => None,
            });
        }
        theme::sync(&ctx);
        self.volumes.refresh(&ctx, &self.favorites);
        if self.editor.is_some() && self.editor_in_panel {
            // Редактор на месте просмотра, вторая панель остаётся на виду.
            self.top_bar(ui);
            self.favorites_bar(ui);
            self.bottom_bar(ui);
            self.jobs_bar(ui);
            self.panels_ui(ui);
        } else if self.disk.is_some() && self.editor.is_none() {
            ui.add_enabled_ui(false, |ui| self.top_bar(ui));
            self.jobs_bar(ui);
            self.disk_ui(ui);
        } else if self.editor.is_some() {
            // Редактор занимает место панелей; шапка (недоступная) и полоса заданий остаются.
            ui.add_enabled_ui(false, |ui| self.top_bar(ui));
            self.jobs_bar(ui);
            self.editor_ui(ui);
        } else {
            self.top_bar(ui);
            self.favorites_bar(ui);
            self.bottom_bar(ui);
            self.jobs_bar(ui);
            self.panels_ui(ui);
        }
        if self.dialog.is_none() {
            if let Some(side) = [self.active, self.other()]
                .into_iter()
                .find(|&side| self.panels[side].needs_archive_password())
            {
                self.open_dialog(Dialog::ArchivePassword {
                    side,
                    password: String::new(),
                });
            }
        }
        self.dialog_ui(&ctx);
        self.palette_ui(&ctx);
        self.toasts_ui(&ctx);

        // Системное меню модальное — показываем после отрисовки кадра.
        if let Some((k, background, shift)) = self.shell_request.take() {
            #[cfg(windows)]
            self.shell_menu(&ctx, frame, k, background, shift);
            #[cfg(not(windows))]
            let _ = (k, background, shift, &frame);
        }

        self.frame += 1;
        if let Some(path) = &self.screenshot {
            if self.frame == 40 {
                let path = path.clone();
                ctx.request_screenshot(move |img| {
                    if let Err(e) = crate::save_png(&path, &img) {
                        eprintln!("screenshot: {e}");
                    }
                    std::process::exit(0);
                });
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        let look = self.appearance();
        let mut columns = self.columns.clone();
        columns.show_type = look.show_type;
        eframe::set_value(
            storage,
            "strela",
            &Saved {
                left: Some(self.panels[0].path.clone()),
                right: Some(self.panels[1].path.clone()),
                active: self.active,
                show_hidden: self.show_hidden,
                favorites: self.favorites.clone(),
                split: self.split,
                zoom: look.zoom,
                view: look.view,
                left_tabs: self.panels.tab_paths(0),
                right_tabs: self.panels.tab_paths(1),
                theme: look.mode,
                robocopy: Some(self.robo_opts.clone()),
                ops: self.ops.clone(),
                sync_presets: self.sync_presets.clone(),
                columns,
                hotkeys: self.hotkeys.clone(),
                workspaces: self.workspaces.clone(),
                rename_rule: self.rename_rule.clone(),
                connections: self.connections.clone(),
                next_conn: self.next_conn,
                editor_wrap: self.editor_prefs.wrap,
                editor_tab_char: self.editor_prefs.tab_char,
            },
        );
    }
}

// ---------- мелкие виджеты ----------

fn project_link(ui: &mut Ui, compact: bool) {
    let text = if compact {
        format!("{} · GitHub · © Mikhail Bandurkin", crate::VERSION)
    } else {
        "GitHub · © Mikhail Bandurkin".to_owned()
    };
    ui.hyperlink_to(RichText::new(text).size(theme::fs(11.)), REPO_URL);
}

fn icon_button(ui: &mut Ui, icon: &str, tip: &str) -> egui::Response {
    ui.add(
        egui::Button::new(theme::icon(icon).size(theme::fs(16.0)).color(theme::text_dim()))
            .frame(false)
            .min_size(egui::vec2(28.0, 28.0)),
    )
    .on_hover_text(tip)
}

fn kbd(ui: &Ui, pos: egui::Pos2, text: &str, align: Align2) {
    let font = FontId::proportional(theme::fs(11.5));
    let g = ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), font, theme::text_dim()));
    let size = g.size() + egui::vec2(12.0, 6.0);
    let rect = align.anchor_size(pos, size);
    ui.painter().rect(
        rect,
        5.0,
        theme::surface_2(),
        Stroke::new(1.0, theme::border()),
        egui::StrokeKind::Inside,
    );
    ui.painter()
        .galley(rect.min + egui::vec2(6.0, 3.0), g, theme::text_dim());
}

fn kbd_label(ui: &mut Ui, text: &str) {
    egui::Frame::new()
        .fill(theme::surface_2())
        .stroke(Stroke::new(1.0, theme::border()))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(theme::fs(12.0)).color(theme::text_dim()));
        });
}

/// «SSD → HDD · 1 поток» — чем будет копироваться.
fn disks_line(sources: &[PathBuf], dest: &Path, opts: &CopyOptions) -> String {
    use strela_core::sys::{disk_kind, DiskKind};
    let src = sources
        .first()
        .and_then(|s| s.parent())
        .map(disk_kind)
        .unwrap_or_default();
    let dst = disk_kind(dest);
    let kind = opts.disk.unwrap_or_else(|| DiskKind::slowest(src, dst));
    let n = if opts.threads > 0 { opts.threads } else { kind.workers() };
    let word = match n {
        1 => "поток",
        2..=4 => "потока",
        _ => "потоков",
    };
    if src == DiskKind::Unknown && dst == DiskKind::Unknown && opts.disk.is_none() {
        format!("{n} {word}")
    } else {
        format!("{} → {} · {n} {word}", src.title(), dst.title())
    }
}

pub fn heading_pub(ui: &mut Ui, icon: &str, title: &str, color: Color32) {
    heading(ui, icon, title, color);
}

fn heading(ui: &mut Ui, icon: &str, title: &str, color: Color32) {
    ui.horizontal(|ui| {
        ui.label(theme::icon(icon).size(theme::fs(20.0)).color(color));
        ui.label(
            RichText::new(title)
                .family(theme::semibold())
                .size(theme::fs(17.0))
                .color(theme::text()),
        );
    });
}

fn buttons(ui: &mut Ui, ok: &str, danger: bool, confirm: &mut bool, keep: &mut bool) {
    ui.add_space(4.0);
    theme::right_row(ui, |ui| {
        let fill = if danger {
            Color32::from_rgb(0xC9, 0x3C, 0x3C)
        } else {
            theme::accent()
        };
        let b = egui::Button::new(RichText::new(ok).color(Color32::WHITE).family(theme::semibold()))
            .fill(fill)
            .min_size(egui::vec2(110.0, 32.0));
        if ui.add(b).clicked() {
            *confirm = true;
        }
        if ui
            .add(egui::Button::new("Отмена").min_size(egui::vec2(90.0, 32.0)))
            .clicked()
        {
            *keep = false;
        }
        ui.label(
            RichText::new("Enter — подтвердить · Esc — отмена")
                .size(theme::fs(11.5))
                .color(theme::text_faint()),
        );
    });
}

/// Принимаем весь набор или отклоняем целиком. В очередь передаём только пути.
fn external_sources<'a>(paths: impl Iterator<Item = &'a Path>) -> Option<Vec<PathBuf>> {
    let mut seen = std::collections::HashSet::new();
    let mut sources = Vec::new();
    for path in paths {
        if !path.is_absolute()
            || path.file_name().is_none()
            || path.components().any(|c| c == std::path::Component::ParentDir)
        {
            return None;
        }
        if seen.insert(path) {
            sources.push(path.to_owned());
        }
    }
    (!sources.is_empty()).then_some(sources)
}

/// Панель как цель перетаскивания: прямоугольник, папка под указателем, папка панели.
type DropSlot = (egui::Rect, Option<PathBuf>, PathBuf);

/// Куда упадут перетаскиваемые файлы: в папку под указателем, иначе в папку панели.
/// `None`, если указатель вне панелей или бросать туда бессмысленно.
fn drop_target(pos: egui::Pos2, panels: &[DropSlot], sources: &[PathBuf]) -> Option<PathBuf> {
    let (_, hover, path) = panels.iter().find(|(r, ..)| r.contains(pos))?;
    let dest = hover.clone().unwrap_or_else(|| path.clone());
    // В себя, внутрь себя и «туда же, где лежит» — не перетаскивание.
    let pointless = sources
        .iter()
        .any(|s| dest.starts_with(s) || s.parent() == Some(dest.as_path()));
    (!pointless).then_some(dest)
}

/// «9 с», «3 мин 05 с», «1 ч 20 мин».
fn format_eta(d: std::time::Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=59 => format!("{} с", s.max(1)),
        60..=3599 => format!("{} мин {:02} с", s / 60, s % 60),
        _ => format!("{} ч {:02} мин", s / 3600, s % 3600 / 60),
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

/// Имя папки для подписи; у корня диска — сам путь («C:\\»).
fn folder_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

fn open_in_explorer(dir: &Path, select: Option<&Path>) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let mut c = std::process::Command::new("explorer.exe");
        match select {
            Some(p) => {
                use std::os::windows::process::CommandExt;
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

/// Текст из буфера обмена (для вставки правым щелчком в терминал).
fn clipboard_text() -> Option<String> {
    #[cfg(windows)]
    {
        // CF_UNICODETEXT напрямую, без отдельного процесса и консольного окна.
        clipboard_win::get_clipboard_string().ok()
    }
    #[cfg(not(windows))]
    None
}

fn open_terminal(dir: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        let wt = std::process::Command::new("wt.exe").arg("-d").arg(dir).spawn();
        if wt.is_ok() {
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
        std::process::Command::new("x-terminal-emulator")
            .current_dir(dir)
            .spawn()
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, Rect};

    #[test]
    fn workspace_restores_tab_order_and_active_side_without_disk_io() {
        let ws = Workspace {
            tabs: [vec!["one".into(), "two".into()], vec!["three".into()]],
            current: [1, 0],
            active: 1,
        };
        let (panels, active) = Panels::restore(ws.clone(), true).unwrap();
        assert_eq!(panels.workspace(active), ws);
        assert!(!panels[0].is_loading());
        assert!(Panels::restore(Workspace::default(), true).is_none());
    }

    #[test]
    fn lazy_tabs_load_when_selected_and_defer_refresh() {
        let ctx = egui::Context::default();
        let root = tempfile::tempdir().unwrap();
        let side = || Side {
            tabs: vec![
                Panel::new_lazy(root.path().into(), false),
                Panel::new_lazy(root.path().into(), false),
            ],
            cur: 0,
        };
        let mut panels = Panels {
            sides: [side(), side()],
        };
        panels.load_visible(&ctx);
        assert!(!panels[0].needs_reload);
        assert!(panels.sides[0].tabs[1].needs_reload);
        assert!(!panels.sides[0].tabs[1].is_loading());
        panels.sides[0].cur = 1;
        panels.load_visible(&ctx);
        assert!(panels[0].is_loading());
        panels.refresh(&ctx, |_| true);
        assert!(panels.sides[0].tabs[0].needs_reload);
        assert!(!panels[0].needs_reload);
        let dest = root.path().join("out");
        assert!(copy_affects(&dest.join("nested"), &dest));
        assert!(!copy_affects(&root.path().join("other"), &dest));
    }

    #[test]
    fn balance_defaults_preserve_explicit_appearance_settings() {
        let fresh = Saved::default();
        assert_eq!(fresh.theme, ThemeMode::Light);
        assert_eq!(fresh.view.density, theme::Density::Roomy);
        assert!(!fresh.columns.show_type);
        let saved: Saved = serde_json::from_str(
            r#"{
            "theme":"Dark", "view":{"compact":true,"density":"Compact"},
            "columns":{"show_type":true,"show_size":false}
        }"#,
        )
        .unwrap();
        assert_eq!(saved.theme, ThemeMode::Dark);
        assert_eq!(saved.view.density, theme::Density::Compact);
        assert!(saved.view.compact && saved.columns.show_type && !saved.columns.show_size);
    }

    #[test]
    fn favorites_reorder() {
        let mv = |from, slot| {
            let mut v = vec![0, 1, 2, 3];
            fav_move(&mut v, from, slot);
            v
        };
        assert_eq!(mv(0, 4), [1, 2, 3, 0]);
        assert_eq!(mv(3, 0), [3, 0, 1, 2]);
        assert_eq!(mv(1, 3), [0, 2, 1, 3]);
        assert_eq!(mv(2, 2), [0, 1, 2, 3]);
        assert_eq!(mv(2, 3), [0, 1, 2, 3]);
        let rects: Vec<Rect> = (0..3)
            .map(|k| Rect::from_min_size(pos2(k as f32 * 100.0, 0.0), egui::vec2(90.0, 24.0)))
            .collect();
        assert_eq!(fav_drop_slot(&rects, pos2(10.0, 10.0)), Some(0));
        assert_eq!(fav_drop_slot(&rects, pos2(80.0, 10.0)), Some(1));
        assert_eq!(fav_drop_slot(&rects, pos2(500.0, 10.0)), Some(3));
    }

    fn slots() -> Vec<DropSlot> {
        vec![
            (
                Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 100.0)),
                None,
                PathBuf::from("/a"),
            ),
            (
                Rect::from_min_max(pos2(110.0, 0.0), pos2(210.0, 100.0)),
                Some(PathBuf::from("/b/inner")),
                PathBuf::from("/b"),
            ),
        ]
    }

    #[test]
    fn explorer_files_keep_order_and_reject_invalid_batches() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("файл 1.txt");
        let b = tmp.path().join("Папка");
        let paths = [a.as_path(), b.as_path(), a.as_path()];
        assert_eq!(external_sources(paths.into_iter()).unwrap(), vec![a.clone(), b]);
        assert!(external_sources([a.as_path(), Path::new("относительный")].into_iter()).is_none());
        assert!(external_sources([tmp.path().join("../other").as_path()].into_iter()).is_none());
        assert!(external_sources(std::iter::empty()).is_none());
    }

    #[test]
    fn drop_goes_to_folder_under_pointer_or_to_panel_folder() {
        let src = [PathBuf::from("/a/file.txt")];
        assert_eq!(
            drop_target(pos2(150.0, 50.0), &slots(), &src),
            Some(PathBuf::from("/b/inner"))
        );
        let mut s = slots();
        s[1].1 = None;
        assert_eq!(drop_target(pos2(150.0, 50.0), &s, &src), Some(PathBuf::from("/b")));
    }

    #[test]
    fn drop_outside_panels_or_onto_own_folder_is_ignored() {
        let src = [PathBuf::from("/a/file.txt")];
        assert_eq!(drop_target(pos2(105.0, 50.0), &slots(), &src), None, "между панелями");
        assert_eq!(drop_target(pos2(50.0, 50.0), &slots(), &src), None, "та же папка");
    }

    #[test]
    fn eta_is_readable() {
        let d = std::time::Duration::from_secs;
        assert_eq!(format_eta(d(9)), "9 с");
        assert_eq!(format_eta(d(185)), "3 мин 05 с");
        assert_eq!(format_eta(d(4800)), "1 ч 20 мин");
    }

    #[test]
    fn folder_cannot_be_dropped_into_itself() {
        let src = [PathBuf::from("/b/inner")];
        assert_eq!(drop_target(pos2(150.0, 50.0), &slots(), &src), None);
    }
}

/// Слот вставки (0..=len) для перетаскиваемой закладки: перед ближайшей
/// к курсору кнопкой или после неё. Кнопки могут переноситься на вторую строку.
fn fav_drop_slot(rects: &[egui::Rect], pos: egui::Pos2) -> Option<usize> {
    let (k, r) = rects
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| a.distance_sq_to_pos(pos).total_cmp(&b.distance_sq_to_pos(pos)))?;
    Some(if pos.x < r.center().x { k } else { k + 1 })
}

/// Переносит элемент `from` в слот `slot` (слот считается до удаления элемента).
fn fav_move<T>(v: &mut Vec<T>, from: usize, slot: usize) {
    if from >= v.len() || slot > v.len() || slot == from || slot == from + 1 {
        return;
    }
    let item = v.remove(from);
    let to = if slot > from { slot - 1 } else { slot };
    v.insert(to, item);
}
