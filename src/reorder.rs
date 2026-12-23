//! Drag to reorder in the sidebars: what is being dragged, where it would
//! land, and the line or outline that shows it.
//!
//! A row starts a drag with [`source`]. Rows that take a drop check it once
//! drawn (`drop_on_task_row`, `drop_on_calendar`): the pointer's place over
//! the row decides where the item goes, the indicator is painted above
//! everything in the sidebar, and the item moves when the pointer is let go
//! there. Esc or a release anywhere else cancels (egui drops the payload).
//! Notes have their own payload (`notes::ui::NoteDrag`) and tasks theirs
//! (`views::DragTask`), so the drops that already take them are untouched.

use eframe::egui::{self, Color32, Rect, Stroke};

use crate::customize::{NoteNav, TaskNav};
use crate::model::{At, Id};
use crate::state::AppState;

/// Something being dragged in the Tasks, Calendar or Notes sidebar (other
/// than a note, a folder of notes or a task).
#[derive(Clone, Debug, PartialEq)]
pub enum SidebarDrag {
    /// A smart list, or the Lists or Tags group, of the Tasks sidebar.
    TaskNav(TaskNav),
    /// An item of the Notes sidebar other than the notebooks.
    NoteNav(NoteNav),
    List(Id),
    /// A folder of lists.
    Folder(Id),
    /// A folder inside a list: the list and the folder.
    TaskFolder(Id, Id),
    Tag(String),
    Calendar(Id),
}

/// Where a dragged item lands, against the row under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    Before,
    After,
    /// Inside it (a folder).
    Into,
}

/// The part of a row of `rect` at height `y`: its top or bottom half, or,
/// for a row that can hold the item (`into`), its middle half for inside
/// and a quarter at each edge for before and after.
pub fn spot_at(rect: Rect, y: f32, into: bool) -> Spot {
    let t = (y - rect.top()) / rect.height().max(1.0);
    match (into, t) {
        (true, t) if t < 0.25 => Spot::Before,
        (true, t) if t > 0.75 => Spot::After,
        (true, _) => Spot::Into,
        (false, t) if t < 0.5 => Spot::Before,
        (false, _) => Spot::After,
    }
}

/// Whether the pointer is over `rect`, or the 1 pt gap at either edge (rows
/// are 2 pt apart, and the line between two rows mustn't flicker off).
pub fn over(ui: &egui::Ui, rect: Rect) -> bool {
    ui.rect_contains_pointer(rect.expand2(egui::vec2(0.0, 1.0)))
}

/// The pointer's height. The interaction position, like `over`'s: a touch
/// that lifts still has it in the frame it is released in.
fn pointer_y(ui: &egui::Ui) -> Option<f32> {
    ui.ctx().pointer_interact_pos().map(|p| p.y)
}

/// Make a sidebar row draggable: `response` (of a row that is only
/// clicked) senses drags too, and a drag that starts on it carries
/// `payload()` (made only then). Use the response returned for everything
/// else.
pub fn source(response: egui::Response, payload: impl FnOnce() -> SidebarDrag) -> egui::Response {
    let response = response.interact(egui::Sense::drag());
    if response.drag_started_by(egui::PointerButton::Primary) {
        egui::DragAndDrop::set_payload(&response.ctx, payload());
    }
    response
}

/// What is being dragged, if it is a sidebar item.
pub fn dragged(ctx: &egui::Context) -> Option<SidebarDrag> {
    egui::DragAndDrop::payload::<SidebarDrag>(ctx).map(|p| (*p).clone())
}

/// The pointer was let go this frame: a drop, if it is over a target.
fn released(ui: &egui::Ui) -> bool {
    ui.input(|i| i.pointer.any_released())
}

/// How a drop target shows where the item would go.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mark {
    /// A line at this height, from `x` to the row's right edge.
    Line { y: f32, x: f32, right: f32 },
    /// Around this rect: it goes inside.
    Outline(Rect),
}

