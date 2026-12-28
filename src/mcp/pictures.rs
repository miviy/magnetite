//! The pictures of a note, sent along when an assistant reads it.
//!
//! A `read` only names them ([`Pictures`]), as paths in the notes folder:
//! opening and shrinking them is slow, so the server does it, not the
//! window. Where they may come from, besides the notes folder, is the
//! user's choice in Settings (`PictureSource`): anywhere, this computer, or
//! the folders they pick. The last matters for what is looked at too, since
//! an assistant that writes notes could link to any picture in one.

use std::io::Cursor;
use std::ops::Range;
use std::path::{Path, PathBuf};

use image::DynamicImage;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::web;
use crate::model::{McpSettings, PictureSource};
use crate::notes::images::{attach, cache, links, network};
use crate::notes::markdown;

/// Longest side of a picture read by its own path. Assistants scale
/// anything larger down themselves.
pub const FULL_SIDE: u32 = 1568;
/// Pictures opened for one read. The others are named, to read by path.
const MAX_PICTURES: usize = 10;
/// Names of pictures left out that an answer lists.
const MAX_NAMES: usize = 20;
/// Bytes of picture files in one answer. Claude Desktop takes an answer of
/// 1 MB, and base64 makes them a third longer.
const MAX_BYTES: usize = 640 * 1024;
/// What is left of that 1 MB for the note's text and the pictures, after
/// their captions.
const MAX_ANSWER: usize = 960_000;
/// Why a web address isn't used.
pub const NOT_THE_WEB: &str = "the user doesn't let pictures come from the web (Settings > AI assistants > Pictures from)";
/// A PNG over this is sent as a JPEG when that is smaller.
const LARGE_PNG: usize = 160 * 1024;

/// Pictures an answer brings along, in order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pictures {
    /// The longest side they are sent at, in pixels.
    pub side: u32,
    pub items: Vec<Picture>,
    /// Where they may come from, besides the notes folder.
    pub from: PictureSource,
    /// The folders the user picked, or with `find` those to look in.
    pub folders: Vec<String>,
    /// The answer is a list of the pictures in `folders`.
    pub find: Option<Find>,
    /// Open notes that saving renamed before the call, from and to.
    pub renamed: Vec<(String, String)>,
}

/// Which pictures in the user's folders to list.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Find {
    /// Lowercase; empty for all.
    pub query: String,
    pub offset: usize,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Picture {
    /// Its path in the notes folder, or a full path or web address elsewhere.
    pub rel: String,
    /// The line of the note it is on, from 1.
    pub line: Option<usize>,
}

impl Pictures {
    /// The pictures in the part `shown` of the note `rel`, each once, and
    /// the lines of those the user doesn't let assistants see where they are.
    pub fn in_note(rel: &str, text: &str, shown: Range<usize>, root: &Path, s: &McpSettings) -> (Self, Vec<usize>) {
        let (mut items, mut outside) = (Vec::<Picture>::new(), Vec::new());
        for image in markdown::images(text) {
            if !shown.contains(&image.markup.start) {
                continue;
            }
            let Some(dest) = links::parse_destination(&text[image.dest]) else { continue };
            let picked = |path: &Path| {
                let path = plain(path);
                (s.pictures_from != PictureSource::Folders || s.picture_folders.iter().any(|f| path.starts_with(f))).then(|| path.to_str().map(str::to_owned)).flatten()
            };
            let inside = match &dest.target {
                links::Target::Relative(to) => {
                    let to = links::resolve(rel, to);
                    to.rel().or_else(|| picked(&to.to_path(root)))
                }
                links::Target::Absolute(path) => links::root_parts(root, path).map(|parts| parts.join("/")).or_else(|| picked(path)),
                // On the web: its address is in the text, and nothing is
                // downloaded without being asked for.
                links::Target::Remote => continue,
            };
            let line = image.line + 1;
            match inside {
                Some(rel) if items.iter().any(|p| p.rel == rel) => {}
                Some(rel) => items.push(Picture { rel, line: Some(line) }),
                None => outside.push(line),
            }
        }
        (Self { items, ..Self::allowed(s, s.picture_size.side()) }, outside)
    }

