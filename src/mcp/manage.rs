//! The notes actions that rename, move or trash files, and the one that
//! lists a note's links. They run on the app's whole state through the
//! sidebar's own operations (`notes::ui::manage`), so links in other notes
//! follow a note that moves, exactly as when the user moves it. In the
//! window that is its live state; with the window closed, the server loads
//! one for the call (`bridge::run_on_files`).

use serde_json::Value;

use crate::notes::store::{parent_rel, sanitize_component, MAX_DEPTH};
use crate::notes::ui::{self as notes_ui, OpError};
use crate::state::AppState;

use super::access;
use super::tools::{resolve_note, Args, Outcome, NOTE_FIELDS};

/// Most notes listed in each part of a `links` answer.
const MAX_LINKS: usize = 100;

/// Whether the call is one of these actions (else it runs in `tools`).
pub fn handles(tool: &str, args: &Value) -> bool {
    tool == "notes" && matches!(args.get("action").and_then(Value::as_str), Some("links" | "move" | "delete"))
}

/// Run one of these actions. What the operation told the user (links
/// updated, or ones that couldn't be) ends the answer.
pub fn call(st: &mut AppState, args: &Value) -> Outcome {
    // Whichever way the call came, as in tools::call.
    access::check(&st.settings.mcp, "notes", args).map_err(|r| r.message())?;
    let Some(map) = args.as_object() else { return Err("Arguments must be an object".into()) };
    let a = Args::new(map, NOTE_FIELDS)?;
    let action = a.action(access::NOTE_ACTIONS)?;
    st.notes.scan();
    st.toast_log = Some(Vec::new());
    let outcome = match action {
        "move" => move_item(st, &a),
        "delete" => delete(st, &a),
        _ => links(st, &a),
    };
    st.report_history_warning();
    let said = st.toast_log.take().unwrap_or_default();
    let with_said = |mut text: String| {
        for line in &said {
            if text.contains(line.as_str()) {
                continue;
            }
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(line);
        }
        text
    };
    match outcome {
        Ok(text) => Ok(with_said(text)),
        Err(text) => Err(with_said(text)),
    }
}

fn is_folder(st: &AppState, rel: &str) -> bool {
    st.notes.entries.iter().any(|e| e.is_dir && e.rel == rel)
}

/// A note or folder from what an assistant wrote: a folder's exact path, or
/// a note as `resolve_note` finds it, or a folder's path in another case.
fn resolve_item(st: &AppState, path: &str) -> Result<String, String> {
    let want = path.trim().trim_matches('/');
    if is_folder(st, want) {
        return Ok(want.to_owned());
    }
    resolve_note(&st.notes, want).or_else(|missing| {
        let lower = want.to_lowercase();
        let mut folders = st.notes.entries.iter().filter(|e| e.is_dir && e.rel.to_lowercase() == lower);
        match (folders.next(), folders.next()) {
            (Some(one), None) => Ok(one.rel.clone()),
            _ => Err(missing),
        }
    })
}

fn kind(st: &AppState, rel: &str) -> &'static str {
    if is_folder(st, rel) { "folder " } else { "" }
}

