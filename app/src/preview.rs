//! Быстрый просмотр (Ctrl+Q): содержимое файла под курсором вместо соседней панели.
//! Текст, картинки, сводка по папке, начало двоичного файла. Чтение — в фоновом потоке.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Weak};
use std::time::SystemTime;

use egui::{Align2, CornerRadius, FontId, Rect, RichText, Stroke, Ui};
use strela_core::archive::{self, Archive};
use strela_core::{dir_size, format_size, format_time, DirSize, Entry};

use crate::theme;

/// Пауза перед чтением файла, секунды.
const DEBOUNCE: f64 = 0.12;
/// Сколько текста показываем.
const TEXT_LIMIT: usize = 256 * 1024;
/// Картинки крупнее уменьшаются перед показом.
const IMAGE_SIDE: u32 = 1600;
/// Максимальный объём памяти декодера изображения.
const IMAGE_MEMORY_LIMIT: u64 = 128 * 1024 * 1024;
/// В экономном режиме уменьшаем и миниатюры, и допустимый объём декодирования.
const ECONOMY_IMAGE_SIDE: u32 = 1024;
const ECONOMY_IMAGE_MEMORY_LIMIT: u64 = 32 * 1024 * 1024;

enum Loaded {
    Text {
        text: String,
        truncated: bool,
        encoding: &'static str,
    },
    Image {
        pixels: egui::ColorImage,
        original: [u32; 2],
    },
    Folder(DirSize),
    Binary(String),
    Error(String),
}

enum Content {
    Empty,
    Loading,
    Text {
        text: String,
        truncated: bool,
        encoding: &'static str,
    },
    Image {
        texture: egui::TextureHandle,
        original: [u32; 2],
    },
    Folder(DirSize),
    Binary(String),
    Error(String),
}

/// Что сейчас показано: путь и признаки изменения файла.
type Stamp = (PathBuf, u64, Option<SystemTime>);

pub struct Preview {
    shown: Option<Stamp>,
    shown_archive: Option<Weak<Archive>>,
    content: Content,
    rx: Option<Receiver<Loaded>>,
    cancel: Arc<AtomicBool>,
    /// Файл выбран, но чтение ещё не начато: ждём, пока курсор остановится.
    pending: Option<(Entry, f64)>,
    selected: Option<Entry>,
    worker_tx: Sender<PreviewRequest>,
    economy: bool,
}

enum QueuedPreview {
    Image(PathBuf),
    Archive {
        archive: Arc<Archive>,
        inner: String,
        ext: String,
    },
}

struct PreviewRequest {
    source: QueuedPreview,
    cancel: Arc<AtomicBool>,
    side: u32,
    memory_limit: u64,
    result_tx: Sender<Loaded>,
    ctx: egui::Context,
}

fn newest_queued<T>(rx: &Receiver<T>, mut request: T) -> T {
    loop {
        match rx.try_recv() {
            Ok(newest) => request = newest,
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => return request,
        }
    }
}

fn image_policy(economy: bool) -> (u32, u64) {
    if economy {
        (ECONOMY_IMAGE_SIDE, ECONOMY_IMAGE_MEMORY_LIMIT)
    } else {
        (IMAGE_SIDE, IMAGE_MEMORY_LIMIT)
    }
}

impl Default for Preview {
    fn default() -> Self {
        let (worker_tx, worker_rx) = mpsc::channel::<PreviewRequest>();
        std::thread::spawn(move || {
            while let Ok(request) = worker_rx.recv() {
                // Keep only the latest selection while an extraction or decode finishes.
                let request = newest_queued(&worker_rx, request);
                let loaded = if request.cancel.load(Ordering::Relaxed) {
                    Loaded::Error("отменено".into())
                } else {
                    match request.source {
                        QueuedPreview::Image(path) => {
                            load_image(&path, request.side, request.memory_limit, &request.cancel)
                        }
                        QueuedPreview::Archive { archive, inner, ext } => {
                            match archive::extract_preview(&archive, &inner, request.cancel.clone()) {
                                Ok((_scratch, _)) if request.cancel.load(Ordering::Relaxed) => {
                                    Loaded::Error("отменено".into())
                                }
                                Ok((_scratch, path)) if is_image(&ext) => {
                                    load_image(&path, request.side, request.memory_limit, &request.cancel)
                                }
                                Ok((_scratch, path)) => load(&path, false, &ext, &request.cancel),
                                Err(e) => Loaded::Error(e.to_string()),
                            }
                        }
                    }
                };
                let _ = request.result_tx.send(loaded);
                request.ctx.request_repaint();
            }
        });
        Self {
            shown: None,
            shown_archive: None,
            content: Content::Empty,
            rx: None,
            cancel: Arc::new(AtomicBool::new(false)),
            pending: None,
            selected: None,
            worker_tx,
            economy: false,
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.pending = None;
        self.rx = None;
        // Dropping worker_tx closes the queue. The worker drains it to the newest job,
        // observes the cancellation flag, and exits without starting more decodes.
    }
}

fn is_image(ext: &str) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "ico")
}

