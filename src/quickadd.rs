//! Natural-language quick add.
//!
//! Type a whole task on one line, e.g.
//! `Essay draft fri 5pm !high #english every week remind 1h`, and the parser
//! pulls out the due date, time, priority, tags, list, repetition, reminder,
//! start date and estimate. Whatever is left becomes the title.
//!
//! Parsing is a single left-to-right pass over whitespace-separated tokens
//! with a little look-ahead. It is cheap and only re-runs when the text
//! changes. Words that are not recognised stay in the title, and text inside
//! "double quotes" is always kept literally.
//!
//! Documented rules (see the tests for exhaustive examples):
//! * A weekday name means its next occurrence, today included ("fri" typed on
//!   a Friday is today). `next <weekday>` is that weekday in the *following
//!   calendar week* (respecting the week-start setting): on a Friday with
//!   Monday-start weeks, "next mon" is in 3 days and "next fri" in 7.
//! * A bare hour is only a time after "at" or "@": 1–7 → pm, 8–11 → am,
//!   12 → noon, 0 and 13–23 are 24-hour. The same rule applies to `h:mm`
//!   written without am/pm and without a leading zero ("5:30" → 17:30,
//!   "9:30" → 9:30, "07:30" → 7:30, "17:00" → 17:00).
//!   Words around it settle am or pm: "tonight at 8" and "dinner at 8" are
//!   20:00, "at 6 in the morning" is 6:00. "11:59" alone is 23:59. Right after
//!   a day a bare hour is enough ("fri 5").
//! * "midnight" and "eod" are 23:59, so the task stays on the intended day.
//! * A time without a date is today if it is still ahead, otherwise tomorrow.
//!   A repeating task without a date starts at its first occurrence that is
//!   not already over.
//! * The first date, time, list, start, reminder and repeat rule win; later
//!   duplicates stay in the title so nothing is silently lost. A date after
//!   "due" or "by" beats an earlier one without ("friday quiz notes due mon").
//! * A weekday next to a full date belongs to it ("fri nov 27", "11/27 (fri)").
//! * When a word is more likely part of the title it stays there: "last
//!   friday", "after friday", "about friday's test", "daily planner", "morning
//!   run", "1/2 of the book", "look at 3 colleges". A missed detail is easier
//!   to spot and fix than a wrong one.
//! * [`Parsed::sources`] records the words behind each detail, so the bar can
//!   highlight them and put them back in the title ([`keep_words`]).
//! * Ambiguous short words: "tom" / "tod" only match in lower case ("Tom" is a
//!   name), and weekday abbreviations written in ALL CAPS ("SAT") are treated
//!   as acronyms. "sun" / "sat" are dates only after a connector ("on sat"),
//!   at the end, or before other syntax ("sat 5pm"), never after an article
//!   ("the sun") or before an ordinary word ("sun cream", "Sat with Gran").
//! * "the 15th" is the next 15th (today included); "end of month" / "eom"
//!   is the last day of this month.
//! * `@name` picks a list (case-insensitive, `_`/`-` = space, exact name or
//!   unique prefix, `@folder/list` to disambiguate, `@"Two words"` for
//!   spaces). `@` followed by a digit is a time ("@5pm"); a lone `@` before
//!   a time works like "at".

use std::ops::Range;
use std::sync::Arc;

use chrono::{Datelike, Days, Months, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Timelike, Weekday};
use eframe::egui::{self, Align, Key, Layout, RichText};

use crate::model::{clean_tag, tag_eq, Id, Priority, RecurUnit, Recurrence, Status, Task, TaskPlace, TaskStore};
use crate::state::{AppState, Selection, Smart};
use crate::textbox;
use crate::theme;
use crate::widgets;
use draft::Chips;

pub mod draft;

/// Result of parsing one quick-add line.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Parsed {
    pub title: String,
    pub due: Option<NaiveDate>,
    pub due_time: Option<NaiveTime>,
    pub start: Option<NaiveDate>,
    /// Absolute reminder moment.
    pub reminder: Option<NaiveDateTime>,
    /// Only the reminder's day was typed; its 9:00 is a stand-in.
    pub reminder_any_time: bool,
    /// Reminder offset before the due moment ("remind 10m").
    pub reminder_offset_min: Option<u32>,
    pub priority: Option<Priority>,
    pub important: bool,
    pub tags: Vec<String>,
    /// Raw list name as typed after `@` (resolved by [`apply`]).
    pub list: Option<String>,
    pub recurrence: Option<Recurrence>,
    pub estimate_min: Option<u32>,
    /// Day of the month a monthly rule names ("every 15th").
    pub month_day: Option<u32>,
    /// Which words (byte ranges of the line) each detail came from.
    pub sources: Vec<(Detail, Range<usize>)>,
}

/// A detail [`parse`] can find in a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    Due,
    Time,
    Start,
    Reminder,
    Priority,
    Important,
    /// Index into [`Parsed::tags`].
    Tag(usize),
    List,
    Repeat,
    Estimate,
}

/// Longest quick-add line accepted (keeps parsing and layout bounded).
const MAX_INPUT_CHARS: usize = 1000;
/// Upper bound for durations / offsets (one leap year).
const MAX_MINUTES: u32 = 366 * 24 * 60;
/// Bit mask (bit 0 = Monday) for Monday–Friday.
const WEEKDAYS_MASK: u8 = 0b001_1111;
/// Bit mask for Saturday + Sunday.
const WEEKEND_MASK: u8 = 0b110_0000;

/// Stable id of the quick-add text field.
const QUICK_ADD_ID: &str = "tempo.quick_add";

const HINT: &str = "Add a task…";

// ===========================================================================
// Tokenizer
// ===========================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Ordinary word; may be parsed.
    Word,
    /// Text inside "double quotes"; never parsed.
    Literal,
    /// `@"List name"`.
    List,
    /// Brackets around words: "(due friday)".
    Open,
    Close,
}

#[derive(Debug)]
struct Tok<'a> {
    /// Original text (inner text for literals / quoted lists).
    raw: &'a str,
    /// The whole token as typed (including quotes / `@`).
    full: &'a str,
    /// Lower-cased with trailing sentence punctuation removed (only meaningful for words).
    low: String,
    kind: Kind,
    used: bool,
    /// Byte offset of `full` in the line.
    at: usize,
}

impl<'a> Tok<'a> {
    fn new(raw: &'a str, full: &'a str, kind: Kind, at: usize) -> Self {
        let mut low = if kind == Kind::Word { norm(raw) } else { String::new() };
        if let Some(word) = respell(&low) {
            low = word.to_string();
        }
        Tok { raw, full, low, kind, used: false, at }
    }
}

/// Common misspellings and texting forms of the words that set a date. Only
/// forms that aren't words of their own are listed.
fn respell(low: &str) -> Option<&'static str> {
    Some(match low {
        "tomorow" | "tommorow" | "tommorrow" | "tomorrrow" | "tomorro" | "tomoro" | "tomarrow" | "tomorrw" | "2morrow"
        | "2moro" | "tmw" | "tmmrw" | "tmrow" => "tomorrow",
        "2day" | "tdy" => "today",
        "tonite" | "2nite" | "2night" => "tonight",
        "munday" | "modnay" => "monday",
        "teusday" | "tuseday" | "tuesdya" | "tusday" => "tuesday",
        "wensday" | "wendsday" | "wednsday" | "wendesday" | "wedensday" | "wednesay" | "weds" => "wednesday",
        "thrusday" | "thurday" | "thursay" | "thirsday" | "thusday" => "thursday",
        "firday" | "frday" | "friady" | "fridya" => "friday",
        "saterday" | "satuday" | "saturaday" | "satruday" => "saturday",
        "sundya" | "sunady" => "sunday",
        "janurary" | "januray" => "january",
        "febuary" | "feburary" => "february",
        "septemeber" | "setpember" => "september",
        "novemeber" | "novmber" => "november",
        "decemeber" | "decmber" => "december",
        _ => return None,
    })
}

/// Lower-case and drop trailing sentence punctuation for matching.
fn norm(raw: &str) -> String {
    let word = raw.trim_end_matches(TRAILING_PUNCT);
    // Punctuation-only tokens include the priority markers !, !! and !!!.
    if word.is_empty() { raw.to_lowercase() } else { word.to_lowercase() }
}

fn tokenize(input: &str) -> Vec<Tok<'_>> {
    let mut out = Vec::new();
    let mut rest = input;
    // Where the bracket being read closes.
    let mut close: Option<usize> = None;
    loop {
        rest = rest.trim_start();
        let at = input.len() - rest.len();
        if rest.is_empty() {
            break;
        }
        close = close.filter(|c| *c >= at);
        if close == Some(at) {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            out.push(Tok::new(&rest[..end], &rest[..end], Kind::Close, at));
            rest = &rest[end..];
            continue;
        }
        if close.is_none() {
            if let Some(len) = bracketed(rest) {
                out.push(Tok::new(&rest[..1], &rest[..1], Kind::Open, at));
                close = Some(at + 1 + len);
                rest = &rest[1..];
                continue;
            }
        }
        // A quote at the start of a token opens a literal if it is closed.
        if let Some(after) = rest.strip_prefix('"') {
            if let Some(end) = after.find('"') {
                // `"` is one byte, so `end + 2` is a char boundary.
                out.push(Tok::new(&after[..end], &rest[..end + 2], Kind::Literal, at));
                rest = &after[end + 1..];
                continue;
            }
        }
        if let Some(after) = rest.strip_prefix("@\"") {
            if let Some(end) = after.find('"') {
                out.push(Tok::new(&after[..end], &rest[..end + 3], Kind::List, at));
                rest = &after[end + 1..];
                continue;
            }
        }
        let mut end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        if let Some(c) = close {
            end = end.min(c - at);
        }
        out.push(Tok::new(&rest[..end], &rest[..end], Kind::Word, at));
        rest = &rest[end..];
    }
    out
}

/// Length of the text inside a bracket that opens `rest` and closes at the
/// end of a word: "(due friday)", but not "()", "(555)1234" or "f(x)".
fn bracketed(rest: &str) -> Option<usize> {
    let inner = rest.strip_prefix('(')?;
    let len = inner.find(')')?;
    let (text, after) = (&inner[..len], &inner[len + 1..]);
    let tight = !text.is_empty() && !text.starts_with(char::is_whitespace) && !text.ends_with(char::is_whitespace);
    let ends = after.split(char::is_whitespace).next().is_some_and(|t| t.chars().all(|c| TRAILING_PUNCT.contains(&c)));
    (tight && ends).then_some(len)
}

// ===========================================================================
// Small pure helpers
// ===========================================================================

fn hm(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).unwrap_or_default()
}

fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Plain unsigned integer (ASCII digits only, no sign).
fn num(s: &str) -> Option<u32> {
    if s.len() > 9 || !all_digits(s) {
        return None;
    }
    s.parse().ok()
}

/// `12`, `1.5` (no sign, no exponent).
fn decimal(s: &str) -> Option<f64> {
    if s.is_empty() || s.len() > 12 {
        return None;
    }
    let (int, frac) = match s.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (s, None),
    };
    if !all_digits(int) || frac.is_some_and(|f| !all_digits(f)) {
        return None;
    }
    s.parse().ok()
}

/// Day of month with optional ordinal suffix: `5`, `5th`, `21st`.
fn day_num(s: &str) -> Option<u32> {
    let digits = ["st", "nd", "rd", "th"].iter().find_map(|suf| s.strip_suffix(suf)).unwrap_or(s);
    if digits.len() > 2 {
        return None;
    }
    num(digits).filter(|d| (1..=31).contains(d))
}

/// Four-digit year in a sane range.
fn year_num(s: &str) -> Option<i32> {
    if s.len() != 4 {
        return None;
    }
    num(s).map(|y| y as i32).filter(|y| (1970..=2200).contains(y))
}

/// Weekday name; the flag tells whether it was an abbreviation.
pub(crate) fn weekday_from(s: &str) -> Option<(Weekday, bool)> {
    use Weekday::*;
    Some(match s {
        "monday" => (Mon, false),
        "mon" => (Mon, true),
        "tuesday" => (Tue, false),
        "tue" | "tues" => (Tue, true),
        "wednesday" => (Wed, false),
        "wed" => (Wed, true),
        "thursday" => (Thu, false),
        "thu" | "thur" | "thurs" => (Thu, true),
        "friday" => (Fri, false),
        "fri" => (Fri, true),
        "saturday" => (Sat, false),
        "sat" => (Sat, true),
        "sunday" => (Sun, false),
        "sun" => (Sun, true),
        _ => return None,
    })
}

fn weekday_plural(s: &str) -> Option<Weekday> {
    use Weekday::*;
    Some(match s {
        "mondays" => Mon,
        "tuesdays" => Tue,
        "wednesdays" => Wed,
        "thursdays" => Thu,
        "fridays" => Fri,
        "saturdays" => Sat,
        "sundays" => Sun,
        _ => return None,
    })
}

fn wd_bit(wd: Weekday) -> u8 {
    1 << wd.num_days_from_monday()
}

/// Mask for one token naming weekdays: `mon`, `mondays`, `mon/wed/fri`, `mon,wed`.
fn weekday_token_mask(s: &str) -> Option<u8> {
    if s.is_empty() {
        return None;
    }
    let mut mask = 0u8;
    for part in s.split([',', '/']).filter(|p| !p.is_empty()) {
        let wd = weekday_from(part).map(|(w, _)| w).or_else(|| weekday_plural(part))?;
        mask |= wd_bit(wd);
    }
    (mask != 0).then_some(mask)
}

fn month_from(s: &str) -> Option<u32> {
    Some(match s {
        "jan" | "january" => 1,
        "feb" | "february" => 2,
        "mar" | "march" => 3,
        "apr" | "april" => 4,
        "may" => 5,
        "jun" | "june" => 6,
        "jul" | "july" => 7,
        "aug" | "august" => 8,
        "sep" | "sept" | "september" => 9,
        "oct" | "october" => 10,
        "nov" | "november" => 11,
        "dec" | "december" => 12,
        _ => return None,
    })
}

/// Minutes per duration unit (reminder offsets, estimates).
fn unit_minutes(s: &str) -> Option<u32> {
    Some(match s {
        "m" | "min" | "mins" | "minute" | "minutes" => 1,
        "h" | "hr" | "hrs" | "hour" | "hours" => 60,
        "d" | "day" | "days" => 1440,
        "w" | "wk" | "wks" | "week" | "weeks" => 10080,
        _ => return None,
    })
}

/// Units accepted after "in N ...".
#[derive(Clone, Copy)]
enum Span {
    Minutes(u32),
    Days(u32),
    Months(u32),
}

fn span_unit(s: &str) -> Option<Span> {
    Some(match s {
        "m" | "min" | "mins" | "minute" | "minutes" => Span::Minutes(1),
        "h" | "hr" | "hrs" | "hour" | "hours" => Span::Minutes(60),
        "d" | "day" | "days" => Span::Days(1),
        "w" | "wk" | "wks" | "week" | "weeks" => Span::Days(7),
        "mo" | "mos" | "month" | "months" => Span::Months(1),
        "y" | "yr" | "yrs" | "year" | "years" => Span::Months(12),
        _ => return None,
    })
}

/// Compact duration such as `30m`, `1h`, `1.5h`, `90min`, `1h30m`, `1h30`,
/// `2d`. With `bare_minutes`, a plain number means minutes (`~45`).
fn parse_duration(s: &str, bare_minutes: bool) -> Option<u32> {
    let mut rest = s;
    let mut total = 0.0f64;
    let mut prev: Option<u32> = None;
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let n_len = rest.bytes().take_while(|b| b.is_ascii_digit() || *b == b'.').count();
        if n_len == 0 {
            return None;
        }
        let v = decimal(&rest[..n_len])?;
        rest = &rest[n_len..];
        let u_len = rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
        let unit = &rest[..u_len];
        rest = &rest[u_len..];
        let mult = if unit.is_empty() {
            if !rest.is_empty() {
                return None;
            }
            match prev {
                Some(60) => 1, // "1h30"
                Some(_) => return None,
                None if bare_minutes => 1,
                None => return None,
            }
        } else {
            unit_minutes(unit)?
        };
        // Units must get smaller: "1h30m" yes, "30m1h" no.
        if prev.is_some_and(|p| mult >= p) {
            return None;
        }
        total += v * f64::from(mult);
        prev = Some(mult);
    }
    let m = total.round();
    if !(1.0..=f64::from(MAX_MINUTES)).contains(&m) {
        return None;
    }
    Some(m as u32)
}

fn meridiem(s: &str) -> Option<bool> {
    match s {
        "am" | "a.m" | "a.m." => Some(false),
        "pm" | "p.m" | "p.m." => Some(true),
        _ => None,
    }
}

fn split_meridiem(s: &str) -> Option<(&str, bool)> {
    for (suf, pm) in [("a.m.", false), ("p.m.", true), ("a.m", false), ("p.m", true), ("am", false), ("pm", true)] {
        if let Some(body) = s.strip_suffix(suf) {
            if !body.is_empty() {
                return Some((body, pm));
            }
        }
    }
    None
}

/// Hour heuristic for times written without am/pm.
fn bare_hour(h: u32) -> u32 {
    match h {
        1..=7 => h + 12,
        _ => h,
    }
}

/// A clock time as typed.
#[derive(Clone, Copy, Debug)]
struct Clock {
    time: NaiveTime,
    /// Tokens used.
    len: usize,
    /// Written without am/pm, so the hour is a guess other words may correct.
    guess: bool,
}

/// "1130" after "at": 10:15 to 12:59 on a quarter hour or :59, or with a
/// leading zero. Anything else is more likely a year, a room or a price.
fn joined_time(s: &str) -> Option<NaiveTime> {
    let (h, m) = (num(s.get(..2)?)?, num(s.get(2..)?)?);
    let usual = s.starts_with('0') && m % 5 == 0 || (10..=12).contains(&h) && matches!(m, 15 | 30 | 45 | 59);
    (s.len() == 4 && usual).then(|| NaiveTime::from_hms_opt(h, m, 0)).flatten()
}

/// Parse a clock time from token `a` (and optionally an "am"/"pm" token `b`).
/// Plain hours ("5") are only accepted when `bare` (after "at" / "@").
fn parse_time(a: &str, b: &str, bare: bool) -> Option<Clock> {
    // "1159pm", "530pm"
    if let Some((digits, _)) = split_meridiem(a).filter(|(d, _)| all_digits(d) && matches!(d.len(), 3 | 4)) {
        let (h, rest) = a.split_at(digits.len() - 2);
        return parse_time(&format!("{h}:{rest}"), "", false);
    }
    if let Some(time) = joined_time(a).filter(|_| bare && meridiem(b).is_none()) {
        return Some(Clock { time, len: 1, guess: !a.starts_with('0') });
    }
    let (body, mer, used) = if let Some((body, pm)) = split_meridiem(a) {
        (body, Some(pm), 1)
    } else if let Some(pm) = meridiem(b) {
        (a, Some(pm), 2)
    } else {
        (a, None, 1)
    };
    let (h_str, m_str) = match body.split_once(':') {
        Some((h, m)) => (h, Some(m)),
        // "5.30pm" is fine, but a bare "5.30" is more likely a price.
        None if mer.is_some() => match body.split_once('.') {
            Some((h, m)) => (h, Some(m)),
            None => (body, None),
        },
        None => (body, None),
    };
    if h_str.len() > 2 || !all_digits(h_str) {
        return None;
    }
    let h: u32 = h_str.parse().ok()?;
    let min: u32 = match m_str {
        Some(m) if m.len() == 2 && all_digits(m) => m.parse().ok()?,
        Some(_) => return None,
        None => 0,
    };
    if min > 59 {
        return None;
    }
    let mut guess = false;
    let hour = match mer {
        Some(pm) => {
            if !(1..=12).contains(&h) {
                return None;
            }
            match (h, pm) {
                (12, false) => 0,
                (12, true) => 12,
                (h, true) => h + 12,
                (h, false) => h,
            }
        }
        None => {
            if m_str.is_none() && !bare {
                return None;
            }
            if h > 23 {
                return None;
            }
            let leading_zero = h_str.len() == 2 && h_str.starts_with('0');
            if leading_zero || h == 0 || h >= 13 {
                h
            } else {
                guess = true;
                bare_hour(h)
            }
        }
    };
    NaiveTime::from_hms_opt(hour, min, 0).map(|time| Clock { time, len: used, guess })
}

/// Part of the day: "friday morning", "tonight", "every evening".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Morning,
    Afternoon,
    Evening,
    Night,
}

impl Part {
    fn from_word(s: &str) -> Option<Part> {
        Some(match s {
            "morning" => Part::Morning,
            "afternoon" => Part::Afternoon,
            "evening" => Part::Evening,
            "night" => Part::Night,
            _ => return None,
        })
    }

    /// The time when none is given.
    fn time(self) -> NaiveTime {
        match self {
            Part::Morning => hm(9, 0),
            Part::Afternoon => hm(14, 0),
            Part::Evening => hm(18, 0),
            Part::Night => hm(20, 0),
        }
    }

    /// How long after [`Part::time`] it lasts, in minutes.
    fn lasts(self) -> u32 {
        match self {
            Part::Morning => 3 * 60,
            Part::Afternoon | Part::Night => 4 * 60,
            Part::Evening => 6 * 60,
        }
    }

    /// [`Part::settle`] on the night of `d`, given the moment it was typed:
    /// "tonight at 2" at 1 am is an hour from now.
    fn settle_on(self, d: NaiveDate, t: NaiveTime, now: Option<NaiveDateTime>) -> (NaiveDate, NaiveTime) {
        let (t, late) = self.settle(t);
        let ahead = now.is_some_and(|now| d == now.date() && now.hour() < 5 && t > now.time());
        (add_days(d, u64::from(late && !ahead)), t)
    }

    /// Settle am or pm for a time written without either ("tonight at 8").
    /// The flag is set when it falls after midnight, on the next day.
    fn settle(self, t: NaiveTime) -> (NaiveTime, bool) {
        let (h, m) = (t.hour() % 12, t.minute());
        match (self, h) {
            (Part::Morning, 1..) => (hm(h, m), false),
            (Part::Night, 0) if m == 0 => (hm(23, 59), false),
            (Part::Night, 0..=4) => (hm(h, m), true),
            (Part::Evening | Part::Night, 5..) => (hm(h + 12, m), false),
            _ => (t, false),
        }
    }
}

/// Words in a title that say which half of the day a time is in. They only
/// settle a time written without am/pm.
fn part_hint(low: &str) -> Option<Part> {
    Some(match low {
        "breakfast" | "wake" | "wakeup" | "sunrise" => Part::Morning,
        "dinner" | "supper" | "movie" | "movies" | "concert" | "prom" | "party" | "bed" | "bedtime" | "sleep" | "sunset"
        | "night" => Part::Evening,
        _ => return None,
    })
}

/// A time range: "4-5pm", "3:30-5", "11-1pm". One end needs am/pm or a
/// colon, so "pages 10-12" isn't one. Returns the start and the length.
fn parse_range(a: &str, b: &str) -> Option<(Clock, u32)> {
    let marked = |s: &str| split_meridiem(s).is_some() || s.contains(':');
    if !marked(a) && !marked(b) {
        return None;
    }
    let half = |s: &str| split_meridiem(s).map(|(_, pm)| pm);
    let read = |s: &str, half: Option<bool>| parse_time(s, half.map_or("", |pm| if pm { "pm" } else { "am" }), true);
    let end = read(b, half(b).or(half(a)))?;
    let mut start = read(a, half(a).or(half(b)))?;
    if start.time >= end.time && half(a).is_none() && half(b) == Some(true) {
        start = read(a, Some(false))?; // "11-1pm"
    }
    let len = match (end.time - start.time).num_minutes() {
        n @ 1.. => n,
        n if end.guess && n > -720 => n + 720,                      // "5:30-9"
        n if half(a).is_some() && half(b).is_some() => n + 1440, // "10pm-2am"
        _ => return None,
    };
    (1..1440).contains(&len).then_some((start, len as u32))
}

