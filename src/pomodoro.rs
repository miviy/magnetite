//! Focus (pomodoro) timer.
//!
//! The timer never spins. `tick` (called once per frame by the app's
//! housekeeping) advances the phase machine and returns how long until the
//! countdown's next *visible* change (the next whole second); the app turns
//! that into a single `request_repaint_after`. A phase transition requests an
//! immediate repaint; otherwise, while idle or paused, it returns `None`.
//!
//! All phase logic lives in [`Pomodoro`] methods that take an explicit
//! `SystemTime` and `&Settings`, so it is unit-testable without egui.

use std::f32::consts::{FRAC_PI_2, TAU};
use std::time::{Duration, SystemTime};

use chrono::NaiveDate;
use eframe::egui::{self, Color32, RichText, Sense, Stroke};

use crate::icons::{self, Icon};
use crate::model::{Id, Settings};
use crate::state::{AppState, Section};
use crate::theme;
use crate::widgets;

/// Which part of the cycle the timer is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    Work,
    ShortBreak,
    LongBreak,
}

impl Phase {
    pub fn is_break(self) -> bool {
        matches!(self, Phase::ShortBreak | Phase::LongBreak)
    }

    pub fn label(self) -> &'static str {
        match self {
            Phase::Idle => "Idle",
            Phase::Work => "Focus",
            Phase::ShortBreak => "Break",
            Phase::LongBreak => "Long break",
        }
    }

}

/// Something noteworthy that happened while advancing the timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A focus session ran to completion. `task` is the linked task (to be
    /// credited one pomodoro), `minutes` the session length, `next` the break
    /// that is now running or waiting to start.
    WorkDone { task: Option<Id>, minutes: u32, next: Phase },
    /// A break ended. The timer either began another focus session or went idle.
    BreakDone,
}

/// Focus timer state. Lives in `AppState::pomodoro`.
#[derive(Debug, Default)]
pub struct Pomodoro {
    pub phase: Phase,
    /// Wall-clock deadline so closing a sleeping laptop counts toward the session.
    /// End of the running phase; `None` while idle or paused.
    ends_at: Option<SystemTime>,
    /// Time left while paused.
    paused_left: Option<Duration>,
    /// Full length of the current phase (for the progress ring).
    phase_len: Duration,
    /// Task the current session is linked to.
    pub task: Option<Id>,
    /// Task of the most recent session (offered as "Continue" when idle).
    pub last_task: Option<Id>,
    /// Completed focus sessions on `stats_day`.
    pub sessions_today: u32,
    /// Seconds of focus on `stats_day` (completed sessions plus the focused
    /// part of skipped/stopped ones).
    pub focus_secs_today: u64,
    /// Day the counters above belong to.
    stats_day: Option<NaiveDate>,
    /// Completed focus sessions since the last long break.
    pub cycle: u32,
}

/// Length of a phase according to the settings (clamped to sane values so a
/// hand-edited settings file can't produce a zero-length or absurd timer).
pub fn phase_len(phase: Phase, s: &Settings) -> Duration {
    let min = match phase {
        Phase::Idle => 0,
        Phase::Work => s.pomodoro_work_min.clamp(1, 600),
        Phase::ShortBreak => s.pomodoro_short_break_min.clamp(1, 240),
        Phase::LongBreak => s.pomodoro_long_break_min.clamp(1, 240),
    };
    Duration::from_secs(u64::from(min) * 60)
}

pub fn minutes_of(d: Duration) -> u32 {
    u32::try_from((d.as_secs() + 30) / 60).unwrap_or(u32::MAX)
}

/// Whole seconds shown on the countdown (rounded up, so a fresh 25-minute
/// session reads 25:00 and the display hits 00:00 exactly when it ends).
pub fn display_secs(remaining: Duration) -> u64 {
    remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)
}

/// "MM:SS", or "H:MM:SS" for an hour or more.
pub fn fmt_countdown(remaining: Duration) -> String {
    let s = display_secs(remaining);
    let (h, m, sec) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{sec:02}") } else { format!("{m:02}:{sec:02}") }
}

/// The countdown in whole minutes, rounded up ("25 min", "1 h 05 min"),
/// for when seconds are hidden.
pub fn fmt_minutes(remaining: Duration) -> String {
    let m = display_secs(remaining).div_ceil(60);
    if m >= 60 { format!("{} h {:02} min", m / 60, m % 60) } else { format!("{m} min") }
}

/// Delay until the minutes shown by [`fmt_minutes`] change (plus a little
/// slack), so a timer without seconds repaints once a minute.
pub fn until_next_minute(remaining: Duration) -> Duration {
    const SLACK: Duration = Duration::from_millis(5);
    let shown = display_secs(remaining).div_ceil(60);
    let next = Duration::from_secs(shown.saturating_sub(1) * 60);
    remaining.saturating_sub(next).max(Duration::from_millis(1)) + SLACK
}

