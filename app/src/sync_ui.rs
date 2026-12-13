//! Окно «Синхронизация папок»: левая панель против правой, построчно.
//! Посередине стрелка — что сделать с файлом; щелчок меняет её. Внизу — итог и запуск.
//! Копирование идёт обычной очередью (с заменой), лишнее при зеркале — в корзину.

use std::path::PathBuf;
use std::sync::Arc;

use egui::{Color32, CornerRadius, FontId, RichText, Sense, Stroke, Ui};
use egui_phosphor::regular as ic;
use serde::{Deserialize, Serialize};
use strela_core::dircmp::{self, CmpOptions, Comparison, Item, Mode, Plan, State, SyncAction};
use strela_core::{format_size, format_time};

use crate::theme;

pub enum Outcome {
    Stay,
    Close,
    Run(Plan),
}

/// Stored reusable folder pair and comparison settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPreset {
    pub name: String,
    pub left: PathBuf,
    pub right: PathBuf,
    pub mode: Mode,
    pub options: CmpOptions,
}

/// Profiles saved by the sync dialog. Applications can serialize this value as part of
/// their own persisted settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncPresets {
    pub profiles: Vec<SyncPreset>,
}

/// Какие строки показывать.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Show {
    same: bool,
    differ: bool,
    left: bool,
    right: bool,
}

impl Show {
    fn wants(self, s: State) -> bool {
        match s {
            State::Same => self.same,
            State::LeftNewer | State::RightNewer | State::Differ | State::KindMismatch => self.differ,
            State::OnlyLeft => self.left,
            State::OnlyRight => self.right,
        }
    }
}

pub struct SyncDialog {
    pub left: PathBuf,
    pub right: PathBuf,
    pub opts: CmpOptions,
    pub mode: Mode,
    cmp: Option<Comparison>,
    items: Vec<Item>,
    actions: Vec<SyncAction>,
    counts: Option<[usize; 4]>,
    visible_indices: Option<Arc<Vec<usize>>>,
    cached_plan: Option<Plan>,
    cached_summary: Option<String>,
    error: Option<String>,
    show: Show,
    /// Сравнение уже было (чтобы отличить «нет различий» от «ещё не сравнивали»).
    compared: bool,
    /// С какими настройками сделано последнее сравнение.
    scanned: CmpOptions,
    /// Первый щелчок по «Синхронизировать» с удалением только предупреждает.
    armed_delete: bool,
    preset_name: String,
    selected_preset: Option<usize>,
    notify: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

impl SyncDialog {
    pub fn new(left: PathBuf, right: PathBuf, opts: CmpOptions, mode: Mode) -> Self {
        Self {
            left,
            right,
            opts,
            mode,
            cmp: None,
            items: Vec::new(),
            actions: Vec::new(),
            counts: None,
            visible_indices: None,
            cached_plan: None,
            cached_summary: None,
            error: None,
            show: Show {
                same: false,
                differ: true,
                left: true,
                right: true,
            },
            compared: false,
            scanned: CmpOptions::default(),
            armed_delete: false,
            preset_name: String::new(),
            selected_preset: None,
            notify: None,
        }
    }

    /// Начать сравнение; `ctx` нужен, чтобы окно обновилось, когда фоновый поток закончит.
    pub fn start(&mut self, ctx: &egui::Context) {
        let c = ctx.clone();
        self.notify = Some(std::sync::Arc::new(move || c.request_repaint()));
        self.rescan();
    }

    fn rescan(&mut self) {
        if let Some(cmp) = &self.cmp {
            cmp.cancel();
        }
        self.cmp = None;
        self.items.clear();
        self.actions.clear();
        self.compared = false;
        self.invalidate_items();
        let n = self.notify.clone();
        self.error = None;
        self.armed_delete = false;
        self.scanned = self.opts.clone();
        self.cmp = Some(Comparison::start(
            self.left.clone(),
            self.right.clone(),
            self.opts.clone(),
            move || {
                if let Some(n) = &n {
                    n();
                }
            },
        ));
    }

    pub fn cancel(&self) {
        if let Some(c) = &self.cmp {
            c.cancel();
        }
    }

