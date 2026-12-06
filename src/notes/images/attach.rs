//! Adding image files to notes, and keeping a note's own image folder and
//! relative image links in step when the note is renamed, moved, trashed or
//! restored. Like version history, these are `NoteStore` operations: the UI
//! never touches the filesystem itself.

use std::fs;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

use super::links::{self, assets_rel, format_destination, markup, Resolved};
use crate::model::ImageStorage;
use crate::notes::store::{file_identity, hash_str, sanitize_component, NoteStore, MAX_DEPTH, NOTE_EXT};
use crate::storage::{atomic_write, rename_no_replace};

/// Largest image file Magnetite copies into a note (and shows).
pub const MAX_IMAGE_BYTES: u64 = 100 * 1024 * 1024;

/// Image files Magnetite can't draw but still keeps with a note and opens
/// with the default app, by extension.
const OTHER_IMAGE_EXTS: &[&str] = &["svg", "heic", "heif", "avif", "jxl", "tif", "tiff", "ico", "psd"];

/// The formats Magnetite draws, for messages.
pub const SHOWN_FORMATS: &str = "PNG, JPEG, GIF, WebP or BMP";

/// What kind of image a file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Magnetite can draw it.
    Picture(image::ImageFormat),
    /// An image format Magnetite can only open with another app.
    Other,
}

/// Look at the first bytes of a file (never its name alone) to tell whether
/// it is an image. `Ok(None)`: not an image.
pub fn sniff(path: &Path) -> io::Result<Option<Kind>> {
    let mut head = [0u8; 64];
    let mut file = fs::File::open(path)?;
    let mut n = 0;
    while n < head.len() {
        match file.read(&mut head[n..])? {
            0 => break,
            k => n += k,
        }
    }
    if let Ok(format) = image::guess_format(&head[..n]) {
        if format.reading_enabled() {
            return Ok(Some(Kind::Picture(format)));
        }
    }
    Ok(has_image_extension(path, OTHER_IMAGE_EXTS).then_some(Kind::Other))
}

fn has_image_extension(path: &Path, exts: &[&str]) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| exts.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// A file path that looks like an image by its name, for the drop hint
/// (a dragged file can't be read until it is dropped).
pub fn looks_like_image(path: &Path) -> bool {
    has_image_extension(path, &["png", "jpg", "jpeg", "gif", "webp", "bmp"]) || has_image_extension(path, OTHER_IMAGE_EXTS)
}

/// A shared image folder as written in Settings, made safe: each part a
/// valid file name, at most four levels, never hidden.
pub fn clean_folder(folder: &str) -> Option<String> {
    let parts: Vec<String> = folder.split(['/', '\\']).filter(|p| !p.trim().is_empty()).filter_map(sanitize_component).collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    Some(parts.join("/"))
}

/// What adding one file to a note produced.
#[derive(Debug, PartialEq, Eq)]
pub struct Added {
    /// The Markdown to insert.
    pub markup: String,
    /// Its link destination alone, as written between the parentheses.
    pub dest: String,
    /// No new file was written: an identical copy was already there, or
    /// the note links to the file where it is.
    pub reused: bool,
}

/// Image links the store rewrote in a note's file after a move, so the open
/// copy of that note can make the same change.
#[derive(Debug)]
pub struct LinkRewrite {
    /// Where the note is now.
    pub rel: String,
    /// Hash of the text the edits apply to.
    pub before: u64,
    pub edits: Vec<links::Edit>,
}

fn refuse(text: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, text.into())
}