fn has_dash(s: &str) -> Option<(&str, &str)> {
    s.split_once(['-', '\u{2013}', '\u{2014}'])
}

/// "1", "2.5", "a", "two".
fn amount(s: &str) -> Option<f64> {
    const WORDS: [&str; 12] =
        ["one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve"];
    match s {
        "a" | "an" => Some(1.0),
        _ => decimal(s).or_else(|| WORDS.iter().position(|w| *w == s).map(|i| (i + 1) as f64)),
    }
}

/// "daily", "weekly": a rule at the end of a phrase, but an ordinary
/// adjective before a noun ("daily planner", "weekly quiz").
pub fn is_frequency(s: &str) -> bool {
    matches!(s, "daily" | "weekly" | "monthly" | "yearly" | "annually" | "biweekly" | "fortnightly")
}

/// "noon" and other names for one moment.
fn named_time(s: &str) -> Option<NaiveTime> {
    Some(match s {
        "noon" | "midday" => hm(12, 0),
        // Kept on the day it belongs to.
        "midnight" | "eod" => hm(23, 59),
        _ => return None,
    })
}

/// "1/2", "3/4": usually a part of something rather than a day.
fn is_fraction(s: &str) -> bool {
    let Some((a, b)) = s.split_once('/') else { return false };
    matches!((num(a), num(b)), (Some(a), Some(b)) if a < b && matches!(b, 2..=6 | 8 | 10 | 12))
}

fn is_day_word(s: &str) -> bool {
    matches!(s, "today" | "tomorrow" | "tmr" | "tmrw" | "tonight") || weekday_from(s).is_some()
}

/// `2026-12-01`.
fn parse_iso(s: &str) -> Option<NaiveDate> {
    let mut it = s.split('-');
    let (y, m, d) = (it.next()?, it.next()?, it.next()?);
    if it.next().is_some() || m.len() > 2 || d.len() > 2 {
        return None;
    }
    NaiveDate::from_ymd_opt(year_num(y)?, num(m)?, num(d)?)
}

/// US style `m/d`, `m/d/yy`, `m/d/yyyy`, plus `yyyy/m/d`.
fn parse_slash(s: &str, today: NaiveDate) -> Option<NaiveDate> {
    let mut parts = s.split('/');
    let a = parts.next()?;
    let b = parts.next()?;
    let c = parts.next();
    if parts.next().is_some() || !all_digits(a) || !all_digits(b) || c.is_some_and(|c| !all_digits(c)) {
        return None;
    }
    if a.len() == 4 {
        let c = c?;
        if b.len() > 2 || c.len() > 2 {
            return None;
        }
        return NaiveDate::from_ymd_opt(year_num(a)?, num(b)?, num(c)?);
    }
    if a.len() > 2 || b.len() > 2 {
        return None;
    }
    let (m, d) = (num(a)?, num(b)?);
    match c {
        Some(y) => {
            let y = match y.len() {
                2 => 2000 + num(y)? as i32,
                4 => year_num(y)?,
                _ => return None,
            };
            NaiveDate::from_ymd_opt(y, m, d)
        }
        None => month_day(today, m, d),
    }
}

/// Month/day without a year: this year, or the next year where the date
/// exists and is not in the past (Feb 29 finds the next leap year).
fn month_day(today: NaiveDate, m: u32, d: u32) -> Option<NaiveDate> {
    (0..=8).find_map(|k| NaiveDate::from_ymd_opt(today.year() + k, m, d).filter(|x| *x >= today))
}

fn add_days(d: NaiveDate, n: u64) -> NaiveDate {
    d.checked_add_days(Days::new(n)).unwrap_or(d)
}

/// Next occurrence of `wd`, today included.
fn upcoming(today: NaiveDate, wd: Weekday) -> NaiveDate {
    let diff = (7 + wd.num_days_from_monday() - today.weekday().num_days_from_monday()) % 7;
    add_days(today, u64::from(diff))
}

fn days_into_week(wd: Weekday, monday: bool) -> u32 {
    if monday {
        wd.num_days_from_monday()
    } else {
        wd.num_days_from_sunday()
    }
}

fn start_of_week(d: NaiveDate, monday: bool) -> NaiveDate {
    d.checked_sub_days(Days::new(u64::from(days_into_week(d.weekday(), monday)))).unwrap_or(d)
}

/// `next <weekday>`: that weekday in the following calendar week.
fn next_week_day(today: NaiveDate, wd: Weekday, monday: bool) -> NaiveDate {
    add_days(start_of_week(today, monday), 7 + u64::from(days_into_week(wd, monday)))
}

/// "weekend": the coming Saturday (today if it is the weekend already).
fn weekend(today: NaiveDate) -> NaiveDate {
    if today.weekday() == Weekday::Sun {
        today
    } else {
        upcoming(today, Weekday::Sat)
    }
}

/// Last day of `d`'s month.
fn end_of_month(d: NaiveDate) -> Option<NaiveDate> {
    d.with_day(1)?.checked_add_months(Months::new(1))?.pred_opt()
}

/// "the 15th": the next date with that day of the month, today included
/// (months without that day, e.g. the 31st in November, are skipped).
fn next_day_of_month(today: NaiveDate, day: u32) -> Option<NaiveDate> {
    let first = today.with_day(1)?;
    (0..=12u32).find_map(|k| {
        let m = first.checked_add_months(Months::new(k))?;
        NaiveDate::from_ymd_opt(m.year(), m.month(), day).filter(|x| *x >= today)
    })
}

/// `5th`, `21st`: a day number written with an ordinal suffix.
fn has_ordinal_suffix(s: &str) -> bool {
    s.len() > 2 && ["st", "nd", "rd", "th"].iter().any(|suf| s.ends_with(suf))
}

/// Friday, or Sunday once the weekend has started.
fn end_of_week(today: NaiveDate) -> NaiveDate {
    if matches!(today.weekday(), Weekday::Sat | Weekday::Sun) {
        upcoming(today, Weekday::Sun)
    } else {
        upcoming(today, Weekday::Fri)
    }
}

fn next_weekend(today: NaiveDate) -> NaiveDate {
    if today.weekday() == Weekday::Sun {
        add_days(today, 6)
    } else {
        add_days(upcoming(today, Weekday::Sat), 7)
    }
}

fn priority_token(s: &str) -> Option<Priority> {
    Some(match s {
        "!1" | "p1" | "!high" | "!hi" | "!h" | "!!!" => Priority::High,
        "!2" | "p2" | "!med" | "!medium" | "!mid" | "!m" | "!!" => Priority::Medium,
        "!3" | "p3" | "!low" | "!lo" | "!l" | "!" => Priority::Low,
        "!4" | "p4" | "!none" => Priority::None,
        _ => return None,
    })
}

fn is_important_token(s: &str) -> bool {
    matches!(s, "*" | "\u{2605}" | "!important" | "!imp" | "!star")
}

const TRAILING_PUNCT: [char; 6] = [',', ';', '.', ':', '!', '?'];

/// `#tag` body: letters, digits, `-`, `_`, `/`; at least one letter.
fn tag_body(raw: &str) -> Option<&str> {
    let body = raw.strip_prefix('#')?.trim_end_matches(TRAILING_PUNCT).trim_end_matches('/');
    let valid = body.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '/'));
    (valid && body.chars().any(char::is_alphabetic)).then_some(body)
}

/// `@list` body (an `@` followed by a digit is a time, not a list).
fn list_body(raw: &str) -> Option<&str> {
    let body = raw.strip_prefix('@')?;
    if body.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let body = body.trim_end_matches(TRAILING_PUNCT);
    let valid = !body.contains(['@', '#', '"']) && body.chars().any(char::is_alphanumeric);
    valid.then_some(body)
}

fn is_separator(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| matches!(c, '-' | '\u{2013}' | '\u{2014}' | ',' | ';' | ':' | '|' | '/' | '\u{b7}' | '\u{2022}'))
}

// ===========================================================================
// Parser
// ===========================================================================

#[derive(Clone, Copy, Debug)]
enum When {
    Date(NaiveDate),
    Time(Clock),
    DateTime(NaiveDate, NaiveTime),
    /// Today, 20:00 unless a time is given.
    Tonight,
}

#[derive(Clone, Copy, Debug)]
enum Rem {
    /// Minutes before the due moment.
    Offset(u32),
    /// "remind me the day before": nothing without a due date.
    DayBefore,
    /// Fixed moment ("remind in 10m").
    At(NaiveDateTime),
    /// Date and/or time, resolved against the due date at the end.
    Parts(Option<NaiveDate>, Option<NaiveTime>),
    /// "remind me the night before": 20:00 the day before it's due.
    NightBefore,
    /// "remind me to …": on the due date, unless a due time already alerts.
    OnDue,
}

enum Sym {
    Tag(String),
    List(String),
    Time(Clock),
    Estimate(u32, usize),
    Priority(Priority),
    Important,
}

/// Who a line is from, which settles what a time or a word can mean.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    /// The add-task box: a time that has passed today moves to later on.
    Task,
    /// A program, which means the time it gives.
    Program,
    /// The calendar: `now` is the midnight that begins the slot's day, not
    /// the time, and entries have no priority.
    Calendar,
}

struct Parser<'a> {
    toks: Vec<Tok<'a>>,
    now: NaiveDateTime,
    today: NaiveDate,
    monday: bool,
    out: Parsed,
    /// "tonight", "friday morning", "every evening": the time unless one is
    /// typed, and whether a typed "8" is morning or evening.
    part: Option<Part>,
    /// The due time was written without am/pm.
    guess: bool,
    /// The due date is a plain weekday, so it may move on a week.
    plain_weekday: bool,
    /// The first day of a list kept in the title ("gym tue thu"), for a time
    /// typed with it.
    title_day: Option<NaiveDate>,
    source: Source,
    /// Minutes from the due time to its end, for a range or a part of the day.
    /// The end also says which half of the day it's in.
    ranged: Option<u32>,
    /// The day kept in the title can be read two ways ("monday after next").
    vague_day: bool,
    /// Token right after a day ("fri 5", "friday night").
    after_day: Option<usize>,
    rem: Option<Rem>,
    /// Tokens of a recognized duplicate phrase: they stay in the title, and
    /// no part of them is parsed on its own.
    skip: usize,
}

/// Parse a quick-add line. `now` anchors relative dates; the week-start
/// setting affects "next week" and "next <weekday>".
pub fn parse(input: &str, now: NaiveDateTime, week_starts_monday: bool) -> Parsed {
    parse_line(input, now, week_starts_monday, Source::Task)
}

/// [`parse`] for text from a program: "today 9:00" is 9:00 even when that has
/// passed, and "fri 11:59" is before noon.
pub fn parse_exact(input: &str, now: NaiveDateTime, week_starts_monday: bool) -> Parsed {
    parse_line(input, now, week_starts_monday, Source::Program)
}

/// The day, and maybe the time, that `text` says and nothing else. A line in
/// the add-task box always keeps a title, so one is lent to it here.
pub(crate) fn day_only(text: &str, now: NaiveDateTime, week_starts_monday: bool) -> Option<(NaiveDate, Option<NaiveTime>)> {
    let p = parse(&format!("x {text}"), now, week_starts_monday);
    let more = p.sources.iter().any(|(detail, _)| !matches!(detail, Detail::Due | Detail::Time));
    if text.trim().is_empty() || p.title != "x" || more {
        return None;
    }
    Some((p.due?, p.due_time))
}

/// [`parse`] for a calendar entry typed into the slot on `day`.
pub fn parse_entry(input: &str, day: NaiveDate, week_starts_monday: bool) -> Parsed {
    parse_line(input, day.and_time(NaiveTime::MIN), week_starts_monday, Source::Calendar)
}

fn parse_line(input: &str, now: NaiveDateTime, week_starts_monday: bool, source: Source) -> Parsed {
    if input.chars().nth(MAX_INPUT_CHARS).is_some() {
        // Too long to read on every frame, and no one line of details.
        return Parsed { title: input.split_whitespace().collect::<Vec<_>>().join(" "), ..Parsed::default() };
    }
    let mut p = Parser {
        toks: tokenize(input),
        now,
        today: now.date(),
        monday: week_starts_monday,
        out: Parsed::default(),
        part: None,
        guess: false,
        plain_weekday: false,
        title_day: None,
        source,
        ranged: None,
        vague_day: false,
        after_day: None,
        rem: None,
        skip: 0,
    };
    p.run();
    p.finish(input)
}