/// Paint `mark` above the sidebar's rows (a row drawn after it can't cover
/// it), clipped to `ui`'s visible area.
pub fn paint(ui: &egui::Ui, mark: Mark, accent: Color32) {
    let layer = egui::LayerId::new(egui::Order::Foreground, ui.id().with("magnetite.drop_mark"));
    let painter = ui.ctx().layer_painter(layer).with_clip_rect(ui.clip_rect().expand(2.0));
    match mark {
        Mark::Line { y, x, right } => {
            painter.hline(x..=right, y, Stroke::new(2.0, accent));
            painter.circle_stroke(egui::pos2(x, y), 3.0, Stroke::new(2.0, accent));
        }
        Mark::Outline(rect) => {
            let radius = crate::theme::radius();
            painter.rect_filled(rect, radius, accent.gamma_multiply(0.15));
            painter.rect_stroke(rect, radius, Stroke::new(1.5, accent), egui::StrokeKind::Inside);
        }
    }
}

/// The line just above or below `rect`, in the gap between two rows.
pub fn line(rect: Rect, after: bool, x: f32) -> Mark {
    let y = if after { rect.bottom() + 1.0 } else { rect.top() - 1.0 };
    Mark::Line { y, x, right: rect.right() - 6.0 }
}

/// A label that follows the pointer while a sidebar item is dragged.
pub fn ghost(ctx: &egui::Context, text: &str, dot: Option<Color32>) {
    let Some(pos) = ctx.pointer_interact_pos() else { return };
    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("magnetite.sidebar_ghost")));
    let style = ctx.global_style();
    let visuals = &style.visuals;
    let color = visuals.text_color();
    let galley = painter.layout_no_wrap(crate::widgets::ellipsize(text, 40), egui::FontId::proportional(13.0), color);
    let lead = if dot.is_some() { 24.0 } else { 10.0 };
    let rect = Rect::from_min_size(pos + egui::vec2(14.0, 6.0), galley.size() + egui::vec2(lead + 10.0, 8.0));
    painter.rect_filled(rect, crate::theme::radius(), visuals.window_fill);
    painter.rect_stroke(rect, crate::theme::radius(), Stroke::new(1.0, visuals.widgets.noninteractive.bg_stroke.color), egui::StrokeKind::Inside);
    if let Some(c) = dot {
        painter.circle_filled(egui::pos2(rect.left() + 13.0, rect.center().y), 4.5, c);
    }
    painter.galley(rect.min + egui::vec2(lead, 4.0), galley, color);
}

/// While something is dragged near the top or bottom edge of a scrolled
/// sidebar, scroll it so rows out of view can be reached. `off`, `view` and
/// `content_h` are the scroll area's offset, height and content height
/// (last frame); it stops at the ends, so nothing repaints once there is
/// nothing left to scroll.
pub fn autoscroll(ui: &egui::Ui, off: f32, view: f32, content_h: f32) {
    const EDGE: f32 = 28.0;
    let Some(p) = ui.ctx().pointer_hover_pos() else { return };
    let clip = ui.clip_rect();
    if !clip.contains(p) || view <= 0.0 {
        return;
    }
    let speed = |dist: f32| 3.0 + 12.0 * ((EDGE - dist) / EDGE).clamp(0.0, 1.0);
    let delta = if p.y < clip.top() + EDGE && off > 0.0 {
        speed(p.y - clip.top()) // content moves down: reveals rows above
    } else if p.y > clip.bottom() - EDGE && off + view < content_h - 0.5 {
        -speed(clip.bottom() - p.y)
    } else {
        return;
    };
    ui.scroll_with_delta_animation(egui::vec2(0.0, delta), egui::style::ScrollAnimation::none());
    // Keep scrolling while the pointer rests at the edge.
    ui.ctx().request_repaint();
}

