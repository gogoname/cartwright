// Release builds shouldn't open a console window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod browser;
mod document;
mod export;
mod instrument_view;
#[cfg(windows)]
mod monitors;
mod piano_roll;
mod recovery;
mod song_view;
mod timeline;
mod transport;
mod widgets;

use std::path::PathBuf;

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_title("Cartwright")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([800.0, 500.0]),
        ..Default::default()
    };
    let file = std::env::args_os().nth(1).map(PathBuf::from);
    eframe::run_native(
        "Cartwright",
        options,
        Box::new(|cc| {
            #[cfg(windows)]
            monitors::steady_window(cc);
            Ok(Box::new(app::App::new(&cc.egui_ctx, file)))
        }),
    )
}
