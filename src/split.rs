//! Split screen: a second pane beside the first, each showing Tasks, the
//! Calendar or Notes.
//!
//! `AppState` holds the *active* pane: the one the sidebar, the shortcuts
//! and the palette act on. What the other one shows waits in
//! [`Split::beside`] and changes places with it ([`AppState::in_other`])
//! while that pane is drawn, saved, or followed through a rename. So a page
//! never needs to know which pane it is in, and an undivided window has
//! nothing more to do than before.
//!
//! Two rules keep this simple:
//! - A note, or a document from another folder, is open in one pane at a
//!   time ([`AppState::note_to_open`]), so there is only ever one unsaved
//!   text of it.
//! - The other pane never has the keyboard: it is drawn without the frame's
//!   keys ([`other_pane`]), and a click or Tab into it makes it the active
//!   one before anything else looks at the input ([`tick`]).
//!
//! egui remembers fields, scroll places and the like by id. The ids that
//! aren't made from the page's own `Ui` go through [`id`], which gives each
//! pane its own.

use std::cell::Cell;
use std::mem::swap;

use eframe::egui::{self, Align, CursorIcon, Event, Id, Layout, Rect, RichText, Sense, UiBuilder};

use crate::icons::{self, Icon};
use crate::model::SplitOpens;
use crate::notes::store::OpenNote;
use crate::notes::ui::NotesUi;
use crate::shortcuts::Action;
use crate::state::{AppState, EventRef, Resume, Section, Selection, TaskFilter};
use crate::theme;

/// The narrowest a pane gets. Where two don't fit, one shows at a time,
/// with a tab for each.
pub const MIN_PANE: f32 = 320.0;
/// The narrowest a page gets with details beside it; in less, they cover it.
pub const DETAILS_BESIDE: f32 = 660.0;
/// The space between the panes, which holds the divider.
const GAP: f32 = 9.0;
/// The strip on top of each pane.
const STRIP: f32 = 30.0;
/// Frames a pane waits to close while its editor still takes in typing.
const CLOSE_WAIT_FRAMES: u16 = 30;

thread_local! {
    static SECOND: Cell<bool> = const { Cell::new(false) };
}

/// The id for `source` in the pane being drawn.
pub fn id(source: impl std::hash::Hash + std::fmt::Debug) -> Id {
    let id = Id::new(source);
    if SECOND.get() { id.with("second pane") } else { id }
}

/// What the other pane holds while it isn't the active one: the fields of
/// `AppState` with the same names.
struct Pane {
    section: Section,
    selection: Selection,
    filter: TaskFilter,
    selected_task: Option<crate::model::Id>,
    selected_event: Option<EventRef>,
    day: Option<chrono::NaiveDate>,
    open_note: Option<OpenNote>,
    outside: Option<Box<crate::notes::outside::OutsideDoc>>,
    editor: crate::notes::editor::EditorState,
    /// Only its page's part is used ([`NotesUi::swap_page`]).
    notes_ui: NotesUi,
    focus_quick_add: bool,
    quick_add_text: String,
    quick_add_folder: Option<crate::model::Id>,
    new_task: Option<Box<crate::quickadd::draft::NewTask>>,
    details_fit: bool,
    /// The popup for a new event.
    new_event: Option<crate::views::calendar::editor::NewAt>,
}

/// One of the panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Active,
    Other,
}

/// Something to do with the panes, done before the next frame is drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Open a second pane, or close the one that isn't active.
    Toggle,
    /// Open this note in the other pane, and one to open it in if needed.
    OpenBeside(String),
    /// Go to the other pane.
    Switch,
    /// Left to right and back.
    SwapSides,
    Close(Side),
}

struct HeldPress {
    /// The last frame it was held back in.
    frame: u64,
    /// Frames it has waited since less was queued in the editor.
    waits: u16,
    queued: usize,
}

#[derive(Default)]
pub struct Split {
    beside: Option<Box<Pane>>,
    /// The active pane is the one with its own ids ([`id`]).
    second: bool,
    /// The active pane is on the right.
    right: bool,
    /// The panes have changed places for a moment ([`AppState::in_other`]).
    away: bool,
    /// Where the other pane was drawn last (nowhere if it wasn't).
    other_rect: Option<Rect>,
    /// How wide the active one was (or the page, without a second).
    width: f32,
    request: Option<Request>,
    /// Frames a pane has waited to close.
    waits: u16,
    /// The press on the other pane that waits ([`hold_press`]).
    press: Option<HeldPress>,
    /// What the pane closed last showed.
    closed: Option<Resume>,
}

