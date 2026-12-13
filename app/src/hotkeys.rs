use egui::{Key, Modifiers, Ui};
use serde::{Deserialize, Serialize};

use crate::commands::{self, Cmd};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hotkey {
    pub cmd: Cmd,
    pub key: Key,
    /// COMMAND is Ctrl on Windows/Linux and ⌘ on macOS.
    #[serde(default)]
    pub command: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub shift: bool,
}

impl Hotkey {
    pub fn modifiers(&self) -> Modifiers {
        Modifiers {
            command: self.command,
            alt: self.alt,
            shift: self.shift,
            ..Default::default()
        }
    }

    fn label(&self) -> String {
        let mut parts = Vec::new();
        if self.command {
            parts.push("Ctrl".to_owned());
        }
        if self.alt {
            parts.push("Alt".to_owned());
        }
        if self.shift {
            parts.push("Shift".to_owned());
        }
        parts.push(key_label(self.key));
        parts.join("+")
    }
}

/// Настраиваемые сочетания команд.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    pub bindings: Vec<Hotkey>,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            bindings: commands::BINDINGS
                .iter()
                .map(|(mods, key, cmd)| Hotkey {
                    cmd: *cmd,
                    key: *key,
                    command: mods.command,
                    alt: mods.alt,
                    shift: mods.shift,
                })
                .collect(),
        }
    }
}

impl Hotkeys {
    /// Сочетания в формате, который использует `InputState::consume_key`.
    pub fn bindings(&self) -> impl Iterator<Item = (Modifiers, Key, Cmd)> + '_ {
        self.bindings
            .iter()
            .map(|binding| (binding.modifiers(), binding.key, binding.cmd))
    }

    /// Сочетания команды для подписи в справке и подсказках.
    pub fn label(&self, cmd: Cmd) -> String {
        if matches!(cmd, Cmd::Open | Cmd::MarkMeasure) && !self.bindings.iter().any(|b| b.cmd == cmd) {
            return commands::info(cmd).keys.to_owned();
        }
        self.bindings
            .iter()
            .filter(|binding| binding.cmd == cmd)
            .map(Hotkey::label)
            .collect::<Vec<_>>()
            .join(" / ")
    }

    /// Проверяет дубли и сочетания, зарезервированные приложением или ОС.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        for (index, binding) in self.bindings.iter().enumerate() {
            if is_reserved(binding) {
                errors.push(format!("{} — системное или служебное сочетание", binding.label()));
            }
            if self
                .bindings
                .iter()
                .skip(index + 1)
                .any(|other| same_key(binding, other))
            {
                errors.push(format!("{} назначено нескольким командам", binding.label()));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// Редактор привязок. Внешнее окно настроек отвечает за сохранение и прокрутку.
    pub fn ui(&mut self, ui: &mut Ui) {
        let errors = self.validate().err().unwrap_or_default();
        let mut remove = None;
        egui::Grid::new("hotkey-bindings")
            .num_columns(5)
            .spacing([7.0, 4.0])
            .show(ui, |ui| {
                ui.strong("Команда");
                ui.strong("Клавиша");
                ui.strong("Модификаторы");
                ui.label("");
                ui.label("");
                ui.end_row();
                for (index, binding) in self.bindings.iter_mut().enumerate() {
                    egui::ComboBox::from_id_salt(("hotkey-command", index))
                        .selected_text(commands::info(binding.cmd).title)
                        .width(245.0)
                        .show_ui(ui, |ui| {
                            for info in commands::COMMANDS {
                                ui.selectable_value(&mut binding.cmd, info.cmd, info.title);
                            }
                        });
                    egui::ComboBox::from_id_salt(("hotkey-key", index))
                        .selected_text(key_label(binding.key))
                        .width(70.0)
                        .show_ui(ui, |ui| {
                            for &key in ALL_KEYS {
                                ui.selectable_value(&mut binding.key, key, key_label(key));
                            }
                        });
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut binding.command, "Ctrl");
                        ui.checkbox(&mut binding.alt, "Alt");
                        ui.checkbox(&mut binding.shift, "Shift");
                    });
                    let label = binding.label();
                    ui.label(&label);
                    if ui.small_button("×").on_hover_text("Удалить сочетание").clicked() {
                        remove = Some(index);
                    }
                    let row_errors: Vec<_> = errors
                        .iter()
                        .filter(|error| error.starts_with(&label))
                        .map(String::as_str)
                        .collect();
                    if !row_errors.is_empty() {
                        ui.colored_label(ui.visuals().error_fg_color, row_errors.join("; "));
                    }
                    ui.end_row();
                }
            });

        if let Some(index) = remove {
            self.bindings.remove(index);
        }
        ui.horizontal(|ui| {
            if ui.button("Добавить сочетание").clicked() {
                self.bindings.push(Hotkey {
                    cmd: Cmd::Shortcuts,
                    key: Key::F12,
                    command: false,
                    alt: false,
                    shift: false,
                });
            }
            if ui.button("По умолчанию").clicked() {
                *self = Self::default();
            }
        });
        if self.validate().is_err() {
            ui.colored_label(
                ui.visuals().error_fg_color,
                "Исправьте повторы и служебные сочетания. Настройки с ошибками не применяются.",
            );
        }
    }
}

