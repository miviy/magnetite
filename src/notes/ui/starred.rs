//! The Starred section of the sidebar, and pinning and starring notes. What
//! is marked is `NoteStore`'s (`notes::marks`).

use eframe::egui::{self, pos2, vec2, FontId, Rect, Sense};

use super::*;
use crate::customize::LayoutItem;

/// The most of the window's height the section takes: it scrolls past that,
/// so the notebooks keep their room.
const MAX_SHARE: f32 = 0.3;

#[derive(Default)]
pub(super) struct Section {
    closed: bool,
    /// The rename under way is in its row here, not in the tree.
    pub(super) renaming: bool,
    /// Scroll offset and height, last frame.
    scroll: (f32, f32),
}

pub(crate) fn pin(st: &mut AppState, rel: &str, on: bool) {
    if st.notes.set_pinned(rel, on) {
        st.notes_ui.scroll_to = Some(rel.to_owned());
        st.toast(format!("{} \u{201c}{}\u{201d}", if on { "Pinned" } else { "Unpinned" }, st.notes.label(rel)));
    }
}

pub(crate) fn star(st: &mut AppState, rel: &str, on: bool) {
    if st.notes.set_starred(rel, on) {
        let hidden = on && !st.settings.note_sidebar.shown::<NoteNav>().contains(&NoteNav::Starred);
        let hint = if hidden { ". The Starred section is hidden; show it in Settings > Layout" } else { "" };
        st.toast(format!("{} \u{201c}{}\u{201d}{hint}", if on { "Starred" } else { "Unstarred" }, st.notes.label(rel)));
    }
}

/// The open note, for the shortcuts and the command palette.
fn open_rel(st: &mut AppState) -> Option<String> {
    let rel = st.open_note.as_ref().map(|n| n.rel.clone());
    if rel.is_none() && st.outside.is_some() {
        st.toast("Only notes in your Notes database can be pinned or starred. Copy this document into your notes first.");
    }
    rel
}

pub(crate) fn toggle_open_pin(st: &mut AppState) {
    if let Some(rel) = open_rel(st) {
        let on = !st.notes.marks.is_pinned(&rel);
        pin(st, &rel, on);
    }
}

pub(crate) fn toggle_open_star(st: &mut AppState) {
    if let Some(rel) = open_rel(st) {
        let on = !st.notes.marks.is_starred(&rel);
        star(st, &rel, on);
    }
}

/// The starred notes under their caption; nothing while there are none (or,
/// with a filter, none that match).
pub(super) fn section(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette, actions: &mut Vec<Action>) {
    let needle = st.notes_ui.filter.trim().to_lowercase();
    let needle = crate::notes::store::display_name(&needle);
    let filtering = !needle.is_empty();
    let notes: Vec<&NoteEntry> = st.notes.starred().filter(|e| !filtering || contains_ci(&e.label(), &needle)).collect();
    if notes.is_empty() {
        return;
    }
    let open = filtering || !st.notes_ui.starred.closed;
    let caption = caption(ui, open, notes.len(), pal);
    if open {
        let graph_shown = st.notes_ui.graph.shown;
        let nui = &mut st.notes_ui;
        let rc = RowCtx {
            entries: &st.notes.entries,
            marks: &st.notes.marks,
            titles: &st.notes.titles,
            root: &st.notes.root,
            expanded: &nui.expanded,
            current: None,
            open_rel: st.open_note.as_ref().filter(|_| !graph_shown).map(|n| n.rel.as_str()),
            pal,
            filtering,
            dragging: egui::DragAndDrop::has_payload_of_type::<NoteDrag>(ui.ctx()),
            now: SystemTime::now(),
            tasks_on: st.settings.tasks_section,
            default_format: st.settings.note_kind().note_format(),
        };
        let rename = if nui.starred.renaming { &mut nui.rename } else { &mut None };
        let rels: Vec<&str> = notes.iter().map(|e| e.rel.as_str()).collect();
        let step = ROW_H + ui.spacing().item_spacing.y;
        let (off, view) = nui.starred.scroll;
        let max_h = (ui.ctx().content_rect().height() * MAX_SHARE).max(3.0 * step);
        let out = egui::ScrollArea::vertical().id_salt("notes_starred").auto_shrink([false, true]).max_height(max_h).show_rows(ui, ROW_H, notes.len(), |ui, range| {
            for e in notes.get(range).unwrap_or_default() {
                row(ui, e, &rc, &rels, rename, actions);
            }
            if rc.dragging {
                crate::reorder::autoscroll(ui, off, view, notes.len() as f32 * step);
            }
        });
        nui.starred.scroll = (out.state.offset.y, out.inner_rect.height());
    }
    if caption.clicked() {
        st.notes_ui.starred.closed = open;
    }
    let caption = crate::reorder::source(caption, || crate::reorder::SidebarDrag::NoteNav(NoteNav::Starred));
    crate::reorder::drop_on_note_nav(ui, st, NoteNav::Starred, caption.rect);
    hide_menu(&caption, st, NoteNav::Starred);
}

