//! Read-only duplicate file finder.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use egui::{RichText, Ui};
use egui_phosphor::regular as ic;
use strela_core::duplicates::{self, ScanProgress, ScanReport};

use crate::theme;

pub struct DuplicateDialog {
    root: PathBuf,
    cancel: Arc<AtomicBool>,
    progress_rx: Receiver<ScanProgress>,
    result_rx: Receiver<ScanReport>,
    progress: ScanProgress,
    report: Option<ScanReport>,
    copied: bool,
    open_group: Option<usize>,
}

impl DuplicateDialog {
    pub fn new(root: PathBuf, ctx: &egui::Context) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let repaint = ctx.clone();
        let (progress_tx, progress_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let worker_root = root.clone();
        thread::spawn(move || {
            let mut last_update = Instant::now() - Duration::from_secs(1);
            let report = duplicates::scan(&worker_root, &worker_cancel, |p| {
                if last_update.elapsed() >= Duration::from_millis(150) {
                    let _ = progress_tx.send(p);
                    repaint.request_repaint();
                    last_update = Instant::now();
                }
            });
            let _ = progress_tx.send(ScanProgress {
                files: report.files,
                bytes: report.bytes,
                skipped: report.skipped,
                current: None,
            });
            let _ = result_tx.send(report);
            repaint.request_repaint();
        });
        Self {
            root,
            cancel,
            progress_rx,
            result_rx,
            progress: ScanProgress::default(),
            report: None,
            copied: false,
            open_group: None,
        }
    }

    /// Renders the scan and duplicate paths. Returns true when the dialog should close.
    pub fn ui(&mut self, ui: &mut Ui) -> bool {
        self.poll();
        let mut close = false;
        crate::app::heading_pub(ui, ic::MAGNIFYING_GLASS, "Поиск дубликатов", theme::accent());
        ui.label(RichText::new(format!("Папка: {}", self.root.display())).color(theme::text_dim()));
        if let Some(report) = &self.report {
            let status = if report.cancelled {
                "Сканирование остановлено"
            } else {
                "Сканирование завершено"
            };
            ui.label(RichText::new(status).color(if report.cancelled {
                theme::text_dim()
            } else {
                theme::accent()
            }));
            ui.label(format!(
                "Файлов: {} · прочитано: {} · пропущено: {} · групп: {}",
                report.files,
                strela_core::format_size(report.bytes),
                report.skipped,
                report.groups.len()
            ));
            if !report.groups.is_empty() {
                ui.horizontal(|ui| {
                    if ui.button("Скопировать отчёт").clicked() {
                        ui.ctx().copy_text(copy_report(report));
                        self.copied = true;
                    }
                    if self.copied {
                        ui.label(RichText::new("Скопировано").color(theme::text_dim()));
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .id_salt("duplicate-groups")
                    .max_height(300.0)
                    .show_rows(ui, 28.0, report.groups.len(), |ui, rows| {
                        for index in rows {
                            let group = &report.groups[index];
                            let selected = self.open_group == Some(index);
                            let label = format!(
                                "Файлов {} · по {} · объём повторов {}",
                                group.paths.len(),
                                strela_core::format_size(group.size),
                                strela_core::format_size(
                                    group.size.saturating_mul(group.paths.len().saturating_sub(1) as u64)
                                ),
                            );
                            if ui.selectable_label(selected, label).clicked() {
                                self.open_group = if selected { None } else { Some(index) };
                            }
                        }
                    });
                if let Some(index) = self.open_group.filter(|index| *index < report.groups.len()) {
                    let group = &report.groups[index];
                    ui.separator();
                    ui.label(RichText::new("Пути файлов").color(theme::text_dim()));
                    egui::ScrollArea::vertical()
                        .id_salt(("duplicate-paths", index))
                        .max_height(180.0)
                        .show_rows(ui, 22.0, group.paths.len(), |ui, rows| {
                            for row in rows {
                                let path = &group.paths[row];
                                ui.add_sized(
                                    [ui.available_width(), 22.0],
                                    egui::Label::new(path.display().to_string()).truncate(),
                                )
                                .on_hover_text(path.display().to_string());
                            }
                        });
                }
            } else if !report.cancelled {
                ui.label(RichText::new("Одинаковых файлов не найдено").color(theme::text_dim()));
            }
        } else {
            ui.ctx().request_repaint_after(Duration::from_millis(120));
            ui.label(format!(
                "Проверено файлов: {} · прочитано: {} · пропущено: {}",
                self.progress.files,
                strela_core::format_size(self.progress.bytes),
                self.progress.skipped,
            ));
            if let Some(path) = &self.progress.current {
                ui.add(egui::Label::new(path.display().to_string()).truncate())
                    .on_hover_text(path.display().to_string());
            }
        }
        theme::right_row(ui, |ui| {
            if self.report.is_none() {
                if ui.button("Остановить").clicked() {
                    self.cancel.store(true, Ordering::Relaxed);
                }
            } else if ui.button("Закрыть").clicked() {
                close = true;
            }
        });
        if close {
            self.cancel.store(true, Ordering::Relaxed);
        }
        close
    }

    fn poll(&mut self) {
        while let Ok(p) = self.progress_rx.try_recv() {
            self.progress = p;
        }
        match self.result_rx.try_recv() {
            Ok(report) => self.report = Some(report),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => {}
        }
    }
}

impl Drop for DuplicateDialog {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn copy_report(report: &ScanReport) -> String {
    let mut text = format!(
        "Поиск дубликатов. Файлов {}, прочитано байт {}, пропущено {}, групп {}\n",
        report.files,
        report.bytes,
        report.skipped,
        report.groups.len()
    );
    for group in &report.groups {
        text.push_str(&format!("\nРазмер каждого файла в байтах — {}\n", group.size));
        for path in &group.paths {
            text.push_str(&format!("{}\n", path.display()));
        }
    }
    text
}
