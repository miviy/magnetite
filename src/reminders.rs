//! Reminders: firing due reminders, the in-app alert stack, and best-effort
//! desktop notifications.
//!
//! * [`tick`] runs every frame from the app's housekeeping. Normally it is a
//!   single allocation-free scan over the tasks; it only allocates (tiny
//!   vectors) on the rare frame where something fires. It returns how long
//!   until the next reminder, so the app schedules one delayed repaint
//!   instead of polling.
//!   It also gives every open task with a due date its automatic reminder
//!   ([`plan_automatic`]), as Settings > Notifications asks.
//! * A reminder never alerts when its time had already passed as it was set:
//!   that is the difference between "you asked too late" and "you are due".
//! * [`show`] draws the queued alerts (`st.reminder_alerts`) bottom-right,
//!   above the toasts, with Done / Snooze / Open / dismiss actions.
//! * [`notify`] spawns the platform notifier directly (no shell involved,
//!   arguments are passed as-is) and reaps it on a tiny helper thread, so
//!   the UI never blocks and no zombie process is left behind.

use std::process::{Command, Stdio};
use std::time::Duration;

use chrono::{NaiveDate, NaiveDateTime, NaiveTime, TimeDelta};
use eframe::egui::{self, Align, Align2, Layout, RichText};

use crate::model::{Id, Settings, Status, Task};
use crate::state::{AppState, Section, Selection};
use crate::theme::{self, Palette};
use crate::widgets;

/// Reminders older than this when first noticed (Magnetite was closed or the
/// computer slept) are marked fired silently and summarised in one toast.
const STALE_AFTER_HOURS: i64 = 12;
/// At most this many missed (stale) reminders are queued as alerts.
const MAX_STALE_ALERTS: usize = 5;
/// Hard cap on the alert queue (oldest are dropped first).
const MAX_QUEUED_ALERTS: usize = 50;
/// More simultaneous reminders than this produce one summary notification
/// instead of one notification each.
const MAX_INDIVIDUAL_NOTIFICATIONS: usize = 3;
/// Alert cards shown at once; the rest are summarised as "+N more".
const MAX_VISIBLE_ALERTS: usize = 5;
const NOTIFY_TITLE_CHARS: usize = 120;
const NOTIFY_BODY_CHARS: usize = 300;
const ALERT_WIDTH: f32 = 310.0;
/// Distance of the toast stack from the bottom edge (see `app.rs`).
const TOAST_BOTTOM_OFFSET: f32 = 16.0;

// ===========================================================================
// Firing
// ===========================================================================

/// Reminder moment of a task that still has to fire.
fn pending_reminder(t: &Task) -> Option<NaiveDateTime> {
    if t.reminder_fired || t.is_done() {
        None
    } else {
        t.snoozed_until.or(t.reminder)
    }
}

/// Whether the settings ask for another automatic reminder than the one
/// worked out for `t`: the task is new or its due date or the settings
/// changed. Tasks with their own reminder, or none, are left alone.
fn automatic_outdated(t: &Task, s: &Settings) -> bool {
    if t.is_done() || t.no_reminder || (t.reminder.is_some() && t.auto_reminder.is_none()) {
        return false;
    }
    s.automatic_reminder(t.due, t.due_time).map(|(early, _)| early) != t.auto_reminder
}

/// What the automatic reminders are called, for tasks with a due time and
/// for those with only a date: "10 minutes before", "on the day at 9am".
/// `None` where Settings asks for none.
pub fn automatic_labels(s: &Settings) -> [Option<String>; 2] {
    let hour = NaiveTime::from_hms_opt(s.day_reminder_hour.min(23).into(), 0, 0).unwrap_or_default();
    [
        s.task_reminder_min.map(|m| lead_label(Some(m)).to_lowercase()),
        s.day_reminder_days.map(|n| format!("{} at {}", day_lead_label(Some(n)).to_lowercase(), widgets::friendly_time(hour))),
    ]
}

/// "10 minutes before", "When it's due".
pub fn lead_label(min: Option<u32>) -> String {
    if min == Some(0) { "When it's due".into() } else { crate::events::alert_label(min) }
}

/// "On the day", "1 day before".
pub fn day_lead_label(days: Option<u32>) -> String {
    match days {
        Some(0) => "On the day".into(),
        days => crate::events::alert_label(days.map(|n| n.saturating_mul(24 * 60))),
    }
}

/// Work out `t`'s automatic reminder. When the early moment has passed (a
/// task made ten minutes before it is due), it reminds as the task falls
/// due instead; when that has passed too, not at all.
fn plan_automatic(t: &mut Task, s: &Settings, now: NaiveDateTime) {
    let moments = s.automatic_reminder(t.due, t.due_time);
    t.auto_reminder = moments.map(|(early, _)| early);
    t.reminder = moments.and_then(|(early, due)| [early, due].into_iter().find(|at| *at > now));
    // With nothing left to remind of, a snooze still running keeps its time.
    if t.reminder.is_some() || moments.is_none() {
        t.snoozed_until = None;
        t.reminder_fired = false;
    }
}

/// Show on a task that isn't in the store yet the automatic reminder it will
/// get. [`tick`] works out the real one once it is added.
pub fn preview_automatic(t: &mut Task, s: &Settings, now: NaiveDateTime) {
    if automatic_outdated(t, s) {
        plan_automatic(t, s, now);
    }
}