/// Run `body` in a vertical scroll area that scrolls by itself while a
/// sidebar item (or a task, onto a list) is dragged near its edges.
pub fn scrolled<R>(ui: &mut egui::Ui, id: &str, body: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let key = egui::Id::new((id, "magnetite.scroll_extent"));
    let (off, view, content_h) = ui.ctx().data(|d| d.get_temp::<(f32, f32, f32)>(key)).unwrap_or_default();
    let dragging = egui::DragAndDrop::has_any_payload(ui.ctx());
    let out = egui::ScrollArea::vertical().id_salt(id).auto_shrink([false, false]).show(ui, |ui| {
        let r = body(ui);
        if dragging {
            autoscroll(ui, off, view, content_h);
        }
        r
    });
    let extent = (out.state.offset.y, out.inner_rect.height(), out.content_size.y);
    ui.ctx().data_mut(|d| d.insert_temp(key, extent));
    out.inner
}

// ---------------------------------------------------------------------------
// Tasks sidebar
// ---------------------------------------------------------------------------

/// A Tasks sidebar row that takes drops.
#[derive(Clone, Debug, PartialEq)]
pub enum TaskRow {
    /// A smart list, or a group (`block` covers the group's rows).
    Nav(TaskNav),
    /// A list (`block` covers its folders while they are shown).
    List(Id),
    /// A folder inside a list: the list and the folder.
    TaskFolder(Id, Id),
    /// A folder (`block` covers its lists while it is open).
    Folder(Id),
    /// The "Lists" caption: a list dropped there goes to the top level.
    ListsCaption,
    Tag(String),
}

/// What a drop on the Tasks sidebar does.
#[derive(Clone, Debug, PartialEq)]
pub enum TaskDrop {
    /// Move a sidebar item before (or, with `true`, after) another.
    Nav(TaskNav, TaskNav, bool),
    List(Id, Option<Id>, At<Id>),
    Folder(Id, At<Id>),
    /// A folder inside a list (the first id), among that list's folders.
    TaskFolder(Id, Id, At<Id>),
    Tag(String, At<String>),
}

/// The drop `drag` would make onto `row`, and how to show it, for a pointer
/// at height `y`. `head` is the row itself, `block` the row and whatever
/// it holds below it (a group's or an open folder's rows; `head` for
/// others); `inside` says whether the pointer is over the head (else only
/// the block). `x` is where a line starts.
#[allow(clippy::too_many_arguments)]
pub fn task_drop(drag: &SidebarDrag, row: &TaskRow, head: Rect, block: Rect, inside: bool, y: f32, x: f32, folder_of: impl Fn(Id) -> Option<Option<Id>>) -> Option<(TaskDrop, Mark)> {
    let upper = inside && y < head.center().y;
    match (drag, row) {
        // Groups and folders: the top of the head puts it before, anywhere
        // else on the block after the whole block.
        (SidebarDrag::TaskNav(item), TaskRow::Nav(target)) if item != target => {
            Some((TaskDrop::Nav(*item, *target, !upper), if upper { line(head, false, x) } else { line(block, true, x) }))
        }
        (SidebarDrag::Folder(id), TaskRow::Folder(target)) if id != target => {
            Some((TaskDrop::Folder(*id, side(upper, *target)), if upper { line(head, false, x) } else { line(block, true, x) }))
        }
        (SidebarDrag::List(id), TaskRow::List(target)) if id != target => {
            let folder = folder_of(*target)?;
            Some((TaskDrop::List(*id, folder, side(upper, *target)), if upper { line(head, false, x) } else { line(block, true, x) }))
        }
        (SidebarDrag::TaskFolder(list, id), TaskRow::TaskFolder(of, target)) if list == of && id != target && inside => {
            Some((TaskDrop::TaskFolder(*list, *id, side(upper, *target)), line(head, !upper, x)))
        }
        (SidebarDrag::List(id), TaskRow::Folder(target)) if inside => {
            Some((TaskDrop::List(*id, Some(*target), At::End), Mark::Outline(head.shrink2(egui::vec2(1.0, 0.0)))))
        }
        (SidebarDrag::List(id), TaskRow::ListsCaption) if inside => Some((TaskDrop::List(*id, None, At::Start), line(head, true, x))),
        (SidebarDrag::Tag(tag), TaskRow::Tag(target)) if !crate::model::tag_eq(tag, target) && inside => {
            Some((TaskDrop::Tag(tag.clone(), side(upper, target.clone())), line(head, !upper, x)))
        }
        _ => None,
    }
}

