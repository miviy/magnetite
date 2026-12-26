use super::*;
use crate::views::kanban::harness::Harness;
use eframe::egui::{Key, PointerButton, Pos2};

fn row_id(id: Id, place: Place) -> EId {
    EId::new(("plan_row", id, place_key(place)))
}

fn set_span(h: &mut Harness, span: Span) {
    span.id().clone_into(&mut h.st.settings.plan_span);
    h.settle();
}

/// The Plan view on three open tasks, none planned yet.
fn setup() -> (Harness, [Id; 3]) {
    let mut h = Harness::new("plan", show);
    let l = h.st.store.inbox_id();
    h.st.selection = crate::state::Selection::List(l);
    let ids = [h.st.store.add_task(l, "alpha"), h.st.store.add_task(l, "beta"), h.st.store.add_task(l, "gamma")];
    h.settle();
    (h, ids)
}

fn plan_on(h: &mut Harness, id: Id, day: NaiveDate) {
    let t = h.st.store.task(id).unwrap().clone();
    h.st.plan.plan(&t, day, None);
    h.settle();
}

fn planned(h: &Harness, day: NaiveDate) -> Vec<Id> {
    h.st.plan.day(day).iter().map(|e| e.task).collect()
}

/// Today's column in the week board, by its header.
fn today_column(h: &Harness) -> (usize, Rect) {
    let monday = h.st.settings.week_starts_monday;
    let today = h.st.today;
    let i = if monday { today.weekday().num_days_from_monday() } else { today.weekday().num_days_from_sunday() } as usize;
    (i, h.rect(EId::new("plan_week").with(("hdr", i))))
}

fn below(r: Rect, dy: f32) -> Pos2 {
    pos2(r.center().x, r.bottom() + dy)
}

#[test]
fn the_day_page_lists_the_days_tasks_and_the_tray_the_rest() {
    let (mut h, [a, b, c]) = setup();
    let today = h.st.today;
    assert!(h.shows("Nothing planned for today yet."));
    plan_on(&mut h, a, today);
    assert!(h.has_widget(row_id(a, Place::Day(today))));
    assert!(!h.has_widget(row_id(a, Place::Tray)), "a planned task leaves the tray");
    assert!(h.has_widget(row_id(b, Place::Tray)) && h.has_widget(row_id(c, Place::Tray)));
    assert!(h.shows("0 of 1 done"));
    // The task itself is untouched: same list, no due date.
    let t = h.st.store.task(a).unwrap();
    assert_eq!((t.list, t.due), (h.st.store.inbox_id(), None));
}

#[test]
fn rendering_never_marks_anything_to_save() {
    let (mut h, [a, b, _]) = setup();
    let today = h.st.today;
    plan_on(&mut h, a, today);
    plan_on(&mut h, b, add_days(today, -1));
    h.st.store.dirty = false;
    h.st.plan.dirty = false;
    h.st.settings_dirty = false;
    for span in [Span::Day, Span::Week, Span::Month, Span::Day] {
        set_span(&mut h, span);
        h.frames(3);
    }
    assert!(!h.st.store.dirty && !h.st.plan.dirty && !h.st.settings_dirty);
}

#[test]
fn plan_hover_keeps_the_title_and_due_date_in_place() {
    let (mut h, [a, _, _]) = setup();
    let yesterday = add_days(h.st.today, -1);
    let task = h.st.store.task_mut(a).unwrap();
    task.title = "Long task title ".repeat(16);
    task.due = Some(yesterday);
    plan_on(&mut h, a, yesterday);
    let row = row_id(a, Place::Carried(yesterday));
    let bounds = h.rect(row);
    let contents = |h: &Harness| {
        h.texts.iter().filter(|(t, r)| {
            bounds.contains(r.center()) && (t.starts_with("Long task") || t.starts_with("due "))
        }).cloned().collect::<Vec<_>>()
    };
    let before = contents(&h);
    assert_eq!(before.len(), 2);
    h.pointer(bounds.center(), None);
    h.settle();
    assert!(h.has_widget(row.with("action")));
    assert_eq!(contents(&h), before);
}

