//! Adding image files to notes off the UI thread: a file may be large, on a
//! slow drive, or still downloading from a cloud folder, and typing must not
//! wait for it. Results come back in the order the files were given.

use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use eframe::egui;

use super::attach::Added;
use super::links;
use super::view::Relink;
use crate::model::ImageStorage;
use crate::notes::store::NoteStore;
use crate::notes::ui::rewrite_rel;

/// What an added image is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// Insert it at the caret.
    Insert,
    /// Point this image of the note at it.
    Relink(Relink),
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
}

/// Files being added to notes.
#[derive(Default)]
pub struct Imports {
    channel: Option<(Sender<Sent>, Receiver<Sent>)>,
    pending: usize,
    /// Notes and folders moved while files were being added: (old, new).
    moves: Vec<(String, String)>,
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
        if files.is_empty() {
            return;
        }
        let sender = self.channel.get_or_insert_with(mpsc::channel).0.clone();
        let tx = sender.clone();
        self.pending += files.len();
        let ctx = ctx.clone();
        let (note2, files2, purpose2) = (note.clone(), files.clone(), purpose.clone());
        let job = move || {
            let store = NoteStore::new(root);
            for source in files {
                let result = store.add_image(&note, &source, storage, &shared_folder);
                let sent = Sent { note: note.clone(), source, purpose: purpose.clone(), result };
                if tx.send(sent).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        };
        if let Err(e) = std::thread::Builder::new().name("magnetite-add-image".into()).spawn(job) {
            // Answer each file here, so none is waited for forever.
            for source in files2 {
                let result = Err(io::Error::other(format!("Magnetite couldn't start copying: {e}")));
                let _ = sender.send(Sent { note: note2.clone(), source, purpose: purpose2.clone(), result });
            }
        }
    }

    /// Whether files are still being added.
    #[cfg(test)]
    pub(crate) fn busy(&self) -> bool {
        self.pending > 0
    }

    /// The note or folder at `old` is now at `new`: results for notes in it
    /// go to the moved note, with links written for where it is now.
    pub fn follow(&mut self, old: &str, new: &str) {
        if self.pending > 0 {
            self.moves.push((old.to_owned(), new.to_owned()));
        }
    }

    /// Files finished since the last call.
    pub fn take(&mut self) -> Vec<Done> {
        let Some((_, rx)) = &self.channel else { return Vec::new() };
        let mut out = Vec::new();
        while let Ok(sent) = rx.try_recv() {
            self.pending = self.pending.saturating_sub(1);
            let mut note = sent.note.clone();
            for (old, new) in &self.moves {
                if let Some(moved) = rewrite_rel(old, new, &note) {
                    note = moved;
                }
            }
            let result = sent.result.map(|added| written_for(added, &sent.note, &note));
            out.push(Done { note, source: sent.source, purpose: sent.purpose, result });
        }
        if self.pending == 0 {
            self.moves.clear();
        }
        out
    }
}

/// `added`, written for the note at `from`, rewritten for the note now at `to`.
fn written_for(added: Added, from: &str, to: &str) -> Added {
    if from == to {
        return added;
    }
    let mut moved = vec![(from.to_owned(), to.to_owned())];
    if let (Some(a), Some(b)) = (links::assets_rel(from), links::assets_rel(to)) {
        moved.push((a, b));
    }
    let edits = links::rewrite(&added.markup, &links::Move { from, to, moved: &moved });
    if edits.is_empty() {
        return added;
    }
    let markup = links::apply(&added.markup, &edits);
    let dest = crate::notes::markdown::images(&markup).first().map_or_else(|| added.dest.clone(), |r| markup[r.dest.clone()].to_owned());
    Added { markup, dest, reused: added.reused }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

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
        let mut imports = Imports::default();
        let files = vec![base.join("a.png"), base.join("c.txt"), base.join("b.png")];
        imports.start(&ctx, root.clone(), "CS/Week 1.md".into(), files, Purpose::Insert, ImageStorage::NoteFolder, String::new());
        assert!(imports.busy());
        // The note moves deeper while the files are added.
        imports.follow("CS", "Courses/CS");
        let mut done = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while done.len() < 3 && std::time::Instant::now() < deadline {
            done.extend(imports.take());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!imports.busy());
        let names: Vec<_> = done.iter().map(|d| d.source.file_name().unwrap().to_owned()).collect();
        assert_eq!(names, ["a.png", "c.txt", "b.png"]);
        assert!(done.iter().all(|d| d.note == "Courses/CS/Week 1.md"));
        // Links written for the old place still say the same relative thing
        // (the image folder moves with the note).
        assert_eq!(done[0].result.as_ref().unwrap().markup, "![a](<Week 1.assets/a.png>)");
        assert_eq!(done[1].result.as_ref().unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert!(root.join("CS/Week 1.assets/b.png").is_file());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn links_to_shared_folders_follow_a_note_that_moved_deeper() {
        let added = Added { markup: "![x](../Attachments/x.png)".into(), dest: "../Attachments/x.png".into(), reused: false };
        let moved = written_for(added, "CS/N.md", "CS/Deep/N.md");
        assert_eq!(moved.markup, "![x](../../Attachments/x.png)");
        assert_eq!(moved.dest, "../../Attachments/x.png");
    }
}
