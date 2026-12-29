//! Links between notes.
//!
//! Notes link to each other with wiki links (`[[Note]]`, `[[Note#Heading]]`,
//! `[[Folder/Note|shown text]]`) or Markdown links (`[text](Note.md)`). Links
//! are plain text inside the notes, so other editors and sync tools see
//! exactly what Magnetite sees; nothing about them is stored elsewhere.
//!
//! * [`Names`] resolves a link to a note the same way following it does.
//! * [`LinkIndex`] remembers where every note's links lead (rebuilt from the
//!   files, reading only files that changed) and answers "which notes link
//!   here?".
//! * [`LinkIndex::plan`] keeps every link leading to the same note when notes
//!   are renamed, moved, trashed, restored or created: the links that would
//!   now lead elsewhere are rewritten in the files themselves.
//! * [`LinkIndex::suggest`] ranks notes and headings while `[[` is typed.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;
use std::time::SystemTime;

use super::images::links::Edit;
use super::markdown::{for_each_link, LinkKind};
use super::format::{self, stem as file_stem, Format, Kind};
use super::store::{display_name as nfc, parent_rel, sanitize_component, NoteEntry, NoteStore, TRASH_DIR};
use super::ui::{ancestors, is_within, rewrite_rel};

/// Link targets with these extensions are attachments, opened with the
/// system's default app. Documents (see `Format`) open in Magnetite.
const FILE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "svg", "webp", "bmp", "pdf", "html", "htm", "doc", "docx", "xls", "xlsx", "ppt",
    "pptx", "odt", "zip", "mp3", "mp4", "mov", "wav", "m4a",
];
/// Notes larger than this are listed but their links are not indexed.
const MAX_INDEXED_BYTES: u64 = 8 << 20;

// ---------------------------------------------------------------------------
// Parsing a link destination
// ---------------------------------------------------------------------------

/// A link to something inside the notes folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkTarget {
    /// `/`-separated path without `./` prefix ("" for a same-note anchor).
    pub path: String,
    /// Heading anchor after `#`, if any.
    pub anchor: Option<String>,
    /// The path started with `/` (relative to the notes root).
    pub root: bool,
}

/// Decode `%XX` escapes (invalid escapes are kept as-is).
pub fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse a link target as produced by the editor: `[[Note]]`, `[[Note|alias]]`,
/// `Note`, `sub/Note.md`, `../Other%20note.md#heading`, `<a b.md>`, `#heading`.
pub fn parse_link(raw: &str) -> LinkTarget {
    let mut s = raw.trim();
    if let Some(inner) = s.strip_prefix("[[").and_then(|x| x.strip_suffix("]]")) {
        s = inner;
    }
    if let Some(inner) = s.strip_prefix('<').and_then(|x| x.strip_suffix('>')) {
        s = inner;
    }
    if let Some(i) = s.find('|') {
        s = &s[..i];
    }
    let (path, anchor) = match s.find('#') {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let decoded = percent_decode(path.trim()).replace('\\', "/");
    let root = decoded.starts_with('/');
    let mut p = decoded.trim_start_matches('/');
    while let Some(rest) = p.strip_prefix("./") {
        p = rest;
    }
    LinkTarget {
        path: p.trim().to_string(),
        anchor: anchor.map(|a| percent_decode(a.trim())).filter(|a| !a.is_empty()),
        root,
    }
}

/// Join a relative link onto folder `base`, resolving `.` and `..`.
/// `None` if it escapes the notes root or is empty.
pub fn join_rel(base: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).collect();
    for p in rel.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

pub(super) fn has_md_ext(p: &str) -> bool {
    p.len() > 3 && p.get(p.len() - 3..).is_some_and(|s| s.eq_ignore_ascii_case(".md"))
}

/// The file a note link names: as written when it has a document's
/// extension, otherwise a Markdown note.
pub(super) fn with_md(p: &str) -> String {
    if Format::of(p).is_some() {
        p.to_string()
    } else {
        format!("{p}.md")
    }
}

/// Last path component of a link without a document's extension.
pub(super) fn link_stem(path: &str) -> &str {
    file_stem(path).trim()
}

/// Notes before other documents when a bare name could mean several.
fn format_rank(rel: &str) -> u8 {
    match Format::of(rel).map(Format::kind) {
        Some(Kind::Markdown) => 0,
        Some(Kind::Text) => 1,
        Some(Kind::Latex) => 2,
        _ => 3,
    }
}

/// A link that names an extension (`[[List.txt]]`) only reaches a document
/// with that extension; one that names none reaches any.
fn ext_allows(link_path: &str, rel: &str) -> bool {
    format::ext_of(link_path).is_none_or(|want| format::ext_of(rel).is_some_and(|ext| ext.eq_ignore_ascii_case(want)))
}

/// Does the link point at an attachment (image, PDF, …) rather than a note?
pub(super) fn is_file_link(path: &str) -> bool {
    if Format::of(path).is_some() {
        return false;
    }
    let file = path.rsplit('/').next().unwrap_or(path);
    match file.rfind('.') {
        Some(i) if i > 0 => {
            let ext = &file[i + 1..];
            FILE_EXTS.iter().any(|x| x.eq_ignore_ascii_case(ext))
        }
        _ => false,
    }
}

/// Case-insensitive ASCII prefix test (never panics on UTF-8 input).
fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len()).is_some_and(|p| p.eq_ignore_ascii_case(prefix))
}

/// The URL to open for a web or e-mail link: `http(s)://…`, `mailto:…`, or
/// `www.…` (opened as https). Other schemes are deliberately not opened.
pub fn external_url(link: &str) -> Option<String> {
    let l = link.trim();
    if starts_with_ci(l, "www.") && l.len() > 4 {
        return Some(format!("https://{l}"));
    }
    for prefix in ["http://", "https://", "mailto:"] {
        if starts_with_ci(l, prefix) && l.len() > prefix.len() {
            return Some(l.to_string());
        }
    }
    None
}

/// The scheme of a URL that is *not* a web/e-mail link (`file://`,
/// `ftp://`, `zotero://`, …). Such links are not opened: handing arbitrary
/// URLs to the OS can launch programs.
pub fn other_url_scheme(link: &str) -> Option<&str> {
    let l = link.trim();
    let i = l.find("://")?;
    let scheme = &l[..i];
    let valid = scheme.len() >= 2
        && scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    (valid && external_url(l).is_none()).then_some(scheme)
}

/// GitHub-style heading slug: "Key ideas!" → "key-ideas".
pub fn slug(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.trim().chars() {
        if c.is_alphanumeric() || c == '_' {
            out.extend(c.to_lowercase());
        } else if c == ' ' || c == '-' {
            out.push('-');
        }
    }
    out
}

/// Does a `#anchor` name the heading `title` (by its text or its slug)?
pub fn heading_matches(title: &str, anchor: &str) -> bool {
    if super::link_name_eq(title, anchor) {
        return true;
    }
    let want = slug(anchor);
    !want.is_empty() && slug(title) == want
}

/// Names compare caselessly and in one Unicode composition: the key two
/// names share exactly when [`super::link_name_eq`] calls them equal.
pub(crate) fn fold(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    icu_normalizer::ComposingNormalizer::new_nfc().normalize(&super::case_fold(s)).into_owned()
}

/// Following `dest` opens a web address (or refuses another URL scheme)
/// before any note is looked up, whatever notes exist.
fn opens_elsewhere(dest: &str) -> bool {
    external_url(dest).is_some() || other_url_scheme(dest).is_some()
}

/// A note's path as a link writes it: without `.md`, unless what is left
/// still ends in a document's extension. A note titled `Report.txt` is the
/// file `Report.txt.md`, and the link `Report.txt` would name a text file.
fn link_path(p: &str) -> &str {
    match p.len().checked_sub(3).and_then(|n| p.get(..n)) {
        Some(stem) if has_md_ext(p) && Format::of(stem).is_none() => stem,
        _ => p,
    }
}

/// Whether a link's destination can lead to a note: not a web address or a
/// same-note anchor. A destination that looks like an attachment counts
/// too, because a note can be named like a file (`Report.pdf.md` is linked
/// as `[[Report.pdf]]`) and a note wins over an attachment, as when the
/// link is followed. One that finds no note is indexed as leading nowhere,
/// and isn't marked broken (see [`Names::target`]).
fn note_link(kind: LinkKind, dest: &str) -> bool {
    kind != LinkKind::Url && !opens_elsewhere(dest) && !parse_link(dest).path.is_empty()
}

// ---------------------------------------------------------------------------
// Resolving
// ---------------------------------------------------------------------------

/// Where a link leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// A web or e-mail address, another URL scheme, or nothing to follow.
    Elsewhere,
    /// A heading in the same note.
    Anchor,
    Note(String),
    /// A note in the trash (reached through one of its old names).
    Trashed(String),
    Archived,
    Folder(String),
    /// An attachment beside the notes.
    File,
    /// Nothing has this name yet: following the link creates the note.
    Missing,
}

/// The names of every note and folder, indexed for resolving links, plus the
/// old names of notes renamed from their first line (`note_aliases`).
///
/// Resolution order (also used when following a link): a note at the link's
/// path (relative to the linking note, then from the top; exact, then
/// caseless); an old name at that path; a note with the link's name anywhere
/// (preferring the linking note's notebook, then the ones that is in); a note
/// with that title, when its file is named otherwise (see `notes::names`); an
/// old name anywhere.
#[derive(Debug, Default)]
pub(crate) struct Names {
    /// Notes in tree order.
    notes: Vec<String>,
    /// Title, its folded form and the folded path, per note.
    names: Vec<String>,
    name_keys: Vec<String>,
    path_keys: Vec<String>,
    modified: Vec<Option<SystemTime>>,
    by_rel: HashMap<String, u32>,
    by_key: HashMap<String, u32>,
    by_rel_fold: HashMap<String, u32>,
    by_name: HashMap<String, Vec<u32>>,
    /// Notes whose files are named otherwise than their titles, by title.
    by_title: HashMap<String, Vec<u32>>,
    /// Folded path without its extension, per document: an extensionless
    /// link path (`[[B/List]]`) reaches `B/List.txt` too.
    by_stem_path: HashMap<String, Vec<u32>>,
    dirs: Vec<String>,
    /// Bytes of each folder's path that are its nearest notebook's (see
    /// `NoteEntry::notebook_len`).
    dir_notebooks: Vec<usize>,
    dir_rel: HashMap<String, u32>,
    dir_fold: HashMap<String, u32>,
    /// Each folder's title, and the folders whose path as the app shows it
    /// (folded) isn't the one on disk.
    dir_titles: Vec<String>,
    dir_shown: HashMap<String, u32>,
    aliases: BTreeMap<String, String>,
    alias_fold: HashMap<String, String>,
    alias_names: HashMap<String, Vec<String>>,
    /// Identifies the entries and aliases this was built from.
    key: u64,
}

/// A fingerprint of the notes tree's names, its notebooks and the aliases.
fn names_key(entries: &[NoteEntry], aliases: &BTreeMap<String, String>) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for e in entries {
        e.rel.hash(&mut h);
        e.name.hash(&mut h);
        e.is_dir.hash(&mut h);
        e.notebook_len.hash(&mut h);
    }
    aliases.hash(&mut h);
    h.finish()
}

fn first_index(map: &mut HashMap<String, u32>, key: String, i: u32) {
    map.entry(key).or_insert(i);
}

/// Whether `a` comes before `b` in the tree listed by name (folders first,
/// caseless), whatever order the sidebar was dragged into: a link that
/// several notes could answer keeps leading to the same one.
pub(crate) fn name_order(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut x, mut y) = (a.split('/').peekable(), b.split('/').peekable());
    loop {
        match (x.next(), y.next()) {
            (Some(p), Some(q)) => {
                let ord = (x.peek().is_none(), p.to_lowercase()).cmp(&(y.peek().is_none(), q.to_lowercase()));
                if ord.is_ne() {
                    return ord;
                }
            }
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
        }
    }
}

/// `first_index` for keys that more than one path can share (spellings
/// that differ in case): the first in name order, not in sidebar order.
fn first_by_name(map: &mut HashMap<String, u32>, key: String, i: u32, rels: &[String], rel: &str) {
    match map.entry(key) {
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(i);
        }
        std::collections::hash_map::Entry::Occupied(mut slot) => {
            if name_order(rel, &rels[*slot.get() as usize]).is_lt() {
                slot.insert(i);
            }
        }
    }
}

