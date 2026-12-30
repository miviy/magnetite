//! The settings as the command bar changes them: what a row of a page holds
//! (a switch, a choice or a number), read and written without drawing it.
//!
//! A row is an index into [`INDEX`]. One without a [`Kind`] here only opens
//! its page: those that need more than a value (colours, layouts, folders),
//! that do something rather than hold something, and everything about what
//! AI assistants may do, which should be read before it is changed. A test
//! checks that every row is on one side or the other.

use eframe::egui;

use super::pages::{self, INDEX};
use super::{apps, controls, general, open_tab, SettingsTab, DAY_REMINDER_CHOICES, REMINDER_CHOICES};
use crate::icons::Icon;
use crate::model::*;
use crate::state::AppState;

pub(crate) enum Kind {
    Switch { get: fn(&Settings) -> bool, set: fn(&mut Settings, bool) },
    /// One of `names`.
    Choice { names: fn() -> Vec<String>, get: fn(&Settings) -> Option<usize>, set: fn(&mut Settings, usize) },
    Number { get: fn(&Settings) -> f64, set: fn(&mut Settings, f64), min: f64, max: f64, step: f64, unit: &'static str },
}

/// A value for a setting.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Value {
    On(bool),
    /// Which of the choice's names.
    Pick(usize),
    Number(f64),
}

struct Known {
    tab: SettingsTab,
    label: &'static str,
    kind: Kind,
}

macro_rules! switch {
    ($tab:ident, $label:literal, $($field:ident).+) => {
        Known { tab: SettingsTab::$tab, label: $label, kind: Kind::Switch { get: |s| s.$($field).+, set: |s, v| s.$($field).+ = v } }
    };
}

/// Two choices kept as a `bool`, the name of `false` first.
macro_rules! either {
    ($tab:ident, $label:literal, $($field:ident).+, $no:literal, $yes:literal) => {
        Known { tab: SettingsTab::$tab, label: $label, kind: Kind::Choice {
            names: || vec![$no.into(), $yes.into()],
            get: |s| Some(usize::from(s.$($field).+)),
            set: |s, i| s.$($field).+ = i == 1,
        } }
    };
}

/// An enum with `ALL` and `label`.
macro_rules! pick {
    ($tab:ident, $label:literal, $($field:ident).+, $of:ty) => {
        Known { tab: SettingsTab::$tab, label: $label, kind: Kind::Choice {
            names: || <$of>::ALL.iter().map(|v| v.label().to_string()).collect(),
            get: |s| <$of>::ALL.iter().position(|v| *v == s.$($field).+),
            set: |s, i| s.$($field).+ = <$of>::ALL[i],
        } }
    };
}

/// An enum saved as its `id`.
macro_rules! pick_id {
    ($tab:ident, $label:literal, $($field:ident).+, $of:ty) => {
        Known { tab: SettingsTab::$tab, label: $label, kind: Kind::Choice {
            names: || <$of>::ALL.iter().map(|v| v.label().to_string()).collect(),
            get: |s| { let now = <$of>::from_id(&s.$($field).+); <$of>::ALL.iter().position(|v| *v == now) },
            set: |s, i| s.$($field).+ = <$of>::ALL[i].id().to_owned(),
        } }
    };
}

/// One of a list of (id, name, …).
macro_rules! pick_from {
    ($tab:ident, $label:literal, $($field:ident).+, $list:expr) => {
        Known { tab: SettingsTab::$tab, label: $label, kind: Kind::Choice {
            names: || $list.iter().map(|v| v.1.to_string()).collect(),
            get: |s| $list.iter().position(|v| v.0 == s.$($field).+),
            set: |s, i| s.$($field).+ = $list[i].0.to_owned(),
        } }
    };
}

/// One of the listed values, named by `$name`.
macro_rules! pick_value {
    ($tab:ident, $label:literal, $($field:ident).+, $values:expr, $name:expr) => {
        Known { tab: SettingsTab::$tab, label: $label, kind: Kind::Choice {
            names: || $values.into_iter().map($name).collect(),
            get: |s| $values.into_iter().position(|v| v == s.$($field).+),
            set: |s, i| if let Some(v) = $values.into_iter().nth(i) { s.$($field).+ = v },
        } }
    };
}

