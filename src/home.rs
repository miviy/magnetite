//! What the home pages of Tasks, Calendar and Notes share: the page itself,
//! its one or two columns, the Customize menu, and the rows of tasks.
//!
//! A home page is a list of sections (`customize::HomeSection`) that can be
//! hidden and reordered. Each belongs to the main column or to the narrower
//! one beside it, so moving one always shows. A section with nothing in it
//! isn't drawn. Ids come from the `ui` a page is drawn in, so the same page
//! can be on screen twice.

use chrono::NaiveDateTime;
use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{self, pos2, vec2, Color32, CursorIcon, FontId, Rect, RichText, Sense, Stroke, Ui};

use crate::customize::{HomeSection, SidebarLayout};
use crate::icons::{self, Icon};
use crate::model::{Id, Settings};
use crate::settings_ui::{order_list, ListEdit};
use crate::state::{AppState, Section, Selection};
use crate::theme::{self, Palette};
use crate::views::{self, DragTask};
use crate::widgets;

/// A page's text is never wider than this.
const PAGE_W: f32 = 980.0;
/// From this width on there are two columns.
const RAIL_MIN: f32 = 700.0;
pub const RAIL_W: f32 = 236.0;
const RAIL_GAP: f32 = 36.0;
pub const SECTION_GAP: f32 = 24.0;
/// A header with less room than this puts its buttons under the title.
pub const NARROW: f32 = 465.0;
/// With less, the Customize button is only an icon.
const WIDE: f32 = 620.0;
pub const CAPTION_H: f32 = 24.0;
pub const ROW_H: f32 = 32.0;
/// How far the fill of a row goes past its text.
const BLEED: f32 = 8.0;
/// A task stays this long after it is checked, so the next one doesn't slide
/// under the pointer at once.
const LINGER_SECS: f64 = 1.2;

/// Whether the section on screen shows a home page of this module's, which
/// has its own margins (as Notes always has).
pub fn shown(st: &AppState) -> bool {
    match st.section {
        Section::Tasks => st.selection == Selection::Home,
        Section::Calendar => st.settings.calendar_at_home,
        Section::Notes => false,
    }
}

/// A page that scrolls, its text centred and not too wide.
pub fn page(ui: &mut Ui, id_salt: impl egui::AsIdSalt, add: impl FnOnce(&mut Ui)) {
    egui::ScrollArea::vertical().id_salt(id_salt).auto_shrink([false, false]).show(ui, |ui| {
        let avail = ui.available_width();
        let inset = (f32::from(theme::page_inset(avail + 32.0)) - 16.0).max(0.0);
        let col = (avail - 2.0 * inset).min(PAGE_W);
        let pad = ((avail - col) / 2.0).max(0.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(pad);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
                ui.set_width(col);
                add(ui);
                ui.add_space(32.0);
            });
        });
    });
}

/// Adds a page's own buttons to its header.
pub type Buttons<'a> = &'a mut dyn FnMut(&mut Ui, &mut AppState);

/// The top of a page: its name with something about it, the Customize button,
/// and the page's own `buttons`, added from right to left (on a narrow page
/// under the name, from left to right).
pub fn header<S: HomeSection>(ui: &mut Ui, st: &mut AppState, title: &str, about: &str, pal: &Palette, buttons: Option<Buttons<'_>>) {
    let narrow = ui.available_width() < NARROW;
    let mut below = None;
    ui.add_space(if narrow { 4.0 } else { 12.0 });
    header_row(ui, |ui| {
        if let Some(layout) = customize_button::<S>(ui, &st.settings) {
            set_layout::<S>(st, layout);
        }
        match buttons {
            Some(add) if !narrow => add(ui, st),
            other => below = other,
        }
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.label(RichText::new(title).size(20.0).color(ui.visuals().strong_text_color()));
            ui.add(egui::Label::new(RichText::new(about).size(13.0).color(pal.muted)).truncate());
        });
    });
    if let Some(add) = below {
        ui.horizontal_wrapped(|ui| add(ui, st));
    }
    ui.add_space(if narrow { 6.0 } else { 12.0 });
}

/// The line of a page's name and buttons, filled from the right. As tall as
/// its tallest button from the start, or the first ones would sit higher.
pub fn header_row(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 30.0), egui::Layout::right_to_left(egui::Align::Center), add);
}