impl Names {
    pub(crate) fn new(entries: &[NoteEntry], aliases: &BTreeMap<String, String>) -> Self {
        let mut n = Names { key: names_key(entries, aliases), aliases: aliases.clone(), ..Default::default() };
        for e in entries {
            if e.is_dir {
                let i = n.dirs.len() as u32;
                first_index(&mut n.dir_rel, e.rel.clone(), i);
                first_by_name(&mut n.dir_fold, fold(&e.rel), i, &n.dirs, &e.rel);
                n.dirs.push(e.rel.clone());
                n.dir_titles.push(e.name.clone());
                n.dir_notebooks.push(e.notebook_len);
                continue;
            }
            let i = n.notes.len() as u32;
            first_index(&mut n.by_rel, e.rel.clone(), i);
            first_by_name(&mut n.by_key, super::path_key(&e.rel).into_owned(), i, &n.notes, &e.rel);
            let path_key = fold(&e.rel);
            first_by_name(&mut n.by_rel_fold, path_key.clone(), i, &n.notes, &e.rel);
            let name_key = fold(&e.name);
            let stem_key = fold(e.stem());
            if stem_key != name_key {
                n.by_title.entry(name_key.clone()).or_default().push(i);
            }
            n.by_name.entry(stem_key).or_default().push(i);
            let stem_path = format::ext_of(&e.rel).map_or(e.rel.as_str(), |ext| &e.rel[..e.rel.len() - ext.len() - 1]);
            n.by_stem_path.entry(fold(stem_path)).or_default().push(i);
            n.notes.push(e.rel.clone());
            n.names.push(e.name.clone());
            n.name_keys.push(name_key);
            n.path_keys.push(path_key);
            n.modified.push(e.modified);
        }
        for i in 0..n.dirs.len() {
            let shown = n.shown_folder(&n.dirs[i]);
            if let std::borrow::Cow::Owned(shown) = shown {
                first_by_name(&mut n.dir_shown, fold(&shown), i as u32, &n.dirs, &n.dirs[i]);
            }
        }
        for old in aliases.keys() {
            n.alias_fold.entry(fold(old)).or_insert_with(|| old.clone());
            n.alias_names.entry(fold(file_stem(old))).or_default().push(old.clone());
        }
        n
    }

    /// Take the modification times of an unchanged tree.
    fn refresh_times(&mut self, entries: &[NoteEntry]) {
        for (slot, e) in self.modified.iter_mut().zip(entries.iter().filter(|e| !e.is_dir)) {
            *slot = e.modified;
        }
    }

    pub(crate) fn is_note(&self, rel: &str) -> bool {
        self.by_rel.contains_key(rel)
    }

    pub(crate) fn is_folder(&self, rel: &str) -> bool {
        self.dir_rel.contains_key(rel)
    }

    /// The title of the note (or `folder`) at `rel`.
    fn title_of(&self, rel: &str, folder: bool) -> Option<&str> {
        let (index, titles) = if folder { (&self.dir_rel, &self.dir_titles) } else { (&self.by_rel, &self.names) };
        index.get(rel).map(|&i| titles[i as usize].as_str())
    }

    /// The path of the folder at `rel` as the app shows it: borrowed when
    /// it is the one on disk.
    fn shown_folder<'a>(&self, rel: &'a str) -> std::borrow::Cow<'a, str> {
        let ends = || rel.match_indices('/').map(|(i, _)| i).chain((!rel.is_empty()).then_some(rel.len()));
        let part = |end: usize| rel[..end].rsplit('/').next().unwrap_or("");
        let title = |end: usize| self.title_of(&rel[..end], true).unwrap_or_else(|| part(end));
        if ends().all(|end| title(end) == nfc(part(end))) {
            return rel.into();
        }
        ends().map(title).collect::<Vec<_>>().join("/").into()
    }

    /// The nearest notebook the note at `rel` is in, "" outside notebooks.
    fn notebook_of<'a>(&self, rel: &'a str) -> &'a str {
        self.dir_rel.get(parent_rel(rel)).map_or("", |&i| &rel[..self.dir_notebooks[i as usize]])
    }

    /// How many notebooks, one inside the other, hold both notes: a link by
    /// name prefers the note nearest to it.
    fn shared_notebooks(&self, a: &str, b: &str) -> usize {
        let notebook = |dir: &str| self.dir_rel.get(dir).is_some_and(|&i| self.dir_notebooks[i as usize] == dir.len());
        ancestors(a).filter(|dir| is_within(b, dir) && notebook(dir)).count()
    }

    fn candidates(t: &LinkTarget, cur_rel: &str, file: &str) -> [Option<String>; 2] {
        [if t.root { None } else { join_rel(parent_rel(cur_rel), file) }, join_rel("", file)]
    }

    /// A note at the link's path: relative, then from the root; exact, then
    /// caseless.
    fn by_path(&self, t: &LinkTarget, cur_rel: &str) -> Option<&String> {
        if t.path.is_empty() {
            return None;
        }
        let cands = Self::candidates(t, cur_rel, &with_md(&t.path));
        let found = cands
            .iter()
            .flatten()
            .find_map(|c| self.by_rel.get(c))
            .or_else(|| cands.iter().flatten().find_map(|c| self.by_rel_fold.get(&fold(c))))
            .copied()
            .or_else(|| {
                // No Markdown note there: an extensionless path reaches any
                // document at that path, notes first.
                if Format::of(&t.path).is_some() {
                    return None;
                }
                Self::candidates(t, cur_rel, &t.path).iter().flatten().find_map(|c| {
                    let docs = self.by_stem_path.get(&fold(c))?;
                    let rel = |i: u32| self.notes[i as usize].as_str();
                    docs.iter().copied().min_by(|&a, &b| {
                        format_rank(rel(a)).cmp(&format_rank(rel(b))).then_with(|| name_order(rel(a), rel(b)))
                    })
                })
            });
        found.map(|i| &self.notes[i as usize])
    }

    /// A note with the link's name anywhere, preferring the current notebook
    /// (then the ones it is in), and notes over other documents. Names are also compared in their
    /// file-name-safe form, so `[[Week 1: Intro]]` finds `Week 1- Intro.md`.
    /// A link that names an extension only finds a document with it.
    fn by_name(&self, t: &LinkTarget, cur_rel: &str) -> Option<&String> {
        let stem = link_stem(&t.path);
        if stem.is_empty() {
            return None;
        }
        let empty = Vec::new();
        let plain = self.by_name.get(&fold(stem)).unwrap_or(&empty);
        let safe = sanitize_component(stem).filter(|s| s != stem).map(|s| fold(&s));
        let safe = safe.as_ref().and_then(|s| self.by_name.get(s)).unwrap_or(&empty);
        let rank = |rel: &str| (std::cmp::Reverse(self.shared_notebooks(cur_rel, rel)), format_rank(rel));
        merged(plain, safe)
            .map(|i| &self.notes[i as usize])
            .filter(|rel| ext_allows(&t.path, rel))
            .min_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| name_order(a, b)))
    }

    /// A note with the link's name as its title, whose file is named
    /// otherwise: one in a folder the link's path names first, then as
    /// [`Self::by_name`] chooses.
    fn by_title(&self, t: &LinkTarget, cur_rel: &str) -> Option<&String> {
        let stem = link_stem(&t.path);
        if self.by_title.is_empty() || stem.is_empty() {
            return None;
        }
        let dirs = Self::candidates(t, cur_rel, parent_rel(&t.path)).map(|d| d.map(|d| fold(&d)).unwrap_or_default());
        let written = t.path.contains('/');
        let named = |rel: &str| written && [fold(parent_rel(rel)), fold(&self.shown_folder(parent_rel(rel)))].iter().any(|d| dirs.contains(d));
        let rank = |rel: &str| (!named(rel), std::cmp::Reverse(self.shared_notebooks(cur_rel, rel)), format_rank(rel));
        let found = self.by_title.get(&fold(stem))?.iter().map(|&i| &self.notes[i as usize]);
        found.filter(|rel| ext_allows(&t.path, rel)).min_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| name_order(a, b)))
    }

    /// The note an old name leads to, following later renames. With
    /// `by_name` the old name may match anywhere (preferring the current
    /// notebook); otherwise only the link's own path matches. Archived and
    /// trashed notes keep their reserved paths.
    pub(crate) fn alias(&self, t: &LinkTarget, cur_rel: &str, by_name: bool) -> Option<String> {
        if self.aliases.is_empty() || t.path.is_empty() {
            return None;
        }
        let start: &String = if by_name {
            let stem = link_stem(&t.path);
            if stem.is_empty() {
                return None;
            }
            let empty = Vec::new();
            let plain = self.alias_names.get(&fold(stem)).unwrap_or(&empty);
            let safe = sanitize_component(stem).filter(|s| s != stem).map(|s| fold(&s));
            let safe = safe.as_ref().and_then(|s| self.alias_names.get(s)).unwrap_or(&empty);
            let mut all: Vec<&String> = plain.iter().chain(safe).filter(|old| ext_allows(&t.path, old)).collect();
            all.sort();
            all.dedup();
            let old = all.iter().min_by_key(|old| std::cmp::Reverse(self.shared_notebooks(cur_rel, old)))?;
            self.aliases.get(*old)?
        } else {
            let cands = Self::candidates(t, cur_rel, &with_md(&t.path));
            let exact = cands.iter().flatten().find_map(|c| self.aliases.get(super::path_key(c).as_ref()));
            match exact {
                Some(target) => target,
                None => {
                    let old = cands.iter().flatten().find_map(|c| self.alias_fold.get(&fold(c)))?;
                    self.aliases.get(old)?
                }
            }
        };
        let mut rel = start;
        for _ in 0..16 {
            let key = super::path_key(rel);
            if let Some(&i) = self.by_key.get(key.as_ref()) {
                return Some(self.notes[i as usize].clone());
            }
            if is_within(rel, TRASH_DIR) || is_within(rel, ".archive") {
                return Some(rel.clone());
            }
            rel = self.aliases.get(key.as_ref())?;
        }
        None
    }

    /// The note a link opens: live notes and old names of renamed notes,
    /// exact paths before names. Archived and trashed notes keep
    /// their reserved paths.
    pub(crate) fn resolve(&self, t: &LinkTarget, cur_rel: &str) -> Option<String> {
        self.by_path(t, cur_rel)
            .cloned()
            .or_else(|| self.alias(t, cur_rel, false))
            .or_else(|| self.by_name(t, cur_rel).cloned())
            .or_else(|| self.by_title(t, cur_rel).cloned())
            .or_else(|| self.alias(t, cur_rel, true))
    }

    /// The note a link names without the help of old names or titles: the
    /// one any app finds.
    fn resolve_direct(&self, t: &LinkTarget, cur_rel: &str) -> Option<&String> {
        self.by_path(t, cur_rel).or_else(|| self.by_name(t, cur_rel))
    }

    /// A folder at the link's path: relative to the current note's folder,
    /// then from the root; exact, then caseless, then as the app shows it.
    pub(crate) fn folder(&self, t: &LinkTarget, cur_rel: &str) -> Option<&String> {
        self.folder_on_disk(t, cur_rel).or_else(|| {
            if self.dir_shown.is_empty() {
                return None;
            }
            let path = t.path.trim_end_matches('/');
            let here = if t.root || path.is_empty() { None } else { join_rel(&self.shown_folder(parent_rel(cur_rel)), path) };
            let found = [here, join_rel("", path)].iter().flatten().find_map(|c| self.dir_shown.get(&fold(c)).copied());
            found.map(|i| &self.dirs[i as usize])
        })
    }

    fn folder_on_disk(&self, t: &LinkTarget, cur_rel: &str) -> Option<&String> {
        let path = t.path.trim_end_matches('/');
        if path.is_empty() {
            return None;
        }
        let cands = [if t.root { None } else { join_rel(parent_rel(cur_rel), path) }, join_rel("", path)];
        let found = cands
            .iter()
            .flatten()
            .find_map(|c| self.dir_rel.get(c))
            .or_else(|| cands.iter().flatten().find_map(|c| self.dir_fold.get(&fold(c))));
        found.map(|&i| &self.dirs[i as usize])
    }

    /// Where the link `dest`, written in the note at `cur_rel`, leads.
    pub(crate) fn target(&self, dest: &str, cur_rel: &str) -> Target {
        if opens_elsewhere(dest) {
            return Target::Elsewhere;
        }
        let t = parse_link(dest);
        if t.path.is_empty() {
            return if t.anchor.is_some() { Target::Anchor } else { Target::Elsewhere };
        }
        match self.resolve(&t, cur_rel) {
            Some(rel) if is_within(&rel, TRASH_DIR) => Target::Trashed(rel),
            Some(rel) if is_within(&rel, ".archive") => Target::Archived,
            Some(rel) => Target::Note(rel),
            None => match self.folder(&t, cur_rel) {
                Some(dir) => Target::Folder(dir.clone()),
                None if is_file_link(&t.path) => Target::File,
                None => Target::Missing,
            },
        }
    }

    fn to(&self, dest: &str, cur_rel: &str) -> To {
        let t = parse_link(dest);
        match self.resolve(&t, cur_rel) {
            Some(rel) => To::Note(rel.into()),
            None => self.folder(&t, cur_rel).map_or(To::Nothing, |d| To::Folder(d.as_str().into())),
        }
    }

    /// The shortest wiki link text that leads from `cur_rel` to the note at
    /// `rel`: its name when that is unambiguous, else its path.
    pub(crate) fn wiki_dest(&self, rel: &str, cur_rel: &str) -> String {
        let name = nfc(link_path(rel.rsplit('/').next().unwrap_or(rel))).into_owned();
        let vault = nfc(link_path(rel)).into_owned();
        [name, vault.clone(), format!("/{vault}")]
            .into_iter()
            .map(|form| encode_wiki(&form))
            .find(|form| self.leads_to_note(form, cur_rel, rel))
            .unwrap_or_else(|| encode_wiki(&vault))
    }

    /// The label a link to the note at `rel` needs to show its title: `None`
    /// when its file is named by it.
    pub(crate) fn shown_as(&self, rel: &str) -> Option<String> {
        let title = self.title_of(rel, false)?;
        (nfc(file_stem(rel)) != title).then(|| label_for(title, ""))
    }

    /// `dest`, written in `cur_rel`, opens the note at `rel` (with or without
    /// the help of old names). A note named like a web address, such as
    /// `www.example.com`, isn't reached by that name: following it opens
    /// the website.
    fn leads_to_note(&self, dest: &str, cur_rel: &str, rel: &str) -> bool {
        if opens_elsewhere(dest) {
            return false;
        }
        let t = parse_link(dest);
        self.resolve_direct(&t, cur_rel).is_some_and(|r| r == rel) && self.resolve(&t, cur_rel).is_some_and(|r| r == rel)
    }

    fn leads_to_folder(&self, dest: &str, cur_rel: &str, dir: &str) -> bool {
        if opens_elsewhere(dest) {
            return false;
        }
        let t = parse_link(dest);
        self.resolve(&t, cur_rel).is_none() && self.folder_on_disk(&t, cur_rel).is_some_and(|d| d == dir)
    }
}

