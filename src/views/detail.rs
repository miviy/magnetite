//! Task detail panel: the right-side editor for `st.selected_task`.
//!
//! * **Clone / compare / write-back**: the task is cloned, widgets edit the
//!   clone and the store is only touched (and marked dirty) when something
//!   actually changed. Operations that need store bookkeeping (completion and
//!   recurrence roll-forward, delete, duplicate, creating notes, switching to
//!   the notes section) are collected while drawing and applied afterwards.
//! * **Bounded memory**: text widgets use fixed ids, and their editor state
//!   (cursor + undo history) is dropped whenever another task is selected, so
//!   undo never leaks between tasks and nothing accumulates per visited task.
//! * Layout: header (checkbox, title, close), a two-column property grid,
//!   subtasks, notes and a footer with metadata and actions.

use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{self, vec2, Align2, Color32, FontId, Key, Margin, RichText, Sense, Stroke};

use crate::icons::{self, Icon};
use crate::model::{clean_tag, contains_ci, tag_eq, Id, Priority, RecurUnit, Recurrence, ReminderChoice, Status, Subtask, Task, TaskPlace, TaskStore};
use crate::quickadd::draft::DRAFT_ID;
use crate::state::AppState;
use crate::textbox::{self, TextBox};
use crate::theme::{self, Palette};
use crate::views::calendar::editor::time_select;
use crate::views::list::{clean_title, format_minutes, round_checkbox, toast_next_occurrence, toggle_done_with_toast};
use crate::widgets;

/// Width of the property label column.
const LABEL_W: f32 = 86.0;
/// Height of one property row's first line (matches `interact_size.y`).
const PROP_H: f32 = 24.0;
const SUB_ROW_H: f32 = 26.0;
/// From the edge of the "Add subtask" field to its text.
const SUB_ADD_TEXT: i8 = 26;
/// Width reserved for a subtask row's ↑ ↓ ✕ buttons.
const SUB_BUTTONS_W: f32 = 70.0;
pub(crate) const MAX_ESTIMATE_MIN: u32 = 100 * 60;
const MAX_REPEAT_EVERY: u16 = 999;
const NOTE_MATCHES: usize = 30;
const TAG_SUGGESTIONS: usize = 8;
/// Monday–Friday in `Recurrence::weekdays` (bit 0 = Monday).
const WEEKDAYS_MASK: u8 = 0b001_1111;
/// Notebook that "Create note for this task" puts new notes in.
const TASKS_NOTEBOOK: &str = "Tasks";

const STATE_ID: &str = "tempo.detail.state";
const SCROLL_ID: &str = "tempo.detail.scroll";
const TITLE_ID: &str = "tempo.detail.title";
/// The header's close button.
pub const CLOSE_ID: &str = "tempo.detail.close";
const NOTES_ID: &str = "tempo.detail.notes";
const TAG_INPUT_ID: &str = "tempo.detail.tag_input";
const SUB_ADD_ID: &str = "tempo.detail.sub_add";
const NOTE_FILTER_ID: &str = "tempo.detail.note_filter";