impl Split {
    pub fn on(&self) -> bool {
        self.beside.is_some()
    }

    /// Working in the pane that isn't the active one.
    pub fn away(&self) -> bool {
        self.away
    }

    /// Whether the active pane is the one with its own ids.
    pub fn second(&self) -> bool {
        self.second
    }

    /// The active pane's width, while there are two.
    pub fn width(&self) -> Option<f32> {
        self.on().then_some(self.width)
    }

    /// While the left pane is active, keep its page controls on this
    /// side of the divider. Otherwise they can use the window edge.
    pub fn active_right_edge(&self) -> Option<f32> {
        self.other_rect.filter(|_| !self.right).map(|other| other.left() - GAP)
    }

    pub fn ask(&mut self, request: Request) {
        self.request = Some(request);
    }

    /// The other pane is about to become active.
    pub fn switching(&self) -> bool {
        self.request == Some(Request::Switch)
    }

    pub fn asked(&self) -> bool {
        self.request.is_some()
    }

    #[cfg(test)]
    pub fn right(&self) -> bool {
        self.right
    }

    #[cfg(test)]
    pub fn other_rect(&self) -> Option<Rect> {
        self.other_rect
    }
}

impl AppState {
    fn new_pane(&self, section: Section) -> Box<Pane> {
        Box::new(Pane {
            section,
            selection: if self.settings.startup_task_home { Selection::Home } else { Selection::Smart(self.settings.startup_list) },
            filter: TaskFilter::default(),
            selected_task: None,
            selected_event: None,
            day: None,
            open_note: None,
            outside: None,
            editor: Default::default(),
            notes_ui: NotesUi::default(),
            focus_quick_add: false,
            quick_add_text: String::new(),
            quick_add_folder: None,
            new_task: None,
            details_fit: false,
            new_event: None,
        })
    }

    /// Let the two panes change places in memory.
    fn change_places(&mut self) {
        let Some(mut pane) = self.split.beside.take() else { return };
        let p = &mut *pane;
        swap(&mut self.section, &mut p.section);
        swap(&mut self.selection, &mut p.selection);
        swap(&mut self.filter, &mut p.filter);
        swap(&mut self.selected_task, &mut p.selected_task);
        swap(&mut self.selected_event, &mut p.selected_event);
        swap(&mut self.cal.selected_day, &mut p.day);
        swap(&mut self.open_note, &mut p.open_note);
        swap(&mut self.outside, &mut p.outside);
        swap(&mut self.editor, &mut p.editor);
        self.notes_ui.swap_page(&mut p.notes_ui);
        swap(&mut self.focus_quick_add, &mut p.focus_quick_add);
        swap(&mut self.quick_add_text, &mut p.quick_add_text);
        swap(&mut self.quick_add_folder, &mut p.quick_add_folder);
        swap(&mut self.new_task, &mut p.new_task);
        swap(&mut self.details_fit, &mut p.details_fit);
        swap(&mut self.cal.new_event, &mut p.new_event);
        self.split.beside = Some(pane);
        self.split.second = !self.split.second;
        SECOND.set(self.split.second);
    }

    /// Run `work` with the other pane in the active one's place. `None`
    /// without one. In `work`, the other pane is the one it was called from.
    pub fn in_other<R>(&mut self, work: impl FnOnce(&mut Self) -> R) -> Option<R> {
        if !self.split.on() {
            return None;
        }
        self.change_places();
        self.split.away = !self.split.away;
        let done = work(self);
        self.split.away = !self.split.away;
        self.change_places();
        Some(done)
    }

    /// Run `work` for each pane: the active one, then the other. True if it
    /// was for both (all of it runs either way).
    pub fn in_each(&mut self, mut work: impl FnMut(&mut Self) -> bool) -> bool {
        let here = work(self);
        self.in_other(work).unwrap_or(true) && here
    }

    /// The note open in the other pane.
    pub fn note_beside(&self) -> Option<&OpenNote> {
        self.split.beside.as_ref()?.open_note.as_ref()
    }

    /// The document from another folder open in the other pane.
    pub fn outside_beside(&self) -> Option<&crate::notes::outside::OutsideDoc> {
        self.split.beside.as_ref()?.outside.as_deref()
    }

