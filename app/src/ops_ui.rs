//! Диалоги быстрых операций: настройки, окно конфликтов, массовое переименование,
//! журнал операций, продолжение незавершённых заданий.

use std::path::PathBuf;

use egui::{Color32, RichText, Ui};
use egui_phosphor::regular as ic;
use serde::{Deserialize, Serialize};
use strela_core::rename::{self, Case, Item, Planned, RenameRule};
use strela_core::{format_size, format_time, Conflict, CopyOptions, DiskKind, IoPriority, Pending, Question};

use crate::theme;

pub enum Outcome {
    Stay,
    Run,
    Close,
}

/// Что делает «Удалить навсегда» (Shift+Del).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DeleteMode {
    /// Быстро, в несколько потоков; объекты сразу пропадают из списка.
    #[default]
    Background,
    /// С затиранием содержимого.
    Wipe,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpsSettings {
    pub copy: CopyOptions,
    pub delete: DeleteMode,
    /// Уведомление Windows о задании, которое шло дольше стольких секунд; 0 — никогда.
    pub notify_after: u32,
    /// Сколько тяжёлых заданий выполнять одновременно.
    pub max_parallel: usize,
}

impl Default for OpsSettings {
    fn default() -> Self {
        Self {
            copy: CopyOptions::default(),
            delete: DeleteMode::Background,
            notify_after: 20,
            max_parallel: 1,
        }
    }
}

impl OpsSettings {
    pub fn parallel_limit(&self) -> usize {
        if self.copy.economy {
            1
        } else {
            self.max_parallel
        }
    }

    pub fn options(&self) -> CopyOptions {
        let mut opts = self.copy.clone();
        if opts.economy {
            opts.priority = IoPriority::Low;
            opts.threads = 1;
        }
        opts
    }

    fn reliable_copy(&mut self) {
        self.copy.conflict = Conflict::Ask;
        self.copy.verify = true;
        self.copy.immediate = false;
        self.max_parallel = 1;
    }
}

const MB: u64 = 1 << 20;
/// Готовые ограничения скорости.
pub const SPEEDS: [u64; 7] = [0, 10 * MB, 25 * MB, 50 * MB, 100 * MB, 200 * MB, 500 * MB];

pub fn speed_label(bps: u64) -> String {
    if bps == 0 {
        "без ограничения".into()
    } else {
        format!("{}/с", format_size(bps))
    }
}

pub fn speed_combo(ui: &mut Ui, id: &str, v: &mut u64) {
    egui::ComboBox::from_id_salt(id)
        .selected_text(speed_label(*v))
        .width(150.0)
        .show_ui(ui, |ui| {
            for s in SPEEDS {
                ui.selectable_value(v, s, speed_label(s));
            }
        });
}

pub const CONFLICTS: [Conflict; 5] = [
    Conflict::Rename,
    Conflict::Overwrite,
    Conflict::OverwriteOlder,
    Conflict::Skip,
    Conflict::Ask,
];

pub fn conflict_row(ui: &mut Ui, c: &mut Conflict) {
    ui.horizontal_wrapped(|ui| {
        for v in CONFLICTS {
            ui.selectable_value(c, v, v.title());
        }
    });
}

fn disk_title(d: Option<DiskKind>) -> &'static str {
    match d {
        None => "определять сам",
        Some(DiskKind::Hdd) => "HDD — 1 поток, подряд",
        Some(DiskKind::Ssd) => "SSD — 4 потока",
        Some(DiskKind::Nvme) => "NVMe — 8 потоков",
        Some(DiskKind::Network) => "сеть — 8 потоков",
        Some(DiskKind::Unknown) => "как SSD",
    }
}

fn section(ui: &mut Ui, icon: &str, title: &str) {
    ui.add_space(4.0);
    ui.label(theme::icon_job(icon, title, 14.0, theme::accent(), theme::text()));
}

fn hint(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(theme::fs(11.5)).color(theme::text_faint()));
}

