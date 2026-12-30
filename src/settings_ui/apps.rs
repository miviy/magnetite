//! The Tasks, Calendar, Focus timer and Notifications pages.

use chrono::Timelike;
use eframe::egui::{self, Ui};

use super::controls::{
    action_row, button, choice, group, group_about, notice, number, row, row_note, row_warning, section_off, menu, slider, switch,
    switch_row, switch_row_if, wide_row, Jump,
};
use super::{parse_days, plural_days, SettingsTab, DAY_REMINDER_CHOICES, REMINDER_CHOICES};
use crate::model::{
    minute_of_day, CalendarView, DueStart, Settings, Smart, SortBy, TaskDetails, ViewMode, CALENDAR_HOUR_HEIGHT, MAX_REMINDER_SNOOZE_MIN,
};
use crate::views::calendar::editor::time_combo;
use crate::views::kanban::GroupBy;

/// Choices for how long from now a due time starts, in minutes.
pub(super) const DUE_AFTER_CHOICES: [u32; 7] = [15, 30, 60, 120, 180, 240, 480];

pub(super) fn tasks(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    if !s.tasks_section {
        section_off(ui, "Tasks", &mut s.tasks_section);
    }
    group(ui, "Lists", |ui| {
        let help = "The page or list Tasks shows when Magnetite opens.";
        // `None`: the home page.
        let start = |s: &Settings| (!s.startup_task_home).then_some(s.startup_list);
        let options: Vec<Option<Smart>> = std::iter::once(None).chain(Smart::ALL.map(Some)).collect();
        let mut at = start(s);
        row(ui, "Open on startup", Some(help), &mut at, start(d), |ui, v| choice(ui, v, &options, |o| o.map_or("Home", Smart::label)));
        if at != start(s) {
            s.startup_task_home = at.is_none();
            s.startup_list = at.unwrap_or(s.startup_list);
        }
        let help = "How tasks are laid out. The switcher above the tasks changes it too.";
        row(ui, "Task view", Some(help), &mut s.view, d.view, |ui, v| choice(ui, v, &ViewMode::ALL, ViewMode::label));
        let help = "Manual keeps the order you drag tasks into.";
        row(ui, "Sort by", Some(help), &mut s.sort, d.sort, |ui, v| choice(ui, v, &SortBy::ALL, SortBy::label));
        let help = "Lists the folders inside a list below it. The list's own page always shows them.";
        switch_row(ui, "Show folders in the sidebar", Some(help), &mut s.sidebar_list_folders, d.sidebar_list_folders);
    });
    group(ui, "New tasks", |ui| {
        let help = "Priority, due date and the rest stay open beside the tasks while you add one. Enter still adds it.";
        switch_row(ui, "Show details for new tasks", Some(help), &mut s.new_task_details, d.new_task_details);
        let help = "The time a task starts with when you give it one in its details. You can change it there.";
        let mut start = s.due_start();
        row(ui, "Default due time", Some(help), &mut start, d.due_start(), |ui, v| choice(ui, v, &DueStart::ALL, DueStart::label));
        if start != s.due_start() {
            start.id().clone_into(&mut s.due_start);
        }
        match start {
            DueStart::FromNow => {
                let help = "With 1 hour, a time added at 2:00 starts at 3:00.";
                row(ui, "Time from now", Some(help), &mut s.due_after_min, d.due_after_min, |ui, v| {
                    super::controls::combo_box(ui, "due_after")
                        .selected_text(minutes_label(*v))
                        .show_ui(ui, |ui| {
                            for m in DUE_AFTER_CHOICES {
                                ui.selectable_value(v, m, minutes_label(m));
                            }
                        })
                        .response
                });
            }
            DueStart::SetTime => {
                let help = "Once it has passed for the day, tasks due today start an hour from now instead.";
                row(ui, "Set time", Some(help), &mut s.due_at_min, d.due_at_min, |ui, v| {
                    ui.scope(|ui| {
                        let mut at = minute_of_day(*v);
                        let combo = super::controls::combo_box(ui, "due_at");
                        if time_combo(ui, combo, "due_at", &mut at, None) {
                            *v = at.num_seconds_from_midnight() / 60;
                        }
                    })
                    .response
                });
            }
        }
    });
    group(ui, "Task rows", |ui| {
        switch_row(ui, "Compact rows", Some("Shorter rows fit more tasks on the screen."), &mut s.compact_task_rows, d.compact_task_rows);
        let help = "What each task shows under its title, in lists and on board cards.";
        let mut shown = (s.task_details, s.show_task_tags);
        let default = (d.task_details, d.show_task_tags);
        let (reset, _) = wide_row(ui, "Details shown", Some(help), shown != default, |ui| details(ui, &mut shown));
        if reset {
            shown = default;
        }
        (s.task_details, s.show_task_tags) = shown;
    });
    group(ui, "Board", |ui| {
        let help = "What the board's columns are. The board's own switcher changes it too.";
        row(ui, "Columns", Some(help), &mut s.board_group, d.board_group.clone(), |ui, v| {
            let shown = GroupBy::from_id(v);
            let mut group = shown;
            let options: Vec<(GroupBy, &str, &str)> = GroupBy::ALL.iter().map(|g| (*g, g.label(), g.tooltip())).collect();
            let response = menu(ui, &mut group, &options);
            if group != shown {
                *v = group.id().to_owned();
            }
            response
        });
    });
    group(ui, "Matrix", |ui| {
        let help = "A task without its own urgency counts as urgent when it is due within this many days.";
        row(ui, "Urgent when due within", Some(help), &mut s.auto_urgent_days, d.auto_urgent_days, |ui, v| {
            ui.add(
                crate::textbox::Number(egui::DragValue::new(v)
                    .range(0..=60)
                    .speed(0.2)
                    .clamp_existing_to_range(false)
                    .custom_formatter(|v, _| plural_days(v))
                    .custom_parser(parse_days)),
            )
        });
    });
    group(ui, "Completed tasks", |ui| {
        let help = "Lists keep them in a Completed group at the bottom. \
                    Off hides them in lists, the matrix and the task calendar.";
        switch_row(ui, "Show completed tasks", Some(help), &mut s.show_completed, d.show_completed);
        let help = "At startup, tasks completed longer ago than this move to the archive file, out of memory. \
                    Restore them on the Archive page. Restored tasks stay active.";
        row(ui, "Archive completed after", Some(help), &mut s.auto_archive_days, d.auto_archive_days, |ui, v| {
            ui.add(
                crate::textbox::Number(egui::DragValue::new(v)
                    .range(0..=365)
                    .clamp_existing_to_range(false)
                    .speed(0.25)
                    .custom_formatter(|n, _| if n < 0.5 { "Never".into() } else { plural_days(n) })
                    .custom_parser(parse_days)),
            )
        });
        if s.auto_archive_days == 0 {
            row_warning(ui, "Completed tasks stay in memory and in tasks.json. With thousands of them, starting and saving get slower.");
        }
    });
}

