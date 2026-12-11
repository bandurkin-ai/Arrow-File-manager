//! «Анализ места» (Alt+F10): что занимает диск. Занимает место панелей, как редактор.
//! Вкладки: дерево папок со столбиками долей и тысяча самых крупных файлов.
//! Del — в корзину, Shift+Del — насовсем (через обычное окно удаления).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use egui::{Align2, Color32, CornerRadius, FontId, Key, Margin, Modifiers, RichText, Sense, Stroke, Ui};
use egui_phosphor::regular as ic;
use strela_core::diskmap::{self, Scan, Tree};
use strela_core::{format_size, format_time};

use crate::theme;

/// Сколько крупных файлов показывать.
const BIG_LIMIT: usize = 1000;

pub enum Event {
    Close,
    Delete {
        paths: Vec<PathBuf>,
        permanent: bool,
    },
    /// Показать в панели: перейти в папку и поставить курсор на объект.
    Reveal(PathBuf),
    Toast(String, bool),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Tree,
    Big,
}

pub struct DiskView {
    root: PathBuf,
    scan: Option<Scan>,
    tree: Option<Tree>,
    tab: Tab,
    expanded: HashSet<u32>,
    /// Видимые строки дерева: (узел, глубина).
    rows: Vec<(u32, u16)>,
    rows_dirty: bool,
    cur: u32,
    big: Vec<u32>,
    big_cur: usize,
    marked: HashSet<u32>,
    /// Что отдали на удаление: убрать из дерева, когда задание закончится.
    pending: Vec<PathBuf>,
    space: (Option<u64>, Option<u64>),
    scroll_to_cursor: bool,
    /// Строк на экране (для PgUp/PgDn).
    page: usize,
    events: Vec<Event>,
}

impl DiskView {
    pub fn new(ctx: &egui::Context, root: PathBuf) -> Self {
        let mut v = Self {
            root: root.clone(),
            scan: None,
            tree: None,
            tab: Tab::Tree,
            expanded: HashSet::new(),
            rows: Vec::new(),
            rows_dirty: true,
            cur: Tree::ROOT,
            big: Vec::new(),
            big_cur: 0,
            marked: HashSet::new(),
            pending: Vec::new(),
            space: (None, None),
            scroll_to_cursor: false,
            page: 20,
            events: Vec::new(),
        };
        v.start(ctx, root);
        v
    }

    fn start(&mut self, ctx: &egui::Context, root: PathBuf) {
        let c = ctx.clone();
        self.root = root.clone();
        self.space = strela_core::drives::space(&root);
        self.scan = Some(Scan::start(root, move || c.request_repaint()));
    }

    #[cfg(test)]
    fn is_scanning(&self) -> bool {
        self.scan.is_some()
    }

    fn poll(&mut self) {
        let Some(scan) = &self.scan else { return };
        if !scan.is_done() {
            return;
        }
        let tree = scan.take();
        self.scan = None;
        let Some(tree) = tree else { return };
        self.expanded.clear();
        self.expanded.insert(Tree::ROOT);
        // Сразу раскрыть самую крупную папку: обычно смотрят именно туда.
        if let Some(c) = tree.children(Tree::ROOT).next().filter(|&c| tree.has_children(c)) {
            self.expanded.insert(c);
        }
        self.big = tree.largest_files(BIG_LIMIT);
        self.cur = Tree::ROOT;
        self.big_cur = 0;
        self.marked.clear();
        self.tree = Some(tree);
        self.rows_dirty = true;
    }

    fn rebuild_rows(&mut self) {
        self.rows_dirty = false;
        self.rows.clear();
        let Some(t) = &self.tree else { return };
        let mut stack = vec![(Tree::ROOT, 0u16)];
        while let Some((id, d)) = stack.pop() {
            self.rows.push((id, d));
            if self.expanded.contains(&id) {
                let kids: Vec<u32> = t.children(id).collect();
                for &k in kids.iter().rev() {
                    stack.push((k, d + 1));
                }
            }
        }
    }

    fn cur_row(&self) -> usize {
        self.rows.iter().position(|r| r.0 == self.cur).unwrap_or(0)
    }

    /// Узел под курсором на текущей вкладке.
    fn current(&self) -> Option<u32> {
        match self.tab {
            Tab::Tree => self.tree.as_ref().map(|_| self.cur),
            Tab::Big => self.big.get(self.big_cur).copied(),
        }
    }

