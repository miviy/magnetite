//! iCalendar (`.ics`, RFC 5545) import and export.
//!
//! Imported files and subscribed feeds are untrusted. Parsing is a single
//! pass over the lines with hard limits on input size, line length, field
//! length and event count; nothing recurses and nothing is executed (alarm
//! sounds, attachments and procedures are ignored). Values that can't be
//! understood are skipped rather than guessed.
//!
//! Times are converted to the computer's local time: UTC (`Z`) through the
//! system time zone, and `TZID` times through the file's own `VTIMEZONE`
//! rules. A `TZID` without rules, and floating times, are read as local time.
//!
//! Export writes floating local times, so a weekly 9am class stays at 9am
//! across daylight-saving changes wherever the file is opened.

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc, Weekday};

use crate::events::{self, Event};
use crate::model::{RecurUnit, Recurrence, Task};

/// Largest file or feed accepted.
pub const MAX_BYTES: usize = 10 * 1024 * 1024;
/// Most events read from one file.
pub const MAX_EVENTS: usize = 20_000;
/// Longest unfolded line kept; the rest of a longer line is dropped.
const MAX_LINE: usize = 256 * 1024;
/// Occurrences written out for a rule that has no equivalent here
/// ("second Tuesday of every month").
const MAX_EXPANDED: usize = 400;
/// Nested components tracked (VCALENDAR > VEVENT > VALARM needs three).
const MAX_DEPTH: usize = 8;

/// What a file contained.
#[derive(Debug, Default)]
pub struct Imported {
    /// `X-WR-CALNAME`, when the file names its calendar.
    pub name: Option<String>,
    /// `X-APPLE-CALENDAR-COLOR`, when given.
    pub color: Option<[u8; 3]>,
    pub events: Vec<Event>,
    /// Repeating events whose rule had no equivalent and kept only their
    /// first occurrence.
    pub simplified: usize,
    /// Events without a usable start, or cancelled.
    pub skipped: usize,
    /// The file had more than [`MAX_EVENTS`] events.
    pub truncated: bool,
}

/// Parse `.ics` text, converting UTC times with the system time zone.
pub fn parse(text: &str) -> Result<Imported, String> {
    parse_with(text, |utc| Local.from_utc_datetime(&utc).naive_local())
}

/// Parse `.ics` text with a custom UTC → local conversion (for tests).
pub fn parse_with(text: &str, to_local: impl Fn(NaiveDateTime) -> NaiveDateTime) -> Result<Imported, String> {
    if text.len() > MAX_BYTES {
        return Err(format!("The calendar is larger than {} MB", MAX_BYTES / (1024 * 1024)));
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if !text.lines().take(20).any(|l| l.trim().eq_ignore_ascii_case("BEGIN:VCALENDAR")) {
        return Err("This is not an iCalendar (.ics) file".into());
    }
    let mut r = Reader::default();
    for line in Unfold::new(text) {
        r.line(&line);
        if r.out.truncated {
            break;
        }
    }
    Ok(r.finish(&to_local))
}

// ===========================================================================
// Lines and properties
// ===========================================================================

/// Joins folded lines (a line starting with a space or tab continues the
/// previous one), keeping at most [`MAX_LINE`] bytes of each.
struct Unfold<'a> {
    lines: std::iter::Peekable<std::str::Split<'a, char>>,
}

impl<'a> Unfold<'a> {
    fn new(text: &'a str) -> Self {
        Self { lines: text.split('\n').peekable() }
    }
}

impl Iterator for Unfold<'_> {
    type Item = String;
    fn next(&mut self) -> Option<String> {
        let first = self.lines.next()?;
        let mut line = String::from(first.strip_suffix('\r').unwrap_or(first));
        truncate_at(&mut line, MAX_LINE);
        while let Some(next) = self.lines.peek() {
            let Some(rest) = next.strip_prefix([' ', '\t']) else { break };
            let rest = rest.strip_suffix('\r').unwrap_or(rest);
            if line.len() < MAX_LINE {
                line.push_str(rest);
                truncate_at(&mut line, MAX_LINE);
            }
            self.lines.next();
        }
        Some(line)
    }
}

fn truncate_at(s: &mut String, max: usize) {
    if s.len() > max {
        let mut cut = max;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
    }
}

/// One content line: `NAME;PARAM=value:VALUE`.
struct Prop<'a> {
    name: String,
    params: Vec<(String, &'a str)>,
    value: &'a str,
}

impl Prop<'_> {
    fn param(&self, name: &str) -> Option<&str> {
        self.params.iter().find(|(n, _)| n == name).map(|(_, v)| *v)
    }
}

fn parse_prop(line: &str) -> Option<Prop<'_>> {
    let name_end = line.find([';', ':'])?;
    let name = line[..name_end].trim().to_ascii_uppercase();
    if name.is_empty() {
        return None;
    }
    let mut params = Vec::new();
    let mut rest = &line[name_end..];
    while let Some(after) = rest.strip_prefix(';') {
        let eq = after.find('=')?;
        let pname = after[..eq].trim().to_ascii_uppercase();
        let tail = &after[eq + 1..];
        let (value, next) = if let Some(quoted) = tail.strip_prefix('"') {
            let close = quoted.find('"')?;
            (&quoted[..close], &quoted[close + 1..])
        } else {
            let end = tail.find([';', ':']).unwrap_or(tail.len());
            (&tail[..end], &tail[end..])
        };
        if params.len() < 32 {
            params.push((pname, value));
        }
        rest = next;
    }
    let value = rest.strip_prefix(':')?;
    Some(Prop { name, params, value })
}

/// Undo TEXT escaping (`\n`, `\,`, `\;`, `\\`).
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// Control characters and the invisible direction overrides that could
/// disguise text ("evil\u{202e}txt.exe").
fn hidden(c: char) -> bool {
    c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}')
}

/// Text for a one-line field: nothing hidden, collapsed spaces.
fn one_line(s: &str, max: usize) -> String {
    let text = unescape(s);
    let joined: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().filter(|c| !hidden(*c)).take(max).collect()
}

/// Multi-line text: keeps line breaks and tabs, drops other hidden characters.
fn multi_line(s: &str, max: usize) -> String {
    let text = unescape(s);
    let text = text.replace("\r\n", "\n");
    text.chars().filter(|c| *c == '\n' || *c == '\t' || !hidden(*c)).take(max).collect::<String>().trim().to_string()
}

// ===========================================================================
// Times
// ===========================================================================

/// A DATE or DATE-TIME as written, resolved once every time zone is known.
#[derive(Clone, Debug, PartialEq)]
struct RawTime {
    value: String,
    tzid: Option<String>,
    date_only: bool,
}