/// Настройки операций.
pub fn settings_ui(ui: &mut Ui, s: &mut OpsSettings) -> Outcome {
    let mut out = Outcome::Stay;
    crate::app::heading_pub(ui, ic::GEAR_SIX, "Настройки операций", theme::accent());
    egui::ScrollArea::vertical().max_height(520.0).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.checkbox(&mut s.copy.economy, "Экономичный режим");
        hint(ui, "Один поток копирования и удаления, низкий приоритет, одно задание в очереди за раз, уменьшенный предпросмотр. Ручные настройки сохраняются.");
        if ui.button("Надёжное копирование").on_hover_text("Проверять копии, спрашивать при совпадении имён и выполнять задания по очереди").clicked() {
            s.reliable_copy();
        }
        section(ui, ic::COPY, "Копирование и перемещение");
        egui::Grid::new("ops-grid").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
            ui.label("Если файл уже есть");
            egui::ComboBox::from_id_salt("ops-conflict")
                .selected_text(s.copy.conflict.title())
                .width(200.0)
                .show_ui(ui, |ui| {
                    for v in CONFLICTS {
                        ui.selectable_value(&mut s.copy.conflict, v, v.title());
                    }
                });
            ui.end_row();
            ui.label("Скорость");
            speed_combo(ui, "ops-speed", &mut s.copy.speed_limit);
            ui.end_row();
            ui.label("Тип диска");
            egui::ComboBox::from_id_salt("ops-disk")
                .selected_text(disk_title(s.copy.disk))
                .width(200.0)
                .show_ui(ui, |ui| {
                    for d in [
                        None,
                        Some(DiskKind::Hdd),
                        Some(DiskKind::Ssd),
                        Some(DiskKind::Nvme),
                        Some(DiskKind::Network),
                    ] {
                        ui.selectable_value(&mut s.copy.disk, d, disk_title(d));
                    }
                });
            ui.end_row();
            ui.label("Потоков");
            ui.horizontal(|ui| {
                ui.add_enabled(!s.copy.economy, egui::DragValue::new(&mut s.copy.threads).range(0..=32));
                hint(ui, if s.copy.threads == 0 { "по типу диска" } else { "вручную" });
            });
            ui.end_row();
            ui.label("Мимо кеша Windows");
            ui.horizontal(|ui| {
                let mut gb = (s.copy.no_cache_from as f64 / (1u64 << 30) as f64) as f32;
                let r = ui.add(egui::DragValue::new(&mut gb).range(0.0..=64.0).speed(0.25).suffix(" ГБ"));
                if r.changed() {
                    s.copy.no_cache_from = (gb as f64 * (1u64 << 30) as f64) as u64;
                }
                hint(ui, if s.copy.no_cache_from == 0 { "никогда" } else { "и больше" });
            });
            ui.end_row();
        });
        ui.checkbox(&mut s.copy.verify, "Проверять копию по xxHash (медленнее вдвое, но надёжно)");
        hint(
            ui,
            "Копия пишется во временный файл и получает настоящее имя, только когда записана целиком.",
        );

        section(ui, ic::GAUGE, "Под нагрузкой");
        ui.add_enabled_ui(!s.copy.economy, |ui| ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut s.copy.priority, IoPriority::Normal, "Обычный приоритет");
            ui.radio_value(&mut s.copy.priority, IoPriority::Auto, "Низкий, когда ПК занят");
            ui.radio_value(&mut s.copy.priority, IoPriority::Low, "Всегда низкий");
        }));
        hint(
            ui,
            "Низкий — фоновый ввод-вывод, как у Windows Update. «ПК занят» — вы работаете в другой программе или процессор загружен больше чем на 60 %.",
        );
        ui.horizontal(|ui| {
            ui.label("Заданий одновременно");
            ui.add_enabled(!s.copy.economy, egui::DragValue::new(&mut s.max_parallel).range(1..=4));
            hint(ui, "остальные ждут в очереди");
        });

        section(ui, ic::TRASH, "Удаление навсегда (Shift+Del)");
        ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut s.delete, DeleteMode::Background, "Быстро, в фоне");
            ui.radio_value(&mut s.delete, DeleteMode::Wipe, "С затиранием");
        });
        ui.horizontal(|ui| {
            ui.label("Проходов затирания");
            ui.selectable_value(&mut s.copy.wipe_passes, 1, "1 (случайные данные)");
            ui.selectable_value(&mut s.copy.wipe_passes, 3, "3 (нули, единицы, случайные)");
        });
        hint(
            ui,
            "На SSD затирание не гарантирует уничтожения из-за выравнивания износа — там надёжнее шифрование диска.",
        );

        section(ui, ic::BELL, "Уведомления");
        ui.horizontal(|ui| {
            ui.label("Уведомлять о заданиях дольше");
            ui.add(egui::DragValue::new(&mut s.notify_after).range(0..=3600).suffix(" с"));
            hint(ui, if s.notify_after == 0 { "не уведомлять" } else { "" });
        });
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if ui.button("По умолчанию").clicked() {
            *s = OpsSettings::default();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(
                    egui::Button::new(
                        RichText::new("Сохранить")
                            .color(Color32::WHITE)
                            .family(theme::semibold()),
                    )
                    .fill(theme::accent())
                    .min_size(egui::vec2(110.0, 32.0)),
                )
                .clicked()
            {
                out = Outcome::Run;
            }
            if ui
                .add(egui::Button::new("Отмена").min_size(egui::vec2(90.0, 32.0)))
                .clicked()
            {
                out = Outcome::Close;
            }
        });
    });
    out
}