// ---------------------------------------------------------------------------
// Columns
// ---------------------------------------------------------------------------

/// Where the sections of a page go: `above` both columns, then `main` with
/// `beside` next to it (or, on a narrow page, after `beside`).
#[derive(Debug, PartialEq)]
struct Columns<S> {
    above: Vec<S>,
    main: Vec<S>,
    beside: Vec<S>,
    /// `beside` comes before `main` on a narrow page.
    beside_first: bool,
}

/// `long`: the section whose list has no end. What the user put before it
/// takes the whole width, and nothing has to be looked for after it.
fn arrange<S: HomeSection>(sections: &[S], long: Option<S>) -> Columns<S> {
    let (beside, mut main): (Vec<S>, Vec<S>) = sections.iter().partition(|s| s.beside());
    let long = long.and_then(|long| main.iter().position(|s| *s == long));
    let above = long.map(|at| main.drain(..at).collect()).unwrap_or_default();
    Columns { above, main, beside, beside_first: long.is_some() }
}

/// Lay out `sections`, which all have something to show, and draw each with
/// `draw`. `two`: there may be two columns, where the page is wide enough.
pub fn columns<S: HomeSection>(ui: &mut Ui, sections: &[S], long: Option<S>, two: bool, mut draw: impl FnMut(&mut Ui, S)) {
    let Columns { above, main, beside, beside_first } = arrange(sections, long);
    let mut stack = |ui: &mut Ui, sections: &[S]| {
        for (i, s) in sections.iter().enumerate() {
            if i > 0 {
                ui.add_space(SECTION_GAP);
            }
            ui.push_id(s.id(), |ui| draw(ui, *s));
        }
    };
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        stack(ui, &above);
        if above.len() < sections.len() && !above.is_empty() {
            ui.add_space(SECTION_GAP);
        }
        if main.is_empty() || beside.is_empty() || !two || ui.available_width() < RAIL_MIN {
            let (first, second) = if beside_first { (&beside, &main) } else { (&main, &beside) };
            stack(ui, first);
            if !first.is_empty() && !second.is_empty() {
                ui.add_space(SECTION_GAP);
            }
            stack(ui, second);
            return;
        }
        let w = ui.available_width() - RAIL_W - RAIL_GAP;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for (i, (sections, w)) in [(&main, w), (&beside, RAIL_W)].into_iter().enumerate() {
                if i > 0 {
                    ui.add_space(RAIL_GAP);
                }
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.set_width(w);
                    stack(ui, sections);
                });
            }
        });
    });
}

/// In place of the sections when none has anything to show. Returns whether
/// to go back to the default ones.
pub fn nothing<S: HomeSection>(ui: &mut Ui, settings: &Settings, pal: &Palette) -> bool {
    let any = S::layout(settings).shown::<S>().iter().any(|s| s.available(settings));
    ui.add_space(8.0);
    if any {
        ui.label(RichText::new("Nothing to show right now. Sections appear when there is something in them.").color(pal.muted));
        return false;
    }
    ui.label(RichText::new("Every section of this page is hidden.").color(pal.muted));
    ui.add_space(4.0);
    ui.button("Show the default sections").clicked()
}

// ---------------------------------------------------------------------------
// Customize
// ---------------------------------------------------------------------------

/// The Customize button of a page and its menu. Returns the layout chosen
/// there; it applies at once, so the page changes behind the menu.
pub fn customize_button<S: HomeSection>(ui: &mut Ui, settings: &Settings) -> Option<SidebarLayout> {
    let button = if ui.available_width() < WIDE {
        icons::button(ui, Icon::Layout, false, "Customize this page")
    } else {
        icons::labeled_button(ui, Icon::Layout, "Customize").on_hover_text("Choose what this page shows and in which order")
    };
    let max_h = (ui.ctx().content_rect().height() - 160.0).max(160.0);
    egui::Popup::menu(&button)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_width(280.0);
            ui.label(RichText::new("Customize this page").font(theme::bold(13.5)));
            ui.add(egui::Label::new(RichText::new("Empty sections stay out of the way.").small().weak()).wrap());
            let mut new = egui::ScrollArea::vertical().max_height(max_h).show(ui, |ui| sections_list::<S>(ui, settings)).inner;
            ui.add_space(6.0);
            let changed = *S::layout(settings) != SidebarLayout::default();
            if ui.add_enabled(changed, egui::Button::new("Restore the default sections")).clicked() {
                new = Some(SidebarLayout::default());
            }
            new
        })
        .and_then(|menu| menu.inner)
}