impl RawTime {
    fn from_prop(p: &Prop) -> Option<Self> {
        let value = p.value.trim().split(',').next()?.trim().to_string();
        if value.is_empty() || value.len() > 32 {
            return None;
        }
        let date_only = p.param("VALUE").is_some_and(|v| v.eq_ignore_ascii_case("DATE")) || value.len() == 8;
        Some(Self { value, tzid: p.param("TZID").map(|t| t.trim().to_string()), date_only })
    }

    /// Every value of a list property such as EXDATE.
    fn list_from_prop(p: &Prop, out: &mut Vec<RawTime>) {
        let date_only = p.param("VALUE").is_some_and(|v| v.eq_ignore_ascii_case("DATE"));
        let tzid = p.param("TZID").map(|t| t.trim().to_string());
        for v in p.value.split(',').map(str::trim).filter(|v| !v.is_empty() && v.len() <= 32).take(1000) {
            out.push(RawTime { value: v.to_string(), tzid: tzid.clone(), date_only: date_only || v.len() == 8 });
        }
    }
}

fn parse_date(s: &str) -> Option<NaiveDate> {
    if s.len() != 8 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    NaiveDate::from_ymd_opt(s[..4].parse().ok()?, s[4..6].parse().ok()?, s[6..8].parse().ok()?)
}

/// `YYYYMMDDTHHMMSS` with an optional trailing `Z`. Returns the time and
/// whether it is UTC.
fn parse_datetime(s: &str) -> Option<(NaiveDateTime, bool)> {
    let (body, utc) = match s.strip_suffix(['Z', 'z']) {
        Some(b) => (b, true),
        None => (s, false),
    };
    if body.len() != 15 || body.as_bytes()[8] != b'T' {
        return None;
    }
    let date = parse_date(&body[..8])?;
    let t = &body[9..];
    if !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // A leap second (60) becomes the last second of the minute.
    let sec = t[4..6].parse::<u32>().ok()?.min(59);
    let time = NaiveTime::from_hms_opt(t[..2].parse().ok()?, t[2..4].parse().ok()?, sec)?;
    Some((date.and_time(time), utc))
}

/// `[+-]P[nW][nD][T[nH][nM][nS]]` in seconds.
fn parse_duration(s: &str) -> Option<i64> {
    let s = s.trim();
    let (neg, s) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let s = s.strip_prefix(['P', 'p'])?;
    let mut total: i64 = 0;
    let mut num: Option<i64> = None;
    let mut in_time = false;
    for c in s.chars() {
        match c {
            '0'..='9' => {
                let digit = i64::from(c as u8 - b'0');
                num = Some(num.unwrap_or(0).checked_mul(10)?.checked_add(digit)?);
            }
            'T' | 't' => in_time = true,
            _ => {
                let n = num.take()?;
                let unit = match (c.to_ascii_uppercase(), in_time) {
                    ('W', false) => 7 * 86_400,
                    ('D', false) => 86_400,
                    ('H', true) => 3_600,
                    ('M', true) => 60,
                    ('S', true) => 1,
                    _ => return None,
                };
                total = total.checked_add(n.checked_mul(unit)?)?;
            }
        }
    }
    if num.is_some() || total > 10 * 365 * 86_400 {
        return None;
    }
    Some(if neg { -total } else { total })
}

fn is_utc_zone(tzid: &str) -> bool {
    let t = tzid.trim_start_matches('/').to_ascii_lowercase();
    matches!(t.as_str(), "utc" | "gmt" | "z" | "etc/utc" | "etc/gmt" | "etc/zulu" | "zulu" | "universal" | "etc/universal")
        || t.contains("coordinated universal time")
}

/// One STANDARD or DAYLIGHT block of a VTIMEZONE.
#[derive(Clone, Debug, Default)]
struct ZoneRule {
    /// UTC offset before / after the change, in seconds.
    from: i32,
    to: i32,
    /// First change, in local wall time.
    start: Option<NaiveDateTime>,
    /// Yearly rule: month, nth weekday (negative counts from the month's end).
    yearly: Option<(u32, i8, Weekday)>,
    until: Option<NaiveDateTime>,
    /// Extra one-off changes.
    dates: Vec<NaiveDateTime>,
}

impl ZoneRule {
    /// Changes in `year - 1` and `year`.
    fn onsets(&self, year: i32, out: &mut Vec<NaiveDateTime>) {
        let Some(start) = self.start else { return };
        match self.yearly {
            Some((month, nth, wd)) => {
                for y in [year - 1, year] {
                    if let Some(d) = nth_weekday(y, month, nth, wd) {
                        let at = d.and_time(start.time());
                        if at >= start && self.until.is_none_or(|u| at <= u) {
                            out.push(at);
                        }
                    }
                }
            }
            None => out.push(start),
        }
        out.extend(self.dates.iter().copied());
    }
}

/// The `nth` (1-based; negative counts back from the end) weekday of a month.
fn nth_weekday(year: i32, month: u32, nth: i8, wd: Weekday) -> Option<NaiveDate> {
    if nth > 0 {
        return NaiveDate::from_weekday_of_month_opt(year, month, wd, nth as u8);
    }
    let first_next = if month == 12 { NaiveDate::from_ymd_opt(year + 1, 1, 1)? } else { NaiveDate::from_ymd_opt(year, month + 1, 1)? };
    let last = first_next.pred_opt()?;
    let back = (last.weekday().num_days_from_monday() + 7 - wd.num_days_from_monday()) % 7;
    let mut d = last - Duration::days(i64::from(back));
    for _ in 1..(-i32::from(nth)) {
        d -= Duration::days(7);
    }
    (d.month() == month).then_some(d)
}

/// UTC offset (seconds) in effect at a wall-clock time of the zone.
fn zone_offset(rules: &[ZoneRule], wall: NaiveDateTime) -> Option<i32> {
    let mut onsets = Vec::new();
    let mut best: Option<(NaiveDateTime, i32)> = None;
    for r in rules {
        onsets.clear();
        r.onsets(wall.year(), &mut onsets);
        for &at in &onsets {
            if at <= wall && best.is_none_or(|(b, _)| at > b) {
                best = Some((at, r.to));
            }
        }
    }
    best.map(|(_, o)| o).or_else(|| rules.iter().filter(|r| r.start.is_some()).min_by_key(|r| r.start).map(|r| r.from))
}

fn parse_offset(s: &str) -> Option<i32> {
    let s = s.trim();
    let sign = match s.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let d = &s[1..];
    if !(d.len() == 4 || d.len() == 6) || !d.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let h: i32 = d[..2].parse().ok()?;
    let m: i32 = d[2..4].parse().ok()?;
    let sec: i32 = if d.len() == 6 { d[4..6].parse().ok()? } else { 0 };
    (h < 24 && m < 60).then_some(sign * (h * 3600 + m * 60 + sec))
}