#[test]
fn earlier_tasks_do_not_push_the_plan_past_the_sidebar() {
    let mut h = Harness::new("plan_narrow", |ui, st| {
        ui.set_max_size(vec2(318.0, 360.0));
        show(ui, st);
    });
    let yesterday = add_days(h.st.today, -1);
    let id = h.st.store.add_task(h.st.store.inbox_id(), "Task from yesterday");
    plan_on(&mut h, id, yesterday);
    set_span(&mut h, Span::Week);
    let first = h.rect(EId::new("plan_week").with(("hdr", 0usize)));
    let last = h.rect(EId::new("plan_week").with(("hdr", 6usize)));
    assert!(first.left() >= 0.0);
    assert!(last.right() <= 318.5);
    assert!(h.shows("1 earlier"));
}

#[test]
fn the_trays_plus_plans_a_task_on_the_selected_day() {
    let (mut h, [_, b, _]) = setup();
    let today = h.st.today;
    let row = h.rect(row_id(b, Place::Tray));
    h.pointer(row.center(), None);
    h.settle();
    let plus = h.rect(row_id(b, Place::Tray).with("action"));
    h.click(plus.center(), PointerButton::Primary);
    assert_eq!(planned(&h, today), vec![b]);
    assert!(h.st.plan.dirty, "saved with the next save");
    assert!(h.has_widget(row_id(b, Place::Day(today))));
}

#[test]
fn a_task_dragged_from_the_tray_onto_a_week_column_is_planned_that_day() {
    let (mut h, [a, b, _]) = setup();
    set_span(&mut h, Span::Week);
    let today = h.st.today;
    let (_, column) = today_column(&h);
    let from = h.rect(row_id(b, Place::Tray)).center();
    h.drag(from, below(column, 120.0));
    assert_eq!(planned(&h, today), vec![b]);
    // Dropped above a card, it goes before it.
    let card = h.rect(EId::new(("plan_card", b, today)));
    let from = h.rect(row_id(a, Place::Tray)).center();
    h.drag(from, pos2(card.center().x, card.top() + 3.0));
    assert_eq!(planned(&h, today), vec![a, b]);
}

#[test]
fn a_card_dragged_to_another_day_moves_there() {
    let (mut h, [a, _, _]) = setup();
    set_span(&mut h, Span::Week);
    let today = h.st.today;
    plan_on(&mut h, a, today);
    let (i, column) = today_column(&h);
    let (j, other) = if i == 0 { (1, column.translate(vec2(column.width(), 0.0))) } else { (i - 1, column.translate(vec2(-column.width(), 0.0))) };
    let to_day = add_days(today, j as i64 - i as i64);
    let card = h.rect(EId::new(("plan_card", a, today)));
    h.drag(card.center(), below(other, 200.0));
    assert!(planned(&h, today).is_empty());
    assert_eq!(planned(&h, to_day), vec![a]);
}

#[test]
fn a_planned_task_dragged_onto_the_tray_comes_off_the_plan() {
    let (mut h, [a, _, _]) = setup();
    let today = h.st.today;
    plan_on(&mut h, a, today);
    let row = h.rect(row_id(a, Place::Day(today)));
    let tray = h.text_pos("To plan").expect("the tray's heading");
    h.drag(row.center(), pos2(tray.x + 20.0, tray.y + 200.0));
    assert!(planned(&h, today).is_empty());
    assert!(h.st.store.task(a).is_some(), "still in its list");
    assert!(h.has_widget(row_id(a, Place::Tray)));
}

#[test]
fn the_add_field_plans_the_task_found_or_adds_a_new_one() {
    let (mut h, [_, b, _]) = setup();
    let today = h.st.today;
    let field = h.rect(EId::new("plan_day_field"));
    h.click(field.center(), PointerButton::Primary);
    h.type_text("BET");
    h.settle();
    assert!(h.shows("beta"), "found by its title");
    assert!(h.shows("+ New task \u{201c}BET\u{201d}"));
    h.key(Key::Enter);
    h.settle();
    assert_eq!(planned(&h, today), vec![b]);
    let tasks = h.st.store.tasks.len();
    // The field keeps the focus for the next one.
    h.type_text("Buy stamps");
    h.key(Key::Enter);
    h.settle();
    assert_eq!(h.st.store.tasks.len(), tasks + 1);
    let new = h.st.store.tasks.iter().find(|t| t.title == "Buy stamps").expect("added").id;
    assert_eq!(planned(&h, today), vec![b, new]);
    assert_eq!(h.st.store.task(new).unwrap().list, h.st.store.inbox_id());
}

