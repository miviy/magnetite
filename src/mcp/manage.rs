//! The notes actions that rename, move, organize or trash files, and the one that
//! lists a note's links. They run on the app's whole state through the
//! sidebar's own operations (`notes::ui::manage`), so links in other notes
//! follow a note that moves, exactly as when the user moves it. In the
//! window that is its live state; with the window closed, the server loads
//! one for the call (`bridge::run_on_files`).

use serde_json::Value;

use crate::notes::order::FolderKind;
use crate::notes::store::{parent_rel, sanitize_component, MAX_DEPTH};
use crate::notes::ui::{self as notes_ui, OpError};
use crate::state::AppState;

use super::access;
use super::tools::{resolve_note, Args, Outcome, NOTE_FIELDS};

/// Most notes listed in each part of a `links` answer.
const MAX_LINKS: usize = 100;

/// Whether the call is one of these actions (else it runs in `tools`).
pub fn handles(tool: &str, args: &Value) -> bool {
    let given = |field: &str| args.get(field).is_some_and(|v| !v.is_null());
    match args.get("action").and_then(Value::as_str) {
        Some("links" | "move" | "delete" | "organize") => tool == "notes",
        Some("archive" | "focus") => tool != "notes",
        Some("history") => tool != "notes" || !given("path"),
        Some("restore") => tool != "notes" || given("trash"),
        _ => false,
    }
}

/// Run one of these actions. What the operation told the user (links
/// updated, or ones that couldn't be) ends the answer.
pub fn call(st: &mut AppState, tool: &str, args: &Value) -> Outcome {
    // Whichever way the call came, as in tools::call.
    access::check(&st.settings.mcp, tool, args).map_err(|r| r.message())?;
    st.toast_log = Some(Vec::new());
    let outcome = if tool == "notes" { notes(st, args) } else if super::archive::handles(args) {
        super::archive::call(st, tool, args)
    } else if args.get("action").and_then(Value::as_str) == Some("focus") {
        super::focus::call(st, args)
    } else { super::history::call(st, tool, args) };
    with_said(st, outcome)
}

fn notes(st: &mut AppState, args: &Value) -> Outcome {
    let Some(map) = args.as_object() else { return Err("Arguments must be an object".into()) };
    let a = Args::new(map, NOTE_FIELDS)?;
    let action = a.action(access::NOTE_ACTIONS)?;
    let outcome = match action {
        "move" => move_item(st, &a),
        "delete" => delete(st, &a),
        "organize" => organize(st, &a),
        "history" => super::history::notes_in_trash(st, &a),
        "restore" => super::history::restore_note(st, &a),
        _ => links(st, &a),
    };
    st.report_history_warning();
    outcome
}