/// Delay until the countdown display changes next (plus a little slack so
/// we wake just *after* the boundary, never just before it).
pub fn until_next_second(remaining: Duration) -> Duration {
    const SLACK: Duration = Duration::from_millis(5);
    let sub = remaining.subsec_nanos();
    let base = if sub == 0 { Duration::from_secs(1) } else { Duration::from_nanos(u64::from(sub)) };
    // Never sleep past the end of the phase.
    base.min(remaining.max(Duration::ZERO)) + SLACK
}

impl Pomodoro {
    /// A phase is in progress (running or paused).
    pub fn is_active(&self) -> bool {
        self.phase != Phase::Idle
    }

    pub fn is_running(&self) -> bool {
        self.phase != Phase::Idle && self.ends_at.is_some()
    }

    pub fn is_paused(&self) -> bool {
        self.phase != Phase::Idle && self.ends_at.is_none()
    }

    /// Time left in the current phase.
    pub fn remaining(&self, now: SystemTime) -> Duration {
        match (self.phase, self.ends_at, self.paused_left) {
            (Phase::Idle, _, _) => Duration::ZERO,
            (_, Some(end), _) => end.duration_since(now).unwrap_or_default().min(self.phase_len),
            (_, None, Some(left)) => left,
            (_, None, None) => Duration::ZERO,
        }
    }

    /// Fraction of the current phase still left, 0..=1.
    pub fn fraction_left(&self, now: SystemTime) -> f32 {
        if self.phase_len.is_zero() {
            return 0.0;
        }
        (self.remaining(now).as_secs_f32() / self.phase_len.as_secs_f32()).clamp(0.0, 1.0)
    }

    /// Reset the daily counters when the date changes.
    pub fn roll_day(&mut self, today: NaiveDate) {
        if self.stats_day != Some(today) {
            self.stats_day = Some(today);
            self.sessions_today = 0;
            self.focus_secs_today = 0;
            self.cycle = 0;
        }
    }

    pub fn focus_minutes_today(&self) -> u64 {
        self.focus_secs_today / 60
    }

    fn begin(&mut self, phase: Phase, len: Duration, now: SystemTime) {
        self.phase = phase;
        self.phase_len = len;
        self.ends_at = Some(now + len);
        self.paused_left = None;
    }

    /// Credit the focused part of an unfinished work phase.
    fn credit_partial(&mut self, now: SystemTime) {
        if self.phase == Phase::Work {
            let done = self.phase_len.saturating_sub(self.remaining(now));
            self.focus_secs_today += done.as_secs();
        }
    }

    /// Start a focus session (replacing whatever was running).
    pub fn start_work(&mut self, task: Option<Id>, now: SystemTime, s: &Settings) {
        self.start_for(task, phase_len(Phase::Work, s), now);
    }

    /// The same, for as long as `len`.
    pub fn start_for(&mut self, task: Option<Id>, len: Duration, now: SystemTime) {
        self.credit_partial(now);
        self.task = task;
        if task.is_some() {
            self.last_task = task;
        }
        self.begin(Phase::Work, len, now);
    }

    /// Count sessions of `len` that the timer didn't time today, or with a
    /// negative number take some back.
    pub fn log(&mut self, sessions: i32, len: Duration) {
        let before = self.sessions_today;
        self.sessions_today = before.saturating_add_signed(sessions);
        // No more time than of the sessions that were there to take back.
        let secs = len.as_secs().saturating_mul(self.sessions_today.abs_diff(before).into());
        self.focus_secs_today = if sessions < 0 { self.focus_secs_today.saturating_sub(secs) } else { self.focus_secs_today.saturating_add(secs) };
    }

    pub fn pause(&mut self, now: SystemTime) {
        if self.phase == Phase::Idle {
            return;
        }
        if let Some(end) = self.ends_at.take() {
            self.paused_left = Some(end.duration_since(now).unwrap_or_default().min(self.phase_len));
        }
    }

    pub fn resume(&mut self, now: SystemTime) {
        if self.phase == Phase::Idle {
            return;
        }
        if let Some(left) = self.paused_left.take() {
            self.ends_at = Some(now + left);
        }
    }

    pub fn toggle_pause(&mut self, now: SystemTime) {
        if self.is_paused() {
            self.resume(now);
        } else {
            self.pause(now);
        }
    }

    /// Stop and go idle. The focused part of a work phase still counts
    /// towards today's focus time (but not as a completed session).
    pub fn stop(&mut self, now: SystemTime) {
        self.credit_partial(now);
        if self.task.is_some() {
            self.last_task = self.task;
        }
        self.phase = Phase::Idle;
        self.ends_at = None;
        self.paused_left = None;
        self.phase_len = Duration::ZERO;
        self.task = None;
    }

    /// End the current phase now and move on: work → short break (the
    /// session is not counted, its focused time is), break → next focus
    /// session on the same task.
    pub fn skip(&mut self, now: SystemTime, s: &Settings) {
        match self.phase {
            Phase::Idle => {}
            Phase::Work => {
                self.credit_partial(now);
                self.begin(Phase::ShortBreak, phase_len(Phase::ShortBreak, s), now);
            }
            Phase::ShortBreak | Phase::LongBreak => {
                let task = self.task;
                self.start_work(task, now, s);
            }
        }
    }

