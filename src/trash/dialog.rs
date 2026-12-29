//! The Trash dialog: every deleted item, whatever it was, newest first.

use chrono::NaiveDateTime;
use eframe::egui::{self, pos2, vec2, Align, FontId, Layout, Rect, RichText, Sense};

use super::{restore, Entry, Key, Kind};
use crate::icons::{self, Icon};
use crate::notes::format::Format;
use crate::notes::store::{parent_rel, trash_deleted_at};
use crate::notes::names::NoteTitles;
use crate::notes::ui::{ago_naive, document_icon, paint_truncated, plural};
use crate::state::{AppState, Confirm, ConfirmAction, Section, Selection};
use crate::theme::{self, Palette};

const ROW_H: f32 = 52.0;

pub(crate) fn open(st: &mut AppState) {
    // Read again: another program can have changed the files.
    st.notes_ui.trash = None;
    st.trash.entries = None;
    st.trash.open = true;
}

/// The Trash row of a sidebar, with how much is in it.
pub(crate) fn sidebar_row(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette) -> egui::Response {
    let n = super::count(st);
    let row = crate::widgets::nav_row(ui, st.trash.open, crate::widgets::NavMark::Icon(Icon::Trash, None), "Trash", Some((n, pal.muted)), 0.0, pal.accent);
    if row.clicked() {
        open(st);
    }
    row.on_hover_text("View and restore what you deleted")
}

/// Something listed in the dialog.
#[derive(Clone, Copy)]
enum Row<'a> {
    /// A note or folder: its name in the trash, and where it was.
    Note(&'a str, &'a str),
    Item(&'a Entry),
}