    fn reset_actions(&mut self) {
        self.actions = self
            .items
            .iter()
            .map(|i| {
                // Маска выбирает файлы, но действие над папкой затрагивает её целиком.
                if i.is_dir() && !self.opts.mask.trim().is_empty() {
                    SyncAction::Skip
                } else {
                    dircmp::default_action(i.state, self.mode)
                }
            })
            .collect();
        self.armed_delete = false;
        self.invalidate_plan();
    }

    fn invalidate_plan(&mut self) {
        self.cached_plan = None;
        self.cached_summary = None;
    }

    fn invalidate_items(&mut self) {
        self.counts = None;
        self.visible_indices = None;
        self.invalidate_plan();
    }

    fn refresh_counts(&mut self) {
        if self.counts.is_none() {
            self.counts = Some(self.items.iter().fold([0; 4], |mut counts, item| {
                match item.state {
                    State::Same => counts[0] += 1,
                    State::LeftNewer | State::RightNewer | State::Differ | State::KindMismatch => counts[1] += 1,
                    State::OnlyLeft => counts[2] += 1,
                    State::OnlyRight => counts[3] += 1,
                }
                counts
            }));
        }
    }

    fn refresh_visible_indices(&mut self) {
        if self.visible_indices.is_none() {
            self.visible_indices = Some(Arc::new(
                self.items
                    .iter()
                    .enumerate()
                    .filter_map(|(i, item)| self.show.wants(item.state).then_some(i))
                    .collect(),
            ));
        }
    }

    fn refresh_plan_cache(&mut self) {
        if self.cached_plan.is_none() {
            let plan = self.plan();
            let summary = summarize_plan(&plan);
            self.cached_plan = Some(plan);
            self.cached_summary = Some(summary);
        }
    }

    /// Готовый результат (для скриншота и тестов окна).
    pub fn set_items(&mut self, items: Vec<Item>) {
        self.items = items;
        self.compared = true;
        self.reset_actions();
        self.invalidate_items();
    }

    pub fn plan(&self) -> Plan {
        dircmp::plan(&self.left, &self.right, &self.items, &self.actions)
    }

    /// Display preset controls above the regular dialog. Selecting a profile discards the
    /// previous comparison, applies all of its settings, and starts a fresh scan.
    pub fn ui_with_presets(&mut self, ui: &mut Ui, presets: &mut SyncPresets) -> Outcome {
        let mut selected = self.selected_preset.filter(|&i| i < presets.profiles.len());
        let selected_name = selected
            .and_then(|i| presets.profiles.get(i))
            .map_or_else(|| "Выберите профиль…".to_string(), |p| p.name.clone());
        let mut requested_selection = None;
        ui.horizontal_wrapped(|ui| {
            ui.label(dim("Профиль"));
            egui::ComboBox::from_id_salt("sync-preset-select")
                .selected_text(selected_name)
                .show_ui(ui, |ui| {
                    for (i, preset) in presets.profiles.iter().enumerate() {
                        if ui.selectable_label(selected == Some(i), &preset.name).clicked() {
                            requested_selection = Some(i);
                            ui.close();
                        }
                    }
                });
            ui.add(
                egui::TextEdit::singleline(&mut self.preset_name)
                    .hint_text("Имя нового профиля")
                    .desired_width(150.0),
            );
            let name = self.preset_name.trim();
            let overwrites = !name.is_empty() && presets.profiles.iter().any(|p| p.name == name);
            if overwrites {
                ui.label(RichText::new("Совпадающее имя будет перезаписано").color(theme::danger()));
            }
            let can_save = !name.is_empty();
            if ui
                .add_enabled(
                    can_save,
                    egui::Button::new(if overwrites {
                        "Перезаписать профиль"
                    } else {
                        "Сохранить профиль"
                    }),
                )
                .clicked()
            {
                let name = self.preset_name.trim().to_string();
                let preset = SyncPreset {
                    name: name.clone(),
                    left: self.left.clone(),
                    right: self.right.clone(),
                    mode: self.mode,
                    options: self.opts.clone(),
                };
                if let Some(i) = presets.profiles.iter().position(|p| p.name == name) {
                    presets.profiles[i] = preset;
                    selected = Some(i);
                } else {
                    presets.profiles.push(preset);
                    selected = Some(presets.profiles.len() - 1);
                }
                self.selected_preset = selected;
            }
            if let Some(i) = selected {
                if ui.button("Удалить профиль").clicked() {
                    presets.profiles.remove(i);
                    self.selected_preset = None;
                    self.preset_name.clear();
                }
            }
        });

        if let Some(i) = requested_selection {
            if let Some(preset) = presets.profiles.get(i).cloned() {
                self.selected_preset = Some(i);
                self.apply_preset(preset);
            }
        }
        self.ui(ui)
    }

