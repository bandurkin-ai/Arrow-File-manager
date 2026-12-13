//! «Анализ места» (Alt+F10): что занимает диск. Занимает место панелей, как редактор.
//! Вкладки: карта (treemap) рядом с деревом папок и тысяча самых крупных файлов.
//! Del — в корзину, Shift+Del — насовсем (через обычное окно удаления).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use egui::{Align2, Color32, CornerRadius, FontId, Key, Margin, Modifiers, RichText, Sense, Stroke, Ui};
use egui_phosphor::regular as ic;
use strela_core::cleanup::{self, Category, DupGroup, DupSearch, Found};
use strela_core::diskmap::{self, Scan, Tree};
use strela_core::sunburst::{self, Arc};
use strela_core::treemap::{self, Cell};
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
    /// Перезапуститься от имени администратора и открыть анализ этой папки.
    Elevate(PathBuf),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Tree,
    Big,
    Clean,
}

/// Строка списка на вкладке «Что удалить».
#[derive(Clone, Copy)]
enum CleanRow {
    /// Заголовок группы дубликатов: размер одной копии и сколько копий.
    Group(u64, usize),
    /// Объект; `true` — копия, которая остаётся.
    Item(u32, bool),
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
    /// Корень карты (куда «зашли» двойным щелчком).
    focus: u32,
    /// Раскладка карты: (корень, прямоугольник, поколение дерева) и клетки.
    map: Option<(MapKey, Vec<Cell>)>,
    /// Вид справа от дерева: кольца (sunburst) вместо прямоугольников (Ctrl+M).
    pub rings: bool,
    /// Раскладка колец: (корень, число колец, поколение дерева) и дуги.
    arcs: Option<((u32, u16, u64), Vec<Arc>)>,
    /// Растёт при каждом изменении дерева: раскладку надо пересчитать.
    gen: u64,
    /// «Что удалить»: найденный мусор (для поколения дерева `junk_gen`).
    junk: Vec<Found>,
    junk_gen: u64,
    /// Отмеченные категории (сначала — безопасные).
    checked: HashSet<Category>,
    checked_init: bool,
    clean_sel: Category,
    clean_rows: Vec<CleanRow>,
    clean_cur: usize,
    dups: Option<Vec<DupGroup>>,
    dup_search: Option<DupSearch>,
    /// Запущены от имени администратора (иначе MFT не прочитать).
    elevated: bool,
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
            focus: Tree::ROOT,
            map: None,
            rings: false,
            arcs: None,
            gen: 0,
            elevated: strela_core::sys::is_elevated(),
            junk: Vec::new(),
            junk_gen: u64::MAX,
            checked: HashSet::new(),
            checked_init: false,
            clean_sel: Category::Temp,
            clean_rows: Vec::new(),
            clean_cur: 0,
            dups: None,
            dup_search: None,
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
        self.focus = Tree::ROOT;
        self.gen += 1;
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
            Tab::Clean => match self.clean_rows.get(self.clean_cur) {
                Some(CleanRow::Item(id, _)) => Some(*id),
                _ => None,
            },
        }
    }

    /// Отмеченное, а если ничего не отмечено — то, что под курсором. Без вложенных в отмеченные папки.
    fn targets(&self) -> Vec<u32> {
        let Some(t) = &self.tree else { return Vec::new() };
        let clean;
        let set = if self.tab == Tab::Clean {
            // «Что удалить»: всё из отмеченных категорий.
            clean = self.checked_items();
            &clean
        } else {
            if self.marked.is_empty() {
                return self.current().filter(|&c| c != Tree::ROOT).into_iter().collect();
            }
            &self.marked
        };
        let mut v: Vec<u32> = set
            .iter()
            .copied()
            .filter(|&m| {
                let mut p = t.parent(m);
                while let Some(x) = p {
                    if set.contains(&x) {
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
            while t.is_removed(self.focus) {
                self.focus = t.parent(self.focus).unwrap_or(Tree::ROOT);
            }
            self.rows_dirty = true;
            self.gen += 1;
        }
    }

    /// Поставить курсор дерева на узел и раскрыть путь к нему.
    fn select(&mut self, id: u32) {
        let Some(t) = &self.tree else { return };
        let mut p = t.parent(id);
        while let Some(x) = p {
            self.expanded.insert(x);
            p = t.parent(x);
        }
        self.cur = id;
        self.rows_dirty = true;
        self.scroll_to_cursor = true;
    }

    /// Зайти на карте в папку.
    fn zoom_in(&mut self, id: u32) {
        let Some(t) = &self.tree else { return };
        let dir = if t.is_dir(id) {
            id
        } else {
            t.parent(id).unwrap_or(Tree::ROOT)
        };
        if t.has_children(dir) {
            self.focus = dir;
        }
    }

    fn zoom_out(&mut self) {
        if let Some(p) = self.tree.as_ref().and_then(|t| t.parent(self.focus)) {
            self.focus = p;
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
            Tab::Clean => self.clean_rows.len(),
        };
        if len == 0 {
            return;
        }
        let at = match self.tab {
            Tab::Tree => self.cur_row(),
            Tab::Big => self.big_cur,
            Tab::Clean => self.clean_cur,
        };
        let to = (at as isize + delta).clamp(0, len as isize - 1) as usize;
        match self.tab {
            Tab::Tree => self.cur = self.rows[to].0,
            Tab::Big => self.big_cur = to,
            Tab::Clean => self.clean_cur = to,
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
        if k(Modifiers::COMMAND, Key::Num3) {
            self.set_tab(Tab::Clean);
        }
        if k(Modifiers::NONE, Key::Tab) {
            self.set_tab(match self.tab {
                Tab::Tree => Tab::Big,
                Tab::Big => Tab::Clean,
                Tab::Clean => Tab::Tree,
            });
        }
        if k(Modifiers::ALT, Key::ArrowDown) {
            if let Some(id) = self.current() {
                self.zoom_in(id);
            }
        }
        if k(Modifiers::ALT, Key::ArrowUp) {
            self.zoom_out();
        }
        if k(Modifiers::COMMAND, Key::M) {
            self.rings = !self.rings;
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
        if self.tab == Tab::Clean && k(Modifiers::NONE, Key::Space) {
            let c = self.clean_sel;
            if !self.checked.remove(&c) {
                self.checked.insert(c);
            }
        } else if k(Modifiers::NONE, Key::Space) || k(Modifiers::NONE, Key::Insert) {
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
        self.refresh_clean();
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
                        if s.mft {
                            text = text.replace(&format!(" · потоков: {}", s.threads), "");
                        }
                        ui.label(RichText::new(text).size(theme::fs(12.5)).color(theme::text_faint()));
                        if s.mft {
                            ui.label(
                                RichText::new(format!("{} MFT", ic::LIGHTNING))
                                    .size(theme::fs(12.5))
                                    .color(theme::success()),
                            )
                            .on_hover_text("Прочитано напрямую из таблицы MFT тома NTFS");
                        } else if cfg!(windows) && !self.elevated && diskmap::uses_mft(&self.root) {
                            let b = egui::Button::new(
                                RichText::new(format!("{} Быстрее от имени администратора", ic::LIGHTNING))
                                    .size(theme::fs(12.0))
                                    .color(theme::accent()),
                            )
                            .frame(false);
                            if ui
                                .add(b)
                                .on_hover_text(
                                    "С правами администратора Стрела читает таблицу MFT тома напрямую: \
                                     весь диск за секунды и без «нет доступа»",
                                )
                                .clicked()
                            {
                                self.events.push(Event::Elevate(self.root.clone()));
                            }
                        }
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let big = format!("Крупные файлы · {}", self.big.len());
                    let junk: u64 =
                        self.junk.iter().map(|f| f.bytes).sum::<u64>() + self.dup_found().map_or(0, |f| f.bytes);
                    let clean = if junk > 0 {
                        format!("Что удалить · {}", format_size(junk))
                    } else {
                        "Что удалить".to_string()
                    };
                    for (tab, title, icon, key) in [
                        (Tab::Tree, "Карта и дерево", ic::SQUARES_FOUR, "Ctrl+1"),
                        (Tab::Big, big.as_str(), ic::LIST_NUMBERS, "Ctrl+2"),
                        (Tab::Clean, clean.as_str(), ic::BROOM, "Ctrl+3"),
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
                let label = if self.tab == Tab::Clean {
                    format!(
                        "к удалению: {}",
                        plural(targets.len() as u64, "объект", "объекта", "объектов")
                    )
                } else if self.marked.is_empty() {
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
                            RichText::new("Пробел — отметить · Enter — раскрыть · Alt+↓ / Alt+↑ — карта внутрь / наружу · Ctrl+Enter — показать в панели")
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
        if self.tab == Tab::Clean {
            self.clean_ui(ui);
            return;
        }
        if self.tab != Tab::Tree {
            self.rows_ui(ui);
            return;
        }
        let full = ui.available_rect_before_wrap();
        let gap = 10.0;
        let left_w = (full.width() * 0.44).clamp(380.0, (full.width() - 320.0).max(380.0));
        let lr = egui::Rect::from_min_size(full.min, egui::vec2(left_w, full.height()));
        let rr = egui::Rect::from_min_max(egui::pos2(lr.right() + gap, full.top()), full.max);
        ui.scope_builder(egui::UiBuilder::new().max_rect(lr), |ui| self.rows_ui(ui));
        if rr.width() > 120.0 {
            ui.scope_builder(egui::UiBuilder::new().max_rect(rr), |ui| self.map_ui(ui));
        }
        ui.allocate_rect(full, Sense::hover());
    }

    fn rows_ui(&mut self, ui: &mut Ui) {
        let row_h = theme::row_h() + 4.0;
        let len = match self.tab {
            Tab::Tree => self.rows.len(),
            Tab::Big | Tab::Clean => self.big.len(),
        };
        let cur = match self.tab {
            Tab::Tree => self.cur_row(),
            Tab::Big | Tab::Clean => self.big_cur,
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
                        Tab::Big | Tab::Clean => "disk-big",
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
                            Tab::Big | Tab::Clean => self.big_row(ui, &cols, i, row_h),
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
        if t.is_dir(id) && cols.files_w > 0.0 {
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
        if cols.time_w > 0.0 {
            right_text(
                &painter,
                x + cols.time_w - 6.0,
                y,
                &format_time(t.mtime(id)),
                theme::text_faint(),
                false,
            );
        }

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

/// Когда раскладку карты надо пересчитать: другой корень, размер или дерево.
#[derive(Clone, Copy, PartialEq)]
struct MapKey {
    focus: u32,
    rect: [i32; 4],
    gen: u64,
}

impl DiskView {
    fn map_ui(&mut self, ui: &mut Ui) {
        let Some(t) = &self.tree else { return };
        // Хлебные крошки: путь от корня анализа до корня карты.
        let mut chain = vec![self.focus];
        while let Some(p) = t.parent(*chain.last().unwrap()) {
            chain.push(p);
        }
        chain.reverse();
        let mut go = None;
        let mut toggle = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.set_min_height(26.0);
            if chain.len() > 1 {
                let up = egui::Button::new(theme::icon(ic::ARROW_UP).size(theme::fs(13.0)).color(theme::text_dim()))
                    .frame(false)
                    .min_size(egui::vec2(24.0, 24.0));
                if ui.add(up).on_hover_text("Наружу (Alt+↑, правый щелчок)").clicked() {
                    go = t.parent(self.focus);
                }
            }
            for (i, &id) in chain.iter().enumerate() {
                if i > 0 {
                    ui.label(RichText::new("›").size(theme::fs(12.5)).color(theme::text_faint()));
                }
                let last = i + 1 == chain.len();
                let name = if id == Tree::ROOT {
                    t.root_path().display().to_string()
                } else {
                    t.name(id).to_string()
                };
                let text = RichText::new(name).size(theme::fs(12.5)).color(if last {
                    theme::text()
                } else {
                    theme::text_dim()
                });
                if ui.add(egui::Button::new(text).frame(false)).clicked() && !last {
                    go = Some(id);
                }
            }
            ui.label(
                RichText::new(format!("  ·  {}", format_size(t.size(self.focus))))
                    .size(theme::fs(12.5))
                    .color(theme::text_faint()),
            );
            theme::right_row(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                for (rings, icon, tip) in [
                    (true, ic::CHART_DONUT, "Кольца (Ctrl+M)"),
                    (false, ic::SQUARES_FOUR, "Прямоугольники (Ctrl+M)"),
                ] {
                    let on = self.rings == rings;
                    let b = egui::Button::new(theme::icon(icon).size(theme::fs(14.0)).color(if on {
                        theme::text()
                    } else {
                        theme::text_faint()
                    }))
                    .fill(if on { theme::surface_3() } else { Color32::TRANSPARENT })
                    .min_size(egui::vec2(30.0, 24.0));
                    if ui.add(b).on_hover_text(tip).clicked() {
                        toggle = Some(rings);
                    }
                }
            });
        });
        if let Some(g) = go {
            self.focus = g;
        }
        if let Some(r) = toggle {
            self.rings = r;
        }
        ui.add_space(2.0);
        if self.rings {
            self.rings_ui(ui);
            return;
        }
        let Some(t) = &self.tree else { return };
        let rect = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(rect, Sense::click());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 8.0, theme::surface());
        let area = rect.shrink(4.0);
        let key = MapKey {
            focus: self.focus,
            rect: [
                area.left() as i32,
                area.top() as i32,
                area.width() as i32,
                area.height() as i32,
            ],
            gen: self.gen,
        };
        if self.map.as_ref().is_none_or(|(k, _)| *k != key) {
            let r = treemap::Rect::new(area.left(), area.top(), area.width(), area.height());
            self.map = Some((key, treemap::layout(t, self.focus, r)));
        }
        let cells = &self.map.as_ref().unwrap().1;
        let to_rect =
            |c: &Cell| egui::Rect::from_min_size(egui::pos2(c.rect.x, c.rect.y), egui::vec2(c.rect.w, c.rect.h));

        // Сначала заливка одним мешем (тысячи клеток за один вызов), потом подписи и рамки.
        let mut mesh = egui::Mesh::default();
        for c in cells {
            let r = to_rect(c);
            if c.open {
                let fill = if c.depth % 2 == 0 {
                    theme::surface_2()
                } else {
                    theme::surface_3()
                };
                mesh.add_colored_rect(r, fill);
            } else {
                cushion(&mut mesh, r, cell_color(t, c.id));
            }
        }
        painter.add(egui::Shape::mesh(mesh));
        let small = FontId::proportional(theme::fs(11.0));
        for c in cells {
            let r = to_rect(c);
            if c.open {
                painter.rect_stroke(r, 0.0, Stroke::new(1.0, theme::border()), egui::StrokeKind::Inside);
                let head = egui::Rect::from_min_size(r.min, egui::vec2(r.width(), treemap::HEADER));
                if head.width() > 40.0 {
                    let name = if c.id == Tree::ROOT {
                        t.root_path().display().to_string()
                    } else {
                        t.name(c.id).to_string()
                    };
                    painter.with_clip_rect(head.shrink2(egui::vec2(4.0, 0.0))).text(
                        egui::pos2(head.left() + 5.0, head.center().y),
                        Align2::LEFT_CENTER,
                        format!("{name}  {}", format_size(t.size(c.id))),
                        small.clone(),
                        theme::text_dim(),
                    );
                }
            } else if r.width() > 54.0 && r.height() > 30.0 {
                let clip = painter.with_clip_rect(r.shrink(3.0));
                clip.text(
                    egui::pos2(r.left() + 5.0, r.top() + 4.0),
                    Align2::LEFT_TOP,
                    t.name(c.id),
                    FontId::new(theme::fs(11.5), theme::semibold()),
                    Color32::from_white_alpha(235),
                );
                clip.text(
                    egui::pos2(r.left() + 5.0, r.top() + 18.0),
                    Align2::LEFT_TOP,
                    format_size(t.size(c.id)),
                    small.clone(),
                    Color32::from_white_alpha(190),
                );
            }
        }
        // Отмеченные, курсор и наведение — поверх всего.
        for c in cells {
            if self.marked.contains(&c.id) {
                painter.rect_stroke(
                    to_rect(c),
                    0.0,
                    Stroke::new(2.5, theme::mark()),
                    egui::StrokeKind::Inside,
                );
            }
        }
        if let Some(c) = cells.iter().find(|c| c.id == self.cur && c.id != self.focus) {
            let r = to_rect(c);
            painter.rect_stroke(r, 0.0, Stroke::new(3.0, Color32::BLACK), egui::StrokeKind::Inside);
            painter.rect_stroke(r, 0.0, Stroke::new(1.5, Color32::WHITE), egui::StrokeKind::Inside);
        }
        let hovered = resp
            .hover_pos()
            .and_then(|p| treemap::hit(cells, p.x, p.y))
            .map(|i| cells[i]);
        if let Some(c) = hovered {
            painter.rect_stroke(
                to_rect(&c),
                0.0,
                Stroke::new(1.0, Color32::from_white_alpha(200)),
                egui::StrokeKind::Inside,
            );
        }
        let tip = hovered.map(|c| self.map_tip(t, c.id));
        let clicked = resp.clicked();
        let double = resp.double_clicked();
        let secondary = resp.secondary_clicked();
        if let Some(tip) = tip {
            resp.on_hover_text_at_pointer(tip);
        }
        if let Some(c) = hovered {
            if clicked {
                if ui.input(|i| i.modifiers.command) && c.id != Tree::ROOT && !self.marked.remove(&c.id) {
                    self.marked.insert(c.id);
                }
                self.select(c.id);
            }
            if double {
                self.zoom_in(c.id);
            }
        }
        if secondary {
            self.zoom_out();
        }
    }

    /// Подсказка при наведении: путь, размер и доля от корня карты.
    fn map_tip(&self, t: &Tree, id: u32) -> String {
        let total = t.size(self.focus).max(1);
        format!(
            "{}\n{} · {} от «{}»",
            t.path(id).display(),
            format_size(t.size(id)),
            pct(t.size(id) as f32 / total as f32),
            if self.focus == Tree::ROOT {
                t.root_path().display().to_string()
            } else {
                t.name(self.focus).to_string()
            }
        )
    }

    /// Кольца (sunburst): в центре — корень карты, вокруг уровни вложенности.
    fn rings_ui(&mut self, ui: &mut Ui) {
        let rect = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(rect, Sense::click());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 8.0, theme::surface());
        let Some(t) = &self.tree else { return };
        let g = Rings::new(rect);
        let key = (self.focus, g.count, self.gen);
        if self.arcs.as_ref().is_none_or(|(k, _)| *k != key) {
            self.arcs = Some((key, sunburst::layout(t, self.focus, g.count)));
        }
        let arcs = &self.arcs.as_ref().unwrap().1;

        let mut mesh = egui::Mesh::default();
        for a in arcs {
            let c = ring_color(t, self.focus, a.id);
            g.fill(&mut mesh, a, c);
        }
        painter.add(egui::Shape::mesh(mesh));
        // Подписи — где дуга достаточно длинная.
        let small = FontId::proportional(theme::fs(11.0));
        for a in arcs {
            let (r_in, r_out) = g.radii(a.depth);
            let mid_r = (r_in + r_out) / 2.0;
            let len = a.span() * std::f32::consts::TAU * mid_r;
            let name = t.name(a.id);
            let need = name.chars().count() as f32 * theme::fs(11.0) * 0.55 + 8.0;
            if len > need.max(40.0) && r_out - r_in >= 16.0 {
                painter.text(
                    g.point((a.a0 + a.a1) / 2.0, mid_r),
                    Align2::CENTER_CENTER,
                    name,
                    small.clone(),
                    Color32::from_white_alpha(235),
                );
            }
        }
        // Центр: корень карты, его размер; щелчок — наружу.
        painter.circle_filled(g.c, g.r0 - 2.0, theme::surface_3());
        let center_name = if self.focus == Tree::ROOT {
            t.root_path().display().to_string()
        } else {
            t.name(self.focus).to_string()
        };
        let clip = painter.with_clip_rect(egui::Rect::from_center_size(g.c, egui::vec2(g.r0 * 1.8, g.r0 * 1.8)));
        clip.text(
            g.c - egui::vec2(0.0, 9.0),
            Align2::CENTER_CENTER,
            center_name,
            FontId::new(theme::fs(12.0), theme::semibold()),
            theme::text(),
        );
        clip.text(
            g.c + egui::vec2(0.0, 9.0),
            Align2::CENTER_CENTER,
            format_size(t.size(self.focus)),
            small.clone(),
            theme::text_dim(),
        );
        // Отмеченные, курсор и наведение — поверх.
        for a in arcs {
            if self.marked.contains(&a.id) {
                painter.add(egui::Shape::closed_line(g.outline(a), Stroke::new(2.5, theme::mark())));
            }
        }
        if let Some(a) = arcs.iter().find(|a| a.id == self.cur) {
            let pts = g.outline(a);
            painter.add(egui::Shape::closed_line(pts.clone(), Stroke::new(3.0, Color32::BLACK)));
            painter.add(egui::Shape::closed_line(pts, Stroke::new(1.5, Color32::WHITE)));
        }
        let hovered = resp.hover_pos().and_then(|p| g.hit(arcs, p));
        if let Some(Some(i)) = hovered {
            painter.add(egui::Shape::closed_line(
                g.outline(&arcs[i]),
                Stroke::new(1.0, Color32::from_white_alpha(220)),
            ));
        }
        let hovered_id = hovered.map(|h| h.map(|i| arcs[i].id));
        let tip = match hovered_id {
            Some(Some(id)) => Some(self.map_tip(t, id)),
            Some(None) if self.focus != Tree::ROOT => Some("Щелчок — на уровень выше".to_string()),
            _ => None,
        };
        let (clicked, double, secondary) = (resp.clicked(), resp.double_clicked(), resp.secondary_clicked());
        if let Some(tip) = tip {
            resp.on_hover_text_at_pointer(tip);
        }
        match hovered_id {
            Some(Some(id)) => {
                if clicked {
                    if ui.input(|i| i.modifiers.command) && !self.marked.remove(&id) {
                        self.marked.insert(id);
                    }
                    self.select(id);
                }
                if double {
                    self.zoom_in(id);
                }
            }
            Some(None) if clicked => self.zoom_out(),
            _ => {}
        }
        if secondary {
            self.zoom_out();
        }
    }
}

/// Геометрия колец в прямоугольнике: центр, радиус центра, ширина и число колец.
struct Rings {
    c: egui::Pos2,
    r0: f32,
    w: f32,
    count: u16,
}

impl Rings {
    fn new(rect: egui::Rect) -> Self {
        let radius = (rect.width().min(rect.height()) / 2.0 - 10.0).max(40.0);
        let r0 = (radius * 0.24).max(34.0).min(radius - 20.0);
        let count = (((radius - r0) / 34.0) as u16).clamp(2, 8);
        Self {
            c: rect.center(),
            r0,
            w: (radius - r0) / count as f32,
            count,
        }
    }

    fn radii(&self, depth: u16) -> (f32, f32) {
        let r_in = self.r0 + (depth - 1) as f32 * self.w;
        (r_in, r_in + self.w)
    }

    /// Точка по доле круга (0 — «12 часов», по часовой стрелке) и радиусу.
    fn point(&self, frac: f32, r: f32) -> egui::Pos2 {
        let th = frac * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
        self.c + egui::vec2(th.cos(), th.sin()) * r
    }

    /// Края дуги с зазором ~1 точка между соседями.
    fn bounds(&self, a: &Arc) -> (f32, f32, f32, f32, usize) {
        let (r_in, r_out) = self.radii(a.depth);
        let (r_in, r_out) = (r_in + 0.75, r_out - 0.75);
        let gap = (0.5 / (std::f32::consts::TAU * r_in)).min(a.span() * 0.25);
        let (a0, a1) = (a.a0 + gap, a.a1 - gap);
        let steps = ((a1 - a0) * 180.0).ceil().clamp(1.0, 180.0) as usize;
        (r_in, r_out, a0, a1, steps)
    }

    fn fill(&self, mesh: &mut egui::Mesh, a: &Arc, c: Color32) {
        let (r_in, r_out, a0, a1, steps) = self.bounds(a);
        let inner = lerp(c, Color32::WHITE, 0.16);
        let outer = lerp(c, Color32::BLACK, 0.18);
        let uv = egui::epaint::WHITE_UV;
        let base = mesh.vertices.len() as u32;
        for s in 0..=steps {
            let f = a0 + (a1 - a0) * s as f32 / steps as f32;
            mesh.vertices.push(egui::epaint::Vertex {
                pos: self.point(f, r_in),
                uv,
                color: inner,
            });
            mesh.vertices.push(egui::epaint::Vertex {
                pos: self.point(f, r_out),
                uv,
                color: outer,
            });
        }
        for s in 0..steps as u32 {
            let i = base + s * 2;
            mesh.indices.extend_from_slice(&[i, i + 1, i + 3, i, i + 3, i + 2]);
        }
    }

    fn outline(&self, a: &Arc) -> Vec<egui::Pos2> {
        let (r_in, r_out, a0, a1, steps) = self.bounds(a);
        let f = |s: usize| a0 + (a1 - a0) * s as f32 / steps as f32;
        let mut pts: Vec<_> = (0..=steps).map(|s| self.point(f(s), r_out)).collect();
        pts.extend((0..=steps).rev().map(|s| self.point(f(s), r_in)));
        pts
    }

    /// Что под точкой: `Some(None)` — центр, `Some(Some(i))` — дуга, `None` — мимо.
    fn hit(&self, arcs: &[Arc], p: egui::Pos2) -> Option<Option<usize>> {
        let d = p - self.c;
        let r = d.length();
        if r < self.r0 {
            return Some(None);
        }
        let depth = ((r - self.r0) / self.w) as u16 + 1;
        if depth > self.count {
            return None;
        }
        let frac = ((d.y.atan2(d.x) + std::f32::consts::FRAC_PI_2) / std::f32::consts::TAU).rem_euclid(1.0);
        sunburst::hit(arcs, depth, frac).map(Some)
    }
}

/// Цвет дуги: у файла — по типу; у папки — цвет её «ветки» (папки первого кольца),
/// светлее с каждым уровнем, чтобы ветку было видно целиком.
fn ring_color(t: &Tree, focus: u32, id: u32) -> Color32 {
    if !t.is_dir(id) {
        return cell_color(t, id);
    }
    let (mut top, mut depth) = (id, 0);
    while let Some(p) = t.parent(top) {
        if p == focus {
            break;
        }
        top = p;
        depth += 1;
    }
    let h = t
        .name(top)
        .bytes()
        .fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    let c = PALETTE[h as usize % PALETTE.len()];
    lerp(c, Color32::WHITE, (depth as f32 * 0.1).min(0.4))
}

/// Цвета для типов без своего цвета и для веток колец.
const PALETTE: [Color32; 8] = [
    Color32::from_rgb(0x4E, 0x9A, 0xC7),
    Color32::from_rgb(0x8E, 0x7C, 0xC3),
    Color32::from_rgb(0x4F, 0xA8, 0x8B),
    Color32::from_rgb(0xC0, 0x8A, 0x4E),
    Color32::from_rgb(0xB0, 0x5F, 0x7C),
    Color32::from_rgb(0x6F, 0x9E, 0x4F),
    Color32::from_rgb(0x5A, 0x78, 0xC8),
    Color32::from_rgb(0xA8, 0x6E, 0xB8),
];

/// Цвет клетки: у файла — по типу, у нераскрытой папки — приглушённый.
fn cell_color(t: &Tree, id: u32) -> Color32 {
    if t.is_dir(id) {
        theme::folder().gamma_multiply(0.55)
    } else {
        let ext = t.ext(id);
        let (_, c) = theme::file_icon(&ext);
        if c != theme::file_icon("").1 || ext.is_empty() {
            return c;
        }
        // Тип без своего цвета: стабильный цвет по расширению, чтобы одинаковые файлы были видны группой.
        let h = ext.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
        PALETTE[h as usize % PALETTE.len()]
    }
}

/// «Подушка»: светлый левый верхний угол, тёмный правый нижний — клетки видно даже без рамок.
fn cushion(mesh: &mut egui::Mesh, r: egui::Rect, c: Color32) {
    let light = lerp(c, Color32::WHITE, 0.28);
    let mid = c;
    let dark = lerp(c, Color32::BLACK, 0.38);
    let i = mesh.vertices.len() as u32;
    let uv = egui::epaint::WHITE_UV;
    for (pos, col) in [
        (r.left_top(), light),
        (r.right_top(), mid),
        (r.right_bottom(), dark),
        (r.left_bottom(), mid),
    ] {
        mesh.vertices.push(egui::epaint::Vertex { pos, uv, color: col });
    }
    mesh.indices.extend_from_slice(&[i, i + 1, i + 2, i, i + 2, i + 3]);
}

fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

impl DiskView {
    /// Дубликаты как категория: все копии, кроме оставляемой.
    fn dup_found(&self) -> Option<Found> {
        let t = self.tree.as_ref()?;
        let groups = self.dups.as_ref()?;
        let items: Vec<u32> = groups.iter().flat_map(|g| g.files[1..].iter().copied()).collect();
        let bytes = items.iter().map(|&i| t.size(i)).sum();
        Some(Found {
            cat: Category::Duplicates,
            items,
            bytes,
        })
    }

    fn found(&self, cat: Category) -> Option<Found> {
        if cat == Category::Duplicates {
            return self.dup_found();
        }
        self.junk.iter().find(|f| f.cat == cat).cloned()
    }

    fn checked_items(&self) -> HashSet<u32> {
        let mut set = HashSet::new();
        for &cat in &Category::ALL {
            if self.checked.contains(&cat) {
                if let Some(f) = self.found(cat) {
                    set.extend(f.items);
                }
            }
        }
        set
    }

    /// Пересчитать мусор после нового сканирования или удаления; забрать дубликаты из фона.
    fn refresh_clean(&mut self) {
        let Some(t) = &self.tree else {
            self.junk.clear();
            self.dups = None;
            self.dup_search = None;
            return;
        };
        let mut changed = false;
        if let Some(found) = self.dup_search.as_ref().and_then(|s| s.take()) {
            self.dups = Some(found);
            self.dup_search = None;
            changed = true;
        }
        if self.junk_gen != self.gen {
            self.junk_gen = self.gen;
            self.junk = cleanup::find_junk(t, std::time::SystemTime::now());
            if let Some(groups) = &mut self.dups {
                for g in groups.iter_mut() {
                    g.files.retain(|&f| !t.is_removed(f));
                }
                groups.retain(|g| g.files.len() > 1);
            }
            if !self.checked_init {
                self.checked_init = true;
                self.checked = Category::ALL.iter().copied().filter(|c| c.safe()).collect();
                if let Some(f) = self.junk.first() {
                    self.clean_sel = f.cat;
                }
            }
            changed = true;
        }
        if changed {
            self.rebuild_clean_rows();
        }
    }

    fn rebuild_clean_rows(&mut self) {
        self.clean_rows.clear();
        if self.clean_sel == Category::Duplicates {
            if let Some(groups) = &self.dups {
                for g in groups {
                    self.clean_rows.push(CleanRow::Group(g.size, g.files.len()));
                    for (i, &f) in g.files.iter().enumerate() {
                        self.clean_rows.push(CleanRow::Item(f, i == 0));
                    }
                }
            }
        } else if let Some(f) = self.found(self.clean_sel) {
            self.clean_rows = f.items.iter().map(|&i| CleanRow::Item(i, false)).collect();
        }
        self.clean_cur = self.clean_cur.min(self.clean_rows.len().saturating_sub(1));
    }

    fn select_category(&mut self, cat: Category) {
        if self.clean_sel != cat {
            self.clean_sel = cat;
            self.clean_cur = 0;
            self.rebuild_clean_rows();
        }
    }

    fn clean_ui(&mut self, ui: &mut Ui) {
        let full = ui.available_rect_before_wrap();
        let gap = 10.0;
        let left_w = (full.width() * 0.4).clamp(340.0, 460.0).min(full.width());
        let lr = egui::Rect::from_min_size(full.min, egui::vec2(left_w, full.height()));
        let rr = egui::Rect::from_min_max(egui::pos2(lr.right() + gap, full.top()), full.max);
        ui.scope_builder(egui::UiBuilder::new().max_rect(lr), |ui| self.categories_ui(ui));
        if rr.width() > 160.0 {
            ui.scope_builder(egui::UiBuilder::new().max_rect(rr), |ui| self.clean_list_ui(ui));
        }
        ui.allocate_rect(full, Sense::hover());
    }

    fn categories_ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        egui::Frame::new()
            .fill(theme::surface())
            .stroke(Stroke::new(1.0, theme::border()))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(6, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_min_height(ui.available_height());
                let mut shown = 0;
                for &cat in &Category::ALL {
                    let found = self.found(cat);
                    if found.is_none() && cat != Category::Duplicates {
                        continue;
                    }
                    shown += 1;
                    let (bytes, count) = found.as_ref().map_or((0, 0), |f| (f.bytes, f.items.len()));
                    let w = ui.available_width();
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 54.0), Sense::click());
                    let p = ui.painter_at(rect);
                    let sel = self.clean_sel == cat;
                    if sel {
                        p.rect_filled(rect, 6.0, theme::cursor_bg());
                    } else if resp.hovered() {
                        p.rect_filled(rect, 6.0, theme::surface_2());
                    }
                    let checked = self.checked.contains(&cat);
                    let has = found.is_some();
                    let bx = egui::Rect::from_center_size(
                        egui::pos2(rect.left() + 18.0, rect.top() + 18.0),
                        egui::vec2(16.0, 16.0),
                    );
                    if has {
                        if checked {
                            p.rect_filled(bx, 4.0, theme::accent());
                            p.text(
                                bx.center(),
                                Align2::CENTER_CENTER,
                                ic::CHECK,
                                FontId::new(12.0, theme::icons()),
                                Color32::WHITE,
                            );
                        } else {
                            p.rect_stroke(bx, 4.0, Stroke::new(1.5, theme::text_faint()), egui::StrokeKind::Inside);
                        }
                    }
                    let x = rect.left() + 36.0;
                    p.text(
                        egui::pos2(x, rect.top() + 18.0),
                        Align2::LEFT_CENTER,
                        cat.title(),
                        FontId::new(theme::fs(13.5), theme::semibold()),
                        theme::text(),
                    );
                    let hint_rect = egui::Rect::from_min_max(
                        egui::pos2(x, rect.top() + 28.0),
                        egui::pos2(rect.right() - 86.0, rect.bottom()),
                    );
                    p.with_clip_rect(hint_rect).text(
                        egui::pos2(x, rect.top() + 38.0),
                        Align2::LEFT_CENTER,
                        cat.hint(),
                        FontId::proportional(theme::fs(11.5)),
                        theme::text_faint(),
                    );
                    let rx = rect.right() - 10.0;
                    if has {
                        right_text(&p, rx, rect.top() + 18.0, &format_size(bytes), theme::text(), true);
                        right_text(
                            &p,
                            rx,
                            rect.top() + 38.0,
                            &group(count as u64),
                            theme::text_faint(),
                            false,
                        );
                    } else if let Some(s) = &self.dup_search {
                        let done = s.checked.load(std::sync::atomic::Ordering::Relaxed);
                        right_text(&p, rx, rect.top() + 18.0, "ищу…", theme::accent(), false);
                        right_text(
                            &p,
                            rx,
                            rect.top() + 38.0,
                            &format!("{} из {}", group(done), group(s.total)),
                            theme::text_faint(),
                            false,
                        );
                        ctx.request_repaint_after(std::time::Duration::from_millis(150));
                    } else {
                        let br = egui::Rect::from_min_size(
                            egui::pos2(rect.right() - 80.0, rect.top() + 6.0),
                            egui::vec2(72.0, 26.0),
                        );
                        let b = ui.put(br, egui::Button::new(RichText::new("Найти").size(theme::fs(12.5))));
                        if b.clicked() {
                            if let Some(t) = &self.tree {
                                let c = ctx.clone();
                                self.dup_search = Some(DupSearch::start(t, move || c.request_repaint()));
                            }
                        }
                    }
                    if resp.clicked() {
                        let on_box = resp.interact_pointer_pos().is_some_and(|q| q.x < rect.left() + 34.0);
                        if on_box && has {
                            if !self.checked.remove(&cat) {
                                self.checked.insert(cat);
                            }
                        } else {
                            self.select_category(cat);
                        }
                    }
                    ui.add_space(2.0);
                }
                if shown == 1 && self.junk.is_empty() {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Мусора в известных местах не нашлось.")
                            .size(theme::fs(12.5))
                            .color(theme::text_dim()),
                    );
                }
                ui.add_space(10.0);
                let total: u64 = Category::ALL
                    .iter()
                    .filter(|c| self.checked.contains(c))
                    .filter_map(|&c| self.found(c))
                    .map(|f| f.bytes)
                    .sum();
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Отмечено:")
                            .size(theme::fs(13.0))
                            .color(theme::text_dim()),
                    );
                    ui.label(
                        RichText::new(format_size(total))
                            .family(theme::semibold())
                            .size(theme::fs(13.0))
                            .color(theme::success()),
                    );
                });
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Пробел — отметить категорию · Del — в корзину · Shift+Del — насовсем")
                            .size(theme::fs(11.5))
                            .color(theme::text_faint()),
                    );
                });
            });
    }

    fn clean_list_ui(&mut self, ui: &mut Ui) {
        let row_h = theme::row_h() + 4.0;
        egui::Frame::new()
            .fill(theme::surface())
            .stroke(Stroke::new(1.0, theme::border()))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(4, 4))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(self.clean_sel.title())
                            .family(theme::semibold())
                            .size(theme::fs(13.5))
                            .color(theme::text()),
                    );
                    ui.label(
                        RichText::new(self.clean_sel.hint())
                            .size(theme::fs(12.0))
                            .color(theme::text_faint()),
                    );
                });
                let view_h = ui.available_height();
                self.page = (view_h / row_h) as usize;
                if self.clean_rows.is_empty() {
                    ui.add_space(12.0);
                    let text = if self.clean_sel == Category::Duplicates && self.dups.is_none() {
                        "Нажмите «Найти» слева: Стрела сравнит файлы от 1 МБ с одинаковым размером."
                    } else {
                        "Здесь пусто."
                    };
                    ui.label(RichText::new(text).size(theme::fs(12.5)).color(theme::text_dim()));
                    ui.allocate_space(ui.available_size());
                    return;
                }
                let mut area = egui::ScrollArea::vertical()
                    .id_salt("disk-clean")
                    .auto_shrink([false, false]);
                let id = ui.make_persistent_id("disk-clean-off");
                if std::mem::take(&mut self.scroll_to_cursor) {
                    let off: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(0.0);
                    let y = self.clean_cur as f32 * row_h;
                    if y < off || y > off + view_h - row_h {
                        area = area.vertical_scroll_offset((y - view_h / 2.0).max(0.0));
                    }
                }
                let out = area.show_rows(ui, row_h, self.clean_rows.len(), |ui, range| {
                    for i in range {
                        self.clean_row(ui, i, row_h);
                    }
                });
                ui.data_mut(|d| d.insert_temp(id, out.state.clamped_offset().y));
            });
    }

    fn clean_row(&mut self, ui: &mut Ui, i: usize, row_h: f32) {
        let Some(t) = &self.tree else { return };
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, row_h), Sense::click());
        let p = ui.painter_at(rect);
        let y = rect.center().y;
        match self.clean_rows[i] {
            CleanRow::Group(size, n) => {
                p.text(
                    egui::pos2(rect.left() + 8.0, y + 2.0),
                    Align2::LEFT_CENTER,
                    format!(
                        "{} по {} · лишнее {}",
                        plural(n as u64, "копия", "копии", "копий"),
                        format_size(size),
                        format_size(size * (n as u64 - 1))
                    ),
                    FontId::new(theme::fs(12.0), theme::semibold()),
                    theme::text_dim(),
                );
            }
            CleanRow::Item(id, keep) => {
                row_bg(&p, rect, i == self.clean_cur, false, resp.hovered());
                let (_, name_color) = draw_icon(&p, t, id, egui::pos2(rect.left() + 18.0, y), false);
                let name_w = (w * 0.38).max(160.0);
                let name_rect = egui::Rect::from_min_max(
                    egui::pos2(rect.left() + 32.0, rect.top()),
                    egui::pos2(rect.left() + name_w, rect.bottom()),
                );
                let shown = if keep {
                    format!("{}   · оставить", t.name(id))
                } else {
                    t.name(id).to_string()
                };
                p.with_clip_rect(name_rect).text(
                    egui::pos2(name_rect.left(), y),
                    Align2::LEFT_CENTER,
                    shown,
                    FontId::proportional(theme::fs(13.0)),
                    if keep { theme::success() } else { name_color },
                );
                let time_w = if w > 700.0 { 132.0 } else { 0.0 };
                let size_x = rect.right() - time_w - 8.0;
                let dir_rect = egui::Rect::from_min_max(
                    egui::pos2(rect.left() + name_w + 6.0, rect.top()),
                    egui::pos2(size_x - 90.0, rect.bottom()),
                );
                let folder = t
                    .parent(id)
                    .map(|q| t.path(q).display().to_string())
                    .unwrap_or_default();
                p.with_clip_rect(dir_rect).text(
                    egui::pos2(dir_rect.left(), y),
                    Align2::LEFT_CENTER,
                    folder,
                    FontId::proportional(theme::fs(12.0)),
                    theme::text_faint(),
                );
                right_text(
                    &p,
                    size_x,
                    y,
                    &format_size(t.size(id)),
                    if keep { theme::text_dim() } else { theme::text() },
                    !keep,
                );
                if time_w > 0.0 {
                    right_text(
                        &p,
                        rect.right() - 8.0,
                        y,
                        &format_time(t.mtime(id)),
                        theme::text_faint(),
                        false,
                    );
                }
                if resp.clicked() {
                    self.clean_cur = i;
                }
                if resp.double_clicked() {
                    self.reveal(id);
                }
            }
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
        let (size_w, mut bar_w, pct_w, mut files_w, mut time_w) = (88.0, 150.0, 64.0, 96.0, 132.0);
        if tab == Tab::Big {
            files_w = 0.0;
        }
        // Узкое дерево рядом с картой: сначала прячем дату, потом число файлов.
        if w < 820.0 {
            time_w = 0.0;
            bar_w = 110.0;
        }
        if w < 600.0 {
            files_w = 0.0;
        }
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
    if c.time_w > 0.0 {
        p.text(
            egui::pos2(x + c.time_w - 6.0, y),
            Align2::RIGHT_CENTER,
            "Изменён",
            font,
            col,
        );
    }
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
    fn map_select_and_zoom() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join("a/b")).unwrap();
        std::fs::write(t.path().join("a/b/x.bin"), vec![0u8; 500]).unwrap();
        std::fs::write(t.path().join("y.txt"), vec![0u8; 100]).unwrap();
        let ctx = egui::Context::default();
        let mut v = DiskView::new(&ctx, t.path().to_path_buf());
        while v.is_scanning() {
            v.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let tree = v.tree.as_ref().unwrap();
        let (x, b, a) = (
            tree.find(&t.path().join("a/b/x.bin")).unwrap(),
            tree.find(&t.path().join("a/b")).unwrap(),
            tree.find(&t.path().join("a")).unwrap(),
        );
        // Щелчок по клетке на карте раскрывает путь к ней в дереве.
        v.select(x);
        v.rebuild_rows();
        assert_eq!(v.rows[v.cur_row()].0, x);
        assert!(v.expanded.contains(&b) && v.expanded.contains(&a));
        // Двойной щелчок по файлу — карта заходит в его папку; наружу — на уровень выше.
        v.zoom_in(x);
        assert_eq!(v.focus, b);
        v.zoom_out();
        assert_eq!(v.focus, a);
        v.zoom_out();
        v.zoom_out();
        assert_eq!(v.focus, Tree::ROOT);
    }

    #[test]
    fn rings_hit_and_geometry() {
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, 400.0));
        let g = Rings::new(rect);
        assert!(g.count >= 2 && g.r0 >= 34.0);
        let arcs = [
            Arc {
                id: 5,
                depth: 1,
                a0: 0.0,
                a1: 0.5,
            },
            Arc {
                id: 6,
                depth: 1,
                a0: 0.5,
                a1: 1.0,
            },
            Arc {
                id: 7,
                depth: 2,
                a0: 0.0,
                a1: 0.25,
            },
        ];
        let (r1, r2) = g.radii(1);
        let mid = (r1 + r2) / 2.0;
        // Центр, правая половина (первая дуга), левая (вторая), снаружи.
        assert_eq!(g.hit(&arcs, g.c), Some(None));
        assert_eq!(g.hit(&arcs, g.c + egui::vec2(mid, 0.0)), Some(Some(0)));
        assert_eq!(g.hit(&arcs, g.c - egui::vec2(mid, 0.0)), Some(Some(1)));
        let (q1, q2) = g.radii(2);
        assert_eq!(g.hit(&arcs, g.point(0.1, (q1 + q2) / 2.0)), Some(Some(2)));
        assert_eq!(g.hit(&arcs, g.point(0.6, (q1 + q2) / 2.0)), None);
        assert_eq!(g.hit(&arcs, g.c + egui::vec2(0.0, 199.0)), None);
        // Контур замкнут вокруг дуги: внешняя и внутренняя кромки.
        assert_eq!(g.outline(&arcs[0]).len() % 2, 0);
    }

    #[test]
    fn clean_tab_deletes_checked_categories() {
        let t = tempfile::tempdir().unwrap();
        let local = t.path().join("AppData").join("Local");
        std::fs::create_dir_all(local.join("Temp").join("sub")).unwrap();
        std::fs::write(local.join("Temp").join("a.tmp"), vec![0u8; 100]).unwrap();
        std::fs::write(local.join("Temp").join("sub").join("b.tmp"), vec![0u8; 50]).unwrap();
        std::fs::create_dir_all(t.path().join("p").join("node_modules")).unwrap();
        std::fs::write(t.path().join("p").join("node_modules").join("x.js"), vec![0u8; 70]).unwrap();
        let ctx = egui::Context::default();
        let mut v = DiskView::new(&ctx, t.path().to_path_buf());
        while v.is_scanning() {
            v.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        v.refresh_clean();
        v.tab = Tab::Clean;
        // Временные отмечены сразу, папки сборок — нет.
        assert!(v.checked.contains(&Category::Temp) && !v.checked.contains(&Category::BuildDirs));
        assert_eq!(v.clean_sel, Category::Temp);
        assert_eq!(v.clean_rows.len(), 2);
        v.request_delete(false);
        let Some(Event::Delete { mut paths, .. }) = v.events.pop() else {
            panic!("ожидали удаление")
        };
        paths.sort();
        assert_eq!(
            paths,
            vec![local.join("Temp").join("a.tmp"), local.join("Temp").join("sub")]
        );
        // Удалили — категория исчезает после пересчёта.
        std::fs::remove_dir_all(local.join("Temp").join("sub")).unwrap();
        std::fs::remove_file(local.join("Temp").join("a.tmp")).unwrap();
        v.settle();
        v.refresh_clean();
        assert!(v.found(Category::Temp).is_none());
        assert_eq!(v.found(Category::BuildDirs).unwrap().bytes, 70);
    }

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
