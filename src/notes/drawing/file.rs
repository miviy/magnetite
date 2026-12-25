//! A drawing inside its PNG picture.
//!
//! The strokes are JSON in a chunk of Magnetite's own, `mgDW`, put before
//! the picture data so that finding out whether a file is a drawing reads
//! only its first bytes. The chunk's name tells other apps (by PNG's rules)
//! that it can be ignored, and must be dropped by one that changes the
//! picture without knowing it. `pixels` catches those that keep it anyway.
//!
//! Points are whole tenths of a point, each written as the step from the
//! one before.
//!
//! Everything read here may come from anywhere: sizes, counts and numbers
//! are checked before they are used.

use std::io::{self, Read};
use std::sync::Arc;

use eframe::egui::{pos2, vec2, Pos2, Rect, Vec2};
use serde::{Deserialize, Serialize};

use super::{clamp, clean_size, Dash, Dot, Drawing, Form, Item, Paper, Pattern, Rgba, Shape, MAX_ITEMS, MAX_POINTS, MAX_TEXT, TEXT_SIZE, WIDTH};

const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const CHUNK: &[u8; 4] = b"mgDW";
/// The signature and the IHDR chunk, which always comes first.
const HEAD: usize = 8 + 12 + 13;
/// The version of the JSON. One that is higher isn't edited.
const VERSION: u32 = 1;
/// The most JSON read.
const MAX_DATA: usize = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Data {
    v: u32,
    id: String,
    /// The canvas.
    w: f32,
    h: f32,
    paper: String,
    pattern: String,
    items: Vec<DataItem>,
    /// How wide the picture shows at its own size, in points.
    shown: f32,
    /// Of the picture data this was saved with.
    pixels: String,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct DataItem {
    k: String,
    c: String,
    #[serde(skip_serializing_if = "is_zero")]
    w: f32,
    #[serde(skip_serializing_if = "String::is_empty")]
    d: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    fill: String,
    /// Points: x, y, then the step to each next one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    p: Vec<i32>,
    /// How hard each point was pressed, of 255. Empty = all fully.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    f: Vec<u8>,
    #[serde(skip_serializing_if = "String::is_empty")]
    t: String,
}

fn is_zero(v: &f32) -> bool {
    *v == 0.0
}

/// A drawing read from its file.
#[derive(Debug, PartialEq)]
pub struct Opened {
    pub drawing: Drawing,
    /// How wide the picture shows at its own size, in points.
    pub shown: f32,
    /// Another app changed the picture since: it doesn't show this drawing.
    pub changed: bool,
}

fn damaged() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "What was drawn in it can't be read. The picture itself still shows.")
}

fn steps(points: impl Iterator<Item = Pos2>) -> Vec<i32> {
    let (mut x, mut y) = (0, 0);
    points
        .flat_map(|p| {
            let (nx, ny) = ((p.x * 10.0).round() as i32, (p.y * 10.0).round() as i32);
            let step = [nx - x, ny - y];
            (x, y) = (nx, ny);
            step
        })
        .collect()
}

fn points(steps: &[i32]) -> Vec<Pos2> {
    let (mut x, mut y) = (0i64, 0i64);
    steps
        .chunks_exact(2)
        .map(|s| {
            x = x.saturating_add(s[0].into());
            y = y.saturating_add(s[1].into());
            clamp(pos2(x as f32 / 10.0, y as f32 / 10.0))
        })
        .collect()
}

fn write_item(item: &Item) -> DataItem {
    let mut out = DataItem { c: item.color.hex(), w: item.width, ..Default::default() };
    if item.dash != Dash::Solid {
        out.d = item.dash.id().into();
    }
    if let Some(fill) = item.fill {
        out.fill = fill.hex();
    }
    match &item.shape {
        Shape::Ink(dots) => {
            out.k = "ink".into();
            out.p = steps(dots.iter().map(|d| d.at));
            if dots.iter().any(|d| d.press < 1.0) {
                out.f = dots.iter().map(|d| (d.press * 255.0).round() as u8).collect();
            }
        }
        Shape::Line { from, to, heads } => {
            out.k = match heads {
                [false, false] => "line",
                [false, true] => "arrow",
                [true, false] => "arrow_back",
                [true, true] => "arrows",
            }
            .into();
            out.p = steps([*from, *to].into_iter());
        }
        Shape::Form(form, r) => {
            out.k = form.id().into();
            out.p = steps([r.min, r.max].into_iter());
        }
        Shape::Text { at, size, text, .. } => {
            out.k = "text".into();
            out.w = *size;
            out.p = steps(std::iter::once(*at));
            out.t = text.clone();
        }
    }
    out
}

