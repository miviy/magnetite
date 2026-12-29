//! Printing the open document.
//!
//! The document becomes a small HTML page: Markdown (and LaTeX, through its
//! reading view) as formatted text, plain text and code as they are written,
//! pictures embedded in the page. On macOS a text view lays the page out and
//! AppKit shows its own print panel over the window, with its preview,
//! printers and "Save as PDF". Elsewhere the page opens in the default
//! browser, which shows its print dialog at once.
//!
//! Nothing stays running: the panel belongs to AppKit, the browser to the
//! system. The browser's copy of the page is a private temporary file that a
//! later print removes once it is an hour old.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::bullets::ListLook;
use super::format::{self, Format};
use super::images::{links::Side, network, view};
use super::markdown::{self, html, Block};
use super::math;
use super::page::PaperMargins;
use crate::state::AppState;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::Access;
#[cfg(all(windows, test))]
pub(crate) use windows::{access_text, private_to_this_user as dir_is_private};

/// One picture larger than this is shown as its name.
const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
/// All the pictures of one page together.
const MAX_PAGE_IMAGE_BYTES: usize = 64 * 1024 * 1024;
/// The size of body text: points on paper (the CSS writes it in the
/// [`Medium`]'s unit).
pub(crate) const BODY_SIZE: f32 = 11.0;
/// Pages for the browser go in a folder of their own inside this one, in the
/// temporary folder (named for the user on Unix, where that is shared).
const PAGES_FOLDER: &str = "magnetite-print";
/// A page for the browser is removed by a later print once it is this old.
const KEEP_PAGES: Duration = Duration::from_secs(60 * 60);

/// How lengths in the page are written. AppKit's HTML reader turns a CSS
/// pixel into a point (1/72 inch), a browser prints one at 1/96 inch: the
/// page names its sizes in the unit that prints them at the intended size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Medium {
    /// AppKit's text view (macOS).
    TextView,
    /// A web browser.
    Browser,
}

impl Medium {
    fn unit(self) -> &'static str {
        match self {
            Self::TextView => "px",
            Self::Browser => "pt",
        }
    }
}

/// What a page is made for: what lays it out, the paper's margins, the look of
/// its lists, whether code is in colour and whether table columns are aligned.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Paper {
    pub medium: Medium,
    pub margins: PaperMargins,
    pub lists: ListLook,
    pub colour: bool,
    /// Table columns are where their divider row puts them.
    pub columns: bool,
    /// Text goes beside the pictures that have a side (in a browser: a macOS
    /// text view has no such thing).
    pub beside: bool,
}