    /// Отмеченное, а если ничего не отмечено — то, что под курсором. Без вложенных в отмеченные папки.
    fn targets(&self) -> Vec<u32> {
        let Some(t) = &self.tree else { return Vec::new() };
        if self.marked.is_empty() {
            return self.current().filter(|&c| c != Tree::ROOT).into_iter().collect();
        }
        let mut v: Vec<u32> = self
            .marked
            .iter()
            .copied()
            .filter(|&m| {
                let mut p = t.parent(m);
                while let Some(x) = p {
                    if self.marked.contains(&x) {
                        return false;
                    }
                    p = t.parent(x);
                }
                true
            })
            .collect();
        v.sort_by_key(|&id| std::cmp::Reverse(t.size(id)));
        v
    }

    fn request_delete(&mut self, permanent: bool) {
        let Some(t) = &self.tree else { return };
        let ids = self.targets();
        let mut paths = Vec::new();
        let mut skipped = Vec::new();
        for id in ids {
            let p = t.path(id);
            if diskmap::is_protected(&p) {
                skipped.push(t.name(id).to_string());
            } else {
                paths.push(p);
            }
        }
        if !skipped.is_empty() {
            self.events.push(Event::Toast(
                format!("Системное не удаляем: {}", skipped.join(", ")),
                true,
            ));
        }
        if !paths.is_empty() {
            self.pending.extend(paths.iter().cloned());
            self.events.push(Event::Delete { paths, permanent });
        }
    }

    /// Задание закончилось: убрать из дерева то, чего на диске больше нет.
    pub fn settle(&mut self) {
        let Some(t) = &mut self.tree else { return };
        let mut changed = false;
        self.pending.retain(|p| {
            if std::fs::symlink_metadata(p).is_ok() {
                return true;
            }
            if let Some(id) = t.find(p) {
                t.remove(id);
                changed = true;
            }
            false
        });
        if changed {
            self.marked.retain(|&m| !t.is_removed(m));
            if t.is_removed(self.cur) {
                let mut c = self.cur;
                while t.is_removed(c) {
                    c = t.parent(c).unwrap_or(Tree::ROOT);
                }
                self.cur = c;
            }
            self.big = t.largest_files(BIG_LIMIT);
            self.big_cur = self.big_cur.min(self.big.len().saturating_sub(1));
            self.rows_dirty = true;
        }
    }

    fn toggle(&mut self, id: u32) {
        if !self.expanded.remove(&id) {
            self.expanded.insert(id);
        }
        self.rows_dirty = true;
    }

    fn reveal(&mut self, id: u32) {
        if let Some(t) = &self.tree {
            self.events.push(Event::Reveal(t.path(id)));
        }
    }

    fn move_by(&mut self, delta: isize) {
        let len = match self.tab {
            Tab::Tree => self.rows.len(),
            Tab::Big => self.big.len(),
        };
        if len == 0 {
            return;
        }
        let at = match self.tab {
            Tab::Tree => self.cur_row(),
            Tab::Big => self.big_cur,
        };
        let to = (at as isize + delta).clamp(0, len as isize - 1) as usize;
        match self.tab {
            Tab::Tree => self.cur = self.rows[to].0,
            Tab::Big => self.big_cur = to,
        }
        self.scroll_to_cursor = true;
    }

