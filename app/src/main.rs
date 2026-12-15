#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod backup;
mod backup_ui;
mod columns;
mod commands;
mod crash;
mod disk_ui;
mod duplicates;
mod editor;
mod highlight;
mod hotkeys;
#[cfg(windows)]
mod jumplist;
#[cfg(windows)]
mod notify;
mod ops_ui;
mod panel;
mod preview;
mod remote_ui;
mod robo_ui;
#[cfg(windows)]
mod shell_menu;
mod sync_ui;
mod terminal;
mod theme;
mod tools_ui;
mod workspaces;

use std::path::{Path, PathBuf};

/// Номер версии: в CI — `1.0.<номер сборки>` (переменная `STRELA_VERSION`), при локальной сборке — из Cargo.toml.
pub const VERSION: &str = match option_env!("STRELA_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

fn icon() -> egui::IconData {
    egui::IconData {
        rgba: include_bytes!("../assets/icon64.rgba").to_vec(),
        width: 64,
        height: 64,
    }
}

pub fn save_png(path: &Path, img: &egui::ColorImage) -> Result<(), Box<dyn std::error::Error>> {
    let file = std::fs::File::create(path)?;
    let mut enc = png::Encoder::new(
        std::io::BufWriter::new(file),
        img.resolution()[0] as u32,
        img.resolution()[1] as u32,
    );
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header()?;
    let bytes: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
    w.write_image_data(&bytes)?;
    Ok(())
}

fn parse_args() -> app::Options {
    let mut opts = app::Options {
        left: None,
        right: None,
        screenshot: None,
        palette: false,
        light: false,
        quick_view: false,
        select: None,
        filter: None,
        measure: false,
        robocopy: false,
        tools: None,
        sync: false,
        disk: false,
        terminal: false,
        disk_rings: false,
        demo_queue: false,
        mass_rename: false,
        settings: false,
        conflict: false,
        delete_dialog: false,
        copy_dialog: false,
        start_dialog: None,
        appearance: false,
        editor: None,
        editor_find: None,
        connections: false,
        scale: None,
        font: None,
        density: None,
        compact: false,
    };
    let mut args = std::env::args().skip(1);
    let mut positional = Vec::new();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--screenshot" => opts.screenshot = args.next().map(PathBuf::from),
            "--palette" => opts.palette = true,
            "--light" => opts.light = true,
            "--quick-view" => opts.quick_view = true,
            "--measure" => opts.measure = true,
            "--robocopy" => opts.robocopy = true,
            "--tools" => opts.tools = Some(args.next().and_then(|v| v.parse().ok()).unwrap_or(0)),
            "--sync" => opts.sync = true,
            "--duplicates" => opts.start_dialog = Some(commands::Cmd::Duplicates),
            "--customize" => opts.start_dialog = Some(commands::Cmd::Customization),
            "--compact" => opts.compact = true,
            "--backup" => opts.start_dialog = Some(commands::Cmd::Backup),
            "--workspaces" => opts.start_dialog = Some(commands::Cmd::Workspaces),
            "--journal" => opts.start_dialog = Some(commands::Cmd::Journal),
            "--disk-usage" => opts.disk = true,
            "--terminal" => opts.terminal = true,
            "--disk-rings" => {
                opts.disk = true;
                opts.disk_rings = true;
            }
            "--demo-queue" => opts.demo_queue = true,
            "--mass-rename" => opts.mass_rename = true,
            "--settings" => opts.settings = true,
            "--conflict" => opts.conflict = true,
            "--delete-dialog" => opts.delete_dialog = true,
            "--copy-dialog" => opts.copy_dialog = true,
            "--appearance" => opts.appearance = true,
            "--editor" => opts.editor = args.next(),
            "--editor-find" => opts.editor_find = args.next(),
            "--connections" => opts.connections = true,
            "--scale" => opts.scale = args.next().and_then(|v| v.parse().ok()),
            "--font" => opts.font = args.next().and_then(|v| v.parse().ok()),
            "--density" => opts.density = args.next(),
            "--select" => opts.select = args.next(),
            "--filter" => opts.filter = args.next(),
            _ => positional.push(PathBuf::from(a)),
        }
    }
    let mut it = positional.into_iter();
    opts.left = it.next();
    opts.right = it.next();
    opts
}

/// `--shell-menu-test <путь> <out.txt>`: записать пункты системного меню в файл (для CI).
#[cfg(windows)]
fn shell_menu_test() -> Option<()> {
    let mut a = std::env::args().skip(1);
    if a.next()? != "--shell-menu-test" {
        return None;
    }
    let path = PathBuf::from(a.next()?);
    let out = PathBuf::from(a.next()?);
    let own = [Some((1, "Копировать в другую панель\tF5".to_string())), None];
    let mut text = String::new();
    let items = [path.clone()];
    let targets = [
        ("ITEM", shell_menu::Target::Items(&items), false),
        ("ITEM+SHIFT", shell_menu::Target::Items(&items), true),
        (
            "BACKGROUND",
            shell_menu::Target::Background(path.parent().unwrap_or(&path)),
            true,
        ),
    ];
    for (name, t, ext) in targets {
        text.push_str(&format!("== {name}\n"));
        match shell_menu::dump(t, &own, ext) {
            Ok(s) => text.push_str(&s),
            Err(e) => text.push_str(&format!("ОШИБКА: {e}\n")),
        }
    }
    std::fs::write(out, text).ok()
}

fn main() -> eframe::Result {
    #[cfg(windows)]
    if shell_menu_test().is_some() {
        return Ok(());
    }
    #[cfg(windows)]
    if jumplist::relaunch_elevated_if_asked() {
        return Ok(());
    }
    let opts = parse_args();
    #[cfg(windows)]
    if opts.screenshot.is_none() {
        jumplist::install();
    }
    if opts.screenshot.is_none() {
        if let Some(dir) = strela_core::journal::data_dir() {
            crash::install(dir);
        }
    }
    let native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Стрела")
            .with_app_id("strela")
            .with_drag_and_drop(true)
            .with_inner_size(if opts.compact { [800.0, 480.0] } else { [1280.0, 800.0] })
            .with_min_inner_size([720.0, 420.0])
            .with_icon(icon()),
        // Скриншоты для CI не должны зависеть от сохранённого состояния.
        persist_window: opts.screenshot.is_none(),
        ..Default::default()
    };
    eframe::run_native(
        "Strela",
        native,
        Box::new(|cc| Ok(Box::new(app::StrelaApp::new(cc, opts)))),
    )
}