impl Row<'_> {
    fn deleted(self) -> Option<NaiveDateTime> {
        match self {
            Row::Note(name, _) => trash_deleted_at(name),
            Row::Item(e) => Some(e.deleted),
        }
    }

    fn target(self) -> Target {
        match self {
            Row::Note(name, _) => Target::Note(name.to_owned()),
            Row::Item(e) => Target::Item(e.key),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Target {
    Note(String),
    Item(Key),
}

enum Act {
    Restore(Target),
    /// Permanently delete this one, or all that is shown.
    Erase(Option<Target>),
}

/// What there is to show, newest first; notes without a time go last.
fn rows<'a>(st: &AppState, notes: &'a [(String, String)], entries: &'a [Entry]) -> Vec<Row<'a>> {
    let entries = entries.iter().filter(|e| e.key.bin.on(st)).map(Row::Item);
    let mut rows: Vec<Row> = notes.iter().map(|(name, origin)| Row::Note(name, origin)).chain(entries).collect();
    rows.sort_by_cached_key(|r| std::cmp::Reverse(r.deleted()));
    rows
}

/// The deleted notes, unless Notes is turned off.
fn notes_shown(st: &mut AppState) -> Vec<(String, String)> {
    if st.settings.notes_section { crate::notes::ui::trash_items(st).to_vec() } else { Vec::new() }
}

/// Ask before permanently deleting one item, or everything in the list the
/// user is looking at.
fn ask_erase(st: &mut AppState, only: Option<Target>) {
    let notes = notes_shown(st);
    let entries = super::entries(st);
    let (mut names, mut items) = (Vec::new(), Vec::new());
    let mut counts = [("note", 0), ("folder", 0), ("task", 0), ("list", 0), ("event", 0), ("calendar", 0)];
    let mut one = String::new();
    for row in rows(st, &notes, &entries).into_iter().filter(|r| only.as_ref().is_none_or(|only| r.target() == *only)) {
        let kind = match row {
            Row::Note(name, origin) => {
                // Confirmed together with its identity, so a different item
                // that later takes the same name is not deleted.
                let Some(identity) = st.notes.trash_identity(name) else { continue };
                names.push((name.to_owned(), identity));
                one = format!("\u{201c}{}\u{201d}", trashed_name(&st.notes.titles, name, origin));
                usize::from(Format::of(origin).is_none())
            }
            Row::Item(e) => {
                items.push(e.key);
                one = format!("\u{201c}{}\u{201d}", crate::widgets::ellipsize(&e.name, 60));
                if e.inside > 0 {
                    one.push_str(&format!(" and its {}", e.contents()));
                }
                2 + e.kind as usize
            }
        };
        counts[kind].1 += 1;
    }
    let found: Vec<String> = counts.into_iter().filter(|(_, n)| *n > 0).map(|(what, n)| plural(n, what)).collect();
    let Some((last, rest)) = found.split_last() else {
        // Restored or deleted by another program since it was listed.
        st.notes_ui.trash = None;
        st.trash.entries = None;
        return;
    };
    let (title, what, label) = match only {
        Some(_) => ("Delete permanently?", one, "Delete permanently"),
        None if rest.is_empty() => ("Empty trash?", last.clone(), "Empty trash"),
        None => ("Empty trash?", format!("{} and {last}", rest.join(", ")), "Empty trash"),
    };
    st.confirm = Some(Confirm {
        title: title.into(),
        message: format!("{what} will be permanently deleted. This can't be undone."),
        confirm_label: label.into(),
        action: ConfirmAction::EmptyTrash { notes: names, items },
    });
}

/// Permanently delete what the user confirmed. Returns how many items went.
pub(crate) fn erase(st: &mut AppState, notes: &[(String, u64)], items: &[Key]) -> std::io::Result<usize> {
    let notes = if notes.is_empty() { Ok(0) } else { crate::notes::ui::delete_trashed(st, notes) };
    let items = super::delete(st, items);
    Ok(notes? + items?)
}

/// Bring an item back and go to it.
fn bring_back(st: &mut AppState, target: Target) {
    let key = match target {
        Target::Note(name) => {
            if crate::notes::ui::restore(st, &name) {
                st.trash.open = false;
                st.section = Section::Notes;
            }
            return;
        }
        Target::Item(key) => key,
    };
    let Some(done) = restore(st, key) else { return };
    st.trash.open = false;
    st.show_settings = false;
    // The details of something else would cover what came back.
    st.selected_task = None;
    st.selected_event = None;
    match done.kind {
        Kind::Task => crate::palette::open_task(st, done.id),
        Kind::List => crate::palette::go_tasks(st, Selection::List(done.id)),
        Kind::Event => crate::palette::open_event(st, done.id),
        Kind::Calendar => st.section = Section::Calendar,
    }
    st.toast_ok(done.message);
}

pub(crate) fn show(ctx: &egui::Context, st: &mut AppState) {
    if !st.trash.open || st.confirm.is_some() {
        return;
    }
    let size = ctx.content_rect().size();
    let frame = egui::Frame::window(&ctx.global_style()).inner_margin(18);
    let modal = egui::Modal::new("trash".into()).frame(frame).show(ctx, |ui| {
        let pal = theme::palette(ui, &st.settings);
        ui.set_width((size.x - 64.0).clamp(0.0, 620.0));
        let notes = notes_shown(st);
        let entries = super::entries(st);
        let rows = rows(st, &notes, &entries);
        let n = rows.len();
        ui.horizontal(|ui| {
            ui.heading("Trash");
            if n > 0 {
                ui.label(RichText::new(plural(n, "item")).color(pal.muted));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icons::button(ui, Icon::Close, false, "Close Trash (Esc)").clicked() {
                    ui.close();
                }
            });
        });
        ui.add_space(6.0);
        ui.separator();
        let mut act = None;
        if rows.is_empty() {
            ui.add_space(32.0);
            ui.vertical_centered(|ui| {
                ui.strong("Trash is empty");
                ui.label(RichText::new("What you delete will appear here.").color(pal.muted));
            });
            ui.add_space(32.0);
        } else {
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                egui::ScrollArea::vertical()
                    .max_height((size.y - 164.0).clamp(ROW_H, 468.0))
                    .auto_shrink([false, true])
                    .show_rows(ui, ROW_H, n, |ui, range| {
                        for row in &rows[range] {
                            act = show_row(ui, *row, &st.notes.titles, st.now, st.settings.trash_retention_days, &pal).or(act.take());
                        }
                    });
            });
        }
        ui.separator();
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            let label = match st.settings.trash_retention_days {
                0 => "Auto-delete off".to_owned(),
                1 => "Auto-delete after 1 day".to_owned(),
                days => format!("Auto-delete after {days} days"),
            };
            if ui.link(label).on_hover_text("Change how long items stay in Trash").clicked() {
                crate::settings_ui::open_trash_settings(ctx, st);
                ui.close();
            }
            if n > 0 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(RichText::new("Empty trash\u{2026}").color(pal.danger)).clicked() {
                        act = Some(Act::Erase(None));
                    }
                });
            }
        });
        if let Some(act) = act {
            match act {
                Act::Restore(target) => bring_back(st, target),
                Act::Erase(only) => ask_erase(st, only),
            }
            ctx.request_repaint();
        }
    });
    if modal.should_close() {
        st.trash.open = false;
    }
}