    fn keys(&mut self, ctx: &egui::Context) {
        if ctx.text_edit_focused() {
            return;
        }
        let k = |m: Modifiers, key: Key| ctx.input_mut(|i| i.consume_key(m, key));
        if k(Modifiers::NONE, Key::Escape) {
            self.events.push(Event::Close);
            return;
        }
        if k(Modifiers::COMMAND, Key::R) {
            self.rescan(ctx, self.root.clone());
            return;
        }
        if self.tree.is_none() {
            return;
        }
        if k(Modifiers::COMMAND, Key::Num1) {
            self.set_tab(Tab::Tree);
        }
        if k(Modifiers::COMMAND, Key::Num2) {
            self.set_tab(Tab::Big);
        }
        if k(Modifiers::NONE, Key::Tab) {
            self.set_tab(if self.tab == Tab::Tree { Tab::Big } else { Tab::Tree });
        }
        let page = self.page.max(1) as isize;
        if k(Modifiers::NONE, Key::ArrowDown) {
            self.move_by(1);
        }
        if k(Modifiers::NONE, Key::ArrowUp) {
            self.move_by(-1);
        }
        if k(Modifiers::NONE, Key::PageDown) {
            self.move_by(page);
        }
        if k(Modifiers::NONE, Key::PageUp) {
            self.move_by(-page);
        }
        if k(Modifiers::NONE, Key::Home) {
            self.move_by(-isize::MAX / 2);
        }
        if k(Modifiers::NONE, Key::End) {
            self.move_by(isize::MAX / 2);
        }
        if self.tab == Tab::Tree {
            let t = self.tree.as_ref().unwrap();
            let id = self.cur;
            let (dir, open, kids, parent) = (
                t.is_dir(id),
                self.expanded.contains(&id),
                t.has_children(id),
                t.parent(id),
            );
            if k(Modifiers::NONE, Key::ArrowRight) {
                if dir && kids && !open {
                    self.toggle(id);
                } else if open && kids {
                    self.move_by(1);
                }
            }
            if k(Modifiers::NONE, Key::ArrowLeft) {
                if open && id != Tree::ROOT {
                    self.toggle(id);
                } else if let Some(p) = parent {
                    self.cur = p;
                    self.scroll_to_cursor = true;
                }
            }
            if k(Modifiers::NONE, Key::Backspace) {
                if let Some(p) = parent {
                    self.cur = p;
                    self.scroll_to_cursor = true;
                }
            }
        }
        if k(Modifiers::COMMAND, Key::Enter) {
            if let Some(id) = self.current() {
                self.reveal(id);
            }
        } else if k(Modifiers::NONE, Key::Enter) {
            if let Some(id) = self.current() {
                let t = self.tree.as_ref().unwrap();
                if self.tab == Tab::Tree && t.is_dir(id) && t.has_children(id) {
                    self.toggle(id);
                } else {
                    self.reveal(id);
                }
            }
        }
        if k(Modifiers::NONE, Key::Space) || k(Modifiers::NONE, Key::Insert) {
            if let Some(id) = self.current().filter(|&c| c != Tree::ROOT) {
                if !self.marked.remove(&id) {
                    self.marked.insert(id);
                }
            }
            self.move_by(1);
        }
        if k(Modifiers::COMMAND, Key::D) {
            self.marked.clear();
        }
        if k(Modifiers::SHIFT, Key::Delete) {
            self.request_delete(true);
        } else if k(Modifiers::NONE, Key::Delete) || k(Modifiers::NONE, Key::F8) {
            self.request_delete(false);
        }
    }

    fn set_tab(&mut self, tab: Tab) {
        self.tab = tab;
        self.scroll_to_cursor = true;
    }

    fn rescan(&mut self, ctx: &egui::Context, root: PathBuf) {
        self.tree = None;
        self.rows.clear();
        self.big.clear();
        self.marked.clear();
        self.pending.clear();
        self.start(ctx, root);
    }