/// Before `target` for the upper half of a row, else after it.
fn side<T>(upper: bool, target: T) -> At<T> {
    if upper {
        At::Before(target)
    } else {
        At::After(target)
    }
}

/// Make `drop` (the user let go). Returns whether anything moved.
pub fn apply_task_drop(st: &mut AppState, drop: TaskDrop) -> bool {
    match drop {
        TaskDrop::Nav(item, target, after) => {
            let layout = st.settings.task_sidebar.with_moved(item, target, after);
            let changed = layout != st.settings.task_sidebar;
            if changed {
                st.settings.task_sidebar = layout;
                st.settings_dirty = true;
            }
            changed
        }
        TaskDrop::List(id, folder, at) => {
            let moved_in = st.store.list(id).is_some_and(|l| l.folder != folder);
            let changed = st.store.place_list(id, folder, at);
            if changed && moved_in {
                if let Some(f) = folder.and_then(|f| st.store.folder_mut(f)) {
                    // Show where it went.
                    f.collapsed = false;
                }
            }
            changed
        }
        TaskDrop::Folder(id, at) => st.store.place_folder(id, at),
        TaskDrop::TaskFolder(list, id, at) => st.store.place_task_folder(list, id, at),
        TaskDrop::Tag(tag, at) => st.store.place_tag(&tag, at),
    }
}

/// Check a drop on a Tasks sidebar row once it (and, for a group or a
/// folder, what it holds) is drawn: show where the dragged item would go
/// and move it there when the pointer is let go. See [`task_drop`].
pub fn drop_on_task_row(ui: &egui::Ui, st: &mut AppState, row: impl FnOnce() -> TaskRow, head: Rect, block: Rect, x: f32) {
    let Some(drag) = dragged(ui.ctx()) else { return };
    if !over(ui, block.union(head)) {
        return;
    }
    let row = row();
    let Some(y) = pointer_y(ui) else { return };
    let inside = over(ui, head);
    let lists = &st.store;
    let Some((drop, mark)) = task_drop(&drag, &row, head, block, inside, y, x, |l| lists.list(l).map(|l| l.folder)) else { return };
    paint(ui, mark, ui.visuals().hyperlink_color);
    if released(ui) {
        egui::DragAndDrop::clear_payload(ui.ctx());
        apply_task_drop(st, drop);
    }
}

/// The text and colour dot of the dragged Tasks or Calendar sidebar item,
/// for its ghost.
pub fn label_of(st: &AppState, drag: &SidebarDrag) -> Option<(String, Option<Color32>)> {
    use crate::customize::LayoutItem;
    Some(match drag {
        SidebarDrag::TaskNav(item) => (item.label().to_owned(), None),
        SidebarDrag::NoteNav(item) => (item.label().to_owned(), None),
        SidebarDrag::List(id) => {
            let l = st.store.list(*id)?;
            (l.name.clone(), Some(crate::theme::rgb(l.color)))
        }
        SidebarDrag::Folder(id) => (st.store.folder(*id)?.name.clone(), None),
        SidebarDrag::TaskFolder(list, id) => (st.store.task_folder(*list, *id)?.name.clone(), None),
        SidebarDrag::Tag(tag) => (format!("#{tag}"), Some(crate::theme::rgb(st.store.tag_color(tag)))),
        SidebarDrag::Calendar(id) => {
            let c = st.events.calendar(*id)?;
            (c.name.clone(), Some(crate::theme::rgb(c.color)))
        }
    })
}

