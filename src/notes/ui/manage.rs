//! Renaming, moving and trashing notes and folders, with links to them
//! following: the sidebar's own operations, which assistants use too
//! (`mcp::manage`), so both change the files and the links the same way.
use super::*;

/// Why a note operation didn't happen.
#[derive(Debug)]
pub(crate) enum OpError {
    /// The open note's changes couldn't be saved first; the user was told.
    Unsaved,
    Failed(String),
}

impl OpError {
    pub(crate) fn message(self) -> String {
        match self {
            OpError::Unsaved => "The note open in Magnetite has changes that couldn't be saved; nothing was changed".into(),
            OpError::Failed(e) => e,
        }
    }
}

/// The name shown for the note or folder at `rel` (a note's without its
/// extension), if it exists.
pub(crate) fn name_of(st: &AppState, rel: &str) -> Option<String> {
    st.notes.entries.iter().find(|e| e.rel == rel).map(|e| e.name.clone())
}

/// Rename the note or folder at `rel` in place. `typed` is cleaned up as a
/// typed name is, and a note keeps its format. Links to it, and to what is
/// in it, are updated; renaming the open note also renames its title
/// heading. Returns the new path (`rel` when the name is the same).
pub(crate) fn rename_item(st: &mut AppState, rel: &str, typed: &str) -> Result<String, OpError> {
    let Some(orig) = name_of(st, rel) else { return Err(OpError::Failed("It no longer exists".into())) };
    let name = if is_dir(&st.notes.entries, rel) { typed.trim() } else { without_own_ext(typed.trim(), rel) };
    if name.is_empty() {
        return Err(OpError::Failed("Please enter a name".into()));
    }
    if name == orig {
        return Ok(rel.to_owned());
    }
    let affects_open = st.open_note.as_ref().is_some_and(|n| n.rel == rel || is_within(&n.rel, rel));
    let was_open = st.open_note.as_ref().is_some_and(|n| n.rel == rel);
    if affects_open && !st.flush_note() {
        return Err(OpError::Unsaved);
    }
    links_before(st);
    let new_rel = st.notes.rename(rel, name).map_err(|e| OpError::Failed(e.to_string()))?;
    st.store.dirty |= st.store.auto_note_names.remove(crate::notes::path_key(rel).as_ref()).is_some();
    path_changed(st, rel, &new_rel);
    let retitled = if was_open { sync_open_heading(st, &orig) } else { None };
    let retitle = retitled.as_ref().map(|(old, new)| Retitle { rel, old, new });
    linking::links_after_retitle(st, &[(rel.to_owned(), new_rel.clone())], &[], retitle.as_ref());
    Ok(new_rel)
}

/// Move the note or folder at `rel` into the folder `dest` ("" = the top
/// level), which must exist. Links follow. Returns the new path.
pub(crate) fn move_into(st: &mut AppState, rel: &str, dest: &str) -> Result<String, OpError> {
    if !can_move(&st.notes.entries, rel, dest) {
        return Err(OpError::Failed("It can't go there (into itself, or nested too deeply)".into()));
    }
    // Save without renaming first, so the move still finds its source.
    let before = st.open_note.as_ref().map(|n| n.saved_hash);
    if st.open_note.as_ref().is_some_and(|n| n.rel == rel || is_within(&n.rel, rel)) && !st.flush_note() {
        return Err(OpError::Unsaved);
    }
    let saved_changes = st.open_note.as_ref().map(|n| n.saved_hash) != before;
    links_before(st);
    let moved = st.notes.move_to(rel, dest);
    if let Ok(new_rel) = &moved {
        path_changed(st, rel, new_rel);
        links_after(st, &[(rel.to_owned(), new_rel.clone())], &[]);
    }
    // The saved text may give the note a new automatic name (at its new path).
    if saved_changes {
        follow_first_line(st);
    }
    moved.map_err(|e| OpError::Failed(e.to_string()))
}

/// Move the note or folder at `rel` to the trash, closing the open note if
/// it goes. Links to it then lead nowhere (they show in red) until it is
/// restored. Returns how many other notes link into it.
pub(crate) fn send_to_trash(st: &mut AppState, rel: &str) -> Result<usize, OpError> {
    let closes_note = st.open_note.as_ref().is_some_and(|n| n.rel == rel || is_within(&n.rel, rel));
    if closes_note && !st.flush_note() {
        return Err(OpError::Unsaved);
    }
    links_before(st);
    let linked = linked_into(st, rel);
    let trashed = st.notes.trash(rel).map_err(|e| OpError::Failed(e.to_string()))?;
    relocate_auto_names(st, rel, Some(&trashed));
    if closes_note {
        st.open_note = None;
    }
    links_after(st, &[(rel.to_owned(), trashed)], &[]);
    Ok(linked)
}

/// The links of the note at `rel`, as the index has them (the open note's
/// unsaved text included).
pub(crate) struct NoteLinks {
    /// Notes it links to.
    pub to: Vec<String>,
    /// Notes that link to it.
    pub from: Vec<String>,
    /// Its links that lead nowhere: (as written, to a note in the trash).
    pub broken: Vec<(String, bool)>,
}

pub(crate) fn note_links(st: &mut AppState, rel: &str, limit: usize) -> NoteLinks {
    links_before(st);
    let index = &st.notes_ui.links;
    let mut to: Vec<String> = Vec::new();
    for l in index.links_of(rel) {
        if let crate::notes::links::To::Note(dest) = &l.to {
            if **dest != *rel && !to.iter().any(|t| **t == **dest) {
                to.push(dest.to_string());
            }
        }
    }
    let from = index.backlinks(rel).iter().filter(|s| s.as_str() != rel).cloned().collect();
    NoteLinks { to, from, broken: index.broken_links(rel, limit) }
}