/// The sections of a page with a switch each, and arrows to reorder those
/// of the same column. Returns the layout after a change.
pub fn sections_list<S: HomeSection>(ui: &mut Ui, settings: &Settings) -> Option<SidebarLayout> {
    let layout = S::layout(settings);
    let items = layout.items::<S>();
    let mut new = None;
    for (beside, title) in [(false, "Main column"), (true, "Side column")] {
        let rows: Vec<(S, bool)> = items.iter().copied().filter(|(s, _)| s.beside() == beside && s.available(settings)).collect();
        if rows.is_empty() {
            continue;
        }
        ui.add_space(8.0);
        ui.label(RichText::new(title).font(theme::bold(12.0)).weak());
        let paint = |ui: &Ui, c: egui::Pos2, s: S, color: Color32| icons::paint(ui.painter(), c, s.icon(), color);
        if let Some(edit) = order_list(ui, title, &rows, rows.len(), |s: S| s.label(), paint) {
            new = Some(edited(layout, &rows, edit));
        }
    }
    new
}

/// `layout` after `edit` in a list of only some of its sections: the others
/// keep their places.
fn edited<S: HomeSection>(layout: &SidebarLayout, rows: &[(S, bool)], edit: ListEdit) -> SidebarLayout {
    match edit {
        ListEdit::Toggle(i) => layout.with_shown(rows[i].0, !rows[i].1),
        ListEdit::Up(i) => layout.with_moved(rows[i].0, rows[i - 1].0, false),
        ListEdit::Down(i) => layout.with_moved(rows[i].0, rows[i + 1].0, true),
    }
}

pub fn set_layout<S: HomeSection>(st: &mut AppState, layout: SidebarLayout) {
    *S::layout_mut(&mut st.settings) = layout;
    st.settings_dirty = true;
}

// ---------------------------------------------------------------------------
// Parts of a section
// ---------------------------------------------------------------------------

/// A section's caption. With a `tip` it is a link to everything in it;
/// returns whether it was clicked.
pub fn caption(ui: &mut Ui, text: &str, tip: Option<&str>, pal: &Palette) -> bool {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), CAPTION_H), Sense::hover());
    let font = theme::bold(12.5);
    let mut job = LayoutJob::single_section(text.to_owned(), TextFormat::simple(font, Color32::PLACEHOLDER));
    job.wrap = TextWrapping::truncate_at_width(rect.width() - 16.0);
    let galley = ui.painter().layout_job(job);
    let at = pos2(rect.left(), rect.top() + 8.0 - galley.size().y / 2.0);
    let Some(tip) = tip else {
        ui.painter().galley(at, galley, pal.muted);
        return false;
    };
    let text_rect = Rect::from_min_size(at, galley.size());
    let hit = text_rect.with_max_x(text_rect.right() + 16.0).expand2(vec2(2.0, 3.0));
    let resp = ui.interact(hit, ui.id().with("caption"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Link, ui.is_enabled(), text));
    let lit = resp.hovered() || resp.has_focus();
    let color = if lit { ui.visuals().strong_text_color() } else { pal.muted };
    ui.painter().galley(at, galley, color);
    icons::paint_sized(ui.painter(), pos2(text_rect.right() + 9.0, text_rect.center().y), Icon::Forward, color, 11.0);
    resp.on_hover_text(tip).clicked()
}

/// How many of `len` items to show when only a `few` fit at first. One too
/// many is shown rather than a "Show all" that takes its place.
pub fn shown_of(len: usize, few: usize, all: bool) -> usize {
    if all || len <= few + 1 { len } else { few }
}

/// A quiet button under a section's rows, such as "Show all 14".
pub fn more_button(ui: &mut Ui, text: String, pal: &Palette) -> bool {
    ui.add_space(4.0);
    ui.add(egui::Button::new(RichText::new(text).size(12.5).color(pal.muted)).frame(false)).clicked()
}