fn sub_id(i: usize) -> egui::Id {
    crate::split::id(("tempo.detail.sub", i))
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// Panel state kept in egui temp memory (one small entry, never persisted).
/// Reset whenever another task is selected.
#[derive(Clone, Debug, Default)]
struct DetailState {
    task: Option<Id>,
    tag_input: String,
    subtask_input: String,
    note_filter: String,
    /// "Custom…" repeat chosen: keep the custom editor open even when the
    /// rule happens to equal a preset.
    custom_repeat: bool,
    /// The "Link note…" menu was open last frame.
    note_menu_open: bool,
    /// Title before the current edit (restored if the title is cleared).
    title_backup: Option<String>,
    /// Text still being edited, including trailing spaces and an empty field.
    title_draft: Option<String>,
    /// Keyboard focus to hand over this frame.
    focus: Option<FocusReq>,
    /// Highest subtask count shown for this task (editor states to forget).
    max_subtasks: usize,
    history: super::history::Section,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusReq {
    AddSubtask,
    Subtask(usize),
    TagInput,
}

/// Operations applied after the edited clone has been written back.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    ToggleDone,
    SetStatus(Status),
    Close,
    OpenNote(String),
    CreateNote,
    Focus,
    Duplicate,
    Archive,
    Delete,
    /// Plan the task on this day, or take it off the plan (`None`).
    Plan(Option<NaiveDate>),
    History(super::history::Ask),
    /// Change a tag on every task.
    Tag(String, super::tags::Ask),
}

/// Per-frame constants.
struct Env {
    pal: Palette,
    today: NaiveDate,
    now: NaiveDateTime,
    week_starts_monday: bool,
    auto_urgent_days: u32,
    /// The focus timer is on (Settings > Focus timer).
    focus_timer: bool,
    /// What the automatic reminder of a task with a due time, and of one
    /// with only a date, is called.
    automatic_reminders: [Option<String>; 2],
}

impl Env {
    fn new(ui: &egui::Ui, st: &AppState) -> Self {
        Self {
            pal: theme::palette(ui, &st.settings),
            today: st.today,
            now: st.now,
            week_starts_monday: st.settings.week_starts_monday,
            auto_urgent_days: st.settings.auto_urgent_days,
            focus_timer: st.settings.focus_timer,
            automatic_reminders: crate::reminders::automatic_labels(&st.settings),
        }
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub fn show(ui: &mut egui::Ui, st: &mut AppState) {
    let Some(id) = st.selected_task else { return };
    let Some(orig) = st.store.task(id) else {
        st.selected_task = None;
        return;
    };
    let ctx = ui.ctx().clone();
    let state_id = crate::split::id(STATE_ID);
    let mut ds: DetailState = ctx.data(|d| d.get_temp(state_id)).unwrap_or_default();
    let switched = ds.task != Some(id);
    if switched {
        forget_editor_state(&ctx, ds.max_subtasks);
        ds = DetailState { task: Some(id), ..Default::default() };
    }
    let env = Env::new(ui, st);

    if ds.history.open {
        st.task_history.load_view(orig);
    }
    let mut t = orig.clone();
    let mut scroll = egui::ScrollArea::vertical().id_salt(SCROLL_ID).auto_shrink([false, false]);
    if switched {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    let action = {
        let st_ref: &AppState = st;
        scroll
            .show(ui, |ui| {
                super::beside_scroll_bar(ui);
                draw(ui, st_ref, &mut t, &mut ds, &env)
            })
            .inner
    };
    ds.max_subtasks = ds.max_subtasks.max(t.subtasks.len());

    if t != *orig {
        normalize_edits(&mut t, orig);
        if t != *orig {
            if let Some(dst) = st.store.task_mut(id) {
                *dst = t;
            }
        }
    }
    if let Some(a) = action {
        if matches!(a, Action::History(super::history::Ask::Restore(_))) {
            // The text fields' cursors and undo belong to the replaced text.
            forget_editor_state(&ctx, ds.max_subtasks);
            // Back to the task, as after restoring a note: the version the
            // restore keeps would otherwise appear under the pointer, with its
            // own Restore button where this one was.
            ds.history = Default::default();
        }
        apply_action(st, id, a);
    }
    ctx.data_mut(|d| d.insert_temp(state_id, ds));
}

/// The details of the task being typed in the add-task box
/// (`quickadd::draft`): the same fields, before the task is in the store.
pub fn show_new(ui: &mut egui::Ui, st: &mut AppState) {
    let Some(mut new) = st.new_task.take() else { return };
    let ctx = ui.ctx().clone();
    // Enter adds the task after a click in the panel too. While something
    // has keyboard focus or a menu is open, the key belongs to that.
    if st.key_scopes.task_actions && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter)) {
        new.add = true;
    }
    let state_id = crate::split::id(STATE_ID);
    let mut ds: DetailState = ctx.data(|d| d.get_temp(state_id)).unwrap_or_default();
    let switched = ds.task != Some(DRAFT_ID);
    if switched {
        forget_editor_state(&ctx, ds.max_subtasks);
        ds = DetailState { task: Some(DRAFT_ID), ..Default::default() };
    }
    let env = Env::new(ui, st);
    let mut scroll = egui::ScrollArea::vertical().id_salt(SCROLL_ID).auto_shrink([false, false]);
    if switched {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    let mut t = new.task.clone();
    crate::reminders::preview_automatic(&mut t, &st.settings, st.now);
    let mut action = None;
    scroll.show(ui, |ui| {
        super::beside_scroll_bar(ui);
        ui.add_space(4.0);
        new_header(ui, &t, &env, &mut action);
        // As tall as the buttons that take its place once the task is added.
        ui.horizontal(|ui| {
            ui.set_min_height(icons::ICON_W);
            let hint = if st.quick_add_text.trim().is_empty() {
                "New task. Type a title in the add-task box."
            } else {
                "New task. Press Enter to add it."
            };
            ui.label(RichText::new(hint).color(env.pal.muted));
        });
        section_break(ui);
        properties(ui, st, &mut t, &mut ds, &env, &mut action);
        section_break(ui);
        subtasks(ui, &mut t, &mut ds, &env);
        section_break(ui);
        notes_section(ui, &mut t);
        ui.add_space(8.0);
    });
    ds.max_subtasks = ds.max_subtasks.max(t.subtasks.len());
    match action {
        Some(Action::SetStatus(status)) => t.status = status,
        Some(Action::Close) => new.closed = true,
        Some(Action::OpenNote(rel)) => {
            open_linked(st, rel);
        }
        Some(Action::Tag(tag, ask)) => super::tags::apply(st, &tag, ask),
        // The other actions need a task in the store and aren't offered here.
        _ => {}
    }
    if t.auto_reminder.is_some() {
        // Only shown: it is nothing set by hand.
        (t.reminder, t.auto_reminder) = (None, None);
    }
    if t != new.task {
        normalize_edits(&mut t, &new.task);
        new.edit(t);
    }
    st.new_task = Some(new);
    ctx.data_mut(|d| d.insert_temp(state_id, ds));
}

/// Start the next new task with empty fields.
pub fn forget_new(ctx: &egui::Context) {
    let state_id = crate::split::id(STATE_ID);
    if let Some(ds) = ctx.data(|d| d.get_temp::<DetailState>(state_id)).filter(|ds| ds.task == Some(DRAFT_ID)) {
        forget_editor_state(ctx, ds.max_subtasks);
        ctx.data_mut(|d| d.remove::<DetailState>(state_id));
    }
}

/// The new task was added as `id`: carry on where its panel was, with the
/// same scroll position and anything half typed.
pub fn adopt_new(ctx: &egui::Context, id: Id) {
    ctx.data_mut(|d| {
        if let Some(mut ds) = d.get_temp::<DetailState>(crate::split::id(STATE_ID)).filter(|ds| ds.task == Some(DRAFT_ID)) {
            ds.task = Some(id);
            d.insert_temp(crate::split::id(STATE_ID), ds);
        }
    });
}

/// Drop the text editor states (cursor, undo history, spelling menu) of
/// the previous task.
fn forget_editor_state(ctx: &egui::Context, subtasks: usize) {
    use egui::text_edit::TextEditState;
    let fields = [TITLE_ID, NOTES_ID, TAG_INPUT_ID, SUB_ADD_ID, NOTE_FILTER_ID].map(crate::split::id).into_iter().chain((0..subtasks).map(sub_id));
    for id in fields {
        ctx.data_mut(|d| d.remove::<TextEditState>(id));
        crate::spell::forget(ctx, id);
    }
}

/// Keep derived fields consistent after editing.
fn normalize_edits(t: &mut Task, orig: &Task) {
    if t.due.is_none() {
        t.due_time = None;
    }
    if let (Some(rem), Some(old), Some(new)) = (t.reminder.filter(|r| Some(*r) == orig.reminder), orig.due_time, t.due_time) {
        // Another due time takes the task's reminder along, as the calendar does.
        if t.due == orig.due && old != new {
            t.reminder = rem.checked_add_signed(new - old).or(Some(rem));
        }
    }
    if t.reminder != orig.reminder {
        t.snoozed_until = None;
        t.reminder_fired = false;
    }
    if let Some(r) = t.recurrence.as_mut() {
        r.every = r.every.max(1);
        if r.unit != RecurUnit::Week {
            r.weekdays = 0;
        }
    }
}

fn apply_action(st: &mut AppState, id: Id, action: Action) {
    match action {
        Action::ToggleDone => {
            toggle_done_with_toast(st, id);
        }
        Action::SetStatus(s) => {
            if st.store.set_status(id, s) {
                toast_next_occurrence(st, id);
            }
        }
        Action::Close => st.selected_task = None,
        Action::OpenNote(rel) => {
            open_linked(st, rel);
        }
        Action::CreateNote => create_linked_note(st, id),
        Action::Focus => crate::pomodoro::start_for_task(st, id),
        Action::Duplicate => {
            if let Some(n) = st.store.duplicate_task(id) {
                st.select_task(n);
                st.toast("Task duplicated");
            }
        }
        Action::Archive => crate::archive::quick(st, &[crate::archive::Key::Active(crate::archive::Kind::Tasks, id)]),
        Action::Delete => st.delete_task_with_undo(id),
        Action::Plan(day) => {
            let Some(task) = st.store.task(id).cloned() else { return };
            match day {
                Some(day) => st.plan.plan(&task, day, None),
                None => st.plan.unplan_task(&task),
            };
        }
        Action::History(super::history::Ask::Restore(i)) => {
            let Some(task) = st.store.task(id) else { return };
            let Some(Ok(versions)) = st.task_history.view(task) else { return };
            let Some(version) = versions.get(i).cloned() else { return };
            match st.task_history.restore(&mut st.store, id, &version.item) {
                Ok(()) => st.toast_ok(super::history::restored_text(version.at, st.today)),
                Err(e) => st.toast_err(format!("Could not restore this version: {e}")),
            }
        }
        Action::Tag(tag, ask) => super::tags::apply(st, &tag, ask),
        Action::History(super::history::Ask::Clear) => {
            st.confirm = Some(super::history::confirm_clear("task", crate::state::ConfirmAction::ClearTaskHistory(id)));
        }
    }
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

fn draw(ui: &mut egui::Ui, st: &AppState, t: &mut Task, ds: &mut DetailState, env: &Env) -> Option<Action> {
    let mut action = None;
    ui.add_space(4.0);
    header(ui, t, ds, env, &mut action);
    task_actions(ui, ds, env, &mut action);
    section_break(ui);
    properties(ui, st, t, ds, env, &mut action);
    section_break(ui);
    subtasks(ui, t, ds, env);
    section_break(ui);
    notes_section(ui, t);
    section_break(ui);
    footer(ui, t, env);
    if ds.history.open {
        use crate::history::tasks::{changed_fields, Field};
        section_break(ui);
        let ask = ds.history.show(ui, &env.pal, env.today, st.task_history.view(t), t, changed_fields, Field::label, |v, f| old_value(st, v, f, env));
        action = ask.map(Action::History).or(action);
    }
    ui.add_space(8.0);
    action
}

/// How a field read in an earlier version.
fn old_value(st: &AppState, v: &Task, field: crate::history::tasks::Field, env: &Env) -> String {
    use crate::history::tasks::Field;
    let none = || "None".to_string();
    let day = |d: NaiveDate| super::history::date_label(d, env.today);
    let date = |d: Option<NaiveDate>| d.map_or_else(none, day);
    match field {
        Field::Title => v.title.clone(),
        Field::Notes if v.notes.is_empty() => none(),
        Field::Notes => v.notes.clone(),
        Field::List => list_path(&st.store, v.list),
        Field::Folder => v.folder.map_or_else(none, |f| st.store.task_folder(v.list, f).map_or_else(|| "A deleted folder".into(), |f| f.name.clone())),
        Field::Due => match (v.due, v.due_time) {
            (Some(d), Some(t)) => format!("{} {}", day(d), widgets::friendly_time(t)),
            (d, _) => date(d),
        },
        Field::Start => date(v.start),
        Field::Reminder => match v.reminder_choice() {
            ReminderChoice::Automatic => "Automatic".to_string(),
            ReminderChoice::Never => none(),
            ReminderChoice::At(r) => format!("{} {}", day(r.date()), widgets::friendly_time(r.time())),
        },
        Field::Repeat => v.recurrence.map_or_else(|| "Never".to_string(), |r| r.describe()),
        Field::Priority => v.priority.label().to_string(),
        Field::Important => if v.important { "Yes" } else { "No" }.to_string(),
        Field::Urgent => match v.urgent {
            None => "Automatic",
            Some(true) => "Yes",
            Some(false) => "No",
        }
        .to_string(),
        Field::Tags if v.tags.is_empty() => none(),
        Field::Tags => v.tags.iter().map(|t| format!("#{t}")).collect::<Vec<_>>().join(" "),
        Field::Subtasks if v.subtasks.is_empty() => none(),
        Field::Subtasks => v.subtasks.iter().map(|s| format!("{} {}", if s.done { "\u{2713}" } else { "\u{2022}" }, s.title)).collect::<Vec<_>>().join("\n"),
        Field::Estimate => v.estimate_min.map_or_else(none, format_minutes),
    }
}

fn section_break(ui: &mut egui::Ui) {
    ui.add_space(2.0);
    ui.separator();
    ui.add_space(2.0);
}

fn section_title(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).font(theme::bold(14.0)));
}

fn header(ui: &mut egui::Ui, t: &mut Task, ds: &mut DetailState, env: &Env, action: &mut Option<Action>) {
    ui.horizontal_top(|ui| {
        let done = t.is_done();
        let ring = widgets::priority_color(t.priority, &env.pal);
        let check = round_checkbox(ui, done, ring, 26.0).on_hover_text(if done { "Mark as not done" } else { "Complete" });
        if check.clicked() {
            *action = Some(Action::ToggleDone);
        }

        let title_id = crate::split::id(TITLE_ID);
        let focused = ui.memory(|m| m.has_focus(title_id));
        let color = if done { env.pal.muted } else { ui.visuals().text_color() };
        // Leave exactly the close button's width, or the panel grows each frame.
        let close_w = icons::ICON_W + ui.spacing().item_spacing.x;
        let width = (ui.available_width() - close_w).max(40.0);
        let mut title = ds.title_draft.take().unwrap_or_else(|| t.title.clone());
        let out = TextBox::title(egui::TextEdit::multiline(&mut title)
            .id(title_id)
            .font(FontId::proportional(18.0))
            .text_color(color)
            .desired_rows(1)
            .desired_width(width)
            // Titles are single paragraphs: Enter finishes editing.
            .return_key(None)
            .hint_text("Task title"))
            .show(ui);
        let respelled = crate::spell::field(ui, &out, &mut title);
        let resp = out.response.response;
        if (focused || resp.has_focus()) && ds.title_backup.is_none() {
            ds.title_backup = Some(t.title.clone());
        }
        if resp.changed() || respelled {
            // Pasted line breaks become spaces (same char count keeps the cursor valid).
            if title.chars().any(char::is_control) {
                title = title.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
            }
            let clean = clean_title(&title);
            if !clean.is_empty() {
                t.title = clean;
            } else if let Some(old) = ds.title_backup.as_ref() {
                t.title.clone_from(old);
            }
        }
        if resp.has_focus() && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter)) {
            resp.surrender_focus();
        }
        if resp.has_focus() {
            ds.title_draft = Some(title);
        } else {
            ds.title_backup = None;
        }

        let close = icons::button_with_id(ui, crate::split::id(CLOSE_ID), Icon::Close, false, "Close details (Esc)");
        if close.clicked() {
            *action = Some(Action::Close);
        }
    });
}

/// The header of a task that isn't added yet. The title is typed in the
/// add-task box, so here it is only shown, where it will be once added.
fn new_header(ui: &mut egui::Ui, t: &Task, env: &Env, action: &mut Option<Action>) {
    ui.horizontal_top(|ui| {
        let (ring, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
        ui.painter().circle_stroke(ring.center(), 26.0 * 0.42, Stroke::new(1.5, widgets::priority_color(t.priority, &env.pal)));
        let close_w = icons::ICON_W + ui.spacing().item_spacing.x;
        let width = (ui.available_width() - close_w).max(40.0);
        egui::Frame::new().inner_margin(Margin::symmetric(4, 2)).show(ui, |ui| {
            ui.set_width(width - 8.0);
            ui.add(egui::Label::new(RichText::new(&t.title).size(18.0)).wrap());
        });
        let close = icons::button_with_id(ui, crate::split::id(CLOSE_ID), Icon::Close, false, "Close details (Esc). The task stays in the add-task box.");
        if close.clicked() {
            *action = Some(Action::Close);
        }
    });
}

/// One property row: a muted label column and a value column.
pub(super) fn prop_row<R>(ui: &mut egui::Ui, label: &str, tip: &str, muted: Color32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.horizontal_top(|ui| {
        let (rect, resp) = ui.allocate_exact_size(vec2(LABEL_W, PROP_H), Sense::hover());
        if ui.is_rect_visible(rect) {
            ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, label, FontId::proportional(13.5), muted);
        }
        resp.on_hover_text(tip);
        ui.vertical(add).inner
    })
    .inner
}

