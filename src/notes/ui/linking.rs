//! Links between notes in the notes UI: keeping the link index current,
//! rewriting links when notes move or get new names, the "Linked from"
//! panel and the warning shown when links could not be updated.
//!
//! Links stay plain text in the notes. When a note moves, the notes that
//! link to it are rewritten on disk, so the files stay correct for other
//! editors and sync tools. A link that can't be rewritten shows in red, and
//! the page shows a warning until it is fixed or dismissed.
use super::*;
use crate::notes::images::links::Edit;
use crate::notes::links::{apply_fixes, moved_char_index, retarget, retitle_fix, Fix, Plan, Retarget, Retitle};
use crate::notes::store::hash_str;

/// Most notes listed under "Linked from" (each one is read for its line).
const MAX_LINKED_FROM: usize = 100;
const MAX_BROKEN: usize = 50;
const LINKED_ROW_H: f32 = 44.0;
const BROKEN_ROW_H: f32 = 24.0;

/// The notes the open note is linked from, and its links that lead nowhere,
/// for the side panel and footer. Rebuilt when the note or the index changes.
#[derive(Default)]
pub(super) struct LinkedFrom {
    key: Option<(String, u64)>,
    pub rows: Vec<Backlink>,
    /// The total, when more notes link here than `rows` lists.
    pub total: usize,
    pub broken: Vec<(String, Option<&'static str>)>,
}

pub(super) struct Backlink {
    rel: String,
    name: String,
    folder: String,
    /// The line holding the link, as plain text.
    snippet: String,
    /// Char index of the link in that note.
    at: usize,
}

/// Links in one note that could not be updated after file operations:
/// either rewrites that failed (`fixes`, to try again) or links that now
/// find a different note and can't be pointed back (`lost`).
pub(super) struct LinkProblem {
    /// The note holding the links (its path now).
    note: String,
    /// Why (the error, or what the links do now).
    reason: String,
    /// The rewrites still to make. Each keeps its goal, so a retry writes
    /// the destination the goal needs by then.
    fixes: Vec<Fix>,
    /// Destinations, as written, that now lead to a different note.
    lost: Vec<String>,
}

impl LinkProblem {
    fn links(&self) -> usize {
        self.fixes.len() + self.lost.len()
    }
}

/// Record a problem, merged with an earlier one of the same kind for the
/// same note: a later fix for the same link replaces the earlier one.
fn add_problem(problems: &mut Vec<LinkProblem>, new: LinkProblem) {
    let kind = new.fixes.is_empty();
    let Some(old) = problems.iter_mut().find(|p| p.note == new.note && p.fixes.is_empty() == kind) else {
        problems.push(new);
        return;
    };
    for fix in new.fixes {
        old.fixes.retain(|f| !(f.kind == fix.kind && f.from == fix.from));
        old.fixes.push(fix);
    }
    for dest in new.lost {
        if !old.lost.contains(&dest) {
            old.lost.push(dest);
        }
    }
    old.reason = if kind { lost_reason(&old.lost) } else { new.reason };
}

fn lost_reason(lost: &[String]) -> String {
    match lost {
        [one] => format!("\u{201c}{}\u{201d} now leads to a different note", one.trim()),
        many => format!("{} now lead to different notes", count(many.len(), "link")),
    }
}

/// Bring the index up to date with the files (cheap when nothing changed).
pub(super) fn refresh_index(st: &mut AppState) {
    let mut links = std::mem::take(&mut st.notes_ui.links);
    let open = st.open_note.iter().chain(st.note_beside()).map(|n| (n.rel.as_str(), n.text.as_str()));
    links.refresh(&st.notes, &st.store.note_aliases, open);
    st.notes_ui.links = links;
}

/// Before an operation that moves, renames, creates or restores notes: the
/// index must know where every link leads now, the open note's unsaved
/// links included.
pub(crate) fn links_before(st: &mut AppState) {
    refresh_index(st);
    if let Some(n) = st.open_note.as_ref() {
        st.notes_ui.links.update(&n.rel, &n.text, n.disk_mtime);
    }
    st.in_other(|st| {
        if let Some(n) = st.open_note.as_ref() {
            st.notes_ui.links.update(&n.rel, &n.text, n.disk_mtime);
        }
    });
}

/// After the operation: `moves` maps old paths to new ones (a folder takes
/// its contents along); `created` are notes that now exist under a name
/// links may already use. Rewrites links so that each keeps leading where
/// it led before.
pub(crate) fn links_after(st: &mut AppState, moves: &[(String, String)], created: &[String]) {
    links_after_retitle(st, moves, created, None);
}

/// [`links_after`] for a rename that also rewrote the note's title heading:
/// links to that heading by its old text or slug get the new one.
pub(super) fn links_after_retitle(st: &mut AppState, moves: &[(String, String)], created: &[String], retitle: Option<&Retitle>) {
    let names = Names::new(&st.notes.entries, &st.store.note_aliases);
    let mut plan = st.notes_ui.links.plan(&names, moves, created);
    if let Some(t) = retitle {
        let goal = moves.iter().find_map(|(old, to)| rewrite_rel(old, to, t.rel));
        // Rewrites still waiting to be retried (their goals already moved
        // with the note) write the new title too.
        let waiting = st.notes_ui.link_problems.iter_mut().flat_map(|p| &mut p.fixes);
        for f in waiting.filter(|f| !f.folder && Some(&f.goal) == goal.as_ref()) {
            retitle_fix(f, t);
        }
        let own = st.open_note.as_ref().filter(|n| Some(&n.rel) == goal.as_ref()).map(|n| n.text.as_str());
        st.notes_ui.links.retitle(&mut plan, &names, moves, t, own);
    }
    if plan.is_empty() {
        refresh_index(st);
        return;
    }
    if st.settings.link_auto_update {
        apply_plan(st, plan);
    } else {
        warn_unchanged(st, &names, &plan);
    }
    refresh_index(st);
}

/// How many notes outside `rel` (a note or folder) link into it.
pub(crate) fn linked_into(st: &AppState, rel: &str) -> usize {
    st.notes_ui.links.linked_into(rel)
}

/// Link updates are off: say which links stopped working.
fn warn_unchanged(st: &mut AppState, names: &Names, plan: &Plan) {
    let mut links = plan.lost.len();
    let mut notes: HashSet<&str> = plan.lost.iter().map(|(n, _)| n.as_str()).collect();
    for (rel, fixes) in &plan.fixes {
        for f in fixes {
            let (from, to) = (parse_link(&f.from), parse_link(&f.to));
            let now = names.resolve(&from, rel);
            // A changed anchor names a heading that changed.
            if from.anchor != to.anchor || now.is_none() || now != names.resolve(&to, rel) {
                links += 1;
                notes.insert(rel);
            }
        }
    }
    if links > 0 {
        st.toast_err(format!(
            "{} in {} no longer lead{} where {} did (updating links is off in Settings)",
            count(links, "link"),
            count(notes.len(), "note"),
            if links == 1 { "s" } else { "" },
            if links == 1 { "it" } else { "they" },
        ));
    }
}

fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

fn apply_plan(st: &mut AppState, plan: Plan) {
    let mut notes = 0;
    let mut links = 0;
    let mut problems: Vec<LinkProblem> = Vec::new();
    let mut wrote = false;
    for (rel, fixes) in plan.fixes {
        match rewrite_note(st, &rel, &fixes) {
            Ok(0) => {}
            Ok(n) => {
                notes += 1;
                links += n;
                wrote |= st.open_note.as_ref().is_none_or(|o| o.rel != rel) && !st.only_beside(&rel);
            }
            Err(reason) => add_problem(&mut problems, LinkProblem { note: rel, reason, fixes, lost: Vec::new() }),
        }
    }
    for (rel, dest) in plan.lost {
        let lost = vec![dest];
        add_problem(&mut problems, LinkProblem { note: rel, reason: lost_reason(&lost), fixes: Vec::new(), lost });
    }
    st.report_history_warning();
    if wrote {
        st.notes.scan();
    }
    if links > 0 {
        st.toast_ok(format!("Updated {} in {}", count(links, "link"), count(notes, "note")));
    }
    if !problems.is_empty() {
        st.toast_err("Some links couldn't be updated: they now show in red");
        for p in problems {
            add_problem(&mut st.notes_ui.link_problems, p);
        }
    }
}

/// Rewrite links in one note: the open note's text in the editor (saved
/// with the next autosave), any other note on disk. Returns how many links
/// changed.
fn rewrite_note(st: &mut AppState, rel: &str, fixes: &[Fix]) -> Result<usize, String> {
    if st.only_beside(rel) {
        return st.in_other(|st| rewrite_note(st, rel, fixes)).unwrap_or(Ok(0));
    }
    if let Some(n) = st.open_note.as_mut().filter(|n| n.rel == rel) {
        let Some((text, edits)) = apply_fixes(&n.text, fixes) else { return Ok(0) };
        let (start, end) = editor::selection(&st.editor);
        let moved = |i| moved_char_index(&n.text, &text, &edits, i);
        editor::set_selection(&mut st.editor, moved(start)..moved(end));
        // Pictures still being copied in keep their places.
        st.editor.text_edited(&n.text, &with_text(&text, &edits), &text);
        n.text = text;
        n.last_edit = Some(Instant::now());
        st.notes_ui.outline.stale = true;
        return Ok(edits.len());
    }
    rewrite_on_disk(st, rel, true, |text| apply_fixes(text, fixes).map(|(new, edits)| (new, edits.len()))).map_err(|e| e.to_string())
}

/// Rewrite the note at `rel` on disk with `edit`, which gives the new text
/// and how many links it changed (`None`: nothing to change), keeping the
/// replaced text as a version when `versioned`. Returns how many links
/// changed.
fn rewrite_on_disk(st: &mut AppState, rel: &str, versioned: bool, edit: impl FnOnce(&str) -> Option<(String, usize)>) -> std::io::Result<usize> {
    let mut changed = 0;
    let mut hashes = None;
    let edit = |text: &str| {
        let (new, links) = edit(text)?;
        changed = links;
        hashes = Some((hash_str(text), hash_str(&new)));
        Some(new)
    };
    let pending = st.confirm.as_mut().and_then(|confirm| match &mut confirm.action {
        ConfirmAction::MoveNote { rel: selected, chosen, .. } if selected == rel => Some(&mut chosen.file),
        _ => None,
    }).filter(|id| st.notes.identity_of(rel) == Some(**id));
    let wrote = if versioned { st.notes.rewrite(rel, edit) } else { st.notes.rewrite_unversioned(rel, edit) }?;
    // A note named from its first line is recognized by its content: the
    // naming record follows the rewrite, if it described the old content.
    if let (true, Some((old, new))) = (wrote, hashes) {
        if let (Some(file), Some(id)) = (pending, st.notes.identity_of(rel)) {
            *file = id;
        }
        if let Some(record) = st.store.auto_note_names.get_mut(crate::notes::path_key(rel).as_ref()) {
            if record.hash == Some(old) {
                record.hash = Some(new);
                st.store.dirty = true;
            }
        }
    }
    Ok(if wrote { changed } else { 0 })
}

/// After a move took image files along (`moved` maps old paths to new
/// ones: a note's image folder, files of it, or a folder), image links in
/// other notes that lead to those files follow them: on disk, in the open
/// note's editor too, and in every note's earlier versions, so a restored
/// version still finds its pictures. `done` is the note or folder that
/// moved: its own links already followed.
pub(super) fn image_links_after(st: &mut AppState, moved: &[(String, String)], done: &str) {
    if moved.is_empty() {
        return;
    }
    // Only text edited as Markdown holds image links.
    let notes: Vec<String> = st
        .notes
        .entries
        .iter()
        .filter(|e| !e.is_dir && st.notes.holds_image_links(&e.rel) && e.rel != done && !is_within(&e.rel, done))
        .map(|e| e.rel.clone())
        .collect();
    let (mut wrote, mut failed, mut versions_failed) = (false, 0, 0);
    for rel in notes {
        let followed = if st.only_beside(&rel) { st.in_other(|st| follow_images(st, &rel, moved)).unwrap_or(Ok(false)) } else { follow_images(st, &rel, moved) };
        match followed {
            Ok(changed) => wrote |= changed,
            Err(()) => failed += 1,
        }
        // Even a note whose text no longer shows the picture may have shown
        // it in a version that can be restored.
        versions_failed += st.notes.follow_files_in_versions(&rel, moved);
    }
    st.report_history_warning();
    if wrote {
        st.notes.scan();
    }
    if failed > 0 {
        st.toast_err(format!("Could not update the image links in {} that show pictures from \u{201c}{}\u{201d}", count(failed, "other note"), st.notes.label(done)));
    }
    if versions_failed > 0 {
        st.toast_err(format!("Could not update the image links in {} of other notes that show pictures from \u{201c}{}\u{201d}", count(versions_failed, "earlier version"), st.notes.label(done)));
    }
}

/// [`image_links_after`] for the note at `rel`. Returns whether its file
/// changed, or an error if it couldn't be.
fn follow_images(st: &mut AppState, rel: &str, moved: &[(String, String)]) -> Result<bool, ()> {
    let follow = |text: &str| Some(links::follow_files(text, rel, moved)).filter(|edits| !edits.is_empty());
    let rewrite = |text: &str| {
        if !text.contains("![") {
            return None;
        }
        let edits = follow(text)?;
        Some((links::apply(text, &edits), edits.len()))
    };
    // The open note's text changes in the editor. Its saved text
    // changes on disk too, unless another program changed it there:
    // the version its next save may keep shows the links followed.
    let saved = st.open_note.as_ref().filter(|n| n.rel == rel).map(|n| n.saved_hash);
    if let Some(n) = st.open_note.as_mut().filter(|n| n.rel == rel) {
        if let Some(edits) = follow(&n.text) {
            let (start, end) = editor::selection(&st.editor);
            let shift = |i| links::shift_char_index(&n.text, &edits, i);
            let selection = shift(start)..shift(end);
            let after = links::apply(&n.text, &edits);
            let before = std::mem::replace(&mut n.text, after);
            st.editor.text_replaced(selection, &before, &edits, &n.text);
            n.last_edit = Some(Instant::now());
            st.notes_ui.outline.stale = true;
        }
    }
    let mut new_saved = None;
    let result = match saved {
        Some(saved) => rewrite_on_disk(st, rel, false, |text| {
            let (new, changed) = rewrite(text).filter(|_| hash_str(text) == saved)?;
            new_saved = Some(hash_str(&new));
            Some((new, changed))
        }),
        // Its versions follow too, so the replaced text, followed the
        // same way, would be the new text: no version is kept.
        None => rewrite_on_disk(st, rel, false, rewrite),
    };
    match result {
        Ok(changed) => {
            // Unsaved changes stay unsaved, on top of the new saved text.
            if let (Some(hash), Some(n)) = (new_saved, st.open_note.as_mut().filter(|n| n.rel == rel)) {
                n.saved_hash = hash;
                n.disk_mtime = st.notes.mtime(rel);
            }
            Ok(changed > 0)
        }
        // Not plain text: it is left as it is.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Ok(false),
        Err(_) => Err(()),
    }
}

/// The edits [`apply_fixes`] made (ranges of the old text, and the length
/// of what replaced each), each with the text it put in, read from `after`.
fn with_text(after: &str, edits: &[(std::ops::Range<usize>, usize)]) -> Vec<Edit> {
    let mut shift = 0isize;
    edits
        .iter()
        .map(|(range, len)| {
            let start = range.start.saturating_add_signed(shift);
            shift += *len as isize - range.len() as isize;
            Edit { range: range.clone(), text: after.get(start..start + len).unwrap_or_default().to_owned() }
        })
        .collect()
}

/// Try the rewrites that failed again, each written for wherever its goal
/// is now. A fix whose goal is gone is dropped: its link shows in red.
pub(super) fn retry(st: &mut AppState) {
    links_before(st);
    let problems = std::mem::take(&mut st.notes_ui.link_problems);
    let names = Names::new(&st.notes.entries, &st.store.note_aliases);
    let mut fixed = 0;
    for mut p in problems {
        if p.fixes.is_empty() {
            st.notes_ui.link_problems.push(p);
            continue;
        }
        if !st.notes.exists(&p.note) {
            continue; // deleted or moved away since
        }
        let mut unnamed = Vec::new();
        let mut fixes = Vec::new();
        for f in &p.fixes {
            match retarget(&names, &p.note, f) {
                Retarget::Fix(f) => fixes.push(f),
                Retarget::Gone => {}
                Retarget::Unnamed => unnamed.push(f.clone()),
            }
        }
        if !unnamed.is_empty() {
            let reason = "no link text leads to the note it should open".to_owned();
            let problem = LinkProblem { note: p.note.clone(), reason, fixes: unnamed, lost: Vec::new() };
            add_problem(&mut st.notes_ui.link_problems, problem);
        }
        if fixes.is_empty() {
            continue;
        }
        p.fixes = fixes;
        match rewrite_note(st, &p.note, &p.fixes) {
            Ok(n) => fixed += n,
            Err(reason) => {
                p.reason = reason;
                add_problem(&mut st.notes_ui.link_problems, p);
            }
        }
    }
    st.report_history_warning();
    st.notes.scan();
    refresh_index(st);
    if st.notes_ui.link_problems.iter().any(|p| !p.fixes.is_empty()) {
        st.toast_err("Some links still couldn't be updated");
    } else if fixed > 0 {
        st.toast_ok(format!("Updated {}", count(fixed, "link")));
    }
}

/// A note or folder moved from `old` to `new`: so do the notes with
/// problems and the goals of their waiting fixes.
pub(super) fn problems_moved(nui: &mut NotesUi, old: &str, new: &str) {
    for p in &mut nui.link_problems {
        if let Some(moved) = rewrite_rel(old, new, &p.note) {
            p.note = moved;
        }
        for f in &mut p.fixes {
            if let Some(moved) = rewrite_rel(old, new, &f.goal) {
                f.goal = moved;
            }
        }
    }
}

/// Create the note a link names, from the link suggestions: next to the
/// linking note (or in the folder the link names), without opening it.
pub(super) fn create_linked(st: &mut AppState, dest: &str) {
    let cur_rel = st.open_note.as_ref().map(|n| n.rel.clone()).unwrap_or_default();
    let target = parse_link(dest);
    if resolve_link_note(st, &target, &cur_rel).is_some() {
        return; // it exists by now
    }
    let (folder, name) = new_note_target(&target, &st.notes.entries, &cur_rel);
    let Some(name) = name else { return };
    let folder = folder.unwrap_or_else(|| target_folder(st));
    let ext = new_link_ext(st, &target);
    links_before(st);
    match st.notes.create_file(&folder, &name, &ext, "") {
        Ok(rel) => {
            if st.store.auto_note_names.remove(crate::notes::path_key(&rel).as_ref()).is_some() {
                st.store.dirty = true;
            }
            links_after(st, &[], std::slice::from_ref(&rel));
            st.toast_ok(format!("Created \u{201c}{}\u{201d}", st.notes.label(&rel)));
        }
        Err(e) => st.toast_err(format!("Could not create \u{201c}{name}\u{201d}: {e}")),
    }
}

/// Refresh the "Linked from" rows for the open note.
pub(super) fn refresh_linked_from(st: &mut AppState) {
    let Some(note) = st.open_note.as_ref() else { return };
    let nui = &mut st.notes_ui;
    let gen = nui.links.generation();
    if nui.linked_from.key.as_ref().is_some_and(|(rel, g)| *rel == note.rel && *g == gen) {
        return;
    }
    let key = (note.rel.clone(), gen);
    let index = &nui.links;
    let sources = index.backlinks(&note.rel);
    let mut rows = Vec::with_capacity(sources.len().min(MAX_LINKED_FROM));
    for src in sources.iter().take(MAX_LINKED_FROM) {
        let Ok(text) = st.notes.read(src) else { continue };
        let (snippet, at) = match index.link_to(&text, src, &note.rel) {
            Some(range) => (snippet(&text, range.start), text[..range.start].chars().count()),
            None => (String::new(), 0),
        };
        let folder = parent_rel(src);
        rows.push(Backlink {
            rel: src.clone(),
            name: crate::notes::store::display_name(&st.notes.label(src)).into_owned(),
            folder: crate::notes::store::display_name(&st.notes.titles.folder_path(folder)).into_owned(),
            snippet,
            at,
        });
    }
    let total = sources.len();
    let broken = index.broken_links(&note.rel, MAX_BROKEN);
    nui.linked_from = LinkedFrom { key: Some(key), rows, total, broken };
}

/// The line around byte `at`, as plain text: wiki links show their label
/// or note name, and list, quote and heading markers are dropped.
fn snippet(text: &str, at: usize) -> String {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let line = text[start..end].trim();
    let line = line.trim_start_matches(['#', '>', '-', '*', '+', ' ', '\t']);
    let line = line.strip_prefix("[ ] ").or_else(|| line.strip_prefix("[x] ")).unwrap_or(line);
    let mut out = links_as_text(line);
    if out.len() > 300 {
        let mut cut = 300;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push('\u{2026}');
    }
    out
}

/// A line with its wiki links as the words they show: their label, or the
/// note's name and heading.
pub(super) fn links_as_text(line: &str) -> String {
    let mut out = String::with_capacity(line.len().min(200));
    let mut rest = line;
    while let Some(open) = rest.find("[[") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        let Some(close) = after.find("]]") else {
            rest = &rest[open..];
            break;
        };
        let inner = &after[..close];
        match inner.split_once('|') {
            Some((_, label)) => out.push_str(label),
            None => {
                let t = parse_link(inner);
                out.push_str(link_stem(&t.path));
                if let Some(anchor) = t.anchor.filter(|a| !a.is_empty()) {
                    out.push_str(" \u{203a} ");
                    out.push_str(&anchor);
                }
            }
        }
        rest = &after[close + 2..];
    }
    out.push_str(rest);
    out
}

