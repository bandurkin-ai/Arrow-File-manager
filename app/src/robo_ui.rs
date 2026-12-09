//! Диалог копирования через Robocopy: все ключи — флажками и полями,
//! внизу готовая командная строка. И окно журнала запущенной задачи.

use std::path::PathBuf;

use egui::{Color32, CornerRadius, RichText, Stroke, Ui};
use egui_phosphor::regular as ic;
use strela_core::robocopy::{self, Group, Kind, RoboOptions, Scope, Switch, PRESETS, SWITCHES};
use strela_core::Job;

use crate::theme;

/// Вкладка «Выбранные» идёт после вкладок групп.
const TAB_CHOSEN: usize = Group::ALL.len();

pub struct RoboDialog {
    /// Отмеченное в панели.
    pub sources: Vec<PathBuf>,
    /// Папка активной панели.
    pub src_dir: PathBuf,
    /// Копировать всю папку панели, а не только отмеченное.
    pub whole_folder: bool,
    pub masks: String,
    pub dest: String,
    pub opts: RoboOptions,
    pub tab: usize,
    pub filter: String,
}

#[derive(PartialEq)]
pub enum Outcome {
    Stay,
    Run,
    Close,
}

impl RoboDialog {
    pub fn new(sources: Vec<PathBuf>, src_dir: PathBuf, dest: String, opts: RoboOptions) -> Self {
        Self {
            whole_folder: sources.is_empty(),
            sources,
            src_dir,
            masks: String::new(),
            dest,
            opts,
            tab: 0,
            filter: String::new(),
        }
    }

    pub fn dest_path(&self) -> PathBuf {
        PathBuf::from(self.dest.trim().trim_matches('"'))
    }

    pub fn calls(&self) -> Vec<Vec<String>> {
        let dest = self.dest_path();
        let scope = if self.whole_folder {
            Scope::Folder {
                src: &self.src_dir,
                masks: &self.masks,
            }
        } else {
            Scope::Selected(&self.sources)
        };
        robocopy::plan(&self.opts, &scope, &dest)
    }

    pub fn title(&self) -> String {
        let what = if self.whole_folder {
            format!("«{}»", name_of(&self.src_dir))
        } else if self.sources.len() == 1 {
            format!("«{}»", name_of(&self.sources[0]))
        } else {
            format!("{} объектов", self.sources.len())
        };
        format!("Robocopy {what} → {}", self.dest_path().display())
    }

    fn warnings(&self) -> Vec<(String, bool)> {
        let mut w = self.opts.warnings();
        let has_dirs = !self.whole_folder && self.sources.iter().any(|s| s.is_dir());
        let deep = ["/S", "/E", "/MIR"].iter().any(|k| self.opts.is_on(k));
        if has_dirs && !deep {
            w.push((
                "Отмечены папки, но не включены /S, /E или /MIR: вложенные папки не скопируются.".into(),
                false,
            ));
        }
        if self.dest.trim().is_empty() && !self.opts.is_on("/NODD") {
            w.push(("Не указано, куда копировать.".into(), true));
        }
        w
    }