/// The answer, with what the operation told the user at its end.
pub(super) fn with_said(st: &mut AppState, outcome: Outcome) -> Outcome {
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

/// A trailing slash explicitly asks for a folder. Without it, a name
/// that could also read a note must never silently target a whole tree.
pub(super) fn resolve_item(st: &AppState, path: &str) -> Result<String, String> {
    let path = path.trim();
    let want = path.trim_matches('/');
    if want.is_empty() {
        return Err("path is required".into());
    }
    // A full, exact filename is definitive even on a filesystem that
    // also holds one or more folders differing only in case.
    if !path.ends_with('/') && st.notes.notes().any(|e| e.rel == want) {
        return Ok(want.to_owned());
    }
    let lower = want.to_lowercase();
    let mut folders = st.notes.entries.iter().filter(|e| e.is_dir && e.rel.to_lowercase() == lower);
    let folder = if is_folder(st, want) {
        Some(want)
    } else {
        match (folders.next(), folders.next()) {
            (Some(one), None) => Some(one.rel.as_str()),
            (Some(_), Some(_)) => return Err(format!("Several folders match {want}. Use the exact case.")),
            _ => None,
        }
    };
    if path.ends_with('/') {
        return folder.map(str::to_owned).ok_or_else(|| format!("No folder {want}/"));
    }
    match (super::tools::find_note(&st.notes, want)?, folder) {
        (Some(note), Some(dir)) => Err(format!("Ambiguous path. Use {note} for the note or {dir}/ for the folder.")),
        (Some(note), None) => Ok(note),
        (None, Some(dir)) => Ok(dir.to_owned()),
        (None, None) => Err(format!("No note or folder {want}. Try notes search.")),
    }
}

/// The folder in `dest` that `name` names: the one spelled that way on disk,
/// else the one shown that way (another Unicode form), else the only one in
/// another case. Never decided by the sidebar's order, which the user can
/// change: two that match equally well are refused.
fn existing_folder<'a>(st: &'a AppState, dest: &str, name: &str) -> Result<Option<&'a crate::notes::store::NoteEntry>, String> {
    type Entry = crate::notes::store::NoteEntry;
    let lower = name.to_lowercase();
    let on_disk = |e: &Entry| e.rel.rsplit('/').next() == Some(name);
    let here: Vec<&Entry> = st.notes.entries.iter().filter(|e| e.is_dir && parent_rel(&e.rel) == dest && (on_disk(e) || crate::notes::link_name_eq(e.stem(), name) || e.name.to_lowercase() == lower)).collect();
    let shown = |e: &Entry| e.name == name;
    let any = |_: &Entry| true;
    for matches in [&on_disk as &dyn Fn(&Entry) -> bool, &shown, &any] {
        let found: Vec<&Entry> = here.iter().copied().filter(|e| matches(e)).collect();
        match found[..] {
            [] => {}
            [one] => return Ok(Some(one)),
            _ => {
                let path = if dest.is_empty() { name.to_owned() } else { format!("{dest}/{name}") };
                return Err(format!("More than one folder matches {path} in another case; type its name exactly as it is spelled"));
            }
        }
    }
    Ok(None)
}

fn kind(st: &AppState, rel: &str) -> &'static str {
    if is_folder(st, rel) { "folder " } else { "" }
}

/// A folder to make: the one it goes in, its name, and its path.
type Missing = (String, String, String);

/// Where `folder` is, as it exists already (in any case, spelled as on disk)
/// or as it will be made, and what has to be made for it.
fn find_folders(st: &AppState, folder: &str) -> Result<(String, Vec<Missing>), String> {
    let parts: Vec<&str> = folder.split('/').filter(|p| !p.trim().is_empty()).collect();
    if parts.len() >= MAX_DEPTH {
        return Err("Folders would be nested too deeply".into());
    }
    let mut dest = String::new();
    let mut missing = Vec::new();
    for part in parts {
        let clean = sanitize_component(part).ok_or_else(|| format!("\u{201c}{part}\u{201d} can't be a folder name"))?;
        if clean.ends_with(crate::notes::images::ASSETS_SUFFIX) {
            return Err(format!("\u{201c}{clean}\u{201d} is the name of a note's image folder"));
        }
        let existing = if missing.is_empty() { existing_folder(st, &dest, &clean)? } else { None };
        let part = match existing {
            Some(e) => e.rel.rsplit('/').next().unwrap_or(&e.rel).to_owned(),
            None => clean,
        };
        // As it will be named on disk.
        let file = match existing {
            Some(_) => part.clone(),
            None => st.notes.naming.name(&part, true).unwrap_or_else(|| part.clone()),
        };
        let path = if dest.is_empty() { file } else { format!("{dest}/{file}") };
        if existing.is_none() {
            // A file the sidebar doesn't list can hold the name.
            if st.notes.exists(&path) {
                return Err(format!("Something named {path} is already there; pick another folder"));
            }
            missing.push((dest, part, path.clone()));
        }
        dest = path;
    }
    Ok((dest, missing))
}