/// «Внешний вид»: масштаб, размер шрифта, плотность. Изменения применяются по кнопке «Сохранить».
pub fn appearance_ui(ui: &mut Ui, look: &mut theme::Appearance) -> Outcome {
    let mut out = Outcome::Stay;
    crate::app::heading_pub(ui, ic::TEXT_AA, "Внешний вид", theme::accent());
    if ui
        .button("Применить «Баланс»")
        .on_hover_text("Светлая тема, просторные строки и расширения в именах. Масштаб и размер шрифта сохранятся.")
        .clicked()
    {
        *look = theme::Appearance::balance(look.zoom, look.view.font);
    }
    let (zoom, view) = (&mut look.zoom, &mut look.view);
    // Keep the longer sliders local to this dialog.
    ui.spacing_mut().slider_width *= 1.5;
    egui::Grid::new("look-grid")
        .num_columns(2)
        .spacing([16.0, 12.0])
        .show(ui, |ui| {
            ui.label("Масштаб интерфейса");
            let mut pct = (*zoom * 100.0).round();
            if ui
                .add(egui::Slider::new(&mut pct, 60.0..=250.0).suffix(" %").step_by(5.0))
                .changed()
            {
                *zoom = pct / 100.0;
            }
            ui.end_row();
            ui.label("Размер шрифта");
            let mut pct = (view.font * 100.0).round();
            if ui
                .add(
                    egui::Slider::new(&mut pct, theme::FONT_MIN * 100.0..=theme::FONT_MAX * 100.0)
                        .suffix(" %")
                        .step_by(5.0),
                )
                .changed()
            {
                view.font = pct / 100.0;
            }
            ui.end_row();
            ui.label("Плотность списков");
            ui.horizontal(|ui| {
                for d in theme::Density::ALL {
                    ui.radio_value(&mut view.density, d, d.title());
                }
            });
            ui.end_row();
        });
    ui.checkbox(&mut view.compact, "Компактный режим для небольших экранов")
        .on_hover_text("Одна полоса команд вместо верхней и нижней. Диски и избранное доступны через палитру.");
    hint(
        ui,
        "Масштаб меняет всё окно, шрифт — только текст, плотность — высоту строк. Ctrl+колесо и Ctrl +/− тоже меняют масштаб.",
    );
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if ui.button("По умолчанию").clicked() {
            *look = theme::Appearance::balance(1., 1.);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(
                    egui::Button::new(
                        RichText::new("Сохранить")
                            .color(Color32::WHITE)
                            .family(theme::semibold()),
                    )
                    .fill(theme::accent())
                    .min_size(egui::vec2(110.0, 32.0)),
                )
                .clicked()
            {
                out = Outcome::Run;
            }
            if ui
                .add(egui::Button::new("Отмена").min_size(egui::vec2(90.0, 32.0)))
                .clicked()
            {
                out = Outcome::Close;
            }
        });
    });
    out
}

/// Ответ в окне конфликта.
pub enum ConflictChoice {
    Answer(Conflict),
    CancelJob,
}