/// Drawn like a notebook's row.
fn caption(ui: &mut egui::Ui, open: bool, count: usize, pal: &Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
    let label = NoteNav::Starred.label();
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, label));
    if ui.is_rect_visible(rect) {
        crate::widgets::paint_item_bg(ui, rect, false, resp.hovered() || resp.has_focus());
        let (painter, cy) = (ui.painter(), rect.center().y);
        tree_mark(painter, rect.left_center(), Some(open), NoteNav::Starred.icon(), pal.muted);
        let color = ui.visuals().text_color();
        painter.text(pos2(rect.left() + crate::widgets::NAV_LABEL_X, cy), Align2::LEFT_CENTER, label, theme::bold(14.0), color);
        painter.text(pos2(rect.right() - 9.0, cy), Align2::RIGHT_CENTER, count, FontId::proportional(12.0), pal.muted);
    }
    resp.on_hover_text("The notes you starred, wherever they are. Click to show or hide them.")
}

/// A starred note. `rels`: the ones listed, in order.
fn row(ui: &mut egui::Ui, e: &NoteEntry, rc: &RowCtx, rels: &[&str], rename: &mut Option<Rename>, actions: &mut Vec<Action>) {
    if let Some(r) = rename.as_mut().filter(|r| r.rel == e.rel) {
        rename_row(ui, e, rc, r, INDENT, actions);
        return;
    }
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click_and_drag());
    if resp.drag_started() {
        resp.dnd_set_drag_payload(NoteDrag(e.rel.clone()));
    }
    // A note dropped here goes before or after this one, starred if it
    // wasn't. (Not while a filter hides the ones between.)
    if rc.dragging && !rc.filtering && crate::reorder::over(ui, rect) {
        let note = egui::DragAndDrop::payload::<NoteDrag>(ui.ctx())
            .filter(|p| p.0 != e.rel && rc.entries.iter().any(|x| !x.is_dir && x.rel == p.0));
        if let Some(p) = note {
            let y = ui.ctx().pointer_interact_pos().map_or(rect.top(), |p| p.y);
            let after = crate::reorder::spot_at(rect, y, false) == crate::reorder::Spot::After;
            crate::reorder::paint(ui, crate::reorder::line(rect, after, rect.left() + INDENT + 14.0), rc.pal.accent);
            if ui.input(|i| i.pointer.any_released()) {
                egui::DragAndDrop::clear_payload(ui.ctx());
                let beside = e.rel.clone();
                actions.push(Action::PlaceStarred(p.0.clone(), if after { At::After(beside) } else { At::Before(beside) }));
            }
        }
    }
    let is_open = rc.open_rel == Some(e.rel.as_str());
    if ui.is_rect_visible(rect) {
        if is_open || (resp.hovered() && !rc.dragging) {
            crate::widgets::paint_item_bg(ui, rect, is_open, true);
        }
        paint_row(ui, rect, e, is_open, rc);
    }
    if resp.clicked() {
        actions.push(Action::Open(e.rel.clone()));
    }
    if resp.double_clicked() {
        actions.push(Action::RenameStarred(e.rel.clone(), e.name.clone()));
    }
    resp.context_menu(|ui| actions_menu(ui, |ui| item_menu(ui, e, rc, Some(rels), actions)));
    if !rc.dragging {
        resp.on_hover_ui(|ui| row_tooltip(ui, e, rc));
    }
}