/// Whether the side panel has links to show for the open note.
pub(super) fn panel_has_links(st: &AppState) -> bool {
    st.settings.editor_show_backlinks && (!st.notes_ui.linked_from.rows.is_empty() || !st.notes_ui.linked_from.broken.is_empty())
}

/// "Linked from" and "Broken links", in the side panel.
pub(super) fn panel(ui: &mut egui::Ui, st: &AppState, pal: &Palette, actions: &mut Vec<Action>) {
    let lf = &st.notes_ui.linked_from;
    if !lf.rows.is_empty() {
        section_caption(ui, &format!("Linked from {}", lf.total), pal);
        linked_rows(ui, lf, pal, actions);
        if lf.total > lf.rows.len() {
            ui.label(RichText::new(format!("and {} more", lf.total - lf.rows.len())).small().color(pal.muted));
        }
        ui.add_space(12.0);
    }
    if !lf.broken.is_empty() {
        section_caption(ui, "Links that lead nowhere", pal);
        broken_rows(ui, lf, pal, actions);
    }
}

fn linked_rows(ui: &mut egui::Ui, lf: &LinkedFrom, pal: &Palette, actions: &mut Vec<Action>) {
    for row in &lf.rows {
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), LINKED_ROW_H), Sense::click());
        if ui.is_rect_visible(rect) {
            let vis = ui.visuals();
            let painter = ui.painter();
            if resp.hovered() {
                painter.rect_filled(rect, 5.0, vis.widgets.hovered.weak_bg_fill);
            }
            let x = rect.left() + 6.0;
            let w = rect.right() - 6.0 - x;
            icons::paint_sized(painter, egui::pos2(x + 5.0, rect.top() + 13.0), Icon::Page, pal.muted, 11.0);
            paint_truncated(painter, egui::pos2(x + 16.0, rect.top() + 13.0), &row.name, theme::bold(13.0), vis.text_color(), w - 16.0);
            let second = if row.snippet.is_empty() { &row.folder } else { &row.snippet };
            paint_truncated(painter, egui::pos2(x, rect.top() + 31.0), second, FontId::proportional(12.0), pal.muted, w);
        }
        let tip = if row.folder.is_empty() { format!("Open {}", row.name) } else { format!("Open {} in {}", row.name, row.folder) };
        if resp.on_hover_text(tip).clicked() {
            actions.push(Action::OpenAt(row.rel.clone(), row.at));
        }
    }
}

