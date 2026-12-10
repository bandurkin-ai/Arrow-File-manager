//! Окно «Синхронизация папок»: левая панель против правой, построчно.
//! Посередине стрелка — что сделать с файлом; щелчок меняет её. Внизу — итог и запуск.
//! Копирование идёт обычной очередью (с заменой), лишнее при зеркале — в корзину.

use std::path::PathBuf;

use egui::{Color32, CornerRadius, FontId, RichText, Sense, Stroke, Ui};
use egui_phosphor::regular as ic;
use strela_core::dircmp::{self, CmpOptions, Comparison, Item, Mode, Plan, State, SyncAction};
use strela_core::{format_size, format_time};

use crate::theme;

pub enum Outcome {
    Stay,
    Close,
    Run(Plan),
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
    error: Option<String>,
    show: Show,
    /// Сравнение уже было (чтобы отличить «нет различий» от «ещё не сравнивали»).
    compared: bool,
    /// С какими настройками сделано последнее сравнение.
    scanned: CmpOptions,
    /// Первый щелчок по «Синхронизировать» с удалением только предупреждает.
    armed_delete: bool,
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
            .map(|i| dircmp::default_action(i.state, self.mode))
            .collect();
        self.armed_delete = false;
    }

    /// Готовый результат (для скриншота и тестов окна).
    pub fn set_items(&mut self, items: Vec<Item>) {
        self.items = items;
        self.compared = true;
        self.reset_actions();
    }

    pub fn plan(&self) -> Plan {
        dircmp::plan(&self.left, &self.right, &self.items, &self.actions)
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
        let count = |f: &dyn Fn(State) -> bool| self.items.iter().filter(|i| f(i.state)).count();
        let n_same = count(&|s| s == State::Same);
        let n_diff = count(&|s| {
            matches!(
                s,
                State::LeftNewer | State::RightNewer | State::Differ | State::KindMismatch
            )
        });
        let n_left = count(&|s| s == State::OnlyLeft);
        let n_right = count(&|s| s == State::OnlyRight);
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

        self.list_ui(ui);

        // Итог.
        let plan = self.plan();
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
        let summary = if parts.is_empty() {
            "Делать нечего".to_string()
        } else {
            format!("Будет: {}", parts.join(" · "))
        };
        if let Some(e) = &self.error {
            ui.label(theme::icon_job(ic::WARNING, e, 12.5, theme::danger(), theme::danger()));
        }
        if self.armed_delete && !plan.delete.is_empty() {
            let text = format!(
                "В корзину уйдёт {} объектов. Нажмите «Синхронизировать» ещё раз, чтобы подтвердить.",
                plan.delete.len()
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
        ui.horizontal(|ui| {
            ui.label(RichText::new(&summary).color(theme::text()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let danger = !plan.delete.is_empty();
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
                if ui.add_enabled(!plan.is_empty() && self.cmp.is_none(), run).clicked() {
                    if danger && !self.armed_delete {
                        self.armed_delete = true;
                    } else {
                        outcome = Outcome::Run(plan);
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
        outcome
    }

    fn list_ui(&mut self, ui: &mut Ui) {
        let shown: Vec<usize> = (0..self.items.len())
            .filter(|&i| self.show.wants(self.items[i].state))
            .collect();
        let list_h = (ui.ctx().content_rect().height() - 380.0).clamp(160.0, 520.0);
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
                    } else if self.items.iter().all(|i| i.state == State::Same) {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