    fn apply_preset(&mut self, preset: SyncPreset) {
        self.cancel();
        self.cmp = None;
        self.left = preset.left;
        self.right = preset.right;
        self.mode = preset.mode;
        self.opts = preset.options;
        self.preset_name = preset.name;
        self.items.clear();
        self.reset_actions();
        self.compared = false;
        self.invalidate_items();
        self.rescan();
    }

    fn poll(&mut self, ui: &Ui) {
        let Some(c) = &self.cmp else { return };
        match c.poll() {
            dircmp::Outcome::Running => {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(150));
                return;
            }
            dircmp::Outcome::Done(v) => self.set_items(v),
            dircmp::Outcome::Failed(e) => self.error = Some(e),
            dircmp::Outcome::Cancelled => self.error = Some("Сравнение остановлено".into()),
        }
        self.cmp = None;
    }

    pub fn ui(&mut self, ui: &mut Ui) -> Outcome {
        self.poll(ui);
        self.refresh_counts();
        let mut outcome = Outcome::Stay;
        crate::app::heading_pub(ui, ic::FOLDERS, "Синхронизация папок", theme::accent());

        // Какие папки.
        egui::Grid::new("sync-paths")
            .num_columns(2)
            .spacing([8.0, 2.0])
            .show(ui, |ui| {
                ui.label(dim("Слева"));
                ui.label(RichText::new(self.left.display().to_string()).color(theme::text()));
                ui.end_row();
                ui.label(dim("Справа"));
                ui.label(RichText::new(self.right.display().to_string()).color(theme::text()));
                ui.end_row();
            });

        // Как сравнивать: смена — новое сравнение.
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut self.opts.subdirs, "Вложенные папки");
            ui.checkbox(&mut self.opts.by_content, "По содержимому")
                .on_hover_text("Файлы одного размера сравниваются побайтово. Медленнее, зато точно.");
            ui.checkbox(&mut self.opts.ignore_time, "Без учёта времени")
                .on_hover_text("Одинаковыми считаются файлы одного размера, даже если время разное.");
            ui.label(dim("Маска"));
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.opts.mask)
                    .id(egui::Id::unique("sync-mask"))
                    .hint_text("*.jpg;*.png — пусто: все")
                    .desired_width(180.0),
            );
            let mask_done = r.lost_focus();
            let busy = self.cmp.is_some();
            let label = if busy {
                "Остановить"
            } else {
                "Сравнить заново"
            };
            let icon = if busy { ic::PROHIBIT } else { ic::ARROWS_CLOCKWISE };
            if ui
                .button(theme::icon_job(icon, label, 13.0, theme::accent(), theme::text()))
                .clicked()
            {
                if busy {
                    self.cancel();
                } else {
                    self.rescan();
                }
            } else if self.opts != self.scanned {
                // Флажки — сразу; маска — когда допечатана (Enter или уход из поля).
                let only_mask = CmpOptions {
                    mask: self.scanned.mask.clone(),
                    ..self.opts.clone()
                } == self.scanned;
                if !only_mask || mask_done {
                    self.cancel();
                    self.rescan();
                }
            }
        });

        if !self.opts.mask.trim().is_empty() {
            ui.colored_label(
                theme::mark(),
                "С маской папки пропускаются. Выбранное вручную действие затронет всю папку, включая файлы вне маски.",
            );
        }

        // Направление.
        ui.horizontal_wrapped(|ui| {
            ui.label(dim("Направление"));
            let old = self.mode;
            for m in Mode::ALL {
                let mut text = RichText::new(m.title());
                if matches!(m, Mode::MirrorToRight | Mode::MirrorToLeft) && self.mode == m {
                    text = text.color(theme::danger());
                }
                ui.selectable_value(&mut self.mode, m, text).on_hover_text(m.hint());
            }
            if self.mode != old {
                self.reset_actions();
            }
        });
        ui.label(
            RichText::new(self.mode.hint())
                .size(theme::fs(12.0))
                .color(theme::text_faint()),
        );

        // Фильтры со счётчиками.
        let [n_same, n_diff, n_left, n_right] = self.counts.unwrap_or_default();
        let old_show = self.show;
        ui.horizontal_wrapped(|ui| {
            ui.label(dim("Показать"));
            let job =
                |icon: &str, text: String, color: Color32| theme::icon_job(icon, &text, 13.0, color, theme::text());
            let toggles = [
                (
                    &mut self.show.differ,
                    ic::NOT_EQUALS,
                    format!("Различаются · {n_diff}"),
                    theme::mark(),
                ),
                (
                    &mut self.show.left,
                    ic::ARROW_LEFT,
                    format!("Только слева · {n_left}"),
                    theme::accent(),
                ),
                (
                    &mut self.show.right,
                    ic::ARROW_RIGHT,
                    format!("Только справа · {n_right}"),
                    theme::accent(),
                ),
                (
                    &mut self.show.same,
                    ic::EQUALS,
                    format!("Одинаковые · {n_same}"),
                    theme::text_faint(),
                ),
            ];
            for (on, icon, text, color) in toggles {
                ui.toggle_value(on, job(icon, text, color));
            }
        });
        if self.show != old_show {
            self.visible_indices = None;
        }

        self.list_ui(ui);

        // Итог.
        self.refresh_plan_cache();
        let summary = self.cached_summary.as_deref().unwrap_or("Делать нечего");
        let (plan_empty, delete_count) = self
            .cached_plan
            .as_ref()
            .map_or((true, 0), |p| (p.is_empty(), p.delete.len()));
        if let Some(e) = &self.error {
            ui.label(theme::icon_job(ic::WARNING, e, 12.5, theme::danger(), theme::danger()));
        }
        if self.armed_delete && delete_count != 0 {
            let text = format!(
                "В корзину уйдёт {} объектов. Нажмите «Синхронизировать» ещё раз, чтобы подтвердить.",
                delete_count
            );
            ui.label(theme::icon_job(
                ic::WARNING,
                &text,
                12.5,
                theme::danger(),
                theme::danger(),
            ));
        }

        ui.add_space(2.0);
        let mut run_plan = false;
        let ready = !plan_empty && self.cmp.is_none() && self.compared && self.opts == self.scanned;
        ui.horizontal(|ui| {
            ui.label(RichText::new(summary).color(theme::text()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let danger = delete_count != 0;
                let fill = if danger {
                    Color32::from_rgb(0xC9, 0x3C, 0x3C)
                } else {
                    theme::accent()
                };
                let run = egui::Button::new(
                    RichText::new("Синхронизировать")
                        .color(Color32::WHITE)
                        .family(theme::semibold()),
                )
                .fill(fill)
                .min_size(egui::vec2(150.0, 32.0));
                if ui.add_enabled(ready, run).clicked() {
                    if danger && !self.armed_delete {
                        self.armed_delete = true;
                    } else {
                        run_plan = true;
                    }
                }
                if ui
                    .add_enabled(
                        ready,
                        egui::Button::new(theme::icon_job(
                            ic::COPY,
                            "Копировать план",
                            13.0,
                            theme::text(),
                            theme::text(),
                        )),
                    )
                    .clicked()
                {
                    if let Some(plan) = &self.cached_plan {
                        ui.ctx().copy_text(export_plan(plan));
                    }
                }
                if ui
                    .add(egui::Button::new("Закрыть").min_size(egui::vec2(90.0, 32.0)))
                    .clicked()
                {
                    outcome = Outcome::Close;
                }
                ui.label(
                    RichText::new("щелчок по стрелке меняет действие")
                        .size(theme::fs(11.5))
                        .color(theme::text_faint()),
                );
            });
        });
        if run_plan {
            if let Some(plan) = self.cached_plan.take() {
                outcome = Outcome::Run(plan);
            }
            self.cached_summary = None;
        }
        outcome
    }

    fn list_ui(&mut self, ui: &mut Ui) {
        self.refresh_visible_indices();
        let shown = Arc::clone(self.visible_indices.as_ref().expect("visible indices refreshed"));
        let list_h = (ui.ctx().content_rect().height() - 475.0).clamp(72.0, 520.0);
        let row_h = theme::row_h();
        egui::Frame::new()
            .fill(theme::bg())
            .stroke(Stroke::new(1.0, theme::border()))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(6, 4))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let w = ui.available_width();
                // Колонки: путь | размер, время слева | действие | время, размер справа.
                let (size_w, time_w, act_w) = (78.0, 112.0, 44.0);
                let side_w = size_w + time_w;
                let path_w = (w - 2.0 * side_w - act_w - 16.0).max(120.0);
                header(ui, path_w, side_w, act_w);
                if let Some(c) = &self.cmp {
                    let n = c.counter.files.load(std::sync::atomic::Ordering::Relaxed);
                    let cur = c.counter.current.lock().map(|s| s.clone()).unwrap_or_default();
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(dim(&format!("Сравниваю… просмотрено {n}: {cur}")));
                    });
                    ui.allocate_space(egui::vec2(w, list_h - 30.0));
                    return;
                }
                if shown.is_empty() {
                    ui.add_space(8.0);
                    let text = if !self.compared {
                        ""
                    } else if self.counts.is_some_and(|counts| counts[0] == self.items.len()) {
                        "Папки одинаковы."
                    } else {
                        "Под выбранные фильтры ничего не подходит."
                    };
                    ui.label(dim(text));
                    ui.allocate_space(egui::vec2(w, list_h - 30.0));
                    return;
                }
                egui::ScrollArea::vertical()
                    .id_salt("sync-list")
                    .auto_shrink([false, false])
                    .max_height(list_h)
                    .show_rows(ui, row_h, shown.len(), |ui, range| {
                        for &i in &shown[range] {
                            self.row_ui(ui, i, path_w, size_w, time_w, act_w, row_h);
                        }
                    });
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn row_ui(&mut self, ui: &mut Ui, i: usize, path_w: f32, size_w: f32, time_w: f32, act_w: f32, row_h: f32) {
        let it = &self.items[i];
        let act = self.actions[i];
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, row_h), Sense::hover());
        if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(4), theme::surface_2());
        }
        let font = FontId::proportional(theme::fs(13.0));
        let small = FontId::proportional(theme::fs(12.0));
        let y = rect.center().y;
        let color = state_color(it.state);

        // Путь: папка (тускло) + имя (цветом состояния).
        let (dir, name) = match it.rel.rsplit_once('/') {
            Some((d, n)) => (format!("{d}/"), n.to_string()),
            None => (String::new(), it.rel.clone()),
        };
        let mut x = rect.left() + 4.0;
        let icon = if it.is_dir() { ic::FOLDER_SIMPLE } else { ic::FILE };
        ui.painter().text(
            egui::pos2(x, y),
            egui::Align2::LEFT_CENTER,
            icon,
            FontId::new(theme::fs(13.0), theme::icons()),
            if it.is_dir() {
                theme::folder()
            } else {
                theme::text_dim()
            },
        );
        x += 20.0;
        let mut job = egui::text::LayoutJob::default();
        job.append(&dir, 0.0, egui::TextFormat::simple(small.clone(), theme::text_faint()));
        job.append(&name, 0.0, egui::TextFormat::simple(font.clone(), color));
        job.wrap = egui::text::TextWrapping::truncate_at_width(path_w - 24.0);
        let g = ui.painter().layout_job(job);
        ui.painter()
            .galley(egui::pos2(x, y - g.size().y / 2.0), g, theme::text());
        let tip = format!("{}\n{}", it.rel, it.state.title());
        resp.on_hover_text(tip);

        // Левая сторона.
        let lx = rect.left() + path_w;
        side(
            ui,
            it.left.as_ref(),
            lx,
            y,
            size_w,
            time_w,
            it.state == State::LeftNewer,
            true,
        );

        // Действие.
        let ax = lx + size_w + time_w + 4.0;
        let arect = egui::Rect::from_center_size(egui::pos2(ax + act_w / 2.0, y), egui::vec2(act_w - 6.0, row_h - 4.0));
        let choices = it.choices();
        let aresp = ui.interact(arect, ui.scope_id().with(("sync-act", i)), Sense::click());
        if aresp.hovered() && choices.len() > 1 {
            ui.painter()
                .rect_filled(arect, CornerRadius::same(4), theme::surface_3());
        }
        let (aicon, acolor) = action_look(act, it.state);
        ui.painter().text(
            arect.center(),
            egui::Align2::CENTER_CENTER,
            aicon,
            FontId::new(theme::fs(15.0), theme::icons()),
            acolor,
        );
        let mut new_act = None;
        if aresp.clicked() && choices.len() > 1 {
            let k = choices.iter().position(|&c| c == act).unwrap_or(0);
            new_act = Some(choices[(k + 1) % choices.len()]);
        }
        aresp
            .on_hover_text(if choices.len() > 1 {
                format!("{} — щёлкните, чтобы поменять; правый щелчок — выбрать", act.title())
            } else if it.state == State::KindMismatch {
                "Слева файл, справа папка (или наоборот) — разберитесь вручную".to_string()
            } else {
                act.title().to_string()
            })
            .context_menu(|ui| {
                for c in &choices {
                    let (ic_, col) = action_look(*c, it.state);
                    if ui
                        .button(theme::icon_job(ic_, c.title(), 13.0, col, theme::text()))
                        .clicked()
                    {
                        new_act = Some(*c);
                        ui.close();
                    }
                }
            });
        if let Some(a) = new_act {
            self.actions[i] = a;
            self.armed_delete = false;
            self.invalidate_plan();
        }

        // Правая сторона.
        let rx = ax + act_w + 4.0;
        let it = &self.items[i];
        side(
            ui,
            it.right.as_ref(),
            rx,
            y,
            size_w,
            time_w,
            it.state == State::RightNewer,
            false,
        );
    }
}