fn key_label(key: Key) -> String {
    match key {
        Key::Num0 => "0".into(),
        Key::Num1 => "1".into(),
        Key::Num2 => "2".into(),
        Key::Num3 => "3".into(),
        Key::Num4 => "4".into(),
        Key::Num5 => "5".into(),
        Key::Num6 => "6".into(),
        Key::Num7 => "7".into(),
        Key::Num8 => "8".into(),
        Key::Num9 => "9".into(),
        Key::ArrowLeft => "←".into(),
        Key::ArrowRight => "→".into(),
        Key::ArrowUp => "↑".into(),
        Key::ArrowDown => "↓".into(),
        Key::Backspace => "Backspace".into(),
        Key::Delete => "Del".into(),
        Key::Escape => "Esc".into(),
        Key::Enter => "Enter".into(),
        Key::Tab => "Tab".into(),
        Key::Equals => "=".into(),
        Key::Plus => "+".into(),
        Key::Minus => "−".into(),
        Key::Comma => ",".into(),
        Key::Backtick => "`".into(),
        Key::Space => "Space".into(),
        _ => format!("{key:?}"),
    }
}

const ALL_KEYS: &[Key] = &[
    Key::A,
    Key::B,
    Key::C,
    Key::D,
    Key::E,
    Key::F,
    Key::G,
    Key::H,
    Key::I,
    Key::J,
    Key::K,
    Key::L,
    Key::M,
    Key::N,
    Key::O,
    Key::P,
    Key::Q,
    Key::R,
    Key::S,
    Key::T,
    Key::U,
    Key::V,
    Key::W,
    Key::X,
    Key::Y,
    Key::Z,
    Key::Num0,
    Key::Num1,
    Key::Num2,
    Key::Num3,
    Key::Num4,
    Key::Num5,
    Key::Num6,
    Key::Num7,
    Key::Num8,
    Key::Num9,
    Key::F1,
    Key::F2,
    Key::F3,
    Key::F4,
    Key::F5,
    Key::F6,
    Key::F7,
    Key::F8,
    Key::F9,
    Key::F10,
    Key::F11,
    Key::F12,
    Key::Enter,
    Key::Escape,
    Key::Tab,
    Key::Backspace,
    Key::Delete,
    Key::Home,
    Key::ArrowLeft,
    Key::ArrowRight,
    Key::ArrowUp,
    Key::ArrowDown,
    Key::Equals,
    Key::Plus,
    Key::Minus,
    Key::Comma,
    Key::Backtick,
    Key::Space,
];

fn same_key(a: &Hotkey, b: &Hotkey) -> bool {
    a.key == b.key && a.command == b.command && a.alt == b.alt && a.shift == b.shift
}

fn is_reserved(binding: &Hotkey) -> bool {
    // Буфер обмена обрабатывается в egui-winit ещё до отправки события клавиши.
    if binding.command && !binding.alt && !binding.shift && matches!(binding.key, Key::C | Key::V | Key::X) {
        return true;
    }
    if !binding.command && !binding.alt {
        let key = binding.key;
        if key.name().len() == 1
            || matches!(
                key,
                Key::Space
                    | Key::Equals
                    | Key::Plus
                    | Key::Minus
                    | Key::Comma
                    | Key::Backtick
                    | Key::ArrowLeft
                    | Key::ArrowRight
                    | Key::ArrowDown
                    | Key::ArrowUp
                    | Key::Escape
                    | Key::Enter
                    | Key::Home
                    | Key::Insert
            )
        {
            return true;
        }
    }
    if binding.command
        && !binding.alt
        && !binding.shift
        && matches!(
            binding.key,
            Key::Num1 | Key::Num2 | Key::Num3 | Key::Num4 | Key::Num5 | Key::Num6 | Key::Num7 | Key::Num8 | Key::Num9
        )
    {
        return true; // Ctrl+1…9 switch to favorites.
    }
    matches!(
        (binding.command, binding.alt, binding.shift, binding.key),
        (false, true, false, Key::F4) // close application window
            | (true, true, false, Key::Delete) // secure attention
            | (true, false, true, Key::Escape) // task manager
            | (false, true, false, Key::Space) // system window menu
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_cover_existing_shortcuts_and_validate() {
        let hotkeys = Hotkeys::default();
        assert_eq!(hotkeys.bindings.len(), commands::BINDINGS.len());
        assert!(hotkeys.validate().is_ok());
    }

    #[test]
    fn rejects_duplicates_reserved_shortcuts_and_typeahead_keys() {
        let mut hotkeys = Hotkeys::default();
        hotkeys.bindings.push(hotkeys.bindings[0].clone());
        hotkeys.bindings.push(Hotkey {
            cmd: Cmd::Open,
            key: Key::F4,
            command: false,
            alt: true,
            shift: false,
        });
        hotkeys.bindings.push(Hotkey {
            cmd: Cmd::Open,
            key: Key::Num1,
            command: true,
            alt: false,
            shift: false,
        });
        hotkeys.bindings.push(Hotkey {
            cmd: Cmd::Open,
            key: Key::X,
            command: false,
            alt: false,
            shift: false,
        });
        let errors = hotkeys.validate().unwrap_err();
        assert_eq!(errors.len(), 4);
    }

    #[test]
    fn reserves_clipboard_and_shifted_typeahead() {
        for (command, key) in [(true, Key::C), (true, Key::X), (true, Key::V), (false, Key::A)] {
            assert!(is_reserved(&Hotkey {
                cmd: Cmd::Edit,
                key,
                command,
                shift: !command,
                alt: false
            }));
        }
    }
    #[test]
    fn settings_round_trip_through_json() {
        let hotkeys = Hotkeys::default();
        let encoded = serde_json::to_string(&hotkeys).unwrap();
        let decoded: Hotkeys = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.bindings, hotkeys.bindings);
        assert!(decoded.validate().is_ok());
    }
}