/// Fire due reminders; return how long until the next one (for repaint
/// scheduling). Returns `Duration::ZERO` on a frame where something fired so
/// the new alert appears immediately (the next frame finds nothing to fire,
/// so this cannot loop), otherwise the time until the earliest pending
/// reminder (at least one second), or `None` when nothing is scheduled.
pub fn tick(st: &mut AppState) -> Option<Duration> {
    // Reminders pause while the Tasks section is off; due ones fire when it returns.
    if !st.settings.tasks_section {
        st.reminders_paused_since.get_or_insert(st.now);
        return None;
    }
    let paused_since = st.reminders_paused_since.take();
    let now = st.now;
    let checked = st.reminders_checked.replace(now);
    if st.store.tasks.iter().any(|t| automatic_outdated(t, &st.settings)) {
        for t in &mut st.store.tasks {
            if automatic_outdated(t, &st.settings) {
                plan_automatic(t, &st.settings, now);
            }
        }
        st.store.dirty = true;
    }
    let mut next: Option<NaiveDateTime> = None;
    let mut due_now = false;
    for t in &st.store.tasks {
        let Some(r) = pending_reminder(t) else { continue };
        if r <= now {
            due_now = true;
        } else if next.is_none_or(|n| r < n) {
            next = Some(r);
        }
    }
    if due_now {
        fire_due(st, now, paused_since, checked);
        return Some(Duration::ZERO);
    }
    next.map(|r| until(now, r))
}

/// Time from `now` until `at`, never less than one second.
fn until(now: NaiveDateTime, at: NaiveDateTime) -> Duration {
    (at - now).to_std().unwrap_or(Duration::ZERO).max(Duration::from_secs(1))
}

/// `paused_since`: Tasks was turned off then and has just come back. Reminders
/// that came due during the pause are not "missed": they alert like new ones.
/// `checked`: the previous tick. A reminder from before it that hadn't fired
/// was set since, for a time already past, so it stays quiet.
fn fire_due(st: &mut AppState, now: NaiveDateTime, paused_since: Option<NaiveDateTime>, checked: Option<NaiveDateTime>) {
    let mut fresh = Vec::new();
    let mut stale = Vec::new();
    let mut fresh_count = 0;
    let mut stale_count = 0;
    let mut paused_count = 0;
    for task in &mut st.store.tasks {
        let Some(at) = pending_reminder(task).filter(|r| *r <= now) else { continue };
        task.reminder_fired = true;
        let during_pause = paused_since.is_some_and(|p| at >= p);
        if during_pause {
            paused_count += 1;
            fresh_count += 1;
            keep_latest(&mut fresh, (at, task.id), MAX_QUEUED_ALERTS);
        } else if checked.is_some_and(|c| at <= c) {
            continue;
        } else if now - at > TimeDelta::hours(STALE_AFTER_HOURS) {
            stale_count += 1;
            keep_latest(&mut stale, (at, task.id), MAX_STALE_ALERTS);
        } else {
            fresh_count += 1;
            keep_latest(&mut fresh, (at, task.id), MAX_QUEUED_ALERTS);
        }
    }
    st.store.dirty = true;

    if st.settings.notifications && fresh_count > 0 {
        if fresh_count <= MAX_INDIVIDUAL_NOTIFICATIONS {
            for &(_, id) in &fresh {
                if let Some(task) = st.store.task(id) {
                    let title = widgets::ellipsize(&task.title, NOTIFY_TITLE_CHARS);
                    notify(&title, &due_phrase(task.due, task.due_time, now));
                }
            }
        } else {
            notify(&format!("{fresh_count} reminders"), "Open Magnetite to review your tasks.");
        }
    }
    for &(_, id) in stale.iter().chain(&fresh) {
        queue_alert(&mut st.reminder_alerts, id);
    }
    if stale_count > 0 {
        st.toast(missed_summary(stale_count));
    }
    if paused_count > 0 {
        st.toast(paused_summary(paused_count));
    }
}

/// Says how many reminders came due while Tasks was off, and whether some of
/// them could not get an alert card.
fn paused_summary(n: usize) -> String {
    let what = if n == 1 { "1 reminder came due".to_string() } else { format!("{n} reminders came due") };
    if n > MAX_QUEUED_ALERTS {
        format!("{what} while Tasks was off. The latest {MAX_QUEUED_ALERTS} are shown.")
    } else {
        format!("{what} while Tasks was off")
    }
}

/// The latest alert cards in chronological order. A large backlog after sleep
/// uses the same memory as an ordinary group of reminders.
fn keep_latest(items: &mut Vec<(NaiveDateTime, Id)>, item: (NaiveDateTime, Id), cap: usize) {
    if items.len() == cap {
        if item <= items[0] {
            return;
        }
        items.remove(0);
    }
    let index = items.partition_point(|entry| *entry < item);
    items.insert(index, item);
}

/// Append `id` unless it is already queued; keep the queue bounded.
fn queue_alert(alerts: &mut Vec<Id>, id: Id) {
    if alerts.contains(&id) {
        return;
    }
    alerts.push(id);
    if alerts.len() > MAX_QUEUED_ALERTS {
        let excess = alerts.len() - MAX_QUEUED_ALERTS;
        alerts.drain(..excess);
    }
}

fn missed_summary(n: usize) -> String {
    if n == 1 {
        "1 reminder was missed while Magnetite was closed".to_string()
    } else {
        format!("{n} reminders were missed while Magnetite was closed")
    }
}