fn header(ui: &mut Ui, path_w: f32, side_w: f32, act_w: f32) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 20.0), Sense::hover());
    let f = FontId::proportional(theme::fs(11.5));
    let c = theme::text_faint();
    let y = rect.center().y;
    let p = ui.painter();
    p.text(
        egui::pos2(rect.left() + 24.0, y),
        egui::Align2::LEFT_CENTER,
        "Имя",
        f.clone(),
        c,
    );
    p.text(
        egui::pos2(rect.left() + path_w + side_w, y),
        egui::Align2::RIGHT_CENTER,
        "Слева",
        f.clone(),
        c,
    );
    p.text(
        egui::pos2(rect.left() + path_w + side_w + 4.0 + act_w / 2.0, y),
        egui::Align2::CENTER_CENTER,
        "→ ←",
        f.clone(),
        c,
    );
    p.text(
        egui::pos2(rect.left() + path_w + side_w + act_w + 8.0, y),
        egui::Align2::LEFT_CENTER,
        "Справа",
        f,
        c,
    );
    p.hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, theme::border()));
}

/// Размер и время одной стороны. Слева — прижато вправо (к стрелке), справа — влево.
#[allow(clippy::too_many_arguments)]
fn side(ui: &Ui, m: Option<&dircmp::Meta>, x: f32, y: f32, size_w: f32, time_w: f32, newer: bool, left: bool) {
    let Some(m) = m else {
        let cx = x + (size_w + time_w) / 2.0;
        ui.painter().text(
            egui::pos2(cx, y),
            egui::Align2::CENTER_CENTER,
            "—",
            FontId::proportional(theme::fs(12.0)),
            theme::text_faint(),
        );
        return;
    };
    let f = FontId::proportional(theme::fs(12.0));
    let size = if m.is_dir && m.files == 0 && m.size == 0 {
        "папка".to_string()
    } else if m.is_dir {
        format!("{} · {} ф.", format_size(m.size), m.files)
    } else {
        format_size(m.size)
    };
    let time = format_time(m.modified);
    let tc = if newer { theme::mark() } else { theme::text_dim() };
    let p = ui.painter();
    if left {
        p.text(
            egui::pos2(x + size_w - 6.0, y),
            egui::Align2::RIGHT_CENTER,
            size,
            f.clone(),
            theme::text_dim(),
        );
        p.text(
            egui::pos2(x + size_w + time_w, y),
            egui::Align2::RIGHT_CENTER,
            time,
            f,
            tc,
        );
    } else {
        p.text(egui::pos2(x, y), egui::Align2::LEFT_CENTER, time, f.clone(), tc);
        p.text(
            egui::pos2(x + time_w + size_w - 6.0, y),
            egui::Align2::RIGHT_CENTER,
            size,
            f,
            theme::text_dim(),
        );
    }
}

