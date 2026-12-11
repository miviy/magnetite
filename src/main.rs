//! Magnetite: a tiny, memory-frugal, all-in-one productivity app.
//!
//! Tasks (folders, lists, due dates, reminders, recurrence, subtasks) with
//! List / Board / Eisenhower Matrix / Calendar views, a focus timer, and a
//! Markdown note editor with rich live styling that saves plain `.md` files.

#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod app;
mod chrome;
mod customize;
mod events;
mod feeds;
mod folder;
mod fonts;
mod history;
mod icons;
mod ics;
mod mcp;
mod model;
mod notes;
mod palette;
mod pomodoro;
mod quickadd;
mod reminders;
mod settings_ui;
mod shortcuts;
mod state;
mod storage;
mod theme;
mod updates;
mod views;
mod widgets;

use eframe::egui;

fn main() -> eframe::Result {
    // `--data-dir <path>` overrides the data location for this run.
    let mut args = std::env::args_os().skip(1).peekable();
    let mut data_dir = None;
    // `magnetite check-font <file> [<bold file>]`: the window's font check
    // (see fonts.rs).
    if args.peek().is_some_and(|a| a == fonts::CHECK_COMMAND) {
        args.next();
        let Some(path) = args.next() else { std::process::exit(2) };
        let bold = args.next();
        std::process::exit(fonts::check_command(std::path::Path::new(&path), bold.as_deref().map(std::path::Path::new)));
    }
    // `magnetite mcp`: the MCP server an assistant starts (see mcp/mod.rs).
    let serve_mcp = args.peek().is_some_and(|a| a == "mcp");
    if serve_mcp {
        args.next();
    }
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
                    "Magnetite {}\n\nUSAGE: magnetite [--data-dir <path>]\n       magnetite mcp [--data-dir <path>]   \
                     MCP server for AI assistants, on stdin/stdout\n\nData location: --data-dir, else $MAGNETITE_DIR or $TEMPO_DIR, \
                     else the folder chosen in Settings, else ~/Documents/Tempo.",
                    env!("CARGO_PKG_VERSION")
                );
                return Ok(());
            }
            // Given by the previous version after an update (updates.rs).
            Some(updates::FINISH_FLAG) => {
                if let Some(stage) = args.next() {
                    updates::finish_update(&stage);
                }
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
    if serve_mcp {
        if let Err(e) = mcp::run(&root) {
            eprintln!("magnetite mcp: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }

    // Keep the lock alive for the window's lifetime. A second instance pointing
    // at this same folder would otherwise autosave an older task snapshot.
    let data_lock = lock_waiting_for_assistant(&root);

    let viewport = egui::ViewportBuilder::default()
        .with_title("Magnetite")
        .with_app_id("magnetite")
        .with_inner_size([1180.0, 760.0])
        .with_min_inner_size([560.0, 380.0])
        // A tiny procedurally drawn icon; also stops eframe from decoding
        // its large default logo (saves ~8 MB on macOS).
        .with_icon(std::sync::Arc::new(app_icon()));
    // The integrated title bar needs the app to draw its controls, so the
    // startup error window keeps the standard one.
    let integrated = data_lock.is_ok() && !storage::peek_standard_title_bar(&root);
    let options = eframe::NativeOptions {
        viewport: chrome::configure(viewport, integrated),
        // Lean GL context: no MSAA, depth or stencil buffers (egui needs none).
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        renderer: eframe::Renderer::Glow,
        // We persist our own state; skip eframe's RON persistence.
        persist_window: false,
        ..Default::default()
    };

    let held_lock = match data_lock {
        Ok(lock) => lock,
        Err(error) if !desktop_launch => return Err(eframe::Error::AppCreation(error.into())),
        Err(error) => {
            eprintln!("Could not open {}: {error}", root.display());
            let message = if error.kind() == std::io::ErrorKind::WouldBlock {
                format!(
                    "{} is busy: it is open in another Magnetite window, or an AI assistant is using it. Close the other window, or wait a moment, then reopen Magnetite.",
                    root.display()
                )
            } else {
                format!("Could not open {}.\n{error}\nReconnect the drive or check the folder permissions, then reopen Magnetite.", root.display())
            };
            return eframe::run_native("Magnetite", options, Box::new(move |_| Ok(Box::new(StartupError(message)))));
        }
    };
    let result = eframe::run_native("Magnetite", options, Box::new(move |cc| {
        #[cfg(target_os = "macos")]
        macos_quit::install(&cc.egui_ctx);
        let mut app = app::MagnetiteApp::new(cc, root, integrated);
        app.sync_assistants(&cc.egui_ctx);
        Ok(Box::new(app))
    }));
    // The window has saved and closed. Free the data folder for the new
    // version before starting it, if an update was installed.
    drop(held_lock);
    updates::restart_if_installed();
    result
}

/// Take the data folder's lock. The MCP server holds it for the moment one
/// assistant call takes while the window is closed, so a busy lock is
/// retried briefly before it counts as another window.
fn lock_waiting_for_assistant(root: &std::path::Path) -> std::io::Result<std::fs::File> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match storage::lock_data_dir(root) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            other => return other,
        }
    }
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

#[cfg(target_os = "macos")]
mod macos_quit {
    use std::cell::RefCell;

    use eframe::egui;
    use objc2::runtime::{AnyObject, Imp, Sel};
    use objc2::{ffi, sel, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSApplicationTerminateReply};

    thread_local! {
        static CONTEXT: RefCell<Option<egui::Context>> = const { RefCell::new(None) };
        /// AppKit is waiting for `replyToApplicationShouldTerminate:`.
        static PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    extern "C-unwind" fn should_terminate(
        _: &AnyObject,
        _: Sel,
        _: &NSApplication,
    ) -> NSApplicationTerminateReply {
        let Some(ctx) = CONTEXT.with(|ctx| ctx.borrow().clone()) else {
            return NSApplicationTerminateReply::TerminateNow;
        };
        // Defer the decision instead of cancelling, so a logout, restart or
        // shutdown can continue: the next egui frame finishes edits, saves,
        // and answers through `answer`.
        PENDING.with(|p| p.set(true));
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
        NSApplicationTerminateReply::TerminateLater
    }

    /// Answer a deferred termination request, if one is waiting: proceed when
    /// everything was saved, otherwise cancel it so the window can ask whether
    /// to retry or discard (a later "Quit without saving" closes normally).
    pub(crate) fn answer(saved: bool) {
        if !PENDING.with(|p| p.replace(false)) {
            return;
        }
        if let Some(main_thread) = MainThreadMarker::new() {
            NSApplication::sharedApplication(main_thread).replyToApplicationShouldTerminate(saved);
        }
    }

    pub(super) fn install(ctx: &egui::Context) {
        let Some(main_thread) = MainThreadMarker::new() else { return };
        let app = NSApplication::sharedApplication(main_thread);
        let Some(delegate) = app.delegate() else { return };
        let object: &AnyObject = (*delegate).as_ref();
        let class = object.class();
        let selector = sel!(applicationShouldTerminate:);
        if class.responds_to(selector) {
            return;
        }
        // SAFETY: AppKit calls this selector on the main thread with one
        // object argument and an NSUInteger result (Q on 64-bit macOS).
        // Add only the missing callback; winit keeps its delegate and methods.
        let installed = unsafe {
            type QuitCallback = extern "C-unwind" fn(&AnyObject, Sel, &NSApplication) -> NSApplicationTerminateReply;
            ffi::class_addMethod(
                std::ptr::from_ref(class).cast_mut(),
                selector,
                std::mem::transmute::<QuitCallback, Imp>(should_terminate),
                c"Q@:@".as_ptr(),
            )
        };
        if installed.as_bool() {
            CONTEXT.with(|slot| slot.replace(Some(ctx.clone())));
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