/// "15 minutes", "1 hour", "2 hours".
pub(super) fn minutes_label(m: u32) -> String {
    match m {
        1 => "1 minute".into(),
        60 => "1 hour".into(),
        m if m >= 60 && m.is_multiple_of(60) => format!("{} hours", m / 60),
        m => format!("{m} minutes"),
    }
}

/// The switches for what a task shows under its title, two to a line (one
/// in a narrow window).
fn details(ui: &mut Ui, v: &mut (TaskDetails, bool)) -> egui::Response {
    const GAP: f32 = 18.0;
    let (d, tags) = v;
    let items: [(&str, &mut bool); 9] = [
        ("Due date", &mut d.due),
        ("Repeat", &mut d.repeat),
        ("Reminder", &mut d.reminder),
        ("Subtasks", &mut d.subtasks),
        ("Notes", &mut d.notes),
        ("Estimate", &mut d.estimate),
        ("Focus sessions", &mut d.focus),
        ("List", &mut d.list),
        ("Tags", tags),
    ];
    let font = egui::TextStyle::Body.resolve(ui.style());
    let widest = items
        .iter()
        .map(|(label, _)| ui.painter().layout_no_wrap((*label).to_owned(), font.clone(), egui::Color32::PLACEHOLDER).size().x)
        .fold(0.0, f32::max);
    let per_line = if ui.available_width() >= 2.0 * (super::controls::SWITCH_W + 6.0 + widest) + GAP { 2 } else { 1 };
    egui::Grid::new(("settings.task_details", per_line))
        .num_columns(per_line)
        .spacing([GAP, 6.0])
        .show(ui, |ui| {
            for (i, (label, on)) in items.into_iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let response = switch(ui, on, label);
                    let text = ui.add(egui::Label::new(label).sense(egui::Sense::click()));
                    if text.clicked() {
                        *on = !*on;
                    }
                    response.labelled_by(text.id);
                });
                if i % per_line == per_line - 1 {
                    ui.end_row();
                }
            }
        })
        .response
}