/// Body text for a reminder: "Due today at 5pm", "Was due yesterday",
/// "Due Fri", "No due date".
pub fn due_phrase(due: Option<NaiveDate>, time: Option<NaiveTime>, now: NaiveDateTime) -> String {
    let Some(d) = due else { return "No due date".to_string() };
    let today = now.date();
    let mut rel = widgets::friendly_date(d, today);
    if (-1..=1).contains(&(d - today).num_days()) {
        rel.make_ascii_lowercase(); // "today", "tomorrow", "yesterday"
    }
    let end_of_day = NaiveTime::from_hms_opt(23, 59, 59).unwrap_or_default();
    let overdue = d.and_time(time.unwrap_or(end_of_day)) < now;
    let mut s = String::with_capacity(32);
    s.push_str(if overdue { "Was due " } else { "Due " });
    s.push_str(&rel);
    if let Some(t) = time {
        s.push_str(" at ");
        s.push_str(&widgets::friendly_time(t));
    }
    s
}

// ===========================================================================
// In-app alerts
// ===========================================================================

/// Snooze choices offered on an alert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Snooze {
    Minutes(u32),
    TomorrowMorning,
}

impl Snooze {
    fn choices(minutes: u32) -> impl Iterator<Item = Self> {
        let minutes = minutes.clamp(1, crate::model::MAX_REMINDER_SNOOZE_MIN);
        [
            Some(Self::Minutes(minutes)),
            (minutes != 60).then_some(Self::Minutes(60)),
            Some(Self::TomorrowMorning),
        ]
        .into_iter()
        .flatten()
    }

    fn label(self) -> std::borrow::Cow<'static, str> {
        match self {
            Self::Minutes(1) => "1 minute".into(),
            Self::Minutes(10) => "10 minutes".into(),
            Self::Minutes(60) => "1 hour".into(),
            Self::Minutes(m) => format!("{m} minutes").into(),
            Self::TomorrowMorning => format!("Tomorrow {}", widgets::friendly_time(NaiveTime::from_hms_opt(9, 0, 0).unwrap_or_default())).into(),
        }
    }

    /// When the reminder should fire again.
    pub fn target(self, now: NaiveDateTime) -> NaiveDateTime {
        let later = |m: i64| now.checked_add_signed(TimeDelta::minutes(m)).unwrap_or(now);
        match self {
            Snooze::Minutes(m) => later(m.into()),
            Snooze::TomorrowMorning => now
                .date()
                .succ_opt()
                .and_then(|d| d.and_hms_opt(9, 0, 0))
                .unwrap_or_else(|| later(24 * 60)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AlertAction {
    Done,
    Snooze(Snooze),
    Open,
    Dismiss,
}

/// Show in-app reminder alerts queued in `st.reminder_alerts` and event
/// alerts queued in `st.event_alerts` (called every frame).
pub fn show(ctx: &egui::Context, st: &mut AppState) {
    // With a section turned off, its alerts already queued wait (hidden) until it returns.
    let tasks_on = st.settings.tasks_section && !st.reminder_alerts.is_empty();
    let events_on = st.settings.calendar_section && !st.event_alerts.is_empty();
    if !tasks_on && !events_on {
        return;
    }
    // Drop alerts whose task is gone, completed, or was rescheduled elsewhere
    // (editing or snoozing a reminder resets `reminder_fired`), and alerts of
    // deleted events.
    if tasks_on {
        let store = &st.store;
        st.reminder_alerts.retain(|id| store.task(*id).is_some_and(|t| !t.is_done() && t.reminder_fired));
    }
    if events_on {
        let events = &st.events;
        // An occurrence that moved or was deleted no longer alerts.
        st.event_alerts.retain(|(id, at)| events.event(*id).is_some_and(|e| e.occurs_at(*at)));
    }
    let task_n = if st.settings.tasks_section { st.reminder_alerts.len() } else { 0 };
    let event_n = if st.settings.calendar_section { st.event_alerts.len() } else { 0 };
    if task_n + event_n == 0 {
        return;
    }

    // Sit above the toast stack (its rect from the previous frame).
    let mut bottom = TOAST_BOTTOM_OFFSET;
    if !st.toasts.is_empty() {
        let content = ctx.content_rect();
        bottom = match ctx.memory(|m| m.area_rect(egui::Id::new("toasts"))) {
            Some(r) if r.is_positive() => (content.max.y - r.min.y + 8.0).max(TOAST_BOTTOM_OFFSET),
            _ => TOAST_BOTTOM_OFFSET + 44.0 * st.toasts.len() as f32,
        };
    }

    let mut action: Option<(Id, AlertAction)> = None;
    let mut event_action: Option<((Id, NaiveDateTime), EventAction)> = None;
    let mut dismiss_all = false;
    let view: &AppState = st;
    egui::Area::new(egui::Id::new("tempo.reminder_alerts"))
        .anchor(Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -bottom))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            let pal = theme::palette(ui, &view.settings);
            egui::Frame::popup(ui.style()).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                ui.set_width(ALERT_WIDTH);
                let n = task_n + event_n;
                ui.horizontal(|ui| {
                    let head = if n == 1 { "\u{23f0} Reminder".to_string() } else { format!("\u{23f0} Reminders ({n})") };
                    ui.label(RichText::new(head).font(theme::bold(14.0)).color(pal.accent));
                    if n > 1 {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let b = egui::Button::new(RichText::new("Dismiss all").small()).frame(false);
                            if ui.add(b).on_hover_text("Close every reminder alert").clicked() {
                                dismiss_all = true;
                            }
                        });
                    }
                });
                ui.add_space(4.0);
                for &id in view.reminder_alerts.iter().take(task_n.min(MAX_VISIBLE_ALERTS)) {
                    // Each card's widgets (and an open Snooze menu) belong to its
                    // task, not to its slot, so they never move to another alert.
                    let card = ui.scope_builder(egui::UiBuilder::new().id_salt(("reminder_alert", id)), |ui| {
                        alert_card(ui, view, &pal, id)
                    });
                    if let Some(a) = card.inner {
                        action = Some((id, a));
                    }
                    ui.add_space(4.0);
                }
                let room = MAX_VISIBLE_ALERTS.saturating_sub(task_n);
                for &key in view.event_alerts.iter().take(event_n.min(room)) {
                    let card = ui.scope_builder(egui::UiBuilder::new().id_salt(("event_alert", key.0, key.1)), |ui| {
                        event_card(ui, view, &pal, key)
                    });
                    if let Some(a) = card.inner {
                        event_action = Some((key, a));
                    }
                    ui.add_space(4.0);
                }
                if n > MAX_VISIBLE_ALERTS {
                    ui.label(RichText::new(format!("+{} more", n - MAX_VISIBLE_ALERTS)).small().color(pal.muted));
                }
            });
        });

    if dismiss_all {
        if st.settings.tasks_section {
            st.reminder_alerts.clear();
        }
        if st.settings.calendar_section {
            st.event_alerts.clear();
        }
        return;
    }
    if let Some((id, action)) = action {
        apply_alert_action(st, id, action);
    }
    if let Some((key, action)) = event_action {
        st.event_alerts.retain(|k| *k != key);
        match action {
            EventAction::Open => {
                st.section = Section::Calendar;
                st.focus_mode = false;
                st.cal.jump_to = Some(key.1.date());
                st.select_event(key.0, Some(key.1));
            }
            EventAction::Join => {
                if let Some(url) = st.events.event(key.0).map(|e| e.url.clone()) {
                    if let Err(e) = crate::feeds::open_link(&url) {
                        st.toast_err(e);
                    }
                }
            }
            EventAction::Dismiss => {}
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EventAction {
    Open,
    Join,
    Dismiss,
}

/// One event alert card: when it starts, where, and a link to join.
fn event_card(ui: &mut egui::Ui, st: &AppState, pal: &Palette, (id, start): (Id, NaiveDateTime)) -> Option<EventAction> {
    let e = st.events.event(id)?;
    let color = st.events.calendar(e.calendar).map_or(egui::Color32::GRAY, |c| theme::rgb(c.color));
    let mut action = None;
    egui::Frame::new()
        .fill(pal.card)
        .stroke(egui::Stroke::new(1.0, pal.border))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (bar, _) = ui.allocate_exact_size(egui::vec2(10.0, 16.0), egui::Sense::hover());
                ui.painter().rect_filled(egui::Rect::from_center_size(bar.center(), egui::vec2(4.0, 14.0)), 2, color);
                let title_w = (ui.available_width() - 28.0).max(40.0);
                ui.scope(|ui| {
                    ui.set_max_width(title_w);
                    ui.add(egui::Label::new(RichText::new(&e.title).font(theme::bold(14.0))).truncate());
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let b = egui::Button::new(RichText::new("\u{2716}").color(pal.muted)).frame(false);
                    if ui.add(b).on_hover_text("Dismiss").clicked() {
                        action = Some(EventAction::Dismiss);
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                ui.label(RichText::new(crate::views::calendar::planner::alert_body(st, id, start)).small().color(pal.muted));
            });
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                if crate::ics::safe_link(&e.url).is_some() && ui.button("Join").on_hover_text(&e.url).clicked() {
                    action = Some(EventAction::Join);
                }
                if ui.button("\u{2197} Open").on_hover_text("Show the event in the calendar").clicked() {
                    action = Some(EventAction::Open);
                }
            });
        });
    action
}

