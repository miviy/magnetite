//! Notes stay ordinary files. Mirror the notebook path so even a missing
//! settings file or index cannot orphan a note. Never decode its bytes.
use std::fs;
use std::io;
use std::path::PathBuf;

use super::{AppState, Key, Report, Row};
use crate::notes::{format::Format, history::history_rel, images::links::assets_rel, store::{file_identity, files_only, NoteStore}, ui};
use crate::storage::rename_no_replace;

pub(super) fn browse(st: &AppState, archived: bool, rows: &mut Vec<Row>) -> io::Result<()> {
    let root = if archived { st.storage.archive_dir("Notes", false)? } else { st.notes.root.clone() };
    if !root.try_exists()? { return Ok(()); }
    check_root(&root)?;
    let mut tree = NoteStore::new(root);
    tree.scan();
    for note in tree.notes() {
        let meta = fs::symlink_metadata(tree.abs(&note.rel)?)?;
        let key = if archived { format!(".archive/{}", note.rel) } else { note.rel.clone() };
        let created = st.store.note_created.get(crate::notes::path_key(&key).as_ref()).copied()
            .or_else(|| meta.created().ok().map(|time| chrono::DateTime::<chrono::Local>::from(time).date_naive()));
        rows.push(Row::new(Key::Note(note.rel.clone(), file_identity(&meta)), &st.notes.label(&key), note.rel.clone(), created));
    }
    Ok(())
}

fn check_root(path: &std::path::Path) -> io::Result<()> {
    if !fs::symlink_metadata(path)?.is_dir() { return Err(io::Error::other("Expected an ordinary notes folder")); }
    Ok(())
}

pub(super) fn move_notes(st: &mut AppState, keys: &[&Key], restore: bool, report: &mut Report) {
    let root = match st.storage.archive_dir("Notes", true) {
        Ok(root) => root,
        Err(e) => { report.warn(format!("Notes: {e}")); return; }
    };
    let archive = NoteStore::new(root);
    let mut moved = Vec::new();
    for key in keys {
        let Key::Note(rel, identity) = key else { continue };
        let source = if restore { &archive } else { &st.notes };
        let current = source.abs(rel).and_then(fs::symlink_metadata);
        if !current.is_ok_and(|m| m.is_file() && file_identity(&m) == *identity) {
            report.warn(format!("{rel} changed. Refresh and try again."));
            continue;
        }
        let is_open = |st: &AppState| st.open_note.as_ref().is_some_and(|n| n.rel == *rel);
        let ready = st.in_each(|st| !is_open(st) || !restore && !st.notes_ui.adding_images()
            && crate::notes::editor::settled(&st.editor)
            && !crate::notes::editor::has_pending_images(&st.editor) && st.flush_note());
        if !ready {
            report.warn(format!("{rel} stayed in place. Finish saving it and try again."));
            continue;
        }
        let (from, to) = if restore { (&archive, &st.notes) } else { (&st.notes, &archive) };
        // Its folders may have been renamed since it was archived.
        let new_rel = match rel.rsplit_once('/') {
            Some((dir, file)) if restore => format!("{}/{file}", st.notes.folder_now(dir)),
            _ => rel.clone(),
        };
        if let Err(e) = transfer(from, to, rel, &new_rel) {
            report.warn(format!("{rel}: {e}"));
            continue;
        }
        st.in_each(|st| {
            if is_open(st) {
                st.open_note = None;
                st.notes_ui.close_history();
            }
            true
        });
        moved.push((rel.clone(), new_rel));
        report.moved += 1;
    }
    ui::archive_names(st, moved, restore);
    ui::outside_change(st);
    if let Err(e) = st.save_tasks() { report.warn(format!("Could not save note aliases: {e}")); }
}

fn transfer(from: &NoteStore, to: &NoteStore, rel: &str, new_rel: &str) -> io::Result<()> {
    if rel.split('/').any(|p| p.is_empty() || p.starts_with('.')) || Format::of(rel).is_none() {
        return Err(io::Error::other("Invalid document path"));
    }
    check_root(&from.root)?;
    check_root(&to.root)?;
    let src = from.abs(rel)?;
    let dest = to.abs(new_rel)?;
    if !fs::symlink_metadata(&src)?.is_file() { return Err(super::stale()); }
    let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (side, new_side, images) in [(history_rel(rel), history_rel(new_rel), false), (assets_rel(rel), assets_rel(new_rel), true)] {
        let Some((side, new_side)) = side.zip(new_side) else { continue };
        let dir = from.abs(&side)?;
        if !dir.try_exists()? { continue; }
        if !dir.is_dir() || (images && files_only(&dir).is_none()) { continue; }
        if fs::read_dir(&dir)?.any(|e| !e.and_then(|e| e.file_type()).is_ok_and(|ft| ft.is_file())) {
            return Err(io::Error::other("Check the linked files or subfolders in this note’s history or images."));
        }
        moves.push((dir, to.abs(&new_side)?));
    }
    moves.push((src, dest));
    for (_, path) in &moves {
        if path.try_exists()? {
            return Err(io::Error::other("The destination is occupied. Rename the conflicting file or folder and retry."));
        }
        crate::storage::ensure_dir(path.parent().unwrap())?;
    }
    for (i, (src, dst)) in moves.iter().enumerate() {
        if let Err(e) = rename_no_replace(src, dst) {
            let mut partial = false;
            for (old, new) in moves[..i].iter().rev() { partial |= rename_no_replace(new, old).is_err(); }
            if partial { return Err(io::Error::other(format!("{e}. Check both folders for this note’s images and history."))); }
            return Err(e);
        }
    }
    Ok(())
}
