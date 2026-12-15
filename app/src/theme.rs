//! Тёмная и светлая темы в духе Windows 11, шрифты.

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Margin, Shadow, Stroke};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

/// Цвета интерфейса для одной темы.
pub struct Palette {
    pub bg: Color32,
    pub surface: Color32,
    pub surface_2: Color32,
    pub surface_3: Color32,
    pub border: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub text_faint: Color32,
    pub accent: Color32,
    pub mark: Color32,
    pub danger: Color32,
    pub success: Color32,
    pub folder: Color32,
    pub cursor_bg: Color32,
    pub cursor_idle: Color32,
    pub mark_bg: Color32,
    pub input_bg: Color32,
    pub select_bg: Color32,
    /// Подсветка синтаксиса в редакторе.
    pub syn_comment: Color32,
    pub syn_string: Color32,
    pub syn_number: Color32,
    pub syn_keyword: Color32,
    pub syn_type: Color32,
    pub syn_tag: Color32,
    pub syn_key: Color32,
}

const DARK: Palette = Palette {
    bg: Color32::from_rgb(0x17, 0x18, 0x1C),
    surface: Color32::from_rgb(0x1F, 0x20, 0x25),
    surface_2: Color32::from_rgb(0x27, 0x29, 0x2F),
    surface_3: Color32::from_rgb(0x30, 0x32, 0x39),
    border: Color32::from_rgb(0x33, 0x35, 0x3D),
    text: Color32::from_rgb(0xE8, 0xE9, 0xED),
    text_dim: Color32::from_rgb(0x8E, 0x92, 0x9C),
    text_faint: Color32::from_rgb(0x62, 0x66, 0x70),
    accent: Color32::from_rgb(0x4C, 0x8D, 0xFF),
    mark: Color32::from_rgb(0xF5, 0xB8, 0x41),
    danger: Color32::from_rgb(0xFF, 0x6B, 0x6B),
    success: Color32::from_rgb(0x5F, 0xD0, 0x8A),
    folder: Color32::from_rgb(0xF2, 0xC1, 0x4E),
    cursor_bg: Color32::from_rgb(0x24, 0x3B, 0x66),
    cursor_idle: Color32::from_rgb(0x3C, 0x45, 0x58),
    mark_bg: Color32::from_rgb(0x35, 0x2E, 0x22),
    input_bg: Color32::from_rgb(0x13, 0x14, 0x18),
    select_bg: Color32::from_rgb(0x2B, 0x4F, 0x91),
    syn_comment: Color32::from_rgb(0x6A, 0x99, 0x55),
    syn_string: Color32::from_rgb(0xCE, 0x91, 0x78),
    syn_number: Color32::from_rgb(0xB5, 0xCE, 0xA8),
    syn_keyword: Color32::from_rgb(0x56, 0x9C, 0xD6),
    syn_type: Color32::from_rgb(0x4E, 0xC9, 0xB0),
    syn_tag: Color32::from_rgb(0xC5, 0x86, 0xC0),
    syn_key: Color32::from_rgb(0x9C, 0xDC, 0xFE),
};

const LIGHT: Palette = Palette {
    bg: Color32::from_rgb(0xF1, 0xF5, 0xFA),
    surface: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    surface_2: Color32::from_rgb(0xF0, 0xF5, 0xFC),
    surface_3: Color32::from_rgb(0xDF, 0xE9, 0xF8),
    border: Color32::from_rgb(0xDC, 0xE3, 0xED),
    text: Color32::from_rgb(0x1C, 0x2A, 0x40),
    text_dim: Color32::from_rgb(0x56, 0x66, 0x7B),
    text_faint: Color32::from_rgb(0x67, 0x77, 0x8D),
    accent: Color32::from_rgb(0x28, 0x5B, 0xDB),
    mark: Color32::from_rgb(0xB0, 0x6A, 0x00),
    danger: Color32::from_rgb(0xD6, 0x33, 0x33),
    success: Color32::from_rgb(0x1C, 0x96, 0x55),
    folder: Color32::from_rgb(0x59, 0x96, 0xF7),
    cursor_bg: Color32::from_rgb(0xE5, 0xEF, 0xFF),
    cursor_idle: Color32::from_rgb(0xB3, 0xC6, 0xE6),
    mark_bg: Color32::from_rgb(0xFD, 0xF1, 0xD8),
    input_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    select_bg: Color32::from_rgb(0xB7, 0xD0, 0xFF),
    syn_comment: Color32::from_rgb(0x5A, 0x80, 0x3C),
    syn_string: Color32::from_rgb(0xA3, 0x48, 0x1F),
    syn_number: Color32::from_rgb(0x09, 0x86, 0x58),
    syn_keyword: Color32::from_rgb(0x0B, 0x5B, 0xD3),
    syn_type: Color32::from_rgb(0x1F, 0x7A, 0x8C),
    syn_tag: Color32::from_rgb(0x9B, 0x2F, 0x9B),
    syn_key: Color32::from_rgb(0x1D, 0x6F, 0xA5),
};