    /// Advance the phase machine. Call regularly; returns an event when a
    /// phase ran out. Each phase can only end once, so each event fires once.
    pub fn advance(&mut self, now: SystemTime, s: &Settings) -> Option<Event> {
        let end = self.ends_at?;
        if now < end {
            return None;
        }
        match self.phase {
            Phase::Idle => {
                self.ends_at = None;
                None
            }
            Phase::Work => {
                let minutes = minutes_of(self.phase_len);
                self.sessions_today += 1;
                self.focus_secs_today += self.phase_len.as_secs();
                self.cycle += 1;
                let every = s.pomodoro_long_every;
                let next = if every > 0 && self.cycle >= every {
                    self.cycle = 0;
                    Phase::LongBreak
                } else {
                    Phase::ShortBreak
                };
                let task = self.task;
                // Schedule from this wake so sleep never consumes an unseen phase.
                self.begin(next, phase_len(next, s), now);
                if !s.pomodoro_auto_start_breaks {
                    self.pause(now);
                }
                Some(Event::WorkDone { task, minutes, next })
            }
            Phase::ShortBreak | Phase::LongBreak => {
                if s.pomodoro_auto_start_focus {
                    self.start_work(self.task, now, s);
                } else {
                    self.stop(now);
                }
                Some(Event::BreakDone)
            }
        }
    }

    /// When the UI next needs repainting for the countdown, if at all: each
    /// second, or each minute while seconds are hidden.
    pub fn next_repaint(&self, now: SystemTime, seconds: bool) -> Option<Duration> {
        if !self.is_running() {
            return None;
        }
        let remaining = self.remaining(now);
        Some(if seconds { until_next_second(remaining) } else { until_next_minute(remaining) })
    }

    /// Focus sessions left until the next long break (`None` if long breaks
    /// are disabled).
    pub fn sessions_until_long(&self, s: &Settings) -> Option<u32> {
        let every = s.pomodoro_long_every;
        (every > 0).then(|| every.saturating_sub(self.cycle).max(1))
    }
}

// ---------------------------------------------------------------------------
// AppState-level API
// ---------------------------------------------------------------------------

/// Start a focus session, optionally linked to a task.
pub fn start(st: &mut AppState, task: Option<Id>) {
    let task = task.filter(|id| st.store.task(*id).is_some());
    let now = SystemTime::now();
    st.pomodoro.roll_day(st.today);
    st.pomodoro.start_work(task, now, &st.settings);
    let mins = minutes_of(phase_len(Phase::Work, &st.settings));
    let msg = match task.and_then(|id| st.store.task(id)) {
        Some(t) => format!("Focus on {} ({mins} min)", widgets::ellipsize(&t.title, 48)),
        None => format!("Started a {mins}-minute focus session"),
    };
    st.toast_ok(msg);
}

/// Start a focus session linked to a task.
pub fn start_for_task(st: &mut AppState, id: Id) {
    start(st, Some(id));
}

pub fn pause(st: &mut AppState) {
    st.pomodoro.pause(SystemTime::now());
}

pub fn resume(st: &mut AppState) {
    st.pomodoro.resume(SystemTime::now());
}

/// End the current phase now and move to the next one.
pub fn skip(st: &mut AppState) {
    st.pomodoro.roll_day(st.today);
    st.pomodoro.skip(SystemTime::now(), &st.settings);
}

/// Stop the timer (go idle).
pub fn stop(st: &mut AppState) {
    st.pomodoro.roll_day(st.today);
    st.pomodoro.stop(SystemTime::now());
}

/// Advance the timer; return time until the next visible change.
pub fn tick(st: &mut AppState) -> Option<Duration> {
    let now = SystemTime::now();
    st.pomodoro.roll_day(st.today);
    if !st.settings.focus_timer {
        // Turned off in Settings: a session that was running ends here.
        if st.pomodoro.is_active() {
            st.pomodoro.stop(now);
        }
        return None;
    }
    if let Some(ev) = st.pomodoro.advance(now, &st.settings) {
        handle_event(st, ev);
        // Housekeeping runs after drawing, so show the new phase on the next frame.
        return Some(Duration::ZERO);
    }
    st.pomodoro.next_repaint(now, st.settings.pomodoro_show_seconds)
}

/// End a phase that ran out since the last tick, before something else is
/// done with the timer. Says whether one did.
pub fn settle(st: &mut AppState, now: SystemTime) -> bool {
    let ended = st.pomodoro.advance(now, &st.settings);
    let any = ended.is_some();
    if let Some(ev) = ended {
        handle_event(st, ev);
    }
    any
}

