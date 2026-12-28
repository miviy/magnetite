//! `focus`: the focus timer. It lives in Magnetite's window and nowhere on
//! disk, so with the window closed only the sessions of a task can be told
//! and logged.

use std::time::{Duration, SystemTime};

use serde_json::Value;

use super::tools::{self, Args, Outcome};
use crate::pomodoro::{self, Phase};
use crate::state::AppState;

const TIMERS: &[&str] = &["start", "pause", "resume", "skip", "stop", "log"];
/// As a session's length in Settings.
const MOST_MINUTES: i64 = 600;
const MOST_LOGGED: i64 = 100;

fn args_of(args: &Value) -> Result<Args<'_>, String> {
    if args.get("items").is_some_and(|i| !i.is_null()) {
        return Err("focus takes one task at a time".into());
    }
    let a = Args::new(args.as_object().ok_or("Arguments must be an object")?, tools::TASK_FIELDS)?;
    let timer = a.str("timer")?.map(str::trim);
    if let Some(odd) = timer.filter(|t| !TIMERS.contains(t)) {
        return Err(format!("Unknown timer \u{201c}{odd}\u{201d}: {}, or none to see how it stands", TIMERS.join(", ")));
    }
    // A field that does nothing would pass for one that did.
    let takes: &[&str] = match timer {
        Some("start") => &["id", "minutes"],
        Some("log") => &["id", "minutes", "sessions"],
        _ => &[],
    };
    for field in ["id", "minutes", "sessions"] {
        if !takes.contains(&field) && a.int(field)?.is_some() {
            return Err(format!("{field} doesn't go with {}", timer.map_or("a look at the timer".to_owned(), |t| format!("timer={t}"))));
        }
    }
    Ok(a)
}

/// Without a window: the answer to a look, and a refusal of what needs one.
/// Only a task's sessions can still be logged.
pub fn without_window(st: &AppState, args: &Value) -> Result<Option<String>, String> {
    let a = args_of(args)?;
    on(st)?;
    match a.str("timer")?.map(str::trim) {
        None => Ok(Some("Magnetite isn't open, so no focus timer is running\n".into())),
        Some("log") if a.int("id")?.is_some() => Ok(None),
        Some("log") => Err("Magnetite isn't open, and only its window counts the sessions of a day. With id, they are logged on that task".into()),
        _ => Err("Magnetite isn't open, so no focus timer is running. It runs in Magnetite's window: ask the user to open it. \
                  timer=log with id still logs sessions on a task".into()),
    }
}

fn on(st: &AppState) -> Result<(), String> {
    if st.settings.focus_timer { Ok(()) } else { Err("The user has turned off the focus timer in Magnetite (Settings > Focus timer)".into()) }
}