fn weekday_code(s: &str) -> Option<Weekday> {
    Some(match s.to_ascii_uppercase().as_str() {
        "MO" => Weekday::Mon,
        "TU" => Weekday::Tue,
        "WE" => Weekday::Wed,
        "TH" => Weekday::Thu,
        "FR" => Weekday::Fri,
        "SA" => Weekday::Sat,
        "SU" => Weekday::Sun,
        _ => return None,
    })
}

const WEEKDAY_CODES: [&str; 7] = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];

/// A BYDAY entry: `MO`, `2TU`, `-1FR`. Returns (nth, weekday), nth 0 = every.
fn byday(s: &str) -> Option<(i8, Weekday)> {
    let s = s.trim();
    if s.len() < 2 || !s.is_char_boundary(s.len() - 2) {
        return None;
    }
    let (n, code) = s.split_at(s.len() - 2);
    let wd = weekday_code(code)?;
    let n: i8 = if n.is_empty() { 0 } else { n.parse().ok()? };
    (-5..=5).contains(&n).then_some((n, wd))
}

// ===========================================================================
// Repeat rules
// ===========================================================================

#[derive(Clone, Debug, Default)]
struct Rule {
    freq: Option<RecurUnit>,
    interval: u16,
    byday: Vec<(i8, Weekday)>,
    bymonthday: Vec<i32>,
    bymonth: Vec<u32>,
    until: Option<RawTime>,
    count: Option<u32>,
    /// Parts with no equivalent here (BYSETPOS, BYHOUR, …).
    other: bool,
}

fn parse_rule(s: &str) -> Rule {
    let mut r = Rule { interval: 1, ..Default::default() };
    for part in s.split(';').take(32) {
        let Some((k, v)) = part.split_once('=') else { continue };
        let v = v.trim();
        match k.trim().to_ascii_uppercase().as_str() {
            "FREQ" => {
                r.freq = match v.to_ascii_uppercase().as_str() {
                    "DAILY" => Some(RecurUnit::Day),
                    "WEEKLY" => Some(RecurUnit::Week),
                    "MONTHLY" => Some(RecurUnit::Month),
                    "YEARLY" => Some(RecurUnit::Year),
                    _ => None,
                }
            }
            "INTERVAL" => r.interval = v.parse::<u16>().unwrap_or(1).max(1),
            "COUNT" => r.count = v.parse().ok(),
            "UNTIL" => {
                r.until = (v.len() <= 32).then(|| RawTime { value: v.to_string(), tzid: None, date_only: v.len() == 8 })
            }
            "BYDAY" => {
                for d in v.split(',').take(64) {
                    match byday(d) {
                        Some(x) => r.byday.push(x),
                        None => r.other = true,
                    }
                }
            }
            "BYMONTHDAY" => r.bymonthday.extend(v.split(',').take(64).filter_map(|x| x.trim().parse::<i32>().ok())),
            "BYMONTH" => r.bymonth.extend(v.split(',').take(12).filter_map(|x| x.trim().parse::<u32>().ok())),
            "WKST" => {}
            _ => r.other = true,
        }
    }
    r
}

/// How a rule maps onto this app's repeats.
enum Plan {
    Repeat(Recurrence),
    /// The nth weekday of a month (monthly, or yearly in one month).
    Nth { months: u32, nth: i8, wd: Weekday },
    /// No equivalent: keep the first occurrence only.
    FirstOnly,
}

fn plan(rule: &Rule, start: NaiveDate) -> Plan {
    let Some(unit) = rule.freq else { return Plan::FirstOnly };
    if rule.other {
        return Plan::FirstOnly;
    }
    let every = rule.interval;
    let plain: Option<u8> = rule.byday.iter().try_fold(0u8, |mask, (n, wd)| (*n == 0).then(|| mask | (1 << wd.num_days_from_monday())));
    let month_day_ok = rule.bymonthday.is_empty() || rule.bymonthday == [start.day() as i32];
    let month_ok = rule.bymonth.is_empty() || rule.bymonth == [start.month()];
    match unit {
        RecurUnit::Day if rule.bymonthday.is_empty() && rule.bymonth.is_empty() => match plain {
            Some(0) => Plan::Repeat(Recurrence::simple(every, RecurUnit::Day)),
            // "Every weekday" is written as daily on Mon–Fri.
            Some(mask) if every == 1 => Plan::Repeat(Recurrence { weekdays: mask, ..Recurrence::simple(1, RecurUnit::Week) }),
            _ => Plan::FirstOnly,
        },
        RecurUnit::Week if rule.bymonthday.is_empty() && rule.bymonth.is_empty() => match plain {
            Some(mask) => Plan::Repeat(Recurrence { weekdays: mask, ..Recurrence::simple(every, RecurUnit::Week) }),
            None => Plan::FirstOnly,
        },
        RecurUnit::Month if rule.bymonth.is_empty() => match (rule.byday.as_slice(), month_day_ok) {
            ([], true) => Plan::Repeat(Recurrence::simple(every, RecurUnit::Month)),
            ([(nth, wd)], _) if *nth != 0 && rule.bymonthday.is_empty() => Plan::Nth { months: u32::from(every), nth: *nth, wd: *wd },
            _ => Plan::FirstOnly,
        },
        RecurUnit::Year => match (rule.byday.as_slice(), month_ok, month_day_ok) {
            ([], true, true) => Plan::Repeat(Recurrence::simple(every, RecurUnit::Year)),
            ([(nth, wd)], true, _) if *nth != 0 && rule.bymonthday.is_empty() => {
                Plan::Nth { months: 12 * u32::from(every), nth: *nth, wd: *wd }
            }
            _ => Plan::FirstOnly,
        },
        _ => Plan::FirstOnly,
    }
}

// ===========================================================================
// Reader
// ===========================================================================

#[derive(Clone, Debug, Default)]
struct RawEvent {
    uid: String,
    summary: String,
    location: String,
    description: String,
    url: String,
    start: Option<RawTime>,
    end: Option<RawTime>,
    duration: Option<i64>,
    rrule: Option<String>,
    exdates: Vec<RawTime>,
    recurrence_id: Option<RawTime>,
    cancelled: bool,
    alert_min: Option<u32>,
}

#[derive(Default)]
struct Reader {
    stack: Vec<String>,
    /// Components deeper than MAX_DEPTH (ignored, but still counted).
    overflow: usize,
    event: Option<RawEvent>,
    events: Vec<RawEvent>,
    zone_id: Option<String>,
    zone_rule: Option<ZoneRule>,
    zone_rules: Vec<ZoneRule>,
    zones: Vec<(String, Vec<ZoneRule>)>,
    default_zone: Option<String>,
    out: Imported,
}

impl Reader {
    fn top(&self) -> &str {
        self.stack.last().map(String::as_str).unwrap_or("")
    }