    /// None yet, from where the user lets them come.
    pub fn allowed(s: &McpSettings, side: u32) -> Self {
        Self { side, from: s.pictures_from, folders: s.picture_folders.clone(), ..Self::default() }
    }

    /// The answer's content after its text, which is `text_len` bytes long:
    /// for each picture a line that says which it is, and the picture. A
    /// picture asked for by its own path is an error when it can't be shown.
    pub fn content(&self, root: &Path, text_len: usize) -> Result<Vec<Value>, String> {
        if let Some(find) = &self.find {
            return Ok(vec![json!({"type": "text", "text": find.list(&self.folders)})]);
        }
        let mut out = Vec::new();
        let text = |t: String| json!({"type": "text", "text": t});
        let mut room = MAX_BYTES.min(MAX_ANSWER.saturating_sub(text_len) / 4 * 3);
        let by_path = matches!(self.items.as_slice(), [Picture { line: None, .. }]);
        let most = if by_path { room } else { MAX_BYTES / 2 };
        let mut opened = 0;
        for p in self.items.iter().take(MAX_PICTURES) {
            let line = p.line.map_or(String::new(), |n| format!("Line {n}: "));
            match load(root, self.from, &self.folders, &p.rel, self.side, most) {
                // Opening more would only take time.
                Ok(l) if l.bytes.len() > room => break,
                Ok(l) => {
                    room -= l.bytes.len();
                    let [w, h] = l.size;
                    let scaled = if l.shown == l.size { String::new() } else { format!(", shown at {}\u{d7}{}", l.shown[0], l.shown[1]) };
                    let kind = if l.drawing { ", a drawing" } else { "" };
                    out.push(text(format!("{line}{} ({w}\u{d7}{h}{scaled}{kind})", p.rel)));
                    let mut data = String::with_capacity(l.bytes.len() * 4 / 3 + 4);
                    crate::notes::print::base64(&l.bytes, &mut data);
                    out.push(json!({"type": "image", "data": data, "mimeType": l.mime}));
                }
                Err(why) if by_path => return Err(format!("{} can't be shown: {why}", p.rel)),
                Err(why) => out.push(text(format!("{line}{} can't be shown: {why}", p.rel))),
            }
            opened += 1;
        }
        let left_out = &self.items[opened..];
        if !left_out.is_empty() {
            let names: Vec<&str> = left_out.iter().take(MAX_NAMES).map(|p| p.rel.as_str()).collect();
            let more = if left_out.len() > MAX_NAMES { format!(" and {} more", left_out.len() - MAX_NAMES) } else { String::new() };
            out.push(text(format!("Too many to send at once. Read these by path: {}{more}", names.join(", "))));
        }
        Ok(out)
    }
}

impl Find {
    /// The newest first, by full path. Folders inside a picked one are looked
    /// through too, a few levels down, never hidden ones or links.
    fn list(&self, folders: &[String]) -> String {
        const DEPTH: usize = 4;
        const MOST: usize = 40_000;
        let mut found = std::collections::BTreeMap::new();
        let mut unread = Vec::new();
        for folder in folders {
            // Each has its share, so a large one can't hide the others, and
            // what is directly in it comes before the folders inside.
            let mut left = MOST / folders.len();
            let mut todo = std::collections::VecDeque::from([(PathBuf::from(folder), 0)]);
            'folder: while let Some((dir, depth)) = todo.pop_front() {
                let entries = match std::fs::read_dir(&dir) {
                    Ok(entries) => entries,
                    Err(e) if depth == 0 => {
                        unread.push(format!("({folder} can't be read: {e})\n"));
                        continue;
                    }
                    Err(_) => continue,
                };
                for entry in entries.flatten() {
                    if left == 0 {
                        unread.push(format!("({folder} has more files than were looked through)\n"));
                        break 'folder;
                    }
                    left -= 1;
                    let name = entry.file_name();
                    let Some(name) = name.to_str().filter(|n| !n.starts_with('.')) else { continue };
                    let Ok(kind) = entry.file_type() else { continue };
                    let path = entry.path();
                    // Apple's photo library: thousands of files with no names.
                    if kind.is_dir() && depth < DEPTH && !name.ends_with(".photoslibrary") {
                        todo.push_back((path, depth + 1));
                    } else if kind.is_file() && can_show(&path) && crate::model::contains_ci(name, &self.query) {
                        if let Ok(meta) = entry.metadata() {
                            found.insert(path, (meta.modified().ok(), meta.len()));
                        }
                    }
                }
            }
        }
        let mut found: Vec<_> = found.into_iter().collect();
        found.sort_by_key(|(_, (modified, _))| std::cmp::Reverse(*modified));
        let rows = found.iter().skip(self.offset).take(self.limit).map(|(path, (modified, len))| {
            let when = modified.map(|m| chrono::DateTime::<chrono::Local>::from(m).format("%Y-%m-%d %H:%M").to_string());
            format!("{} \u{b7} {} \u{b7} {}", path.display(), when.unwrap_or_default(), super::tools::size(*len))
        });
        let mut out = super::tools::page(found.len(), self.offset, "pictures", rows);
        out.extend(unread);
        out.trim_end().to_owned()
    }
}