    /// Нарисовать вид. `keys` — обрабатывать ли клавиатуру (нет, если поверх открыт диалог).
    pub fn show(&mut self, ui: &mut Ui, keys: bool) -> Vec<Event> {
        let ctx = ui.ctx().clone();
        self.poll();
        if keys {
            self.keys(&ctx);
        }
        if self.rows_dirty {
            self.rebuild_rows();
        }
        if self.scan.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        self.header(ui);
        self.footer(ui);
        let frame = egui::Frame::new().fill(theme::bg()).inner_margin(Margin {
            left: 12,
            right: 12,
            top: 0,
            bottom: 4,
        });
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            if let Some(scan) = &self.scan {
                progress_ui(ui, scan);
            } else if self.tree.is_some() {
                self.list_ui(ui);
            }
        });
        std::mem::take(&mut self.events)
    }

    fn header(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("disk-head")
            .frame(egui::Frame::new().fill(theme::bg()).inner_margin(Margin {
                left: 12,
                right: 12,
                top: 2,
                bottom: 6,
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if button(ui, ic::ARROW_LEFT, "К файлам", "Вернуться к панелям (Esc)").clicked()
                    {
                        self.events.push(Event::Close);
                    }
                    ui.separator();
                    ui.label(
                        theme::icon(ic::CHART_PIE_SLICE)
                            .size(theme::fs(18.0))
                            .color(theme::accent()),
                    );
                    ui.label(
                        RichText::new("Анализ места")
                            .family(theme::semibold())
                            .size(theme::fs(15.0))
                            .color(theme::text()),
                    );
                    ui.label(
                        RichText::new(self.root.display().to_string())
                            .size(theme::fs(13.0))
                            .color(theme::text_dim()),
                    );
                    theme::right_row(ui, |ui| {
                        if button(ui, ic::ARROW_CLOCKWISE, "Обновить", "Просканировать заново (Ctrl+R)").clicked()
                        {
                            self.rescan(&ctx, self.root.clone());
                        }
                        let vol = volume_root(&self.root);
                        if vol != self.root
                            && button(ui, ic::HARD_DRIVE, "Весь диск", "Просканировать весь диск").clicked()
                        {
                            self.rescan(&ctx, vol);
                        }
                    });
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if let (Some(free), Some(total)) = self.space {
                        disk_bar(ui, free, total);
                        ui.label(
                            RichText::new(format!(
                                "занято {} из {} · свободно ",
                                format_size(total.saturating_sub(free)),
                                format_size(total)
                            ))
                            .size(theme::fs(12.5))
                            .color(theme::text_dim()),
                        );
                        ui.label(
                            RichText::new(format_size(free))
                                .family(theme::semibold())
                                .size(theme::fs(12.5))
                                .color(theme::success()),
                        );
                        ui.add_space(12.0);
                    }
                    if let Some(t) = &self.tree {
                        let s = t.stats;
                        let mut text = format!(
                            "{} · {} · {} за {:.1} с · потоков: {}",
                            format_size(s.bytes),
                            plural(s.files, "файл", "файла", "файлов"),
                            plural(s.dirs, "папка", "папки", "папок"),
                            s.elapsed.as_secs_f32(),
                            s.threads
                        )
                        .replace('.', ",");
                        if s.denied > 0 {
                            text.push_str(&format!(" · без доступа: {}", group(s.denied)));
                        }
                        ui.label(RichText::new(text).size(theme::fs(12.5)).color(theme::text_faint()));
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let big = format!("Крупные файлы · {}", self.big.len());
                    for (tab, title, icon, key) in [
                        (Tab::Tree, "Дерево папок", ic::TREE_STRUCTURE, "Ctrl+1"),
                        (Tab::Big, big.as_str(), ic::LIST_NUMBERS, "Ctrl+2"),
                    ] {
                        let on = self.tab == tab;
                        let job = theme::icon_job(
                            icon,
                            title,
                            theme::fs(13.0),
                            if on { theme::accent() } else { theme::text_dim() },
                            if on { theme::text() } else { theme::text_dim() },
                        );
                        let b = egui::Button::new(job)
                            .fill(if on { theme::surface_2() } else { Color32::TRANSPARENT })
                            .stroke(if on {
                                Stroke::new(1.0, theme::border())
                            } else {
                                Stroke::NONE
                            })
                            .corner_radius(CornerRadius::same(6))
                            .min_size(egui::vec2(0.0, 28.0));
                        if ui.add(b).on_hover_text(key).clicked() {
                            self.set_tab(tab);
                        }
                    }
                });
            });
    }

    fn footer(&mut self, ui: &mut Ui) {
        let targets = self.targets();
        let (count, bytes, label) = match &self.tree {
            Some(t) => {
                let bytes: u64 = targets.iter().map(|&i| t.size(i)).sum();
                let label = if self.marked.is_empty() {
                    targets.first().map(|&i| t.name(i).to_string()).unwrap_or_default()
                } else {
                    format!("отмечено {}", targets.len())
                };
                (targets.len(), bytes, label)
            }
            None => (0, 0, String::new()),
        };
        egui::Panel::bottom("disk-foot")
            .frame(egui::Frame::new().fill(theme::bg()).inner_margin(Margin {
                left: 12,
                right: 12,
                top: 6,
                bottom: 8,
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if count > 0 {
                        ui.label(RichText::new(label).size(theme::fs(13.0)).color(theme::text()));
                        ui.label(
                            RichText::new(format_size(bytes))
                                .family(theme::semibold())
                                .size(theme::fs(13.0))
                                .color(theme::text()),
                        );
                    } else {
                        ui.label(
                            RichText::new("Пробел — отметить, Enter — раскрыть, Ctrl+Enter — показать в панели")
                                .size(theme::fs(12.5))
                                .color(theme::text_faint()),
                        );
                    }
                    theme::right_row(ui, |ui| {
                        ui.add_enabled_ui(count > 0, |ui| {
                            let danger =
                                egui::Button::new(RichText::new("Удалить насовсем  Shift+Del").color(theme::danger()))
                                    .fill(theme::danger().gamma_multiply(0.12))
                                    .stroke(Stroke::new(1.0, theme::danger()))
                                    .min_size(egui::vec2(0.0, 30.0));
                            if ui.add(danger).clicked() {
                                self.request_delete(true);
                            }
                            let trash = egui::Button::new(RichText::new("В корзину  Del").color(Color32::WHITE))
                                .fill(theme::accent())
                                .min_size(egui::vec2(0.0, 30.0));
                            if ui.add(trash).clicked() {
                                self.request_delete(false);
                            }
                            if ui
                                .add(egui::Button::new("Показать в панели  Ctrl+Enter").min_size(egui::vec2(0.0, 30.0)))
                                .clicked()
                            {
                                if let Some(id) = self.current() {
                                    self.reveal(id);
                                }
                            }
                        });
                    });
                });
            });
    }

    fn list_ui(&mut self, ui: &mut Ui) {
        let row_h = theme::row_h() + 4.0;
        let len = match self.tab {
            Tab::Tree => self.rows.len(),
            Tab::Big => self.big.len(),
        };
        let cur = match self.tab {
            Tab::Tree => self.cur_row(),
            Tab::Big => self.big_cur,
        };
        egui::Frame::new()
            .fill(theme::surface())
            .stroke(Stroke::new(1.0, theme::border()))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(4, 4))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let cols = Cols::new(ui.available_width(), self.tab);
                header_row(ui, &cols, self.tab);
                let view_h = ui.available_height();
                self.page = (view_h / row_h) as usize;
                let mut area = egui::ScrollArea::vertical()
                    .id_salt(match self.tab {
                        Tab::Tree => "disk-tree",
                        Tab::Big => "disk-big",
                    })
                    .auto_shrink([false, false]);
                let id = ui.make_persistent_id(("disk-off", self.tab == Tab::Tree));
                if std::mem::take(&mut self.scroll_to_cursor) {
                    let off: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(0.0);
                    let y = cur as f32 * row_h;
                    let (top, bottom) = (off, off + view_h - row_h);
                    let want = if y < top {
                        y
                    } else if y > bottom {
                        y - view_h + row_h * 1.5
                    } else {
                        off
                    };
                    area = area.vertical_scroll_offset(want.max(0.0));
                }
                let out = area.show_rows(ui, row_h, len, |ui, range| {
                    for i in range {
                        match self.tab {
                            Tab::Tree => self.tree_row(ui, &cols, i, row_h),
                            Tab::Big => self.big_row(ui, &cols, i, row_h),
                        }
                    }
                });
                ui.data_mut(|d| d.insert_temp(id, out.state.clamped_offset().y));
            });
    }

    fn tree_row(&mut self, ui: &mut Ui, cols: &Cols, i: usize, row_h: f32) {
        let Some(t) = &self.tree else { return };
        let (id, depth) = self.rows[i];
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, row_h), Sense::click());
        let marked = self.marked.contains(&id);
        let is_cur = id == self.cur;
        let painter = ui.painter_at(rect);
        row_bg(&painter, rect, is_cur, marked, resp.hovered());
        let x0 = rect.left();
        let y = rect.center().y;
        let indent = 6.0 + depth as f32 * 16.0;
        let has_kids = t.has_children(id);
        let open = self.expanded.contains(&id);
        if has_kids {
            painter.text(
                egui::pos2(x0 + indent + 6.0, y),
                Align2::CENTER_CENTER,
                if open { ic::CARET_DOWN } else { ic::CARET_RIGHT },
                FontId::new(theme::fs(12.0), theme::icons()),
                theme::text_dim(),
            );
        }
        let icon_x = x0 + indent + 22.0;
        let (bar_color, name_color) = draw_icon(&painter, t, id, egui::pos2(icon_x, y), marked);
        let name_rect = egui::Rect::from_min_max(
            egui::pos2(icon_x + 14.0, rect.top()),
            egui::pos2(x0 + cols.name_w - 8.0, rect.bottom()),
        );
        let mut name = t.name(id).to_string();
        if t.is_denied(id) {
            name.push_str("  · нет доступа");
        } else if t.is_link(id) {
            name.push_str("  → ссылка");
        }
        painter.with_clip_rect(name_rect).text(
            egui::pos2(name_rect.left(), y),
            Align2::LEFT_CENTER,
            name,
            FontId::proportional(theme::fs(13.5)),
            name_color,
        );
        let parent_size = t.parent(id).map(|p| t.size(p)).unwrap_or(t.size(id)).max(1);
        let frac = t.size(id) as f32 / parent_size as f32;
        let mut x = x0 + cols.name_w;
        right_text(
            &painter,
            x + cols.size_w - 6.0,
            y,
            &format_size(t.size(id)),
            theme::text(),
            true,
        );
        x += cols.size_w;
        bar(&painter, x + 6.0, y, cols.bar_w - 12.0, frac, bar_color);
        x += cols.bar_w;
        right_text(&painter, x + cols.pct_w - 6.0, y, &pct(frac), theme::text_dim(), false);
        x += cols.pct_w;
        if t.is_dir(id) {
            right_text(
                &painter,
                x + cols.files_w - 6.0,
                y,
                &group(t.files(id) as u64),
                theme::text_dim(),
                false,
            );
        }
        x += cols.files_w;
        right_text(
            &painter,
            x + cols.time_w - 6.0,
            y,
            &format_time(t.mtime(id)),
            theme::text_faint(),
            false,
        );

        if resp.clicked() {
            let caret = has_kids
                && resp
                    .interact_pointer_pos()
                    .is_some_and(|p| p.x < x0 + indent + 14.0 && p.x > x0 + indent - 2.0);
            if ui.input(|i| i.modifiers.command) && id != Tree::ROOT && !self.marked.remove(&id) {
                self.marked.insert(id);
            }
            self.cur = id;
            if caret {
                self.toggle(id);
            }
        }
        if resp.double_clicked() {
            if has_kids {
                self.toggle(id);
            } else {
                self.reveal(id);
            }
        }
    }

    fn big_row(&mut self, ui: &mut Ui, cols: &Cols, i: usize, row_h: f32) {
        let Some(t) = &self.tree else { return };
        let id = self.big[i];
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, row_h), Sense::click());
        let marked = self.marked.contains(&id);
        let painter = ui.painter_at(rect);
        row_bg(&painter, rect, i == self.big_cur, marked, resp.hovered());
        let x0 = rect.left();
        let y = rect.center().y;
        right_text(&painter, x0 + 40.0, y, &(i + 1).to_string(), theme::text_faint(), false);
        let (bar_color, name_color) = draw_icon(&painter, t, id, egui::pos2(x0 + 58.0, y), marked);
        let name_w = cols.name_w * 0.45;
        let name_rect = egui::Rect::from_min_max(
            egui::pos2(x0 + 72.0, rect.top()),
            egui::pos2(x0 + name_w, rect.bottom()),
        );
        painter.with_clip_rect(name_rect).text(
            egui::pos2(name_rect.left(), y),
            Align2::LEFT_CENTER,
            t.name(id),
            FontId::proportional(theme::fs(13.5)),
            name_color,
        );
        let dir_rect = egui::Rect::from_min_max(
            egui::pos2(x0 + name_w + 4.0, rect.top()),
            egui::pos2(x0 + cols.name_w - 8.0, rect.bottom()),
        );
        let folder = t
            .parent(id)
            .map(|p| t.path(p).display().to_string())
            .unwrap_or_default();
        painter.with_clip_rect(dir_rect).text(
            egui::pos2(dir_rect.left(), y),
            Align2::LEFT_CENTER,
            folder,
            FontId::proportional(theme::fs(12.5)),
            theme::text_faint(),
        );
        let top = self.big.first().map(|&b| t.size(b)).unwrap_or(1).max(1);
        let frac = t.size(id) as f32 / top as f32;
        let mut x = x0 + cols.name_w;
        right_text(
            &painter,
            x + cols.size_w - 6.0,
            y,
            &format_size(t.size(id)),
            theme::text(),
            true,
        );
        x += cols.size_w;
        bar(&painter, x + 6.0, y, cols.bar_w - 12.0, frac, bar_color);
        x += cols.bar_w;
        let disk = t.size(Tree::ROOT).max(1);
        right_text(
            &painter,
            x + cols.pct_w - 6.0,
            y,
            &pct(t.size(id) as f32 / disk as f32),
            theme::text_dim(),
            false,
        );
        x += cols.pct_w + cols.files_w;
        right_text(
            &painter,
            x + cols.time_w - 6.0,
            y,
            &format_time(t.mtime(id)),
            theme::text_faint(),
            false,
        );
        if resp.clicked() {
            if ui.input(|i| i.modifiers.command) && !self.marked.remove(&id) {
                self.marked.insert(id);
            }
            self.big_cur = i;
        }
        if resp.double_clicked() {
            self.reveal(id);
        }
    }
}