macro_rules! number {
    ($tab:ident, $label:literal, $($field:ident).+, $ty:ty, $min:expr, $max:expr, $step:literal, $unit:literal) => {
        Known { tab: SettingsTab::$tab, label: $label, kind: Kind::Number {
            get: |s| f64::from(s.$($field).+), set: |s, v| s.$($field).+ = v as $ty,
            min: $min as f64, max: $max as f64, step: $step, unit: $unit,
        } }
    };
}

/// A share kept as 1.0 for 100%.
macro_rules! percent {
    ($tab:ident, $label:literal, $($field:ident).+, $min:literal, $max:literal) => {
        Known { tab: SettingsTab::$tab, label: $label, kind: Kind::Number {
            get: |s| f64::from(s.$($field).+) * 100.0, set: |s, v| s.$($field).+ = (v / 100.0) as f32,
            min: $min, max: $max, step: 10.0, unit: "%",
        } }
    };
}

fn themes(dark: bool) -> impl Iterator<Item = &'static crate::theme::Theme> {
    crate::theme::THEMES.iter().filter(move |t| t.dark == dark)
}

/// Choosing a theme shows it, as on the Appearance page.
fn set_theme(s: &mut Settings, dark: bool, i: usize) {
    let Some(t) = themes(dark).nth(i) else { return };
    t.id.clone_into(if dark { &mut s.dark_theme } else { &mut s.light_theme });
    if s.theme != ThemeChoice::System {
        s.theme = if dark { ThemeChoice::Dark } else { ThemeChoice::Light };
    }
}

const MODES: [(ThemeChoice, &str); 3] = [(ThemeChoice::System, "Match system"), (ThemeChoice::Light, "Light"), (ThemeChoice::Dark, "Dark")];
const WEEKDAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
const EVENT_LENGTHS: [u32; 8] = [15, 30, 45, 50, 60, 75, 90, 120];

