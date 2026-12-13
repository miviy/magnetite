//! When the automatic update check runs: each launch, or once a day, week
//! or month, from a chosen hour. A check missed while Magnetite was closed
//! runs the next time it is open. Only the date of the last check is kept
//! (`Settings::update_checked_on`), so a check runs at most once a day.

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Timelike};

/// How often the automatic check runs (`Settings::update_frequency`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frequency {
    Launch,
    Daily,
    Weekly,
    Monthly,
}

impl Frequency {
    pub const ALL: [Frequency; 4] = [Frequency::Launch, Frequency::Daily, Frequency::Weekly, Frequency::Monthly];

    pub fn id(self) -> &'static str {
        match self {
            Frequency::Launch => "launch",
            Frequency::Daily => "daily",
            Frequency::Weekly => "weekly",
            Frequency::Monthly => "monthly",
        }
    }

    /// The frequency saved as `id`; daily for anything unknown.
    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|f| f.id() == id).unwrap_or(Frequency::Daily)
    }

    pub fn label(self) -> &'static str {
        match self {
            Frequency::Launch => "When Magnetite opens",
            Frequency::Daily => "Every day",
            Frequency::Weekly => "Every week",
            Frequency::Monthly => "Every month",
        }
    }
}

/// Whether the automatic check is due at `now`. `last`: the day it last
/// ran. `weekday`: 0 for Monday to 6 for Sunday, for weekly checks.
/// `hour`: the hour from which it may run that day (any hour when `None`).
/// `this_launch`: whether a check already ran since Magnetite opened.
pub fn check_due(frequency: Frequency, weekday: u8, hour: Option<u8>, last: Option<NaiveDate>, now: NaiveDateTime, this_launch: bool) -> bool {
    let today = now.date();
    // A check dated later than today means the clock was turned back:
    // check rather than wait for that day to come round again.
    let Some(last) = last.filter(|l| *l <= today) else {
        return frequency != Frequency::Launch || !this_launch;
    };
    let started = now.hour() >= u32::from(hour.unwrap_or(0).min(23));
    // The newest day a check was due on.
    let slot = match frequency {
        Frequency::Launch => return !this_launch,
        Frequency::Daily => {
            if started {
                today
            } else {
                today - Duration::days(1)
            }
        }
        Frequency::Weekly => {
            let back = (today.weekday().num_days_from_monday() + 7 - u32::from(weekday.min(6))) % 7;
            let day = today - Duration::days(i64::from(back));
            if back == 0 && !started {
                day - Duration::days(7)
            } else {
                day
            }
        }
        Frequency::Monthly => {
            let first = today.with_day(1).unwrap_or(today);
            if today.day() == 1 && !started {
                (first - Duration::days(1)).with_day(1).unwrap_or(first)
            } else {
                first
            }
        }
    };
    last < slot
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(date: &str, hour: u32) -> NaiveDateTime {
        NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap().and_hms_opt(hour, 30, 0).unwrap()
    }

    fn day(date: &str) -> Option<NaiveDate> {
        Some(NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap())
    }

    #[test]
    fn ids_round_trip_and_unknown_ones_mean_daily() {
        for f in Frequency::ALL {
            assert_eq!(Frequency::from_id(f.id()), f);
        }
        assert_eq!(Frequency::from_id("hourly"), Frequency::Daily);
        assert_eq!(Frequency::from_id(""), Frequency::Daily);
    }

    #[test]
    fn the_first_check_runs_at_once() {
        for f in Frequency::ALL {
            assert!(check_due(f, 0, Some(9), None, at("2026-12-13", 3), false), "{f:?}");
        }
    }

    #[test]
    fn launch_checks_once_each_time_magnetite_opens() {
        let now = at("2026-12-13", 10);
        assert!(check_due(Frequency::Launch, 0, None, day("2026-12-13"), now, false));
        assert!(!check_due(Frequency::Launch, 0, None, day("2026-12-13"), now, true));
        assert!(!check_due(Frequency::Launch, 0, None, None, now, true));
    }

    #[test]
    fn daily_waits_for_its_hour_and_catches_up() {
        // Checked yesterday: today's check waits until 9.
        assert!(!check_due(Frequency::Daily, 0, Some(9), day("2026-12-12"), at("2026-12-13", 8), false));
        assert!(check_due(Frequency::Daily, 0, Some(9), day("2026-12-12"), at("2026-12-13", 9), false));
        // Once a day.
        assert!(!check_due(Frequency::Daily, 0, Some(9), day("2026-12-13"), at("2026-12-13", 23), false));
        // Any hour: from midnight.
        assert!(check_due(Frequency::Daily, 0, None, day("2026-12-12"), at("2026-12-13", 0), false));
        // Closed for days: the next open checks.
        assert!(check_due(Frequency::Daily, 0, Some(9), day("2026-12-01"), at("2026-12-13", 8), false));
    }

    #[test]
    fn weekly_checks_on_its_day_or_the_first_open_after() {
        // 2026-12-14 is a Monday.
        let monday = 0;
        assert!(!check_due(Frequency::Weekly, monday, Some(9), day("2026-12-07"), at("2026-12-14", 8), false));
        assert!(check_due(Frequency::Weekly, monday, Some(9), day("2026-12-07"), at("2026-12-14", 9), false));
        assert!(!check_due(Frequency::Weekly, monday, Some(9), day("2026-12-14"), at("2026-12-17", 12), false));
        // Missed on Monday: Wednesday checks.
        assert!(check_due(Frequency::Weekly, monday, Some(9), day("2026-12-10"), at("2026-12-16", 7), false));
        // Sunday's check, seen on Saturday.
        assert!(!check_due(Frequency::Weekly, 6, None, day("2026-12-13"), at("2026-12-19", 12), false));
        assert!(check_due(Frequency::Weekly, 6, None, day("2026-12-13"), at("2026-12-20", 0), false));
        // A day past Sunday counts as Sunday.
        assert!(check_due(Frequency::Weekly, 200, None, day("2026-12-13"), at("2026-12-20", 0), false));
    }

    #[test]
    fn monthly_checks_from_the_first() {
        assert!(!check_due(Frequency::Monthly, 0, Some(9), day("2026-11-01"), at("2026-11-30", 12), false));
        assert!(!check_due(Frequency::Monthly, 0, Some(9), day("2026-11-01"), at("2026-12-01", 8), false));
        assert!(check_due(Frequency::Monthly, 0, Some(9), day("2026-11-01"), at("2026-12-01", 9), false));
        // Before the hour on the 1st, last month's check still counts.
        assert!(!check_due(Frequency::Monthly, 0, Some(9), day("2026-10-20"), at("2026-11-01", 8), false));
        // January's check waits for its hour, December's has passed.
        assert!(!check_due(Frequency::Monthly, 0, Some(9), day("2026-12-05"), at("2027-01-01", 8), false));
        assert!(check_due(Frequency::Monthly, 0, Some(9), day("2026-12-05"), at("2027-01-01", 9), false));
    }

    #[test]
    fn a_clock_turned_back_does_not_stop_checks() {
        assert!(check_due(Frequency::Weekly, 0, Some(9), day("2030-01-01"), at("2026-12-13", 3), false));
    }
}