/// Окно «Файл уже существует».
pub fn conflict_ui(ui: &mut Ui, q: &Question, all: &mut bool) -> Option<ConflictChoice> {
    let mut out = None;
    let name = q
        .dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let what = if q.is_dir { "Папка" } else { "Файл" };
    crate::app::heading_pub(ui, ic::WARNING, &format!("{what} уже существует"), theme::mark());
    ui.add(
        egui::Label::new(
            RichText::new(format!("«{name}»"))
                .color(theme::text())
                .size(theme::fs(14.5)),
        )
        .truncate(),
    );
    ui.add(
        egui::Label::new(
            RichText::new(format!(
                "в {}",
                q.dst.parent().map(|p| p.display().to_string()).unwrap_or_default()
            ))
            .size(theme::fs(12.0))
            .color(theme::text_dim()),
        )
        .truncate(),
    );
    let newer_src = matches!((q.src_time, q.dst_time), (Some(a), Some(b)) if a > b);
    let newer_dst = matches!((q.src_time, q.dst_time), (Some(a), Some(b)) if b > a);
    ui.columns(2, |cols| {
        for (k, (title, size, time, newer)) in [
            ("Копируемый", q.src_size, q.src_time, newer_src),
            ("Существующий", q.dst_size, q.dst_time, newer_dst),
        ]
        .into_iter()
        .enumerate()
        {
            let ui = &mut cols[k];
            egui::Frame::new()
                .fill(theme::surface_2())
                .corner_radius(8)
                .inner_margin(10)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(title).family(theme::semibold()).color(theme::text()));
                    if !q.is_dir {
                        ui.label(RichText::new(format_size(size)).color(theme::text_dim()));
                    }
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format_time(time)).color(theme::text_dim()));
                        if newer {
                            ui.label(RichText::new("новее").size(theme::fs(11.5)).color(theme::success()));
                        }
                    });
                });
        }
    });
    ui.checkbox(all, "Для всех следующих конфликтов этого задания");
    let wide = |t: &str| egui::Button::new(t).min_size(egui::vec2(0.0, 30.0));
    ui.horizontal_wrapped(|ui| {
        let replace = if q.is_dir {
            "Объединить"
        } else {
            "Заменить"
        };
        if ui
            .add(
                egui::Button::new(RichText::new(replace).color(Color32::WHITE).family(theme::semibold()))
                    .fill(theme::accent())
                    .min_size(egui::vec2(0.0, 30.0)),
            )
            .clicked()
        {
            out = Some(ConflictChoice::Answer(Conflict::Overwrite));
        }
        if !q.is_dir && ui.add(wide("Заменить, если новее")).clicked() {
            out = Some(ConflictChoice::Answer(Conflict::OverwriteOlder));
        }
        if ui.add(wide("Сохранить оба")).clicked() {
            out = Some(ConflictChoice::Answer(Conflict::Rename));
        }
        if ui.add(wide("Пропустить")).clicked() {
            out = Some(ConflictChoice::Answer(Conflict::Skip));
        }
        if ui.add(wide("Отменить задание")).clicked() {
            out = Some(ConflictChoice::CancelJob);
        }
    });
    out
}

/// Диалог массового переименования.
pub struct RenameDialog {
    items: Vec<Item>,
    pub rule: RenameRule,
    planned_for: Option<RenameRule>,
    pub planned: Vec<Planned>,
    pub error: Option<String>,
}

impl RenameDialog {
    pub fn new(paths: Vec<PathBuf>, rule: RenameRule) -> Self {
        Self {
            items: paths.into_iter().map(Item::new).collect(),
            rule,
            planned_for: None,
            planned: Vec::new(),
            error: None,
        }
    }

