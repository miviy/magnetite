//! Adding image files to notes, and keeping a note's own image folder and
//! relative image links in step when the note is renamed, moved, trashed or
//! restored. Like version history, these are `NoteStore` operations: the UI
//! never touches the filesystem itself.

use std::fs;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use super::links::{self, assets_rel, format_destination, markup, Resolved};
use super::network;
use crate::model::ImageStorage;
use crate::notes::format::Format;
use crate::notes::store::{file_identity, files_only, hash_str, moved_meanwhile, parent_rel, sanitize_component, NoteStore, MAX_DEPTH};
use crate::storage::{atomic_create, ensure_dir, rename_no_replace};

/// Largest image file Magnetite copies into a note (and shows).
pub const MAX_IMAGE_BYTES: u64 = 100 * 1024 * 1024;

/// Image files Magnetite can't draw but still keeps with a note and opens
/// with the default app, by extension.
const OTHER_IMAGE_EXTS: &[&str] = &["svg", "heic", "heif", "avif", "jxl", "tif", "tiff", "ico", "psd"];

/// The formats Magnetite draws, for messages.
pub const SHOWN_FORMATS: &str = "PNG, JPEG, GIF, WebP or BMP";

/// Hidden folder in the notes root where copies are written before they
/// get their name in an image folder. Outside that folder, so a note moved
/// during a long copy takes no half-written file along.
const INCOMING_DIR: &str = ".incoming";

/// A copy still unfinished after this long was left by a run that ended
/// mid-copy.
const LEFTOVER_AGE: Duration = Duration::from_secs(24 * 60 * 60);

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
    sniff_file(&open_image(path)?, path)
}

/// `sniff` on an open file (read from its start), named `path`.
fn sniff_file(mut file: &fs::File, path: &Path) -> io::Result<Option<Kind>> {
    let mut head = [0u8; 64];
    file.seek(SeekFrom::Start(0))?;
    let n = read_full(&mut file, &mut head)?;
    if let Ok(format) = image::guess_format(&head[..n]) {
        if format.reading_enabled() {
            return Ok(Some(Kind::Picture(format)));
        }
    }
    Ok(has_image_extension(path, OTHER_IMAGE_EXTS).then_some(Kind::Other))
}

/// The name of an unfinished copy: `.{process}-{count}.part`.
fn part_name(count: u64) -> String {
    format!(".{}-{count}.part", std::process::id())
}

/// Whether `name` is one `part_name` makes (in any process).
fn is_part_name(name: &str) -> bool {
    let Some(inner) = name.strip_prefix('.').and_then(|n| n.strip_suffix(".part")) else { return false };
    let Some((pid, count)) = inner.split_once('-') else { return false };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    digits(pid) && digits(count)
}

/// Remove the unfinished copies in `dir` that were made at least `age`
/// ago. The age is taken from when the file last changed on disk (its
/// status time where there is one), never from the time a copy takes over
/// from its source.
fn remove_leftovers(dir: &Path, age: Duration) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let Some(before) = SystemTime::now().checked_sub(age) else { return };
    for entry in entries.flatten() {
        if !entry.file_name().to_str().is_some_and(is_part_name) {
            continue;
        }
        // Not followed through links: only a file of its own is removed.
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_file() && changed_at(&meta).is_some_and(|t| t <= before) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// When a file was last written, renamed or created, which a copy can't
/// set back (its modification time can be the source's).
fn changed_at(meta: &fs::Metadata) -> Option<SystemTime> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let secs = u64::try_from(meta.ctime()).ok()?;
        let nanos = u32::try_from(meta.ctime_nsec()).ok()?;
        SystemTime::UNIX_EPOCH.checked_add(Duration::new(secs, nanos))
    }
    #[cfg(not(unix))]
    {
        meta.modified().ok()
    }
}

/// Open an image file for reading, refusing anything but an ordinary file
/// of a size Magnetite shows. A file can be swapped for something else
/// after its path was looked at, so the open never waits (a pipe would
/// block it) and the checks are made on what was opened.
pub(crate) fn open_image(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    check_image_file(file)
}

fn check_image_file(file: fs::File) -> io::Result<fs::File> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("It isn't a file"));
    }
    if meta.len() > MAX_IMAGE_BYTES {
        return Err(io::Error::other(format!("It is larger than {} MB", MAX_IMAGE_BYTES / (1024 * 1024))));
    }
    Ok(file)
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
/// valid file name, at most four levels, never hidden, and never a name a
/// note's own image folder has.
pub fn clean_folder(folder: &str) -> Option<String> {
    let parts: Vec<String> = folder.split(['/', '\\']).filter(|p| !p.trim().is_empty()).filter_map(sanitize_component).collect();
    // A folder named like a note's own (`Lab.assets`) would go with that
    // note to the trash, other notes' pictures and all.
    let assets = |p: &String| p.to_lowercase().ends_with(super::ASSETS_SUFFIX);
    if parts.is_empty() || parts.len() > 4 || parts.iter().any(assets) {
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
    /// The alt text in the markup.
    pub alt: String,
    /// The file the link names, relative to the notes root; `None` for a
    /// file outside it (linked by its absolute path).
    pub file: Option<String>,
    /// No new file was written: an identical copy was already there, or
    /// the note links to the file where it is.
    pub reused: bool,
    /// A finished copy not named yet: the note's folder moved away while
    /// it was made. `settle` names it in the note's folder.
    pub staged: Option<PathBuf>,
}

/// Where `store_copy` put a file.
enum Stored {
    /// Under this rel path; `true` when an identical file was there already.
    Named(String, bool),
    /// Copied, but the folder it was for has gone (see `Added::staged`).
    Unnamed(PathBuf),
}

/// What became of a note's image folder when the note moved.
enum FolderMove {
    Moved,
    /// There was no image folder, or it isn't one Magnetite keeps images in
    /// (it holds notes or folders), so it stays where it is.
    Untouched,
    /// The folder's new name was taken by an image folder: the files went
    /// into it, `moved` (old name, new name) with a number added where the
    /// name was taken. `emptied`: nothing stayed behind. `failed`: what
    /// stopped the files that stayed (links and the like stay quietly).
    Merged { moved: Vec<(String, String)>, emptied: bool, failed: Option<io::Error> },
    /// The folder's new name is taken by a folder that holds notes.
    Blocked(String),
}

/// Image links the store rewrote in a note's file after a move, so the open
/// copy of that note can make the same change.
#[derive(Debug)]
pub struct LinkRewrite {
    /// Where the note is now.
    pub rel: String,
    /// Hash of the text the edits apply to.
    pub before: u64,
    /// Hash of the text written.
    pub after: u64,
    /// The file the text was read from, which writing it replaced (see
    /// `NoteStore::identity_of`).
    pub replaced: Option<u64>,
    pub edits: Vec<links::Edit>,
}

/// Copies of the images a note links to, made for the place it is moving to.
pub(crate) struct ImageCopies {
    from: String,
    to: String,
    /// The note's own image folder before and after the move.
    own: String,
    folder: String,
    /// Where the note, and each image copied, was and is (old, new).
    moved: Vec<(String, String)>,
    /// Images the note's text links to that weren't there to copy.
    missing: Vec<String>,
    /// The new files among the copies, to take back if the note stays, and
    /// whether their folder is new too.
    made: Vec<(String, Option<u64>)>,
    made_folder: bool,
    /// The folder was made, or is one that images may go into.
    checked: bool,
}

impl ImageCopies {
    fn new(from: &str, to: &str) -> Option<Self> {
        let (own, folder) = (assets_rel(from)?, assets_rel(to)?);
        let moved = vec![(from.to_owned(), to.to_owned())];
        Some(Self { from: from.into(), to: to.into(), own, folder, moved, missing: Vec::new(), made: Vec::new(), made_folder: false, checked: false })
    }
}

fn refuse(text: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, text.into())
}

/// How pictures added to the note at `note_rel` are kept under `setting`.
/// A note without a folder of its own beside it (only `.md` notes have
/// one, see [`links::assets_owner`]) keeps them in the shared folder.
pub fn storage_for(note_rel: &str, setting: ImageStorage) -> ImageStorage {
    match setting {
        ImageStorage::NoteFolder if assets_rel(note_rel).is_none() => ImageStorage::SharedFolder,
        setting => setting,
    }
}

impl NoteStore {
    /// Whether the document at `rel` is edited as Markdown, and so holds
    /// image links that follow moves.
    pub(crate) fn holds_image_links(&self, rel: &str) -> bool {
        Format::of(rel).is_some_and(|f| f.editing(self.markdown_in_text) == Format::Markdown)
    }

    /// Add the image at `source` to the note at `note_rel`, kept the way
    /// `storage` says, and return the Markdown that shows it.
    pub fn add_image(&self, note_rel: &str, source: &Path, storage: ImageStorage, shared_folder: &str) -> io::Result<Added> {
        if !fs::metadata(source)?.is_file() {
            return Err(refuse("Only image files can be added to a note"));
        }
        // Everything below reads this one file, even if the path is given
        // to another file meanwhile (a sync app replacing it, say).
        let file = open_image(source).map_err(|e| if e.kind() == io::ErrorKind::Other { refuse(e.to_string()) } else { e })?;
        self.add_open_image(note_rel, source, None, file, storage, shared_folder)
    }