    pub fn ui(&mut self, ui: &mut Ui, fresh: bool) -> Outcome {
        let mut outcome = Outcome::Stay;
        ui.horizontal(|ui| {
            ui.label(
                theme::icon(ic::ROCKET_LAUNCH)
                    .size(theme::fs(20.0))
                    .color(theme::accent()),
            );
            ui.label(
                RichText::new("Копирование через Robocopy")
                    .family(theme::semibold())
                    .size(theme::fs(17.0))
                    .color(theme::text()),
            );
        });

        // Что и куда.
        ui.horizontal(|ui| {
            ui.label(dim("Что"));
            if !self.sources.is_empty() {
                let label = if self.sources.len() == 1 {
                    format!("Отмеченное: {}", shorten(&name_of(&self.sources[0]), 34))
                } else {
                    format!("Отмеченное: {}", self.sources.len())
                };
                ui.selectable_value(&mut self.whole_folder, false, label);
            }
            let folder = format!("Вся папка «{}»", shorten(&name_of(&self.src_dir), 28));
            ui.selectable_value(&mut self.whole_folder, true, folder)
                .on_hover_text(self.src_dir.display().to_string());
            if self.whole_folder {
                ui.add(
                    egui::TextEdit::singleline(&mut self.masks)
                        .id(egui::Id::unique("robo-masks"))
                        .hint_text("маски файлов: *.jpg *.png (пусто — все)")
                        .desired_width(f32::INFINITY),
                );
            }
        });
        ui.horizontal(|ui| {
            ui.label(dim("Куда"));
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.dest)
                    .id(egui::Id::unique("robo-dest"))
                    .desired_width(f32::INFINITY),
            );
            if fresh {
                r.request_focus();
            }
        });

        // Готовые наборы.
        ui.horizontal_wrapped(|ui| {
            ui.label(dim("Набор"));
            for (name, tip) in PRESETS {
                if ui.button(*name).on_hover_text(*tip).clicked() {
                    let extra = std::mem::take(&mut self.opts.extra);
                    self.opts = RoboOptions::preset(name);
                    self.opts.extra = extra;
                }
            }
            if ui.button("Сбросить").on_hover_text("Снять все флажки").clicked() {
                self.opts = RoboOptions::default();
            }
        });

        // Вкладки групп и поиск ключа.
        ui.horizontal_wrapped(|ui| {
            for (i, g) in Group::ALL.iter().enumerate() {
                let n = self.opts.count(*g);
                let label = if n > 0 {
                    format!("{} · {n}", g.title())
                } else {
                    g.title().to_string()
                };
                ui.selectable_value(&mut self.tab, i, label);
            }
            let total = self.opts.on.len();
            ui.selectable_value(&mut self.tab, TAB_CHOSEN, format!("Выбранные · {total}"));
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .id(egui::Id::unique("robo-filter"))
                    .hint_text("найти ключ…")
                    .desired_width(f32::INFINITY),
            );
        });

        let needle = self.filter.trim().to_lowercase();
        let shown: Vec<&Switch> = SWITCHES
            .iter()
            .filter(|s| {
                if !needle.is_empty() {
                    s.key.to_lowercase().contains(&needle) || s.title.to_lowercase().contains(&needle)
                } else if self.tab == TAB_CHOSEN {
                    self.opts.is_on(s.key)
                } else {
                    s.group == Group::ALL[self.tab]
                }
            })
            .collect();

        let list_h = (ui.ctx().content_rect().height() - 470.0).clamp(120.0, 330.0);
        egui::Frame::new()
            .fill(theme::bg())
            .stroke(Stroke::new(1.0, theme::border()))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(8, 6))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("robo-switches")
                    .auto_shrink([false, false])
                    .max_height(list_h)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        if shown.is_empty() {
                            ui.label(dim(if needle.is_empty() {
                                "Пока ничего не выбрано."
                            } else {
                                "Такого ключа нет."
                            }));
                        }
                        for s in shown {
                            switch_row(ui, &mut self.opts, s);
                        }
                    });
            });

        ui.horizontal(|ui| {
            ui.label(dim("Ещё параметры"))
                .on_hover_text("Передаются Robocopy как есть, после остальных ключей");
            ui.add(
                egui::TextEdit::singleline(&mut self.opts.extra)
                    .id(egui::Id::unique("robo-extra"))
                    .hint_text("любые другие ключи через пробел")
                    .desired_width(f32::INFINITY),
            );
        });

        for (text, danger) in self.warnings() {
            let color = if danger { theme::danger() } else { theme::mark() };
            ui.label(theme::icon_job(ic::WARNING, &text, 12.5, color, color));
        }

        // Командная строка.
        let calls = self.calls();
        let mut command = calls.first().map(|c| robocopy::display(c)).unwrap_or_default();
        if calls.len() > 1 {
            command.push_str(&format!(
                "\n… и ещё вызовов: {} (по одному на каждую отмеченную папку)",
                calls.len() - 1
            ));
        }
        egui::Frame::new()
            .fill(theme::surface_2())
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .id_salt("robo-command")
                    .max_height(58.0)
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&command)
                                    .monospace()
                                    .size(theme::fs(12.0))
                                    .color(theme::text()),
                            )
                            .wrap(),
                        );
                    });
            });

        ui.add_space(2.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let fill = if self.opts.dangerous() {
                Color32::from_rgb(0xC9, 0x3C, 0x3C)
            } else {
                theme::accent()
            };
            let run = egui::Button::new(
                RichText::new("Запустить")
                    .color(Color32::WHITE)
                    .family(theme::semibold()),
            )
            .fill(fill)
            .min_size(egui::vec2(120.0, 32.0));
            if ui.add_enabled(!calls.is_empty(), run).clicked() {
                outcome = Outcome::Run;
            }
            if ui
                .add(egui::Button::new("Отмена").min_size(egui::vec2(90.0, 32.0)))
                .clicked()
            {
                outcome = Outcome::Close;
            }
            if ui
                .add(egui::Button::new("Копировать команду").min_size(egui::vec2(0.0, 32.0)))
                .on_hover_text("Все вызовы Robocopy — в буфер обмена")
                .clicked()
            {
                let all: Vec<String> = calls.iter().map(|c| robocopy::display(c)).collect();
                ui.ctx().copy_text(all.join("\r\n"));
            }
            ui.label(
                RichText::new("Esc — отмена")
                    .size(theme::fs(11.5))
                    .color(theme::text_faint()),
            );
        });
        outcome
    }
}

