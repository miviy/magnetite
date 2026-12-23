//! Phrases people type, right and wrong guesses alike.

use super::*;

/// Friday 2026-11-20, 10:00.
fn p(line: &str) -> Parsed {
    at(line, 10)
}

fn at(line: &str, hour: u32) -> Parsed {
    parse(line, day(11, 20).and_hms_opt(hour, 0, 0).unwrap(), true)
}

fn day(m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, m, d).unwrap()
}

/// Title, due (month, day) and time (hour, minute).
type Want = (&'static str, Option<(u32, u32)>, Option<(u32, u32)>);

#[track_caller]
fn check(cases: &[(&str, Want)]) {
    for (line, (title, due, time)) in cases {
        let r = p(line);
        let got = (r.title.as_str(), r.due, r.due_time);
        assert_eq!(got, (*title, due.map(|(m, d)| day(m, d)), time.map(|(h, m)| hm(h, m))), "{line:?}");
    }
}

/// Lines that are all title.
#[track_caller]
fn all_title(lines: &[&str]) {
    for line in lines {
        let r = p(line);
        assert_eq!(r, Parsed { title: line.to_string(), ..Parsed::default() }, "{line:?}");
    }
}

#[test]
fn a_weekday_belongs_to_the_date_beside_it() {
    check(&[
        ("Essay Friday Nov 27", ("Essay", Some((11, 27)), None)),
        ("essay friday, november 27th at 5pm", ("essay", Some((11, 27)), Some((17, 0)))),
        ("essay friday the 27th", ("essay", Some((11, 27)), None)),
        ("essay fri 11/27", ("essay", Some((11, 27)), None)),
        ("essay due monday 11/30 at 8am", ("essay", Some((11, 30)), Some((8, 0)))),
        ("essay nov 27 friday", ("essay", Some((11, 27)), None)),
        ("essay due 11/29 (sun)", ("essay", Some((11, 29)), None)),
        ("essay due sunday (11/29)", ("essay", Some((11, 29)), None)),
        ("essay due friday next week", ("essay", Some((11, 27)), None)),
        ("essay due next week friday", ("essay", Some((11, 27)), None)),
        ("essay due this coming monday", ("essay", Some((11, 23)), None)),
        // As pasted from a syllabus.
        ("Chapter 5 Quiz: Mon, Nov 30, 2026 11:59 PM", ("Chapter 5 Quiz", Some((11, 30)), Some((23, 59)))),
        ("Problem Set 4 - Due Monday, Nov 30 at 11:59 PM", ("Problem Set 4", Some((11, 30)), Some((23, 59)))),
        ("Essay 1 (due Nov 30, 11:59pm)", ("Essay 1", Some((11, 30)), Some((23, 59)))),
        ("Essay 1 (10 points) due Nov 30", ("Essay 1 (10 points)", Some((11, 30)), None)),
        ("essay due (sun nov 29)", ("essay", Some((11, 29)), None)),
    ]);
}

#[test]
fn am_or_pm_follows_the_words_around_it() {
    check(&[
        ("study tonight at 8", ("study", Some((11, 20)), Some((20, 0)))),
        ("practice at 8 tonight", ("practice", Some((11, 20)), Some((20, 0)))),
        ("call dad tonight 8:30", ("call dad", Some((11, 20)), Some((20, 30)))),
        ("call at 12 tonight", ("call", Some((11, 20)), Some((23, 59)))),
        ("call at 1 tonight", ("call", Some((11, 21)), Some((1, 0)))),
        ("call mom sunday night at 8", ("call mom", Some((11, 22)), Some((20, 0)))),
        ("wake up at 6 in the morning", ("wake up", Some((11, 21)), Some((6, 0)))),
        ("run tomorrow morning at 7", ("run", Some((11, 21)), Some((7, 0)))),
        ("essay due thursday night", ("essay", Some((11, 26)), Some((20, 0)))),
        ("dinner sat 8:30", ("dinner", Some((11, 21)), Some((20, 30)))),
        ("breakfast at 7", ("breakfast", Some((11, 21)), Some((7, 0)))),
        ("essay due friday 11:59", ("essay", Some((11, 20)), Some((23, 59)))),
        ("essay due friday 11:59am", ("essay", Some((11, 20)), Some((11, 59)))),
        ("essay due friday 1159pm", ("essay", Some((11, 20)), Some((23, 59)))),
        ("take pills every morning at 7", ("take pills", Some((11, 21)), Some((7, 0)))),
        // Only when the word is what happens then.
        ("dinner with sam at 8", ("dinner with sam", Some((11, 20)), Some((20, 0)))),
        ("buy party supplies at 9 tomorrow", ("buy party supplies", Some((11, 21)), Some((9, 0)))),
        ("concert tickets on sale at 10 tomorrow", ("concert tickets on sale", Some((11, 21)), Some((10, 0)))),
        // A range says which half of the day it's in.
        ("meeting today 9:00-17:00", ("meeting", Some((11, 20)), Some((9, 0)))),
        // A time that has passed today.
        ("breakfast friday at 9", ("breakfast", Some((11, 27)), Some((9, 0)))),
        ("call today at 9", ("call", Some((11, 20)), Some((21, 0)))),
        ("class friday 9am", ("class", Some((11, 27)), Some((9, 0)))),
        ("class today 9am", ("class", Some((11, 20)), Some((9, 0)))),
    ]);
}

#[test]
fn a_calendar_day_starts_at_midnight() {
    // The calendar reads a line as of 0:00 on the day it's typed into.
    assert_eq!(at("fri 12am call", 0).due, Some(day(11, 20)));
    assert_eq!(at("dinner at 8", 0).due_time, Some(hm(20, 0)));
}

#[test]
fn an_hour_beside_a_day_needs_no_at() {
    check(&[
        ("study group thurs 7", ("study group", Some((11, 26)), Some((19, 0)))),
        ("interview mon 10", ("interview", Some((11, 23)), Some((10, 0)))),
        ("essay due friday by 5", ("essay", Some((11, 20)), Some((17, 0)))),
        ("essay due 5 friday", ("essay", Some((11, 20)), Some((17, 0)))),
        ("turn in form tomorrow before 3", ("turn in form", Some((11, 21)), Some((15, 0)))),
        ("tomorrow at 5 call mom", ("call mom", Some((11, 21)), Some((17, 0)))),
        ("at 5 call mom", ("call mom", Some((11, 20)), Some((17, 0)))),
        ("Meet Bob at 5 John's house", ("Meet Bob John's house", Some((11, 20)), Some((17, 0)))),
        ("party friday at 8 bring chips", ("party bring chips", Some((11, 20)), Some((20, 0)))),
        // Counting people, not hours.
        ("book table for 6 tomorrow", ("book table for 6", Some((11, 21)), None)),
        ("cook for 4 tonight", ("cook for 4", Some((11, 20)), Some((20, 0)))),
        ("dinner tomorrow for 6", ("dinner for 6", Some((11, 21)), None)),
        // The day stays in the title, and the time is on it.
        ("gym tue thu at 6", ("gym tue thu", Some((11, 24)), Some((18, 0)))),
        ("practice mon to fri at 4", ("practice mon to fri", Some((11, 23)), Some((16, 0)))),
        ("quiz monday 3 chapters", ("quiz 3 chapters", Some((11, 23)), None)),
    ]);
}

#[test]
fn more_ways_to_name_a_day() {
    check(&[
        ("essay due a week from friday", ("essay", Some((11, 27)), None)),
        ("essay due 2 weeks from monday", ("essay", Some((12, 7)), None)),
        ("essay due 3 days from now", ("essay", Some((11, 23)), None)),
        ("submit 1 week before dec 14", ("submit", Some((12, 7)), None)),
        ("essay in two weeks", ("essay", Some((12, 4)), None)),
        ("essay in a couple of days", ("essay", Some((11, 22)), None)),
        ("essay in an hour and a half", ("essay", Some((11, 20)), Some((11, 30)))),
        ("essay due 15th", ("essay", Some((12, 15)), None)),
        ("pay rent on the 1st of the month", ("pay rent", Some((12, 1)), None)),
        ("essay due eow", ("essay", Some((11, 20)), None)),
        ("finish by the end of next week", ("finish", Some((11, 27)), None)),
        ("essay due end of next month", ("essay", Some((12, 31)), None)),
        ("essay due eod monday", ("essay", Some((11, 23)), Some((23, 59)))),
        ("finish by the end of the day", ("finish", Some((11, 20)), Some((23, 59)))),
        ("finish over the weekend", ("finish", Some((11, 21)), None)),
        ("hw for tomorrow", ("hw", Some((11, 21)), None)),
        ("essay deadline: dec 5", ("essay deadline", Some((12, 5)), None)),
        ("essay is due on monday", ("essay", Some((11, 23)), None)),
        ("essay due tommorow", ("essay", Some((11, 21)), None)),
        ("essay due wensday", ("essay", Some((11, 25)), None)),
        ("lunch tomorrow @noon", ("lunch", Some((11, 21)), Some((12, 0)))),
    ]);
}

#[test]
fn ordinary_words_stay_in_the_title() {
    all_title(&[
        // Days that aren't deadlines.
        "review notes from last friday",
        "turn in late work from monday",
        "email teacher about friday test",
        "essay due after friday",
        "move meeting from mon to tue",
        "gym mon wed fri",
        "sat and sun shifts",
        "call mom friday or saturday",
        "essay due monday after next",
        "essay due middle of next week",
        "study for friday",
        "black friday shopping",
        "essay every 3rd friday",
        "midterm dec 14 to 18",
        // Days and times used as adjectives.
        "buy daily planner",
        "Weekly Reading Log",
        "get weekend homework",
        "plan next year schedule",
        "end of year project",
        "morning run",
        "write morning routine essay",
        "good morning america essay",
        "girls night",
        "work at night shift",
        "get end of day summary",
        "eod report",
        "tickets for Friday Night Lights",
        "snacks for weekend trip",
        // Numbers.
        "read 1/2 of the book",
        "eat 1/2 pizza",
        "recipe for 1/2 cup sugar",
        "read may 5 pages",
        "read p2 of the book",
        "essay (see p2)",
        "read the 2nd chapter",
        "essay for the 5th period",
        "look at 3 colleges",
        "meet at 5 or 6",
        "read pages 10-12",
        "sell at 100",
        "turn in form by 3",
        "John 3:16-18",
        "read 1:30-2:15 of video",
        "review high priority bugs",
        // Brackets that are just brackets.
        "call (555)1234",
        "homework f(x)",
        "smile :)",
        "()",
    ]);
}

#[test]
fn the_due_date_beats_a_day_in_the_title() {
    check(&[
        ("9/11 essay due monday", ("9/11 essay", Some((11, 23)), None)),
        ("make up friday test on monday", ("make up friday test", Some((11, 23)), None)),
        ("notes for friday test on monday", ("notes for friday test", Some((11, 23)), None)),
        ("take monday test tuesday", ("take monday test", Some((11, 24)), None)),
        ("start studying tomorrow due monday", ("start studying tomorrow", Some((11, 23)), None)),
        ("study for friday test due thursday", ("study for friday test", Some((11, 26)), None)),
        ("essay between dec 5 and dec 9 due dec 9", ("essay between dec 5 and dec 9", Some((12, 9)), None)),
        ("read mon 1/2 chapter", ("read 1/2 chapter", Some((11, 23)), None)),
        ("invite Sam over monday", ("invite Sam over", Some((11, 23)), None)),
        ("extend deadline monday", ("extend deadline", Some((11, 23)), None)),
        // Without "due", the first one still wins.
        ("email bob tomorrow about the trip on friday", ("email bob about the trip on friday", Some((11, 21)), None)),
    ]);
}

#[test]
fn ranges_and_effort() {
    let got = |line: &str| {
        let r = p(line);
        (r.title.clone(), r.due_time.map(|t| (t.hour(), t.minute())), r.estimate_min)
    };
    for (line, title, start, len) in [
        ("meeting tomorrow 4-5pm", "meeting", (16, 0), 60),
        ("meeting 4 to 5:30pm tomorrow", "meeting", (16, 0), 90),
        ("meeting mon from 3pm to 4pm", "meeting", (15, 0), 60),
        ("meet 11-1pm", "meet", (11, 0), 120),
        ("class at 1:30 to 3", "class", (13, 30), 90),
        ("work friday 5:30-9", "work", (17, 30), 210),
        ("work 10pm-2am", "work", (22, 0), 240),
        ("read for 30 min at 5pm", "read", (17, 0), 30),
    ] {
        assert_eq!(got(line), (title.to_string(), Some(start), Some(len)), "{line:?}");
    }
    assert_eq!(p("essay draft for 2 hours").estimate_min, Some(120));
    assert_eq!(p("wait for 2 days").estimate_min, None);
    assert_eq!(p("read ch 3-5 friday").title, "read ch 3-5");
}

#[test]
fn repeats() {
    let r = p("pay rent on the 1st of every month");
    assert_eq!((r.title.as_str(), r.due), ("pay rent", Some(day(12, 1))));
    assert_eq!(r.recurrence, Some(Recurrence::simple(1, RecurUnit::Month)));
    assert_eq!(p("essay every 15th").due, Some(day(12, 15)));
    // From the start date on, and not at a time that has passed.
    assert_eq!(p("rent every 1st starting jan 1").due, NaiveDate::from_ymd_opt(2027, 1, 1));
    assert_eq!(p("rent every 20th at 8am").due, Some(day(12, 20)));
    assert_eq!(p("rent every 20th at 11am").due, Some(day(11, 20)));
    let r = p("take meds every fri night at 12:30");
    assert_eq!((r.due, r.due_time), (Some(day(11, 21)), Some(hm(0, 30))));
    assert_eq!(p("water plants every three days").recurrence, Some(Recurrence::simple(3, RecurUnit::Day)));
    assert!(p("standup daily at 9").recurrence.is_some());
    // The end of a repeat isn't when it's due.
    let r = p("practice every tuesday until dec 15");
    assert_eq!((r.title.as_str(), r.due), ("practice until dec 15", Some(day(11, 24))));
}

#[test]
fn remind_me_to() {
    let nine = |m, d| Some(day(m, d).and_time(hm(9, 0)));
    let r = p("remind me to call mom tomorrow");
    assert_eq!((r.title.as_str(), r.due, r.reminder), ("call mom", Some(day(11, 21)), nine(11, 21)));
    let r = p("remind me to call mom at 5pm");
    assert_eq!((r.title.as_str(), r.reminder), ("call mom", Some(day(11, 20).and_time(hm(17, 0)))));
    // Nothing to remind at: the words stay.
    all_title(&["remind me to call mom"]);
    let r = p("remind me tomorrow to call mom");
    assert_eq!((r.title.as_str(), r.due, r.reminder), ("call mom", None, nine(11, 21)));
    let r = p("remind me at 8 tonight to study");
    assert_eq!((r.title.as_str(), r.reminder), ("study", Some(day(11, 20).and_time(hm(20, 0)))));
    let r = p("essay due monday remind me the night before");
    assert_eq!((r.title.as_str(), r.reminder), ("essay", Some(day(11, 22).and_time(hm(20, 0)))));
    assert_eq!(p("essay due monday remind me the day before").reminder_offset_min, Some(1440));
    let r = p("remind me to submit essay monday remind me 1 hour before");
    assert_eq!((r.title.as_str(), r.reminder, r.reminder_offset_min), ("submit essay", None, Some(60)));
    // Nine this morning has passed: the bar picks a later time.
    let r = p("remind me to call mom today");
    assert_eq!((r.title.as_str(), r.reminder, r.reminder_any_time), ("call mom", nine(11, 20), true));
    let r = p("remind me to call mom today 9am");
    assert_eq!((r.title.as_str(), r.reminder), ("remind me to call mom", None));
    let r = p("essay today remind me the night before");
    assert_eq!((r.title.as_str(), r.reminder), ("essay remind me the night before", None));
    let r = at("remind me at 2 tonight to check the oven", 1);
    assert_eq!(r.reminder, Some(day(11, 20).and_time(hm(2, 0))));
    assert_eq!(at("remind me to call mom today", 7).reminder, nine(11, 20));
}

#[test]
fn priority_in_words() {
    let r = p("essay due friday, high priority");
    assert_eq!((r.title.as_str(), r.priority), ("essay", Some(Priority::High)));
    assert_eq!(p("essay priority: low").priority, Some(Priority::Low));
    assert_eq!(p("priority list friday").title, "priority list");
    assert_eq!(p("high priority essay friday").priority, Some(Priority::High));
    assert_eq!(p("fix bug p1 to unblock Bob").priority, Some(Priority::High));
}

#[test]
fn every_detail_can_go_back_to_the_title() {
    let line = "Essay due fri at 5pm !high #english @school remind 1h ~2h every week * start mon";
    let r = p(line);
    let words = |d: Detail| r.words_for(d).into_iter().map(|w| &line[w]).collect::<Vec<_>>();
    assert_eq!(words(Detail::Due), ["due fri"]);
    assert_eq!(words(Detail::Time), ["at 5pm"]);
    assert_eq!(words(Detail::Priority), ["!high"]);
    assert_eq!(words(Detail::Tag(0)), ["#english"]);
    assert_eq!(words(Detail::List), ["@school"]);
    assert_eq!(words(Detail::Reminder), ["remind 1h"]);
    assert_eq!(words(Detail::Estimate), ["~2h"]);
    assert_eq!(words(Detail::Repeat), ["every week"]);
    assert_eq!(words(Detail::Important), ["*"]);
    assert_eq!(words(Detail::Start), ["start mon"]);
    for (detail, _) in &r.sources {
        let kept = keep_words(line, &r.words_for(*detail));
        let again = p(&kept);
        assert!(!again.sources.iter().any(|s| s.0 == *detail), "{detail:?}: {kept}");
        assert_eq!(again.sources.len(), r.sources.len() - 1, "{detail:?}: {kept}");
    }
}

#[test]
fn programs_mean_the_time_they_give() {
    let exact = |line: &str| {
        let r = parse_exact(line, day(11, 20).and_hms_opt(14, 0, 0).unwrap(), true);
        (r.due, r.due_time)
    };
    assert_eq!(exact("x today 9:00"), (Some(day(11, 20)), Some(hm(9, 0))));
    assert_eq!(exact("x fri 9am"), (Some(day(11, 20)), Some(hm(9, 0))));
    assert_eq!(exact("x mon 11:59"), (Some(day(11, 23)), Some(hm(11, 59))));
}

#[test]
fn ends_of_weeks_and_months() {
    let sunday = day(11, 22).and_hms_opt(10, 0, 0).unwrap();
    assert_eq!(parse("x end of next week", sunday, false).due, Some(day(12, 4)));
    assert_eq!(parse("x end of next week", sunday, true).due, Some(day(11, 27)));
    let r = p("essay by end of feb 2028");
    assert_eq!((r.title.as_str(), r.due), ("essay", NaiveDate::from_ymd_opt(2028, 2, 29)));
}

#[test]
fn undoing_a_detail_gives_the_words_back() {
    let undo = |line: &str, d: Detail| keep_words(line, &p(line).words_for(d));
    assert_eq!(undo("email about it on friday 5pm", Detail::Due), "email about it \"on friday\" 5pm");
    assert_eq!(p("email about it \"on friday\" 5pm").title, "email about it on friday");
    assert_eq!(undo("study tonight at 8", Detail::Time), "study tonight \"at 8\"");
    assert_eq!(undo("study tonight at 8", Detail::Due), "study \"tonight\" at 8");
    assert_eq!(undo("party tonight", Detail::Time), "party \"tonight\"");
    assert_eq!(undo("call in 2 hours", Detail::Due), "call \"in 2 hours\"");
    assert_eq!(undo("x !1 y !3", Detail::Priority), "x \"!1\" y \"!3\"");
    assert_eq!(undo("x @\"Two words\" y", Detail::List), "x \"@Two words\" y");
    assert_eq!(p("x \"@Two words\" y").title, "x @Two words y");
    assert_eq!(undo("Essay (due friday)", Detail::Due), "Essay (\"due friday\")");
    assert_eq!(p("Essay (\"due friday\")").title, "Essay (due friday)");
    assert_eq!(undo("café 🎉 tomorrow ünï", Detail::Due), "café 🎉 \"tomorrow\" ünï");
    // Nothing typed for it: nothing to give back.
    assert_eq!(undo("call at 5pm", Detail::Due), "call at 5pm");
}

/// Any mix of words parses without panicking, with every source on word
/// boundaries, and undoing a detail always works.
#[test]
fn any_mix_of_words() {
    const WORDS: &[&str] = &[
        "the", "1st", "of", "every", "month", "fri", "Friday", "sat", "next", "week", "after", "before", "from", "from now",
        "at", "5", "12", "1130", "5pm", "4-5pm", "to", "10pm", "-", "tonight", "night", "morning", "in", "a", "couple",
        "2", "days", "hour", "and", "half", "end", "day", "nov", "27", "11/27", "1/2", "(", ")", "(due", "fri)", "\"",
        "\"mon\"", "due", "by", "for", "is", "date", "no", "later", "than", "remind", "me", "remind me to", "before",
        "start", "mon,", "tue", "or", "until", "last", "about", "high", "priority", "p1", "#tag", "@list", "@\"a b\"", "~2h",
        "*", "!", "daily", "weekly", "weekend", "this", "coming", "essay", "ünï", "🎉", "may", "2027", "15th", "each", "eod",
    ];
    let mut seed = 7u64;
    let mut next = |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % n
    };
    for _ in 0..20_000 {
        let line: Vec<&str> = (0..=next(9)).map(|_| WORDS[next(WORDS.len())]).collect();
        let line = line.join(" ");
        let r = p(&line);
        for (detail, range) in &r.sources {
            assert!(!line[range.clone()].trim().is_empty(), "{line:?}");
            let kept = keep_words(&line, &r.words_for(*detail));
            assert!(kept.len() >= line.len() || line.contains('"'), "{line:?} -> {kept:?}");
        }
        let mut found: Vec<_> = r.sources.iter().map(|s| s.1.clone()).collect();
        found.sort_by_key(|r| (r.start, r.end));
        found.dedup();
        assert!(found.windows(2).all(|w| w[0].end <= w[1].start), "{line:?} -> {:?}", r.sources);
    }
}

