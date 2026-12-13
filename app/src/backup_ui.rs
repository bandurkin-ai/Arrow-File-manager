//! Settings view for the single daily local backup schedule.

use egui::{Color32, RichText, Ui};

use crate::backup::Schedule;
use crate::theme;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Action {
    #[default]
    None,
    Save,
    Cancel,
    Stop,
}

/// Draw the backup schedule editor. The caller owns the dialog window and persists or
/// discards `draft` based on the returned action.
pub fn show(ui: &mut Ui, draft: &mut Schedule, status: &str, running: bool) -> Action {
    let mut action = Action::None;

    ui.vertical(|ui| {
        ui.heading(RichText::new("Ежедневная резервная копия").color(theme::text()));
        let status = if status.is_empty() {"Расписание отключено"} else {status};
        ui.label(RichText::new(status).color(status_color(status)));
        ui.checkbox(&mut draft.enabled, "Выполнять резервное копирование каждый день");

        ui.add_space(4.0);
        ui.label(RichText::new("Исходная папка").color(theme::text_dim()));
        ui.add_sized(
            [ui.available_width(), ui.spacing().interact_size.y],
            egui::TextEdit::singleline(&mut draft.source)
                .hint_text("Локальная папка для копирования"),
        );

        ui.label(RichText::new("Папка назначения").color(theme::text_dim()));
        ui.add_sized(
            [ui.available_width(), ui.spacing().interact_size.y],
            egui::TextEdit::singleline(&mut draft.destination)
                .hint_text("Другая локальная папка"),
        );

        ui.horizontal(|ui| {
            ui.label(RichText::new("Время запуска каждый день").color(theme::text_dim()));
            ui.add(
                egui::DragValue::new(&mut draft.hour)
                    .range(0..=23)
                    .speed(0.1)
                    .suffix(" ч"),
            );
            ui.add(
                egui::DragValue::new(&mut draft.minute)
                    .range(0..=59)
                    .speed(0.1)
                    .suffix(" мин"),
            );
        });

        ui.label(RichText::new("Ежедневная полная копия в Strela-ГГГГ-ММ-ДД. Старые копии сохраняются. Запуск возможен при открытой Стреле до конца текущего дня.").color(theme::text_dim()));
        ui.collapsing("Условия копирования", |ui|{
            ui.label("Две существующие локальные папки. Ссылки и файлы EFS прерывают копирование. Сохраняются содержимое и время изменения файлов, без прав доступа и дополнительных потоков NTFS.");
        });
        ui.horizontal(|ui| {
            if running
                && ui
                    .add(
                        egui::Button::new(RichText::new("Остановить копирование").color(Color32::WHITE))
                            .fill(theme::danger()),
                    )
                    .clicked()
            {
                action = Action::Stop;
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(!running,
                        egui::Button::new(RichText::new("Сохранить").color(Color32::WHITE))
                            .fill(theme::accent())
                            .min_size(egui::vec2(112.0, 32.0)),
                    )
                    .clicked()
                {
                    action = Action::Save;
                }
                if ui
                    .add(egui::Button::new("Отмена").min_size(egui::vec2(92.0, 32.0)))
                    .clicked()
                {
                    action = Action::Cancel;
                }
            });
        });
    });

    action
}

fn status_color(status: &str) -> Color32 {
    let lower = status.to_lowercase();
    if lower.contains("ошиб") || lower.contains("error") || lower.contains("не удалось") {
        theme::danger()
    } else {
        theme::text()
    }
}