    /// Whether the other pane is on Notes.
    pub fn notes_beside(&self) -> bool {
        self.split.beside.as_ref().is_some_and(|p| p.section == Section::Notes)
    }

    /// Whether the note at `rel` is open in the other pane and not in this.
    pub fn only_beside(&self, rel: &str) -> bool {
        self.note_beside().is_some_and(|n| n.rel == rel)
    }

    /// Whether the other pane shows the note at `rel`.
    pub fn shown_beside(&self, rel: &str) -> bool {
        self.only_beside(rel) && self.notes_beside()
    }

    /// Save the open notes that are `rel` or in it, before their files move.
    pub fn flush_notes_in(&mut self, rel: &str) -> bool {
        self.in_each(|st| !st.has_note_in(rel) || st.flush_note())
    }

    /// Whether this pane's open note is `rel` or in it.
    pub fn has_note_in(&self, rel: &str) -> bool {
        self.open_note.as_ref().is_some_and(|n| n.rel == rel || crate::notes::ui::is_within(&n.rel, rel))
    }

    /// Before opening the note at `rel` here: a note is open in one pane at
    /// a time. Shown in the other pane, that one becomes active instead
    /// (`None`). Open there under another section, it moves here. Returns
    /// the note's path, which saving it there may have changed.
    pub fn note_to_open(&mut self, rel: &str) -> Option<String> {
        if !self.only_beside(rel) {
            return Some(rel.to_owned());
        }
        // It leaves the other pane only if this one is free to show it.
        if !(self.notes_beside() || self.save_open_note() && self.flush_outside()) {
            return None;
        }
        let moved = self.in_other(|st| {
            let hidden = st.section != Section::Notes && !crate::notes::editor::has_pending_images(&st.editor);
            if hidden && st.save_open_note() {
                return st.open_note.take().map(|n| n.rel);
            }
            st.section = Section::Notes;
            st.notes_ui.note_opened();
            None
        });
        let moved = moved.flatten();
        if moved.is_none() && !self.split.away {
            self.split.ask(Request::Switch);
        }
        moved
    }

    /// [`Self::note_to_open`] for the document at `path` from another
    /// folder. Returns whether it may open here.
    pub fn outside_to_open(&mut self, path: &std::path::Path) -> bool {
        if self.outside_beside().is_none_or(|d| d.path != path) {
            return true;
        }
        if !(self.notes_beside() || self.save_open_note() && self.flush_outside()) {
            return false;
        }
        let moved = self.in_other(|st| {
            if st.section != Section::Notes && st.leave_outside() {
                return true;
            }
            st.section = Section::Notes;
            st.notes_ui.note_opened();
            false
        });
        if moved != Some(true) && !self.split.away {
            self.split.ask(Request::Switch);
        }
        moved == Some(true)
    }

    /// Where the other pane is, to come back to it.
    pub fn spot_beside(&mut self) -> Option<Resume> {
        self.in_other(|st| st.spot())
    }

    /// Whether `spot` is where the other pane is.
    pub fn beside_is_at(&self, spot: Option<&Resume>) -> bool {
        match (self.split.beside.as_deref(), spot) {
            (None, None) => true,
            (Some(p), Some(spot)) => {
                spot.is(p.section, &p.selection, p.selected_task, p.selected_event, p.day, p.open_note.as_ref().map(|n| n.rel.as_str()))
            }
            _ => false,
        }
    }

    /// Whether the other pane is on the left.
    pub fn beside_left(&self) -> bool {
        self.split.on() && self.split.right
    }

    /// Open the second pane as it was when Magnetite was closed.
    pub fn resume_beside(&mut self, spot: Resume, left: bool) {
        self.open_pane(spot.section());
        self.split.right = left;
        self.in_other(|st| st.go_to_spot(spot));
    }

    /// Open a second pane on the right, showing `section`.
    pub(crate) fn open_pane(&mut self, section: Section) {
        // Details that were beside their list would now cover it.
        if self.details_fit && (self.split.width - GAP) / 2.0 < DETAILS_BESIDE {
            self.selected_task = None;
            self.selected_event = None;
        }
        self.split.beside = Some(self.new_pane(section));
        self.split.right = false;
        self.split.other_rect = None;
    }

