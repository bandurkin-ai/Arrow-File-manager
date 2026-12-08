//! Тёмная тема в духе Windows 11 и шрифты.

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Margin, Shadow, Stroke};
use std::sync::Arc;

pub const BG: Color32 = Color32::from_rgb(0x17, 0x18, 0x1C);
pub const SURFACE: Color32 = Color32::from_rgb(0x1F, 0x20, 0x25);
pub const SURFACE_2: Color32 = Color32::from_rgb(0x27, 0x29, 0x2F);
pub const SURFACE_3: Color32 = Color32::from_rgb(0x30, 0x32, 0x39);
pub const BORDER: Color32 = Color32::from_rgb(0x33, 0x35, 0x3D);
pub const TEXT: Color32 = Color32::from_rgb(0xE8, 0xE9, 0xED);
pub const TEXT_DIM: Color32 = Color32::from_rgb(0x8E, 0x92, 0x9C);
pub const TEXT_FAINT: Color32 = Color32::from_rgb(0x62, 0x66, 0x70);
pub const ACCENT: Color32 = Color32::from_rgb(0x4C, 0x8D, 0xFF);
pub const MARK: Color32 = Color32::from_rgb(0xF5, 0xB8, 0x41);
pub const DANGER: Color32 = Color32::from_rgb(0xFF, 0x6B, 0x6B);
pub const SUCCESS: Color32 = Color32::from_rgb(0x5F, 0xD0, 0x8A);
pub const FOLDER: Color32 = Color32::from_rgb(0xF2, 0xC1, 0x4E);

pub const ROW_H: f32 = 26.0;

pub fn fill_family() -> FontFamily {
    FontFamily::Name("phosphor-fill".into())
}

/// Только шрифт иконок: системные шрифты (Inter, Segoe) имеют свои глифы
/// в той же «частной» области Юникода и перебивают иконки.
pub fn icons() -> FontFamily {
    FontFamily::Name("icons".into())
}

pub fn icon(icon: &str) -> egui::RichText {
    egui::RichText::new(icon).family(icons())
}

/// Иконка + текст одной строкой с разными шрифтами.
pub fn icon_job(icon: &str, text: &str, size: f32, icon_color: Color32, text_color: Color32) -> egui::text::LayoutJob {
    let mut j = egui::text::LayoutJob::default();
    j.append(
        icon,
        0.0,
        egui::TextFormat {
            font_id: egui::FontId::new(size + 1.5, icons()),
            color: icon_color,
            valign: egui::Align::Center,
            ..Default::default()
        },
    );
    j.append(
        text,
        8.0,
        egui::TextFormat {
            font_id: egui::FontId::proportional(size),
            color: text_color,
            valign: egui::Align::Center,
            ..Default::default()
        },
    );
    j
}

pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

fn read_font(candidates: &[&str]) -> Option<Vec<u8>> {
    candidates.iter().find_map(|p| std::fs::read(p).ok())
}