/// Декодирует текст: UTF-8 (с BOM и без), UTF-16 с BOM, иначе Windows-1251.
pub fn decode_text(bytes: &[u8]) -> (String, &'static str) {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return (String::from_utf8_lossy(rest).into_owned(), "UTF-8");
    }
    for (bom, name, be) in [([0xFF, 0xFE], "UTF-16 LE", false), ([0xFE, 0xFF], "UTF-16 BE", true)] {
        if let Some(rest) = bytes.strip_prefix(&bom) {
            let units: Vec<u16> = rest
                .chunks_exact(2)
                .map(|c| {
                    if be {
                        u16::from_be_bytes([c[0], c[1]])
                    } else {
                        u16::from_le_bytes([c[0], c[1]])
                    }
                })
                .collect();
            return (String::from_utf16_lossy(&units), name);
        }
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => (s.to_string(), "UTF-8"),
        // Обрезанный посреди символа UTF-8 тоже остаётся UTF-8.
        Err(e) if e.error_len().is_none() => (String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned(), "UTF-8"),
        Err(_) => (bytes.iter().map(|&b| cp1251(b)).collect(), "Windows-1251"),
    }
}

fn cp1251(b: u8) -> char {
    const HIGH: &str = "ЂЃ‚ѓ„…†‡€‰Љ‹ЊЌЋЏђ‘’“”•–—\u{98}™љ›њќћџ\u{A0}ЎўЈ¤Ґ¦§Ё©Є«¬\u{AD}®Ї°±Ііґµ¶·ё№є»јЅѕї";
    match b {
        0..=0x7F => b as char,
        0x80..=0xBF => HIGH.chars().nth((b - 0x80) as usize).unwrap_or('?'),
        _ => char::from_u32(0x0410 + (b - 0xC0) as u32).unwrap_or('?'),
    }
}

/// Двоичный ли это файл: нулевые байты в начале (UTF-16 с BOM — текст).
pub fn looks_binary(head: &[u8]) -> bool {
    !(head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF])) && head.iter().take(4096).any(|&b| b == 0)
}

fn hex_dump(bytes: &[u8]) -> String {
    let mut out = String::new();
    for (i, chunk) in bytes.chunks(16).enumerate() {
        let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02X}")).collect();
        let text: String = chunk
            .iter()
            .map(|&b| if (0x20..0x7F).contains(&b) { b as char } else { '·' })
            .collect();
        out.push_str(&format!("{:06X}  {:<47}  {text}\n", i * 16, hex.join(" ")));
    }
    out
}

fn load(path: &Path, is_dir: bool, ext: &str, cancel: &AtomicBool) -> Loaded {
    if is_dir {
        return match dir_size(path, cancel, |_| {}) {
            Some(s) => Loaded::Folder(s),
            None => Loaded::Error("отменено".into()),
        };
    }
    if is_image(ext) {
        return load_image(path, IMAGE_SIDE, IMAGE_MEMORY_LIMIT, cancel);
    }
    let mut buf = Vec::with_capacity(64 * 1024);
    let read = std::fs::File::open(path).and_then(|f| f.take(TEXT_LIMIT as u64 + 1).read_to_end(&mut buf));
    if let Err(e) = read {
        return Loaded::Error(format!("Не удалось прочитать файл: {e}"));
    }
    if looks_binary(&buf) {
        return Loaded::Binary(hex_dump(&buf[..buf.len().min(512)]));
    }
    let truncated = buf.len() > TEXT_LIMIT;
    buf.truncate(TEXT_LIMIT);
    let (text, encoding) = decode_text(&buf);
    Loaded::Text {
        text,
        truncated,
        encoding,
    }
}