    /// Make the other pane the active one.
    pub fn activate(&mut self) {
        if self.split.on() {
            self.change_places();
            self.split.right = !self.split.right;
            // What was asked is about the panes as they were.
            self.split.request = match self.split.request.take() {
                Some(Request::Switch) => None,
                Some(Request::Close(Side::Active)) => Some(Request::Close(Side::Other)),
                Some(Request::Close(Side::Other)) => Some(Request::Close(Side::Active)),
                request => request,
            };
        }
    }

    /// Whether the panes can change now: a drawing, and a question about a
    /// pane's note, stay with it.
    fn panes_held(&self) -> bool {
        self.notes_ui.drawing.is_some()
    }

    /// What a new second pane shows (Settings > Layout).
    fn first_spot(&mut self) -> (Section, Option<Resume>) {
        let asked = match self.settings.split_opens() {
            SplitOpens::Last => None,
            SplitOpens::Tasks => Some(Section::Tasks),
            SplitOpens::Calendar => Some(Section::Calendar),
            SplitOpens::Notes => Some(Section::Notes),
        };
        let closed = self.split.closed.take().filter(|spot| asked.is_none_or(|s| s == spot.section()) && spot.section().enabled(&self.settings));
        if let Some(spot) = closed {
            return (spot.section(), Some(spot));
        }
        let usual = if self.section == Section::Notes { Section::Tasks } else { Section::Notes };
        let section = asked.unwrap_or(usual);
        (if section.enabled(&self.settings) { section } else { Section::first_enabled(&self.settings) }, None)
    }
}

/// The other pane's popups for a new event or task, which can reach past it.
fn other_popups(st: &AppState) -> [Id; 2] {
    let popups = [crate::views::calendar::editor::POPUP_ID, crate::views::calendar::QUICK_ADD_ID].map(Id::new);
    if st.split.second { popups } else { popups.map(|id| id.with("second pane")) }
}

/// Whether `pos` is on the other pane, drawn in `rect`, or its `popups`.
fn on_other(ctx: &egui::Context, rect: Rect, popups: [Id; 2], pos: egui::Pos2) -> bool {
    match ctx.layer_id_at(pos) {
        Some(layer) if popups.contains(&layer.id) => true,
        // Nothing lies over the pane there (a dialog, a menu, the palette).
        layer => rect.contains(pos) && layer.is_none_or(|l| l.order == egui::Order::Background),
    }
}

/// Whether a press at `pos` waits a frame, as it goes to the other pane while
/// typing (`typed` in this frame, or queued in the editor) still has to be
/// written in this one: without the keyboard an editor drops it. `Some(true)`
/// if the editor waits for the clipboard's text too.
pub fn hold_press(ctx: &egui::Context, st: &mut AppState, pos: egui::Pos2, typed: bool) -> Option<bool> {
    use crate::notes::editor;
    let frame = ctx.cumulative_frame_nr();
    // One let through since, as when the window was asked to close, is over.
    let was = st.split.press.take().filter(|was| was.frame + 1 >= frame);
    let rect = st.split.other_rect.filter(|_| st.split.on() && !st.panes_held())?;
    if !on_other(ctx, rect, other_popups(st), pos) {
        return None;
    }
    let (queued, asking) = if editor_shown(ctx, st) { (editor::queued(&st.editor), editor::asking(&st.editor)) } else { (0, false) };
    if !typed && queued == 0 && !asking {
        return None;
    }
    // A command a frame is written: wait for as long as that goes on.
    let waits = was.filter(|was| queued >= was.queued).map_or(0, |was| was.waits + 1);
    if waits >= CLOSE_WAIT_FRAMES {
        return None;
    }
    st.split.press = Some(HeldPress { frame, waits, queued });
    Some(asking)
}