/// The rows that can be changed where they are found.
static KNOWN: &[Known] = &[
    pick_id!(General, "Open on launch", startup_section, StartSection),
    either!(General, "Week starts on", week_starts_monday, "Sunday", "Monday"),
    either!(General, "Clock", clock_24h, "12-hour (3:30pm)", "24-hour (15:30)"),
    switch!(General, "Tool tips", tool_tips),
    number!(General, "Hover delay", tooltip_delay_ms, u16, 100, 3000, 100.0, " ms"),
    number!(General, "Messages stay for", toast_secs, f32, 2, 20, 1.0, " s"),
    switch!(General, "Reduce motion", reduce_motion),
    switch!(General, "Check spelling", spell_check),
    switch!(General, "Smooth scrolling", smooth_scrolling),
    number!(General, "Mouse wheel speed", wheel_speed, f32, 25, 400, 25.0, "%"),
    number!(General, "Trackpad speed", trackpad_speed, f32, 25, 400, 25.0, "%"),
    pick_from!(Appearance, "Mode", theme, MODES),
    Known { tab: SettingsTab::Appearance, label: "Light theme", kind: Kind::Choice {
        names: || themes(false).map(|t| t.name.to_owned()).collect(),
        get: |s| themes(false).position(|t| t.id == crate::theme::chosen(s, false).id),
        set: |s, i| set_theme(s, false, i),
    } },
    Known { tab: SettingsTab::Appearance, label: "Dark theme", kind: Kind::Choice {
        names: || themes(true).map(|t| t.name.to_owned()).collect(),
        get: |s| themes(true).position(|t| t.id == crate::theme::chosen(s, true).id),
        set: |s, i| set_theme(s, true, i),
    } },
    pick_id!(Appearance, "Density", density, crate::theme::Density),
    number!(Appearance, "Corners", corner_radius, f32, 0, 12, 1.0, " pt"),
    percent!(Appearance, "Zoom", zoom, 20.0, 500.0),
    number!(Appearance, "Sidebar width", sidebar_width, f32, 160, 420, 20.0, " pt"),
    Known { tab: SettingsTab::Appearance, label: "App icon", kind: Kind::Choice {
        names: || crate::app_icon::CHOICES.iter().map(|c| c.name.to_owned()).collect(),
        get: |s| crate::app_icon::CHOICES.iter().position(|c| c.id == crate::app_icon::find(&s.app_icon).id),
        set: |s, i| crate::app_icon::CHOICES[i].id.clone_into(&mut s.app_icon),
    } },
    pick_id!(Appearance, "Cursor style", caret.shape, crate::caret::Shape),
    pick_id!(Appearance, "Cursor colour", caret.color, crate::caret::Tint),
    number!(Appearance, "Cursor thickness", caret.thickness, f32, 1, 8, 0.5, " pt"),
    number!(Appearance, "Cursor height", caret.height, u8, 40, 140, 10.0, "%"),
    switch!(Appearance, "Blinking", caret.blink),
    number!(Appearance, "Blink every", caret.period, f32, 0.3, 3, 0.1, " s"),
    switch!(Appearance, "Standard title bar", standard_title_bar),
    either!(Fonts, "Fonts for", fonts.per_area, "All text", "Each area"),
    switch!(Layout, "Tasks", tasks_section),
    switch!(Layout, "Calendar", calendar_section),
    switch!(Layout, "Notes", notes_section),
    switch!(Layout, "Search", top_bar.search),
    switch!(Layout, "Focus timer", focus_timer),
    switch!(Layout, "Save status", top_bar.save_status),
    switch!(Layout, "Split screen button", top_bar.split),
    pick_id!(Layout, "Opens with", split_opens, SplitOpens),
    Known { tab: SettingsTab::Tasks, label: "Open on startup", kind: Kind::Choice {
        names: || std::iter::once("Home").chain(Smart::ALL.map(Smart::label)).map(str::to_owned).collect(),
        get: |s| if s.startup_task_home { Some(0) } else { Smart::ALL.iter().position(|v| *v == s.startup_list).map(|i| i + 1) },
        set: |s, i| {
            s.startup_task_home = i == 0;
            s.startup_list = i.checked_sub(1).map_or(s.startup_list, |i| Smart::ALL[i]);
        },
    } },
    pick!(Tasks, "Task view", view, ViewMode),
    pick!(Tasks, "Sort by", sort, SortBy),
    switch!(Tasks, "Show folders in the sidebar", sidebar_list_folders),
    switch!(Tasks, "Show details for new tasks", new_task_details),
    pick_id!(Tasks, "Default due time", due_start, DueStart),
    pick_value!(Tasks, "Time from now", due_after_min, apps::DUE_AFTER_CHOICES, apps::minutes_label),
    switch!(Tasks, "Compact rows", compact_task_rows),
    pick_id!(Tasks, "Columns", board_group, crate::views::kanban::GroupBy),
    number!(Tasks, "Urgent when due within", auto_urgent_days, u32, 0, 60, 1.0, " days"),
    switch!(Tasks, "Show completed tasks", show_completed),
    number!(Tasks, "Archive completed after", auto_archive_days, u32, 0, 365, 30.0, " days"),
    Known { tab: SettingsTab::Calendar, label: "Open in", kind: Kind::Choice {
        names: || std::iter::once("Home").chain(CalendarView::ALL.map(CalendarView::label)).map(str::to_owned).collect(),
        get: |s| if s.calendar_at_home { Some(0) } else { CalendarView::ALL.iter().position(|v| *v == s.calendar_view).map(|i| i + 1) },
        set: |s, i| {
            s.calendar_at_home = i == 0;
            s.calendar_view = i.checked_sub(1).map_or(s.calendar_view, |i| CalendarView::ALL[i]);
        },
    } },
    switch!(Calendar, "Weekends in Week view", calendar_weekends),
    number!(Calendar, "Scroll to", calendar_day_start, u8, 0, 23, 1.0, ":00"),
    number!(Calendar, "Hour height", calendar_hour_height, f32, 28, 120, 8.0, " pt"),
    pick_value!(Calendar, "Length", calendar_event_minutes, EVENT_LENGTHS, crate::quickadd::format_minutes),
    pick_value!(Calendar, "Alert", calendar_alert_min, never_or(&crate::events::ALERT_CHOICES), crate::events::alert_label),
    either!(Notes, "Editing", editor_markdown, "Formatted", "Markdown source"),
    number!(Notes, "Font size", editor_font_size, f32, 8, 40, 1.0, " pt"),
    number!(Notes, "Text column width", editor_max_width, f32, 300, 4000, 100.0, " pt"),
    percent!(Notes, "Document zoom", note_zoom, 50.0, 300.0),
    switch!(Notes, "Pinch or scroll to zoom", note_zoom_pointer),
    switch!(Notes, "Notebook paper", editor_notebook_paper),
    switch!(Notes, "Format as you type", editor_format_as_you_type),
    switch!(Notes, "Format the word at the caret", editor_format_word),
    switch!(Notes, "Select the line first", editor_select_line_first),
    number!(Notes, "List indent", editor_list_indent, u32, 50, 250, 25.0, "%"),
    switch!(Notes, "Cross out finished items", editor_cross_out),
    switch!(Notes, "Continue lists on Enter", editor_continue_lists),
    switch!(Notes, "Column alignment", editor_align_columns),
    either!(Notes, "Paste", editor_paste_plain, "Keep formatting", "Plain text only"),
    switch!(Notes, "Text highlighting", text_highlighting),
    switch!(Notes, "Clear headings", clear_headings),
    switch!(Notes, "Clear lists and quotes", clear_lists),
    switch!(Notes, "Clear links", clear_links),
    switch!(Notes, "Paint headings and lists", paint_lines),
    switch!(Notes, "Show equations", note_equations),
    switch!(Notes, "Preview in Markdown source", equation_preview),
    switch!(Notes, "Formatting toolbar", editor_show_toolbar),
    switch!(Notes, "Heading outline", editor_show_outline),
    switch!(Notes, "Zoom control", editor_show_zoom),
    switch!(Notes, "Linked notes", editor_show_backlinks),
    switch!(Notes, "Word count", editor_show_word_count),
    switch!(Notes, "Count selected text", count_selection),
    switch!(Notes, "Count formatting symbols", count_markup),
    number!(Notes, "Reading speed", reading_wpm, u32, 50, 1000, 20.0, " words/min"),
    switch!(Notes, "Colour code", code_blocks.highlight),
    either!(Notes, "Language and copy button", code_blocks.bar, "When pointing at the code", "Always shown"),
    switch!(Notes, "Line numbers", code_blocks.line_numbers),
    switch!(Notes, "Wrap long lines", code_blocks.wrap),
    number!(Notes, "Code size", code_blocks.size, u8, 60, 140, 5.0, "%"),
    pick_from!(Notes, "Indent with", code_blocks.indent, CODE_INDENTS),
    switch!(Notes, "Vim mode", vim_mode),
    either!(Notes, "Start notes in", vim_start_insert, "Normal mode", "Insert mode"),
    either!(Notes, "j and k move by", vim_rows, "Whole lines", "Rows on screen"),
    switch!(Notes, "Share the clipboard", vim_clipboard),
    switch!(Notes, "Vim's Ctrl keys", vim_ctrl_keys),
    Known { tab: SettingsTab::Notes, label: "New notes", kind: Kind::Choice {
        names: || crate::notes::format::Kind::NOTES.iter().map(|k| k.label().to_owned()).collect(),
        get: |s| crate::notes::format::Kind::NOTES.iter().position(|k| *k == s.note_kind()),
        set: |s, i| crate::notes::format::Kind::NOTES[i].id().clone_into(&mut s.note_format),
    } },
    switch!(Notes, "Markdown in plain text", markdown_in_text),
    switch!(Notes, "Tasks due today", daily_note_tasks),
    switch!(Notes, "Suggest notes after [[", link_suggestions),
    number!(Notes, "Suggestions shown", link_suggestion_rows, u32, 3, 15, 1.0, ""),
    switch!(Notes, "Update links when notes move", link_auto_update),
    pick!(Notes, "Keep dropped images in", image_storage, ImageStorage),
    pick!(Notes, "Show images", image_display, ImageDisplay),
    number!(Notes, "Widest image", image_width, u8, 10, 100, 10.0, "%"),
    number!(Notes, "Tallest image", image_max_height, f32, 60, 2000, 100.0, " pt"),
    switch!(Notes, "Text beside images", image_beside),
    pick!(Notes, "Put new images", image_place, ImagePlace),
    switch!(Notes, "Resize and move with the mouse", image_mouse),
    switch!(Notes, "Drawing tools", drawing.on),
    pick_from!(Notes, "New drawing size", drawing.canvas, DRAWING_CANVASES),
    pick_id!(Notes, "Paper pattern", drawing.pattern, crate::notes::drawing::Pattern),
    pick_from!(Notes, "Smooth strokes", drawing.smoothing, DRAWING_SMOOTHING),
    switch!(Notes, "Vary pen thickness", drawing.vary),
    switch!(Notes, "Snap shapes to the grid", drawing.snap),
    switch!(Notes, "Trim empty paper", drawing.trim),
    number!(Notes, "Drawing sharpness", drawing.sharpness, u8, 1, 3, 1.0, "x"),
    number!(Notes, "Look for outside changes", notes_rescan_secs, u32, 2, 120, 5.0, " s"),
    switch!(Focus, "Focus timer", focus_timer),
    number!(Focus, "Focus session", pomodoro_work_min, u32, 1, 180, 5.0, " min"),
    number!(Focus, "Short break", pomodoro_short_break_min, u32, 1, 60, 1.0, " min"),
    number!(Focus, "Long break", pomodoro_long_break_min, u32, 1, 120, 5.0, " min"),
    number!(Focus, "Long break every", pomodoro_long_every, u32, 1, 12, 1.0, " sessions"),
    switch!(Focus, "Start breaks automatically", pomodoro_auto_start_breaks),
    switch!(Focus, "Start next focus automatically", pomodoro_auto_start_focus),
    switch!(Focus, "Count sessions on tasks", pomodoro_count_sessions),
    switch!(Focus, "Show seconds", pomodoro_show_seconds),
    switch!(Focus, "Show the task", pomodoro_show_task),
    switch!(Notifications, "Desktop notifications", notifications),
    pick_value!(Notifications, "Tasks with a due time", task_reminder_min, never_or(&REMINDER_CHOICES), crate::reminders::lead_label),
    pick_value!(Notifications, "Tasks with only a date", day_reminder_days, never_or(&DAY_REMINDER_CHOICES), crate::reminders::day_lead_label),
    number!(Notifications, "Remind at", day_reminder_hour, u8, 0, 23, 1.0, ":00"),
    number!(Notifications, "Snooze for", reminder_snooze_min, u32, 1, 1440, 5.0, " min"),
    switch!(Notifications, "Session and break ends", pomodoro_notify),
    number!(Advanced, "Autosave interval", autosave_secs, f32, 0.2, 60, 1.0, " s"),
    switch!(Updates, "Check automatically", check_for_updates),
    pick_id!(Updates, "How often", update_frequency, crate::updates::Frequency),
    Known { tab: SettingsTab::Updates, label: "Day", kind: Kind::Choice {
        names: || WEEKDAYS.map(str::to_owned).into(),
        get: |s| Some(usize::from(s.update_weekday)).filter(|d| *d < 7),
        set: |s, i| s.update_weekday = i as u8,
    } },
    switch!(Updates, "Back up before updating", backup_before_update),
    switch!(CommandBar, "Forgive typos", command_bar.typos),
    switch!(CommandBar, "Learn what you use", command_bar.learn),
    either!(CommandBar, "Order of results", command_bar.fixed_order, "Best match first", "As listed above"),
    switch!(CommandBar, "Keep the last search", command_bar.keep_query),
    pick_id!(CommandBar, "Size", command_bar.size, crate::palette::config::Size),
    switch!(CommandBar, "Quick answers", command_bar.answers),
    switch!(CommandBar, "Plain language", command_bar.plain),
    pick_id!(CommandBar, "Text nothing matches", command_bar.fallback, crate::palette::config::Fallback),
    switch!(CommandBar, "Open what you create", command_bar.open_created),
];

