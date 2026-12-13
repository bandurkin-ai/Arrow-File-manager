use std::path::PathBuf;

use egui::Ui;
use serde::{Deserialize, Serialize};

/// Два локальных таб-списка и выбранные вкладки в каждом из них.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Workspace {
    pub tabs: [Vec<PathBuf>; 2],
    pub current: [usize; 2],
    pub active: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct NamedWorkspace {
    pub name: String,
    pub workspace: Workspace,
}

impl Default for NamedWorkspace {
    fn default() -> Self {
        Self {
            name: String::new(),
            workspace: Workspace::default(),
        }
    }
}

/// Сохранённые наборы рабочих областей.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Workspaces {
    pub saved: Vec<NamedWorkspace>,
    pub selected: usize,
    #[serde(skip)]
    pub name: String,
}

pub enum WorkspaceAction {
    Stay,
    Close,
    Open(Workspace),
}

impl Workspaces {
    fn save(&mut self, name: String, workspace: Workspace) {
        if let Some(index) = self.saved.iter().position(|saved| saved.name == name) {
            self.saved[index].workspace = workspace;
            self.selected = index;
        } else {
            self.saved.push(NamedWorkspace { name, workspace });
            self.selected = self.saved.len() - 1;
        }
    }

    fn remove_selected(&mut self) {
        if self.selected < self.saved.len() {
            self.saved.remove(self.selected);
            self.selected = self.selected.min(self.saved.len().saturating_sub(1));
        }
    }

    /// Рисует управление сохранёнными рабочими областями.
    /// Повторное сохранение имени обновляет соответствующий набор.
    pub fn ui(&mut self, ui: &mut Ui, current: impl FnOnce() -> Workspace) -> WorkspaceAction {
        if !self.saved.is_empty() {
            self.selected = self.selected.min(self.saved.len() - 1);
        } else {
            self.selected = 0;
        }

        let selected_name = self
            .saved
            .get(self.selected)
            .map(|saved| saved.name.as_str())
            .unwrap_or("Нет сохранённых");
        egui::ComboBox::from_id_salt("workspace-picker")
            .selected_text(selected_name)
            .show_ui(ui, |ui| {
                for (index, saved) in self.saved.iter().enumerate() {
                    if ui.selectable_value(&mut self.selected, index, &saved.name).clicked() {
                        self.name = saved.name.clone();
                    }
                }
            });

        let mut save = false;
        let mut open = false;
        let mut remove = false;
        let mut close = false;
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.name)
                    .hint_text("Название рабочей области")
                    .desired_width(150.0),
            );
            save = ui
                .add_enabled(
                    !self.name.trim().is_empty(),
                    egui::Button::new(if self.saved.iter().any(|s| s.name == self.name.trim()) {
                        "Перезаписать"
                    } else {
                        "Сохранить"
                    }),
                )
                .clicked();
            let has_selection = self.saved.get(self.selected).is_some();
            open = ui.add_enabled(has_selection, egui::Button::new("Открыть")).clicked();
            remove = ui.add_enabled(has_selection, egui::Button::new("Удалить")).clicked();
            close = ui.button("Закрыть").clicked();
        });

        if save {
            let name = self.name.trim().to_owned();
            self.save(name, current());
        }
        if remove {
            self.remove_selected();
            self.name.clear();
        }
        if open {
            if let Some(saved) = self.saved.get(self.selected) {
                return WorkspaceAction::Open(saved.workspace.clone());
            }
        }
        if close {
            return WorkspaceAction::Close;
        }
        WorkspaceAction::Stay
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_round_trips_with_named_local_tabs() {
        let workspaces = Workspaces {
            saved: vec![NamedWorkspace {
                name: "Projects".into(),
                workspace: Workspace {
                    tabs: [
                        vec![PathBuf::from("/home/me/src"), PathBuf::from("/home/me/docs")],
                        vec![PathBuf::from("/tmp")],
                    ],
                    current: [1, 0],
                    active: 1,
                },
            }],
            selected: 0,
            name: "Projects".into(),
        };

        let encoded = serde_json::to_string(&workspaces).unwrap();
        let decoded: Workspaces = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.saved[0].name, "Projects");
        assert_eq!(decoded.saved[0].workspace, workspaces.saved[0].workspace);
    }

    #[test]
    fn default_workspace_has_two_empty_sides() {
        let workspace = Workspace::default();
        assert!(workspace.tabs.iter().all(Vec::is_empty));
        assert_eq!(workspace.current, [0, 0]);
        assert_eq!(workspace.active, 0);
    }

    #[test]
    fn saving_an_existing_name_replaces_its_snapshot() {
        let mut workspaces = Workspaces::default();
        workspaces.save("Projects".into(), Workspace::default());
        let updated = Workspace {
            tabs: [vec![PathBuf::from("/new")], Vec::new()],
            current: [0, 0],
            active: 0,
        };
        workspaces.save("Projects".into(), updated.clone());
        assert_eq!(workspaces.saved.len(), 1);
        assert_eq!(workspaces.saved[0].workspace, updated);
    }

    #[test]
    fn removing_selection_keeps_the_index_in_range() {
        let mut workspaces = Workspaces::default();
        workspaces.save("One".into(), Workspace::default());
        workspaces.save("Two".into(), Workspace::default());
        workspaces.remove_selected();
        assert_eq!(workspaces.saved.len(), 1);
        assert_eq!(workspaces.selected, 0);
        workspaces.remove_selected();
        assert!(workspaces.saved.is_empty());
        assert_eq!(workspaces.selected, 0);
    }
}