#[test]
fn arrow_down_to_new_task_adds_one_even_when_others_match() {
    let (mut h, [a, _, _]) = setup();
    let today = h.st.today;
    let field = h.rect(EId::new("plan_day_field"));
    h.click(field.center(), PointerButton::Primary);
    h.type_text("alp");
    h.settle();
    h.key(Key::ArrowDown);
    h.key(Key::Enter);
    h.settle();
    let new = h.st.store.tasks.iter().find(|t| t.title == "alp").expect("a new task").id;
    assert_eq!(planned(&h, today), vec![new]);
    assert!(h.st.plan.open_day(h.st.store.task(a).unwrap()).is_none());
}

#[test]
fn the_week_columns_add_button_opens_a_field_ready_to_type_in() {
    let (mut h, [_, _, c]) = setup();
    set_span(&mut h, Span::Week);
    let today = h.st.today;
    let (i, _) = today_column(&h);
    let add = h.rect(EId::new("plan_week").with(("add", i)));
    h.click(add.center(), PointerButton::Primary);
    assert!(h.ctx.memory(|m| m.has_focus(EId::new("plan_popup_field"))), "no click needed to type");
    h.type_text("gam");
    h.key(Key::Enter);
    h.settle();
    assert_eq!(planned(&h, today), vec![c]);
    assert!(h.texts.iter().any(|(t, _)| t.starts_with("Plan for ")), "open for the next one");
    h.key(Key::Escape);
    h.settle();
    assert!(!h.texts.iter().any(|(t, _)| t.starts_with("Plan for ")));
}

#[test]
fn completing_a_planned_task_completes_the_task() {
    let (mut h, [a, _, _]) = setup();
    let today = h.st.today;
    plan_on(&mut h, a, today);
    let check = h.rect(row_id(a, Place::Day(today)).with("check"));
    h.click(check.center(), PointerButton::Primary);
    assert!(h.st.store.task(a).unwrap().is_done());
    assert_eq!(planned(&h, today), vec![a], "it stays on the day, done");
    assert!(h.shows("1 of 1 done"));
}

#[test]
fn unfinished_tasks_from_earlier_days_show_under_today() {
    let (mut h, [a, b, _]) = setup();
    let today = h.st.today;
    let yesterday = add_days(today, -1);
    plan_on(&mut h, a, yesterday);
    plan_on(&mut h, b, add_days(today, -3));
    assert!(h.shows("From earlier"));
    assert!(h.has_widget(row_id(a, Place::Carried(yesterday))));
    // A done one stays where it was.
    h.st.store.toggle_done(b);
    h.settle();
    assert!(!h.has_widget(row_id(b, Place::Carried(add_days(today, -3)))));
    let at = h.text_pos("Move all to today").expect("the button");
    h.click(at, PointerButton::Primary);
    assert_eq!(planned(&h, today), vec![a]);
    assert!(planned(&h, yesterday).is_empty());
    assert!(!h.shows("From earlier"));
}

#[test]
fn the_span_is_remembered_and_the_keys_switch_it() {
    let (mut h, _) = setup();
    h.st.settings_dirty = false;
    let at = h.text_pos("Week").expect("the Week choice");
    h.click(at, PointerButton::Primary);
    assert_eq!(h.st.settings.plan_span, "week");
    assert!(h.st.settings_dirty);
    h.key(Key::M);
    h.settle();
    assert_eq!(h.st.settings.plan_span, "month");
    h.key(Key::D);
    h.settle();
    assert_eq!(h.st.settings.plan_span, "day");
}

#[test]
fn compact_month_overflow_opens_the_planned_day() {
    let mut h = Harness::new("plan_compact_month", |ui, st| {
        ui.set_max_size(vec2(600.0, 360.0));
        show(ui, st);
    });
    h.st.settings.plan_tray = false;
    let date = add_days(month_grid_start(h.st.today, h.st.settings.week_starts_monday), 11);
    for name in ["alpha", "beta", "gamma"] {
        let id = h.st.store.add_task(h.st.store.inbox_id(), name);
        plan_on(&mut h, id, date);
    }
    set_span(&mut h, Span::Month);
    let base = EId::new("plan_month");
    assert!(h.rect(base.with(11usize)).height() < 54.0);
    h.click(h.rect(base.with(("more", 11usize))).center(), PointerButton::Primary);
    h.settle();
    assert_eq!(h.st.settings.plan_span(), Span::Day);
    assert!(h.shows("alpha") && h.shows("gamma"));
}