/// The note's icon and name, and the folder it is in at the right if both fit.
fn paint_row(ui: &egui::Ui, rect: Rect, e: &NoteEntry, is_open: bool, rc: &RowCtx) {
    let pal = rc.pal;
    let (painter, cy) = (ui.painter(), rect.center().y);
    let origin = rect.left_center() + vec2(INDENT, 0.0);
    tree_mark(painter, origin, None, entry_icon(e), if is_open { pal.accent } else { pal.muted });
    let x = origin.x + crate::widgets::NAV_LABEL_X;
    let color = if is_open { ui.visuals().strong_text_color() } else { ui.visuals().text_color() };
    let font = FontId::proportional(14.0);
    let room = rect.right() - 6.0 - x;
    let folder = parent_rel(&e.rel);
    if !folder.is_empty() {
        let name_w = painter.layout_no_wrap(e.label().into_owned(), font.clone(), color).size().x;
        let folder = painter.layout_no_wrap(rc.titles.folder_label(folder).to_owned(), FontId::proportional(12.0), pal.muted);
        if name_w + 12.0 + folder.size().x <= room {
            painter.galley(pos2(rect.right() - 9.0 - folder.size().x, cy - folder.size().y / 2.0), folder, pal.muted);
        }
    }
    paint_label(painter, pos2(x, cy), &e.name, e.shown_ext(), font, color, pal.muted, room);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{Storage, NOTE_MARKS_FILE, SETTINGS_DIR};

    fn state(tag: &str, notes: &[(&str, &str)]) -> (PathBuf, AppState) {
        let root = std::env::temp_dir().join(format!("magnetite-marks-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        for (dir, name) in notes {
            if !dir.is_empty() && !st.notes.exists(dir) {
                st.notes.create_dir("", dir).unwrap();
            }
            st.notes.create_note(dir, name, Format::Markdown, &format!("text of {name}")).unwrap();
        }
        (root, st)
    }

    fn tree(st: &AppState) -> String {
        st.notes.entries.iter().map(|e| e.rel.as_str()).collect::<Vec<_>>().join(", ")
    }

    fn starred(st: &AppState) -> String {
        st.notes.starred().map(|e| e.rel.as_str()).collect::<Vec<_>>().join(", ")
    }

    #[test]
    fn a_pin_puts_a_note_first_in_its_folder_and_unpinning_puts_it_back() {
        let (root, mut st) = state("pin", &[("CS", "A"), ("CS", "B"), ("CS", "C"), ("", "Loose")]);
        st.notes.create_dir("CS", "Labs").unwrap();
        // The user's own order, set before.
        assert!(st.notes.place("CS/C.md", At::Before("A.md")));
        let before = "CS, CS/Labs, CS/C.md, CS/A.md, CS/B.md, Loose.md";
        assert_eq!(tree(&st), before);
        pin(&mut st, "CS/B.md", true);
        assert_eq!(tree(&st), "CS, CS/B.md, CS/Labs, CS/C.md, CS/A.md, Loose.md");
        pin(&mut st, "Loose.md", true);
        assert_eq!(tree(&st), "Loose.md, CS, CS/B.md, CS/Labs, CS/C.md, CS/A.md", "above the notebooks too");
        // Reordering the rest while it is pinned leaves its own place alone.
        assert!(st.notes.place("CS/A.md", At::Before("C.md")));
        assert_eq!(tree(&st), "Loose.md, CS, CS/B.md, CS/Labs, CS/A.md, CS/C.md");
        pin(&mut st, "CS/B.md", false);
        pin(&mut st, "Loose.md", false);
        assert_eq!(tree(&st), "CS, CS/Labs, CS/A.md, CS/C.md, CS/B.md, Loose.md");
        // Folders and notes that aren't there can't be marked.
        assert!(!st.notes.set_pinned("CS", true) && !st.notes.set_starred("Gone.md", true));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pinned_notes_are_ordered_among_themselves() {
        let (root, mut st) = state("order", &[("", "A"), ("", "B"), ("", "C"), ("", "D")]);
        for rel in ["B.md", "D.md"] {
            pin(&mut st, rel, true);
        }
        assert_eq!(tree(&st), "B.md, D.md, A.md, C.md");
        assert!(st.notes.place("D.md", At::Before("B.md")));
        assert_eq!(tree(&st), "D.md, B.md, A.md, C.md");
        // Dropped just past the last pinned note: first of the others.
        assert!(st.notes.place("C.md", At::After("B.md")));
        assert_eq!(tree(&st), "D.md, B.md, C.md, A.md");
        assert!(!st.notes.place("C.md", At::Start), "it can't go above them");
        assert!(!st.notes.place("B.md", At::End), "nor a pinned one below the others");
        assert_eq!(tree(&st), "D.md, B.md, C.md, A.md");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn drops_never_show_a_place_a_note_wont_take() {
        let (root, mut st) = state("drops", &[("", "A"), ("", "B"), ("", "C"), ("", "D"), ("Art", "X")]);
        for rel in ["A.md", "B.md"] {
            pin(&mut st, rel, true);
        }
        assert_eq!(tree(&st), "A.md, B.md, Art, Art/X.md, C.md, D.md");
        let r = Rect::from_min_size(Pos2::new(0.0, 100.0), vec2(200.0, 28.0));
        let drop = |src: &str, on: &str, y: f32| {
            let e = st.notes.entries.iter().find(|e| e.rel == on).unwrap();
            note_drop(&st.notes.entries, &st.notes.marks, src, e, r, y, e.is_dir, false)
        };
        let place = |at: At<&str>| Some(NoteDrop::Place(String::new(), at.map(str::to_owned)));
        let (top, bottom) = (101.0, 127.0);
        // Among its own kind.
        assert_eq!(drop("B.md", "A.md", top), place(At::Before("A.md")));
        assert_eq!(drop("D.md", "C.md", top), place(At::Before("C.md")));
        // At the line between the two, from either side.
        assert_eq!(drop("D.md", "B.md", bottom), place(At::After("B.md")));
        assert_eq!(drop("A.md", "Art", top), place(At::Before("Art")));
        // Past it: no place there.
        assert_eq!(drop("D.md", "B.md", top), None);
        assert_eq!(drop("D.md", "A.md", bottom), None);
        assert_eq!(drop("A.md", "C.md", top), None);
        // From another folder it still moves in.
        assert_eq!(drop("Art/X.md", "A.md", top), Some(NoteDrop::Into(String::new())));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn marks_follow_renames_moves_the_trash_and_the_archive_and_last() {
        let (root, mut st) = state("follow", &[("CS", "Alpha"), ("CS", "Beta"), ("Art", "Gamma")]);
        pin(&mut st, "CS/Beta.md", true);
        for rel in ["Art/Gamma.md", "CS/Beta.md"] {
            star(&mut st, rel, true);
        }
        assert_eq!(starred(&st), "Art/Gamma.md, CS/Beta.md");
        let own = crate::notes::marks::NoteOwn { font_size: Some(22.0), ..Default::default() };
        assert!(st.notes.set_own("CS/Beta.md", own));
        assert_eq!(rename_item(&mut st, "CS/Beta.md", "Bravo").unwrap(), "CS/Bravo.md");
        assert_eq!(move_into(&mut st, "CS/Bravo.md", "Art").unwrap(), "Art/Bravo.md");
        assert_eq!(rename_item(&mut st, "Art", "Design").unwrap(), "Design");
        assert_eq!(tree(&st), "CS, CS/Alpha.md, Design, Design/Bravo.md, Design/Gamma.md");
        assert_eq!(starred(&st), "Design/Gamma.md, Design/Bravo.md");
        // With its folder, to the trash and back.
        send_to_trash(&mut st, "Design").unwrap();
        assert_eq!(starred(&st), "");
        // Marking another note meanwhile doesn't drop them.
        star(&mut st, "CS/Alpha.md", true);
        let trashed = st.notes.trash_items()[0].0.clone();
        restore(&mut st, &trashed);
        assert_eq!(starred(&st), "Design/Gamma.md, Design/Bravo.md, CS/Alpha.md");
        assert!(st.notes.marks.is_pinned("Design/Bravo.md"));
        assert_eq!(st.notes.marks.own("Design/Bravo.md"), own);
        // To the archive and back.
        let key = crate::archive::Key::note(&st.notes, "Design/Bravo.md").unwrap();
        st.notes.moved = false;
        crate::archive::quick(&mut st, std::slice::from_ref(&key));
        assert!(st.notes.moved, "so its marks are saved at once");
        assert_eq!(starred(&st), "Design/Gamma.md, CS/Alpha.md");
        star(&mut st, "CS/Alpha.md", false);
        archive_names(&mut st, vec![("Design/Bravo.md".to_owned(), "Design/Bravo.md".to_owned())], true);
        assert!(st.notes.marks.is_pinned("Design/Bravo.md") && st.notes.marks.is_starred("Design/Bravo.md"));
        assert_eq!(st.notes.marks.own("Design/Bravo.md"), own);
        // Saved, and read back by the next launch.
        assert!(st.save_all());
        assert!(root.join(SETTINGS_DIR).join(NOTE_MARKS_FILE).is_file());
        let again = AppState::new(Storage::new(root.clone()));
        assert_eq!(again.notes.marks, st.notes.marks);
        assert_eq!(starred(&again), "Design/Gamma.md");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_new_note_doesnt_take_the_marks_of_one_deleted_for_good() {
        let (root, mut st) = state("gone", &[("", "A"), ("", "B")]);
        for rel in ["A.md", "B.md"] {
            pin(&mut st, rel, true);
        }
        send_to_trash(&mut st, "A.md").unwrap();
        let name = st.notes.trash_items()[0].0.clone();
        let id = st.notes.trash_identity(&name).unwrap();
        crate::notes::ui::delete_trashed(&mut st, &[(name.clone(), id)]).unwrap();
        assert!(!st.notes.marks.is_pinned(&format!("{}/{name}", crate::notes::store::TRASH_DIR)));
        // Deleted by another app.
        std::fs::remove_file(st.notes.abs("B.md").unwrap()).unwrap();
        st.notes.scan();
        for name in ["A", "B"] {
            let rel = st.notes.create_note("", name, Format::Markdown, "").unwrap();
            assert!(!st.notes.marks.is_pinned(&rel));
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
