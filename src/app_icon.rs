//! The app icon. A few colourways of the Magnetite mark ship inside the
//! binary (about 45 KB each); Settings > Appearance picks one. Only the
//! chosen one is decoded for the window and its title bar; Settings decodes
//! the others as small previews once its row is drawn.

use eframe::egui;

pub struct Choice {
    /// Saved in settings.json.
    pub id: &'static str,
    pub name: &'static str,
    png: &'static [u8],
}

pub const DEFAULT: &str = "ink";

/// The id the window shows now: set at launch and by every `apply`, kept for
/// the whole process so a window reopened on another folder knows it.
static SHOWN: std::sync::Mutex<&str> = std::sync::Mutex::new("");

/// The icon the window shows now.
pub fn shown() -> &'static str {
    *SHOWN.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn set_shown(id: &'static str) {
    *SHOWN.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = id;
}

pub const CHOICES: &[Choice] = &[
    Choice { id: "ink", name: "Ink", png: include_bytes!("../assets/icons/ink.png") },
    Choice { id: "paper", name: "Paper", png: include_bytes!("../assets/icons/paper.png") },
    Choice { id: "ember", name: "Ember", png: include_bytes!("../assets/icons/ember.png") },
    Choice { id: "graphite", name: "Graphite", png: include_bytes!("../assets/icons/graphite.png") },
    Choice { id: "iris", name: "Iris", png: include_bytes!("../assets/icons/iris.png") },
];

/// The choice saved as `id`; the default for an unknown or empty id (a hand
/// edit, or a colourway a newer version added).
pub fn find(id: &str) -> &'static Choice {
    CHOICES.iter().find(|c| c.id == id).or_else(|| CHOICES.iter().find(|c| c.id == DEFAULT)).unwrap_or(&CHOICES[0])
}

/// The icon as RGBA pixels at its full 256 px.
pub fn rgba(choice: &Choice) -> Option<image::RgbaImage> {
    image::load_from_memory_with_format(choice.png, image::ImageFormat::Png).ok().map(|i| i.into_rgba8())
}

/// The icon for a new window, which eframe sets everywhere (the Dock and
/// taskbar too).
pub fn launch(id: &str) -> egui::IconData {
    set_shown(find(id).id);
    icon_data(id)
}

/// The window's icon. On macOS it is also the Dock icon, so it sits on
/// Apple's icon grid (the tile fills 824 of 1024) like the icons beside it.
pub fn icon_data(id: &str) -> egui::IconData {
    let Some(img) = rgba(find(id)) else { return fallback() };
    #[cfg(target_os = "macos")]
    let img = on_grid(&img);
    let (width, height) = img.dimensions();
    egui::IconData { rgba: img.into_raw(), width, height }
}

/// Show `id` now, for a change while the window is open (`launch` covers
/// the start). The Windows taskbar keeps the launch icon until Magnetite
/// reopens.
pub fn apply(ctx: &egui::Context, id: &str) {
    set_shown(find(id).id);
    let data = icon_data(id);
    #[cfg(target_os = "macos")]
    set_dock_icon(&data);
    ctx.send_viewport_cmd(egui::ViewportCommand::Icon(Some(std::sync::Arc::new(data))));
}

/// `id` as a texture for drawing inside the window: the title bar's mark and
/// the previews in Settings. Made on first use (96 px, enough for 44 pt on a
/// 2x screen) and kept while the window is open.
pub fn texture(ctx: &egui::Context, id: &str) -> Option<egui::TextureHandle> {
    let choice = find(id);
    let key = texture_key(choice.id);
    if let Some(made) = ctx.data(|d| d.get_temp::<Option<egui::TextureHandle>>(key)) {
        return made;
    }
    let made = rgba(choice).map(|img| {
        let small = image::imageops::resize(&img, 96, 96, image::imageops::FilterType::Lanczos3);
        let pixels = egui::ColorImage::from_rgba_unmultiplied([96, 96], small.as_raw());
        ctx.load_texture(format!("app-icon-{}", choice.id), pixels, egui::TextureOptions::LINEAR)
    });
    ctx.data_mut(|d| d.insert_temp(key, made.clone()));
    made
}

fn texture_key(id: &'static str) -> egui::Id {
    egui::Id::new(("app-icon-texture", id))
}

/// Whether `texture` is one of the icon pictures (tests that look for a
/// note's pictures skip the title bar's mark).
#[cfg(test)]
pub fn is_icon_texture(ctx: &egui::Context, texture: egui::TextureId) -> bool {
    CHOICES.iter().any(|c| {
        ctx.data(|d| d.get_temp::<Option<egui::TextureHandle>>(texture_key(c.id))).flatten().is_some_and(|t| t.id() == texture)
    })
}