/// Two ascending index lists merged in order, without repeats.
fn merged<'a>(a: &'a [u32], b: &'a [u32]) -> impl Iterator<Item = u32> + 'a {
    let (mut i, mut j) = (0, 0);
    std::iter::from_fn(move || {
        let next = match (a.get(i), b.get(j)) {
            (Some(&x), Some(&y)) if x == y => {
                i += 1;
                j += 1;
                x
            }
            (Some(&x), Some(&y)) if x < y => {
                i += 1;
                x
            }
            (_, Some(&y)) => {
                j += 1;
                y
            }
            (Some(&x), None) => {
                i += 1;
                x
            }
            (None, None) => return None,
        };
        Some(next)
    })
}

// ---------------------------------------------------------------------------
// Writing link destinations
// ---------------------------------------------------------------------------

/// A name as a wiki link destination: the characters that would end or
/// split the link are percent-encoded (they decode back when followed).
pub(crate) fn encode_wiki(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for (i, c) in s.char_indices() {
        match c {
            '|' => out.push_str("%7C"),
            ']' => out.push_str("%5D"),
            '#' => out.push_str("%23"),
            '%' if is_escape(&s[i..]) => out.push_str("%25"),
            c => out.push(c),
        }
    }
    out
}

/// A path as a Markdown link destination. Parentheses are always encoded:
/// the editor pairs them to find where a link ends, inside `<…>` too, so a
/// lone one would end the link early or leave it open. So are `<`, `>`,
/// `#` and anything that would decode as an escape. Spaces are kept with
/// `spaces` (inside `<…>`, or a link already written with raw spaces).
fn encode_md(s: &str, spaces: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for (i, c) in s.char_indices() {
        match c {
            ' ' if !spaces => out.push_str("%20"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '#' => out.push_str("%23"),
            '%' if is_escape(&s[i..]) => out.push_str("%25"),
            c => out.push(c),
        }
    }
    out
}

/// `s` starts with `%XX`, which would decode as an escape.
fn is_escape(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[1].is_ascii_hexdigit() && b[2].is_ascii_hexdigit()
}

/// `to` relative to the folder `from_dir`, using `..` where needed.
fn relative_path(from_dir: &str, to: &str) -> String {
    let from: Vec<&str> = from_dir.split('/').filter(|s| !s.is_empty()).collect();
    let to_parts: Vec<&str> = to.split('/').collect();
    let common = from.iter().zip(&to_parts).take_while(|(a, b)| a == b).count();
    let mut out = "../".repeat(from.len() - common);
    out.push_str(&to_parts[common..].join("/"));
    out
}

/// What a rewritten link must lead to.
#[derive(Clone, Copy)]
enum Goal<'a> {
    Note(&'a str),
    Folder(&'a str),
}

/// A new destination for the link `written` (of `kind`, in the note at
/// `cur_rel`) that leads to `goal`, in the same style: a bare name stays a
/// name while it is unambiguous, a path stays a path, a Markdown link stays
/// relative and keeps its encoding. The anchor and anything after it are
/// kept. `None` when no such destination leads there.
fn rewrite_dest(names: &Names, kind: LinkKind, written: &str, cur_rel: &str, goal: Goal) -> Option<String> {
    let trimmed = written.trim();
    let angle = trimmed.starts_with('<') && trimmed.ends_with('>') && trimmed.len() >= 2;
    let inner = if angle { &trimmed[1..trimmed.len() - 1] } else { trimmed };
    let (path, anchor) = match inner.find('#') {
        Some(i) => (&inner[..i], &inner[i..]),
        None => (inner, ""),
    };
    let path = path.trim();
    let ext = has_md_ext(path);
    let (target, is_note) = match goal {
        Goal::Note(rel) => (rel, true),
        Goal::Folder(dir) => (dir, false),
    };
    // A folder link written with a trailing `/` keeps it.
    let slash = if !is_note && path.ends_with('/') { "/" } else { "" };
    let without_ext = |p: &str| -> String {
        let p = nfc(p).into_owned();
        if is_note && !ext {
            link_path(&p).to_owned()
        } else {
            p
        }
    };
    let forms: Vec<String> = match kind {
        LinkKind::Wiki => {
            let vault = without_ext(target);
            let name = without_ext(target.rsplit('/').next().unwrap_or(target));
            let rooted = format!("/{vault}");
            let mut forms = if path.contains('/') || !is_note { vec![vault, rooted, name] } else { vec![name, vault, rooted] };
            if path.starts_with('/') {
                let rooted_at = forms.iter().position(|f| f.starts_with('/')).unwrap_or(0);
                forms.rotate_left(rooted_at);
            }
            forms.into_iter().map(|f| format!("{}{slash}{anchor}", encode_wiki(&f))).collect()
        }
        LinkKind::Markdown => {
            let spaces = angle || path.contains(' ');
            let encode = |p: String| {
                let p = encode_md(&p, spaces);
                if angle {
                    format!("<{p}{slash}{anchor}>")
                } else {
                    format!("{p}{slash}{anchor}")
                }
            };
            let relative = without_ext(&relative_path(parent_rel(cur_rel), target));
            vec![encode(relative), encode(format!("/{}", without_ext(target)))]
        }
        LinkKind::Url => return None,
    };
    match goal {
        Goal::Note(rel) => forms.into_iter().find(|f| names.leads_to_note(f, cur_rel, rel)),
        Goal::Folder(dir) => forms.into_iter().find(|f| names.leads_to_folder(f, cur_rel, dir)),
    }
}

/// One link destination to replace in a note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Fix {
    pub kind: LinkKind,
    pub from: String,
    pub to: String,
    /// The note (or folder, with `folder`) the link should lead to, so a
    /// fix that has to wait can be written for wherever it is by then.
    pub goal: String,
    pub folder: bool,
    /// What the link should say, for a wiki link to something with a title.
    pub shown: Option<Shown>,
}

/// The words a wiki link shows, where a file is named otherwise than its
/// title: `[[week_1|Week 1]]`. Other apps show them too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shown {
    /// The title a link was given as its label before, which follows a new
    /// one. Words a person chose stay.
    pub was: Option<String>,
    pub title: String,
    /// The file is named otherwise than the title, so a link without a
    /// label gets one.
    pub needed: bool,
}

impl Shown {
    /// The label for the goal at `rel`, titled `title`, that was at
    /// `before` titled `was`. `None` when both are named by their files.
    fn new((before, was): (&str, &str), (rel, title): (&str, &str), folder: bool) -> Option<Self> {
        let named = |rel: &str, title: &str| nfc(if folder { rel.rsplit('/').next().unwrap_or(rel) } else { file_stem(rel) }) == title;
        let was = (!named(before, was)).then(|| was.to_owned());
        let needed = !named(rel, title);
        (needed || was.is_some()).then(|| Self { was, title: title.to_owned(), needed })
    }

    /// The label to write in place of `label` when the link's destination
    /// goes from `from` to `to`: `None` to leave it, `Some("")` for none.
    fn label(&self, label: Option<&str>, from: &str, to: &str) -> Option<String> {
        let new = label_for(&self.title, to);
        // The destination may say it already (`[[Essay: why?]]`).
        let needed = self.needed && parse_link(to).path != self.title;
        match label {
            Some(l) if self.was.as_deref().is_some_and(|was| label_for(was, from) == l.trim()) => {
                Some(if needed { new } else { String::new() })
            }
            None if needed => Some(new),
            _ => None,
        }
    }
}

/// The label a link to `dest` gets, for a note titled `title`: with the
/// heading it leads to, if it names one.
pub(crate) fn label_for(title: &str, dest: &str) -> String {
    let text = match parse_link(dest).anchor {
        Some(anchor) => format!("{title} \u{203a} {anchor}"),
        None => title.to_owned(),
    };
    // What would end the link, or its cell in a table.
    text.replace('[', "(").replace(']', ")").replace('|', "-")
}

/// A fix that had to wait, brought up to date with the notes as they are.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Retarget {
    /// The fix, with the destination its goal needs now.
    Fix(Fix),
    /// The goal no longer exists (trashed or deleted).
    Gone,
    /// No link text leads to the goal.
    Unnamed,
}

/// Bring a waiting `fix` for a link in the note at `src` up to date:
/// write it for wherever its goal is now. The anchor stays the one the fix
/// writes, which a rename of the title heading may have changed.
pub(crate) fn retarget(names: &Names, src: &str, fix: &Fix) -> Retarget {
    let goal = if fix.folder {
        if !names.is_folder(&fix.goal) {
            return Retarget::Gone;
        }
        Goal::Folder(&fix.goal)
    } else {
        if !names.is_note(&fix.goal) {
            return Retarget::Gone;
        }
        Goal::Note(&fix.goal)
    };
    if parse_link(&fix.from).path.is_empty() {
        // `#heading` alone names the note it is in, wherever that is.
        return Retarget::Fix(fix.clone());
    }
    match rewrite_dest(names, fix.kind, &fix.from, src, goal) {
        Some(to) => {
            let mut fix = Fix { to: anchor_as_in(&to, &fix.to), ..fix.clone() };
            if let Some((shown, title)) = fix.shown.as_mut().zip(names.title_of(&fix.goal, fix.folder)) {
                let now = Shown::new((&fix.goal, title), (&fix.goal, title), fix.folder);
                *shown = Shown { was: shown.was.take(), title: title.to_owned(), needed: now.is_some() };
            }
            Retarget::Fix(fix)
        }
        None => Retarget::Unnamed,
    }
}

// ---------------------------------------------------------------------------
// Anchors to a note's title heading
// ---------------------------------------------------------------------------

/// A rename that also rewrote the note's title heading (`# old` became
/// `# new`, see [`LinkIndex::retitle`]).
pub(crate) struct Retitle<'a> {
    /// The note's path before the rename.
    pub rel: &'a str,
    pub old: &'a str,
    pub new: &'a str,
}

/// Where the anchor of a link destination as written lies: after its first
/// `#`, up to a `|` or the `>` of a `<…>` destination, as [`parse_link`]
/// reads it.
fn anchor_range(dest: &str) -> Option<Range<usize>> {
    let mut start = dest.len() - dest.trim_start().len();
    let mut s = dest.trim();
    if let Some(inner) = s.strip_prefix('<').and_then(|x| x.strip_suffix('>')) {
        s = inner;
        start += 1;
    }
    if let Some(i) = s.find('|') {
        s = &s[..i];
    }
    let hash = s.find('#')?;
    Some(start + hash + 1..start + s.len())
}

/// `dest` with the anchor that `like` is written with (both as written).
fn anchor_as_in(dest: &str, like: &str) -> String {
    match (anchor_range(dest), anchor_range(like)) {
        (Some(a), Some(b)) => format!("{}{}{}", &dest[..a.start], &like[b], &dest[a.end..]),
        _ => dest.to_owned(),
    }
}

/// The anchor to write in place of `anchor` (decoded) when it named a title
/// heading `old` that now reads `new`: the new title in the form the link
/// used, its text or its slug. `None` when it names another heading, or
/// still names the title.
fn retitled_anchor(anchor: &str, old: &str, new: &str) -> Option<String> {
    if !heading_matches(old, anchor) || heading_matches(new, anchor) {
        return None;
    }
    let as_slug = anchor != old && slug(anchor) == anchor && !slug(new).is_empty();
    Some(if as_slug { slug(new) } else { new.to_owned() })
}

/// `dest` (a link of `kind`, as written) with its anchor replaced by
/// `anchor`, encoded the way the rest of `dest` is.
fn with_anchor(kind: LinkKind, dest: &str, anchor: &str) -> String {
    let Some(range) = anchor_range(dest) else { return dest.to_owned() };
    let encoded = match kind {
        LinkKind::Wiki => encode_wiki(anchor),
        _ => {
            let t = dest.trim();
            let angle = t.len() >= 2 && t.starts_with('<') && t.ends_with('>');
            encode_md(anchor, angle || dest.contains(' '))
        }
    };
    format!("{}{encoded}{}", &dest[..range.start], &dest[range.end..])
}

