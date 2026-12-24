//! Magnetite: a tiny, memory-frugal, all-in-one productivity app.
//!
//! Tasks (folders, lists, due dates, reminders, recurrence, subtasks) with
//! List / Board / Eisenhower Matrix / Calendar views, a focus timer, and a
//! Markdown note editor with rich live styling that saves plain `.md` files.

#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod app;
mod archive;
mod caret;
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
mod plan;
mod pomodoro;
mod quickadd;
mod reorder;
mod reminders;
mod scroll;
mod settings_ui;
mod shell;
mod shortcuts;
mod spell;
mod state;
mod storage;
mod theme;
mod updates;
mod views;
mod welcome;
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
                     MCP server for AI assistants, on stdin/stdout\n\nMagnetite folder: --data-dir, else $MAGNETITE_DIR or $TEMPO_DIR, \
                     else the folder chosen in the welcome or Settings.",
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
    let config = folder::Config::user();
    let start = folder::startup(data_dir, config.as_ref());
    if serve_mcp {
        let root = match assistants_folder(start) {
            Ok(root) => root,
            Err(e) => {
                eprintln!("magnetite mcp: {e}");
                std::process::exit(1);
            }
        };
        if let Err(e) = mcp::run(&root) {
            eprintln!("magnetite mcp: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }

    let result = shell::run(start, config, desktop_launch, |integrated| {
        let viewport = egui::ViewportBuilder::default()
            .with_title("Magnetite")
            .with_app_id("magnetite")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([560.0, 380.0])
            // A tiny procedurally drawn icon; also stops eframe from decoding
            // its large default logo (saves ~8 MB on macOS).
            .with_icon(std::sync::Arc::new(app_icon()));
        eframe::NativeOptions {
            viewport: chrome::configure(viewport, integrated),
            // Lean GL context: no MSAA, depth or stencil buffers (egui needs none).
            multisampling: 0,
            depth_buffer: 0,
            stencil_buffer: 0,
            renderer: eframe::Renderer::Glow,
            // We persist our own state; skip eframe's RON persistence.
            persist_window: false,
            ..Default::default()
        }
    });
    // The window has saved, closed and let go of its folder. Start the new
    // version, if an update was installed.
    updates::restart_if_installed();
    result
}

/// The folder an assistant's `magnetite mcp` serves: only a Magnetite folder
/// that the window has set up. It never makes or reorganizes one.
fn assistants_folder(start: folder::Startup) -> Result<std::path::PathBuf, String> {
    let open_first = "Open Magnetite once to set it up, then try again.";
    let root = match start {
        folder::Startup::Open(root, _) => root,
        folder::Startup::Missing(root) => {
            return Err(format!("Magnetite's folder isn't at {} anymore. Open Magnetite to find it.", root.display()));
        }
        folder::Startup::FirstRun => return Err(format!("Magnetite hasn't been set up yet. {open_first}")),
        folder::Startup::Unreadable(e) => return Err(e),
    };
    let shown = root.display();
    match folder::kind(&root) {
        Ok(folder::Kind::Magnetite) => Ok(root),
        Ok(folder::Kind::Missing) => Err(format!(
            "{shown} doesn't exist. If Magnetite's folder moved, copy the new setup from Settings > AI assistants into your assistant."
        )),
        Ok(folder::Kind::Older) => Err(format!("{shown} is from an earlier version of Magnetite. {open_first}")),
        Ok(folder::Kind::Empty) => Err(format!("{shown} isn't set up yet. {open_first}")),
        Ok(folder::Kind::Newer) => Err(format!("{shown} was set up by a newer version of Magnetite. Update Magnetite.")),
        Ok(folder::Kind::NotAFolder | folder::Kind::Other) => Err(format!("{shown} isn't a Magnetite folder.")),
        Err(e) => Err(format!("Can't look in {shown}: {e}")),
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
