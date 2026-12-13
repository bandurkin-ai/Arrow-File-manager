//! Configurable columns and per-extension file colors for file panels.

use egui::{Color32, Id, Ui};
use serde::{Deserialize, Serialize};

const CONTEXT_ID: &str = "strela.panel.columns";

/// User settings shared by the file panels.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Columns {
    /// The name column is always shown; this setting controls its extension column.
    pub show_type: bool,
    pub show_size: bool,
    pub show_modified: bool,
    pub extension_colors: Vec<ExtensionColor>,
}

impl Default for Columns {
    fn default() -> Self {
        Self {
            show_type: true,
            show_size: true,
            show_modified: true,
            extension_colors: Vec::new(),
        }
    }
}

/// Color override for a file extension. The stored RGBA bytes remain portable in settings JSON.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtensionColor {
    pub extension: String,
    pub rgba: [u8; 4],
}

impl Default for ExtensionColor {
    fn default() -> Self {
        Self {
            extension: String::new(),
            rgba: [90, 160, 240, 255],
        }
    }
}

impl Columns {
    /// Show the settings controls for visible columns and extension colors.
    pub fn ui(&mut self, ui: &mut Ui) {
        ui.label("Колонки файловых панелей");
        ui.checkbox(&mut self.show_type, "Тип");
        ui.checkbox(&mut self.show_size, "Размер");
        ui.checkbox(&mut self.show_modified, "Изменён");
        ui.separator();
        ui.label("Цвет имён файлов по расширению");

        let mut remove = None;
        for (index, item) in self.extension_colors.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut item.extension)
                        .hint_text("расширение, например .rs")
                        .desired_width(150.0),
                );
                let mut color = Color32::from_rgba_unmultiplied(item.rgba[0], item.rgba[1], item.rgba[2], item.rgba[3]);
                if ui.color_edit_button_srgba(&mut color).changed() {
                    item.rgba = color.to_srgba_unmultiplied();
                }
                if ui.small_button("Удалить").clicked() {
                    remove = Some(index);
                }
            });
        }
        if let Some(index) = remove {
            self.extension_colors.remove(index);
        }
        if ui.button("Добавить расширение").clicked() {
            self.extension_colors.push(ExtensionColor::default());
        }
    }

    /// Publish a snapshot through egui context data for panel rendering.
    pub fn apply(&self, ctx: &egui::Context) {
        ctx.data_mut(|data| data.insert_temp(Id::unique(CONTEXT_ID), self.clone()));
    }

    /// Current applied panel settings, or defaults until `apply` is first called.
    pub fn from_context(ctx: &egui::Context) -> Self {
        ctx.data(|data| data.get_temp::<Self>(Id::unique(CONTEXT_ID)))
            .unwrap_or_default()
    }

    /// Find a configured color for an extension, case insensitive and with or without a dot.
    pub fn color_for_extension(&self, extension: &str) -> Option<Color32> {
        if self.extension_colors.is_empty() {
            return None;
        }
        let needle = normalize_extension(extension)?;
        self.extension_colors
            .iter()
            .find(|item| normalize_extension(&item.extension).as_deref() == Some(needle.as_str()))
            .map(|item| Color32::from_rgba_unmultiplied(item.rgba[0], item.rgba[1], item.rgba[2], item.rgba[3]))
    }
}

fn normalize_extension(extension: &str) -> Option<String> {
    let trimmed = extension.trim().trim_start_matches('.');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_lowercase())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_keep_existing_columns_visible() {
        let settings = Columns::default();
        assert!(settings.show_type && settings.show_size && settings.show_modified);
        assert!(settings.extension_colors.is_empty());
    }

    #[test]
    fn extension_colors_match_case_and_optional_dot() {
        let settings = Columns {
            extension_colors: vec![ExtensionColor {
                extension: ".Rs".into(),
                rgba: [20, 40, 60, 255],
            }],
            ..Default::default()
        };
        assert_eq!(settings.color_for_extension("rs"), Some(Color32::from_rgb(20, 40, 60)));
        assert_eq!(settings.color_for_extension(".RS"), Some(Color32::from_rgb(20, 40, 60)));
        assert_eq!(settings.color_for_extension("toml"), None);
    }

    #[test]
    fn settings_deserialize_with_missing_fields() {
        let settings: Columns = serde_json::from_str("{\"show_size\":false}").unwrap();
        assert!(!settings.show_size);
        assert!(settings.show_type && settings.show_modified);
        assert!(settings.extension_colors.is_empty());
    }

    #[test]
    fn apply_publishes_settings_to_context() {
        let ctx = egui::Context::default();
        let settings = Columns {
            show_type: false,
            ..Default::default()
        };
        settings.apply(&ctx);
        assert!(!Columns::from_context(&ctx).show_type);
    }
}
