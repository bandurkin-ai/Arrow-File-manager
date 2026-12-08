//! Главное окно: две панели, команды, диалоги, палитра, задачи.

use std::path::{Path, PathBuf};

use egui::{Align2, Color32, CornerRadius, FontId, Key, Modifiers, RichText, Stroke, Ui};
use serde::{Deserialize, Serialize};
use strela_core::{format_size, list_drives, Conflict, JobKind, JobManager, JobState, SortKey};

use crate::commands::{self, info, Cmd, BINDINGS, COMMANDS};
use crate::panel::{Panel, PanelAction};
use crate::theme;
use egui_phosphor::regular as ic;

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
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            left: None,
            right: None,
            active: 0,
            show_hidden: false,
            favorites: Vec::new(),
            split: 0.5,
            zoom: 1.0,
        }
    }
}

const ZOOM_MIN: f32 = 0.6;
const ZOOM_MAX: f32 = 2.5;
const SPLIT_MIN: f32 = 0.15;
const SPLIT_MAX: f32 = 0.85;

pub struct Options {
    pub left: Option<PathBuf>,
    pub right: Option<PathBuf>,
    pub screenshot: Option<PathBuf>,
    pub palette: bool,
}

enum Dialog {
    Transfer {
        kind: JobKind,
        sources: Vec<PathBuf>,
        dest: String,
        conflict: Conflict,
        conflicts: usize,
        checked_dest: String,
    },
    Remove {
        sources: Vec<PathBuf>,
        permanent: bool,
    },
    Rename {
        path: PathBuf,
        name: String,
    },
    MkDir {
        dir: PathBuf,
        name: String,
    },
    Shortcuts,
}

#[derive(Clone)]
enum PItem {
    Cmd(Cmd),
    Go(PathBuf),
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
    panels: [Panel; 2],
    active: usize,
    jobs: JobManager,
    last_gen: u64,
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
    split: f32,
    zoom: f32,
    /// Отложенный показ системного меню: (панель, фон папки, Shift).
    shell_request: Option<(usize, bool, bool)>,
    /// Повторное обновление после команды оболочки (она может работать асинхронно).
    refresh_at: Option<f64>,
}

fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" }))
}

fn valid_dir(p: Option<PathBuf>) -> Option<PathBuf> {
    p.filter(|p| p.is_dir())
}