impl Parser<'_> {
    /// Matchable text of token `i`, or "" for used / literal / missing tokens.
    fn w(&self, i: usize) -> &str {
        match self.toks.get(i) {
            Some(t) if t.kind == Kind::Word && !t.used => &t.low,
            _ => "",
        }
    }

    /// Token typed entirely without capitals.
    fn is_lower(&self, i: usize) -> bool {
        self.toks.get(i).is_some_and(|t| !t.raw.chars().any(char::is_uppercase))
    }

    /// Token typed in ALL CAPS (an acronym such as "SAT").
    fn is_shouting(&self, i: usize) -> bool {
        self.toks.get(i).is_some_and(|t| {
            let letters = || t.raw.chars().filter(|c| c.is_alphabetic());
            letters().count() >= 2 && letters().all(char::is_uppercase)
        })
    }

    /// The moment the line was typed, where that is known.
    fn typed_at(&self) -> Option<NaiveDateTime> {
        (self.source != Source::Calendar).then_some(self.now)
    }

    fn run(&mut self) {
        let mut i = 0;
        while i < self.toks.len() {
            if self.title_day_part(i) {
                let tail = i + 2;
                // A quoted list, explicit connector or metadata still belongs to the parser.
                i = if self.toks[tail].kind == Kind::List || self.connectors(tail).0 > tail || self.metadata_at(tail) {
                    tail
                } else {
                    tail + 1
                };
                continue;
            }
            let n = match self.toks[i].kind {
                Kind::List => {
                    let name = self.toks[i].raw.trim();
                    if self.out.list.is_none() && !name.is_empty() {
                        self.out.list = Some(name.to_string());
                        self.source(Detail::List, i, 1);
                        1
                    } else {
                        0 // a second list stays in the title
                    }
                }
                Kind::Literal | Kind::Open | Kind::Close => 0,
                Kind::Word => self.word_at(i),
            };
            if n > 0 {
                let end = (i + n).min(self.toks.len());
                for t in &mut self.toks[i..end] {
                    t.used = true;
                }
                i = end;
            } else {
                i += std::mem::take(&mut self.skip).max(1);
            }
        }
    }

    /// Explicit metadata (priority, tag, estimate, reminder…) starts at `i`.
    fn metadata_at(&self, i: usize) -> bool {
        self.toks.get(i).is_some_and(|t| t.kind == Kind::Word)
            && (self.symbol_at(i).is_some() || self.remind_at(i).is_some() || self.start_at(i).is_some())
    }

    /// Remember which tokens `detail` came from.
    fn source(&mut self, detail: Detail, i: usize, n: usize) {
        let end = (i + n).min(self.toks.len());
        if let (Some(a), Some(b)) = (self.toks.get(i), self.toks.get(end.wrapping_sub(1))) {
            self.out.sources.push((detail, a.at..b.at + b.full.len()));
        }
    }

    /// Put the words of a detail that came to nothing back in the title
    /// ("remind me to call mom" without a day).
    fn give_back(&mut self, detail: Detail) {
        for r in self.out.words_for(detail) {
            self.toks.iter_mut().filter(|t| r.contains(&t.at)).for_each(|t| t.used = false);
        }
        self.out.sources.retain(|s| s.0 != detail);
    }

    /// Leave the next `n` tokens in the title without looking inside them.
    fn keep(&mut self, n: usize) -> usize {
        self.skip = n;
        0
    }

    /// Try every rule at token `i`; returns the number of tokens consumed.
    fn word_at(&mut self, i: usize) -> usize {
        if let Some(sym) = self.symbol_at(i) {
            return self.accept_symbol(sym, i);
        }
        if let Some((rem, n)) = self.remind_at(i) {
            if matches!(self.rem, Some(Rem::OnDue) | None) {
                self.rem = Some(rem);
                self.out.sources.retain(|s| s.0 != Detail::Reminder);
                self.source(Detail::Reminder, i, n);
                return n;
            }
            return self.keep(n);
        }
        if let Some((d, n)) = self.start_at(i) {
            if self.out.start.is_some() {
                return self.keep(n);
            }
            self.out.start = Some(d);
            self.source(Detail::Start, i, n);
            return n;
        }
        if let Some(n) = self.title_phrase(i) {
            self.note_title_day(i);
            return self.keep(n);
        }
        // "due (fri nov 27)"
        if self.w(i) == "due" && self.toks.get(i + 1).is_some_and(|t| t.kind == Kind::Open) && self.out.due.is_none()
            && self.date_at(i + 2).is_some() {
            self.source(Detail::Due, i, 1);
            return 1;
        }
        if let Some((p, n)) = self.priority_words(i) {
            if self.out.priority.is_some() {
                return self.keep(n);
            }
            self.out.priority = Some(p);
            self.source(Detail::Priority, i, n);
            return n;
        }
        if let Some((m, n)) = self.effort_at(i) {
            if self.out.estimate_min.is_some() {
                return self.keep(n);
            }
            self.out.estimate_min = Some(m);
            self.source(Detail::Estimate, i, n);
            return n;
        }

        // Optional connectors ("on", "by", "due", "at") before a date/time.
        let (j, at, date_ok) = self.connectors(i);
        // "due monday after next"
        if let Some(n) = self.title_phrase(j).filter(|_| j > i) {
            self.note_title_day(j);
            return self.keep(j - i + n);
        }
        // "for" and "over" lead into a name as easily as a date.
        let soft = (i..j).all(|k| matches!(self.w(k), "for" | "over"));
        if soft && j > i && self.title_day_part(j) {
            return self.keep(j - i);
        }
        let at_only = at && !date_ok;
        if !at_only {
            if let Some((day, n)) = self.monthly_on(j) {
                if self.out.recurrence.is_some() {
                    return self.keep(j - i + n);
                }
                self.out.recurrence = Some(Recurrence::simple(1, RecurUnit::Month));
                self.out.month_day = Some(day);
                self.source(Detail::Repeat, i, j - i + n);
                return j - i + n;
            }
            if let Some((rule, part, n)) = self.recurrence_at(j) {
                if self.out.recurrence.is_some() {
                    return self.keep(j - i + n);
                }
                self.out.recurrence = Some(rule);
                self.part = self.part.or(part);
                self.after_day = Some(j + n);
                self.source(Detail::Repeat, i, j - i + n);
                return j - i + n;
            }
            if let Some((when, n)) = self.date_at(j).or_else(|| self.nth_day(j, date_ok)) {
                let len = j - i + n;
                if soft && self.date_in_title(j, n) || self.outranked(j, n, soft) || !self.accept(when, i, len) {
                    return self.keep(len);
                }
                self.plain_weekday = n == 1 && weekday_from(self.w(j)).is_some();
                if is_day_word(self.w(j)) || self.w(j) == "this" || self.w(j) == "next" {
                    self.after_day = Some(j + n);
                }
                return len;
            }
        }
        if let Some((clock, minutes, n)) = self.range_at(i) {
            if !self.accept(When::Time(clock), i, n) {
                return self.keep(n);
            }
            // Its end says which half of the day it's in; "tonight" still may.
            self.ranged = Some(minutes);
            if self.out.estimate_min.is_none() {
                self.out.estimate_min = Some(minutes);
                self.source(Detail::Estimate, i, n);
            }
            return n;
        }
        if let Some((part, n)) = self.part_at(i) {
            if self.part.is_some() {
                return self.keep(n);
            }
            self.part = Some(part);
            if self.after_day == Some(i) {
                self.after_day = Some(i + n);
            }
            self.source(Detail::Time, i, n);
            return n;
        }
        // "fri 5", "by 5 friday", "6 in the evening": no "at" needed.
        // "for 6 tomorrow" is six people.
        let counts = (i..j).any(|k| matches!(self.w(k), "for" | "over"));
        let by_day = !counts && (self.after_day == Some(i) || date_ok && is_day_word(self.w(j + 1)))
            || self.w(j + 1) == "in" && self.w(j + 2) == "the" && self.part_at(j + 1).is_some();
        let hour = |w: &str| num(w).is_some_and(|h| (1..=12).contains(&h)) || joined_time(w).is_some();
        let bare = at || by_day && hour(self.w(j));
        if let Some(clock) = self.time_at(j, bare) {
            // "look at 3 colleges", "fri 5 problems"
            let plain = clock.len == 1 && all_digits(self.w(j));
            // "meet at 1230 Oak Street"
            let number = self.w(j).len() == 4 && !self.w(j).starts_with('0') && self.after_day != Some(i);
            if plain && !self.phrase_ends(j + 1) && (!at || number || self.counts_things(j + 1)) {
                return self.keep(j - i + 1);
            }
            let n = j - i + clock.len;
            return if self.accept(When::Time(clock), i, n) { n } else { self.keep(n) };
        }
        0
    }

    fn accept_symbol(&mut self, sym: Sym, i: usize) -> usize {
        match sym {
            Sym::Tag(t) => {
                let t = clean_tag(&t).unwrap_or(t);
                let index = self.out.tags.iter().position(|x| tag_eq(x, &t)).unwrap_or_else(|| {
                    self.out.tags.push(t);
                    self.out.tags.len() - 1
                });
                self.source(Detail::Tag(index), i, 1);
                1
            }
            Sym::List(l) => {
                if self.out.list.is_some() {
                    return 0;
                }
                self.out.list = Some(l);
                self.source(Detail::List, i, 1);
                1
            }
            Sym::Time(clock) => {
                if self.accept(When::Time(clock), i, clock.len) {
                    clock.len
                } else {
                    0
                }
            }
            Sym::Estimate(m, n) => {
                if self.out.estimate_min.is_some() {
                    return 0;
                }
                self.out.estimate_min = Some(m);
                self.source(Detail::Estimate, i, n);
                n
            }
            Sym::Priority(p) => {
                if self.out.priority.is_none() {
                    self.out.priority = Some(p);
                }
                self.source(Detail::Priority, i, 1);
                1
            }
            Sym::Important => {
                self.out.important = true;
                self.source(Detail::Important, i, 1);
                1
            }
        }
    }

    /// Skip words that lead into a date or time. Returns where it would
    /// start, and whether "at" or a date word ("due", "by") was among them.
    fn connectors(&self, i: usize) -> (usize, bool, bool) {
        let (mut j, mut at, mut date_ok) = (i, false, false);
        while j < i + 3 {
            let next = self.w(j + 1);
            j += match self.w(j) {
                "at" | "@" => {
                    at = true;
                    1
                }
                "over" if matches!(next, "the" | "this" | "next" | "weekend") => {
                    date_ok = true;
                    1
                }
                "on" | "by" | "due" | "before" | "until" | "till" => {
                    date_ok = true;
                    // "due date friday"
                    if self.w(j) == "due" && next == "date" { 2 } else { 1 }
                }
                "for" if !self.studies_for(j) => {
                    date_ok = true;
                    1
                }
                "is" if next == "due" => 1,
                "from" | "about" if self.starts_clock(j) => 1,
                "around" if next.starts_with(|c: char| c.is_ascii_digit()) || named_time(next).is_some() => 1,
                "no" if next == "later" && self.w(j + 2) == "than" => {
                    date_ok = true;
                    3
                }
                _ => break,
            };
        }
        (j, at, date_ok)
    }

    /// "babysit from 5pm", "dinner about 7pm"; not "notes from 2pm lecture".
    fn starts_clock(&self, i: usize) -> bool {
        self.time_at(i + 1, false).is_some_and(|c| self.phrase_ends(i + 1 + c.len))
    }

    /// "study for friday", "prepare for next week": what the work is for, not
    /// when it is due.
    fn studies_for(&self, i: usize) -> bool {
        let prev = i.checked_sub(1).map_or("", |k| self.w(k));
        matches!(
            prev,
            "study" | "studying" | "prepare" | "preparing" | "prep" | "plan" | "planning" | "pack" | "ready" | "practice"
                | "review" | "shop" | "shopping" | "look" | "wait" | "ask"
        )
    }

    /// Record a date/time from tokens `i..i + n`; refuses (returns false) if
    /// already set.
    fn accept(&mut self, w: When, i: usize, n: usize) -> bool {
        let (date_free, time_free) = (self.out.due.is_none(), self.out.due_time.is_none());
        match w {
            When::Date(d) if date_free => self.out.due = Some(d),
            When::Time(c) if time_free => {
                self.out.due_time = Some(c.time);
                self.guess = c.guess;
                // "tonight at 8": the time is now the "at 8" alone.
                if self.part == Some(Part::Night) {
                    let due: Vec<_> = self.out.sources.iter().filter(|s| s.0 == Detail::Due).map(|s| s.1.clone()).collect();
                    self.out.sources.retain(|s| s.0 != Detail::Time || !due.contains(&s.1));
                }
                self.source(Detail::Time, i, n);
                return true;
            }
            When::DateTime(d, t) if date_free && time_free => {
                self.out.due = Some(d);
                self.out.due_time = Some(t);
                self.source(Detail::Time, i, n);
            }
            When::Tonight if date_free => {
                self.out.due = Some(self.today);
                self.part = Some(Part::Night);
                if time_free {
                    self.source(Detail::Time, i, n);
                }
            }
            _ => return false,
        }
        self.source(Detail::Due, i, n);
        true
    }

    /// "gym tue thu at 6", "move it to friday at 5": the day stays in the
    /// title, but the time beside it is on that day.
    fn note_title_day(&mut self, i: usize) {
        let k = i + usize::from(self.w(i) == "to");
        if let (Some((wd, _)), None) = (weekday_from(self.w(k)), self.title_day) {
            if self.w(k + 1) == "after" && self.w(k + 2) == "next" {
                self.vague_day = true;
            } else {
                self.title_day = Some(upcoming(self.today, wd));
            }
        }
    }

    /// Phrases around a day or time that don't set one. Returns how many
    /// tokens belong in the title.
    fn title_phrase(&self, i: usize) -> Option<usize> {
        let next = self.w(i + 1);
        let when = |k: usize| {
            self.date_at(k).map(|(_, n)| n).or_else(|| self.time_at(k, false).map(|c| c.len)).or_else(|| {
                Part::from_word(self.w(k)).map(|_| 1)
            })
        };
        match self.w(i) {
            // "review notes from last friday", "email after 5pm", "move it to friday"
            "from" | "about" if self.starts_clock(i) => None,
            "last" | "past" | "previous" | "since" | "after" | "about" | "to" | "through" | "thru" | "of" => {
                when(i + 1).map(|n| n + 1)
            }
            "for" if self.studies_for(i) => when(i + 1).map(|n| n + 1),
            "between" => {
                let bound = |k: usize| when(k).or_else(|| num(self.w(k)).map(|_| 1));
                let a = bound(i + 1)?;
                let and = matches!(self.w(i + 1 + a), "and" | "&");
                bound(i + 2 + a).filter(|_| and).map(|b| a + b + 2)
            }
            "good" | "black" => (next == "friday" || Part::from_word(next).is_some()).then_some(2),
            // "the friday test", but "the 15th" and "the weekend" are dates.
            "the" => (is_day_word(next) || Part::from_word(next).is_some()).then_some(2),
            // With a repeat these say when it starts or ends, and a due date
            // is neither.
            "until" | "till" if self.out.recurrence.is_some() => when(i + 1).map(|n| n + 1),
            "from" if self.out.recurrence.is_none() && self.range_at(i).is_none() => when(i + 1).map(|n| n + 1),
            // "every 3rd friday"
            "every" | "each" if has_ordinal_suffix(next) || matches!(next, "first" | "second" | "third" | "fourth" | "last") => {
                weekday_from(self.w(i + 2)).map(|_| 3)
            }
            "middle" | "mid" => when(i + 1 + usize::from(next == "of")).map(|n| n + 1 + usize::from(next == "of")),
            w if weekday_from(w).is_none() => {
                // "midterm dec 14 to 18"
                let (first, n) = self.numbered_date(i)?;
                let last = i + n + 1;
                let range = matches!(self.w(last - 1), "to" | "-" | "\u{2013}" | "\u{2014}" | "through" | "thru");
                if !range {
                    return None;
                }
                // "due dec 5 - 3 pages" isn't one.
                let to_day = |d: u32| d > first.day() && self.phrase_ends(last + 1);
                if day_num(self.w(last)).is_some_and(to_day) {
                    return Some(n + 2);
                }
                month_from(self.w(last))?;
                self.numbered_date(last).map(|(_, m)| n + 1 + m)
            }
            w => {
                let (wd, abbr) = weekday_from(w)?;
                if abbr && self.is_shouting(i) {
                    return None;
                }
                // "monday after next" is read both ways.
                if next == "after" && self.w(i + 2) == "next" {
                    return Some(3);
                }
                // "open mon to fri"
                if matches!(next, "to" | "-" | "\u{2013}" | "\u{2014}" | "through" | "thru") && weekday_from(self.w(i + 2)).is_some() {
                    return Some(3);
                }
                // "sat and sun shifts", "gym mon wed fri"; "monday or tuesday"
                if next == "or" && weekday_from(self.w(i + 2)).is_some() {
                    return Some(3);
                }
                let (mask, n) = self.weekday_list_at(i)?;
                (mask != wd_bit(wd)).then_some(n)
            }
        }
    }

    /// "high priority", "priority: low".
    fn priority_words(&self, i: usize) -> Option<(Priority, usize)> {
        let level = match (self.w(i), self.w(i + 1)) {
            ("priority", level) | (level, "priority") if self.source != Source::Calendar => level,
            _ => return None,
        };
        // "high priority essay", but not "review high priority bugs".
        if i > 0 && !self.phrase_ends(i + 2) {
            return None;
        }
        let p = match level {
            "high" | "highest" | "top" => Priority::High,
            "medium" | "med" | "normal" => Priority::Medium,
            "low" | "lowest" => Priority::Low,
            _ => return None,
        };
        Some((p, 2))
    }

    /// "for 30 minutes", "for an hour": how long it takes.
    fn effort_at(&self, i: usize) -> Option<(u32, usize)> {
        if self.w(i) != "for" {
            return None;
        }
        let (m, n) = match self.span_at(i + 1) {
            Some((v, Span::Minutes(mult), n)) => ((v * f64::from(mult)).round() as u32, n),
            _ => self.duration_at(i + 1)?,
        };
        ((1..1440).contains(&m) && self.phrase_ends(i + 1 + n)).then_some((m, n + 1))
    }

    /// A date with a weaker claim than one further on: "friday" in "make up
    /// friday test on monday", or any date without "due" before "due monday".
    /// `soft` says no "due" or "on" leads into the date at `j`.
    fn outranked(&self, j: usize, n: usize, soft: bool) -> bool {
        let strong = |k: usize| matches!(self.w(k), "due" | "by");
        if (j.saturating_sub(2)..j).any(strong) {
            return false;
        }
        let end = j + n;
        // Part of a name: "monday test".
        let attributive = soft && j > 0 && weekday_from(self.w(j)).is_some() && !self.phrase_ends(end);
        if !attributive && !(end..self.toks.len()).any(strong) {
            return false;
        }
        let mut k = end;
        while k < self.toks.len() {
            // Days of a reminder or a start, and days that stay in the title.
            let other = self.remind_at(k).map(|r| r.1).or_else(|| self.start_at(k).map(|s| s.1)).or_else(|| self.title_phrase(k));
            if let Some(n) = other {
                k += n.max(1);
                continue;
            }
            if attributive || strong(k) {
                let from = self.connectors(k).0;
                if self.date_at(from).is_some_and(|(_, m)| self.phrase_ends(from + m) || from > k) && self.title_phrase(from).is_none() {
                    return true;
                }
            }
            k += 1;
        }
        false
    }

    /// Whether the number just before token `i` counts what follows: "3
    /// colleges", "5 different desks", "5 or 6"; not "call mom".
    fn counts_things(&self, i: usize) -> bool {
        let w = self.w(i);
        if matches!(w, "and" | "&" | "or" | "to" | "of") {
            return true;
        }
        let looked = i >= 3 && self.w(i - 3) == "look";
        // "tomorrow at 4 more reading"
        if self.out.due.is_some() && !looked {
            return false;
        }
        // Not "tennis", "physics", "bus" or "Starbucks".
        let subject = ["ss", "is", "us", "ics"].iter().any(|e| w.ends_with(e)) || w == "maths" || !self.is_lower(i) && !looked;
        matches!(w, "different" | "other" | "more" | "new")
            || w.len() > 3 && w.ends_with('s') && !subject && !w.contains(['\'', '\u{2019}'])
                // "at 8 weekdays"
                && self.recurrence_at(i).is_none()
    }

    /// Whether a date or time ending just before token `i` ends a phrase
    /// there: at the end, before punctuation, before other syntax, or before a
    /// word like "with". "fri 5" does; "fri 5 problems" doesn't.
    fn phrase_ends(&self, i: usize) -> bool {
        let Some(next) = self.toks.get(i) else { return true };
        let Some(prev) = i.checked_sub(1).and_then(|k| self.toks.get(k)) else { return true };
        if next.used || prev.raw.ends_with(TRAILING_PUNCT) {
            return true;
        }
        match next.kind {
            Kind::Word => {}
            Kind::Literal => return false,
            Kind::List | Kind::Open | Kind::Close => return true,
        }
        let w = next.low.as_str();
        // "at 3 or 4", "5 to 10"
        if matches!(w, "and" | "&" | "or" | "to") {
            return !self.w(i + 1).starts_with(|c: char| c.is_ascii_digit());
        }
        matches!(
            w,
            "with" | "w/" | "for" | "about" | "in" | "on" | "by" | "due" | "deadline" | "before" | "after" | "during"
                | "until" | "till" | "because" | "if" | "when" | "then" | "so" | "but" | "at" | "from" | "near" | "via"
                | "while" | "since" | "every" | "each" | "remind" | "reminder" | "start" | "starts" | "starting" | "defer"
                | "is" | "noon" | "midnight" | "midday" | "eod" | "around" | "without" | "over" | "and/or"
        ) || is_separator(w)
            || is_frequency(w) && self.toks.len() == i + 1
            || Part::from_word(w).is_some()
            || self.symbol_at(i).is_some()
            || self.priority_words(i).is_some()
            || parse_time(w, self.w(i + 1), false).is_some()
            || self.date_at(i).is_some()
    }

    fn symbol_at(&self, i: usize) -> Option<Sym> {
        let tok = self.toks.get(i)?;
        let (raw, low) = (tok.raw, tok.low.as_str());
        match low.chars().next()? {
            '#' => tag_body(raw).map(|b| Sym::Tag(b.to_string())),
            '@' => {
                let rest = &low[1..];
                if rest.starts_with(|c: char| c.is_ascii_digit()) {
                    return parse_time(rest, self.w(i + 1), true).map(Sym::Time);
                }
                if let Some(time) = named_time(rest) {
                    return Some(Sym::Time(Clock { time, len: 1, guess: false }));
                }
                list_body(raw).map(|b| Sym::List(b.to_string()))
            }
            '~' => {
                let rest = &low[1..];
                if rest.is_empty() {
                    // "~ 30 min"
                    return self.duration_at(i + 1).map(|(m, n)| Sym::Estimate(m, n + 1));
                }
                if let (Some(v), Some(unit)) = (decimal(rest), unit_minutes(self.w(i + 1))) {
                    let m = (v * f64::from(unit)).round();
                    if (1.0..=f64::from(MAX_MINUTES)).contains(&m) {
                        return Some(Sym::Estimate(m as u32, 2));
                    }
                }
                parse_duration(rest, true).map(|m| Sym::Estimate(m, 1))
            }
            // "worksheet (p3)", "surprise (!)"
            _ if i > 0 && self.toks[i - 1].kind == Kind::Open && self.toks.get(i + 1).is_none_or(|t| t.kind == Kind::Close) => None,
            _ => {
                if is_important_token(low) {
                    Some(Sym::Important)
                } else if low.starts_with('p') && self.is_page(i) {
                    None
                } else {
                    priority_token(low).map(Sym::Priority)
                }
            }
        }
    }

    /// "read p2 of the book": p1 to p4 are pages here, not priorities.
    fn is_page(&self, i: usize) -> bool {
        let prev = i.checked_sub(1).map_or("", |k| self.w(k));
        matches!(prev, "read" | "see" | "page" | "pages" | "pg") || self.w(i + 1) == "of"
    }

    /// A duration as one token ("10m", "1h30m") or two ("30 min", "an hour").
    fn duration_at(&self, j: usize) -> Option<(u32, usize)> {
        let w0 = self.w(j);
        if w0.is_empty() {
            return None;
        }
        if let Some(m) = parse_duration(w0, false) {
            return Some((m, 1));
        }
        let unit = unit_minutes(self.w(j + 1))?;
        let v = if matches!(w0, "a" | "an") { 1.0 } else { decimal(w0)? };
        let m = (v * f64::from(unit)).round();
        (1.0..=f64::from(MAX_MINUTES)).contains(&m).then_some((m as u32, 2))
    }

    fn after_minutes(&self, m: u32) -> Option<When> {
        let dt = self.now.checked_add_signed(TimeDelta::try_minutes(i64::from(m))?)?;
        Some(When::DateTime(dt.date(), hm(dt.hour(), dt.minute())))
    }

    /// A length of time: "3 days", "3d", "a week", "two hours", "a couple of
    /// weeks", "half an hour", "an hour and a half".
    fn span_at(&self, i: usize) -> Option<(f64, Span, usize)> {
        let w0 = self.w(i);
        if w0 == "half" && matches!(self.w(i + 1), "an" | "a") && matches!(self.w(i + 2), "hour" | "hr") {
            return Some((30.0, Span::Minutes(1), 3));
        }
        if matches!(w0, "a" | "an") && matches!(self.w(i + 1), "hour" | "hr") && self.w(i + 2) == "and"
            && self.w(i + 3) == "a" && self.w(i + 4) == "half" {
            return Some((90.0, Span::Minutes(1), 5));
        }
        // "a couple of days"
        let k = i + usize::from(w0 == "a");
        if self.w(k) == "couple" {
            let k = k + 1 + usize::from(self.w(k + 1) == "of");
            return span_unit(self.w(k)).map(|u| (2.0, u, k + 1 - i));
        }
        if let Some(v) = amount(w0) {
            return span_unit(self.w(i + 1)).map(|u| (v, u, 2));
        }
        let digits = w0.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 || digits > 6 {
            return None;
        }
        Some((f64::from(num(&w0[..digits])?), span_unit(&w0[digits..])?, 1))
    }

    /// The moment a span after now, or a date a span after (or before) `base`.
    fn shift(&self, (n, unit): (f64, Span), base: Option<NaiveDate>, back: bool) -> Option<When> {
        let whole = |max: f64| (n.fract() == 0.0 && n <= max).then_some(n as u32);
        let from = base.unwrap_or(self.today);
        let date = match unit {
            Span::Minutes(mult) => {
                let m = (n * f64::from(mult)).round();
                if base.is_some() || !(1.0..=f64::from(MAX_MINUTES)).contains(&m) {
                    return None;
                }
                return self.after_minutes(m as u32);
            }
            Span::Days(mult) => {
                let days = Days::new(u64::from(whole(100_000.0)?) * u64::from(mult));
                if back { from.checked_sub_days(days) } else { from.checked_add_days(days) }
            }
            Span::Months(mult) => {
                let months = Months::new(whole(10_000.0)? * mult);
                if back { from.checked_sub_months(months) } else { from.checked_add_months(months) }
            }
        };
        date.map(When::Date)
    }

    /// "3 days from now", "a week from friday", "2 days before dec 5".
    fn span_from(&self, i: usize) -> Option<(When, usize)> {
        let (n, unit, used) = self.span_at(i)?;
        let k = i + used;
        let back = match self.w(k) {
            "from" => false,
            "before" => true,
            _ => return None,
        };
        if !back && self.w(k + 1) == "now" {
            return self.shift((n, unit), None, false).map(|w| (w, used + 2));
        }
        // One level only, so a long line of these stays cheap.
        if self.span_at(k + 1).is_some() {
            return None;
        }
        let (When::Date(base), m) = self.date_at(k + 1)? else { return None };
        self.shift((n, unit), Some(base), back).map(|w| (w, used + 1 + m))
    }

    /// "end of month", "end of next week", "start of next month", "end of may".
    fn edge_of(&self, i: usize) -> Option<(NaiveDate, usize)> {
        let end = self.w(i) == "end";
        if self.w(i + 1) != "of" {
            return None;
        }
        let k = i + 2 + usize::from(matches!(self.w(i + 2), "the" | "this"));
        let next = self.w(k) == "next";
        let k = k + usize::from(next);
        let first = |ahead: u32| self.today.with_day(1)?.checked_add_months(Months::new(ahead));
        let d = match (self.w(k), next, end) {
            ("week", false, true) => end_of_week(self.today),
            ("week", true, true) => next_week_day(self.today, Weekday::Fri, self.monday),
            ("week", true, false) => add_days(start_of_week(self.today, self.monday), 7),
            ("month", _, true) => end_of_month(first(u32::from(next))?)?,
            ("month", true, false) => first(1)?,
            ("year", _, true) => NaiveDate::from_ymd_opt(self.today.year() + i32::from(next), 12, 31)?,
            (day, false, true) if is_day_word(day) => {
                let (When::Date(d), n) = self.date_at(k)? else { return None };
                return Some((d, k + n - i));
            }
            (name, false, true) => {
                let m = month_from(name)?;
                if let Some(y) = year_num(self.w(k + 1)) {
                    return end_of_month(NaiveDate::from_ymd_opt(y, m, 1)?).map(|d| (d, k + 2 - i));
                }
                (0..=1).find_map(|y| end_of_month(NaiveDate::from_ymd_opt(self.today.year() + y, m, 1)?).filter(|d| *d >= self.today))?
            }
            _ => return None,
        };
        Some((d, k + 1 - i))
    }

    /// A date written with a number: "dec 5", "5th of december", "12/5",
    /// "2026-12-05".
    fn numbered_date(&self, i: usize) -> Option<(NaiveDate, usize)> {
        let w0 = self.w(i);
        let today = self.today;
        if let Some(d) = parse_iso(w0).or_else(|| parse_slash(w0, today)) {
            return Some((d, 1));
        }
        // "dec 5", "december 5th", "dec 5 2027"; "5 dec", "5th of december"
        let (m, dd, k) = if let Some(m) = month_from(w0) {
            (m, day_num(self.w(i + 1))?, i + 2)
        } else {
            let dd = day_num(w0)?;
            let j = if self.w(i + 1) == "of" { i + 2 } else { i + 1 };
            (month_from(self.w(j))?, dd, j + 1)
        };
        if let Some(y) = year_num(self.w(k)) {
            return NaiveDate::from_ymd_opt(y, m, dd).map(|d| (d, k + 1 - i));
        }
        month_day(today, m, dd).map(|d| (d, k - i))
    }

    /// "the 15th", "the 1st of the month", "the 5th of december".
    fn the_nth(&self, i: usize) -> Option<(NaiveDate, usize)> {
        if self.w(i) != "the" || !has_ordinal_suffix(self.w(i + 1)) {
            return None;
        }
        if let Some((d, n)) = self.numbered_date(i + 1) {
            return Some((d, n + 1));
        }
        self.nth_of_month(i + 1).map(|(d, n)| (d, n + 1))
    }

    /// "15th", "1st of the month", "1st of next month"; not "5th chapter".
    fn nth_of_month(&self, i: usize) -> Option<(NaiveDate, usize)> {
        let dd = day_num(self.w(i)).filter(|_| has_ordinal_suffix(self.w(i)))?;
        if self.w(i + 1) == "of" && self.w(i + 3) == "month" {
            let from = match self.w(i + 2) {
                "the" | "this" => self.today,
                "next" => self.today.with_day(1)?.checked_add_months(Months::new(1))?,
                _ => return None,
            };
            return next_day_of_month(from, dd).map(|d| (d, 4));
        }
        // "due the 15th history essay", "on the 15th call mom"; not "notes on
        // the 5th chapter".
        let lead = i.checked_sub(1 + usize::from(i > 0 && self.w(i - 1) == "the"));
        let led = lead.is_some_and(|k| matches!(self.w(k), "due" | "by") || k == 0 && self.w(k) == "on");
        let counted = matches!(
            self.w(i + 1),
            "chapter" | "period" | "grade" | "floor" | "edition" | "time" | "day" | "week" | "month" | "question" | "problem"
                | "page" | "hour" | "draft" | "unit" | "quarter" | "round" | "place" | "one" | "half" | "century" | "street"
                | "st" | "avenue" | "ave" | "and" | "&" | "or" | "to"
        );
        if !(self.phrase_ends(i + 1) || led && !counted) {
            return None;
        }
        next_day_of_month(self.today, dd).map(|d| (d, 1))
    }

    /// "due 15th": an ordinal alone is a date only after "due", "by" or "on".
    fn nth_day(&self, i: usize, connected: bool) -> Option<(When, usize)> {
        self.nth_of_month(i).filter(|_| connected).map(|(d, n)| (When::Date(d), n))
    }

    /// "every 15th", "the 1st of every month": the day of the month.
    fn monthly_on(&self, i: usize) -> Option<(u32, usize)> {
        let every = |k: usize| matches!(self.w(k), "every" | "each");
        let k = i + usize::from(every(i) || self.w(i) == "the");
        let dd = day_num(self.w(k)).filter(|_| has_ordinal_suffix(self.w(k)))?;
        let end = if self.w(k + 1) == "of" && every(k + 2) && self.w(k + 3) == "month" {
            k + 4
        } else if every(i) && self.phrase_ends(k + 1) {
            k + 1
        } else {
            return None;
        };
        Some((dd, end - i))
    }

    /// The full date a weekday belongs to: "fri nov 27", "fri the 27th",
    /// "fri (11/27)", or the week in "fri next week".
    fn weekday_with(&self, wd: Weekday, i: usize) -> Option<(NaiveDate, usize)> {
        if self.w(i + 1) == "week" {
            match self.w(i) {
                "next" => return Some((next_week_day(self.today, wd, self.monday), 2)),
                "this" => return Some((upcoming(self.today, wd), 2)),
                _ => {}
            }
        }
        let open = self.toks.get(i).is_some_and(|t| t.kind == Kind::Open);
        let k = i + usize::from(open);
        let (d, n) = self.numbered_date(k).or_else(|| self.the_nth(k))?;
        // "read fri 1/2 chapter"
        if is_fraction(self.w(k)) && d.weekday() != wd && !self.phrase_ends(k + n) {
            return None;
        }
        if open && self.toks.get(k + n).is_none_or(|t| t.kind != Kind::Close) {
            return None;
        }
        Some((d, n + 2 * usize::from(open)))
    }

    /// Date phrases.
    fn date_at(&self, i: usize) -> Option<(When, usize)> {
        let w0 = self.w(i);
        if w0.is_empty() {
            return None;
        }
        let today = self.today;
        let date = |d: NaiveDate, n: usize| Some((When::Date(d), n));
        match w0 {
            "today" => return date(today, 1),
            "tod" if self.is_lower(i) => return date(today, 1),
            "tonight" => return Some((When::Tonight, 1)),
            "tomorrow" | "tmr" | "tmrw" => return date(add_days(today, 1), 1),
            "tom" if self.is_lower(i) => return date(add_days(today, 1), 1),
            "day" => {
                if self.w(i + 1) == "after" && matches!(self.w(i + 2), "tomorrow" | "tmr" | "tmrw") {
                    return date(add_days(today, 2), 3);
                }
                return None;
            }
            "weekend" => return date(weekend(today), 1),
            "this" => {
                let w1 = self.w(i + 1);
                if w1 == "weekend" {
                    return date(weekend(today), 2);
                }
                // "this week friday", "this coming friday"
                let k = i + 1 + usize::from(matches!(w1, "week" | "coming" | "upcoming"));
                return weekday_from(self.w(k)).and_then(|(wd, _)| date(upcoming(today, wd), k + 1 - i));
            }
            "coming" | "upcoming" => {
                return weekday_from(self.w(i + 1)).and_then(|(wd, _)| date(upcoming(today, wd), 2));
            }
            "next" => {
                let w1 = self.w(i + 1);
                let d = match w1 {
                    "week" => {
                        // "next week friday", "next week on friday"
                        let k = i + 2 + usize::from(self.w(i + 2) == "on");
                        if let Some((wd, _)) = weekday_from(self.w(k)) {
                            return date(next_week_day(today, wd, self.monday), k + 1 - i);
                        }
                        add_days(start_of_week(today, self.monday), 7)
                    }
                    "month" => {
                        let first = today.with_day(1)?;
                        first.checked_add_months(Months::new(1))?
                    }
                    "year" => NaiveDate::from_ymd_opt(today.year() + 1, 1, 1)?,
                    "weekend" => next_weekend(today),
                    _ => next_week_day(today, weekday_from(w1)?.0, self.monday),
                };
                return date(d, 2);
            }
            "in" => {
                let (n, unit, used) = self.span_at(i + 1)?;
                return self.shift((n, unit), None, false).map(|w| (w, used + 1));
            }
            "eom" => return end_of_month(today).and_then(|d| date(d, 1)),
            "eow" => return date(end_of_week(today), 1),
            "end" | "start" | "beginning" => return self.edge_of(i).and_then(|(d, n)| date(d, n)),
            "the" => {
                if self.w(i + 1) == "weekend" && self.phrase_ends(i + 2) {
                    return date(weekend(today), 2);
                }
                if self.w(i + 1) == "day" && self.is_lower(i + 1) {
                    return self.date_at(i + 1).map(|(when, n)| (when, n + 1));
                }
                if self.w(i + 1) == "end" {
                    return self.edge_of(i + 1).and_then(|(d, n)| date(d, n + 1));
                }
                return self.the_nth(i).and_then(|(d, n)| date(d, n));
            }
            _ => {}
        }
        if let Some((wd, abbr)) = weekday_from(w0) {
            if abbr && self.is_shouting(i) {
                return None;
            }
            if let Some((d, n)) = self.weekday_with(wd, i + 1) {
                return date(d, n + 1);
            }
            if matches!(w0, "sun" | "sat") && !self.date_word_context(i) {
                return None;
            }
            return date(upcoming(today, wd), 1);
        }
        if let Some((d, n)) = self.numbered_date(i) {
            // "nov 27 friday", "11/27 (fri)": the weekday goes with it.
            let open = usize::from(self.toks.get(i + n).is_some_and(|t| t.kind == Kind::Open));
            let same = weekday_from(self.w(i + n + open)).is_some_and(|(wd, _)| wd == d.weekday());
            let closed = open == 0 || self.toks.get(i + n + 2).is_some_and(|t| t.kind == Kind::Close);
            return date(d, if same && closed { n + 1 + 2 * open } else { n });
        }
        self.span_from(i)
    }

    // Preserve e.g. "USA Today article" and "Friday Night Lights". A connector
    // ("by Friday"), a following time, or a trailing day still sets a deadline.
    fn date_in_title(&self, i: usize, words: usize) -> bool {
        let day = self.w(i);
        let next = i + words;
        // "9/10 on the quiz", "end of year project"
        if is_fraction(day) && matches!(self.w(next), "of" | "on")
            || matches!(self.w(i + usize::from(day == "the")), "end" | "start" | "beginning") && !self.phrase_ends(next) {
            return true;
        }
        if i == 0 {
            return false;
        }
        // "plan next year schedule", "get weekend homework"
        if (matches!(day, "next" | "this") && weekday_from(self.w(i + 1)).is_none() || day == "weekend") && !self.phrase_ends(next) {
            return true;
        }
        // "read 1/2 of the book"
        if words == 1 && is_fraction(day) && !self.phrase_ends(next) {
            return true;
        }
        // "read may 5 pages", "read 5 may poems"
        let month = if month_from(day).is_some() { i } else { i + 1 };
        if matches!(self.w(month), "may" | "march") && self.is_lower(month) && !self.phrase_ends(next) {
            return true;
        }
        if self.is_lower(i) {
            return false;
        }
        if day == "day" && words == 3 {
            return self.w(i - 1) == "the" && !self.is_lower(i + 1);
        }
        if day == "tomorrow" && i >= 3 && self.w(i - 3) == "the"
            && self.w(i - 2) == "day" && self.w(i - 1) == "after" && !self.is_lower(i - 1) {
            return true;
        }
        if !matches!(day, "today" | "tomorrow" | "tonight") && weekday_from(day).is_none() {
            return false;
        }
        // "Quiz Friday with Sam" is a deadline; "Mon, Nov 30" is a full date.
        words == 1 && !self.date_word_context(i) && !(self.phrase_ends(next) && self.is_lower(next))
    }

    // Skip all three words together so "Morning" (or another word in
    // the name) cannot be picked up on its own in a later iteration.
    fn title_day_part(&self, i: usize) -> bool {
        let day = self.w(i);
        i > 0
            && !self.is_lower(i)
            && (matches!(day, "today" | "tomorrow" | "tonight") || weekday_from(day).is_some())
            && Part::from_word(self.w(i + 1)).is_some()
            && !self.is_lower(i + 1)
            // A capitalized third word ("Friday Night Lights"), or an explicit
            // connector that introduces the real date ("… by Monday at 5pm").
            && (self.toks.get(i + 2).is_some_and(|t| t.raw.starts_with(char::is_uppercase))
                || (matches!(self.w(i + 2), "by" | "due" | "before" | "until" | "till") && self.connectors(i + 2).0 > i + 2))
            && self.date_at(i).is_some()
    }

    /// "sun" and "sat" are also ordinary English words ("sun cream", "sat
    /// down"). They only count as weekdays after a connector ("on sat"), or
    /// when followed by nothing or by something that is itself syntax
    /// ("sat 5pm", "sun #home"), and never right after an article ("the sun").
    fn date_word_context(&self, i: usize) -> bool {
        let prev = i.checked_sub(1).map_or("", |k| self.w(k));
        if matches!(prev, "the" | "a" | "an" | "of" | "my" | "your" | "our" | "his" | "her" | "their" | "its") {
            return false;
        }
        if matches!(
            prev,
            "on" | "by" | "due" | "before" | "until" | "till" | "from" | "remind" | "reminder" | "me" | "start"
                | "starts" | "starting" | "defer" | "deferred" | "@" | "at"
        ) {
            return true;
        }
        let Some(next) = self.toks.get(i + 1) else { return true };
        if next.used || next.kind != Kind::Word {
            return next.kind != Kind::Literal;
        }
        let n = next.low.as_str();
        n.starts_with(['#', '@', '!', '~', '*', '\u{2605}'])
            || is_separator(n)
            || priority_token(n).is_some()
            || weekday_from(n).is_some()
            || parse_time(n, self.w(i + 2), false).is_some()
            || matches!(
                n,
                "noon" | "midday" | "midnight" | "morning" | "afternoon" | "evening" | "night" | "tonight" | "at"
                    | "remind" | "reminder" | "start" | "defer" | "every" | "each" | "and" | "&" | "to" | "or"
            )
    }

    /// "morning" and the like: after a day ("fri night"), in a set phrase
    /// ("in the evening", "at night"), or closing a phrase ("gym morning"),
    /// but not in "morning run" or "game night".
    fn part_at(&self, i: usize) -> Option<(Part, usize)> {
        match (self.w(i), self.w(i + 1)) {
            ("this", w) => Part::from_word(w).filter(|p| *p != Part::Night).map(|p| (p, 2)),
            ("in", "the") if self.phrase_ends(i + 3) => {
                Part::from_word(self.w(i + 2)).filter(|p| *p != Part::Night).map(|p| (p, 3))
            }
            ("at", "night") => self.phrase_ends(i + 2).then_some((Part::Night, 2)),
            (w, _) => {
                let part = Part::from_word(w)?;
                let after_day = self.after_day == Some(i);
                let closes = part != Part::Night && self.phrase_ends(i + 1);
                (after_day || closes).then_some((part, 1))
            }
        }
    }

    /// Time phrases. `bare` allows a plain hour ("at 5").
    fn time_at(&self, i: usize, bare: bool) -> Option<Clock> {
        let w0 = self.w(i);
        if w0.is_empty() {
            return None;
        }
        if let Some(time) = named_time(w0) {
            // "eod report", "midnight snack"
            let named = !matches!(w0, "eod" | "midnight") || self.phrase_ends(i + 1);
            return named.then_some(Clock { time, len: 1, guess: false });
        }
        // "end of day", "the end of the day"
        let end = i + usize::from(w0 == "the");
        if self.w(end) == "end" && self.w(end + 1) == "of" {
            let len = end - i + if self.w(end + 2) == "the" { 4 } else { 3 };
            return (self.w(i + len - 1) == "day" && self.phrase_ends(i + len)).then(|| Clock { time: hm(23, 59), len, guess: false });
        }
        // "5 o'clock"
        if matches!(self.w(i + 1), "o'clock" | "oclock" | "o\u{2019}clock") {
            return parse_time(w0, "", true).filter(|c| c.len == 1).map(|c| Clock { len: 2, ..c });
        }
        parse_time(w0, self.w(i + 1), bare)
    }

    /// "4-5pm", "4 to 5pm", "from 3:30 to 5": when it starts and how long it
    /// takes.
    fn range_at(&self, i: usize) -> Option<(Clock, u32, usize)> {
        let k = i + usize::from(matches!(self.w(i), "at" | "from" | "@"));
        let w = self.w(k);
        if let Some((a, b)) = has_dash(w) {
            // "John 3:16-18" needs am/pm or a day beside it to be a time.
            let sure = k > i || self.after_day == Some(i) || split_meridiem(a).is_some() || split_meridiem(b).is_some()
                || is_day_word(self.w(k + 1)) || self.w(k + 1) == "on";
            return parse_range(a, b).filter(|_| sure).map(|(start, len)| (start, len, k + 1 - i));
        }
        // Up to "4 pm to 5 pm".
        let (a, k) = self.with_meridiem(k)?;
        if !matches!(self.w(k), "to" | "-" | "\u{2013}" | "\u{2014}" | "until" | "till") {
            return None;
        }
        let (b, k) = self.with_meridiem(k + 1)?;
        // "gym 5pm - 6 sets"
        if all_digits(&b) && !self.phrase_ends(k) {
            return None;
        }
        parse_range(&a, &b).map(|(start, len)| (start, len, k - i))
    }

    /// "5" or "5:30" with an "am"/"pm" that follows it, and the next token.
    fn with_meridiem(&self, i: usize) -> Option<(String, usize)> {
        let w = self.w(i);
        if !w.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        Some(match meridiem(self.w(i + 1)) {
            Some(pm) => (format!("{w}{}", if pm { "pm" } else { "am" }), i + 2),
            None => (w.to_string(), i + 1),
        })
    }

    /// "remind 10m", "remind me 1 hour before", "remind at 4pm",
    /// "remind tomorrow 9am", "remind in 20 min".
    fn remind_at(&self, i: usize) -> Option<(Rem, usize)> {
        if !matches!(self.w(i), "remind" | "reminder") {
            return None;
        }
        let mut j = i + 1;
        if self.w(j) == "me" {
            j += 1;
        }
        // "remind me tomorrow to call mom": the "to" goes too.
        let end = |k: usize| if i == 0 && self.w(k) == "to" && self.toks.len() > k + 1 { k + 1 - i } else { k - i };
        if self.w(j) == "in" {
            if let Some((m, n)) = self.duration_at(j + 1) {
                if let Some(When::DateTime(d, t)) = self.after_minutes(m) {
                    return Some((Rem::At(d.and_time(t)), end(j + 1 + n)));
                }
            }
        }
        if self.w(j) == "the" && matches!(self.w(j + 1), "day" | "night") && self.w(j + 2) == "before" {
            let rem = if self.w(j + 1) == "day" { Rem::DayBefore } else { Rem::NightBefore };
            return Some((rem, j + 3 - i));
        }
        if i == 0 && self.w(j) == "to" && j > i + 1 && self.toks.len() > j + 1 {
            return Some((Rem::OnDue, j + 1 - i));
        }
        if let Some((m, n)) = self.duration_at(j) {
            let mut k = j + n;
            if matches!(self.w(k), "before" | "early" | "earlier" | "prior" | "ahead") {
                k += 1;
            }
            return Some((Rem::Offset(m), k - i));
        }
        let mut k = j;
        let mut at = false;
        while k < j + 2 && matches!(self.w(k), "at" | "on") {
            at |= self.w(k) == "at";
            k += 1;
        }
        if let Some((when, n)) = self.date_at(k) {
            let mut k = k + n;
            let (date, mut part) = match when {
                When::Date(d) => (d, None),
                When::Tonight => (self.today, Some(Part::Night)),
                When::DateTime(d, t) => return Some((Rem::At(d.and_time(t)), end(k))),
                When::Time(_) => return None,
            };
            if let Some(p) = Part::from_word(self.w(k)).filter(|_| part.is_none()) {
                part = Some(p);
                k += 1;
            }
            let at2 = self.w(k) == "at";
            if let Some(c) = self.time_at(k + usize::from(at2), at2) {
                let (date, t) = part.filter(|_| c.guess).map_or((date, c.time), |p| p.settle_on(date, c.time, self.typed_at()));
                return Some((Rem::Parts(Some(date), Some(t)), end(k + usize::from(at2) + c.len)));
            }
            return Some((Rem::Parts(Some(date), part.map(Part::time)), end(k)));
        }
        if let Some(c) = self.time_at(k, at) {
            let k2 = k + c.len;
            match self.date_at(k2) {
                Some((When::Date(d), m)) => return Some((Rem::Parts(Some(d), Some(c.time)), end(k2 + m))),
                Some((When::Tonight, m)) => {
                    let night = |c: Clock| Part::Night.settle_on(self.today, c.time, self.typed_at());
                    let (d, t) = if c.guess { night(c) } else { (self.today, c.time) };
                    return Some((Rem::Parts(Some(d), Some(t)), end(k2 + m)));
                }
                _ => {}
            }
            return Some((Rem::Parts(None, Some(c.time)), end(k2)));
        }
        None
    }

    /// "start mon", "defer next week", "starting dec 7".
    fn start_at(&self, i: usize) -> Option<(NaiveDate, usize)> {
        if !matches!(self.w(i), "start" | "starts" | "starting" | "defer" | "deferred") {
            return None;
        }
        let mut j = i + 1;
        if matches!(self.w(j), "on" | "from" | "until" | "till") {
            j += 1;
        }
        let (when, n) = self.date_at(j)?;
        let d = match when {
            When::Date(d) | When::DateTime(d, _) => d,
            When::Tonight => self.today,
            When::Time(_) => return None,
        };
        Some((d, j + n - i))
    }

    /// Repetition phrases. Returns the rule, an implied part of the day and
    /// the tokens used.
    fn recurrence_at(&self, i: usize) -> Option<(Recurrence, Option<Part>, usize)> {
        let w0 = self.w(i);
        if is_frequency(w0) && !self.phrase_ends(i + 1) {
            return None;
        }
        let simple = |n: u16, u: RecurUnit| Recurrence::simple(n, u);
        let masked = |n: u16, mask: u8| Recurrence { every: n, unit: RecurUnit::Week, weekdays: mask, from_completion: false };
        let (mut rule, time, mut n) = match w0 {
            "" => return None,
            "daily" => (simple(1, RecurUnit::Day), None, 1),
            "weekly" => (simple(1, RecurUnit::Week), None, 1),
            "monthly" => (simple(1, RecurUnit::Month), None, 1),
            "yearly" | "annually" => (simple(1, RecurUnit::Year), None, 1),
            "biweekly" | "fortnightly" => (simple(2, RecurUnit::Week), None, 1),
            "weekdays" => (masked(1, WEEKDAYS_MASK), None, 1),
            "weekends" => (masked(1, WEEKEND_MASK), None, 1),
            "every" | "each" => {
                let (r, t, m) = self.every_at(i + 1)?;
                (r, t, m + 1)
            }
            _ => {
                // "mondays and thursdays"
                weekday_plural(w0)?;
                let (mask, m) = self.weekday_list_at(i)?;
                (masked(1, mask), None, m)
            }
        };
        if matches!(self.w(i + n), "after" | "from")
            && matches!(self.w(i + n + 1), "completion" | "completed" | "done" | "finishing")
        {
            rule.from_completion = true;
            n += 2;
        }
        Some((rule, time, n))
    }

    fn every_at(&self, j: usize) -> Option<(Recurrence, Option<Part>, usize)> {
        let simple = |n: u16, u: RecurUnit| Recurrence::simple(n, u);
        let masked = |n: u16, mask: u8| Recurrence { every: n, unit: RecurUnit::Week, weekdays: mask, from_completion: false };
        let w0 = self.w(j);
        Some(match w0 {
            "" => return None,
            "day" => (simple(1, RecurUnit::Day), None, 1),
            "morning" => (simple(1, RecurUnit::Day), Part::from_word(w0), 1),
            "afternoon" => (simple(1, RecurUnit::Day), Part::from_word(w0), 1),
            "evening" => (simple(1, RecurUnit::Day), Part::from_word(w0), 1),
            "night" => (simple(1, RecurUnit::Day), Part::from_word(w0), 1),
            "weekday" | "weekdays" | "workday" | "workdays" => (masked(1, WEEKDAYS_MASK), None, 1),
            "weekend" | "weekends" => (masked(1, WEEKEND_MASK), None, 1),
            "week" => {
                let (mask, m) = self.on_days(j + 1);
                (masked(1, mask), None, 1 + m)
            }
            "month" => (simple(1, RecurUnit::Month), None, 1),
            "year" => (simple(1, RecurUnit::Year), None, 1),
            "other" => match self.w(j + 1) {
                "day" => (simple(2, RecurUnit::Day), None, 2),
                "week" => {
                    let (mask, m) = self.on_days(j + 2);
                    (masked(2, mask), None, 2 + m)
                }
                "month" => (simple(2, RecurUnit::Month), None, 2),
                "year" => (simple(2, RecurUnit::Year), None, 2),
                _ => {
                    let (mask, m) = self.weekday_list_at(j + 1)?;
                    (masked(2, mask), None, 1 + m)
                }
            },
            _ => {
                let word = amount(w0).filter(|n| *n >= 2.0 && n.fract() == 0.0).map(|n| n as u32);
                if let Some(nv) = num(w0).or(word) {
                    if !(1..=999).contains(&nv) {
                        return None;
                    }
                    let unit = match self.w(j + 1) {
                        "day" | "days" => RecurUnit::Day,
                        "week" | "weeks" => RecurUnit::Week,
                        "month" | "months" => RecurUnit::Month,
                        "year" | "years" => RecurUnit::Year,
                        _ => return None,
                    };
                    let mut rule = simple(nv as u16, unit);
                    let mut m = 2;
                    if unit == RecurUnit::Week {
                        let (mask, k) = self.on_days(j + 2);
                        rule.weekdays = mask;
                        m += k;
                    }
                    return Some((rule, None, m));
                }
                let (mask, m) = self.weekday_list_at(j)?;
                (masked(1, mask), None, m)
            }
        })
    }

    /// Optional "on <weekday list>" after "every N weeks".
    fn on_days(&self, k: usize) -> (u8, usize) {
        if self.w(k) == "on" {
            if let Some((mask, m)) = self.weekday_list_at(k + 1) {
                return (mask, m + 1);
            }
        }
        (0, 0)
    }

    /// "mon", "mon, wed and fri", "tue & thu", "mon/wed/fri".
    fn weekday_list_at(&self, j: usize) -> Option<(u8, usize)> {
        let mut mask = weekday_token_mask(self.w(j))?;
        let mut end = j + 1;
        // More days than two weeks have aren't a list; stopping keeps long lines cheap.
        for _ in 0..14 {
            let mut k = end;
            if matches!(self.w(k), "and" | "&" | "+" | "," | "/") {
                k += 1;
            }
            match weekday_token_mask(self.w(k)) {
                Some(m) => {
                    mask |= m;
                    end = k + 1;
                }
                None => break,
            }
        }
        Some((mask, end - j))
    }

    /// "dinner with Sam at 8", "movie fri 9:30": a word naming what happens
    /// then, but not "party supplies" or "dinner prep".
    fn hint(&self) -> Option<Part> {
        (0..self.toks.len()).find_map(|i| {
            let part = part_hint(self.w(i))?;
            // "meeting at 9 about the party"
            let back = |n: usize| i.checked_sub(n).map_or("", |k| self.w(k));
            let before = if matches!(back(1), "the" | "a" | "my" | "our") { back(2) } else { back(1) };
            if matches!(before, "about" | "for" | "of" | "before" | "after") {
                return None;
            }
            (self.w(i) == "wake" || self.phrase_ends(i + 1)).then_some(part)
        })
    }

    fn finish(mut self, input: &str) -> Parsed {
        let (today, now_t) = (self.today, self.now.time());
        match (self.out.due_time, self.part.or_else(|| self.hint())) {
            (None, _) => {
                self.out.due_time = self.part.map(Part::time);
                self.ranged = self.part.map(Part::lasts);
            }
            (Some(t), Some(part)) if self.guess => {
                self.guess = false;
                let (time, late) = part.settle(t);
                self.out.due_time = Some(time);
                if let Some(d) = self.out.due {
                    self.out.due = Some(part.settle_on(d, t, self.typed_at()).0);
                } else if let Some(rule) = self.out.recurrence.as_mut().filter(|r| late && r.weekdays != 0) {
                    // "every fri night at 1" is on Saturdays.
                    rule.weekdays = (rule.weekdays << 1 | rule.weekdays >> 6) & 0x7f;
                }
            }
            (Some(t), None) if self.guess && self.source != Source::Program && self.ranged.is_none() && t == hm(11, 59) => {
                self.out.due_time = Some(hm(23, 59));
            }
            _ => {}
        }
        if let (Some(d), Some(t)) = (self.out.due, self.out.due_time) {
            // Over, unless it is still going on.
            let over = (self.now - d.and_time(t)).num_minutes() >= i64::from(self.ranged.unwrap_or(0));
            if self.source != Source::Program && d == today && t < now_t && over {
                // Typed for later today: "today at 9" at 2 pm is 21:00.
                let evening = t.overflowing_add_signed(TimeDelta::hours(12)).0;
                if self.guess && self.ranged.is_none() && t.hour() < 12 && evening > now_t {
                    self.out.due_time = Some(evening);
                } else if self.plain_weekday {
                    // "friday 8am" on a Friday afternoon is next Friday.
                    self.out.due = Some(add_days(d, 7));
                }
            }
        }
        if self.out.due.is_none() && self.out.recurrence.is_none() && self.out.due_time.is_some() {
            self.out.due = self.title_day;
            // "monday after next at 5": without the day, the time says nothing.
            if self.vague_day && self.title_day.is_none() {
                self.out.due_time = None;
                self.give_back(Detail::Time);
            }
        }
        if self.out.due.is_none() {
            if let Some(rule) = self.out.recurrence {
                // First occurrence on/after today (or the start date) that is
                // not already over.
                let base = self.out.start.filter(|s| *s > today).unwrap_or(today);
                let mut d = base;
                if rule.unit == RecurUnit::Week && rule.weekdays != 0 {
                    d = (0..7u64)
                        .map(|k| add_days(base, k))
                        .find(|x| rule.weekdays & wd_bit(x.weekday()) != 0)
                        .unwrap_or(base);
                }
                // "gym mon wed weekly"
                if let (RecurUnit::Week, 0, Some(day)) = (rule.unit, rule.weekdays, self.title_day) {
                    d = d.max(day);
                }
                let over = |d: NaiveDate| d == today && self.out.due_time.is_some_and(|t| t <= now_t);
                if let Some(day) = self.out.month_day {
                    d = next_day_of_month(base, day).unwrap_or(base);
                    if over(d) {
                        d = next_day_of_month(add_days(d, 1), day).unwrap_or(d);
                    }
                } else if over(d) {
                    d = rule.next_after(d);
                }
                self.out.due = Some(d);
            } else if let Some(t) = self.out.due_time {
                let mut d = if t > now_t { today } else { add_days(today, 1) };
                if let Some(s) = self.out.start {
                    d = d.max(s);
                }
                self.out.due = Some(d);
            }
        }
        match self.rem {
            Some(Rem::Offset(m)) => self.out.reminder_offset_min = Some(m),
            Some(Rem::DayBefore) => self.out.reminder_offset_min = self.out.due.map(|_| 1440),
            Some(Rem::At(dt)) => self.out.reminder = Some(dt),
            Some(Rem::Parts(date, time)) => {
                let t = time.unwrap_or_else(|| hm(9, 0));
                let d = date
                    .or(self.out.due)
                    .unwrap_or_else(|| if t > now_t { today } else { add_days(today, 1) });
                self.out.reminder = Some(d.and_time(t));
                self.out.reminder_any_time = time.is_none() && d >= today;
            }
            Some(Rem::NightBefore) => {
                let night = |d: NaiveDate| d.pred_opt().map(|d| d.and_time(Part::Night.time()));
                self.out.reminder = self.out.due.and_then(night).filter(|at| *at > self.now);
            }
            Some(Rem::OnDue) => {
                let any_time = self.out.due_time.is_none() && self.out.due.is_some_and(|d| d >= today);
                let at = |d: NaiveDate| d.and_time(self.out.due_time.unwrap_or_else(|| hm(9, 0)));
                self.out.reminder = self.out.due.map(at).filter(|at| any_time || *at > self.now);
                self.out.reminder_any_time = any_time;
            }
            None => {}
        }
        if self.out.reminder.is_none() && self.out.reminder_offset_min.is_none() {
            self.give_back(Detail::Reminder);
        }
        self.out.title = self.title(input);
        self.out
    }

    fn title(&self, input: &str) -> String {
        let mut parts: Vec<(Kind, &str)> = Vec::with_capacity(self.toks.len());
        for t in self.toks.iter().filter(|t| !t.used) {
            match t.kind {
                Kind::Word | Kind::Open => parts.push((t.kind, t.raw)),
                Kind::Literal => {
                    let s = t.raw.trim();
                    if !s.is_empty() {
                        parts.push((t.kind, s));
                    }
                }
                Kind::List => parts.push((t.kind, t.full)),
                // Everything inside was understood: "(due friday)".
                Kind::Close if parts.last().is_some_and(|p| p.0 == Kind::Open) => {
                    parts.pop();
                }
                Kind::Close => parts.push((t.kind, t.raw)),
            }
        }
        let start = parts.iter().position(|p| !is_separator(p.1)).unwrap_or(parts.len());
        let end = parts.iter().rposition(|p| !is_separator(p.1)).map_or(start, |e| e + 1);
        let parts = &parts[start..end];
        let mut title = String::with_capacity(input.len());
        let mut prev = Kind::Open;
        for (kind, text) in parts {
            if prev != Kind::Open && *kind != Kind::Close {
                title.push(' ');
            }
            title.push_str(text);
            prev = *kind;
        }
        let last_is_word = prev == Kind::Word;
        if last_is_word {
            while title.ends_with([',', ';', ':']) {
                title.pop();
            }
        }
        let title = title.trim();
        if title.is_empty() {
            input.split_whitespace().collect::<Vec<_>>().join(" ")
        } else {
            title.to_string()
        }
    }
}