fn handle_event(st: &mut AppState, ev: Event) {
    match ev {
        Event::WorkDone { task, minutes: _, next } => {
            let counted = task.filter(|_| st.settings.pomodoro_count_sessions);
            if let Some(t) = counted.filter(|id| st.store.task(*id).is_some()).and_then(|id| st.store.task_mut(id)) {
                t.pomodoros = t.pomodoros.saturating_add(1);
            }
            let brk = minutes_of(phase_len(next, &st.settings));
            let kind = if next == Phase::LongBreak { "long break" } else { "break" };
            let message = if st.pomodoro.is_paused() {
                format!("Start your {brk}-minute {kind} when you're ready.")
            } else {
                format!("Your {brk}-minute {kind} has started.")
            };
            if notify(&st.settings) {
                crate::reminders::notify("Focus session complete", &message);
            }
            st.toast_ok(format!("Focus session complete. {message}"));
        }
        Event::BreakDone => {
            let message = if st.pomodoro.phase == Phase::Work {
                // A task may have been completed or removed during the break.
                st.pomodoro.task = st.pomodoro.task.filter(|id| st.store.task(*id).is_some_and(|task| !task.is_done()));
                "Your next focus session has started."
            } else {
                "Start another focus session when you're ready."
            };
            if notify(&st.settings) {
                crate::reminders::notify("Break over", message);
            }
            st.toast(format!("Break over. {message}"));
        }
    }
}

/// Whether the ends of sessions and breaks send a desktop notification.
fn notify(s: &Settings) -> bool {
    s.notifications && s.pomodoro_notify
}

// ---------------------------------------------------------------------------
// UI
// ---------------------------------------------------------------------------

fn phase_color(phase: Phase, pal: &theme::Palette) -> Color32 {
    if phase.is_break() { pal.ok } else { pal.danger }
}

/// Small circular progress ring showing the fraction of the phase left.
fn ring(ui: &mut egui::Ui, frac_left: f32, color: Color32, track: Color32) -> egui::Response {
    let size = 18.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(size, size), Sense::hover());
    if ui.is_rect_visible(rect) {
        let c = rect.center();
        let r = size / 2.0 - 2.0;
        let painter = ui.painter();
        painter.circle_stroke(c, r, Stroke::new(2.5, track));
        let frac = frac_left.clamp(0.0, 1.0);
        if frac > 0.001 {
            // Clockwise from 12 o'clock (screen y grows downwards).
            let n = ((40.0 * frac).ceil() as usize).max(2);
            let pts: Vec<egui::Pos2> = (0..=n)
                .map(|i| {
                    let a = -FRAC_PI_2 + TAU * frac * (i as f32 / n as f32);
                    c + egui::vec2(a.cos(), a.sin()) * r
                })
                .collect();
            painter.add(egui::Shape::line(pts, Stroke::new(2.5, color)));
        }
    }
    resp
}

/// Row of tomato dots showing progress towards the next long break.
fn cycle_dots(ui: &mut egui::Ui, done: u32, total: u32, color: Color32, track: Color32) {
    let total = total.min(12);
    if total == 0 {
        return;
    }
    let (rect, _) = ui.allocate_exact_size(egui::vec2(total as f32 * 12.0, 12.0), Sense::hover());
    for i in 0..total {
        let c = egui::pos2(rect.left() + 6.0 + i as f32 * 12.0, rect.center().y);
        if i < done {
            ui.painter().circle_filled(c, 4.0, color);
        } else {
            ui.painter().circle_stroke(c, 4.0, Stroke::new(1.2, track));
        }
    }
}

fn task_title(st: &AppState, id: Option<Id>) -> Option<String> {
    id.and_then(|id| st.store.task(id)).map(|t| t.title.clone())
}

/// Compact timer widget for the top bar (called inside a right-to-left layout).
pub fn compact(ui: &mut egui::Ui, st: &mut AppState) {
    st.pomodoro.roll_day(st.today);
    let pal = theme::palette(ui, &st.settings);
    if st.pomodoro.is_active() {
        running_widget(ui, st, &pal);
    } else {
        idle_menu(ui, st, &pal);
    }
}

pub fn stats_line(p: &Pomodoro) -> String {
    let n = p.sessions_today;
    let s = if n == 1 { "" } else { "s" };
    format!("{n} session{s} ({} min today)", p.focus_minutes_today())
}

