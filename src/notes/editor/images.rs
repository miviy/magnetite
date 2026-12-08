//! Pictures shown in formatted notes.
//!
//! Only files inside the notes folder are read (the caller resolves a link
//! through the note store, which refuses links that leave it or follow a
//! symbolic link), never anything from the web. Files are decoded off the UI
//! thread with size limits, scaled down to at most `MAX_SIDE` pixels, and
//! kept as textures only while there is room in a fixed budget.
use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions, Vec2};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::mpsc,
    time::SystemTime,
};

/// Larger files aren't read.
const MAX_FILE: u64 = 40 << 20;
/// Longest side kept, in pixels.
const MAX_SIDE: u32 = 2048;
/// Pictures larger than this aren't decoded at all.
const MAX_DIMENSION: u32 = 20_000;
/// Texture memory kept for pictures not on screen.
const BUDGET: usize = 160 << 20;
/// Pictures decoded at once.
const THREADS: usize = 2;
/// A link that found no file is looked up again after this many seconds.
const RETRY: f64 = 3.0;
/// How often a shown picture's file is checked for changes, in seconds.
const RECHECK: f64 = 2.0;
/// Memory one decode may allocate.
const MAX_ALLOC: u64 = 256 << 20;

/// When a picture's file last changed, and when that was last looked at.
#[derive(Clone, Copy)]
struct Stamp {
    modified: Option<SystemTime>,
    checked: f64,
}

enum Entry {
    Waiting,
    Ready { texture: TextureHandle, used: u64, stamp: Stamp },
    Failed { why: &'static str, stamp: Stamp },
}

pub(super) enum Pic {
    Ready(egui::TextureId),
    Loading,
    Failed(&'static str),
}

type Decoded = (PathBuf, Option<SystemTime>, Result<ColorImage, &'static str>);

pub(super) struct Images {
    entries: HashMap<PathBuf, Entry>,
    /// Decoded size of every picture seen, kept after its texture is freed
    /// so the page keeps its layout.
    sizes: HashMap<PathBuf, Vec2>,
    queue: Vec<PathBuf>,
    running: usize,
    tx: mpsc::Sender<Decoded>,
    rx: mpsc::Receiver<Decoded>,
    frame: u64,
    bytes: usize,
    /// The note links are resolved from, and what each link found.
    note: String,
    resolved: HashMap<String, (Option<PathBuf>, f64)>,
}

impl Default for Images {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            entries: HashMap::new(),
            sizes: HashMap::new(),
            queue: Vec::new(),
            running: 0,
            tx,
            rx,
            frame: 0,
            bytes: 0,
            note: String::new(),
            resolved: HashMap::new(),
        }
    }
}

impl Images {
    /// Links resolve from the note's folder: forget them if it moved.
    pub(super) fn set_note(&mut self, rel: &str) {
        if self.note != rel {
            rel.clone_into(&mut self.note);
            self.resolved.clear();
        }
    }

    /// The file a picture link points at, if it is in the notes folder.
    /// Looked up again every few seconds, so a link finds its file when it
    /// appears, or another one when it goes.
    pub(super) fn path(&mut self, dest: &str, now: f64, resolve: &dyn Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
        if let Some((path, when)) = self.resolved.get(dest) {
            if now - when < RETRY {
                return path.clone();
            }
        }
        let path = resolve(dest);
        self.resolved.insert(dest.to_owned(), (path.clone(), now));
        path
    }

    /// The picture's size in pixels, once it has been decoded.
    pub(super) fn size_of(&self, path: &Path) -> Option<Vec2> {
        self.sizes.get(path).copied()
    }

    /// Take in the pictures decoded since the last frame. Called once a
    /// frame before the page is laid out, so a picture is first drawn with
    /// its own size, never stretched into the box that held its place.
    pub(super) fn poll(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        self.receive(ctx, now);
    }

    /// The picture to draw now, loading it if needed. A file that changed
    /// since it was read (saved again, or finished copying) loads again.
    /// Pictures that finish meanwhile wait for the next frame's [`poll`].
    ///
    /// [`poll`]: Self::poll
    pub(super) fn get(&mut self, ctx: &egui::Context, path: &Path) -> Pic {
        let now = ctx.input(|i| i.time);
        let stale = match self.entries.get_mut(path) {
            Some(Entry::Ready { stamp, .. } | Entry::Failed { stamp, .. }) if now - stamp.checked >= RECHECK => {
                stamp.checked = now;
                modified(path) != stamp.modified
            }
            _ => false,
        };
        if stale {
            if let Some(Entry::Ready { texture, .. }) = self.entries.remove(path) {
                let [w, h] = texture.size();
                self.bytes = self.bytes.saturating_sub(w * h * 4);
            }
        }
        match self.entries.get_mut(path) {
            Some(Entry::Ready { texture, used, .. }) => {
                *used = self.frame;
                Pic::Ready(texture.id())
            }
            Some(Entry::Failed { why, .. }) => Pic::Failed(why),
            Some(Entry::Waiting) => Pic::Loading,
            None => {
                self.entries.insert(path.to_owned(), Entry::Waiting);
                self.queue.push(path.to_owned());
                self.start(ctx, now);
                Pic::Loading
            }
        }
    }

    fn start(&mut self, ctx: &egui::Context, now: f64) {
        while self.running < THREADS {
            let Some(path) = self.queue.pop() else { break };
            let tx = self.tx.clone();
            let repaint = ctx.clone();
            let job = path.clone();
            let spawned = std::thread::Builder::new().name("picture".into()).spawn(move || {
                let modified = modified(&job);
                let result = decode(&job);
                let _ = tx.send((job, modified, result));
                repaint.request_repaint();
            });
            match spawned {
                Ok(_) => self.running += 1,
                Err(_) => {
                    let stamp = Stamp { modified: None, checked: now };
                    self.entries.insert(path, Entry::Failed { why: "Couldn't load the picture", stamp });
                }
            }
        }
    }