/// Корень тома: `C:\` для `C:\Users\Mike`.
fn volume_root(p: &Path) -> PathBuf {
    p.ancestors()
        .last()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| p.to_path_buf())
}

struct Cols {
    name_w: f32,
    size_w: f32,
    bar_w: f32,
    pct_w: f32,
    files_w: f32,
    time_w: f32,
}

impl Cols {
    fn new(w: f32, tab: Tab) -> Self {
        let (size_w, bar_w, pct_w, files_w, time_w) = (88.0, 150.0, 64.0, 96.0, 132.0);
        let files_w = if tab == Tab::Big { 0.0 } else { files_w };
        let fixed = size_w + bar_w + pct_w + files_w + time_w;
        Self {
            name_w: (w - fixed).max(200.0),
            size_w,
            bar_w,
            pct_w,
            files_w,
            time_w,
        }
    }
}

fn header_row(ui: &mut Ui, c: &Cols, tab: Tab) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 24.0), Sense::hover());
    let p = ui.painter_at(rect);
    let y = rect.center().y;
    let font = FontId::proportional(theme::fs(12.0));
    let col = theme::text_faint();
    let x0 = rect.left();
    if tab == Tab::Tree {
        p.text(egui::pos2(x0 + 8.0, y), Align2::LEFT_CENTER, "Имя", font.clone(), col);
    } else {
        p.text(egui::pos2(x0 + 40.0, y), Align2::RIGHT_CENTER, "#", font.clone(), col);
        p.text(egui::pos2(x0 + 72.0, y), Align2::LEFT_CENTER, "Файл", font.clone(), col);
        let folder_x = x0 + c.name_w * 0.45 + 4.0;
        p.text(egui::pos2(folder_x, y), Align2::LEFT_CENTER, "Папка", font.clone(), col);
    }
    let mut x = x0 + c.name_w;
    p.text(
        egui::pos2(x + c.size_w - 6.0, y),
        Align2::RIGHT_CENTER,
        "Размер",
        font.clone(),
        col,
    );
    x += c.size_w;
    let share = if tab == Tab::Tree {
        "Доля в папке"
    } else {
        "Против №1"
    };
    p.text(egui::pos2(x + 6.0, y), Align2::LEFT_CENTER, share, font.clone(), col);
    x += c.bar_w;
    let pct_title = if tab == Tab::Tree { "%" } else { "% всего" };
    p.text(
        egui::pos2(x + c.pct_w - 6.0, y),
        Align2::RIGHT_CENTER,
        pct_title,
        font.clone(),
        col,
    );
    x += c.pct_w;
    if c.files_w > 0.0 {
        p.text(
            egui::pos2(x + c.files_w - 6.0, y),
            Align2::RIGHT_CENTER,
            "Файлов",
            font.clone(),
            col,
        );
    }
    x += c.files_w;
    p.text(
        egui::pos2(x + c.time_w - 6.0, y),
        Align2::RIGHT_CENTER,
        "Изменён",
        font,
        col,
    );
    p.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, theme::border()));
}