/// The longest line the box takes stays quick, whatever is repeated in it.
#[test]
fn long_lines_stay_cheap() {
    for unit in ["the 1st ", "a week from ", "fri ", "due the 1st fri ", "2 days before ", "at 5 ", "mon to ", "(due fri) ", "1/2 of ",
        "x friday quiz ", "mon fri ", "due fri quiz ", "end of fri ", "remind fri ", "on the 1st x ", "from 5pm ", "by "] {
        let line: String = unit.chars().cycle().take(MAX_INPUT_CHARS).collect();
        let began = std::time::Instant::now();
        p(&line);
        println!("{unit:?} {:?}", began.elapsed());
        // Far above what it takes even in a debug build on a busy machine.
        assert!(began.elapsed().as_millis() < 1500, "{unit:?} took {:?}", began.elapsed());
    }
}

#[test]
fn details_beside_other_numbers_and_words() {
    check(&[
        ("essay due dec 5 - 3 pages", ("essay - 3 pages", Some((12, 5)), None)),
        ("midterm dec 14 to 18", ("midterm dec 14 to 18", None, None)),
        ("trip dec 14 to jan 2", ("trip dec 14 to jan 2", None, None)),
        ("take meds at 8 weekdays", ("take meds", Some((11, 23)), Some((8, 0)))),
        ("meet at 5 Starbucks", ("meet Starbucks", Some((11, 20)), Some((17, 0)))),
        ("look at 3 colleges", ("look at 3 colleges", None, None)),
        // Which Monday isn't clear, so the time has no day either.
        ("essay due monday after next at 5", ("essay due monday after next at 5", None, None)),
        ("essay monday after next at 5", ("essay monday after next at 5", None, None)),
        ("babysit from 5pm", ("babysit", Some((11, 20)), Some((17, 0)))),
        ("dinner about 7pm tomorrow", ("dinner", Some((11, 21)), Some((19, 0)))),
        ("math friday quiz remind tomorrow 9am", ("math quiz", Some((11, 20)), None)),
        ("read friday chapter start monday", ("read chapter", Some((11, 20)), None)),
    ]);
    // A class that is over is next week's, with or without its end.
    for line in ["class friday 9am", "class friday 9-10am"] {
        assert_eq!(at(line, 14).due, Some(day(11, 27)), "{line}");
    }
    // Still going on.
    assert_eq!(p("class friday 9-11am").due, Some(day(11, 20)));
    for (line, minutes) in [("run for an hour and a half", 90), ("run for half an hour", 30), ("run for two hours", 120), ("run for 1h30m", 90)] {
        let r = p(line);
        assert_eq!((r.title.as_str(), r.estimate_min), ("run", Some(minutes)), "{line}");
    }
    // Before what?
    all_title(&["pack bags remind me the day before"]);
}