fn idle_menu(ui: &mut egui::Ui, st: &mut AppState, pal: &theme::Palette) {
    let work_min = minutes_of(phase_len(Phase::Work, &st.settings));
    // The hover frame must not add two points to the measured title bar.
    let button = egui::Button::new((crate::icons::slot(ui), "Focus")).frame_when_inactive(false).stroke(Stroke::NONE);
    let (resp, _) = egui::containers::menu::MenuButton::from_button(button).ui(ui, |ui| {
        widgets::menu(ui);
        ui.set_min_width(240.0);
        ui.label(RichText::new("Focus timer").strong());
        ui.add_space(2.0);
        if icons::labeled_button(ui, Icon::Play, format!("Start focus ({work_min} min)")).clicked() {
            start(st, None);
            ui.close();
        }
        let selected = st.selected_task.filter(|id| st.store.task(*id).is_some());
        let sel_title = task_title(st, selected);
        let r = ui.add_enabled_ui(selected.is_some(), |ui| icons::labeled_button(ui, Icon::Checklist, "Focus on selected task")).inner;
        let r = match &sel_title {
            Some(t) => r.on_hover_text(format!("Start a {work_min}-minute session on \u{201c}{t}\u{201d}")),
            None => r.on_disabled_hover_text("Select a task first"),
        };
        if r.clicked() {
            if let Some(id) = selected {
                start_for_task(st, id);
            }
            ui.close();
        }
        // Offer to continue the previous task if it still needs doing.
        let last = st
            .pomodoro
            .last_task
            .filter(|id| Some(*id) != selected && st.store.task(*id).is_some_and(|t| !t.is_done()));
        if let (Some(id), Some(title)) = (last, task_title(st, last)) {
            let label = format!("Continue: {}", widgets::ellipsize(&title, 28));
            if icons::labeled_button(ui, Icon::Repeat, label).on_hover_text(title).clicked() {
                start_for_task(st, id);
                ui.close();
            }
        }
        ui.separator();
        ui.label(RichText::new(stats_line(&st.pomodoro)).small().color(pal.muted));
        if let Some(left) = st.pomodoro.sessions_until_long(&st.settings) {
            ui.horizontal(|ui| {
                cycle_dots(ui, st.pomodoro.cycle, st.settings.pomodoro_long_every, pal.danger, pal.muted);
                let s = if left == 1 { "" } else { "s" };
                ui.label(RichText::new(format!("long break in {left} session{s}")).small().color(pal.muted));
            });
        }
        ui.add_space(2.0);
        if icons::labeled_button(ui, Icon::Gear, "Timer settings…").clicked() {
            crate::settings_ui::open_focus(st);
            ui.close();
        }
    });
    crate::icons::paint_leading(ui, &resp, crate::icons::Icon::Timer, ui.visuals().text_color());
    resp.on_hover_text(format!("Focus timer (Pomodoro)\n{}", stats_line(&st.pomodoro)));
}