/// A muted line in place of a section's rows.
pub fn note(ui: &mut Ui, text: &str, pal: &Palette) {
    ui.add_space(2.0);
    ui.add(egui::Label::new(RichText::new(text).color(pal.muted)).wrap());
}

/// The fill of a row under the pointer, or open in the panel beside.
pub fn paint_row_bg(ui: &Ui, rect: Rect, selected: bool, lit: bool) {
    widgets::paint_item_bg(ui, rect.expand2(vec2(BLEED, 0.0)), selected, lit);
}

/// Text on one line in `rect` from `x` to `right`.
pub fn paint_line(ui: &Ui, rect: Rect, x: f32, right: f32, text: &str, format: TextFormat) {
    if right - x < 8.0 {
        return;
    }
    let color = format.color;
    let mut job = LayoutJob::single_section(text.to_owned(), format);
    job.wrap = TextWrapping::truncate_at_width(right - x);
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(pos2(x, rect.center().y - galley.size().y / 2.0), galley, color);
}

/// What a row shows at its right: text, its colour, and a dot before it.
pub type Meta = (String, Color32, Option<Color32>);

/// Paint `meta` at the right end of a row, the first one outermost. Those
/// that would leave less than `keep` for what is before them are left out.
/// Returns where the rest of the row ends.
pub fn paint_meta(ui: &Ui, rect: Rect, left: f32, keep: f32, meta: Vec<Meta>) -> f32 {
    let mut right = rect.right();
    for (text, color, dot) in meta {
        let mut job = LayoutJob::simple_singleline(text, FontId::proportional(12.0), color);
        job.wrap = TextWrapping::truncate_at_width(160.0);
        let galley = ui.painter().layout_job(job);
        let w = galley.size().x + if dot.is_some() { 11.0 } else { 0.0 };
        if right - w - left < keep {
            continue;
        }
        ui.painter().galley(pos2(right - galley.size().x, rect.center().y - galley.size().y / 2.0), galley, color);
        right -= w;
        if let Some(dot) = dot {
            ui.painter().circle_filled(pos2(right + 3.5, rect.center().y), 3.5, dot);
        }
        right -= 12.0;
    }
    right
}