impl Paper {
    /// The widest and tallest a picture prints, in CSS pixels: the text
    /// width of a Letter or A4 page, and less than a page's height so a
    /// picture never needs two pages.
    fn picture_box(self) -> (f32, f32) {
        let m = self.margins;
        let points = (588.0 - m.left - m.right, 668.0 - m.top - m.bottom);
        match self.medium {
            Medium::TextView => points,
            Medium::Browser => (points.0 * 4.0 / 3.0, points.1 * 4.0 / 3.0),
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The text of each note tests printed: nothing opens a print panel or
    /// a browser.
    pub(crate) static PRINTED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Print the open document once the editor has taken what was typed before
/// (on the next pass of the note page, or a few later; see `ui::leave`).
pub(crate) fn request(st: &mut AppState) {
    st.notes_ui.request_print_outside = st.outside.as_ref().map(|d| d.path.clone());
    st.notes_ui.request_print = st.open_note.as_ref().map(|n| n.rel.clone());
}

/// Print the open document, or say why it can't be printed.
pub(crate) fn print_open_note(st: &mut AppState) {
    let Some(note) = st.open_note.as_ref() else { return };
    let format = note.format().editing(st.settings.markdown_in_text);
    let (text, rel, root) = (note.text.clone(), note.rel.clone(), st.notes.root.clone());
    let named = [note.title().to_owned(), st.notes.label(&note.rel).into_owned()];
    print_text(st, &text, &rel, named, format, &root, st.note_look().lists);
}

/// Print the document open from another folder: its pictures are found
/// beside it, and it is titled by its file name.
pub(crate) fn print_outside(st: &mut AppState) {
    let Some(doc) = st.outside.as_ref() else { return };
    let format = doc.format().editing(st.settings.markdown_in_text);
    let (text, name, dir) = (doc.note.text.clone(), doc.name.clone(), doc.dir.clone());
    let lists = st.settings.note_look(Default::default()).lists;
    let named = [format::stem(&name).to_owned(), format::label(&name).to_owned()];
    print_text(st, &text, &name, named, format, &dir, lists);
}

/// Print `text`, a document at `rel` under `root` (which its picture links
/// are relative to), called `title` (`label` in lists), or say why it can't be printed.
#[cfg_attr(test, allow(unreachable_code, unused_variables))]
fn print_text(st: &mut AppState, text: &str, rel: &str, [title, label]: [String; 2], format: Format, root: &Path, lists: ListLook) {
    #[cfg(test)]
    return PRINTED.with_borrow_mut(|printed| printed.push(text.to_owned()));
    let (margins, colour, columns) = (st.settings.paper_margins, st.settings.code_blocks.highlight, st.settings.editor_align_columns);
    let beside = st.settings.image_beside;
    let html = |medium| page_named(text, rel, [&title, &label], format, root, Paper { medium, margins, lists, colour, columns, beside });
    let native = cfg!(target_os = "macos") && print_natively(&html(Medium::TextView), &label, margins).is_ok();
    if native {
        return;
    }
    match write_page(&std::env::temp_dir(), &html(Medium::Browser)) {
        // The opener is watched: if it can't open the page, a message says so.
        Ok(path) => super::ui::spawn_helper(st, super::ui::open_command(&path), "the page to print"),
        Err(e) => st.toast_err(format!("Could not prepare the page to print: {e}")),
    }
}

#[cfg(target_os = "macos")]
fn print_natively(html: &str, title: &str, margins: PaperMargins) -> Result<(), String> {
    macos::print(html, title, margins)
}

#[cfg(not(target_os = "macos"))]
fn print_natively(_html: &str, _title: &str, _margins: PaperMargins) -> Result<(), String> {
    Err("Printing goes through the browser here.".to_owned())
}

/// The whole page for the document at `rel` (under `root`), written as `text`
/// and read as `format` (Markdown, LaTeX, plain text or code), named as its
/// file is.
#[cfg(test)]
pub(crate) fn page(text: &str, rel: &str, format: Format, root: &Path, paper: Paper) -> String {
    page_named(text, rel, [format::stem(rel), format::label(rel)], format, root, paper)
}

/// The whole page for the document at `rel`, with its title and what lists
/// call it.
fn page_named(text: &str, rel: &str, [title, label]: [&str; 2], format: Format, root: &Path, paper: Paper) -> String {
    let medium = paper.medium;
    let mut budget = MAX_PAGE_IMAGE_BYTES;
    // Only a page with equations needs their fonts.
    let mut printer = None;
    let mut content = String::with_capacity(text.len() * 2 + 256);
    let mut markdown_page = |source: &str, content: &mut String| {
        if !starts_with_heading(source) {
            content.push_str("<h1 class=\"title\">");
            content.push_str(&html::escape(title));
            content.push_str("</h1>\n");
        }
        content.push_str(&html::body(source, paper.lists, paper.colour, paper.columns, &mut |wanted| match wanted {
            html::Wanted::Image(alt, dest) => picture(source, alt, dest, root, rel, paper, &mut budget),
            html::Wanted::Equation { tex, display, heading } => {
                equation(printer.get_or_insert_with(math::Printer::new), tex, display, heading, paper, &mut budget)
            }
        }));
    };
    match format {
        Format::Markdown => markdown_page(text, &mut content),
        Format::Latex => markdown_page(&super::latex::Reading::new(text).markdown, &mut content),
        Format::Text | Format::Code(_) => {
            let class = if format == Format::Text { "text" } else { "code" };
            content.push_str("<p class=\"file\">");
            content.push_str(&html::escape(label));
            // Every space and line break as written. HTML drops a line break
            // right after `<pre>`: this one goes, and a first blank line stays.
            content.push_str(&format!("</p>\n<pre class=\"{class}\">\n"));
            html::code(&mut content, text, format.language().filter(|_| paper.colour));
            content.push_str("</pre>\n");
        }
    }
    let browser = medium == Medium::Browser;
    if content.contains(html::AT_SIDE) {
        // An item beside a picture keeps its mark off the picture: its
        // indent is room inside it. Quotes in text are escaped, so only
        // the page's own styles read like this.
        content = content.replace("style=\"margin-left:", "style=\"padding-left:");
    }
    let mut out = String::with_capacity(content.len() + CSS.len() + 1024);
    out.push_str("<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\">\n<title>");
    out.push_str(&html::escape(label));
    out.push_str("</title>\n<style>\n");
    let m = paper.margins;
    out.push_str(&format!("@page {{ margin: {}pt {}pt {}pt {}pt; }}\n", m.top, m.right, m.bottom, m.left));
    out.push_str(&CSS.replace("{body}", &BODY_SIZE.to_string()).replace("{u}", medium.unit()));
    if browser {
        out.push_str(BROWSER_CSS);
    }
    out.push_str("</style>\n</head>\n<body>\n");
    if browser {
        out.push_str(BROWSER_BAR);
    }
    out.push_str(&content);
    if browser {
        out.push_str(BROWSER_SCRIPT);
    }
    out.push_str("</body></html>\n");
    out
}

/// The first line with text, outside code, is a heading: the page needs no
/// title of its own.
fn starts_with_heading(text: &str) -> bool {
    text.lines().find(|l| !l.trim().is_empty()).is_some_and(|l| matches!(markdown::classify(l).kind, Block::Heading(_)))
}

/// The `<img>` for an equation, standing on its line of text. `None` (its
/// source is shown instead) when it can't be read or the page is full.
fn equation(printer: &mut math::Printer, tex: &str, display: bool, heading: u8, paper: Paper, budget: &mut usize) -> Option<String> {
    let size = match heading {
        0 => BODY_SIZE,
        1 => 20.0,
        2 => 16.0,
        3 => 13.5,
        _ => 12.0,
    };
    if *budget == 0 {
        return None;
    }
    let m = paper.margins;
    let picture = printer.picture(tex, display, size, 588.0 - m.left - m.right)?;
    // Drawing takes time also where a picture is mostly empty. Once the page
    // is full, no more are drawn.
    let left = budget.checked_sub(picture.png.len().max(picture.pixels / 8));
    *budget = left.unwrap_or(0);
    left?;
    let u = paper.medium.unit();
    let mut img = String::with_capacity(picture.png.len() * 4 / 3 + 256);
    img.push_str("<img src=\"data:image/png;base64,");
    base64(&picture.png, &mut img);
    img.push_str("\" alt=\"");
    img.push_str(&html::escape(tex.trim()));
    let (w, h, drop, pad) = (picture.size.x, picture.size.y, picture.depth, picture.pad);
    if paper.medium == Medium::TextView {
        img.push_str(&format!("\" width=\"{w:.1}\" height=\"{h:.1}"));
    }
    img.push_str(&format!("\" style=\"width:{w:.2}{u};height:{h:.2}{u};vertical-align:-{drop:.2}{u};margin:0 -{pad:.2}{u}\">"));
    Some(img)
}

/// The `<img>` for an image embed of the note: its file inside the page as a
/// data URL, sized to fit the page. `None` (its alt text is shown instead)
/// for web images, ones on another computer (see `network`), missing or unreadable files, kinds of file a page can't
/// show, files too large to embed and, for AppKit, pictures whose size can't
/// be read.
fn picture(source: &str, alt: &str, dest: &str, root: &Path, rel: &str, paper: Paper, budget: &mut usize) -> Option<String> {
    let embed = view::embed_in(source, alt, dest, root, rel)?;
    let file = embed.file.as_deref()?;
    let mime = image_type(file)?;
    if network::elsewhere(file, root) {
        return None;
    }
    let meta = fs::metadata(file).ok()?;
    // A special file (a pipe or a device) could block or never end.
    if !meta.is_file() {
        return None;
    }
    // Too big for what the page has left: not even read.
    let limit = MAX_IMAGE_BYTES.min(*budget as u64);
    if meta.len() > limit {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    // Bounded, in case the file grew since.
    fs::File::open(file).ok()?.take(limit + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > limit {
        return None;
    }
    // Read is read, shown or not: a note can't make the page read a file
    // over and over.
    *budget -= bytes.len();
    let natural = if mime == "image/svg+xml" { svg_size(&bytes) } else { picture_size(&bytes) };
    let medium = paper.medium;
    let room = paper.picture_box();
    let side = embed.shown.side.filter(|_| paper.beside && medium == Medium::Browser && !embed.cell);
    let size = natural.and_then(|(w, h)| fit(w, h, embed.shown.width.or(side.map(|_| room.0 * f32::from(view::BESIDE_PCT) / 100.0)), room));
    // AppKit would draw a picture of unknown size at whatever size it has.
    if size.is_none() && medium == Medium::TextView {
        return None;
    }
    let (alt, _) = super::images::links::read_alt(alt, embed.cell);
    let mut img = String::with_capacity(bytes.len() * 4 / 3 + 128);
    img.push_str(match side {
        Some(Side::Left) => "<img class=\"left\" src=\"data:",
        Some(Side::Right) => "<img class=\"right\" src=\"data:",
        None => "<img src=\"data:",
    });
    img.push_str(mime);
    img.push_str(";base64,");
    base64(&bytes, &mut img);
    img.push_str("\" alt=\"");
    img.push_str(&html::escape(alt.trim()));
    img.push('"');
    match size {
        // The browser works the height out from the width, which is rounded:
        // it may not grow past the height that fits.
        Some((w, h)) if medium == Medium::Browser => {
            img.push_str(&format!(" width=\"{w}\" height=\"{h}\" style=\"max-height:{h}px\""));
        }
        Some((w, h)) => img.push_str(&format!(" width=\"{w}\" height=\"{h}\"")),
        // A browser keeps the picture's shape inside both limits.
        None => {
            let width = embed.shown.width.filter(|x: &f32| x.is_finite() && *x >= 1.0).map_or(room.0, |x| x.min(room.0));
            img.push_str(&format!(" style=\"max-width:{width:.0}px;max-height:{:.0}px\"", room.1));
        }
    }
    img.push('>');
    Some(img)
}

/// The size a picture shows at: its stored size, turned a quarter where its
/// EXIF orientation says so (as photos from a phone often are).
fn picture_size(bytes: &[u8]) -> Option<(u32, u32)> {
    use image::metadata::Orientation;
    use image::ImageDecoder;
    let mut decoder = image::ImageReader::new(io::Cursor::new(bytes)).with_guessed_format().ok()?.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    let turned = matches!(
        decoder.orientation().unwrap_or(Orientation::NoTransforms),
        Orientation::Rotate90 | Orientation::Rotate270 | Orientation::Rotate90FlipH | Orientation::Rotate270FlipH
    );
    Some(if turned { (h, w) } else { (w, h) })
}

/// The size an SVG file gives itself: its `width` and `height` (plain
/// numbers or pixels), else its `viewBox`. `None` for other units, such as
/// percentages, and for a file it can't read.
fn svg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    // The root element comes first, after a short prologue at most.
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(8 * 1024)]);
    let start = head.find("<svg")?;
    let tag = &head[start..start + head[start..].find('>')?];
    let attr = |name: &str| -> Option<&str> {
        let mut rest = tag;
        loop {
            let at = rest.find(name)?;
            let before = rest[..at].chars().next_back();
            rest = &rest[at + name.len()..];
            let after = rest.trim_start();
            if before.is_some_and(char::is_whitespace) && after.starts_with('=') {
                let value = after[1..].trim_start();
                let quote = value.chars().next().filter(|c| *c == '"' || *c == '\'')?;
                let value = &value[1..];
                return Some(&value[..value.find(quote)?]);
            }
        }
    };
    let length = |v: &str| -> Option<f32> {
        let v = v.trim();
        v.strip_suffix("px").unwrap_or(v).trim().parse::<f32>().ok().filter(|x| x.is_finite() && *x >= 1.0)
    };
    let (w, h) = match (attr("width").and_then(length), attr("height").and_then(length)) {
        (Some(w), Some(h)) => (w, h),
        _ => {
            let view: Vec<f32> = attr("viewBox")?.split([' ', ',']).filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect();
            match view[..] {
                [_, _, w, h] if w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0 => (w, h),
                _ => return None,
            }
        }
    };
    Some((w.min(1e6).round() as u32, h.min(1e6).round() as u32))
}

/// The size a `w`×`h` picture prints at: never enlarged, no wider than the
/// width written in the note (`![photo|300](…)`), and inside `room`.
fn fit(w: u32, h: u32, width: Option<f32>, room: (f32, f32)) -> Option<(u32, u32)> {
    if w == 0 || h == 0 {
        return None;
    }
    let (wf, hf) = (w as f32, h as f32);
    let mut scale = (room.0 / wf).min(room.1 / hf).min(1.0);
    if let Some(width) = width.filter(|x| x.is_finite() && *x >= 1.0) {
        scale = scale.min(width / wf);
    }
    Some(((wf * scale).round().max(1.0) as u32, (hf * scale).round().max(1.0) as u32))
}

/// The MIME type of a picture file a page can show, by its extension.
fn image_type(file: &Path) -> Option<&'static str> {
    let ext = file.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "heic" | "heif" if cfg!(target_os = "macos") => "image/heic",
        "tif" | "tiff" if cfg!(target_os = "macos") => "image/tiff",
        _ => return None,
    })
}

