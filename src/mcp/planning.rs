//! The day's plan (Tasks > Plan) and the free time between events.

use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike};

use super::tools::{clears, day, hm, occurrences, page, task_line, when, Args, Cx, Outcome};
use crate::model::Id;
use crate::plan::is_done;

/// Most days one answer about the plan or free time covers.
const MAX_DAYS: i64 = 42;

/// Put the task on the day that `plan` names, after what is there already,
/// or take it off the plan. So planning several in order sets their order.
pub fn set(cx: &mut Cx, a: &Args, id: Id) -> Result<(), String> {
    let Some(text) = a.str("plan")? else { return Ok(()) };
    if let Some(problem) = &cx.plan_problem {
        return Err(problem.clone());
    }
    let to = if clears(text) { None } else { Some(only_day(text, cx)?) };
    let t = cx.store.task(id).ok_or("The task vanished")?;
    let Some(to) = to else {
        cx.plan.unplan_task(t);
        return Ok(());
    };
    if cx.plan.done_on(t, to) {
        return Err(format!("#{id} was done on {} already, so it can't be planned there again", day(to)));
    }
    if cx.plan.open_day(t) == Some(to) {
        cx.plan.move_entry(t, to, to, None);
    } else {
        cx.plan.plan(t, to, None);
    }
    Ok(())
}

/// The plan of a day or of `from..to`, in its order, done tasks marked.
pub fn list(cx: &Cx, text: &str, limit: usize, offset: usize) -> Outcome {
    if let Some(problem) = &cx.plan_problem {
        return Err(problem.clone());
    }
    let (from, to) = match text.split_once("..") {
        Some((from, to)) => {
            let (first, last) = (only_day(from, cx)?, only_day(to, cx)?);
            // On a Wednesday, "mon..fri" is this week's, not next Monday's.
            let named = !from.contains(|c: char| c.is_ascii_digit());
            (if last < first && named && last + Duration::days(7) > first { first - Duration::days(7) } else { first }, last)
        }
        None => {
            let one = only_day(text, cx)?;
            (one, one)
        }
    };
    if to < from {
        return Err("plan ends before it starts".into());
    }
    let mut rows = Vec::new();
    let today = cx.now.date();
    if (from..=to).contains(&today) {
        for (planned, id) in cx.plan.carried(today, cx.store) {
            if let Some(t) = cx.store.task(id).filter(|_| planned < from) {
                rows.push(format!("left from {}: {}", day(planned), task_line(cx, t, true)));
            }
        }
    }
    for (d, entries) in cx.plan.days().filter(|(d, _)| (from..=to).contains(d)) {
        for e in entries {
            let Some(t) = cx.store.task(e.task) else { continue };
            rows.push(format!("{}: {}{}", day(d), if is_done(e, t) { "done " } else { "" }, task_line(cx, t, true)));
        }
    }
    if rows.is_empty() {
        return Ok(format!("Nothing planned {}{}\n", day(from), if to > from { format!(" to {}", day(to)) } else { String::new() }));
    }
    Ok(page(rows.len(), offset, "planned tasks", rows.into_iter().skip(offset).take(limit)))
}

/// A day, and an error for a time, which the plan can't keep.
fn only_day(text: &str, cx: &Cx) -> Result<NaiveDate, String> {
    match when(text, cx)? {
        (d, None) => Ok(d),
        _ => Err("plan takes a day, without a time; for a fixed time add an event to the calendar".into()),
    }
}