/// A fix waiting to be retried, for a link into a note whose title heading
/// a rename just rewrote: the anchor it writes follows the heading, as in
/// [`LinkIndex::retitle`].
pub(crate) fn retitle_fix(fix: &mut Fix, t: &Retitle) {
    if let Some(anchor) = parse_link(&fix.to).anchor.and_then(|a| retitled_anchor(&a, t.old, t.new)) {
        fix.to = with_anchor(fix.kind, &fix.to, &anchor);
    }
}

/// Give the link `dest` (of `kind`, in the note at `src`) the new title as
/// its anchor if it named the old one: in the plan's fix for that link, or
/// in a new fix.
fn retitle_link(plan: &mut Plan, src: &str, kind: LinkKind, dest: &str, goal: &str, t: &Retitle) {
    let Some(anchor) = parse_link(dest).anchor.and_then(|a| retitled_anchor(&a, t.old, t.new)) else { return };
    let fixes = plan.fixes.entry(src.to_owned()).or_default();
    match fixes.iter_mut().find(|f| f.kind == kind && f.from == dest) {
        Some(f) => f.to = with_anchor(kind, &f.to, &anchor),
        None => fixes.push(Fix {
            kind,
            from: dest.to_owned(),
            to: with_anchor(kind, dest, &anchor),
            goal: goal.to_owned(),
            folder: false,
            shown: None,
        }),
    }
}

/// `text` with every link written `fix.from` (of `fix.kind`) given the
/// destination `fix.to`. Also returns the replaced byte ranges of `text`
/// with their new lengths. `None` when no link matched.
/// Replaced byte ranges of a text, each with the length of its replacement.
pub(crate) type Edits = Vec<(Range<usize>, usize)>;

pub(crate) fn apply_fixes(text: &str, fixes: &[Fix]) -> Option<(String, Edits)> {
    let edits = fix_edits(text, fixes);
    (!edits.is_empty()).then(|| (super::images::links::apply(text, &edits), edits.into_iter().map(|e| (e.range, e.text.len())).collect()))
}

/// The replacements [`apply_fixes`] makes.
pub(crate) fn fix_edits(text: &str, fixes: &[Fix]) -> Vec<Edit> {
    let mut edits = Vec::new();
    for_each_link(text, |span| {
        let Some(fix) = fixes.iter().find(|f| f.kind == span.kind && f.from == span.dest) else { return };
        let old = span.label.clone().map(|r| &text[r]);
        let label = fix.shown.as_ref().filter(|_| span.kind == LinkKind::Wiki).and_then(|s| s.label(old, &fix.from, &fix.to));
        match label.filter(|l| old.map_or(!l.is_empty(), |old| old != l)) {
            Some(label) => {
                let bar = match &span.label {
                    _ if label.is_empty() => "",
                    Some(l) => &text[span.range.end..l.start],
                    None if super::images::links::in_cell(text, span.range.start) => "\\|",
                    None => "|",
                };
                let end = span.label.map_or(span.range.end, |l| l.end);
                edits.push(Edit { range: span.range.start..end, text: format!("{}{bar}{label}", fix.to) });
            }
            None if fix.from != fix.to => edits.push(Edit { range: span.range, text: fix.to.clone() }),
            None => {}
        }
    });
    edits
}

/// Where the character at `index` of `old` is after `edits` (from
/// [`apply_fixes`]) turned it into `new`. A position inside a replaced
/// destination moves to its end.
pub(crate) fn moved_char_index(old: &str, new: &str, edits: &[(Range<usize>, usize)], index: usize) -> usize {
    let byte = old.char_indices().nth(index).map_or(old.len(), |(b, _)| b);
    let mut shift: isize = 0;
    let mut target = None;
    for (range, len) in edits {
        if range.end <= byte {
            shift += *len as isize - range.len() as isize;
        } else if range.start < byte {
            target = Some((range.start as isize + shift) as usize + len);
            break;
        } else {
            break;
        }
    }
    let new_byte = target.unwrap_or((byte as isize + shift).max(0) as usize).min(new.len());
    new.get(..new_byte).map_or_else(|| new.chars().count(), |s| s.chars().count())
}

// ---------------------------------------------------------------------------
// The index
// ---------------------------------------------------------------------------

/// What a link led to when the index last resolved it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum To {
    Nothing,
    Note(Box<str>),
    Folder(Box<str>),
}

/// A link that can lead to a note, as written.
#[derive(Clone, Debug)]
pub(crate) struct Link {
    pub dest: Box<str>,
    pub kind: LinkKind,
    pub to: To,
}

#[derive(Debug)]
struct FileLinks {
    mtime: Option<SystemTime>,
    links: Vec<Link>,
    /// For checking `#heading` links. `None` when the note wasn't read
    /// (too large or unreadable): its headings are unknown.
    headings: Option<Headings>,
}

/// The headings of `text`, for the index.
fn headings_of(text: &str) -> Headings {
    super::markdown::outline(text).into_iter().map(|(level, title, _)| (level, title)).collect()
}

fn same_links(a: &[Link], b: &[Link]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.dest == b.dest && a.kind == b.kind)
}

/// The distinct note links of `text`, unresolved.
pub(crate) fn note_links(text: &str) -> Vec<Link> {
    let mut seen: HashSet<(LinkKind, &str)> = HashSet::new();
    let mut out = Vec::new();
    for_each_link(text, |span| {
        if note_link(span.kind, span.dest) && seen.insert((span.kind, span.dest)) {
            out.push(Link { dest: span.dest.into(), kind: span.kind, to: To::Nothing });
        }
    });
    out
}

/// A note's headings: (level, title).
type Headings = Rc<[(u8, String)]>;

/// For every note, the links it contains and where they lead, plus the
/// reverse (backlinks). Kept in memory only; rebuilt from the files.
#[derive(Debug, Default)]
pub(crate) struct LinkIndex {
    built: bool,
    /// The `NoteStore` scan this index last looked at.
    seen_scan: Option<std::time::Instant>,
    files: HashMap<String, FileLinks>,
    names: Names,
    backlinks: HashMap<String, Vec<String>>,
    /// Changes whenever any link could lead somewhere else, or a note's
    /// headings changed (a `#heading` link may now lead nowhere).
    gen: u64,
}

/// One note in a list of suggestions shown while typing a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Suggestion {
    pub kind: SuggestKind,
    /// What the row says.
    pub label: String,
    /// Muted text beside it (the folder, or where a new note goes).
    pub detail: String,
    /// The link destination to write.
    pub insert: String,
    /// What the link says, when that isn't its destination.
    pub shown: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SuggestKind {
    Note,
    Heading(u8),
    /// Create a note with this name.
    Create,
}

impl LinkIndex {
    pub(crate) fn generation(&self) -> u64 {
        self.gen
    }

    /// Whether the store has been rescanned since the index looked.
    pub(crate) fn stale(&self, notes: &NoteStore) -> bool {
        !self.built || self.seen_scan != notes.last_scan
    }