    fn receive(&mut self, ctx: &egui::Context, now: f64) {
        while let Ok((path, modified, result)) = self.rx.try_recv() {
            self.running = self.running.saturating_sub(1);
            let stamp = Stamp { modified, checked: now };
            let entry = match result {
                Ok(image) => {
                    let [w, h] = image.size;
                    self.sizes.insert(path.clone(), egui::vec2(w as f32, h as f32));
                    self.bytes += w * h * 4;
                    let name = format!("note-picture:{}", path.display());
                    Entry::Ready { texture: ctx.load_texture(name, image, TextureOptions::LINEAR), used: self.frame, stamp }
                }
                Err(why) => Entry::Failed { why, stamp },
            };
            if let Some(Entry::Ready { texture, .. }) = self.entries.insert(path, entry) {
                let [w, h] = texture.size();
                self.bytes = self.bytes.saturating_sub(w * h * 4);
            }
        }
        self.start(ctx, now);
    }

    /// Free the textures used longest ago while over budget, never one drawn
    /// this frame. A freed picture loads again when it comes into view.
    pub(super) fn end_frame(&mut self) {
        let frame = self.frame;
        self.frame += 1;
        while self.bytes > BUDGET {
            let oldest = self
                .entries
                .iter()
                .filter_map(|(p, e)| match e {
                    Entry::Ready { used, .. } if *used < frame => Some((*used, p.clone())),
                    _ => None,
                })
                .min();
            let Some((_, path)) = oldest else { break };
            if let Some(Entry::Ready { texture, .. }) = self.entries.remove(&path) {
                let [w, h] = texture.size();
                self.bytes = self.bytes.saturating_sub(w * h * 4);
            }
        }
    }
}

/// When the file at `path` last changed, if it can be read.
fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn decode(path: &Path) -> Result<ColorImage, &'static str> {
    use std::io::Read;
    // Not through a symbolic link, even one put in the file's place after
    // the link was resolved.
    let meta = std::fs::symlink_metadata(path).map_err(|_| "Couldn't read the picture")?;
    if !meta.is_file() {
        return Err("Picture not found in the notes folder");
    }
    if meta.len() > MAX_FILE {
        return Err("The picture is too large to show");
    }
    // The file may have grown since: read no more than the limit allows.
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_FILE + 1).read_to_end(&mut bytes))
        .map_err(|_| "Couldn't read the picture")?;
    if bytes.len() as u64 > MAX_FILE {
        return Err("The picture is too large to show");
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| "Couldn't read the picture")?;
    // Other formats the image library was built with (TIFF, for the
    // clipboard) are never decoded here.
    if !matches!(reader.format(), Some(image::ImageFormat::Png | image::ImageFormat::Jpeg)) {
        return Err("Only PNG and JPEG pictures are shown");
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_ALLOC);
    reader.limits(limits);
    let picture = reader.decode().map_err(|e| match e {
        image::ImageError::Unsupported(_) => "Only PNG and JPEG pictures are shown",
        image::ImageError::Limits(_) => "The picture is too large to show",
        _ => "Couldn't read the picture",
    })?;
    let picture = if picture.width() > MAX_SIDE || picture.height() > MAX_SIDE {
        picture.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle)
    } else {
        picture
    };
    let rgba = picture.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("magnetite-images-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_png_and_jpeg_files_are_decoded() {
        let dir = scratch("formats");
        let picture = image::RgbaImage::from_pixel(3, 2, image::Rgba([1, 2, 3, 255]));
        picture.save(dir.join("a.png")).unwrap();
        assert_eq!(decode(&dir.join("a.png")).map(|i| i.size), Ok([3, 2]));
        // A TIFF named like a PNG is still a TIFF. Builds without TIFF
        // support (Linux) can't write one; its header is enough to tell.
        if picture.save_with_format(dir.join("b.png"), image::ImageFormat::Tiff).is_err() {
            std::fs::write(dir.join("b.png"), b"II*\0\x08\0\0\0").unwrap();
        }
        assert_eq!(decode(&dir.join("b.png")).err(), Some("Only PNG and JPEG pictures are shown"));
        std::fs::write(dir.join("c.png"), b"not a picture").unwrap();
        assert!(decode(&dir.join("c.png")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_put_in_a_pictures_place_is_not_followed() {
        let dir = scratch("links");
        image::RgbaImage::from_pixel(3, 2, image::Rgba([1, 2, 3, 255])).save(dir.join("real.png")).unwrap();
        std::os::unix::fs::symlink(dir.join("real.png"), dir.join("link.png")).unwrap();
        assert_eq!(decode(&dir.join("link.png")).err(), Some("Picture not found in the notes folder"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn links_are_looked_up_again_so_a_moved_picture_is_found() {
        let mut images = Images::default();
        let found = std::cell::Cell::new("Biology/cell.png");
        let resolve = |_: &str| Some(PathBuf::from(found.get()));
        assert_eq!(images.path("cell.png", 0.0, &resolve), Some(PathBuf::from("Biology/cell.png")));
        found.set("cell.png");
        // Within a few seconds the answer is remembered; then asked again.
        assert_eq!(images.path("cell.png", 1.0, &resolve), Some(PathBuf::from("Biology/cell.png")));
        assert_eq!(images.path("cell.png", RETRY + 0.5, &resolve), Some(PathBuf::from("cell.png")));
    }
}