/// A whole hour of the day, shown as a time.
fn hour_field(hour: &mut u8) -> crate::textbox::Number<'_> {
    crate::textbox::Number(egui::DragValue::new(hour).range(0..=23).speed(0.1).clamp_existing_to_range(false).custom_formatter(|h, _| {
        crate::widgets::friendly_time(chrono::NaiveTime::from_hms_opt(h as u32 % 24, 0, 0).unwrap_or_default())
    }))
}

pub(super) fn calendar(ui: &mut Ui, s: &mut Settings, d: &Settings, jump: &mut Jump) {
    if !s.calendar_section {
        section_off(ui, "Calendar", &mut s.calendar_section);
    }
    group(ui, "Views", |ui| {
        let help = "The page or view the calendar opens in. It also remembers the one you used last.";
        // `None`: the home page.
        let view = |s: &Settings| (!s.calendar_at_home).then_some(s.calendar_view);
        let options: Vec<Option<CalendarView>> = std::iter::once(None).chain(CalendarView::ALL.map(Some)).collect();
        let mut at = view(s);
        row(ui, "Open in", Some(help), &mut at, view(d), |ui, v| choice(ui, v, &options, |o| o.map_or("Home", CalendarView::label)));
        if at != view(s) {
            s.calendar_at_home = at.is_none();
            s.calendar_view = at.unwrap_or(s.calendar_view);
        }
        let help = "Off shows Monday to Friday, with more room for each day.";
        switch_row(ui, "Weekends in Week view", Some(help), &mut s.calendar_weekends, d.calendar_weekends);
    });
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(egui::RichText::new("The first day of the week and the clock are under").small().color(ui.visuals().weak_text_color()));
        jump.link(ui, "General", SettingsTab::General, Some("Week starts on"));
    });
    group(ui, "Day and Week grid", |ui| {
        row(ui, "Scroll to", Some("The hour the Day and Week views show first."), &mut s.calendar_day_start, d.calendar_day_start, |ui, v| {
            ui.add(hour_field(v))
        });
        let help = "Taller hours fit more text; shorter hours fit more of the day.";
        row(ui, "Hour height", Some(help), &mut s.calendar_hour_height, d.calendar_hour_height, |ui, v| {
            slider(ui, v, CALENDAR_HOUR_HEIGHT, " pt", 4.0)
        });
    });
    group(ui, "New events", |ui| {
        row(ui, "Length", Some("How long a new event lasts until you change it."), &mut s.calendar_event_minutes, d.calendar_event_minutes, |ui, v| {
            choice(ui, v, &[15, 30, 45, 50, 60, 75, 90, 120], |m| match m {
                15 => "15 minutes",
                30 => "30 minutes",
                45 => "45 minutes",
                50 => "50 minutes",
                60 => "1 hour",
                75 => "1 hour 15 minutes",
                90 => "1 hour 30 minutes",
                120 => "2 hours",
                _ => "Custom",
            })
        });
        let help = "The alert a new event gets. Each event's alert can be changed in the event.";
        row(ui, "Alert", Some(help), &mut s.calendar_alert_min, d.calendar_alert_min, |ui, v| {
            let mut choices: Vec<Option<u32>> = vec![None];
            choices.extend(crate::events::ALERT_CHOICES.iter().map(|m| Some(*m)));
            super::controls::combo_box(ui, "settings.calendar_alert")
                .selected_text(crate::events::alert_label(*v))
                .show_ui(ui, |ui| {
                    for c in choices {
                        ui.selectable_value(v, c, crate::events::alert_label(c));
                    }
                })
                .response
        });
        if !s.notifications {
            row_note(ui, "Desktop notifications are off, so alerts show only inside Magnetite.");
        }
    });
    notice(ui, "Subscribed calendars never alert.");
}

