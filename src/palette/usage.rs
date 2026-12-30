//! What is opened and run from the bar, so it comes up sooner next time.
//!
//! Only names of things ("cmd:NewTask", "note:Plans.md") with how often and
//! when are kept, in `Settings/command-bar.json` on this computer. What is
//! typed is never kept. Settings > Command bar turns it off and clears it.

use std::collections::HashMap;

use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};

/// Uses count half as much after this many days.
const HALF_LIFE: f32 = 14.0;
/// The most a much used thing gains: about one more matched letter.
const MAX_BOOST: f32 = 24.0;
const MAX_KEPT: usize = 300;

/// How much it was used, on the day it last was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Used(f32, i32);

impl Used {
    fn heat(self, day: i32) -> f32 {
        let days = day.saturating_sub(self.1).max(0) as f32;
        if self.0.is_finite() { self.0.clamp(0.0, 1000.0) * 0.5f32.powf(days / HALF_LIFE) } else { 0.0 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    used: HashMap<String, Used>,
    #[serde(skip)]
    pub dirty: bool,
}

impl Usage {
    pub fn is_empty(&self) -> bool {
        self.used.is_empty()
    }

    pub fn note(&mut self, key: String, today: NaiveDate) {
        let day = today.num_days_from_ce();
        let used = self.used.entry(key).or_default();
        *used = Used(used.heat(day) + 1.0, day);
        self.dirty = true;
        if self.used.len() > MAX_KEPT {
            let least = self.used.iter().min_by(|a, b| a.1.heat(day).total_cmp(&b.1.heat(day))).map(|(k, _)| k.clone());
            if let Some(key) = least {
                self.used.remove(&key);
            }
        }
    }

    /// Points a match gains for having been used.
    pub fn boost(&self, key: &str, today: NaiveDate) -> i32 {
        if self.used.is_empty() {
            return 0;
        }
        self.used.get(key).map_or(0, |u| (8.0 * u.heat(today.num_days_from_ce()).ln_1p()).min(MAX_BOOST) as i32)
    }

    /// The names used most and latest, down to one use some weeks ago.
    pub fn top(&self, today: NaiveDate) -> Vec<&str> {
        let day = today.num_days_from_ce();
        let mut v: Vec<(f32, &str)> = self.used.iter().map(|(k, u)| (u.heat(day), k.as_str())).filter(|(h, _)| *h > 0.2).collect();
        v.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        v.into_iter().map(|(_, k)| k).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn use_counts_for_more_when_it_is_recent_and_never_for_too_much() {
        let day = |d| NaiveDate::from_ymd_opt(2026, 3, d).unwrap();
        let mut u = Usage::default();
        assert_eq!(u.boost("cmd:NewTask", day(1)), 0);
        u.note("cmd:NewTask".into(), day(1));
        let once = u.boost("cmd:NewTask", day(1));
        assert!(once > 0 && u.dirty);
        assert!(u.boost("cmd:NewTask", day(29)) < once);
        for _ in 0..500 {
            u.note("cmd:NewTask".into(), day(1));
        }
        assert_eq!(u.boost("cmd:NewTask", day(1)), MAX_BOOST as i32);
        u.note("note:A.md".into(), day(1));
        assert_eq!(u.top(day(1)), ["cmd:NewTask", "note:A.md"]);
        assert_eq!(u.top(NaiveDate::from_ymd_opt(2027, 3, 1).unwrap()), Vec::<&str>::new());
        for i in 0..MAX_KEPT + 50 {
            u.note(format!("task:{i}"), day(2));
        }
        assert!(u.used.len() <= MAX_KEPT);
        assert!(u.used.contains_key("cmd:NewTask"), "the least used goes first");
        // A damaged file does no harm.
        let odd: Usage = serde_json::from_str(r#"{"used":{"a":[1e30,-2147483648],"b":[-5,2147483647]}}"#).unwrap();
        odd.boost("a", day(1));
        assert_eq!(odd.boost("b", day(1)), 0);
    }
}
