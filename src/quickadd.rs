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
//! * "midnight" is 23:59, so the task stays on the intended day.
//! * A time without a date is today if it is still ahead, otherwise tomorrow.
//!   A repeating task without a date starts at its first occurrence that is
//!   not already over.
//! * The first date, time, list, start, reminder and repeat rule win; later
//!   duplicates stay in the title so nothing is silently lost.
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

use std::sync::Arc;

use chrono::{Datelike, Days, Months, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Timelike, Weekday};
use eframe::egui::{self, Align, Key, Layout, RichText};

use crate::model::{clean_tag, tag_eq, Id, Priority, RecurUnit, Recurrence, Task, TaskPlace, TaskStore};
use crate::state::{AppState, Selection, Smart};
use crate::theme;
use crate::widgets;

/// Result of parsing one quick-add line.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Parsed {
    pub title: String,
    pub due: Option<NaiveDate>,
    pub due_time: Option<NaiveTime>,
    pub start: Option<NaiveDate>,
    /// Absolute reminder moment.
    pub reminder: Option<NaiveDateTime>,
    /// Reminder offset before the due moment ("remind 10m").
    pub reminder_offset_min: Option<u32>,
    pub priority: Option<Priority>,
    pub important: bool,
    pub tags: Vec<String>,
    /// Raw list name as typed after `@` (resolved by [`apply`]).
    pub list: Option<String>,
    pub recurrence: Option<Recurrence>,
    pub estimate_min: Option<u32>,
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
}

impl<'a> Tok<'a> {
    fn new(raw: &'a str, full: &'a str, kind: Kind) -> Self {
        let low = if kind == Kind::Word { norm(raw) } else { String::new() };
        Tok { raw, full, low, kind, used: false }
    }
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
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        // A quote at the start of a token opens a literal if it is closed.
        if let Some(after) = rest.strip_prefix('"') {
            if let Some(end) = after.find('"') {
                // `"` is one byte, so `end + 2` is a char boundary.
                out.push(Tok::new(&after[..end], &rest[..end + 2], Kind::Literal));
                rest = &after[end + 1..];
                continue;
            }
        }
        if let Some(after) = rest.strip_prefix("@\"") {
            if let Some(end) = after.find('"') {
                out.push(Tok::new(&after[..end], &rest[..end + 3], Kind::List));
                rest = &after[end + 1..];
                continue;
            }
        }
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        out.push(Tok::new(&rest[..end], &rest[..end], Kind::Word));
        rest = &rest[end..];
    }
    out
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
fn weekday_from(s: &str) -> Option<(Weekday, bool)> {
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

/// Parse a clock time from token `a` (and optionally an "am"/"pm" token `b`).
/// Returns the time and how many tokens were used. Plain hours ("5") are
/// only accepted when `bare` (after "at" / "@").
fn parse_time(a: &str, b: &str, bare: bool) -> Option<(NaiveTime, usize)> {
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
                bare_hour(h)
            }
        }
    };
    NaiveTime::from_hms_opt(hour, min, 0).map(|t| (t, used))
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
    Time(NaiveTime),
    DateTime(NaiveDate, NaiveTime),
    /// Today, 20:00 unless a time is given.
    Tonight,
}

#[derive(Clone, Copy, Debug)]
enum Rem {
    /// Minutes before the due moment.
    Offset(u32),
    /// Fixed moment ("remind in 10m").
    At(NaiveDateTime),
    /// Date and/or time, resolved against the due date at the end.
    Parts(Option<NaiveDate>, Option<NaiveTime>),
}

enum Sym {
    Tag(String),
    List(String),
    Time(NaiveTime, usize),
    Estimate(u32, usize),
    Priority(Priority),
    Important,
}