/// `None`, then each of `choices`.
fn never_or(choices: &[u32]) -> Vec<Option<u32>> {
    std::iter::once(None).chain(choices.iter().copied().map(Some)).collect()
}

/// A setting in a list of results.
pub(crate) struct Row {
    pub ix: usize,
    pub label: &'static str,
    /// Where it is: "Notes › Writing".
    pub place: String,
    /// Other words it goes by, lowercase.
    pub words: String,
    pub icon: Icon,
}

pub(crate) fn rows() -> impl Iterator<Item = Row> {
    INDEX.iter().enumerate().map(|(ix, e)| {
        let label = match (e.group, e.label) {
            ("Sections", "Tasks") => "Tasks section",
            ("Sections", "Calendar") => "Calendar section",
            ("Sections", "Notes") => "Notes section",
            ("Top bar", "Search") => "Search in the top bar",
            ("Top bar", "Focus timer") => "Focus timer in the top bar",
            (_, label) => label,
        };
        let place = if e.group.is_empty() || e.group == e.label { e.tab.label().to_owned() } else { format!("{} \u{203a} {}", e.tab.label(), e.group) };
        Row { ix, label, place, words: format!("{} {} {}", e.words, e.group, e.tab.label()).to_lowercase(), icon: e.tab.icon() }
    })
}