/// Standard base64 with padding, appended to `out`.
pub(crate) fn base64(bytes: &[u8], out: &mut String) {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        for (i, shift) in [18u32, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> shift) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
}

/// Write the page into a new folder that only this user can read, inside
/// [`pages_folder`], after removing pages from earlier prints that are over
/// an hour old. If the page can't be written whole, nothing of it stays.
fn write_page(temp: &Path, html: &str) -> io::Result<PathBuf> {
    let pages = pages_folder(temp)?;
    remove_old_pages(&pages, KEEP_PAGES);
    let dir = private_dir(&pages)?;
    let path = dir.join("page.html");
    let written = fs::OpenOptions::new().write(true).create_new(true).open(&path).and_then(|mut file| file.write_all(html.as_bytes()));
    if let Err(e) = written {
        let _ = fs::remove_dir_all(&dir);
        return Err(e);
    }
    Ok(path)
}

/// The folder of `temp` that holds printed pages and nothing else, made if
/// it is missing. It must be a real folder (not a link) that this user owns
/// and only this user can open: on a shared temporary folder, one that
/// someone else made first is refused.
fn pages_folder(temp: &Path) -> io::Result<PathBuf> {
    #[cfg(unix)]
    // SAFETY: geteuid has no preconditions and cannot fail.
    let dir = temp.join(format!("{PAGES_FOLDER}-{}", unsafe { libc::geteuid() }));
    #[cfg(not(unix))]
    let dir = temp.join(PAGES_FOLDER);
    match new_private_dir(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || !private_to_this_user(&dir, &meta) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{} isn\u{2019}t a private folder of yours", dir.display())));
    }
    Ok(dir)
}

