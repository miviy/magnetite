//! Image links as Markdown text: reading and writing destinations, the path
//! arithmetic between a note and its images, and keeping relative links
//! pointing at the same files when a note moves.
//!
//! Everything here is pure string work, so the rules are easy to test and
//! never touch the disk.

use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::notes::format::{split_ext, Format};
use crate::notes::markdown::{self, ImageRef};
use crate::notes::store::parent_rel;

/// Where an image destination points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Relative to the note's folder: `/`-separated, decoded, and possibly
    /// starting with `../`.
    Relative(String),
    /// An absolute path on this computer.
    Absolute(PathBuf),
    /// A web, data or other URL. Magnetite never fetches these.
    Remote,
}

/// A parsed destination: the target and the byte range, within the text
/// between the parentheses, of the part naming it (an optional title after
/// it is left alone when the link is rewritten).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Destination {
    pub target: Target,
    pub span: Range<usize>,
}

/// Read what is between the parentheses of `![alt](...)`: `<a b.png>`,
/// `a%20b.png "title"`, `file:///…`, `/abs/path.png`, `C:/abs.png`.
pub fn parse_destination(raw: &str) -> Option<Destination> {
    let lead = raw.len() - raw.trim_start().len();
    let rest = &raw[lead..];
    let (token, span) = if let Some(inner) = rest.strip_prefix('<') {
        // An angle-bracket destination ends at the first unescaped `>`.
        let mut end = None;
        let mut escaped = false;
        for (i, c) in inner.char_indices() {
            match c {
                '\\' if !escaped => escaped = true,
                '>' if !escaped => {
                    end = Some(i);
                    break;
                }
                '\n' => return None,
                _ => escaped = false,
            }
        }
        let end = end?;
        (&inner[..end], lead..lead + end + 2)
    } else {
        let end = plain_end(rest);
        (&rest[..end], lead..lead + end)
    };
    let token = unescape(token);
    if token.trim().is_empty() {
        return None;
    }
    Some(Destination { target: classify(&token), span })
}

/// Where a destination without angle brackets ends: before a quoted or
/// parenthesized title when one closes the text, otherwise at the end. Spaces
/// inside the path are kept, as many apps write `![](my photo.png)`.
fn plain_end(rest: &str) -> usize {
    let t = rest.trim_end();
    let Some(last) = t.chars().last() else { return 0 };
    let opener = match last {
        '"' => '"',
        '\'' => '\'',
        ')' => '(',
        _ => return t.len(),
    };
    let body = &t[..t.len() - 1];
    let mut title = None;
    for (i, c) in body.char_indices().rev() {
        if c == opener && body[..i].ends_with(char::is_whitespace) {
            title = Some(i);
            break;
        }
    }
    match title.map(|i| body[..i].trim_end()) {
        Some(path) if !path.is_empty() => path.len(),
        _ => t.len(),
    }
}

/// Markdown backslash escapes of ASCII punctuation removed.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek().is_some_and(char::is_ascii_punctuation) {
            out.extend(chars.next());
        } else {
            out.push(c);
        }
    }
    out
}

fn classify(token: &str) -> Target {
    let lower = token.get(..8).unwrap_or(token).to_ascii_lowercase();
    if lower.starts_with("file://") {
        let mut path = &token[7..];
        // `file://localhost/x` and `file:///x` both name `/x`.
        if let Some(rest) = path.strip_prefix("localhost") {
            path = rest;
        }
        let decoded = crate::notes::links::percent_decode(path);
        return match absolute(&decoded) {
            Some(p) => Target::Absolute(p),
            None => Target::Remote,
        };
    }
    if has_scheme(token) {
        return Target::Remote;
    }
    let decoded = crate::notes::links::percent_decode(token);
    if let Some(p) = absolute(&decoded) {
        return Target::Absolute(p);
    }
    if let Some(rest) = decoded.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return Target::Absolute(home.join(rest));
        }
    }
    // A backslash typed in the link is a Windows separator; an encoded one
    // (`%5C`, as a Unix file name's backslash is written) is part of a name.
    let rel = crate::notes::links::percent_decode(&token.replace('\\', "/"));
    Target::Relative(rel.trim_start_matches("./").to_owned())
}

