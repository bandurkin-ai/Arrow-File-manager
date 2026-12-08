#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod commands;
mod panel;
mod theme;

use std::path::{Path, PathBuf};

fn icon() -> egui::IconData {
    egui::IconData {
        rgba: include_bytes!("../assets/icon64.rgba").to_vec(),
        width: 64,
        height: 64,
    }
}

pub fn save_png(path: &Path, img: &egui::ColorImage) -> Result<(), Box<dyn std::error::Error>> {
    let file = std::fs::File::create(path)?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), img.resolution()[0] as u32, img.resolution()[1] as u32);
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
    };
    let mut args = std::env::args().skip(1);
    let mut positional = Vec::new();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--screenshot" => opts.screenshot = args.next().map(PathBuf::from),
            "--palette" => opts.palette = true,
            _ => positional.push(PathBuf::from(a)),
        }
    }
    let mut it = positional.into_iter();
    opts.left = it.next();
    opts.right = it.next();
    opts
}

fn main() -> eframe::Result {
    let opts = parse_args();
    let native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Стрела")
            .with_app_id("strela")
            .with_inner_size([1280.0, 800.0])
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