/// The pages themselves: name, what is on it, other words and icon.
pub(crate) fn tabs() -> impl Iterator<Item = (SettingsTab, &'static str, &'static str, &'static str, Icon)> {
    SettingsTab::all().map(|t| (t, t.label(), t.about(), t.words(), t.icon()))
}

/// How a setting is named in what is saved about it (favourites, use).
pub(crate) fn key(ix: usize) -> Option<String> {
    INDEX.get(ix).map(|e| format!("{}/{}", e.tab.label(), e.label))
}

pub(crate) fn by_key(key: &str) -> Option<usize> {
    let (tab, label) = key.split_once('/')?;
    INDEX.iter().position(|e| e.tab.label() == tab && e.label == label)
}

pub(crate) fn kind(ix: usize) -> Option<&'static Kind> {
    let e = INDEX.get(ix)?;
    KNOWN.iter().find(|k| k.tab == e.tab && k.label == e.label).map(|k| &k.kind)
}

/// The setting's value, as its row shows it.
pub(crate) fn shown(ix: usize, s: &Settings) -> Option<String> {
    let kind = kind(ix)?;
    let value = match kind {
        Kind::Switch { get, .. } => Value::On(get(s)),
        Kind::Choice { get, .. } => match get(s) {
            Some(i) => Value::Pick(i),
            None => return Some("Custom".into()),
        },
        Kind::Number { get, .. } => Value::Number(get(s)),
    };
    Some(name(kind, value))
}