pub(super) fn focus(ui: &mut Ui, s: &mut Settings, d: &Settings, jump: &mut Jump) {
    let off = (!s.focus_timer).then_some("Turn the focus timer on first");
    group(ui, "Focus timer", |ui| {
        let help = "Off turns the focus timer off everywhere: the top bar, the command palette and task menus. A running session stops.";
        switch_row(ui, "Focus timer", Some(help), &mut s.focus_timer, d.focus_timer);
        let on = s.focus_timer;
        let minutes = |ui: &mut Ui, label: &str, help: &str, v: &mut u32, default: u32, max: u32| {
            row(ui, label, Some(help), v, default, |ui, v| {
                ui.add_enabled_ui(on, |ui| number(ui, v, 1..=max, " min", 0.2)).inner.on_disabled_hover_text("Turn the focus timer on first")
            });
        };
        minutes(ui, "Focus session", "How long you work before a break.", &mut s.pomodoro_work_min, d.pomodoro_work_min, 180);
        minutes(ui, "Short break", "The break after most sessions.", &mut s.pomodoro_short_break_min, d.pomodoro_short_break_min, 60);
        minutes(ui, "Long break", "The break after several sessions in a row.", &mut s.pomodoro_long_break_min, d.pomodoro_long_break_min, 120);
        row(ui, "Long break every", Some("How many focus sessions come before a long break."), &mut s.pomodoro_long_every, d.pomodoro_long_every, |ui, v| {
            ui.add_enabled_ui(on, |ui| number(ui, v, 1..=12, " sessions", 0.1)).inner
        });
    });
    group(ui, "Sessions", |ui| {
        let help = "A break starts as soon as a focus session ends. Off, it waits for you.";
        switch_row_if(ui, "Start breaks automatically", Some(help), &mut s.pomodoro_auto_start_breaks, d.pomodoro_auto_start_breaks, off);
        let help = "The next focus session starts as soon as a break ends. Off, it waits for you.";
        switch_row_if(ui, "Start next focus automatically", Some(help), &mut s.pomodoro_auto_start_focus, d.pomodoro_auto_start_focus, off);
        let help = "A finished session started on a task adds one to the task's count, shown under it.";
        switch_row_if(ui, "Count sessions on tasks", Some(help), &mut s.pomodoro_count_sessions, d.pomodoro_count_sessions, off);
    });
    group(ui, "While it runs", |ui| {
        let help = "Off: the top bar shows whole minutes and redraws once a minute instead of every second, which saves a little power.";
        switch_row_if(ui, "Show seconds", Some(help), &mut s.pomodoro_show_seconds, d.pomodoro_show_seconds, off);
        let help = "The name of the task the session is for, beside the timer when there is room.";
        switch_row_if(ui, "Show the task", Some(help), &mut s.pomodoro_show_task, d.pomodoro_show_task, off);
    });
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new("Alerts when a session or break ends are under").small());
        jump.link(ui, "Notifications", SettingsTab::Notifications, Some("Session and break ends"));
    });
}