fn apply_alert_action(st: &mut AppState, id: Id, action: AlertAction) {
    st.reminder_alerts.retain(|x| *x != id);
    match action {
        AlertAction::Done => {
            if st.store.set_status(id, Status::Done) {
                st.toast_ok("Recurring task: next occurrence scheduled");
            }
        }
        AlertAction::Snooze(s) => {
            let at = s.target(st.now);
            if let Some(t) = st.store.task_mut(id) {
                t.snoozed_until = Some(at);
                t.reminder_fired = false;
            }
            let when = format!("{} {}", widgets::friendly_date(at.date(), st.today), widgets::friendly_time(at.time()));
            st.toast(format!("Snoozed until {when}"));
        }
        AlertAction::Open => {
            let visible = st.store.task(id).map(|t| (st.in_selection(t), t.list));
            if let Some((in_view, list)) = visible {
                if !in_view {
                    st.selection = Selection::List(list);
                    st.filter.clear();
                }
                st.section = Section::Tasks;
                st.focus_mode = false;
                st.select_task(id);
            }
        }
        AlertAction::Dismiss => {}
    }
}

/// One alert card. Returns the action the user picked, if any.
fn alert_card(ui: &mut egui::Ui, st: &AppState, pal: &Palette, id: Id) -> Option<AlertAction> {
    let t = st.store.task(id)?;
    let mut action = None;
    egui::Frame::new()
        .fill(pal.card)
        .stroke(egui::Stroke::new(1.0, pal.border))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (dot, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter().circle_filled(dot.center(), 4.0, widgets::list_color(&st.store, t.list));
                let title_w = (ui.available_width() - 28.0).max(40.0);
                ui.scope(|ui| {
                    ui.set_max_width(title_w);
                    ui.add(egui::Label::new(RichText::new(&t.title).font(theme::bold(14.0))).truncate());
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let b = egui::Button::new(RichText::new("\u{2716}").color(pal.muted)).frame(false);
                    if ui.add(b).on_hover_text("Dismiss").clicked() {
                        action = Some(AlertAction::Dismiss);
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                match widgets::due_label(t, st.now, pal) {
                    Some((text, color)) => ui.label(RichText::new(text).small().color(color)),
                    None => ui.label(RichText::new("No due date").small().color(pal.muted)),
                };
                if let Some(l) = st.store.list(t.list) {
                    ui.label(RichText::new(widgets::ellipsize(&l.name, 24)).small().color(pal.muted));
                }
            });
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                if ui.button("\u{2714} Done").on_hover_text("Mark the task complete").clicked() {
                    action = Some(AlertAction::Done);
                }
                ui.menu_button("Snooze \u{23f7}", |ui| {
                    for s in Snooze::choices(st.settings.reminder_snooze_min) {
                        if ui.button(egui::WidgetText::from(s.label())).clicked() {
                            action = Some(AlertAction::Snooze(s));
                            ui.close();
                        }
                    }
                })
                .response
                .on_hover_text("Remind me again later");
                if ui.button("\u{2197} Open").on_hover_text("Show the task's details").clicked() {
                    action = Some(AlertAction::Open);
                }
            });
        });
    action
}