/// Paint the ghost of the dragged sidebar item, if one is dragged.
pub fn ghost_of_dragged(ctx: &egui::Context, st: &AppState) {
    if let Some((text, dot)) = dragged(ctx).and_then(|d| label_of(st, &d)) {
        ghost(ctx, &text, dot);
    }
}

// ---------------------------------------------------------------------------
// Calendar and Notes sidebars
// ---------------------------------------------------------------------------

/// Check a drop on a calendar's row: another calendar of the same kind
/// (your own, or subscribed) goes before or after it.
pub fn drop_on_calendar(ui: &egui::Ui, st: &mut AppState, id: Id, rect: Rect) {
    let Some(SidebarDrag::Calendar(dragged_id)) = dragged(ui.ctx()) else { return };
    if dragged_id == id || !over(ui, rect) {
        return;
    }
    let same_kind = st.events.calendar(dragged_id).map(|c| c.read_only()) == st.events.calendar(id).map(|c| c.read_only());
    let Some(y) = pointer_y(ui).filter(|_| same_kind) else { return };
    let after = spot_at(rect, y, false) == Spot::After;
    paint(ui, line(rect, after, rect.left() + crate::widgets::NAV_LABEL_X - 8.0), ui.visuals().hyperlink_color);
    if released(ui) {
        egui::DragAndDrop::clear_payload(ui.ctx());
        st.events.place_calendar(dragged_id, if after { At::After(id) } else { At::Before(id) });
    }
}

