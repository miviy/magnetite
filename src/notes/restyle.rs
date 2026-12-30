//! Rename everything: give every note and folder the file name that the
//! chosen style makes from its title (see `names`), or its normal name again.
//!
//! It runs with the app closed on the folder (`shell`), after a backup, and
//! survives being cut off at any point. First the whole plan is worked out
//! and saved as `Settings/renaming.json`: every rename, and every link to
//! change with it. Then the files are renamed, the links changed, and
//! what Magnetite keeps by path (order, pins, tasks' notes) follows. Each step
//! can be told done from not done, so [`finish`] can go through all of them
//! again on the next launch. The plan is deleted last.
//!
//! If a file can't be renamed, those that were get their old names back, and
//! nothing has changed: links are only touched once every file has its name.
//!
//! No new name is one that anything in the same folder has or had. So the order
//! of the renames doesn't matter, and an old path never means a new item.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::history::{history_rel, HISTORY_DIR};
use super::images::links::{self as images, assets_rel, Edit, ASSETS_SUFFIX};
use super::links::{fix_edits, LinkIndex, Names};
use super::names::{FileNames, NoteTitles};
use super::store::{file_identity, hash_str, parent_rel, NoteStore};
use super::{equivalent_name, path_key, same_spelling};
use crate::model::TaskStore;
use crate::storage::{self, Layout, Storage};
use crate::trash::Bin;

/// Largest saved plan read.
const MAX_PLAN: u64 = 512 * 1024 * 1024;

/// A rename: what was at this path gets another name in its folder. The path
/// is the one it had before anything was renamed.
type Rename = (String, String);

/// The links to change in one note.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct NoteEdit {
    /// Its path once everything is renamed.
    rel: String,
    /// Its text before and after, as `hash_str`.
    before: u64,
    after: u64,
    /// Bytes to replace, in order, and what with.
    edits: Vec<(usize, usize, String)>,
}

/// `renaming.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Plan {
    /// The style everything gets.
    to: FileNames,
    /// A file couldn't be renamed: the names go back to what they were.
    undo: bool,
    /// Every file has its new name. From here on there is only forward: the
    /// links may be changed already.
    #[serde(default)]
    renamed: bool,
    /// What is deepest comes first.
    renames: Vec<Rename>,
    titles: NoteTitles,
    edits: Vec<NoteEdit>,
}

/// What Settings asks the window to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub to: FileNames,
    /// Rename the notes and folders. Otherwise only `own`.
    pub files: bool,
    /// How to spell Magnetite's own folders, if that changes.
    pub own: Option<Layout>,
    /// Make a backup first.
    pub backup: bool,
}

/// Why nothing was renamed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// Stopped before it began.
    Stopped,
    /// Every file is as it was.
    Unchanged(String),
    /// Part of it is done. The folder mustn't be used until [`finish`] has
    /// done the rest.
    Unfinished(String),
}

/// How it went.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Renamed {
    /// Notes and folders with another name.
    pub files: usize,
    /// Notes whose links couldn't be changed.
    pub unlinked: usize,
    /// Notes with earlier versions whose pictures couldn't be followed.
    pub versions: usize,
    /// Magnetite's own folders have other names.
    pub own: bool,
    /// Why something else kept its name.
    pub kept: Option<String>,
}

impl Renamed {
    /// Whether everything that belongs to it could be done.
    pub(crate) fn whole(&self) -> bool {
        self.unlinked + self.versions == 0 && self.kept.is_none()
    }

    pub(crate) fn message(&self) -> String {
        let done = match self.files {
            0 if self.own => "Renamed Magnetite's own folders.".to_owned(),
            0 => "Every file already had the right name.".to_owned(),
            n if self.own => format!("Renamed {n} of your files and folders, and Magnetite's own folders."),
            1 => "Renamed 1 file or folder.".to_owned(),
            n => format!("Renamed {n} files and folders."),
        };
        let done = match &self.kept {
            Some(why) => format!("{done} {why}"),
            None => done,
        };
        let done = match self.unlinked {
            0 => done,
            1 => format!("{done} The links in 1 note couldn't all be updated."),
            n => format!("{done} The links in {n} notes couldn't all be updated."),
        };
        match self.versions {
            0 => done,
            1 => format!("{done} Earlier versions of 1 note may not find their pictures."),
            n => format!("{done} Earlier versions of {n} notes may not find their pictures."),
        }
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_owned() } else { format!("{dir}/{name}") }
}

fn leaf(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

fn key(rel: &str) -> String {
    path_key(rel).into_owned()
}

/// Names that a disk may take for the same one are the same here.
fn fold(name: &str) -> String {
    super::store::display_name(&name.to_lowercase()).into_owned()
}

/// Where everything is once renamed.
struct Moves(HashMap<String, String>);

impl Moves {
    fn new(renames: &[Rename]) -> Self {
        Self(renames.iter().map(|(rel, name)| (key(rel), name.clone())).collect())
    }

    /// `path`, by the names its folders and itself have now.
    fn map(&self, path: &str) -> String {
        let mut out = String::with_capacity(path.len());
        for end in path.match_indices('/').map(|(i, _)| i).chain([path.len()]) {
            if !out.is_empty() {
                out.push('/');
            }
            let old = &path[..end];
            out.push_str(self.0.get(path_key(old).as_ref()).map_or_else(|| leaf(old), String::as_str));
        }
        out
    }

    fn moved(&self, path: &str) -> Option<String> {
        Some(self.map(path)).filter(|to| to != path)
    }

    /// The way back: from where things are to where they were.
    fn back(&self, renames: &[Rename]) -> Self {
        Self(renames.iter().map(|(rel, _)| (key(&self.map(rel)), leaf(rel).to_owned())).collect())
    }
}

/// Every name in a folder, folded, with how many have it.
fn names_in(notes: &NoteStore, dir: &str) -> io::Result<HashMap<String, usize>> {
    let mut names = HashMap::new();
    let entries = match fs::read_dir(notes.abs(dir)?) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(names),
        entries => entries?,
    };
    for entry in entries {
        *names.entry(fold(&entry?.file_name().to_string_lossy())).or_default() += 1;
    }
    Ok(names)
}