pub(crate) fn name(kind: &Kind, value: Value) -> String {
    match (kind, value) {
        (_, Value::On(on)) => if on { "On" } else { "Off" }.into(),
        (Kind::Choice { names, .. }, Value::Pick(i)) => names().get(i).cloned().unwrap_or_default(),
        (Kind::Number { unit: ":00", .. }, Value::Number(n)) => {
            chrono::NaiveTime::from_hms_opt(n as u32, 0, 0).map(crate::widgets::friendly_time).unwrap_or_default()
        }
        (Kind::Number { unit: " days", .. }, Value::Number(1.0)) => "1 day".into(),
        // Only the archive counts in more than two months.
        (Kind::Number { unit: " days", max, .. }, Value::Number(0.0)) if *max > 60.0 => "Never".into(),
        (Kind::Number { unit, .. }, Value::Number(n)) => format!("{}{unit}", crate::palette::math::format_number((n * 100.0).round() / 100.0)),
        _ => String::new(),
    }
}

/// Change a setting, with what its page does beside it. Says why not when it
/// can't be.
pub(crate) fn set(ctx: &egui::Context, st: &mut AppState, ix: usize, value: Value) -> Result<(), &'static str> {
    let Some(kind) = kind(ix) else { return Err("Change this one on its page") };
    let mut s = st.settings.clone();
    match (kind, value) {
        (Kind::Switch { set, .. }, Value::On(on)) => set(&mut s, on),
        (Kind::Choice { set, names, .. }, Value::Pick(i)) if i < names().len() => set(&mut s, i),
        (Kind::Number { set, min, max, .. }, Value::Number(n)) if n.is_finite() => set(&mut s, n.clamp(*min, *max)),
        _ => return Err("That value doesn\u{2019}t fit"),
    }
    if !(s.tasks_section || s.calendar_section || s.notes_section) {
        return Err("Keep at least one section on");
    }
    if s == st.settings {
        return Ok(());
    }
    if s.sidebar_width != st.settings.sidebar_width {
        ctx.data_mut(|d| d.remove::<egui::containers::panel::PanelState>(egui::Id::new("sidebar")));
    }
    st.settings = s;
    st.settings_dirty = true;
    Ok(())
}