fn properties(ui: &mut egui::Ui, st: &AppState, t: &mut Task, ds: &mut DetailState, env: &Env, action: &mut Option<Action>) {
    let m = env.pal.muted;
    prop_row(ui, "List", "The list this task belongs to", m, |ui| list_combo(ui, &st.store, t));
    if st.store.list(t.list).is_some_and(|l| !l.folders.is_empty()) {
        prop_row(ui, "Folder", "The folder of the list this task is in", m, |ui| folder_combo(ui, &st.store, t));
    }
    prop_row(ui, "Status", "Workflow state (the columns of the Board view)", m, |ui| status_combo(ui, t, action));
    prop_row(ui, "Priority", "Priority also colours the task's checkbox", m, |ui| priority_buttons(ui, t, env));
    prop_row(ui, "Important", "Important tasks fill the top row of the Eisenhower matrix", m, |ui| {
        important_toggle(ui, t, env)
    });
    prop_row(ui, "Urgency", "The Eisenhower matrix's urgent / not urgent axis", m, |ui| urgency_buttons(ui, t, env));
    prop_row(ui, "Due", "Due date and optional time", m, |ui| due_editor(ui, st, t, env));
    prop_row(ui, "Start", "Defer: hide the task from Today and Next 7 days until this date", m, |ui| {
        start_editor(ui, t, env)
    });
    // Kept out of the way until the planner is in use: in the Plan view, or
    // on a task that is planned.
    // The plan refers to tasks by id, so a new task has to be added first.
    if t.id != DRAFT_ID && (st.view() == crate::model::ViewMode::Plan || st.plan.open_day(t).is_some()) {
        prop_row(ui, "Plan", "The day you mean to do it (the Plan view). It doesn't change the due date.", m, |ui| {
            plan_editor(ui, st, t, env, action)
        });
    }
    prop_row(ui, "Reminder", "When to show a reminder notification", m, |ui| reminder_editor(ui, st, t, env));
    prop_row(ui, "Repeat", "Completing a repeating task schedules its next occurrence", m, |ui| {
        repeat_editor(ui, t, ds, env)
    });
    prop_row(ui, "Estimate", "Estimated effort", m, |ui| estimate_editor(ui, t));
    prop_row(ui, "Tags", "Tags group tasks across lists (see the sidebar). Click one to rename or recolour it.", m, |ui| tags_editor(ui, &st.store, t, ds, env, action));
    // With Notes turned off the link is kept but not offered.
    if st.settings.notes_section {
        prop_row(ui, "Linked note", "A Markdown note that belongs to this task", m, |ui| {
            note_link(ui, st, t, ds, env, action)
        });
    }
}

// ----- individual properties ----------------------------------------------

fn list_combo(ui: &mut egui::Ui, store: &TaskStore, t: &mut Task) {
    let text_color = ui.visuals().text_color();
    let current = dot_job(widgets::list_color(store, t.list), &list_path(store, t.list), text_color);
    let width = ui.available_width().clamp(110.0, 240.0);
    egui::ComboBox::from_id_salt("tempo.detail.list")
        .selected_text(current)
        .width(width)
        .truncate()
        .show_ui(ui, |ui| {
            for (lid, name, color) in list_entries(store) {
                let selected = lid == t.list;
                if ui.add(egui::Button::selectable(selected, dot_job(color, &name, text_color))).clicked() && !selected {
                    t.list = lid;
                    t.folder = None;
                    t.order = store.next_task_order(lid);
                }
            }
        });
}

/// The folders of the task's list.
fn folder_combo(ui: &mut egui::Ui, store: &TaskStore, t: &mut Task) {
    let Some(list) = store.list(t.list) else { return };
    let current = t.folder.and_then(|f| list.task_folder(f)).map_or("None", |f| f.name.as_str());
    let width = ui.available_width().clamp(110.0, 240.0);
    egui::ComboBox::from_id_salt("tempo.detail.folder").selected_text(current).width(width).truncate().show_ui(ui, |ui| {
        for (id, name) in std::iter::once((None, "None")).chain(list.folders.iter().map(|f| (Some(f.id), f.name.as_str()))) {
            if ui.selectable_label(t.folder == id, name).clicked() && t.folder != id {
                t.folder = id;
                t.order = store.next_task_order(t.list);
            }
        }
    });
}

fn status_combo(ui: &mut egui::Ui, t: &Task, action: &mut Option<Action>) {
    let width = ui.available_width().clamp(110.0, 240.0);
    egui::ComboBox::from_id_salt("tempo.detail.status").selected_text(t.status.label()).width(width).show_ui(ui, |ui| {
        for s in Status::ALL {
            if ui.selectable_label(t.status == s, s.label()).clicked() && t.status != s {
                *action = Some(Action::SetStatus(s));
            }
        }
    });
}

fn priority_buttons(ui: &mut egui::Ui, t: &mut Task, env: &Env) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for p in Priority::ALL {
            let color = widgets::priority_color(p, &env.pal);
            let label = if p == Priority::Medium { "Med" } else { p.label() };
            let text = RichText::new(label).color(color);
            let tip = if p == Priority::None { "No priority".to_string() } else { format!("{} priority", p.label()) };
            if ui.add(egui::Button::selectable(t.priority == p, text)).on_hover_text(tip).clicked() {
                t.priority = p;
            }
        }
    });
}

fn important_toggle(ui: &mut egui::Ui, t: &mut Task, env: &Env) {
    ui.horizontal_wrapped(|ui| {
        let (icon, color, text) = if t.important {
            (Icon::StarFilled, env.pal.warn, "Important")
        } else {
            (Icon::Star, env.pal.muted, "Not important")
        };
        let r = ui.add(egui::Button::selectable(t.important, (icons::slot(ui), text)));
        icons::paint_leading(ui, &r, icon, color);
        if r.on_hover_text("Toggle the Important flag (also shown in the Important list)").clicked() {
            t.important = !t.important;
        }
        if !t.important && t.priority == Priority::High {
            ui.label(RichText::new("High priority counts as important").small().color(env.pal.muted));
        }
    });
}

fn urgency_buttons(ui: &mut egui::Ui, t: &mut Task, env: &Env) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let days = env.auto_urgent_days;
        let status = if t.is_urgent(env.today, days) { "Urgent" } else { "Not urgent" };
        let auto_tip = format!("Currently {status}. Auto marks tasks urgent when overdue or due within {days} days.");
        for (value, label, tip) in [
            (None, "Auto", auto_tip.as_str()),
            (Some(true), "Urgent", "Always urgent"),
            (Some(false), "Not urgent", "Never urgent"),
        ] {
            if ui.add(egui::Button::selectable(t.urgent == value, label)).on_hover_text(tip).clicked() {
                t.urgent = value;
            }
        }
    });
}

fn due_editor(ui: &mut egui::Ui, st: &AppState, t: &mut Task, env: &Env) {
    ui.horizontal_wrapped(|ui| {
        let old = t.due;
        let mut due = t.due;
        if widgets::date_picker_button(ui, "due", &mut due, env.today, env.week_starts_monday) {
            match due {
                // Keep due-relative reminders aligned, as calendar moves do.
                Some(day) if old.is_some() => {
                    super::calendar::change_due(t, day);
                }
                _ => t.due = due,
            }
        }
        if let Some(day) = t.due {
            let mut timed = t.due_time.is_some();
            if ui.checkbox(&mut timed, "").on_hover_text("Due at a time of day").changed() {
                t.due_time = timed.then(|| st.settings.default_due_time(day, env.now));
            }
            match t.due_time.as_mut() {
                Some(time) => {
                    time_select(ui, "tempo.detail.due_time", time, None);
                }
                None => {
                    ui.weak("No time");
                }
            }
        }
        if t.is_overdue(env.now) {
            ui.label(RichText::new("Overdue").small().color(env.pal.danger));
        }
    });
}

fn start_editor(ui: &mut egui::Ui, t: &mut Task, env: &Env) {
    ui.horizontal_wrapped(|ui| {
        widgets::date_picker_button(ui, "start", &mut t.start, env.today, env.week_starts_monday);
        if let Some(s) = t.start {
            if t.due.is_some_and(|d| s > d) {
                ui.label(RichText::new("Starts after it is due").small().color(env.pal.warn));
            } else if s > env.today {
                ui.label(RichText::new("Hidden from Today until then").small().color(env.pal.muted));
            }
        }
    });
}

/// The day the task is planned on (and not done there yet).
fn plan_editor(ui: &mut egui::Ui, st: &AppState, t: &Task, env: &Env, action: &mut Option<Action>) {
    ui.horizontal_wrapped(|ui| {
        let planned = st.plan.open_day(t);
        let mut day = planned;
        if widgets::date_picker_button(ui, "plan", &mut day, env.today, env.week_starts_monday) && day != planned {
            *action = Some(Action::Plan(day));
        }
        if planned.is_some() && icons::small_button(ui, Icon::Close, env.pal.muted, "Take it off the plan").clicked() {
            *action = Some(Action::Plan(None));
        }
    });
}