fn state_color(s: State) -> Color32 {
    match s {
        State::Same => theme::text_faint(),
        State::LeftNewer | State::RightNewer => theme::mark(),
        State::OnlyLeft | State::OnlyRight => theme::accent(),
        State::Differ | State::KindMismatch => theme::danger(),
    }
}

fn action_look(a: SyncAction, s: State) -> (&'static str, Color32) {
    match a {
        SyncAction::ToRight => (ic::ARROW_RIGHT, theme::success()),
        SyncAction::ToLeft => (ic::ARROW_LEFT, theme::success()),
        SyncAction::DeleteLeft | SyncAction::DeleteRight => (ic::TRASH, theme::danger()),
        SyncAction::Skip => match s {
            State::Same => (ic::EQUALS, theme::text_faint()),
            State::KindMismatch => (ic::WARNING, theme::danger()),
            _ => (ic::MINUS, theme::text_dim()),
        },
    }
}

fn dim(text: &str) -> RichText {
    RichText::new(text).size(theme::fs(12.5)).color(theme::text_dim())
}

fn summarize_plan(plan: &Plan) -> String {
    let mut parts = Vec::new();
    if !plan.to_right.is_empty() {
        parts.push(format!(
            "вправо {} ({})",
            plan.to_right.len(),
            format_size(plan.bytes_right)
        ));
    }
    if !plan.to_left.is_empty() {
        parts.push(format!(
            "влево {} ({})",
            plan.to_left.len(),
            format_size(plan.bytes_left)
        ));
    }
    if !plan.delete.is_empty() {
        parts.push(format!("в корзину {}", plan.delete.len()));
    }
    if parts.is_empty() {
        "Делать нечего".to_string()
    } else {
        format!("Будет: {}", parts.join(" · "))
    }
}