/// Draw `id` filling `rect`.
pub fn paint(ui: &egui::Ui, rect: egui::Rect, id: &str) {
    if let Some(texture) = texture(ui.ctx(), id) {
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        ui.painter().image(texture.id(), rect, uv, egui::Color32::WHITE);
    }
}

/// A plain tile in the Ink colours, if the built-in picture can't be read.
fn fallback() -> egui::IconData {
    const N: u32 = 32;
    let mut rgba = Vec::with_capacity((N * N * 4) as usize);
    for _ in 0..N * N {
        rgba.extend_from_slice(&[33, 40, 62, 255]);
    }
    egui::IconData { rgba, width: N, height: N }
}

#[cfg(any(target_os = "macos", test))]
fn on_grid(img: &image::RgbaImage) -> image::RgbaImage {
    let size = img.width();
    let tile = size * 824 / 1024;
    let small = image::imageops::resize(img, tile, tile, image::imageops::FilterType::Lanczos3);
    let mut out = image::RgbaImage::new(size, size);
    let at = i64::from((size - tile) / 2);
    image::imageops::overlay(&mut out, &small, at, at);
    out
}

#[cfg(target_os = "macos")]
fn set_dock_icon(data: &egui::IconData) {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSBitmapFormat, NSBitmapImageRep, NSDeviceRGBColorSpace, NSImage};
    use objc2_foundation::NSSize;

    let Some(main_thread) = MainThreadMarker::new() else { return };
    let (Ok(width), Ok(height)) = (isize::try_from(data.width), isize::try_from(data.height)) else { return };
    if data.rgba.len() != data.width as usize * data.height as usize * 4 {
        return;
    }
    // Raw pixels rather than PNG bytes: decoding a PNG through AppKit can
    // load an unrelated libpng on some systems (eframe avoids it too).
    // SAFETY: null planes make the image allocate and own its pixel buffer;
    // the arguments describe 8-bit straight-alpha RGBA, 4 bytes a pixel.
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            width,
            height,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            NSBitmapFormat::AlphaNonpremultiplied,
            width * 4,
            32,
        )
    };
    let Some(rep) = rep else { return };
    let pixels = rep.bitmapData();
    if pixels.is_null() {
        return;
    }
    // SAFETY: the buffer the image allocated holds height rows of width * 4
    // bytes, exactly `data.rgba`'s length (checked above).
    unsafe { std::ptr::copy_nonoverlapping(data.rgba.as_ptr(), pixels, data.rgba.len()) };
    let image = NSImage::initWithSize(NSImage::alloc(), NSSize::new(f64::from(data.width), f64::from(data.height)));
    image.addRepresentation(&rep);
    let app = NSApplication::sharedApplication(main_thread);
    // SAFETY: on the main thread, with a valid image that AppKit retains.
    unsafe { app.setApplicationIconImage(Some(&image)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_decodes_at_full_size() {
        for c in CHOICES {
            let img = rgba(c).unwrap_or_else(|| panic!("{} doesn't decode", c.id));
            assert_eq!(img.dimensions(), (256, 256), "{}", c.id);
            // Rounded corners are clear, the middle is solid.
            assert_eq!(img.get_pixel(0, 0)[3], 0, "{}", c.id);
            assert_eq!(img.get_pixel(128, 20)[3], 255, "{}", c.id);
        }
    }

    #[test]
    fn unknown_ids_fall_back_to_the_default() {
        assert_eq!(find("").id, DEFAULT);
        assert_eq!(find("neon").id, DEFAULT);
        assert_eq!(find("ember").id, "ember");
        let ids: std::collections::HashSet<_> = CHOICES.iter().map(|c| c.id).collect();
        assert_eq!(ids.len(), CHOICES.len(), "ids are unique");
    }

    #[test]
    fn the_dock_version_keeps_apples_margin() {
        let img = rgba(find(DEFAULT)).unwrap();
        let grid = on_grid(&img);
        assert_eq!(grid.dimensions(), (256, 256));
        // 824/1024 of 256 leaves 25 px clear on each side.
        assert_eq!(grid.get_pixel(20, 128)[3], 0);
        assert_eq!(grid.get_pixel(128, 128)[3], 255);
        assert_eq!(icon_data("paper").width, 256);
        launch("neon");
        assert_eq!(shown(), DEFAULT, "launch records what the window shows");
    }
}