fn reminder_editor(ui: &mut egui::Ui, st: &AppState, t: &mut Task, env: &Env) {
    ui.horizontal_wrapped(|ui| {
        let mut date = t.reminder.map(|r| r.date());
        if widgets::date_picker_button(ui, "reminder", &mut date, env.today, env.week_starts_monday) {
            let time = t.reminder.map(|r| r.time()).or(t.due_time).unwrap_or_else(nine_am);
            t.set_reminder(date.map_or(ReminderChoice::Never, |d| {
                let at = d.and_time(time);
                // Only the day was picked, so the reminder must not go off at once.
                ReminderChoice::At(if d == env.today { st.settings.upcoming_reminder(at, env.now) } else { at })
            }));
        }
        if let Some(rem) = t.reminder {
            let mut time = rem.time();
            if time_select(ui, "tempo.detail.reminder_time", &mut time, None) {
                t.set_reminder(ReminderChoice::At(rem.date().and_time(time)));
            }
        }
        let quick = icons::menu_button(ui, "Quick", "Quick reminder presets");
        let choice = t.reminder_choice();
        let automatic = env.automatic_reminders[usize::from(t.due_time.is_none())].as_deref().filter(|_| t.due.is_some());
        egui::Popup::menu(&quick).show(|ui| {
            if let Some(label) = automatic {
                let on = choice == ReminderChoice::Automatic;
                let r = ui.add(egui::Button::selectable(on, format!("Automatic: {label}")));
                if r.on_hover_text("Follows the due date. Change it for all tasks in Settings > Notifications.").clicked() {
                    if !on {
                        t.set_reminder(ReminderChoice::Automatic);
                    }
                    ui.close();
                }
                ui.separator();
            }
            for p in ReminderPreset::ALL {
                let value = reminder_preset(p, t.due, t.due_time, env.now);
                let usable = value.filter(|v| *v > env.now);
                let r = ui.add_enabled(usable.is_some(), egui::Button::new(p.label()));
                let r = match value {
                    None => r.on_disabled_hover_text("Needs a due date"),
                    Some(_) if usable.is_none() => r.on_disabled_hover_text("That time has already passed"),
                    Some(v) => r.on_hover_text(format!(
                        "{} {}",
                        widgets::friendly_date(v.date(), env.today),
                        widgets::friendly_time(v.time())
                    )),
                };
                if r.clicked() {
                    if let Some(at) = usable {
                        t.set_reminder(ReminderChoice::At(at));
                    }
                    ui.close();
                }
            }
            ui.separator();
            if ui.add_enabled(t.reminder.is_some() || automatic.is_some() && !t.no_reminder, egui::Button::new("No reminder")).clicked() {
                t.set_reminder(ReminderChoice::Never);
                ui.close();
            }
        });
        let note = |ui: &mut egui::Ui, text: &str, tip: &str| {
            ui.label(RichText::new(text).small().color(env.pal.muted)).on_hover_text(tip);
        };
        match (t.reminder, t.reminder_choice()) {
            (Some(rem), _) if rem <= env.now => note(ui, "Passed", "Change it to be reminded again."),
            (Some(_), ReminderChoice::Automatic) => {
                note(ui, "Automatic", "Follows the due date, as chosen in Settings > Notifications. Change it here for this task alone.");
            }
            (None, ReminderChoice::Never) if t.due.is_some() => note(ui, "Off", "This task doesn't remind you."),
            _ => {}
        }
    });
}

fn repeat_editor(ui: &mut egui::Ui, t: &mut Task, ds: &mut DetailState, env: &Env) {
    let preset = RepeatPreset::of(t.recurrence);
    let shown = if ds.custom_repeat && t.recurrence.is_some() { RepeatPreset::Custom } else { preset };
    let width = ui.available_width().clamp(110.0, 160.0);
    egui::ComboBox::from_id_salt("tempo.detail.repeat").selected_text(shown.label()).width(width).show_ui(ui, |ui| {
        for p in RepeatPreset::ALL {
            if ui.selectable_label(shown == p, p.label()).clicked() {
                if p == RepeatPreset::Custom {
                    ds.custom_repeat = true;
                    if t.recurrence.is_none() {
                        t.recurrence = Some(Recurrence::simple(1, RecurUnit::Week));
                    }
                } else {
                    ds.custom_repeat = false;
                    t.recurrence = p.rule();
                }
            }
        }
    });
    if shown == RepeatPreset::Custom {
        if let Some(rule) = t.recurrence.as_mut() {
            custom_repeat_editor(ui, rule, env);
        }
    }
    if let Some(rule) = t.recurrence {
        ui.label(RichText::new(rule.describe()).small().color(env.pal.muted));
        if let Some(next) = rule.next_on_completion(t.due, env.today) {
            ui.label(
                RichText::new(format!("Next: {}", widgets::friendly_date(next, env.today))).small().color(env.pal.muted),
            )
            .on_hover_text("Completing the task today moves its due date here");
        }
    }
}

fn custom_repeat_editor(ui: &mut egui::Ui, rule: &mut Recurrence, env: &Env) {
    ui.horizontal_wrapped(|ui| {
        ui.label("Every");
        let mut n = rule.every.clamp(1, MAX_REPEAT_EVERY);
        if ui.add(crate::textbox::Number(egui::DragValue::new(&mut n).range(1..=MAX_REPEAT_EVERY).speed(0.1))).changed() {
            rule.every = n.max(1);
        }
        egui::ComboBox::from_id_salt("tempo.detail.repeat_unit")
            .selected_text(unit_label(rule.unit, n))
            .width(76.0)
            .show_ui(ui, |ui| {
                for u in [RecurUnit::Day, RecurUnit::Week, RecurUnit::Month, RecurUnit::Year] {
                    if ui.selectable_label(rule.unit == u, unit_label(u, n)).clicked() {
                        rule.unit = u;
                        if u != RecurUnit::Week {
                            rule.weekdays = 0;
                        }
                    }
                }
            });
    });
    if rule.unit == RecurUnit::Week {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            for (bit, short, full) in weekday_order(env.week_starts_monday) {
                let on = rule.weekdays & (1 << bit) != 0;
                let b = egui::Button::selectable(on, short).min_size(vec2(24.0, 22.0));
                if ui.add(b).on_hover_text(full).clicked() {
                    rule.weekdays ^= 1 << bit;
                }
            }
        });
        if rule.weekdays == 0 {
            ui.label(RichText::new("On the same weekday as the due date").small().color(env.pal.muted));
        }
    }
    ui.checkbox(&mut rule.from_completion, "Repeat from completion date")
        .on_hover_text("Count the next date from the day you complete it instead of the due date");
}

fn estimate_editor(ui: &mut egui::Ui, t: &mut Task) {
    ui.horizontal(|ui| {
        let mut m = t.estimate_min.unwrap_or(0).min(MAX_ESTIMATE_MIN);
        let r = ui.add(
            crate::textbox::Number(egui::DragValue::new(&mut m)
                .range(0..=MAX_ESTIMATE_MIN)
                .speed(1.0)
                .custom_formatter(|v, _| {
                    let mins = v.max(0.0).round() as u32;
                    if mins == 0 { "None".to_string() } else { format_minutes(mins) }
                })
                .custom_parser(parse_minutes)),
        );
        if r.on_hover_text("Drag, or click and type: 45, 90m, 1h 30m, 1.5h").changed() {
            t.estimate_min = (m > 0).then_some(m);
        }
    });
}

fn tags_editor(ui: &mut egui::Ui, store: &TaskStore, t: &mut Task, ds: &mut DetailState, env: &Env, action: &mut Option<Action>) {
    let bg = theme::current(ui).base;
    let input_id = crate::split::id(TAG_INPUT_ID);
    let mut field_active = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let mut remove = None;
        for (i, tag) in t.tags.iter().enumerate() {
            let (removed, ask) = tag_chip(ui, store, tag, bg);
            if removed {
                remove = Some(i);
            }
            if let Some(ask) = ask {
                *action = Some(Action::Tag(tag.clone(), ask));
            }
        }
        if let Some(i) = remove {
            t.tags.remove(i);
        }
        let r = ui.add(
            TextBox::new(egui::TextEdit::singleline(&mut ds.tag_input).id(input_id).hint_text("Add tag").desired_width(90.0)).margin(Margin::symmetric(8, 2)),
        );
        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !ds.tag_input.trim().is_empty() {
            add_tags(&mut t.tags, &ds.tag_input);
            ds.tag_input.clear();
            ds.focus = Some(FocusReq::TagInput);
        }
        if ds.focus == Some(FocusReq::TagInput) {
            r.request_focus();
            ds.focus = None;
        }
        // `lost_focus` too: a click on a suggestion blurs the field first.
        field_active = r.has_focus() || r.lost_focus();
    });

    if field_active || !ds.tag_input.trim().is_empty() {
        let all = store.all_tags();
        let suggestions = tag_suggestions(&all, &t.tags, &ds.tag_input, TAG_SUGGESTIONS);
        if !suggestions.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(RichText::new("Suggestions:").small().color(env.pal.muted));
                for s in suggestions {
                    let b = egui::Button::new(RichText::new(format!("#{s}")).small().color(super::tags::colors(store, &s, bg).0)).frame(false);
                    if ui.add(b).on_hover_text("Add this tag").clicked() {
                        add_tag(&mut t.tags, &s);
                        ds.tag_input.clear();
                        ds.focus = Some(FocusReq::TagInput);
                    }
                }
            });
        }
    }
}

/// A "#tag ✕" chip. Returns whether its ✕ was clicked, and what was picked
/// from the menu that a click on its name opens.
fn tag_chip(ui: &mut egui::Ui, store: &TaskStore, tag: &str, bg: Color32) -> (bool, Option<super::tags::Ask>) {
    let mut remove = false;
    let mut ask = None;
    let (color, fill) = super::tags::colors(store, tag, bg);
    let label = format!("#{}", widgets::ellipsize(tag, 28));
    // A frame doesn't know its width before it is drawn, so it can't wrap by itself.
    let font = egui::TextStyle::Small.resolve(ui.style());
    let width = ui.painter().layout_no_wrap(label.clone(), font, color).size().x + 7.0 + 18.0 + 2.0;
    if width > ui.available_size_before_wrap().x {
        ui.end_row();
    }
    egui::Frame::new()
        .fill(fill)
        .corner_radius(theme::card_radius())
        .inner_margin(Margin { left: 7, right: 2, top: 0, bottom: 0 })
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let name = egui::Label::new(RichText::new(label).small().color(color)).selectable(false).sense(Sense::click());
                let name = ui.add(name).on_hover_cursor(egui::CursorIcon::PointingHand);
                ask = egui::Popup::menu(&name).show(|ui| {
                    let show = ui.button("Show tasks").clicked().then_some(super::tags::Ask::Show);
                    show.or(super::tags::menu(ui, store, tag))
                }).and_then(|r| r.inner);
                if icons::small_button(ui, Icon::Close, color, &format!("Remove #{tag}")).clicked() {
                    remove = true;
                }
            });
        });
    (remove, ask)
}