/// `scheme:` of a URL (at least two letters, so `C:/` stays a drive).
fn has_scheme(s: &str) -> bool {
    let Some(colon) = s.find(':') else { return false };
    let scheme = &s[..colon];
    scheme.len() >= 2
        && scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// An absolute path written in a link: `/x` everywhere, plus drive and UNC
/// paths on Windows (`C:/x`, `C:\x`, `//server/share`). `/x` there is most
/// often one from another system, and is left as written when a note moves.
fn absolute(s: &str) -> Option<PathBuf> {
    if !cfg!(windows) {
        return s.starts_with('/').then(|| PathBuf::from(s));
    }
    // `file:///C:/x` leaves `/C:/x`.
    let s = if s.len() > 3 && s.starts_with('/') && s.as_bytes()[2] == b':' { &s[1..] } else { s };
    let b = s.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\');
    // `/\\server` and `/??/` would lead to other computers and devices.
    let rooted = b.first() == Some(&b'/') && !matches!(b.get(1), Some(b'\\' | b'?'));
    (drive || rooted || s.starts_with("\\\\")).then(|| PathBuf::from(s.replace('/', "\\")))
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// Write `path` (`/`-separated) as a Markdown link destination people can
/// still read: plain when it can be, in angle brackets when it has spaces,
/// with percent escapes only for the few characters that would end or
/// confuse the link.
pub fn format_destination(path: &str) -> String {
    let opens = path.matches('(').count();
    let closes = path.matches(')').count();
    let balanced = opens == closes && {
        let mut depth = 0i32;
        path.chars().all(|c| {
            depth += match c {
                '(' => 1,
                ')' => -1,
                _ => 0,
            };
            depth >= 0
        })
    };
    let bytes = path.as_bytes();
    let mut out = String::with_capacity(path.len() + 2);
    for (i, c) in path.char_indices() {
        let hex_follows =
            bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit) && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit);
        match c {
            // `%41` would read back as `A`; a lone `%` stays readable.
            '%' if hex_follows => out.push_str("%25"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '\\' => out.push_str("%5C"),
            '(' if !balanced => out.push_str("%28"),
            ')' if !balanced => out.push_str("%29"),
            c if c.is_control() => {
                let mut buf = [0u8; 4];
                for b in c.encode_utf8(&mut buf).bytes() {
                    out.push_str(&format!("%{b:02X}"));
                }
            }
            c => out.push(c),
        }
    }
    if out.contains(char::is_whitespace) || out.starts_with('<') {
        format!("<{out}>")
    } else {
        out
    }
}

/// Alt text from a file name: its stem, with brackets and backslashes escaped
/// and whitespace collapsed, at most 80 characters.
pub fn alt_from_file_name(name: &str) -> String {
    let stem = match name.rfind('.') {
        Some(i) if i > 0 => &name[..i],
        _ => name,
    };
    let mut out = String::new();
    for word in stem.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    let out: String = out.chars().take(80).collect();
    let mut escaped = String::with_capacity(out.len());
    for c in out.chars() {
        if matches!(c, '[' | ']' | '\\' | '|') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// The markup for one image.
pub fn markup(alt: &str, destination: &str) -> String {
    format!("![{alt}]({destination})")
}

/// The side of the page a picture is on, with the text after it beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    /// As written after an image's description.
    fn word(self) -> &'static str {
        match self {
            Side::Left => "left",
            Side::Right => "right",
        }
    }
}

/// How a picture is shown, written after its alt text:
/// `![diagram|left|300](…)`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shown {
    /// The side it is on. `None`: on a line of its own.
    pub side: Option<Side>,
    /// Its width in points at 100% zoom.
    pub width: Option<f32>,
}