#[test]
fn numbers_parts_and_names_in_context() {
    check(&[
        ("submit essay by end of friday", ("submit essay", Some((11, 20)), None)),
        ("submit essay by the end of tomorrow", ("submit essay", Some((11, 21)), None)),
        ("on the 15th call mom", ("call mom", Some((12, 15)), None)),
        ("due the 15th history essay", ("history essay", Some((12, 15)), None)),
        ("notes on the 5th chapter", ("notes on the 5th chapter", None, None)),
        ("tomorrow at 4 tennis with Sam", ("tennis with Sam", Some((11, 21)), Some((16, 0)))),
        ("at 3 physics test", ("physics test", Some((11, 20)), Some((15, 0)))),
        ("gym 5pm - 6 sets", ("gym - 6 sets", Some((11, 20)), Some((17, 0)))),
        ("gym mon wed weekly", ("gym mon wed", Some((11, 23)), None)),
        ("meet at 1230 Oak Street", ("meet at 1230 Oak Street", None, None)),
        ("meet at 1230", ("meet", Some((11, 20)), Some((12, 30)))),
        ("committee meeting at 9 about the party", ("committee meeting about the party", Some((11, 21)), Some((9, 0)))),
        ("go to the movie at 9", ("go to the movie", Some((11, 20)), Some((21, 0)))),
        ("plan the end of year party", ("plan the end of year party", None, None)),
        ("math worksheet (p3)", ("math worksheet (p3)", None, None)),
    ]);
    assert_eq!(p("math worksheet (p3)").priority, None);
    assert_eq!(p("study for 2 hours").estimate_min, Some(120));
    // Friday evening isn't over yet; the morning is.
    assert_eq!(at("essay due friday night", 21).due, Some(day(11, 20)));
    assert_eq!(at("gym friday morning", 14).due, Some(day(11, 27)));
    // Too long to be one task: kept whole.
    let long = "essay friday ".repeat(200);
    assert_eq!(p(&long), Parsed { title: long.trim().to_string(), ..Parsed::default() });
}