fn note_link(ui: &mut egui::Ui, st: &AppState, t: &mut Task, ds: &mut DetailState, env: &Env, action: &mut Option<Action>) {
    if let Some(rel) = t.note.clone() {
        ui.horizontal_wrapped(|ui| {
            let exists = st.notes.entries.iter().any(|e| !e.is_dir && e.rel == rel);
            let mut text = RichText::new(note_display_name(&rel));
            if !exists {
                text = text.strikethrough().color(env.pal.muted);
            }
            let r = ui.add_enabled(exists, egui::Button::new(text).truncate());
            let r = if exists {
                r.on_hover_text(format!("Open {rel} in Notes"))
            } else {
                r.on_disabled_hover_text(format!("{rel} was moved or deleted"))
            };
            if r.clicked() {
                *action = Some(Action::OpenNote(rel.clone()));
            }
            let unlink = icons::button(ui, Icon::Close, false, "Unlink the note (the note itself is kept)");
            if unlink.clicked() {
                t.note = None;
            }
        });
    } else {
        link_note_menu(ui, st, t, ds, env, action);
    }
}

fn link_note_menu(ui: &mut egui::Ui, st: &AppState, t: &mut Task, ds: &mut DetailState, env: &Env, action: &mut Option<Action>) {
    use egui::containers::menu::{MenuButton, MenuConfig};
    let just_opened = !ds.note_menu_open;
    // Clicks into the filter field must not close the menu.
    let config = MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    let button = egui::Button::new(RichText::new("Link note\u{2026}").color(env.pal.muted));
    let (resp, inner) = MenuButton::from_button(button).config(config).ui(ui, |ui| {
        ui.set_min_width(240.0);
        ui.set_max_width(320.0);
        let filter_id = Some(crate::split::id(NOTE_FILTER_ID));
        let filter = widgets::search_field_as(ui, filter_id, &mut ds.note_filter, "Filter notes", ui.available_width());
        if just_opened {
            filter.request_focus();
        }
        let enter = filter.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let needle = ds.note_filter.trim().to_lowercase();
        let mut picked: Option<String> = None;
        let mut first: Option<&str> = None;
        let mut shown = 0usize;
        let mut more = 0usize;
        egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
            for e in st.notes.notes() {
                if !contains_ci(&e.rel, &needle) {
                    continue;
                }
                if shown >= NOTE_MATCHES {
                    more += 1;
                    continue;
                }
                shown += 1;
                first.get_or_insert(e.rel.as_str());
                let folder = parent_dir(&e.rel);
                let mut job = LayoutJob::default();
                job.append(&e.name, 0.0, TextFormat::simple(FontId::proportional(14.0), ui.visuals().text_color()));
                if let Some(ext) = e.shown_ext() {
                    job.append(&format!(".{ext}"), 0.0, TextFormat::simple(FontId::proportional(14.0), env.pal.muted));
                }
                if !folder.is_empty() {
                    job.append(folder, 8.0, TextFormat::simple(FontId::proportional(11.5), env.pal.muted));
                }
                if ui.add(egui::Button::new(job).frame(false).truncate()).on_hover_text(&e.rel).clicked() {
                    picked = Some(e.rel.clone());
                }
            }
            if shown == 0 {
                let msg = if needle.is_empty() { "No notes yet" } else { "No matching notes" };
                ui.label(RichText::new(msg).color(env.pal.muted));
            }
            if more > 0 {
                ui.label(RichText::new(format!("{more} more matches. Refine your search.")).small().color(env.pal.muted));
            }
        });
        if picked.is_none() && enter {
            picked = first.map(str::to_string);
        }
        if let Some(rel) = picked {
            t.note = Some(rel);
            ds.note_filter.clear();
            ui.close();
        }
        if t.id == DRAFT_ID {
            return; // a note of its own needs the task to be there
        }
        ui.separator();
        let create = ui.button("+ Create note for this task");
        if create.on_hover_text("Creates a Markdown note in the \u{201c}Tasks\u{201d} notebook and links it").clicked() {
            *action = Some(Action::CreateNote);
            ui.close();
        }
    });
    ds.note_menu_open = inner.is_some();
    resp.on_hover_text("Link a Markdown note to this task");
}

// ----- subtasks, notes, footer ------------------------------------------

fn subtasks(ui: &mut egui::Ui, t: &mut Task, ds: &mut DetailState, env: &Env) {
    let (done, total) = t.subtask_progress();
    ui.horizontal(|ui| {
        section_title(ui, "Subtasks");
        if total > 0 {
            ui.label(RichText::new(format!("{done}/{total}")).color(env.pal.muted));
        }
    });
    if total > 0 {
        let fill = if done == total { env.pal.ok } else { env.pal.accent };
        ui.add(egui::ProgressBar::new(done as f32 / total as f32).desired_height(4.0).fill(fill));
        ui.add_space(2.0);
    }

    let len = t.subtasks.len();
    let mut op: Option<SubOp> = None;
    let mut focus_add = false;
    for i in 0..len {
        let id = sub_id(i);
        if ds.focus == Some(FocusReq::Subtask(i)) {
            ui.memory_mut(|m| m.request_focus(id));
            ds.focus = None;
        }
        let row_rect = egui::Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), SUB_ROW_H));
        let focused = ui.memory(|m| m.has_focus(id));
        let show_buttons = focused || ui.rect_contains_pointer(row_rect);
        ui.horizontal(|ui| {
            ui.set_min_height(SUB_ROW_H);
            let Some(s) = t.subtasks.get_mut(i) else { return };
            let ring = if s.done { env.pal.ok } else { env.pal.muted };
            let check = round_checkbox(ui, s.done, ring, 18.0);
            if check.on_hover_text(if s.done { "Mark as not done" } else { "Complete subtask" }).clicked() {
                s.done = !s.done;
            }
            let width = (ui.available_width() - SUB_BUTTONS_W).max(40.0);
            let is_done = s.done;
            let muted = env.pal.muted;
            let mut strike = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap: f32| {
                let mut fmt = TextFormat::simple(FontId::proportional(14.0), muted);
                fmt.strikethrough = Stroke::new(1.0, muted);
                let mut job = LayoutJob::single_section(buf.as_str().to_owned(), fmt);
                job.wrap.max_width = wrap;
                ui.fonts_mut(|f| f.layout_job(job))
            };
            let mut edit = egui::TextEdit::singleline(&mut s.title)
                .id(id)
                .font(FontId::proportional(14.0))
                .desired_width(width);
            if is_done {
                edit = edit.layouter(&mut strike);
            }
            let out = TextBox::title(edit).margin(Margin::symmetric(2, 2)).show(ui);
            if !is_done {
                crate::spell::field(ui, &out, &mut s.title);
            }
            let r = out.response.response;
            if r.lost_focus() {
                if ui.input(|inp| inp.key_pressed(Key::Enter)) {
                    focus_add = true;
                }
                let cleaned = clean_title(&s.title);
                if cleaned.is_empty() {
                    op = Some(SubOp::Delete(i));
                } else if cleaned != s.title {
                    s.title = cleaned;
                }
            }
            if show_buttons {
                ui.spacing_mut().item_spacing.x = 0.0;
                if ui.add_enabled_ui(i > 0, |ui| icons::small_button(ui, Icon::ArrowUp, muted, "Move up")).inner.clicked() {
                    op = Some(SubOp::Move(i, -1));
                }
                if ui.add_enabled_ui(i + 1 < len, |ui| icons::small_button(ui, Icon::ArrowDown, muted, "Move down")).inner.clicked() {
                    op = Some(SubOp::Move(i, 1));
                }
                if icons::small_button(ui, Icon::Close, muted, "Delete subtask").clicked() {
                    op = Some(SubOp::Delete(i));
                }
            }
        });
    }
    if let Some(op) = op {
        // Editor state (undo history, cursor) is keyed by row: drop it for
        // every row whose subtask changed so Undo can't restore another's text.
        let affected = match op {
            SubOp::Move(i, dir) => i.min(i.saturating_add_signed(dir))..i.max(i.saturating_add_signed(dir)) + 1,
            SubOp::Delete(i) => i..len,
        };
        ui.ctx().data_mut(|d| {
            for k in affected {
                d.remove::<egui::text_edit::TextEditState>(sub_id(k));
            }
        });
        if let Some(focus_to) = apply_sub_op(&mut t.subtasks, op) {
            // Keep the caret on the moved subtask.
            if ui.memory(|m| m.has_focus(sub_id(op.index()))) {
                ds.focus = Some(FocusReq::Subtask(focus_to));
            }
        }
    }

    let add_id = crate::split::id(SUB_ADD_ID);
    // The next row of the list: its plus and its text are in line with the
    // circles and the names above.
    let room = Margin { left: SUB_ADD_TEXT, ..textbox::margin(ui) };
    let edit = egui::TextEdit::singleline(&mut ds.subtask_input).id(add_id).hint_text("Add subtask").desired_width(f32::INFINITY);
    let r = ui.add(TextBox::new(edit).margin(room));
    icons::paint_sized(ui.painter(), egui::pos2(r.rect.left() + 9.0, r.rect.center().y), Icon::Plus, env.pal.muted, 13.0);
    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
        let title = clean_title(&ds.subtask_input);
        if !title.is_empty() {
            t.subtasks.push(Subtask { title, done: false });
            ds.subtask_input.clear();
            // Keep typing: the field stays focused for the next one.
            focus_add = true;
        }
    }
    if focus_add || ds.focus == Some(FocusReq::AddSubtask) {
        r.request_focus();
        if ds.focus == Some(FocusReq::AddSubtask) {
            ds.focus = None;
        }
    }
}

/// A structural change to the subtask list, applied after the rows are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubOp {
    Move(usize, isize),
    Delete(usize),
}

impl SubOp {
    fn index(self) -> usize {
        match self {
            SubOp::Move(i, _) | SubOp::Delete(i) => i,
        }
    }
}

/// Apply `op`; returns the new index of a moved subtask.
fn apply_sub_op(subs: &mut Vec<Subtask>, op: SubOp) -> Option<usize> {
    match op {
        SubOp::Delete(i) => {
            if i < subs.len() {
                subs.remove(i);
            }
            None
        }
        SubOp::Move(i, delta) => {
            let j = i.checked_add_signed(delta)?;
            if i < subs.len() && j < subs.len() {
                subs.swap(i, j);
                Some(j)
            } else {
                None
            }
        }
    }
}

fn notes_section(ui: &mut egui::Ui, t: &mut Task) {
    section_title(ui, "Notes");
    let out = TextBox::new(egui::TextEdit::multiline(&mut t.notes)
        .id(crate::split::id(NOTES_ID))
        .desired_rows(5)
        .desired_width(f32::INFINITY)
        .hint_text("Write anything about this task"))
        .show(ui);
    crate::spell::markdown_field(ui, &out, &mut t.notes);
}