/// Alt text and how the picture is shown: `diagram|300` (the convention
/// several Markdown editors share) is shown 300 points wide, `diagram|left`
/// at the left with text beside it. The size is written last, where those
/// editors look for it, but either order is read. `cell`: the picture is in a table
/// row, where a pipe is written `\|`.
pub fn read_alt(alt: &str, cell: bool) -> (&str, Shown) {
    let mut shown = Shown::default();
    let mut text = alt;
    while let Some(bar) = text.rfind('|') {
        let escaped = text[..bar].bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1;
        if escaped && !cell {
            break;
        }
        let word = text[bar + 1..].trim();
        let number = word.split_once('x').map_or(word, |(w, _)| w);
        if shown.width.is_none() && !number.is_empty() && number.len() <= 5 && number.bytes().all(|b| b.is_ascii_digit()) {
            let Ok(w) = number.parse::<u16>() else { break };
            shown.width = Some(f32::from(w.clamp(*WIDTHS.start(), *WIDTHS.end())));
        } else if let Some(side) = [Side::Left, Side::Right].into_iter().find(|s| shown.side.is_none() && word.eq_ignore_ascii_case(s.word())) {
            shown.side = Some(side);
        } else {
            break;
        }
        text = text[..bar - usize::from(escaped)].trim_end();
    }
    (text, shown)
}

/// Whether the picture whose markup starts at byte `at` is in a table row.
pub fn in_cell(text: &str, at: usize) -> bool {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    text[start..].trim_start().starts_with('|')
}

/// The widths a picture can be given.
pub const WIDTHS: std::ops::RangeInclusive<u16> = 16..=4000;

/// `alt` with how its picture is shown replaced by `shown`.
pub fn write_alt(alt: &str, shown: Shown, cell: bool) -> String {
    let bar = if cell { "\\|" } else { "|" };
    let mut out = read_alt(alt, cell).0.to_owned();
    if let Some(side) = shown.side {
        out.push_str(bar);
        out.push_str(side.word());
    }
    if let Some(width) = shown.width {
        out.push_str(bar);
        out.push_str(&(width.round() as u16).to_string());
    }
    out
}

/// The markup of a picture just added, at `side`.
pub fn at_side(markup: String, side: Option<Side>) -> String {
    let Some(side) = side else { return markup };
    match markdown::images(&markup).first() {
        Some(r) => {
            let alt = write_alt(&markup[r.alt.clone()], Shown { side: Some(side), ..read_alt(&markup[r.alt.clone()], false).1 }, false);
            format!("{}{alt}{}", &markup[..r.alt.start], &markup[r.alt.end..])
        }
        None => markup,
    }
}

/// A path relative to the notes root, which may climb above it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// Folders above the notes root.
    pub up: usize,
    pub parts: Vec<String>,
}

impl Resolved {
    /// The notes-root-relative path, when the target is inside the root.
    pub fn rel(&self) -> Option<String> {
        (self.up == 0 && !self.parts.is_empty()).then(|| self.parts.join("/"))
    }

    pub fn to_path(&self, root: &Path) -> PathBuf {
        let mut p = root.to_path_buf();
        for _ in 0..self.up {
            if !p.pop() {
                break;
            }
        }
        for part in &self.parts {
            p.push(part);
        }
        p
    }
}

/// Resolve a relative link written in the note at `note_rel`.
pub fn resolve(note_rel: &str, rel: &str) -> Resolved {
    let mut up = 0;
    let mut parts: Vec<String> = parent_rel(note_rel).split('/').filter(|s| !s.is_empty()).map(str::to_owned).collect();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    up += 1;
                }
            }
            p => parts.push(p.to_owned()),
        }
    }
    Resolved { up, parts }
}