fn broken_rows(ui: &mut egui::Ui, lf: &LinkedFrom, pal: &Palette, actions: &mut Vec<Action>) {
    for (dest, location) in &lf.broken {
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), BROKEN_ROW_H), Sense::click());
        if ui.is_rect_visible(rect) {
            let painter = ui.painter();
            if resp.hovered() {
                painter.rect_filled(rect, 5.0, ui.visuals().widgets.hovered.weak_bg_fill);
            }
            let x = rect.left() + 6.0;
            let shown = dest.trim();
            paint_truncated(painter, egui::pos2(x, rect.center().y), shown, FontId::proportional(13.0), pal.danger, rect.right() - 6.0 - x);
        }
        let tip = match location {
            Some(where_) => format!("This note is {where_}. Restore it to make the link work."),
            None => "Nothing has this name. Click to create the note.".to_owned(),
        };
        if resp.on_hover_text(tip).clicked() {
            actions.push(Action::Link(dest.clone()));
        }
    }
}

/// The footer's link summary when the side panel doesn't show it: a button
/// with how many notes link here (and broken links), opening a list.
pub(super) fn footer_button(ui: &mut egui::Ui, st: &AppState, pal: &Palette, actions: &mut Vec<Action>) {
    let lf = &st.notes_ui.linked_from;
    if lf.total == 0 && lf.broken.is_empty() {
        return;
    }
    let mut text = String::new();
    if lf.total > 0 {
        text.push_str(&format!("Linked from {}", count(lf.total, "note")));
    }
    let color = if lf.broken.is_empty() { pal.muted } else { pal.danger };
    if !lf.broken.is_empty() {
        if !text.is_empty() {
            text.push_str("  \u{b7}  ");
        }
        text.push_str(&count(lf.broken.len(), "broken link"));
    }
    let button = egui::Button::new(RichText::new(text).small().color(color)).frame(false);
    let resp = ui.add(button).on_hover_text("Show the notes that link here");
    egui::Popup::from_toggle_button_response(&resp).width(300.0).show(|ui| {
        ui.set_min_width(280.0);
        egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| panel(ui, st, pal, actions));
    });
}