impl NoteStore {
    /// Add the image at `source` to the note at `note_rel`, kept the way
    /// `storage` says, and return the Markdown that shows it.
    pub fn add_image(&self, note_rel: &str, source: &Path, storage: ImageStorage, shared_folder: &str) -> io::Result<Added> {
        let meta = fs::metadata(source)?;
        if !meta.is_file() {
            return Err(refuse("Only image files can be added to a note"));
        }
        if meta.len() > MAX_IMAGE_BYTES {
            return Err(refuse(format!("It is larger than {} MB", MAX_IMAGE_BYTES / (1024 * 1024))));
        }
        let kind = sniff(source)?.ok_or_else(|| refuse(format!("It isn't an image ({SHOWN_FORMATS})")))?;
        let original = source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut name = sanitize_component(&original).unwrap_or_else(|| "Image".to_owned());
        if !name.contains('.') {
            if let Kind::Picture(format) = kind {
                if let Some(ext) = format.extensions_str().first() {
                    name = format!("{name}.{ext}");
                }
            }
        }
        let alt = links::alt_from_file_name(&name);
        let root = self.root.canonicalize()?;
        let source_real = source.canonicalize()?;
        let folder = match storage {
            ImageStorage::LinkOriginal => {
                let dest = match links::relative_to_root(&root, &source_real, note_rel) {
                    Some(rel) => rel,
                    None => links::absolute_link(&source_real).ok_or_else(|| refuse("Its location can't be written in a link"))?,
                };
                let dest = format_destination(&dest);
                return Ok(Added { markup: markup(&alt, &dest), dest, reused: true });
            }
            ImageStorage::NoteFolder => assets_rel(note_rel).ok_or_else(|| refuse("Images can only be added to notes"))?,
            ImageStorage::SharedFolder => {
                clean_folder(shared_folder).ok_or_else(|| refuse("The shared image folder in Settings isn't a valid folder name"))?
            }
        };
        // A file already in that folder is linked where it is, not copied again.
        let dir_real = self.abs(&folder)?.canonicalize().ok();
        let stored = if dir_real.as_deref().is_some_and(|d| source_real.parent() == Some(d)) {
            let file = source_real.file_name().and_then(|n| n.to_str()).ok_or_else(|| refuse("Its name can't be written in a link"))?;
            (format!("{folder}/{file}"), true)
        } else {
            self.store_copy(&folder, &name, source, meta.len())?
        };
        let (rel, reused) = stored;
        let target = Resolved { up: 0, parts: rel.split('/').map(str::to_owned).collect() };
        let dest = format_destination(&links::relative(note_rel, &target));
        Ok(Added { markup: markup(&alt, &dest), dest, reused })
    }

    /// Copy `source` into `folder` as `name`, or as `name 2`, `name 3`, … when
    /// that is taken by a different file. An identical file already there is
    /// reused. The copy appears under its final name only once complete, and
    /// never replaces an existing file. Returns its rel path and whether it
    /// was reused.
    fn store_copy(&self, folder: &str, name: &str, source: &Path, len: u64) -> io::Result<(String, bool)> {
        let dir = self.abs(folder)?;
        fs::create_dir_all(&dir)?;
        // Checked again now that it exists: never write through a link.
        let dir = self.abs(folder)?;
        if !fs::symlink_metadata(&dir)?.is_dir() {
            return Err(refuse("The image folder isn't a folder"));
        }
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 => (&name[..i], &name[i..]),
            _ => (name, ""),
        };
        for i in 1..=10_000u32 {
            let candidate = if i == 1 { name.to_owned() } else { format!("{stem} {i}{ext}") };
            let path = dir.join(&candidate);
            let rel = format!("{folder}/{candidate}");
            match fs::symlink_metadata(&path) {
                Ok(meta) => {
                    if meta.is_file() && meta.len() == len && same_content(&path, source)? {
                        return Ok((rel, true));
                    }
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            let part = dir.join(format!(".{candidate}.{}-{i}.part", std::process::id()));
            if let Err(e) = fs::copy(source, &part) {
                let _ = fs::remove_file(&part);
                return Err(e);
            }
            match rename_no_replace(&part, &path) {
                Ok(()) => return Ok((rel, false)),
                Err(e) => {
                    let _ = fs::remove_file(&part);
                    // Another copy took the name meanwhile: look at it again.
                    if e.kind() != io::ErrorKind::AlreadyExists {
                        return Err(e);
                    }
                }
            }
        }
        Err(io::Error::other("Could not find a free file name"))
    }

    /// After the note at `from` moved to `to`: take its image folder along
    /// and, when `links_from` is given (the path its relative links were
    /// written for), rewrite those links so they still find the same files.
    /// Problems never fail the move itself; they become a warning.
    pub(crate) fn follow_images(&mut self, from: &str, to: &str, links_from: Option<&str>) {
        self.link_rewrites.clear();
        let moved = match self.move_assets(from, to) {
            Ok(moved) => moved,
            Err(e) => {
                self.image_warning = Some(format!("Could not move the images of \u{201c}{}\u{201d}: {e}", note_name(to)));
                false
            }
        };
        let Some(links_from) = links_from else { return };
        let mut map = vec![(from.to_owned(), to.to_owned())];
        if moved {
            if let (Some(a), Some(b)) = (assets_rel(links_from), assets_rel(to)) {
                map.push((a, b));
            }
        }
        if let Err(e) = self.rewrite_note(links_from, to, &map) {
            self.image_warning = Some(format!("Could not update the image links in \u{201c}{}\u{201d}: {e}", note_name(to)));
        }
    }

    /// After a folder moved from `from` to `to`, keep the relative image
    /// links of every note inside it pointing at the same files.
    pub(crate) fn follow_images_in_folder(&mut self, from: &str, to: &str) {
        self.link_rewrites.clear();
        let Ok(dir) = self.abs(to) else { return };
        let mut notes = Vec::new();
        collect_notes(&dir, "", 0, &mut notes);
        let map = [(from.to_owned(), to.to_owned())];
        let mut failed = 0;
        for suffix in notes {
            let (old, new) = (format!("{from}/{suffix}"), format!("{to}/{suffix}"));
            if self.rewrite_note(&old, &new, &map).is_err() {
                failed += 1;
            }
        }
        if failed > 0 {
            self.image_warning = Some(format!("Could not update the image links in {failed} note{}", if failed == 1 { "" } else { "s" }));
        }
    }

    /// Rewrite the image links of the note now at `to`, written for `from`.
    fn rewrite_note(&mut self, from: &str, to: &str, map: &[(String, String)]) -> io::Result<()> {
        let path = self.abs(to)?;
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            // Not UTF-8: never rewrite bytes that can't be read back exactly.
            Err(e) if e.kind() == io::ErrorKind::InvalidData => return Ok(()),
            Err(e) => return Err(e),
        };
        if !text.contains("![") {
            return Ok(());
        }
        let edits = links::rewrite(&text, &links::Move { from, to, moved: map });
        if edits.is_empty() {
            return Ok(());
        }
        atomic_write(&path, links::apply(&text, &edits).as_bytes())?;
        self.link_rewrites.push(LinkRewrite { rel: to.to_owned(), before: hash_str(&text), edits });
        Ok(())
    }