    /// Bring the index up to date with the notes tree: rebuild the names
    /// when notes or old names changed and read the notes that changed on
    /// disk since they were indexed. The notes open are indexed from `open`
    /// (their unsaved text). Returns whether anything changed.
    pub(crate) fn refresh<'a>(&mut self, notes: &NoteStore, aliases: &BTreeMap<String, String>, open: impl IntoIterator<Item = (&'a str, &'a str)>) -> bool {
        let open: Vec<(&str, &str)> = open.into_iter().collect();
        self.seen_scan = notes.last_scan;
        let renamed = !self.built || names_key(&notes.entries, aliases) != self.names.key;
        if renamed {
            self.names = Names::new(&notes.entries, aliases);
        } else {
            self.names.refresh_times(&notes.entries);
        }
        let before = self.files.len();
        let names = &self.names;
        self.files.retain(|rel, _| names.is_note(rel));
        let removed = self.files.len() != before;
        let mut changed: Vec<String> = Vec::new();
        let mut headings_changed = false;
        for e in notes.entries.iter().filter(|e| !e.is_dir) {
            let fresh = self.files.get(&e.rel).is_some_and(|f| e.modified.is_some() && f.mtime == e.modified);
            if fresh {
                continue;
            }
            // Only Markdown notes hold links; other documents are never read
            // here (nor rewritten: their text stays exactly as written).
            let text = open.iter().find(|(rel, _)| *rel == e.rel).map(|(_, text)| *text);
            let (links, headings) = match text {
                _ if e.format != Some(Format::Markdown) => (Vec::new(), None),
                Some(text) => (note_links(text), Some(headings_of(text))),
                None => read_note(notes, &e.rel),
            };
            // An edit that leaves the links alone only matters for the
            // `#heading` links into this note, when its headings changed.
            if let Some(f) = self.files.get_mut(&e.rel) {
                if same_links(&f.links, &links) {
                    f.mtime = e.modified;
                    if f.headings != headings {
                        f.headings = headings;
                        headings_changed = true;
                    }
                    continue;
                }
            }
            self.files.insert(e.rel.clone(), FileLinks { mtime: e.modified, links, headings });
            changed.push(e.rel.clone());
        }
        let relinked = renamed || !changed.is_empty() || removed || !self.built;
        if renamed || !self.built {
            let rels: Vec<String> = self.files.keys().cloned().collect();
            self.resolve_files(&rels);
        } else {
            self.resolve_files(&changed);
        }
        self.built = true;
        if relinked {
            self.rebuild_backlinks();
        }
        let any = relinked || headings_changed;
        if any {
            self.gen = self.gen.wrapping_add(1);
        }
        any
    }

    /// Index `text` as the content of the note at `rel` (just saved, or about
    /// to take part in a file operation with unsaved changes).
    pub(crate) fn update(&mut self, rel: &str, text: &str, mtime: Option<SystemTime>) {
        if !self.built || !self.names.is_note(rel) {
            return;
        }
        let markdown = Format::of(rel) == Some(Format::Markdown);
        let mut links = if markdown { note_links(text) } else { Vec::new() };
        for l in &mut links {
            l.to = self.names.to(&l.dest, rel);
        }
        let headings = markdown.then(|| headings_of(text));
        let old = self.files.get(rel);
        let relinked = old.is_none_or(|f| !same_links(&f.links, &links) || f.links.iter().zip(&links).any(|(a, b)| a.to != b.to));
        let reheaded = old.is_none_or(|f| f.headings != headings);
        self.files.insert(rel.to_owned(), FileLinks { mtime, links, headings });
        if relinked {
            self.rebuild_backlinks();
        }
        if relinked || reheaded {
            self.gen = self.gen.wrapping_add(1);
        }
    }

    fn resolve_files(&mut self, rels: &[String]) {
        for rel in rels {
            if let Some(f) = self.files.get_mut(rel) {
                for l in &mut f.links {
                    l.to = self.names.to(&l.dest, rel);
                }
            }
        }
    }

    fn rebuild_backlinks(&mut self) {
        let mut back: HashMap<String, Vec<String>> = HashMap::new();
        for (src, f) in &self.files {
            for l in &f.links {
                if let To::Note(t) = &l.to {
                    if &**t != src.as_str() {
                        let list = back.entry(t.to_string()).or_default();
                        if list.last() != Some(src) {
                            list.push(src.clone());
                        }
                    }
                }
            }
        }
        for list in back.values_mut() {
            list.sort_by_cached_key(|rel| (fold(file_stem(rel)), rel.clone()));
            list.dedup();
        }
        self.backlinks = back;
    }

    /// Every link from one note to another, as (from, to), in no particular
    /// order. A note's links to itself are left out.
    pub(crate) fn note_edges(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.files.iter().flat_map(|(src, f)| {
            f.links.iter().filter_map(move |l| match &l.to {
                To::Note(to) if **to != **src => Some((src.as_str(), &**to)),
                _ => None,
            })
        })
    }

    /// The notes that link to the note at `rel`, by name.
    pub(crate) fn backlinks(&self, rel: &str) -> &[String] {
        self.backlinks.get(rel).map_or(&[], Vec::as_slice)
    }

    /// The note links in the note at `rel`, as last indexed.
    pub(crate) fn links_of(&self, rel: &str) -> &[Link] {
        self.files.get(rel).map_or(&[], |f| f.links.as_slice())
    }

    /// The byte range of the first link in `text`, the note at `src`, that
    /// leads to the note at `target`.
    pub(crate) fn link_to(&self, text: &str, src: &str, target: &str) -> Option<Range<usize>> {
        let mut found = None;
        for_each_link(text, |span| {
            if found.is_none() && note_link(span.kind, span.dest) {
                if let To::Note(to) = self.names.to(span.dest, src) {
                    if &*to == target {
                        found = Some(span.range);
                    }
                }
            }
        });
        found
    }

    /// The links in the note at `rel` (as last indexed) that lead nowhere,
    /// at most `limit`: the destination and where to restore it, if known.
    pub(crate) fn broken_links(&self, rel: &str, limit: usize) -> Vec<(String, Option<&'static str>)> {
        let mut out: Vec<(String, Option<&'static str>)> = Vec::new();
        for l in self.links_of(rel) {
            if out.len() >= limit {
                break;
            }
            if self.broken(&l.dest, rel) && !out.iter().any(|(d, _)| **d == *l.dest) {
                let location = match self.names.target(&l.dest, rel) {
                    Target::Trashed(_) => Some("in the trash"),
                    Target::Archived => Some("archived"),
                    _ => None,
                };
                out.push((l.dest.to_string(), location));
            }
        }
        out
    }

    /// How many notes outside `rel` (a note or folder) link into it.
    pub(crate) fn linked_into(&self, rel: &str) -> usize {
        let mut sources: HashSet<&str> = HashSet::new();
        for (to, list) in &self.backlinks {
            if to == rel || is_within(to, rel) {
                sources.extend(list.iter().map(String::as_str).filter(|s| *s != rel && !is_within(s, rel)));
            }
        }
        sources.len()
    }

    /// The headings of the note at `rel`, as indexed (`None` when unknown).
    fn indexed_headings(&self, rel: &str) -> Option<&Headings> {
        self.files.get(rel).and_then(|f| f.headings.as_ref())
    }

    /// Whether the link `dest`, written in the note at `cur_rel`, leads
    /// nowhere: no such note, a note in the trash, or a missing heading.
    /// A heading in a note too large to index isn't checked.
    pub(crate) fn broken(&self, dest: &str, cur_rel: &str) -> bool {
        match self.names.target(dest, cur_rel) {
            Target::Missing | Target::Trashed(_) | Target::Archived => true,
            Target::Note(rel) => match (parse_link(dest).anchor, self.indexed_headings(&rel)) {
                (Some(anchor), Some(headings)) => !headings.iter().any(|(_, title)| heading_matches(title, &anchor)),
                _ => false,
            },
            _ => false,
        }
    }

    /// The link rewrites that keep every indexed link leading where it led,
    /// now that the notes at the `moves` keys went to their values (a moved
    /// folder takes its contents along) and the `created` notes exist.
    /// `new` holds the names as they are now; the index still describes the
    /// notes as they were. Links that led nowhere are left alone: a note
    /// created or restored under their name is what they asked for.
    ///
    /// A link into something whose file isn't named by its title shows the
    /// title (see [`Shown`]), and one that names a created note by its title
    /// gets the name of its file, so that other apps can follow it.
    pub(crate) fn plan(&self, new: &Names, moves: &[(String, String)], created: &[String]) -> Plan {
        let mapped = |rel: &str| moved(moves, rel);
        let touched = |rel: &str| moves.iter().any(|(old, _)| rel == old || is_within(rel, old));
        let named = self.renamed(new, moves, created);
        self.plan_links(new, &mapped, &touched, &named, created)
    }

    /// [`Self::plan`] when everything may have moved: `moves` has each path,
    /// folders and what is in them too, that did.
    pub(crate) fn plan_all(&self, new: &Names, moves: &HashMap<String, String>) -> Plan {
        self.plan_links(new, &|rel| moves.get(rel).map_or(rel, String::as_str).to_owned(), &|_| true, &|_| true, &[])
    }

    /// Whether a link may name something that `moves` or `created` changed,
    /// where it was or where it is.
    fn renamed(&self, new: &Names, moves: &[(String, String)], created: &[String]) -> impl Fn(&str) -> bool {
        // Names that could now win a link written as a name.
        let mut stems: HashSet<String> = HashSet::new();
        for (old, to) in moves {
            for (rel, key) in self.names.notes.iter().zip(&self.names.name_keys) {
                if rel == old || is_within(rel, old) {
                    stems.insert(key.clone());
                    stems.insert(fold(file_stem(rel)));
                }
            }
            for (rel, key) in new.notes.iter().zip(&new.name_keys) {
                if rel == to || is_within(rel, to) {
                    stems.insert(key.clone());
                    stems.insert(fold(file_stem(rel)));
                }
            }
            // Folder links name folders: a folder arriving nearer to a link
            // can win it too.
            for dir in self.names.dirs.iter().filter(|d| *d == old || is_within(d, old)) {
                stems.insert(fold(nfc(file_stem(dir)).as_ref()));
            }
            for dir in new.dirs.iter().filter(|d| *d == to || is_within(d, to)) {
                stems.insert(fold(nfc(file_stem(dir)).as_ref()));
            }
        }
        for rel in created {
            stems.insert(fold(nfc(file_stem(rel)).as_ref()));
            stems.extend(new.title_of(rel, false).map(fold));
        }
        move |dest: &str| {
            let t = parse_link(dest);
            // A folder link may end in `/` (`[[Topics/]]`).
            let stem = link_stem(t.path.trim_end_matches('/'));
            !stem.is_empty()
                && (stems.contains(&fold(stem)) || sanitize_component(stem).is_some_and(|s| stems.contains(&fold(&s))))
        }
    }

    fn plan_links(
        &self,
        new: &Names,
        mapped: &dyn Fn(&str) -> String,
        touched: &dyn Fn(&str) -> bool,
        named: &dyn Fn(&str) -> bool,
        created: &[String],
    ) -> Plan {
        let mut plan = Plan::default();
        let mut sources: Vec<&String> = self.files.keys().collect();
        sources.sort();
        for src_old in sources {
            let file = &self.files[src_old];
            let src = mapped(src_old);
            // Only Markdown notes are rewritten: a note that became plain
            // text or code keeps its text exactly as it is.
            if is_within(&src, TRASH_DIR) || !new.is_note(&src) || Format::of(&src) != Some(Format::Markdown) {
                continue;
            }
            // A folder that became a notebook (or the reverse) counts as
            // moved to where it is: what its links prefer changed.
            let moved = src != *src_old || touched(src_old);
            for l in &file.links {
                let relevant = moved
                    || match &l.to {
                        To::Note(t) | To::Folder(t) => touched(t),
                        To::Nothing => false,
                    }
                    || named(&l.dest);
                if !relevant {
                    continue;
                }
                let t = parse_link(&l.dest);
                let goal_rel;
                let mut leads = false;
                let mut before: Option<&str> = None;
                let goal = match &l.to {
                    To::Nothing if created.is_empty() => continue,
                    To::Nothing => match new.by_title(&t, &src) {
                        // Only its title is what the link asked for.
                        Some(rel) if created.contains(rel) && new.resolve(&t, &src).as_ref() == Some(rel) => {
                            goal_rel = rel.clone();
                            Goal::Note(&goal_rel)
                        }
                        _ => continue,
                    },
                    To::Note(was) => {
                        goal_rel = mapped(was);
                        before = Some(was);
                        if new.is_note(&goal_rel) {
                            leads = new.leads_to_note(&l.dest, &src, &goal_rel);
                            Goal::Note(&goal_rel)
                        } else {
                            // Trashed: fine while the link leads nowhere (it
                            // works again after a restore). A link that now
                            // finds another note with the same name can't be
                            // pinned to the trashed one, so it is reported.
                            match new.resolve(&t, &src) {
                                Some(now) if now != goal_rel && !is_within(was, TRASH_DIR) => {
                                    plan.lost.push((src.clone(), l.dest.to_string()));
                                }
                                _ => {}
                            }
                            continue;
                        }
                    }
                    To::Folder(was) => {
                        goal_rel = mapped(was);
                        before = Some(was);
                        if !new.is_folder(&goal_rel) {
                            continue;
                        }
                        leads = new.leads_to_folder(&l.dest, &src, &goal_rel);
                        Goal::Folder(&goal_rel)
                    }
                };
                let folder = matches!(goal, Goal::Folder(_));
                let title = new.title_of(&goal_rel, folder).unwrap_or_default();
                let was = before.and_then(|b| Some((b, self.names.title_of(b, folder)?))).unwrap_or((&goal_rel, title));
                let shown = if l.kind == LinkKind::Wiki { Shown::new(was, (&goal_rel, title), folder) } else { None };
                // It still leads there, and says what it should.
                if leads && (shown.is_none() || was.1 == title && file_stem(was.0) == file_stem(&goal_rel)) {
                    continue;
                }
                let to = if leads { Some(l.dest.to_string()) } else { rewrite_dest(new, l.kind, &l.dest, &src, goal) };
                match to {
                    Some(to) if to != *l.dest || shown.is_some() => {
                        let fix = Fix {
                            kind: l.kind,
                            from: l.dest.to_string(),
                            to,
                            goal: goal_rel.clone(),
                            folder,
                            shown,
                        };
                        plan.fixes.entry(src.clone()).or_default().push(fix);
                    }
                    Some(_) => {}
                    None => plan.lost.push((src.clone(), l.dest.to_string())),
                }
            }
        }
        plan
    }

    /// For a rename that also rewrote the note's title heading: adds to
    /// `plan` (made by [`LinkIndex::plan`] for the same `moves`) the
    /// rewrites that keep `#anchor` links to that heading working. An anchor
    /// that named the old title, by its text or its slug, gets the new
    /// title in the same form; anchors to other headings are left alone.
    /// `own` is the renamed note's text when it is open, for its links to
    /// its own headings (`[[#Title]]`), which aren't indexed.
    pub(crate) fn retitle(&self, plan: &mut Plan, new: &Names, moves: &[(String, String)], t: &Retitle, own: Option<&str>) {
        let goal = moved(moves, t.rel);
        let mut sources: Vec<&String> = self.files.keys().collect();
        sources.sort();
        for src_old in sources {
            let src = moved(moves, src_old);
            if is_within(&src, TRASH_DIR) || !new.is_note(&src) {
                continue;
            }
            for l in &self.files[src_old].links {
                let into = matches!(&l.to, To::Note(to) if **to == *t.rel);
                if into && !plan.lost.iter().any(|(n, d)| *n == src && *d == *l.dest) {
                    retitle_link(plan, &src, l.kind, &l.dest, &goal, t);
                }
            }
        }
        if let Some(text) = own {
            let mut seen: HashSet<(LinkKind, &str)> = HashSet::new();
            for_each_link(text, |span| {
                if span.kind != LinkKind::Url && parse_link(span.dest).path.is_empty() && seen.insert((span.kind, span.dest)) {
                    retitle_link(plan, &goal, span.kind, span.dest, &goal, t);
                }
            });
        }
    }

    /// Suggestions for the text typed after `[[` in the note at `cur_rel`
    /// (`open_text` is that note's text, for its own headings): notes, or
    /// with `Note#` that note's headings, at most `limit`, plus a row to
    /// create a missing note. With nothing typed: notes worth linking from
    /// here (notes that link here, nearby and recently edited notes).
    pub(crate) fn suggest(&self, notes: &NoteStore, query: &str, cur_rel: &str, open_text: &str, limit: usize, out: &mut Vec<Suggestion>) {
        out.clear();
        if let Some((note, heading)) = query.split_once('#') {
            self.suggest_headings(notes, note, heading, cur_rel, open_text, limit, out);
            return;
        }
        let q = fold(query.trim());
        let now = SystemTime::now();
        let cur_dir = parent_rel(cur_rel);
        let cur_nb = self.names.notebook_of(cur_rel);
        let links_here: HashSet<&str> = self.backlinks(cur_rel).iter().map(String::as_str).collect();
        let linked: HashSet<&str> = self
            .links_of(cur_rel)
            .iter()
            .filter_map(|l| match &l.to {
                To::Note(t) => Some(&**t),
                _ => None,
            })
            .collect();
        let mut scored: Vec<(i32, usize)> = Vec::new();
        for (i, rel) in self.names.notes.iter().enumerate() {
            if rel == cur_rel {
                continue;
            }
            let base = if q.is_empty() {
                0
            } else {
                match match_score(&q, &self.names.name_keys[i], &self.names.path_keys[i]) {
                    Some(s) => s,
                    None => continue,
                }
            };
            let mut bonus = 0;
            let dir = parent_rel(rel);
            if dir == cur_dir {
                bonus += 30;
            } else if is_within(rel, cur_nb) {
                bonus += 20;
            }
            if links_here.contains(rel.as_str()) && !linked.contains(rel.as_str()) {
                bonus += if q.is_empty() { 60 } else { 25 };
            } else if linked.contains(rel.as_str()) {
                bonus += 5;
            }
            if let Some(age) = self.names.modified[i].and_then(|m| now.duration_since(m).ok()) {
                bonus += match age.as_secs() {
                    s if s < 86_400 => 20,
                    s if s < 7 * 86_400 => 10,
                    s if s < 30 * 86_400 => 5,
                    _ => 0,
                };
            }
            scored.push((base + bonus, i));
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| self.names.name_keys[a.1].cmp(&self.names.name_keys[b.1])));
        let typed = query.trim();
        let exists = !typed.is_empty() && self.names.resolve(&parse_link(typed), cur_rel).is_some();
        let room = if typed.is_empty() || exists { limit } else { limit.saturating_sub(1).max(1) };
        for &(_, i) in scored.iter().take(room) {
            let rel = &self.names.notes[i];
            let dir = parent_rel(rel);
            out.push(Suggestion {
                kind: SuggestKind::Note,
                label: self.names.names[i].clone(),
                detail: nfc(&notes.titles.folder_path(dir)).into_owned(),
                insert: self.names.wiki_dest(rel, cur_rel),
                shown: self.names.shown_as(rel),
            });
        }
        if !typed.is_empty() && !exists && !typed.contains(['[', ']', '|']) && !opens_elsewhere(typed) {
            let folder = new_note_folder(&self.names, typed, cur_rel);
            let name = format::label(&parse_link(typed).path).trim().to_owned();
            if !name.is_empty() {
                out.push(Suggestion {
                    kind: SuggestKind::Create,
                    label: format!("Create \u{201c}{name}\u{201d}"),
                    detail: match folder.as_deref() {
                        Some(f) => format!("in {}", nfc(&notes.titles.folder_path(f))),
                        None => "new note".into(),
                    },
                    insert: typed.to_owned(),
                    shown: None,
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn suggest_headings(
        &self,
        notes: &NoteStore,
        note: &str,
        heading: &str,
        cur_rel: &str,
        open_text: &str,
        limit: usize,
        out: &mut Vec<Suggestion>,
    ) {
        // A note named by its title is linked by its file's name.
        let mut dest = note.trim_end().to_owned();
        let mut shown = None;
        let (headings, label): (Headings, String) = if note.trim().is_empty() {
            (headings_of(open_text), String::new())
        } else {
            match self.names.resolve(&parse_link(note), cur_rel) {
                Some(rel) if !is_within(&rel, TRASH_DIR) && !is_within(&rel, ".archive") => {
                    let list = if rel == cur_rel {
                        headings_of(open_text)
                    } else if let Some(h) = self.indexed_headings(&rel) {
                        Rc::clone(h)
                    } else if Format::of(&rel) == Some(Format::Markdown) && within_index_limit(notes, &rel) {
                        // Not indexed yet: read it for this list.
                        notes.read(&rel).map(|text| headings_of(&text)).unwrap_or_else(|_| Rc::from(Vec::new()))
                    } else {
                        // Other documents have no headings to link to, and a
                        // note too large to index is never read here.
                        Rc::from(Vec::new())
                    };
                    shown = self.names.shown_as(&rel);
                    if shown.is_some() {
                        dest = self.names.wiki_dest(&rel, cur_rel);
                    }
                    (list, self.names.title_of(&rel, false).unwrap_or_default().to_owned())
                }
                _ => return,
            }
        };
        let q = fold(heading.trim());
        let min = headings.iter().map(|h| h.0).min().unwrap_or(1);
        let mut scored: Vec<(i32, usize)> = headings
            .iter()
            .enumerate()
            .filter_map(|(i, (_, title))| {
                if q.is_empty() {
                    return Some((0, i));
                }
                let key = fold(title);
                match_score(&q, &key, &key).map(|s| (s, i))
            })
            .collect();
        // Document order when nothing is typed, best match first otherwise.
        if !q.is_empty() {
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        }
        for &(_, i) in scored.iter().take(limit) {
            let (level, title) = &headings[i];
            let mut anchor = String::with_capacity(title.len());
            for (j, c) in title.char_indices() {
                match c {
                    '|' => anchor.push_str("%7C"),
                    ']' => anchor.push_str("%5D"),
                    '%' if is_escape(&title[j..]) => anchor.push_str("%25"),
                    c => anchor.push(c),
                }
            }
            out.push(Suggestion {
                kind: SuggestKind::Heading(level.saturating_sub(min) + 1),
                label: title.clone(),
                detail: label.clone(),
                insert: format!("{dest}#{anchor}"),
                shown: shown.as_deref().map(|name| label_for(name, &format!("#{anchor}"))),
            });
        }
    }
}

/// The file at `rel` is small enough to index (and read while typing).
fn within_index_limit(notes: &NoteStore, rel: &str) -> bool {
    notes.abs(rel).ok().and_then(|p| std::fs::metadata(p).ok()).is_some_and(|m| m.len() <= MAX_INDEXED_BYTES)
}

/// Read and parse a note for the index: its links and headings (none, and
/// headings unknown, when it is unreadable or huge).
fn read_note(notes: &NoteStore, rel: &str) -> (Vec<Link>, Option<Headings>) {
    let Ok(path) = notes.abs(rel) else { return (Vec::new(), None) };
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_INDEXED_BYTES) {
        return (Vec::new(), None);
    }
    match notes.read(rel) {
        Ok(text) => (note_links(&text), Some(headings_of(&text))),
        Err(_) => (Vec::new(), None),
    }
}

/// Where a note created for the link `typed` goes: the folder part of the
/// link when that folder exists, else the linking note's notebook, or its
/// own folder outside notebooks.
fn new_note_folder(names: &Names, typed: &str, cur_rel: &str) -> Option<String> {
    let t = parse_link(typed);
    let dir_part = parent_rel(t.path.trim_end_matches('/'));
    if !dir_part.is_empty() {
        let dir = LinkTarget { path: dir_part.to_string(), anchor: None, root: t.root };
        if let Some(d) = names.folder(&dir, cur_rel) {
            return Some(d.clone());
        }
    }
    let nb = names.notebook_of(cur_rel);
    let folder = if nb.is_empty() { parent_rel(cur_rel) } else { nb };
    (!folder.is_empty() && names.is_folder(folder)).then(|| folder.to_owned())
}

/// How well folded query `q` matches a folded name (and folded path).
fn match_score(q: &str, name: &str, path: &str) -> Option<i32> {
    if name == q {
        return Some(1000);
    }
    if let Some(rest) = name.strip_prefix(q) {
        return Some(900 - rest.chars().count().min(100) as i32);
    }
    if let Some(at) = name.find(q) {
        let boundary = name[..at].chars().next_back().is_some_and(|c| !c.is_alphanumeric());
        return Some(if boundary { 700 } else { 500 } - name[..at].chars().count().min(100) as i32);
    }
    if path.contains(q) {
        return Some(300);
    }
    // Letters in order ("lin alg" finds "Linear algebra").
    let mut chars = name.chars();
    let mut gaps = 0;
    for c in q.chars().filter(|c| !c.is_whitespace()) {
        let mut skipped = 0;
        loop {
            match chars.next() {
                Some(n) if n == c => break,
                Some(_) => skipped += 1,
                None => return None,
            }
        }
        gaps += skipped;
    }
    (q.chars().count() >= 2).then(|| 200 - gaps.min(100))
}

/// The link rewrites for a file operation (see [`LinkIndex::plan`]).
#[derive(Debug, Default)]
pub(crate) struct Plan {
    /// Per note (by its path now), the destinations to replace.
    pub fixes: BTreeMap<String, Vec<Fix>>,
    /// Links that now lead somewhere else and could not be rewritten:
    /// (note, destination as written).
    pub lost: Vec<(String, String)>,
}

impl Plan {
    pub(crate) fn is_empty(&self) -> bool {
        self.fixes.is_empty() && self.lost.is_empty()
    }
}

/// Where `rel` is after `moves` (a moved folder takes its contents along).
fn moved(moves: &[(String, String)], rel: &str) -> String {
    moves.iter().find_map(|(old, to)| rewrite_rel(old, to, rel)).unwrap_or_else(|| rel.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(rel: &str) -> NoteEntry {
        NoteEntry::test(rel, false)
    }

    fn dir(rel: &str) -> NoteEntry {
        NoteEntry::test(rel, true)
    }

    fn names(rels: &[&str]) -> Names {
        let mut entries = Vec::new();
        for rel in rels {
            if Format::of(rel).is_some() {
                entries.push(note(rel));
            } else {
                entries.push(dir(rel));
            }
        }
        Names::new(&entries, &BTreeMap::new())
    }

    fn links(text: &str) -> Vec<(String, LinkKind)> {
        let mut v = Vec::new();
        for_each_link(text, |s| {
            assert_eq!(&text[s.range.clone()], s.dest);
            v.push((s.dest.to_owned(), s.kind));
        });
        v
    }

    #[test]
    fn finds_links_with_positions_and_skips_code() {
        let text = "- [[Cells|cell]] and ![[Diagram]]\r\n[notes](../Bio/Cells.md#Parts) <https://a.test> https://b.test\n\
                    `[[not a link]]` \\[[escaped]]\n```\n[[in code]]\n```\n> [[quoted]]";
        assert_eq!(
            links(text),
            [
                ("Cells".into(), LinkKind::Wiki),
                ("Diagram".into(), LinkKind::Wiki),
                ("../Bio/Cells.md#Parts".into(), LinkKind::Markdown),
                ("https://a.test".into(), LinkKind::Url),
                ("https://b.test".into(), LinkKind::Url),
                ("quoted".into(), LinkKind::Wiki),
            ]
        );
        let indexed: Vec<String> = note_links(text).into_iter().map(|l| l.dest.into()).collect();
        assert_eq!(indexed, ["Cells", "Diagram", "../Bio/Cells.md#Parts", "quoted"]);
        // Anchors alone and mail links are not notes. A name that looks like a
        // file still is: a note can be called `photo.png`.
        let indexed: Vec<String> =
            note_links("[[#Only an anchor]] [[photo.png]] [x](mailto:a@b.c) [[Cells]] [[Cells]]")
                .into_iter()
                .map(|l| l.dest.into())
                .collect();
        assert_eq!(indexed, ["photo.png", "Cells"]);
    }

    #[test]
    fn a_link_by_name_leads_to_the_same_note_whatever_the_sidebar_order() {
        let by_name = names(&["CS 101", "CS 101/Intro.md", "Math", "Math/Intro.md", "Index.md"]);
        // Math dragged above CS 101, and Index above both.
        let dragged = names(&["Index.md", "Math", "Math/Intro.md", "CS 101", "CS 101/Intro.md"]);
        for n in [&by_name, &dragged] {
            assert_eq!(n.resolve(&parse_link("Intro"), "Index.md").as_deref(), Some("CS 101/Intro.md"));
            assert_eq!(n.resolve(&parse_link("Intro"), "Math/Other.md").as_deref(), Some("Math/Intro.md"));
        }
        assert!(name_order("A/Intro.md", "Intro.md").is_lt(), "folders come before the notes beside them");
        assert!(name_order("A/B/x.md", "A/x.md").is_lt());
        assert!(name_order("a/x.md", "B/x.md").is_lt(), "caseless");
    }

    #[test]
    fn resolution_matches_paths_names_and_safe_names() {
        let n = names(&["CS 101", "CS 101/Lectures", "CS 101/Lectures/Intro.md", "CS 101/Syllabus.md", "Math", "Math/Intro.md", "Math/Week 1- Intro.md", "Inbox.md"]);
        let r = |link: &str, cur: &str| n.resolve(&parse_link(link), cur);
        assert_eq!(r("Intro", "CS 101/Syllabus.md").as_deref(), Some("CS 101/Lectures/Intro.md"));
        assert_eq!(r("intro", "Math/Other.md").as_deref(), Some("Math/Intro.md"));
        assert_eq!(r("Intro", "Inbox.md").as_deref(), Some("CS 101/Lectures/Intro.md"));
        assert_eq!(r("Math/Intro", "CS 101/Syllabus.md").as_deref(), Some("Math/Intro.md"));
        assert_eq!(r("Lectures/Intro.md", "CS 101/Syllabus.md").as_deref(), Some("CS 101/Lectures/Intro.md"));
        assert_eq!(r("week 1: intro", "Inbox.md").as_deref(), Some("Math/Week 1- Intro.md"));
        assert_eq!(r("Nope", "Inbox.md"), None);
        assert_eq!(n.target("CS 101", "Inbox.md"), Target::Folder("CS 101".into()));
        assert_eq!(n.target("Nope", "Inbox.md"), Target::Missing);
        assert_eq!(n.target("https://x.test", "Inbox.md"), Target::Elsewhere);
        assert_eq!(n.target("#Top", "Inbox.md"), Target::Anchor);
        assert_eq!(n.target("scan.pdf", "Inbox.md"), Target::File);
    }

    #[test]
    fn link_text_names_a_note_unambiguously() {
        let n = names(&["CS 101", "CS 101/Intro.md", "Math", "Math/Intro.md", "Math/Limits.md", "Bio", "Bio/C# basics.md"]);
        assert_eq!(n.wiki_dest("Math/Limits.md", "CS 101/Intro.md"), "Limits");
        // Same name in two notebooks: the bare name works only in its own.
        assert_eq!(n.wiki_dest("Math/Intro.md", "Math/Limits.md"), "Intro");
        assert_eq!(n.wiki_dest("Math/Intro.md", "CS 101/Intro.md"), "Math/Intro");
        let tricky = n.wiki_dest("Bio/C# basics.md", "Math/Limits.md");
        assert_eq!(tricky, "C%23 basics");
        assert_eq!(n.resolve(&parse_link(&tricky), "Math/Limits.md").as_deref(), Some("Bio/C# basics.md"));
    }

    /// A rewritten Markdown link is still a link to the editor, which pairs
    /// parentheses without regard to `<…>`: a lone one in a name is encoded.
    #[test]
    fn rewritten_markdown_links_stay_links() {
        let n = names(&["Bio", "Bio/New(.md", "Bio/C# notes).md", "Bio/Index.md"]);
        for (written, goal, want) in [
            ("<Old.md>", "Bio/New(.md", "<New%28.md>"),
            ("<Old note.md>", "Bio/C# notes).md", "<C%23 notes%29.md>"),
            ("Old note.md", "Bio/New(.md", "New%28.md"),
            ("Old.md", "Bio/C# notes).md", "C%23%20notes%29.md"),
        ] {
            let dest = rewrite_dest(&n, LinkKind::Markdown, written, "Bio/Index.md", Goal::Note(goal));
            assert_eq!(dest.as_deref(), Some(want), "{written} → {goal}");
            let found: Vec<String> = note_links(&format!("[x]({want}) after")).into_iter().map(|l| l.dest.into()).collect();
            assert_eq!(found, [want], "{want} is read back as a link");
            assert_eq!(n.target(want, "Bio/Index.md"), Target::Note(goal.into()));
        }
    }

    #[test]
    fn rewriting_keeps_style_anchor_label_and_encoding() {
        let n = names(&["Bio", "Bio/Cell biology.md", "Bio/Notes", "Bio/Notes/Index.md", "Chem", "Chem/Cell biology.md"]);
        let goal = Goal::Note("Bio/Cell biology.md");
        let w = |written: &str, cur: &str| rewrite_dest(&n, LinkKind::Wiki, written, cur, goal);
        let m = |written: &str, cur: &str| rewrite_dest(&n, LinkKind::Markdown, written, cur, goal);
        assert_eq!(w("Cells#Parts", "Bio/Notes/Index.md").as_deref(), Some("Cell biology#Parts"));
        assert_eq!(w("Old/Cells", "Bio/Notes/Index.md").as_deref(), Some("Bio/Cell biology"));
        assert_eq!(w("Cells.md", "Bio/Notes/Index.md").as_deref(), Some("Cell biology.md"));
        // From Chem the bare name means Chem's note: write the path.
        assert_eq!(w("Cells", "Chem/Lab.md").as_deref(), Some("Bio/Cell biology"));
        assert_eq!(m("../Cells.md#parts", "Bio/Notes/Index.md").as_deref(), Some("../Cell%20biology.md#parts"));
        assert_eq!(m("<../Cells.md>", "Bio/Notes/Index.md").as_deref(), Some("<../Cell biology.md>"));
        assert_eq!(m("../Old cells.md", "Bio/Notes/Index.md").as_deref(), Some("../Cell biology.md"));
        assert_eq!(m("Cells", "Bio/Index.md").as_deref(), Some("Cell%20biology"));
        let folder = rewrite_dest(&n, LinkKind::Wiki, "Old notes", "Chem/Lab.md", Goal::Folder("Bio/Notes"));
        assert_eq!(folder.as_deref(), Some("Bio/Notes"));
    }

    /// When the title heading `# Cells` becomes `# Cell biology`, anchors
    /// that named it get the new title in the form they used: its text, or
    /// its slug. Anchors to other headings, and anchors that still name the
    /// title, stay as they are.
    #[test]
    fn anchors_to_a_retitled_heading_keep_their_form() {
        let retitled = |kind: LinkKind, dest: &str, old: &str, new: &str| {
            let anchor = parse_link(dest).anchor.and_then(|a| retitled_anchor(&a, old, new))?;
            Some(with_anchor(kind, dest, &anchor))
        };
        let w = |dest: &str| retitled(LinkKind::Wiki, dest, "Cells", "Cell biology");
        let m = |dest: &str| retitled(LinkKind::Markdown, dest, "Cells", "Cell biology");
        assert_eq!(w("Cell biology#Cells").as_deref(), Some("Cell biology#Cell biology"));
        assert_eq!(w("Cell biology#cells").as_deref(), Some("Cell biology#cell-biology"));
        assert_eq!(w("Cell biology#CELLS").as_deref(), Some("Cell biology#Cell biology"));
        assert_eq!(w("#Cells").as_deref(), Some("#Cell biology"));
        assert_eq!(w("Cell biology#Parts"), None);
        assert_eq!(w("Cell biology"), None);
        assert_eq!(m("Cell%20biology.md#Cells").as_deref(), Some("Cell%20biology.md#Cell%20biology"));
        assert_eq!(m("Cell%20biology.md#cells").as_deref(), Some("Cell%20biology.md#cell-biology"));
        assert_eq!(m("<Cell biology.md#Cells>").as_deref(), Some("<Cell biology.md#Cell biology>"));
        assert_eq!(m("#cells").as_deref(), Some("#cell-biology"));
        assert_eq!(m("../Bio/Cell%20biology.md#parts"), None);
        // A new title that still matches the anchor needs nothing.
        assert_eq!(retitled(LinkKind::Wiki, "Cells#cells", "Cells", "CELLS"), None);
        assert_eq!(retitled(LinkKind::Wiki, "Ideas#key-ideas", "Key ideas", "Key Ideas"), None);
        // Characters that would end the link are encoded, and decode back.
        for (kind, dest, want, text) in [
            (LinkKind::Wiki, "A#Cells", "A#C%23 [draft%5D (1)", "[[A#C%23 [draft%5D (1)]] after"),
            (LinkKind::Markdown, "A.md#Cells", "A.md#C%23%20[draft]%20%281%29", "[x](A.md#C%23%20[draft]%20%281%29) after"),
        ] {
            let out = retitled(kind, dest, "Cells", "C# [draft] (1)");
            assert_eq!(out.as_deref(), Some(want));
            assert_eq!(parse_link(want).anchor.as_deref(), Some("C# [draft] (1)"));
            let found: Vec<String> = note_links(text).into_iter().map(|l| l.dest.into()).collect();
            assert_eq!(found, [want], "{want} is read back as a link");
        }
    }

    /// A rewrite that has to wait keeps the anchor it was planned with.
    #[test]
    fn waiting_fixes_keep_their_new_anchor() {
        let n = names(&["Bio", "Bio/Cell biology.md", "Bio/Lab.md"]);
        let fix = |kind, from: &str, to: &str| Fix { kind, from: from.into(), to: to.into(), goal: "Bio/Cell biology.md".into(), folder: false, shown: None };
        let wiki = fix(LinkKind::Wiki, "Cells#Cells", "Cell biology#Cell biology");
        assert_eq!(retarget(&n, "Bio/Lab.md", &wiki), Retarget::Fix(wiki.clone()));
        let own = fix(LinkKind::Markdown, "#cells", "#cell-biology");
        assert_eq!(retarget(&n, "Bio/Cell biology.md", &own), Retarget::Fix(own.clone()));
    }

    #[test]
    fn applying_fixes_moves_the_caret_with_the_text() {
        let text = "See [[Old]] and [x](Old.md) but `[[Old]]` and [[Old|label]]";
        let fixes = [
            Fix { kind: LinkKind::Wiki, from: "Old".into(), to: "Newer name".into(), goal: "Newer name.md".into(), folder: false, shown: None },
            Fix { kind: LinkKind::Markdown, from: "Old.md".into(), to: "Newer%20name.md".into(), goal: "Newer name.md".into(), folder: false, shown: None },
        ];
        let (out, edits) = apply_fixes(text, &fixes).unwrap();
        assert_eq!(out, "See [[Newer name]] and [x](Newer%20name.md) but `[[Old]]` and [[Newer name|label]]");
        let end = text.chars().count();
        assert_eq!(moved_char_index(text, &out, &edits, end), out.chars().count());
        assert_eq!(moved_char_index(text, &out, &edits, 2), 2);
        // Inside a replaced destination: to its end.
        let inside = text.find("Old").unwrap() + 1;
        assert_eq!(moved_char_index(text, &out, &edits, inside), "See [[Newer name".len());
        assert!(apply_fixes("nothing here", &fixes).is_none());
    }

    #[test]
    fn suggestions_rank_names_and_offer_to_create() {
        let n = names(&["Bio", "Bio/Cell biology.md", "Bio/Cells.md", "Bio/Genetics.md", "Chem", "Chem/Cells.md", "Linear algebra.md"]);
        let index = LinkIndex { built: true, names: n, ..Default::default() };
        let store = NoteStore::new(std::env::temp_dir().join("magnetite-links-suggest-unused"));
        let mut out = Vec::new();
        index.suggest(&store, "cel", "Bio/Genetics.md", "", 8, &mut out);
        let labels: Vec<(&str, &str)> = out.iter().map(|s| (s.label.as_str(), s.detail.as_str())).collect();
        assert_eq!(labels[0], ("Cells", "Bio"));
        assert!(labels.contains(&("Cells", "Chem")) && labels.contains(&("Cell biology", "Bio")));
        // The same name in two notebooks gets text that tells them apart.
        let chem = out.iter().find(|s| s.detail == "Chem").unwrap();
        assert_eq!(chem.insert, "Chem/Cells");
        // Nothing is named "cel" yet: creating it comes last.
        assert_eq!(out.iter().filter(|s| s.kind == SuggestKind::Create).count(), 1);
        assert_eq!(out.last().map(|s| s.kind), Some(SuggestKind::Create));
        // An existing name offers no Create.
        index.suggest(&store, "cells", "Bio/Genetics.md", "", 8, &mut out);
        assert!(out.iter().all(|s| s.kind != SuggestKind::Create));
        index.suggest(&store, "lin alg", "Bio/Genetics.md", "", 8, &mut out);
        assert_eq!(out[0].label, "Linear algebra");
        index.suggest(&store, "Mitosis", "Bio/Genetics.md", "", 8, &mut out);
        let create = out.last().unwrap();
        assert_eq!((create.kind, create.detail.as_str(), create.insert.as_str()), (SuggestKind::Create, "in Bio", "Mitosis"));
        index.suggest(&store, "#", "Bio/Genetics.md", "# Genes\n## Alleles | traits\n", 8, &mut out);
        let headings: Vec<&str> = out.iter().map(|s| s.insert.as_str()).collect();
        assert_eq!(headings, ["#Genes", "#Alleles %7C traits"]);
        assert_eq!(out[1].kind, SuggestKind::Heading(2));
        // A web address can't become a note link: it would open the website.
        index.suggest(&store, "www.example.com", "Bio/Genetics.md", "", 8, &mut out);
        assert!(out.iter().all(|s| s.kind != SuggestKind::Create));
    }

    /// Generated link text always opens the note it was made for: never a
    /// website, and never a different note that drops a needed `.md`.
    #[test]
    fn link_text_for_notes_named_like_web_addresses_or_md_files() {
        let n = names(&[
            "Web",
            "Web/www.example.com.md",
            "Web/Other.md",
            "www.top.org.md",
            "Docs",
            "Docs/Report.md.md",
            "Docs/Report.md",
            "Docs/Index.md",
            "Inbox.md",
        ]);
        let note = |rel: &str| Target::Note(rel.into());
        // The name alone opens the website, so the path is written instead.
        let web = n.wiki_dest("Web/www.example.com.md", "Inbox.md");
        assert_eq!(web, "Web/www.example.com");
        assert_eq!(n.target(&web, "Inbox.md"), note("Web/www.example.com.md"));
        let top = n.wiki_dest("www.top.org.md", "Inbox.md");
        assert_eq!(top, "/www.top.org");
        assert_eq!(n.target(&top, "Inbox.md"), note("www.top.org.md"));
        // A note titled `Report.md` keeps its `.md`: `Report.md` is the other note.
        let report = n.wiki_dest("Docs/Report.md.md", "Docs/Index.md");
        assert_eq!(report, "Report.md.md");
        assert_eq!(n.target(&report, "Docs/Index.md"), note("Docs/Report.md.md"));
        assert_eq!(n.wiki_dest("Docs/Report.md", "Docs/Index.md"), "Report");
        // Rewritten links follow the same rules.
        let w = |cur: &str, goal: &str| rewrite_dest(&n, LinkKind::Wiki, "Old", cur, Goal::Note(goal));
        let m = |cur: &str, goal: &str| rewrite_dest(&n, LinkKind::Markdown, "Old", cur, Goal::Note(goal));
        assert_eq!(w("Inbox.md", "Web/www.example.com.md").as_deref(), Some("Web/www.example.com"));
        assert_eq!(w("Docs/Index.md", "Docs/Report.md.md").as_deref(), Some("Report.md.md"));
        assert_eq!(m("Web/Other.md", "Web/www.example.com.md").as_deref(), Some("/Web/www.example.com"));
        assert_eq!(m("Docs/Index.md", "Docs/Report.md.md").as_deref(), Some("Report.md.md"));
    }

    /// A change to a note's headings alone (made in another editor) is
    /// seen at the next rescan: `#heading` links into it are checked again.
    #[test]
    fn heading_changes_recheck_heading_links() {
        let root = std::env::temp_dir().join(format!("magnetite-links-headings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let start = SystemTime::now() - std::time::Duration::from_secs(3600);
        let write = |name: &str, text: &str, minutes: u64| {
            let path = root.join(name);
            std::fs::write(&path, text).unwrap();
            let at = start + std::time::Duration::from_secs(60 * minutes);
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(at).unwrap();
        };
        write("A.md", "# A\n## Old\n", 0);
        write("B.md", "See [[A#Old]] and [[A#New]].", 0);
        let mut notes = NoteStore::new(root.clone());
        notes.scan();
        let mut index = LinkIndex::default();
        index.refresh(&notes, &BTreeMap::new(), Some(("B.md", "See [[A#Old]] and [[A#New]].")));
        assert!(!index.broken("A#Old", "B.md") && index.broken("A#New", "B.md"));
        let gen = index.generation();

        // Text that leaves links and headings alone changes nothing.
        write("A.md", "# A\n## Old\nMore notes.\n", 1);
        notes.scan();
        index.refresh(&notes, &BTreeMap::new(), None);
        assert_eq!(index.generation(), gen);

        write("A.md", "# A\n## New\nMore notes.\n", 2);
        notes.scan();
        index.refresh(&notes, &BTreeMap::new(), None);
        assert_ne!(index.generation(), gen);
        assert!(index.broken("A#Old", "B.md") && !index.broken("A#New", "B.md"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn links_reach_documents_of_every_format() {
        let n = names(&[
            "Notebook", "Notebook/A", "Notebook/A/List.txt", "Notebook/B", "Notebook/B/List.txt", "Notebook/Index.md",
            "Notebook/Notes.md", "Notebook/Notes.txt", "Notebook/fib.py",
        ]);
        let r = |dest: &str| n.resolve(&parse_link(dest), "Notebook/Index.md");
        // An extensionless path reaches the document in that folder, not
        // another with the same name.
        assert_eq!(r("[[B/List]]").as_deref(), Some("Notebook/B/List.txt"));
        assert_eq!(r("[[A/List]]").as_deref(), Some("Notebook/A/List.txt"));
        // A bare name prefers the Markdown note; an extension picks the file.
        assert_eq!(r("[[Notes]]").as_deref(), Some("Notebook/Notes.md"));
        assert_eq!(r("[[notes.TXT]]").as_deref(), Some("Notebook/Notes.txt"));
        assert_eq!(r("[[fib]]").as_deref(), Some("Notebook/fib.py"));
        assert_eq!(r("[[fib.md]]"), None);
        assert_eq!(n.wiki_dest("Notebook/B/List.txt", "Notebook/Index.md"), "Notebook/B/List.txt");
        assert_eq!(n.wiki_dest("Notebook/Notes.txt", "Notebook/Index.md"), "Notes.txt");
        assert!(is_file_link("scan.pdf") && !is_file_link("List.txt"));
        assert_eq!(n.target("[[B/List.txt]]", "Notebook/Index.md"), Target::Note("Notebook/B/List.txt".into()));
        // A Markdown note named like a file keeps its ".md" in links.
        let n = names(&["Notebook", "Notebook/Index.md", "Notebook/Report.txt.md", "Notebook/Old.md.md"]);
        assert_eq!(n.wiki_dest("Notebook/Report.txt.md", "Notebook/Index.md"), "Report.txt.md");
        assert_eq!(n.wiki_dest("Notebook/Old.md.md", "Notebook/Index.md"), "Old.md.md");
        assert_eq!(n.resolve(&parse_link("[[Report.txt.md]]"), "Notebook/Index.md").as_deref(), Some("Notebook/Report.txt.md"));
    }

    #[test]
    fn only_markdown_notes_count_as_linking() {
        let root = std::env::temp_dir().join(format!("magnetite-links-formats-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Index.md"), "# Index").unwrap();
        std::fs::write(root.join("Real.md"), "See [[Index]].").unwrap();
        std::fs::write(root.join("Plain.txt"), "[[Index]] is just text here.").unwrap();
        let mut notes = NoteStore::new(root.clone());
        notes.scan();
        let mut index = LinkIndex::default();
        index.refresh(&notes, &BTreeMap::new(), None);
        assert_eq!(index.backlinks("Index.md"), ["Real.md".to_string()]);
        assert!(index.links_of("Plain.txt").is_empty());
        index.update("Plain.txt", "[[Index]] again", None);
        assert_eq!(index.backlinks("Index.md"), ["Real.md".to_string()]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn heading_suggestions_read_only_markdown_notes() {
        let root = std::env::temp_dir().join(format!("magnetite-links-heading-suggestions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Index.md"), "x").unwrap();
        std::fs::write(root.join("data.csv"), "# Fake\n1,2\n").unwrap();
        std::fs::write(root.join("Notes.md"), "# Real\n").unwrap();
        let mut notes = NoteStore::new(root.clone());
        notes.scan();
        let mut index = LinkIndex::default();
        index.refresh(&notes, &BTreeMap::new(), None);
        let mut out = Vec::new();
        index.suggest(&notes, "data.csv#", "Index.md", "", 10, &mut out);
        assert!(out.iter().all(|s| !s.label.contains("Fake")), "a data file is never read for headings");
        out.clear();
        index.suggest(&notes, "Notes#", "Index.md", "", 10, &mut out);
        assert!(out.iter().any(|s| s.label.contains("Real")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fuzzy_scores_prefer_prefixes_and_word_starts() {
        let s = |q: &str, name: &str| match_score(q, name, name);
        assert!(s("cell", "cell") > s("cell", "cells"));
        assert!(s("cell", "cells") > s("cell", "plant cells"));
        assert!(s("cell", "plant cells") > s("cell", "excellent"));
        assert!(s("la", "linear algebra").is_some());
        assert_eq!(s("zz", "linear algebra"), None);
    }

    #[test]
    fn relative_paths() {
        assert_eq!(relative_path("Bio/Notes", "Bio/Cells.md"), "../Cells.md");
        assert_eq!(relative_path("", "Bio/Cells.md"), "Bio/Cells.md");
        assert_eq!(relative_path("Bio", "Chem/A/B.md"), "../Chem/A/B.md");
        assert_eq!(relative_path("Bio", "Bio/B.md"), "B.md");
    }

    #[test]
    fn a_name_prefers_the_nearest_notebook() {
        let rels = [
            "Art", "Art/Syllabus.md",
            "School", "School/CS", "School/CS/Labs", "School/CS/Labs/Lab 1.md", "School/CS/Syllabus.md",
            "School/Math", "School/Math/Unit 1", "School/Math/Unit 1/Sets.md", "School/Math/Syllabus.md",
        ];
        let tree = |notebooks: &[&str]| -> Names {
            let mut entries: Vec<NoteEntry> = rels.iter().map(|r| NoteEntry::test(r, Format::of(r).is_none())).collect();
            for e in &mut entries {
                e.notebook_len = notebooks.iter().filter(|nb| e.rel == **nb || is_within(&e.rel, nb)).map(|nb| nb.len()).max().unwrap_or(0);
            }
            Names::new(&entries, &BTreeMap::new())
        };
        let from = |n: &Names, cur: &str| n.resolve(&parse_link("[[Syllabus]]"), cur).unwrap();
        // One notebook at the top, as every tree was before: the first by name in it.
        let old = tree(&["Art", "School"]);
        assert_eq!(from(&old, "School/Math/Unit 1/Sets.md"), "School/CS/Syllabus.md");
        // A notebook per class, in a folder or in a notebook: its own.
        for school in [&["Art", "School/CS", "School/Math"][..], &["Art", "School", "School/CS", "School/Math"][..]] {
            let n = tree(school);
            assert_eq!(from(&n, "School/Math/Unit 1/Sets.md"), "School/Math/Syllabus.md");
            assert_eq!(from(&n, "School/CS/Labs/Lab 1.md"), "School/CS/Syllabus.md");
            assert_eq!(new_note_folder(&n, "New", "School/Math/Unit 1/Sets.md").as_deref(), Some("School/Math"));
        }
        // A notebook of its own still prefers the notebooks it is in to others.
        let unit = tree(&["Art", "School/CS", "School/Math", "School/Math/Unit 1"]);
        assert_eq!(from(&unit, "School/Math/Unit 1/Sets.md"), "School/Math/Syllabus.md");
        // The index notices a change of kind alone.
        assert_ne!(old.key, unit.key);
    }

    fn titled(rel: &str, title: &str) -> NoteEntry {
        NoteEntry { name: title.to_owned(), ..note(rel) }
    }

    fn index(entries: &[NoteEntry], files: &[(&str, &str)]) -> LinkIndex {
        let names = Names::new(entries, &BTreeMap::new());
        let mut index = LinkIndex { built: true, names, ..Default::default() };
        for (rel, text) in files {
            index.update(rel, text, None);
        }
        index
    }

    /// What `text`, in `Log.md`, becomes when `before` turns into `after`.
    fn followed(before: &[NoteEntry], after: &[NoteEntry], moves: &[(&str, &str)], created: &[&str], text: &str) -> String {
        let moves: Vec<_> = moves.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect();
        let created: Vec<_> = created.iter().map(|c| (*c).to_owned()).collect();
        let plan = index(before, &[("Log.md", text)]).plan(&Names::new(after, &BTreeMap::new()), &moves, &created);
        assert!(plan.lost.is_empty(), "{:?}", plan.lost);
        plan.fixes.get("Log.md").and_then(|f| apply_fixes(text, f)).map_or_else(|| text.to_owned(), |(new, _)| new)
    }

    #[test]
    fn a_title_is_found_after_a_files_name() {
        let folder = NoteEntry { name: "CS 101".into(), ..dir("cs_101") };
        let n = Names::new(&[note("Log.md"), folder, titled("cs_101/week_1.md", "Week 1"), note("cs_101/Week 2.md"), titled("week-2.md", "Week 2")], &BTreeMap::new());
        let to = |d: &str| n.resolve(&parse_link(d), "Log.md");
        assert_eq!(to("Week 1").as_deref(), Some("cs_101/week_1.md"));
        assert_eq!(to("week_1").as_deref(), Some("cs_101/week_1.md"));
        assert_eq!(to("CS 101/Week 1").as_deref(), Some("cs_101/week_1.md"));
        assert_eq!(to("Week 2").as_deref(), Some("cs_101/Week 2.md"), "the file with that name comes first");
        assert_eq!(n.folder(&parse_link("CS 101"), "Log.md").map(String::as_str), Some("cs_101"));
        assert_eq!(n.wiki_dest("cs_101/week_1.md", "Log.md"), "week_1");
        assert_eq!((n.shown_as("cs_101/week_1.md").as_deref(), n.shown_as("cs_101/Week 2.md")), (Some("Week 1"), None));
    }

    #[test]
    fn links_to_a_file_named_in_a_style_show_its_title() {
        let (plain, styled) = ([note("Log.md"), note("Week 1.md")], [note("Log.md"), titled("week_1.md", "Week 1")]);
        let there = [("Week 1.md", "week_1.md")];
        let to = |text: &str| followed(&plain, &styled, &there, &[], text);
        assert_eq!(to("[[Week 1]] and [[Week 1|that one]]"), "[[week_1|Week 1]] and [[week_1|that one]]");
        assert_eq!(to("[[Week 1#Key ideas]]"), "[[week_1#Key ideas|Week 1 \u{203a} Key ideas]]");
        assert_eq!(to("| [[Week 1]] | [[Week 1\\|x]] |"), "| [[week_1\\|Week 1]] | [[week_1\\|x]] |");
        assert_eq!(to("[Week 1](Week%201.md)"), "[Week 1](week_1.md)");
        // And back: a label that was only the title goes, chosen words stay.
        let back = |text: &str| followed(&styled, &plain, &[("week_1.md", "Week 1.md")], &[], text);
        for text in ["[[Week 1]] and [[Week 1|that one]]", "[[Week 1#Key ideas]]", "| [[Week 1]] | [[Week 1\\|x]] |", "[Week 1](Week%201.md)"] {
            assert_eq!(back(&to(text)), text);
        }
    }

    #[test]
    fn a_label_that_is_the_title_follows_it() {
        let one = |title: &str| [note("Log.md"), titled("week_1.md", title)];
        let moved = [note("Log.md"), titled("week_2.md", "Week 2")];
        assert_eq!(followed(&one("Week 1"), &moved, &[("week_1.md", "week_2.md")], &[], "[[week_1|Week 1]] [[week_1|this]]"), "[[week_2|Week 2]] [[week_2|this]]");
        // Only the title changed.
        assert_eq!(followed(&one("Week 1"), &one("week 1!"), &[("week_1.md", "week_1.md")], &[], "[[week_1|Week 1]] [[week_1|this]]"), "[[week_1|week 1!]] [[week_1|this]]");
    }

    #[test]
    fn a_link_to_a_note_made_for_it_names_its_file() {
        let (before, after) = ([note("Log.md")], [note("Log.md"), titled("week_1_intro.md", "Week 1 Intro")]);
        assert_eq!(followed(&before, &after, &[], &["week_1_intro.md"], "[[Week 1 Intro]] [[Other]]"), "[[week_1_intro|Week 1 Intro]] [[Other]]");
        // Other apps don't find a name that no file can have.
        let safe = [note("Log.md"), titled("Essay- why-.md", "Essay: why?")];
        assert_eq!(followed(&before, &safe, &[], &["Essay- why-.md"], "[[Essay: why?]]"), "[[Essay- why-|Essay: why?]]");
    }

    #[test]
    fn suggestions_write_the_file_and_show_the_title() {
        let ix = index(&[note("Log.md"), titled("week_1.md", "Week 1")], &[("week_1.md", "# Key ideas")]);
        let store = NoteStore::new(std::path::PathBuf::from("/nowhere"));
        let mut out = Vec::new();
        ix.suggest(&store, "week 1", "Log.md", "", 5, &mut out);
        assert_eq!((out[0].label.as_str(), out[0].insert.as_str(), out[0].shown.as_deref()), ("Week 1", "week_1", Some("Week 1")));
        assert_eq!(out.len(), 1, "nothing to create");
        ix.suggest(&store, "Week 1#", "Log.md", "", 5, &mut out);
        assert_eq!((out[0].insert.as_str(), out[0].shown.as_deref()), ("week_1#Key ideas", Some("Week 1 \u{203a} Key ideas")));
    }
}