pub fn call(st: &mut AppState, args: &Value) -> Outcome {
    tools::check_write("tasks", args)?;
    let a = args_of(args)?;
    on(st)?;
    let timer = a.str("timer")?.map(str::trim);
    let task = match a.int("id")? {
        None => None,
        Some(_) => {
            let id = a.id()?;
            Some(st.store.task(id).cloned().ok_or_else(|| tools::no_task(id))?)
        }
    };
    let len = match a.int("minutes")? {
        None => pomodoro::phase_len(Phase::Work, &st.settings),
        Some(m @ 1..=MOST_MINUTES) => Duration::from_secs(m.unsigned_abs() * 60),
        Some(_) => return Err(format!("minutes must be 1 to {MOST_MINUTES}")),
    };
    let on_task = task.as_ref().map(|t| format!(" on #{} {}", t.id, t.title)).unwrap_or_default();
    let now = SystemTime::now();
    st.pomodoro.roll_day(st.today);
    // Time that ran out since the last frame counts first, and what is said
    // of it is for the user, not part of the answer.
    let log = st.toast_log.take();
    let ended = pomodoro::settle(st, now);
    st.toast_log = log;
    let active = st.pomodoro.is_active();
    let idle = || Err("No focus session is running; timer=start starts one".to_owned());
    let did = match timer {
        None => return Ok(status(st, now)),
        Some("start") => {
            if task.as_ref().is_some_and(crate::model::Task::is_done) {
                return Err("That task is done".into());
            }
            let instead = if active { ", in place of what was running" } else { "" };
            st.pomodoro.start_for(task.as_ref().map(|t| t.id), len, now);
            format!("Started a {}-minute focus session{on_task}{instead}", pomodoro::minutes_of(len))
        }
        Some("log") => {
            let sessions = a.int("sessions")?.unwrap_or(1);
            if sessions == 0 || !(-MOST_LOGGED..=MOST_LOGGED).contains(&sessions) {
                return Err(format!("sessions must be 1 to {MOST_LOGGED}, or below zero to take some back"));
            }
            // Only those that are there can be taken back.
            let there = task.as_ref().map_or(st.pomodoro.sessions_today, |t| t.pomodoros);
            let sessions = (sessions as i32).max(0i32.saturating_sub_unsigned(there));
            if sessions == 0 {
                return Err("There are no sessions to take back".into());
            }
            if let Some(t) = task.as_ref().and_then(|t| st.store.task_mut(t.id)) {
                t.pomodoros = t.pomodoros.saturating_add_signed(sessions);
            }
            st.pomodoro.log(sessions, len);
            let n = sessions.unsigned_abs();
            let what = format!("{n} focus {}{on_task}", if n == 1 { "session" } else { "sessions" });
            let all = task.as_ref().and_then(|t| st.store.task(t.id)).map(|t| format!("; it has {} now", t.pomodoros)).unwrap_or_default();
            return Ok(if sessions < 0 { format!("Took back {what}{all}") } else { format!("Logged {what}{all}") });
        }
        Some("skip" | "stop") if ended && (!active || timer == Some("skip")) => "Time had just run out by itself".to_owned(),
        _ if !active => return idle(),
        Some("pause") if st.pomodoro.is_paused() => return Err("The focus timer is paused already".into()),
        Some("resume") if st.pomodoro.is_running() => return Err("The focus timer is running already".into()),
        Some("pause") => {
            st.pomodoro.pause(now);
            "Paused the focus timer".to_owned()
        }
        Some("resume") => {
            st.pomodoro.resume(now);
            "Resumed the focus timer".to_owned()
        }
        Some("skip") => {
            let was = st.pomodoro.phase;
            st.pomodoro.skip(now, &st.settings);
            if was == Phase::Work { "Skipped to the break; the session isn't counted" } else { "Skipped the break" }.to_owned()
        }
        _ => {
            st.pomodoro.stop(now);
            "Stopped the focus timer".to_owned()
        }
    };
    Ok(format!("{did}\n{}", status(st, now)))
}