impl Parsed {
    /// Where the words behind `detail` are, in order.
    pub fn words_for(&self, detail: Detail) -> Vec<Range<usize>> {
        let mut found: Vec<_> = self.sources.iter().filter(|s| s.0 == detail).map(|s| s.1.clone()).collect();
        found.sort_by_key(|r| r.start);
        found
    }
}

/// `line` with the words at `ranges` in double quotes, so [`parse`] keeps
/// them in the title. Ranges are sorted and don't overlap.
pub fn keep_words(line: &str, ranges: &[Range<usize>]) -> String {
    let mut out = String::with_capacity(line.len() + 2 * ranges.len());
    let mut from = 0;
    for r in ranges {
        let (Some(before), Some(words)) = (line.get(from..r.start), line.get(r.clone())) else { continue };
        out.push_str(before);
        out.push('"');
        // `@"Two words"` can't nest its quotes.
        out.extend(words.chars().filter(|c| *c != '"'));
        out.push('"');
        from = r.end;
    }
    out.push_str(line.get(from..).unwrap_or_default());
    out
}

// ===========================================================================
// Applying a parse result
// ===========================================================================

/// Lower-cased chars of a name with `_` and `-` treated as spaces.
fn name_chars(s: &str) -> impl Iterator<Item = char> + '_ {
    s.trim().chars().map(|c| if c == '_' || c == '-' { ' ' } else { c }).flat_map(char::to_lowercase)
}