static IS_DARK: AtomicBool = AtomicBool::new(true);

pub fn is_dark() -> bool {
    IS_DARK.load(Ordering::Relaxed)
}

/// Палитра текущей темы.
pub fn pal() -> &'static Palette {
    if is_dark() {
        &DARK
    } else {
        &LIGHT
    }
}

pub fn bg() -> Color32 {
    pal().bg
}
pub fn surface() -> Color32 {
    pal().surface
}
pub fn surface_2() -> Color32 {
    pal().surface_2
}
pub fn surface_3() -> Color32 {
    pal().surface_3
}
pub fn border() -> Color32 {
    pal().border
}
pub fn text() -> Color32 {
    pal().text
}
pub fn text_dim() -> Color32 {
    pal().text_dim
}
pub fn text_faint() -> Color32 {
    pal().text_faint
}
pub fn accent() -> Color32 {
    pal().accent
}
pub fn mark() -> Color32 {
    pal().mark
}
pub fn danger() -> Color32 {
    pal().danger
}
pub fn success() -> Color32 {
    pal().success
}
pub fn folder() -> Color32 {
    pal().folder
}
pub fn cursor_bg() -> Color32 {
    pal().cursor_bg
}
pub fn cursor_idle() -> Color32 {
    pal().cursor_idle
}
pub fn mark_bg() -> Color32 {
    pal().mark_bg
}
pub fn syntax_comment() -> Color32 {
    pal().syn_comment
}
pub fn syntax_string() -> Color32 {
    pal().syn_string
}
pub fn syntax_number() -> Color32 {
    pal().syn_number
}
pub fn syntax_keyword() -> Color32 {
    pal().syn_keyword
}
pub fn syntax_type() -> Color32 {
    pal().syn_type
}
pub fn syntax_tag() -> Color32 {
    pal().syn_tag
}
pub fn syntax_key() -> Color32 {
    pal().syn_key
}

/// Какую тему выбрал пользователь.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    System,
}

impl ThemeMode {
    pub fn next(self) -> Self {
        match self {
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::System,
            ThemeMode::System => ThemeMode::Dark,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            ThemeMode::Dark => "тёмная",
            ThemeMode::Light => "светлая",
            ThemeMode::System => "как в Windows",
        }
    }
}

pub fn set_mode(ctx: &egui::Context, mode: ThemeMode) {
    ctx.set_theme(match mode {
        ThemeMode::Dark => egui::ThemePreference::Dark,
        ThemeMode::Light => egui::ThemePreference::Light,
        ThemeMode::System => egui::ThemePreference::System,
    });
    sync(ctx);
}

/// Вызывается каждый кадр: палитра следует за действующей темой egui (в т. ч. системной).
pub fn sync(ctx: &egui::Context) {
    IS_DARK.store(ctx.theme() == egui::Theme::Dark, Ordering::Relaxed);
}

/// Плотность списков: высота строки при обычном шрифте — 22 / 26 / 32 пикселя.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Density {
    Compact,
    #[default]
    Normal,
    Roomy,
}

impl Density {
    pub const ALL: [Density; 3] = [Density::Compact, Density::Normal, Density::Roomy];

    pub fn title(self) -> &'static str {
        match self {
            Density::Compact => "Компактная",
            Density::Normal => "Обычная",
            Density::Roomy => "Просторная",
        }
    }

    /// Запас над высотой текста (13,5 пикселя при обычном шрифте).
    fn pad(self) -> f32 {
        match self {
            Density::Compact => 8.5,
            Density::Normal => 12.5,
            Density::Roomy => 18.5,
        }
    }

    fn index(self) -> u32 {
        match self {
            Density::Compact => 0,
            Density::Normal => 1,
            Density::Roomy => 2,
        }
    }
}