/// Before anything looks at the frame's input: do what was asked, and make
/// the pane that was clicked, or that Tab went into, the active one.
pub fn tick(ctx: &egui::Context, st: &mut AppState) {
    SECOND.set(st.split.second);
    let places = (st.split.second, st.split.right);
    if let Some(request) = st.split.request.take() {
        run(ctx, st, request);
    }
    if places != (st.split.second, st.split.right) {
        // `other_rect` is of the panes as they were: a press on the pane just
        // gone to would go back.
        return;
    }
    let Some(rect) = st.split.other_rect.filter(|_| st.split.on() && !st.panes_held()) else { return };
    let popups = other_popups(st);
    let on_popup = |layer: egui::LayerId| popups.contains(&layer.id);
    let on_pane = |pos| on_other(ctx, rect, popups, pos);
    let pressed = ctx.input(|i| if i.pointer.any_pressed() { i.pointer.interact_pos() } else { None });
    let (files, over) = ctx.input(|i| (!i.raw.dropped_files.is_empty() || !i.raw.hovered_files.is_empty(), i.pointer.latest_pos()));
    let focused = ctx.memory(|m| m.focused());
    if pressed.is_some_and(on_pane) {
        // The field the old pane had the focus in finishes, as when a click
        // goes anywhere else.
        if let Some(id) = focused {
            ctx.memory_mut(|m| m.surrender_focus(id));
        }
        st.activate();
    } else if focused.and_then(|id| ctx.read_response(id)).is_some_and(|r| on_popup(r.layer_id) || r.layer_id.order == egui::Order::Background && rect.contains(r.rect.center())) {
        st.activate();
    } else if files {
        // Many systems don't tell where files are being dragged: then they
        // are for the notes.
        let there = match over {
            Some(pos) => on_pane(pos),
            None => st.section != Section::Notes && st.notes_beside(),
        };
        if there {
            st.activate();
        }
    }
}

fn run(ctx: &egui::Context, st: &mut AppState, request: Request) {
    if st.panes_held() {
        st.toast("Insert or close the drawing first");
        return;
    }
    let leaves = matches!(request, Request::Switch | Request::OpenBeside(_)) || request == Request::Toggle && !st.split.on();
    if leaves && !typing_done(ctx, st) && st.split.waits < CLOSE_WAIT_FRAMES {
        st.split.waits += 1;
        st.split.ask(request);
        ctx.request_repaint();
        return;
    }
    if leaves {
        st.split.waits = 0;
    }
    match request {
        Request::Toggle if st.split.on() => return run(ctx, st, Request::Close(Side::Other)),
        Request::Toggle => {
            let (section, spot) = st.first_spot();
            st.open_pane(section);
            switch(ctx, st);
            if let Some(spot) = spot {
                st.go_to_spot(spot);
            }
        }
        Request::OpenBeside(rel) if st.section == Section::Notes && st.open_note.as_ref().is_some_and(|n| n.rel == rel) => {
            st.toast("That note is open already");
        }
        Request::OpenBeside(rel) => {
            if !st.split.on() {
                st.open_pane(Section::Notes);
            }
            switch(ctx, st);
            st.section = Section::Notes;
            // Once what was typed there is in the note it replaces.
            st.notes_ui.request_note = Some(rel);
        }
        Request::Switch => switch(ctx, st),
        Request::SwapSides => st.split.right = !st.split.right,
        Request::Close(side) => close(ctx, st, side),
    }
    ctx.request_repaint();
}

/// Go to the other pane from the keyboard, a menu or a link.
fn switch(ctx: &egui::Context, st: &mut AppState) {
    if !st.split.on() {
        return;
    }
    if let Some(id) = ctx.memory(|m| m.focused()) {
        ctx.memory_mut(|m| m.surrender_focus(id));
    }
    st.activate();
    if st.section == Section::Notes && (st.open_note.is_some() || st.outside.is_some()) {
        crate::notes::editor::focus_body(&mut st.editor);
    }
}

/// Close a pane once what was typed in it is saved. If it can't be, it
/// stays open (what is wrong was said).
fn close(ctx: &egui::Context, st: &mut AppState, side: Side) {
    if !st.split.on() {
        return;
    }
    let mut waits = st.split.waits;
    let left = match side {
        Side::Active => leave(ctx, st, &mut waits),
        Side::Other => st.in_other(|st| leave(ctx, st, &mut waits)).unwrap_or(Left::Stays),
    };
    st.split.waits = waits;
    match left {
        Left::Waits => st.split.ask(Request::Close(side)),
        Left::Stays => st.split.waits = 0,
        Left::Ready(spot) => {
            st.split.waits = 0;
            if side == Side::Active {
                switch(ctx, st);
            }
            // A task half typed there goes on in the pane that is left.
            if let Some(pane) = st.split.beside.take() {
                if st.quick_add_text.is_empty() {
                    st.quick_add_text = pane.quick_add_text;
                    st.quick_add_folder = pane.quick_add_folder;
                }
            }
            st.split.right = false;
            st.split.other_rect = None;
            st.split.closed = Some(spot);
            // Its ids stay with the pane that is left.
            if let Some(id) = ctx.memory(|m| m.focused()).filter(|_| side == Side::Other) {
                if ctx.read_response(id).is_none() {
                    ctx.memory_mut(|m| m.surrender_focus(id));
                }
            }
        }
    }
}