/// How the timer stands.
fn status(st: &AppState, now: SystemTime) -> String {
    let p = &st.pomodoro;
    let mut out = if p.is_active() {
        let left = p.remaining(now);
        let task = p.task.and_then(|id| st.store.task(id)).map(|t| format!(" on #{} {}", t.id, t.title)).unwrap_or_default();
        let ends = if p.is_paused() {
            "paused".to_owned()
        } else {
            let end = st.now + chrono::Duration::from_std(left).unwrap_or_default();
            format!("ends {}", tools::hm(end.time()))
        };
        format!("{}{task}: {} left, {ends}", p.phase.label(), pomodoro::fmt_countdown(left))
    } else {
        "No focus session is running".to_owned()
    };
    out.push_str(&format!("\nToday: {}", pomodoro::stats_line(p)));
    if let Some(n) = p.sessions_until_long(&st.settings) {
        out.push_str(&format!("; a long break after {n} more"));
    }
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::super::access;
    use super::super::bridge::run_in_app;
    use super::super::tools::tests_support::{id, World};
    use crate::model::McpSettings;
    use serde_json::json;

    #[test]
    fn the_timer_runs_in_the_window_only_and_sessions_can_be_logged_without_it() {
        let w = World::new("focus-closed");
        let task = id(&w.ok("tasks", json!({"action": "add", "title": "Essay"})));
        assert!(w.ok("tasks", json!({"action": "focus"})).contains("isn't open"));
        assert!(w.err("tasks", json!({"action": "focus", "sessions": 2})).contains("doesn't go with a look"));
        for call in [json!({"action": "focus", "timer": "start", "id": task}), json!({"action": "focus", "timer": "log"})] {
            assert!(w.err("tasks", call).contains("isn't open"));
        }
        assert!(w.ok("tasks", json!({"action": "focus", "timer": "log", "id": task, "sessions": 3})).starts_with(&format!("Logged 3 focus sessions on #{task} Essay; it has 3 now")));
        w.ok("tasks", json!({"action": "focus", "timer": "log", "id": task, "sessions": -1}));
        assert!(w.ok("tasks", json!({"action": "get", "id": task})).contains("focus sessions: 2"));
    }

    #[test]
    fn an_assistant_runs_the_timer() {
        let w = World::new("focus-window");
        let task = id(&w.ok("tasks", json!({"action": "add", "title": "Essay"})));
        let done = id(&w.ok("tasks", json!({"action": "add", "title": "Old", "status": "done"})));
        let mut st = w.window();
        let mut shown = Vec::new();
        let mut call = |mut args: serde_json::Value| {
            args["action"] = "focus".into();
            let said = run_in_app(&mut st, "tasks", &args);
            shown.extend(st.toasts.drain(..).map(|t| t.text));
            said.map(|said| (said, shown.len()))
        };
        let (idle, toasts) = call(json!({})).unwrap();
        assert!(idle.starts_with("No focus session is running\nToday: 0 sessions") && toasts == 0, "{idle}");
        assert!(call(json!({"timer": "pause"})).unwrap_err().contains("timer=start"));
        assert!(call(json!({"timer": "start", "id": done})).unwrap_err().contains("is done"));
        assert!(call(json!({"timer": "start", "minutes": 0})).unwrap_err().contains("1 to 600"));
        assert!(call(json!({"timer": "stop", "id": task})).unwrap_err().contains("doesn't go with"));
        assert!(call(json!({"timer": "go"})).unwrap_err().contains("Unknown timer"));
        let (said, toasts) = call(json!({"timer": "start", "id": task, "minutes": 45})).unwrap();
        assert!(said.starts_with(&format!("Started a 45-minute focus session on #{task} Essay\nFocus on #{task} Essay: 4")) && toasts == 1, "{said}");
        assert!(call(json!({"timer": "resume"})).unwrap_err().contains("running already"));
        assert!(call(json!({"timer": "pause"})).unwrap().0.contains("left, paused"));
        assert!(call(json!({"timer": "resume"})).unwrap().0.contains("ends "));
        assert!(call(json!({"timer": "skip"})).unwrap().0.contains("\nBreak on "));
        assert!(call(json!({"timer": "stop"})).unwrap().0.contains("No focus session is running"));
        assert!(call(json!({"timer": "log", "sessions": 2, "minutes": 30})).unwrap().0.starts_with("Logged 2 focus sessions"));
        assert!(call(json!({})).unwrap().0.contains("Today: 2 sessions (60 min"));
        assert!(call(json!({"timer": "log", "id": task, "sessions": -1})).unwrap_err().contains("no sessions"));
        assert!(call(json!({"timer": "log", "sessions": -9, "minutes": 30})).unwrap().0.starts_with("Took back 2 focus sessions"));
        for sessions in [0, 101, i64::MIN] {
            assert!(call(json!({"timer": "log", "sessions": sessions})).unwrap_err().contains("1 to 100"));
        }
        assert_eq!(shown[0], "Assistant: Started a 45-minute focus session on Essay");
        st.settings.focus_timer = false;
        assert!(run_in_app(&mut st, "tasks", &json!({"action": "focus"})).unwrap_err().contains("turned off the focus timer"));
        st.settings.focus_timer = true;
        st.settings.mcp = McpSettings { tasks_focus: false, ..access::everything() };
        assert!(run_in_app(&mut st, "tasks", &json!({"action": "focus"})).unwrap_err().contains("using the focus timer"));
    }

    #[test]
    fn a_session_that_ran_out_counts_before_the_timer_is_stopped() {
        let w = World::new("focus-ended");
        let task = id(&w.ok("tasks", json!({"action": "add", "title": "Essay"}))) as crate::model::Id;
        let mut st = w.window();
        let mut sessions = Vec::new();
        for timer in ["stop", "skip"] {
            let min = std::time::Duration::from_secs(60);
            st.pomodoro.roll_day(st.today);
            st.pomodoro.start_for(Some(task), min, std::time::SystemTime::now() - min * 2);
            run_in_app(&mut st, "tasks", &json!({"action": "focus", "timer": timer})).unwrap();
            sessions.push((st.pomodoro.sessions_today, st.store.task(task).unwrap().pomodoros, st.pomodoro.is_active()));
        }
        assert_eq!(sessions, [(1, 1, false), (2, 2, true)]);
        assert_ne!(st.pomodoro.phase, crate::pomodoro::Phase::Work);
    }
}