/// The relative link from the note at `note_rel` to `target`.
pub fn relative(note_rel: &str, target: &Resolved) -> String {
    let dir: Vec<&str> = parent_rel(note_rel).split('/').filter(|s| !s.is_empty()).collect();
    let mut out: Vec<&str> = Vec::new();
    if target.up > 0 {
        out.extend(std::iter::repeat_n("..", dir.len() + target.up));
        out.extend(target.parts.iter().map(String::as_str));
    } else {
        // Shared leading folders, never the file name itself.
        let folders = target.parts.len().saturating_sub(1);
        let common = dir.iter().zip(&target.parts[..folders]).take_while(|(a, b)| **a == b.as_str()).count();
        out.extend(std::iter::repeat_n("..", dir.len() - common));
        out.extend(target.parts[common..].iter().map(String::as_str));
    }
    // A first part that would read as a URL scheme (`ab:photo.png`) or the
    // home folder (`~`) is marked as relative.
    if out.first().is_some_and(|first| *first == "~" || has_scheme(first)) {
        out.insert(0, ".");
    }
    out.join("/")
}

/// The parts of an absolute file's path inside `root`; `None` when the
/// file is outside it (or its name can't be written in a link).
pub fn root_parts(root: &Path, file: &Path) -> Option<Vec<String>> {
    let inside = file.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for c in inside.components() {
        match c {
            std::path::Component::Normal(s) => parts.push(s.to_str()?.to_owned()),
            _ => return None,
        }
    }
    (!parts.is_empty()).then_some(parts)
}

/// An absolute path written for a link: `/` separators everywhere.
pub fn absolute_link(path: &Path) -> Option<String> {
    let s = path.to_str()?;
    Some(if cfg!(windows) { s.replace('\\', "/") } else { s.to_owned() })
}

/// A replacement in a note's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
}

/// `text` with `edits` (sorted, not overlapping) applied.
pub fn apply(text: &str, edits: &[Edit]) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    let mut last = 0;
    for e in edits {
        out.push_str(&text[last..e.range.start]);
        out.push_str(&e.text);
        last = e.range.end;
    }
    out.push_str(&text[last..]);
    out
}

/// Where the character at `index` (in `text` before `edits`) ends up.
/// A position inside a replaced range moves to the end of its replacement.
pub fn shift_char_index(text: &str, edits: &[Edit], index: usize) -> usize {
    let byte = text.char_indices().nth(index).map_or(text.len(), |(b, _)| b);
    let mut delta: isize = 0;
    for e in edits {
        if e.range.start >= byte {
            break;
        }
        let old = text[e.range.clone()].chars().count() as isize;
        let new = e.text.chars().count() as isize;
        if byte < e.range.end {
            let start = text[..e.range.start].chars().count() as isize;
            return (start + delta + new).max(0) as usize;
        }
        delta += new - old;
    }
    (index as isize + delta).max(0) as usize
}

/// How a note's location changed: it moved from `from` to `to`, and every
/// path under each `(old, new)` prefix in `moved` moved with it.
pub struct Move<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub moved: &'a [(String, String)],
}

/// The edits that keep the note's relative image links pointing at the same
/// files after a move. Absolute paths and URLs never change, and a link that
/// still reads the same is left exactly as written.
pub fn rewrite(text: &str, mv: &Move<'_>) -> Vec<Edit> {
    rewrite_as(text, mv.from, mv.to, &|path| moved(mv.moved, path))
}

/// [`rewrite`], with each path that moved given by `moved`.
pub fn rewrite_as(text: &str, from: &str, to: &str, moved: &dyn Fn(&str) -> Option<String>) -> Vec<Edit> {
    markdown::images(text).iter().filter_map(|r| rewrite_one(text, r, (from, to), moved, false)).collect()
}