enum Left {
    /// Everything is saved; where the pane was.
    Ready(Resume),
    Waits,
    Stays,
}

/// Whether the pane in place showed its note's editor last.
fn editor_shown(ctx: &egui::Context, st: &AppState) -> bool {
    st.section == Section::Notes && st.notes_ui.editor_pass.is_some_and(|pass| pass + 1 >= ctx.cumulative_pass_nr())
}

/// Whether what was typed in the active pane is in its note, before the
/// keyboard goes elsewhere (an editor without it drops what still waits).
fn typing_done(ctx: &egui::Context, st: &mut AppState) -> bool {
    use crate::notes::editor;
    if !editor_shown(ctx, st) {
        return true;
    }
    if st.split.other_rect.is_none() && st.split.width < 2.0 * MIN_PANE + GAP {
        editor::finish_form(&mut st.editor);
    }
    editor::settled(&st.editor)
}

/// Whether the other pane can be hidden: its editor has to be drawn until
/// what was typed there is in its note.
fn can_hide_other(st: &mut AppState) -> bool {
    use crate::notes::editor;
    st.in_other(|st| {
        if st.section != Section::Notes {
            return true;
        }
        editor::finish_form(&mut st.editor);
        editor::settled(&st.editor)
    })
    .unwrap_or(true)
}

/// Get the pane in place ready to close.
fn leave(ctx: &egui::Context, st: &mut AppState, waits: &mut u16) -> Left {
    use crate::notes::editor;
    if editor_shown(ctx, st) {
        editor::finish_form(&mut st.editor);
        if !editor::settled(&st.editor) {
            if *waits < CLOSE_WAIT_FRAMES {
                *waits += 1;
                return Left::Waits;
            }
            st.toast_err("The pane stayed open: what you typed is still being written. Try again.");
            return Left::Stays;
        }
    }
    if editor::has_pending_images(&st.editor) {
        st.toast_err("The pane stayed open: a picture is still going into its note. Try again.");
        return Left::Stays;
    }
    crate::views::list::finish_pending_rename(ctx, st);
    crate::quickadd::draft::keep(st);
    crate::notes::ui::commit_title(st);
    if !st.save_open_note() || !st.leave_outside() {
        return Left::Stays;
    }
    Left::Ready(st.spot())
}

/// Draw the content area: `page` once, or in two panes.
pub fn show(ui: &mut egui::Ui, st: &mut AppState, page: impl Fn(&mut egui::Ui, &mut AppState)) {
    let area = ui.available_rect_before_wrap();
    if !st.split.on() {
        st.split.other_rect = None;
        st.split.width = area.width();
        return inside(ui, area, "page", |ui| page(ui, st));
    }
    let room = area.width() - GAP;
    let narrow = room < 2.0 * MIN_PANE;
    if narrow && can_hide_other(st) {
        st.split.other_rect = None;
        st.split.width = area.width();
        let (strip, rest) = area.split_top_bottom_at_y(area.top() + STRIP);
        inside(ui, strip, "tabs", |ui| tabs(ui, st));
        return inside(ui, rest, "page", |ui| page(ui, st));
    }
    if narrow {
        // Both for a moment more.
        ui.ctx().request_repaint();
    }
    let min = MIN_PANE.min(room / 2.0).max(0.0);
    let mut left_w = (room * st.settings.split_ratio.clamp(0.1, 0.9)).round();
    let divider = |w: f32| Rect::from_min_size(egui::pos2(area.left() + w, area.top()), egui::vec2(GAP, area.height()));
    left_w = left_w.clamp(min, room - min);
    let line = ui.interact(divider(left_w), Id::new("split divider"), Sense::click_and_drag());
    if line.double_clicked() {
        st.settings.split_ratio = 0.5;
        st.settings_dirty = true;
    } else if let Some(pos) = line.interact_pointer_pos().filter(|_| line.dragged()) {
        st.settings.split_ratio = ((pos.x - area.left() - GAP / 2.0).clamp(min, room - min) / room).clamp(0.1, 0.9);
        st.settings_dirty = true;
    }
    left_w = (room * st.settings.split_ratio.clamp(0.1, 0.9)).round().clamp(min, room - min);
    let held = line.hovered() || line.dragged();
    if held {
        ui.set_cursor_icon(CursorIcon::ResizeHorizontal);
    }
    let gap = divider(left_w);
    let visuals = ui.visuals();
    let stroke = if held { visuals.widgets.hovered.fg_stroke } else { visuals.widgets.noninteractive.bg_stroke };
    ui.painter().rect_filled(gap, 0.0, theme::current(ui).base);
    ui.painter().vline(gap.center().x, gap.y_range(), stroke);

    let left = Rect::from_min_max(area.min, egui::pos2(gap.left(), area.bottom()));
    let right = Rect::from_min_max(egui::pos2(gap.right(), area.top()), area.max);
    for (is_right, rect) in [(false, left), (true, right)] {
        if is_right == st.split.right {
            st.split.width = rect.width();
            pane(ui, rect, st, true, &page);
        } else {
            st.split.other_rect = Some(rect);
            other_pane(ui, st, |ui, st| pane(ui, rect, st, false, &page));
        }
    }
}