struct Parser<'a> {
    toks: Vec<Tok<'a>>,
    now: NaiveDateTime,
    today: NaiveDate,
    monday: bool,
    out: Parsed,
    tonight: bool,
    /// Time implied by "every morning" etc. (an explicit time wins).
    rec_time: Option<NaiveTime>,
    rem: Option<Rem>,
    /// Tokens of a recognized duplicate phrase: they stay in the title, and
    /// no part of them is parsed on its own.
    skip: usize,
}

/// Parse a quick-add line. `now` anchors relative dates; the week-start
/// setting affects "next week" and "next <weekday>".
pub fn parse(input: &str, now: NaiveDateTime, week_starts_monday: bool) -> Parsed {
    let mut p = Parser {
        toks: tokenize(input),
        now,
        today: now.date(),
        monday: week_starts_monday,
        out: Parsed::default(),
        tonight: false,
        rec_time: None,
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
                        1
                    } else {
                        0 // a second list stays in the title
                    }
                }
                Kind::Literal => 0,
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

    /// Try every rule at token `i`; returns the number of tokens consumed.
    fn word_at(&mut self, i: usize) -> usize {
        if let Some(sym) = self.symbol_at(i) {
            return match sym {
                Sym::Tag(t) => {
                    let t = clean_tag(&t).unwrap_or(t);
                    if !self.out.tags.iter().any(|x| tag_eq(x, &t)) {
                        self.out.tags.push(t);
                    }
                    1
                }
                Sym::List(l) => {
                    if self.out.list.is_some() {
                        return 0;
                    }
                    self.out.list = Some(l);
                    1
                }
                Sym::Time(t, n) => {
                    if self.accept(When::Time(t)) {
                        n
                    } else {
                        0
                    }
                }
                Sym::Estimate(m, n) => {
                    if self.out.estimate_min.is_some() {
                        return 0;
                    }
                    self.out.estimate_min = Some(m);
                    n
                }
                Sym::Priority(p) => {
                    if self.out.priority.is_none() {
                        self.out.priority = Some(p);
                    }
                    1
                }
                Sym::Important => {
                    self.out.important = true;
                    1
                }
            };
        }
        if let Some((rem, n)) = self.remind_at(i) {
            if self.rem.is_some() {
                self.skip = n;
                return 0;
            }
            self.rem = Some(rem);
            return n;
        }
        if let Some((d, n)) = self.start_at(i) {
            if self.out.start.is_some() {
                self.skip = n;
                return 0;
            }
            self.out.start = Some(d);
            return n;
        }

        // Optional connectors ("on", "by", "due", "at") before a date/time.
        let (j, at, date_ok) = self.connectors(i);
        let at_only = at && !date_ok;
        if !at_only {
            if let Some((rule, time, n)) = self.recurrence_at(j) {
                if self.out.recurrence.is_some() {
                    self.skip = j - i + n;
                    return 0;
                }
                self.out.recurrence = Some(rule);
                if self.rec_time.is_none() {
                    self.rec_time = time;
                }
                return j - i + n;
            }
            if let Some((when, n)) = self.date_at(j) {
                if i == j && self.date_in_title(i, n) {
                    return 0;
                }
                return if self.accept(when) { j - i + n } else { 0 };
            }
        }
        if let Some((t, n)) = self.time_at(j, at) {
            return if self.accept(When::Time(t)) { j - i + n } else { 0 };
        }
        0
    }

    fn connectors(&self, i: usize) -> (usize, bool, bool) {
        let (mut j, mut at, mut date_ok) = (i, false, false);
        while j < i + 2 {
            match self.w(j) {
                "at" | "@" => at = true,
                "on" | "by" | "due" | "before" => date_ok = true,
                _ => break,
            }
            j += 1;
        }
        (j, at, date_ok)
    }

    /// Record a date/time; refuses (returns false) if already set.
    fn accept(&mut self, w: When) -> bool {
        let date_free = self.out.due.is_none();
        match w {
            When::Date(d) if date_free => self.out.due = Some(d),
            When::Time(t) if self.out.due_time.is_none() => self.out.due_time = Some(t),
            When::DateTime(d, t) if date_free && self.out.due_time.is_none() => {
                self.out.due = Some(d);
                self.out.due_time = Some(t);
            }
            When::Tonight if date_free => {
                self.out.due = Some(self.today);
                self.tonight = true;
            }
            _ => return false,
        }
        true
    }

    fn symbol_at(&self, i: usize) -> Option<Sym> {
        let tok = self.toks.get(i)?;
        let (raw, low) = (tok.raw, tok.low.as_str());
        match low.chars().next()? {
            '#' => tag_body(raw).map(|b| Sym::Tag(b.to_string())),
            '@' => {
                let rest = &low[1..];
                if rest.starts_with(|c: char| c.is_ascii_digit()) {
                    return parse_time(rest, self.w(i + 1), true).map(|(t, n)| Sym::Time(t, n));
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
            _ => {
                if is_important_token(low) {
                    Some(Sym::Important)
                } else {
                    priority_token(low).map(Sym::Priority)
                }
            }
        }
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

    /// "in 3 days", "in a week", "in 2 hours", "in 3d", "in half an hour".
    fn in_at(&self, i: usize) -> Option<(When, usize)> {
        let w1 = self.w(i + 1);
        if w1 == "half" && matches!(self.w(i + 2), "an" | "a") && matches!(self.w(i + 3), "hour" | "hr") {
            return self.after_minutes(30).map(|w| (w, 4));
        }
        let (n, unit, used): (f64, &str, usize) = if matches!(w1, "a" | "an") {
            (1.0, self.w(i + 2), 3)
        } else if let Some(v) = decimal(w1) {
            (v, self.w(i + 2), 3)
        } else {
            let digits = w1.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits == 0 || digits > 6 {
                return None;
            }
            (f64::from(num(&w1[..digits])?), &w1[digits..], 2)
        };
        match span_unit(unit)? {
            Span::Minutes(mult) => {
                let m = (n * f64::from(mult)).round();
                if !(1.0..=f64::from(MAX_MINUTES)).contains(&m) {
                    return None;
                }
                self.after_minutes(m as u32).map(|w| (w, used))
            }
            Span::Days(mult) => {
                if n.fract() != 0.0 || n > 100_000.0 {
                    return None;
                }
                let d = self.today.checked_add_days(Days::new(n as u64 * u64::from(mult)))?;
                Some((When::Date(d), used))
            }
            Span::Months(mult) => {
                if n.fract() != 0.0 || n > 10_000.0 {
                    return None;
                }
                let d = self.today.checked_add_months(Months::new(n as u32 * mult))?;
                Some((When::Date(d), used))
            }
        }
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
                return weekday_from(w1).and_then(|(wd, _)| date(upcoming(today, wd), 2));
            }
            "next" => {
                let w1 = self.w(i + 1);
                let d = match w1 {
                    "week" => add_days(start_of_week(today, self.monday), 7),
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
            "in" => return self.in_at(i),
            "eom" => return end_of_month(today).and_then(|d| date(d, 1)),
            "end" => {
                // "end of month", "end of the month"
                if self.w(i + 1) != "of" {
                    return None;
                }
                let n = if self.w(i + 2) == "the" { 4 } else { 3 };
                return (self.w(i + n - 1) == "month").then(|| end_of_month(today)).flatten().and_then(|d| date(d, n));
            }
            "the" => {
                // "the 15th", "the 5th of december"
                let w1 = self.w(i + 1);
                if !has_ordinal_suffix(w1) {
                    return None;
                }
                let dd = day_num(w1)?;
                if let Some((when, n)) = self.date_at(i + 1) {
                    return Some((when, n + 1));
                }
                return next_day_of_month(today, dd).and_then(|d| date(d, 2));
            }
            _ => {}
        }
        if let Some((wd, abbr)) = weekday_from(w0) {
            if abbr && (self.is_shouting(i) || matches!(w0, "sun" | "sat") && !self.date_word_context(i)) {
                return None;
            }
            return date(upcoming(today, wd), 1);
        }
        if let Some(d) = parse_iso(w0) {
            return date(d, 1);
        }
        if let Some(d) = parse_slash(w0, today) {
            return date(d, 1);
        }
        if let Some(m) = month_from(w0) {
            // "dec 5", "december 5th", "dec 5 2027"
            let dd = day_num(self.w(i + 1))?;
            if let Some(y) = year_num(self.w(i + 2)) {
                return NaiveDate::from_ymd_opt(y, m, dd).and_then(|d| date(d, 3));
            }
            return month_day(today, m, dd).and_then(|d| date(d, 2));
        }
        if let Some(dd) = day_num(w0) {
            // "5 dec", "5th of december", "5 dec 2027"
            let j = if self.w(i + 1) == "of" { i + 2 } else { i + 1 };
            let m = month_from(self.w(j))?;
            if let Some(y) = year_num(self.w(j + 1)) {
                return NaiveDate::from_ymd_opt(y, m, dd).and_then(|d| date(d, j + 2 - i));
            }
            return month_day(today, m, dd).and_then(|d| date(d, j + 1 - i));
        }
        None
    }

    // Preserve e.g. "USA Today article" and "Friday Night Lights". A connector
    // ("by Friday"), a following time, or a trailing day still sets a deadline.
    fn date_in_title(&self, i: usize, words: usize) -> bool {
        if i == 0 || self.is_lower(i) {
            return false;
        }
        let day = self.w(i);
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
        !self.date_word_context(i)
    }

    // Skip all three words together so "Morning" (or another word in
    // the name) cannot be picked up on its own in a later iteration.
    fn title_day_part(&self, i: usize) -> bool {
        let day = self.w(i);
        i > 0
            && !self.is_lower(i)
            && (matches!(day, "today" | "tomorrow" | "tonight") || weekday_from(day).is_some())
            && matches!(self.w(i + 1), "morning" | "afternoon" | "evening" | "night")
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

    /// Time phrases. `bare` allows a plain hour ("at 5").
    fn time_at(&self, i: usize, bare: bool) -> Option<(NaiveTime, usize)> {
        let w0 = self.w(i);
        if w0.is_empty() {
            return None;
        }
        let named = |s: &str| match s {
            "noon" | "midday" => Some(hm(12, 0)),
            "midnight" => Some(hm(23, 59)),
            "morning" => Some(hm(9, 0)),
            "afternoon" => Some(hm(14, 0)),
            "evening" => Some(hm(18, 0)),
            _ => None,
        };
        if w0 == "this" {
            let t = named(self.w(i + 1)).filter(|_| matches!(self.w(i + 1), "morning" | "afternoon" | "evening"))?;
            return Some((t, 2));
        }
        if let Some(t) = named(w0) {
            return Some((t, 1));
        }
        parse_time(w0, self.w(i + 1), bare)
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
        if self.w(j) == "in" {
            if let Some((m, n)) = self.duration_at(j + 1) {
                if let Some(When::DateTime(d, t)) = self.after_minutes(m) {
                    return Some((Rem::At(d.and_time(t)), j + 1 + n - i));
                }
            }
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
            let (date, default_time) = match when {
                When::Date(d) => (d, None),
                When::Tonight => (self.today, Some(hm(20, 0))),
                When::DateTime(d, t) => return Some((Rem::At(d.and_time(t)), k + n - i)),
                When::Time(_) => return None,
            };
            let mut k2 = k + n;
            let at2 = self.w(k2) == "at";
            if at2 {
                k2 += 1;
            }
            if let Some((t, m)) = self.time_at(k2, at2) {
                return Some((Rem::Parts(Some(date), Some(t)), k2 + m - i));
            }
            return Some((Rem::Parts(Some(date), default_time), k + n - i));
        }
        if let Some((t, n)) = self.time_at(k, at) {
            let k2 = k + n;
            if let Some((When::Date(d), m)) = self.date_at(k2) {
                return Some((Rem::Parts(Some(d), Some(t)), k2 + m - i));
            }
            return Some((Rem::Parts(None, Some(t)), k2 - i));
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

    /// Repetition phrases. Returns the rule, an implied time and tokens used.
    fn recurrence_at(&self, i: usize) -> Option<(Recurrence, Option<NaiveTime>, usize)> {
        let w0 = self.w(i);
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

    fn every_at(&self, j: usize) -> Option<(Recurrence, Option<NaiveTime>, usize)> {
        let simple = |n: u16, u: RecurUnit| Recurrence::simple(n, u);
        let masked = |n: u16, mask: u8| Recurrence { every: n, unit: RecurUnit::Week, weekdays: mask, from_completion: false };
        let w0 = self.w(j);
        Some(match w0 {
            "" => return None,
            "day" => (simple(1, RecurUnit::Day), None, 1),
            "morning" => (simple(1, RecurUnit::Day), Some(hm(9, 0)), 1),
            "afternoon" => (simple(1, RecurUnit::Day), Some(hm(14, 0)), 1),
            "evening" => (simple(1, RecurUnit::Day), Some(hm(18, 0)), 1),
            "night" => (simple(1, RecurUnit::Day), Some(hm(20, 0)), 1),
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
                if let Some(nv) = num(w0) {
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
        loop {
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

    fn finish(mut self, input: &str) -> Parsed {
        let (today, now_t) = (self.today, self.now.time());
        if self.out.due_time.is_none() {
            if self.tonight {
                self.out.due_time = Some(hm(20, 0));
            } else if self.rec_time.is_some() {
                self.out.due_time = self.rec_time;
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
                if d == today && self.out.due_time.is_some_and(|t| t <= now_t) {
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
            Some(Rem::At(dt)) => self.out.reminder = Some(dt),
            Some(Rem::Parts(date, time)) => {
                let t = time.unwrap_or_else(|| hm(9, 0));
                let d = date
                    .or(self.out.due)
                    .unwrap_or_else(|| if t > now_t { today } else { add_days(today, 1) });
                self.out.reminder = Some(d.and_time(t));
            }
            None => {}
        }
        self.out.title = self.title(input);
        self.out
    }

    fn title(&self, input: &str) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(self.toks.len());
        for t in self.toks.iter().filter(|t| !t.used) {
            match t.kind {
                Kind::Word => parts.push(t.raw),
                Kind::Literal => {
                    let s = t.raw.trim();
                    if !s.is_empty() {
                        parts.push(s);
                    }
                }
                Kind::List => parts.push(t.full),
            }
        }
        let start = parts.iter().position(|p| !is_separator(p)).unwrap_or(parts.len());
        let end = parts.iter().rposition(|p| !is_separator(p)).map_or(start, |e| e + 1);
        let mut title = parts[start..end.max(start)].join(" ");
        let last_is_word = self.toks.iter().rev().find(|t| !t.used).is_some_and(|t| t.kind == Kind::Word);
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

// ===========================================================================
// Applying a parse result
// ===========================================================================

/// Lower-cased chars of a name with `_` and `-` treated as spaces.
fn name_chars(s: &str) -> impl Iterator<Item = char> + '_ {
    s.trim().chars().map(|c| if c == '_' || c == '-' { ' ' } else { c }).flat_map(char::to_lowercase)
}

fn name_eq(a: &str, b: &str) -> bool {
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
        return Some(r);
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

/// Build a task from `parsed`, insert it and toast where it went.
/// Returns the new task id.
pub fn apply(st: &mut AppState, parsed: Parsed) -> Id {
    let today = st.today;
    let mut missing_list: Option<String> = None;
    let to = match parsed.list.as_deref() {
        Some(name) => match match_place(&st.store, name) {
            Some(to) => to,
            None => {
                missing_list = Some(name.to_string());
                quick_add_place(st)
            }
        },
        None => quick_add_place(st),
    };

    let title = if parsed.title.trim().is_empty() { "Untitled task" } else { parsed.title.trim() };
    let mut t = Task::new(0, to.list, title);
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
    if auto_due_today(st, &parsed) {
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
    t.reminder = resolve_reminder(st, &parsed, t.due, t.due_time);
    t.reminder_fired = false;

    let (due, due_time, repeats) = (t.due, t.due_time, t.recurrence.is_some());
    let id = st.store.insert_task(t);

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
    let id = egui::Id::new(QUICK_ADD_ID);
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
    let c = theme::current(ui);
    let border = if had_focus { c.accent } else { c.border };
    egui::Frame::new()
        .fill(c.field)
        .stroke(egui::Stroke::new(1.0, border))
        .corner_radius(theme::card_radius())
        .inner_margin(4)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), |ui| {
                if !st.quick_add_text.trim().is_empty() {
                    add_clicked = ui.add(widgets::primary(ui, "Add")).on_hover_text("Add task (Enter)").clicked();
                }
                let help = crate::icons::button(ui, crate::icons::Icon::Info, false, "Examples for dates, tags and repeating tasks");
                egui::Popup::menu(&help).show(syntax_help);
                let te = egui::TextEdit::singleline(&mut st.quick_add_text)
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
        });
    let Some(resp) = field else { return };

    if st.focus_quick_add {
        resp.request_focus();
        st.focus_quick_add = false;
    }
    let has_focus = resp.has_focus();
    if escape && owned_focus && !has_focus {
        st.quick_add_text.clear();
    }
    ctx.data_mut(|d| d.insert_temp(owned_id, has_focus));
    if enter || add_clicked {
        let text = st.quick_add_text.trim();
        if !text.is_empty() {
            let parsed = parse(text, st.now, st.settings.week_starts_monday);
            apply(st, parsed);
            st.quick_add_text.clear();
        }
        // Keep the cursor in the bar for rapid entry.
        resp.request_focus();
    }
    if st.quick_add_folder.is_some() && st.quick_add_text.is_empty() && !resp.has_focus() {
        st.quick_add_folder = None;
    }

    if st.quick_add_text.trim().is_empty() {
        ctx.data_mut(|d| d.remove::<Arc<PreviewCache>>(cache_id));
    } else {
        let cache = cached_parse(&ctx, cache_id, &st.quick_add_text, st.now, st.settings.week_starts_monday);
        preview_row(ui, st, &cache.parsed);
    }
}

/// Live chips showing what the parser understood.
fn preview_row(ui: &mut egui::Ui, st: &AppState, p: &Parsed) {
    let pal = theme::palette(ui, &st.settings);
    let today = st.today;
    ui.add_space(2.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
        ui.label(RichText::new("\u{203a}").color(pal.muted));
        ui.label(RichText::new(widgets::ellipsize(&p.title, 80)).color(pal.muted).italics())
            .on_hover_text("Title");

        // Destination list.
        match p.list.as_deref() {
            Some(name) => match match_place(&st.store, name).and_then(|to| st.store.list(to.list).map(|l| (to, l))) {
                Some((to, l)) => {
                    widgets::pill(ui, &format!("@{}", st.store.place_name(to)), theme::rgb(l.color)).on_hover_text("List");
                }
                None => {
                    let fallback = st.store.place_name(quick_add_place(st));
                    widgets::pill(ui, &format!("@{name} not found"), pal.warn)
                        .on_hover_text(format!("No list matches; the task will go to {fallback}"));
                }
            },
            None => {
                widgets::pill(ui, &st.store.place_name(quick_add_place(st)), pal.muted).on_hover_text("List (type @name to choose)");
            }
        }

        let due = p.due.or(auto_due_today(st, p).then_some(today));
        if let Some(d) = due {
            let mut s = format!("\u{1f4c5} {}", widgets::friendly_date(d, today));
            if let Some(t) = p.due_time {
                s.push(' ');
                s.push_str(&widgets::friendly_time(t));
            }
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
            widgets::pill(ui, &s, color).on_hover_text(format!("Due {}", d.format("%A, %B %-d, %Y")));
        }
        if let Some(s) = p.start {
            widgets::pill(ui, &format!("\u{23f3} Starts {}", widgets::friendly_date(s, today)), pal.muted)
                .on_hover_text("Hidden from Today / Upcoming until this date");
        }
        if let Some(pr) = p.priority.filter(|pr| *pr != Priority::None) {
            widgets::pill(ui, &format!("\u{2691} {}", pr.label()), widgets::priority_color(pr, &pal)).on_hover_text("Priority");
        }
        if p.important || matches!(st.selection, Selection::Smart(Smart::Important)) {
            widgets::pill(ui, "\u{2605} Important", pal.warn);
        }
        let bg = theme::current(ui).base;
        let tag_pill = |ui: &mut egui::Ui, tag: &str| {
            let (text, fill) = crate::views::tags::colors(&st.store, tag, bg);
            widgets::pill_filled(ui, &format!("#{tag}"), text, fill)
        };
        for tag in &p.tags {
            tag_pill(ui, tag);
        }
        if let Selection::Tag(tag) = &st.selection {
            if !p.tags.iter().any(|x| tag_eq(x, tag)) {
                tag_pill(ui, tag).on_hover_text("Added from the current tag view");
            }
        }
        if let Some(r) = p.recurrence {
            widgets::pill(ui, &format!("\u{1f501} {}", r.describe()), pal.accent).on_hover_text("Repeats");
        }
        let reminder = resolve_reminder(st, p, due, due.and(p.due_time));
        if let Some(r) = reminder {
            let at_due = due.map(|d| d.and_time(p.due_time.unwrap_or_else(|| hm(9, 0))));
            let label = match (p.reminder, p.reminder_offset_min) {
                (None, Some(m)) if p.due.is_some() && at_due != Some(r) => format!("\u{23f0} {} before", format_minutes(m)),
                _ => format!("\u{23f0} {} {}", widgets::friendly_date(r.date(), today), widgets::friendly_time(r.time())),
            };
            widgets::pill(ui, &label, pal.warn)
                .on_hover_text(format!("Reminder at {} {}", r.date().format("%a %b %-d"), widgets::friendly_time(r.time())));
        }
        if let Some(m) = p.estimate_min {
            widgets::pill(ui, &format!("\u{23f1} ~{}", format_minutes(m)), pal.muted).on_hover_text("Estimated effort");
        }
    });
}

const HELP_ROWS: &[(&str, &str)] = &[
    ("tomorrow  fri  next mon  dec 5  12/24  in 3 days", "Due date"),
    ("next week  weekend  the 15th  end of month", "Due date"),
    ("5pm  17:30  at 9  noon  tonight  morning", "Time"),
    ("!1 !2 !3   p1   !high   !!!", "Priority"),
    ("*  or  !important", "Important"),
    ("#english", "Tag"),
    ("@school   @\"Computer Science\"", "List"),
    ("@school/tests", "Folder in a list"),
    ("every day  every mon, wed  weekdays  every 2 weeks", "Repeat"),
    ("remind 30m   remind at 4pm   remind tomorrow 9am", "Reminder"),
    ("start mon   defer next week", "Start (hidden until)"),
    ("~45m   ~1.5h", "Estimate"),
    ("\"next week\"", "Kept literally"),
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
    ui.weak("Recognised words are removed from the title. Enter adds the task and keeps the cursor here; Esc clears.");
    ui.weak("Example: Essay draft fri 5pm !high #english every week remind 1h");
}

// ===========================================================================
// Tests
// ===========================================================================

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
        let r = p("Move meeting from mon to tue");
        assert_eq!(r.due, Some(d(2026, 11, 23)));
        assert_eq!(r.title, "Move meeting from to tue");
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
        assert_eq!((r.title.as_str(), r.due), ("Game night", Some(d(2026, 11, 21))));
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
