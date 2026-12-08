//! Одна файловая панель: состояние, навигация с клавиатуры, отрисовка.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use egui::text::{LayoutJob, TextWrapping};
use egui::{Align2, Color32, CornerRadius, FontId, Key, Modifiers, Rect, Sense, Stroke, Ui};
use strela_core::listing::sort_entries;
use strela_core::{drives, format_size, format_time, list_dir, Entry, SortKey};

use crate::commands::Cmd;
use crate::theme::{self, ROW_H};

type LoadResult = (PathBuf, std::io::Result<Vec<Entry>>, (Option<u64>, Option<u64>));

pub struct Panel {
    pub path: PathBuf,
    entries: Vec<Entry>,
    /// Индексы `entries`, видимые после фильтра. Индекс 0 может быть «..».
    view: Vec<usize>,
    pub cursor: usize,
    pub marked: HashSet<PathBuf>,
    pub sort: SortKey,
    pub desc: bool,
    pub filter: String,
    pub filter_open: bool,
    pub path_edit: Option<String>,
    history: Vec<PathBuf>,
    hist_pos: usize,
    pub error: Option<String>,
    loading: Option<Receiver<LoadResult>>,
    pending_select: Option<String>,
    scroll_to_cursor: bool,
    typeahead: String,
    typeahead_at: f64,
    pub space: (Option<u64>, Option<u64>),
    pub show_hidden: bool,
    focus_filter: bool,
    focus_path: bool,
    /// Текущая папка в избранном (выставляет приложение перед отрисовкой).
    pub is_favorite: bool,
}