/// Whether a file's name says that it is a picture that can be sent.
fn can_show(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| ["png", "jpg", "jpeg", "gif", "webp", "bmp"].iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// `path` without `.` and `..`, going by its text alone.
fn plain(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// The folders to look for pictures in when the call names none: the ones
/// the user picked, and unless only those may be used, where pictures are.
pub fn usual_folders(s: &McpSettings) -> Vec<String> {
    let mut folders = s.picture_folders.clone();
    if let Some(home) = links::home_dir().filter(|_| s.pictures_from != PictureSource::Folders) {
        for name in ["Pictures", "Downloads", "Desktop"] {
            let folder = home.join(name);
            if let Some(folder) = folder.to_str().filter(|f| folder.is_dir() && !folders.iter().any(|g| folder.starts_with(g) && f.len() >= g.len())) {
                folders.push(folder.to_owned());
            }
        }
    }
    folders
}

/// The folder `path` that a call wants looked through, if it may be.
pub fn folder(s: &McpSettings, path: &str, root: &Path) -> Result<String, String> {
    let folder = plain(&typed(path));
    if !folder.is_absolute() {
        return Err("path must be the full path of a folder, or left out for the usual ones".into());
    }
    if s.pictures_from == PictureSource::Folders {
        // By its name before anything looks at it, then where it really is.
        let real = |f: &Path| f.canonicalize().ok();
        let hidden = |inside: &Path| inside.components().any(|c| c.as_os_str().as_encoded_bytes().starts_with(b"."));
        let within = s.picture_folders.iter().map(Path::new).any(|f| {
            folder.starts_with(f) && real(f).zip(real(&folder)).is_some_and(|(f, folder)| folder.strip_prefix(f).is_ok_and(|inside| !hidden(inside)))
        });
        if !within {
            return Err(format!("{path} isn't in a folder the user picked for pictures"));
        }
    } else if network::elsewhere(&folder, root) {
        return Err(format!("{path}: {}", network::REFUSED.to_lowercase()));
    }
    folder.into_os_string().into_string().map_err(|_| "path can't be used".into())
}

/// `path` as typed, with `~` for the user's own folder and `file://` read.
pub fn typed(path: &str) -> PathBuf {
    let path = path.trim();
    if let Some(rest) = path.strip_prefix('~').filter(|r| r.is_empty() || r.starts_with(['/', '\\'])) {
        if let Some(home) = links::home_dir() {
            return home.join(rest.trim_start_matches(['/', '\\']));
        }
    }
    if path.starts_with("file://") {
        if let Some(links::Destination { target: links::Target::Absolute(path), .. }) = links::parse_destination(path) {
            return path;
        }
    }
    PathBuf::from(path)
}

/// The picture file that `path` really is, wherever links lead, if it is in
/// one of `folders` and not in a hidden folder there. With `anywhere`, the
/// folder of the notes at `root`, any other on this computer will do too.
pub fn picture_in<'a>(path: &Path, folders: impl Iterator<Item = &'a Path>, anywhere: Option<&Path>, whose: &str) -> Result<PathBuf, String> {
    let read = |e: std::io::Error| if e.kind() == std::io::ErrorKind::NotFound { "no such file".into() } else { format!("it can't be read ({e})") };
    let shown = |real: &PathBuf| match attach::sniff(real).map_err(read)? {
        Some(attach::Kind::Picture(_)) => Ok(real.clone()),
        _ => Err(format!("only {} can be", attach::SHOWN_FORMATS)),
    };
    let mut real = None;
    let named = plain(path);
    for folder in folders {
        // Before anything looks at the file. The answer must not tell
        // whether one exists elsewhere, and looking could contact another
        // computer: only one the folder itself is on.
        if !named.starts_with(folder) || network::elsewhere(path, folder) {
            continue;
        }
        let real = match &real {
            Some(real) => real,
            None => real.insert(path.canonicalize().map_err(read)?),
        };
        let Ok(folder) = folder.canonicalize() else { continue };
        let hidden = |part: std::path::Component| part.as_os_str().as_encoded_bytes().starts_with(b".");
        if !real.strip_prefix(&folder).is_ok_and(|inside| !inside.components().any(hidden)) {
            continue;
        }
        return shown(real);
    }
    if let Some(root) = anywhere {
        if network::elsewhere(path, root) {
            return Err(network::REFUSED.to_lowercase());
        }
        let real = path.canonicalize().map_err(read)?;
        // Hidden folders among the notes hold the trash and unfinished files.
        if !root.canonicalize().is_ok_and(|root| real.starts_with(root)) {
            return shown(&real);
        }
    }
    Err(format!("it isn't in {whose}"))
}

struct Loaded {
    bytes: Vec<u8>,
    mime: &'static str,
    size: [u32; 2],
    shown: [u32; 2],
    /// One made in Magnetite, which `draw` can change.
    drawing: bool,
}

/// Read a picture in the notes folder, in one of `folders` or wherever
/// `from` lets it be, shrunk to `side` and to `most` bytes. It is always written anew, so where and when
/// a photo was taken stays behind.
fn load(root: &Path, from: PictureSource, folders: &[String], rel: &str, side: u32, most: usize) -> Result<Loaded, String> {
    let mut drawing = false;
    let (size, picture) = if web::is_address(rel) {
        if from != PictureSource::Anywhere {
            return Err(NOT_THE_WEB.into());
        }
        cache::decode(web::download(rel)?.path(), [side, side])?
    } else {
        let whose = if folders.is_empty() { "the notes folder" } else { "the notes folder or a picture folder" };
        let anywhere = (from != PictureSource::Folders).then_some(root);
        let path = picture_in(&root.join(rel), std::iter::once(root).chain(folders.iter().map(Path::new)), anywhere, whose)?;
        drawing = attach::open_image(&path).is_ok_and(|mut f| crate::notes::drawing::file::is_drawing(&mut f));
        cache::decode(&path, [side, side])?
    };
    let (bytes, mime, shown) = encode(on_paper(picture), most)?;
    Ok(Loaded { bytes, mime, size, shown, drawing })
}

/// See-through parts get the white of a page, or dark lines would be lost
/// on the black some assistants see there. Light ones get a dark page.
fn on_paper(picture: DynamicImage) -> DynamicImage {
    if !picture.color().has_alpha() {
        return DynamicImage::ImageRgb8(picture.into_rgb8());
    }
    let rgba = picture.into_rgba8();
    let (mut light, mut seen) = (0u64, 0u64);
    for p in rgba.pixels() {
        let [r, g, b, a] = p.0.map(u64::from);
        light += (r * 3 + g * 6 + b) / 10 * a;
        seen += a;
    }
    let full = 255 * u64::from(rgba.width()) * u64::from(rgba.height());
    let paper = if seen < full && light > 170 * seen { 32u32 } else { 255 };
    let mut out = image::RgbImage::new(rgba.width(), rgba.height());
    for (to, from) in out.pixels_mut().zip(rgba.pixels()) {
        let [r, g, b, a] = from.0.map(u32::from);
        to.0 = [r, g, b].map(|c| ((c * a + paper * (255 - a) + 127) / 255) as u8);
    }
    DynamicImage::ImageRgb8(out)
}

/// As a PNG, which keeps text and lines sharp, or as a JPEG where that is
/// much larger, as for photos. One that still takes more than `most` bytes
/// is made smaller. Also returns its size in pixels.
fn encode(mut picture: DynamicImage, most: usize) -> Result<(Vec<u8>, &'static str, [u32; 2]), String> {
    let failed = |e: image::ImageError| format!("it can't be converted ({e})");
    let size = |p: &DynamicImage| [p.width(), p.height()];
    let mut png = Vec::new();
    picture.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).map_err(failed)?;
    if png.len() <= LARGE_PNG.min(most) {
        return Ok((png, "image/png", size(&picture)));
    }
    let mut jpeg = Vec::new();
    loop {
        for quality in [85, 60] {
            jpeg.clear();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality).encode_image(&picture).map_err(failed)?;
            if png.len() <= jpeg.len().min(most) {
                return Ok((png, "image/png", size(&picture)));
            }
            if jpeg.len() <= most {
                return Ok((jpeg, "image/jpeg", size(&picture)));
            }
        }
        let [w, h] = size(&picture).map(|side| side * 3 / 4);
        if w < 64 || h < 64 {
            return Err("there is no room for it in one answer; read less of the note at once".into());
        }
        // The PNG was of the larger one.
        png = vec![0; most + 1];
        picture = picture.resize_exact(w, h, image::imageops::FilterType::Triangle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn folder(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("magnetite-mcp-pictures-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("Notes/Lab.assets")).unwrap();
        root
    }

    /// A picture no format makes small.
    fn noise(w: u32, h: u32) -> DynamicImage {
        let mut x = 7u32;
        DynamicImage::ImageRgb8(image::RgbImage::from_fn(w, h, |_, _| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            image::Rgb([(x >> 24) as u8, (x >> 16) as u8, (x >> 8) as u8])
        }))
    }

    fn only(folders: &[String]) -> McpSettings {
        McpSettings { pictures_from: PictureSource::Folders, picture_folders: folders.to_vec(), ..McpSettings::default() }
    }

    fn one(rel: &str) -> Pictures {
        Pictures { side: 512, from: PictureSource::Folders, items: vec![Picture { rel: rel.into(), line: Some(3) }], ..Pictures::default() }
    }

    #[test]
    fn pictures_shrink_and_lose_what_the_file_says_about_them() {
        let dir = folder("shrink");
        let root = dir.join("Notes");
        // Clear with a black corner, and a comment in the file.
        let mut picture = image::RgbaImage::new(1024, 256);
        picture.put_pixel(0, 0, image::Rgba([0, 0, 0, 255]));
        let mut png = Vec::new();
        DynamicImage::ImageRgba8(picture).write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let end = png.len() - 12;
        png.splice(end..end, [0, 0, 0, 8].into_iter().chain(*b"tEXta\0secret").chain([0, 0, 0, 0]));
        fs::write(root.join("Lab.assets/a.png"), &png).unwrap();
        let l = load(&root, PictureSource::Folders, &[], "Lab.assets/a.png", 512, MAX_BYTES).unwrap();
        assert_eq!((l.size, l.shown, l.mime), ([1024, 256], [512, 128], "image/png"));
        assert!(!l.bytes.windows(6).any(|w| w == b"secret"));
        assert_eq!(image::load_from_memory(&l.bytes).unwrap().into_rgb8().get_pixel(300, 60).0, [255; 3]);
        let content = one("Lab.assets/a.png").content(&root, 0).unwrap();
        assert_eq!(content[0]["text"], "Line 3: Lab.assets/a.png (1024\u{d7}256, shown at 512\u{d7}128)");
        assert_eq!((content[1]["type"].as_str(), content[1]["mimeType"].as_str()), (Some("image"), Some("image/png")));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn see_through_pictures_get_a_page_their_lines_show_on() {
        for (ink, page) in [([20, 20, 30, 255], 255), ([250, 250, 250, 255], 32)] {
            let mut picture = image::RgbaImage::new(40, 40);
            (0..40).for_each(|x| picture.put_pixel(x, 5, image::Rgba(ink)));
            let shown = on_paper(DynamicImage::ImageRgba8(picture)).into_rgb8();
            assert_eq!((shown.get_pixel(3, 5).0, shown.get_pixel(3, 9).0), ([ink[0], ink[1], ink[2]], [page; 3]));
        }
        // A light picture with nothing to see through stays as it is.
        let solid = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(2, 2, image::Rgba([250, 250, 250, 255])));
        assert_eq!(on_paper(solid).into_rgb8().get_pixel(0, 0).0, [250; 3]);
    }

    #[test]
    fn only_pictures_in_the_notes_folder_are_sent() {
        let dir = folder("inside");
        let root = dir.join("Notes");
        let png = crate::notes::images::test_png(9);
        fs::write(dir.join("secret.png"), &png).unwrap();
        fs::create_dir_all(root.join(".trash")).unwrap();
        fs::write(root.join(".trash/old.png"), &png).unwrap();
        fs::write(root.join("Lab.assets/fake.png"), "password").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join(".trash"), root.join("Bin")).unwrap();
        fs::create_dir_all(dir.join("Notes private")).unwrap();
        fs::write(dir.join("Notes private/x.png"), &png).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("secret.png"), root.join("Lab.assets/link.png")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("Notes private/x.png"), root.join("Lab.assets/beside.png")).unwrap();
        let absolute = dir.join("secret.png").to_str().unwrap().to_owned();
        for rel in [".trash/old.png", "Bin/old.png", r"x\..\.trash\old.png", "Lab.assets/fake.png", "Lab.assets/link.png", "Lab.assets/beside.png", "Lab.assets/none.png", "../secret.png", "Lab.assets/../../secret.png", "Lab.assets", &absolute] {
            let content = one(rel).content(&root, 0).unwrap();
            assert_eq!(content.len(), 1, "{rel}");
            assert!(content[0]["text"].as_str().unwrap().contains("can't be shown"), "{rel}: {content:?}");
            let by_path = Pictures { side: 512, from: PictureSource::Folders, items: vec![Picture { rel: rel.into(), line: None }], ..Pictures::default() };
            assert!(by_path.content(&root, 0).unwrap_err().contains("can't be shown"), "{rel}");
        }
        let text = format!("![](Lab.assets/a.png)\n\n![b](../secret.png) ![c](<{absolute}>)\n![](https://example.org/x.png)\n![again](Lab.assets/a.png)\n");
        let (found, outside) = Pictures::in_note("Lab.md", &text, 0..text.len(), &root, &only(&[]));
        assert_eq!(found.items, [Picture { rel: "Lab.assets/a.png".into(), line: Some(1) }]);
        assert_eq!(outside, [3, 3]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pictures_in_picked_folders_are_listed_and_shown() {
        let dir = folder("picked");
        let root = dir.join("Notes");
        let picked = dir.join("Camera");
        fs::create_dir_all(picked.join("2026/.cache")).unwrap();
        let png = crate::notes::images::test_png(5);
        for (i, name) in ["old.png", "2026/New.PNG", "2026/.cache/thumb.png", "notes.txt"].into_iter().enumerate() {
            fs::write(picked.join(name), &png).unwrap();
            let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + i as u64);
            fs::File::options().write(true).open(picked.join(name)).unwrap().set_modified(time).unwrap();
        }
        let folders = vec![picked.to_str().unwrap().to_owned(), dir.join("Gone").to_str().unwrap().to_owned()];
        let list = |query: &str, limit| Find { query: query.into(), offset: 0, limit }.list(&folders);
        let all = list("", 30);
        let rows: Vec<&str> = all.lines().collect();
        assert!(rows[0] == "2 pictures:" && rows[1].contains("New.PNG") && rows[2].contains("old.png") && rows[3].contains("Gone can't be read"), "{all}");
        assert!(list("", 1).contains("(more: offset=1)") && !list("new", 30).contains("old.png"));

        let path = picked.join("old.png").to_str().unwrap().to_owned();
        let one = |folders: &[String]| Pictures { side: 512, from: PictureSource::Folders, items: vec![Picture { rel: path.clone(), line: None }], folders: folders.to_vec(), ..Pictures::default() };
        assert_eq!(one(&folders).content(&root, 0).unwrap()[1]["type"], "image");
        assert!(one(&[]).content(&root, 0).is_err() && one(&folders[1..]).content(&root, 0).is_err());
        // Links to pictures elsewhere take no room.
        let (found, outside) = Pictures::in_note("Lab.md", "![x](/other/a.png) ![y](../Gone/../b.png)", 0..40, &root, &only(&folders));
        assert_eq!((found.items.len(), outside), (0, vec![1, 1]));
        // A note that links to it where it is.
        let text = format!("![x](<{path}>) ![y](../Camera/old.png)");
        let (found, outside) = Pictures::in_note("Lab.md", &text, 0..text.len(), &root, &only(&folders));
        assert!(outside.is_empty() && found.content(&root, 0).unwrap().iter().any(|c| c["type"] == "image"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pictures_anywhere_on_the_computer_are_shown_when_the_user_lets_them() {
        let dir = folder("anywhere");
        let root = dir.join("Notes");
        let png = crate::notes::images::test_png(9);
        for (folder, file) in [("Notes/.trash", "old.png"), ("Elsewhere/.cache", "x.png"), ("Elsewhere", "secret.png")] {
            fs::create_dir_all(dir.join(folder)).unwrap();
            fs::write(dir.join(folder).join(file), if file == "secret.png" { b"password".as_slice() } else { &png }).unwrap();
        }
        let full = |rel: &str| dir.join(rel).to_str().unwrap().to_owned();
        let see = |rel: &str, from| {
            let items = vec![Picture { rel: rel.into(), line: None }];
            Pictures { side: 512, from, items, ..Pictures::default() }.content(&root, 0).is_ok()
        };
        for from in [PictureSource::Anywhere, PictureSource::Computer] {
            assert!(see(&full("Elsewhere/.cache/x.png"), from) && see("../Elsewhere/.cache/x.png", from));
            for refused in ["Notes/.trash/old.png", "Elsewhere/secret.png", "Elsewhere/none.png", "Elsewhere/../Notes/.trash/old.png"] {
                assert!(!see(&full(refused), from), "{refused}");
            }
        }
        assert!(!see(&full("Elsewhere/.cache/x.png"), PictureSource::Folders));
        let items = vec![Picture { rel: "https://example.org/a.png".into(), line: None }];
        let web = Pictures { side: 512, from: PictureSource::Computer, items, ..Pictures::default() };
        assert!(web.content(&root, 0).unwrap_err().contains("from the web"));
        // One a note links to where it is comes with the note; a web one is only named.
        let text = "![x](../Elsewhere/.cache/x.png) ![y](https://example.org/a.png)";
        let s = McpSettings::default();
        let (found, outside) = Pictures::in_note("Lab.md", text, 0..text.len(), &root, &s);
        assert!(outside.is_empty() && found.items.len() == 1 && found.content(&root, 0).unwrap()[1]["type"] == "image");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn one_answer_has_room_for_its_pictures() {
        let dir = folder("room");
        let root = dir.join("Notes");
        let mut many = Pictures { side: 1024, items: Vec::new(), ..Pictures::default() };
        for i in 0..12 {
            let rel = format!("Lab.assets/{i}.png");
            fs::write(root.join(&rel), crate::notes::images::test_png(i)).unwrap();
            many.items.push(Picture { rel, line: Some(1) });
        }
        let content = many.content(&root, 0).unwrap();
        assert_eq!(content.iter().filter(|c| c["type"] == "image").count(), MAX_PICTURES);
        assert_eq!(content.last().unwrap()["text"], "Too many to send at once. Read these by path: Lab.assets/10.png, Lab.assets/11.png");
        noise(1600, 1600).save(root.join("Lab.assets/noise.png")).unwrap();
        let noisy = |line| Picture { rel: "Lab.assets/noise.png".into(), line };
        many.items = vec![noisy(Some(1)); 40];
        // A long text leaves less room.
        for text_len in [0, 500_000] {
            let content = many.content(&root, text_len).unwrap();
            let bytes: usize = text_len + content.iter().map(|c| c.to_string().len()).sum::<usize>();
            assert!(content.iter().any(|c| c["mimeType"] == "image/jpeg") && bytes < 1_000_000, "{bytes}");
            assert!(content.last().unwrap()["text"].as_str().unwrap().ends_with(" more"));
        }
        // By its path, even the most detailed one is shown.
        let alone = Pictures { side: FULL_SIDE, items: vec![noisy(None)], ..Pictures::default() };
        assert_eq!(alone.content(&root, 100).unwrap()[1]["type"], "image");
        fs::remove_dir_all(dir).unwrap();
    }
}