fn dim(text: &str) -> RichText {
    RichText::new(text).size(theme::fs(12.5)).color(theme::text_dim())
}

/// Длинное имя — с многоточием в конце.
fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max - 1).chain(['…']).collect()
    }
}

fn name_of(p: &std::path::Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// Строка одного ключа: флажок с ключом, поле значения, пояснение.
fn switch_row(ui: &mut Ui, opts: &mut RoboOptions, s: &Switch) {
    ui.horizontal(|ui| {
        ui.spacing_mut().interact_size.y = 22.0;
        let mut on = opts.is_on(s.key);
        let key_color = if on { theme::accent() } else { theme::text() };
        ui.allocate_ui_with_layout(
            egui::vec2(124.0, 22.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_min_width(124.0);
                let label = RichText::new(s.key).monospace().size(theme::fs(12.5)).color(key_color);
                if ui.checkbox(&mut on, label).changed() {
                    opts.set(s, on);
                }
            },
        );
        let id = egui::Id::unique(("robo-value", s.key));
        let mut edited = false;
        match s.kind {
            Kind::Flag => {}
            Kind::Num { min, max } | Kind::OptNum { min, max } => {
                let mut v = opts.value(s.key).to_string();
                let r = ui.add(
                    egui::TextEdit::singleline(&mut v)
                        .id(id)
                        .hint_text(s.hint)
                        .desired_width(86.0),
                );
                if r.changed() {
                    v.retain(|c| c.is_ascii_digit());
                    if let Ok(n) = v.parse::<u64>() {
                        v = n.clamp(min, max).to_string();
                    }
                    opts.set_value(s.key, v);
                    edited = true;
                }
            }
            Kind::Letters(all) => {
                let mut v = opts.value(s.key).to_ascii_uppercase();
                ui.spacing_mut().item_spacing.x = 2.0;
                for ch in all.chars() {
                    let has = v.contains(ch);
                    let label = RichText::new(ch.to_string()).monospace().size(theme::fs(12.5));
                    if ui
                        .selectable_label(has, label)
                        .on_hover_text(robocopy::letter_title(s.key, ch))
                        .clicked()
                    {
                        if has {
                            v.retain(|c| c != ch);
                        } else {
                            v.push(ch);
                        }
                        // Буквы — в порядке справки.
                        let ordered: String = all.chars().filter(|c| v.contains(*c)).collect();
                        opts.set_value(s.key, ordered);
                        edited = true;
                    }
                }
                ui.spacing_mut().item_spacing.x = 8.0;
            }
            Kind::Choice(variants) => {
                let cur = opts.value(s.key).to_string();
                for v in variants {
                    if ui.selectable_label(cur.eq_ignore_ascii_case(v), *v).clicked() {
                        opts.set_value(s.key, *v);
                        edited = true;
                    }
                }
            }
            Kind::Text | Kind::OptText | Kind::List | Kind::File => {
                let width = if matches!(s.kind, Kind::List | Kind::File) {
                    230.0
                } else {
                    140.0
                };
                let mut v = opts.value(s.key).to_string();
                let r = ui.add(
                    egui::TextEdit::singleline(&mut v)
                        .id(id)
                        .hint_text(s.hint)
                        .desired_width(width),
                );
                if r.changed() {
                    opts.set_value(s.key, v);
                    edited = true;
                }
            }
        }
        // Правка значения включает ключ.
        if edited && !opts.is_on(s.key) {
            opts.set(s, true);
        }
        let color = if opts.is_on(s.key) {
            theme::text()
        } else {
            theme::text_dim()
        };
        ui.add(egui::Label::new(RichText::new(s.title).size(theme::fs(12.5)).color(color)).wrap());
    });
}

/// Журнал задачи Robocopy. Возвращает true, если окно нужно закрыть.
pub fn log_ui(ui: &mut Ui, job: &Job) -> bool {
    let mut close = false;
    ui.horizontal(|ui| {
        ui.label(
            theme::icon(ic::LIST_BULLETS)
                .size(theme::fs(20.0))
                .color(theme::accent()),
        );
        ui.add(
            egui::Label::new(
                RichText::new(&job.title)
                    .family(theme::semibold())
                    .size(theme::fs(15.0))
                    .color(theme::text()),
            )
            .truncate(),
        );
    });
    let p = job.progress();
    if !p.note.is_empty() {
        let color = if p.errors.is_empty() {
            theme::success()
        } else {
            theme::danger()
        };
        ui.label(RichText::new(&p.note).color(color));
    }
    let n = job.log_len();
    let row_h = ui.fonts_mut(|f| f.row_height(&egui::FontId::monospace(theme::fs(12.0))));
    let height = (ui.ctx().content_rect().height() - 260.0).clamp(160.0, 520.0);
    egui::Frame::new()
        .fill(theme::bg())
        .stroke(Stroke::new(1.0, theme::border()))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::both()
                .id_salt("robo-log")
                .auto_shrink([false, false])
                .max_height(height)
                .stick_to_bottom(true)
                .show_rows(ui, row_h, n, |ui, range| {
                    for line in job.log_lines(range) {
                        let text = RichText::new(line.replace('\t', "    "))
                            .monospace()
                            .size(theme::fs(12.0))
                            .color(theme::text());
                        ui.add(egui::Label::new(text).extend());
                    }
                });
        });
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if ui
            .add(egui::Button::new("Закрыть").min_size(egui::vec2(90.0, 32.0)))
            .clicked()
        {
            close = true;
        }
        if ui
            .add(egui::Button::new("Копировать журнал").min_size(egui::vec2(0.0, 32.0)))
            .clicked()
        {
            ui.ctx().copy_text(job.log_text());
        }
        ui.label(
            RichText::new(format!("строк: {n}"))
                .size(theme::fs(11.5))
                .color(theme::text_faint()),
        );
    });
    close
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect};

    fn frame(ctx: &egui::Context, d: &mut RoboDialog, events: Vec<Event>) -> Outcome {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 800.0))),
            events,
            ..Default::default()
        };
        let mut outcome = Outcome::Stay;
        let mut full = ctx.run_ui(input, |ui| {
            ui.set_width(800.0);
            outcome = d.ui(ui, false);
        });
        full.textures_delta.clear();
        outcome
    }

    fn click(pos: Pos2) -> Vec<Event> {
        let b = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        vec![Event::PointerMoved(pos), b(true), b(false)]
    }

    fn dialog() -> RoboDialog {
        RoboDialog::new(
            Vec::new(),
            PathBuf::from("/data/src"),
            "/data/dst".into(),
            RoboOptions::preset("Копия"),
        )
    }

    #[test]
    fn every_tab_and_search_draw_without_panic() {
        let ctx = egui::Context::default();
        crate::theme::setup_fonts(&ctx);
        let mut d = dialog();
        for tab in 0..=TAB_CHOSEN {
            d.tab = tab;
            assert!(frame(&ctx, &mut d, vec![]) == Outcome::Stay);
        }
        d.filter = "mir".into();
        frame(&ctx, &mut d, vec![]);
        // Рисование ничего не меняет в ключах.
        assert_eq!(d.opts, RoboOptions::preset("Копия"));
    }

    #[test]
    fn clicking_a_checkbox_adds_the_switch_to_the_command() {
        let ctx = egui::Context::default();
        crate::theme::setup_fonts(&ctx);
        let mut d = dialog();
        d.filter = "/XJD".into();
        frame(&ctx, &mut d, vec![]);
        frame(&ctx, &mut d, vec![]);
        assert!(!d.calls()[0].contains(&"/XJD".to_string()));
        // Единственная строка списка: ищем флажок перебором по вертикали.
        let mut hit = false;
        for y in (150..500).step_by(6) {
            frame(&ctx, &mut d, click(egui::pos2(24.0, y as f32)));
            frame(&ctx, &mut d, vec![]);
            if d.opts.is_on("/XJD") {
                hit = true;
                break;
            }
        }
        assert!(hit, "флажок /XJD не нашёлся мышью");
        assert!(d.calls()[0].contains(&"/XJD".to_string()));
    }
}