/// Что панель просит сделать приложение.
pub enum PanelAction {
    Activate,
    Cmd(Cmd),
    /// Системное меню Проводника: для выделения или для фона папки.
    ShellMenu {
        background: bool,
    },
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
        let mut p = Self {
            path: path.clone(),
            entries: Vec::new(),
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
            pending_select: None,
            scroll_to_cursor: true,
            typeahead: String::new(),
            typeahead_at: 0.0,
            space: (None, None),
            show_hidden,
            focus_filter: false,
            focus_path: false,
            is_favorite: false,
        };
        p.reload(ctx);
        p
    }

    // ---------- данные ----------

    pub fn is_loading(&self) -> bool {
        self.loading.is_some()
    }

    pub fn reload(&mut self, ctx: &egui::Context) {
        if self.pending_select.is_none() {
            self.pending_select = self.cursor_entry().map(|e| e.name.clone());
        }
        let (tx, rx) = mpsc::channel();
        let path = self.path.clone();
        let hidden = self.show_hidden;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = list_dir(&path, hidden);
            let sp = drives::space(&path);
            let _ = tx.send((path, r, sp));
            ctx.request_repaint();
        });
        self.loading = Some(rx);
    }

    /// Забирает результат фонового чтения каталога.
    pub fn poll(&mut self) {
        let Some(rx) = &self.loading else { return };
        let Ok((path, result, space)) = rx.try_recv() else {
            return;
        };
        self.loading = None;
        if path != self.path {
            return;
        }
        self.space = space;
        match result {
            Ok(mut list) => {
                self.error = None;
                sort_entries(&mut list, self.sort, self.desc);
                if let Some(parent) = self.path.parent() {
                    list.insert(0, parent_entry(parent));
                }
                self.entries = list;
                let alive: HashSet<&PathBuf> = self.entries.iter().map(|e| &e.path).collect();
                self.marked.retain(|p| alive.contains(p));
            }
            Err(e) => {
                self.error = Some(e.to_string());
                self.entries = self.path.parent().map(|p| vec![parent_entry(p)]).unwrap_or_default();
                self.marked.clear();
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
    }

    fn rebuild_view(&mut self) {
        let f = self.filter.to_lowercase();
        self.view = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| f.is_empty() || e.name == ".." || e.name.to_lowercase().contains(&f))
            .map(|(i, _)| i)
            .collect();
        self.cursor = self.cursor.min(self.view.len().saturating_sub(1));
    }

    pub fn resort(&mut self, key: SortKey) {
        if self.sort == key {
            self.desc = !self.desc;
        } else {
            self.sort = key;
            self.desc = false;
        }
        let name = self.cursor_entry().map(|e| e.name.clone());
        let parent = if self.entries.first().is_some_and(|e| e.name == "..") {
            Some(self.entries.remove(0))
        } else {
            None
        };
        sort_entries(&mut self.entries, self.sort, self.desc);
        if let Some(p) = parent {
            self.entries.insert(0, p);
        }
        self.rebuild_view();
        if let Some(n) = name {
            self.select_name(&n);
        }
    }

    pub fn set_filter(&mut self, f: String) {
        self.filter = f;
        self.rebuild_view();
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
            let mut v: Vec<PathBuf> = self
                .entries
                .iter()
                .filter(|e| self.marked.contains(&e.path))
                .map(|e| e.path.clone())
                .collect();
            if v.is_empty() {
                v = self.marked.iter().cloned().collect();
            }
            return v;
        }
        self.cursor_entry()
            .filter(|e| e.name != "..")
            .map(|e| vec![e.path.clone()])
            .unwrap_or_default()
    }

    pub fn stats(&self) -> (usize, usize, usize, u64) {
        let dirs = self.entries.iter().filter(|e| e.is_dir && e.name != "..").count();
        let files = self.entries.iter().filter(|e| !e.is_dir).count();
        let marked_size = self
            .entries
            .iter()
            .filter(|e| self.marked.contains(&e.path))
            .map(|e| e.size)
            .sum();
        (dirs, files, self.marked.len(), marked_size)
    }

    // ---------- навигация ----------

    pub fn navigate(&mut self, ctx: &egui::Context, path: PathBuf, select: Option<String>) {
        self.go(ctx, path, select, true);
    }

    fn go(&mut self, ctx: &egui::Context, path: PathBuf, select: Option<String>, record: bool) {
        if record {
            self.history.truncate(self.hist_pos + 1);
            if self.history.last() != Some(&path) {
                self.history.push(path.clone());
            }
            self.hist_pos = self.history.len() - 1;
        }
        if path != self.path {
            self.marked.clear();
            self.filter.clear();
            self.filter_open = false;
            self.cursor = 0;
        }
        self.path = path;
        self.pending_select = select;
        self.error = None;
        self.reload(ctx);
    }

    pub fn back(&mut self, ctx: &egui::Context) {
        if self.hist_pos > 0 {
            self.hist_pos -= 1;
            let p = self.history[self.hist_pos].clone();
            self.go(ctx, p, None, false);
        }
    }

    pub fn forward(&mut self, ctx: &egui::Context) {
        if self.hist_pos + 1 < self.history.len() {
            self.hist_pos += 1;
            let p = self.history[self.hist_pos].clone();
            self.go(ctx, p, None, false);
        }
    }

    pub fn up(&mut self, ctx: &egui::Context) {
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
        } else {
            open::that_detached(&e.path).map_err(|err| format!("Не удалось открыть «{}»: {err}", e.name))?;
        }
        Ok(())
    }

    pub fn toggle_mark_cursor(&mut self) {
        if let Some(e) = self.cursor_entry() {
            if e.name == ".." {
                return;
            }
            let p = e.path.clone();
            if !self.marked.remove(&p) {
                self.marked.insert(p);
            }
        }
    }

    pub fn select_all(&mut self) {
        for &i in &self.view {
            let e = &self.entries[i];
            if e.name != ".." {
                self.marked.insert(e.path.clone());
            }
        }
    }

    pub fn invert_selection(&mut self) {
        for &i in &self.view {
            let e = &self.entries[i];
            if e.name != ".." && !self.marked.remove(&e.path) {
                self.marked.insert(e.path.clone());
            }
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

    pub fn open_filter(&mut self) {
        self.filter_open = true;
        self.focus_filter = true;
    }

    pub fn open_path_edit(&mut self) {
        self.path_edit = Some(self.path.display().to_string());
        self.focus_path = true;
    }

    /// Навигационные клавиши. Вызывается только для активной панели без фокуса ввода.
    pub fn handle_keys(&mut self, ctx: &egui::Context, page: usize) -> Option<Cmd> {
        let mut cmd = None;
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
                self.toggle_mark_cursor();
                self.move_cursor(1, false);
            }
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                if !self.filter.is_empty() || self.filter_open {
                    self.filter_open = false;
                    self.set_filter(String::new());
                } else {
                    self.marked.clear();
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

    /// Рисует панель в заданном прямоугольнике родительского `ui`; `k` — номер панели (0 — левая).
    pub fn show_in_rect(&mut self, ui: &mut Ui, rect: Rect, k: usize, active: bool) -> Vec<PanelAction> {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt(("panel", k)));
        self.ui(&mut child, active, if k == 0 { "left" } else { "right" })
    }

    fn ui(&mut self, ui: &mut Ui, active: bool, id: &str) -> Vec<PanelAction> {
        let mut actions = Vec::new();
        let stroke = if active {
            Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.65))
        } else {
            Stroke::new(1.0, theme::BORDER)
        };
        let frame = egui::Frame::new()
            .fill(theme::SURFACE)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(10))
            .inner_margin(egui::Margin::same(0));
        let resp = frame
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 0.0);
                self.path_bar(ui, id, &mut actions);
                self.column_header(ui);
                self.rows(ui, active, id, &mut actions);
                self.footer(ui, id, &mut actions);
            })
            .response;
        if resp.contains_pointer() && ui.input(|i| i.pointer.any_pressed()) {
            actions.insert(0, PanelAction::Activate);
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
                            egui::Button::new(theme::icon(icon).size(15.0).color(theme::TEXT_DIM))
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
                            if entered && !t.is_empty() {
                                let p = PathBuf::from(&t);
                                if p.is_dir() {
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

                    // Хлебные крошки.
                    let crumbs: Vec<PathBuf> = self.path.ancestors().map(Path::to_path_buf).collect();
                    let avail = ui.available_width() - 30.0;
                    let mut shown: Vec<PathBuf> = Vec::new();
                    let mut width = 0.0;
                    let font = FontId::proportional(13.5);
                    for p in &crumbs {
                        let label = crumb_label(p);
                        let w = ui.fonts_mut(|f| f.layout_no_wrap(label, font.clone(), Color32::WHITE).size().x) + 22.0;
                        if width + w > avail && !shown.is_empty() {
                            break;
                        }
                        width += w;
                        shown.push(p.clone());
                    }
                    let truncated = shown.len() < crumbs.len();
                    if truncated {
                        ui.label(egui::RichText::new("…").color(theme::TEXT_FAINT));
                    }
                    let n = shown.len();
                    for (k, p) in shown.into_iter().rev().enumerate() {
                        let last = k + 1 == n;
                        let text = egui::RichText::new(crumb_label(&p)).color(if last {
                            theme::TEXT
                        } else {
                            theme::TEXT_DIM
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
                            ui.label(theme::icon(ic::CARET_RIGHT).size(11.0).color(theme::TEXT_FAINT));
                        }
                    }
                    // Пустое место справа — клик открывает ввод пути.
                    let rest =
                        ui.allocate_response(egui::vec2((ui.available_width() - 28.0).max(0.0), 26.0), Sense::click());
                    if rest.clicked() {
                        self.open_path_edit();
                    }
                    rest.on_hover_text("Ввести путь (Ctrl+L)");
                    let (star, color, tip) = if self.is_favorite {
                        (ic::STAR, theme::MARK, "Убрать из избранного (Ctrl+B)")
                    } else {
                        (ic::STAR, theme::TEXT_FAINT, "Добавить в избранное (Ctrl+B)")
                    };
                    let text = if self.is_favorite {
                        egui::RichText::new(star)
                            .family(theme::fill_family())
                            .size(15.0)
                            .color(color)
                    } else {
                        theme::icon(star).size(15.0).color(color)
                    };
                    let b = egui::Button::new(text).frame(false).min_size(egui::vec2(26.0, 26.0));
                    if ui.add(b).on_hover_text(tip).clicked() {
                        actions.push(PanelAction::Cmd(Cmd::Favorite));
                    }
                });
            });
    }

    fn column_header(&mut self, ui: &mut Ui) {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 24.0), Sense::hover());
        let cols = Columns::new(rect);
        let painter = ui.painter();
        painter.line_segment(
            [rect.left_bottom(), rect.right_bottom()],
            Stroke::new(1.0, theme::BORDER),
        );
        let font = FontId::proportional(12.0);
        let mut header = |r: Rect, label: &str, key: SortKey, align: Align2| {
            if r.width() < 1.0 {
                return;
            }
            let resp = ui.interact(r, ui.scope_id().with(("hdr", label)), Sense::click());
            let active = self.sort == key;
            let color = if active || resp.hovered() {
                theme::TEXT
            } else {
                theme::TEXT_DIM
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
        header(cols.ext, "Тип", SortKey::Ext, Align2::LEFT_CENTER);
        header(cols.size, "Размер", SortKey::Size, Align2::RIGHT_CENTER);
        header(cols.date, "Изменён", SortKey::Modified, Align2::LEFT_CENTER);
    }

    fn rows(&mut self, ui: &mut Ui, active: bool, id: &str, actions: &mut Vec<PanelAction>) {
        let footer_h = if self.filter_open { 64.0 } else { 30.0 };
        let height = (ui.available_height() - footer_h).max(40.0);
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
                    theme::DANGER,
                    theme::DANGER,
                ));
            });
        }

        let scroll_to = std::mem::take(&mut self.scroll_to_cursor).then_some(self.cursor);
        let list_rect = Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), height));
        egui::ScrollArea::vertical()
            .id_salt((id, "rows"))
            .max_height(height)
            .min_scrolled_height(height)
            .auto_shrink([false, false])
            .show_viewport(ui, |ui, viewport| {
                ui.set_height(ROW_H * total as f32);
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
                if let Some(c) = scroll_to {
                    let r = Rect::from_min_size(egui::pos2(left, top + c as f32 * ROW_H), egui::vec2(width, ROW_H));
                    ui.scroll_to_rect(r, None);
                }
                let first = (viewport.min.y / ROW_H).floor().max(0.0) as usize;
                let last = ((viewport.max.y / ROW_H).ceil() as usize + 1).min(total);
                for row in first..last {
                    let rect =
                        Rect::from_min_size(egui::pos2(left, top + row as f32 * ROW_H), egui::vec2(width, ROW_H));
                    let resp = ui.interact(rect, ui.scope_id().with(row), Sense::click());
                    let e = &self.entries[self.view[row]];
                    let is_cursor = row == self.cursor;
                    let is_marked = self.marked.contains(&e.path);
                    paint_row(ui, rect, e, is_cursor, active, is_marked, resp.hovered());
                    if resp.clicked() || resp.secondary_clicked() {
                        clicked = Some((row, ui.input(|i| i.modifiers), false, resp.secondary_clicked()));
                    }
                    if resp.double_clicked() {
                        clicked = Some((row, Modifiers::NONE, true, false));
                    }
                    let is_parent = e.name == "..";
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
                    let e = &self.entries[self.view[idx]];
                    if e.name != ".." {
                        self.marked.insert(e.path.clone());
                    }
                }
                self.cursor = row;
            } else {
                // Как в Проводнике: правый щелчок по отмеченному сохраняет выделение,
                // по неотмеченному — работает только с ним.
                let path = &self.entries[self.view[row]].path;
                if !secondary || !self.marked.contains(path) {
                    self.marked.clear();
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

    fn footer(&mut self, ui: &mut Ui, id: &str, _actions: &mut Vec<PanelAction>) {
        let rect = ui.available_rect_before_wrap();
        ui.painter()
            .line_segment([rect.left_top(), rect.right_top()], Stroke::new(1.0, theme::BORDER));
        egui::Frame::new()
            .inner_margin(egui::Margin {
                left: 12,
                right: 12,
                top: 6,
                bottom: 6,
            })
            .show(ui, |ui| {
                if self.filter_open {
                    ui.horizontal(|ui| {
                        ui.label(theme::icon(egui_phosphor::regular::FUNNEL).color(theme::ACCENT));
                        let mut f = self.filter.clone();
                        let r = ui.add(
                            egui::TextEdit::singleline(&mut f)
                                .id(egui::Id::unique((id, "filter")))
                                .hint_text("Фильтр по имени…  Esc — сбросить")
                                .desired_width(f32::INFINITY),
                        );
                        if self.focus_filter {
                            r.request_focus();
                            self.focus_filter = false;
                        }
                        if f != self.filter {
                            self.set_filter(f);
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
                                self.filter_open = false;
                                self.set_filter(String::new());
                                r.surrender_focus();
                            } else if down || enter {
                                r.surrender_focus();
                            }
                        }
                    });
                    ui.add_space(6.0);
                }
                let (dirs, files, marked, size) = self.stats();
                ui.horizontal(|ui| {
                    let t = if marked > 0 {
                        format!("Выделено {marked} · {}", format_size(size))
                    } else {
                        format!("Папок: {dirs} · Файлов: {files}")
                    };
                    let color = if marked > 0 { theme::MARK } else { theme::TEXT_DIM };
                    ui.label(egui::RichText::new(t).size(12.0).color(color));
                    if self.is_loading() {
                        ui.add(egui::Spinner::new().size(12.0));
                    }
                    if !self.filter.is_empty() && !self.filter_open {
                        ui.label(
                            egui::RichText::new(format!("· фильтр «{}»", self.filter))
                                .size(12.0)
                                .color(theme::ACCENT),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let (Some(free), Some(total)) = self.space {
                            ui.label(
                                egui::RichText::new(format!(
                                    "Свободно {} из {}",
                                    format_size(free),
                                    format_size(total)
                                ))
                                .size(12.0)
                                .color(theme::TEXT_DIM),
                            );
                        }
                    });
                });
            });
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
        let color = if cmd == Cmd::Delete { theme::DANGER } else { theme::TEXT };
        let b = egui::Button::new(theme::icon_job(i.icon, i.title, 13.5, theme::TEXT_DIM, color)).shortcut_text(i.keys);
        if ui.add(b).clicked() {
            actions.push(PanelAction::Cmd(cmd));
            ui.close();
        }
    }
}

fn crumb_label(p: &Path) -> String {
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

struct Columns {
    name: Rect,
    ext: Rect,
    size: Rect,
    date: Rect,
}

impl Columns {
    /// Узкая панель: сначала прячется «Тип», затем «Изменён», затем «Размер».
    fn new(r: Rect) -> Self {
        let name_min = 170.0;
        let avail = r.width() - name_min;
        let mut date_w = 132.0;
        let size_w = if avail >= 92.0 { 92.0 } else { 0.0 };
        let mut ext_w = 62.0;
        if size_w + date_w + ext_w > avail {
            ext_w = 0.0;
        }
        if size_w + date_w + ext_w > avail {
            date_w = 0.0;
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

fn truncated(ui: &Ui, text: &str, font: FontId, color: Color32, width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = TextWrapping::truncate_at_width(width.max(10.0));
    ui.fonts_mut(|f| f.layout_job(job))
}

fn paint_row(ui: &Ui, rect: Rect, e: &Entry, cursor: bool, active: bool, marked: bool, hovered: bool) {
    let painter = ui.painter_at(rect);
    let inner = rect.shrink2(egui::vec2(4.0, 1.0));
    if cursor && active {
        painter.rect_filled(inner, 6.0, Color32::from_rgb(0x24, 0x3B, 0x66));
        painter.rect_filled(
            Rect::from_min_size(inner.min + egui::vec2(0.0, 5.0), egui::vec2(3.0, inner.height() - 10.0)),
            2.0,
            theme::ACCENT,
        );
    } else if cursor {
        painter.rect_stroke(
            inner,
            6.0,
            Stroke::new(1.0, Color32::from_rgb(0x3C, 0x45, 0x58)),
            egui::StrokeKind::Inside,
        );
    } else if marked {
        painter.rect_filled(inner, 6.0, Color32::from_rgba_unmultiplied(0xF5, 0xB8, 0x41, 22));
    } else if hovered {
        painter.rect_filled(inner, 6.0, theme::SURFACE_2);
    }

    let cols = Columns::new(rect);
    let text_color = if marked {
        theme::MARK
    } else if e.hidden {
        theme::TEXT_DIM
    } else {
        theme::TEXT
    };
    let font = FontId::proportional(13.5);
    let y = rect.center().y;

    // Иконка.
    let icon_pos = egui::pos2(cols.name.left() + 22.0, y);
    if e.name == ".." {
        painter.text(
            icon_pos,
            Align2::CENTER_CENTER,
            egui_phosphor::regular::ARROW_BEND_LEFT_UP,
            FontId::new(16.0, theme::icons()),
            theme::TEXT_DIM,
        );
    } else if e.is_dir {
        let c = if e.hidden {
            theme::FOLDER.gamma_multiply(0.55)
        } else {
            theme::FOLDER
        };
        painter.text(
            icon_pos,
            Align2::CENTER_CENTER,
            egui_phosphor::fill::FOLDER,
            FontId::new(17.0, theme::fill_family()),
            c,
        );
    } else {
        let (icon, c) = theme::file_icon(&e.ext);
        let c = if e.hidden { c.gamma_multiply(0.55) } else { c };
        painter.text(
            icon_pos,
            Align2::CENTER_CENTER,
            icon,
            FontId::new(16.0, theme::icons()),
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
        theme::MARK.gamma_multiply(0.8)
    } else {
        theme::TEXT_DIM
    };
    let small = FontId::proportional(12.5);
    if !e.is_dir && !e.ext.is_empty() && cols.ext.width() >= 1.0 {
        let g = truncated(ui, &e.ext, small.clone(), dim, cols.ext.width() - 14.0);
        painter.galley(egui::pos2(cols.ext.left() + 10.0, y - g.size().y / 2.0), g, dim);
    }
    let size_text = if e.name == ".." {
        String::new()
    } else if e.is_dir {
        "Папка".to_string()
    } else {
        format_size(e.size)
    };
    let size_color = if e.is_dir { theme::TEXT_FAINT } else { dim };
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
                out.push(p.show_in_rect(ui, r, k, k == 0));
            }
        });
        full.textures_delta.clear();
        out
    }

    fn setup() -> (tempfile::TempDir, egui::Context, [Panel; 2]) {
        let t = tempfile::tempdir().unwrap();
        for d in ["l", "r"] {
            std::fs::create_dir(t.path().join(d)).unwrap();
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
        egui::pos2(k as f32 * W / 2.0 + 150.0, 64.0 + ROW_H * (row as f32 + 0.5))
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
}