    fn line(&mut self, line: &str) {
        let Some(p) = parse_prop(line) else { return };
        match p.name.as_str() {
            "BEGIN" => return self.begin(p.value.trim().to_ascii_uppercase()),
            "END" => return self.end(&p.value.trim().to_ascii_uppercase()),
            _ => {}
        }
        if self.overflow > 0 {
            return;
        }
        match self.top() {
            "VCALENDAR" => self.calendar_prop(&p),
            "VEVENT" => self.event_prop(&p),
            "VALARM" if self.stack.iter().any(|c| c == "VEVENT") => self.alarm_prop(&p),
            "VTIMEZONE" if p.name == "TZID" => self.zone_id = Some(p.value.trim().to_string()),
            "STANDARD" | "DAYLIGHT" => self.zone_prop(&p),
            _ => {}
        }
    }

    fn begin(&mut self, name: String) {
        if self.overflow > 0 || self.stack.len() >= MAX_DEPTH {
            self.overflow += 1;
            return;
        }
        match name.as_str() {
            "VEVENT" if self.top() == "VCALENDAR" => self.event = Some(RawEvent::default()),
            "VTIMEZONE" => {
                self.zone_id = None;
                self.zone_rules.clear();
            }
            "STANDARD" | "DAYLIGHT" if self.top() == "VTIMEZONE" => self.zone_rule = Some(ZoneRule::default()),
            _ => {}
        }
        self.stack.push(name);
    }

    fn end(&mut self, name: &str) {
        if self.overflow > 0 {
            self.overflow -= 1;
            return;
        }
        // Tolerate a missing END by closing back to the matching BEGIN.
        let Some(pos) = self.stack.iter().rposition(|c| c == name) else { return };
        self.stack.truncate(pos);
        match name {
            "VEVENT" => {
                if let Some(e) = self.event.take() {
                    if self.events.len() >= MAX_EVENTS {
                        self.out.truncated = true;
                    } else {
                        self.events.push(e);
                    }
                }
            }
            "STANDARD" | "DAYLIGHT" => {
                if let Some(r) = self.zone_rule.take() {
                    self.zone_rules.push(r);
                }
            }
            "VTIMEZONE" => {
                if let Some(id) = self.zone_id.take() {
                    if self.zones.len() < 200 {
                        self.zones.push((id, std::mem::take(&mut self.zone_rules)));
                    }
                }
            }
            _ => {}
        }
    }

    fn calendar_prop(&mut self, p: &Prop) {
        match p.name.as_str() {
            "X-WR-CALNAME" => {
                let name = one_line(p.value, 200);
                if !name.is_empty() {
                    self.out.name = Some(name);
                }
            }
            "X-APPLE-CALENDAR-COLOR" | "COLOR" => {
                if let Some(c) = hex_color(p.value.trim()) {
                    self.out.color = Some(c);
                }
            }
            "X-WR-TIMEZONE" => self.default_zone = Some(p.value.trim().to_string()),
            _ => {}
        }
    }

    fn event_prop(&mut self, p: &Prop) {
        let Some(e) = self.event.as_mut() else { return };
        match p.name.as_str() {
            "UID" => e.uid = one_line(p.value, 500),
            "SUMMARY" => e.summary = one_line(p.value, events::MAX_TITLE_CHARS),
            "LOCATION" => e.location = one_line(p.value, events::MAX_FIELD_CHARS),
            "DESCRIPTION" => e.description = multi_line(p.value, events::MAX_NOTES_CHARS),
            "URL" | "X-GOOGLE-CONFERENCE" if e.url.is_empty() => e.url = safe_link(p.value).unwrap_or_default(),
            "DTSTART" => e.start = RawTime::from_prop(p),
            "DTEND" => e.end = RawTime::from_prop(p),
            "DURATION" => e.duration = parse_duration(p.value),
            "RRULE" if e.rrule.is_none() => e.rrule = Some(p.value.chars().take(1000).collect()),
            "EXDATE" if e.exdates.len() < 1000 => RawTime::list_from_prop(p, &mut e.exdates),
            "RECURRENCE-ID" => e.recurrence_id = RawTime::from_prop(p),
            "STATUS" => e.cancelled = p.value.trim().eq_ignore_ascii_case("CANCELLED"),
            _ => {}
        }
    }

    fn alarm_prop(&mut self, p: &Prop) {
        let Some(e) = self.event.as_mut() else { return };
        if p.name != "TRIGGER" || e.alert_min.is_some() {
            return;
        }
        // Only alerts relative to the start ("15 minutes before").
        if p.param("VALUE").is_some_and(|v| v.eq_ignore_ascii_case("DATE-TIME"))
            || p.param("RELATED").is_some_and(|v| v.eq_ignore_ascii_case("END"))
        {
            return;
        }
        if let Some(secs) = parse_duration(p.value) {
            if secs <= 0 {
                e.alert_min = u32::try_from(-secs / 60).ok().map(|m| m.min(4 * 7 * 24 * 60));
            }
        }
    }

    fn zone_prop(&mut self, p: &Prop) {
        let Some(r) = self.zone_rule.as_mut() else { return };
        match p.name.as_str() {
            "TZOFFSETFROM" => r.from = parse_offset(p.value).unwrap_or(0),
            "TZOFFSETTO" => r.to = parse_offset(p.value).unwrap_or(0),
            "DTSTART" => r.start = parse_datetime(p.value.trim()).map(|(t, _)| t),
            "RDATE" => {
                for v in p.value.split(',').take(100) {
                    if let Some((t, _)) = parse_datetime(v.trim()) {
                        r.dates.push(t);
                    }
                }
            }
            "RRULE" => {
                let rule = parse_rule(p.value);
                if rule.freq == Some(RecurUnit::Year) {
                    if let ([month], [(nth, wd)]) = (rule.bymonth.as_slice(), rule.byday.as_slice()) {
                        if *nth != 0 && (1..=12).contains(month) {
                            r.yearly = Some((*month, *nth, *wd));
                        }
                    }
                    r.until = rule.until.and_then(|u| parse_datetime(&u.value).map(|(t, _)| t));
                }
            }
            _ => {}
        }
    }

    /// Resolve a time to local time. `None` when it can't be read.
    fn resolve(&self, t: &RawTime, to_local: &dyn Fn(NaiveDateTime) -> NaiveDateTime) -> Option<(NaiveDateTime, bool)> {
        if t.date_only {
            return parse_date(t.value.get(..8)?).map(|d| (d.and_time(NaiveTime::MIN), true));
        }
        let (wall, utc) = parse_datetime(&t.value)?;
        if utc {
            return Some((to_local(wall), false));
        }
        let zone = t.tzid.as_deref().or(self.default_zone.as_deref());
        let Some(zone) = zone else { return Some((wall, false)) };
        if is_utc_zone(zone) {
            return Some((to_local(wall), false));
        }
        match self.zones.iter().find(|(id, _)| id == zone).and_then(|(_, rules)| zone_offset(rules, wall)) {
            Some(offset) => Some((to_local(wall - Duration::seconds(i64::from(offset))), false)),
            // Unknown zone: most likely the user's own.
            None => Some((wall, false)),
        }
    }