fn footer(ui: &mut egui::Ui, t: &Task, env: &Env) {
    let muted = env.pal.muted;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        let small = |s: String| RichText::new(s).small().color(muted);
        ui.label(small(format!("Created {}", when(t.created, env.today))))
            .on_hover_text(format!("{} at {}", t.created.format("%A, %B %-d, %Y"), widgets::friendly_time(t.created.time())));
        if let Some(c) = t.completed {
            ui.label(small(format!("Completed {}", when(c, env.today))));
        }
        if t.recurrence.is_some() && t.completions > 0 {
            let n = t.completions;
            ui.label(small(format!("Completed {n} time{}", if n == 1 { "" } else { "s" })));
        }
        if t.pomodoros > 0 && env.focus_timer {
            let n = t.pomodoros;
            ui.label(small(format!("{n} focus session{}", if n == 1 { "" } else { "s" })));
        }
    });
}

fn task_actions(ui: &mut egui::Ui, ds: &mut DetailState, env: &Env, action: &mut Option<Action>) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.spacing_mut().button_padding.x = 6.0;
        if env.focus_timer && icons::labeled_button(ui, Icon::Timer, "Focus").on_hover_text("Start a focus (pomodoro) session for this task").clicked() {
            *action = Some(Action::Focus);
        }
        ds.history.button(ui, "task");
        if icons::button(ui, Icon::Stack, false, "Duplicate task").clicked() {
            *action = Some(Action::Duplicate);
        }
        if icons::button(ui, Icon::Archive, false, "Archive task").clicked() {
            *action = Some(Action::Archive);
        }
        if icons::button(ui, Icon::Trash, false, "Delete this task (can be undone)").clicked() {
            *action = Some(Action::Delete);
        }
    });
}

// ---------------------------------------------------------------------------
// Notes
// ---------------------------------------------------------------------------

/// Create a Markdown note for the task in the "Tasks" notebook and link it.
/// Open a task's note: beside the task, where the other pane shows Notes.
fn open_linked(st: &mut AppState, rel: String) {
    if st.notes_beside() {
        st.split.ask(crate::split::Request::OpenBeside(rel));
    } else {
        st.open_note(&rel);
    }
}

fn create_linked_note(st: &mut AppState, id: Id) {
    let Some(task) = st.store.task(id) else { return };
    let mut name = clean_title(&task.title);
    if name.is_empty() {
        name = "Untitled task".to_string();
    }
    let content = note_template(task, st.today);
    let parent = match ensure_tasks_notebook(st) {
        Ok(p) => p,
        Err(e) => {
            st.toast_err(format!("Could not create the {TASKS_NOTEBOOK} notebook: {e}"));
            return;
        }
    };
    match st.notes.create_note(&parent, &name, crate::notes::format::Format::Markdown, &content) {
        Ok(rel) => {
            let shown = crate::notes::format::label(&rel).to_string();
            if let Some(t) = st.store.task_mut(id) {
                t.note = Some(rel);
            }
            st.toast_ok(format!("Created note \u{201c}{shown}\u{201d}"));
        }
        Err(e) => st.toast_err(format!("Could not create note: {e}")),
    }
}

/// Relative path of the "Tasks" notebook, creating it only when missing.
/// An existing folder with different letter case is reused, and so is a
/// notebook of that name moved into a folder.
fn ensure_tasks_notebook(st: &mut AppState) -> std::io::Result<String> {
    let find = |st: &AppState| {
        st.notes
            .entries
            .iter()
            .filter(|e| e.is_dir && (e.depth == 0 || e.is_notebook()) && e.name.eq_ignore_ascii_case(TASKS_NOTEBOOK))
            .min_by(|a, b| a.depth.cmp(&b.depth).then_with(|| a.rel.cmp(&b.rel)))
            .map(|e| e.rel.clone())
    };
    if let Some(rel) = find(st) {
        return Ok(rel);
    }
    // It may have been created outside the app (in any letter case) since the last scan.
    st.notes.scan();
    if let Some(rel) = find(st) {
        return Ok(rel);
    }
    st.notes.create_dir("", TASKS_NOTEBOOK)
}

/// Initial content of a note created for a task.
fn note_template(t: &Task, today: NaiveDate) -> String {
    let mut title = clean_title(&t.title);
    if title.is_empty() {
        title = "Untitled task".to_string();
    }
    let mut s = format!("# {title}\n\n");
    let mut meta = vec![format!("Task note created {}", today.format("%Y-%m-%d"))];
    if let Some(d) = t.due {
        meta.push(format!("due {}", d.format("%Y-%m-%d")));
    }
    if !t.tags.is_empty() {
        let tags: Vec<String> = t.tags.iter().map(|x| format!("#{x}")).collect();
        meta.push(tags.join(" "));
    }
    s.push_str("> ");
    s.push_str(&meta.join(", "));
    s.push_str("\n\n");
    if !t.notes.trim().is_empty() {
        s.push_str(t.notes.trim());
        s.push_str("\n\n");
    }
    if !t.subtasks.is_empty() {
        s.push_str("## Checklist\n\n");
        for sub in &t.subtasks {
            s.push_str(if sub.done { "- [x] " } else { "- [ ] " });
            s.push_str(&clean_title(&sub.title));
            s.push('\n');
        }
        s.push('\n');
    }
    s.push_str("## Notes\n\n");
    s
}

/// How a note path is named: `CS 101/Intro.md` -> `Intro`, `List.txt` -> `List.txt`.
fn note_display_name(rel: &str) -> &str {
    crate::notes::format::label(rel)
}

/// Folder part of a note path ("" at the root).
fn parent_dir(rel: &str) -> &str {
    rel.rfind('/').map_or("", |i| &rel[..i])
}

// ---------------------------------------------------------------------------
// Pure helpers (unit tested)
// ---------------------------------------------------------------------------

fn nine_am() -> NaiveTime {
    NaiveTime::from_hms_opt(9, 0, 0).unwrap_or(NaiveTime::MIN)
}

/// "Today 3pm", "Nov 2 9:30am".
fn when(dt: NaiveDateTime, today: NaiveDate) -> String {
    format!("{} {}", widgets::friendly_date(dt.date(), today), widgets::friendly_time(dt.time()))
}

/// `(id, "Folder / List", colour)` in sidebar order.
fn list_entries(store: &TaskStore) -> Vec<(Id, String, Color32)> {
    let mut v = Vec::with_capacity(store.lists.len());
    for l in store.lists_in(None) {
        v.push((l.id, l.name.clone(), theme::rgb(l.color)));
    }
    for f in store.folders_sorted() {
        for l in store.lists_in(Some(f.id)) {
            v.push((l.id, format!("{} / {}", f.name, l.name), theme::rgb(l.color)));
        }
    }
    v
}

/// "Folder / List" (or just "List" at the top level).
fn list_path(store: &TaskStore, list: Id) -> String {
    if store.list(list).is_none() {
        return "No list".to_string();
    }
    store.place_path(TaskPlace::list(list))
}

/// A coloured dot before the name, using a glyph available in the interface font.
fn dot_job(color: Color32, text: &str, text_color: Color32) -> LayoutJob {
    let font = FontId::proportional(14.0);
    let mut job = LayoutJob::default();
    job.append("• ", 0.0, TextFormat::simple(font.clone(), color));
    job.append(text, 0.0, TextFormat::simple(font, text_color));
    job
}

/// Add every tag in `input` ("a, b" and "#a #b" both add two tags), skipping
/// duplicates. Returns how many were added.
pub(crate) fn add_tags(tags: &mut Vec<String>, input: &str) -> usize {
    let mut added = 0;
    for part in input.split(',').flat_map(|p| p.split(" #")) {
        if let Some(tag) = clean_tag(part) {
            if !tags.iter().any(|t| tag_eq(t, &tag)) {
                tags.push(tag);
                added += 1;
            }
        }
    }
    added
}

/// Add one tag exactly as given (a suggestion such as "client #urgent" stays
/// a single tag), skipping duplicates. Returns whether it was added.
fn add_tag(tags: &mut Vec<String>, tag: &str) -> bool {
    match clean_tag(tag) {
        Some(tag) if !tags.iter().any(|t| tag_eq(t, &tag)) => {
            tags.push(tag);
            true
        }
        _ => false,
    }
}

/// Up to `limit` existing tags matching what is being typed (prefix matches
/// first, then substring matches), excluding tags the task already has.
fn tag_suggestions(all: &[String], existing: &[String], input: &str, limit: usize) -> Vec<String> {
    let last = input.rsplit(',').next().unwrap_or("");
    let needle = clean_tag(last).map(|s| s.to_lowercase()).unwrap_or_default();
    let mut prefix: Vec<String> = Vec::new();
    let mut inner: Vec<String> = Vec::new();
    for tag in all {
        if existing.iter().any(|e| tag_eq(e, tag)) {
            continue;
        }
        if needle.is_empty() {
            prefix.push(tag.clone());
        } else {
            let lower = tag.to_lowercase();
            if lower.starts_with(&needle) {
                prefix.push(tag.clone());
            } else if inner.len() < limit && lower.contains(&needle) {
                inner.push(tag.clone());
            }
        }
        if prefix.len() >= limit {
            break;
        }
    }
    prefix.extend(inner);
    prefix.truncate(limit);
    prefix
}