pub fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    #[cfg(windows)]
    let (ui, ui_semi, mono) = {
        let dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
        let f = |n: &str| format!("{dir}\\Fonts\\{n}");
        (
            read_font(&[&f("segoeui.ttf")]),
            read_font(&[&f("seguisb.ttf"), &f("segoeuib.ttf")]),
            read_font(&[&f("CascadiaMono.ttf"), &f("consola.ttf")]),
        )
    };
    #[cfg(not(windows))]
    let (ui, ui_semi, mono) = (
        read_font(&[
            "/usr/share/fonts/opentype/inter/Inter-Regular.otf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ]),
        read_font(&[
            "/usr/share/fonts/opentype/inter/Inter-SemiBold.otf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        ]),
        read_font(&["/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"]),
    );

    if let Some(bytes) = ui {
        fonts
            .font_data
            .insert("ui".into(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "ui".into());
    }
    if let Some(bytes) = mono {
        fonts
            .font_data
            .insert("mono".into(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "mono".into());
    }
    let mut semi_list = Vec::new();
    if let Some(bytes) = ui_semi {
        fonts
            .font_data
            .insert("ui-semi".into(), Arc::new(FontData::from_owned(bytes)));
        semi_list.push("ui-semi".to_string());
    }
    semi_list.extend(fonts.families[&FontFamily::Proportional].iter().cloned());
    fonts.families.insert(semibold(), semi_list);

    fonts
        .font_data
        .insert("phosphor".into(), Arc::new(egui_phosphor::Variant::Regular.font_data()));
    fonts.font_data.insert(
        "phosphor-fill".into(),
        Arc::new(egui_phosphor::Variant::Fill.font_data()),
    );
    fonts.families.insert(icons(), vec!["phosphor".into()]);
    fonts.families.insert(fill_family(), vec!["phosphor-fill".into()]);
    ctx.set_fonts(fonts);
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        use egui::{FontId, TextStyle};
        style.text_styles = [
            (TextStyle::Small, FontId::new(11.5, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(13.5, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(13.5, FontFamily::Proportional)),
            (TextStyle::Heading, FontId::new(18.0, semibold())),
            (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
        ]
        .into();

        let s = &mut style.spacing;
        s.item_spacing = egui::vec2(8.0, 6.0);
        s.button_padding = egui::vec2(10.0, 5.0);
        s.interact_size.y = 28.0;
        s.window_margin = Margin::same(16);
        s.menu_margin = Margin::same(6);
        s.scroll.bar_width = 8.0;
        s.scroll.floating = true;

        let v = &mut style.visuals;
        v.dark_mode = true;
        v.override_text_color = None;
        v.panel_fill = BG;
        v.window_fill = SURFACE;
        v.window_stroke = Stroke::new(1.0, BORDER);
        v.window_corner_radius = CornerRadius::same(12);
        v.menu_corner_radius = CornerRadius::same(10);
        v.window_shadow = Shadow {
            offset: [0, 12],
            blur: 40,
            spread: 0,
            color: Color32::from_black_alpha(140),
        };
        v.popup_shadow = Shadow {
            offset: [0, 6],
            blur: 20,
            spread: 0,
            color: Color32::from_black_alpha(120),
        };
        v.extreme_bg_color = Color32::from_rgb(0x12, 0x13, 0x16);
        v.text_edit_bg_color = Some(Color32::from_rgb(0x13, 0x14, 0x18));
        v.faint_bg_color = SURFACE_2;
        v.hyperlink_color = ACCENT;
        v.warn_fg_color = MARK;
        v.error_fg_color = DANGER;
        v.selection.bg_fill = Color32::from_rgb(0x2B, 0x4F, 0x91);
        v.selection.stroke = Stroke::new(1.0, ACCENT);

        let r = CornerRadius::same(7);
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = SURFACE;
        w.noninteractive.weak_bg_fill = SURFACE;
        w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        w.noninteractive.corner_radius = r;

        w.inactive.bg_fill = SURFACE_2;
        w.inactive.weak_bg_fill = SURFACE_2;
        w.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(0x38, 0x3A, 0x42));
        w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
        w.inactive.corner_radius = r;

        w.hovered.bg_fill = SURFACE_3;
        w.hovered.weak_bg_fill = SURFACE_3;
        w.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(0x48, 0x4B, 0x55));
        w.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        w.hovered.corner_radius = r;
        w.hovered.expansion = 0.0;

        w.active.bg_fill = Color32::from_rgb(0x3A, 0x3D, 0x46);
        w.active.weak_bg_fill = Color32::from_rgb(0x3A, 0x3D, 0x46);
        w.active.bg_stroke = Stroke::new(1.0, ACCENT);
        w.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        w.active.corner_radius = r;
        w.active.expansion = 0.0;

        w.open = w.active;
    });
}

/// Иконка и её цвет по типу файла.
pub fn file_icon(ext: &str) -> (&'static str, Color32) {
    use egui_phosphor::regular as i;
    match ext {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "svg" | "ico" | "tif" | "tiff" | "heic" | "avif" | "raw"
        | "psd" => (i::FILE_IMAGE, Color32::from_rgb(0x5B, 0xC0, 0xEB)),
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "flv" | "m4v" => {
            (i::FILE_VIDEO, Color32::from_rgb(0xC7, 0x7D, 0xFF))
        }
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "wma" | "opus" => {
            (i::FILE_AUDIO, Color32::from_rgb(0xFF, 0x7A, 0xB6))
        }
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "zst" | "cab" | "iso" => {
            (i::FILE_ZIP, Color32::from_rgb(0xF4, 0xA2, 0x61))
        }
        "rs" | "js" | "ts" | "tsx" | "jsx" | "py" | "c" | "cpp" | "h" | "hpp" | "cs" | "go" | "java" | "kt"
        | "swift" | "rb" | "php" | "lua" | "sh" | "ps1" | "bat" | "cmd" | "html" | "css" | "scss" | "vue" | "sql" => {
            (i::FILE_CODE, Color32::from_rgb(0x7B, 0xD8, 0x8F))
        }
        "json" | "toml" | "yaml" | "yml" | "xml" | "ini" | "cfg" | "conf" | "lock" | "env" => {
            (i::FILE_CODE, Color32::from_rgb(0xA0, 0xC4, 0x7E))
        }
        "pdf" => (i::FILE_PDF, Color32::from_rgb(0xFF, 0x6B, 0x6B)),
        "doc" | "docx" | "odt" | "rtf" => (i::FILE_DOC, Color32::from_rgb(0x4C, 0x8D, 0xFF)),
        "xls" | "xlsx" | "ods" | "csv" => (i::FILE_XLS, Color32::from_rgb(0x3D, 0xBE, 0x7A)),
        "ppt" | "pptx" | "odp" => (i::FILE_PPT, Color32::from_rgb(0xFF, 0x8C, 0x5A)),
        "txt" | "md" | "log" | "nfo" => (i::FILE_TEXT, Color32::from_rgb(0xB8, 0xBC, 0xC6)),
        "exe" | "msi" | "dll" | "sys" | "appx" | "msix" => (i::APP_WINDOW, Color32::from_rgb(0x9A, 0xA5, 0xB1)),
        "lnk" | "url" => (i::ARROW_SQUARE_OUT, Color32::from_rgb(0x9A, 0xA5, 0xB1)),
        _ => (i::FILE, TEXT_DIM),
    }
}