/// Whether the notes folder is a link: what it leads to isn't the Magnetite
/// folder's, so nothing there is renamed.
fn linked(notes: &NoteStore) -> io::Result<bool> {
    match fs::symlink_metadata(&notes.root) {
        Ok(meta) => Ok(meta.is_symlink()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Fail if the tree in `notes` may miss something: listing it passes over
/// what can't be read.
fn all_read(notes: &NoteStore) -> io::Result<()> {
    for dir in [""].into_iter().chain(notes.entries.iter().filter(|e| e.is_dir).map(|e| e.rel.as_str())) {
        let entries = match fs::read_dir(notes.abs(dir)?) {
            Err(e) if dir.is_empty() && e.kind() == io::ErrorKind::NotFound => return Ok(()),
            entries => entries?,
        };
        for entry in entries {
            entry?.file_type()?;
        }
    }
    Ok(())
}

/// The renames that give every note and folder in `notes` its name in the
/// style `to`, with what belongs to a note beside it (its images, its earlier
/// versions). Only names are looked at.
fn renames(notes: &NoteStore, to: &FileNames) -> io::Result<Vec<Rename>> {
    if linked(notes)? {
        return Err(io::Error::other("the notes folder is a link to another folder, and Magnetite doesn't rename files there"));
    }
    let mut out: Vec<Rename> = Vec::new();
    let mut taken: HashMap<String, HashMap<String, usize>> = HashMap::new();
    for e in &notes.entries {
        // A note's images follow the note.
        if e.is_dir && e.rel.ends_with(ASSETS_SUFFIX) {
            continue;
        }
        let parent = parent_rel(&e.rel);
        let ext = (!e.is_dir).then(|| super::format::ext_of(&e.rel)).flatten();
        if !e.is_dir && ext.is_none() {
            continue;
        }
        let naming = to.for_ext(ext);
        // Named as typed, one that isn't called anything else is right as it is.
        if !naming.formats(e.is_dir) && notes.titles.get(&e.rel).is_none() {
            continue;
        }
        let Some(base) = naming.name(&e.name, e.is_dir) else { continue };
        let own = leaf(&e.rel);
        let target = |i: usize| {
            let name = naming.numbered(&base, i, e.is_dir);
            ext.map_or(name.clone(), |ext| format!("{name}.{ext}"))
        };
        // What goes along, if it is there, and where its new name must be free.
        let there = |rel: Option<String>| rel.filter(|r| notes.abs(r).is_ok_and(|p| p.is_dir()));
        let along: Vec<String> = if e.is_dir { Vec::new() } else { [assets_rel(&e.rel), history_rel(&e.rel)].into_iter().filter_map(there).collect() };
        for i in 1..=10_000 {
            let name = target(i);
            if same_spelling(&name, own) {
                break;
            }
            let new = join(parent, &name);
            let beside = if e.is_dir { [None, None] } else { [assets_rel(&new), history_rel(&new)] };
            let mut wanted = vec![(e.rel.as_str(), new.clone())];
            for rel in beside.into_iter().flatten() {
                // Free even when nothing goes there: it would become this note's.
                let from = along.iter().find(|a| parent_rel(a) == parent_rel(&rel));
                wanted.push((from.map_or("", String::as_str), rel));
            }
            let mut free = true;
            for (from, to) in &wanted {
                let dir = parent_rel(to);
                if !taken.contains_key(dir) {
                    taken.insert(dir.to_owned(), names_in(notes, dir)?);
                }
                let is = fold(leaf(to));
                let mine = usize::from(!from.is_empty() && fold(leaf(from)) == is);
                free &= taken[dir].get(&is).copied().unwrap_or(0) <= mine;
            }
            if !free {
                continue;
            }
            for (from, to) in wanted {
                if let Some(names) = taken.get_mut(parent_rel(&to)) {
                    names.entry(fold(leaf(&to))).or_insert(1);
                }
                if !from.is_empty() && !same_spelling(leaf(from), leaf(&to)) {
                    out.push((from.to_owned(), leaf(&to).to_owned()));
                }
            }
            break;
        }
    }
    out.sort_by_key(|(rel, _)| std::cmp::Reverse(rel.matches('/').count()));
    Ok(out)
}

/// What Settings shows before anything is renamed: how many notes and folders
/// get another name in the style `to`, and some of them, before and after.
pub(crate) fn preview(notes: &NoteStore, to: &FileNames, most: usize) -> io::Result<(usize, Vec<(String, String)>)> {
    let renames = renames(notes, to)?;
    let moves = Moves::new(&renames);
    let changed: Vec<&super::store::NoteEntry> = notes.entries.iter().filter(|e| moves.0.contains_key(path_key(&e.rel).as_ref())).collect();
    let some = changed.iter().take(most).map(|e| (e.rel.clone(), moves.map(&e.rel))).collect();
    Ok((changed.len(), some))
}

/// The notes of a folder that no app has open, and what is needed with them.
fn open(storage: &Storage) -> Result<(NoteStore, TaskStore), String> {
    let bad = |what: &str, why: Option<String>| why.map_or(Ok(()), |e| Err(format!("Couldn't read {what}: {e}")));
    let (settings, why) = storage.load_settings();
    bad("the settings", why)?;
    let (tasks, why) = storage.load_tasks();
    bad("the tasks", why)?;
    let mut notes = NoteStore::new(storage.notes_root());
    let (order, why) = storage.peek_note_order();
    bad("the order of your notes", why)?;
    let (titles, why) = storage.peek_note_titles();
    bad("the titles of your notes", why)?;
    notes.image_folder = settings.image_folder;
    notes.markdown_in_text = settings.markdown_in_text;
    notes.order = order;
    notes.titles = titles;
    notes.naming = settings.file_names;
    notes.scan();
    Ok((notes, tasks))
}

/// Old names of notes, where the notes are now. A name that a note has again
/// isn't an old one.
fn aliases_now(aliases: &BTreeMap<String, String>, moves: &Moves, there: &HashSet<String>) -> BTreeMap<String, String> {
    let now = aliases.iter().map(|(old, to)| (key(&moves.map(old)), moves.map(to)));
    now.filter(|(old, _)| !there.contains(old)).collect()
}

fn paths(notes: &NoteStore) -> HashSet<String> {
    notes.entries.iter().map(|e| key(&e.rel)).collect()
}

/// Everything there is to do. Nothing is changed.
fn plan(notes: &NoteStore, tasks: &TaskStore, to: FileNames) -> Result<Plan, String> {
    let renames = all_read(notes).and_then(|()| renames(notes, &to)).map_err(|e| format!("Couldn't look through your notes: {e}"))?;
    let moves = Moves::new(&renames);
    let mut titles = notes.titles.clone();
    titles.remap(|p| moves.map(p));
    let mut after = notes.entries.clone();
    for e in &mut after {
        let notebook = moves.map(e.notebook()).len();
        let rel = moves.map(&e.rel);
        notes.check_length(&e.rel, &rel).map_err(|_| {
            format!("\u{201c}{}\u{201d} would get a path too long for your computer to open. Shorten the names of the folders it is in first.", e.name)
        })?;
        e.rel = rel;
        e.notebook_len = if e.notebook_len == 0 { 0 } else { notebook };
        titles.set(&e.rel, &e.name, e.is_dir);
    }
    let there = after.iter().map(|e| key(&e.rel)).collect();
    let mut index = LinkIndex::default();
    index.refresh(notes, &tasks.note_aliases, []);
    let names = Names::new(&after, &aliases_now(&tasks.note_aliases, &moves, &there));
    let changed: HashMap<String, String> =
        notes.entries.iter().zip(&after).filter(|(was, is)| was.rel != is.rel).map(|(was, is)| (was.rel.clone(), is.rel.clone())).collect();
    let fixes = index.plan_all(&names, &changed).fixes;
    let mut edits = Vec::new();
    for (was, is) in notes.entries.iter().zip(&after).filter(|(e, _)| !e.is_dir) {
        let fixes = fixes.get(&is.rel);
        let pictures = notes.holds_image_links(&was.rel);
        if fixes.is_none() && !pictures {
            continue;
        }
        let text = match fs::read(notes.abs(&was.rel).map_err(|e| e.to_string())?).map(String::from_utf8) {
            Ok(Ok(text)) => text,
            // Not text, so not rewritten.
            Ok(Err(_)) => continue,
            Err(e) => return Err(format!("Couldn't read \u{201c}{}\u{201d}: {e}", was.name)),
        };
        let mut found = fixes.map(|f| fix_edits(&text, f)).unwrap_or_default();
        if pictures {
            found.extend(images::rewrite_as(&text, &was.rel, &is.rel, &|p| moves.moved(p)));
        }
        found.sort_by_key(|e| e.range.start);
        let mut at = 0;
        found.retain(|e| {
            let apart = e.range.start >= at;
            if apart {
                at = e.range.end;
            }
            apart
        });
        let new = images::apply(&text, &found);
        if new != text {
            let edited = found.into_iter().map(|e| (e.range.start, e.range.end, e.text)).collect();
            edits.push(NoteEdit { rel: is.rel.clone(), before: hash_str(&text), after: hash_str(&new), edits: edited });
        }
    }
    Ok(Plan { to, undo: false, renamed: false, renames, titles, edits })
}

/// Rename everything in the Magnetite folder `root`, which no app has open but
/// whose lock is held. `ready` is called once there is a plan, before the
/// first change: it makes the backup, and says whether to go on.
pub(crate) fn run(root: &Path, to: FileNames, ready: impl FnOnce() -> Result<(), Failure>) -> Result<Renamed, Failure> {
    let storage = Storage::new(root.to_path_buf());
    let plan = open(&storage).and_then(|(notes, tasks)| plan(&notes, &tasks, to)).map_err(Failure::Unchanged)?;
    ready()?;
    if let Err(e) = drop_stale(&storage, &plan.renames).and_then(|()| save(&storage, &plan)) {
        let _ = done(&storage);
        return Err(Failure::Unchanged(format!("Couldn't write in the Magnetite folder, so nothing was renamed: {e}")));
    }
    carry_out(&storage, plan)
}

/// Forget the order and marks left for items that are gone from the paths that
/// others are about to get. It is done before anything has moved: later, a
/// path no longer says which item it is about.
fn drop_stale(storage: &Storage, renames: &[Rename]) -> io::Result<()> {
    let soon: HashSet<String> = renames.iter().map(|(rel, name)| (rel, join(parent_rel(rel), name))).filter(|(rel, to)| key(rel) != key(to)).map(|(_, to)| key(&to)).collect();
    let gone = |path: &str| path.match_indices('/').map(|(i, _)| i).chain([path.len()]).any(|end| soon.contains(path_key(&path[..end]).as_ref()));
    let (mut order, _) = storage.peek_note_order();
    order.drop_items(gone);
    storage.save_note_order(&mut order)?;
    let (mut marks, _) = storage.peek_note_marks();
    marks.retain(|p| !gone(p));
    storage.save_note_marks(&mut marks)
}

fn save(storage: &Storage, plan: &Plan) -> io::Result<()> {
    storage::atomic_write(&storage.renaming_path(), &serde_json::to_vec(plan).map_err(io::Error::other)?)
}

/// Whether a renaming in the Magnetite folder `root` was cut off.
pub(crate) fn unfinished(root: &Path) -> bool {
    fs::symlink_metadata(Storage::new(root.to_path_buf()).renaming_path()).is_ok()
}

/// Finish a renaming that was cut off. Called with the folder's lock held,
/// after interrupted saves are finished and before anything is read. Returns
/// what to tell the person and whether all is well. An error means that the
/// folder can't be used yet.
pub(crate) fn finish(root: &Path) -> Result<Option<(bool, String)>, String> {
    let storage = Storage::new(root.to_path_buf());
    let path = storage.renaming_path();
    let plan = match read(&path) {
        // One made here never is for a linked folder.
        Ok(_) if linked(&NoteStore::new(storage.notes_root())).map_err(|e| format!("Renaming your files was interrupted, and Magnetite can't look at the notes folder: {e}"))? => {
            let aside = path.with_extension("json.unreadable");
            fs::rename(&path, aside).map_err(|e| format!("Magnetite couldn't set aside an unfinished renaming ({e})."))?;
            let text = "The notes folder is a link to another folder, so Magnetite didn't go on with an unfinished renaming there. Some files may have their new names and others their old ones.";
            return Ok(Some((false, text.into())));
        }
        Ok(plan) => plan,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            let aside = path.with_extension("json.unreadable");
            fs::rename(&path, aside).map_err(|e| format!("Magnetite couldn't read how far renaming your files was ({e})."))?;
            let text = "Renaming your files was interrupted, and Magnetite couldn't read how far it was. Some files may have their new names and others their old ones. The backup made just before is in your backups folder.";
            return Ok(Some((false, text.into())));
        }
        Err(e) => return Err(format!("Renaming your files was interrupted, and Magnetite couldn't read how far it was: {e}")),
    };
    let undo = plan.undo;
    let back = "Renaming your files was interrupted, so they have the names they had before.";
    match carry_out(&storage, plan) {
        Ok(_) if undo => Ok(Some((true, back.into()))),
        Ok(done) => Ok(Some((done.whole(), format!("Finished an interrupted renaming. {}", done.message())))),
        Err(Failure::Unchanged(why)) => Ok(Some((false, why))),
        Err(Failure::Stopped) => Ok(None),
        Err(Failure::Unfinished(why)) => Err(why),
    }
}

fn read(path: &Path) -> io::Result<Plan> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() > MAX_PLAN {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let plan: Plan = serde_json::from_slice(&fs::read(path)?).map_err(|_| io::ErrorKind::InvalidData)?;
    // Only names in the notes folder, whatever the file says.
    let plain = |n: &str| !n.is_empty() && n != "." && n != ".." && !n.contains(['/', '\\', '\0']) && (!cfg!(windows) || !n.contains(':'));
    let fine = plan.renames.iter().all(|(rel, name)| plain(name) && rel.split('/').all(plain));
    if fine { Ok(plan) } else { Err(io::ErrorKind::InvalidData.into()) }
}

/// Go through the plan, wherever it stopped.
fn carry_out(storage: &Storage, mut plan: Plan) -> Result<Renamed, Failure> {
    let mut notes = NoteStore::new(storage.notes_root());
    let mut why = String::new();
    if !plan.undo && !plan.renamed {
        if let Err(e) = rename_all(&notes, &plan.renames, false) {
            why = format!("Couldn't rename {e}. ");
            plan.undo = true;
            // Not saved: the next launch tries to go on instead, which is as good.
            let _ = save(storage, &plan);
        }
    }
    if plan.undo {
        let undone = rename_all(&notes, &plan.renames, true).and_then(|()| done(storage).map_err(|e| e.to_string()));
        return match undone {
            Ok(()) if why.is_empty() => Ok(Renamed::default()),
            Ok(()) => Err(Failure::Unchanged(format!("{why}Every file has the name it had before."))),
            Err(e) => Err(Failure::Unfinished(format!(
                "{why}Some files have their new names and others their old ones, and Magnetite couldn't put this one back: {e}. Close other apps that use your notes, then try again. Nothing is lost."
            ))),
        };
    }
    let later = |e: io::Error| Failure::Unfinished(format!("Your files have their new names, but Magnetite couldn't save the rest: {e}. Try again to go on. Nothing is lost."));
    if !plan.renamed {
        plan.renamed = true;
        save(storage, &plan).map_err(later)?;
    }
    let (mut settings, unread) = storage.load_settings();
    notes.markdown_in_text = settings.markdown_in_text;
    let moves = Moves::new(&plan.renames);
    let mut unlinked = 0;
    for edit in &plan.edits {
        // The others can still be done.
        unlinked += usize::from(!rewrite(&mut notes, edit).unwrap_or(false));
        #[cfg(test)]
        tests::interrupt().map_err(later)?;
    }
    // Pictures in earlier versions too, so that one restored finds them.
    notes.scan();
    let mut versions = 0;
    let back = moves.back(&plan.renames);
    for e in notes.entries.iter().filter(|e| !e.is_dir && notes.holds_image_links(&e.rel)) {
        let was = back.map(&e.rel);
        let failed = notes.rewrite_versions(&e.rel, |text| images::rewrite_as(text, &was, &e.rel, &|p| moves.moved(p)));
        versions += usize::from(failed > 0);
    }
    let mut titles = plan.titles.clone();
    titles.dirty = true;
    storage.save_note_titles(&mut titles).map_err(later)?;
    let (mut order, _) = storage.peek_note_order();
    order.remap(|p| moves.map(p));
    storage.save_note_order(&mut order).map_err(later)?;
    let (mut marks, _) = storage.peek_note_marks();
    marks.remap(|p| moves.map(p));
    storage.save_note_marks(&mut marks).map_err(later)?;
    #[cfg(test)]
    tests::interrupt().map_err(later)?;
    // What can't be read was set aside, as it is on any launch: the app
    // starts it afresh, and there is nothing to follow.
    if unread.is_none() {
        settings.file_names = plan.to;
        settings.image_folder = moves.map(&settings.image_folder);
        settings.command_bar.notes_moved(|p| moves.map(p));
        if let Some(resume) = &mut settings.resume {
            resume.notes_moved(&|p| moves.map(p));
        }
        storage.save_settings(&settings).map_err(later)?;
    }
    let (mut tasks, unread) = storage.load_tasks();
    if unread.is_none() {
        tasks_follow(&mut tasks, &plan, &moves, &paths(&notes));
        storage.save_tasks(&mut tasks).map_err(later)?;
    }
    // Deleted tasks keep their link to a note. A failure costs only that.
    let _ = storage.edit_trash(Bin::Tasks, |record| record.item.tasks_mut().iter_mut().fold(false, |any, t| follow(&mut t.note, &moves) || any));
    #[cfg(test)]
    tests::interrupt().map_err(later)?;
    done(storage).map_err(later)?;
    let beside = |rel: &str| rel.ends_with(ASSETS_SUFFIX) || rel.split('/').any(|p| p == HISTORY_DIR);
    Ok(Renamed { files: plan.renames.iter().filter(|(rel, _)| !beside(rel)).count(), unlinked, versions, ..Default::default() })
}

fn follow(note: &mut Option<String>, moves: &Moves) -> bool {
    let moved = note.as_deref().and_then(|n| moves.moved(n));
    moved.is_some_and(|to| note.replace(to).is_some())
}

/// What the tasks file keeps by path.
fn tasks_follow(tasks: &mut TaskStore, plan: &Plan, moves: &Moves, there: &HashSet<String>) {
    for t in &mut tasks.tasks {
        follow(&mut t.note, moves);
    }
    let now = |p: String| key(&moves.map(&p));
    tasks.note_created = std::mem::take(&mut tasks.note_created).into_iter().map(|(p, day)| (now(p), day)).collect();
    tasks.auto_note_names = std::mem::take(&mut tasks.auto_note_names).into_iter().map(|(p, name)| (now(p), name)).collect();
    // A note named by its first line is known by its text.
    for edit in &plan.edits {
        if let Some(name) = tasks.auto_note_names.get_mut(path_key(&edit.rel).as_ref()).filter(|n| n.hash == Some(edit.before)) {
            name.hash = Some(edit.after);
        }
    }
    tasks.note_aliases = aliases_now(&tasks.note_aliases, moves, there);
    tasks.dirty = true;
}

fn done(storage: &Storage) -> io::Result<()> {
    let path = storage.renaming_path();
    match fs::remove_file(&path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let _ = path.parent().map(storage::sync_dir);
    Ok(())
}

/// Change the links in a note. `false`: it isn't the text the plan was made for.
fn rewrite(notes: &mut NoteStore, edit: &NoteEdit) -> io::Result<bool> {
    let mut known = false;
    notes.rewrite_unversioned(&edit.rel, |text| {
        let hash = hash_str(text);
        known = hash == edit.before || hash == edit.after;
        if hash != edit.before {
            return None;
        }
        let edits: Vec<Edit> = edit.edits.iter().map(|(from, to, new)| Edit { range: *from..*to, text: new.clone() }).collect();
        // As planned, or not at all.
        let fits = edits.iter().all(|e| e.range.start <= e.range.end && text.get(e.range.clone()).is_some()) && edits.windows(2).all(|w| w[0].range.end <= w[1].range.start);
        let new = fits.then(|| images::apply(text, &edits)).filter(|new| hash_str(new) == edit.after);
        known = new.is_some();
        new
    })?;
    Ok(known)
}

/// The place of what was in folder `dir` before anything was renamed, as far as
/// the renames have come.
fn folder_at(notes: &NoteStore, moves: &Moves, dir: &str) -> io::Result<Option<PathBuf>> {
    let mut at = notes.root.clone();
    for end in dir.match_indices('/').map(|(i, _)| i).chain((!dir.is_empty()).then_some(dir.len())) {
        let old = &dir[..end];
        let new = moves.0.get(path_key(old).as_ref());
        let there = [Some(leaf(old)), new.map(String::as_str)].into_iter().flatten().map(|n| at.join(n)).find_map(|p| match fs::symlink_metadata(&p) {
            Ok(meta) if meta.is_dir() => Some(Ok(p)),
            Ok(_) => None,
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => Some(Err(e)),
        });
        match there.transpose()? {
            Some(path) => at = path,
            None => return Ok(None),
        }
    }
    Ok(Some(at))
}

/// Give every file its new name, or with `undo` its old one. One that has it
/// already is left alone, and so is one that is gone. An error starts with the
/// name it is about.
fn rename_all(notes: &NoteStore, renames: &[Rename], undo: bool) -> Result<(), String> {
    let moves = Moves::new(renames);
    let step = |(rel, name): &Rename| -> io::Result<()> {
        let Some(dir) = folder_at(notes, &moves, parent_rel(rel))? else { return Ok(()) };
        let (from, to) = if undo { (name.as_str(), leaf(rel)) } else { (leaf(rel), name.as_str()) };
        #[cfg(test)]
        tests::interrupt()?;
        rename_one(&dir, from, to, undo)
    };
    let step = |r: &Rename| step(r).map_err(|e| format!("\u{201c}{}\u{201d}: {e}", leaf(&r.0)));
    let result = if undo {
        // Folders before what is in them. Everything that can go back does.
        renames.iter().rev().map(step).fold(Ok(()), Result::and)
    } else {
        renames.iter().try_for_each(step)
    };
    // On the drive before the plan goes, wherever the folders are by now.
    let folders: HashSet<&str> = renames.iter().map(|(rel, _)| parent_rel(rel)).collect();
    for dir in folders {
        if let Ok(Some(dir)) = folder_at(notes, &moves, dir) {
            let _ = storage::sync_dir(&dir);
        }
    }
    result
}

/// Rename `from` in `dir` to `to`, never over something else. Nothing to do is
/// fine: it was done before, or the file is gone. With `undo`, so is another
/// file that has the name: links still lead there, as they did before.
fn rename_one(dir: &Path, from: &str, to: &str, undo: bool) -> io::Result<()> {
    let (src, dst) = (dir.join(from), dir.join(to));
    let meta = |p: &Path| match fs::symlink_metadata(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        meta => meta.map(Some),
    };
    let Some(was) = meta(&src)? else { return Ok(()) };
    let Some(is) = meta(&dst)? else { return storage::rename_exclusive(&src, &dst) };
    if !equivalent_name(from, to) || file_identity(&was) != file_identity(&is) {
        // Both are there: another app made one meanwhile. Neither is lost,
        // but links would lead to the wrong one.
        return if undo { Ok(()) } else { Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("another app made \u{201c}{to}\u{201d} in the meantime"))) };
    }
    // One file answers to both, on a disk that ignores case: which is it?
    for entry in fs::read_dir(dir)? {
        if same_spelling(&entry?.file_name().to_string_lossy(), to) {
            return Ok(());
        }
    }
    fs::rename(&src, &dst)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::names::{Letters, Spaces};
    use crate::notes::order::FolderKind;
    use crate::model::{At, AutoName, Settings};
    use std::cell::Cell;

    thread_local! {
        /// Steps left before one fails, and whether all that follow do too
        /// (the program was cut off) or that one alone.
        static STEPS: Cell<Option<(usize, bool)>> = const { Cell::new(None) };
    }

    pub(super) fn interrupt() -> io::Result<()> {
        match STEPS.get() {
            None => Ok(()),
            Some((0, for_good)) => {
                STEPS.set(for_good.then_some((0, true)));
                Err(io::Error::other("cut off"))
            }
            Some((n, for_good)) => {
                STEPS.set(Some((n - 1, for_good)));
                Ok(())
            }
        }
    }

    const UNDER: FileNames = FileNames { letters: Letters::Lowercase, spaces: Spaces::Underscore, notes: true, folders: true, own: true };

    /// A Magnetite folder with everything that is kept by path.
    fn made(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("magnetite-restyle-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let storage = Storage::new(root.clone());
        storage.ensure_dirs().unwrap();
        for (rel, text) in [
            ("Inbox.md", "[[Week 1 Intro]] [[CS 101/Lectures/Week 1 Intro|that]] [md](CS%20101/Lectures/Week%201%20Intro.md#Top) [[CS 101/]]\n![p](CS%20101/Lectures/Week%201%20Intro.assets/My%20Pic.png)\n| a |\n|---|\n| [[Week 1 Intro]] |\n"),
            ("CS 101/Lectures/Week 1 Intro.md", "# Top\n![p](Week%201%20Intro.assets/My%20Pic.png) [[Inbox]] [[Data File]] ![s](../../Shared%20Pics/A%20b.png)\n"),
            ("CS 101/Lectures/week_1_intro.md", "mine [[Week 1 Intro]] and [[week_1_intro]]\n"),
            ("CS 101/Lectures/Plain Text.txt", "[[Week 1 Intro]] stays\n"),
            ("CS 101/Data File.json", "{}\n"),
            ("CS 101/Reading List.md", "[[Lectures/Week 1 Intro#Top]] [[Math Notes/Reading List]]\n"),
            ("Math Notes/Reading List.md", "[[Reading List]] [[../CS 101/Reading List]]\n"),
            ("Math Notes/ALL CAPS.md", "caps\n"),
        ] {
            let path = storage.notes_root().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let write = |rel: &str, text: &str| {
            let path = storage.notes_root().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write("CS 101/Lectures/Week 1 Intro.assets/My Pic.png", "picture");
        write("Shared Pics/A b.png", "shared");
        write("CS 101/Lectures/My Report.pdf", "pdf");
        write("CS 101/Lectures/.history/Week 1 Intro/2026-12-01 10-00-00.md", "old ![p](Week%201%20Intro.assets/My%20Pic.png) ![s](../../Shared%20Pics/A%20b.png)\n");
        // Left by a note deleted long ago.
        write("Math Notes/.history/all_caps/2026-12-01 10-00-00.md", "someone else's\n");
        let settings = Settings { image_folder: "CS 101/Images".into(), ..Default::default() };
        storage.save_settings(&settings).unwrap();
        let (mut order, _) = storage.peek_note_order();
        order.place("CS 101", &["Lectures", "Data File.json", "Reading List.md"], "Reading List.md", At::Start);
        order.set_kind("CS 101/Lectures", FolderKind::Notebook);
        storage.save_note_order(&mut order).unwrap();
        let (mut marks, _) = storage.peek_note_marks();
        marks.set_starred("CS 101/Lectures/Week 1 Intro.md", true);
        marks.set_pinned("Math Notes/Reading List.md", true);
        storage.save_note_marks(&mut marks).unwrap();
        let (mut titles, _) = storage.peek_note_titles();
        titles.set("Inbox.md", "Inbox: all", false);
        storage.save_note_titles(&mut titles).unwrap();
        let mut tasks = TaskStore::with_defaults();
        let list = tasks.lists[0].id;
        let id = tasks.add_task(list, "Read it");
        tasks.task_mut(id).unwrap().note = Some("CS 101/Lectures/Week 1 Intro.md".into());
        let text = fs::read_to_string(storage.notes_root().join("CS 101/Lectures/Week 1 Intro.md")).unwrap();
        tasks.auto_note_names.insert("CS 101/Lectures/Week 1 Intro.md".into(), AutoName::new("Top", Some(hash_str(&text))));
        tasks.note_created.insert("Math Notes/ALL CAPS.md".into(), chrono::NaiveDate::from_ymd_opt(2026, 1, 2).unwrap());
        tasks.note_aliases.insert("CS 101/Old Name.md".into(), "CS 101/Reading List.md".into());
        tasks.note_aliases.insert("CS 101/reading_list.md".into(), "CS 101/Reading List.md".into());
        tasks.dirty = true;
        storage.save_tasks(&mut tasks).unwrap();
        // The same each time it is made.
        let mut json: serde_json::Value = serde_json::from_slice(&fs::read(storage.tasks_path()).unwrap()).unwrap();
        for of in ["lists", "tasks"] {
            json[of][0]["created"] = "2026-01-02T03:04:05".into();
        }
        fs::write(storage.tasks_path(), json.to_string()).unwrap();
        root
    }

    /// Every file and what is in it.
    fn tree(root: &Path) -> BTreeMap<String, String> {
        fn walk(dir: &Path, at: &str, out: &mut BTreeMap<String, String>) {
            for e in fs::read_dir(dir).unwrap().flatten() {
                let rel = join(at, &e.file_name().to_string_lossy());
                if e.path().is_dir() {
                    out.insert(format!("{rel}/"), String::new());
                    walk(&e.path(), &rel, out);
                } else {
                    out.insert(rel, String::from_utf8_lossy(&fs::read(e.path()).unwrap()).into_owned());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, "", &mut out);
        out
    }

    fn same(a: &BTreeMap<String, String>, b: &BTreeMap<String, String>, when: &str) {
        let parse = |p: &str, t: &str| if p.ends_with(".json") { serde_json::from_str(t).unwrap_or_else(|_| t.into()) } else { serde_json::Value::from(t) };
        for p in a.keys().chain(b.keys()) {
            assert_eq!(a.get(p).map(|t| parse(p, t)), b.get(p).map(|t| parse(p, t)), "{when}: {p}");
        }
    }

    fn go(root: &Path, to: FileNames) -> Result<Renamed, Failure> {
        run(root, to, || Ok(()))
    }

    fn note(root: &Path, rel: &str) -> String {
        fs::read_to_string(Storage::new(root.to_path_buf()).notes_root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
    }

    #[test]
    fn everything_gets_its_name_and_all_that_leads_to_it_follows() {
        let root = made("all");
        let before = tree(&root);
        let done = go(&root, UNDER).unwrap();
        assert_eq!(done.unlinked, 0);
        // One had the name already, so the other gets a number.
        let week = "cs_101/lectures/week_1_intro_2.md";
        assert_eq!(note(&root, "cs_101/lectures/week_1_intro.md"), "mine [[week_1_intro_2|Week 1 Intro]] and [[week_1_intro]]\n");
        assert_eq!(
            note(&root, week),
            "# Top\n![p](<week_1_intro_2.assets/My Pic.png>) [[inbox_all|Inbox: all]] [[Data File]] ![s](<../../shared_pics/A b.png>)\n"
        );
        assert_eq!(
            note(&root, "inbox_all.md"),
            "[[week_1_intro_2|Week 1 Intro]] [[cs_101/lectures/week_1_intro_2|that]] [md](cs_101/lectures/week_1_intro_2.md#Top) [[cs_101/|CS 101]]\n\
             ![p](<cs_101/lectures/week_1_intro_2.assets/My Pic.png>)\n| a |\n|---|\n| [[week_1_intro_2\\|Week 1 Intro]] |\n"
        );
        assert_eq!(note(&root, "math_notes/reading_list.md"), "[[reading_list|Reading List]] [[cs_101/reading_list|Reading List]]\n");
        // Text that isn't Markdown, data and other files stay as they are.
        assert_eq!(note(&root, "cs_101/lectures/plain_text.txt"), "[[Week 1 Intro]] stays\n");
        for rel in ["cs_101/Data File.json", "cs_101/lectures/My Report.pdf", "shared_pics/A b.png", "cs_101/lectures/week_1_intro_2.assets/My Pic.png"] {
            note(&root, rel);
        }
        // The versions of a deleted note never become another's.
        assert_eq!(note(&root, "math_notes/.history/all_caps/2026-12-01 10-00-00.md"), "someone else's\n");
        assert_eq!(note(&root, "math_notes/all_caps_2.md"), "caps\n");
        assert_eq!(
            note(&root, "cs_101/lectures/.history/week_1_intro_2/2026-12-01 10-00-00.md"),
            "old ![p](<week_1_intro_2.assets/My Pic.png>) ![s](<../../shared_pics/A b.png>)\n"
        );
        let storage = Storage::new(root.clone());
        let (notes, tasks) = open(&storage).unwrap();
        assert_eq!(notes.naming, UNDER);
        assert_eq!(notes.image_folder, "cs_101/Images");
        let titles: Vec<&str> = notes.entries.iter().map(|e| e.name.as_str()).collect();
        assert!(["CS 101", "Lectures", "Week 1 Intro", "Inbox: all", "ALL CAPS", "week_1_intro"].iter().all(|t| titles.contains(t)), "{titles:?}");
        assert_eq!(notes.order.rank("cs_101", "reading_list.md"), Some(0));
        assert_eq!(notes.order.saved_kind("cs_101/lectures"), Some(FolderKind::Notebook));
        let (marks, _) = storage.peek_note_marks();
        assert!(marks.is_starred(week) && marks.is_pinned("math_notes/reading_list.md"));
        assert_eq!(tasks.tasks[0].note.as_deref(), Some(week));
        assert_eq!(tasks.auto_note_names[week].hash, Some(hash_str(&note(&root, week))));
        assert!(tasks.note_created.contains_key("math_notes/all_caps_2.md"));
        assert_eq!(tasks.note_aliases, BTreeMap::from([("cs_101/Old Name.md".to_owned(), "cs_101/reading_list.md".to_owned())]));
        assert!(!unfinished(&root));
        // Again: nothing to do, and nothing done.
        let styled = tree(&root);
        assert_eq!(go(&root, UNDER).unwrap(), Renamed::default());
        assert_eq!(tree(&root), styled);
        // And back: every file has the name and the text it had.
        go(&root, FileNames::default()).unwrap();
        let after = tree(&root);
        let kept = |t: &BTreeMap<String, String>| t.iter().filter(|(p, _)| p.starts_with(storage::NOTES_DIR)).map(|(p, t)| (p.clone(), t.clone())).collect::<Vec<_>>();
        let names = |t: &BTreeMap<String, String>| kept(t).into_iter().map(|(p, _)| p).collect::<Vec<_>>();
        let was: Vec<String> = names(&before).into_iter().map(|p| p.replace("Inbox.md", "Inbox- all.md")).collect();
        assert_eq!(names(&after), was);
        assert_eq!(note(&root, "CS 101/Lectures/Week 1 Intro.md"), "# Top\n![p](<Week 1 Intro.assets/My Pic.png>) [[Inbox- all|Inbox: all]] [[Data File]] ![s](<../../Shared Pics/A b.png>)\n");
        assert_eq!(note(&root, "Math Notes/Reading List.md"), "[[Reading List]] [[CS 101/Reading List]]\n");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cut_off_anywhere_it_goes_on_or_all_the_way_back() {
        let whole = made("whole");
        let before = tree(&whole);
        go(&whole, UNDER).unwrap();
        let wanted = tree(&whole);
        fs::remove_dir_all(&whole).unwrap();
        let mut cuts = 0;
        for n in 0.. {
            let root = made("cut");
            STEPS.set(Some((n, true)));
            let result = go(&root, UNDER);
            STEPS.set(None);
            if result.is_ok() {
                fs::remove_dir_all(&root).unwrap();
                break;
            }
            cuts += 1;
            assert!(matches!(result, Err(Failure::Unfinished(_))), "{n}: {result:?}");
            assert!(unfinished(&root), "{n}");
            // Cut off by a crash, nothing was noted of it.
            let storage = Storage::new(root.clone());
            let mut plan = read(&storage.renaming_path()).unwrap();
            let failed = std::mem::replace(&mut plan.undo, false);
            save(&storage, &plan).unwrap();
            // And cut off again on the next launch, one step on.
            STEPS.set(Some((1, true)));
            let _ = finish(&root);
            STEPS.set(None);
            if unfinished(&root) {
                plan.undo = false;
                save(&storage, &plan).unwrap();
            }
            finish(&root).unwrap();
            same(&tree(&root), &wanted, &format!("cut off at step {n}"));
            assert_eq!(finish(&root), Ok(None));
            fs::remove_dir_all(&root).unwrap();
            if failed {
                // Or it was going back, and does.
                let root = made("back");
                STEPS.set(Some((n, true)));
                let _ = go(&root, UNDER);
                STEPS.set(None);
                assert!(finish(&root).unwrap().unwrap().0);
                same(&tree(&root), &before, &format!("going back from step {n}"));
                fs::remove_dir_all(&root).unwrap();
            }
        }
        assert!(cuts > 15, "{cuts}");
    }

    #[test]
    fn a_file_that_cant_be_renamed_leaves_every_name_as_it_was() {
        let root = made("stuck");
        let before = tree(&root);
        for n in 0..6 {
            STEPS.set(Some((n, false)));
            let result = go(&root, UNDER);
            STEPS.set(None);
            assert!(matches!(&result, Err(Failure::Unchanged(why)) if why.contains("cut off")), "{result:?}");
            assert_eq!(tree(&root), before);
        }
        // Stopped before it began, or with no backup.
        assert_eq!(run(&root, UNDER, || Err(Failure::Stopped)), Err(Failure::Stopped));
        assert_eq!(tree(&root), before);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_what_the_switches_say_gets_the_style() {
        let root = made("switches");
        go(&root, FileNames { folders: false, ..UNDER }).unwrap();
        note(&root, "CS 101/reading_list.md");
        go(&root, FileNames { notes: false, ..UNDER }).unwrap();
        note(&root, "cs_101/Reading List.md");
        go(&root, FileNames { letters: Letters::AsTyped, ..UNDER }).unwrap();
        note(&root, "CS_101/Reading_List.md");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn names_that_differ_only_in_case_or_get_alike_stay_apart() {
        let root = std::env::temp_dir().join(format!("magnetite-restyle-alike-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let storage = Storage::new(root.clone());
        storage.ensure_dirs().unwrap();
        for name in ["Read Me", "Read-Me", "read_me 2", "ONE", "É t"] {
            fs::write(storage.notes_root().join(format!("{name}.md")), name).unwrap();
        }
        assert_eq!(preview(&open(&storage).unwrap().0, &UNDER, 2).unwrap().0, 5);
        go(&root, UNDER).unwrap();
        for (file, text) in [("read_me", "Read Me"), ("read-me", "Read-Me"), ("read_me_2", "read_me 2"), ("one", "ONE"), ("é_t", "É t")] {
            assert_eq!(note(&root, &format!("{file}.md")), text);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_plan_that_cant_be_read_is_put_aside_and_never_leads_out_of_the_notes() {
        let root = made("damaged");
        let storage = Storage::new(root.clone());
        let before = tree(&storage.notes_root());
        for rel in ["../Tasks/tasks.json", "/etc", "a//b"] {
            let plan = Plan { renames: vec![(rel.into(), "x".into())], ..Default::default() };
            save(&storage, &plan).unwrap();
            assert!(!finish(&root).unwrap().unwrap().0);
        }
        save(&storage, &Plan { renames: vec![("Inbox.md".into(), "../x.md".into())], ..Default::default() }).unwrap();
        assert!(!finish(&root).unwrap().unwrap().0);
        fs::write(storage.renaming_path(), "{").unwrap();
        assert!(!finish(&root).unwrap().unwrap().0 && !unfinished(&root));
        assert_eq!(tree(&storage.notes_root()), before);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_file_made_meanwhile_stops_it_and_gets_no_links() {
        let root = made("meanwhile");
        let mut before = tree(&root);
        let path = Storage::new(root.clone()).notes_root().join("inbox_all.md");
        let result = run(&root, UNDER, || {
            fs::write(&path, "theirs").unwrap();
            Ok(())
        });
        assert!(matches!(&result, Err(Failure::Unchanged(why)) if why.contains("in the meantime")), "{result:?}");
        before.insert("Notes database/inbox_all.md".into(), "theirs".into());
        assert_eq!(tree(&root), before);
        assert!(!unfinished(&root));
        fs::remove_dir_all(root).unwrap();
    }

    /// Once links are changed it only goes on, whatever comes back.
    #[test]
    fn an_old_file_back_after_the_links_changed_undoes_nothing() {
        let root = made("back-late");
        let storage = Storage::new(root.clone());
        let renames = {
            let (notes, tasks) = open(&storage).unwrap();
            plan(&notes, &tasks, UNDER).unwrap().renames.len()
        };
        STEPS.set(Some((renames + 2, true)));
        assert!(matches!(go(&root, UNDER), Err(Failure::Unfinished(_))));
        STEPS.set(None);
        fs::write(storage.notes_root().join("Inbox.md"), "synced").unwrap();
        assert!(finish(&root).unwrap().unwrap().0);
        assert!(note(&root, "inbox_all.md").contains("|Week 1 Intro]]") && note(&root, "math_notes/all_caps_2.md") == "caps\n");
        assert_eq!(note(&root, "Inbox.md"), "synced");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_new_name_gets_no_pin_or_place_that_something_gone_left() {
        let root = made("stale");
        let storage = Storage::new(root.clone());
        let (mut marks, _) = storage.peek_note_marks();
        marks.set_pinned("CS 101/reading_list.md", true);
        marks.set_starred("math_notes/x.md", true);
        storage.save_note_marks(&mut marks).unwrap();
        let (mut order, _) = storage.peek_note_order();
        order.set_kind("cs_101", FolderKind::Folder);
        order.set_kind("CS 101", FolderKind::Notebook);
        storage.save_note_order(&mut order).unwrap();
        go(&root, UNDER).unwrap();
        let (marks, order) = (storage.peek_note_marks().0, storage.peek_note_order().0);
        assert!(!marks.is_pinned("cs_101/reading_list.md") && !marks.is_starred("math_notes/x.md"));
        assert!(marks.is_pinned("math_notes/reading_list.md") && marks.is_starred("cs_101/lectures/week_1_intro_2.md"));
        assert_eq!(order.kind("cs_101"), FolderKind::Notebook);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_renamed_through_a_linked_notes_folder() {
        let root = made("linked");
        let storage = Storage::new(root.clone());
        let elsewhere = root.with_extension("elsewhere");
        let _ = fs::remove_dir_all(&elsewhere);
        fs::rename(storage.notes_root(), &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, storage.notes_root()).unwrap();
        let before = tree(&elsewhere);
        assert!(matches!(go(&root, UNDER), Err(Failure::Unchanged(why)) if why.contains("is a link")));
        save(&storage, &Plan { renames: vec![("Inbox.md".into(), "x.md".into())], ..Default::default() }).unwrap();
        assert!(!finish(&root).unwrap().unwrap().0 && !unfinished(&root));
        assert_eq!(tree(&elsewhere), before);
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(elsewhere).unwrap();
    }
}
