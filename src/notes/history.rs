//! Earlier versions of notes, kept beside them in `.history`:
//!
//! ```text
//! CS 101/
//!   Syllabus.md
//!   Reading list.txt
//!   .history/
//!     Syllabus/
//!       2026-12-01 09-14-02.md
//!       2026-12-01 10-30-07 restored from 2026-12-01 09-14-02.md
//!     .txt/
//!       Reading list/
//!         2026-12-02 08-00-41.txt
//! ```
//!
//! Each version is an exact copy of the note as it was, named by when that
//! text was written and with the note's extension, so any editor can open
//! it. Documents other than Markdown notes keep theirs under `.<extension>`,
//! which no note name can start with, so `Reading list.txt` and a Markdown
//! note called `Reading list` never share a history. A note's history follows it
//! when Magnetite renames, moves, trashes or restores it, and a folder
//! carries its `.history` along. History belongs to a name: after renaming a
//! note in another app, rename its folder in `.history` the same way.
//!
//! History folders are private (0700 on Unix) and versions are written like
//! notes: complete or not at all. Everything here goes through
//! [`NoteStore::abs`], which refuses paths that leave the notes folder or
//! pass through links, and only files named like versions are read or deleted.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use chrono::NaiveDateTime;

use super::images::links;
use super::format::{split_ext, Format};
use super::store::{file_identity, hash_str, parent_rel, NoteStore, OpenNote};
use crate::history::{retained, worth_keeping, PAUSE};
use crate::storage::{atomic_create, atomic_write, rename_no_replace};

pub const HISTORY_DIR: &str = ".history";
const STAMP: &str = "%Y-%m-%d %H-%M-%S";
const STAMP_LEN: usize = "2026-12-01 09-14-02".len();
const RESTORED: &str = " restored from ";

/// One earlier version of a note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    /// File name in the note's history folder.
    pub file: String,
    /// When this text was written.
    pub at: NaiveDateTime,
    /// Orders versions from the same second (" (2)" in the name).
    seq: u32,
    /// Set on the version a restore made: when the restored text is from.
    pub restored_from: Option<NaiveDateTime>,
}

impl Version {
    /// `ext`: the note's extension, in lowercase.
    fn name(at: NaiveDateTime, seq: u32, restored_from: Option<NaiveDateTime>, ext: &str) -> String {
        let mut name = at.format(STAMP).to_string();
        if seq > 1 {
            name.push_str(&format!(" ({seq})"));
        }
        if let Some(from) = restored_from {
            name.push_str(RESTORED);
            name.push_str(&from.format(STAMP).to_string());
        }
        name.push('.');
        name.push_str(ext);
        name
    }

    /// Read the file name of a version of a note with extension `ext`;
    /// anything else in the folder is ignored.
    fn parse(file: &str, ext: &str) -> Option<Self> {
        let stem = file.strip_suffix(ext)?.strip_suffix('.')?;
        let at = NaiveDateTime::parse_from_str(stem.get(..STAMP_LEN)?, STAMP).ok()?;
        let mut rest = &stem[STAMP_LEN..];
        let mut seq = 1;
        if let Some((n, after)) = rest.strip_prefix(" (").and_then(|r| r.split_once(')')) {
            seq = n.parse().ok().filter(|n| *n > 1)?;
            rest = after;
        }
        let restored_from = match rest {
            "" => None,
            _ => Some(NaiveDateTime::parse_from_str(rest.strip_prefix(RESTORED)?, STAMP).ok()?),
        };
        Some(Version { file: file.to_owned(), at, seq, restored_from })
    }
}

/// The extension of a note's versions: the note's own, in lowercase.
/// `None` for paths that are not documents.
fn version_ext(rel: &str) -> Option<String> {
    let (_, ext) = split_ext(rel)?;
    Format::from_ext(ext)?;
    Some(ext.to_ascii_lowercase())
}