fn load_image(path: &Path, side: u32, memory_limit: u64, cancel: &AtomicBool) -> Loaded {
    if cancel.load(Ordering::Relaxed) {
        return Loaded::Error("отменено".into());
    }
    let decoded = image::ImageReader::open(path)
        .map_err(|e| e.to_string())
        .and_then(|r| r.with_guessed_format().map_err(|e| e.to_string()))
        .and_then(|mut r| {
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(16_384);
            limits.max_image_height = Some(16_384);
            limits.max_alloc = Some(memory_limit);
            r.limits(limits);
            r.decode().map_err(|e| e.to_string())
        });
    match decoded {
        Ok(img) => {
            if cancel.load(Ordering::Relaxed) {
                return Loaded::Error("отменено".into());
            }
            let original = [img.width(), img.height()];
            let img = if img.width() > side || img.height() > side {
                img.thumbnail(side, side)
            } else {
                img
            };
            let rgba = img.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            Loaded::Image {
                pixels: egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()),
                original,
            }
        }
        Err(e) => Loaded::Error(format!("Не удалось открыть картинку: {e}")),
    }
}

impl Preview {
    fn start(&mut self, ctx: &egui::Context, e: &Entry, member: Option<(Arc<Archive>, String)>) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.content = Content::Loading;
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let (path, is_dir, ext) = (e.path.clone(), e.is_dir, e.ext.clone());
        let (cancel, ctx) = (self.cancel.clone(), ctx.clone());
        if member.is_some() || (!is_dir && is_image(&ext)) {
            let (side, memory_limit) = image_policy(self.economy);
            let source = match member {
                Some((archive, inner)) => QueuedPreview::Archive { archive, inner, ext },
                None => QueuedPreview::Image(path),
            };
            let _ = self.worker_tx.send(PreviewRequest {
                source,
                cancel,
                side,
                memory_limit,
                result_tx: tx,
                ctx,
            });
            return;
        }
        std::thread::spawn(move || {
            let loaded = load(&path, is_dir, &ext, &cancel);
            let _ = tx.send(loaded);
            ctx.request_repaint();
        });
    }

    /// Остановить текущую загрузку и освободить текстуру при закрытии просмотра.
    pub fn clear(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.pending = None;
        self.rx = None;
        self.selected = None;
        self.shown = None;
        self.shown_archive = None;
        self.content = Content::Empty;
    }

    pub fn set_economy(&mut self, enabled: bool) {
        if self.economy == enabled {
            return;
        }
        self.economy = enabled;
        if self.selected.as_ref().is_some_and(|e| !e.is_dir && is_image(&e.ext)) {
            self.cancel.store(true, Ordering::Relaxed);
            self.rx = None;
            self.content = Content::Loading;
            self.pending = self.selected.clone().map(|e| (e, f64::NEG_INFINITY));
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Some(loaded) = self.rx.as_ref().and_then(|rx| rx.try_recv().ok()) else {
            return;
        };
        self.rx = None;
        self.content = match loaded {
            Loaded::Text {
                text,
                truncated,
                encoding,
            } => Content::Text {
                text,
                truncated,
                encoding,
            },
            Loaded::Image { pixels, original } => Content::Image {
                texture: ctx.load_texture("preview", pixels, egui::TextureOptions::LINEAR),
                original,
            },
            Loaded::Folder(s) => Content::Folder(s),
            Loaded::Binary(dump) => Content::Binary(dump),
            Loaded::Error(e) => Content::Error(e),
        };
    }

    /// Рисует просмотр файла `entry` в прямоугольнике `rect`.
    /// Возвращает `true`, если нажата кнопка «Редактировать».
    pub fn show(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        entry: Option<&Entry>,
        member: Option<(Arc<Archive>, String)>,
    ) -> bool {
        let entry = entry.filter(|e| e.name != "..");
        let allow_edit = member.is_none();
        let archive = member.as_ref().map(|(archive, _)| Arc::downgrade(archive));
        // Размер папки в отпечаток не входит: панель обновляет его, пока считает.
        let stamp = entry.map(|e| (e.path.clone(), if e.is_dir { 0 } else { e.size }, e.modified));
        let now = ui.input(|i| i.time);
        let same_archive = match (&archive, &self.shown_archive) {
            (Some(new), Some(old)) => Weak::ptr_eq(new, old),
            (None, None) => true,
            _ => false,
        };
        if stamp != self.shown || !same_archive {
            self.selected = entry.cloned();
            self.shown = stamp;
            self.shown_archive = archive;
            self.cancel.store(true, Ordering::Relaxed);
            self.rx = None;
            self.content = if entry.is_some() {
                Content::Loading
            } else {
                Content::Empty
            };
            self.pending = entry.map(|e| (e.clone(), now));
        }
        // Читаем, когда курсор задержался: при быстрой прокрутке не декодируем каждую картинку.
        if let Some((e, since)) = &self.pending {
            if now - since >= DEBOUNCE {
                let e = e.clone();
                self.pending = None;
                self.start(ui.ctx(), &e, member);
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(40));
            }
        }
        self.poll(ui.ctx());

        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("preview"));
        ui.set_clip_rect(rect);
        let mut edit = false;
        egui::Frame::new()
            .fill(theme::surface())
            .stroke(Stroke::new(1.0, theme::border()))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(egui::Margin::same(14))
            .show(&mut ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.spacing_mut().item_spacing.y = 8.0;
                let Some(e) = entry else {
                    self.hint(
                        ui,
                        "Быстрый просмотр",
                        "Выберите файл в соседней панели · Ctrl+Q — закрыть",
                    );
                    return;
                };
                edit = self.header(ui, e, allow_edit);
                ui.separator();
                self.body(ui);
            });
        edit
    }

    fn hint(&self, ui: &mut Ui, title: &str, text: &str) {
        let r = ui.available_rect_before_wrap();
        ui.painter().text(
            r.center() - egui::vec2(0.0, 12.0),
            Align2::CENTER_CENTER,
            title,
            FontId::new(theme::fs(16.0), theme::semibold()),
            theme::text_dim(),
        );
        ui.painter().text(
            r.center() + egui::vec2(0.0, 12.0),
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(theme::fs(12.5)),
            theme::text_faint(),
        );
    }

    /// Шапка просмотра; `true`, если нажата «Редактировать».
    fn header(&self, ui: &mut Ui, e: &Entry, allow_edit: bool) -> bool {
        let mut edit = false;
        ui.horizontal(|ui| {
            let (icon, color) = if e.is_dir {
                (egui_phosphor::regular::FOLDER, theme::folder())
            } else {
                theme::file_icon(&e.ext)
            };
            ui.label(theme::icon(icon).size(theme::fs(22.0)).color(color));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add(
                    egui::Label::new(
                        RichText::new(&e.name)
                            .family(theme::semibold())
                            .size(theme::fs(14.5))
                            .color(theme::text()),
                    )
                    .truncate(),
                );
                let mut facts = Vec::new();
                match &self.content {
                    Content::Folder(s) => {
                        facts.push(format_size(s.bytes));
                        facts.push(format!("файлов: {} · папок: {}", s.files, s.dirs));
                    }
                    _ if e.is_dir => facts.push("Папка".into()),
                    _ => facts.push(format_size(e.size)),
                }
                if let Content::Image { original, .. } = &self.content {
                    facts.push(format!("{}×{}", original[0], original[1]));
                }
                if let Content::Text { encoding, .. } = &self.content {
                    facts.push((*encoding).into());
                }
                facts.push(format_time(e.modified));
                ui.label(
                    RichText::new(facts.join("  ·  "))
                        .size(theme::fs(12.0))
                        .color(theme::text_dim()),
                );
            });
            if allow_edit && matches!(self.content, Content::Text { .. }) {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let job = theme::icon_job(
                        egui_phosphor::regular::PENCIL_LINE,
                        "Редактировать",
                        theme::fs(12.5),
                        theme::accent(),
                        theme::text(),
                    );
                    if ui
                        .add(
                            egui::Button::new(job)
                                .fill(theme::surface_2())
                                .min_size(egui::vec2(0.0, 28.0)),
                        )
                        .on_hover_text("Открыть в редакторе (F4)")
                        .clicked()
                    {
                        edit = true;
                    }
                });
            }
        });
        edit
    }

    fn body(&self, ui: &mut Ui) {
        let mono = |ui: &mut Ui, text: &str| {
            egui::ScrollArea::both()
                .id_salt("preview-text")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(text)
                                .monospace()
                                .size(theme::fs(12.5))
                                .color(theme::text()),
                        )
                        .wrap_mode(egui::TextWrapMode::Extend)
                        .selectable(true),
                    );
                });
        };
        match &self.content {
            Content::Empty => {}
            Content::Loading => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(theme::fs(14.0)));
                    ui.label(RichText::new("Читаю…").color(theme::text_dim()));
                });
            }
            Content::Text { text, truncated, .. } => {
                if *truncated {
                    ui.label(
                        RichText::new(format!(
                            "Показано начало файла — первые {}",
                            format_size(TEXT_LIMIT as u64)
                        ))
                        .size(theme::fs(12.0))
                        .color(theme::mark()),
                    );
                }
                if text.is_empty() {
                    self.hint(ui, "Пустой файл", "В нём нет ни одного байта текста");
                } else {
                    mono(ui, text);
                }
            }
            Content::Binary(dump) => {
                ui.label(
                    RichText::new("Двоичный файл — показаны первые байты")
                        .size(theme::fs(12.0))
                        .color(theme::text_dim()),
                );
                mono(ui, dump);
            }
            Content::Image { texture, .. } => {
                let avail = ui.available_size();
                let size = texture.resolution_vec2();
                let scale = (avail.x / size.x).min(avail.y / size.y).min(1.0);
                let (rect, _) = ui.allocate_exact_size(avail, egui::Sense::hover());
                let img = Rect::from_center_size(rect.center(), size * scale);
                egui::Image::new(texture).corner_radius(6).paint_at(ui, img);
            }
            Content::Folder(s) => {
                self.hint(
                    ui,
                    &format_size(s.bytes),
                    &format!("Файлов: {} · вложенных папок: {}", s.files, s.dirs),
                );
            }
            Content::Error(e) => {
                ui.label(theme::icon_job(
                    egui_phosphor::regular::WARNING,
                    e,
                    13.5,
                    theme::danger(),
                    theme::danger(),
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image_entry() -> Entry {
        Entry {
            name: "photo.png".into(),
            path: PathBuf::from("photo.png"),
            is_dir: false,
            size: 1,
            modified: None,
            hidden: false,
            ext: "png".into(),
        }
    }

    #[test]
    fn decodes_utf8_and_windows_1251() {
        assert_eq!(decode_text("Привет".as_bytes()), ("Привет".to_string(), "UTF-8"));
        let cp = [0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2, 0x2C, 0x20, 0xA8, 0xE6, 0x21];
        assert_eq!(decode_text(&cp), ("Привет, Ёж!".to_string(), "Windows-1251"));
    }

    #[test]
    fn decodes_utf16_with_bom() {
        let bytes: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("Да".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(decode_text(&bytes).0, "Да");
        assert!(!looks_binary(&bytes), "UTF-16 содержит нули, но это текст");
    }

    #[test]
    fn utf8_cut_in_the_middle_of_a_character_stays_utf8() {
        let bytes = "Привет".as_bytes();
        assert_eq!(decode_text(&bytes[..bytes.len() - 1]), ("Приве".to_string(), "UTF-8"));
    }

    #[test]
    fn zero_bytes_mean_binary() {
        assert!(looks_binary(&[0x4D, 0x5A, 0x00, 0x03]));
        assert!(!looks_binary(b"plain text"));
    }

    #[test]
    fn image_worker_keeps_only_the_latest_queued_request() {
        let (tx, rx) = mpsc::channel();
        tx.send("first").unwrap();
        tx.send("second").unwrap();
        tx.send("latest").unwrap();
        assert_eq!(newest_queued(&rx, "active"), "latest");
    }

    #[test]
    fn archive_member_is_read_on_the_preview_worker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("message.txt");
        std::fs::write(&path, "inside the archive").unwrap();
        let zip = dir.path().join("test.zip");
        archive::pack_blocking(&[path], &zip, archive::Level::Fast).unwrap();
        let archive = Arc::new(Archive::open(&zip).unwrap());
        let entry = Entry {
            path: zip.join("message.txt"),
            name: "message.txt".into(),
            ext: "txt".into(),
            is_dir: false,
            size: 18,
            modified: None,
            hidden: false,
        };
        let mut preview = Preview::default();
        preview.start(&egui::Context::default(), &entry, Some((archive, entry.name.clone())));
        let loaded = preview
            .rx
            .take()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(matches!(loaded, Loaded::Text { text, .. } if text == "inside the archive"));
    }

    #[test]
    fn economy_mode_uses_smaller_images_and_refreshes_the_selected_image() {
        let mut preview = Preview::default();
        preview.selected = Some(image_entry());
        assert_eq!(image_policy(false), (1600, 128 * 1024 * 1024));
        assert_eq!(image_policy(true), (1024, 32 * 1024 * 1024));

        preview.set_economy(true);
        assert!(preview.economy);
        assert!(matches!(preview.content, Content::Loading));
        assert!(preview.pending.is_some());
        assert!(preview.cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn dropping_preview_cancels_its_outstanding_request() {
        let mut preview = Preview::default();
        let cancel = preview.cancel.clone();
        preview.pending = Some((image_entry(), 0.0));
        drop(preview);
        assert!(cancel.load(Ordering::Relaxed));
    }
}