/// The edits that keep the relative image links of the note at `note`,
/// which stayed where it was, leading to files that moved (`moved` maps old
/// paths to new ones; a folder takes its contents along). Every other link
/// is left exactly as written.
pub fn follow_files(text: &str, note: &str, moved: &[(String, String)]) -> Vec<Edit> {
    markdown::images(text).iter().filter_map(|r| rewrite_one(text, r, (note, note), &|path| self::moved(moved, path), true)).collect()
}

fn moved(moves: &[(String, String)], path: &str) -> Option<String> {
    moves.iter().find_map(|(old, new)| crate::notes::ui::rewrite_rel(old, new, path))
}

/// The edit for one image link, if it needs one. With `only_moved`, only a
/// link to a file that moved changes.
fn rewrite_one(text: &str, r: &ImageRef, (from, to): (&str, &str), moved: &dyn Fn(&str) -> Option<String>, only_moved: bool) -> Option<Edit> {
    let raw = &text[r.dest.clone()];
    let dest = parse_destination(raw)?;
    let Target::Relative(rel) = &dest.target else { return None };
    let mut target = resolve(from, rel);
    let mut file_moved = false;
    if let Some(path) = target.rel() {
        if let Some(moved) = moved(&path) {
            file_moved = moved != path;
            target.parts = moved.split('/').map(str::to_owned).collect();
        }
    }
    if only_moved && !file_moved {
        return None;
    }
    let new_rel = relative(to, &target);
    if new_rel.strip_prefix("./").unwrap_or(&new_rel) == rel || new_rel.is_empty() {
        return None;
    }
    let start = r.dest.start + dest.span.start;
    Some(Edit { range: start..r.dest.start + dest.span.end, text: format_destination(&new_rel) })
}

/// The folder (relative to the notes root) that holds a note's own images:
/// `Lectures/Week 1.assets` for `Lectures/Week 1.md`. `None` for any other
/// file (see [`assets_owner`]).
pub fn assets_rel(note_rel: &str) -> Option<String> {
    let stem = assets_owner(note_rel.rsplit('/').next()?)?;
    let dir = format!("{stem}{ASSETS_SUFFIX}");
    let parent = parent_rel(note_rel);
    Some(if parent.is_empty() { dir } else { format!("{parent}/{dir}") })
}

/// The stem of a file name that has an image folder beside it: `Week 1`
/// for `Week 1.md`. Only `.md` notes have one: a `Week 1.markdown` beside
/// it would claim the same folder, and other formats never hold pictures.
pub fn assets_owner(file: &str) -> Option<&str> {
    split_ext(file).filter(|(_, ext)| ext.eq_ignore_ascii_case(Format::Markdown.ext())).map(|(stem, _)| stem)
}