pub(crate) fn name_eq(a: &str, b: &str) -> bool {
    name_chars(a).eq(name_chars(b))
}

fn name_has_prefix(name: &str, prefix: &str) -> bool {
    let mut it = name_chars(name);
    name_chars(prefix).all(|c| it.next() == Some(c))
}

/// Resolve a typed list name: exact match first (case-insensitive,
/// `_`/`-` = space), then a unique prefix. `folder/list` narrows by folder.
/// Ties on an exact name go to the list shown first in the sidebar.
pub fn match_list(store: &TaskStore, name: &str) -> Option<Id> {
    let key = name.trim().trim_start_matches('@').trim();
    if key.is_empty() {
        return None;
    }
    let (folder_key, list_key) = match key.rsplit_once('/') {
        Some((f, l)) if !f.trim().is_empty() && !l.trim().is_empty() => (Some(f), l),
        _ => (None, key),
    };
    let folder_ok = |l: &crate::model::List, exact: bool| match folder_key {
        None => true,
        Some(fk) => l
            .folder
            .and_then(|f| store.folder(f))
            .is_some_and(|f| if exact { name_eq(&f.name, fk) } else { name_has_prefix(&f.name, fk) }),
    };
    // Sidebar order: top-level lists first, then folders in order.
    let rank = |l: &crate::model::List| {
        let folder_rank = l.folder.and_then(|f| store.folder(f)).map_or((0, 0, 0), |f| (1, f.order, f.id));
        (folder_rank, l.order, l.id)
    };
    let exact = store
        .lists
        .iter()
        .filter(|l| name_eq(&l.name, list_key) && folder_ok(l, true))
        .min_by_key(|l| rank(l));
    if let Some(l) = exact {
        return Some(l.id);
    }
    let mut found: Option<Id> = None;
    for l in store.lists.iter().filter(|l| name_has_prefix(&l.name, list_key) && folder_ok(l, false)) {
        if found.is_some() {
            return None; // ambiguous
        }
        found = Some(l.id);
    }
    found
}

/// Resolve a typed list name to where the task goes: a list as
/// [`match_list`] does, or, when none matches, `list/folder` for a folder
/// inside a list (an exact name first, then a unique start).
pub fn match_place(store: &TaskStore, name: &str) -> Option<TaskPlace> {
    let name = name.trim();
    // Else a list whose own name has the slash.
    let list = |name: &str| match_list(store, name).or_else(|| store.lists.iter().find(|l| name_eq(&l.name, name.trim())).map(|l| l.id));
    if let Some(list) = list(name) {
        return Some(TaskPlace::list(list));
    }
    // Any slash can be the one between them: names may have their own.
    name.rmatch_indices('/').find_map(|(i, _)| {
        let l = store.list(list(&name[..i])?)?;
        Some(TaskPlace { list: l.id, folder: Some(match_task_folder(l, &name[i + 1..])?) })
    })
}

/// The folder of `list` called `name`: an exact name first, then a unique start.
pub fn match_task_folder(list: &crate::model::List, name: &str) -> Option<Id> {
    if name.trim().is_empty() {
        return None;
    }
    if let Some(f) = list.folders.iter().find(|f| name_eq(&f.name, name)) {
        return Some(f.id);
    }
    let mut starts = list.folders.iter().filter(|f| name_has_prefix(&f.name, name));
    let found = starts.next()?;
    starts.next().is_none().then_some(found.id)
}

/// Where the quick-add bar puts a task that names no list: the folder it was
/// opened for in the list shown, else what the selection says.
fn quick_add_place(st: &AppState) -> TaskPlace {
    match (&st.selection, st.quick_add_folder) {
        (Selection::List(list), Some(f)) if st.store.task_folder(*list, f).is_some() => TaskPlace { list: *list, folder: Some(f) },
        _ => st.default_place_for_selection(),
    }
}

/// Selection-aware date default: Today/Upcoming views give undated tasks a
/// due date of today so they don't vanish from the view.
fn auto_due_today(st: &AppState, p: &Parsed) -> bool {
    p.due.is_none()
        && matches!(st.selection, Selection::Smart(Smart::Today | Smart::Upcoming))
        && p.start.is_none_or(|s| s <= st.today)
}

/// The reminder asked for in the text, which [`apply`] sets. Without one the
/// task gets the automatic reminder (`reminders::tick`).
fn resolve_reminder(
    st: &AppState,
    p: &Parsed,
    due: Option<NaiveDate>,
    due_time: Option<NaiveTime>,
) -> Option<NaiveDateTime> {
    if let Some(r) = p.reminder {
        // As below: a 9:00 nobody typed must not go off at once.
        return Some(if p.reminder_any_time { st.settings.upcoming_reminder(r, st.now) } else { r });
    }
    let delta = TimeDelta::try_minutes(i64::from(p.reminder_offset_min?))?;
    match due {
        // "remind 10m" without a typed date counts from now, even when the
        // current view gave the task a default due date.
        _ if p.due.is_none() => st.now.checked_add_signed(delta),
        Some(d) => {
            let due_dt = d.and_time(due_time.unwrap_or_else(|| hm(9, 0)));
            let early = due_dt.checked_sub_signed(delta)?;
            Some(match due_time {
                // 9:00 was not typed, so having passed it must not set the reminder off at once.
                None if d >= st.today => st.settings.upcoming_reminder(early, st.now),
                // Asked too late to come that early: remind when it is due.
                Some(_) if early <= st.now && due_dt > st.now => due_dt,
                _ => early,
            })
        }
        None => None,
    }
}

/// Where a task with this text goes. `Err` holds the fallback when the text
/// names a list that doesn't exist.
fn target_place(st: &AppState, parsed: &Parsed) -> Result<TaskPlace, TaskPlace> {
    match parsed.list.as_deref() {
        Some(name) => match_place(&st.store, name).ok_or_else(|| quick_add_place(st)),
        None => Ok(quick_add_place(st)),
    }
}

/// The task `parsed` describes in the current view, not yet in the store.
fn build(st: &AppState, parsed: &Parsed) -> Task {
    let today = st.today;
    let to = target_place(st, parsed).unwrap_or_else(|fallback| fallback);
    let title = if parsed.title.trim().is_empty() { "Untitled task" } else { parsed.title.trim() };
    let mut t = Task::new(draft::DRAFT_ID, to.list, title);
    t.folder = to.folder;
    t.due = parsed.due;
    t.due_time = parsed.due.and(parsed.due_time);
    t.start = parsed.start;
    t.priority = parsed.priority.unwrap_or_default();
    t.important = parsed.important;
    t.recurrence = parsed.recurrence;
    t.estimate_min = parsed.estimate_min;
    for tag in &parsed.tags {
        if !t.tags.iter().any(|x| tag_eq(x, tag)) {
            t.tags.push(tag.clone());
        }
    }
    if auto_due_today(st, parsed) {
        t.due = Some(today);
    }
    match &st.selection {
        Selection::Smart(Smart::Important) => t.important = true,
        Selection::Tag(tag) if !t.tags.iter().any(|x| tag_eq(x, tag)) => t.tags.push(tag.clone()),
        _ => {}
    }
    if t.recurrence.is_some() && t.due.is_none() {
        t.due = Some(today);
    }
    t.reminder = resolve_reminder(st, parsed, t.due, t.due_time);
    t
}

/// Put `t` in the store and toast where it went. Returns its id.
fn insert(st: &mut AppState, mut t: Task, parsed: &Parsed) -> Id {
    let today = st.today;
    let missing_list = target_place(st, parsed).is_err().then(|| parsed.list.clone()).flatten();
    let (due, due_time, repeats) = (t.due, t.due_time, t.recurrence.is_some());
    // The store gives it a place in its list and does the bookkeeping of a
    // task that starts out completed.
    t.order = 0;
    let status = std::mem::take(&mut t.status);
    let id = st.store.insert_task(t);
    if status != Status::Todo {
        st.store.set_status(id, status);
    }

    let to = st.store.task(id).map(Task::place).unwrap_or(quick_add_place(st));
    let mut msg = format!("Added to {}", st.store.place_name(to));
    if let Some(d) = due {
        msg.push_str(", due ");
        msg.push_str(&widgets::friendly_date(d, today));
        if let Some(tm) = due_time {
            msg.push(' ');
            msg.push_str(&widgets::friendly_time(tm));
        }
    }
    if repeats {
        msg.push_str(", repeats");
    }
    match missing_list {
        Some(name) => st.toast(format!("No list matches \u{201c}{name}\u{201d}. {msg}")),
        None => st.toast_ok(msg),
    }
    id
}

/// Build a task from `parsed`, insert it and toast where it went.
/// Returns the new task id.
pub fn apply(st: &mut AppState, parsed: Parsed) -> Id {
    let t = build(st, &parsed);
    insert(st, t, &parsed)
}

/// [`apply`] from outside the task views: the task goes to `place` (or the
/// list its text names, or the Inbox), whatever is on screen.
pub(crate) fn apply_to(st: &mut AppState, parsed: Parsed, place: Option<TaskPlace>) -> Id {
    let to = place.map_or(Selection::Smart(Smart::All), |p| Selection::List(p.list));
    let shown = std::mem::replace(&mut st.selection, to);
    let folder = std::mem::replace(&mut st.quick_add_folder, place.and_then(|p| p.folder));
    let id = apply(st, parsed);
    st.selection = shown;
    st.quick_add_folder = folder;
    id
}

// ===========================================================================
// UI
// ===========================================================================

/// Parse result cached in egui temp memory, keyed by text / minute / week start.
struct PreviewCache {
    text: String,
    minute: i64,
    monday: bool,
    parsed: Parsed,
}

fn cached_parse(ctx: &egui::Context, id: egui::Id, text: &str, now: NaiveDateTime, monday: bool) -> Arc<PreviewCache> {
    let minute = now.and_utc().timestamp().div_euclid(60);
    if let Some(c) = ctx.data(|d| d.get_temp::<Arc<PreviewCache>>(id)) {
        if c.text == text && c.minute == minute && c.monday == monday {
            return c;
        }
    }
    let c = Arc::new(PreviewCache { text: text.to_owned(), minute, monday, parsed: parse(text, now, monday) });
    ctx.data_mut(|d| d.insert_temp(id, Arc::clone(&c)));
    c
}

/// Human-friendly minutes: "45 min", "1h", "1h 30m", "2 days".
pub fn format_minutes(m: u32) -> String {
    if m < 60 {
        format!("{m} min")
    } else if m.is_multiple_of(1440) {
        let d = m / 1440;
        if d == 1 { "1 day".into() } else { format!("{d} days") }
    } else if m.is_multiple_of(60) {
        format!("{}h", m / 60)
    } else {
        format!("{}h {}m", m / 60, m % 60)
    }
}

/// The "Add a task…" bar shown above task views.
pub fn quick_add_bar(ui: &mut egui::Ui, st: &mut AppState) {
    let id = crate::split::id(QUICK_ADD_ID);
    let cache_id = id.with("preview");
    let ctx = ui.ctx().clone();
    // Read keys before the field handles them (Enter makes it drop focus;
    // Escape is processed raw because egui clears focus before widgets run).
    let had_focus = ctx.memory(|m| m.has_focus(id));
    let enter = had_focus && ui.input(|i| i.key_pressed(Key::Enter));
    let escape = ui.input(|i| {
        i.raw.events.iter().any(|e| matches!(e, egui::Event::Key { key: Key::Escape, pressed: true, .. }))
    });
    // Escape targets the field only if it owned focus when the key arrived,
    // that is, at the end of the previous frame.
    let owned_id = id.with("focused_last_frame");
    let owned_focus = ctx.data(|d| d.get_temp::<bool>(owned_id).unwrap_or(false));

    // Opened with a folder's +: say where the task goes.
    let place = quick_add_place(st);
    let hint = match place.folder.filter(|_| st.quick_add_folder.is_some()).and_then(|f| st.store.task_folder(place.list, f)) {
        Some(f) => format!("Add a task to {}\u{2026}", widgets::ellipsize(&f.name, 40)),
        None => HINT.to_owned(),
    };
    let mut add_clicked = false;
    let mut field: Option<egui::Response> = None;
    let mut change = None;
    let c = theme::current(ui);
    // The details stay while one is being picked: that takes the cursor out
    // of the field.
    let row_id = id.with("details");
    let row_used = ctx.data(|d| d.get_temp::<egui::Rect>(row_id)).is_some_and(|card| {
        let focused = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id));
        egui::Popup::is_any_open(&ctx)
            || ctx.pointer_latest_pos().is_some_and(|at| card.contains(at))
            || focused.is_some_and(|r| card.contains(r.rect.center()))
    });
    let mut open = had_focus || row_used;
    let card = textbox::card(ui, had_focus, |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), |ui| {
                if !st.quick_add_text.trim().is_empty() {
                    add_clicked = ui.add(widgets::primary(ui, "Add")).on_hover_text("Add task (Enter)").clicked();
                }
                let help = crate::icons::button(ui, crate::icons::Icon::Info, false, "Examples for dates, tags and repeating tasks");
                egui::Popup::menu(&help).show(syntax_help);
                let (now, monday) = (st.now, st.settings.week_starts_monday);
                let mut layouter = |ui: &egui::Ui, text: &dyn egui::TextBuffer, _wrap: f32| {
                    let text = text.as_str();
                    let cache = cached_parse(ui.ctx(), cache_id, text, now, monday);
                    let job = highlighted(ui, text, &cache.parsed, c.accent);
                    ui.fonts_mut(|f| f.layout_job(job))
                };
                let te = egui::TextEdit::singleline(&mut st.quick_add_text)
                    .layouter(&mut layouter)
                    .id(id)
                    .hint_text(hint)
                    .char_limit(MAX_INPUT_CHARS)
                    .frame(egui::Frame::NONE.inner_margin(egui::Margin { left: 29, right: 2, top: 5, bottom: 5 }))
                    .desired_width(ui.available_width());
                let response = ui.add(te);
                let center = egui::pos2(response.rect.left() + 13.0, response.rect.center().y);
                crate::icons::paint(ui.painter(), center, crate::icons::Icon::Plus, c.accent);
                field = Some(response);
            });
            let Some(resp) = &field else { return };
            open |= resp.has_focus() || !st.quick_add_text.trim().is_empty();
            if open {
                change = details_row(ui, st, cache_id, resp);
            }
        });
    if open {
        ctx.data_mut(|d| d.insert_temp(row_id, card.response.rect));
    } else {
        ctx.data_mut(|d| d.remove::<egui::Rect>(row_id));
    }
    let Some(resp) = field else { return };

    if st.focus_quick_add {
        resp.request_focus();
        st.focus_quick_add = false;
    }
    let has_focus = resp.has_focus();
    if escape && owned_focus && !has_focus {
        st.quick_add_text.clear();
        st.new_task = None;
        change = None;
        ctx.data_mut(|d| d.remove::<egui::Rect>(row_id));
        ctx.request_repaint(); // the panel was drawn already
    }
    ctx.data_mut(|d| d.insert_temp(owned_id, has_focus));
    let add_in_panel = st.new_task.as_mut().is_some_and(|new| std::mem::take(&mut new.add));
    if enter || add_clicked || add_in_panel {
        let text = st.quick_add_text.trim();
        if !text.is_empty() {
            let parsed = parse(text, st.now, st.settings.week_starts_monday);
            draft::add(&ctx, st, &parsed);
            st.quick_add_text.clear();
        }
        // Keep the cursor in the bar for rapid entry.
        resp.request_focus();
    }
    if st.quick_add_folder.is_some() && st.quick_add_text.is_empty() && st.new_task.is_none() && !resp.has_focus() {
        st.quick_add_folder = None;
    }

    if let Some(text) = change {
        st.quick_add_text = text;
        // Carry on typing at the end.
        let mut state = egui::text_edit::TextEditState::load(&ctx, id).unwrap_or_default();
        let end = egui::text::CCursor::new(st.quick_add_text.chars().count());
        state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
        state.store(&ctx, id);
        resp.request_focus();
    }
    if st.quick_add_text.trim().is_empty() {
        ctx.data_mut(|d| d.remove::<Arc<PreviewCache>>(cache_id));
        draft::sync(&ctx, st, None);
        back_to_draft(st, &resp);
    }
}

/// Under the text: a chip for each detail it sets, then a button for each of
/// the usual ones it doesn't. Returns the text changed by a click on either.
fn details_row(ui: &mut egui::Ui, st: &mut AppState, cache_id: egui::Id, resp: &egui::Response) -> Option<String> {
    let ctx = ui.ctx().clone();
    let cache = cached_parse(&ctx, cache_id, &st.quick_add_text, st.now, st.settings.week_starts_monday);
    let (chips, of) = if st.quick_add_text.trim().is_empty() {
        (Chips::Words, None)
    } else {
        draft::sync(&ctx, st, Some(&cache.parsed));
        back_to_draft(st, resp);
        draft::chips(st, &cache.parsed)
    };
    let shown = of.as_ref().unwrap_or(&cache.parsed);
    let mut change = None;
    ui.add_space(2.0);
    // A margin and not a space, so that further rows start in line.
    let row = egui::Frame::new().inner_margin(egui::Margin { left: 4, ..Default::default() });
    row.show(ui, |ui| ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
        if let Some(detail) = preview_chips(ui, st, shown, chips) {
            change = Some(keep_words(&st.quick_add_text, &shown.words_for(detail)));
        }
        if let Some((detail, words)) = detail_buttons(ui, st, shown) {
            change = Some(with_words(&st.quick_add_text, detail, &words, st.now, st.settings.week_starts_monday));
        }
    }));
    ui.add_space(4.0);
    change.filter(|text| text.chars().count() <= MAX_INPUT_CHARS)
}