fn read_item(d: DataItem) -> Option<Item> {
    let within = |v: f32, range: std::ops::RangeInclusive<f32>| if v.is_finite() { v.clamp(*range.start(), *range.end()) } else { *range.start() };
    let at = points(&d.p);
    let line = |heads| Some(Shape::Line { from: *at.first()?, to: *at.get(1)?, heads });
    let shape = match d.k.as_str() {
        "ink" => {
            if at.is_empty() {
                return None;
            }
            let press = |i: usize| d.f.get(i).map_or(1.0, |f| f32::from(*f) / 255.0);
            Shape::Ink(at.iter().enumerate().map(|(i, p)| Dot { at: *p, press: press(i) }).collect())
        }
        "line" => line([false, false])?,
        "arrow" => line([false, true])?,
        "arrow_back" => line([true, false])?,
        "arrows" => line([true, true])?,
        "text" => Shape::Text { at: *at.first()?, size: within(d.w, TEXT_SIZE), text: d.t, extent: Vec2::ZERO },
        form => {
            let form = Form::ALL.into_iter().find(|f| f.id() == form)?;
            Shape::Form(form, Rect::from_two_pos(*at.first()?, *at.get(1)?))
        }
    };
    Some(Item { shape, color: Rgba::parse(&d.c)?, width: within(d.w, WIDTH), dash: Dash::from_id(&d.d), fill: Rgba::parse(&d.fill) })
}

/// The drawing as JSON. `shown` and `pixels` belong to its picture.
pub fn to_json(d: &Drawing, shown: f32, pixels: u64) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&Data {
        v: VERSION,
        id: format!("{:016x}", d.id),
        w: d.size.x,
        h: d.size.y,
        paper: d.paper.color.hex(),
        pattern: d.paper.pattern.id().into(),
        items: d.items.iter().map(|i| write_item(i)).collect(),
        shown,
        pixels: format!("{pixels:016x}"),
    })
}

/// The drawing in `json`, how wide its picture shows and the picture data
/// it was saved with.
pub fn from_json(json: &[u8]) -> io::Result<(Drawing, f32, u64)> {
    // Each `{` can become an item: too many are refused before they take memory.
    if json.iter().filter(|b| **b == b'{').count() > MAX_ITEMS + MAX_TEXT + 1 {
        return Err(damaged());
    }
    let data: Data = serde_json::from_slice(json).map_err(|_| damaged())?;
    if data.v > VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "It was drawn in a newer version of Magnetite. Update Magnetite to edit it."));
    }
    let points: usize = data.items.iter().map(|i| i.p.len() / 2).sum();
    let letters: usize = data.items.iter().map(|i| i.t.len()).sum();
    if data.v == 0 || data.items.len() > MAX_ITEMS || points > MAX_POINTS || letters > MAX_TEXT {
        return Err(damaged());
    }
    // An item that can't be read would be lost by saving: better not to edit.
    let items = data.items.into_iter().map(|i| read_item(i).map(Arc::new)).collect::<Option<Vec<_>>>().ok_or_else(damaged)?;
    let size = clean_size(vec2(data.w, data.h));
    let hex = |s: &str| u64::from_str_radix(s, 16).unwrap_or(0);
    let paper = Paper { color: Rgba::parse(&data.paper).ok_or_else(damaged)?, pattern: Pattern::from_id(&data.pattern) };
    let shown = if data.shown.is_finite() { data.shown.clamp(1.0, size.x) } else { size.x };
    Ok((Drawing { id: hex(&data.id), size, paper, items }, shown, hex(&data.pixels)))
}

