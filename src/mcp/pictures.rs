//! The pictures of a note, sent along when an assistant reads it.
//!
//! A `read` only names them ([`Pictures`]), as paths in the notes folder:
//! opening and shrinking them is slow, so the server does it, not the
//! window. Only files inside the notes folder are sent. An assistant that
//! may write notes could otherwise link to any picture on the computer and
//! look at it that way.

use std::io::Cursor;
use std::ops::Range;
use std::path::Path;

use image::DynamicImage;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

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
/// A PNG over this is sent as a JPEG when that is smaller.
const LARGE_PNG: usize = 160 * 1024;

/// Pictures an answer brings along, in order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Pictures {
    /// The longest side they are sent at, in pixels.
    pub side: u32,
    pub items: Vec<Picture>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Picture {
    /// Its path in the notes folder.
    pub rel: String,
    /// The line of the note it is on, from 1.
    pub line: Option<usize>,
}

impl Pictures {
    /// The pictures in the part `shown` of the note `rel`, each once, and
    /// the lines of those that are kept outside the notes folder.
    pub fn in_note(rel: &str, text: &str, shown: Range<usize>, root: &Path, side: u32) -> (Self, Vec<usize>) {
        let (mut items, mut outside) = (Vec::<Picture>::new(), Vec::new());
        for image in markdown::images(text) {
            if !shown.contains(&image.markup.start) {
                continue;
            }
            let Some(dest) = links::parse_destination(&text[image.dest]) else { continue };
            let inside = match &dest.target {
                links::Target::Relative(to) => links::resolve(rel, to).rel(),
                links::Target::Absolute(path) => links::root_parts(root, path).map(|parts| parts.join("/")),
                // On the web: its address is in the text, and nothing is downloaded.
                links::Target::Remote => continue,
            };
            let line = image.line + 1;
            match inside {
                Some(rel) if items.iter().any(|p| p.rel == rel) => {}
                Some(rel) => items.push(Picture { rel, line: Some(line) }),
                None => outside.push(line),
            }
        }
        (Self { side, items }, outside)
    }

    /// The answer's content after its text, which is `text_len` bytes long:
    /// for each picture a line that says which it is, and the picture. A
    /// picture asked for by its own path is an error when it can't be shown.
    pub fn content(&self, root: &Path, text_len: usize) -> Result<Vec<Value>, String> {
        let mut out = Vec::new();
        let text = |t: String| json!({"type": "text", "text": t});
        let mut room = MAX_BYTES.min(MAX_ANSWER.saturating_sub(text_len) / 4 * 3);
        let by_path = matches!(self.items.as_slice(), [Picture { line: None, .. }]);
        let most = if by_path { room } else { MAX_BYTES / 2 };
        let mut opened = 0;
        for p in self.items.iter().take(MAX_PICTURES) {
            let line = p.line.map_or(String::new(), |n| format!("Line {n}: "));
            match load(root, &p.rel, self.side, most) {
                // Opening more would only take time.
                Ok(l) if l.bytes.len() > room => break,
                Ok(l) => {
                    room -= l.bytes.len();
                    let [w, h] = l.size;
                    let scaled = if l.shown == l.size { String::new() } else { format!(", shown at {}\u{d7}{}", l.shown[0], l.shown[1]) };
                    out.push(text(format!("{line}{} ({w}\u{d7}{h}{scaled})", p.rel)));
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

struct Loaded {
    bytes: Vec<u8>,
    mime: &'static str,
    size: [u32; 2],
    shown: [u32; 2],
}

/// Read a picture in the notes folder, shrunk to `side` and to `most`
/// bytes. It is always written anew, so where and when a photo was taken
/// stays behind.
fn load(root: &Path, rel: &str, side: u32, most: usize) -> Result<Loaded, String> {
    let path = root.join(rel);
    // Before anything looks at the file, which could contact another computer.
    if network::elsewhere(&path, root) {
        return Err("it is on another computer".into());
    }
    let missing = |e: std::io::Error| if e.kind() == std::io::ErrorKind::NotFound { "no such file".into() } else { format!("it can't be read ({e})") };
    // The file it really is, wherever links lead: in the folder, and not in
    // a hidden one, which holds the trash and earlier versions.
    let path = path.canonicalize().map_err(missing)?;
    let root = root.canonicalize().map_err(missing)?;
    let hidden = |part: std::path::Component| part.as_os_str().as_encoded_bytes().starts_with(b".");
    if path.strip_prefix(&root).map_or(true, |inside| inside.components().any(hidden)) {
        return Err("it isn't in the notes folder".into());
    }
    match attach::sniff(&path).map_err(missing)? {
        Some(attach::Kind::Picture(_)) => {}
        _ => return Err(format!("only {} can be", attach::SHOWN_FORMATS)),
    }
    let (size, picture) = cache::decode(&path, [side, side])?;
    let (bytes, mime, shown) = encode(on_paper(picture), most)?;
    Ok(Loaded { bytes, mime, size, shown })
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

    fn one(rel: &str) -> Pictures {
        Pictures { side: 512, items: vec![Picture { rel: rel.into(), line: Some(3) }] }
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
        let l = load(&root, "Lab.assets/a.png", 512, MAX_BYTES).unwrap();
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
            let by_path = Pictures { side: 512, items: vec![Picture { rel: rel.into(), line: None }] };
            assert!(by_path.content(&root, 0).unwrap_err().contains("can't be shown"), "{rel}");
        }
        let text = format!("![](Lab.assets/a.png)\n\n![b](../secret.png) ![c](<{absolute}>)\n![](https://example.org/x.png)\n![again](Lab.assets/a.png)\n");
        let (found, outside) = Pictures::in_note("Lab.md", &text, 0..text.len(), &root, 512);
        assert_eq!(found.items, [Picture { rel: "Lab.assets/a.png".into(), line: Some(1) }]);
        assert_eq!(outside, [3, 3]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn one_answer_has_room_for_its_pictures() {
        let dir = folder("room");
        let root = dir.join("Notes");
        let mut many = Pictures { side: 1024, items: Vec::new() };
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
        let alone = Pictures { side: FULL_SIDE, items: vec![noisy(None)] };
        assert_eq!(alone.content(&root, 100).unwrap()[1]["type"], "image");
        fs::remove_dir_all(dir).unwrap();
    }
}