/// Make them, the last one as `kind`. `keep_links`: as the sidebar makes one,
/// where folder links in other notes that it would take over are rewritten to
/// keep their place.
fn make_folders(st: &mut AppState, missing: Vec<Missing>, kind: Option<FolderKind>, keep_links: bool) -> Result<(), String> {
    let last = missing.len().saturating_sub(1);
    for (i, (parent, name, path)) in missing.into_iter().enumerate() {
        let kind = kind.filter(|_| i == last);
        let made = if keep_links {
            notes_ui::make_folder(st, &parent, &name, kind)
        } else {
            st.notes.create_folder(&parent, &name, kind).map_err(|e| OpError::Failed(e.to_string()))
        };
        let made = made.map_err(|e| format!("Couldn't make the folder {name}: {}", e.message()))?;
        if made != path {
            // Another name than planned (something took it meanwhile): leave nothing behind.
            if let Ok(abs) = st.notes.abs(&made) {
                let _ = std::fs::remove_dir(abs);
            }
            return Err(format!("Something named {path} is already there; pick another folder"));
        }
    }
    Ok(())
}

/// Make a folder, or change how a folder or note is shown.
fn organize(st: &mut AppState, a: &Args) -> Outcome {
    let path = a.need_str("path")?.trim();
    let kind = match a.str("kind")?.map(str::trim) {
        None => None,
        Some(k) if k.eq_ignore_ascii_case("notebook") => Some(FolderKind::Notebook),
        Some(k) if k.eq_ignore_ascii_case("folder") => Some(FolderKind::Folder),
        Some(_) => return Err("kind must be notebook or folder".into()),
    };
    let (pin, star) = (a.bool("pin")?, a.bool("star")?);
    let marks = pin.is_some() || star.is_some();
    let rel = match resolve_item(st, path) {
        Ok(rel) => rel,
        Err(e) if !path.ends_with('/') => return Err(format!("{e} End path with / to make a folder.")),
        Err(e) => {
            let (dest, missing) = find_folders(st, path.trim_matches('/'))?;
            if missing.is_empty() {
                return Err(e); // Two that differ only in case, say.
            }
            if marks {
                return Err(FOR_NOTES.into());
            }
            // Without leave to change notes their links stay as they are, as
            // when `create` makes a folder.
            let keep_links = access::Perm::NotesChange.allowed(&st.settings.mcp);
            make_folders(st, missing, kind, keep_links)?;
            return Ok(format!("Made the folder {dest}/"));
        }
    };
    let folder = is_folder(st, &rel);
    if folder && marks {
        return Err(FOR_NOTES.into());
    }
    if !folder && kind.is_some() {
        return Err("kind is for folders".into());
    }
    if !marks && kind.is_none() {
        return if folder { Ok(format!("The folder {rel}/ is there already")) } else { Err("Say pin or star, true or false".into()) };
    }
    access::require(&st.settings.mcp, access::Perm::NotesChange).map_err(|r| r.message())?;
    if let Some(kind) = kind {
        notes_ui::set_kind(st, &rel, kind);
        return Ok(format!("{rel}/ is now a {}", kind.id()));
    }
    let mut done = Vec::new();
    let was_pinned = st.notes.marks.is_pinned(&rel);
    if let Some(on) = pin {
        st.notes.set_pinned(&rel, on);
        if st.notes.marks.is_pinned(&rel) != on {
            return Err(format!("Couldn't pin {rel}: too many notes are pinned"));
        }
        done.push(if on { "pinned" } else { "not pinned" });
    }
    if let Some(on) = star {
        st.notes.set_starred(&rel, on);
        if st.notes.marks.is_starred(&rel) != on {
            st.notes.set_pinned(&rel, was_pinned);
            return Err(format!("Couldn't star {rel}: too many notes are starred"));
        }
        done.push(if on { "starred" } else { "not starred" });
    }
    Ok(format!("{rel} is now {}", done.join(" and ")))
}

