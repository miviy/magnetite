//! Tempo: a tiny, memory-frugal, all-in-one productivity app.
//!
//! Tasks (folders, lists, due dates, reminders, recurrence, subtasks) with
//! List / Board / Eisenhower Matrix / Calendar views, a focus timer, and a
//! Markdown note editor with rich live styling that saves plain `.md` files.

#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod app;
mod model;
mod notes;
mod palette;
mod pomodoro;
mod quickadd;
mod reminders;
mod settings_ui;
mod state;
mod storage;
mod theme;
mod views;
mod widgets;

use eframe::egui;

fn main() -> eframe::Result {
    // `--data-dir <path>` overrides the data location for this run.
    let mut args = std::env::args().skip(1);
    let mut data_dir = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--data-dir" => data_dir = args.next().map(std::path::PathBuf::from),
            "-h" | "--help" => {
                println!(
                    "Tempo {}\n\nUSAGE: tempo [--data-dir <path>]\n\nData location: --data-dir, else $TEMPO_DIR, \
                     else the folder chosen in Settings, else ~/Documents/Tempo.",
                    env!("CARGO_PKG_VERSION")
                );
                return Ok(());
            }
            "-V" | "--version" => {
                println!("tempo {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            _ => {}
        }
    }
    let root = data_dir.unwrap_or_else(storage::resolve_data_dir);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Tempo")
            .with_app_id("tempo")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([560.0, 380.0]),
        // Lean GL context: no MSAA, depth or stencil buffers (egui needs none).
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        renderer: eframe::Renderer::Glow,
        // We persist our own state; skip eframe's RON persistence.
        persist_window: false,
        ..Default::default()
    };

    eframe::run_native("Tempo", options, Box::new(move |cc| Ok(Box::new(app::TempoApp::new(cc, root)))))
}
