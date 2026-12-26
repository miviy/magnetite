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

/// Rename the note or folder at `rel` in place to `name`, the name as it
/// will show: a note keeps its format, so its extension is added, never
/// taken off. Links to it, and to what is in it, are updated; renaming the
/// open note also renames its title heading. Returns the new path (`rel`
/// when the name is the same).
pub(crate) fn rename_item(st: &mut AppState, rel: &str, name: &str) -> Result<String, OpError> {
    let Some(orig) = name_of(st, rel) else { return Err(OpError::Failed("It no longer exists".into())) };
    let name = name.trim();
    if name.is_empty() {
        return Err(OpError::Failed("Please enter a name".into()));
    }
    if name == orig {
        return Ok(rel.to_owned());
    }
    if st.only_beside(rel) {
        return st.in_other(|st| rename_item(st, rel, name)).unwrap_or(Err(OpError::Unsaved));
    }
    let was_open = st.open_note.as_ref().is_some_and(|n| n.rel == rel);
    if !st.flush_notes_in(rel) {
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

/// Make the folder `name` in `parent` ("" = the top level), a notebook or a
/// plain folder (`None`: a notebook unless it is inside one). A folder link
/// that the new folder would take over keeps leading where it did. Returns
/// the new folder's path.
pub(crate) fn make_folder(st: &mut AppState, parent: &str, name: &str, kind: Option<FolderKind>) -> Result<String, OpError> {
    links_before(st);
    let rel = st.notes.create_folder(parent, name, kind).map_err(|e| OpError::Failed(e.to_string()))?;
    links_after(st, &[], std::slice::from_ref(&rel));
    Ok(rel)
}

/// Show the folder at `rel` as a notebook or as a plain folder. Links by
/// name prefer their own notebook, so those that would now lead to another
/// note are rewritten, as after a move.
pub(super) fn set_kind(st: &mut AppState, rel: &str, kind: FolderKind) {
    links_before(st);
    st.notes.set_kind(rel, kind);
    links_after(st, &[(rel.to_owned(), rel.to_owned())], &[]);
}

/// Move the note or folder at `rel` into the folder `dest` ("" = the top
/// level), which must exist. Links follow. Returns the new path (with any
/// automatic name the open note took on the way).
pub(crate) fn move_into(st: &mut AppState, rel: &str, dest: &str) -> Result<String, OpError> {
    move_with(st, rel, dest, None)
}

/// [`move_into`], or with `agreed` only the note and folder the person was
/// asked about, and whether to take copies of its images.
pub(super) fn move_with(st: &mut AppState, rel: &str, dest: &str, agreed: Option<(Chosen, bool)>) -> Result<String, OpError> {
    if !can_move(&st.notes.entries, rel, dest) {
        return Err(OpError::Failed("It can't go there (into itself, or nested too deeply)".into()));
    }
    // A copy an import made, and may still take back, is never one to share.
    if agreed.is_some_and(|(_, copy_images)| copy_images) && st.notes_ui.adding_images() {
        return Err(OpError::Failed("Magnetite is still adding images to a note. Try again once they're in".into()));
    }
    if st.only_beside(rel) {
        return st.in_other(|st| move_with(st, rel, dest, agreed)).unwrap_or(Err(OpError::Unsaved));
    }
    // Save without renaming first, so the move still finds its source.
    let was_open = st.open_note.as_ref().is_some_and(|n| n.rel == rel);
    let hashes = |st: &AppState| [st.open_note.as_ref(), st.note_beside()].map(|n| n.map(|n| n.saved_hash));
    let before = hashes(st);
    if !st.flush_notes_in(rel) {
        return Err(OpError::Unsaved);
    }
    let after = hashes(st);
    let [saved_changes, saved_beside] = [before[0] != after[0], before[1] != after[1]];
    links_before(st);
    let moved = match agreed {
        Some((chosen, copy_images)) => {
            if copy_images {
                // Its rewritten text goes into a new file.
                st.remember_created(rel);
            }
            st.notes.move_chosen(rel, dest, chosen, copy_images)
        }
        None => st.notes.move_to(rel, dest),
    };
    if let Ok(new_rel) = &moved {
        path_changed(st, rel, new_rel);
        links_after(st, &[(rel.to_owned(), new_rel.clone())], &[]);
    }
    // The saved text may give the note a new automatic name (at its new path).
    if saved_changes || was_open && super::rename_pending(st) {
        follow_first_line(st);
    }
    if saved_beside {
        st.in_other(follow_first_line);
    }
    let moved = moved.map_err(|e| OpError::Failed(e.to_string()))?;
    Ok(match st.open_note.as_ref() {
        Some(n) if was_open => n.rel.clone(),
        _ => moved,
    })
}

/// Move the note or folder at `rel` to the trash, closing the open note if
/// it goes. Links to it then lead nowhere (they show in red) until it is
/// restored. Returns how many other notes link into it.
pub(crate) fn send_to_trash(st: &mut AppState, rel: &str) -> Result<usize, OpError> {
    if !st.flush_notes_in(rel) {
        return Err(OpError::Unsaved);
    }
    links_before(st);
    let linked = linked_into(st, rel);
    let trashed = st.notes.trash(rel).map_err(|e| OpError::Failed(e.to_string()))?;
    st.notes_ui.trash = None; // the Trash list reads it again
    relocate_auto_names(st, rel, Some(&trashed));
    st.in_each(|st| {
        if st.has_note_in(rel) {
            st.open_note = None;
        }
        true
    });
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
    pub broken: Vec<(String, Option<&'static str>)>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trashing_reads_the_trash_list_again() {
        let root = std::env::temp_dir().join(format!("magnetite-manage-trash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        st.notes.create_file("", "Gone", "md", "x").unwrap();
        st.notes.scan();
        st.notes_ui.trash = Some(Vec::new());
        assert_eq!(send_to_trash(&mut st, "Gone.md").unwrap(), 0);
        assert!(st.notes_ui.trash.is_none());
        std::fs::remove_dir_all(root).unwrap();
    }
}