fn row_bg(p: &egui::Painter, rect: egui::Rect, cur: bool, marked: bool, hovered: bool) {
    let fill = if cur {
        theme::cursor_bg()
    } else if marked {
        theme::mark_bg()
    } else if hovered {
        theme::surface_2()
    } else {
        return;
    };
    p.rect_filled(rect, 4.0, fill);
}

/// Иконка объекта; возвращает цвет столбика и цвет имени.
fn draw_icon(p: &egui::Painter, t: &Tree, id: u32, pos: egui::Pos2, marked: bool) -> (Color32, Color32) {
    let name_color = if marked { theme::mark() } else { theme::text() };
    if t.is_dir(id) {
        let (icon, family, c) = if t.is_link(id) {
            (ic::LINK, theme::icons(), theme::text_dim())
        } else if t.is_denied(id) {
            (ic::LOCK_SIMPLE, theme::icons(), theme::text_faint())
        } else {
            (egui_phosphor::fill::FOLDER, theme::fill_family(), theme::folder())
        };
        p.text(
            pos,
            Align2::CENTER_CENTER,
            icon,
            FontId::new(theme::fs(16.0), family),
            c,
        );
        (theme::accent(), name_color)
    } else if t.is_link(id) {
        p.text(
            pos,
            Align2::CENTER_CENTER,
            ic::LINK,
            FontId::new(theme::fs(15.0), theme::icons()),
            theme::text_dim(),
        );
        (theme::text_faint(), theme::text_dim())
    } else {
        let (icon, c) = theme::file_icon(&t.ext(id));
        p.text(
            pos,
            Align2::CENTER_CENTER,
            icon,
            FontId::new(theme::fs(15.0), theme::icons()),
            c,
        );
        (c, name_color)
    }
}