/// The history folder of the note at `rel`, in the note's folder:
/// `.history/<name>` for a Markdown note, `.history/.<ext>/<name>` for any
/// other document. `None` for paths that are not documents.
pub fn history_rel(rel: &str) -> Option<String> {
    let (stem, _) = split_ext(rel)?;
    let ext = version_ext(rel)?;
    let parent = parent_rel(rel);
    let dir = if ext == "md" { format!("{HISTORY_DIR}/{stem}") } else { format!("{HISTORY_DIR}/.{ext}/{stem}") };
    Some(if parent.is_empty() { dir } else { format!("{parent}/{dir}") })
}

/// Local time, to the second, of a file time.
pub(super) fn local(t: SystemTime) -> NaiveDateTime {
    let at = chrono::DateTime::<chrono::Local>::from(t).naive_local();
    chrono::Timelike::with_nanosecond(&at, 0).unwrap_or(at)
}

/// The next free place among versions written in the same second, whatever
/// their labels, so the order they were kept in is never ambiguous.
fn next_seq(versions: &[Version], at: NaiveDateTime) -> u32 {
    versions.iter().filter(|v| v.at == at).map(|v| v.seq + 1).max().unwrap_or(1)
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    crate::storage::ensure_dir_with(dir, &builder)
}

fn not_a_note() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "Only notes have versions")
}

/// Versions in a history folder, oldest first.
fn versions_in(dir: &Path, ext: &str) -> io::Result<Vec<Version>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        // Links and folders are never versions.
        if !entry.file_type()?.is_file() {
            continue;
        }
        if let Some(v) = entry.file_name().to_str().and_then(|f| Version::parse(f, ext)) {
            out.push(v);
        }
    }
    out.sort_by_key(|v| (v.at, v.seq));
    Ok(out)
}

impl NoteStore {
    /// Earlier versions of the note at `rel`, oldest first.
    pub fn versions(&self, rel: &str) -> io::Result<Vec<Version>> {
        let (Some(dir), Some(ext)) = (history_rel(rel), version_ext(rel)) else { return Ok(Vec::new()) };
        versions_in(&self.abs(&dir)?, &ext)
    }

    /// The exact bytes of a version.
    pub fn read_version(&self, rel: &str, version: &Version) -> io::Result<Vec<u8>> {
        fs::read(self.version_path(rel, &version.file)?)
    }

    /// The text of a version, decoded like a note.
    pub fn version_text(&self, rel: &str, version: &Version) -> io::Result<String> {
        Ok(String::from_utf8_lossy(&self.read_version(rel, version)?).into_owned())
    }

    /// Show the note's history folder in the file manager: its path, or the
    /// note's folder while it has no versions yet.
    pub fn history_location(&self, rel: &str) -> io::Result<PathBuf> {
        let dir = self.abs(&history_rel(rel).ok_or_else(not_a_note)?)?;
        if dir.is_dir() { Ok(dir) } else { self.abs(parent_rel(rel)) }
    }