/// The chunks of a PNG: name and data, up to the first that is damaged.
fn chunks(png: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut rest = png.strip_prefix(SIGNATURE).unwrap_or_default();
    std::iter::from_fn(move || {
        let (head, after) = rest.split_at_checked(8)?;
        let len = u32::from_be_bytes(head[..4].try_into().ok()?) as usize;
        let (data, after) = after.split_at_checked(len)?;
        rest = after.get(4..)?;
        Some((&head[4..], data))
    })
}

/// A number for the picture data, which changes when the picture does.
fn pixels(png: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (_, data) in chunks(png).filter(|(name, _)| *name == b"IDAT") {
        for b in data {
            h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// `png` with the drawing it shows inside. `shown`: how wide it shows at
/// its own size, in points.
pub fn embed(png: &[u8], drawing: &Drawing, shown: f32) -> io::Result<Vec<u8>> {
    let (head, rest) = png.split_at_checked(HEAD).filter(|(h, _)| h.starts_with(SIGNATURE)).ok_or_else(|| io::Error::other("The picture couldn't be made"))?;
    let json = to_json(drawing, shown, pixels(png))?;
    if json.len() > MAX_DATA {
        return Err(io::Error::other("The drawing is too large to save"));
    }
    let mut out = Vec::with_capacity(png.len() + json.len() + 12);
    out.extend_from_slice(head);
    out.extend_from_slice(&(json.len() as u32).to_be_bytes());
    let from = out.len();
    out.extend_from_slice(CHUNK);
    out.extend_from_slice(&json);
    let crc = crc32(&out[from..]);
    out.extend_from_slice(&crc.to_be_bytes());
    out.extend_from_slice(rest);
    Ok(out)
}

/// The drawing in a PNG file. `Ok(None)`: an ordinary picture.
pub fn read(png: &[u8]) -> io::Result<Option<Opened>> {
    let Some((_, json)) = chunks(png).find(|(name, _)| name == CHUNK) else { return Ok(None) };
    if json.len() > MAX_DATA {
        return Err(damaged());
    }
    // The chunk's checksum, right after its data.
    let start = json.as_ptr() as usize - png.as_ptr() as usize;
    let crc = png.get(start + json.len()..start + json.len() + 4).and_then(|c| c.try_into().ok()).map(u32::from_be_bytes);
    if crc != Some(crc32(&png[start - 4..start + json.len()])) {
        return Err(damaged());
    }
    let (drawing, shown, saved) = from_json(json)?;
    Ok(Some(Opened { drawing, shown, changed: saved != pixels(png) }))
}

/// Whether the file starts like a drawing's, reading only up to the
/// picture data. Other chunks may come first (another app's), a few of them.
pub fn is_drawing(file: &mut (impl Read + io::Seek)) -> bool {
    let mut look = || -> io::Result<bool> {
        let mut signature = [0; 8];
        file.read_exact(&mut signature)?;
        if signature != SIGNATURE {
            return Ok(false);
        }
        for _ in 0..32 {
            let mut head = [0; 8];
            file.read_exact(&mut head)?;
            match &head[4..] {
                name if name == CHUNK => return Ok(true),
                b"IDAT" | b"IEND" => return Ok(false),
                _ => {}
            }
            let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
            file.seek(io::SeekFrom::Current(i64::from(len) + 4))?;
        }
        Ok(false)
    };
    look().unwrap_or(false)
}

/// PNG's checksum.
fn crc32(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut bit = 0;
            while bit < 8 {
                c = if c & 1 == 1 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
                bit += 1;
            }
            table[i] = c;
            i += 1;
        }
        table
    };
    !bytes.iter().fold(!0, |c, b| TABLE[((c ^ u32::from(*b)) & 0xff) as usize] ^ (c >> 8))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// One of everything.
    pub fn sample() -> Drawing {
        let item = |shape, fill| Arc::new(Item { shape, color: Rgba([200, 30, 60, 255]), width: 3.0, dash: Dash::Solid, fill });
        let mut d = Drawing::new(vec2(300.0, 200.0), Paper { color: Rgba::WHITE, pattern: Pattern::Dots });
        let dots = [(10.0, 10.0, 1.0), (20.5, 30.2, 0.2), (60.0, 31.0, 0.8)];
        d.items = vec![
            item(Shape::Ink(dots.iter().map(|&(x, y, p)| Dot { at: pos2(x, y), press: (p * 255.0f32).round() / 255.0 }).collect()), None),
            item(Shape::Line { from: pos2(100.0, 20.0), to: pos2(180.0, 90.0), heads: [false, true] }, None),
            item(Shape::Form(Form::Ellipse, Rect::from_min_max(pos2(20.0, 100.0), pos2(90.0, 160.0))), Some(Rgba([0, 200, 0, 120]))),
        ];
        d.items.push(Arc::new(Item { dash: Dash::Dashed, ..(*d.items[1]).clone() }));
        d
    }

    fn png() -> Vec<u8> {
        crate::notes::images::test_png(9)
    }

    #[test]
    fn a_drawing_comes_back_from_its_picture_as_it_was() {
        let d = sample();
        let file = embed(&png(), &d, 250.0).unwrap();
        assert_eq!(read(&file).unwrap(), Some(Opened { drawing: d, shown: 250.0, changed: false }));
        assert!(is_drawing(&mut io::Cursor::new(&file)));
        // It is still the same picture for everything else.
        assert_eq!(image::load_from_memory(&file).unwrap(), image::load_from_memory(&png()).unwrap());
        // A plain picture isn't a drawing.
        assert_eq!(read(&png()).unwrap(), None);
        assert!(!is_drawing(&mut io::Cursor::new(png())));
    }

    #[test]
    fn a_picture_another_app_changed_is_noticed() {
        let file = embed(&png(), &sample(), 250.0).unwrap();
        let chunk = &file[HEAD..file.len() - (png().len() - HEAD)];
        let other = crate::notes::images::test_png(200);
        let mixed = [&other[..HEAD], chunk, &other[HEAD..]].concat();
        assert!(read(&mixed).unwrap().unwrap().changed);
    }

    #[test]
    fn a_drawing_from_a_newer_version_is_left_alone() {
        let json = String::from_utf8(to_json(&sample(), 9.0, 0).unwrap()).unwrap();
        assert!(from_json(json.replace("\"v\":1", "\"v\":2").as_bytes()).unwrap_err().to_string().contains("newer"));
        // So is one with something in it that this version doesn't know.
        assert!(from_json(json.replace("\"ellipse\"", "\"spiral\"").as_bytes()).is_err());
    }

    #[test]
    fn numbers_from_a_file_are_kept_within_bounds() {
        let json = br##"{"v":1,"w":1e30,"h":-5,"paper":"#ffffff","shown":1e30,"items":[
            {"k":"ink","c":"#000000","w":1e30,"p":[2147483647,-2147483648,2147483647,-2147483648,7]},
            {"k":"text","c":"#000000","w":0,"p":[1,1],"t":"a"}]}"##;
        let (d, shown, _) = from_json(json).unwrap();
        assert_eq!((d.size, shown), (vec2(super::super::MAX_SIDE, super::super::MIN_SIDE), super::super::MAX_SIDE));
        assert_eq!(d.items[0].width, 60.0);
        assert!(d.items[0].bounds().is_finite());
        for bad in ["", "{}", "[]", r##"{"v":1,"paper":"#ffffff","items":[{"k":"line","c":"#000000","p":[1,2]}]}"##, r##"{"v":1,"paper":"#é1é1"}"##] {
            assert!(from_json(bad.as_bytes()).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_damaged_file_never_stops_the_app() {
        let file = embed(&png(), &sample(), 250.0).unwrap();
        for end in 0..file.len() {
            let _ = read(&file[..end]);
            let _ = is_drawing(&mut io::Cursor::new(&file[..end]));
        }
        for i in 0..file.len() {
            for value in [0, 1, 0x7f, 0xff] {
                let mut bad = file.clone();
                bad[i] = value;
                let _ = read(&bad);
                let _ = is_drawing(&mut io::Cursor::new(&bad));
            }
        }
        // The same past the checksum.
        let json = to_json(&sample(), 250.0, 0).unwrap();
        for i in 0..json.len() {
            for value in [b'0', b'9', b'-', b'"', b'}'] {
                let mut bad = json.clone();
                bad[i] = value;
                let _ = from_json(&bad);
            }
        }
    }
}
