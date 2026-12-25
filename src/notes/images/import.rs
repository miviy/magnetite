//! Adding image files to notes off the UI thread: a file may be large, on a
//! slow drive, or still downloading from a cloud folder, and typing must not
//! wait for it. Results come back in the order the files were given.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

use eframe::egui;

use super::attach::Added;
use super::view::Relink;
use crate::model::ImageStorage;
use crate::notes::store::NoteStore;
use crate::notes::ui::rewrite_rel;

/// What an added image is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// Insert it where it was dropped: the editor's mark, else the caret.
    Insert(Option<u64>),
    /// Point this image of the note at it.
    Relink(Relink),
}

impl Purpose {
    /// The editor mark waiting for this file.
    pub fn mark(&self) -> Option<u64> {
        match self {
            Purpose::Insert(mark) => *mark,
            Purpose::Relink(relink) => relink.mark,
        }
    }
}

/// One file added (or not).
#[derive(Debug)]
pub struct Done {
    /// The note it was added for, where that note is now.
    pub note: String,
    pub source: PathBuf,
    pub purpose: Purpose,
    /// The markup and destination, written for where the note is now.
    pub result: io::Result<Added>,
}

struct Sent {
    note: String,
    source: PathBuf,
    purpose: Purpose,
    result: io::Result<Added>,
    /// What the drive couldn't confirm, for the window to show.
    warnings: Vec<String>,
    /// Kept in the note's own image folder.
    with_note: bool,
    /// How many of `Imports::moves` had happened when the batch started.
    moves_before: usize,
}

/// Files being added to notes.
#[derive(Default)]
pub struct Imports {
    channel: Option<(Sender<Sent>, Receiver<Sent>)>,
    pending: usize,
    /// Notes, folders and image files moved while files were being added:
    /// (old, new). Each batch follows only the moves made after it started.
    moves: Vec<(String, String)>,
    /// The files (relative to the notes root) that results linked since
    /// the imports running began, with how many results link each. An
    /// identical copy is shared: another note's import may reuse it.
    linked: HashMap<String, usize>,
    /// Unused copies to take back once no running import could reuse them,
    /// with each file's identity when it was given up: a file found there
    /// later that isn't the copy (the note moved it, or another app put
    /// one there) stays.
    discards: Vec<(String, u64)>,
    /// Copies that couldn't be taken back: (file, why).
    discard_failed: Vec<(String, io::Error)>,
}