/// A row with a mark, a name and a count, that opens something.
pub fn link_row(ui: &mut Ui, id: impl egui::AsIdSalt, mark: widgets::NavMark, name: &str, count: usize, pal: &Palette) -> egui::Response {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), ROW_H - 2.0));
    let resp = ui.interact(rect, ui.id().with(id), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), name));
    if ui.is_rect_visible(rect) {
        paint_row_bg(ui, rect, false, resp.hovered() || resp.has_focus());
        widgets::paint_mark(ui, pos2(rect.left() + 8.0, rect.center().y), mark, false, pal.accent);
        let count = (count > 0).then(|| (count.to_string(), pal.muted, None));
        let x = rect.left() + 24.0;
        let right = paint_meta(ui, rect, x, 40.0, count.into_iter().collect());
        paint_line(ui, rect, x, right, name, TextFormat::simple(FontId::proportional(14.0), ui.visuals().text_color()));
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

// ---------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------

/// How much a row says about when a task is due.
#[derive(Clone, Copy, Default, PartialEq)]
pub enum Due {
    #[default]
    Shown,
    /// Under "Today": of a task due today, only the time.
    TimeOnly,
    Hidden,
}

/// How a section shows a task.
#[derive(Clone, Copy, Default)]
pub struct TaskLook {
    /// Done as far as this section is concerned (a planned repeating task
    /// is done for its day, though the task goes on).
    pub done: bool,
    pub due: Due,
    /// A later day of a repeating task: it can only be opened.
    pub ghost: bool,
    /// On today's plan: its check mark is about today, like the Plan view's.
    pub planned: bool,
    /// Room before the check mark (for a time, in an agenda).
    pub indent: f32,
}

/// A task: click to open it beside the page, its circle to complete it, and
/// drag it to a list in the sidebar.
pub fn task_row(ui: &mut Ui, st: &mut AppState, id: Id, look: TaskLook, pal: &Palette) -> Rect {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), ROW_H));
    let row_id = ui.id().with(("task", id, look.ghost));
    let resp = ui.interact(rect, row_id, if look.ghost { Sense::click() } else { Sense::click_and_drag() });
    let circle = pos2(rect.left() + look.indent + 8.0, rect.center().y);
    let check = (!look.ghost).then(|| ui.interact(Rect::from_center_size(circle, vec2(26.0, 28.0)), row_id.with("check"), Sense::click()));
    let done = look.done;
    {
        let Some(t) = st.store.task(id) else { return rect };
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &t.title));
        let list_color = widgets::list_color(&st.store, t.list);
        if ui.is_rect_visible(rect) {
            let on_check = check.as_ref().filter(|c| c.hovered()).map(|c| c.id);
            paint_row_bg(ui, rect, st.selected_task == Some(id), resp.hovered() || resp.has_focus() || on_check.is_some());
            if look.ghost {
                icons::paint_sized(ui.painter(), circle, Icon::Repeat, pal.muted, 13.0);
            } else {
                views::list::paint_check_circle(ui.painter(), circle, 7.5, widgets::priority_color(t.priority, pal), done, on_check);
            }
            let x = circle.x + 17.0;
            let mut meta: Vec<Meta> = Vec::with_capacity(2);
            let label = widgets::due_label(t, st.now, pal).and_then(|(text, color)| match look.due {
                Due::Shown => Some((text, color)),
                Due::TimeOnly if t.due == Some(st.today) => t.due_time.map(|time| (widgets::friendly_time(time), color)),
                Due::TimeOnly => Some((text, color)),
                Due::Hidden => None,
            });
            if let Some((text, color)) = label {
                meta.push((text, if done { pal.muted } else { color }, None));
            }
            // The list where there is room for it; it is in the task's details.
            if rect.width() >= 400.0 {
                if let Some(l) = st.store.list(t.list) {
                    meta.push((l.name.clone(), pal.muted, Some(list_color)));
                }
            }
            let right = paint_meta(ui, rect, x, 90.0, meta);
            let color = if done || look.ghost { pal.muted } else { ui.visuals().text_color() };
            let strikethrough = if done { Stroke::new(1.0, color) } else { Stroke::NONE };
            paint_line(ui, rect, x, right, &t.title, TextFormat { strikethrough, ..TextFormat::simple(FontId::proportional(14.0), color) });
        }
        if resp.dragged() {
            let mut job = LayoutJob::simple_singleline(t.title.clone(), FontId::proportional(12.0), ui.visuals().text_color());
            job.wrap = TextWrapping::truncate_at_width(220.0);
            let galley = ui.painter().layout_job(job);
            views::calendar::drag_preview(ui.ctx(), galley, list_color, pal);
        }
    }
    if !look.ghost {
        resp.dnd_set_drag_payload(DragTask(id));
    }
    if let Some(check) = check {
        let tip = if done { "Mark not done" } else { "Complete" };
        check.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), done, tip));
        if check.on_hover_text(tip).clicked() {
            let completed = if look.planned { views::plan::toggle_on(st, id, st.today) } else { views::list::toggle_done_with_toast(st, id) };
            if completed {
                linger(ui, id);
            }
        }
    }
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if resp.clicked() {
        st.select_task(id);
    }
    resp.context_menu(|ui| views::task_context_menu(ui, st, id));
    rect
}

fn linger_id() -> egui::Id {
    egui::Id::new("magnetite.home.linger")
}

fn linger(ui: &Ui, id: Id) {
    let now = ui.input(|i| i.time);
    ui.data_mut(|d| d.get_temp_mut_or_default::<Vec<(Id, f64)>>(linger_id()).push((id, now)));
}

/// The tasks completed on a home page a moment ago, which still show there.
pub fn lingering(ui: &Ui) -> Vec<Id> {
    let now = ui.input(|i| i.time);
    let (ids, oldest) = ui.data_mut(|d| {
        let kept = d.get_temp_mut_or_default::<Vec<(Id, f64)>>(linger_id());
        kept.retain(|(_, at)| now - at < LINGER_SECS);
        (kept.iter().map(|(id, _)| *id).collect::<Vec<Id>>(), kept.first().map(|(_, at)| *at))
    });
    if let Some(at) = oldest {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64((LINGER_SECS - (now - at)).max(0.0) + 0.01));
    }
    ids
}