const FOR_NOTES: &str = "pin and star are for notes, not folders";

/// `to` is the item's new path: a folder (made as needed) and a name.
fn move_item(st: &mut AppState, a: &Args) -> Outcome {
    let rel = resolve_item(st, a.need_str("path")?)?;
    let folder_item = is_folder(st, &rel);
    let current = notes_ui::name_of(st, &rel).unwrap_or_default();
    let to = a.need_str("to")?.trim().trim_start_matches('/');
    // "Folder/" keeps the name as it is.
    let (folder, typed) = match to.strip_suffix('/') {
        Some(folder) => (folder, None),
        None => to.rsplit_once('/').map_or(("", Some(to)), |(folder, name)| (folder, Some(name))),
    };
    // A note keeps its format: its own extension typed out is dropped, once.
    let clean = match typed {
        None => Some(current.clone()),
        Some(name) if folder_item => sanitize_component(name.trim()),
        Some(name) => sanitize_component(notes_ui::without_own_ext(name.trim(), &rel)),
    }
    .ok_or("to needs a name, like Folder/Name")?;
    let (dest, missing) = find_folders(st, folder)?;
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
    let shown = if folder_item { st.notes.titles.folder_label(&rel) } else { st.notes.title(&rel) }.to_owned();
    let ext = crate::notes::format::split_ext(&rel).map(|(_, ext)| ext).filter(|_| !folder_item);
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
    // Or something else shown by that title.
    let titled = |st: &AppState, folder: &str, title: &str| st.notes.title_in_use(folder, title, ext, Some(&rel));
    let target = at(&dest, &clean);
    if taken(st, &target) || titled(st, &dest, &clean) {
        return Err(format!("Something named {target} is already there; pick another name"));
    }
    // Moved, then renamed: unless its old name is taken where it goes.
    let move_first = !(moves && renames && (taken(st, &at(&dest, &current)) || titled(st, &dest, &shown)));
    if !move_first && (taken(st, &at(parent_rel(&rel), &clean)) || titled(st, parent_rel(&rel), &clean)) {
        return Err(format!("Something named {} is already there; pick another name", at(&dest, &current)));
    }
    make_folders(st, missing, None, true)?;
    st.notes.scan();
    let mut now = rel.clone();
    let steps: [bool; 2] = if move_first { [true, false] } else { [false, true] };
    for moving in steps {
        let step = match (moving, moves, renames) {
            (true, true, _) => notes_ui::move_into(st, &now, &dest),
            (false, _, true) => notes_ui::rename_item(st, &now, &clean),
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
    // One past the limit, to know when there are more.
    let found = notes_ui::note_links(st, &rel, MAX_LINKS + 1);
    // `all`: the list is complete, so its length is the count.
    let list = |out: &mut String, label: &str, items: Vec<String>, all: bool| {
        let more = items.len().saturating_sub(MAX_LINKS);
        match (all, more) {
            (false, 1..) => out.push_str(&format!("\n{label} (over {MAX_LINKS}): ")),
            _ => out.push_str(&format!("\n{label} ({}): ", items.len())),
        }
        if items.is_empty() {
            out.push_str("none");
        }
        out.push_str(&items.into_iter().take(MAX_LINKS).collect::<Vec<_>>().join(", "));
        match (all, more) {
            (_, 0) => {}
            (true, more) => out.push_str(&format!(", and {more} more")),
            (false, _) => out.push_str(", and more"),
        }
    };
    let mut out = rel.clone();
    list(&mut out, "Links to", found.to, true);
    list(&mut out, "Linked from", found.from, true);
    if !found.broken.is_empty() {
        let broken = found.broken.into_iter().map(|(dest, location)| if let Some(place) = location { format!("{dest} ({place})") } else { dest }).collect();
        list(&mut out, "Leading nowhere", broken, false);
    }
    out.push('\n');
    Ok(out)
}