/// Run `add` in `rect` under an id that stays the pane's own however the
/// window is divided.
fn inside(ui: &mut egui::Ui, rect: Rect, name: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.scope_builder(UiBuilder::new().id(id(("split", name))).max_rect(rect), |ui| {
        ui.shrink_clip_rect(rect);
        add(ui);
    });
}

fn pane(ui: &mut egui::Ui, rect: Rect, st: &mut AppState, active: bool, page: &impl Fn(&mut egui::Ui, &mut AppState)) {
    let (top, rest) = rect.split_top_bottom_at_y(rect.top() + STRIP);
    inside(ui, top, "strip", |ui| strip(ui, st, active));
    inside(ui, rest, "page", |ui| page(ui, st));
}

/// Draw the other pane, in the active one's place and without the keys,
/// typed text and dropped files of this frame, which aren't for it.
fn other_pane(ui: &mut egui::Ui, st: &mut AppState, draw: impl FnOnce(&mut egui::Ui, &mut AppState)) {
    let pointer = |e: &Event| {
        matches!(e, Event::PointerMoved(_) | Event::MouseMoved(_) | Event::PointerButton { .. } | Event::PointerGone | Event::MouseWheel { .. } | Event::Zoom(_) | Event::Touch { .. })
    };
    let (events, dropped, hovered) = ui.input_mut(|i| {
        let events = std::mem::take(&mut i.events);
        i.events = events.iter().filter(|e| pointer(e)).cloned().collect();
        (events, std::mem::take(&mut i.raw.dropped_files), std::mem::take(&mut i.raw.hovered_files))
    });
    let scopes = std::mem::take(&mut st.key_scopes);
    // What the calendar was asked is for the active pane's.
    let asked = (st.cal.jump_to.take(), std::mem::take(&mut st.cal.request_new_event), std::mem::take(&mut st.cal.request_import));
    st.in_other(|st| {
        spell(st);
        draw(ui, st);
    });
    spell(st);
    st.key_scopes = scopes;
    (st.cal.jump_to, st.cal.request_new_event, st.cal.request_import) = asked;
    ui.input_mut(|i| {
        i.events = events;
        i.raw.dropped_files = dropped;
        i.raw.hovered_files = hovered;
    });
}

/// Mark misspelled words as the note in place asks: it can be left
/// unchecked, or be the only one checked.
pub fn spell(st: &AppState) {
    let note = st.section == Section::Notes && st.open_note.is_some();
    let checked = if note { st.note_look().spell_check } else { st.settings.spell_check };
    crate::spell::set_enabled(checked, st.settings.spell_check || st.notes.marks.any_spell_checked());
}

fn section_look(section: Section) -> (Icon, &'static str) {
    match section {
        Section::Tasks => (Icon::Checklist, "Tasks"),
        Section::Calendar => (Icon::Calendar, "Calendar"),
        Section::Notes => (Icon::Notebook, "Notes"),
    }
}