    fn version_path(&self, rel: &str, file: &str) -> io::Result<PathBuf> {
        let dir = history_rel(rel).ok_or_else(not_a_note)?;
        let ext = version_ext(rel).ok_or_else(not_a_note)?;
        if Version::parse(file, &ext).is_none() || file.contains(['/', '\\']) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Not a version file"));
        }
        // `abs` refuses a link at any step, the version file included.
        self.abs(&format!("{dir}/{file}"))
    }

    /// While saving: keep `replaced`, the text on disk that the open note's
    /// text replaces, when [`worth_keeping`] says so.
    pub(super) fn checkpoint(&self, note: &mut OpenNote, replaced: &[u8], replaced_at: Option<SystemTime>) -> io::Result<()> {
        let rested = replaced_at.and_then(|t| t.elapsed().ok()).is_some_and(|age| age >= PAUSE);
        let since = note.checkpoint.map(|t| t.elapsed());
        if worth_keeping(replaced, note.text.as_bytes(), rested, since) {
            self.keep_version(&note.rel, replaced, replaced_at.map(local), None)?;
            note.checkpoint = Some(Instant::now());
        } else if note.checkpoint.is_none() {
            // This editing session's first save: checkpoints count from here.
            note.checkpoint = Some(Instant::now());
        }
        Ok(())
    }

    /// Keep `bytes` as a version of the note at `rel`, written at `at` (now
    /// when unknown), then thin the note's history. Text identical to the
    /// newest version is not kept twice, except to mark a restore.
    pub(super) fn keep_version(&self, rel: &str, bytes: &[u8], at: Option<NaiveDateTime>, restored_from: Option<NaiveDateTime>) -> io::Result<()> {
        let versions = self.versions(rel)?;
        let newest = versions.last();
        if let Some(newest) = newest.filter(|_| restored_from.is_none()) {
            if self.read_version(rel, newest)? == bytes {
                return Ok(());
            }
        }
        // Newer than every version so far, and never in the future.
        let now = crate::model::now();
        let mut at = at.unwrap_or(now).min(now);
        if let Some(newest) = newest {
            at = at.max(newest.at);
        }
        let dir = self.abs(&history_rel(rel).ok_or_else(not_a_note)?)?;
        let ext = version_ext(rel).ok_or_else(not_a_note)?;
        create_private_dir(&dir)?;
        let mut seq = next_seq(&versions, at);
        loop {
            match atomic_create(&dir.join(Version::name(at, seq, restored_from, &ext)), bytes) {
                Ok(()) => break,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && seq < 1000 => seq += 1,
                Err(e) => return Err(e),
            }
        }
        self.thin_history(rel)
    }

    fn thin_history(&self, rel: &str) -> io::Result<()> {
        let versions = self.versions(rel)?;
        let times: Vec<NaiveDateTime> = versions.iter().map(|v| v.at).collect();
        for (v, keep) in versions.iter().zip(retained(&times, crate::model::now())) {
            if !keep {
                fs::remove_file(self.version_path(rel, &v.file)?)?;
            }
        }
        Ok(())
    }

    /// The open note is about to show text another program saved: keep the
    /// text Magnetite last saved, which that program replaced.
    pub(super) fn keep_before_reload(&self, note: &OpenNote) -> io::Result<()> {
        if note.is_dirty() {
            return Ok(()); // a save keeps both versions on disk instead
        }
        self.keep_version(&note.rel, note.text.as_bytes(), note.disk_mtime.map(local), None)
    }

    /// Replace the open note's text with `version`, first keeping the text it
    /// replaces as a version, so a restore can always be undone. The note
    /// must have no unsaved changes.
    pub fn restore_version(&self, note: &mut OpenNote, version: &Version) -> io::Result<()> {
        let restored = self.read_version(&note.rel, version)?;
        let path = self.abs(&note.rel)?;
        let current = fs::read(&path)?;
        self.keep_version(&note.rel, &current, self.mtime(&note.rel).map(local), None)?;
        crate::storage::recovery::note(&self.root, &path, &restored, Some(&current))?;
        // Only a marker: the restored text is the note itself, and the text
        // it replaced was kept above.
        let _ = self.keep_version(&note.rel, &restored, None, Some(version.at));
        note.text = String::from_utf8_lossy(&restored).into_owned();
        note.saved_hash = hash_str(&note.text);
        note.last_edit = None;
        note.disk_mtime = self.mtime(&note.rel);
        note.checkpoint = Some(Instant::now());
        Ok(())
    }

    /// Delete every earlier version of the note at `rel`, leaving any other
    /// files in its history folder alone. Returns how many were deleted.
    pub fn clear_history(&self, rel: &str) -> io::Result<usize> {
        let versions = self.versions(rel)?;
        for v in &versions {
            fs::remove_file(self.version_path(rel, &v.file)?)?;
        }
        if let Some(dir) = history_rel(rel) {
            remove_empty_history(&self.abs(&dir)?);
        }
        Ok(versions.len())
    }

    /// Make a move's image-link rewrite in every earlier version kept for
    /// the note at `rel`, so a restored version still finds its pictures.
    /// A version that isn't UTF-8 is left as it is. Returns how many
    /// versions could not be rewritten.
    pub(crate) fn rewrite_version_links(&self, rel: &str, mv: &links::Move<'_>) -> usize {
        self.rewrite_versions(rel, |text| links::rewrite(text, mv))
    }

    /// After a move took image files along (`moved` maps old paths to new
    /// ones), make the links to them in every earlier version kept for the
    /// note at `rel` follow, as its own text did. Returns how many versions
    /// could not be rewritten.
    pub(crate) fn follow_files_in_versions(&self, rel: &str, moved: &[(String, String)]) -> usize {
        self.rewrite_versions(rel, |text| links::follow_files(text, rel, moved))
    }

    /// Apply `edits`' image-link edits to every earlier version kept for the
    /// note at `rel`, leaving any that isn't UTF-8 as it is. Returns how
    /// many versions could not be rewritten.
    pub(super) fn rewrite_versions(&self, rel: &str, mut edits: impl FnMut(&str) -> Vec<links::Edit>) -> usize {
        let Ok(versions) = self.versions(rel) else { return 1 };
        let mut failed = 0;
        for v in versions {
            let Ok(path) = self.version_path(rel, &v.file) else {
                failed += 1;
                continue;
            };
            let text = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(e) if e.kind() == io::ErrorKind::InvalidData => continue,
                Err(_) => {
                    failed += 1;
                    continue;
                }
            };
            if !text.contains("![") {
                continue;
            }
            let edits = edits(&text);
            if !edits.is_empty() && atomic_write(&path, links::apply(&text, &edits).as_bytes()).is_err() {
                failed += 1;
            }
        }
        failed
    }

    /// After the note at `from` moved to `to`: move its history along,
    /// merging into any history already kept under the new name.
    /// A move to another extension (a format change) renames each version.
    pub(super) fn move_history(&self, from: &str, to: &str) -> io::Result<()> {
        let (Some(src_rel), Some(dst_rel)) = (history_rel(from), history_rel(to)) else { return Ok(()) };
        let (Some(from_ext), Some(to_ext)) = (version_ext(from), version_ext(to)) else { return Ok(()) };
        let src = self.abs(&src_rel)?;
        let src_meta = match fs::symlink_metadata(&src) {
            Ok(meta) if meta.is_dir() => meta,
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let dst = self.abs(&dst_rel)?;
        if let Some(parent) = dst.parent() {
            create_private_dir(parent)?;
        }
        if from_ext == to_ext {
            // A case-only rename on a case-insensitive volume: the destination
            // is the source itself.
            if super::equivalent_name(&src_rel, &dst_rel)
                && fs::symlink_metadata(&dst).is_ok_and(|meta| file_identity(&meta) == file_identity(&src_meta))
            {
                fs::rename(&src, &dst)?;
                crate::storage::sync_move(&src, &dst);
                return Ok(());
            }
            match rename_no_replace(&src, &dst) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Ok(()) => {
                    remove_empty_history(&src);
                    return Ok(());
                }
                result => return result,
            }
        }
        create_private_dir(&dst)?;
        let mut merged = versions_in(&dst, &to_ext)?;
        for v in versions_in(&src, &from_ext)? {
            let mut seq = next_seq(&merged, v.at);
            loop {
                match rename_no_replace(&src.join(&v.file), &dst.join(Version::name(v.at, seq, v.restored_from, &to_ext))) {
                    Ok(()) => break,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists && seq < 1000 => seq += 1,
                    Err(e) => return Err(e),
                }
            }
            merged.push(Version { seq, ..v });
        }
        remove_empty_history(&src);
        Ok(())
    }
}