    /// Add a picture Magnetite made (the bytes of a PNG file) to the note at
    /// `note_rel` as `name`, shown `width` points wide.
    pub fn add_made_image(&self, note_rel: &str, png: &[u8], name: &str, width: u16, storage: ImageStorage, shared_folder: &str) -> io::Result<Added> {
        // There is no file elsewhere to link to.
        let storage = match storage {
            ImageStorage::LinkOriginal => storage_for(note_rel, ImageStorage::NoteFolder),
            storage => storage,
        };
        let (part, mut out) = new_part(&self.incoming()?)?;
        let written = io::Write::write_all(&mut out, png);
        drop(out);
        let added = written.and_then(|()| open_image(&part)).and_then(|file| self.add_open_image(note_rel, &part, Some(name), file, storage, shared_folder));
        let _ = fs::remove_file(&part);
        let mut added = added?;
        added.alt = links::write_alt(&added.alt, links::Shown { side: None, width: Some(f32::from(width)) }, false);
        added.markup = markup(&added.alt, &added.dest);
        Ok(added)
    }

    /// `name`: another name for the copy than the file has.
    fn add_open_image(&self, note_rel: &str, source: &Path, name: Option<&str>, file: fs::File, storage: ImageStorage, shared_folder: &str) -> io::Result<Added> {
        let len = file.metadata()?.len();
        let kind = sniff_file(&file, source)?.ok_or_else(|| refuse(format!("It isn't an image ({SHOWN_FORMATS})")))?;
        let original = name.map(str::to_owned).or_else(|| source.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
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
                let file = links::root_parts(&root, &source_real).map(|parts| parts.join("/"));
                let dest = match &file {
                    Some(rel) => links::relative(note_rel, &Resolved { up: 0, parts: rel.split('/').map(str::to_owned).collect() }),
                    None if network::elsewhere(&source_real, &root) => {
                        return Err(refuse(format!("{}. Settings > Notes > Images can keep a copy instead", network::REFUSED)));
                    }
                    None => links::absolute_link(&source_real).ok_or_else(|| refuse("Its location can't be written in a link"))?,
                };
                let dest = format_destination(&dest);
                return Ok(Added { markup: markup(&alt, &dest), dest, alt, file, reused: true, staged: None });
            }
            ImageStorage::NoteFolder => assets_rel(note_rel).ok_or_else(|| {
                refuse("Only .md notes keep images in a folder beside them. Settings > Notes > Images can keep them in a shared folder instead")
            })?,
            ImageStorage::SharedFolder => {
                clean_folder(shared_folder).ok_or_else(|| refuse("The shared image folder in Settings isn't a valid folder name, or is named like a note's own image folder"))?
            }
        };
        // A file already in that folder is linked where it is, not copied again.
        let dir_real = self.abs(&folder)?.canonicalize().ok();
        // A note's folder is never made again here: if it is gone, the note moved.
        let make_parents = storage != ImageStorage::NoteFolder;
        let (rel, reused, staged) = if dir_real.as_deref().is_some_and(|d| source_real.parent() == Some(d)) {
            let file = source_real.file_name().and_then(|n| n.to_str()).ok_or_else(|| refuse("Its name can't be written in a link"))?;
            (format!("{folder}/{file}"), true, None)
        } else {
            match self.store_copy(&folder, &name, &file, len, make_parents)? {
                Stored::Named(rel, reused) => (rel, reused, None),
                Stored::Unnamed(part) => (format!("{folder}/{name}"), false, Some(part)),
            }
        };
        let target = Resolved { up: 0, parts: rel.split('/').map(str::to_owned).collect() };
        let dest = format_destination(&links::relative(note_rel, &target));
        Ok(Added { markup: markup(&alt, &dest), dest, alt, file: Some(rel), reused, staged })
    }

    /// `added` was made for the note at `made_for`, which is at `now_at`
    /// after the `moves` (old, new) of notes, folders and image files that
    /// happened meanwhile. Link the file where it is now (it may have moved
    /// even if the note didn't); a new copy kept with the note goes into
    /// the note's current image folder. Does nothing without moves.
    pub(crate) fn settle(&self, mut added: Added, made_for: &str, now_at: &str, moves: &[(String, String)], kept_with_note: bool) -> io::Result<Added> {
        // Outside the notes folder: an absolute link works from anywhere.
        let Some(file) = added.file.clone() else { return Ok(added) };
        let mut at = file.clone();
        if let Some(part) = added.staged.take() {
            let folder = if kept_with_note { assets_rel(now_at) } else { Some(parent_rel(&file).to_owned()) };
            let name = file.rsplit('/').next().unwrap_or(&file);
            match folder.ok_or_else(|| refuse("Images can only be added to notes")).and_then(|f| self.name_staged(&part, &f, name)) {
                Ok(rel) => at = rel,
                Err(e) => {
                    let _ = fs::remove_file(&part);
                    return Err(e);
                }
            }
        } else if moves.is_empty() {
            return Ok(added);
        }
        let is_file = |rel: &str| self.abs(rel).is_ok_and(|p| p.is_file());
        if !is_file(&at) {
            at = moved_path(&at, moves);
        }
        if kept_with_note && !added.reused {
            if let (Some(old_dir), Some(new_dir)) = (assets_rel(made_for), assets_rel(now_at)) {
                // Copied into the folder the note had when the copy began.
                if parent_rel(&at) == old_dir && old_dir != new_dir && is_file(&at) {
                    if let Ok(rel) = self.adopt(&at, &new_dir) {
                        at = rel;
                    }
                }
            }
        }
        let target = Resolved { up: 0, parts: at.split('/').map(str::to_owned).collect() };
        let dest = format_destination(&links::relative(now_at, &target));
        Ok(Added { markup: markup(&added.alt, &dest), dest, file: Some(at), ..added })
    }

    /// Move the image at `rel` into `folder` under its name, or `name 2`, …
    /// when that is taken. The folder it left is removed if now empty.
    fn adopt(&self, rel: &str, folder: &str) -> io::Result<String> {
        let src = self.abs(rel)?;
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let moved = self.name_staged(&src, folder, name)?;
        if let Some(old) = src.parent() {
            let _ = fs::remove_dir(old);
        }
        Ok(moved)
    }

    /// Give the file at `src` its name in the note folder `folder` (whose
    /// note's folder must exist): `name`, or `name 2`, … when taken.
    fn name_staged(&self, src: &Path, folder: &str, name: &str) -> io::Result<String> {
        let dir = self.image_dir(folder, false)?;
        for candidate in numbered(name).take(10_000) {
            match rename_no_replace(src, &dir.join(&candidate)) {
                Ok(()) => return Ok(format!("{folder}/{candidate}")),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("Could not find a free file name"))
    }

    /// The identity of the file (not a link or folder) at `rel`, to know
    /// it again later.
    pub(crate) fn identity_of(&self, rel: &str) -> Option<u64> {
        self.item_identity(rel, false)
    }

    /// Remove the copy at `rel` (relative to the notes root), made for a
    /// note that closed before it could be linked, and its folder if that
    /// is now empty: only while it is still the file `identity` names.
    /// `Imports::discard` decides that nothing links it.
    pub(crate) fn discard_copy(&self, rel: &str, identity: u64) -> io::Result<()> {
        self.remove_copy(rel, identity, true)
    }

    fn remove_copy(&self, rel: &str, identity: u64, remove_folder: bool) -> io::Result<()> {
        // Replaced or moved meanwhile: it isn't the copy any more.
        if self.identity_of(rel) != Some(identity) {
            return Ok(());
        }
        let path = self.abs(rel)?;
        fs::remove_file(&path)?;
        if let Some(dir) = path.parent().filter(|d| remove_folder && *d != self.root) {
            let _ = fs::remove_dir(dir);
        }
        Ok(())
    }

    /// The image folder at `folder`, made if needed (with its parents only
    /// when `make_parents`), and never a link.
    fn image_dir(&self, folder: &str, make_parents: bool) -> io::Result<PathBuf> {
        let path = self.abs(folder)?;
        if make_parents {
            ensure_dir(&path)?;
        } else if let Err(e) = fs::create_dir(&path) {
            if e.kind() != io::ErrorKind::AlreadyExists {
                return Err(e);
            }
        } else {
            crate::storage::confirm(&path);
        }
        // Checked again now that it exists: never write through a link.
        let dir = self.abs(folder)?;
        if !fs::symlink_metadata(&dir)?.is_dir() {
            return Err(refuse("The image folder isn't a folder"));
        }
        Ok(dir)
    }

    /// The folder copies are made in, made if needed and never a link. The
    /// first time in a run, copies a crash left there are removed.
    fn incoming(&self) -> io::Result<PathBuf> {
        static SWEPT: AtomicBool = AtomicBool::new(false);
        let dir = self.root.join(INCOMING_DIR);
        ensure_dir(&dir)?;
        if !fs::symlink_metadata(&dir)?.is_dir() {
            return Err(refuse("The folder for incoming images isn't a folder"));
        }
        if !SWEPT.swap(true, Ordering::Relaxed) {
            remove_leftovers(&dir, LEFTOVER_AGE);
        }
        Ok(dir)
    }

    /// A private copy of `source` in the checked folder `dir`: a new file
    /// of its own, so no other copy can write into it. At most
    /// `MAX_IMAGE_BYTES` are copied, whatever the file grew to.
    fn stage(&self, source: &fs::File, dir: &Path) -> io::Result<PathBuf> {
        let (part, mut out) = new_part(dir)?;
        if let Err(e) = copy_limited(source, &mut out) {
            drop(out);
            let _ = fs::remove_file(&part);
            return Err(e);
        }
        Ok(part)
    }

    /// Copy `source` into `folder` as `name`, or as `name 2`, `name 3`, … when
    /// that is taken by a different file. An identical file already there is
    /// reused. The copy appears under its final name only once complete, and
    /// never replaces an existing file. Returns its rel path and whether it
    /// was reused.
    fn store_copy(&self, folder: &str, name: &str, source: &fs::File, len: u64, make_parents: bool) -> io::Result<Stored> {
        let mut staged: Option<PathBuf> = None;
        let result = match self.image_dir(folder, make_parents) {
            Ok(mut dir) => self.publish(folder, &mut dir, make_parents, name, source, len, &mut staged),
            // The note's folder is gone: it moved. Copy now, name it later.
            Err(e) if e.kind() == io::ErrorKind::NotFound && !make_parents => {
                self.stage(source, &self.incoming()?).map(Stored::Unnamed)
            }
            Err(e) => Err(e),
        };
        if let Some(part) = staged {
            let _ = fs::remove_file(part);
        }
        result
    }

    /// The loop of `store_copy`: `staged` holds the private copy once made
    /// (cleared once it is handed on), so the caller can clean it up.
    // The loop's state is passed in so the caller can always clean up.
    #[allow(clippy::too_many_arguments)]
    fn publish(&self, folder: &str, dir: &mut PathBuf, make_parents: bool, name: &str, source: &fs::File, len: u64, staged: &mut Option<PathBuf>) -> io::Result<Stored> {
        let mut names = numbered(name).take(10_000);
        let mut candidate = names.next().unwrap_or_else(|| name.to_owned());
        let mut retries = 0;
        loop {
            let path = dir.join(&candidate);
            let rel = format!("{folder}/{candidate}");
            match fs::symlink_metadata(&path) {
                Ok(meta) => {
                    if meta.is_file() && meta.len() == len {
                        // A drawing is never shared by two that were added
                        // apart: editing one would change the other.
                        match is_drawing(source).and_then(|own| Ok(!own && same_content(&path, source)?)) {
                            Ok(true) => return Ok(Stored::Named(rel, true)),
                            Ok(false) => {}
                            // It went while being compared (its folder moved
                            // with the note, say): look at the name again.
                            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                                retries += 1;
                                if retries > 100 {
                                    return Err(io::Error::other("The image folder kept changing while the image was copied"));
                                }
                                continue;
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    candidate = names.next().ok_or_else(|| io::Error::other("Could not find a free file name"))?;
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            let part = match staged.clone() {
                Some(part) => part,
                None => staged.insert(self.stage(source, &self.incoming()?)?).clone(),
            };
            retries += 1;
            if retries > 100 {
                return Err(io::Error::other("The image folder kept changing while the image was copied"));
            }
            match rename_no_replace(&part, &path) {
                Ok(()) => {
                    *staged = None;
                    return Ok(Stored::Named(rel, false));
                }
                // Another copy took the name meanwhile: look at it again.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                // The folder moved away with its note (`settle` takes the
                // file to where the note went).
                Err(e) if e.kind() == io::ErrorKind::NotFound && part.exists() => match self.image_dir(folder, make_parents) {
                    Ok(again) => *dir = again,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Stored::Unnamed(staged.take().unwrap_or(part))),
                    Err(e) => return Err(e),
                },
                // The image folder is on another drive: copy again beside it.
                Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                    let _ = fs::remove_file(&part);
                    *staged = Some(self.stage(source, dir)?);
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// After the note at `from` moved to `to`: take its image folder along
    /// and, when `links_from` is given (the path its relative links were
    /// written for), rewrite those links so they still find the same files.
    /// Problems never fail the move itself; they become a warning.
    pub(crate) fn follow_images(&mut self, from: &str, to: &str, links_from: Option<&str>) {
        self.link_rewrites.clear();
        self.image_moves.clear();
        let (src, dst) = (assets_rel(from), assets_rel(to));
        // Where the note's images are now, if they were moved or stayed
        // somewhere its links must follow, and files moved one by one.
        let (images_at, moved) = match self.move_assets(from, to) {
            Ok(FolderMove::Moved) => {
                self.image_moves.extend(src.clone().zip(dst.clone()));
                (dst.clone(), Vec::new())
            }
            Ok(FolderMove::Merged { moved, emptied, failed }) => {
                if let Some(e) = failed {
                    self.warn_images(format!("Some images of \u{201c}{}\u{201d} were left where they were: {e}", note_name(to)));
                }
                if let (Some(s), Some(d)) = (&src, &dst) {
                    self.image_moves.extend(moved.iter().map(|(old, new)| (format!("{s}/{old}"), format!("{d}/{new}"))));
                }
                // Files that weren't moved are still found where they
                // stayed. Once none stayed, a link to a file that wasn't
                // there keeps naming the old folder, never a file of the
                // same name in the other one.
                (if emptied { None } else { src.clone() }, moved)
            }
            Ok(FolderMove::Untouched) => (None, Vec::new()),
            Ok(FolderMove::Blocked(folder)) => {
                let name = note_name(to);
                self.warn_images(format!("The images of \u{201c}{name}\u{201d} were left where they were: a folder named \u{201c}{folder}\u{201d} is already there"));
                (src.clone(), Vec::new())
            }
            Err(e) => {
                self.warn_images(format!("Could not move the images of \u{201c}{}\u{201d}: {e}", note_name(to)));
                (src.clone(), Vec::new())
            }
        };
        // Only text edited as Markdown holds image links: anything else
        // keeps its text exactly as it was written.
        let Some(links_from) = links_from.filter(|_| self.holds_image_links(to)) else { return };
        let mut map = vec![(from.to_owned(), to.to_owned())];
        if let Some(written) = assets_rel(links_from) {
            // Files moved one by one first: the first mapping that fits is used.
            if let Some(d) = &dst {
                map.extend(moved.iter().map(|(old, new)| (format!("{written}/{old}"), format!("{d}/{new}"))));
            }
            if let Some(now) = images_at {
                map.push((written, now));
            }
        }
        if let Err(e) = self.rewrite_note(links_from, to, &map) {
            self.warn_images(format!("Could not update the image links in \u{201c}{}\u{201d}: {e}", note_name(to)));
        }
        // Its versions are still kept under its old name (the history
        // folder moves after this).
        let failed = self.rewrite_version_links(from, &links::Move { from: links_from, to, moved: &map });
        self.warn_versions(failed, to);
    }

    /// Move the note at `from` to `to` with copies of the images it links
    /// to, leaving the originals and every other note alone. The note goes
    /// last and is never at `to` without its links leading to the copies; if
    /// it can't move, the new copies are removed (never files that were
    /// there before). `may_move` is asked whether the file at a path is
    /// still the one to move there.
    pub(crate) fn copy_images_and_move(&mut self, from: &str, to: &str, may_move: impl Fn(&Self, &str) -> bool) -> io::Result<ImageCopies> {
        let mut copies = ImageCopies::new(from, to).ok_or_else(|| refuse("Only .md notes have an image folder"))?;
        if self.abs(to)?.symlink_metadata().is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let text = fs::read_to_string(self.abs(from)?).map_err(|e| match e.kind() {
            io::ErrorKind::InvalidData => refuse("It isn\u{2019}t plain text, so its image links can\u{2019}t be read"),
            _ => e,
        })?;
        let moved = self.copy_linked(&text, false, &mut copies).and_then(|()| {
            // Copied while the note can still stay. A version whose images
            // can't be is tried again and reported once the note moved.
            for version in self.versions(from).unwrap_or_default() {
                if let Ok(Ok(text)) = self.read_version(from, &version).map(String::from_utf8) {
                    let _ = self.copy_linked(&text, true, &mut copies);
                }
            }
            self.move_rewritten(&text, &mut copies, may_move)
        });
        match moved {
            Ok(()) => Ok(copies),
            Err(e) if self.take_back(&copies) => Err(e),
            Err(e) => Err(refuse(format!("{e}. Some copies may remain in {}", copies.folder))),
        }
    }

    /// Copy the images that `text` (the note at `copies.from`, or a version
    /// of it) links to and that have no copy yet into the note's new image
    /// folder. Of the images only versions show, those in the note's own
    /// image folder are copied: a later note of the same name may take that
    /// folder to the trash. An image that isn't there is passed over: its
    /// link led nowhere already, and still names its old place. The first
    /// one of the note's own text that can't be copied ends it; a version's
    /// others are still copied.
    fn copy_linked(&self, text: &str, version: bool, copies: &mut ImageCopies) -> io::Result<()> {
        let mut result = Ok(());
        for image in crate::notes::markdown::images(text) {
            let Some(dest) = links::parse_destination(&text[image.dest]) else { continue };
            let links::Target::Relative(path) = dest.target else { continue };
            let Some(rel) = links::resolve(&copies.from, &path).rel() else { continue };
            if copies.moved.iter().any(|(old, _)| *old == rel) {
                continue;
            }
            let own = self.in_folder(&rel, &copies.own);
            // Hidden files elsewhere (the trash, say) aren't a note's to copy.
            if !own && (version || rel.split('/').any(|part| part.starts_with('.'))) {
                continue;
            }
            if self.is_missing(&rel) {
                if !version && !copies.missing.contains(&rel) {
                    copies.missing.push(rel);
                }
                continue;
            }
            if let Err(e) = self.copy_image(&rel, copies) {
                result = Err(refuse(format!("Could not copy \u{201c}{rel}\u{201d}: {e}")));
                if !version {
                    break;
                }
            }
        }
        result
    }

    /// Whether nothing is at `rel` (and not merely that it can't be read).
    fn is_missing(&self, rel: &str) -> bool {
        self.abs(rel).is_ok_and(|path| {
            fs::symlink_metadata(path).is_err_and(|e| matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory))
        })
    }

    /// Whether `rel` is inside `folder`, which a link may name in another
    /// letter case (or accent form) where the volume finds it that way.
    fn in_folder(&self, rel: &str, folder: &str) -> bool {
        let depth = folder.split('/').count();
        let Some((end, _)) = rel.match_indices('/').nth(depth - 1) else { return false };
        let named = &rel[..end];
        named == folder
            || crate::notes::equivalent_name(named, folder)
                && self.folder_identity(named).is_some_and(|id| self.folder_identity(folder) == Some(id))
    }

    fn copy_image(&self, rel: &str, copies: &mut ImageCopies) -> io::Result<()> {
        self.abs(rel)?;
        if !copies.checked {
            let dir = self.abs(&copies.folder)?;
            match fs::create_dir(&dir) {
                Ok(()) => {
                    copies.made_folder = true;
                    crate::storage::confirm(&dir);
                }
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                Err(_) if files_only(&dir).is_none() => return Err(refuse("The destination image folder contains notes or folders")),
                Err(_) => {}
            }
            copies.checked = true;
        }
        let source = self.root.canonicalize()?.join(rel);
        let file = check_image_file(crate::notes::outside::read_checked(&source)?)?;
        let added = self.add_open_image(&copies.to, &source, None, file, ImageStorage::NoteFolder, "")?;
        if let Some(part) = added.staged {
            let _ = fs::remove_file(part);
            return Err(refuse("The destination folder disappeared"));
        }
        let copy = added.file.ok_or_else(|| refuse("Its copy has no name"))?;
        if !added.reused {
            copies.made.push((copy.clone(), self.identity_of(&copy)));
        }
        copies.moved.push((rel.to_owned(), copy));
        Ok(())
    }

    /// Move the note, whose text is `text`, with its links leading to
    /// `copies`. A note that changes is written complete under its new name
    /// before the original goes, so an interruption leaves both, never a
    /// moved note with links to nowhere.
    fn move_rewritten(&mut self, text: &str, copies: &mut ImageCopies, may_move: impl Fn(&Self, &str) -> bool) -> io::Result<()> {
        self.link_rewrites.clear();
        self.image_moves.clear();
        let (from, to) = (copies.from.as_str(), copies.to.as_str());
        let (src, dst) = (self.abs(from)?, self.abs(to)?);
        let unchanged = || may_move(self, from) && fs::read(&src).is_ok_and(|now| now == text.as_bytes());
        if !unchanged() {
            return Err(moved_meanwhile());
        }
        let edits = links::rewrite(text, &links::Move { from, to, moved: &copies.moved });
        if edits.is_empty() {
            return self.rename_chosen(from, to, may_move);
        }
        let new = links::apply(text, &edits);
        atomic_create(&dst, new.as_bytes())?;
        let written = self.identity_of(to);
        let retired = if unchanged() {
            fs::metadata(&src).and_then(|meta| fs::remove_file(&src).map(|()| meta.permissions()))
        } else {
            Err(moved_meanwhile())
        };
        match retired {
            Ok(permissions) => {
                let _ = fs::set_permissions(&dst, permissions);
                let (before, after) = (hash_str(text), hash_str(&new));
                self.link_rewrites.push(LinkRewrite { rel: to.to_owned(), before, after, replaced: None, edits });
                Ok(())
            }
            Err(e) => match written.map(|id| self.remove_copy(to, id, false)) {
                Some(Ok(())) => Err(e),
                // Both are complete: the one that stays needs its images.
                _ => {
                    copies.made.clear();
                    copies.made_folder = false;
                    Err(refuse(format!("{e}. A copy of the note stayed at \u{201c}{to}\u{201d}")))
                }
            },
        }
    }

    /// Remove the copies made for a note that didn't move, and the folder
    /// made for them. Returns whether none is left.
    fn take_back(&self, copies: &ImageCopies) -> bool {
        let mut done = true;
        for (rel, id) in &copies.made {
            done &= id.is_some_and(|id| self.remove_copy(rel, id, false).is_ok());
        }
        if copies.made_folder {
            done &= self.abs(&copies.folder).and_then(fs::remove_dir).is_ok();
        }
        done
    }

    /// After `copy_images_and_move`: point the image links of the note's
    /// versions, still kept under its old name, at the copies too. A version
    /// that arrived (from a sync app) since they were made has its own
    /// images copied now.
    pub(crate) fn follow_copies_in_versions(&mut self, mut copies: ImageCopies) {
        match copies.missing.as_slice() {
            [] => {}
            [one] => self.warn_images(format!("The picture \u{201c}{one}\u{201d} was already missing, so it wasn\u{2019}t copied")),
            [first, rest @ ..] => {
                let others = if rest.len() == 1 { "another".to_owned() } else { format!("{} others", rest.len()) };
                self.warn_images(format!("The picture \u{201c}{first}\u{201d} and {others} were already missing, so they weren\u{2019}t copied"));
            }
        }
        let mut uncopied = 0;
        let (from, to) = (copies.from.clone(), copies.to.clone());
        let failed = self.rewrite_versions(&from, |text| {
            uncopied += usize::from(self.copy_linked(text, true, &mut copies).is_err());
            links::rewrite(text, &links::Move { from: &from, to: &to, moved: &copies.moved })
        });
        self.warn_versions(failed, &to);
        if copies.made_folder {
            // Only when nothing could be copied into it is it empty.
            let _ = self.abs(&copies.folder).and_then(fs::remove_dir);
        }
        if uncopied > 0 {
            let versions = if uncopied == 1 { "version" } else { "versions" };
            self.warn_images(format!("Some images of {uncopied} earlier {versions} of \u{201c}{}\u{201d} could not be copied and stay where they are", note_name(&to)));
        }
    }

    /// Report earlier versions whose image links couldn't follow a move.
    fn warn_versions(&mut self, failed: usize, note: &str) {
        if failed > 0 {
            let versions = if failed == 1 { "version" } else { "versions" };
            self.warn_images(format!("Could not update the image links in {failed} earlier {versions} of \u{201c}{}\u{201d}", note_name(note)));
        }
    }

    /// Report an image problem from a note operation that otherwise worked,
    /// after any reported before it.
    pub(crate) fn warn_images(&mut self, warning: String) {
        match &mut self.image_warning {
            Some(earlier) => {
                earlier.push('\n');
                earlier.push_str(&warning);
            }
            None => self.image_warning = Some(warning),
        }
    }

    /// After a folder moved from `from` to `to`, keep the relative image
    /// links of every note inside it pointing at the same files.
    pub(crate) fn follow_images_in_folder(&mut self, from: &str, to: &str) {
        self.link_rewrites.clear();
        self.image_moves.clear();
        let Ok(dir) = self.abs(to) else { return };
        let mut notes = Vec::new();
        collect_notes(&dir, "", 0, self.markdown_in_text, &mut notes);
        let map = [(from.to_owned(), to.to_owned())];
        let (mut failed, mut versions_failed) = (0, 0);
        for suffix in notes {
            let (old, new) = (format!("{from}/{suffix}"), format!("{to}/{suffix}"));
            if self.rewrite_note(&old, &new, &map).is_err() {
                failed += 1;
            }
            // History is kept beside each note, so it moved with the folder.
            versions_failed += self.rewrite_version_links(&new, &links::Move { from: &old, to: &new, moved: &map });
        }
        if failed > 0 {
            self.warn_images(format!("Could not update the image links in {failed} note{}", if failed == 1 { "" } else { "s" }));
        }
        if versions_failed > 0 {
            let versions = if versions_failed == 1 { "version" } else { "versions" };
            self.warn_images(format!("Could not update the image links in {versions_failed} earlier {versions} of notes in \u{201c}{}\u{201d}", note_name(to)));
        }
    }

    /// Rewrite the image links of the note now at `to`, written for `from`.
    fn rewrite_note(&mut self, from: &str, to: &str, map: &[(String, String)]) -> io::Result<()> {
        let path = self.abs(to)?;
        let replaced = self.identity_of(to);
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
        let new = links::apply(&text, &edits);
        crate::storage::recovery::note(&self.root, &path, new.as_bytes(), Some(text.as_bytes()))?;
        self.link_rewrites.push(LinkRewrite { rel: to.to_owned(), before: hash_str(&text), after: hash_str(&new), replaced, edits });
        Ok(())
    }

    /// Move the image folder of the note at `from` to the one for `to`.
    /// Only a folder of files is an image folder: one holding notes or
    /// folders belongs to the user and stays put. A folder already at the
    /// destination is never replaced (an empty one is).
    fn move_assets(&self, from: &str, to: &str) -> io::Result<FolderMove> {
        let (Some(src_rel), Some(dst_rel)) = (assets_rel(from), assets_rel(to)) else { return Ok(FolderMove::Untouched) };
        if src_rel == dst_rel {
            return Ok(FolderMove::Untouched);
        }
        let src = self.abs(&src_rel)?;
        let src_meta = match fs::symlink_metadata(&src) {
            Ok(meta) if meta.is_dir() && files_only(&src).is_some() => meta,
            Ok(_) => return Ok(FolderMove::Untouched),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(FolderMove::Untouched),
            Err(e) => return Err(e),
        };
        let dst = self.abs(&dst_rel)?;
        // A case-only rename on a case-insensitive volume: the destination is the source.
        if crate::notes::equivalent_name(&src_rel, &dst_rel)
            && fs::symlink_metadata(&dst).is_ok_and(|meta| file_identity(&meta) == file_identity(&src_meta))
        {
            fs::rename(&src, &dst)?;
            crate::storage::sync_move(&src, &dst);
            return Ok(FolderMove::Moved);
        }
        match rename_no_replace(&src, &dst) {
            Ok(()) => Ok(FolderMove::Moved),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                // An empty leftover folder gives way.
                if fs::remove_dir(&dst).is_ok() {
                    rename_no_replace(&src, &dst)?;
                    return Ok(FolderMove::Moved);
                }
                if files_only(&dst).is_none() {
                    return Ok(FolderMove::Blocked(dst_rel.rsplit('/').next().unwrap_or(&dst_rel).to_owned()));
                }
                // Images already there under that name: the note's join them.
                // Only ordinary files move; what moved is reported even if
                // a later file can't, so every link can still be made right.
                let (mut moved, mut failed) = (Vec::new(), None);
                'files: for entry in fs::read_dir(&src)?.filter_map(Result::ok) {
                    let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
                    if !entry.file_type().is_ok_and(|t| t.is_file()) {
                        continue;
                    }
                    let mut candidates = numbered(&name).take(10_000);
                    loop {
                        let Some(candidate) = candidates.next() else {
                            failed = Some(io::Error::other("Could not find a free file name"));
                            break 'files;
                        };
                        match rename_no_replace(&entry.path(), &dst.join(&candidate)) {
                            Ok(()) => {
                                moved.push((name.clone(), candidate));
                                break;
                            }
                            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                            Err(e) => {
                                failed = Some(e);
                                break 'files;
                            }
                        }
                    }
                }
                let emptied = fs::remove_dir(&src).is_ok();
                Ok(FolderMove::Merged { moved, emptied, failed })
            }
            Err(e) => Err(e),
        }
    }

    /// Delete the image folder of a note that was permanently deleted.
    /// Like a move, only a folder of files: never one holding notes.
    pub(crate) fn delete_assets(&self, note_rel: &str) -> io::Result<()> {
        let Some(rel) = assets_rel(note_rel) else { return Ok(()) };
        let path = self.abs(&rel)?;
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() && files_only(&path).is_some() => fs::remove_dir_all(&path),
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

fn note_name(rel: &str) -> &str {
    crate::notes::ui::display_name(rel)
}

/// `name`, then `name 2`, `name 3`, … (the number before the extension).
fn numbered(name: &str) -> impl Iterator<Item = String> + '_ {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (1u32..).map(move |i| if i == 1 { name.to_owned() } else { format!("{stem} {i}{ext}") })
}

/// Where `rel` is after `moves` (old, new) of notes and folders. A moved
/// note's image folder counts as moved with it.
fn moved_path(rel: &str, moves: &[(String, String)]) -> String {
    let mut at = rel.to_owned();
    for (old, new) in moves {
        let folders = assets_rel(old).zip(assets_rel(new));
        if let Some(moved) = crate::notes::ui::rewrite_rel(old, new, &at)
            .or_else(|| folders.and_then(|(a, b)| crate::notes::ui::rewrite_rel(&a, &b, &at)))
        {
            at = moved;
        }
    }
    at
}

/// Whether the open file can be edited as a drawing.
fn is_drawing(mut file: &fs::File) -> io::Result<bool> {
    file.seek(SeekFrom::Start(0))?;
    Ok(crate::notes::drawing::file::is_drawing(&mut file))
}

/// Whether the file at `a` holds the same bytes as the open file `b`.
fn same_content(a: &Path, mut b: &fs::File) -> io::Result<bool> {
    if let (Ok(ma), Ok(mb)) = (fs::metadata(a), b.metadata()) {
        if ma.len() != mb.len() {
            return Ok(false);
        }
        if file_identity(&ma) == file_identity(&mb) && cfg!(unix) {
            return Ok(true);
        }
    }
    b.seek(SeekFrom::Start(0))?;
    let (mut ra, mut rb) = (BufReader::new(fs::File::open(a)?), BufReader::new(b));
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

/// A new file of its own in `dir`, for a copy being made.
fn new_part(dir: &Path) -> io::Result<(PathBuf, fs::File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    for _ in 0..100 {
        let part = dir.join(part_name(NEXT.fetch_add(1, Ordering::Relaxed)));
        match fs::OpenOptions::new().write(true).create_new(true).open(&part) {
            Ok(out) => return Ok((part, out)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("Could not find a free name for the copy"))
}

/// Copy the open file `source`, from its start, into `out` and flush it to
/// disk. Refuses a file that grew past `MAX_IMAGE_BYTES`.
fn copy_limited(mut source: &fs::File, out: &mut fs::File) -> io::Result<()> {
    source.seek(SeekFrom::Start(0))?;
    let copied = io::copy(&mut source.take(MAX_IMAGE_BYTES + 1), out)?;
    if copied > MAX_IMAGE_BYTES {
        return Err(refuse(format!("It is larger than {} MB", MAX_IMAGE_BYTES / (1024 * 1024))));
    }
    out.flush()?;
    crate::storage::flush(out)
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
/// The notes under `dir` whose text is edited as Markdown (plain text too
/// with `markdown_in_text`), relative to it.
fn collect_notes(dir: &Path, prefix: &str, depth: usize, markdown_in_text: bool, out: &mut Vec<String>) {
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
            collect_notes(&e.path(), &rel, depth + 1, markdown_in_text, out);
        } else if ft.is_file() && Format::of(&name).is_some_and(|f| f.editing(markdown_in_text) == Format::Markdown) {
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

    fn copy_move(store: &mut NoteStore, rel: &str, dest: &str) -> io::Result<String> {
        let chosen = store.chosen(rel, dest).unwrap();
        store.move_chosen(rel, dest, chosen, true)
    }

    #[test]
    fn copying_images_out_of_a_folder_preserves_originals_and_rolls_back_on_failure() {
        let root = tmp("move-copy");
        let mut store = NoteStore::new(root.clone());
        fs::create_dir_all(root.join("Lab/Cells.assets")).unwrap();
        fs::write(root.join("Lab/Fail.md"), "![bad](bad.png)").unwrap();
        fs::write(root.join("Lab/bad.png"), "not a picture").unwrap();
        assert!(copy_move(&mut store, "Lab/Fail.md", "").is_err());
        assert!(!root.join("Fail.assets").exists());
        fs::create_dir_all(root.join("Cells.assets")).unwrap();
        fs::write(root.join("Cells.assets/a.png"), png(2)).unwrap();
        fs::write(root.join("Lab/Cells.assets/a.png"), png(1)).unwrap();
        let note = "Lab/Cells.md";
        let text = "![a](Cells.assets/a.png) ![b](b.png) ![remote](https://example.org/image.png)";
        fs::write(root.join(note), text).unwrap();
        fs::write(root.join("Lab/b.png"), "not a picture").unwrap();
        assert!(copy_move(&mut store, note, "").is_err());
        assert_eq!(fs::read_dir(root.join("Cells.assets")).unwrap().count(), 1);
        assert_eq!(store.read(note).unwrap(), text);
        fs::write(root.join("Lab/b.png"), png(3)).unwrap();
        fs::write(root.join("Lab/Cells.assets/old.png"), png(4)).unwrap();
        store.keep_version(note, b"![old](Cells.assets/old.png)", None, None).unwrap();
        copy_move(&mut store, note, "").unwrap();
        assert_eq!(fs::read(root.join("Cells.assets/old.png")).unwrap(), png(4));
        assert_eq!(fs::read(root.join("Lab/Cells.assets/a.png")).unwrap(), png(1));
        assert_eq!(fs::read(root.join("Cells.assets/a.png")).unwrap(), png(2));
        assert_eq!(fs::read(root.join("Cells.assets/b.png")).unwrap(), png(3));
        let moved = store.read("Cells.md").unwrap();
        assert!(!moved.contains("(Cells.assets/a.png)"));
        assert!(moved.contains("(Cells.assets/b.png)") && moved.contains("https://example.org/image.png"));
        let _ = fs::remove_dir_all(root);
    }

    /// A picture already gone never stops the move: the others are copied,
    /// and its link names the place it was, should it come back.
    #[test]
    fn a_copy_move_passes_over_missing_images() {
        let root = tmp("move-copy-missing");
        let mut store = NoteStore::new(root.clone());
        fs::create_dir_all(root.join("Lab/Cells.assets")).unwrap();
        fs::create_dir_all(root.join("Old")).unwrap();
        fs::write(root.join("Lab/Cells.assets/a.png"), png(1)).unwrap();
        fs::write(root.join("Lab/Cells.md"), "![a](Cells.assets/a.png) ![b](Cells.assets/b.png) ![b](Cells.assets/b.png)").unwrap();
        copy_move(&mut store, "Lab/Cells.md", "Old").unwrap();
        let moved = "![a](Cells.assets/a.png) ![b](../Lab/Cells.assets/b.png) ![b](../Lab/Cells.assets/b.png)";
        assert_eq!(store.read("Old/Cells.md").unwrap(), moved);
        assert_eq!(fs::read(root.join("Old/Cells.assets/a.png")).unwrap(), png(1));
        assert!(store.image_warning.take().unwrap().contains("\u{201c}Lab/Cells.assets/b.png\u{201d} was already missing"));

        // With every picture gone, the note still moves and no folder is made.
        fs::write(root.join("Lab/Gone.md"), "![x](x.png) ![y](none/y.png) ![z](z.png)").unwrap();
        copy_move(&mut store, "Lab/Gone.md", "Old").unwrap();
        assert!(root.join("Old/Gone.md").is_file() && !root.join("Old/Gone.assets").exists());
        assert!(store.image_warning.take().unwrap().contains("and 2 others were already missing"));
        let _ = fs::remove_dir_all(root);
    }

    /// Links rewritten for the new folder: the note is written there first,
    /// and nothing is left behind when the original can't go after all.
    #[test]
    fn a_copy_move_that_stops_leaves_the_note_and_its_folder_as_they_were() {
        let root = tmp("move-copy-stop");
        let mut store = NoteStore::new(root.clone());
        fs::create_dir_all(root.join("Lab")).unwrap();
        fs::write(root.join("a.png"), png(1)).unwrap();
        fs::write(root.join("Cells.md"), "![a](a.png)\r\n").unwrap();
        // Something takes the note's place just after it is written anew.
        let asked = std::cell::Cell::new(0);
        let may_move = |_: &NoteStore, _: &str| {
            asked.set(asked.get() + 1);
            asked.get() < 2
        };
        assert!(store.copy_images_and_move("Cells.md", "Lab/Cells.md", may_move).is_err());
        assert_eq!((asked.get(), store.read("Cells.md").unwrap().as_str()), (2, "![a](a.png)\r\n"));
        assert_eq!(fs::read_dir(root.join("Lab")).unwrap().count(), 0);
        // The same with a link that reads alike in both folders (a rename).
        fs::create_dir(root.join("Cells.assets")).unwrap();
        fs::rename(root.join("a.png"), root.join("Cells.assets/a.png")).unwrap();
        fs::write(root.join("Cells.md"), "![a](Cells.assets/a.png)").unwrap();
        asked.set(0);
        assert!(store.copy_images_and_move("Cells.md", "Lab/Cells.md", may_move).is_err());
        assert!(root.join("Cells.md").is_file() && root.join("Cells.assets/a.png").is_file());
        assert_eq!(fs::read_dir(root.join("Lab")).unwrap().count(), 0);
        // A name already taken stops it before anything is copied.
        fs::write(root.join("Lab/Cells.md"), "Another").unwrap();
        assert_eq!(copy_move(&mut store, "Cells.md", "Lab").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_dir(root.join("Lab")).unwrap().count(), 1);
        let _ = fs::remove_dir_all(root);
    }

    /// Pictures only earlier versions show: a sync app can bring a version
    /// after the copies were made, a link can name the folder in another
    /// letter case, and one that can't be copied never stops the move.
    #[test]
    fn a_copy_move_takes_the_images_of_every_version() {
        let root = tmp("move-copy-versions");
        let mut store = NoteStore::new(root.clone());
        fs::create_dir_all(root.join("Lab/Cells.assets")).unwrap();
        fs::create_dir_all(root.join("Old")).unwrap();
        let at = |n: u32| chrono::NaiveDate::from_ymd_opt(2026, 1, n).unwrap().and_hms_opt(9, 0, 0);
        for (i, name) in ["old.png", "late.png", ".hidden.png"].into_iter().enumerate() {
            fs::write(root.join("Lab/Cells.assets").join(name), png(i as u8 + 1)).unwrap();
        }
        fs::write(root.join("Lab/Cells.assets/bad.png"), "not a picture").unwrap();
        let note = "Lab/Cells.md";
        fs::write(root.join(note), "No pictures now").unwrap();
        store.keep_version(note, b"![x](cells.assets/old.png)", at(1), None).unwrap();
        store.keep_version(note, b"![y](Cells.assets/bad.png) ![x](Cells.assets/.hidden.png)", at(2), None).unwrap();
        // Where letter case matters this names a folder of someone else's.
        let any_case = root.join("Lab/cells.assets").exists();

        let copies = store.copy_images_and_move(note, "Old/Cells.md", |_, _| true).unwrap();
        store.keep_version(note, b"![x](Cells.assets/late.png)", at(3), None).unwrap();
        store.follow_copies_in_versions(copies);
        let texts: Vec<String> = store.versions(note).unwrap().iter().map(|v| store.version_text(note, v).unwrap()).collect();
        assert_eq!(texts[0], if any_case { "![x](Cells.assets/old.png)" } else { "![x](../Lab/cells.assets/old.png)" });
        assert_eq!(texts[1], "![y](../Lab/Cells.assets/bad.png) ![x](Cells.assets/hidden.png)");
        assert_eq!(texts[2], "![x](Cells.assets/late.png)");
        assert_eq!(root.join("Old/Cells.assets/old.png").exists(), any_case);
        assert_eq!(fs::read(root.join("Old/Cells.assets/late.png")).unwrap(), png(2));
        assert_eq!(fs::read(root.join("Old/Cells.assets/hidden.png")).unwrap(), png(3));
        assert!(root.join("Lab/Cells.assets/bad.png").is_file());
        assert!(store.image_warning.take().unwrap().contains("could not be copied"));

        // With nothing copied, no empty folder is left.
        fs::create_dir(root.join("Lab/Bad.assets")).unwrap();
        fs::write(root.join("Lab/Bad.assets/bad.png"), "not a picture").unwrap();
        fs::write(root.join("Lab/Bad.md"), "").unwrap();
        store.keep_version("Lab/Bad.md", b"![y](Bad.assets/bad.png)", at(1), None).unwrap();
        copy_move(&mut store, "Lab/Bad.md", "Old").unwrap();
        assert!(root.join("Old/Bad.md").is_file() && !root.join("Old/Bad.assets").exists());
        let _ = fs::remove_dir_all(root);
    }

    /// A file deleted and made again is another file, even where the volume
    /// gives it the number the old one had.
    #[test]
    fn a_chosen_note_replaced_meanwhile_stays_where_it_is() {
        let root = tmp("move-chosen");
        let mut store = NoteStore::new(root.clone());
        fs::create_dir_all(root.join("Lab")).unwrap();
        for copy_images in [false, true] {
            fs::write(root.join("A.md"), "chosen").unwrap();
            let chosen = store.chosen("A.md", "Lab").unwrap();
            fs::remove_file(root.join("A.md")).unwrap();
            // File times advance in steps of a few milliseconds.
            std::thread::sleep(Duration::from_millis(20));
            fs::write(root.join("A.md"), "another").unwrap();
            assert!(store.move_chosen("A.md", "Lab", chosen, copy_images).is_err());
            assert_eq!(store.read("A.md").unwrap(), "another");
            assert_eq!(fs::read_dir(root.join("Lab")).unwrap().count(), 0);
        }
        // So is a folder.
        let chosen = store.chosen("A.md", "Lab").unwrap();
        fs::rename(root.join("Lab"), root.join("Lab 2")).unwrap();
        fs::create_dir(root.join("Lab")).unwrap();
        assert!(store.move_chosen("A.md", "Lab", chosen, false).is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn same_name_images_get_distinct_files_and_identical_ones_are_reused() {
        let base = tmp("dedupe");
        let root = base.join("notes");
        let mut store = NoteStore::new(root.clone());
        fs::create_dir_all(root.join("CS 101")).unwrap();
        let note = store.create_note("CS 101", "Week 1", Format::Markdown, "").unwrap();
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
    fn a_drawing_added_to_two_notes_is_two_files() {
        let base = tmp("drawings");
        let mut store = NoteStore::new(base.join("notes"));
        fs::create_dir_all(base.join("notes")).unwrap();
        let note = store.create_note("", "Week 1", Format::Markdown, "").unwrap();
        let drawn = base.join("sketch.png");
        fs::write(&drawn, crate::notes::drawing::file::embed(&png(1), &crate::notes::drawing::file::tests::sample(), 40.0).unwrap()).unwrap();
        let add = || store.add_image(&note, &drawn, ImageStorage::SharedFolder, "Pictures").unwrap();
        let (one, two) = (add(), add());
        assert!(!two.reused && one.file != two.file, "{one:?} {two:?}");
        let bytes = |a: &Added| fs::read(base.join("notes").join(a.file.as_ref().unwrap())).unwrap();
        assert_eq!((bytes(&one), bytes(&two)), (fs::read(&drawn).unwrap(), fs::read(&drawn).unwrap()));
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
        // No half-written copies are left anywhere.
        let leftovers = |dir: &Path| fs::read_dir(dir).map_or(0, |rd| rd.filter_map(Result::ok).filter(|e| e.file_name().to_string_lossy().ends_with(".part")).count());
        assert_eq!(leftovers(&root.join("N.assets")) + leftovers(&root.join(INCOMING_DIR)), 0);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn every_copy_is_made_in_a_file_of_its_own() {
        let base = tmp("stage");
        let root = base.join("notes");
        fs::create_dir_all(&root).unwrap();
        let store = NoteStore::new(root.clone());
        fs::write(base.join("a.png"), png(1)).unwrap();
        let source = open_image(&base.join("a.png")).unwrap();
        let incoming = store.incoming().unwrap();
        let (one, two) = (store.stage(&source, &incoming).unwrap(), store.stage(&source, &incoming).unwrap());
        assert_ne!(one, two);
        assert_eq!((fs::read(&one).unwrap(), fs::read(&two).unwrap()), (png(1), png(1)));
        // Copies a crash left behind go once old enough; nothing else does.
        fs::create_dir(incoming.join(".1-2.part")).unwrap();
        fs::write(incoming.join(".notes.part"), "mine").unwrap();
        fs::write(incoming.join("photo.png"), png(2)).unwrap();
        remove_leftovers(&incoming, LEFTOVER_AGE);
        assert!(one.is_file() && two.is_file(), "recent copies stay");
        remove_leftovers(&incoming, Duration::ZERO);
        assert!(!one.exists() && !two.exists());
        assert!(incoming.join(".1-2.part").is_dir() && incoming.join(".notes.part").is_file() && incoming.join("photo.png").is_file());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_read_only_image_is_copied_and_a_link_is_never_used_as_the_copy_folder() {
        let base = tmp("read-only");
        let root = base.join("notes");
        fs::create_dir_all(&root).unwrap();
        let store = NoteStore::new(root.clone());
        let source = base.join("a.png");
        fs::write(&source, png(1)).unwrap();
        let mut perms = fs::metadata(&source).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&source, perms).unwrap();
        let added = store.add_image("N.md", &source, ImageStorage::SharedFolder, "Media").unwrap();
        assert_eq!(fs::read(root.join(added.file.unwrap())).unwrap(), png(1));
        // The folder copies are made in, swapped for a link, is refused.
        #[cfg(unix)]
        {
            fs::remove_dir_all(root.join(INCOMING_DIR)).unwrap();
            fs::create_dir(base.join("elsewhere")).unwrap();
            std::os::unix::fs::symlink(base.join("elsewhere"), root.join(INCOMING_DIR)).unwrap();
            assert!(store.incoming().is_err());
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_merge_links_each_file_where_it_went_even_if_some_stayed() {
        let base = tmp("merge-map");
        let root = base.join("notes");
        let mut store = NoteStore::new(root.clone());
        let note = store.create_note("", "A", Format::Markdown, "![p](A.assets/p.png) ![q](A.assets/q.png)\n").unwrap();
        fs::create_dir_all(root.join("A.assets")).unwrap();
        fs::write(base.join("p.png"), png(1)).unwrap();
        fs::write(root.join("A.assets/q.png"), png(2)).unwrap();
        fs::create_dir_all(root.join("B.assets")).unwrap();
        fs::write(root.join("B.assets/p.png"), png(3)).unwrap();
        fs::write(root.join("B.assets/q.png"), png(4)).unwrap();
        // A link in the folder isn't moved, so its picture is still found
        // where it was, never as the other note's file of that name.
        #[cfg(unix)]
        std::os::unix::fs::symlink(base.join("p.png"), root.join("A.assets/p.png")).unwrap();
        #[cfg(not(unix))]
        fs::write(root.join("A.assets/p.png"), png(1)).unwrap();
        let renamed = store.rename(&note, "B").unwrap();
        let text = fs::read_to_string(root.join(&renamed)).unwrap();
        if cfg!(unix) {
            assert_eq!(text, "![p](A.assets/p.png) ![q](<B.assets/q 2.png>)\n");
            assert_eq!(store.image_moves, [("A.assets/q.png".to_owned(), "B.assets/q 2.png".to_owned())]);
        }
        assert_eq!(fs::read(root.join("B.assets/q 2.png")).unwrap(), png(2));
        assert_eq!((fs::read(root.join("B.assets/p.png")).unwrap(), fs::read(root.join("B.assets/q.png")).unwrap()), (png(3), png(4)));
        fs::remove_dir_all(base).unwrap();
    }

    /// A merge that empties the folder links each moved file where it went.
    /// A link to a file that wasn't there stays as written: it never takes
    /// the other folder's picture of that name.
    #[test]
    fn a_missing_picture_never_becomes_the_other_folders_after_a_merge() {
        let base = tmp("merge-missing");
        let root = base.join("notes");
        let mut store = NoteStore::new(root.clone());
        let note = store.create_note("", "A", Format::Markdown, "![p](A.assets/p.png) ![q](A.assets/q.png)\n").unwrap();
        fs::create_dir_all(root.join("A.assets")).unwrap();
        fs::write(root.join("A.assets/q.png"), png(2)).unwrap();
        fs::create_dir_all(root.join("B.assets")).unwrap();
        fs::write(root.join("B.assets/p.png"), png(3)).unwrap();
        let renamed = store.rename(&note, "B").unwrap();
        assert!(!root.join("A.assets").exists());
        assert_eq!(fs::read_to_string(root.join(&renamed)).unwrap(), "![p](A.assets/p.png) ![q](B.assets/q.png)\n");
        assert_eq!(store.image_moves, [("A.assets/q.png".to_owned(), "B.assets/q.png".to_owned())]);
        fs::remove_dir_all(base).unwrap();
    }

    /// A file that can't be moved stops a merge part way: every link still
    /// finds its own picture, moved or not.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_merge_that_stops_part_way_keeps_every_link_on_its_picture() {
        let base = tmp("merge-stop");
        let root = base.join("notes");
        let mut store = NoteStore::new(root.clone());
        let note = store.create_note("", "A", Format::Markdown, "![a](A.assets/a.png) ![b](A.assets/b.png) ![c](A.assets/c.png)\n").unwrap();
        fs::create_dir_all(root.join("A.assets")).unwrap();
        for (name, n) in [("a", 1), ("b", 2), ("c", 3)] {
            fs::write(root.join(format!("A.assets/{name}.png")), png(n)).unwrap();
        }
        fs::create_dir_all(root.join("B.assets")).unwrap();
        fs::write(root.join("B.assets/a.png"), png(9)).unwrap();
        let locked = root.join("A.assets/b.png");
        let flags = |flag: &str| assert!(std::process::Command::new("chflags").arg(flag).arg(&locked).status().unwrap().success());
        flags("uchg");
        let renamed = store.rename(&note, "B").unwrap();
        flags("nouchg");
        assert!(store.image_warning.take().is_some_and(|w| w.contains("were left where they were")));
        let text = fs::read_to_string(root.join(&renamed)).unwrap();
        let mut found = Vec::new();
        for r in crate::notes::markdown::images(&text) {
            let dest = links::parse_destination(&text[r.dest.clone()]).unwrap();
            let file = resolve_file(&root, &renamed, &dest.target).unwrap();
            found.push(fs::read(&file).unwrap());
        }
        assert_eq!(found, [png(1), png(2), png(3)], "{text}");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn earlier_versions_keep_finding_their_pictures_after_a_rename() {
        let base = tmp("versions");
        let root = base.join("notes");
        let mut store = NoteStore::new(root.clone());
        let note = store.create_note("Bio", "A", Format::Markdown, "![x](A.assets/x.png)\n").unwrap();
        fs::create_dir_all(root.join("Bio/A.assets")).unwrap();
        fs::write(root.join("Bio/A.assets/x.png"), png(1)).unwrap();
        store.keep_version(&note, b"Old ![x](A.assets/x.png) ![s](../Media/s.png)\n", None, None).unwrap();
        let renamed = store.rename(&note, "B").unwrap();
        fs::create_dir_all(root.join("Deep")).unwrap();
        store.move_to("Bio", "Deep").unwrap();
        let moved = format!("Deep/{renamed}");
        let versions = store.versions(&moved).unwrap();
        assert!(!versions.is_empty());
        let text = store.version_text(&moved, versions.first().unwrap()).unwrap();
        assert_eq!(text, "Old ![x](B.assets/x.png) ![s](../../Media/s.png)\n");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_waiting_link_follows_its_file_wherever_a_move_took_it() {
        let base = tmp("settle-moves");
        let root = base.join("notes");
        let mut store = NoteStore::new(root.clone());
        fs::write(base.join("p.png"), png(1)).unwrap();
        let journal = store.create_note("", "Journal", Format::Markdown, "").unwrap();
        // A copy kept with its note waits while the note is renamed onto a
        // folder of images that has a file of the same name.
        let added = store.add_image("A.md", &base.join("p.png"), ImageStorage::NoteFolder, "").unwrap();
        let linked = store.add_image(&journal, &root.join("A.assets/p.png"), ImageStorage::LinkOriginal, "").unwrap();
        store.create_note("", "A", Format::Markdown, "").unwrap();
        fs::create_dir_all(root.join("B.assets")).unwrap();
        fs::write(root.join("B.assets/p.png"), png(2)).unwrap();
        store.rename("A.md", "B").unwrap();
        let mut moves = store.image_moves.clone();
        moves.push(("A.md".to_owned(), "B.md".to_owned()));
        let added = store.settle(added, "A.md", "B.md", &moves, true).unwrap();
        assert_eq!(added.dest, "<B.assets/p 2.png>");
        // Another note linking that file follows it too, though it stayed put.
        let linked = store.settle(linked, &journal, &journal, &moves, false).unwrap();
        assert_eq!(linked.dest, "<B.assets/p 2.png>");
        assert_eq!(fs::read(root.join("B.assets/p 2.png")).unwrap(), png(1));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_folder_that_holds_notes_is_never_taken_as_a_notes_images() {
        let base = tmp("owned");
        let root = base.join("notes");
        let mut store = NoteStore::new(root.clone());
        let note = store.create_note("", "Project", Format::Markdown, "").unwrap();
        // The user's own folder that happens to be named like an image folder.
        fs::create_dir_all(root.join("Project.assets")).unwrap();
        fs::write(root.join("Project.assets/Meeting.md"), "keep me").unwrap();
        store.scan();
        assert!(store.entries.iter().any(|e| e.rel == "Project.assets"), "it shows in the tree");
        let trashed = store.trash(&note).unwrap();
        assert!(root.join("Project.assets/Meeting.md").is_file(), "trashing the note leaves it");
        let name = trashed.rsplit('/').next().unwrap();
        store.empty_trash(&[(name.to_owned(), store.trash_identity(name).unwrap())]).unwrap();
        assert!(!root.join(trashed).exists());
        assert_eq!(fs::read_to_string(root.join("Project.assets/Meeting.md")).unwrap(), "keep me");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn other_formats_never_take_a_notes_images_or_have_their_text_rewritten() {
        let base = tmp("formats");
        let root = base.join("notes");
        let mut store = NoteStore::new(root.clone());
        let note = store.create_note("", "Plan", Format::Markdown, "![a](Plan.assets/a.png)\n").unwrap();
        fs::create_dir_all(root.join("Plan.assets")).unwrap();
        fs::write(root.join("Plan.assets/a.png"), "x").unwrap();
        // Documents beside it with the same name, holding text that reads
        // like an image link.
        let text = "![a](Plan.assets/a.png)\n";
        let txt = store.create_file("", "Plan", "txt", text).unwrap();
        let code = store.create_file("", "Plan", "py", text).unwrap();
        let markdown = store.create_file("", "Plan", "markdown", text).unwrap();
        store.create_dir("", "Later").unwrap();
        store.scan();
        assert!(!store.entries.iter().any(|e| e.rel == "Plan.assets"), "the note's own folder stays hidden");
        let txt = store.rename(&txt, "Ideas").unwrap();
        let code = store.move_to(&code, "Later").unwrap();
        let trashed = store.trash(&markdown).unwrap();
        assert!(root.join("Plan.assets/a.png").is_file(), "only Plan.md's own moves take its pictures");
        assert!(!root.join("Ideas.assets").exists() && !root.join("Later/Plan.assets").exists());
        assert_eq!(fs::read_to_string(root.join(&txt)).unwrap(), text);
        assert_eq!(fs::read_to_string(root.join(&code)).unwrap(), text, "a moved code file keeps its text");
        assert_eq!(fs::read_to_string(root.join(&trashed)).unwrap(), text);
        // The Markdown note itself still takes them.
        let note = store.rename(&note, "Goals").unwrap();
        assert!(root.join("Goals.assets/a.png").is_file());
        assert_eq!(fs::read_to_string(root.join(note)).unwrap(), "![a](Goals.assets/a.png)\n");
        fs::remove_dir_all(base).unwrap();
    }

    /// Plain text edited as Markdown (Settings) holds image links: they
    /// follow its moves, and a folder's, like a note's. It still has no
    /// image folder of its own.
    #[test]
    fn plain_text_edited_as_markdown_keeps_its_pictures_through_moves() {
        let base = tmp("formats-markdown-text");
        let root = base.join("notes");
        let mut store = NoteStore::new(root.clone());
        store.markdown_in_text = true;
        fs::create_dir_all(root.join("Media")).unwrap();
        fs::write(root.join("Media/a.png"), "x").unwrap();
        let text = "![a](Media/a.png)\n";
        let txt = store.create_file("", "Plan", "txt", text).unwrap();
        let code = store.create_file("", "Plan", "py", text).unwrap();
        store.create_dir("", "Work").unwrap();
        let txt = store.move_to(&txt, "Work").unwrap();
        let code = store.move_to(&code, "Work").unwrap();
        assert_eq!(fs::read_to_string(root.join(&txt)).unwrap(), "![a](../Media/a.png)\n");
        assert_eq!(fs::read_to_string(root.join(&code)).unwrap(), text, "code is never Markdown");
        store.rename("Work", "Projects").unwrap();
        store.create_dir("", "Archive").unwrap();
        let moved = store.move_to("Projects", "Archive").unwrap();
        assert_eq!(fs::read_to_string(root.join(format!("{moved}/Plan.txt"))).unwrap(), "![a](../../Media/a.png)\n");
        assert!(!root.join("Archive/Projects/Plan.assets").exists());
        // Turned off, plain text is plain: its text stays as written.
        store.markdown_in_text = false;
        let back = store.move_to(&format!("{moved}/Plan.txt"), "").unwrap();
        assert_eq!(fs::read_to_string(root.join(back)).unwrap(), "![a](../../Media/a.png)\n");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_folder_holding_a_document_of_any_format_is_never_taken_as_images() {
        let base = tmp("document-in-assets");
        let root = base.join("notes");
        let mut store = NoteStore::new(root.clone());
        let note = store.create_note("", "Project", Format::Markdown, "").unwrap();
        fs::create_dir_all(root.join("Project.assets")).unwrap();
        fs::write(root.join("Project.assets/photo.png"), "x").unwrap();
        fs::write(root.join("Project.assets/todo.txt"), "keep me").unwrap();
        store.scan();
        assert!(store.entries.iter().any(|e| e.rel == "Project.assets/todo.txt"), "the document shows in the tree");
        store.rename(&note, "Work").unwrap();
        assert!(root.join("Project.assets/todo.txt").is_file() && !root.join("Work.assets").exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_folder_restored_under_another_name_keeps_its_links_on_its_pictures() {
        let base = tmp("restore-folder");
        let root = base.join("notes");
        let mut store = NoteStore::new(root.clone());
        store.create_dir("", "Project").unwrap();
        store.create_dir("Project", "Sub").unwrap();
        fs::create_dir_all(root.join("Project/media")).unwrap();
        fs::write(root.join("Project/media/a.png"), "x").unwrap();
        let text = "![a](../../Project/media/a.png) ![b](../media/a.png)\n";
        store.create_note("Project/Sub", "N", Format::Markdown, text).unwrap();
        let trashed = store.trash("Project").unwrap();
        // Back in its place: nothing changes.
        let back = store.restore(trashed.rsplit('/').next().unwrap()).unwrap();
        assert_eq!(back, "Project");
        assert_eq!(fs::read_to_string(root.join("Project/Sub/N.md")).unwrap(), text);
        // Back under another name, its name taken meanwhile.
        let trashed = store.trash("Project").unwrap();
        store.create_dir("", "Project").unwrap();
        let back = store.restore(trashed.rsplit('/').next().unwrap()).unwrap();
        assert_eq!(back, "Project 2");
        assert_eq!(fs::read_to_string(root.join("Project 2/Sub/N.md")).unwrap(), "![a](../media/a.png) ![b](../media/a.png)\n");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn restoring_next_to_a_taken_image_folder_joins_it_and_keeps_every_file() {
        let base = tmp("restore-clash");
        let root = base.join("notes");
        let mut store = NoteStore::new(root.clone());
        let note = store.create_note("", "Cells", Format::Markdown, "![a](Cells.assets/a.png) ![b](Cells.assets/b.png)\n").unwrap();
        fs::create_dir_all(root.join("Cells.assets")).unwrap();
        fs::write(root.join("Cells.assets/a.png"), png(1)).unwrap();
        fs::write(root.join("Cells.assets/b.png"), png(2)).unwrap();
        let trashed = store.trash(&note).unwrap();
        // Meanwhile other images took the folder's name, one with a name of the note's.
        fs::create_dir_all(root.join("Cells.assets")).unwrap();
        fs::write(root.join("Cells.assets/a.png"), png(3)).unwrap();
        assert_eq!(store.restore(trashed.rsplit('/').next().unwrap()).unwrap(), note);
        assert_eq!(store.image_warning.take(), None);
        assert_eq!(fs::read(root.join("Cells.assets/a.png")).unwrap(), png(3));
        assert_eq!(fs::read(root.join("Cells.assets/a 2.png")).unwrap(), png(1));
        assert_eq!(fs::read(root.join("Cells.assets/b.png")).unwrap(), png(2));
        assert_eq!(fs::read_to_string(root.join(&note)).unwrap(), "![a](<Cells.assets/a 2.png>) ![b](Cells.assets/b.png)\n");
        assert!(store.trash_items().is_empty(), "nothing of the note is left in the trash");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_folder_of_notes_in_the_way_leaves_the_images_and_their_links_working() {
        let base = tmp("blocked");
        let root = base.join("notes");
        let mut store = NoteStore::new(root.clone());
        let note = store.create_note("", "A", Format::Markdown, "![a](A.assets/a.png)\n").unwrap();
        fs::create_dir_all(root.join("A.assets")).unwrap();
        fs::write(root.join("A.assets/a.png"), png(1)).unwrap();
        fs::create_dir_all(root.join("B.assets")).unwrap();
        fs::write(root.join("B.assets/Plan.md"), "mine").unwrap();
        let renamed = store.rename(&note, "B").unwrap();
        // Two problems at once are both reported.
        store.warn_images("A second problem".into());
        let warning = store.image_warning.take().unwrap_or_default();
        assert!(warning.contains("\u{201c}B.assets\u{201d} is already there") && warning.ends_with("\nA second problem"), "{warning}");
        assert_eq!(fs::read_to_string(root.join(&renamed)).unwrap(), "![a](A.assets/a.png)\n");
        assert!(root.join("A.assets/a.png").is_file() && root.join("B.assets/Plan.md").is_file());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn copies_settle_where_their_note_is_now() {
        let base = tmp("settle");
        let root = base.join("notes");
        let mut store = NoteStore::new(root.clone());
        fs::create_dir_all(root.join("CS")).unwrap();
        fs::write(base.join("a.png"), png(1)).unwrap();
        // Renamed before the copy landed: the old folder made again gives way.
        let moves = [("CS/A.md".to_owned(), "CS/B.md".to_owned())];
        let added = store.add_image("CS/A.md", &base.join("a.png"), ImageStorage::NoteFolder, "").unwrap();
        let added = store.settle(added, "CS/A.md", "CS/B.md", &moves, true).unwrap();
        assert_eq!((added.dest.as_str(), added.file.as_deref()), ("B.assets/a.png", Some("CS/B.assets/a.png")));
        assert!(root.join("CS/B.assets/a.png").is_file() && !root.join("CS/A.assets").exists());
        // Its folder moved before the copy began: the copy waits for its name.
        let moves = [("CS".to_owned(), "Old/CS".to_owned())];
        fs::create_dir_all(root.join("Old")).unwrap();
        store.move_to("CS", "Old").unwrap();
        let added = store.add_image("CS/C.md", &base.join("a.png"), ImageStorage::NoteFolder, "").unwrap();
        assert!(added.staged.is_some() && !root.join("CS").exists());
        let added = store.settle(added, "CS/C.md", "Old/CS/C.md", &moves, true).unwrap();
        assert_eq!(added.dest, "C.assets/a.png");
        assert_eq!(fs::read(root.join("Old/CS/C.assets/a.png")).unwrap(), png(1));
        // A file linked where it is keeps its target when its folder couldn't move.
        let linked = store.add_image("Old/CS/B.md", &root.join("Old/CS/B.assets/a.png"), ImageStorage::LinkOriginal, "").unwrap();
        let moves = [("Old/CS/B.md".to_owned(), "Old/CS/Deep/B.md".to_owned())];
        let linked = store.settle(linked, "Old/CS/B.md", "Old/CS/Deep/B.md", &moves, false).unwrap();
        assert_eq!(linked.dest, "../B.assets/a.png");
        assert!(root.join("Old/CS/B.assets/a.png").is_file());
        // A copy for a note that closed is taken back, with its folder.
        let extra = store.add_image("Old/CS/B.md", &base.join("a.png"), ImageStorage::SharedFolder, "Media").unwrap();
        let file = extra.file.as_deref().unwrap();
        store.discard_copy(file, store.identity_of(file).unwrap()).unwrap();
        assert!(!root.join("Media").exists());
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
        assert_eq!(clean_folder("Lab.assets"), None);
        assert_eq!(clean_folder("Bio/Lab.ASSETS/shared"), None);
        assert_eq!(clean_folder("assets").as_deref(), Some("assets"));
    }
}