/// Suffix of a note's own image folder.
pub const ASSETS_SUFFIX: &str = ".assets";

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(s: &str) -> Target {
        Target::Relative(s.to_owned())
    }

    /// However many `./` a link starts with, reading it takes one pass.
    #[test]
    fn a_link_starting_with_many_dot_slashes_is_read_at_once() {
        let token = format!("{}x.png", "./".repeat(200_000));
        let start = std::time::Instant::now();
        assert_eq!(classify(&token), Target::Relative("x.png".into()));
        assert!(start.elapsed() < std::time::Duration::from_secs(1), "{:?}", start.elapsed());
    }

    /// A note that stayed where it was: only links to files that moved
    /// change, written from where the note is.
    #[test]
    fn links_to_files_that_moved_follow_them_and_no_others_change() {
        let text = "![a](../A.assets/x.png) ![b](<../A.assets/sub/y z.png>) ![c](./../A.assets/x.png)\n\
                    ![d](./kept.png) ![e](../A.assets2/x.png) ![f](https://e.com/A.assets/x.png)\n";
        let moved = [("A.assets".to_owned(), "Bio/A 2.assets".to_owned())];
        let out = apply(text, &follow_files(text, "Notes/B.md", &moved));
        assert_eq!(
            out,
            "![a](<../Bio/A 2.assets/x.png>) ![b](<../Bio/A 2.assets/sub/y z.png>) ![c](<../Bio/A 2.assets/x.png>)\n\
             ![d](./kept.png) ![e](../A.assets2/x.png) ![f](https://e.com/A.assets/x.png)\n"
        );
        // A mapping that changes nothing leaves even unusual spellings alone.
        let same = [("A.assets".to_owned(), "A.assets".to_owned())];
        assert!(follow_files(text, "Notes/B.md", &same).is_empty());
    }

    #[test]
    fn destinations_parse_every_common_spelling() {
        let t = |raw: &str| parse_destination(raw).map(|d| d.target);
        assert_eq!(t("a.png"), Some(rel("a.png")));
        assert_eq!(t("./img/a%20b.png"), Some(rel("img/a b.png")));
        assert_eq!(t("<Week 1.assets/my photo (2).png>"), Some(rel("Week 1.assets/my photo (2).png")));
        assert_eq!(t("a.png \"A title\""), Some(rel("a.png")));
        assert_eq!(t("<a b.png> 'title'"), Some(rel("a b.png")));
        assert_eq!(t(r"a\_b.png"), Some(rel("a_b.png")));
        assert_eq!(t("../../Attachments/x.png"), Some(rel("../../Attachments/x.png")));
        assert_eq!(t("https://example.com/a.png"), Some(Target::Remote));
        assert_eq!(t("data:image/png;base64,AAAA"), Some(Target::Remote));
        assert_eq!(t(""), None);
        assert_eq!(t("<>"), None);
        assert_eq!(t("<unclosed"), None);
        // Spaces without angle brackets, as other apps write them.
        assert_eq!(t("Week 1.assets/a b.png"), Some(rel("Week 1.assets/a b.png")));
        assert_eq!(t("my photo.png \"Title here\""), Some(rel("my photo.png")));
        assert_eq!(t("my photo.png (Title)"), Some(rel("my photo.png")));
        assert_eq!(t("Screenshot (2).png"), Some(rel("Screenshot (2).png")));
        assert_eq!(t("a b (2)"), Some(rel("a b")));
        assert_eq!(t("</Users/me/My Pictures/cat.png>"), Some(Target::Absolute("/Users/me/My Pictures/cat.png".into())));
        assert_eq!(t("file:///Users/me/a%20b.png"), Some(Target::Absolute("/Users/me/a b.png".into())));
        assert_eq!(t("file://localhost/tmp/x.png"), Some(Target::Absolute("/tmp/x.png".into())));
        // The span covers exactly the path token, angle brackets included.
        let d = parse_destination("  <a b.png> \"t\"").unwrap();
        assert_eq!(d.span, 2..11);
    }

    #[test]
    fn formatted_destinations_read_back_unchanged() {
        for path in [
            "a.png",
            "Week 1.assets/my photo.png",
            "Screenshot (2).png",
            "odd ) name.png",
            "100% done.png",
            "%41.png",
            "../Attachments/été 🧪.png",
            "/Users/me/Pictures/cat.png",
            "a<b>.png",
        ] {
            let written = format_destination(path);
            let back = parse_destination(&written).map(|d| d.target);
            let expected = if path.starts_with('/') { Target::Absolute(path.into()) } else { rel(path) };
            assert_eq!(back, Some(expected), "{path} was written as {written}");
            // And the editor's own tokenizer sees one image with that destination.
            let md = markup("x", &written);
            let refs = markdown::images(&md);
            assert_eq!(refs.len(), 1, "{md}");
            assert_eq!(&md[refs[0].dest.clone()], written);
        }
        assert_eq!(format_destination("a.png"), "a.png");
        assert_eq!(format_destination("my photo.png"), "<my photo.png>");
        assert_eq!(format_destination("odd ) name.png"), "<odd %29 name.png>");
    }

    #[test]
    fn alt_text_and_widths() {
        assert_eq!(alt_from_file_name("Lab [final]\n photo.png"), r"Lab \[final\] photo");
        assert_eq!(alt_from_file_name(".hidden"), ".hidden");
        let read = |alt| {
            let (text, shown) = read_alt(alt, false);
            (text, shown.side, shown.width)
        };
        assert_eq!(read("diagram|300"), ("diagram", None, Some(300.0)));
        assert_eq!(read("diagram | 300x200"), ("diagram", None, Some(300.0)));
        assert_eq!(read("a|b"), ("a|b", None, None));
        assert_eq!(read(r"pipe \|300"), (r"pipe \|300", None, None));
        assert_eq!(read("tiny|1"), ("tiny", None, Some(16.0)));
        // The side comes before the size, or after it as another app may
        // write them. Each is read once; the rest is the description.
        assert_eq!(read("cell|left|300"), ("cell", Some(Side::Left), Some(300.0)));
        assert_eq!(read("cell | 300 | Right"), ("cell", Some(Side::Right), Some(300.0)));
        assert_eq!(read("|left"), ("", Some(Side::Left), None));
        assert_eq!(read("left"), ("left", None, None));
        assert_eq!(read("turn|right|left"), ("turn|right", Some(Side::Left), None));
        assert_eq!(read("a|100|200"), ("a|100", None, Some(200.0)));
        assert_eq!(read("a|99999"), ("a|99999", None, None));
        let write = |alt, side, width| write_alt(alt, Shown { side, width }, false);
        assert_eq!(write("diagram|300", None, Some(480.0)), "diagram|480");
        assert_eq!(write("diagram|300", None, None), "diagram");
        assert_eq!(write("diagram|300", Some(Side::Right), Some(299.6)), "diagram|right|300");
        // In a table row the pipe is escaped, so the cell stays one.
        assert_eq!(write_alt("a", Shown { side: None, width: Some(240.0) }, true), r"a\|240");
        assert_eq!(read_alt(r"a\|240", true), ("a", Shown { side: None, width: Some(240.0) }));
        assert_eq!(write_alt(r"a\|240", Shown::default(), true), "a");
    }

    #[test]
    fn relative_paths_round_trip_through_resolve() {
        let cases = [
            ("CS 101/Week 1.md", "Week 1.assets/a.png"),
            ("CS 101/Lectures/Week 1.md", "../../Attachments/a.png"),
            ("Top.md", "Attachments/a.png"),
            ("CS 101/Week 1.md", "../Biology/Cell.assets/a.png"),
            ("CS 101/Week 1.md", "../../../Pictures/a.png"),
        ];
        for (note, link) in cases {
            assert_eq!(relative(note, &resolve(note, link)), link, "{note} -> {link}");
        }
        assert_eq!(resolve("A/B/n.md", "../../../x.png"), Resolved { up: 1, parts: vec!["x.png".into()] });
        let root = Path::new("/data/notes");
        assert_eq!(resolve("A/n.md", "../../Pictures/x.png").to_path(root), Path::new("/data/Pictures/x.png"));
        let parts = root_parts(root, Path::new("/data/notes/Attachments/x.png")).unwrap();
        assert_eq!(relative("A/B/n.md", &Resolved { up: 0, parts }), "../../Attachments/x.png");
        // A name that would read as a URL or the home folder stays a file here.
        for name in ["ab:photo.png", "~"] {
            let link = relative("n.md", &Resolved { up: 0, parts: vec![name.to_owned(), "x.png".to_owned()] });
            assert_eq!(link, format!("./{name}/x.png"));
            assert_eq!(classify(&link), Target::Relative(format!("{name}/x.png")));
        }
        assert_eq!(root_parts(root, Path::new("/elsewhere/x.png")), None);
        // A backslash in a Unix file name stays part of the name; one typed
        // in a link separates folders.
        if cfg!(unix) {
            let link = format_destination(&relative("n.md", &Resolved { up: 0, parts: vec!["lab\\plot.png".into()] }));
            assert_eq!(link, "lab%5Cplot.png");
            let Target::Relative(rel) = classify(&link) else { panic!("{link}") };
            assert_eq!(resolve("n.md", &rel).to_path(root), root.join("lab\\plot.png"));
        }
        assert_eq!(classify("lab\\plot.png"), Target::Relative("lab/plot.png".into()));
    }

    #[test]
    fn moving_a_note_keeps_its_links_pointing_at_the_same_files() {
        let text = "![a](Week 1.assets/a.png)\n![b](<../Attachments/b c.png> \"T\")\n![c](https://x.test/c.png)\n![d](/abs/d.png)\n`![e](e.png)`\n";
        // Renamed in place: only its own folder's name changes.
        let moved = [("CS/Week 1.md".to_owned(), "CS/Intro.md".to_owned()), ("CS/Week 1.assets".to_owned(), "CS/Intro.assets".to_owned())];
        let edits = rewrite(text, &Move { from: "CS/Week 1.md", to: "CS/Intro.md", moved: &moved });
        assert_eq!(apply(text, &edits), text.replace("Week 1.assets/a.png", "Intro.assets/a.png"));
        // Moved deeper: the shared folder is one more level up; the title stays.
        let moved = [("CS/Week 1.md".to_owned(), "CS/Lectures/Week 1.md".to_owned()), ("CS/Week 1.assets".to_owned(), "CS/Lectures/Week 1.assets".to_owned())];
        let edits = rewrite(text, &Move { from: "CS/Week 1.md", to: "CS/Lectures/Week 1.md", moved: &moved });
        let out = apply(text, &edits);
        assert!(out.contains("![a](Week 1.assets/a.png)"), "{out}");
        assert!(out.contains("![b](<../../Attachments/b c.png> \"T\")"), "{out}");
        assert!(out.contains("![c](https://x.test/c.png)") && out.contains("![d](/abs/d.png)") && out.contains("`![e](e.png)`"));
        // A link that still reads the same keeps its spelling (%20 stays).
        let same = "![a](Week%201.assets/a.png)";
        let moved = [("CS/Week 1.md".to_owned(), "Bio/Week 1.md".to_owned()), ("CS/Week 1.assets".to_owned(), "Bio/Week 1.assets".to_owned())];
        assert!(rewrite(same, &Move { from: "CS/Week 1.md", to: "Bio/Week 1.md", moved: &moved }).is_empty());
    }

    #[test]
    fn caret_positions_follow_edits() {
        let text = "é ![a](x.png) tail";
        let start = text.find("x.png").unwrap();
        let edits = vec![Edit { range: start..start + 5, text: "longer/x.png".into() }];
        let tail = text.chars().position(|c| c == 't').unwrap();
        assert_eq!(shift_char_index(text, &edits, tail), tail + 7);
        assert_eq!(shift_char_index(text, &edits, 1), 1);
        // Inside the replaced range: the end of the replacement.
        let inside = text[..start + 2].chars().count();
        assert_eq!(shift_char_index(text, &edits, inside), text[..start].chars().count() + 12);
    }

    #[test]
    fn assets_folder_names() {
        assert_eq!(assets_rel("CS 101/Week 1.md").as_deref(), Some("CS 101/Week 1.assets"));
        assert_eq!(assets_rel("Top.MD").as_deref(), Some("Top.assets"));
        assert_eq!(assets_rel("Folder"), None);
        assert_eq!(assets_rel(".md"), None);
        // Other formats, and other Markdown extensions, have no image folder.
        for other in ["Notes.txt", "Notes.tex", "fib.py", "Notes.markdown", "Notes.md.txt"] {
            assert_eq!(assets_rel(other), None, "{other}");
        }
    }
}