fn running_widget(ui: &mut egui::Ui, st: &mut AppState, pal: &theme::Palette) {
    let now = SystemTime::now();
    let p = &st.pomodoro;
    let phase = p.phase;
    let paused = p.is_paused();
    let remaining = p.remaining(now);
    let frac = p.fraction_left(now);
    let color = if paused { pal.muted } else { phase_color(phase, pal) };
    let linked = p.task;

    ui.spacing_mut().item_spacing.x = 4.0;
    // Right-to-left layout: add the right-most item first.
    if icons::button(ui, Icon::Stop, false, "Stop the focus timer").clicked() {
        stop(st);
        return;
    }
    let skip_tip = if phase == Phase::Work { "Skip to the break" } else { "Skip the break and start focusing" };
    if icons::button(ui, Icon::Skip, false, skip_tip).clicked() {
        skip(st);
        return;
    }
    let waiting_for_break = paused && phase.is_break() && remaining == p.phase_len;
    let (icon, tip) = if waiting_for_break { (Icon::Play, "Start break") } else if paused { (Icon::Play, "Resume") } else { (Icon::Pause, "Pause") };
    if icons::button(ui, icon, false, tip).clicked() {
        st.pomodoro.toggle_pause(now);
        return;
    }

    let show_task = st.settings.pomodoro_show_task && ui.available_width() > 540.0;
    if let Some(title) = linked.filter(|_| show_task).and_then(|id| task_title(st, Some(id))) {
        let short = widgets::ellipsize(&title, 24);
        let r = ui
            .add(egui::Label::new(RichText::new(short).small().color(pal.muted)).sense(Sense::click()))
            .on_hover_text(format!("{title}\nClick to open the task"));
        if r.clicked() {
            if let Some(id) = linked {
                st.section = Section::Tasks;
                st.select_task(id);
            }
        }
    }

    let status = if waiting_for_break { " ready" } else if paused { " paused" } else { "" };
    if ui.available_width() >= 300.0 {
        ui.label(RichText::new(format!("{}{status}", phase.label())).small().color(color));
    }

    let time_tip = if paused {
        if waiting_for_break { "Break ready" } else { "Paused" }.to_string()
    } else {
        let ends = chrono::Local::now() + chrono::Duration::from_std(remaining).unwrap_or_else(|_| chrono::Duration::zero());
        format!("{} ends at {}", phase.label(), widgets::friendly_time(ends.time()))
    };
    let seconds = st.settings.pomodoro_show_seconds;
    let countdown = if seconds { fmt_countdown(remaining) } else { fmt_minutes(remaining) };
    if !paused {
        // From the time drawn, so a boundary crossed before housekeeping runs isn't missed.
        ui.ctx().request_repaint_after(if seconds { until_next_second(remaining) } else { until_next_minute(remaining) });
    }
    let r = ui
        .add(
            egui::Label::new(RichText::new(countdown).monospace().strong().color(color))
                .sense(Sense::click()),
        )
        .on_hover_text(format!("{time_tip}\n{tip}"));
    if r.clicked() {
        st.pomodoro.toggle_pause(now);
    }
    let track = pal.muted.gamma_multiply(0.35);
    if ui.available_width() >= 140.0 {
        ring(ui, frac, color, track).on_hover_text(stats_line(&st.pomodoro));
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings {
            pomodoro_work_min: 25,
            pomodoro_short_break_min: 5,
            pomodoro_long_break_min: 15,
            pomodoro_long_every: 4,
            ..Settings::default()
        }
    }

    fn mins(m: u64) -> Duration {
        Duration::from_secs(m * 60)
    }

    #[test]
    fn default_is_idle() {
        let p = Pomodoro::default();
        assert_eq!(p.phase, Phase::Idle);
        assert!(!p.is_active() && !p.is_running() && !p.is_paused());
        assert_eq!(p.next_repaint(SystemTime::now(), true), None);
        assert_eq!(p.remaining(SystemTime::now()), Duration::ZERO);
    }

    #[test]
    fn work_completes_once_then_short_break() {
        let s = settings();
        let t0 = SystemTime::now();
        let mut p = Pomodoro::default();
        p.start_work(Some(7), t0, &s);
        assert!(p.is_running());
        assert_eq!(p.remaining(t0), mins(25));
        assert_eq!(p.advance(t0 + mins(10), &s), None);
        let ev = p.advance(t0 + mins(25), &s);
        assert_eq!(ev, Some(Event::WorkDone { task: Some(7), minutes: 25, next: Phase::ShortBreak }));
        assert_eq!(p.phase, Phase::ShortBreak);
        assert_eq!(p.sessions_today, 1);
        assert_eq!(p.focus_minutes_today(), 25);
        // Does not fire again.
        assert_eq!(p.advance(t0 + mins(26), &s), None);
        assert_eq!(p.sessions_today, 1);
        // Break ends -> idle.
        assert_eq!(p.advance(t0 + mins(30), &s), Some(Event::BreakDone));
        assert_eq!(p.phase, Phase::Idle);
        assert_eq!(p.task, None);
        assert_eq!(p.last_task, Some(7));
        assert_eq!(p.advance(t0 + mins(60), &s), None);
    }

    #[test]
    fn break_starts_from_now_after_sleep() {
        let s = settings();
        let t0 = SystemTime::now();
        let mut p = Pomodoro::default();
        p.start_work(None, t0, &s);
        let late = t0 + mins(90);
        assert!(matches!(p.advance(late, &s), Some(Event::WorkDone { .. })));
        assert_eq!(p.remaining(late), mins(5));
    }

    #[test]
    fn manual_break_waits_without_repaints_then_auto_focus_uses_the_same_task() {
        let s = Settings {
            pomodoro_auto_start_breaks: false,
            pomodoro_auto_start_focus: true,
            pomodoro_long_every: 1,
            ..settings()
        };
        let t = SystemTime::now();
        let mut p = Pomodoro::default();
        p.start_work(Some(4), t, &s);

        let finished = t + mins(90);
        assert!(matches!(p.advance(finished, &s), Some(Event::WorkDone { next: Phase::LongBreak, .. })));
        let resume_at = finished + mins(60);
        assert_eq!(p.advance(resume_at, &s), None);
        assert_eq!(p.next_repaint(resume_at, true), None);
        assert_eq!(p.remaining(resume_at), mins(15));

        p.resume(resume_at);
        assert!(p.next_repaint(resume_at, true).is_some());
        let wake = resume_at + mins(90);
        assert_eq!(p.advance(wake, &s), Some(Event::BreakDone));
        assert_eq!((p.phase, p.task, p.remaining(wake)), (Phase::Work, Some(4), mins(25)));
        assert_eq!(p.advance(wake, &s), None);
        assert_eq!((p.sessions_today, p.focus_minutes_today()), (1, 25));
    }

    #[test]
    fn long_break_every_n_sessions() {
        let s = settings();
        let mut t = SystemTime::now();
        let mut p = Pomodoro::default();
        let mut breaks = Vec::new();
        for _ in 0..8 {
            p.start_work(None, t, &s);
            t += mins(25);
            match p.advance(t, &s) {
                Some(Event::WorkDone { next, .. }) => breaks.push(next),
                other => panic!("unexpected {other:?}"),
            }
            t += phase_len(p.phase, &s);
            assert_eq!(p.advance(t, &s), Some(Event::BreakDone));
        }
        use Phase::*;
        assert_eq!(breaks, vec![ShortBreak, ShortBreak, ShortBreak, LongBreak, ShortBreak, ShortBreak, ShortBreak, LongBreak]);
        assert_eq!(p.sessions_today, 8);
    }

    #[test]
    fn long_every_zero_disables_long_breaks() {
        let s = Settings { pomodoro_long_every: 0, ..settings() };
        let mut t = SystemTime::now();
        let mut p = Pomodoro::default();
        for _ in 0..6 {
            p.start_work(None, t, &s);
            t += mins(25);
            assert!(matches!(p.advance(t, &s), Some(Event::WorkDone { next: Phase::ShortBreak, .. })));
        }
        assert_eq!(p.sessions_until_long(&s), None);
    }

    #[test]
    fn pause_and_resume_preserve_remaining() {
        let s = settings();
        let t0 = SystemTime::now();
        let mut p = Pomodoro::default();
        p.start_work(None, t0, &s);
        p.pause(t0 + mins(5));
        assert!(p.is_paused());
        assert_eq!(p.next_repaint(t0 + mins(5), true), None);
        // Time passes while paused: nothing happens.
        assert_eq!(p.advance(t0 + mins(100), &s), None);
        assert_eq!(p.remaining(t0 + mins(100)), mins(20));
        p.resume(t0 + mins(100));
        assert!(p.is_running());
        assert_eq!(p.remaining(t0 + mins(100)), mins(20));
        assert_eq!(p.advance(t0 + mins(119), &s), None);
        assert!(matches!(p.advance(t0 + mins(120), &s), Some(Event::WorkDone { .. })));
    }

    #[test]
    fn taking_back_more_sessions_than_there_were_keeps_the_other_time() {
        let mut p = Pomodoro { sessions_today: 1, focus_secs_today: 35 * 60, ..Default::default() };
        p.log(-2, Duration::from_secs(25 * 60));
        assert_eq!((p.sessions_today, p.focus_secs_today), (0, 10 * 60));
    }

    #[test]
    fn pause_resume_are_idempotent_and_safe_when_idle() {
        let s = settings();
        let t0 = SystemTime::now();
        let mut p = Pomodoro::default();
        p.pause(t0);
        p.resume(t0);
        assert_eq!(p.phase, Phase::Idle);
        p.start_work(None, t0, &s);
        p.pause(t0 + mins(1));
        p.pause(t0 + mins(2)); // second pause must not lose time
        assert_eq!(p.remaining(t0 + mins(3)), mins(24));
        p.resume(t0 + mins(3));
        p.resume(t0 + mins(4)); // second resume is a no-op
        assert_eq!(p.remaining(t0 + mins(4)), mins(23));
    }

    #[test]
    fn skip_work_goes_to_break_without_counting_session() {
        let s = settings();
        let t0 = SystemTime::now();
        let mut p = Pomodoro::default();
        p.start_work(Some(3), t0, &s);
        p.skip(t0 + mins(10), &s);
        assert_eq!(p.phase, Phase::ShortBreak);
        assert_eq!(p.sessions_today, 0);
        assert_eq!(p.focus_minutes_today(), 10);
        assert_eq!(p.remaining(t0 + mins(10)), mins(5));
        // Skipping the break starts focusing on the same task again.
        p.skip(t0 + mins(11), &s);
        assert_eq!(p.phase, Phase::Work);
        assert_eq!(p.task, Some(3));
        assert_eq!(p.remaining(t0 + mins(11)), mins(25));
    }

    #[test]
    fn stop_credits_partial_focus_and_goes_idle() {
        let s = settings();
        let t0 = SystemTime::now();
        let mut p = Pomodoro::default();
        p.start_work(Some(9), t0, &s);
        p.stop(t0 + mins(12));
        assert_eq!(p.phase, Phase::Idle);
        assert_eq!(p.focus_minutes_today(), 12);
        assert_eq!(p.sessions_today, 0);
        assert_eq!(p.last_task, Some(9));
        assert_eq!(p.advance(t0 + mins(60), &s), None);
        // Paused work also credits only the focused part.
        p.start_work(None, t0, &s);
        p.pause(t0 + mins(3));
        p.stop(t0 + mins(50));
        assert_eq!(p.focus_minutes_today(), 15);
    }

    #[test]
    fn restart_while_running_credits_previous_work() {
        let s = settings();
        let t0 = SystemTime::now();
        let mut p = Pomodoro::default();
        p.start_work(Some(1), t0, &s);
        p.start_work(Some(2), t0 + mins(7), &s);
        assert_eq!(p.focus_minutes_today(), 7);
        assert_eq!(p.task, Some(2));
        assert_eq!(p.remaining(t0 + mins(7)), mins(25));
    }

    #[test]
    fn day_rollover_resets_counters() {
        let s = settings();
        let t0 = SystemTime::now();
        let d1 = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();
        let d2 = d1.succ_opt().unwrap();
        let mut p = Pomodoro::default();
        p.roll_day(d1);
        p.start_work(None, t0, &s);
        p.advance(t0 + mins(25), &s);
        assert_eq!(p.sessions_today, 1);
        p.roll_day(d1);
        assert_eq!(p.sessions_today, 1);
        p.roll_day(d2);
        assert_eq!((p.sessions_today, p.focus_secs_today, p.cycle), (0, 0, 0));
    }

    #[test]
    fn settings_are_clamped() {
        let s = Settings { pomodoro_work_min: 0, pomodoro_short_break_min: 0, pomodoro_long_break_min: 9999, ..settings() };
        assert_eq!(phase_len(Phase::Work, &s), mins(1));
        assert_eq!(phase_len(Phase::ShortBreak, &s), mins(1));
        assert_eq!(phase_len(Phase::LongBreak, &s), mins(240));
        assert_eq!(phase_len(Phase::Idle, &s), Duration::ZERO);
    }

    #[test]
    fn countdown_formatting_rounds_up() {
        assert_eq!(fmt_countdown(mins(25)), "25:00");
        assert_eq!(fmt_countdown(mins(25) - Duration::from_millis(1)), "25:00");
        assert_eq!(fmt_countdown(Duration::from_millis(1500)), "00:02");
        assert_eq!(fmt_countdown(Duration::from_secs(59)), "00:59");
        assert_eq!(fmt_countdown(Duration::ZERO), "00:00");
        assert_eq!(fmt_countdown(mins(65)), "1:05:00");
    }

    #[test]
    fn repaint_lands_just_after_second_boundary() {
        let slack = Duration::from_millis(5);
        assert_eq!(until_next_second(Duration::from_millis(1500)), Duration::from_millis(500) + slack);
        assert_eq!(until_next_second(mins(25)), Duration::from_secs(1) + slack);
        // Under a second left: wake at the end of the phase.
        assert_eq!(until_next_second(Duration::from_millis(300)), Duration::from_millis(300) + slack);
        assert_eq!(until_next_second(Duration::ZERO), slack);
        // After waking, the displayed second has changed.
        let rem = Duration::from_millis(1500);
        let after = rem - until_next_second(rem);
        assert_eq!(display_secs(after), display_secs(rem) - 1);
    }

    #[test]
    fn turning_the_timer_off_stops_it_and_sessions_count_only_when_asked() {
        let root = std::env::temp_dir().join(format!("magnetite-pomodoro-settings-{}", std::process::id()));
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let task = st.store.add_task(st.store.inbox_id(), "Essay");
        st.settings.pomodoro_count_sessions = false;
        start(&mut st, Some(task));
        handle_event(&mut st, Event::WorkDone { task: Some(task), minutes: 25, next: Phase::ShortBreak });
        assert_eq!(st.store.task(task).unwrap().pomodoros, 0, "not counted");
        st.settings.pomodoro_count_sessions = true;
        handle_event(&mut st, Event::WorkDone { task: Some(task), minutes: 25, next: Phase::ShortBreak });
        assert_eq!(st.store.task(task).unwrap().pomodoros, 1);
        // Off in Settings: a running session ends at the next tick, and nothing repaints for it.
        assert!(st.pomodoro.is_active());
        st.settings.focus_timer = false;
        assert_eq!(tick(&mut st), None);
        assert!(!st.pomodoro.is_active());
        assert!(!notify(&Settings { pomodoro_notify: false, ..Settings::default() }));
        assert!(!notify(&Settings { notifications: false, ..Settings::default() }));
        assert!(notify(&Settings::default()));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn without_seconds_the_timer_shows_minutes_and_repaints_once_a_minute() {
        assert_eq!(fmt_minutes(mins(25)), "25 min");
        assert_eq!(fmt_minutes(mins(24) + Duration::from_millis(1)), "25 min", "rounds up like the countdown");
        assert_eq!(fmt_minutes(Duration::from_secs(30)), "1 min");
        assert_eq!(fmt_minutes(mins(65)), "1 h 05 min");
        let slack = Duration::from_millis(5);
        // 25:00 shows "25 min" until 24:00 is left.
        assert_eq!(until_next_minute(mins(25)), mins(1) + slack);
        assert_eq!(until_next_minute(mins(24) + Duration::from_secs(10)), Duration::from_secs(10) + slack);
        // The last minute: wake at the end of the phase.
        assert_eq!(until_next_minute(Duration::from_secs(40)), Duration::from_secs(40) + slack);
        for rem in [mins(25), mins(3) + Duration::from_millis(1), Duration::from_secs(61)] {
            let after = rem - until_next_minute(rem);
            assert_eq!(fmt_minutes(after), fmt_minutes(rem - mins(1)), "{rem:?}");
            assert_ne!(fmt_minutes(after), fmt_minutes(rem), "{rem:?}");
        }
        let mut p = Pomodoro::default();
        let t0 = SystemTime::now();
        p.start_work(None, t0, &settings());
        assert_eq!(p.next_repaint(t0, false), Some(mins(1) + slack));
        assert_eq!(p.next_repaint(t0, true), Some(Duration::from_secs(1) + slack));
    }

    #[test]
    fn progress_fraction() {
        let s = settings();
        let t0 = SystemTime::now();
        let mut p = Pomodoro::default();
        assert_eq!(p.fraction_left(t0), 0.0);
        p.start_work(None, t0, &s);
        assert!((p.fraction_left(t0) - 1.0).abs() < 1e-6);
        assert!((p.fraction_left(t0 + Duration::from_secs(750)) - 0.5).abs() < 1e-3);
        assert_eq!(p.fraction_left(t0 + mins(30)), 0.0);
    }
}