/// The warning shown while some links could not be updated.
pub(super) fn problems_banner(ui: &mut egui::Ui, st: &AppState, pal: &Palette, actions: &mut Vec<Action>) {
    let problems = &st.notes_ui.link_problems;
    if problems.is_empty() {
        return;
    }
    let links: usize = problems.iter().map(LinkProblem::links).sum();
    let can_retry = problems.iter().any(|p| !p.fixes.is_empty());
    egui::Frame::NONE
        .fill(pal.danger.gamma_multiply(0.12))
        .stroke(Stroke::new(1.0, pal.danger.gamma_multiply(0.7)))
        .corner_radius(8.0)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), Sense::hover());
                paint_warning(ui.painter(), rect, pal.danger);
                let title = if links == 1 { "A link couldn't be updated" } else { "Some links couldn't be updated" };
                ui.label(RichText::new(title).font(theme::bold(14.0)).color(pal.danger));
            });
            ui.label(format!(
                "{} in {} still lead{} to the old place or to another note. They show in red until they're fixed.",
                count(links, "link"),
                count(problems.len(), "note"),
                if links == 1 { "s" } else { "" },
            ));
            ui.add_space(2.0);
            for p in problems.iter().take(4) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let name = st.notes.label(&p.note);
                    if ui.link(RichText::new(name).strong()).on_hover_text("Open this note").clicked() {
                        actions.push(Action::Open(p.note.clone()));
                    }
                    ui.label(RichText::new(&p.reason).color(pal.muted));
                });
            }
            if problems.len() > 4 {
                ui.label(RichText::new(format!("and {} more", problems.len() - 4)).color(pal.muted));
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if can_retry && ui.button("Try again").clicked() {
                    actions.push(Action::RetryLinks);
                }
                if ui.button("Dismiss").on_hover_text("Hide this warning. The links stay as they are.").clicked() {
                    actions.push(Action::DismissLinkProblems);
                }
            });
        });
    ui.add_space(6.0);
}