impl Imports {
    /// Add `files` to the note at `note`, kept as `storage` says.
    // Each argument is a separate part of what to add, where and how.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        ctx: &egui::Context,
        root: PathBuf,
        note: String,
        files: Vec<PathBuf>,
        purpose: Purpose,
        storage: ImageStorage,
        shared_folder: String,
    ) {
        let add = move |store: &NoteStore, note: &str, source: &Path| store.add_image(note, source, storage, &shared_folder);
        self.run(ctx, root, note, files, purpose, storage == ImageStorage::NoteFolder, add);
    }

    /// Add a picture made here (the bytes of a PNG file) as `name`, shown
    /// `width` points wide. Its result says `name` for the source.
    #[allow(clippy::too_many_arguments)]
    pub fn start_made(
        &mut self,
        ctx: &egui::Context,
        root: PathBuf,
        note: String,
        (name, png, width): (&'static str, Vec<u8>, u16),
        purpose: Purpose,
        storage: ImageStorage,
        shared_folder: String,
    ) {
        let add = move |store: &NoteStore, note: &str, _: &Path| store.add_made_image(note, &png, name, width, storage, &shared_folder);
        self.run(ctx, root, note, vec![PathBuf::from(name)], purpose, storage != ImageStorage::SharedFolder, add);
    }

    /// Give each of `files` to `add` on a thread of its own.
    #[allow(clippy::too_many_arguments)]
    fn run(
        &mut self,
        ctx: &egui::Context,
        root: PathBuf,
        note: String,
        files: Vec<PathBuf>,
        purpose: Purpose,
        with_note: bool,
        add: impl Fn(&NoteStore, &str, &Path) -> io::Result<Added> + Send + 'static,
    ) {
        if files.is_empty() {
            return;
        }
        if self.pending == 0 {
            self.linked.clear();
        }
        let sender = self.channel.get_or_insert_with(mpsc::channel).0.clone();
        let tx = sender.clone();
        self.pending += files.len();
        let ctx = ctx.clone();
        let moves_before = self.moves.len();
        let sent = move |note: &str, source, purpose: &Purpose, result| Sent { note: note.to_owned(), source, purpose: purpose.clone(), result, warnings: crate::storage::take_warnings(), with_note, moves_before };
        let (note2, files2, purpose2) = (note.clone(), files.clone(), purpose.clone());
        let job = move || {
            let store = NoteStore::new(root);
            for source in files {
                let result = add(&store, &note, &source);
                if tx.send(sent(&note, source, &purpose, result)).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        };
        if let Err(e) = std::thread::Builder::new().name("magnetite-add-image".into()).spawn(job) {
            // Answer each file here, so none is waited for forever.
            for source in files2 {
                let result = Err(io::Error::other(format!("Magnetite couldn't start copying: {e}")));
                let _ = sender.send(sent(&note2, source, &purpose2, result));
            }
        }
    }

    /// Whether files are still being added.
    pub(crate) fn busy(&self) -> bool {
        self.pending > 0
    }

    /// The note or folder at `old` is now at `new`: results for notes in it
    /// go to the moved note, with links written for where it is now.
    pub fn follow(&mut self, old: &str, new: &str) {
        if self.pending > 0 {
            self.moves.push((old.to_owned(), new.to_owned()));
        }
        // Copies already linked, or given up, went along: they are known
        // where they are now, so a result settled there counts with them.
        let moved: Vec<(String, String)> = self.linked.keys().filter_map(|f| Some((f.clone(), rewrite_rel(old, new, f)?))).collect();
        for (from, to) in moved {
            if let Some(n) = self.linked.remove(&from) {
                *self.linked.entry(to).or_default() += n;
            }
        }
        for (file, _) in &mut self.discards {
            if let Some(moved) = rewrite_rel(old, new, file) {
                *file = moved;
            }
        }
    }

    /// Files finished since the last call. A file whose note moved while
    /// it was added is linked for where the note is now, and a copy kept
    /// with the note goes to the note's current folder (through `store`).
    pub fn take(&mut self, store: &NoteStore) -> Vec<Done> {
        let Some((_, rx)) = &self.channel else { return Vec::new() };
        let mut out = Vec::new();
        while let Ok(sent) = rx.try_recv() {
            self.pending = self.pending.saturating_sub(1);
            sent.warnings.into_iter().for_each(crate::storage::warn);
            let moves = self.moves.get(sent.moves_before..).unwrap_or_default();
            let mut note = sent.note.clone();
            for (old, new) in moves {
                if let Some(moved) = rewrite_rel(old, new, &note) {
                    note = moved;
                }
            }
            let result = sent.result.and_then(|added| store.settle(added, &sent.note, &note, moves, sent.with_note));
            if let Some(file) = result.as_ref().ok().and_then(|added| added.file.clone()) {
                *self.linked.entry(file).or_default() += 1;
            }
            out.push(Done { note, source: sent.source, purpose: sent.purpose, result });
        }
        if self.pending == 0 {
            self.moves.clear();
            self.flush_discards(store);
        }
        out
    }

    /// Take back the copy `added` made for a note that closed before it was
    /// linked: once no running import could still reuse it, and only if no
    /// other result linked it. A file that was already there stays.
    pub fn discard(&mut self, store: &NoteStore, added: &Added) {
        if let Some(part) = &added.staged {
            let _ = std::fs::remove_file(part);
        }
        if let Some(file) = added.file.clone().filter(|_| !added.reused) {
            if let Some(identity) = store.identity_of(&file) {
                self.discards.push((file, identity));
            }
        }
        if self.pending == 0 {
            self.flush_discards(store);
        }
    }

    fn flush_discards(&mut self, store: &NoteStore) {
        for (file, identity) in std::mem::take(&mut self.discards) {
            if self.linked.get(&file).is_some_and(|&n| n > 1) {
                continue;
            }
            if let Err(e) = store.discard_copy(&file, identity) {
                self.discard_failed.push((file, e));
            }
        }
    }

    /// Copies that couldn't be taken back since the last call.
    pub fn discard_errors(&mut self) -> Vec<(String, io::Error)> {
        std::mem::take(&mut self.discard_failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, Instant};

    fn wait(imports: &mut Imports, store: &NoteStore, count: usize) -> Vec<Done> {
        let mut done = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while done.len() < count && Instant::now() < deadline {
            done.extend(imports.take(store));
            std::thread::sleep(Duration::from_millis(5));
        }
        done
    }

    #[test]
    fn files_are_added_in_the_background_in_order_and_follow_moves() {
        let base = std::env::temp_dir().join(format!("magnetite-import-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("notes");
        fs::create_dir_all(root.join("CS")).unwrap();
        fs::write(root.join("CS/Week 1.md"), "").unwrap();
        fs::write(base.join("a.png"), crate::notes::images::test_png(1)).unwrap();
        fs::write(base.join("b.png"), crate::notes::images::test_png(2)).unwrap();
        fs::write(base.join("c.txt"), "text").unwrap();
        let ctx = egui::Context::default();
        let mut store = NoteStore::new(root.clone());
        let mut imports = Imports::default();
        let files = vec![base.join("a.png"), base.join("c.txt"), base.join("b.png")];
        imports.start(&ctx, root.clone(), "CS/Week 1.md".into(), files, Purpose::Insert(None), ImageStorage::NoteFolder, String::new());
        assert!(imports.busy());
        // The note's folder moves deeper while the files are added, before
        // or after each copy lands.
        fs::create_dir_all(root.join("Courses")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while let Err(e) = store.move_to("CS", "Courses") {
            // Windows refuses while a copy in the folder is being written.
            assert!(cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied && Instant::now() < deadline, "{e}");
        }
        imports.follow("CS", "Courses/CS");
        let done = wait(&mut imports, &store, 3);
        assert!(!imports.busy());
        let names: Vec<_> = done.iter().map(|d| d.source.file_name().unwrap().to_owned()).collect();
        assert_eq!(names, ["a.png", "c.txt", "b.png"]);
        assert!(done.iter().all(|d| d.note == "Courses/CS/Week 1.md"));
        // Either way each copy is in the note's folder now, and its link finds it.
        assert_eq!(done[0].result.as_ref().unwrap().markup, "![a](<Week 1.assets/a.png>)");
        assert_eq!(done[2].result.as_ref().unwrap().markup, "![b](<Week 1.assets/b.png>)");
        assert_eq!(done[1].result.as_ref().unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(fs::read(root.join("Courses/CS/Week 1.assets/a.png")).unwrap(), crate::notes::images::test_png(1));
        assert_eq!(fs::read(root.join("Courses/CS/Week 1.assets/b.png")).unwrap(), crate::notes::images::test_png(2));
        assert!(!root.join("CS").exists(), "the old folder isn't made again");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_copy_another_note_also_links_is_never_taken_back() {
        let base = std::env::temp_dir().join(format!("magnetite-import-shared-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("notes");
        fs::create_dir_all(&root).unwrap();
        fs::write(base.join("a.png"), crate::notes::images::test_png(1)).unwrap();
        fs::write(base.join("b.png"), crate::notes::images::test_png(2)).unwrap();
        let ctx = egui::Context::default();
        let store = NoteStore::new(root.clone());
        let mut imports = Imports::default();
        let shared = ImageStorage::SharedFolder;
        // The same picture for two notes: one copy, which both link.
        imports.start(&ctx, root.clone(), "A.md".into(), vec![base.join("a.png")], Purpose::Insert(None), shared, "Media".into());
        imports.start(&ctx, root.clone(), "B.md".into(), vec![base.join("a.png")], Purpose::Insert(None), shared, "Media".into());
        let done = wait(&mut imports, &store, 2);
        let files: Vec<_> = done.iter().map(|d| d.result.as_ref().unwrap().file.clone()).collect();
        assert_eq!(files, [Some("Media/a.png".to_owned()), Some("Media/a.png".to_owned())]);
        // The note whose import made the copy was closed: the other keeps it.
        let made = done.iter().find(|d| d.result.as_ref().is_ok_and(|a| !a.reused)).unwrap();
        imports.discard(&store, made.result.as_ref().unwrap());
        assert!(root.join("Media/a.png").is_file());
        // A copy only a closed note had is taken back.
        imports.start(&ctx, root.clone(), "C.md".into(), vec![base.join("b.png")], Purpose::Insert(None), shared, "Media".into());
        let done = wait(&mut imports, &store, 1);
        imports.discard(&store, done[0].result.as_ref().unwrap());
        assert!(!root.join("Media/b.png").exists() && root.join("Media/a.png").is_file());
        assert!(imports.discard_errors().is_empty());
        // Given up while another import runs, a copy waits; a different
        // file put at its name meanwhile (by a sync app) is never removed.
        imports.start(&ctx, root.clone(), "C.md".into(), vec![base.join("b.png")], Purpose::Insert(None), shared, "Media".into());
        let done = wait(&mut imports, &store, 1);
        fs::write(base.join("c.png"), crate::notes::images::test_png(3)).unwrap();
        imports.start(&ctx, root.clone(), "D.md".into(), vec![base.join("c.png")], Purpose::Insert(None), shared, "Media".into());
        imports.discard(&store, done[0].result.as_ref().unwrap());
        assert!(root.join("Media/b.png").is_file(), "it waits for the running import");
        fs::write(root.join("Media/other.tmp"), "someone else's").unwrap();
        fs::rename(root.join("Media/other.tmp"), root.join("Media/b.png")).unwrap();
        wait(&mut imports, &store, 1);
        assert_eq!(fs::read_to_string(root.join("Media/b.png")).unwrap(), "someone else's");
        assert!(imports.discard_errors().is_empty());
        fs::remove_dir_all(base).unwrap();
    }

    /// One import made a shared copy; another note's import reused it and
    /// linked it first. The folder holding the copy moves, then the note
    /// the copy was made for closes: the copy the other note links stays.
    #[test]
    fn a_shared_copy_moved_with_its_folder_is_still_known_as_linked() {
        let base = std::env::temp_dir().join(format!("magnetite-import-shared-move-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("notes");
        fs::create_dir_all(root.join("Class/Media")).unwrap();
        fs::write(root.join("Class/Media/p.png"), crate::notes::images::test_png(1)).unwrap();
        let mut store = NoteStore::new(root.clone());
        let mut imports = Imports::default();
        let (tx, rx) = mpsc::channel();
        imports.channel = Some((tx.clone(), rx));
        imports.pending = 2;
        let result = |reused| {
            let dest = "Class/Media/p.png".to_owned();
            Ok(Added { markup: format!("![p]({dest})"), file: Some(dest.clone()), dest, alt: "p".into(), reused, staged: None })
        };
        let sent = |note: &str, reused| Sent { note: note.into(), source: base.join("p.png"), purpose: Purpose::Insert(None), result: result(reused), warnings: vec!["Check it".into()], with_note: false, moves_before: 0 };
        tx.send(sent("B.md", true)).unwrap();
        assert_eq!(imports.take(&store).len(), 1);
        assert_eq!(crate::storage::take_warnings(), ["Check it"]);
        store.rename("Class", "Archive").unwrap();
        imports.follow("Class", "Archive");
        tx.send(sent("A.md", false)).unwrap();
        let done = imports.take(&store);
        let made = done[0].result.as_ref().unwrap();
        assert_eq!(made.file.as_deref(), Some("Archive/Media/p.png"));
        imports.discard(&store, made);
        assert!(root.join("Archive/Media/p.png").is_file());
        assert!(imports.discard_errors().is_empty());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_move_applies_only_to_files_added_before_it() {
        let base = std::env::temp_dir().join(format!("magnetite-import-moves-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("notes");
        fs::create_dir_all(&root).unwrap();
        fs::write(base.join("a.png"), crate::notes::images::test_png(1)).unwrap();
        fs::write(base.join("b.png"), crate::notes::images::test_png(2)).unwrap();
        let ctx = egui::Context::default();
        let store = NoteStore::new(root.clone());
        let mut imports = Imports::default();
        let shared = ImageStorage::SharedFolder;
        imports.start(&ctx, root.clone(), "A.md".into(), vec![base.join("a.png")], Purpose::Insert(None), shared, "Attachments".into());
        // A.md becomes B.md; then a new A.md gets a file of its own.
        imports.follow("A.md", "B.md");
        imports.start(&ctx, root.clone(), "A.md".into(), vec![base.join("b.png")], Purpose::Insert(None), shared, "Attachments".into());
        let done = wait(&mut imports, &store, 2);
        // Batches run side by side: find each by its file.
        let note_of = |file: &str| done.iter().find(|d| d.source.ends_with(file)).map(|d| d.note.as_str());
        assert_eq!((note_of("a.png"), note_of("b.png")), (Some("B.md"), Some("A.md")));
        fs::remove_dir_all(base).unwrap();
    }
}