/// Make the folder `dir`, which only this user can open (also used for
/// update staging folders). An existing folder is an `AlreadyExists` error.
#[cfg(unix)]
pub(crate) fn new_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(dir)
}

#[cfg(windows)]
pub(crate) fn new_private_dir(dir: &Path) -> io::Result<()> {
    windows::create_private_dir(dir)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn new_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir(dir)
}

/// A new, empty folder in `pages`. Creating it (never reusing one) means
/// nothing can have been put in it first.
fn private_dir(pages: &Path) -> io::Result<PathBuf> {
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    for attempt in 0..16u32 {
        let dir = pages.join(format!("{}-{stamp:x}-{attempt}", std::process::id()));
        match new_private_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free name for a temporary folder"))
}

/// Remove the folders of pages printed more than `age` ago from `pages`
/// (best effort): only folders named the way [`private_dir`] names them.
fn remove_old_pages(pages: &Path, age: Duration) {
    let Ok(entries) = fs::read_dir(pages) else { return };
    for entry in entries.flatten() {
        if !entry.file_name().to_str().is_some_and(is_page_folder_name) {
            continue;
        }
        // The entry itself, not where a link would lead.
        let Ok(meta) = entry.metadata() else { continue };
        let old = meta.modified().ok().and_then(|m| m.elapsed().ok()).is_some_and(|e| e >= age);
        if meta.is_dir() && old {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// A process id, a hexadecimal time and an attempt number, as
/// [`private_dir`] names its folders.
fn is_page_folder_name(name: &str) -> bool {
    let parts: Vec<&str> = name.split('-').collect();
    matches!(parts[..], [pid, stamp, attempt]
        if !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit())
            && !stamp.is_empty() && stamp.bytes().all(|b| b.is_ascii_hexdigit())
            && !attempt.is_empty() && attempt.bytes().all(|b| b.is_ascii_digit()))
}

/// The folder `dir` (with `meta`) is this user's, and no one else can open it.
#[cfg(unix)]
fn private_to_this_user(_dir: &Path, meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    meta.uid() == me && meta.mode() & 0o777 == 0o700
}

#[cfg(windows)]
fn private_to_this_user(dir: &Path, _meta: &fs::Metadata) -> bool {
    windows::private_to_this_user(dir)
}

#[cfg(not(any(unix, windows)))]
fn private_to_this_user(_dir: &Path, _meta: &fs::Metadata) -> bool {
    true
}

/// The look of the printed page. `{u}` is the [`Medium`]'s unit, `{body}`
/// the size of body text.
const CSS: &str = r#"html, body { background: #fff; }
body { margin: 0; color: #000; -webkit-print-color-adjust: exact; print-color-adjust: exact; font-family: -apple-system, "Helvetica Neue", Helvetica, "Segoe UI", Arial, sans-serif; font-size: {body}{u}; line-height: 1.4; }
h1, h2, h3, h4, h5, h6 { color: #000; line-height: 1.2; margin: 0.9em 0 0.35em 0; page-break-after: avoid; break-after: avoid; }
h1 { font-size: 20{u}; }
h2 { font-size: 16{u}; }
h3 { font-size: 13.5{u}; }
h4, h5, h6 { font-size: 12{u}; }
.h1, .h2, .h3, .h4, .h5, .h6 { font-weight: bold; }
.h1 { font-size: 20{u}; }
.h2 { font-size: 16{u}; }
.h3 { font-size: 13.5{u}; }
p { margin: 0 0 0.3em 0; }
.gap { font-size: 5{u}; line-height: 1; }
p.item { margin-top: 0; margin-bottom: 0.2em; }
p.done { color: #666; }
table.quote { border-collapse: collapse; margin: 0 0 0.6em 0; }
table.quote td { border: 0; border-left: 3{u} solid #999; padding: 1{u} 0 1{u} 0.8em; color: #333; font-style: italic; }
pre { white-space: pre-wrap; word-wrap: break-word; margin: 0 0 0.8em 0; }
pre.code, code { font-family: Menlo, Consolas, "DejaVu Sans Mono", "Liberation Mono", monospace; }
pre.code { font-size: 9.5{u}; background: #f3f3f3; padding: 6{u} 8{u}; }
pre.text { font-family: inherit; font-size: {body}{u}; }
code { font-size: 0.9em; background: #f0f0f0; }
pre code { font-size: 1em; background: transparent; }
.c { color: #666; }
.s, .a { color: #20692c; }
.n { color: #944400; }
.k { color: #7728a8; }
.t { color: #0a6270; }
.f { color: #1d4db3; }
.r { color: #ab231b; }
mark { background: #ffe584; color: #000; }
a, u { color: #0b4fa8; text-decoration: underline; }
table { border-collapse: collapse; margin: 0 0 0.8em 0; }
th, td { border: 1{u} solid #999; padding: 3{u} 6{u}; text-align: left; vertical-align: top; }
th { background: #f0f0f0; }
hr { border: 0; border-top: 1{u} solid #999; margin: 0.8em 0; }
img { max-width: 100%; height: auto; object-fit: contain; }
p.equation { text-align: center; }
.image { color: #666; font-style: italic; }
.file { color: #666; font-size: 9{u}; margin-bottom: 0.8em; }
"#;

/// The browser shows the page with a short note above it; paper doesn't.
const BROWSER_CSS: &str = r#"@media screen { body { max-width: 46em; margin: 1.5em auto; padding: 0 1em; } }
p.item .mark { display: inline-block; text-indent: 0; }
p.item { display: flow-root; }
img.left { float: left; margin: 0.2em 0.9em 0.35em 0; }
img.right { float: right; margin: 0.2em 0 0.35em 0.9em; }
table:not(.quote), pre, hr { clear: both; }
.screen { font-size: 10pt; color: #444; background: #f3f3f3; border-radius: 6px; padding: 8px 12px; margin-bottom: 1.5em; }
.screen button { margin-left: 8px; }
@media print { .screen { display: none; } }
"#;

const BROWSER_BAR: &str = "<div class=\"screen\">Magnetite opened this page to print it. \
If the print dialog didn\u{2019}t open, press Ctrl+P (\u{2318}P on a Mac). \
<button type=\"button\" onclick=\"window.print()\">Print</button></div>\n";

/// Opens the print dialog once the page and its pictures have loaded. It is
/// the page's only script, and fixed: the note's text is all escaped.
const BROWSER_SCRIPT: &str =
    "<script>window.addEventListener(\"load\", function () { setTimeout(function () { window.print(); }, 150); });</script>\n";

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::notes::print) fn on(medium: Medium) -> Paper {
        Paper { medium, margins: PaperMargins::default(), lists: ListLook::default(), colour: true, columns: true, beside: true }
    }

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("magnetite-print-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn base64_matches_the_standard_alphabet_and_padding() {
        let enc = |b: &[u8]| {
            let mut s = String::new();
            base64(b, &mut s);
            s
        };
        assert_eq!(enc(b""), "");
        assert_eq!(enc(b"f"), "Zg==");
        assert_eq!(enc(b"fo"), "Zm8=");
        assert_eq!(enc(b"foo"), "Zm9v");
        assert_eq!(enc(b"foobar"), "Zm9vYmFy");
        assert_eq!(enc(&[0xff, 0xfe, 0x00, 0x3e]), "//4APg==");
    }

    #[test]
    fn pictures_shrink_to_the_page_and_the_written_width_but_never_grow() {
        assert_eq!(fit(200, 100, None, (480.0, 560.0)), Some((200, 100)));
        assert_eq!(fit(2400, 1200, None, (480.0, 560.0)), Some((480, 240)));
        assert_eq!(fit(1000, 3000, None, (480.0, 560.0)), Some((187, 560)));
        assert_eq!(fit(1000, 500, Some(300.0), (480.0, 560.0)), Some((300, 150)));
        assert_eq!(fit(100, 50, Some(300.0), (480.0, 560.0)), Some((100, 50)));
        assert_eq!(fit(0, 50, None, (480.0, 560.0)), None);
        assert_eq!(fit(100, 50, Some(f32::NAN), (480.0, 560.0)), Some((100, 50)));
    }

    #[test]
    fn a_markdown_page_has_a_title_unless_it_starts_with_a_heading() {
        let root = Path::new("/nowhere");
        let page_of = |text: &str| page(text, "School/Week 1.md", Format::Markdown, root, on(Medium::Browser));
        let titled = page_of("- [ ] read chapter 2\n");
        assert!(titled.contains("<title>Week 1</title>"), "{titled}");
        assert!(titled.contains("<h1 class=\"title\">Week 1</h1>"));
        assert!(titled.contains("\u{2610}\u{a0}</span>read chapter 2"));
        let headed = page_of("\n# Biology\ntext\n");
        assert!(!headed.contains("class=\"title\""));
        assert!(headed.contains("<h1>Biology</h1>"));
    }

    #[test]
    fn the_page_is_measured_for_where_it_prints() {
        let root = Path::new("/nowhere");
        let browser = page("x", "A.md", Format::Markdown, root, on(Medium::Browser));
        assert!(browser.contains("font-size: 11pt"));
        assert!(browser.contains("window.print()"));
        assert!(browser.contains("@media print { .screen { display: none; } }"));
        let mac = page("x", "A.md", Format::Markdown, root, on(Medium::TextView));
        assert!(mac.contains("font-size: 11px"));
        assert!(!mac.contains("<script"));
        assert!(!mac.contains("{u}"));
    }

    #[test]
    fn the_paper_margins_go_on_the_page_and_leave_pictures_the_rest() {
        let root = Path::new("/nowhere");
        let margins = PaperMargins { left: 72.0, right: 36.0, top: 18.5, bottom: 0.0 };
        let paper = Paper { margins, ..on(Medium::Browser) };
        let html = page("x", "A.md", Format::Markdown, root, paper);
        assert!(html.contains("@page { margin: 18.5pt 36pt 0pt 72pt; }"), "{html}");
        assert_eq!(on(Medium::TextView).picture_box(), (480.0, 560.0));
        assert_eq!(on(Medium::Browser).picture_box().0, 640.0);
        assert_eq!(Paper { margins, ..on(Medium::TextView) }.picture_box(), (480.0, 649.5));
        // The widest margins still leave a picture room.
        let widest = PaperMargins { left: 180.0, right: 180.0, top: 180.0, bottom: 180.0 };
        assert!(widest.valid());
        assert_eq!(Paper { margins: widest, ..on(Medium::TextView) }.picture_box(), (228.0, 308.0));
    }

    #[test]
    fn code_and_plain_text_print_exactly_as_written() {
        let root = Path::new("/nowhere");
        let rust = |colour| page("fn main() {\n    if a < b && c { }  \n}\n\n", "src/main.rs", Format::of("main.rs").unwrap(), root, Paper { colour, ..on(Medium::Browser) });
        let code = rust(false);
        assert!(code.contains("<p class=\"file\">main.rs</p>"), "{code}");
        // Trailing spaces and the blank line at the end are kept.
        assert!(code.contains("<pre class=\"code\">\nfn main() {\n    if a &lt; b &amp;&amp; c { }  \n}\n\n</pre>"), "{code}");
        let code = rust(true);
        let main = "<span class=\"k\">fn</span> <span class=\"f\">main</span>() {\n    <span class=\"k\">if</span> a &lt; b &amp;&amp; c { }  \n}\n\n";
        assert!(code.contains(&format!("<pre class=\"code\">\n{main}</pre>")), "{code}");
        let text = page("# not a heading here", "List.txt", Format::Text, root, on(Medium::Browser));
        assert!(text.contains("<pre class=\"text\">\n# not a heading here</pre>"));
        // The line break HTML drops after `<pre>` is not the note's own.
        let blank_first = page("\nafter a blank line\n", "List.txt", Format::Text, root, on(Medium::TextView));
        assert!(blank_first.contains("<pre class=\"text\">\n\nafter a blank line\n</pre>"), "{blank_first}");
        assert!(text.contains("<title>List.txt</title>"));
    }

    #[test]
    fn latex_prints_through_its_reading_view() {
        let root = Path::new("/nowhere");
        let tex = "\\documentclass{article}\n\\begin{document}\n\\section{Results}\nWe found \\textbf{three} things.\n\\end{document}\n";
        let out = page(tex, "Paper.tex", Format::Latex, root, on(Medium::Browser));
        assert!(out.contains(">Results</h"), "{out}");
        assert!(out.contains("<b>three</b>"), "{out}");
        assert!(!out.contains("documentclass"));
    }

    #[test]
    fn pictures_are_embedded_from_the_notes_folder_and_others_show_their_name() {
        let root = tmp("pictures");
        fs::create_dir_all(root.join("School/Week 1.assets")).unwrap();
        fs::write(root.join("School/Week 1.assets/cell.png"), crate::notes::images::test_png(1)).unwrap();
        fs::write(root.join("School/notes.pdf"), b"%PDF").unwrap();
        let text = "# Cells\n![A cell](<Week 1.assets/cell.png>)\n![Paper](notes.pdf)\n![Missing](gone.png)\n![Web](https://example.com/a.png)\n";
        let out = page(text, "School/Week 1.md", Format::Markdown, &root, on(Medium::TextView));
        assert!(out.contains("<img src=\"data:image/png;base64,iVBORw0KGgo"), "{out}");
        assert!(out.contains("alt=\"A cell\" width=\""), "{out}");
        for name in ["Paper", "Missing", "Web"] {
            assert!(out.contains(&format!("<span class=\"image\">[{name}]</span>")), "{name}: {out}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn equations_print_as_pictures_that_stand_on_the_line() {
        let text = "# On $x$\nSo $\\frac{a}{b}$ and $\\nope$ for $5 or $6.\n$$\ny\n$$\n";
        let root = std::env::temp_dir();
        for (medium, unit) in [(Medium::Browser, "pt"), (Medium::TextView, "px")] {
            let out = page(text, "a.md", Format::Markdown, &root, on(medium));
            assert_eq!(out.matches("<img src=\"data:image/png;base64,iVBORw0KGgo").count(), 3, "{out}");
            assert!(out.contains("alt=\"\\frac{a}{b}\""));
            assert!(out.contains(&format!("{unit};vertical-align:-")));
            assert!(out.contains("<code>\\nope</code> for $5 or $6."), "{out}");
            if medium == Medium::TextView {
                // AppKit has only whole points.
                assert!(html::picture_sizes(&out).all(|s| s.width > 0.0 && s.height > 0.0 && s.width.fract() == 0.0 && s.height.fract() == 0.0 && s.closer > 0.0), "{out}");
            }
        }
        // As text when equations are off.
        math::dollars::enable(false);
        let out = page(text, "a.md", Format::Markdown, &root, on(Medium::Browser));
        math::dollars::enable(true);
        assert!(!out.contains("<img") && out.contains("$\\frac{a}{b}$"), "{out}");
    }

    #[test]
    fn a_full_page_draws_no_more_equations() {
        let mut printer = math::Printer::new();
        let mut one = |tex: &str, budget: &mut usize| equation(&mut printer, tex, false, 0, on(Medium::Browser), budget).is_some();
        let mut budget = 1_000_000;
        assert!(one("x", &mut budget) && budget < 1_000_000);
        budget = 10;
        assert!(!one("x", &mut budget));
        assert_eq!(budget, 0);
        assert!(!one("x", &mut budget));
        // Room is something to print too.
        assert!(one(r"\phantom{x}", &mut 1_000_000));
        assert!(!one("{}", &mut 1_000_000));
    }

    #[test]
    fn text_goes_beside_a_picture_at_a_side_in_the_browser() {
        let root = tmp("beside");
        fs::write(root.join("cell.png"), crate::notes::images::test_png(1)).unwrap();
        let text = "![A cell|left|300](cell.png)\nText beside it\n  - item\n\n| ![In a row\\|right](cell.png) |\n| --- |\n";
        let show = |paper| page(text, "N.md", Format::Markdown, &root, paper);
        let out = show(on(Medium::Browser));
        assert_eq!((out.matches("<img class=\"left\"").count(), out.matches("<img class=\"right\"").count()), (1, 0), "{out}");
        assert!(out.contains("alt=\"A cell\"") && out.contains("alt=\"In a row\""), "the side is no part of the text: {out}");
        assert!(!out.contains("<p><img class"), "it is no line of the text: {out}");
        assert!(out.contains("style=\"padding-left:") && !out.contains("style=\"margin-left:"));
        // Each picture is read once, whichever way it goes.
        for paper in [on(Medium::TextView), on(Medium::Browser)] {
            let mut read = 0;
            html::body("![a](a.png)\n![b|left](b.png)\n![c](c.png) ![d|right](d.png)\n", paper.lists, true, true, &mut |_| {
                read += 1;
                Some("<img>".into())
            });
            assert_eq!(read, 4);
        }
        // On a line of its own on a Mac, and with the setting off.
        for paper in [on(Medium::TextView), Paper { beside: false, ..on(Medium::Browser) }] {
            let out = show(paper);
            assert!(!out.contains("<img class") && out.contains("alt=\"A cell\"") && !out.contains("style=\"padding-left:"), "{out}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn svg_pictures_are_sized_from_their_own_attributes() {
        assert_eq!(svg_size(br#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" width="300px" height='150'>"#), Some((300, 150)));
        // Other units fall back to the view box; a stroke width is not a width.
        assert_eq!(svg_size(br#"<svg stroke-width="3" width="100%" viewBox="0 0 40.4 20">"#), Some((40, 20)));
        assert_eq!(svg_size(br#"<svg width="10em">"#), None);
        assert_eq!(svg_size(b"not a picture"), None);

        let root = tmp("svg");
        fs::create_dir_all(root.join("a")).unwrap();
        fs::write(root.join("a/big.svg"), br#"<svg xmlns="http://www.w3.org/2000/svg" width="3000" height="6000"></svg>"#).unwrap();
        fs::write(root.join("a/loose.svg"), br#"<svg xmlns="http://www.w3.org/2000/svg"></svg>"#).unwrap();
        let text = "# Shapes\n![Big](big.svg)\n![Loose|200](loose.svg)\n";
        let mac = page(text, "a/Shapes.md", Format::Markdown, &root, on(Medium::TextView));
        // Fitted to the page: 560 tall at most.
        assert!(mac.contains("alt=\"Big\" width=\"280\" height=\"560\""), "{mac}");
        // AppKit can't be given a size for it: its name prints instead.
        assert!(mac.contains("<span class=\"image\">[Loose]</span>"), "{mac}");
        let browser = page(text, "a/Shapes.md", Format::Markdown, &root, on(Medium::Browser));
        assert!(browser.contains("alt=\"Loose\" style=\"max-width:200px;max-height:747px\""), "{browser}");
        // A browser rounds its own way from the width: the height is capped.
        assert!(browser.contains("alt=\"Big\" width=\"373\" height=\"747\" style=\"max-height:747px\""), "{browser}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_picture_that_cant_be_shown_still_counts_against_the_page() {
        let root = tmp("budget");
        fs::create_dir_all(root.join("a")).unwrap();
        fs::write(root.join("a/loose.svg"), br#"<svg xmlns="http://www.w3.org/2000/svg"></svg>"#).unwrap();
        let len = fs::metadata(root.join("a/loose.svg")).unwrap().len() as usize;
        let source = "![Loose](loose.svg)\n";
        let mut budget = 1000;
        // AppKit can't size it, so its name prints, but it was read.
        let (alt, dest) = (&source[2..7], &source[9..18]);
        assert_eq!(picture(source, alt, dest, &root, "a/Shapes.md", on(Medium::TextView), &mut budget), None);
        assert_eq!(budget, 1000 - len);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_photo_turned_by_its_exif_orientation_prints_at_the_shape_it_shows() {
        use image::ImageEncoder;
        // A big-endian TIFF block with one entry: orientation 6 (turn right).
        let exif = [b"MM\0*\0\0\0\x08\0\x01".as_slice(), &[0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0], &[0, 0, 0, 0]].concat();
        let mut jpeg = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new(&mut jpeg);
        encoder.set_exif_metadata(exif).unwrap();
        encoder.write_image(&[200; 40 * 20 * 3], 40, 20, image::ExtendedColorType::Rgb8).unwrap();
        assert_eq!(picture_size(&jpeg), Some((20, 40)));
        assert_eq!(picture_size(&crate::notes::images::test_png(1)), Some((1, 1)));
        assert_eq!(picture_size(b"not a picture"), None);
    }

    #[test]
    fn a_page_for_the_browser_goes_in_a_new_private_folder_and_old_ones_go() {
        let temp = tmp("pages");
        let first = write_page(&temp, "<p>one</p>").unwrap();
        let second = write_page(&temp, "<p>two</p>").unwrap();
        assert_ne!(first.parent(), second.parent());
        assert_eq!(fs::read_to_string(&second).unwrap(), "<p>two</p>");
        // Both in the one folder kept for pages.
        let pages = pages_folder(&temp).unwrap();
        assert_eq!(first.parent().unwrap().parent(), Some(pages.as_path()));
        assert_eq!(pages.parent(), Some(temp.as_path()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in [pages.as_path(), second.parent().unwrap()] {
                let mode = fs::metadata(dir).unwrap().permissions().mode();
                assert_eq!(mode & 0o077, 0, "only the user can read {}", dir.display());
            }
        }
        #[cfg(windows)]
        for dir in [pages.as_path(), second.parent().unwrap()] {
            assert!(windows::private_to_this_user(dir), "only the user can open {}", dir.display());
        }
        // Folders from prints an hour old are removed. Nothing else is, even
        // a folder named like a page's outside the folder for pages.
        fs::write(pages.join("unrelated.txt"), b"x").unwrap();
        fs::create_dir_all(pages.join("notes")).unwrap();
        fs::create_dir_all(temp.join("123-abc-0")).unwrap();
        fs::create_dir_all(temp.join("magnetite-print-123-abc-0")).unwrap();
        remove_old_pages(&pages, Duration::ZERO);
        assert!(!first.exists() && !second.exists());
        for kept in [pages.join("unrelated.txt"), pages.join("notes"), temp.join("123-abc-0"), temp.join("magnetite-print-123-abc-0")] {
            assert!(kept.exists(), "{}", kept.display());
        }
        assert!(is_page_folder_name("123-18efcef2256e22d4-0"));
        for name in ["", "1-2", "1-zz-0", "1-a-0-x", "x-a-0", "notes"] {
            assert!(!is_page_folder_name(name), "{name}");
        }
        let _ = fs::remove_dir_all(&temp);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_for_pages_that_others_can_open_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tmp("shared");
        let pages = pages_folder(&temp).unwrap();
        fs::set_permissions(&pages, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(write_page(&temp, "<p>x</p>").is_err());
        assert_eq!(fs::read_dir(&pages).unwrap().count(), 0, "nothing was written");
        let _ = fs::remove_dir_all(&temp);
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_for_pages_that_others_can_open_is_refused() {
        let temp = tmp("shared");
        // Open to everyone, as a shared temporary folder might pass on.
        windows::create_dir_with(&temp.join(PAGES_FOLDER), "D:P(A;OICI;FA;;;WD)").unwrap();
        assert!(!windows::private_to_this_user(&temp.join(PAGES_FOLDER)));
        assert!(write_page(&temp, "<p>x</p>").is_err());
        assert_eq!(fs::read_dir(temp.join(PAGES_FOLDER)).unwrap().count(), 0, "nothing was written");
        // A folder of this user's that also lets others in is refused too.
        let mixed = temp.join("mixed");
        windows::create_private_dir(&mixed).unwrap();
        assert!(windows::private_to_this_user(&mixed));
        fs::remove_dir(&mixed).unwrap();
        windows::create_dir_with(&mixed, "D:P(A;OICI;FA;;;OW)(A;OICI;FR;;;WD)").unwrap();
        assert!(!windows::private_to_this_user(&mixed));
        let _ = fs::remove_dir_all(&temp);
    }
}