    pub fn refresh(&mut self) {
        if self.planned_for.as_ref() == Some(&self.rule) {
            return;
        }
        self.planned_for = Some(self.rule.clone());
        match rename::plan(&self.items, &self.rule) {
            Ok(p) => {
                self.planned = p;
                self.error = None;
            }
            Err(e) => {
                self.planned.clear();
                self.error = Some(e);
            }
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, fresh: bool) -> Outcome {
        let mut out = Outcome::Stay;
        self.refresh();
        crate::app::heading_pub(
            ui,
            ic::TEXT_AA,
            &format!("Массовое переименование · {}", self.items.len()),
            theme::accent(),
        );
        egui::Grid::new("ren-grid")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                ui.label("Маска");
                let id = egui::Id::unique("ren-mask");
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.rule.mask)
                        .id(id)
                        .desired_width(f32::INFINITY),
                );
                if fresh {
                    r.request_focus();
                }
                ui.end_row();
                ui.label("");
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                    for (tok, tip) in rename::TOKENS {
                        let first = tok.split(' ').next().unwrap_or(tok);
                        if ui
                            .add(egui::Button::new(RichText::new(*tok).size(theme::fs(11.5))).small())
                            .on_hover_text(*tip)
                            .clicked()
                        {
                            self.rule.mask.push_str(first);
                        }
                    }
                });
                ui.end_row();
                ui.label("Найти");
                ui.add(egui::TextEdit::singleline(&mut self.rule.find).desired_width(f32::INFINITY));
                ui.end_row();
                ui.label("Заменить на");
                ui.add(egui::TextEdit::singleline(&mut self.rule.replace).desired_width(f32::INFINITY));
                ui.end_row();
                ui.label("");
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut self.rule.regex, "Регулярное выражение ($1 — группа)");
                    ui.checkbox(&mut self.rule.ignore_case, "Без учёта регистра");
                });
                ui.end_row();
                ui.label("Регистр");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.rule.case, Case::Keep, "как есть");
                    ui.selectable_value(&mut self.rule.case, Case::Lower, "строчные");
                    ui.selectable_value(&mut self.rule.case, Case::Upper, "ПРОПИСНЫЕ");
                    ui.selectable_value(&mut self.rule.case, Case::Title, "Каждое Слово");
                });
                ui.end_row();
                ui.label("Счётчик [C]");
                ui.horizontal(|ui| {
                    ui.label("с");
                    ui.add(egui::DragValue::new(&mut self.rule.start));
                    ui.label("шаг");
                    ui.add(egui::DragValue::new(&mut self.rule.step).range(-1000..=1000));
                    ui.label("цифр");
                    ui.add(egui::DragValue::new(&mut self.rule.width).range(1..=10));
                });
                ui.end_row();
            });
        self.refresh();
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).color(theme::danger()));
        }
        let changed = self.planned.iter().filter(|p| p.changed()).count();
        let bad = self.planned.iter().filter(|p| p.error.is_some()).count();
        let row_h = 24.0;
        egui::Frame::new()
            .fill(theme::surface_2())
            .corner_radius(8)
            .inner_margin(8)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .auto_shrink([false, true])
                    .show_rows(ui, row_h, self.planned.len(), |ui, range| {
                        for p in &self.planned[range] {
                            let old = p.from.file_name().unwrap_or_default().to_string_lossy().into_owned();
                            ui.horizontal(|ui| {
                                ui.set_height(row_h);
                                let half = (ui.available_width() - 30.0) / 2.0;
                                let cell = |ui: &mut Ui, text: RichText| {
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(half, row_h),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.set_width(half);
                                            ui.add(egui::Label::new(text).truncate());
                                        },
                                    );
                                };
                                cell(ui, RichText::new(&old).color(theme::text_dim()));
                                ui.label(theme::icon(ic::ARROW_RIGHT).color(theme::text_faint()));
                                let (text, color) = match &p.error {
                                    Some(e) => (format!("{} — {e}", p.new_name), theme::danger()),
                                    None if !p.changed() => (p.new_name.clone(), theme::text_faint()),
                                    None => (p.new_name.clone(), theme::text()),
                                };
                                cell(ui, RichText::new(text).color(color));
                            });
                        }
                    });
            });
        let status = if bad > 0 {
            RichText::new(format!("Ошибок: {bad} — исправьте маску, ничего не переименовано")).color(theme::danger())
        } else {
            RichText::new(format!("Будет переименовано: {changed} · отменить — Ctrl+Z")).color(theme::text_dim())
        };
        ui.label(status.size(theme::fs(12.0)));
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let ok = bad == 0 && changed > 0 && self.error.is_none();
                if ui
                    .add_enabled(
                        ok,
                        egui::Button::new(
                            RichText::new("Переименовать")
                                .color(Color32::WHITE)
                                .family(theme::semibold()),
                        )
                        .fill(theme::accent())
                        .min_size(egui::vec2(130.0, 32.0)),
                    )
                    .clicked()
                {
                    out = Outcome::Run;
                }
                if ui
                    .add(egui::Button::new("Отмена").min_size(egui::vec2(90.0, 32.0)))
                    .clicked()
                {
                    out = Outcome::Close;
                }
            });
        });
        out
    }
}