/// The first `n` of `items` by `key`, in order, and how many there were.
pub fn first_by<T, K: Ord>(mut items: Vec<T>, n: usize, key: impl Fn(&T) -> K) -> (Vec<T>, usize) {
    let len = items.len();
    if len > n {
        items.select_nth_unstable_by_key(n, &key);
        items.truncate(n);
    }
    items.sort_unstable_by_key(key);
    (items, len)
}

/// "Now" or "in 25 min" for something that goes on from `start` to `end`.
pub fn soon(start: NaiveDateTime, end: NaiveDateTime, now: NaiveDateTime) -> Option<String> {
    if start <= now && now < end {
        return Some("Now".into());
    }
    let left = start - now;
    // Rounded up: 9:00 is "in 1 min" until it is 9:00.
    let minutes = (left.num_seconds() + 59).div_euclid(60);
    (1..=60).contains(&minutes).then(|| format!("in {minutes} min"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::customize::{CalendarHome, NoteHome, TaskHome};

    #[test]
    fn sections_go_to_their_columns_in_the_users_order() {
        use NoteHome::*;
        let c = arrange(&[Pinned, Notes, Starred, Outside], Some(Notes));
        assert_eq!(c, Columns { above: vec![Pinned], main: vec![Notes], beside: vec![Starred, Outside], beside_first: true });
        // After the long list, a section stays under it.
        let c = arrange(&[Outside, Notes, Pinned, Starred], Some(Notes));
        assert_eq!(c, Columns { above: vec![], main: vec![Notes, Pinned], beside: vec![Outside, Starred], beside_first: true });
        // The long list hidden: like any other page.
        let c = arrange(&[Starred, Pinned], Some(Notes));
        assert_eq!(c, Columns { above: vec![], main: vec![Pinned], beside: vec![Starred], beside_first: false });
    }

    #[test]
    fn moving_a_section_passes_the_ones_that_are_not_listed() {
        // Important is beside; the main column is Today, Plan, Week, Someday.
        let default = SidebarLayout::default();
        let main = |l: &SidebarLayout| -> Vec<(TaskHome, bool)> { l.items::<TaskHome>().into_iter().filter(|(s, _)| !s.beside()).collect() };
        let layout = default.with_moved(TaskHome::Important, TaskHome::Plan, false);
        let down = edited(&layout, &main(&layout), ListEdit::Down(0));
        assert_eq!(main(&down).iter().map(|(s, _)| *s).collect::<Vec<_>>(), [TaskHome::Plan, TaskHome::Today, TaskHome::Week, TaskHome::Someday]);
        let up = edited(&down, &main(&down), ListEdit::Up(1));
        assert_eq!(main(&up), main(&default));
        let hidden = edited(&default, &main(&default), ListEdit::Toggle(1));
        assert!(!hidden.shown::<TaskHome>().contains(&TaskHome::Plan));
    }

    #[test]
    fn main_sections_come_first_and_ids_are_unique() {
        fn check<S: HomeSection + std::fmt::Debug>() {
            assert!(S::ALL.is_sorted_by_key(|s| s.beside()));
            for (i, s) in S::ALL.iter().enumerate() {
                assert!(S::ALL[..i].iter().all(|o| o.id() != s.id()), "{s:?}");
            }
        }
        check::<TaskHome>();
        check::<CalendarHome>();
        check::<NoteHome>();
    }

    #[test]
    fn soon_counts_down_to_the_start() {
        let at = |h, m, s| chrono::NaiveDate::from_ymd_opt(2026, 3, 4).unwrap().and_hms_opt(h, m, s).unwrap();
        let label = |now| soon(at(9, 0, 0), at(10, 0, 0), now);
        assert_eq!(label(at(7, 59, 0)), None);
        assert_eq!(label(at(8, 0, 0)).as_deref(), Some("in 60 min"));
        assert_eq!(label(at(8, 59, 30)).as_deref(), Some("in 1 min"));
        assert_eq!(label(at(9, 0, 0)).as_deref(), Some("Now"));
        assert_eq!(label(at(10, 0, 0)), None);
    }

    #[test]
    fn the_first_few_are_in_order() {
        assert_eq!(first_by(vec![5, 1, 4, 2, 3], 3, |n| *n), (vec![1, 2, 3], 5));
        assert_eq!(first_by(vec![2, 1], 3, |n| *n), (vec![1, 2], 2));
    }
}