/// The value the setting starts with, where it has one of its own.
pub(crate) fn default(ix: usize) -> Option<Value> {
    let d = Settings::default();
    match kind(ix)? {
        Kind::Switch { get, .. } => Some(Value::On(get(&d))),
        Kind::Choice { get, .. } => get(&d).map(Value::Pick),
        Kind::Number { get, .. } => Some(Value::Number(get(&d))),
    }
}

/// Open Settings with the row marked.
pub(crate) fn open(ctx: &egui::Context, st: &mut AppState, ix: usize) {
    let Some(entry) = INDEX.get(ix) else { return };
    open_tab(st, entry.tab);
    if let Some(row) = pages::row_to_mark(entry, &st.settings) {
        controls::find_row(ctx, row);
    }
    if entry.group == "Advanced colours" {
        ctx.data_mut(|d| d.insert_temp(egui::Id::new(general::ADVANCED_ID), true));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rows that only open their page: they need more than one value, do
    /// something, or decide who may see what.
    const PAGE_ONLY: &[(SettingsTab, &str)] = &[
        (SettingsTab::Appearance, "Accent colour"),
        (SettingsTab::Appearance, "Share colours"),
        (SettingsTab::Appearance, "Advanced colours"),
        (SettingsTab::Appearance, "Custom colour"),
        (SettingsTab::Fonts, "Text"),
        (SettingsTab::Fonts, "Interface"),
        (SettingsTab::Fonts, "Note text"),
        (SettingsTab::Fonts, "Headings"),
        (SettingsTab::Fonts, "Code"),
        (SettingsTab::Advanced, "Name files"),
        (SettingsTab::Advanced, "Letters"),
        (SettingsTab::Advanced, "Between words"),
        (SettingsTab::Advanced, "Format note names"),
        (SettingsTab::Advanced, "Format folder names"),
        (SettingsTab::Advanced, "Format Magnetite's own folders"),
        (SettingsTab::Advanced, "Notes folder"),
        (SettingsTab::Layout, "Tasks sidebar"),
        (SettingsTab::Layout, "Notes sidebar"),
        (SettingsTab::Layout, "Tasks home page"),
        (SettingsTab::Layout, "Calendar home page"),
        (SettingsTab::Layout, "Notes home page"),
        (SettingsTab::Tasks, "Set time"),
        (SettingsTab::Tasks, "Details shown"),
        (SettingsTab::Notes, "Margins"),
        (SettingsTab::Notes, "Bullet style"),
        (SettingsTab::Notes, "Counts shown"),
        (SettingsTab::Notes, "New code blocks"),
        (SettingsTab::Notes, "Leave insert mode with"),
        (SettingsTab::Notes, "Notebook"),
        (SettingsTab::Notes, "Shared folder"),
        (SettingsTab::Notes, "Paper colour"),
        (SettingsTab::Notes, "Drawing colours"),
        (SettingsTab::Notes, "Paper margins"),
        (SettingsTab::Notes, "Toolbar tools"),
        (SettingsTab::Notifications, "Test notification"),
        (SettingsTab::Advanced, "Folder"),
        (SettingsTab::Advanced, "Move or change"),
        (SettingsTab::Advanced, "Welcome"),
        (SettingsTab::Advanced, "Notes"),
        (SettingsTab::Advanced, "Tasks"),
        (SettingsTab::Advanced, "Calendar"),
        // Deletes what is in the trash for good.
        (SettingsTab::Advanced, "Auto-delete after"),
        (SettingsTab::Advanced, "Deleted items"),
        (SettingsTab::Advanced, "Export tasks"),
        (SettingsTab::Advanced, "Manage archived items"),
        (SettingsTab::Updates, "Time"),
        (SettingsTab::Updates, "Backups folder"),
        (SettingsTab::CommandBar, "Search in"),
        (SettingsTab::CommandBar, "Before you type"),
        (SettingsTab::CommandBar, "Clear what it learned"),
        (SettingsTab::CommandBar, "Notebook for new notes"),
        (SettingsTab::CommandBar, "Aliases"),
        (SettingsTab::CommandBar, "Favourites"),
    ];

    #[test]
    fn every_setting_is_changed_here_or_opens_its_page_on_purpose() {
        for e in INDEX {
            let known = KNOWN.iter().filter(|k| k.tab == e.tab && k.label == e.label).count();
            let page = PAGE_ONLY.contains(&(e.tab, e.label)) || e.tab == SettingsTab::Mcp || e.group == "Advanced colours";
            assert!(known <= 1 && (known == 1) != page, "{:?} {:?}: {known}, {page}", e.tab, e.label);
        }
        for (tab, label) in KNOWN.iter().map(|k| (k.tab, k.label)).chain(PAGE_ONLY.iter().copied()) {
            assert!(INDEX.iter().any(|e| e.tab == tab && e.label == label), "{tab:?} {label:?} is not in Settings");
        }
    }

    #[test]
    fn every_value_can_be_set_read_back_and_put_back() {
        let d = Settings::default();
        for (ix, entry) in INDEX.iter().enumerate() {
            let Some(kind) = kind(ix) else { continue };
            let label = entry.label;
            assert!(shown(ix, &d).is_some_and(|v| !v.is_empty() && v != "Custom"), "{label}");
            let mut s = d.clone();
            match kind {
                Kind::Switch { get, set } => {
                    set(&mut s, !get(&d));
                    assert_ne!(get(&s), get(&d), "{label}");
                    set(&mut s, get(&d));
                }
                Kind::Choice { names, get, set } => {
                    let names = names();
                    assert!(names.len() > 1 && names.iter().all(|n| !n.is_empty()), "{label}");
                    for (i, name) in names.iter().enumerate() {
                        set(&mut s, i);
                        assert_eq!(get(&s), Some(i), "{label}: {name}");
                    }
                }
                Kind::Number { get, set, min, max, step, .. } => {
                    assert!(min < max && *step > 0.0 && (*min..=*max).contains(&get(&d)), "{label}: {}", get(&d));
                    for v in [*min, *max] {
                        set(&mut s, v);
                        assert!((get(&s) - v).abs() < 1e-3, "{label}: {v}");
                    }
                }
            }
            assert_eq!(by_key(&key(ix).unwrap()), Some(ix), "{label}");
        }
    }
}