/// `to` is the item's new path: a folder (made as needed) and a name.
fn move_item(st: &mut AppState, a: &Args) -> Outcome {
    let rel = resolve_item(st, a.need_str("path")?)?;
    let folder_item = is_folder(st, &rel);
    let current = notes_ui::name_of(st, &rel).unwrap_or_default();
    let to = a.need_str("to")?.trim().trim_start_matches('/');
    // "Folder/" keeps the name.
    let (folder, name) = match to.strip_suffix('/') {
        Some(folder) => (folder, current.as_str()),
        None => to.rsplit_once('/').unwrap_or(("", to)),
    };
    if sanitize_component(name).is_none() {
        return Err("to needs a name, like Folder/Name".into());
    }
    // Each folder as it exists already (in any case), or as it will be made.
    let mut dest = String::new();
    let mut missing = Vec::new();
    for part in folder.split('/').filter(|p| !p.trim().is_empty()) {
        let clean = sanitize_component(part).ok_or_else(|| format!("\u{201c}{part}\u{201d} can't be a folder name"))?;
        if clean.ends_with(crate::notes::images::ASSETS_SUFFIX) {
            return Err(format!("\u{201c}{clean}\u{201d} is the name of a note's image folder"));
        }
        let within = |e: &&crate::notes::store::NoteEntry| e.is_dir && parent_rel(&e.rel) == dest && e.name.to_lowercase() == clean.to_lowercase();
        let existing = if missing.is_empty() { st.notes.entries.iter().find(within).map(|e| e.name.clone()) } else { None };
        let part = match existing {
            Some(name) => name,
            None => {
                missing.push((dest.clone(), clean.clone()));
                clean
            }
        };
        dest = if dest.is_empty() { part } else { format!("{dest}/{part}") };
    }
    if dest == rel || crate::notes::ui::is_within(&dest, &rel) {
        return Err("A folder can't go inside itself".into());
    }
    // Checked before anything changes, as the sidebar's own move checks.
    let base = rel.matches('/').count();
    let height = st.notes.entries.iter().filter(|e| crate::notes::ui::is_within(&e.rel, &rel)).map(|e| e.rel.matches('/').count() - base).max().unwrap_or(0);
    let depth = if dest.is_empty() { 0 } else { dest.matches('/').count() + 1 };
    if depth + height >= MAX_DEPTH {
        return Err("Folders would be nested too deeply".into());
    }
    // A note keeps its format: its own extension typed out is dropped.
    let ext = crate::notes::format::split_ext(&rel).map(|(_, ext)| ext).filter(|_| !folder_item);
    let name = name.trim();
    let name = ext.and_then(|ext| name.len().checked_sub(ext.len() + 1).and_then(|cut| {
        let (stem, end) = (name.get(..cut)?, name.get(cut..)?);
        (end.eq_ignore_ascii_case(&format!(".{ext}")) && !stem.trim().is_empty()).then(|| stem.trim_end())
    })).unwrap_or(name);
    let clean = sanitize_component(name).unwrap_or_default();
    let moves = parent_rel(&rel) != dest;
    let renames = clean != current;
    if !moves && !renames {
        return Ok(format!("{rel} is already there"));
    }
    let at = |folder: &str, name: &str| {
        let file = ext.map_or_else(|| name.to_owned(), |ext| format!("{name}.{ext}"));
        if folder.is_empty() { file } else { format!("{folder}/{file}") }
    };
    // Something else there already (this item in another case is itself).
    let taken = |st: &AppState, path: &str| path.to_lowercase() != rel.to_lowercase() && st.notes.exists(path);
    let target = at(&dest, &clean);
    if taken(st, &target) {
        return Err(format!("Something named {target} is already there; pick another name"));
    }
    // Moved, then renamed: unless its old name is taken where it goes.
    let move_first = !(moves && renames && taken(st, &at(&dest, &current)));
    if !move_first && taken(st, &at(parent_rel(&rel), &clean)) {
        return Err(format!("Something named {} is already there; pick another name", at(&dest, &current)));
    }
    for (parent, name) in missing {
        st.notes.create_dir(&parent, &name).map_err(|e| format!("Couldn't make the folder {name}: {e}"))?;
    }
    st.notes.scan();
    let mut now = rel.clone();
    let steps: [bool; 2] = if move_first { [true, false] } else { [false, true] };
    for moving in steps {
        let step = match (moving, moves, renames) {
            (true, true, _) => notes_ui::move_into(st, &now, &dest),
            (false, _, true) => notes_ui::rename_item(st, &now, name),
            _ => continue,
        };
        now = match step {
            Ok(path) => path,
            Err(e) if now == rel => return Err(format!("Couldn't move {rel}: {}", e.message())),
            Err(e) => return Err(format!("Moved {rel} to {now}, but couldn't finish: {}", e.message())),
        };
    }
    Ok(format!("Moved {}{rel} to {now}", kind(st, &now)))
}

fn delete(st: &mut AppState, a: &Args) -> Outcome {
    let rel = resolve_item(st, a.need_str("path")?)?;
    let what = if is_folder(st, &rel) { format!("folder {rel} and everything in it") } else { rel.clone() };
    let linked = notes_ui::send_to_trash(st, &rel).map_err(|e| match e {
        OpError::Failed(e) => format!("Couldn't delete {rel}: {e}"),
        unsaved => unsaved.message(),
    })?;
    // The first line is the user's note in the window; the rest is for the assistant.
    let mut out = format!("Moved {what} to the trash\nThe user can restore it from the Trash in the notes sidebar.");
    if linked > 0 {
        out.push_str(&format!(" {linked} other note{} link{} to it, and those links lead nowhere until it is restored.",
            if linked == 1 { "" } else { "s" }, if linked == 1 { "s" } else { "" }));
    }
    Ok(out)
}

fn links(st: &mut AppState, a: &Args) -> Outcome {
    let rel = resolve_note(&st.notes, a.need_str("path")?)?;
    let found = notes_ui::note_links(st, &rel, MAX_LINKS);
    let list = |out: &mut String, label: &str, items: Vec<String>| {
        let more = items.len().saturating_sub(MAX_LINKS);
        out.push_str(&format!("\n{label} ({}): ", items.len()));
        if items.is_empty() {
            out.push_str("none");
        }
        out.push_str(&items.into_iter().take(MAX_LINKS).collect::<Vec<_>>().join(", "));
        if more > 0 {
            out.push_str(&format!(", and {more} more"));
        }
    };
    let mut out = rel.clone();
    list(&mut out, "Links to", found.to);
    list(&mut out, "Linked from", found.from);
    if !found.broken.is_empty() {
        let broken = found.broken.into_iter().map(|(dest, trashed)| if trashed { format!("{dest} (in the trash)") } else { dest }).collect();
        list(&mut out, "Leading nowhere", broken);
    }
    out.push('\n');
    Ok(out)
}