/// How the deleted note or folder `name`, once at `origin`, is called.
fn trashed_name<'a>(titles: &'a NoteTitles, name: &str, origin: &'a str) -> std::borrow::Cow<'a, str> {
    let key = format!(".trash/{name}");
    match titles.get(&key) {
        Some(_) => titles.label(&key).into_owned().into(),
        // Not what something else at its old place is called now.
        None => crate::notes::format::label(origin).into(),
    }
}

/// One item: its icon and name, where it was, when it was deleted, and what
/// can be done with it.
fn show_row(ui: &mut egui::Ui, row: Row, titles: &NoteTitles, now: NaiveDateTime, days: u32, pal: &Palette) -> Option<Act> {
    let (icon, name, place, hover) = match row {
        Row::Note(name, origin) => {
            let parent = parent_rel(origin);
            let place = if parent.is_empty() { "Top level".into() } else { titles.folder_path(parent) };
            let icon = Format::of(origin).map_or(Icon::Folder, |doc| document_icon(Some(doc)));
            (icon, trashed_name(titles, name, origin), place.into_owned(), origin)
        }
        Row::Item(e) => {
            let icon = match e.kind {
                Kind::Task => Icon::Check,
                Kind::List => Icon::Bullets,
                Kind::Event => Icon::Clock,
                Kind::Calendar => Icon::Calendar,
            };
            (icon, e.name.as_str().into(), e.place(), e.name.as_str())
        }
    };
    let deleted = row.deleted();
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
    let p = ui.painter();
    if response.contains_pointer() {
        p.rect_filled(rect, theme::radius(), pal.card_hover);
    }
    let y = rect.center().y;
    icons::paint(p, pos2(rect.left() + 16.0, y), icon, pal.muted);
    let erase = Rect::from_center_size(pos2(rect.right() - 20.0, y), vec2(28.0, 26.0));
    let button = Rect::from_center_size(pos2(erase.left() - 42.0, y), vec2(72.0, 26.0));
    let x = rect.left() + 34.0;
    let width = button.left() - 12.0 - x;
    let when = deleted.map_or_else(|| "Date unknown".into(), |t| ago_naive(t, now));
    let location = if width > 260.0 {
        p.text(pos2(button.left() - 22.0, y), egui::Align2::RIGHT_CENTER, when, FontId::proportional(13.0), pal.muted);
        place
    } else {
        format!("{when}  \u{b7}  {place}")
    };
    let text_width = if width > 260.0 { width - 112.0 } else { width };
    paint_truncated(p, pos2(x, y - 9.0), &name, FontId::proportional(15.0), ui.visuals().text_color(), text_width);
    paint_truncated(p, pos2(x, y + 10.0), &location, FontId::proportional(12.5), pal.muted, text_width);
    response.on_hover_ui(|ui| {
        ui.label(hover);
        if let Some(t) = deleted {
            ui.label(format!("Deleted {} at {}", t.format("%b %-d, %Y"), crate::widgets::friendly_time(t.time())));
            // "At least": the limit runs from any later change to the item.
            if let Some(end) = t.checked_add_days(chrono::Days::new(days.into())).filter(|end| days > 0 && *end > now) {
                ui.label(format!("Kept until at least {}", end.format("%b %-d, %Y")));
            }
        }
    });
    let to = match row {
        Row::Note(_, origin) => format!("Restore to {origin}"),
        Row::Item(e) => match e.kind {
            Kind::Task | Kind::Event => format!("Restore to {}", e.was_in),
            Kind::List => "Restore the list with its tasks".into(),
            Kind::Calendar => "Restore the calendar with its events".into(),
        },
    };
    if ui.place(button, egui::Button::new("Restore")).on_hover_text(to).clicked() {
        return Some(Act::Restore(row.target()));
    }
    let erase = ui.place(erase, |ui: &mut egui::Ui| icons::button(ui, Icon::Trash, false, "Delete permanently\u{2026}"));
    erase.clicked().then(|| Act::Erase(Some(row.target())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deleted_note_isnt_called_what_took_its_place() {
        let mut titles = NoteTitles::default();
        titles.set("A-.md", "A?", false);
        assert_eq!(trashed_name(&titles, "20260101-090000 A-.md", "A-.md"), "A-");
        titles.set(".trash/20260101-090000 A-.md", "A:", false);
        assert_eq!(trashed_name(&titles, "20260101-090000 A-.md", "A-.md"), "A:");
    }
}