pub const FONT_MIN: f32 = 0.8;
pub const FONT_MAX: f32 = 1.6;

/// Размер шрифта и плотность: общие для всех окон, меняются в «Внешнем виде».
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct View {
    /// Множитель размера шрифта (1,0 = 13,5 пикселя).
    pub font: f32,
    pub density: Density,
    pub compact: bool,
}

/// Настройки, которые можно примерить и отменить в окне «Внешний вид».
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Appearance {
    pub zoom: f32,
    pub view: View,
    pub mode: ThemeMode,
    pub show_type: bool,
}

impl Appearance {
    pub fn balance(zoom: f32, font: f32) -> Self {
        Self {
            zoom,
            view: View {
                font,
                density: Density::Roomy,
                compact: false,
            },
            mode: ThemeMode::Light,
            show_type: false,
        }
    }
}

impl Default for View {
    fn default() -> Self {
        Self {
            font: 1.0,
            density: Density::Normal,
            compact: false,
        }
    }
}

impl View {
    /// Приводит значения из файла настроек к допустимым.
    pub fn sane(mut self) -> Self {
        self.font = if self.font.is_finite() {
            self.font.clamp(FONT_MIN, FONT_MAX)
        } else {
            1.0
        };
        self
    }
}

static FONT_SCALE: AtomicU32 = AtomicU32::new(0x3F80_0000); // 1.0
static DENSITY: AtomicU32 = AtomicU32::new(1);

fn font_scale() -> f32 {
    f32::from_bits(FONT_SCALE.load(Ordering::Relaxed))
}

fn density() -> Density {
    match DENSITY.load(Ordering::Relaxed) {
        0 => Density::Compact,
        2 => Density::Roomy,
        _ => Density::Normal,
    }
}

/// Размер шрифта с учётом настройки.
pub fn fs(base: f32) -> f32 {
    base * font_scale()
}

/// Высота строки списка.
pub fn row_h() -> f32 {
    13.5 * font_scale() + density().pad()
}

/// Применяет размер шрифта и плотность ко всем окнам.
pub fn set_view(ctx: &egui::Context, v: View) {
    let v = v.sane();
    FONT_SCALE.store(v.font.to_bits(), Ordering::Relaxed);
    DENSITY.store(v.density.index(), Ordering::Relaxed);
    apply(ctx);
}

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
/// Ряд кнопок, прижатый вправо, высотой ровно в кнопку.
///
/// Голый `with_layout(right_to_left(Center))` в вертикальном окне забирает всю
/// оставшуюся высоту и центрирует кнопки по ней: диалог раздувается до прошлого
/// размера и дрожит. Здесь высота ряда задана явно.
pub fn right_row<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let h = ui.spacing().interact_size.y.max(32.0);
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), h),
        egui::Layout::right_to_left(egui::Align::Center),
        add,
    )
    .inner
}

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
    for (theme, p) in [(egui::Theme::Dark, &DARK), (egui::Theme::Light, &LIGHT)] {
        let dark = theme == egui::Theme::Dark;
        ctx.style_mut_of(theme, |style| style_for(style, p, dark));
    }
}