/// Parse an estimate typed by the user into minutes: "45", "90m", "1h",
/// "1h30", "1h 30m", "1.5h", "2 hours 5 min", "1:30". Empty / "none" = 0.
fn parse_minutes(s: &str) -> Option<f64> {
    let s = s.trim().to_lowercase();
    if s.is_empty() || s == "none" || s == "-" || s == "\u{2014}" {
        return Some(0.0);
    }
    if let Some((h, m)) = s.split_once(':') {
        let h: u32 = h.trim().parse().ok()?;
        let m: u32 = m.trim().parse().ok()?;
        return (m < 60).then_some((h as f64) * 60.0 + m as f64);
    }
    let mut total = 0.0f64;
    let mut rest = s.as_str();
    let mut any = false;
    while !rest.is_empty() {
        rest = rest.trim_start();
        let num_len = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
        if num_len == 0 {
            return None;
        }
        let value: f64 = rest[..num_len].parse().ok()?;
        rest = rest[num_len..].trim_start();
        let unit_len = rest.find(|c: char| !c.is_alphabetic()).unwrap_or(rest.len());
        let unit = &rest[..unit_len];
        rest = &rest[unit_len..];
        let factor = match unit {
            "h" | "hr" | "hrs" | "hour" | "hours" => 60.0,
            // A bare number is minutes, also after hours ("1h30").
            "" | "m" | "min" | "mins" | "minute" | "minutes" => 1.0,
            _ => return None,
        };
        total += value * factor;
        any = true;
    }
    (any && total.is_finite() && total >= 0.0).then(|| total.round())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RepeatPreset {
    None,
    Daily,
    Weekdays,
    Weekly,
    Monthly,
    Yearly,
    Custom,
}

impl RepeatPreset {
    const ALL: [RepeatPreset; 7] = [
        RepeatPreset::None,
        RepeatPreset::Daily,
        RepeatPreset::Weekdays,
        RepeatPreset::Weekly,
        RepeatPreset::Monthly,
        RepeatPreset::Yearly,
        RepeatPreset::Custom,
    ];

    fn label(self) -> &'static str {
        match self {
            RepeatPreset::None => "None",
            RepeatPreset::Daily => "Daily",
            RepeatPreset::Weekdays => "Weekdays",
            RepeatPreset::Weekly => "Weekly",
            RepeatPreset::Monthly => "Monthly",
            RepeatPreset::Yearly => "Yearly",
            RepeatPreset::Custom => "Custom…",
        }
    }

    /// Classify a rule; anything that is not exactly a preset is Custom.
    fn of(rule: Option<Recurrence>) -> Self {
        let Some(r) = rule else { return RepeatPreset::None };
        if r.from_completion || r.every.max(1) != 1 {
            return RepeatPreset::Custom;
        }
        match (r.unit, r.weekdays) {
            (RecurUnit::Day, _) => RepeatPreset::Daily,
            (RecurUnit::Week, 0) => RepeatPreset::Weekly,
            (RecurUnit::Week, WEEKDAYS_MASK) => RepeatPreset::Weekdays,
            (RecurUnit::Week, _) => RepeatPreset::Custom,
            (RecurUnit::Month, _) => RepeatPreset::Monthly,
            (RecurUnit::Year, _) => RepeatPreset::Yearly,
        }
    }

    /// The rule for a preset (`None` for "None"; Custom is edited in place).
    fn rule(self) -> Option<Recurrence> {
        match self {
            RepeatPreset::None | RepeatPreset::Custom => None,
            RepeatPreset::Daily => Some(Recurrence::simple(1, RecurUnit::Day)),
            RepeatPreset::Weekdays => Some(Recurrence {
                every: 1,
                unit: RecurUnit::Week,
                weekdays: WEEKDAYS_MASK,
                from_completion: false,
            }),
            RepeatPreset::Weekly => Some(Recurrence::simple(1, RecurUnit::Week)),
            RepeatPreset::Monthly => Some(Recurrence::simple(1, RecurUnit::Month)),
            RepeatPreset::Yearly => Some(Recurrence::simple(1, RecurUnit::Year)),
        }
    }
}

fn unit_label(unit: RecurUnit, n: u16) -> &'static str {
    match (unit, n == 1) {
        (RecurUnit::Day, true) => "day",
        (RecurUnit::Day, false) => "days",
        (RecurUnit::Week, true) => "week",
        (RecurUnit::Week, false) => "weeks",
        (RecurUnit::Month, true) => "month",
        (RecurUnit::Month, false) => "months",
        (RecurUnit::Year, true) => "year",
        (RecurUnit::Year, false) => "years",
    }
}