/// Text form of the exact plan shown in the dialog, suitable for reviewing elsewhere.
fn export_plan(plan: &Plan) -> String {
    let mut lines = vec!["Действие\tИсточник\tНазначение".to_string()];
    for (source, destination) in &plan.to_right {
        lines.push(format!(
            "Копировать вправо\t{}\t{}",
            source.display(),
            destination.display()
        ));
    }
    for (source, destination) in &plan.to_left {
        lines.push(format!(
            "Копировать влево\t{}\t{}",
            source.display(),
            destination.display()
        ));
    }
    for path in &plan.delete {
        lines.push(format!("В корзину\t{}", path.display()));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_never_schedules_an_entire_folder_by_default() {
        let d = tempfile::tempdir().unwrap();
        let (l, r) = (d.path().join("left"), d.path().join("right"));
        std::fs::create_dir_all(&l).unwrap();
        std::fs::create_dir_all(r.join("mixed")).unwrap();
        for file in ["keep.txt", "a.jpg"] {
            std::fs::write(r.join("mixed").join(file), "content").unwrap();
        }
        let opts = CmpOptions {
            mask: "*.jpg".into(),
            ..Default::default()
        };
        let items = dircmp::compare(&l, &r, &opts, &|| false, &Default::default()).unwrap();
        assert_eq!(items.len(), 1);
        let mut dlg = SyncDialog::new(l, r, opts, Mode::MirrorToRight);
        dlg.set_items(items);
        assert!(dlg.plan().is_empty());
    }

    #[test]
    fn filters_and_plan_follow_choices() {
        let d = tempfile::tempdir().unwrap();
        let (l, r) = (d.path().join("L"), d.path().join("R"));
        std::fs::create_dir_all(&l).unwrap();
        std::fs::create_dir_all(&r).unwrap();
        std::fs::write(l.join("a.txt"), "a").unwrap();
        std::fs::write(r.join("b.txt"), "b").unwrap();
        let items = dircmp::compare(&l, &r, &CmpOptions::default(), &|| false, &Default::default()).unwrap();
        let mut dlg = SyncDialog::new(l.clone(), r.clone(), CmpOptions::default(), Mode::MirrorToRight);
        dlg.set_items(items);
        let p = dlg.plan();
        assert_eq!(p.to_right, vec![(l.join("a.txt"), r.join("a.txt"))]);
        assert_eq!(p.delete, vec![r.join("b.txt")]);
        // Смена режима пересчитывает действия: удалений больше нет.
        dlg.mode = Mode::TwoWay;
        dlg.reset_actions();
        let p = dlg.plan();
        assert!(p.delete.is_empty());
        assert_eq!(p.to_left, vec![(r.join("b.txt"), l.join("b.txt"))]);
        assert!(!dlg.show.wants(State::Same));
        assert!(dlg.show.wants(State::OnlyRight));
    }

    #[test]
    fn export_contains_actions_and_full_paths() {
        let plan = Plan {
            to_right: vec![(PathBuf::from("/left/a.txt"), PathBuf::from("/right/a.txt"))],
            to_left: vec![(PathBuf::from("/right/b.txt"), PathBuf::from("/left/b.txt"))],
            delete: vec![PathBuf::from("/right/old.txt")],
            ..Default::default()
        };
        let text = export_plan(&plan);
        assert!(text.contains("Копировать вправо\t/left/a.txt\t/right/a.txt"));
        assert!(text.contains("Копировать влево\t/right/b.txt\t/left/b.txt"));
        assert!(text.contains("В корзину\t/right/old.txt"));
    }

    #[test]
    fn derived_data_is_cached_and_invalidated_by_items_and_filter_changes() {
        let mut dlg = SyncDialog::new("/l".into(), "/r".into(), CmpOptions::default(), Mode::TwoWay);
        let item = Item {
            rel: "a".into(),
            left: None,
            right: None,
            state: State::Same,
        };
        dlg.set_items(vec![item.clone()]);
        dlg.refresh_counts();
        dlg.refresh_visible_indices();
        dlg.refresh_plan_cache();
        assert_eq!(dlg.counts, Some([1, 0, 0, 0]));
        assert_eq!(dlg.visible_indices.as_deref().map(Vec::as_slice), Some(&[][..]));
        assert!(dlg.cached_summary.is_some());
        dlg.show.same = true;
        dlg.visible_indices = None;
        dlg.refresh_visible_indices();
        assert_eq!(dlg.visible_indices.as_deref().map(Vec::as_slice), Some(&[0][..]));
        dlg.set_items(vec![item]);
        assert!(dlg.counts.is_none());
        assert!(dlg.visible_indices.is_none());
        assert!(dlg.cached_plan.is_none());
        assert!(dlg.cached_summary.is_none());
    }

    #[test]
    fn presets_round_trip_and_selection_applies_paths_mode_and_options() {
        let d = tempfile::tempdir().unwrap();
        let left = d.path().join("new-left");
        let right = d.path().join("new-right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("file.txt"), "new").unwrap();
        let preset = SyncPreset {
            name: "Backup".into(),
            left: left.clone(),
            right: right.clone(),
            mode: Mode::MirrorToRight,
            options: CmpOptions {
                subdirs: false,
                by_content: true,
                ignore_time: true,
                mask: "*.txt".into(),
            },
        };
        let presets = SyncPresets {
            profiles: vec![preset.clone()],
        };
        let encoded = serde_json::to_string(&presets).unwrap();
        let decoded: SyncPresets = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, presets);

        let mut dlg = SyncDialog::new(
            "/old-left".into(),
            "/old-right".into(),
            CmpOptions::default(),
            Mode::TwoWay,
        );
        dlg.set_items(vec![Item {
            rel: "stale".into(),
            left: None,
            right: None,
            state: State::OnlyLeft,
        }]);
        dlg.apply_preset(preset);
        assert_eq!(dlg.left, left);
        assert_eq!(dlg.right, right);
        assert_eq!(dlg.mode, Mode::MirrorToRight);
        assert_eq!(
            dlg.opts,
            CmpOptions {
                subdirs: false,
                by_content: true,
                ignore_time: true,
                mask: "*.txt".into(),
            }
        );
        assert!(dlg.items.is_empty());
        assert!(dlg.cached_plan.is_none());
        dlg.set_items(vec![Item {
            rel: "fresh.txt".into(),
            left: Some(dircmp::Meta {
                is_dir: false,
                size: 3,
                files: 1,
                modified: None,
            }),
            right: None,
            state: State::OnlyLeft,
        }]);
        let plan = dlg.plan();
        assert_eq!(plan.to_right, vec![(left.join("fresh.txt"), right.join("fresh.txt"))]);
        dlg.cancel();
    }
}