    fn finish(mut self, to_local: &dyn Fn(NaiveDateTime) -> NaiveDateTime) -> Imported {
        let raw = std::mem::take(&mut self.events);
        // Moved or cancelled occurrences of a series, by UID: their original starts.
        let mut overridden: Vec<(String, NaiveDate)> = Vec::new();
        for e in raw.iter().filter(|e| e.recurrence_id.is_some()) {
            if let Some((t, _)) = e.recurrence_id.as_ref().and_then(|r| self.resolve(r, to_local)) {
                overridden.push((e.uid.clone(), t.date()));
            }
        }
        let mut out = Vec::new();
        for e in &raw {
            if out.len() >= MAX_EVENTS {
                self.out.truncated = true;
                break;
            }
            if e.cancelled {
                self.out.skipped += 1;
                continue;
            }
            let Some((start, all_day)) = e.start.as_ref().and_then(|s| self.resolve(s, to_local)) else {
                self.out.skipped += 1;
                continue;
            };
            let end = match (&e.end, e.duration) {
                (Some(end), _) => self.resolve(end, to_local).map(|(t, _)| t),
                (None, Some(secs)) => start.checked_add_signed(Duration::seconds(secs)),
                (None, None) if all_day => Some(start + Duration::days(1)),
                (None, None) => Some(start),
            };
            let end = end.filter(|t| *t >= start).unwrap_or(if all_day { start + Duration::days(1) } else { start });
            let mut ev = Event::new(0, e.summary.clone(), start, end);
            ev.all_day = all_day;
            ev.location = e.location.clone();
            ev.notes = e.description.clone();
            ev.url = e.url.clone();
            ev.uid = e.uid.clone();
            ev.alert_min = e.alert_min;
            if ev.title.trim().is_empty() {
                ev.title = "Untitled event".into();
            }
            if e.recurrence_id.is_some() {
                // A moved occurrence: its own event, apart from the series.
                ev.uid = format!("{}#{}", e.uid, start.format("%Y%m%dT%H%M%S"));
                out.push(ev);
                continue;
            }
            let mut skip: Vec<NaiveDate> = e.exdates.iter().filter_map(|x| self.resolve(x, to_local)).map(|(t, _)| t.date()).collect();
            skip.extend(overridden.iter().filter(|(uid, _)| !uid.is_empty() && *uid == e.uid).map(|(_, d)| *d));
            match &e.rrule {
                None => out.push(ev),
                Some(text) => self.apply_rule(ev, &parse_rule(text), skip, to_local, &mut out),
            }
        }
        self.out.events = out;
        self.out
    }

    fn apply_rule(
        &mut self,
        mut ev: Event,
        rule: &Rule,
        skip: Vec<NaiveDate>,
        to_local: &dyn Fn(NaiveDateTime) -> NaiveDateTime,
        out: &mut Vec<Event>,
    ) {
        let start = ev.start;
        // The last day an occurrence may start on.
        let until = rule.until.as_ref().and_then(|u| {
            let (t, date_only) = self.resolve(u, to_local)?;
            Some(if !date_only && t.time() < start.time() { t.date().pred_opt()? } else { t.date() })
        });
        match plan(rule, start.date()) {
            Plan::Repeat(rec) => {
                ev.repeat = Some(rec);
                ev.repeat_until = until;
                if let Some(count) = rule.count {
                    // COUNT includes skipped dates; find the date of the last one.
                    let mut last = start.date();
                    let mut n = 1;
                    while n < count.min(5000) {
                        let next = rec.next_after(last);
                        if next <= last {
                            break;
                        }
                        last = next;
                        n += 1;
                    }
                    ev.repeat_until = Some(ev.repeat_until.map_or(last, |u| u.min(last)));
                }
                ev.skip = skip;
                ev.skip.sort_unstable();
                ev.skip.dedup();
                out.push(ev);
            }
            Plan::Nth { months, nth, wd } => {
                let len = ev.duration();
                let limit = rule.count.unwrap_or(MAX_EXPANDED as u32).min(MAX_EXPANDED as u32) as usize;
                let last = until.unwrap_or(start.date() + Duration::days(5 * 366));
                let mut month = start.date().with_day(1).unwrap_or(start.date());
                let mut made = 0;
                for _ in 0..(MAX_EXPANDED * 12) {
                    if made >= limit || month > last {
                        break;
                    }
                    if let Some(day) = nth_weekday(month.year(), month.month(), nth, wd) {
                        if day >= start.date() && day <= last {
                            made += 1;
                            if !skip.contains(&day) {
                                let mut copy = ev.clone();
                                copy.start = day.and_time(start.time());
                                copy.end = copy.start + len;
                                copy.uid = format!("{}#{}", ev.uid, day.format("%Y%m%d"));
                                out.push(copy);
                            }
                        }
                    }
                    month = crate::model::add_months(month, months as i32);
                }
            }
            Plan::FirstOnly => {
                self.out.simplified += 1;
                out.push(ev);
            }
        }
    }
}