/// Check a drop on a Notes sidebar item's row: another item goes before or
/// after it (the order is Settings > Layout's).
pub fn drop_on_note_nav(ui: &egui::Ui, st: &mut AppState, item: NoteNav, rect: Rect) {
    let Some(SidebarDrag::NoteNav(dragged_item)) = dragged(ui.ctx()) else { return };
    if dragged_item == item || !over(ui, rect) {
        return;
    }
    let Some(y) = pointer_y(ui) else { return };
    let after = spot_at(rect, y, false) == Spot::After;
    paint(ui, line(rect, after, rect.left() + crate::widgets::NAV_LABEL_X - 8.0), ui.visuals().hyperlink_color);
    if released(ui) {
        egui::DragAndDrop::clear_payload(ui.ctx());
        let layout = st.settings.note_sidebar.with_moved(dragged_item, item, after);
        if layout != st.settings.note_sidebar {
            st.settings.note_sidebar = layout;
            st.settings_dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Smart;

    fn rect(top: f32) -> Rect {
        Rect::from_min_size(egui::pos2(0.0, top), egui::vec2(200.0, 28.0))
    }

    #[test]
    fn halves_and_quarters_of_a_row() {
        let r = rect(100.0);
        assert_eq!(spot_at(r, 101.0, false), Spot::Before);
        assert_eq!(spot_at(r, 113.0, false), Spot::Before);
        assert_eq!(spot_at(r, 115.0, false), Spot::After);
        assert_eq!(spot_at(r, 105.0, true), Spot::Before);
        assert_eq!(spot_at(r, 114.0, true), Spot::Into);
        assert_eq!(spot_at(r, 125.0, true), Spot::After);
        // A row with no height never divides by zero.
        assert_eq!(spot_at(Rect::from_min_size(egui::pos2(0.0, 5.0), egui::Vec2::ZERO), 5.0, false), Spot::Before);
        assert_eq!(spot_at(Rect::from_min_size(egui::pos2(0.0, 5.0), egui::Vec2::ZERO), 6.0, true), Spot::After);
    }

    #[test]
    fn a_list_goes_before_or_after_another_in_that_ones_folder() {
        let head = rect(100.0);
        let folder_of = |l: Id| (l == 7).then_some(Some(3));
        let (drop, mark) = task_drop(&SidebarDrag::List(1), &TaskRow::List(7), head, head, true, 105.0, 20.0, folder_of).unwrap();
        assert_eq!(drop, TaskDrop::List(1, Some(3), At::Before(7)));
        assert_eq!(mark, Mark::Line { y: 99.0, x: 20.0, right: 194.0 });
        let (drop, _) = task_drop(&SidebarDrag::List(1), &TaskRow::List(7), head, head, true, 120.0, 20.0, folder_of).unwrap();
        assert_eq!(drop, TaskDrop::List(1, Some(3), At::After(7)));
        // Not onto itself, nor onto a list that is gone.
        assert!(task_drop(&SidebarDrag::List(7), &TaskRow::List(7), head, head, true, 105.0, 20.0, folder_of).is_none());
        assert!(task_drop(&SidebarDrag::List(1), &TaskRow::List(8), head, head, true, 105.0, 20.0, folder_of).is_none());
    }

    #[test]
    fn a_list_on_a_folder_goes_in_and_on_the_caption_to_the_top() {
        let head = rect(100.0);
        let none = |_| None;
        let (drop, mark) = task_drop(&SidebarDrag::List(1), &TaskRow::Folder(3), head, head, true, 101.0, 20.0, none).unwrap();
        assert_eq!(drop, TaskDrop::List(1, Some(3), At::End));
        assert!(matches!(mark, Mark::Outline(_)));
        let (drop, _) = task_drop(&SidebarDrag::List(1), &TaskRow::ListsCaption, head, head, true, 101.0, 20.0, none).unwrap();
        assert_eq!(drop, TaskDrop::List(1, None, At::Start));
        // Only over the folder's own row, not the lists under it.
        assert!(task_drop(&SidebarDrag::List(1), &TaskRow::Folder(3), head, rect(100.0).union(rect(160.0)), false, 150.0, 20.0, none).is_none());
    }

    #[test]
    fn a_folder_goes_before_the_top_of_another_or_after_its_lists() {
        let head = rect(100.0);
        let block = head.union(rect(160.0));
        let none = |_| None;
        let (drop, mark) = task_drop(&SidebarDrag::Folder(2), &TaskRow::Folder(3), head, block, true, 104.0, 20.0, none).unwrap();
        assert_eq!(drop, TaskDrop::Folder(2, At::Before(3)));
        assert_eq!(mark, Mark::Line { y: 99.0, x: 20.0, right: 194.0 });
        let (drop, mark) = task_drop(&SidebarDrag::Folder(2), &TaskRow::Folder(3), head, block, false, 170.0, 20.0, none).unwrap();
        assert_eq!(drop, TaskDrop::Folder(2, At::After(3)));
        assert_eq!(mark, Mark::Line { y: 189.0, x: 20.0, right: 194.0 });
    }

    #[test]
    fn sidebar_items_and_tags_move_among_their_own_kind() {
        let head = rect(100.0);
        let none = |_| None;
        let today = TaskNav::Smart(Smart::Today);
        let (drop, _) = task_drop(&SidebarDrag::TaskNav(TaskNav::Tags), &TaskRow::Nav(today), head, head, true, 101.0, 20.0, none).unwrap();
        assert_eq!(drop, TaskDrop::Nav(TaskNav::Tags, today, false));
        let (drop, _) = task_drop(&SidebarDrag::Tag("Work".into()), &TaskRow::Tag("home".into()), head, head, true, 120.0, 20.0, none).unwrap();
        assert_eq!(drop, TaskDrop::Tag("Work".into(), At::After("home".into())));
        // A tag isn't moved onto itself, in any case.
        assert!(task_drop(&SidebarDrag::Tag("Work".into()), &TaskRow::Tag("work".into()), head, head, true, 120.0, 20.0, none).is_none());
        // Kinds don't mix.
        assert!(task_drop(&SidebarDrag::List(1), &TaskRow::Tag("work".into()), head, head, true, 120.0, 20.0, none).is_none());
        assert!(task_drop(&SidebarDrag::Folder(1), &TaskRow::List(2), head, head, true, 120.0, 20.0, |_| Some(None)).is_none());
        assert!(task_drop(&SidebarDrag::Calendar(1), &TaskRow::Nav(today), head, head, true, 120.0, 20.0, none).is_none());
    }
}