impl StrelaApp {
    pub fn new(cc: &eframe::CreationContext<'_>, opts: Options) -> Self {
        theme::setup_fonts(&cc.egui_ctx);
        theme::apply(&cc.egui_ctx);
        let saved: Saved = cc
            .storage
            .and_then(|s| eframe::get_value(s, "strela"))
            .unwrap_or_default();
        let home = home_dir();
        let left = valid_dir(opts.left)
            .or_else(|| valid_dir(saved.left))
            .unwrap_or_else(|| home.clone());
        let right = valid_dir(opts.right)
            .or_else(|| valid_dir(saved.right))
            .unwrap_or_else(|| {
                let dl = home.join("Downloads");
                if dl.is_dir() {
                    dl
                } else {
                    home.clone()
                }
            });
        let ctx = cc.egui_ctx.clone();
        let repaint = cc.egui_ctx.clone();
        let show_hidden = saved.show_hidden;
        let zoom = if saved.zoom.is_finite() {
            saved.zoom.clamp(ZOOM_MIN, ZOOM_MAX)
        } else {
            1.0
        };
        // Ctrl+= / Ctrl+− / Ctrl+0 обрабатываем сами: с подсказкой и сохранением.
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        cc.egui_ctx.set_zoom_factor(zoom);
        let split = if saved.split.is_finite() {
            saved.split.clamp(SPLIT_MIN, SPLIT_MAX)
        } else {
            0.5
        };
        Self {
            panels: [
                Panel::new(&ctx, left, show_hidden),
                Panel::new(&ctx, right, show_hidden),
            ],
            active: saved.active.min(1),
            jobs: JobManager::new(move || repaint.request_repaint()),
            last_gen: 0,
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
            split,
            zoom,
            shell_request: None,
            refresh_at: None,
        }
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

    fn run(&mut self, ctx: &egui::Context, cmd: Cmd) {
        let a = self.active;
        match cmd {
            Cmd::Open => {
                if let Err(e) = self.panels[a].open_cursor(ctx) {
                    self.toast(ctx, e, true);
                }
            }
            Cmd::Up => self.panels[a].up(ctx),
            Cmd::Back => self.panels[a].back(ctx),
            Cmd::Forward => self.panels[a].forward(ctx),
            Cmd::Home => self.panels[a].navigate(ctx, home_dir(), None),
            Cmd::Copy | Cmd::Move => {
                let sources = self.panels[a].targets();
                if sources.is_empty() {
                    return;
                }
                let kind = if cmd == Cmd::Copy { JobKind::Copy } else { JobKind::Move };
                let dest = self.panels[self.other()].path.display().to_string();
                self.open_dialog(Dialog::Transfer {
                    kind,
                    sources,
                    dest,
                    conflict: Conflict::Rename,
                    conflicts: 0,
                    checked_dest: String::new(),
                });
            }
            Cmd::Trash | Cmd::Delete => {
                let sources = self.panels[a].targets();
                if !sources.is_empty() {
                    self.open_dialog(Dialog::Remove {
                        sources,
                        permanent: cmd == Cmd::Delete,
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
                let dir = self.panels[a].path.clone();
                self.open_dialog(Dialog::MkDir {
                    dir,
                    name: String::new(),
                });
            }
            Cmd::Refresh => {
                for p in &mut self.panels {
                    p.reload(ctx);
                }
            }
            Cmd::ToggleHidden => {
                self.show_hidden = !self.show_hidden;
                for p in &mut self.panels {
                    p.show_hidden = self.show_hidden;
                    p.reload(ctx);
                }
                let t = if self.show_hidden {
                    "Скрытые файлы показаны"
                } else {
                    "Скрытые файлы спрятаны"
                };
                self.toast(ctx, t, false);
            }
            Cmd::SwitchPanel => self.active = self.other(),
            Cmd::SwapPanels => {
                self.panels.swap(0, 1);
                self.active = self.other();
            }
            Cmd::SamePath => {
                let p = self.panels[a].path.clone();
                let o = self.other();
                self.panels[o].navigate(ctx, p, None);
            }
            Cmd::Filter => self.panels[a].open_filter(),
            Cmd::EditPath => self.panels[a].open_path_edit(),
            Cmd::SelectAll => self.panels[a].select_all(),
            Cmd::InvertSelection => self.panels[a].invert_selection(),
            Cmd::ClearSelection => self.panels[a].marked.clear(),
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
            Cmd::Terminal => {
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

    fn apply_zoom(&mut self, ctx: &egui::Context, z: f32) {
        let z = z.clamp(ZOOM_MIN, ZOOM_MAX);
        if (z - self.zoom).abs() < 0.001 {
            return;
        }
        self.zoom = z;
        ctx.set_zoom_factor(z);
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
            if targets.len() == 1 && targets[0].is_dir() {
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
                for p in &mut self.panels {
                    p.reload(ctx);
                }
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
            for (m, k, c) in BINDINGS {
                let nav_only = matches!(
                    c,
                    Cmd::Up | Cmd::SwitchPanel | Cmd::Trash | Cmd::Rename | Cmd::SelectAll
                ) || (*m == Modifiers::NONE);
                if text_focus && nav_only && *c != Cmd::Palette {
                    continue;
                }
                if i.consume_key(*m, *k) {
                    fired.push(*c);
                }
            }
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
                self.panels[a].navigate(ctx, p, None);
            }
        }
        if !ctx.text_edit_focused() {
            let page = (ctx.content_rect().height() / theme::ROW_H) as usize / 2;
            let a = self.active;
            if let Some(c) = self.panels[a].handle_keys(ctx, page) {
                self.run(ctx, c);
            }
        }
    }

    // ---------- отрисовка ----------

    fn top_bar(&mut self, ui: &mut Ui) {
        egui::Panel::top("top")
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin {
                left: 14,
                right: 14,
                top: 10,
                bottom: 6,
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    // Логотип.
                    let (r, _) = ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::hover());
                    ui.painter().rect_filled(r, 7.0, theme::ACCENT);
                    ui.painter().text(
                        r.center(),
                        Align2::CENTER_CENTER,
                        ic::ARROW_RIGHT,
                        FontId::new(15.0, theme::fill_family()),
                        Color32::WHITE,
                    );
                    ui.label(
                        RichText::new("Стрела")
                            .family(theme::semibold())
                            .size(15.0)
                            .color(theme::TEXT),
                    );
                    ui.add_space(12.0);

                    // Диски.
                    for d in list_drives_cached(ui.ctx()) {
                        let a = self.active;
                        let current = self.panels[a].path.starts_with(&d.root);
                        let tc = if current { theme::TEXT } else { theme::TEXT_DIM };
                        let text = theme::icon_job(ic::HARD_DRIVE, &d.label, 12.5, theme::TEXT_DIM, tc);
                        let mut b = egui::Button::new(text).min_size(egui::vec2(0.0, 26.0));
                        b = if current {
                            b.fill(theme::SURFACE_3)
                        } else {
                            b.fill(theme::SURFACE)
                        };
                        let mut r = ui.add(b);
                        if let (Some(f), Some(t)) = (d.free, d.total) {
                            r = r.on_hover_text(format!("Свободно {} из {}", format_size(f), format_size(t)));
                        }
                        if r.clicked() {
                            self.panels[a].navigate(ui.ctx(), d.root.clone(), None);
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let eye = if self.show_hidden { ic::EYE } else { ic::EYE_SLASH };
                        if icon_button(ui, eye, "Скрытые файлы (Ctrl+H)").clicked() {
                            self.run(ui.ctx(), Cmd::ToggleHidden);
                        }
                        if icon_button(ui, ic::KEYBOARD, "Горячие клавиши (F1)").clicked() {
                            self.run(ui.ctx(), Cmd::Shortcuts);
                        }
                        ui.add_space(6.0);
                        // Кнопка-поиск палитры в стиле VS Code.
                        let w = (ui.available_width() * 0.6).clamp(180.0, 420.0);
                        let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 28.0), egui::Sense::click());
                        let hovered = resp.hovered();
                        ui.painter().rect(
                            rect,
                            8.0,
                            if hovered { theme::SURFACE_2 } else { theme::SURFACE },
                            Stroke::new(1.0, theme::BORDER),
                            egui::StrokeKind::Inside,
                        );
                        ui.painter().text(
                            rect.left_center() + egui::vec2(12.0, 0.0),
                            Align2::LEFT_CENTER,
                            ic::MAGNIFYING_GLASS,
                            FontId::new(14.0, theme::icons()),
                            theme::TEXT_DIM,
                        );
                        ui.painter().text(
                            rect.left_center() + egui::vec2(34.0, 0.0),
                            Align2::LEFT_CENTER,
                            "Команды и переходы…",
                            FontId::proportional(13.0),
                            theme::TEXT_DIM,
                        );
                        kbd(
                            ui,
                            rect.right_center() - egui::vec2(10.0, 0.0),
                            "Ctrl+P",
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
        enum Act {
            Go(usize, PathBuf),
            Remove(usize),
            Shift(usize, isize),
        }
        let mut act = None;
        egui::Panel::top("favs")
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin {
                left: 14,
                right: 14,
                top: 0,
                bottom: 6,
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                    let star = RichText::new(ic::STAR)
                        .family(theme::fill_family())
                        .size(13.0)
                        .color(theme::MARK);
                    ui.label(star)
                        .on_hover_text("Избранное: Ctrl+B — добавить текущую папку, Ctrl+1…9 — перейти");
                    if self.favorites.is_empty() {
                        ui.label(
                            RichText::new("Избранное пусто · Ctrl+B или ☆ в строке пути добавляет папку")
                                .size(12.0)
                                .color(theme::TEXT_FAINT),
                        );
                        return;
                    }
                    let a = self.active;
                    let n = self.favorites.len();
                    for (k, p) in self.favorites.iter().enumerate() {
                        let exists = p.is_dir();
                        let current = self.panels[a].path == *p;
                        let tc = if !exists {
                            theme::TEXT_FAINT
                        } else if current {
                            theme::TEXT
                        } else {
                            theme::TEXT_DIM
                        };
                        let icon_c = if exists { theme::FOLDER } else { theme::TEXT_FAINT };
                        let text = theme::icon_job(ic::FOLDER_SIMPLE, &folder_name(p), 12.5, icon_c, tc);
                        let mut b = egui::Button::new(text).min_size(egui::vec2(0.0, 24.0));
                        b = if current {
                            b.fill(theme::SURFACE_3)
                        } else {
                            b.fill(theme::SURFACE)
                        };
                        let mut tip = p.display().to_string();
                        if k < 9 {
                            tip.push_str(&format!("\nCtrl+{} · средняя кнопка — в другой панели", k + 1));
                        }
                        if !exists {
                            tip.push_str("\nПапка недоступна");
                        }
                        let r = ui.add(b).on_hover_text(tip);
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
                                    theme::TEXT_DIM,
                                    theme::TEXT,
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
                                        theme::TEXT_DIM,
                                        theme::TEXT,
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
                                        theme::TEXT_DIM,
                                        theme::TEXT,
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
                                    theme::TEXT_DIM,
                                    theme::DANGER,
                                ))
                                .clicked()
                            {
                                act = Some(Act::Remove(k));
                                ui.close();
                            }
                        });
                    }
                });
            });
        let ctx = ui.ctx().clone();
        match act {
            Some(Act::Go(k, p)) => {
                if p.is_dir() {
                    self.panels[k].navigate(&ctx, p, None);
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
            None => {}
        }
    }

    fn bottom_bar(&mut self, ui: &mut Ui) {
        egui::Panel::bottom("fkeys")
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin {
                left: 12,
                right: 12,
                top: 4,
                bottom: 8,
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for (key, cmd, label) in [
                        ("F2", Cmd::Rename, "Имя"),
                        ("F5", Cmd::Copy, "Копировать"),
                        ("F6", Cmd::Move, "Переместить"),
                        ("F7", Cmd::MkDir, "Папка"),
                        ("F8", Cmd::Trash, "В корзину"),
                        ("Ctrl+F", Cmd::Filter, "Фильтр"),
                        ("Ctrl+P", Cmd::Palette, "Команды"),
                    ] {
                        let job = {
                            let mut j = egui::text::LayoutJob::default();
                            j.append(
                                key,
                                0.0,
                                egui::TextFormat {
                                    font_id: FontId::new(12.0, theme::semibold()),
                                    color: theme::ACCENT,
                                    ..Default::default()
                                },
                            );
                            j.append(
                                label,
                                7.0,
                                egui::TextFormat {
                                    font_id: FontId::proportional(12.5),
                                    color: theme::TEXT_DIM,
                                    ..Default::default()
                                },
                            );
                            j
                        };
                        let b = egui::Button::new(job)
                            .fill(theme::SURFACE)
                            .min_size(egui::vec2(0.0, 26.0));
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
        egui::Panel::bottom("jobs")
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin {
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
                        .fill(theme::SURFACE)
                        .stroke(Stroke::new(1.0, theme::BORDER))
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
                                    JobState::Done if p.errors.is_empty() => (ic::CHECK_CIRCLE, theme::SUCCESS),
                                    JobState::Done | JobState::Failed(_) => (ic::WARNING, theme::DANGER),
                                    JobState::Cancelled => (ic::X_CIRCLE, theme::TEXT_DIM),
                                    _ => match job.kind {
                                        JobKind::Copy => (ic::COPY, theme::ACCENT),
                                        JobKind::Move => (ic::ARROWS_LEFT_RIGHT, theme::ACCENT),
                                        _ => (ic::TRASH, theme::ACCENT),
                                    },
                                };
                                ui.label(theme::icon(icon).size(16.0).color(color));
                                let mut title = RichText::new(&job.title).color(theme::TEXT);
                                if !p.state.is_finished() {
                                    title = title.family(theme::semibold());
                                }
                                ui.add(egui::Label::new(title).truncate());
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if p.state.is_finished() {
                                        if icon_button(ui, ic::X, "Скрыть").clicked() {
                                            dismiss = Some(job.id);
                                        }
                                    } else if icon_button(ui, ic::STOP, "Отменить").clicked() {
                                        cancel = Some(job.id);
                                    }
                                    let status = match &p.state {
                                        JobState::Scanning => "Подсчёт…".to_string(),
                                        JobState::Running => {
                                            let secs = job.started.elapsed().as_secs_f64().max(0.1);
                                            let speed = p.done_bytes as f64 / secs;
                                            if p.total_bytes > 0 {
                                                format!(
                                                    "{} из {} · {}/с",
                                                    format_size(p.done_bytes),
                                                    format_size(p.total_bytes),
                                                    format_size(speed as u64)
                                                )
                                            } else {
                                                format!("{} из {}", p.done_items, p.total_items)
                                            }
                                        }
                                        JobState::Done if p.errors.is_empty() => "Готово".into(),
                                        JobState::Done => {
                                            format!("Готово, ошибок: {}", p.errors.len())
                                        }
                                        JobState::Cancelled => "Отменено".into(),
                                        JobState::Failed(e) => format!("Ошибка: {e}"),
                                    };
                                    let r = ui.label(RichText::new(status).size(12.0).color(theme::TEXT_DIM));
                                    if !p.errors.is_empty() {
                                        let list = p.errors.iter().take(15).cloned().collect::<Vec<_>>().join("\n");
                                        r.on_hover_text(list);
                                    }
                                });
                            });
                            if !p.state.is_finished() {
                                ui.add_space(4.0);
                                let bar = egui::ProgressBar::new(p.fraction())
                                    .desired_height(6.0)
                                    .fill(theme::ACCENT)
                                    .corner_radius(CornerRadius::same(3));
                                ui.add(bar);
                                if !p.current.is_empty() {
                                    ui.add(
                                        egui::Label::new(RichText::new(&p.current).size(11.5).color(theme::TEXT_FAINT))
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
        if let Some(id) = dismiss {
            self.jobs.dismiss(id);
        }
    }

    fn panels_ui(&mut self, ui: &mut Ui) {
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let rect = ui.available_rect_before_wrap().shrink2(egui::vec2(12.0, 4.0));
            let gap = 10.0;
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
            let mut actions = Vec::new();
            for (k, &w) in widths.iter().enumerate() {
                let x = if k == 0 { rect.left() } else { rect.left() + w0 + gap };
                let r = egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(w, rect.height()));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r).id_salt(("panel", k)));
                let active = self.active == k && self.palette.is_none() && self.dialog.is_none();
                self.panels[k].is_favorite = self.favorites.contains(&self.panels[k].path);
                let acts = self.panels[k].ui(&mut child, active, if k == 0 { "left" } else { "right" });
                actions.push((k, acts));
            }
            // Ручка разделителя поверх промежутка.
            let c = handle.center();
            let color = if hot { theme::ACCENT } else { theme::BORDER };
            let len = if hot { 48.0 } else { 28.0 };
            ui.painter().line_segment(
                [c - egui::vec2(0.0, len / 2.0), c + egui::vec2(0.0, len / 2.0)],
                Stroke::new(if hot { 3.0 } else { 2.0 }, color),
            );
            for (k, acts) in actions {
                for a in acts {
                    match a {
                        PanelAction::Activate => self.active = k,
                        PanelAction::Cmd(c) => {
                            self.active = k;
                            self.run(ui.ctx(), c);
                        }
                        PanelAction::ShellMenu { background } => {
                            self.active = k;
                            let shift = ui.input(|i| i.modifiers.shift);
                            self.shell_request = Some((k, background, shift));
                        }
                    }
                }
            }
        });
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
                        .fill(theme::SURFACE_3)
                        .stroke(Stroke::new(1.0, if t.error { theme::DANGER } else { theme::BORDER }))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(14, 8))
                        .shadow(ctx.global_style().visuals.popup_shadow)
                        .show(ui, |ui| {
                            let icon = if t.error { ic::WARNING } else { ic::INFO };
                            let c = if t.error { theme::DANGER } else { theme::ACCENT };
                            ui.horizontal(|ui| {
                                ui.label(theme::icon(icon).color(c));
                                ui.label(RichText::new(&t.text).color(theme::TEXT));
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
            if p.is_absolute() && p.is_dir() {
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
                items.push((s, PItem::Cmd(c.cmd), c.title.to_string(), c.icon, c.keys.to_string()));
            }
        }
        for d in list_drives_cached_ctxless() {
            let title = format!("Диск {}", d.label);
            if let Some(s) = commands::fuzzy_score(q, &format!("{title} drive go перейти")) {
                let extra = match (d.free, d.total) {
                    (Some(f), Some(t)) => format!("{} своб. из {}", format_size(f), format_size(t)),
                    _ => String::new(),
                };
                items.push((s - 1, PItem::Go(d.root.clone()), title, ic::HARD_DRIVE, extra));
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
                    .fill(theme::SURFACE)
                    .stroke(Stroke::new(1.0, theme::BORDER))
                    .corner_radius(CornerRadius::same(12))
                    .shadow(ctx.global_style().visuals.window_shadow)
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.horizontal(|ui| {
                            ui.add_space(6.0);
                            ui.label(theme::icon(ic::MAGNIFYING_GLASS).size(16.0).color(theme::TEXT_DIM));
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut query)
                                    .id(egui::Id::unique("palette-input"))
                                    .hint_text("Команда, диск или путь…")
                                    .frame(egui::Frame::NONE)
                                    .font(FontId::proportional(15.0))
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
                            ui.label(RichText::new("Ничего не найдено").color(theme::TEXT_DIM));
                            ui.add_space(8.0);
                        }
                        egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                            for (k, (item, title, icon, keys)) in items.iter().enumerate() {
                                let (rect, resp) = ui
                                    .allocate_exact_size(egui::vec2(ui.available_width(), 32.0), egui::Sense::click());
                                let sel = k == selected;
                                if sel {
                                    ui.painter().rect_filled(rect, 7.0, Color32::from_rgb(0x24, 0x3B, 0x66));
                                    if down || up {
                                        ui.scroll_to_rect(rect, None);
                                    }
                                } else if resp.hovered() {
                                    ui.painter().rect_filled(rect, 7.0, theme::SURFACE_2);
                                }
                                let icolor = if sel { theme::ACCENT } else { theme::TEXT_DIM };
                                ui.painter().text(
                                    rect.left_center() + egui::vec2(16.0, 0.0),
                                    Align2::CENTER_CENTER,
                                    *icon,
                                    FontId::new(16.0, theme::icons()),
                                    icolor,
                                );
                                ui.painter().text(
                                    rect.left_center() + egui::vec2(36.0, 0.0),
                                    Align2::LEFT_CENTER,
                                    title,
                                    FontId::proportional(13.5),
                                    theme::TEXT,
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
                                            FontId::proportional(12.0),
                                            theme::TEXT_FAINT,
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
                    self.panels[a].navigate(ctx, p, None);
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

        let modal = egui::Modal::new(egui::Id::unique("dialog"))
            .backdrop_color(Color32::from_black_alpha(110))
            .frame(
                egui::Frame::new()
                    .fill(theme::SURFACE)
                    .stroke(Stroke::new(1.0, theme::BORDER))
                    .corner_radius(CornerRadius::same(12))
                    .shadow(ctx.global_style().visuals.window_shadow)
                    .inner_margin(egui::Margin::same(20)),
            );
        let enter = ctx.input(|i| i.key_pressed(Key::Enter));
        let resp = modal.show(ctx, |ui| {
            ui.set_width(460.0);
            ui.spacing_mut().item_spacing.y = 10.0;
            match &mut dialog {
                Dialog::Transfer {
                    kind,
                    sources,
                    dest,
                    conflict,
                    conflicts,
                    checked_dest,
                } => {
                    let (icon, title) = if *kind == JobKind::Copy {
                        (ic::COPY, "Копирование")
                    } else {
                        (ic::ARROWS_LEFT_RIGHT, "Перемещение")
                    };
                    heading(ui, icon, title, theme::ACCENT);
                    ui.label(RichText::new(describe_sources(sources)).color(theme::TEXT_DIM));
                    ui.label(RichText::new("Куда").size(12.0).color(theme::TEXT_DIM));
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
                        let d = PathBuf::from(dest.trim());
                        *conflicts = sources
                            .iter()
                            .filter(|s| s.file_name().is_some_and(|n| d.join(n).exists()))
                            .count();
                    }
                    if *conflicts > 0 {
                        ui.label(theme::icon_job(
                            ic::WARNING,
                            &format!("Уже существует: {conflicts}. Что делать?"),
                            13.5,
                            theme::MARK,
                            theme::MARK,
                        ));
                        ui.horizontal(|ui| {
                            ui.selectable_value(conflict, Conflict::Rename, "Сохранить оба");
                            ui.selectable_value(conflict, Conflict::Overwrite, "Заменить");
                            ui.selectable_value(conflict, Conflict::Skip, "Пропустить");
                        });
                    }
                    let label = if *kind == JobKind::Copy {
                        "Копировать"
                    } else {
                        "Переместить"
                    };
                    buttons(ui, label, false, &mut confirm, &mut keep);
                }
                Dialog::Remove { sources, permanent } => {
                    if *permanent {
                        heading(ui, ic::WARNING, "Удалить навсегда?", theme::DANGER);
                        ui.label(RichText::new(describe_sources(sources)).color(theme::TEXT));
                        ui.label(
                            RichText::new("Файлы будут удалены без корзины. Это нельзя отменить.").color(theme::DANGER),
                        );
                    } else {
                        heading(ui, ic::TRASH, "Удалить в корзину?", theme::ACCENT);
                        ui.label(RichText::new(describe_sources(sources)).color(theme::TEXT));
                        ui.label(RichText::new("Восстановить можно из Корзины Windows.").color(theme::TEXT_DIM));
                    }
                    let label = if *permanent {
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
                    heading(ui, ic::PENCIL_SIMPLE, "Переименовать", theme::ACCENT);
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
                    heading(ui, ic::FOLDER_PLUS, "Новая папка", theme::FOLDER);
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
                Dialog::Shortcuts => {
                    heading(ui, ic::KEYBOARD, "Горячие клавиши", theme::ACCENT);
                    egui::ScrollArea::vertical().max_height(440.0).show(ui, |ui| {
                        egui::Grid::new("keys")
                            .num_columns(2)
                            .spacing([24.0, 6.0])
                            .show(ui, |ui| {
                                let nav = [
                                    ("↑ ↓ PgUp PgDn Home End", "Перемещение по списку"),
                                    ("Enter / двойной щелчок", "Открыть"),
                                    ("Space / Insert", "Отметить файл"),
                                    ("Shift+стрелки / Shift+щелчок", "Отметить диапазон"),
                                    ("Ctrl+щелчок", "Отметить один"),
                                    ("Буквы", "Быстрый переход по имени"),
                                    ("Esc", "Сбросить фильтр / выделение"),
                                ];
                                for (k, t) in nav {
                                    kbd_label(ui, k);
                                    ui.label(RichText::new(t).color(theme::TEXT));
                                    ui.end_row();
                                }
                                for c in COMMANDS {
                                    kbd_label(ui, c.keys);
                                    ui.label(theme::icon_job(c.icon, c.title, 13.5, theme::TEXT_DIM, theme::TEXT));
                                    ui.end_row();
                                }
                            });
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Закрыть").clicked() {
                            keep = false;
                        }
                    });
                }
            }
        });
        if resp.should_close() {
            keep = false;
        }
        // Enter в поле ввода подтверждает.
        if enter && !fresh && !matches!(dialog, Dialog::Shortcuts) {
            confirm = true;
        }

        if confirm {
            keep = !self.apply_dialog(ctx, &dialog);
        }
        if keep {
            self.dialog = Some(dialog);
        }
    }

    /// Возвращает true, если диалог можно закрыть.
    fn apply_dialog(&mut self, ctx: &egui::Context, dialog: &Dialog) -> bool {
        let a = self.active;
        match dialog {
            Dialog::Transfer {
                kind,
                sources,
                dest,
                conflict,
                ..
            } => {
                let d = PathBuf::from(dest.trim().trim_matches('"'));
                if !d.is_dir() {
                    self.toast(ctx, format!("Папка не найдена: {}", d.display()), true);
                    return false;
                }
                self.jobs.start(*kind, sources.clone(), Some(d), *conflict);
                self.panels[a].marked.clear();
                true
            }
            Dialog::Remove { sources, permanent } => {
                let kind = if *permanent { JobKind::Delete } else { JobKind::Trash };
                // Курсор встанет на соседний элемент.
                self.jobs.start(kind, sources.clone(), None, Conflict::Rename);
                self.panels[a].marked.clear();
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
                if target.exists() && !case_only {
                    self.toast(ctx, format!("«{name}» уже существует"), true);
                    return false;
                }
                match std::fs::rename(path, &target) {
                    Ok(()) => {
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
                match std::fs::create_dir_all(&target) {
                    Ok(()) => {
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
            Dialog::Shortcuts => true,
        }
    }
}

impl eframe::App for StrelaApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        for p in &mut self.panels {
            p.poll();
        }
        // Задача завершилась — перечитать панели.
        let gen = self.jobs.finished_generation();
        if gen != self.last_gen {
            self.last_gen = gen;
            for p in &mut self.panels {
                p.reload(ctx);
            }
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
                self.toast(ctx, e, true);
            }
        }
        self.jobs.prune(4.0);
        if self.jobs.has_active() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        } else if !self.jobs.jobs().is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
        // Ctrl+колесо — масштаб.
        let zd = ctx.input(|i| i.zoom_delta());
        if (zd - 1.0).abs() > 0.0005 && self.palette.is_none() {
            // Плавно: колесо приходит долями за несколько кадров.
            self.apply_zoom(ctx, self.zoom * zd.powf(0.4));
        }
        if let Some(t) = self.refresh_at {
            if ctx.input(|i| i.time) >= t {
                self.refresh_at = None;
                for p in &mut self.panels {
                    p.reload(ctx);
                }
            }
        }
        // Вернулись в окно — обновить содержимое.
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        if focused && !self.was_focused {
            for p in &mut self.panels {
                p.reload(ctx);
            }
        }
        self.was_focused = focused;

        // Кнопки не держат фокус: клавиатура принадлежит панелям.
        if !ctx.text_edit_focused() {
            if let Some(id) = ctx.memory(|m| m.focused()) {
                ctx.memory_mut(|m| m.surrender_focus(id));
            }
        }

        if self.palette.is_none() && self.dialog.is_none() {
            self.handle_keys(ctx);
        } else if self.palette.is_none() {
            // В диалоге работает только Esc (через Modal) и Enter.
        }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.top_bar(ui);
        self.favorites_bar(ui);
        self.bottom_bar(ui);
        self.jobs_bar(ui);
        self.panels_ui(ui);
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
                zoom: self.zoom,
            },
        );
    }
}

// ---------- мелкие виджеты ----------

fn icon_button(ui: &mut Ui, icon: &str, tip: &str) -> egui::Response {
    ui.add(
        egui::Button::new(theme::icon(icon).size(16.0).color(theme::TEXT_DIM))
            .frame(false)
            .min_size(egui::vec2(28.0, 28.0)),
    )
    .on_hover_text(tip)
}

fn kbd(ui: &Ui, pos: egui::Pos2, text: &str, align: Align2) {
    let font = FontId::proportional(11.5);
    let g = ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), font, theme::TEXT_DIM));
    let size = g.size() + egui::vec2(12.0, 6.0);
    let rect = align.anchor_size(pos, size);
    ui.painter().rect(
        rect,
        5.0,
        theme::SURFACE_2,
        Stroke::new(1.0, theme::BORDER),
        egui::StrokeKind::Inside,
    );
    ui.painter().galley(rect.min + egui::vec2(6.0, 3.0), g, theme::TEXT_DIM);
}

fn kbd_label(ui: &mut Ui, text: &str) {
    egui::Frame::new()
        .fill(theme::SURFACE_2)
        .stroke(Stroke::new(1.0, theme::BORDER))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(12.0).color(theme::TEXT_DIM));
        });
}

