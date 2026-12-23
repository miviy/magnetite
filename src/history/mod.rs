//! Local version history for notes, tasks and calendar events.
//!
//! Earlier versions live on disk next to the data they belong to:
//!
//! ```text
//! Magnetite/
//!   Tasks/
//!     tasks.json
//!     task-history.jsonl           earlier versions of tasks, one per line
//!   Calendar/
//!     calendar.json
//!     event-history.jsonl          earlier versions of events, one per line
//!   Notes database/
//!     CS 101/
//!       Syllabus.md
//!       .history/
//!         Syllabus/                earlier versions of Syllabus.md
//!           2026-12-01 09-14-02.md
//!           2026-12-01 10-30-07 restored from 2026-12-01 09-14-02.md
//! ```
//!
//! A version is always content that an edit replaced, so the newest state is
//! the note, task or event itself. Notes save about once a second while you type,
//! so most saves keep nothing: [`worth_keeping`] picks the meaningful moments,
//! and [`retained`] thins old versions out as they age.

pub mod diff;
pub mod events;
pub mod log;
pub mod tasks;

use std::time::Duration;

use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike};

/// While you keep editing, keep a version at most this often.
pub const CHECKPOINT_EVERY: Duration = Duration::from_secs(10 * 60);
/// Content left unchanged this long is a resting point worth keeping when an
/// edit replaces it: the state you came back to after a break.
pub const PAUSE: Duration = Duration::from_secs(5 * 60);
/// The same for something picked rather than typed, like a date: each choice
/// is complete once made, so one that stood for a minute was meant.
pub const SETTLED: Duration = Duration::from_secs(60);

/// Should the content an edit replaces become a version?
///
/// * `rested`: it had been left unchanged for at least [`PAUSE`] ([`SETTLED`]
///   for something picked).
/// * `since_checkpoint`: time since this editing session last kept a version
///   (or started saving), for the periodic checkpoint while you write.
///
/// An edit that removes a large part of the text always keeps what was there.
/// Empty content is never kept: there is nothing to lose.
pub fn worth_keeping(replaced: &[u8], new: &[u8], rested: bool, since_checkpoint: Option<Duration>) -> bool {
    if replaced.iter().all(u8::is_ascii_whitespace) {
        return false;
    }
    rested || since_checkpoint.is_some_and(|d| d >= CHECKPOINT_EVERY) || removes_much(replaced, new)
}

/// One save removes or rewrites a sizable part of the text: a paragraph or
/// more, or a quarter of a short text (a line or more, not a word). Measured
/// as the span between the common start and end, which also catches
/// select-all-and-paste and replace-all. Linear and allocation-free.
pub fn removes_much(old: &[u8], new: &[u8]) -> bool {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let room = old.len().min(new.len()) - prefix;
    let suffix = old.iter().rev().zip(new.iter().rev()).take(room).take_while(|(a, b)| a == b).count();
    let replaced = old.len() - prefix - suffix;
    replaced >= 400 || (replaced >= 32 && replaced * 4 >= old.len())
}

/// Which versions to keep as they age, given their times oldest first:
/// everything from the last two days, then the newest version of each hour
/// for a month, of each day for a year, and of each week before that. The
/// oldest version is always kept, as the item's original.
pub fn retained(times: &[NaiveDateTime], now: NaiveDateTime) -> Vec<bool> {
    #[derive(PartialEq)]
    enum Bucket {
        Each(usize),
        Hour(NaiveDate, u32),
        Day(NaiveDate),
        Week(i32, u32),
    }
    let bucket = |i: usize, at: NaiveDateTime| {
        let age = now - at;
        if age < chrono::Duration::days(2) {
            Bucket::Each(i)
        } else if age < chrono::Duration::days(30) {
            Bucket::Hour(at.date(), at.hour())
        } else if age < chrono::Duration::days(365) {
            Bucket::Day(at.date())
        } else {
            let week = at.iso_week();
            Bucket::Week(week.year(), week.week())
        }
    };
    let mut keep = vec![false; times.len()];
    let mut last = None;
    // Newest first: the first version seen in each bucket is its newest.
    for (i, &at) in times.iter().enumerate().rev() {
        let b = bucket(i, at);
        if last.as_ref() != Some(&b) {
            keep[i] = true;
            last = Some(b);
        }
    }
    if let Some(first) = keep.first_mut() {
        *first = true;
    }
    keep
}