fn style_for(style: &mut egui::Style, p: &Palette, dark: bool) {
    {
        use egui::{FontId, TextStyle};
        style.text_styles = [
            (TextStyle::Small, FontId::new(fs(11.5), FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(fs(13.5), FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(fs(13.5), FontFamily::Proportional)),
            (TextStyle::Heading, FontId::new(fs(18.0), semibold())),
            (TextStyle::Monospace, FontId::new(fs(13.0), FontFamily::Monospace)),
        ]
        .into();

        let s = &mut style.spacing;
        s.item_spacing = egui::vec2(8.0, 6.0);
        s.button_padding = egui::vec2(10.0, 5.0);
        s.interact_size.y = (28.0 * font_scale().max(1.0)).round();
        s.window_margin = Margin::same(16);
        s.menu_margin = Margin::same(6);
        s.scroll.bar_width = 8.0;
        s.scroll.floating = true;

        let v = &mut style.visuals;
        v.dark_mode = dark;
        v.override_text_color = None;
        v.panel_fill = p.bg;
        v.window_fill = p.surface;
        v.window_stroke = Stroke::new(1.0, p.border);
        v.window_corner_radius = CornerRadius::same(12);
        v.menu_corner_radius = CornerRadius::same(10);
        v.window_shadow = Shadow {
            offset: [0, 12],
            blur: 40,
            spread: 0,
            color: Color32::from_black_alpha(if dark { 140 } else { 50 }),
        };
        v.popup_shadow = Shadow {
            offset: [0, 6],
            blur: 20,
            spread: 0,
            color: Color32::from_black_alpha(if dark { 120 } else { 40 }),
        };
        v.extreme_bg_color = p.input_bg;
        v.text_edit_bg_color = Some(p.input_bg);
        v.faint_bg_color = p.surface_2;
        v.hyperlink_color = p.accent;
        v.warn_fg_color = p.mark;
        v.error_fg_color = p.danger;
        v.selection.bg_fill = p.select_bg;
        v.selection.stroke = Stroke::new(1.0, p.accent);

        let r = CornerRadius::same(7);
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = p.surface;
        w.noninteractive.weak_bg_fill = p.surface;
        w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
        w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
        w.noninteractive.corner_radius = r;

        w.inactive.bg_fill = p.surface_2;
        w.inactive.weak_bg_fill = p.surface_2;
        w.inactive.bg_stroke = Stroke::new(1.0, p.border);
        w.inactive.fg_stroke = Stroke::new(1.0, p.text);
        w.inactive.corner_radius = r;

        w.hovered.bg_fill = p.surface_3;
        w.hovered.weak_bg_fill = p.surface_3;
        w.hovered.bg_stroke = Stroke::new(1.0, p.text_faint);
        w.hovered.fg_stroke = Stroke::new(1.0, p.text);
        w.hovered.corner_radius = r;
        w.hovered.expansion = 0.0;

        w.active.bg_fill = p.border;
        w.active.weak_bg_fill = p.border;
        w.active.bg_stroke = Stroke::new(1.0, p.accent);
        w.active.fg_stroke = Stroke::new(1.0, p.text);
        w.active.corner_radius = r;
        w.active.expansion = 0.0;

        w.open = w.active;
    }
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
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "zst" | "cab" | "iso" | "lz4" | "wim" | "esd" | "jar"
        | "apk" | "epub" | "ace" | "lzh" | "lha" | "arj" | "tgz" | "txz" | "tbz" | "tbz2" | "tzst" => {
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
        _ => (i::FILE, text_dim()),
    }
}

#[cfg(test)]
mod view_tests {
    use super::*;

    #[test]
    fn button_row_does_not_eat_window_height() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 900.0))),
            ..Default::default()
        };
        let mut h = 0.0;
        let mut full = ctx.run_ui(input, |ui| {
            let top = ui.cursor().top();
            right_row(ui, |ui| {
                let _ = ui.button("Ок");
            });
            h = ui.cursor().top() - top;
        });
        full.textures_delta.clear();
        assert!(h < 60.0, "ряд кнопок занял {h}");
    }

    #[test]
    fn view_is_clamped_and_old_settings_still_load() {
        let v = View {
            font: f32::NAN,
            density: Density::Roomy,
            compact: true,
        }
        .sane();
        assert_eq!(v.font, 1.0);
        assert_eq!(
            View {
                font: 9.0,
                ..Default::default()
            }
            .sane()
            .font,
            FONT_MAX
        );
        assert_eq!(
            View {
                font: 0.1,
                ..Default::default()
            }
            .sane()
            .font,
            FONT_MIN
        );
        // Файл настроек прошлых версий не знает про `view`.
        let back: View = serde_json::from_str("{}").unwrap();
        assert_eq!(back, View::default());
        let back: View = serde_json::from_str(r#"{"font":1.25,"density":"Compact"}"#).unwrap();
        assert!(!back.compact);
        assert_eq!((back.font, back.density), (1.25, Density::Compact));
    }

    #[test]
    fn balance_preserves_zoom_and_font_size() {
        let look = Appearance::balance(1.25, 1.15);
        assert_eq!((look.zoom, look.view.font), (1.25, 1.15));
        assert_eq!(look.mode, ThemeMode::Light);
        assert_eq!(look.view.density, Density::Roomy);
        assert!(!look.show_type && !look.view.compact);
    }

    #[test]
    fn density_changes_row_height_but_normal_stays_26() {
        assert_eq!(13.5 + Density::Normal.pad(), 26.0);
        assert!(Density::Compact.pad() < Density::Normal.pad());
        assert!(Density::Normal.pad() < Density::Roomy.pad());
    }
}
