//! Janus — ultra-fast, stable native file synchronizer.
//!
//! A single-purpose desktop app: two Midnight-Commander-style panels, local or
//! remote, synchronized 1:1 or one-way, with live status and a safe preview.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod fonts;
mod net;
mod theme;
mod update;
mod util;
mod worker;

use app::JanusApp;

fn load_icon() -> egui::IconData {
    // Icon is produced by assets/scripts/build-icons.sh into dist/icon.png.
    let bytes = include_bytes!("../../../dist/icon.png");
    match image::load_from_memory(bytes) {
        Ok(img) => {
            let img = img.into_rgba8();
            let (w, h) = img.dimensions();
            egui::IconData { rgba: img.into_raw(), width: w, height: h }
        }
        Err(_) => egui::IconData { rgba: vec![0; 4], width: 1, height: 1 },
    }
}

/// Allow forcing a specific initial window size for screenshots/testing via
/// JANUS_WIN_SIZE="WxH" (logical points). Falls back to the given default.
fn screenshot_or(default: [f32; 2]) -> [f32; 2] {
    if let Ok(s) = std::env::var("JANUS_WIN_SIZE") {
        if let Some((w, h)) = s.split_once('x') {
            if let (Ok(w), Ok(h)) = (w.trim().parse(), h.trim().parse()) {
                return [w, h];
            }
        }
    }
    default
}

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_target(false)
        .init();

    match std::env::args().nth(1).as_deref() {
        Some("--version") => {
            println!("Janus {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("--update") => {
            match update::check().and_then(|v| v.map(|v| update::install(&v).map(|_| v)).transpose()) {
                Ok(Some(v)) => println!("Updated to {v}"),
                Ok(None) => println!("Already up to date"),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
            return Ok(());
        }
        _ => {}
    }

    #[cfg(windows)]
    update::cleanup();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Janus")
            .with_inner_size(screenshot_or([1160.0, 740.0]))
            .with_min_inner_size([560.0, 420.0])
            .with_icon(std::sync::Arc::new(load_icon())),
        ..Default::default()
    };

    eframe::run_native(
        "Janus",
        options,
        Box::new(|cc| Ok(Box::new(JanusApp::new(cc)))),
    )
}