/// Weekday toggles `(bit, short, full name)` in display order.
fn weekday_order(week_starts_monday: bool) -> [(u8, &'static str, &'static str); 7] {
    const DAYS: [(u8, &str, &str); 7] = [
        (0, "M", "Monday"),
        (1, "T", "Tuesday"),
        (2, "W", "Wednesday"),
        (3, "T", "Thursday"),
        (4, "F", "Friday"),
        (5, "S", "Saturday"),
        (6, "S", "Sunday"),
    ];
    if week_starts_monday {
        DAYS
    } else {
        [DAYS[6], DAYS[0], DAYS[1], DAYS[2], DAYS[3], DAYS[4], DAYS[5]]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReminderPreset {
    AtDue,
    TenMinutesBefore,
    HourBefore,
    DayBefore,
    InOneHour,
    TomorrowMorning,
}

impl ReminderPreset {
    const ALL: [ReminderPreset; 6] = [
        ReminderPreset::AtDue,
        ReminderPreset::TenMinutesBefore,
        ReminderPreset::HourBefore,
        ReminderPreset::DayBefore,
        ReminderPreset::InOneHour,
        ReminderPreset::TomorrowMorning,
    ];

    fn label(self) -> std::borrow::Cow<'static, str> {
        match self {
            ReminderPreset::AtDue => "At due time".into(),
            ReminderPreset::TenMinutesBefore => "10 minutes before".into(),
            ReminderPreset::HourBefore => "1 hour before".into(),
            ReminderPreset::DayBefore => "1 day before".into(),
            ReminderPreset::InOneHour => "In 1 hour".into(),
            ReminderPreset::TomorrowMorning => format!("Tomorrow {}", widgets::friendly_time(nine_am())).into(),
        }
    }
}

/// The reminder moment for a preset. Due-relative presets need a due date
/// (an untimed due date counts as 9:00). No overflow panics on odd data.
fn reminder_preset(
    p: ReminderPreset,
    due: Option<NaiveDate>,
    due_time: Option<NaiveTime>,
    now: NaiveDateTime,
) -> Option<NaiveDateTime> {
    let at_due = due.map(|d| d.and_time(due_time.unwrap_or_else(nine_am)));
    match p {
        ReminderPreset::AtDue => at_due,
        ReminderPreset::TenMinutesBefore => at_due?.checked_sub_signed(Duration::minutes(10)),
        ReminderPreset::HourBefore => at_due?.checked_sub_signed(Duration::hours(1)),
        ReminderPreset::DayBefore => at_due?.checked_sub_signed(Duration::days(1)),
        ReminderPreset::InOneHour => {
            let t = now.checked_add_signed(Duration::hours(1))?;
            t.with_second(0)?.with_nanosecond(0)
        }
        ReminderPreset::TomorrowMorning => now.date().succ_opt().map(|d| d.and_time(nine_am())),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MAX_TAG_CHARS;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn at(date: NaiveDate, h: u32, m: u32) -> NaiveDateTime {
        date.and_time(NaiveTime::from_hms_opt(h, m, 0).unwrap())
    }

    #[test]
    fn tag_normalisation() {
        assert_eq!(clean_tag("  #Work "), Some("Work".into()));
        assert_eq!(clean_tag("##a"), Some("a".into()));
        assert_eq!(clean_tag("# deep   work\t"), Some("deep work".into()));
        assert_eq!(clean_tag("line\nbreak"), Some("line break".into()));
        assert_eq!(clean_tag("   "), None);
        assert_eq!(clean_tag("#"), None);
        assert_eq!(clean_tag("Ünïcödé"), Some("Ünïcödé".into()));
        let long = "é".repeat(100);
        assert_eq!(clean_tag(&long).unwrap().chars().count(), MAX_TAG_CHARS);
        // Truncation never leaves a trailing space.
        let spaced = format!("{} b", "a".repeat(MAX_TAG_CHARS - 1));
        assert!(!clean_tag(&spaced).unwrap().ends_with(' '));
        // A space at the limit doesn't let one more letter in.
        assert_eq!(clean_tag(&format!("{} b", "a".repeat(39))), Some("a".repeat(39)));
        assert_eq!(clean_tag(&format!("{} b", "a".repeat(38))).unwrap().chars().count(), MAX_TAG_CHARS);
    }

    #[test]
    fn tags_are_added_without_duplicates() {
        let mut tags = vec!["Work".to_string()];
        assert_eq!(add_tags(&mut tags, "work"), 0);
        assert_eq!(add_tags(&mut tags, "#home, errands ,  "), 2);
        assert_eq!(tags, vec!["Work", "home", "errands"]);
        assert_eq!(add_tags(&mut tags, "#a #b"), 2);
        assert_eq!(add_tags(&mut tags, "ÜBER"), 1);
        assert_eq!(add_tags(&mut tags, "über"), 0);
        assert_eq!(add_tags(&mut tags, ",,"), 0);
        assert!(add_tag(&mut tags, "client #urgent"));
        assert!(tags.iter().any(|t| t == "client #urgent"), "a selected suggestion stays one tag");
        assert!(!add_tag(&mut tags, "Client #urgent"));
        assert!(tag_eq("ÄB", "äb"));
    }

    #[test]
    fn suggestions_rank_prefix_first() {
        let all: Vec<String> = ["errands", "home", "homework", "school", "work"].iter().map(|s| s.to_string()).collect();
        let existing = vec!["Home".to_string()];
        assert_eq!(tag_suggestions(&all, &existing, "wo", 8), vec!["work", "homework"]);
        assert_eq!(tag_suggestions(&all, &existing, "#Hom", 8), vec!["homework"]);
        // Substring matches follow prefix matches.
        assert_eq!(tag_suggestions(&all, &existing, "h", 8), vec!["homework", "school"]);
        assert_eq!(tag_suggestions(&all, &existing, "", 2), vec!["errands", "homework"]);
        assert_eq!(tag_suggestions(&all, &existing, "a, sch", 8), vec!["school"]);
        assert!(tag_suggestions(&all, &existing, "zzz", 8).is_empty());
        assert!(tag_suggestions(&[], &existing, "a", 8).is_empty());
    }

    #[test]
    fn minutes_parsing() {
        assert_eq!(parse_minutes("90"), Some(90.0));
        assert_eq!(parse_minutes("1h"), Some(60.0));
        assert_eq!(parse_minutes("1h30"), Some(90.0));
        assert_eq!(parse_minutes("1h 30m"), Some(90.0));
        assert_eq!(parse_minutes("1.5h"), Some(90.0));
        assert_eq!(parse_minutes("45 min"), Some(45.0));
        assert_eq!(parse_minutes("2 hours 5 minutes"), Some(125.0));
        assert_eq!(parse_minutes("1:30"), Some(90.0));
        assert_eq!(parse_minutes(" 1H "), Some(60.0));
        assert_eq!(parse_minutes(""), Some(0.0));
        assert_eq!(parse_minutes("None"), Some(0.0));
        assert_eq!(parse_minutes("abc"), None);
        assert_eq!(parse_minutes("-5"), None);
        assert_eq!(parse_minutes("1:75"), None);
        assert_eq!(parse_minutes("5 parsecs"), None);
        assert_eq!(parse_minutes("1..5"), None);
        // Formatter output parses back.
        for m in [5u32, 60, 95, 600] {
            assert_eq!(parse_minutes(&format_minutes(m)), Some(m as f64));
        }
    }

    #[test]
    fn repeat_presets_roundtrip() {
        for p in RepeatPreset::ALL {
            if p != RepeatPreset::Custom {
                assert_eq!(RepeatPreset::of(p.rule()), p, "{p:?}");
            }
        }
        let every2 = Recurrence::simple(2, RecurUnit::Day);
        assert_eq!(RepeatPreset::of(Some(every2)), RepeatPreset::Custom);
        let mut after = Recurrence::simple(1, RecurUnit::Day);
        after.from_completion = true;
        assert_eq!(RepeatPreset::of(Some(after)), RepeatPreset::Custom);
        let mwf = Recurrence { every: 1, unit: RecurUnit::Week, weekdays: 0b10101, from_completion: false };
        assert_eq!(RepeatPreset::of(Some(mwf)), RepeatPreset::Custom);
        // every = 0 in old data behaves like 1.
        let zero = Recurrence { every: 0, unit: RecurUnit::Month, weekdays: 0, from_completion: false };
        assert_eq!(RepeatPreset::of(Some(zero)), RepeatPreset::Monthly);
        assert_eq!(unit_label(RecurUnit::Week, 1), "week");
        assert_eq!(unit_label(RecurUnit::Week, 3), "weeks");
    }

    #[test]
    fn weekday_display_order() {
        let mon = weekday_order(true);
        assert_eq!(mon[0], (0, "M", "Monday"));
        assert_eq!(mon[6].2, "Sunday");
        let sun = weekday_order(false);
        assert_eq!(sun[0], (6, "S", "Sunday"));
        assert_eq!(sun[1].2, "Monday");
        // Every bit appears exactly once.
        let mask = sun.iter().fold(0u8, |m, (b, _, _)| m | (1 << b));
        assert_eq!(mask, 0x7f);
    }

    #[test]
    fn reminder_presets() {
        let now = at(d(2026, 11, 20), 14, 7);
        let due = Some(d(2026, 11, 25));
        let five = Some(NaiveTime::from_hms_opt(17, 0, 0).unwrap());
        assert_eq!(reminder_preset(ReminderPreset::AtDue, due, five, now), Some(at(d(2026, 11, 25), 17, 0)));
        assert_eq!(reminder_preset(ReminderPreset::AtDue, due, None, now), Some(at(d(2026, 11, 25), 9, 0)));
        assert_eq!(
            reminder_preset(ReminderPreset::TenMinutesBefore, due, five, now),
            Some(at(d(2026, 11, 25), 16, 50))
        );
        assert_eq!(reminder_preset(ReminderPreset::HourBefore, due, None, now), Some(at(d(2026, 11, 25), 8, 0)));
        assert_eq!(reminder_preset(ReminderPreset::DayBefore, due, five, now), Some(at(d(2026, 11, 24), 17, 0)));
        assert_eq!(reminder_preset(ReminderPreset::InOneHour, None, None, now), Some(at(d(2026, 11, 20), 15, 7)));
        assert_eq!(
            reminder_preset(ReminderPreset::TomorrowMorning, None, None, now),
            Some(at(d(2026, 11, 21), 9, 0))
        );
        // Due-relative presets need a due date.
        for p in [ReminderPreset::AtDue, ReminderPreset::TenMinutesBefore, ReminderPreset::DayBefore] {
            assert_eq!(reminder_preset(p, None, five, now), None);
        }
        // Crossing midnight / extreme dates do not panic.
        let early = Some(NaiveTime::from_hms_opt(0, 5, 0).unwrap());
        assert_eq!(
            reminder_preset(ReminderPreset::TenMinutesBefore, due, early, now),
            Some(at(d(2026, 11, 24), 23, 55))
        );
        assert_eq!(reminder_preset(ReminderPreset::DayBefore, Some(NaiveDate::MIN), None, now), None);
        assert_eq!(reminder_preset(ReminderPreset::TomorrowMorning, None, None, NaiveDateTime::MAX), None);
    }

    #[test]
    fn next_occurrence_mirrors_completion() {
        let today = d(2026, 11, 20);
        let weekly = Recurrence::simple(1, RecurUnit::Week);
        assert_eq!(weekly.next_on_completion(Some(d(2026, 11, 25)), today), Some(d(2026, 12, 2)));
        // Overdue: never scheduled into the past.
        assert_eq!(weekly.next_on_completion(Some(d(2026, 10, 1)), today), Some(d(2026, 11, 26)));
        // No due date: counted from today.
        assert_eq!(Recurrence::simple(3, RecurUnit::Day).next_on_completion(None, today), Some(d(2026, 11, 23)));
        let mut after = Recurrence::simple(2, RecurUnit::Day);
        after.from_completion = true;
        assert_eq!(after.next_on_completion(Some(d(2027, 1, 1)), today), Some(d(2026, 11, 22)));

        // Same result as the store's real roll-forward.
        let mut s = TaskStore::with_defaults();
        let l = s.inbox_id();
        let id = s.add_task(l, "x");
        let due = crate::model::today() + Duration::days(3);
        let rule = Recurrence::simple(1, RecurUnit::Month);
        s.task_mut(id).unwrap().due = Some(due);
        s.task_mut(id).unwrap().recurrence = Some(rule);
        let predicted = rule.next_on_completion(Some(due), crate::model::today());
        assert!(s.toggle_done(id));
        assert_eq!(s.task(id).unwrap().due, predicted);
    }

    #[test]
    fn edits_are_normalized() {
        let mut orig = Task::new(1, 1, "x");
        orig.reminder = Some(at(d(2026, 11, 20), 9, 0));
        orig.reminder_fired = true;
        let mut t = orig.clone();
        t.due = None;
        t.due_time = NaiveTime::from_hms_opt(10, 0, 0);
        t.recurrence = Some(Recurrence { every: 0, unit: RecurUnit::Day, weekdays: 3, from_completion: false });
        normalize_edits(&mut t, &orig);
        assert_eq!(t.due_time, None);
        assert!(t.reminder_fired, "unchanged reminder keeps its fired flag");
        assert_eq!(t.recurrence.unwrap().every, 1);
        assert_eq!(t.recurrence.unwrap().weekdays, 0);
        t.reminder = Some(at(d(2026, 11, 21), 9, 0));
        normalize_edits(&mut t, &orig);
        assert!(!t.reminder_fired, "a changed reminder fires again");

        // Another due time takes the reminder along.
        orig.due = Some(d(2026, 11, 20));
        orig.due_time = NaiveTime::from_hms_opt(10, 0, 0);
        let mut t = Task { due_time: NaiveTime::from_hms_opt(12, 30, 0), ..orig.clone() };
        normalize_edits(&mut t, &orig);
        assert_eq!(t.reminder, Some(at(d(2026, 11, 20), 11, 30)));
        assert!(!t.reminder_fired);
    }

    #[test]
    fn subtask_ops() {
        let mk = |n: &str| Subtask { title: n.into(), done: false };
        let mut v = vec![mk("a"), mk("b"), mk("c")];
        assert_eq!(apply_sub_op(&mut v, SubOp::Move(0, -1)), None);
        assert_eq!(apply_sub_op(&mut v, SubOp::Move(2, 1)), None);
        assert_eq!(apply_sub_op(&mut v, SubOp::Move(0, 1)), Some(1));
        assert_eq!(v.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), ["b", "a", "c"]);
        assert_eq!(apply_sub_op(&mut v, SubOp::Delete(1)), None);
        assert_eq!(v.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), ["b", "c"]);
        assert_eq!(apply_sub_op(&mut v, SubOp::Delete(9)), None);
        assert_eq!(v.len(), 2);
        assert_eq!(SubOp::Move(4, -1).index(), 4);
    }

    #[test]
    fn note_paths_and_template() {
        assert_eq!(note_display_name("CS 101/Lectures/Intro.md"), "Intro");
        assert_eq!(note_display_name("Top.md"), "Top");
        assert_eq!(note_display_name("odd"), "odd");
        assert_eq!(parent_dir("CS 101/Lectures/Intro.md"), "CS 101/Lectures");
        assert_eq!(parent_dir("Top.md"), "");

        let mut t = Task::new(1, 1, " Essay\ndraft ");
        t.due = Some(d(2026, 11, 27));
        t.tags = vec!["school".into()];
        t.notes = "  Outline first.  ".into();
        t.subtasks = vec![Subtask { title: "Research".into(), done: true }, Subtask { title: "Write".into(), done: false }];
        let md = note_template(&t, d(2026, 11, 20));
        assert!(md.starts_with("# Essay draft\n\n"));
        assert!(md.contains("created 2026-11-20"));
        assert!(md.contains("due 2026-11-27"));
        assert!(md.contains("#school"));
        assert!(md.contains("Outline first.\n\n"));
        assert!(md.contains("- [x] Research\n- [ ] Write\n"));
        assert!(md.ends_with("## Notes\n\n"));
        let empty = note_template(&Task::new(2, 1, "   "), d(2026, 11, 20));
        assert!(empty.starts_with("# Untitled task"));
        assert!(!empty.contains("## Checklist"));
    }

    #[test]
    fn list_helpers() {
        let mut s = TaskStore::with_defaults();
        let inbox = s.inbox_id();
        let f = s.add_folder("School");
        let math = s.add_list("Math", Some(f));
        let work = s.add_list("Work", None);
        let names: Vec<String> = list_entries(&s).into_iter().map(|e| e.1).collect();
        assert_eq!(names, vec!["Inbox", "Work", "School / Math"]);
        assert_eq!(list_path(&s, math), "School / Math");
        assert_eq!(list_path(&s, work), "Work");
        assert_eq!(list_path(&s, 9999), "No list");
        assert_eq!(s.next_task_order(math), 1);
        s.add_task(math, "a");
        s.add_task(math, "b");
        assert_eq!(s.next_task_order(math), 3);
        assert_eq!(s.next_task_order(inbox), 1);
    }

    #[test]
    fn when_formats() {
        let today = d(2026, 11, 20);
        assert_eq!(when(at(today, 15, 0), today), "Today 3pm");
        assert_eq!(when(at(d(2026, 11, 2), 9, 30), today), "Nov 2 9:30am");
    }
}