fn bar(p: &egui::Painter, x: f32, y: f32, w: f32, frac: f32, color: Color32) {
    let h = 8.0;
    let r = egui::Rect::from_min_size(egui::pos2(x, y - h / 2.0), egui::vec2(w, h));
    p.rect_filled(r, 4.0, theme::surface_3());
    let fw = (w * frac.clamp(0.0, 1.0)).max(if frac > 0.0 { 2.0 } else { 0.0 });
    if fw > 0.0 {
        p.rect_filled(egui::Rect::from_min_size(r.min, egui::vec2(fw, h)), 4.0, color);
    }
}

fn right_text(p: &egui::Painter, x: f32, y: f32, text: &str, color: Color32, strong: bool) {
    let font = if strong {
        FontId::new(theme::fs(13.0), theme::semibold())
    } else {
        FontId::proportional(theme::fs(12.5))
    };
    p.text(egui::pos2(x, y), Align2::RIGHT_CENTER, text, font, color);
}

fn pct(frac: f32) -> String {
    let v = frac * 100.0;
    if v > 0.0 && v < 0.05 {
        "< 0,1 %".to_string()
    } else if v >= 10.0 {
        format!("{v:.0} %")
    } else {
        format!("{v:.1} %").replace('.', ",")
    }
}

fn progress_ui(ui: &mut Ui, scan: &Scan) {
    let p = scan.progress();
    ui.add_space(ui.available_height() * 0.3);
    ui.vertical_centered(|ui| {
        ui.spinner();
        ui.add_space(8.0);
        ui.label(
            RichText::new(
                format!(
                    "Сканирую… {} · {} · {:.1} с",
                    plural(p.files, "файл", "файла", "файлов"),
                    format_size(p.bytes),
                    p.elapsed.as_secs_f32()
                )
                .replace('.', ","),
            )
            .family(theme::semibold())
            .size(theme::fs(15.0))
            .color(theme::text()),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new(p.current)
                .size(theme::fs(12.0))
                .color(theme::text_faint()),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new(format!("{}", scan.root().display()))
                .size(theme::fs(12.0))
                .color(theme::text_dim()),
        );
    });
}