/// `text` with the words for `detail` added, so that they set it whatever is
/// before them: "Prepare for tomorrow" is a title.
fn with_words(text: &str, detail: Detail, words: &str, now: NaiveDateTime, monday: bool) -> String {
    let text = text.trim();
    if words == "#" {
        return format!("{text} #").trim_start().to_owned(); // the name comes next
    }
    if text.is_empty() {
        return format!("{words} ");
    }
    // Ends in a space, ready for the next word.
    let ways = [format!("{text} {words} "), format!("{text} due {words} "), format!("{words} {text} ")];
    let sets = |line: &&String| {
        parse(line, now, monday).sources.iter().any(|s| s.0 == detail && line.get(s.1.clone()).is_some_and(|w| w.contains(words)))
    };
    ways.iter().find(sets).unwrap_or(&ways[0]).clone()
}

/// A date as typed in the box: "today", "oct 16", or "2028-01-03" when the
/// day and month alone would mean another year.
fn date_words(d: NaiveDate, today: NaiveDate) -> String {
    match (d - today).num_days() {
        0 => "today".into(),
        1 => "tomorrow".into(),
        2..=364 => d.format("%b %-d").to_string().to_lowercase(),
        _ => d.format("%Y-%m-%d").to_string(),
    }
}

/// The choices of the buttons under the box, with the words they type.
const TIMES: [u32; 5] = [9, 12, 15, 17, 20];
const PRIORITIES: [(Priority, &str); 3] = [(Priority::High, "!high"), (Priority::Medium, "!medium"), (Priority::Low, "!low")];
const REPEATS: [(&str, &str); 4] = [("Every day", "every day"), ("Weekdays", "every weekday"), ("Every week", "every week"), ("Every month", "every month")];

/// Buttons for the usual details that `p` leaves out and that weren't set in
/// the details panel. Each types its words, so using them shows how to do
/// without. Returns the words picked, and what they set.
fn detail_buttons(ui: &mut egui::Ui, st: &AppState, p: &Parsed) -> Option<(Detail, String)> {
    use crate::icons::Icon;
    let mut picked = None;
    let missing = |d: Detail| !p.sources.iter().any(|s| s.0 == d) && !st.new_task.as_ref().is_some_and(|new| new.set_by_hand(d));
    // The buttons are in a scope each, which doesn't wrap by itself.
    let make_room = |ui: &mut egui::Ui, name: &str| {
        let font = egui::TextStyle::Button.resolve(ui.style());
        let text = ui.painter().layout_no_wrap(name.to_owned(), font, egui::Color32::PLACEHOLDER).size().x;
        let needed = text + crate::icons::BOX + ui.spacing().icon_spacing + 2.0 * ui.spacing().button_padding.x + 2.0;
        if ui.available_size_before_wrap().x < needed {
            ui.end_row();
        }
    };
    let quiet = |ui: &mut egui::Ui| {
        let muted = ui.visuals().weak_text_color();
        let w = &mut ui.visuals_mut().widgets;
        (w.inactive.weak_bg_fill, w.inactive.bg_stroke) = (egui::Color32::TRANSPARENT, egui::Stroke::NONE);
        w.inactive.fg_stroke.color = muted;
    };
    let menu = |ui: &mut egui::Ui, icon: Icon, name: &str, detail: Detail, choices: &mut dyn Iterator<Item = (String, String)>| {
        let mut found = None;
        make_room(ui, name);
        let open = ui.scope(|ui| { quiet(ui); crate::icons::labeled_button(ui, icon, name) }).inner;
        egui::Popup::menu(&open).show(|ui| {
            widgets::menu(ui);
            for (label, words) in choices {
                if ui.button(label).clicked() {
                    found = Some((detail, words));
                }
            }
        });
        found
    };
    if missing(Detail::Due) {
        let mut date = None;
        make_room(ui, "Date");
        let monday = st.settings.week_starts_monday;
        let changed = ui.scope(|ui| { quiet(ui); widgets::date_picker_labeled(ui, "quick_add_date", "Date", &mut date, st.today, monday) }).inner;
        if let Some(d) = date.filter(|_| changed) {
            picked = Some((Detail::Due, date_words(d, st.today)));
        }
    }
    if missing(Detail::Time) {
        let mut times = TIMES.map(|h| widgets::friendly_time(hm(h, 0))).into_iter().map(|t| (t.clone(), t));
        picked = picked.or(menu(ui, Icon::Clock, "Time", Detail::Time, &mut times));
    }
    if missing(Detail::Priority) {
        let mut all = PRIORITIES.into_iter().map(|(p, w)| (p.label().to_owned(), w.to_owned()));
        picked = picked.or(menu(ui, Icon::Flag, "Priority", Detail::Priority, &mut all));
    }
    if missing(Detail::Repeat) {
        let mut all = REPEATS.into_iter().map(|(l, w)| (l.to_owned(), w.to_owned()));
        picked = picked.or(menu(ui, Icon::Repeat, "Repeat", Detail::Repeat, &mut all));
    }
    // Tags are named by typing: the menu starts one, or takes one in use. Not
    // one that can't be typed ("deep work"): the details panel has those.
    let mut tags = std::iter::once(("New tag".to_owned(), "#".to_owned())).chain(
        // Read only once the menu is open.
        std::iter::once(()).flat_map(|()| st.store.all_tags())
            .filter(|t| !p.tags.iter().any(|x| tag_eq(x, t)) && can_be_typed(t))
            .take(8)
            .map(|t| (format!("#{t}"), format!("#{t}"))),
    );
    picked.or(menu(ui, Icon::Hash, "Tag", Detail::Tag(p.tags.len()), &mut tags))
}

/// Whether `#tag` in the box means this tag, all of it.
fn can_be_typed(tag: &str) -> bool {
    tag_body(&format!("#{tag}")) == Some(tag)
}

/// Going back to the box brings back the task being typed, in place of one
/// that was opened from the list.
fn back_to_draft(st: &mut AppState, resp: &egui::Response) {
    if st.details_fit && (resp.changed() || resp.gained_focus()) && st.new_task.as_ref().is_some_and(|new| !new.closed) {
        st.selected_task = None;
    }
}

/// The line as typed, with the words that set a detail in `color`.
fn highlighted(ui: &egui::Ui, text: &str, parsed: &Parsed, color: egui::Color32) -> egui::text::LayoutJob {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let plain = egui::TextFormat::simple(font.clone(), ui.visuals().widgets.inactive.text_color());
    let found = egui::TextFormat::simple(font, color);
    let mut job = egui::text::LayoutJob {
        break_on_newline: false,
        keep_trailing_whitespace: true,
        ..Default::default()
    };
    let mut ranges: Vec<_> = parsed.sources.iter().map(|s| s.1.clone()).collect();
    ranges.sort_by_key(|r| (r.start, r.end));
    let mut from = 0;
    for r in ranges {
        let r = r.start.max(from)..r.end;
        let (Some(before), Some(words)) = (text.get(from..r.start), text.get(r.clone())) else { continue };
        job.append(before, 0.0, plain.clone());
        job.append(words, 0.0, found.clone());
        from = r.end;
    }
    job.append(text.get(from..).unwrap_or_default(), 0.0, plain);
    job
}

/// A chip for one recognised detail. When it came from typed words, a click
/// puts them back in the title; returns whether that was asked for.
fn chip(ui: &mut egui::Ui, p: &Parsed, detail: Detail, text: &str, color: egui::Color32, tip: impl Into<egui::WidgetText>) -> bool {
    chip_filled(ui, p, detail, text, (color, color.gamma_multiply(0.15)), tip)
}

/// [`chip`] with its own text and background colours.
fn chip_filled(
    ui: &mut egui::Ui,
    p: &Parsed,
    detail: Detail,
    text: &str,
    (color, fill): (egui::Color32, egui::Color32),
    tip: impl Into<egui::WidgetText>,
) -> bool {
    if !p.sources.iter().any(|s| s.0 == detail) {
        widgets::pill_filled(ui, text, color, fill).on_hover_text(tip);
        return false;
    }
    let tip = tip.into();
    let shown = widgets::pill_with_room(ui, text, color, fill, 11);
    let cross = egui::pos2(shown.rect.right() - 10.0, shown.rect.center().y);
    crate::icons::paint_sized(ui.painter(), cross, crate::icons::Icon::Close, color, 10.0);
    let response = ui.interact(shown.rect, shown.id.with("undo"), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{text}: keep in the title"))
    });
    if response.hovered() || response.has_focus() {
        let stroke = egui::Stroke::new(1.0, color);
        ui.painter().rect_stroke(shown.rect, 8.0, stroke, egui::StrokeKind::Inside);
    }
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_ui(|ui| {
        ui.label(tip);
        ui.weak("Click to keep these words in the title instead");
    });
    response.clicked()
}

/// Live chips showing what the parser understood, or the task it became.
/// Returns the detail whose words should go back to the title, when its chip
/// was clicked.
fn preview_chips(ui: &mut egui::Ui, st: &AppState, p: &Parsed, chips: Chips) -> Option<Detail> {
    let mut undo = None;
    // The panel shows the title, so the chips leave it out.
    let panel = chips == Chips::Words;
    // What the view adds; the other two have it already.
    let defaults = chips == Chips::Text;
    let pal = theme::palette(ui, &st.settings);
    let today = st.today;
    if panel && p.sources.is_empty() {
        return None;
    }
    // Not when it is the whole text, just above.
    if !panel && p.title != st.quick_add_text.trim() {
        ui.label(RichText::new(widgets::ellipsize(&p.title, 80)).color(pal.muted).italics())
            .on_hover_text("Title");
    }

    // Destination list.
    match p.list.as_deref() {
        Some(name) => match match_place(&st.store, name).and_then(|to| st.store.list(to.list).map(|l| (to, l))) {
            Some((to, l)) => {
                let label = format!("@{}", st.store.place_name(to));
                if chip(ui, p, Detail::List, &label, theme::rgb(l.color), "List") {
                    undo = Some(Detail::List);
                }
            }
            None => {
                let fallback = st.store.place_name(quick_add_place(st));
                let tip = format!("No list matches; the task will go to {fallback}");
                if chip(ui, p, Detail::List, &format!("@{name} not found"), pal.warn, tip) {
                    undo = Some(Detail::List);
                }
            }
        },
        None if panel => {}
        None => {
            let to = if let Chips::Task(to) = chips { to } else { quick_add_place(st) };
            widgets::pill(ui, &st.store.place_name(to), pal.muted).on_hover_text("List (type @name to choose)");
        }
    }

    let due = p.due.or((defaults && auto_due_today(st, p)).then_some(today));
    if let Some(d) = due {
        let s = format!("\u{1f4c5} {}", widgets::friendly_date(d, today));
        let days = (d - today).num_days();
        let color = if days < 0 {
            pal.danger
        } else if days == 0 {
            pal.ok
        } else if days <= 2 {
            pal.warn
        } else {
            pal.accent
        };
        if chip(ui, p, Detail::Due, &s, color, format!("Due {}", d.format("%A, %B %-d, %Y"))) {
            undo = Some(Detail::Due);
        }
        if let Some(t) = p.due_time {
            if chip(ui, p, Detail::Time, &widgets::friendly_time(t), color, "Due time") {
                undo = Some(Detail::Time);
            }
        }
    }
    if let Some(s) = p.start {
        let label = format!("\u{23f3} Starts {}", widgets::friendly_date(s, today));
        if chip(ui, p, Detail::Start, &label, pal.muted, "Hidden from Today / Upcoming until this date") {
            undo = Some(Detail::Start);
        }
    }
    if let Some(pr) = p.priority.filter(|pr| *pr != Priority::None) {
        if chip(ui, p, Detail::Priority, &format!("\u{2691} {}", pr.label()), widgets::priority_color(pr, &pal), "Priority") {
            undo = Some(Detail::Priority);
        }
    }
    let important = p.important || (defaults && matches!(st.selection, Selection::Smart(Smart::Important)));
    if important && chip(ui, p, Detail::Important, "\u{2605} Important", pal.warn, "Important") {
        undo = Some(Detail::Important);
    }
    let bg = theme::current(ui).base;
    for (i, tag) in p.tags.iter().enumerate() {
        let colors = crate::views::tags::colors(&st.store, tag, bg);
        if chip_filled(ui, p, Detail::Tag(i), &format!("#{tag}"), colors, "Tag") {
            undo = Some(Detail::Tag(i));
        }
    }
    if let Selection::Tag(tag) = &st.selection {
        if defaults && !p.tags.iter().any(|x| tag_eq(x, tag)) {
            let (text, fill) = crate::views::tags::colors(&st.store, tag, bg);
            widgets::pill_filled(ui, &format!("#{tag}"), text, fill).on_hover_text("Added from the current tag view");
        }
    }
    if let Some(r) = p.recurrence {
        if chip(ui, p, Detail::Repeat, &format!("\u{1f501} {}", r.describe()), pal.accent, "Repeats") {
            undo = Some(Detail::Repeat);
        }
    }
    let reminder = resolve_reminder(st, p, due, due.and(p.due_time));
    if let Some(r) = reminder {
        let at_due = due.map(|d| d.and_time(p.due_time.unwrap_or_else(|| hm(9, 0))));
        let label = match (p.reminder, p.reminder_offset_min) {
            (None, Some(m)) if p.due_time.is_some() && at_due != Some(r) => format!("\u{23f0} {} before", format_minutes(m)),
            _ => format!("\u{23f0} {} {}", widgets::friendly_date(r.date(), today), widgets::friendly_time(r.time())),
        };
        let tip = format!("Reminder at {} {}", r.date().format("%a %b %-d"), widgets::friendly_time(r.time()));
        if chip(ui, p, Detail::Reminder, &label, pal.warn, tip) {
            undo = Some(Detail::Reminder);
        }
    }
    if let Some(m) = p.estimate_min {
        if chip(ui, p, Detail::Estimate, &format!("\u{23f1} ~{}", format_minutes(m)), pal.muted, "Estimated effort") {
            undo = Some(Detail::Estimate);
        }
    }
    undo
}

const HELP_ROWS: &[(&str, &str)] = &[
    ("tomorrow  fri  next mon  dec 5  12/24  in 3 days", "Due date"),
    ("next week  weekend  the 15th  end of week  a week from fri", "Due date"),
    ("5pm  17:30  fri 5  noon  tonight at 8  fri night  eod", "Time"),
    ("4-5pm   from 3:30 to 5   for 30 min", "Time and length"),
    ("!1 !2 !3   p1   !high   !!!   high priority", "Priority"),
    ("*  or  !important", "Important"),
    ("#english", "Tag"),
    ("@school   @\"Computer Science\"", "List"),
    ("@school/tests", "Folder in a list"),
    ("every day  every mon, wed  weekdays  every 15th", "Repeat"),
    ("remind 30m   remind at 4pm   remind tomorrow 9am", "Reminder"),
    ("start mon   defer next week", "Start (hidden until)"),
    ("~45m   ~1.5h", "Estimate"),
    ("\"next week\"", "Kept in the title"),
];