/// Фильтруем сохранённый снимок журнала только при изменении запроса.
#[derive(Default)]
pub struct JournalView {
    lines: Vec<String>,
    query: String,
    errors_only: bool,
    visible: Vec<usize>,
}

impl JournalView {
    pub fn new(lines: Vec<String>) -> Self {
        Self {
            visible: (0..lines.len()).collect(),
            lines,
            ..Default::default()
        }
    }

    fn filter(&mut self) {
        let query = self.query.trim().to_lowercase();
        self.visible.clear();
        for (index, line) in self.lines.iter().enumerate() {
            let error = line.trim_start().starts_with('!') || line.contains("| сбой:") || line.contains("ошибок:");
            if (!self.errors_only || error) && (query.is_empty() || line.to_lowercase().contains(&query)) {
                self.visible.push(index);
            }
        }
    }
}

pub fn journal_ui(ui: &mut Ui, view: &mut JournalView, path: Option<&std::path::Path>) -> bool {
    let mut close = false;
    crate::app::heading_pub(ui, ic::CLOCK_COUNTER_CLOCKWISE, "Журнал операций", theme::accent());
    if let Some(p) = path {
        ui.label(
            RichText::new(p.display().to_string())
                .size(theme::fs(11.5))
                .color(theme::text_faint()),
        );
    }
    ui.horizontal_wrapped(|ui| {
        let search = ui.add(egui::TextEdit::singleline(&mut view.query).hint_text("Поиск по журналу"));
        let errors = ui.checkbox(&mut view.errors_only, "Только ошибки");
        if search.changed() || errors.changed() {
            view.filter();
        }
        ui.label(format!("Строк {} из {}", view.visible.len(), view.lines.len()));
        if ui
            .add_enabled(!view.visible.is_empty(), egui::Button::new("Скопировать отчёт"))
            .clicked()
        {
            ui.ctx().copy_text(
                view.visible
                    .iter()
                    .map(|&i| view.lines[i].as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
    });
    if view.visible.is_empty() {
        ui.label(if view.lines.is_empty() {
            "Здесь появятся итоги заданий."
        } else {
            "Совпадений нет."
        });
    }
    egui::Frame::new()
        .fill(theme::surface_2())
        .corner_radius(8)
        .inner_margin(8)
        .show(ui, |ui| {
            egui::ScrollArea::both()
                .max_height(420.0)
                .auto_shrink([false, true])
                .stick_to_bottom(true)
                .show_rows(
                    ui,
                    ui.text_style_height(&egui::TextStyle::Monospace).max(theme::fs(15.0)),
                    view.visible.len(),
                    |ui, rows| {
                        for row in rows {
                            let l = &view.lines[view.visible[row]];
                            let color = if l.trim_start().starts_with('!') {
                                theme::danger()
                            } else if l.contains("| отменено") {
                                theme::text_dim()
                            } else {
                                theme::text()
                            };
                            ui.add(
                                egui::Label::new(RichText::new(l).monospace().size(theme::fs(12.0)).color(color))
                                    .truncate(),
                            )
                            .on_hover_text(l);
                        }
                    },
                );
        });
    ui.horizontal(|ui| {
        if let Some(p) = path {
            if ui.button("Открыть файл").clicked() {
                let _ = open::that(p);
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(egui::Button::new("Закрыть").min_size(egui::vec2(90.0, 32.0)))
                .clicked()
            {
                close = true;
            }
        });
    });
    close
}

/// Продолжить незавершённые задания? Some(true) — да, Some(false) — нет.
pub fn resume_ui(ui: &mut Ui, list: &[Pending]) -> Option<bool> {
    let mut out = None;
    crate::app::heading_pub(ui, ic::ARROW_CLOCKWISE, "Незавершённые задания", theme::mark());
    ui.label(
        RichText::new("Прошлый раз «Стрела» закрылась, не закончив. Готовые файлы не будут скопированы повторно.")
            .color(theme::text_dim()),
    );
    for p in list.iter().take(8) {
        ui.label(theme::icon_job(
            ic::DOT_OUTLINE,
            &p.title,
            13.5,
            theme::accent(),
            theme::text(),
        ));
    }
    if list.len() > 8 {
        ui.label(RichText::new(format!("… и ещё {}", list.len() - 8)).color(theme::text_dim()));
    }
    hint(
        ui,
        "«Не продолжать» вернёт на место папки, спрятанные для фонового удаления.",
    );
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(
                    egui::Button::new(
                        RichText::new("Продолжить")
                            .color(Color32::WHITE)
                            .family(theme::semibold()),
                    )
                    .fill(theme::accent())
                    .min_size(egui::vec2(120.0, 32.0)),
                )
                .clicked()
            {
                out = Some(true);
            }
            if ui
                .add(egui::Button::new("Не продолжать").min_size(egui::vec2(120.0, 32.0)))
                .clicked()
            {
                out = Some(false);
            }
        });
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Pos2, RawInput, Rect};

    fn frame(ctx: &egui::Context, f: impl FnMut(&mut Ui)) {
        crate::theme::setup_fonts(ctx);
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1200.0, 900.0))),
            ..Default::default()
        };
        let mut full = ctx.run_ui(input, f);
        full.textures_delta.clear();
    }

    #[test]
    fn rename_dialog_previews_and_blocks_errors() {
        let t = tempfile::tempdir().unwrap();
        for n in ["a.txt", "b.txt"] {
            std::fs::write(t.path().join(n), b"x").unwrap();
        }
        let paths = vec![t.path().join("a.txt"), t.path().join("b.txt")];
        let mut d = RenameDialog::new(paths, RenameRule::default());
        d.rule.mask = "same".into();
        let ctx = egui::Context::default();
        for _ in 0..2 {
            frame(&ctx, |ui| {
                assert!(matches!(d.ui(ui, false), Outcome::Stay));
            });
        }
        assert!(d.planned.iter().all(|p| p.error.is_some()));
        d.rule.mask = "[C]-[N].[E]".into();
        d.refresh();
        assert!(d.planned.iter().all(|p| p.error.is_none()));
        assert_eq!(d.planned[0].new_name, "001-a.txt");
    }

    #[test]
    fn journal_search_filters_cyrillic_and_errors() {
        let mut view = JournalView::new(vec![
            "Фото | готово".into(),
            "    ! Фото.jpg".into(),
            "Архив | сбой: диск".into(),
        ]);
        view.query = "фОТО".into();
        view.filter();
        assert_eq!(view.visible, [0, 1]);
        view.errors_only = true;
        view.filter();
        assert_eq!(view.visible, [1]);
        view.query.clear();
        view.filter();
        assert_eq!(view.visible, [1, 2]);
    }

    #[test]
    fn profiles_preserve_manual_settings_and_old_configs() {
        let mut s: OpsSettings = serde_json::from_str(r#"{"max_parallel":3,"copy":{"threads":6}}"#).unwrap();
        assert!(!s.copy.economy);
        s.copy.economy = true;
        assert_eq!(s.options().threads, 1);
        assert_eq!(s.options().priority, IoPriority::Low);
        assert_eq!(s.parallel_limit(), 1);
        s.copy.economy = false;
        assert_eq!(s.options().threads, 6);
        assert_eq!(s.parallel_limit(), 3);
        s.reliable_copy();
        assert!(s.copy.verify);
        assert_eq!(s.copy.conflict, Conflict::Ask);
        assert_eq!(s.parallel_limit(), 1);
    }

    #[test]
    fn settings_and_conflict_render() {
        let ctx = egui::Context::default();
        let mut s = OpsSettings::default();
        let q = Question {
            id: 1,
            src: "a/x.txt".into(),
            dst: "b/x.txt".into(),
            is_dir: false,
            src_size: 10,
            dst_size: 20,
            src_time: Some(std::time::SystemTime::now()),
            dst_time: None,
        };
        let mut all = false;
        frame(&ctx, |ui| {
            assert!(matches!(settings_ui(ui, &mut s), Outcome::Stay));
            assert!(conflict_ui(ui, &q, &mut all).is_none());
            assert!(!journal_ui(
                ui,
                &mut JournalView::new(vec!["x | готово".into(), "    ! ошибка".into()]),
                None
            ));
        });
        assert_eq!(s, OpsSettings::default());
        assert_eq!(speed_label(0), "без ограничения");
        assert_eq!(speed_label(50 << 20), "50,0 МБ/с");
    }
}