/// Remove a note's history folder if it is empty, and the `.<ext>` and
/// `.history` folders above it that it leaves empty (fails harmlessly
/// on anything that still holds files).
fn remove_empty_history(dir: &Path) {
    if fs::remove_dir(dir).is_err() {
        return;
    }
    let mut up = dir.parent();
    while let Some(parent) = up {
        let is_root = parent.file_name().is_some_and(|n| n == HISTORY_DIR);
        if fs::remove_dir(parent).is_err() || is_root {
            break;
        }
        up = parent.parent();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::store::TRASH_DIR;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("magnetite-note-history-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    /// Pretend the note was last written `mins` minutes ago.
    fn age(root: &Path, rel: &str, mins: u64) {
        let t = SystemTime::now() - std::time::Duration::from_secs(mins * 60);
        fs::File::options().write(true).open(root.join(rel)).unwrap().set_modified(t).unwrap();
    }

    fn texts(s: &NoteStore, rel: &str) -> Vec<String> {
        s.versions(rel).unwrap().iter().map(|v| s.version_text(rel, v).unwrap()).collect()
    }

    #[test]
    fn version_names_round_trip_and_other_files_are_ignored() {
        let at = NaiveDateTime::parse_from_str("2026-12-01 09-14-02", STAMP).unwrap();
        let later = NaiveDateTime::parse_from_str("2026-12-01 10-30-07", STAMP).unwrap();
        for (seq, from) in [(1, None), (3, None), (1, Some(at)), (2, Some(at))] {
            for ext in ["md", "txt", "py"] {
                let name = Version::name(later, seq, from, ext);
                assert_eq!(Version::parse(&name, ext), Some(Version { file: name.clone(), at: later, seq, restored_from: from }));
            }
        }
        assert_eq!(Version::name(later, 1, Some(at), "md"), "2026-12-01 10-30-07 restored from 2026-12-01 09-14-02.md");
        for other in ["notes.md", "2026-12-01 10-30-07.txt", "2026-12-01 10-30-07 (1).md", "2026-12-01 10-30-07 copy.md", ".2026-12-01 10-30-07.md", "2026-12-01 10-30-07md"] {
            assert_eq!(Version::parse(other, "md"), None, "{other}");
        }
        assert_eq!(history_rel("CS 101/Lectures/Intro.md").as_deref(), Some("CS 101/Lectures/.history/Intro"));
        assert_eq!(history_rel("Inbox.MD").as_deref(), Some(".history/Inbox"));
        assert_eq!(history_rel("CS 101/List.TXT").as_deref(), Some("CS 101/.history/.txt/List"));
        assert_eq!(history_rel("List.txt.md").as_deref(), Some(".history/List.txt"));
        assert_eq!(history_rel("photo.png"), None);
        assert_eq!(history_rel("CS 101"), None);
        assert_eq!(history_rel(".md"), None);
    }

    #[test]
    fn saving_keeps_the_original_then_only_meaningful_moments() {
        let root = tmp("policy");
        let mut s = NoteStore::new(root.clone());
        let rel = s.create_note("Biology", "Cells", Format::Markdown, "# Cells\nMitosis\n").unwrap();
        age(&root, &rel, 60);
        let mut note = s.open(&rel).unwrap();
        // A typing session: the first save keeps the text it replaced, which
        // had rested for an hour; quick saves after it keep nothing.
        for word in [" has", " four", " phases"] {
            note.text.insert_str(note.text.len() - 1, word);
            s.save(&mut note).unwrap();
        }
        assert_eq!(texts(&s, &rel), ["# Cells\nMitosis\n"]);
        // Selecting everything and typing over it keeps the text it replaced.
        note.text = "Start again".into();
        s.save(&mut note).unwrap();
        assert_eq!(texts(&s, &rel), ["# Cells\nMitosis\n", "# Cells\nMitosis has four phases\n"]);
        // Coming back after a break keeps the state you left.
        age(&root, &rel, 6);
        note.text.push_str(" later");
        s.save(&mut note).unwrap();
        assert_eq!(texts(&s, &rel).last().unwrap(), "Start again");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = root.join("Biology/.history/Cells");
            assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
            let file = dir.join(&s.versions(&rel).unwrap()[0].file);
            assert_eq!(fs::metadata(file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        s.scan();
        assert_eq!(s.notes().count(), 1, "versions never show up as notes");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_new_note_keeps_no_empty_or_half_typed_versions() {
        let root = tmp("new-note");
        let mut s = NoteStore::new(root.clone());
        let rel = s.create_note("", "Untitled", Format::Markdown, "").unwrap();
        let mut note = s.open(&rel).unwrap();
        for chunk in ["Plan", " for", " Friday"] {
            note.text.push_str(chunk);
            s.save(&mut note).unwrap();
        }
        assert!(s.versions(&rel).unwrap().is_empty());
        // Periodic checkpoint while writing.
        note.checkpoint = Some(Instant::now() - crate::history::CHECKPOINT_EVERY);
        note.text.push_str(" and Monday");
        s.save(&mut note).unwrap();
        assert_eq!(texts(&s, &rel), ["Plan for Friday"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_keeps_the_replaced_text_and_marks_the_restore() {
        let root = tmp("restore");
        let mut s = NoteStore::new(root.clone());
        let rel = s.create_note("", "Essay", Format::Markdown, "First draft").unwrap();
        age(&root, &rel, 30);
        let mut note = s.open(&rel).unwrap();
        note.text = "Second draft, much shorter".into();
        s.save(&mut note).unwrap();
        let first = s.versions(&rel).unwrap().remove(0);

        s.restore_version(&mut note, &first).unwrap();
        assert_eq!(note.text, "First draft");
        assert!(!note.is_dirty());
        assert_eq!(s.read(&rel).unwrap(), "First draft");
        let versions = s.versions(&rel).unwrap();
        assert_eq!(texts(&s, &rel), ["First draft", "Second draft, much shorter", "First draft"]);
        assert_eq!(versions[2].restored_from, Some(first.at));
        // Restoring again is undoable the same way.
        s.restore_version(&mut note, &versions[1]).unwrap();
        assert_eq!(s.read(&rel).unwrap(), "Second draft, much shorter");
        assert_eq!(s.versions(&rel).unwrap().len(), 4, "the restored-over text was already kept");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_follows_renames_moves_trash_and_restore() {
        let root = tmp("follow");
        let mut s = NoteStore::new(root.clone());
        let nb = s.create_dir("", "History").unwrap();
        let rel = s.create_note(&nb, "Rome", Format::Markdown, "Founded 753 BC").unwrap();
        age(&root, &rel, 30);
        let mut note = s.open(&rel).unwrap();
        note.text = "Founded 753 BC by Romulus".into();
        s.save(&mut note).unwrap();
        let kept = texts(&s, &rel);
        assert_eq!(kept.len(), 1);

        let renamed = s.rename(&rel, "Ancient Rome").unwrap();
        assert!(s.versions(&rel).unwrap().is_empty());
        assert_eq!(texts(&s, &renamed), kept);
        let case = s.rename(&renamed, "ancient Rome").unwrap();
        assert_eq!(texts(&s, &case), kept);
        let section = s.create_dir(&nb, "Empires").unwrap();
        let moved = s.move_to(&case, &section).unwrap();
        assert_eq!(texts(&s, &moved), kept);
        // Folders carry their .history along.
        let folder = s.rename(&nb, "World History").unwrap();
        let moved = format!("{folder}/Empires/ancient Rome.md");
        assert_eq!(texts(&s, &moved), kept);

        let trashed = s.trash(&moved).unwrap();
        assert_eq!(texts(&s, &trashed), kept);
        let item = trashed.strip_prefix(&format!("{TRASH_DIR}/")).unwrap().to_string();
        assert_eq!(s.trash_items().len(), 1, "history is not a trash item");
        let restored = s.restore(&item).unwrap();
        assert_eq!(texts(&s, &restored), kept);

        let trashed = s.trash(&restored).unwrap();
        let item = trashed.rsplit('/').next().unwrap().to_string();
        let id = s.trash_identity(&item).unwrap();
        assert_eq!(s.empty_trash(&[(item, id)]).unwrap(), 1);
        assert!(s.versions(&trashed).unwrap().is_empty(), "emptying the trash deletes history too");
        assert!(!root.join(TRASH_DIR).join(HISTORY_DIR).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn moving_onto_an_existing_history_merges_both() {
        let root = tmp("merge");
        let mut s = NoteStore::new(root.clone());
        let a = s.create_note("", "Draft", Format::Markdown, "A").unwrap();
        s.keep_version(&a, b"A0", None, None).unwrap();
        // Versions left under another name (say, a note deleted in Finder).
        let b = "Final.md";
        s.keep_version(b, b"B0", None, None).unwrap();
        let renamed = s.rename(&a, "Final").unwrap();
        assert_eq!(renamed, b);
        let mut kept = texts(&s, b);
        kept.sort();
        assert_eq!(kept, ["A0", "B0"]);
        assert!(!root.join(".history/Draft").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn other_formats_keep_their_own_history_through_a_format_change() {
        let root = tmp("formats");
        let mut s = NoteStore::new(root.clone());
        // A text file and a Markdown note whose name ends like its file name.
        let txt = s.create_note("", "List", Format::Text, "milk").unwrap();
        let md = s.create_note("", "List.txt", Format::Markdown, "# md").unwrap();
        assert_eq!((txt.as_str(), md.as_str()), ("List.txt", "List.txt.md"));
        s.keep_version(&txt, b"eggs", None, None).unwrap();
        s.keep_version(&md, b"# old", None, None).unwrap();
        assert_eq!(texts(&s, &txt), ["eggs"]);
        assert_eq!(texts(&s, &md), ["# old"]);
        assert!(s.versions(&txt).unwrap()[0].file.ends_with(".txt"));
        // Another format: the text file's versions follow, renamed to match.
        let as_md = s.change_format(&txt, Format::Markdown).unwrap();
        assert_eq!(as_md, "List.md");
        assert_eq!(texts(&s, &as_md), ["eggs"]);
        assert!(s.versions(&as_md).unwrap()[0].file.ends_with(".md"));
        assert!(!root.join(".history/.txt").exists(), "the emptied folder is tidied up");
        assert_eq!(texts(&s, &md), ["# old"], "the other note's history is untouched");
        assert_eq!(s.clear_history(&as_md).unwrap(), 1);
        assert_eq!(s.clear_history(&md).unwrap(), 1);
        assert!(!root.join(HISTORY_DIR).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn links_in_history_are_never_followed() {
        let root = tmp("links");
        let outside = tmp("links-outside");
        fs::write(outside.join("secret.md"), "outside").unwrap();
        let mut s = NoteStore::new(root.clone());
        let rel = s.create_note("", "Note", Format::Markdown, "x").unwrap();
        fs::create_dir_all(root.join(".history/Note")).unwrap();
        let planted = "2026-01-01 00-00-00.md";
        std::os::unix::fs::symlink(outside.join("secret.md"), root.join(".history/Note").join(planted)).unwrap();
        assert!(s.versions(&rel).unwrap().is_empty(), "a link is not listed");
        let fake = Version::parse(planted, "md").unwrap();
        assert!(s.read_version(&rel, &fake).is_err());
        assert_eq!(s.clear_history(&rel).unwrap(), 0);
        // A linked history folder is refused outright.
        fs::remove_dir_all(root.join(".history")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join(".history")).unwrap();
        assert!(s.versions(&rel).is_err());
        assert!(s.keep_version(&rel, b"x", None, None).is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }
}