fn syntax_help(ui: &mut egui::Ui) {
    ui.set_max_width(460.0);
    ui.label(RichText::new("Quick-add syntax").strong());
    ui.add_space(4.0);
    egui::Grid::new("tempo.quick_add.help").num_columns(2).spacing([16.0, 4.0]).striped(true).show(ui, |ui| {
        for (example, meaning) in HELP_ROWS {
            ui.label(RichText::new(*example).monospace());
            ui.label(*meaning);
            ui.end_row();
        }
    });
    ui.add_space(6.0);
    ui.weak("Recognised words are coloured and leave the title. Click a detail under the text to put its words back.");
    ui.weak("Enter adds the task and keeps the cursor here; Esc clears.");
    ui.weak("Example: Essay draft fri 5pm !high #english every week remind 1h");
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod phrases;

#[cfg(test)]
mod tests {
    use super::*;

    /// Friday 2026-11-20, 10:00.
    fn now() -> NaiveDateTime {
        d(2026, 11, 20).and_hms_opt(10, 0, 0).unwrap()
    }
    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }
    fn t(h: u32, m: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(h, m, 0).unwrap()
    }
    fn p(s: &str) -> Parsed {
        parse(s, now(), true)
    }

    /// What the buttons under the box type is read as what they are named.
    #[test]
    fn picked_details_are_set_whatever_the_title_ends_with() {
        for title in ["", "Essay draft", "Prepare for", "Email after", "Notes from", "Read until", "Call before", "Meet at", "Chapter", "Due", "Pay rent every"] {
            for days in [0, 1, 2, 9, 400] {
                let day = now().date() + TimeDelta::days(days);
                let line = with_words(title, Detail::Due, &date_words(day, now().date()), now(), true);
                assert_eq!(p(&line).due, Some(day), "{line}");
            }
            for h in TIMES {
                let line = with_words(title, Detail::Time, &widgets::friendly_time(hm(h, 0)), now(), true);
                assert_eq!(p(&line).due_time, Some(t(h, 0)), "{line}");
            }
            for (level, words) in PRIORITIES {
                let line = with_words(title, Detail::Priority, words, now(), true);
                assert_eq!(p(&line).priority, Some(level), "{line}");
            }
            for (_, words) in REPEATS {
                let line = with_words(title, Detail::Repeat, words, now(), true);
                assert!(p(&line).recurrence.is_some(), "{line}");
            }
        }
        assert_eq!(with_words("Essay draft", Detail::Due, "tomorrow", now(), true), "Essay draft tomorrow ");
        assert_eq!(with_words("Essay", Detail::Tag(0), "#", now(), true), "Essay #");
    }

    #[test]
    fn only_tags_that_can_be_typed_are_offered() {
        assert!(can_be_typed("exam") && can_be_typed("Exam-2"));
        assert!(!can_be_typed("deep work") && !can_be_typed("C++"));
    }

    /// The card stays inside a narrow window, with the buttons on more rows.
    #[test]
    fn the_detail_buttons_wrap() {
        let ctx = egui::Context::default();
        let dir = std::env::temp_dir().join(format!("magnetite-add-wrap-{}", std::process::id()));
        let mut st = AppState::new(crate::storage::Storage::new(dir.clone()));
        for width in [150.0, 200.0, 260.0, 600.0] {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 600.0))), ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                let resp = ui.label("");
                details_row(ui, &mut st, egui::Id::new("cache"), &resp);
                assert!(ui.min_rect().right() <= width, "{} in {width}", ui.min_rect().right());
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_detail_buttons_type_words_that_are_understood() {
        for clock_24h in [false, true] {
            widgets::set_clock_24h(clock_24h);
            for h in TIMES {
                let q = p(&format!("Essay draft {}", widgets::friendly_time(hm(h, 0))));
                assert_eq!((q.title.as_str(), q.due_time), ("Essay draft", Some(t(h, 0))));
            }
        }
        widgets::set_clock_24h(false);
        for (level, words) in PRIORITIES {
            let q = p(&format!("Essay draft {words}"));
            assert_eq!((q.title.as_str(), q.priority), ("Essay draft", Some(level)));
        }
        for (_, words) in REPEATS {
            let q = p(&format!("Essay draft {words}"));
            assert!(q.title == "Essay draft" && q.recurrence.is_some(), "{words}");
        }
        let today = now().date();
        for days in [0, 1, 2, 5, 40, 200, 364, 365, 366, 800, -1, -30] {
            let day = today + TimeDelta::days(days);
            let q = p(&format!("Essay draft {}", date_words(day, today)));
            assert_eq!((q.title.as_str(), q.due), ("Essay draft", Some(day)), "{days}");
        }
    }
    fn p_sun(s: &str) -> Parsed {
        parse(s, now(), false)
    }
    fn due(s: &str) -> Option<NaiveDate> {
        p(s).due
    }

    #[test]
    fn a_folder_in_a_list_is_named_after_a_slash() {
        let mut s = TaskStore::with_defaults();
        let calc = s.add_list("AP Calc", None);
        let tests = s.add_task_folder(calc, "Tests").unwrap();
        let work = s.add_task_folder(calc, "Homework").unwrap();
        s.add_task_folder(calc, "Home reading").unwrap();
        let at = |f| Some(TaskPlace { list: calc, folder: Some(f) });
        assert_eq!(match_place(&s, "ap calc/tests"), at(tests));
        assert_eq!(match_place(&s, "ap/te"), at(tests));
        assert_eq!(match_place(&s, "ap/homew"), at(work));
        assert_eq!(match_place(&s, "ap/home"), None, "two folders start that way");
        assert_eq!(match_place(&s, "ap/"), None);
        assert_eq!(match_place(&s, "ap/labs"), None);
        assert_eq!(match_place(&s, "ap calc"), Some(TaskPlace::list(calc)));
        // A list whose own name has a slash still wins.
        let slash = s.add_list("AP Calc/Tests", None);
        assert_eq!(match_place(&s, "ap calc/tests"), Some(TaskPlace::list(slash)));
        // So does one with a folder in it, and a folder's name can have one too.
        let bc = s.add_list("BC/Calc", None);
        let (quiz, labs) = (s.add_task_folder(bc, "Quizzes").unwrap(), s.add_task_folder(calc, "Labs/Old").unwrap());
        assert_eq!(match_place(&s, "bc/calc"), Some(TaskPlace::list(bc)));
        assert_eq!(match_place(&s, "bc/calc/quizzes"), Some(TaskPlace { list: bc, folder: Some(quiz) }));
        assert_eq!(match_place(&s, "ap calc/labs/old"), at(labs));
        assert_eq!(p("Unit 3 @ap/tests").list.as_deref(), Some("ap/tests"));
    }

    #[test]
    fn fixed_now_is_friday() {
        assert_eq!(now().date().weekday(), Weekday::Fri);
    }

    #[test]
    fn relative_words() {
        assert_eq!(due("x today"), Some(d(2026, 11, 20)));
        assert_eq!(due("x tod"), Some(d(2026, 11, 20)));
        assert_eq!(due("x tomorrow"), Some(d(2026, 11, 21)));
        assert_eq!(due("x tmr"), Some(d(2026, 11, 21)));
        assert_eq!(due("x tmrw"), Some(d(2026, 11, 21)));
        assert_eq!(due("x tom"), Some(d(2026, 11, 21)));
        assert_eq!(due("x day after tomorrow"), Some(d(2026, 11, 22)));
        assert_eq!(p("x day after tomorrow").title, "x");
        let r = p("Party tonight");
        assert_eq!((r.due, r.due_time, r.title.as_str()), (Some(d(2026, 11, 20)), Some(t(20, 0)), "Party"));
        let r = p("Party tonight 9pm");
        assert_eq!((r.due, r.due_time), (Some(d(2026, 11, 20)), Some(t(21, 0))));
        let r = p("Party 9pm tonight");
        assert_eq!((r.due, r.due_time), (Some(d(2026, 11, 20)), Some(t(21, 0))));
    }

    #[test]
    fn weekdays_next_occurrence_today_counts() {
        assert_eq!(due("x mon"), Some(d(2026, 11, 23)));
        assert_eq!(due("x tue"), Some(d(2026, 11, 24)));
        assert_eq!(due("x tues"), Some(d(2026, 11, 24)));
        assert_eq!(due("x wed"), Some(d(2026, 11, 25)));
        assert_eq!(due("x thu"), Some(d(2026, 11, 26)));
        assert_eq!(due("x thur"), Some(d(2026, 11, 26)));
        assert_eq!(due("x thurs"), Some(d(2026, 11, 26)));
        assert_eq!(due("x fri"), Some(d(2026, 11, 20)));
        assert_eq!(due("x friday"), Some(d(2026, 11, 20)));
        assert_eq!(due("x sat"), Some(d(2026, 11, 21)));
        assert_eq!(due("x sun"), Some(d(2026, 11, 22)));
        assert_eq!(due("x Sunday"), Some(d(2026, 11, 22)));
        assert_eq!(due("x WEDNESDAY"), Some(d(2026, 11, 25)));
        assert_eq!(due("x this wed"), Some(d(2026, 11, 25)));
        assert_eq!(p("x this wed").title, "x");
    }

    #[test]
    fn next_weekday_rule() {
        // Monday-start weeks: this week is Mon 16 – Sun 22; next week 23 – 29.
        assert_eq!(due("x next mon"), Some(d(2026, 11, 23)));
        assert_eq!(due("x next fri"), Some(d(2026, 11, 27)));
        assert_eq!(due("x next sat"), Some(d(2026, 11, 28)));
        assert_eq!(due("x next sun"), Some(d(2026, 11, 29)));
        // Sunday-start weeks: this week Sun 15 – Sat 21; next week Sun 22 – Sat 28.
        assert_eq!(p_sun("x next sun").due, Some(d(2026, 11, 22)));
        assert_eq!(p_sun("x next mon").due, Some(d(2026, 11, 23)));
        assert_eq!(p_sun("x next sat").due, Some(d(2026, 11, 28)));
        assert_eq!(p("x next mon").title, "x");
    }

    #[test]
    fn next_week_month_year_weekend() {
        assert_eq!(due("x next week"), Some(d(2026, 11, 23)));
        assert_eq!(p_sun("x next week").due, Some(d(2026, 11, 22)));
        assert_eq!(due("x next month"), Some(d(2026, 12, 1)));
        assert_eq!(due("x next year"), Some(d(2027, 1, 1)));
        assert_eq!(due("x weekend"), Some(d(2026, 11, 21)));
        assert_eq!(due("x this weekend"), Some(d(2026, 11, 21)));
        assert_eq!(due("x next weekend"), Some(d(2026, 11, 28)));
        // From a Sunday the weekend is today.
        let sunday = d(2026, 11, 22).and_hms_opt(8, 0, 0).unwrap();
        assert_eq!(parse("x weekend", sunday, true).due, Some(d(2026, 11, 22)));
        assert_eq!(parse("x next weekend", sunday, true).due, Some(d(2026, 11, 28)));
        // next month from Jan 31 is Feb 1.
        let jan31 = d(2027, 1, 31).and_hms_opt(8, 0, 0).unwrap();
        assert_eq!(parse("x next month", jan31, true).due, Some(d(2027, 2, 1)));
    }

    #[test]
    fn in_n_units() {
        assert_eq!(due("x in 3 days"), Some(d(2026, 11, 23)));
        assert_eq!(due("x in 1 day"), Some(d(2026, 11, 21)));
        assert_eq!(due("x in a week"), Some(d(2026, 11, 27)));
        assert_eq!(due("x in 2 weeks"), Some(d(2026, 12, 4)));
        assert_eq!(due("x in 1 month"), Some(d(2026, 12, 20)));
        assert_eq!(due("x in 3 months"), Some(d(2027, 2, 20)));
        assert_eq!(due("x in 2 years"), Some(d(2028, 11, 20)));
        assert_eq!(due("x in a year"), Some(d(2027, 11, 20)));
        assert_eq!(due("x in 3d"), Some(d(2026, 11, 23)));
        assert_eq!(due("x in 2w"), Some(d(2026, 12, 4)));
        let r = p("x in 2 hours");
        assert_eq!((r.due, r.due_time), (Some(d(2026, 11, 20)), Some(t(12, 0))));
        let r = p("x in 30 min");
        assert_eq!((r.due, r.due_time), (Some(d(2026, 11, 20)), Some(t(10, 30))));
        let r = p("x in half an hour");
        assert_eq!((r.due, r.due_time, r.title.as_str()), (Some(d(2026, 11, 20)), Some(t(10, 30)), "x"));
        let r = p("x in 15 hours");
        assert_eq!((r.due, r.due_time), (Some(d(2026, 11, 21)), Some(t(1, 0))));
        assert_eq!(p("x in 3 days").title, "x");
        // Not a date: stays in the title.
        let r = p("Check in with Sam");
        assert_eq!((r.title.as_str(), r.due), ("Check in with Sam", None));
        assert_eq!(p("Sleep in 5").title, "Sleep in 5");
        // Absurd values don't panic.
        assert_eq!(p("x in 999999999 years").due, None);
        assert_eq!(p("x in 999999 days").due, None);
    }

    #[test]
    fn iso_and_us_dates() {
        assert_eq!(due("x 2026-12-01"), Some(d(2026, 12, 1)));
        assert_eq!(due("x 2025-01-01"), Some(d(2025, 1, 1)), "explicit past year is kept");
        assert_eq!(due("x 2026-2-30"), None);
        assert_eq!(due("x 12/5"), Some(d(2026, 12, 5)));
        assert_eq!(due("x 11/20"), Some(d(2026, 11, 20)), "today is not past");
        assert_eq!(due("x 11/19"), Some(d(2027, 11, 19)), "past -> next year");
        assert_eq!(due("x 1/2"), Some(d(2027, 1, 2)));
        assert_eq!(due("x 12/5/27"), Some(d(2027, 12, 5)));
        assert_eq!(due("x 12/5/2028"), Some(d(2028, 12, 5)));
        assert_eq!(due("x 2027/3/4"), Some(d(2027, 3, 4)));
        assert_eq!(due("x 2/29"), Some(d(2028, 2, 29)), "next leap year");
        let r = p("Odds 50/50");
        assert_eq!((r.title.as_str(), r.due), ("Odds 50/50", None));
        assert_eq!(due("x 13/1"), None);
        assert_eq!(due("x 2/30"), None);
        assert_eq!(due("x 1/2/3/4"), None);
        assert_eq!(due("x 0001-01-01"), None, "absurd years are not dates");
        assert_eq!(due("x 1/1/0000"), None);
        assert_eq!(due("x 0000/1/1"), None);
    }

    #[test]
    fn month_names() {
        assert_eq!(due("x dec 5"), Some(d(2026, 12, 5)));
        assert_eq!(due("x december 5th"), Some(d(2026, 12, 5)));
        assert_eq!(due("x Dec. 5"), Some(d(2026, 12, 5)));
        assert_eq!(due("x 5 dec"), Some(d(2026, 12, 5)));
        assert_eq!(due("x 5th of december"), Some(d(2026, 12, 5)));
        assert_eq!(due("x 1st jan"), Some(d(2027, 1, 1)));
        assert_eq!(due("x jan 3"), Some(d(2027, 1, 3)), "past -> next year");
        assert_eq!(due("x nov 20"), Some(d(2026, 11, 20)));
        assert_eq!(due("x dec 5 2027"), Some(d(2027, 12, 5)));
        assert_eq!(due("x december 5, 2027"), Some(d(2027, 12, 5)));
        assert_eq!(due("x 5 dec 2027"), Some(d(2027, 12, 5)));
        assert_eq!(due("x feb 29"), Some(d(2028, 2, 29)));
        assert_eq!(p("Lunch on 5th of december").title, "Lunch");
        // A month without a day is just a word.
        let r = p("I may call");
        assert_eq!((r.title.as_str(), r.due), ("I may call", None));
        assert_eq!(due("x feb 30"), None);
    }

    #[test]
    fn connectors_are_removed_with_the_date() {
        let r = p("Submit essay by fri");
        assert_eq!((r.title.as_str(), r.due), ("Submit essay", Some(d(2026, 11, 20))));
        let r = p("Lunch on dec 5");
        assert_eq!((r.title.as_str(), r.due), ("Lunch", Some(d(2026, 12, 5))));
        let r = p("Essay due tomorrow");
        assert_eq!((r.title.as_str(), r.due), ("Essay", Some(d(2026, 11, 21))));
        let r = p("Essay due on mon");
        assert_eq!((r.title.as_str(), r.due), ("Essay", Some(d(2026, 11, 23))));
        let r = p("Call mom tomorrow at 5pm");
        assert_eq!((r.title.as_str(), r.due, r.due_time), ("Call mom", Some(d(2026, 11, 21)), Some(t(17, 0))));
        // Connector without a date stays.
        assert_eq!(p("Turn the heater on").title, "Turn the heater on");
        assert_eq!(p("Meet Sam at the cafe").title, "Meet Sam at the cafe");
        assert_eq!(p("Essay due").title, "Essay due");
    }

    #[test]
    fn times() {
        let tm = |s: &str| {
            let r = p(s);
            (r.due, r.due_time)
        };
        let today = Some(d(2026, 11, 20));
        let tomorrow = Some(d(2026, 11, 21));
        assert_eq!(tm("x 5pm"), (today, Some(t(17, 0))));
        assert_eq!(tm("x 5 pm"), (today, Some(t(17, 0))));
        assert_eq!(tm("x 5:30pm"), (today, Some(t(17, 30))));
        assert_eq!(tm("x 5.30pm"), (today, Some(t(17, 30))));
        assert_eq!(tm("x 5:30 p.m."), (today, Some(t(17, 30))));
        assert_eq!(tm("x 17:00"), (today, Some(t(17, 0))));
        assert_eq!(tm("x 9am"), (tomorrow, Some(t(9, 0))), "past -> tomorrow");
        assert_eq!(tm("x 10am"), (tomorrow, Some(t(10, 0))), "now is not 'still ahead'");
        assert_eq!(tm("x 10:01am"), (today, Some(t(10, 1))));
        assert_eq!(tm("x 12am"), (tomorrow, Some(t(0, 0))));
        assert_eq!(tm("x 12pm"), (today, Some(t(12, 0))));
        assert_eq!(tm("x noon"), (today, Some(t(12, 0))));
        assert_eq!(tm("x midnight"), (today, Some(t(23, 59))));
        assert_eq!(tm("x morning"), (tomorrow, Some(t(9, 0))));
        assert_eq!(tm("x afternoon"), (today, Some(t(14, 0))));
        assert_eq!(tm("x evening"), (today, Some(t(18, 0))));
        assert_eq!(tm("x this evening"), (today, Some(t(18, 0))));
        assert_eq!(tm("x tomorrow morning"), (tomorrow, Some(t(9, 0))));
        assert_eq!(tm("x tomorrow 9am"), (tomorrow, Some(t(9, 0))));
        assert_eq!(tm("x 9am tomorrow"), (tomorrow, Some(t(9, 0))));
        assert_eq!(tm("x today 9am"), (today, Some(t(9, 0))), "explicit date is kept");
        assert_eq!(tm("x @5pm"), (today, Some(t(17, 0))));
        assert_eq!(tm("x @17:00"), (today, Some(t(17, 0))));
        assert_eq!(tm("x @5"), (today, Some(t(17, 0))));
        // A lone "@" before a time works like "at".
        let r = p("x fri @ 5pm");
        assert_eq!((r.title.as_str(), r.due, r.due_time), ("x", Some(d(2026, 11, 20)), Some(t(17, 0))));
        assert_eq!(p("x @ 5").due_time, Some(t(17, 0)));
        assert_eq!(p("Meet @ the cafe").title, "Meet @ the cafe");
    }

    #[test]
    fn bare_hour_rule() {
        let tt = |s: &str| p(s).due_time;
        assert_eq!(tt("x at 1"), Some(t(13, 0)));
        assert_eq!(tt("x at 5"), Some(t(17, 0)));
        assert_eq!(tt("x at 7"), Some(t(19, 0)));
        assert_eq!(tt("x at 8"), Some(t(8, 0)));
        assert_eq!(tt("x at 11"), Some(t(11, 0)));
        assert_eq!(tt("x at 12"), Some(t(12, 0)));
        assert_eq!(tt("x at 0"), Some(t(0, 0)));
        assert_eq!(tt("x at 17"), Some(t(17, 0)));
        assert_eq!(tt("x at 07"), Some(t(7, 0)));
        assert_eq!(tt("x at 5 pm"), Some(t(17, 0)));
        assert_eq!(tt("x at 24"), None);
        assert_eq!(tt("x 5:30"), Some(t(17, 30)));
        assert_eq!(tt("x 9:30"), Some(t(9, 30)));
        assert_eq!(tt("x 07:30"), Some(t(7, 30)));
        assert_eq!(tt("x 12:15"), Some(t(12, 15)));
        assert_eq!(tt("x 0:30"), Some(t(0, 30)));
        // Plain numbers without "at" are not times.
        let r = p("Read chapter 5");
        assert_eq!((r.title.as_str(), r.due_time), ("Read chapter 5", None));
        assert_eq!(p("Score 3:1").due_time, None);
        assert_eq!(p("Costs 5.30").due_time, None);
        assert_eq!(p("x 13pm").due_time, None);
        assert_eq!(p("x 5:75pm").due_time, None);
        assert_eq!(p("x at 5").title, "x");
    }

    #[test]
    fn priorities() {
        let pr = |s: &str| p(s).priority;
        assert_eq!(pr("x !1"), Some(Priority::High));
        assert_eq!(pr("x !2"), Some(Priority::Medium));
        assert_eq!(pr("x !3"), Some(Priority::Low));
        assert_eq!(pr("x p1"), Some(Priority::High));
        assert_eq!(pr("x P2"), Some(Priority::Medium));
        assert_eq!(pr("x p3"), Some(Priority::Low));
        assert_eq!(pr("x p4"), Some(Priority::None));
        assert_eq!(pr("x !high"), Some(Priority::High));
        assert_eq!(pr("x !med"), Some(Priority::Medium));
        assert_eq!(pr("x !medium"), Some(Priority::Medium));
        assert_eq!(pr("x !low"), Some(Priority::Low));
        assert_eq!(pr("x !!!"), Some(Priority::High));
        assert_eq!(pr("x !!"), Some(Priority::Medium));
        assert_eq!(pr("x !"), Some(Priority::Low));
        assert_eq!(pr("x"), None);
        assert_eq!(p("x !high").title, "x");
        // First wins; duplicates are swallowed.
        let r = p("x !1 !3");
        assert_eq!((r.priority, r.title.as_str()), (Some(Priority::High), "x"));
        // Exclamation inside a word is just punctuation.
        assert_eq!(p("Wow!").priority, None);
        assert_eq!(p("x !!!!").title, "x !!!!");
    }

    #[test]
    fn important() {
        assert!(p("x *").important);
        assert!(p("x !important").important);
        assert!(p("x \u{2605}").important);
        assert!(!p("x").important);
        assert_eq!(p("x * #a").title, "x");
        assert!(!p("2*3").important);
    }

    #[test]
    fn tags() {
        assert_eq!(p("x #english").tags, vec!["english".to_string()]);
        assert_eq!(p("x #Calc-2 #a/b #snake_case").tags, vec!["Calc-2", "a/b", "snake_case"]);
        assert_eq!(p("x #über").tags, vec!["über"]);
        assert_eq!(p("x #a #A").tags, vec!["a"], "deduplicated case-insensitively");
        assert_eq!(p("x #english,").tags, vec!["english"]);
        assert_eq!(p(&format!("x #{}", "a".repeat(60))).tags, vec!["a".repeat(crate::model::MAX_TAG_CHARS)]);
        let r = p("Fix bug #123");
        assert!(r.tags.is_empty());
        assert_eq!(r.title, "Fix bug #123");
        assert_eq!(p("x #").title, "x #");
        assert!(p("x #c++").tags.is_empty());
        assert_eq!(p("Essay #english draft").title, "Essay draft");
    }

    #[test]
    fn lists() {
        assert_eq!(p("x @school").list.as_deref(), Some("school"));
        assert_eq!(p("x @Computer_Science").list.as_deref(), Some("Computer_Science"));
        assert_eq!(p("x @\"Computer Science\" fri").list.as_deref(), Some("Computer Science"));
        assert_eq!(p("x @\"Computer Science\" fri").title, "x");
        assert_eq!(p("x @math/hw").list.as_deref(), Some("math/hw"));
        assert_eq!(p("x @school @home").title, "x @home", "first list wins");
        let r = p("x @\"Two words\" @\"Other list\"");
        assert_eq!((r.list.as_deref(), r.title.as_str()), (Some("Two words"), "x @\"Other list\""));
        let r = p("x @school @\"Other list\"");
        assert_eq!((r.list.as_deref(), r.title.as_str()), (Some("school"), "x @\"Other list\""));
        assert_eq!(p("x @\"\"").title, "x @\"\"", "empty quoted list stays");
        let r = p("x @5pm");
        assert_eq!((r.list, r.due_time), (None, Some(t(17, 0))));
        assert_eq!(p("x @").title, "x @");
        assert_eq!(p("mail bob@example.com").list, None);
        assert_eq!(p("mail bob@example.com").title, "mail bob@example.com");
    }

    #[test]
    fn recurrence_rules() {
        let rec = |s: &str| p(s).recurrence;
        let simple = |n, u| Some(Recurrence::simple(n, u));
        let masked = |n, m| Some(Recurrence { every: n, unit: RecurUnit::Week, weekdays: m, from_completion: false });
        assert_eq!(rec("x every day"), simple(1, RecurUnit::Day));
        assert_eq!(rec("x daily"), simple(1, RecurUnit::Day));
        assert_eq!(rec("x every weekday"), masked(1, WEEKDAYS_MASK));
        assert_eq!(rec("x weekdays"), masked(1, WEEKDAYS_MASK));
        assert_eq!(rec("x every weekend"), masked(1, WEEKEND_MASK));
        assert_eq!(rec("x every week"), masked(1, 0));
        assert_eq!(rec("x weekly"), simple(1, RecurUnit::Week));
        assert_eq!(rec("x every mon"), masked(1, 0b1));
        assert_eq!(rec("x every monday"), masked(1, 0b1));
        assert_eq!(rec("x every mon, wed and fri"), masked(1, 0b10101));
        assert_eq!(rec("x every mon wed fri"), masked(1, 0b10101));
        assert_eq!(rec("x every tue & thu"), masked(1, 0b1010));
        assert_eq!(rec("x every mon/wed"), masked(1, 0b101));
        assert_eq!(rec("x every 2 weeks"), masked(2, 0));
        assert_eq!(rec("x biweekly"), simple(2, RecurUnit::Week));
        assert_eq!(rec("x fortnightly"), simple(2, RecurUnit::Week));
        assert_eq!(rec("x every other week"), masked(2, 0));
        assert_eq!(rec("x every 2 weeks on mon and thu"), masked(2, 0b1001));
        assert_eq!(rec("x every month"), simple(1, RecurUnit::Month));
        assert_eq!(rec("x monthly"), simple(1, RecurUnit::Month));
        assert_eq!(rec("x every 3 days"), simple(3, RecurUnit::Day));
        assert_eq!(rec("x every 2 months"), simple(2, RecurUnit::Month));
        assert_eq!(rec("x every 1 year"), simple(1, RecurUnit::Year));
        assert_eq!(rec("x every year"), simple(1, RecurUnit::Year));
        assert_eq!(rec("x yearly"), simple(1, RecurUnit::Year));
        assert_eq!(rec("x annually"), simple(1, RecurUnit::Year));
        assert_eq!(rec("x every other day"), simple(2, RecurUnit::Day));
        assert_eq!(rec("x mondays and thursdays"), masked(1, 0b1001));
        assert_eq!(rec("x every 0 days"), None);
        let r = p("x every day after completion").recurrence.unwrap();
        assert!(r.from_completion);
        assert_eq!(p("x every day after completion").title, "x");
        assert_eq!(p("Read every page").title, "Read every page");
        assert_eq!(p("Read every page").recurrence, None);
        assert_eq!(p("Gym on weekdays").title, "Gym");
        assert_eq!(p("Gym every mon and call bob").title, "Gym and call bob");
    }

    #[test]
    fn recurrence_first_occurrence() {
        assert_eq!(due("x every day"), Some(d(2026, 11, 20)));
        assert_eq!(due("x every week"), Some(d(2026, 11, 20)));
        assert_eq!(due("x every month"), Some(d(2026, 11, 20)));
        assert_eq!(due("x every weekday"), Some(d(2026, 11, 20)), "Friday is a weekday");
        assert_eq!(due("x every weekend"), Some(d(2026, 11, 21)));
        assert_eq!(due("x every mon"), Some(d(2026, 11, 23)));
        assert_eq!(due("x every tue and thu"), Some(d(2026, 11, 24)));
        assert_eq!(due("x every mon, wed and fri"), Some(d(2026, 11, 20)));
        // The first slot today is already over -> next one.
        let r = p("x every day 9am");
        assert_eq!((r.due, r.due_time), (Some(d(2026, 11, 21)), Some(t(9, 0))));
        let r = p("x every weekday at 9am");
        assert_eq!(r.due, Some(d(2026, 11, 23)));
        let r = p("x every day 11am");
        assert_eq!(r.due, Some(d(2026, 11, 20)));
        let r = p("x every mon 9am");
        assert_eq!((r.due, r.due_time), (Some(d(2026, 11, 23)), Some(t(9, 0))));
        // Explicit date wins.
        assert_eq!(due("x every week dec 1"), Some(d(2026, 12, 1)));
        // Start date pushes the first occurrence.
        let r = p("x every mon starting dec 7");
        assert_eq!((r.start, r.due), (Some(d(2026, 12, 7)), Some(d(2026, 12, 7))));
        // "every morning" implies a time but an explicit one wins.
        let r = p("Stretch every morning");
        assert_eq!((r.title.as_str(), r.due, r.due_time), ("Stretch", Some(d(2026, 11, 21)), Some(t(9, 0))));
        let r = p("Stretch every morning at 11am");
        assert_eq!((r.due, r.due_time), (Some(d(2026, 11, 20)), Some(t(11, 0))));
    }

    #[test]
    fn reminders() {
        assert_eq!(p("x remind 10m").reminder_offset_min, Some(10));
        assert_eq!(p("x remind 1h").reminder_offset_min, Some(60));
        assert_eq!(p("x remind 2d").reminder_offset_min, Some(2880));
        assert_eq!(p("x remind 30 min").reminder_offset_min, Some(30));
        assert_eq!(p("x remind me 1 hour before").reminder_offset_min, Some(60));
        assert_eq!(p("x remind 1h30m").reminder_offset_min, Some(90));
        assert_eq!(p("x remind me a day before").reminder_offset_min, Some(1440));
        assert_eq!(p("x remind 10m").title, "x");
        assert_eq!(p("x remind me 1 hour before").title, "x");
        // Absolute.
        let at = |s: &str| p(s).reminder;
        assert_eq!(at("x remind at 4pm"), Some(d(2026, 11, 20).and_time(t(16, 0))));
        assert_eq!(at("x remind 4pm"), Some(d(2026, 11, 20).and_time(t(16, 0))));
        assert_eq!(at("x remind at 9am"), Some(d(2026, 11, 21).and_time(t(9, 0))), "past -> tomorrow");
        assert_eq!(at("x mon remind 4pm"), Some(d(2026, 11, 23).and_time(t(16, 0))), "on the due date");
        assert_eq!(at("x remind 4pm mon"), Some(d(2026, 11, 23).and_time(t(16, 0))));
        assert_eq!(at("x remind tomorrow 9am"), Some(d(2026, 11, 21).and_time(t(9, 0))));
        assert_eq!(at("x remind tomorrow at 9am"), Some(d(2026, 11, 21).and_time(t(9, 0))));
        assert_eq!(at("x remind fri"), Some(d(2026, 11, 20).and_time(t(9, 0))));
        assert_eq!(at("x remind at 5"), Some(d(2026, 11, 20).and_time(t(17, 0))));
        assert_eq!(at("x remind in 10m"), Some(d(2026, 11, 20).and_time(t(10, 10))));
        assert_eq!(at("x remind me in 2 hours"), Some(d(2026, 11, 20).and_time(t(12, 0))));
        // The reminder date doesn't become the due date.
        let r = p("x remind tomorrow 9am");
        assert_eq!((r.due, r.title.as_str()), (None, "x"));
        // Not a reminder phrase.
        let r = p("Remind Bob about lunch");
        assert_eq!((r.title.as_str(), r.reminder, r.reminder_offset_min), ("Remind Bob about lunch", None, None));
        let r = p("Remind Sam tomorrow");
        assert_eq!((r.title.as_str(), r.due), ("Remind Sam", Some(d(2026, 11, 21))));
        assert_eq!(p("x remind 10").reminder_offset_min, None);
    }

    #[test]
    fn start_defer() {
        let r = p("Revise start mon");
        assert_eq!((r.title.as_str(), r.start, r.due), ("Revise", Some(d(2026, 11, 23)), None));
        assert_eq!(p("x defer next week").start, Some(d(2026, 11, 23)));
        assert_eq!(p("x defer until dec 5").start, Some(d(2026, 12, 5)));
        assert_eq!(p("x starting in 3 days").start, Some(d(2026, 11, 23)));
        let r = p("Start essay tomorrow");
        assert_eq!((r.title.as_str(), r.start, r.due), ("Start essay", None, Some(d(2026, 11, 21))));
        // A time with a later start date: due no earlier than the start.
        let r = p("x 5pm start mon");
        assert_eq!(r.due, Some(d(2026, 11, 23)));
    }

    #[test]
    fn estimates() {
        let e = |s: &str| p(s).estimate_min;
        assert_eq!(e("x ~30m"), Some(30));
        assert_eq!(e("x ~1h"), Some(60));
        assert_eq!(e("x ~1.5h"), Some(90));
        assert_eq!(e("x ~90min"), Some(90));
        assert_eq!(e("x ~1h30m"), Some(90));
        assert_eq!(e("x ~1h30"), Some(90));
        assert_eq!(e("x ~45"), Some(45));
        assert_eq!(e("x ~30 min"), Some(30));
        assert_eq!(e("x ~ 2 hours"), Some(120));
        assert_eq!(e("x ~30m1h"), None);
        assert_eq!(e("x ~"), None);
        assert_eq!(e("x ~abc"), None);
        assert_eq!(e("x ~0m"), None);
        assert_eq!(p("x ~30m").title, "x");
        assert_eq!(p("x ~abc").title, "x ~abc");
    }

    #[test]
    fn quoting_and_title_cleanup() {
        let r = p("Read \"next week\" chapter");
        assert_eq!((r.title.as_str(), r.due), ("Read next week chapter", None));
        let r = p("\"tomorrow\" by Annie fri");
        assert_eq!((r.title.as_str(), r.due), ("tomorrow by Annie", Some(d(2026, 11, 20))));
        // Unmatched quote: just a character.
        let r = p("Buy \"milk tomorrow");
        assert_eq!((r.title.as_str(), r.due), ("Buy \"milk", Some(d(2026, 11, 21))));
        let r = p("12\" pizza tomorrow");
        assert_eq!((r.title.as_str(), r.due), ("12\" pizza", Some(d(2026, 11, 21))));
        assert_eq!(p("Pay   rent    fri").title, "Pay rent");
        assert_eq!(p("Essay - fri").title, "Essay");
        assert_eq!(p("Call mom, tomorrow").title, "Call mom");
        assert_eq!(p("  spaced   out  ").title, "spaced out");
        // Everything parsed: keep the original text.
        let r = p("tomorrow");
        assert_eq!((r.title.as_str(), r.due), ("tomorrow", Some(d(2026, 11, 21))));
        assert_eq!(p("fri  5pm !high").title, "fri 5pm !high");
        assert_eq!(p("").title, "");
        assert_eq!(p("\"\"").title, "\"\"");
        // Unicode survives intact.
        let r = p("Café 🎉 naïve tomorrow");
        assert_eq!(r.title, "Café 🎉 naïve");
    }

    #[test]
    fn ambiguity_heuristics() {
        let r = p("Call Tom");
        assert_eq!((r.title.as_str(), r.due), ("Call Tom", None));
        let r = p("SAT prep");
        assert_eq!((r.title.as_str(), r.due), ("SAT prep", None));
        let r = p("Ask TOD");
        assert_eq!((r.title.as_str(), r.due), ("Ask TOD", None));
        assert_eq!(due("x Sat"), Some(d(2026, 11, 21)));
        assert_eq!(due("x tom"), Some(d(2026, 11, 21)));
    }

    #[test]
    fn first_date_wins_rest_stays() {
        let r = p("Call mon, then tue");
        assert_eq!(r.due, Some(d(2026, 11, 23)));
        assert_eq!(r.title, "Call then tue");
    }

    #[test]
    fn full_example() {
        let r = p("Essay draft fri 5pm !high #english every week");
        assert_eq!(r.title, "Essay draft");
        assert_eq!(r.due, Some(d(2026, 11, 20)));
        assert_eq!(r.due_time, Some(t(17, 0)));
        assert_eq!(r.priority, Some(Priority::High));
        assert_eq!(r.tags, vec!["english"]);
        assert_eq!(r.recurrence, Some(Recurrence { every: 1, unit: RecurUnit::Week, weekdays: 0, from_completion: false }));
        let r = p("Lab report @chem dec 5 at 9am remind 1h ~2h p2 *");
        assert_eq!(r.title, "Lab report");
        assert_eq!(r.list.as_deref(), Some("chem"));
        assert_eq!((r.due, r.due_time), (Some(d(2026, 12, 5)), Some(t(9, 0))));
        assert_eq!(r.reminder_offset_min, Some(60));
        assert_eq!(r.estimate_min, Some(120));
        assert_eq!(r.priority, Some(Priority::Medium));
        assert!(r.important);
    }

    #[test]
    fn dates_inside_names_and_sentence_punctuation() {
        for title in ["Read Monday Night Football article", "Watch Friday Night Lights",
            "Read USA Today article", "Read Tomorrow Never Dies", "Watch The Day After Tomorrow",
            "Practice Sunday school songs", "Watch Sunday Morning Live", "Read Sunday Morning Today"] {
            let parsed = p(title);
            assert_eq!((parsed.title.as_str(), parsed.due, parsed.due_time), (title, None, None));
        }
        for (input, title) in [
            ("Watch Sunday Morning Live by Sunday at 9am", "Watch Sunday Morning Live"),
            ("Watch Sunday Morning \"Live\" by Sunday at 9am", "Watch Sunday Morning Live"),
            ("Watch Sunday Morning By Sunday at 9am", "Watch Sunday Morning"),
        ] {
            let parsed = p(input);
            assert_eq!(parsed.title, title);
            assert_eq!((parsed.due, parsed.due_time), (Some(d(2026, 11, 22)), Some(t(9, 0))));
        }
        assert_eq!(due("Read Friday Night Lights by Monday!"), Some(d(2026, 11, 23)));
        let r = p("Watch Sunday Morning by Monday at 5pm");
        assert_eq!((r.title.as_str(), r.due, r.due_time), ("Watch Sunday Morning", Some(d(2026, 11, 23)), Some(t(17, 0))));
        let r = p("Watch Sunday Morning P1");
        assert_eq!((r.title.as_str(), r.due, r.priority.is_some()), ("Watch Sunday Morning", None, true));
        let r = p("Watch Sunday Morning Remind 10m");
        assert_eq!((r.title.as_str(), r.reminder_offset_min), ("Watch Sunday Morning", Some(10)));
        let r = p("Watch Sunday Morning Live");
        assert_eq!(r.title, "Watch Sunday Morning Live", "ordinary title words stay protected");
        assert_eq!(due("Finish essay tomorrow!"), Some(d(2026, 11, 21)));
        assert_eq!(p("Call mom at 5pm!").due_time, Some(t(17, 0)));
        assert_eq!(due("Study on dec 5?"), Some(d(2026, 12, 5)));
        assert_eq!(p("important !!!").priority, Some(Priority::High));
    }

    #[test]
    fn a_duplicate_phrase_stays_whole_in_the_title() {
        let r = p("Call remind 10m remind tomorrow");
        assert_eq!((r.title.as_str(), r.due), ("Call remind tomorrow", None));
        let r = p("Plan start mon start fri");
        assert_eq!((r.title.as_str(), r.due), ("Plan start fri", None));
    }

    #[test]
    fn sun_and_sat_are_words_too() {
        let r = p("Buy sun cream");
        assert_eq!((r.title.as_str(), r.due), ("Buy sun cream", None));
        let r = p("Enjoy the sun");
        assert_eq!((r.title.as_str(), r.due), ("Enjoy the sun", None));
        let r = p("Sat with grandma");
        assert_eq!((r.title.as_str(), r.due), ("Sat with grandma", None));
        // ...but still dates where a date is meant.
        assert_eq!(due("Laundry sun"), Some(d(2026, 11, 22)));
        assert_eq!(due("Laundry sat"), Some(d(2026, 11, 21)));
        assert_eq!(due("Laundry on sun"), Some(d(2026, 11, 22)));
        assert_eq!(due("Game by sat at noon"), Some(d(2026, 11, 21)));
        let r = p("Laundry sun 5pm #home");
        assert_eq!((r.title.as_str(), r.due, r.due_time), ("Laundry", Some(d(2026, 11, 22)), Some(t(17, 0))));
        let r = p("Game sat night");
        assert_eq!((r.title.as_str(), r.due, r.due_time), ("Game", Some(d(2026, 11, 21)), Some(t(20, 0))));
        assert_eq!(due("x sunday cream"), Some(d(2026, 11, 22)), "full names are unambiguous");
        assert_eq!(p("Gym every sat").recurrence.map(|r| r.weekdays), Some(0b10_0000));
    }

    #[test]
    fn day_of_month_and_end_of_month() {
        assert_eq!(due("Rent on the 1st"), Some(d(2026, 12, 1)));
        assert_eq!(p("Rent on the 1st").title, "Rent");
        assert_eq!(due("x the 20th"), Some(d(2026, 11, 20)), "today counts");
        assert_eq!(due("x the 25th"), Some(d(2026, 11, 25)));
        assert_eq!(due("x the 31st"), Some(d(2026, 12, 31)), "November has no 31st");
        assert_eq!(due("x the 5th of december"), Some(d(2026, 12, 5)));
        assert_eq!(p("x the 5th of december").title, "x");
        let r = p("Read the 5 books");
        assert_eq!((r.title.as_str(), r.due), ("Read the 5 books", None));
        let r = p("Pay rent every month on the 1st");
        assert_eq!((r.title.as_str(), r.due), ("Pay rent", Some(d(2026, 12, 1))));
        assert_eq!(r.recurrence, Some(Recurrence::simple(1, RecurUnit::Month)));
        let r = p("Pay bills by end of month");
        assert_eq!((r.title.as_str(), r.due), ("Pay bills", Some(d(2026, 11, 30))));
        assert_eq!(due("x end of the month"), Some(d(2026, 11, 30)));
        assert_eq!(due("x eom"), Some(d(2026, 11, 30)));
        assert_eq!(p("The end of an era").title, "The end of an era");
        let feb = d(2028, 2, 10).and_hms_opt(8, 0, 0).unwrap();
        assert_eq!(parse("x eom", feb, true).due, Some(d(2028, 2, 29)));
    }

    #[test]
    fn realistic_examples() {
        let r = p("Call dentist next tuesday at 3");
        assert_eq!((r.title.as_str(), r.due, r.due_time), ("Call dentist", Some(d(2026, 11, 24)), Some(t(15, 0))));
        let r = p("Meeting every other fri 2pm");
        assert_eq!((r.title.as_str(), r.due, r.due_time), ("Meeting", Some(d(2026, 11, 20)), Some(t(14, 0))));
        assert_eq!(r.recurrence, Some(Recurrence { every: 2, unit: RecurUnit::Week, weekdays: 0b1_0000, from_completion: false }));
        let r = p("Exam on 12/14 at 9:30am");
        assert_eq!((r.title.as_str(), r.due, r.due_time), ("Exam", Some(d(2026, 12, 14)), Some(t(9, 30))));
        let r = p("Lecture every tue and thu at 10am #cs @school");
        assert_eq!((r.title.as_str(), r.due, r.due_time), ("Lecture", Some(d(2026, 11, 24)), Some(t(10, 0))));
        assert_eq!((r.list.as_deref(), r.tags.clone()), (Some("school"), vec!["cs".to_string()]));
        let r = p("Submit HW1 tomorrow 11:59pm !!!");
        assert_eq!((r.title.as_str(), r.due_time, r.priority), ("Submit HW1", Some(t(23, 59)), Some(Priority::High)));
        let r = p("standup every weekday 9:15am remind 5m");
        assert_eq!((r.due, r.due_time, r.reminder_offset_min), (Some(d(2026, 11, 23)), Some(t(9, 15)), Some(5)));
        let r = p("Dinner w/ Sam sat 7pm");
        assert_eq!((r.title.as_str(), r.due, r.due_time), ("Dinner w/ Sam", Some(d(2026, 11, 21)), Some(t(19, 0))));
        let r = p("Read ch. 5, 6 by mon");
        assert_eq!((r.title.as_str(), r.due), ("Read ch. 5, 6", Some(d(2026, 11, 23))));
    }

    #[test]
    fn helpers() {
        assert_eq!(parse_duration("1h30m", false), Some(90));
        assert_eq!(parse_duration("45", false), None);
        assert_eq!(parse_duration("45", true), Some(45));
        assert_eq!(parse_duration("1.5.5h", false), None);
        assert_eq!(parse_duration("h", false), None);
        assert_eq!(parse_duration("99999999w", false), None);
        assert_eq!(day_num("31st"), Some(31));
        assert_eq!(day_num("32"), None);
        assert_eq!(day_num("0"), None);
        assert_eq!(day_num("+5"), None);
        assert_eq!(num("+5"), None);
        assert_eq!(decimal("1."), None);
        assert_eq!(decimal(".5"), None);
        assert_eq!(format_minutes(45), "45 min");
        assert_eq!(format_minutes(60), "1h");
        assert_eq!(format_minutes(90), "1h 30m");
        assert_eq!(format_minutes(1440), "1 day");
        assert_eq!(format_minutes(2880), "2 days");
        assert!(is_separator("-") && is_separator("\u{2014}") && !is_separator("a-b") && !is_separator(""));
    }

    #[test]
    fn never_panics_on_odd_input() {
        let inputs = [
            "\"", "\"\"\"", "@\"", "@\"\"", "#", "@", "~", "!", "*", "/", "//", "-", "--", "1/", "/1", "2026--", "at",
            "in", "in a", "every", "every other", "remind", "remind me in", "start", "next", "this", "day after",
            "ünïcödé #ταγ @λίστα", "🎉🎉🎉", "\t\n tomorrow\n", "a\u{0}b", "99999999999999999999 days",
            "in 99999999999999999999 days", "every 99999999999999999999 weeks", "~99999999999999999999h",
            "12:", ":30", "5:3pm", "pm", "am 5", "at at at", "on on on fri", "remind remind 10m",
        ];
        for s in inputs {
            let r = parse(s, now(), true);
            assert!(r.title.len() <= s.len() + 1, "{s:?} -> {r:?}");
        }
        let r = p("on on on fri");
        assert_eq!(r.due, Some(d(2026, 11, 20)));
    }

    fn store() -> TaskStore {
        let mut s = TaskStore::with_defaults();
        s.add_list("School", None);
        s.add_list("Computer Science", None);
        let math = s.add_folder("Math");
        let bio = s.add_folder("Biology");
        s.add_list("Homework", Some(math));
        s.add_list("Homework", Some(bio));
        s.add_list("Shopping", None);
        s.add_list("Shows", None);
        s
    }

    fn list_name(s: &TaskStore, id: Option<Id>) -> Option<String> {
        id.and_then(|i| s.list(i)).map(|l| l.name.clone())
    }

    #[test]
    fn list_matching() {
        let s = store();
        assert_eq!(list_name(&s, match_list(&s, "school")), Some("School".into()));
        assert_eq!(list_name(&s, match_list(&s, "SCHOOL")), Some("School".into()));
        assert_eq!(list_name(&s, match_list(&s, "computer_science")), Some("Computer Science".into()));
        assert_eq!(list_name(&s, match_list(&s, "computer-science")), Some("Computer Science".into()));
        assert_eq!(list_name(&s, match_list(&s, "comp")), Some("Computer Science".into()), "unique prefix");
        assert_eq!(match_list(&s, "sh"), None, "ambiguous prefix (Shopping / Shows)");
        assert_eq!(list_name(&s, match_list(&s, "sho")), None);
        assert_eq!(list_name(&s, match_list(&s, "shop")), Some("Shopping".into()));
        assert_eq!(match_list(&s, "nope"), None);
        assert_eq!(match_list(&s, ""), None);
        assert_eq!(match_list(&s, "@"), None);
        // Duplicate names: folder path disambiguates; plain name -> first folder.
        let bio_hw = match_list(&s, "bio/homework").unwrap();
        let math_hw = match_list(&s, "math/homework").unwrap();
        assert_ne!(bio_hw, math_hw);
        assert_eq!(s.list(bio_hw).and_then(|l| l.folder).and_then(|f| s.folder(f)).map(|f| f.name.as_str()), Some("Biology"));
        assert_eq!(match_list(&s, "homework"), Some(math_hw));
        assert_eq!(match_list(&s, "inbox"), Some(s.inbox_id()));
    }

    fn app_state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("tempo-qa-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut st = AppState::new(crate::storage::Storage::new(dir.clone()));
        st.now = now();
        st.today = now().date();
        st.settings.notifications = false;
        st.toasts.clear();
        (st, dir)
    }

    #[test]
    fn apply_builds_task() {
        let (mut st, dir) = app_state("apply");
        let school = st.store.add_list("School", None);
        st.selection = Selection::Smart(Smart::All);

        let id = apply(&mut st, p("Essay draft @sch fri 5pm !high #english remind 1h ~2h"));
        let t = st.store.task(id).unwrap().clone();
        assert_eq!(t.title, "Essay draft");
        assert_eq!(t.list, school);
        assert_eq!((t.due, t.due_time), (Some(d(2026, 11, 20)), Some(t_(17, 0))));
        assert_eq!(t.priority, Priority::High);
        assert_eq!(t.tags, vec!["english"]);
        assert_eq!(t.reminder, Some(d(2026, 11, 20).and_time(t_(16, 0))));
        assert!(!t.reminder_fired);
        assert_eq!(t.estimate_min, Some(120));
        assert!(st.toasts.last().unwrap().text.starts_with("Added to School"));

        // Unknown list -> default list + toast.
        let id = apply(&mut st, p("x @nowhere"));
        assert_eq!(st.store.task(id).unwrap().list, st.store.inbox_id());
        assert!(st.toasts.last().unwrap().text.contains("nowhere"));

        // Offset reminder without a time uses 09:00 on the due date.
        let id = apply(&mut st, p("x mon remind 30m"));
        assert_eq!(st.store.task(id).unwrap().reminder, Some(d(2026, 11, 23).and_time(t_(8, 30))));
        // ...unless that has passed: then the default due time, not at once.
        for line in ["x today remind 30m", "x tomorrow remind 1d"] {
            let id = apply(&mut st, p(line));
            assert_eq!(st.store.task(id).unwrap().reminder, Some(d(2026, 11, 20).and_time(t_(11, 0))), "{line}");
        }
        // The same when only the reminder's day was typed.
        for line in ["x remind today", "remind me to x today", "remind me today to x"] {
            let id = apply(&mut st, p(line));
            let task = st.store.task(id).unwrap();
            assert_eq!((task.title.as_str(), task.reminder), ("x", Some(d(2026, 11, 20).and_time(t_(11, 0)))), "{line}");
        }
        // Offset without any due date: from now.
        let id = apply(&mut st, p("x remind 10m"));
        assert_eq!(st.store.task(id).unwrap().reminder, Some(d(2026, 11, 20).and_time(t_(10, 10))));
        // ...even when the Today view gives the task a default due date.
        st.selection = Selection::Smart(Smart::Today);
        let id = apply(&mut st, p("x remind 10m"));
        let task = st.store.task(id).unwrap();
        assert_eq!((task.due, task.reminder), (Some(d(2026, 11, 20)), Some(d(2026, 11, 20).and_time(t_(10, 10)))));
        st.selection = Selection::Smart(Smart::All);
        // Absolute reminder.
        let id = apply(&mut st, p("x remind tomorrow 9am"));
        assert_eq!(st.store.task(id).unwrap().reminder, Some(d(2026, 11, 21).and_time(t_(9, 0))));
        // Too late for an hour before: when it is due.
        let id = apply(&mut st, p("x today 10:05am remind 1h"));
        assert_eq!(st.store.task(id).unwrap().reminder, Some(d(2026, 11, 20).and_time(t_(10, 5))));
        // Without one, the automatic reminder is worked out by the reminders tick.
        let id = apply(&mut st, p("x 5pm"));
        assert_eq!(st.store.task(id).unwrap().reminder, None);
        crate::reminders::tick(&mut st);
        assert_eq!(st.store.task(id).unwrap().reminder, Some(d(2026, 11, 20).and_time(t_(16, 50))));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn t_(h: u32, m: u32) -> NaiveTime {
        t(h, m)
    }

    #[test]
    fn apply_selection_defaults() {
        let (mut st, dir) = app_state("sel");
        st.selection = Selection::Smart(Smart::Today);
        let id = apply(&mut st, p("Plain"));
        assert_eq!(st.store.task(id).unwrap().due, Some(st.today));
        let id = apply(&mut st, p("Later defer mon"));
        assert_eq!(st.store.task(id).unwrap().due, None, "deferred tasks keep no date");

        st.selection = Selection::Smart(Smart::Important);
        let id = apply(&mut st, p("Plain"));
        assert!(st.store.task(id).unwrap().important);

        st.selection = Selection::Tag("Économie".into());
        let original = apply(&mut st, p("First"));
        let second = apply(&mut st, p("Essay #économie"));
        assert!(st.in_selection(st.store.task(original).unwrap()));
        assert!(st.in_selection(st.store.task(second).unwrap()));
        assert_eq!(st.store.all_tags().iter().filter(|s| tag_eq(s, "Économie")).count(), 1);
        st.selection = Selection::Tag("Physics".into());
        let id = apply(&mut st, p("Plain #physics"));
        assert_eq!(st.store.task(id).unwrap().tags, vec!["physics"], "no duplicate tag");
        let id = apply(&mut st, p("Plain"));
        assert_eq!(st.store.task(id).unwrap().tags, vec!["Physics"]);

        let lid = st.store.add_list("Bio", None);
        st.selection = Selection::List(lid);
        let id = apply(&mut st, p("Plain"));
        assert_eq!(st.store.task(id).unwrap().list, lid);
        assert_eq!(st.store.task(id).unwrap().due, None);

        let fid = st.store.add_folder("Uni");
        let in_folder = st.store.add_list("Chem", Some(fid));
        st.selection = Selection::Folder(fid);
        let id = apply(&mut st, p("Plain"));
        assert_eq!(st.store.task(id).unwrap().list, in_folder);
        let _ = std::fs::remove_dir_all(dir);
    }
}
