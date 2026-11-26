//! Magnetite: a tiny, memory-frugal, all-in-one productivity app.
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
    let mut args = std::env::args_os().skip(1);
    let mut data_dir = None;
    while let Some(a) = args.next() {
        match a.to_str() {
            Some("--data-dir") => {
                let Some(path) = args.next().filter(|p| !p.is_empty()) else {
                    eprintln!("--data-dir requires a folder path");
                    std::process::exit(2);
                };
                data_dir = Some(std::path::PathBuf::from(path));
            }
            Some("-h" | "--help") => {
                println!(
                    "Magnetite {}\n\nUSAGE: magnetite [--data-dir <path>]\n\nData location: --data-dir, else $MAGNETITE_DIR or $TEMPO_DIR, \
                     else the folder chosen in Settings, else ~/Documents/Tempo.",
                    env!("CARGO_PKG_VERSION")
                );
                return Ok(());
            }
            Some("-V" | "--version") => {
                println!("magnetite {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            _ => {
                eprintln!("Unknown argument {}. Run magnetite --help for usage.", a.to_string_lossy());
                std::process::exit(2);
            }
        }
    }
    let desktop_launch = data_dir.is_none() && !std::io::IsTerminal::is_terminal(&std::io::stderr());
    let root = data_dir.unwrap_or_else(storage::resolve_data_dir);

    // Keep the lock alive for the window's lifetime. A second instance pointing
    // at this same folder would otherwise autosave an older task snapshot.
    let data_lock = storage::lock_data_dir(&root);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Magnetite")
            .with_app_id("magnetite")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([560.0, 380.0])
            // A tiny procedurally drawn icon; also stops eframe from decoding
            // its large default logo (saves ~8 MB on macOS).
            .with_icon(std::sync::Arc::new(app_icon())),
        // Lean GL context: no MSAA, depth or stencil buffers (egui needs none).
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        renderer: eframe::Renderer::Glow,
        // We persist our own state; skip eframe's RON persistence.
        persist_window: false,
        ..Default::default()
    };

    let _data_lock = match data_lock {
        Ok(lock) => lock,
        Err(error) if !desktop_launch => return Err(eframe::Error::AppCreation(error.into())),
        Err(error) => {
            eprintln!("Could not open {}: {error}", root.display());
            let message = if error.kind() == std::io::ErrorKind::WouldBlock {
                format!("{} is already open in another Magnetite window.", root.display())
            } else {
                format!("Could not open {}.\n{error}\nReconnect the drive or check the folder permissions, then reopen Magnetite.", root.display())
            };
            return eframe::run_native("Magnetite", options, Box::new(move |_| Ok(Box::new(StartupError(message)))));
        }
    };
    eframe::run_native("Magnetite", options, Box::new(move |cc| {
        #[cfg(target_os = "macos")]
        route_quit_through_window();
        Ok(Box::new(app::MagnetiteApp::new(cc, root)))
    }))
}

struct StartupError(String);

impl eframe::App for StartupError {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("Data folder unavailable");
            ui.label(&self.0);
            if ui.button("Close").clicked() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
    }
}

/// The default Quit item calls terminate: directly, bypassing the window's
/// close-request event and its chance to keep unsaved work on screen.
#[cfg(target_os = "macos")]
fn route_quit_through_window() {
    use objc2::{sel, MainThreadMarker};
    use objc2_app_kit::NSApplication;
    let Some(main_thread) = MainThreadMarker::new() else { return };
    let app = NSApplication::sharedApplication(main_thread);
    let Some(menu) = app.mainMenu().and_then(|bar| bar.itemAtIndex(0)).and_then(|item| item.submenu()) else { return };
    for item in menu.itemArray().iter() {
        if item.action() == Some(sel!(terminate:)) {
            // SAFETY: both actions have AppKit's one-sender IBAction signature.
            // The native responder chain routes performClose: to the window.
            unsafe { item.setAction(Some(sel!(performClose:))) };
        }
    }
}

/// 64x64 RGBA icon drawn in code: an accent-coloured rounded square with a
/// white check mark. No image decoder or asset file needed.
fn app_icon() -> egui::IconData {
    const N: u32 = 64;
    let mut rgba = vec![0u8; (N * N * 4) as usize];
    let (bg, fg) = ([94u8, 129, 244], [255u8, 255, 255]);
    // Signed distance to the check mark's two strokes.
    fn seg_dist(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        let (cx, cy) = (ax + t * dx, ay + t * dy);
        ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
    }
    for y in 0..N {
        for x in 0..N {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            // Rounded-square coverage (radius 14, 2px margin).
            let (m, r) = (2.0f32, 14.0f32);
            let qx = (fx - 32.0).abs() - (32.0 - m - r);
            let qy = (fy - 32.0).abs() - (32.0 - m - r);
            let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
            let cover = (0.5 - outside).clamp(0.0, 1.0);
            let d = seg_dist(fx, fy, 18.0, 33.0, 28.0, 43.0).min(seg_dist(fx, fy, 28.0, 43.0, 47.0, 22.0));
            let check = (3.5 - d).clamp(0.0, 1.0);
            let i = ((y * N + x) * 4) as usize;
            for c in 0..3 {
                rgba[i + c] = (bg[c] as f32 * (1.0 - check) + fg[c] as f32 * check) as u8;
            }
            rgba[i + 3] = (cover * 255.0) as u8;
        }
    }
    egui::IconData { rgba, width: N, height: N }
}