/// A warning triangle with an exclamation mark.
fn paint_warning(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let r = rect.width() * 0.5;
    let points = vec![c + egui::vec2(0.0, -r), c + egui::vec2(r, r * 0.8), c + egui::vec2(-r, r * 0.8)];
    painter.add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
    let mark = Stroke::new(1.8, Color32::WHITE);
    painter.line_segment([c + egui::vec2(0.0, -r * 0.35), c + egui::vec2(0.0, r * 0.25)], mark);
    painter.circle_filled(c + egui::vec2(0.0, r * 0.55), 1.1, Color32::WHITE);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Storage;

    fn edit(st: &mut AppState, text: &str) {
        let n = st.open_note.as_mut().unwrap();
        n.text = text.to_owned();
        n.last_edit = Some(Instant::now());
    }

    fn open_rel(st: &AppState) -> String {
        st.open_note.as_ref().map(|n| n.rel.clone()).unwrap_or_default()
    }

    /// Run `actions` in a headless frame, as clicks in the notes page would.
    fn run(st: &mut AppState, actions: Vec<Action>) {
        let ctx = egui::Context::default();
        let mut actions = Some(actions);
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            for a in actions.take().unwrap_or_default() {
                apply(ui, st, a);
            }
        });
    }

    /// A picture still being copied into the open note keeps its place
    /// when a rename rewrites the note links on both sides of it.
    #[test]
    fn a_drop_place_stays_put_when_links_around_it_are_updated() {
        let root = std::env::temp_dir().join(format!("magnetite-links-drop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        st.notes.create_note("", "Vectors", Format::Markdown, "# Vectors\n").unwrap();
        st.notes.create_note("", "Lab", Format::Markdown, "").unwrap();
        assert!(st.open_note("Lab.md"));
        let text = "See [[Vectors]].\nMiddle\nAlso [[Vectors]].\n";
        edit(&mut st, text);
        assert!(st.save_all());
        let at = text.find("Middle").unwrap();
        editor::set_selection(&mut st.editor, at..at);
        let mark = st.editor.mark_caret(text, 1);
        st.notes_ui.rename = Some(Rename { rel: "Vectors.md".into(), orig: "Vectors".into(), buf: "Vector algebra".into(), focus: false });
        commit_rename(&mut st);
        let now = st.open_note.as_ref().unwrap().text.clone();
        assert_eq!(now, "See [[Vector algebra]].\nMiddle\nAlso [[Vector algebra]].\n");
        assert_eq!(editor::drop_place(&mut st.editor, &now, mark), now.find("Middle"));
        drop(st);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A picture still being copied into the open note keeps its place
    /// when renaming the note rewrites its title heading and its own links
    /// to that heading, above and below the picture.
    #[test]
    fn a_drop_place_stays_put_when_the_note_is_retitled_around_it() {
        let root = std::env::temp_dir().join(format!("magnetite-links-drop-retitle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        let text = "# Cells\n\nUp: [[#Cells]].\nMiddle\nDown: [top](#cells).\n";
        st.notes.create_note("", "Cells", Format::Markdown, text).unwrap();
        assert!(st.open_note("Cells.md"));
        let at = text.find("Middle").unwrap();
        editor::set_selection(&mut st.editor, at..at);
        let mark = st.editor.mark_caret(text, 1);
        st.notes_ui.rename = Some(Rename { rel: "Cells.md".into(), orig: "Cells".into(), buf: "Cell biology".into(), focus: false });
        commit_rename(&mut st);
        assert_eq!(open_rel(&st), "Cell biology.md");
        let now = st.open_note.as_ref().unwrap().text.clone();
        assert_eq!(now, "# Cell biology\n\nUp: [[#Cell biology]].\nMiddle\nDown: [top](#cell-biology).\n");
        assert_eq!(editor::drop_place(&mut st.editor, &now, mark), now.find("Middle"));
        drop(st);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Two class notes link to each other (one link picked from the
    /// suggestions, one to a heading). One note moves to another notebook
    /// and gets a new name, the other gets a new name from its first line.
    /// The links in both files follow, and after reopening the notebook
    /// both links and backlinks lead the right way.
    #[test]
    fn links_follow_moves_and_renames_both_ways_after_reopening() {
        let root = std::env::temp_dir().join(format!("magnetite-links-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        let math = st.notes.create_dir("", "Math").unwrap();
        let physics = st.notes.create_dir("", "Physics").unwrap();
        st.notes.create_note(&math, "Vectors", crate::notes::format::Format::Markdown, "# Vectors\n\n## Dot product\nA · B\n").unwrap();

        // Lecture 1 is named from its first line and links to Vectors.
        let lecture = new_note(&mut st, Some(&physics), NewName::FirstLine(UNTITLED), crate::notes::format::Format::Markdown, "", Caret::Start).unwrap();
        links_before(&mut st);
        let mut found = Vec::new();
        st.notes_ui.links.suggest(&st.notes, "vec", &lecture, "", 8, &mut found);
        assert_eq!(found[0].insert, "Vectors");
        st.notes_ui.links.suggest(&st.notes, "Vectors#dot", &lecture, "", 8, &mut found);
        assert_eq!(found[0].insert, "Vectors#Dot product");
        edit(&mut st, &format!("# Lecture 1\nMomentum: see [[{}]] and [[Vectors]].\n", found[0].insert));
        assert!(st.save_all());
        assert_eq!(open_rel(&st), "Physics/Lecture 1.md");

        // Vectors links back.
        assert!(st.open_note("Math/Vectors.md"));
        edit(&mut st, "# Vectors\n\n## Dot product\nA · B\nUsed in [[Lecture 1]].\n");
        assert!(st.save_all());

        // With Lecture 1 open (its link is in the editor), move Vectors to
        // Physics and rename it.
        assert!(st.open_note("Physics/Lecture 1.md"));
        finish_move(&mut st, "Math/Vectors.md", "Physics", None, None);
        st.notes_ui.rename = Some(Rename {
            rel: "Physics/Vectors.md".into(), orig: "Vectors".into(), buf: "Vector algebra".into(), focus: false,
        });
        commit_rename(&mut st);
        assert!(st.notes.exists("Physics/Vector algebra.md"));
        assert_eq!(st.open_note.as_ref().unwrap().text, "# Lecture 1\nMomentum: see [[Vector algebra#Dot product]] and [[Vector algebra]].\n");

        // Lecture 1 takes a new name from its first line: Vectors' file follows.
        edit(&mut st, "# Momentum\nMomentum: see [[Vector algebra#Dot product]] and [[Vector algebra]].\n");
        assert!(st.save_all());
        assert_eq!(open_rel(&st), "Physics/Momentum.md");
        assert!(st.notes.read("Physics/Vector algebra.md").unwrap().contains("Used in [[Momentum]]."));
        assert!(st.notes_ui.link_problems.is_empty());
        assert!(st.save_all());
        drop(st);

        // Reopen the notebook from the files alone.
        let mut st = AppState::new(Storage::new(root.clone()));
        assert!(st.notes.read("Physics/Momentum.md").unwrap().contains("[[Vector algebra#Dot product]]"));
        assert!(st.open_note("Physics/Momentum.md"));
        refresh_index(&mut st);
        assert!(!st.notes_ui.links.broken("Vector algebra#Dot product", "Physics/Momentum.md"));
        run(&mut st, vec![Action::Link("Vector algebra#Dot product".into())]);
        assert_eq!(open_rel(&st), "Physics/Vector algebra.md");
        // Back again, through the "Linked from" list.
        refresh_linked_from(&mut st);
        let back = &st.notes_ui.linked_from.rows;
        assert_eq!(back.len(), 1);
        assert_eq!((back[0].rel.as_str(), back[0].name.as_str()), ("Physics/Momentum.md", "Momentum"));
        assert_eq!(back[0].snippet, "Momentum: see Vector algebra \u{203a} Dot product and Vector algebra.");
        let (rel, at) = (back[0].rel.clone(), back[0].at);
        run(&mut st, vec![Action::OpenAt(rel, at)]);
        assert_eq!(open_rel(&st), "Physics/Momentum.md");
        let text = &st.open_note.as_ref().unwrap().text;
        assert!(text.chars().skip(at).collect::<String>().starts_with("Vector algebra#Dot product"));
        refresh_linked_from(&mut st);
        assert_eq!(st.notes_ui.linked_from.rows[0].rel, "Physics/Vector algebra.md");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A new note with the same name doesn't take over links to the old
    /// one, a link that can't be rewritten shows a warning and stays red,
    /// and with updates off nothing is rewritten.
    #[test]
    fn links_keep_their_note_and_report_what_cant_be_fixed() {
        let root = std::env::temp_dir().join(format!("magnetite-links-problems-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        let math = st.notes.create_dir("", "Math").unwrap();
        let physics = st.notes.create_dir("", "Physics").unwrap();
        st.notes.create_note(&math, "Matrices", crate::notes::format::Format::Markdown, "").unwrap();
        st.notes.create_note(&physics, "Lab", crate::notes::format::Format::Markdown, "Uses [[Matrices]].").unwrap();
        // A note that isn't UTF-8 can't be rewritten safely.
        let odd = st.notes.abs("Physics/Odd.md").unwrap();
        std::fs::write(&odd, b"See [[Matrices]] \xff\n").unwrap();
        st.notes.scan();

        // Physics gets its own "Matrices": the name would now find it first.
        new_note(&mut st, Some(&physics), NewName::Fixed("Matrices"), crate::notes::format::Format::Markdown, "", Caret::Start).unwrap();
        assert_eq!(st.notes.read("Physics/Lab.md").unwrap(), "Uses [[Math/Matrices]].");
        let problems = &st.notes_ui.link_problems;
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].note, "Physics/Odd.md");
        assert_eq!(std::fs::read(&odd).unwrap(), b"See [[Matrices]] \xff\n");
        // Trying again fails the same way; Dismiss hides the warning.
        run(&mut st, vec![Action::RetryLinks]);
        assert_eq!(st.notes_ui.link_problems.len(), 1);
        run(&mut st, vec![Action::DismissLinkProblems]);
        assert!(st.notes_ui.link_problems.is_empty());

        // With updates off a rename rewrites nothing, and says so.
        st.settings.link_auto_update = false;
        st.notes_ui.rename = Some(Rename {
            rel: "Math/Matrices.md".into(), orig: "Matrices".into(), buf: "Linear maps".into(), focus: false,
        });
        commit_rename(&mut st);
        assert_eq!(st.notes.read("Physics/Lab.md").unwrap(), "Uses [[Math/Matrices]].");
        let now = resolve_link_note(&st, &parse_link("Math/Matrices"), "Physics/Lab.md");
        assert_ne!(now.as_deref(), Some("Math/Linear maps.md"));
        assert!(st.toasts.iter().any(|t| t.text.contains("updating links is off")));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A rename that rewrites links in a closed note keeps that note's
    /// automatic name working. A first-line rename that rewrites a link
    /// inside the renamed note reaches the disk before another note opens.
    #[test]
    fn rewrites_keep_automatic_names_and_reach_the_disk() {
        let root = std::env::temp_dir().join(format!("magnetite-links-auto-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        let math = st.notes.create_dir("", "Math").unwrap();
        let physics = st.notes.create_dir("", "Physics").unwrap();
        st.notes.create_note(&math, "B", crate::notes::format::Format::Markdown, "").unwrap();
        new_note(&mut st, Some(&physics), NewName::FirstLine(UNTITLED), crate::notes::format::Format::Markdown, "", Caret::Start).unwrap();
        edit(&mut st, "Alpha\nSee [[B]].");
        assert!(st.save_all());
        assert_eq!(open_rel(&st), "Physics/Alpha.md");
        new_note(&mut st, Some(&physics), NewName::FirstLine(UNTITLED), crate::notes::format::Format::Markdown, "", Caret::Start).unwrap();
        edit(&mut st, "Gamma\nAfter [[Alpha]].");
        assert!(st.save_all());
        assert_eq!(open_rel(&st), "Physics/Gamma.md");

        // Alpha takes the name "B": its own [[B]] would now open itself, so
        // it is rewritten to Math's B, and switching notes saves that.
        assert!(st.open_note("Physics/Alpha.md"));
        edit(&mut st, "B\nSee [[B]].");
        assert!(st.open_note("Physics/Gamma.md"));
        assert_eq!(st.notes.read("Physics/B.md").unwrap(), "B\nSee [[Math/B]].");

        // Gamma was rewritten while closed and still names itself.
        assert_eq!(st.open_note.as_ref().unwrap().text, "Gamma\nAfter [[B]].");
        assert!(st.store.auto_note_names.contains_key("Physics/Gamma.md"));
        edit(&mut st, "Delta\nAfter [[B]].");
        assert!(st.save_all());
        assert_eq!(open_rel(&st), "Physics/Delta.md");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A fix that has to wait follows its note through later renames, so
    /// trying again writes where the note is now.
    #[test]
    fn waiting_fixes_follow_later_renames() {
        let root = std::env::temp_dir().join(format!("magnetite-links-retarget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        let math = st.notes.create_dir("", "Math").unwrap();
        st.notes.create_dir("", "Physics").unwrap();
        st.notes.create_note(&math, "A", crate::notes::format::Format::Markdown, "").unwrap();
        let lab = st.notes.abs("Physics/Lab.md").unwrap();
        std::fs::write(&lab, b"See [[A]] \xff\n").unwrap();
        st.notes.scan();
        let rename = |st: &mut AppState, rel: &str, from: &str, to: &str| {
            st.notes_ui.rename = Some(Rename { rel: rel.into(), orig: from.into(), buf: to.into(), focus: false });
            commit_rename(st);
        };
        rename(&mut st, "Math/A.md", "A", "B");
        assert_eq!(st.notes_ui.link_problems.len(), 1);
        rename(&mut st, "Math/B.md", "B", "C");
        assert_eq!(st.notes_ui.link_problems[0].fixes[0].goal, "Math/C.md");

        std::fs::write(&lab, "See [[A]] fixed\n").unwrap();
        st.notes.scan();
        run(&mut st, vec![Action::RetryLinks]);
        assert_eq!(st.notes.read("Physics/Lab.md").unwrap(), "See [[C]] fixed\n");
        assert!(st.notes_ui.link_problems.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A folder that arrives nearer to a folder link, by a move or as a new
    /// folder, doesn't take the link: it is rewritten to the folder it named.
    #[test]
    fn folder_links_keep_their_folder() {
        let root = std::env::temp_dir().join(format!("magnetite-links-folders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        for (parent, name) in [("", "Topics"), ("", "Other"), ("Other", "Topics"), ("", "Class"), ("", "Lab")] {
            st.notes.create_dir(parent, name).unwrap();
        }
        st.notes.create_note("Class", "Index", crate::notes::format::Format::Markdown, "See [[Topics]], [[Topics/]] and [all](Topics/).").unwrap();
        st.notes.create_note("Lab", "Index", crate::notes::format::Format::Markdown, "See [[Topics]].").unwrap();

        finish_move(&mut st, "Other/Topics", "Class", None, None);
        assert!(st.notes.exists("Class/Topics"));
        // Links ending in `/` are rewritten too, and keep their slash.
        assert_eq!(st.notes.read("Class/Index.md").unwrap(), "See [[/Topics]], [[/Topics/]] and [all](../Topics/).");

        st.notes_ui.new_folder = Some(NewFolder { parent: "Lab".into(), kind: FolderKind::Folder, buf: "Topics".into(), focus: false });
        commit_new_folder(&mut st);
        assert!(st.notes.exists("Lab/Topics"));
        assert_eq!(st.notes.read("Lab/Index.md").unwrap(), "See [[/Topics]].");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A note named like a file is linked, listed and updated like any
    /// other note; a link to a real attachment is left alone.
    #[test]
    fn notes_named_like_files_are_linked_notes() {
        let root = std::env::temp_dir().join(format!("magnetite-links-file-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        let dir = st.notes.create_dir("", "Notes").unwrap();
        let report = st.notes.create_note(&dir, "Report.pdf", crate::notes::format::Format::Markdown, "").unwrap();
        assert_eq!(report, "Notes/Report.pdf.md");
        st.notes.create_note(&dir, "Index", crate::notes::format::Format::Markdown, "See [[Report.pdf]] and [[photo.png]].").unwrap();
        std::fs::write(st.notes.abs("Notes/photo.png").unwrap(), b"png").unwrap();
        st.notes.scan();
        links_before(&mut st);
        assert_eq!(st.notes_ui.links.backlinks(&report), ["Notes/Index.md"]);
        assert!(!st.notes_ui.links.broken("photo.png", "Notes/Index.md"));

        st.notes_ui.rename = Some(Rename { rel: report, orig: "Report.pdf".into(), buf: "Summary".into(), focus: false });
        commit_rename(&mut st);
        assert_eq!(st.notes.read("Notes/Index.md").unwrap(), "See [[Summary]] and [[photo.png]].");
        assert!(st.notes_ui.link_problems.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Renaming the open note rewrites its title heading. Anchors that
    /// named the old title, by its text or its slug, in wiki and Markdown
    /// links, in other notes and in the note itself, get the new one;
    /// anchors to other headings stay. A rename that leaves the heading as
    /// it was leaves the anchors as they were.
    #[test]
    fn anchors_to_the_title_heading_follow_a_rename() {
        let root = std::env::temp_dir().join(format!("magnetite-links-retitle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        let bio = st.notes.create_dir("", "Bio").unwrap();
        st.notes.create_note(&bio, "Cells", crate::notes::format::Format::Markdown, "# Cells\n\n## Parts\nUp: [[#Cells]], [top](#cells), [[Cells#Cells]]; [[#Parts]].\n").unwrap();
        st.notes
            .create_note(
                &bio,
                "Lab",
                crate::notes::format::Format::Markdown,
                "[[Cells#Cells]] [[Cells#cells]] [[Cells#Parts]] [[Cells#Cells|the top]]\n\
                 [a](Cells.md#Cells) [b](Cells.md#cells) [c](<Cells.md#Cells>) [d](Cells.md#parts)\n",
            )
            .unwrap();

        // From the breadcrumb, with the note open.
        assert!(st.open_note("Bio/Cells.md"));
        st.notes_ui.rename = Some(Rename { rel: "Bio/Cells.md".into(), orig: "Cells".into(), buf: "Cell biology".into(), focus: false });
        commit_rename(&mut st);
        assert_eq!(open_rel(&st), "Bio/Cell biology.md");
        assert_eq!(
            st.open_note.as_ref().unwrap().text,
            "# Cell biology\n\n## Parts\nUp: [[#Cell biology]], [top](#cell-biology), [[Cell biology#Cell biology]]; [[#Parts]].\n"
        );
        assert_eq!(
            st.notes.read("Bio/Lab.md").unwrap(),
            "[[Cell biology#Cell biology]] [[Cell biology#cell-biology]] [[Cell biology#Parts]] [[Cell biology#Cell biology|the top]]\n\
             [a](Cell%20biology.md#Cell%20biology) [b](Cell%20biology.md#cell-biology) [c](<Cell biology.md#Cell biology>) \
             [d](Cell%20biology.md#parts)\n"
        );
        assert!(st.notes_ui.link_problems.is_empty());
        assert!(st.save_all());
        refresh_index(&mut st);
        for dest in ["Cell biology#Cell biology", "Cell biology#cell-biology", "Cell%20biology.md#Cell%20biology", "<Cell biology.md#Cell biology>"] {
            assert!(!st.notes_ui.links.broken(dest, "Bio/Lab.md"), "{dest}");
        }

        // From the title field, a second time.
        st.notes_ui.title_for = Some("Bio/Cell biology.md".into());
        st.notes_ui.title_buf = "Biology".into();
        commit_title(&mut st);
        assert_eq!(open_rel(&st), "Bio/Biology.md");
        assert_eq!(
            st.open_note.as_ref().unwrap().text,
            "# Biology\n\n## Parts\nUp: [[#Biology]], [top](#biology), [[Biology#Biology]]; [[#Parts]].\n"
        );
        let lab = st.notes.read("Bio/Lab.md").unwrap();
        assert!(lab.starts_with("[[Biology#Biology]] [[Biology#biology]] [[Biology#Parts]] [[Biology#Biology|the top]]\n"), "{lab}");
        assert!(lab.contains("[a](Biology.md#Biology) [b](Biology.md#biology) [c](<Biology.md#Biology>) [d](Biology.md#parts)"), "{lab}");
        assert!(st.save_all());

        // Renamed while another note is open, the note keeps its heading, so
        // the open note's links keep their anchors.
        assert!(st.open_note("Bio/Lab.md"));
        st.notes_ui.rename = Some(Rename { rel: "Bio/Biology.md".into(), orig: "Biology".into(), buf: "Life".into(), focus: false });
        commit_rename(&mut st);
        assert!(st.notes.read("Bio/Life.md").unwrap().starts_with("# Biology\n"));
        let lab = &st.open_note.as_ref().unwrap().text;
        assert!(lab.starts_with("[[Life#Biology]] [[Life#biology]] [[Life#Parts]] [[Life#Biology|the top]]\n"), "{lab}");
        assert!(lab.contains("[a](Life.md#Biology) [b](Life.md#biology) [c](<Life.md#Biology>) [d](Life.md#parts)"), "{lab}");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A title ending in ` #` reads as a heading without those closing
    /// hashes, so anchors follow the heading's text, not the file name.
    #[test]
    fn anchors_follow_the_heading_text_not_the_file_name() {
        let root = std::env::temp_dir().join(format!("magnetite-links-retitle-hashes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        let bio = st.notes.create_dir("", "Bio").unwrap();
        st.notes.create_note(&bio, "Cells", crate::notes::format::Format::Markdown, "# Cells\nSee [[#Cells]].\n").unwrap();
        st.notes.create_note(&bio, "Lab", crate::notes::format::Format::Markdown, "[[Cells#Cells]] [[Cells#cells]]\n").unwrap();
        let rename = |st: &mut AppState, rel: &str, from: &str, to: &str| {
            st.notes_ui.rename = Some(Rename { rel: rel.into(), orig: from.into(), buf: to.into(), focus: false });
            commit_rename(st);
        };
        assert!(st.open_note("Bio/Cells.md"));
        // `# Cells #` still reads as the heading "Cells": anchors stay.
        rename(&mut st, "Bio/Cells.md", "Cells", "Cells #");
        assert_eq!(open_rel(&st), "Bio/Cells #.md");
        assert_eq!(st.open_note.as_ref().unwrap().text, "# Cells #\nSee [[#Cells]].\n");
        let lab = st.notes.read("Bio/Lab.md").unwrap();
        assert!(lab.contains("#Cells]] ") && lab.ends_with("#cells]]\n"), "{lab}");
        // And from there, anchors to "Cells" follow the next title.
        rename(&mut st, "Bio/Cells #.md", "Cells #", "Biology");
        assert_eq!(st.open_note.as_ref().unwrap().text, "# Biology\nSee [[#Biology]].\n");
        assert_eq!(st.notes.read("Bio/Lab.md").unwrap(), "[[Biology#Biology]] [[Biology#biology]]\n");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A rewrite that fails waits with the new title as its anchor; when the
    /// title changes again before the retry, the waiting anchor follows.
    #[test]
    fn waiting_anchor_fixes_follow_later_retitles() {
        let root = std::env::temp_dir().join(format!("magnetite-links-retitle-waiting-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        let bio = st.notes.create_dir("", "Bio").unwrap();
        st.notes.create_note(&bio, "Cells", crate::notes::format::Format::Markdown, "# Cells\n").unwrap();
        // A note that isn't UTF-8 can't be rewritten.
        let lab = st.notes.abs("Bio/Lab.md").unwrap();
        std::fs::write(&lab, b"See [[Cells#Cells]] \xff\n").unwrap();
        st.notes.scan();
        let rename = |st: &mut AppState, rel: &str, from: &str, to: &str| {
            st.notes_ui.rename = Some(Rename { rel: rel.into(), orig: from.into(), buf: to.into(), focus: false });
            commit_rename(st);
        };
        assert!(st.open_note("Bio/Cells.md"));
        rename(&mut st, "Bio/Cells.md", "Cells", "Cell biology");
        let waiting = |st: &AppState| {
            let f = &st.notes_ui.link_problems[0].fixes[0];
            (f.goal.clone(), parse_link(&f.to).anchor)
        };
        assert_eq!(waiting(&st), ("Bio/Cell biology.md".into(), Some("Cell biology".into())));
        rename(&mut st, "Bio/Cell biology.md", "Cell biology", "Biology");
        assert_eq!(st.open_note.as_ref().unwrap().text, "# Biology\n");
        assert_eq!(waiting(&st), ("Bio/Biology.md".into(), Some("Biology".into())));

        std::fs::write(&lab, "See [[Cells#Cells]] fixed\n").unwrap();
        st.notes.scan();
        run(&mut st, vec![Action::RetryLinks]);
        assert_eq!(st.notes.read("Bio/Lab.md").unwrap(), "See [[Biology#Biology]] fixed\n");
        assert!(st.notes_ui.link_problems.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// With link updates off, a rename that rewrites the title heading says
    /// that anchors to it stopped working, even where the note's name in
    /// the link still finds it.
    #[test]
    fn anchors_left_alone_are_reported() {
        let root = std::env::temp_dir().join(format!("magnetite-links-retitle-off-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        let bio = st.notes.create_dir("", "Bio").unwrap();
        st.notes.create_note(&bio, "Cells", crate::notes::format::Format::Markdown, "# Cells\nSee [[#Cells]].\n").unwrap();
        st.settings.link_auto_update = false;
        assert!(st.open_note("Bio/Cells.md"));
        st.notes_ui.rename = Some(Rename { rel: "Bio/Cells.md".into(), orig: "Cells".into(), buf: "Cell biology".into(), focus: false });
        commit_rename(&mut st);
        assert_eq!(st.open_note.as_ref().unwrap().text, "# Cell biology\nSee [[#Cells]].\n");
        assert!(st.toasts.iter().any(|t| t.text.starts_with("1 link in 1 note no longer leads")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn problems_for_one_note_merge() {
        let fix = |from: &str, to: &str| Fix {
            kind: crate::notes::markdown::LinkKind::Wiki,
            from: from.into(),
            to: to.into(),
            goal: format!("{to}.md"),
            folder: false,
            shown: None,
        };
        let failed = |fixes| LinkProblem { note: "Lab.md".into(), reason: "denied".into(), fixes, lost: Vec::new() };
        let lost = |dest: &str| LinkProblem { note: "Lab.md".into(), reason: String::new(), fixes: Vec::new(), lost: vec![dest.into()] };
        let mut all = Vec::new();
        add_problem(&mut all, failed(vec![fix("A", "B")]));
        add_problem(&mut all, failed(vec![fix("X", "Y"), fix("A", "C")]));
        add_problem(&mut all, lost("Q"));
        add_problem(&mut all, lost("Q"));
        add_problem(&mut all, lost("R"));
        assert_eq!(all.len(), 2);
        let tos: Vec<&str> = all[0].fixes.iter().map(|f| f.to.as_str()).collect();
        assert_eq!(tos, ["Y", "C"]);
        assert_eq!((all[1].links(), all[1].reason.as_str()), (2, "2 links now lead to different notes"));
    }

    #[test]
    fn snippets_show_links_as_text() {
        let text = "intro\n- [ ] Read [[Math/Calculus#Limits]] and [[B|the other]] today\nend";
        let at = text.find("[[Math").unwrap();
        assert_eq!(snippet(text, at), "Read Calculus \u{203a} Limits and the other today");
        assert_eq!(snippet("## See [[A", 7), "See [[A");
        assert!(links_as_text(&format!("{} [[one|One]] [[two|Two]]", "é".repeat(200))).ends_with("é One Two"));
        let long = format!("[[A]] {}", "é".repeat(400));
        let s = snippet(&long, 0);
        assert!(s.ends_with('\u{2026}') && s.len() <= 304);
    }
}