/// The gaps of `minutes` or more between events, day by day.
pub fn free(cx: &Cx, a: &Args) -> Outcome {
    let from = a.str("from")?.map(|f| when(f, cx)).transpose()?.map_or(cx.now.date(), |(d, _)| d);
    let days = a.count("days", 7, MAX_DAYS as usize)?.max(1);
    let least = a.count("minutes", 30, 24 * 60)?.max(5) as i64;
    let (opens, closes) = match a.str("between")? {
        Some(text) => hours(text)?,
        None => {
            let first = u32::from(cx.settings.calendar_day_start).min(21);
            (Duration::hours(first.into()), Duration::hours(22))
        }
    };
    let found = occurrences(cx.events, from, days, |_| true);
    let mut out = format!(
        "Free for {least} min or more, between {} and {}:\n",
        clock(opens),
        clock(closes)
    );
    for i in 0..days {
        let d = from + Duration::days(i as i64);
        let midnight = d.and_time(NaiveTime::MIN);
        let (mut at, end) = (midnight + opens, midnight + closes);
        if d < cx.now.date() {
            continue;
        }
        if cx.now > at {
            // From the next five minutes on.
            let now = cx.now.with_second(0).and_then(|t| t.with_nanosecond(0)).unwrap_or(cx.now);
            at = now + Duration::minutes(i64::from((5 - now.minute() % 5) % 5));
        }
        let mut gaps = Vec::new();
        let mut gap = |from: NaiveDateTime, to: NaiveDateTime| {
            let long = (to - from).num_minutes();
            if long >= least {
                gaps.push(format!("{}-{} ({})", hm(from.time()), clock(to - midnight), spell(long)));
            }
        };
        let mut all_day = Vec::new();
        for (e, start) in &found {
            let stop = *start + e.duration();
            if stop <= midnight || *start >= midnight + Duration::days(1) {
                continue;
            }
            if e.all_day {
                all_day.push(e.title.as_str());
                continue;
            }
            if e.duration().is_zero() {
                continue; // A mark, which takes no time.
            }
            // In order of their starts, so nothing before `at` is free.
            gap(at, (*start).min(end));
            at = at.max(stop);
        }
        gap(at, end);
        let gaps = if gaps.is_empty() { "nothing".to_owned() } else { gaps.join(", ") };
        out.push_str(&format!("{}: {gaps}", day(d)));
        if !all_day.is_empty() {
            out.push_str(&format!(" \u{b7} all day: {}", all_day.join(", ")));
        }
        if cx.settings.mcp.tasks_read {
            out.push_str(&planned(cx, d));
        }
        out.push('\n');
    }
    if cx.settings.mcp.tasks_read {
        out.push_str(&unread(cx));
    }
    Ok(out)
}

/// A line for an answer that would have shown what is planned.
pub fn unread(cx: &Cx) -> String {
    cx.plan_problem.as_ref().map_or(String::new(), |why| format!("(What is planned isn't shown: {why})\n"))
}

/// What is planned on `d` and still open, which takes some of that time.
fn planned(cx: &Cx, d: NaiveDate) -> String {
    let open: Vec<_> = cx.plan.day(d).iter().filter_map(|e| cx.store.task(e.task).filter(|t| !is_done(e, t))).collect();
    if open.is_empty() {
        return String::new();
    }
    let minutes: i64 = open.iter().filter_map(|t| t.estimate_min).map(i64::from).sum();
    let long = if minutes > 0 { format!(", {} estimated", spell(minutes)) } else { String::new() };
    format!(" \u{b7} {} planned{long}", if open.len() == 1 { "1 task".to_owned() } else { format!("{} tasks", open.len()) })
}

/// "09:00-21:00"; an end of 00:00 or 24:00 is midnight.
fn hours(text: &str) -> Result<(Duration, Duration), String> {
    let wrong = || format!("Couldn't read between \u{201c}{}\u{201d}; use 09:00-21:00", text.trim());
    let read = |t: &str| {
        let t = t.trim();
        if t == "24:00" {
            return Some(Duration::days(1));
        }
        NaiveTime::parse_from_str(t, "%H:%M").ok().map(|t| t - NaiveTime::MIN)
    };
    let (from, to) = text.split_once('-').ok_or_else(wrong)?;
    let (from, mut to) = (read(from).ok_or_else(wrong)?, read(to).ok_or_else(wrong)?);
    if to.is_zero() {
        to = Duration::days(1);
    }
    if to <= from { Err(wrong()) } else { Ok((from, to)) }
}

fn clock(since_midnight: Duration) -> String {
    format!("{:02}:{:02}", since_midnight.num_hours(), since_midnight.num_minutes() % 60)
}

fn spell(minutes: i64) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}