#[test]
fn the_month_shows_each_days_tasks() {
    let (mut h, [a, b, _]) = setup();
    let today = h.st.today;
    plan_on(&mut h, a, today);
    plan_on(&mut h, b, today);
    set_span(&mut h, Span::Month);
    assert!(h.has_widget(EId::new(("plan_chip", a, today))));
    assert!(h.has_widget(EId::new(("plan_chip", b, today))));
}

#[test]
fn the_tray_can_be_hidden() {
    let (mut h, [_, b, _]) = setup();
    assert!(h.has_widget(row_id(b, Place::Tray)));
    // The toolbar's toggle, painted before the tray's heading.
    let at = h.texts.iter().find(|(t, _)| t == "To plan").map(|(_, r)| r.center()).expect("the toggle");
    h.click(at, PointerButton::Primary);
    assert!(!h.st.settings.plan_tray);
    h.settle();
    assert!(!h.has_widget(row_id(b, Place::Tray)));
}

#[test]
fn the_selected_day_stays_shown_when_the_week_start_changes() {
    let (mut h, _) = setup();
    h.st.settings.week_starts_monday = true;
    set_span(&mut h, Span::Week);
    let sid = EId::new(STATE_ID);
    let mut ps: PlanState = h.ctx.data(|d| d.get_temp(sid)).expect("the view's state");
    let sunday = add_days(week_start(ps.anchor, true), 6);
    ps.select(Span::Week, sunday, true);
    h.ctx.data_mut(|d| d.insert_temp(sid, ps));
    h.settle();
    h.st.settings.week_starts_monday = false;
    h.settle();
    let ps: PlanState = h.ctx.data(|d| d.get_temp(sid)).unwrap();
    assert_eq!(ps.selected, sunday);
    assert!(ps.visible(Span::Week, sunday, false), "its week is the one shown");
}

#[test]
fn todays_plan_opens_on_today_whatever_day_was_left_open() {
    let (mut h, _) = setup();
    set_span(&mut h, Span::Day);
    let sid = EId::new(STATE_ID);
    let state = |h: &Harness| h.ctx.data(|d| d.get_temp::<PlanState>(sid)).expect("the view's state");
    let mut ps = state(&h);
    ps.go(Span::Day, 3, true);
    h.ctx.data_mut(|d| d.insert_temp(sid, ps));
    h.settle();
    assert_ne!(state(&h).anchor, h.st.today);
    crate::views::home::open_plan(&h.ctx, &mut h.st);
    h.settle();
    let ps = state(&h);
    assert_eq!((ps.anchor, ps.selected), (h.st.today, h.st.today));
}

#[test]
fn a_task_being_typed_keeps_its_day_overnight() {
    let today = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
    let tomorrow = add_days(today, 1);
    let mut ps = PlanState::new(today);
    ps.field.text = "Buy stamps".to_owned();
    ps.follow_today(Span::Day, tomorrow, true);
    assert_eq!((ps.anchor, ps.selected), (today, today));
    // Added or cleared: the page moves on to the new day.
    ps.field = Field::default();
    ps.follow_today(Span::Day, tomorrow, true);
    assert_eq!((ps.anchor, ps.selected), (tomorrow, tomorrow));
}

#[test]
fn a_missing_task_file_never_empties_the_plan() {
    let dir = std::env::temp_dir().join(format!("tempo-test-plan-missing-tasks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let storage = crate::storage::Storage::new(dir.clone());
    storage.ensure_dirs().unwrap();
    std::fs::write(storage.plan_path(), "{\"days\":{\"2026-12-14\":[{\"task\":9001}]}}").unwrap();
    let day = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
    let st = AppState::new(storage.clone());
    assert_eq!(st.plan.day(day).len(), 1, "kept for when tasks.json is back");
    assert!(!st.plan.dirty);
    drop(st);
    // Read, the store prunes it as usual.
    let mut store = crate::model::TaskStore::with_defaults();
    store.dirty = true;
    storage.save_tasks(&mut store).unwrap();
    let st = AppState::new(storage);
    assert!(st.plan.day(day).is_empty());
    let _ = std::fs::remove_dir_all(dir);
}