/// `#RRGGBB` (or `RRGGBB`), ignoring a trailing alpha pair.
fn hex_color(s: &str) -> Option<[u8; 3]> {
    let h = s.strip_prefix('#').unwrap_or(s);
    if !(h.len() == 6 || h.len() == 8) || !h.is_ascii() {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

/// An `http(s)` link fit to open, or `None`.
pub fn safe_link(s: &str) -> Option<String> {
    let s = s.trim();
    let lower = s.get(..8).map(str::to_ascii_lowercase).unwrap_or_default();
    let ok_scheme = lower.starts_with("https://") || lower.starts_with("http://");
    let ok_chars = s.len() <= events::MAX_FIELD_CHARS && !s.chars().any(|c| c.is_whitespace() || c.is_control() || c == '"');
    (ok_scheme && ok_chars && s.len() > 8).then(|| s.to_string())
}

// ===========================================================================
// Writer
// ===========================================================================

/// An `.ics` file with `events`, plus (optionally) task due dates as
/// events so another calendar app shows deadlines too.
pub fn write(name: &str, events: &[&Event], deadlines: &[&Task], stamp: DateTime<Utc>) -> String {
    let mut w = Writer::default();
    w.line("BEGIN:VCALENDAR");
    w.line("VERSION:2.0");
    w.line("PRODID:-//Magnetite//Calendar//EN");
    w.line("CALSCALE:GREGORIAN");
    w.line("METHOD:PUBLISH");
    w.prop("X-WR-CALNAME", &escape(name));
    let stamp = stamp.format("%Y%m%dT%H%M%SZ").to_string();
    for e in events {
        w.line("BEGIN:VEVENT");
        let uid = if e.uid.is_empty() { format!("event-{}@magnetite", e.id) } else { e.uid.clone() };
        w.prop("UID", &escape(&uid));
        w.prop("DTSTAMP", &stamp);
        if e.all_day {
            w.prop("DTSTART;VALUE=DATE", &e.start.format("%Y%m%d").to_string());
            w.prop("DTEND;VALUE=DATE", &e.end.format("%Y%m%d").to_string());
        } else {
            w.prop("DTSTART", &e.start.format("%Y%m%dT%H%M%S").to_string());
            w.prop("DTEND", &e.end.format("%Y%m%dT%H%M%S").to_string());
        }
        w.prop("SUMMARY", &escape(&e.title));
        if !e.location.is_empty() {
            w.prop("LOCATION", &escape(&e.location));
        }
        if !e.notes.is_empty() {
            w.prop("DESCRIPTION", &escape(&e.notes));
        }
        if let Some(url) = safe_link(&e.url) {
            w.prop("URL", &url);
        }
        if let Some(rule) = &e.repeat {
            w.prop("RRULE", &rrule(rule, e.repeat_until, e.all_day, e.start.time()));
            for d in &e.skip {
                if e.all_day {
                    w.prop("EXDATE;VALUE=DATE", &d.format("%Y%m%d").to_string());
                } else {
                    w.prop("EXDATE", &d.and_time(e.start.time()).format("%Y%m%dT%H%M%S").to_string());
                }
            }
        }
        if let Some(min) = e.alert_min {
            w.line("BEGIN:VALARM");
            w.line("ACTION:DISPLAY");
            w.prop("DESCRIPTION", &escape(&e.title));
            w.prop("TRIGGER", &if min == 0 { "PT0M".to_string() } else { format!("-PT{min}M") });
            w.line("END:VALARM");
        }
        w.line("END:VEVENT");
    }
    for t in deadlines {
        let Some(due) = t.due else { continue };
        w.line("BEGIN:VEVENT");
        w.prop("UID", &format!("task-{}-{}@magnetite", t.id, t.created.format("%Y%m%dT%H%M%S")));
        w.prop("DTSTAMP", &stamp);
        match t.due_time {
            Some(time) => {
                let at = due.and_time(time).format("%Y%m%dT%H%M%S").to_string();
                w.prop("DTSTART", &at);
                w.prop("DTEND", &at);
            }
            None => {
                w.prop("DTSTART;VALUE=DATE", &due.format("%Y%m%d").to_string());
                w.prop("DTEND;VALUE=DATE", &(due + Duration::days(1)).format("%Y%m%d").to_string());
            }
        }
        w.prop("SUMMARY", &escape(&format!("Due: {}", t.title)));
        if !t.notes.is_empty() {
            w.prop("DESCRIPTION", &escape(&t.notes));
        }
        if let Some(rule) = t.recurrence.filter(|r| !r.from_completion) {
            w.prop("RRULE", &rrule(&rule, None, t.due_time.is_none(), t.due_time.unwrap_or(NaiveTime::MIN)));
        }
        w.prop("TRANSP", "TRANSPARENT");
        w.line("END:VEVENT");
    }
    w.line("END:VCALENDAR");
    w.out
}

fn rrule(rule: &Recurrence, until: Option<NaiveDate>, all_day: bool, time: NaiveTime) -> String {
    let freq = match rule.unit {
        RecurUnit::Day => "DAILY",
        RecurUnit::Week => "WEEKLY",
        RecurUnit::Month => "MONTHLY",
        RecurUnit::Year => "YEARLY",
    };
    let mut s = format!("FREQ={freq}");
    if rule.every > 1 {
        s.push_str(&format!(";INTERVAL={}", rule.every));
    }
    if rule.unit == RecurUnit::Week && rule.weekdays & 0x7f != 0 {
        let days: Vec<&str> = (0..7).filter(|i| rule.weekdays & (1 << i) != 0).map(|i| WEEKDAY_CODES[i]).collect();
        s.push_str(&format!(";BYDAY={}", days.join(",")));
    }
    if let Some(u) = until {
        // Same value type as DTSTART (a floating time for floating starts).
        if all_day {
            s.push_str(&format!(";UNTIL={}", u.format("%Y%m%d")));
        } else {
            s.push_str(&format!(";UNTIL={}", u.and_time(time).format("%Y%m%dT%H%M%S")));
        }
    }
    s
}

/// TEXT escaping; control characters other than line breaks are dropped.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let s = s.replace("\r\n", "\n");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' | '\r' => out.push_str("\\n"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[derive(Default)]
struct Writer {
    out: String,
}

impl Writer {
    fn prop(&mut self, name: &str, value: &str) {
        self.line(&format!("{name}:{value}"));
    }

    /// Fold at 75 octets without splitting a character; CRLF line ends.
    fn line(&mut self, line: &str) {
        let mut width = 0;
        for c in line.chars() {
            let n = c.len_utf8();
            if width + n > 75 {
                self.out.push_str("\r\n ");
                width = 1;
            }
            self.out.push(c);
            width += n;
        }
        self.out.push_str("\r\n");
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }
    fn dt(y: i32, m: u32, day: u32, h: u32, mi: u32) -> NaiveDateTime {
        d(y, m, day).and_hms_opt(h, mi, 0).unwrap()
    }
    /// The test machine's zone is irrelevant: pretend local time is UTC−5.
    fn eastern(utc: NaiveDateTime) -> NaiveDateTime {
        utc - Duration::hours(5)
    }
    fn parse(text: &str) -> Imported {
        parse_with(text, eastern).unwrap()
    }
    fn ics(body: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{body}\r\nEND:VCALENDAR\r\n")
    }

    const GOOGLE: &str = "BEGIN:VCALENDAR\r\n\
PRODID:-//Google Inc//Google Calendar 70.9054//EN\r\n\
VERSION:2.0\r\n\
X-WR-CALNAME:Fall classes\r\n\
X-WR-TIMEZONE:America/New_York\r\n\
BEGIN:VTIMEZONE\r\n\
TZID:America/New_York\r\n\
BEGIN:DAYLIGHT\r\n\
TZOFFSETFROM:-0500\r\n\
TZOFFSETTO:-0400\r\n\
DTSTART:19700308T020000\r\n\
RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=2SU\r\n\
END:DAYLIGHT\r\n\
BEGIN:STANDARD\r\n\
TZOFFSETFROM:-0400\r\n\
TZOFFSETTO:-0500\r\n\
DTSTART:19701101T020000\r\n\
RRULE:FREQ=YEARLY;BYMONTH=11;BYDAY=1SU\r\n\
END:STANDARD\r\n\
END:VTIMEZONE\r\n\
BEGIN:VEVENT\r\n\
DTSTART;TZID=America/New_York:20261102T090000\r\n\
DTEND;TZID=America/New_York:20261102T101500\r\n\
RRULE:FREQ=WEEKLY;BYDAY=MO,WE;UNTIL=20261209T235959Z\r\n\
EXDATE;TZID=America/New_York:20261125T090000\r\n\
UID:bio101@google.com\r\n\
SUMMARY:Biology 101\r\n\
LOCATION:Science Hall\\, Room 204\r\n\
DESCRIPTION:Bring the lab manual.\\nQuiz on chapter 3.\r\n\
BEGIN:VALARM\r\n\
ACTION:DISPLAY\r\n\
TRIGGER:-PT10M\r\n\
END:VALARM\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\n\
DTSTART;TZID=America/New_York:20261118T130000\r\n\
DTEND;TZID=America/New_York:20261118T141500\r\n\
RECURRENCE-ID;TZID=America/New_York:20261118T090000\r\n\
UID:bio101@google.com\r\n\
SUMMARY:Biology 101 (moved)\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\n\
DTSTART:20261015T140000Z\r\n\
DTEND:20261015T150000Z\r\n\
UID:office-hours@google.com\r\n\
SUMMARY:Office hours with a very long title that goes on and on and is fol\r\n ded across lines\r\n\
URL:https://meet.example.com/abc-defg\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\n\
DTSTART;VALUE=DATE:20261126\r\n\
DTEND;VALUE=DATE:20261128\r\n\
UID:break@google.com\r\n\
SUMMARY:Thanksgiving break\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\n\
DTSTART:20261201T150000Z\r\n\
UID:gone@google.com\r\n\
STATUS:CANCELLED\r\n\
SUMMARY:Cancelled meeting\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

    #[test]
    fn reads_a_google_calendar_export() {
        let got = parse(GOOGLE);
        assert_eq!(got.name.as_deref(), Some("Fall classes"));
        assert_eq!(got.skipped, 1, "the cancelled event");
        assert_eq!(got.simplified, 0);
        let find = |title: &str| got.events.iter().find(|e| e.title == title).unwrap_or_else(|| panic!("{title}"));

        // New York 9:00 EST is 14:00 UTC, which the test's UTC−5 shows as 9:00.
        let bio = find("Biology 101");
        assert_eq!((bio.start, bio.end), (dt(2026, 11, 2, 9, 0), dt(2026, 11, 2, 10, 15)));
        let rule = bio.repeat.unwrap();
        assert_eq!((rule.unit, rule.every, rule.weekdays), (RecurUnit::Week, 1, 0b101));
        assert_eq!(bio.repeat_until, Some(d(2026, 12, 9)));
        assert_eq!(bio.skip, [d(2026, 11, 18), d(2026, 11, 25)]);
        assert_eq!(bio.location, "Science Hall, Room 204");
        assert_eq!(bio.notes, "Bring the lab manual.\nQuiz on chapter 3.");
        assert_eq!(bio.alert_min, Some(10));

        let moved = find("Biology 101 (moved)");
        assert_eq!(moved.start, dt(2026, 11, 18, 13, 0));
        assert!(moved.repeat.is_none());
        assert_ne!(moved.uid, bio.uid);

        // October is daylight time in New York: 14:00Z → 10:00 at UTC−4, but
        // the conversion uses the machine's zone (UTC−5 here): 9:00.
        let oh = find("Office hours with a very long title that goes on and on and is folded across lines");
        assert_eq!(oh.start, dt(2026, 10, 15, 9, 0));
        assert_eq!(oh.url, "https://meet.example.com/abc-defg");

        let brk = find("Thanksgiving break");
        assert!(brk.all_day);
        assert_eq!((brk.start, brk.end), (dt(2026, 11, 26, 0, 0), dt(2026, 11, 28, 0, 0)));
    }

    #[test]
    fn daylight_time_rules_apply_to_zoned_times() {
        // 9:00 in New York in October (EDT, UTC−4) is 13:00Z = 8:00 at UTC−5.
        let text = GOOGLE.replace("20261102T090000\r\nDTEND;TZID=America/New_York:20261102T101500", "20261005T090000\r\nDTEND;TZID=America/New_York:20261005T101500");
        let got = parse(&text);
        let bio = got.events.iter().find(|e| e.title == "Biology 101").unwrap();
        assert_eq!(bio.start, dt(2026, 10, 5, 8, 0));
        assert_eq!(nth_weekday(2026, 3, 2, Weekday::Sun), Some(d(2026, 3, 8)));
        assert_eq!(nth_weekday(2026, 10, -1, Weekday::Sun), Some(d(2026, 10, 25)));
        assert_eq!(nth_weekday(2026, 2, 5, Weekday::Mon), None);
    }

    #[test]
    fn repeat_rules_map_or_expand() {
        let event = |rule: &str| {
            let text = ics(&format!("BEGIN:VEVENT\r\nUID:x\r\nDTSTART:20261102T090000\r\nDTEND:20261102T100000\r\nRRULE:{rule}\r\nSUMMARY:x\r\nEND:VEVENT"));
            parse(&text)
        };
        // Every weekday, as Google writes it.
        let got = event("FREQ=DAILY;BYDAY=MO,TU,WE,TH,FR");
        assert_eq!(got.events[0].repeat.unwrap().weekdays, 0b11111);
        // Ten classes: Mon/Wed from Nov 2 ends on Dec 2.
        let got = event("FREQ=WEEKLY;BYDAY=MO,WE;COUNT=10");
        assert_eq!(got.events[0].repeat_until, Some(d(2026, 12, 2)));
        // Every other month.
        let got = event("FREQ=MONTHLY;INTERVAL=2");
        assert_eq!(got.events[0].repeat.unwrap(), Recurrence::simple(2, RecurUnit::Month));
        // First Monday of each month, four times: expanded.
        let got = event("FREQ=MONTHLY;BYDAY=1MO;COUNT=4");
        let starts: Vec<_> = got.events.iter().map(|e| e.start).collect();
        assert_eq!(starts, [dt(2026, 11, 2, 9, 0), dt(2026, 12, 7, 9, 0), dt(2027, 1, 4, 9, 0), dt(2027, 2, 1, 9, 0)]);
        let uids: std::collections::HashSet<_> = got.events.iter().map(|e| e.uid.clone()).collect();
        assert_eq!(uids.len(), 4);
        // No equivalent: the first occurrence stays and is reported.
        let got = event("FREQ=MONTHLY;BYDAY=MO,TU;BYSETPOS=-1");
        assert_eq!((got.events.len(), got.simplified), (1, 1));
        assert!(got.events[0].repeat.is_none());
    }

    #[test]
    fn export_then_import_round_trips() {
        let mut class = Event::new(1, "Chem; lab, section \\ 2", dt(2026, 11, 3, 13, 0), dt(2026, 11, 3, 15, 30));
        class.repeat = Some(Recurrence { weekdays: 0b1010, ..Recurrence::simple(1, RecurUnit::Week) });
        class.repeat_until = Some(d(2026, 12, 10));
        class.skip = vec![d(2026, 11, 26)];
        class.location = "Lab 3".into();
        class.notes = "Goggles\nApron".into();
        class.url = "https://course.example.edu/chem".into();
        class.alert_min = Some(15);
        class.uid = "chem@magnetite".into();
        let mut trip = Event::new(1, "Trip \u{1F30D} ünïcode", dt(2026, 12, 20, 0, 0), dt(2026, 12, 24, 0, 0));
        trip.all_day = true;
        trip.uid = "trip@magnetite".into();
        let mut essay = Task::new(7, 1, "Essay");
        essay.due = Some(d(2026, 11, 20));
        essay.due_time = NaiveTime::from_hms_opt(17, 0, 0);
        let stamp = Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap();
        let text = write("Classes", &[&class, &trip], &[&essay], stamp);
        assert!(text.lines().all(|l| l.len() <= 76), "lines are folded");
        assert!(text.ends_with("END:VCALENDAR\r\n"));

        let back = parse_with(&text, |t| t).unwrap();
        assert_eq!(back.name.as_deref(), Some("Classes"));
        assert_eq!(back.events.len(), 3);
        let chem = &back.events[0];
        assert_eq!(chem.title, class.title);
        assert_eq!((chem.start, chem.end), (class.start, class.end));
        assert_eq!(chem.repeat, class.repeat);
        assert_eq!(chem.repeat_until, class.repeat_until);
        assert_eq!(chem.skip, class.skip);
        assert_eq!((chem.location.as_str(), chem.notes.as_str(), chem.url.as_str()), ("Lab 3", "Goggles\nApron", class.url.as_str()));
        assert_eq!(chem.alert_min, Some(15));
        assert_eq!(chem.uid, "chem@magnetite");
        let t = &back.events[1];
        assert_eq!((t.title.as_str(), t.all_day, t.start, t.end), (trip.title.as_str(), true, trip.start, trip.end));
        let due = &back.events[2];
        assert_eq!((due.title.as_str(), due.start), ("Due: Essay", dt(2026, 11, 20, 17, 0)));
    }

    #[test]
    fn hostile_input_is_bounded_and_never_panics() {
        assert!(parse_with("hello", |t| t).is_err());
        assert!(parse_with(&"x".repeat(MAX_BYTES + 1), |t| t).is_err());
        // A huge folded line is cut, not kept whole.
        let long = format!("BEGIN:VEVENT\r\nDTSTART:20261102T090000\r\nSUMMARY:{}\r\nEND:VEVENT", "a\r\n a".repeat(200_000));
        let got = parse(&ics(&long));
        assert!(got.events[0].title.chars().count() <= events::MAX_TITLE_CHARS);
        // Garbage dates and durations, unterminated quotes, hidden characters.
        let junk = "END:Y\r\nBEGIN:VEVENT\r\nDTSTART:2026134\r\nEND:VEVENT\r\n".to_string()
            + "BEGIN:VEVENT\r\nDTSTART:20261302T250000\r\nDURATION:P99999999999999999999D\r\nEND:VEVENT\r\n"
            + "BEGIN:VEVENT\r\nDTSTART;TZID=\"unterminated:20261102T090000\r\nEND:VEVENT\r\n"
            + "BEGIN:VEVENT\r\nDTSTART:20261102T090000\r\nRRULE:FREQ=DAILY;INTERVAL=0;COUNT=999999999\r\nSUMMARY:\u{0007}bell\u{202e}\r\nEND:VEVENT\r\n"
            + &"BEGIN:X\r\n".repeat(50)
            + "BEGIN:VEVENT\r\nDTSTART:20261102T090000\r\nSUMMARY:too deep\r\nEND:VEVENT\r\n";
        let got = parse(&ics(&junk));
        assert_eq!(got.skipped, 3);
        assert_eq!(got.events.len(), 1);
        assert_eq!(got.events[0].title, "bell");
        assert_eq!(got.events[0].repeat_until, Some(d(2026, 11, 2) + Duration::days(4999)));
        // Too many events.
        let many = "BEGIN:VEVENT\r\nDTSTART:20261102T090000\r\nSUMMARY:x\r\nEND:VEVENT\r\n".repeat(MAX_EVENTS + 5);
        let got = parse(&ics(&many));
        assert!(got.truncated);
        assert_eq!(got.events.len(), MAX_EVENTS);
        // Links other than http(s) are dropped.
        let got = parse(&ics("BEGIN:VEVENT\r\nDTSTART:20261102T090000\r\nURL:javascript:alert(1)\r\nEND:VEVENT"));
        assert!(got.events[0].url.is_empty());
        assert_eq!(safe_link("file:///etc/passwd"), None);
        assert_eq!(safe_link("https://a.example/x y"), None);
        assert_eq!(safe_link(" https://a.example/x "), Some("https://a.example/x".into()));
    }

    #[test]
    fn small_parsers() {
        assert_eq!(parse_duration("PT1H30M"), Some(5400));
        assert_eq!(parse_duration("-P1DT2H"), Some(-93_600));
        assert_eq!(parse_duration("P2W"), Some(1_209_600));
        assert_eq!(parse_duration("PT"), Some(0));
        assert_eq!(parse_duration("P1H"), None);
        assert_eq!(parse_duration("PT5"), None);
        assert_eq!(parse_offset("-0430"), Some(-16_200));
        assert_eq!(parse_offset("+053000"), Some(19_800));
        assert_eq!(parse_offset("0500"), None);
        assert_eq!(byday("-1FR"), Some((-1, Weekday::Fri)));
        assert_eq!(byday("TU"), Some((0, Weekday::Tue)));
        assert_eq!(byday("9MO"), None);
        assert_eq!(byday("é"), None);
        assert_eq!(hex_color("#3F51B5"), Some([0x3f, 0x51, 0xb5]));
        assert_eq!(hex_color("#3F51B5FF"), Some([0x3f, 0x51, 0xb5]));
        assert_eq!(hex_color("blue"), None);
        assert_eq!(unescape("a\\,b\\;c\\\\d\\ne"), "a,b;c\\d\ne");
        assert_eq!(escape("a,b;c\\d\ne"), "a\\,b\\;c\\\\d\\ne");
        assert!(is_utc_zone("Etc/UTC") && is_utc_zone("(UTC) Coordinated Universal Time") && !is_utc_zone("Europe/London"));
    }
}