/// Day heading for a version list: "Today", "Yesterday", "Monday, November 30"
/// within a week, "November 30" this year, "November 30, 2025" before.
pub fn day_label(day: NaiveDate, today: NaiveDate) -> String {
    match (today - day).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => day.format("%A, %B %-d").to_string(),
        _ if day.year() == today.year() => day.format("%B %-d").to_string(),
        _ => day.format("%B %-d, %Y").to_string(),
    }
}

/// "2:03pm", or "14:03" on a 24-hour clock (Settings > General).
pub fn time_label(at: NaiveDateTime) -> String {
    if crate::widgets::clock_24h() { at.format("%H:%M").to_string() } else { at.format("%-I:%M%P").to_string() }
}

/// "Today, 2:03pm", "Nov 30, 2:03pm", "Nov 30, 2025, 2:03pm".
pub fn when_label(at: NaiveDateTime, today: NaiveDate) -> String {
    let day = match (today - at.date()).num_days() {
        0 => "Today".to_string(),
        1 => "Yesterday".to_string(),
        _ if at.year() == today.year() => at.format("%b %-d").to_string(),
        _ => at.format("%b %-d, %Y").to_string(),
    };
    format!("{day}, {}", time_label(at))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(month: u32, day: u32, h: u32, m: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, month, day).unwrap().and_hms_opt(h, m, 0).unwrap()
    }

    fn at(day: u32, h: u32, m: u32) -> NaiveDateTime {
        on(11, day, h, m)
    }

    #[test]
    fn typing_keeps_nothing_until_a_checkpoint_pause_or_large_removal() {
        let old = b"Mitosis has four phases.";
        let new = b"Mitosis has four phases. Prophase";
        assert!(!worth_keeping(old, new, false, Some(Duration::from_secs(30))));
        assert!(!worth_keeping(old, new, false, None));
        assert!(worth_keeping(old, new, false, Some(CHECKPOINT_EVERY)));
        assert!(worth_keeping(old, new, true, None));
        assert!(!worth_keeping(b"  \n", b"Draft", true, None), "empty content has nothing to keep");
    }

    #[test]
    fn large_removals_and_rewrites_are_detected() {
        let essay = "The cell cycle. ".repeat(40);
        let trimmed = &essay[..essay.len() - 16];
        assert!(!removes_much(essay.as_bytes(), trimmed.as_bytes()), "one sentence of a long note");
        assert!(removes_much(essay.as_bytes(), b""), "everything deleted");
        assert!(removes_much(essay.as_bytes(), "x".repeat(essay.len()).as_bytes()), "pasted over");
        assert!(removes_much(b"Short note about the reading for Friday", b"Short"));
        assert!(!removes_much(b"abc", b"abcdef"), "typing only adds");
        assert!(!removes_much(b"Read chapter four, then the summary", b"Read chapter 4, then the summary"));
        let replace_all = essay.replace("cell", "CELL");
        assert!(removes_much(essay.as_bytes(), replace_all.as_bytes()), "edits spread over the note");
    }

    #[test]
    fn old_versions_are_thinned_by_age_and_the_original_survives() {
        let now = at(30, 12, 0);
        let times = [
            on(9, 1, 8, 0),  // the original: always kept
            on(9, 1, 9, 0),  // over a month old, not the newest of its day: dropped
            on(9, 1, 18, 0), // newest of Sep 1
            at(10, 9, 5),    // under a month old, not the newest of its hour: dropped
            at(10, 9, 40),   // newest of that hour
            at(29, 15, 0),   // under two days old: all kept
            at(29, 15, 5),
        ];
        assert_eq!(retained(&times, now), [true, false, true, false, true, true, true]);

        let year_later = now.checked_add_months(chrono::Months::new(14)).unwrap();
        let old = [at(2, 9, 0), at(3, 9, 0), at(4, 9, 0)]; // Mon..Wed of one ISO week
        assert_eq!(retained(&old, year_later), [true, false, true], "weekly, plus the original");
        assert_eq!(retained(&[], now), Vec::<bool>::new());
    }

    #[test]
    fn labels_read_naturally() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        assert_eq!(day_label(today, today), "Today");
        assert_eq!(day_label(today.pred_opt().unwrap(), today), "Yesterday");
        assert_eq!(day_label(NaiveDate::from_ymd_opt(2026, 11, 27).unwrap(), today), "Friday, November 27");
        assert_eq!(day_label(NaiveDate::from_ymd_opt(2026, 3, 2).unwrap(), today), "March 2");
        assert_eq!(day_label(NaiveDate::from_ymd_opt(2025, 3, 2).unwrap(), today), "March 2, 2025");
        assert_eq!(time_label(at(30, 14, 3)), "2:03pm");
        assert_eq!(when_label(at(30, 9, 5), today), "Yesterday, 9:05am");
    }
}