/// Returns true when a test notification was asked for.
pub(super) fn notifications(ui: &mut Ui, s: &mut Settings, d: &Settings, jump: &mut Jump) -> bool {
    let mut test = false;
    group_about(ui, "Desktop notifications", Some("Alerts from your system, also while Magnetite is in the background."), |ui| {
        let help = "Off: reminders, event alerts and the focus timer only show inside Magnetite.";
        switch_row(ui, "Desktop notifications", Some(help), &mut s.notifications, d.notifications);
        let how = match ui.ctx().os() {
            egui::os::OperatingSystem::Mac => "Send a sample alert. If none appears, allow Script Editor in System Settings > Notifications.",
            egui::os::OperatingSystem::Windows => "Send a sample Windows notification.",
            _ => "Send a sample alert through notify-send.",
        };
        let on = s.notifications;
        action_row(ui, "Test notification", Some(how), |ui| {
            let response = ui.add_enabled_ui(on, |ui| button(ui, "Send a test")).inner.on_disabled_hover_text("Turn on desktop notifications to send a test.");
            test = response.clicked();
            response
        });
    });
    let off = (!s.notifications).then_some("Turn on desktop notifications first");
    let early = |ui: &mut Ui, id: &str, v: &mut Option<u32>, choices: &[u32], label: fn(Option<u32>) -> String| {
        super::controls::combo_box(ui, id)
            .selected_text(label(*v))
            .show_ui(ui, |ui| {
                for c in std::iter::once(None).chain(choices.iter().copied().map(Some)) {
                    ui.selectable_value(v, c, label(c));
                }
            })
            .response
    };
    group_about(ui, "Task reminders", Some("Every task with a due date reminds you, unless you change its reminder in its details."), |ui| {
        let help = "How early a task due at a set time reminds you. One made later than that reminds you when it's due.";
        row(ui, "Tasks with a due time", Some(help), &mut s.task_reminder_min, d.task_reminder_min, |ui, v| {
            early(ui, "task_reminder", v, &REMINDER_CHOICES, crate::reminders::lead_label)
        });
        let help = "The day a task due on a date, with no time, reminds you.";
        row(ui, "Tasks with only a date", Some(help), &mut s.day_reminder_days, d.day_reminder_days, |ui, v| {
            early(ui, "day_reminder", v, &DAY_REMINDER_CHOICES, crate::reminders::day_lead_label)
        });
        let on = s.day_reminder_days.is_some();
        row(ui, "Remind at", Some("The time of day for tasks with only a date."), &mut s.day_reminder_hour, d.day_reminder_hour, |ui, v| {
            ui.add_enabled(on, hour_field(v)).on_disabled_hover_text("Choose a day for tasks with only a date first")
        });
        let help = "The first Snooze choice on a reminder.";
        row(ui, "Snooze for", Some(help), &mut s.reminder_snooze_min, d.reminder_snooze_min, |ui, v| {
            number(ui, v, 1..=MAX_REMINDER_SNOOZE_MIN, " min", 0.25)
        });
    });
    notice(ui, "Reminders come while Magnetite is open, also when it is minimized. Those missed while it was closed show when you open it.");
    group(ui, "Focus timer", |ui| {
        let help = "A desktop notification when a focus session or a break ends. A message shows in Magnetite either way.";
        let blocked = off.or((!s.focus_timer).then_some("The focus timer is off"));
        switch_row_if(ui, "Session and break ends", Some(help), &mut s.pomodoro_notify, d.pomodoro_notify, blocked);
    });
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new("The alert new events get is under").small());
        jump.link(ui, "Calendar", SettingsTab::Calendar, Some("Alert"));
    });
    test
}