/// The strip on top of a pane: what it shows (a menu to change it), and a
/// button to close it. The active one's name stands out over a line.
fn strip(ui: &mut egui::Ui, st: &mut AppState, active: bool) {
    let rect = ui.max_rect();
    let colors = theme::current(ui);
    ui.painter().rect_filled(rect, 0.0, theme::sidebar_fill(ui));
    let (width, color) = if active { (2.0, colors.accent) } else { (1.0, colors.border) };
    ui.painter().rect_filled(Rect::from_min_max(egui::pos2(rect.left(), rect.bottom() - width), rect.max), 0.0, color);
    let inner = rect.shrink2(egui::vec2(6.0, 1.0));
    ui.scope_builder(UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)), |ui| {
        let (_, label) = section_look(st.section);
        let mut text = RichText::new(label);
        if !active {
            text = text.color(ui.visuals().weak_text_color());
        }
        let menu = icons::menu_button(ui, text, "What this pane shows");
        egui::Popup::menu(&menu).show(|ui| {
            ui.set_min_width(150.0);
            for section in [Section::Tasks, Section::Calendar, Section::Notes] {
                if section.enabled(&st.settings) && ui.selectable_label(st.section == section, section_look(section).1).clicked() {
                    st.section = section;
                }
            }
            ui.separator();
            if ui.button("Swap sides").clicked() {
                st.split.ask(Request::SwapSides);
            }
            if ui.button("Close pane").clicked() {
                st.split.ask(Request::Close(if active { Side::Active } else { Side::Other }));
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if icons::button(ui, Icon::Close, false, "Close pane").clicked() {
                st.split.ask(Request::Close(if active { Side::Active } else { Side::Other }));
            }
        });
    });
}

/// The panes as tabs, where there is room for one only.
fn tabs(ui: &mut egui::Ui, st: &mut AppState) {
    let rect = ui.max_rect();
    let colors = theme::current(ui);
    ui.painter().rect_filled(rect, 0.0, theme::sidebar_fill(ui));
    let here = pane_name(st);
    let there = st.in_other(|st| pane_name(st)).unwrap_or_default();
    let names = if st.split.right { [there, here] } else { [here, there] };
    let width = (rect.width() - 34.0) / 2.0;
    for (i, name) in names.into_iter().enumerate() {
        let active = (i == 1) == st.split.right;
        let tab = Rect::from_min_size(rect.min + egui::vec2(width * i as f32, 0.0), egui::vec2(width, rect.height()));
        let response = ui.interact(tab, Id::new(("split tab", i)), Sense::click());
        response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, active, &name));
        let (line, color) = if active { (2.0, colors.accent) } else { (1.0, colors.border) };
        ui.painter().rect_filled(Rect::from_min_max(egui::pos2(tab.left(), tab.bottom() - line), tab.max), 0.0, color);
        let color = if active || response.hovered() { ui.visuals().text_color() } else { ui.visuals().weak_text_color() };
        let mut job = egui::text::LayoutJob::simple_singleline(name, egui::FontId::proportional(13.0), color);
        job.wrap = egui::text::TextWrapping::truncate_at_width((width - 20.0).max(20.0));
        let galley = ui.painter().layout_job(job);
        ui.painter().galley(tab.center() - galley.size() / 2.0, galley, color);
        if response.clicked() && !active {
            st.split.ask(Request::Switch);
        }
    }
    let close = Rect::from_min_max(egui::pos2(rect.right() - 32.0, rect.top()), egui::pos2(rect.right() - 2.0, rect.bottom()));
    ui.scope_builder(UiBuilder::new().max_rect(close).layout(Layout::left_to_right(Align::Center)), |ui| {
        if icons::button(ui, Icon::Close, false, "Close this pane").clicked() {
            st.split.ask(Request::Close(Side::Active));
        }
    });
}

/// "Notes: Mitosis": what the pane in place shows.
fn pane_name(st: &AppState) -> String {
    let (_, section) = section_look(st.section);
    let what = match st.section {
        Section::Tasks => Some(st.selection_title()),
        Section::Calendar => None,
        Section::Notes => st.open_note.as_ref().map(|n| n.title().to_owned()).or_else(|| st.outside.as_ref().map(|d| d.label().to_owned())),
    };
    match what {
        Some(what) => format!("{section}: {what}"),
        None => section.to_owned(),
    }
}

/// The button in the top bar.
pub fn button(ui: &mut egui::Ui, st: &mut AppState) {
    let on = st.split.on();
    let tip = st.keymap.tip(if on { "Close split screen" } else { "Split screen" }, Action::SplitScreen);
    if icons::button(ui, Icon::Split, on, &tip).clicked() {
        st.split.ask(Request::Toggle);
    }
}