// ===========================================================================
// Desktop notifications & process helpers
// ===========================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Platform {
    MacOs,
    Windows,
    /// Linux, the BSDs and other freedesktop systems.
    Unix,
}

impl Platform {
    fn current() -> Self {
        if cfg!(target_os = "macos") {
            Platform::MacOs
        } else if cfg!(windows) {
            Platform::Windows
        } else {
            Platform::Unix
        }
    }
}

/// Show a desktop notification (best effort, non-blocking).
pub fn notify(title: &str, body: &str) {
    let title = clean_text(title, NOTIFY_TITLE_CHARS);
    let body = clean_text(body, NOTIFY_BODY_CHARS);
    if title.is_empty() && body.is_empty() {
        return;
    }
    let mut cmd = notify_command(Platform::current(), &title, &body);
    if let Err(error) = spawn_reaped(&mut cmd) {
        eprintln!("Magnetite could not start the desktop notifier: {error}");
    }
}

/// Open a folder (or file) in the system file manager, non-blocking.
pub fn open_in_file_manager(path: &std::path::Path) -> std::io::Result<()> {
    let program = match Platform::current() {
        Platform::MacOs => "open",
        Platform::Windows => "explorer",
        Platform::Unix => "xdg-open",
    };
    // An absolute path can't be mistaken for an option ("-workspace").
    let path = std::path::absolute(path)?;
    spawn_reaped(Command::new(program).arg(path))
}

/// Spawn `cmd` with null stdio and reap it on a tiny helper thread so it
/// never lingers as a zombie. Never blocks the caller.
pub fn spawn_reaped(cmd: &mut Command) -> std::io::Result<()> {
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn()?;
    let reaper = std::thread::Builder::new().name("magnetite-reap".into()).stack_size(64 * 1024).spawn(move || {
        let _ = child.wait();
    });
    if let Err(e) = reaper {
        eprintln!("Magnetite could not start its process reaper: {e}");
    }
    Ok(())
}

// Notification text travels as data to each platform. Both scripts are static.
const NOTIFY_TITLE: &str = "MAGNETITE_NOTIFICATION_TITLE";
const NOTIFY_BODY: &str = "MAGNETITE_NOTIFICATION_BODY";
const MAC_NOTIFICATION: &str = r#"on run argv
    display notification (item 2 of argv) with title "Magnetite" subtitle (item 1 of argv)
end run"#;

// PowerShell's registered AppUserModelID lets an unpackaged desktop app show a toast.
const WINDOWS_NOTIFICATION: &str = r#"
$ErrorActionPreference = 'Stop'
[void][Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType=WindowsRuntime]
$xml = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02)
$text = $xml.GetElementsByTagName('text')
[void]$text.Item(0).AppendChild($xml.CreateTextNode($env:MAGNETITE_NOTIFICATION_TITLE))
[void]$text.Item(1).AppendChild($xml.CreateTextNode($env:MAGNETITE_NOTIFICATION_BODY))
$toast = [Windows.UI.Notifications.ToastNotification]::new($xml)
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe').Show($toast)
"#;

fn notify_command(platform: Platform, title: &str, body: &str) -> Command {
    let mut cmd = match platform {
        Platform::MacOs => {
            let mut cmd = Command::new("/usr/bin/osascript");
            cmd.args(["-e", MAC_NOTIFICATION, "--", title, body]);
            return cmd;
        }
        Platform::Windows => {
            let mut cmd = Command::new("powershell");
            cmd.args(["-NoProfile", "-NonInteractive", "-Command", WINDOWS_NOTIFICATION]);
            cmd
        }
        Platform::Unix => {
            let mut cmd = Command::new("notify-send");
            cmd.args(["-a", "Magnetite", "--", title, &escape_markup(body)]);
            return cmd;
        }
    };
    cmd.env(NOTIFY_TITLE, title).env(NOTIFY_BODY, body);
    cmd
}

/// Make arbitrary text safe and short for a notification: control and
/// bidi-override characters become spaces, whitespace runs collapse, and the
/// result is cut to `max_chars` (with an ellipsis).
pub fn clean_text(s: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max_chars * 4));
    let mut count = 0usize;
    let mut pending_space = false;
    let mut truncated = false;
    for c in s.chars() {
        let invisible = c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
        if invisible || c.is_whitespace() {
            pending_space = count > 0;
            continue;
        }
        let needed = if pending_space { 2 } else { 1 };
        if count + needed > max_chars {
            truncated = true;
            break;
        }
        if pending_space {
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        out.push(c);
        count += 1;
    }
    if truncated && max_chars > 0 {
        // Make room for the ellipsis.
        if count >= max_chars {
            out.pop();
        }
        out.truncate(out.trim_end().len());
        out.push('\u{2026}');
    }
    out
}