fn disk_bar(ui: &mut Ui, free: u64, total: u64) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(220.0, 10.0), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 5.0, theme::surface_3());
    let used = 1.0 - free as f32 / total.max(1) as f32;
    let c = if used > 0.9 { theme::danger() } else { theme::accent() };
    p.rect_filled(
        egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * used.clamp(0.0, 1.0), rect.height())),
        5.0,
        c,
    );
}

fn button(ui: &mut Ui, icon: &str, text: &str, tip: &str) -> egui::Response {
    let job = theme::icon_job(icon, text, theme::fs(13.0), theme::text_dim(), theme::text());
    ui.add(egui::Button::new(job).min_size(egui::vec2(0.0, 28.0)))
        .on_hover_text(tip)
}

/// Число с пробелами между тысячами.
fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push('\u{A0}');
        }
        out.push(c);
    }
    out
}

fn plural(n: u64, one: &str, few: &str, many: &str) -> String {
    let (a, b) = (n % 10, n % 100);
    let w = if a == 1 && b != 11 {
        one
    } else if (2..=4).contains(&a) && !(12..=14).contains(&b) {
        few
    } else {
        many
    };
    format!("{} {w}", group(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_and_words() {
        assert_eq!(pct(0.5), "50 %");
        assert_eq!(pct(0.0123), "1,2 %");
        assert_eq!(plural(21, "файл", "файла", "файлов"), "21 файл");
        assert_eq!(plural(1_234, "файл", "файла", "файлов"), "1\u{A0}234 файла");
    }

    #[test]
    fn keyboard_marks_and_delete_request() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("big.bin"), vec![0u8; 4000]).unwrap();
        std::fs::create_dir(t.path().join("d")).unwrap();
        std::fs::write(t.path().join("d").join("x.txt"), b"abc").unwrap();
        let ctx = egui::Context::default();
        let mut v = DiskView::new(&ctx, t.path().to_path_buf());
        while v.is_scanning() {
            v.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        v.rebuild_rows();
        // Корень, big.bin, d (раскрыт как самая крупная папка? нет — крупнее файл, папка свёрнута).
        let names: Vec<String> = v
            .rows
            .iter()
            .map(|r| v.tree.as_ref().unwrap().name(r.0).to_string())
            .collect();
        assert_eq!(&names[1..], ["big.bin", "d"]);
        v.move_by(1);
        v.request_delete(false);
        match v.events.pop() {
            Some(Event::Delete { paths, permanent }) => {
                assert_eq!(paths, vec![t.path().join("big.bin")]);
                assert!(!permanent);
            }
            _ => panic!("ожидали удаление"),
        }
        std::fs::remove_file(t.path().join("big.bin")).unwrap();
        v.settle();
        assert_eq!(v.tree.as_ref().unwrap().size(Tree::ROOT), 3);
        assert_eq!(v.big.len(), 1);
        // Корень удалить нельзя.
        v.cur = Tree::ROOT;
        v.tab = Tab::Tree;
        v.request_delete(true);
        assert!(v.events.is_empty());
    }
}