    /// Move the image folder of the note at `from` to the one for `to`.
    /// Returns whether a folder moved. A folder already at the destination
    /// is never replaced (an empty one is).
    fn move_assets(&self, from: &str, to: &str) -> io::Result<bool> {
        let (Some(src_rel), Some(dst_rel)) = (assets_rel(from), assets_rel(to)) else { return Ok(false) };
        if src_rel == dst_rel {
            return Ok(false);
        }
        let src = self.abs(&src_rel)?;
        let src_meta = match fs::symlink_metadata(&src) {
            Ok(meta) if meta.is_dir() => meta,
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        let dst = self.abs(&dst_rel)?;
        // A case-only rename on a case-insensitive volume: the destination is the source.
        if crate::notes::equivalent_name(&src_rel, &dst_rel)
            && fs::symlink_metadata(&dst).is_ok_and(|meta| file_identity(&meta) == file_identity(&src_meta))
        {
            fs::rename(&src, &dst)?;
            return Ok(true);
        }
        match rename_no_replace(&src, &dst) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                // An empty leftover folder may give way; anything else stays.
                if fs::remove_dir(&dst).is_ok() {
                    rename_no_replace(&src, &dst)?;
                    return Ok(true);
                }
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// Delete the image folder of a note that was permanently deleted.
    pub(crate) fn delete_assets(&self, note_rel: &str) -> io::Result<()> {
        let Some(rel) = assets_rel(note_rel) else { return Ok(()) };
        let path = self.abs(&rel)?;
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => fs::remove_dir_all(&path),
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

fn note_name(rel: &str) -> &str {
    crate::notes::ui::display_name(rel)
}

/// Whether two files hold the same bytes.
fn same_content(a: &Path, b: &Path) -> io::Result<bool> {
    if let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) {
        if ma.len() != mb.len() {
            return Ok(false);
        }
        if file_identity(&ma) == file_identity(&mb) && cfg!(unix) {
            return Ok(true);
        }
    }
    let (mut ra, mut rb) = (BufReader::new(fs::File::open(a)?), BufReader::new(fs::File::open(b)?));
    let (mut ba, mut bb) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
    loop {
        let n = read_full(&mut ra, &mut ba)?;
        let m = read_full(&mut rb, &mut bb)?;
        if n != m || ba[..n] != bb[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

fn read_full(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// Notes under `dir` (relative paths), at the depths the tree shows,
/// skipping hidden folders (trash, history).
fn collect_notes(dir: &Path, prefix: &str, depth: usize, out: &mut Vec<String>) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.filter_map(Result::ok) {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        let rel = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        if ft.is_dir() {
            collect_notes(&e.path(), &rel, depth + 1, out);
        } else if ft.is_file() && Path::new(&name).extension().is_some_and(|x| x.eq_ignore_ascii_case(NOTE_EXT)) {
            out.push(rel);
        }
    }
}

/// The absolute file an image destination in the note at `note_rel` names.
pub fn resolve_file(root: &Path, note_rel: &str, target: &links::Target) -> Option<PathBuf> {
    match target {
        links::Target::Relative(rel) => Some(links::resolve(note_rel, rel).to_path(root)),
        links::Target::Absolute(p) => Some(p.clone()),
        links::Target::Remote => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::images::test_png as png;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("magnetite-images-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn same_name_images_get_distinct_files_and_identical_ones_are_reused() {
        let base = tmp("dedupe");
        let root = base.join("notes");
        let mut store = NoteStore::new(root.clone());
        fs::create_dir_all(root.join("CS 101")).unwrap();
        let note = store.create_note("CS 101", "Week 1", "").unwrap();
        let (a, b) = (base.join("a"), base.join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("photo.png"), png(1)).unwrap();
        fs::write(b.join("photo.png"), png(2)).unwrap();
        let first = store.add_image(&note, &a.join("photo.png"), ImageStorage::NoteFolder, "").unwrap();
        assert_eq!(first.markup, "![photo](<Week 1.assets/photo.png>)");
        assert_eq!(first.dest, "<Week 1.assets/photo.png>");
        assert!(!first.reused);
        let second = store.add_image(&note, &b.join("photo.png"), ImageStorage::NoteFolder, "").unwrap();
        assert_eq!(second.markup, "![photo](<Week 1.assets/photo 2.png>)");
        assert_eq!(fs::read(root.join("CS 101/Week 1.assets/photo.png")).unwrap(), png(1));
        assert_eq!(fs::read(root.join("CS 101/Week 1.assets/photo 2.png")).unwrap(), png(2));
        // The same picture again is not copied a third time.
        let again = store.add_image(&note, &a.join("photo.png"), ImageStorage::NoteFolder, "").unwrap();
        assert_eq!(again, Added { reused: true, ..first });
        // No partial copies are left behind.
        let names: Vec<_> = fs::read_dir(root.join("CS 101/Week 1.assets")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 2, "{names:?}");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn shared_folder_and_original_links() {
        let base = tmp("modes");
        let root = base.join("notes");
        fs::create_dir_all(root.join("Bio/Lab")).unwrap();
        let store = NoteStore::new(root.clone());
        fs::write(root.join("Bio/Lab/Cells.md"), "").unwrap();
        fs::write(base.join("my cell.png"), png(3)).unwrap();
        let shared = store.add_image("Bio/Lab/Cells.md", &base.join("my cell.png"), ImageStorage::SharedFolder, "Attachments").unwrap();
        assert_eq!(shared.markup, "![my cell](<../../Attachments/my cell.png>)");
        assert!(root.join("Attachments/my cell.png").is_file());
        let linked = store.add_image("Bio/Lab/Cells.md", &base.join("my cell.png"), ImageStorage::LinkOriginal, "").unwrap();
        let real = base.join("my cell.png").canonicalize().unwrap();
        assert_eq!(linked.markup, format!("![my cell](<{}>)", links::absolute_link(&real).unwrap()));
        // A file inside the notes folder is linked relatively.
        let inside = store.add_image("Bio/Lab/Cells.md", &root.join("Attachments/my cell.png"), ImageStorage::LinkOriginal, "").unwrap();
        assert_eq!(inside.markup, shared.markup);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn non_images_and_folders_are_refused() {
        let base = tmp("refuse");
        let root = base.join("notes");
        fs::create_dir_all(&root).unwrap();
        let store = NoteStore::new(root.clone());
        fs::write(root.join("N.md"), "").unwrap();
        fs::write(base.join("notes.txt"), "hello").unwrap();
        fs::write(base.join("fake.png"), "not really").unwrap();
        for p in [base.join("notes.txt"), base.join("fake.png"), base.clone()] {
            let e = store.add_image("N.md", &p, ImageStorage::NoteFolder, "").unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{p:?}");
        }
        // An SVG can't be drawn but is still kept with the note.
        fs::write(base.join("chart.svg"), "<svg/>").unwrap();
        let svg = store.add_image("N.md", &base.join("chart.svg"), ImageStorage::NoteFolder, "").unwrap();
        assert_eq!(svg.markup, "![chart](N.assets/chart.svg)");
        assert!(!root.join("N.assets").join(".chart.svg.part").exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn shared_folder_names_are_cleaned() {
        assert_eq!(clean_folder("Attachments").as_deref(), Some("Attachments"));
        assert_eq!(clean_folder(" Media / Images ").as_deref(), Some("Media/Images"));
        assert_eq!(clean_folder("../../etc").as_deref(), Some("etc"));
        assert_eq!(clean_folder(".hidden").as_deref(), Some("hidden"));
        assert_eq!(clean_folder("").as_deref(), None);
        assert_eq!(clean_folder("a/b/c/d/e"), None);
    }
}