/// Escape the few characters freedesktop notification bodies treat as markup.
pub fn escape_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Settings;
    use crate::state::Smart;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }
    fn t(h: u32, m: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(h, m, 0).unwrap()
    }
    /// Friday 2026-11-20, 10:00.
    fn now() -> NaiveDateTime {
        d(2026, 11, 20).and_time(t(10, 0))
    }

    #[test]
    fn markup_escaping() {
        assert_eq!(escape_markup("a & b <c>"), "a &amp; b &lt;c&gt;");
        assert_eq!(escape_markup("plain"), "plain");
    }

    #[test]
    fn text_cleaning() {
        assert_eq!(clean_text("  a\nb\t\tc\r\n ", 50), "a b c");
        assert_eq!(clean_text("a\u{0}b\u{7f}c\u{202e}d", 50), "a b c d");
        assert_eq!(clean_text("", 10), "");
        assert_eq!(clean_text("\n\n", 10), "");
        assert_eq!(clean_text("abcdef", 6), "abcdef");
        assert_eq!(clean_text("abcdefg", 6), "abcde\u{2026}");
        assert_eq!(clean_text("abc defg", 5), "abc\u{2026}", "no dangling space before the ellipsis");
        assert_eq!(clean_text("\u{e9}\u{e9}\u{e9}\u{e9}", 3), "\u{e9}\u{e9}\u{2026}", "counts chars, not bytes");
        assert_eq!(clean_text("\u{1f389}\u{1f389}\u{1f389}", 2).chars().count(), 2);
        let long = "x".repeat(10_000);
        assert_eq!(clean_text(&long, NOTIFY_BODY_CHARS).chars().count(), NOTIFY_BODY_CHARS);
    }

    #[test]
    fn notification_commands_keep_text_outside_scripts() {
        let title = "-Français 日本語 🎉";
        let body = "Bob's lecture at 9:00";
        let mac = notify_command(Platform::MacOs, title, body);
        assert_eq!(mac.get_args().collect::<Vec<_>>(), ["-e", MAC_NOTIFICATION, "--", title, body]);
        let windows = notify_command(Platform::Windows, title, body);
        assert_eq!(windows.get_args().last().unwrap(), WINDOWS_NOTIFICATION);
        let vars = windows.get_envs().collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(vars[std::ffi::OsStr::new(NOTIFY_TITLE)], Some(std::ffi::OsStr::new(title)));
        assert_eq!(vars[std::ffi::OsStr::new(NOTIFY_BODY)], Some(std::ffi::OsStr::new(body)));
        let cmd = notify_command(Platform::Unix, "-x", "a<b");
        assert_eq!(cmd.get_program(), "notify-send");
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["-a", "Magnetite", "--", "-x", "a&lt;b"]);
    }

    #[test]
    fn due_phrases() {
        let n = now();
        assert_eq!(due_phrase(None, None, n), "No due date");
        assert_eq!(due_phrase(Some(d(2026, 11, 20)), Some(t(17, 0)), n), "Due today at 5pm");
        assert_eq!(due_phrase(Some(d(2026, 11, 20)), None, n), "Due today");
        assert_eq!(due_phrase(Some(d(2026, 11, 20)), Some(t(9, 30)), n), "Was due today at 9:30am");
        assert_eq!(due_phrase(Some(d(2026, 11, 21)), None, n), "Due tomorrow");
        assert_eq!(due_phrase(Some(d(2026, 11, 19)), None, n), "Was due yesterday");
        assert_eq!(due_phrase(Some(d(2026, 11, 23)), Some(t(8, 0)), n), "Due Mon at 8am");
        assert_eq!(due_phrase(Some(d(2026, 12, 25)), None, n), "Due Dec 25");
    }

    #[test]
    fn snooze_targets() {
        let n = now();
        assert_eq!(Snooze::Minutes(10).target(n), d(2026, 11, 20).and_time(t(10, 10)));
        assert_eq!(Snooze::Minutes(60).target(n), d(2026, 11, 20).and_time(t(11, 0)));
        assert_eq!(Snooze::TomorrowMorning.target(n), d(2026, 11, 21).and_time(t(9, 0)));
        let late = d(2026, 12, 31).and_time(t(23, 55));
        assert_eq!(Snooze::Minutes(10).target(late), d(2027, 1, 1).and_time(t(0, 5)));
        assert_eq!(Snooze::TomorrowMorning.target(late), d(2027, 1, 1).and_time(t(9, 0)));
    }

    #[test]
    fn snooze_menu_bounds_custom_delay_and_avoids_duplicate_choices() {
        use Snooze::{Minutes, TomorrowMorning};
        let custom: Vec<_> = Snooze::choices(17).collect();
        assert_eq!(custom, [Minutes(17), Minutes(60), TomorrowMorning]);
        assert_eq!(custom[0].label(), "17 minutes");
        assert!(Snooze::choices(60).eq([Minutes(60), TomorrowMorning]));
        assert_eq!(Snooze::choices(0).next(), Some(Minutes(1)));
        assert_eq!(Snooze::choices(u32::MAX).next(), Some(Minutes(1440)));
    }

    #[test]
    fn alert_queue_is_bounded_and_unique() {
        let mut q = Vec::new();
        queue_alert(&mut q, 1);
        queue_alert(&mut q, 1);
        assert_eq!(q, vec![1]);
        for id in 2..=(MAX_QUEUED_ALERTS as u64 + 10) {
            queue_alert(&mut q, id);
        }
        assert_eq!(q.len(), MAX_QUEUED_ALERTS);
        assert_eq!(q.first(), Some(&11), "oldest dropped first");
        assert_eq!(missed_summary(1), "1 reminder was missed while Magnetite was closed");
        assert_eq!(missed_summary(3), "3 reminders were missed while Magnetite was closed");
    }

    fn app_state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("tempo-rem-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut st = AppState::new(crate::storage::Storage::new(dir.clone()));
        st.settings = Settings { notifications: false, ..Settings::default() };
        st.now = now();
        st.today = now().date();
        st.toasts.clear();
        st.selection = Selection::Smart(Smart::All);
        (st, dir)
    }

    fn add(st: &mut AppState, title: &str, reminder: Option<NaiveDateTime>) -> Id {
        let list = st.store.inbox_id();
        let id = st.store.add_task(list, title);
        st.store.task_mut(id).unwrap().reminder = reminder;
        id
    }

    #[test]
    fn snooze_survives_restart_without_shifting_the_next_occurrence() {
        let (mut st, dir) = app_state("recurring-snooze");
        let today = crate::model::today();
        st.now = today.and_hms_opt(8, 0, 0).unwrap();
        let scheduled = st.now;
        let id = add(&mut st, "Morning class", Some(scheduled));
        let task = st.store.task_mut(id).unwrap();
        task.due = Some(today);
        task.recurrence = Some(crate::model::Recurrence::simple(1, crate::model::RecurUnit::Day));
        tick(&mut st);
        st.settings.reminder_snooze_min = 17;
        let choice = Snooze::choices(st.settings.reminder_snooze_min).next().unwrap();
        apply_alert_action(&mut st, id, AlertAction::Snooze(choice));
        assert_eq!(st.store.task(id).unwrap().reminder, Some(scheduled));
        assert!(st.save_all());
        let mut reopened = AppState::new(crate::storage::Storage::new(dir.clone()));
        reopened.settings.notifications = false;
        reopened.now = scheduled;
        assert_eq!(tick(&mut reopened), Some(Duration::from_secs(17 * 60)));
        reopened.now += TimeDelta::minutes(17);
        assert_eq!(tick(&mut reopened), Some(Duration::ZERO));
        apply_alert_action(&mut reopened, id, AlertAction::Done);
        assert_eq!(pending_reminder(reopened.store.task(id).unwrap()), Some(scheduled + TimeDelta::days(1)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn duplicating_an_elapsed_reminder_does_not_trigger_a_missed_alert() {
        let (mut st, dir) = app_state("duplicate-past");
        let past = crate::model::now() - TimeDelta::days(2);
        let id = add(&mut st, "Old class", Some(past));
        st.store.task_mut(id).unwrap().reminder_fired = true;
        let copy = st.store.duplicate_task(id).unwrap();
        assert_eq!(pending_reminder(st.store.task(copy).unwrap()), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tick_fires_and_schedules() {
        let (mut st, dir) = app_state("tick");
        assert_eq!(tick(&mut st), None, "nothing scheduled");

        let soon = add(&mut st, "soon", Some(now() + TimeDelta::minutes(5)));
        let later = add(&mut st, "later", Some(now() + TimeDelta::hours(2)));
        st.store.dirty = false;
        assert_eq!(tick(&mut st), Some(Duration::from_secs(300)));
        assert!(!st.store.dirty, "scanning must not mark the store dirty");
        assert!(st.reminder_alerts.is_empty());

        // Time passes: the first one fires.
        st.now = now() + TimeDelta::minutes(5);
        assert_eq!(tick(&mut st), Some(Duration::ZERO));
        assert!(st.store.task(soon).unwrap().reminder_fired);
        assert!(!st.store.task(later).unwrap().reminder_fired);
        assert_eq!(st.reminder_alerts, vec![soon]);
        assert!(st.toasts.is_empty(), "a fresh reminder is not 'missed'");
        // Next frame: nothing fires again, the next reminder is scheduled.
        assert_eq!(tick(&mut st), Some(Duration::from_secs(115 * 60)));
        assert_eq!(st.reminder_alerts, vec![soon]);

        // Done tasks never fire; a sub-second wait is rounded up to 1 s.
        let past = st.now - TimeDelta::minutes(1);
        let done = add(&mut st, "done", Some(past));
        st.store.set_status(done, Status::Done);
        st.store.task_mut(later).unwrap().reminder = Some(st.now + TimeDelta::milliseconds(300));
        assert_eq!(tick(&mut st), Some(Duration::from_secs(1)));
        assert!(!st.store.task(done).unwrap().reminder_fired);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn timed(st: &mut AppState, title: &str, day: NaiveDate, time: Option<NaiveTime>) -> Id {
        let id = add(st, title, None);
        let task = st.store.task_mut(id).unwrap();
        task.due = Some(day);
        task.due_time = time;
        id
    }

    #[test]
    fn tasks_remind_before_they_are_due() {
        let (mut st, dir) = app_state("automatic");
        let today = now().date();
        st.settings.task_reminder_min = Some(30);
        let lab = timed(&mut st, "Lab", today, Some(t(14, 0)));
        let essay = timed(&mut st, "Essay", d(2026, 11, 23), None);
        let soon = timed(&mut st, "Made late", today, Some(t(10, 20)));
        let over = timed(&mut st, "Overdue", today, Some(t(9, 0)));
        let this_day = timed(&mut st, "Some time today", today, None);
        let undated = add(&mut st, "Someday", None);
        let reminder = |st: &AppState, id| st.store.task(id).unwrap().reminder;
        // Nothing alerts as tasks are made (or found, after an update).
        assert_eq!(tick(&mut st), Some(Duration::from_secs(20 * 60)));
        assert!(st.reminder_alerts.is_empty() && st.toasts.is_empty() && st.store.dirty);
        assert_eq!(reminder(&st, lab), Some(today.and_time(t(13, 30))));
        assert_eq!(reminder(&st, essay), Some(d(2026, 11, 23).and_time(t(9, 0))));
        assert_eq!(reminder(&st, soon), Some(today.and_time(t(10, 20))), "too late for early: when it is due");
        assert!([over, this_day, undated].iter().all(|id| reminder(&st, *id).is_none()));
        st.store.dirty = false;
        tick(&mut st);
        assert!(!st.store.dirty, "a task is worked out once");

        // It alerts once, and not again when it is due.
        st.now = today.and_time(t(13, 30));
        assert_eq!(tick(&mut st), Some(Duration::ZERO));
        assert_eq!(st.reminder_alerts, vec![soon, lab]);
        st.reminder_alerts.clear();
        st.now = today.and_time(t(14, 0));
        tick(&mut st);
        assert!(st.reminder_alerts.is_empty());

        // The due date and the settings lead; a finished or undated task stops.
        st.store.task_mut(lab).unwrap().due_time = Some(t(18, 0));
        st.settings.day_reminder_days = Some(1);
        st.settings.day_reminder_hour = 20;
        tick(&mut st);
        assert_eq!(pending_reminder(st.store.task(lab).unwrap()), Some(today.and_time(t(17, 30))));
        assert_eq!(reminder(&st, essay), Some(d(2026, 11, 22).and_time(t(20, 0))));
        st.settings.day_reminder_days = None;
        st.store.task_mut(lab).unwrap().due = None;
        assert_eq!(tick(&mut st), None);
        assert!(reminder(&st, essay).is_none() && reminder(&st, lab).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_task_can_have_its_own_reminder_or_none() {
        use crate::model::ReminderChoice;
        let (mut st, dir) = app_state("own");
        let today = now().date();
        let own = timed(&mut st, "Own", today, Some(t(14, 0)));
        let off = timed(&mut st, "Off", today, Some(t(14, 0)));
        tick(&mut st);
        let at = today.and_time(t(12, 0));
        st.store.task_mut(own).unwrap().set_reminder(ReminderChoice::At(at));
        st.store.task_mut(off).unwrap().set_reminder(ReminderChoice::Never);
        for id in [own, off] {
            st.store.task_mut(id).unwrap().due_time = Some(t(15, 0));
        }
        assert_eq!(tick(&mut st), Some(Duration::from_secs(2 * 3600)));
        assert!(st.save_all());
        let mut reopened = AppState::new(crate::storage::Storage::new(dir.clone()));
        reopened.now = now();
        reopened.settings.notifications = false;
        tick(&mut reopened);
        assert_eq!(reopened.store.task(own).unwrap().reminder_choice(), ReminderChoice::At(at));
        assert_eq!(reopened.store.task(off).unwrap().reminder_choice(), ReminderChoice::Never);
        reopened.store.task_mut(off).unwrap().set_reminder(ReminderChoice::Automatic);
        tick(&mut reopened);
        assert_eq!(reopened.store.task(off).unwrap().reminder, Some(today.and_time(t(14, 50))));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_reminder_set_for_a_time_already_past_stays_quiet() {
        let (mut st, dir) = app_state("late");
        assert_eq!(tick(&mut st), None);
        st.now += TimeDelta::seconds(1);
        let late = add(&mut st, "late", Some(now() - TimeDelta::hours(1)));
        let now_set = Some(st.now);
        let just = add(&mut st, "just now", now_set);
        tick(&mut st);
        assert_eq!(st.reminder_alerts, vec![just]);
        assert!(st.store.task(late).unwrap().reminder_fired);
        assert!(st.toasts.is_empty(), "it was not missed");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_snooze_outlives_the_last_moment_to_remind() {
        let (mut st, dir) = app_state("snooze-kept");
        let id = timed(&mut st, "Call", now().date(), Some(t(10, 10)));
        tick(&mut st);
        st.now += TimeDelta::minutes(10);
        tick(&mut st);
        apply_alert_action(&mut st, id, AlertAction::Snooze(Snooze::Minutes(10)));
        st.settings.task_reminder_min = Some(60);
        assert_eq!(tick(&mut st), Some(Duration::from_secs(600)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stale_reminders_are_summarised() {
        let (mut st, dir) = app_state("stale");
        let mut ids = Vec::new();
        for i in 0..8 {
            ids.push(add(&mut st, &format!("old {i}"), Some(now() - TimeDelta::hours(20 + i))));
        }
        let fresh = add(&mut st, "fresh", Some(now() - TimeDelta::hours(1)));
        assert_eq!(tick(&mut st), Some(Duration::ZERO));
        assert!(ids.iter().chain([&fresh]).all(|id| st.store.task(*id).unwrap().reminder_fired));
        assert_eq!(st.toasts.len(), 1);
        assert_eq!(st.toasts[0].text, "8 reminders were missed while Magnetite was closed");
        // The five most recent missed ones, oldest first, then the fresh one.
        assert_eq!(st.reminder_alerts, vec![ids[4], ids[3], ids[2], ids[1], ids[0], fresh]);
        assert_eq!(tick(&mut st), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