fn heading(ui: &mut Ui, icon: &str, title: &str, color: Color32) {
    ui.horizontal(|ui| {
        ui.label(theme::icon(icon).size(20.0).color(color));
        ui.label(
            RichText::new(title)
                .family(theme::semibold())
                .size(17.0)
                .color(theme::TEXT),
        );
    });
}

fn buttons(ui: &mut Ui, ok: &str, danger: bool, confirm: &mut bool, keep: &mut bool) {
    ui.add_space(4.0);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let fill = if danger {
            Color32::from_rgb(0xC9, 0x3C, 0x3C)
        } else {
            theme::ACCENT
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
                .size(11.5)
                .color(theme::TEXT_FAINT),
        );
    });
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

/// Список дисков дорого опрашивать каждый кадр — кешируем на 3 секунды.
fn list_drives_cached(ctx: &egui::Context) -> Vec<strela_core::Drive> {
    let now = ctx.input(|i| i.time);
    let id = egui::Id::unique("drives-cache-time");
    let last: f64 = ctx.data(|d| d.get_temp(id)).unwrap_or(-100.0);
    if now - last > 3.0 {
        ctx.data_mut(|d| d.insert_temp(id, now));
        DRIVES.with(|c| *c.borrow_mut() = list_drives());
    }
    list_drives_cached_ctxless()
}

fn list_drives_cached_ctxless() -> Vec<strela_core::Drive> {
    DRIVES.with(|c| {
        if c.borrow().is_empty() {
            *c.borrow_mut() = list_drives();
        }
        c.borrow().clone()
    })
}

thread_local! {
    static DRIVES: std::cell::RefCell<Vec<strela_core::Drive>> = const { std::cell::RefCell::new(Vec::new()) };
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
