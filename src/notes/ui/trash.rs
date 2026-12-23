//! Trash stays separate from the notebook tree and the open editor.

use super::{ago_naive, apply, display_name, document_icon, paint_truncated, plural, relocate_auto_names, Action};
use crate::icons::{self, Icon};
use crate::notes::format::Format;
use crate::notes::store::{parent_rel, trash_deleted_at, TRASH_DIR};
use crate::state::{AppState, Confirm, ConfirmAction};
use crate::theme::{self, Palette};
use chrono::NaiveDateTime;
use eframe::egui::{self, pos2, vec2, Align, FontId, Layout, Rect, RichText, Sense};

pub(crate) fn open(st: &mut AppState) {
    st.notes_ui.trash = None; // read it again
    st.notes_ui.show_trash = true;
}

/// Ask before permanently deleting one item, or everything in the list the
/// user is looking at.
pub(super) fn ask_delete(st: &mut AppState, only: Option<&str>) {
    let items = st.notes_ui.trash.get_or_insert_with(|| st.notes.trash_items());
    // Each item is confirmed together with its identity, so a different
    // item that later takes the same name is not deleted.
    let found: Vec<(&str, (String, u64))> = items
        .iter()
        .filter(|(name, _)| only.is_none_or(|only| only == name))
        .filter_map(|(name, origin)| Some((origin.as_str(), (name.clone(), st.notes.trash_identity(name)?))))
        .collect();
    let (title, what, label) = match (only, found.first()) {
        (_, None) => {
            // Restored or deleted by another program since it was listed.
            st.notes_ui.trash = None;
            return;
        }
        (Some(_), Some((origin, _))) => ("Delete permanently?", format!("\u{201c}{}\u{201d}", display_name(origin)), "Delete permanently"),
        (None, _) => ("Empty trash?", plural(found.len(), "item"), "Empty trash"),
    };
    let confirm = Confirm {
        title: title.into(),
        message: format!("{what} will be permanently deleted. This can't be undone."),
        confirm_label: label.into(),
        action: ConfirmAction::EmptyNoteTrash(found.into_iter().map(|(_, item)| item).collect()),
    };
    st.confirm = Some(confirm);
}

/// Manual and automatic removal both forget only names that actually went
/// away, including when an error stopped deletion part way through.
pub(crate) fn delete(st: &mut AppState, items: &[(String, u64)]) -> std::io::Result<usize> {
    let result = st.notes.empty_trash(items);
    st.notes_ui.trash = None;
    for (name, _) in items {
        if st.notes.trash_entry_gone(name) {
            relocate_auto_names(st, &format!("{TRASH_DIR}/{name}"), None);
        }
    }
    result
}

/// Delete what has been in the trash longer than Settings allows, at most
/// once an hour (see [`crate::notes::store::NoteStore::expired_trash`] for
/// what that takes). Uses the existing housekeeping pass, without an extra
/// wake-up.
pub(crate) fn expire(st: &mut AppState) {
    let days = st.settings.trash_retention_days;
    if days == 0 {
        if st.notes_ui.trash_check.take().is_some() {
            st.notes.forget_trash_check();
        }
        return;
    }
    // Never act on a limit still being set, while the user is looking at the
    // trash or about to change folders, or for a section that is turned off
    // (it keeps its data).
    let busy = st.show_settings || st.settings_dirty || st.notes_ui.show_trash || st.confirm.is_some()
        || st.welcome.is_some() || st.folder_dialog.is_some() || st.folder_request.is_some();
    if busy || !st.settings.notes_section {
        return;
    }
    if let Some((last, previous)) = st.notes_ui.trash_check {
        if days == previous && st.now >= last && st.now - last < chrono::Duration::hours(1) {
            return;
        }
    }
    // An hour that comes twice (summer time ends) is taken as the first.
    let Some(now) = st.now.and_local_timezone(chrono::Local).earliest() else { return };
    st.notes_ui.trash_check = Some((st.now, days));
    let result = st.notes.expired_trash(days, now).and_then(|items| {
        if items.is_empty() { Ok(0) } else { delete(st, &items) }
    });
    if let Err(e) = result {
        if !std::mem::replace(&mut st.notes_ui.trash_failed, true) {
            st.toast_err(format!("Could not automatically delete old items from the trash: {e}"));
        }
    }
}

pub(crate) fn show(ctx: &egui::Context, st: &mut AppState) {
    if !st.notes_ui.show_trash || st.confirm.is_some() {
        return;
    }
    let size = ctx.content_rect().size();
    let frame = egui::Frame::window(&ctx.global_style()).inner_margin(18);
    let modal = egui::Modal::new("notes_trash".into()).frame(frame).show(ctx, |ui| {
        let pal = theme::palette(ui, &st.settings);
        ui.set_width((size.x - 64.0).clamp(0.0, 620.0));
        let items = st.notes_ui.trash.get_or_insert_with(|| st.notes.trash_items());
        let n = items.len();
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
        let mut action = None;
        if items.is_empty() {
            ui.add_space(32.0);
            ui.vertical_centered(|ui| {
                ui.strong("Trash is empty");
                ui.label(RichText::new("Deleted notes and folders will appear here.").color(pal.muted));
            });
            ui.add_space(32.0);
        } else {
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                egui::ScrollArea::vertical()
                    .max_height((size.y - 164.0).clamp(52.0, 468.0))
                    .auto_shrink([false, true])
                    .show_rows(ui, 52.0, n, |ui, range| {
                        for i in range {
                            let (name, origin) = &items[i];
                            action = row(ui, name, origin, st.now, st.settings.trash_retention_days, &pal).or(action.take());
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
                    if ui.button(RichText::new("Empty trash…").color(pal.danger)).clicked() {
                        action = Some(Action::EmptyTrash(None));
                    }
                });
            }
        });
        if let Some(action) = action {
            apply(ui, st, action);
            ctx.request_repaint();
        }
    });
    if modal.should_close() {
        st.notes_ui.show_trash = false;
    }
}

fn row(ui: &mut egui::Ui, name: &str, origin: &str, now: NaiveDateTime, days: u32, pal: &Palette) -> Option<Action> {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::hover());
    let p = ui.painter();
    if response.contains_pointer() {
        p.rect_filled(rect, theme::radius(), pal.card_hover);
    }
    let y = rect.center().y;
    let icon = Format::of(origin).map_or(Icon::Folder, |doc| document_icon(Some(doc)));
    icons::paint(p, pos2(rect.left() + 16.0, y), icon, pal.muted);
    let erase = Rect::from_center_size(pos2(rect.right() - 20.0, y), vec2(28.0, 26.0));
    let button = Rect::from_center_size(pos2(erase.left() - 42.0, y), vec2(72.0, 26.0));
    let x = rect.left() + 34.0;
    let width = button.left() - 12.0 - x;
    let parent = parent_rel(origin);
    let place = if parent.is_empty() { "Top level" } else { parent };
    let deleted = trash_deleted_at(name);
    let when = deleted.map_or_else(|| "Date unknown".into(), |t| ago_naive(t, now));
    let location = if width > 260.0 {
        p.text(pos2(button.left() - 22.0, y), egui::Align2::RIGHT_CENTER, when, FontId::proportional(13.0), pal.muted);
        place.to_owned()
    } else {
        format!("{when}  ·  {place}")
    };
    let text_width = if width > 260.0 { width - 112.0 } else { width };
    paint_truncated(p, pos2(x, y - 9.0), display_name(origin), FontId::proportional(15.0), ui.visuals().text_color(), text_width);
    paint_truncated(p, pos2(x, y + 10.0), &location, FontId::proportional(12.5), pal.muted, text_width);
    response.on_hover_ui(|ui| {
        ui.label(origin);
        if let Some(t) = deleted {
            ui.label(format!("Deleted {} at {}", t.format("%b %-d, %Y"), crate::widgets::friendly_time(t.time())));
            // "At least": the limit runs from any later change to the item.
            if let Some(end) = t.checked_add_days(chrono::Days::new(days.into())).filter(|end| days > 0 && *end > now) {
                ui.label(format!("Kept until at least {}", end.format("%b %-d, %Y")));
            }
        }
    });
    if ui.place(button, egui::Button::new("Restore")).on_hover_text(format!("Restore to {origin}")).clicked() {
        return Some(Action::Restore(name.to_owned()));
    }
    let erase = ui.place(erase, |ui: &mut egui::Ui| icons::button(ui, Icon::Trash, false, "Delete permanently\u{2026}"));
    erase.clicked().then(|| Action::EmptyTrash(Some(name.to_owned())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Storage;
    use std::fs;

    #[test]
    fn automatic_deletion_waits_for_the_user_and_forgets_names() {
        let root = std::env::temp_dir().join(format!("magnetite-trash-expiry-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        let draft = st.notes.create_note("", "Draft", Format::Markdown, "x").unwrap();
        let folder = st.notes.create_dir("", "Notebook").unwrap();
        st.notes.create_note(&folder, "Child", Format::Markdown, "x").unwrap();
        let draft = st.notes.trash(&draft).unwrap();
        let folder = st.notes.trash(&folder).unwrap();
        st.store.auto_note_names.insert(draft.clone(), crate::model::AutoName::new("Draft", None));
        st.store.note_aliases.insert("First".into(), format!("{folder}/Child.md"));
        let (hour, start) = (chrono::Duration::hours(1), crate::model::now() + chrono::Duration::days(8));
        let left = |st: &AppState| st.notes.trash_items().len();

        // Never, by default.
        for n in 0..3 {
            st.now = start + hour * n;
            expire(&mut st);
        }
        assert!(st.notes_ui.trash_check.is_none() && left(&st) == 2);

        // Not while anything about it is being decided, nor for a section
        // that is off.
        st.settings.trash_retention_days = 7;
        let busy: [fn(&mut AppState, bool); 5] = [
            |st, on| st.show_settings = on,
            |st, on| st.settings_dirty = on,
            |st, on| st.notes_ui.show_trash = on,
            |st, on| st.settings.notes_section = !on,
            |st, on| if on { ask_delete(st, None) } else { st.confirm = None },
        ];
        for (i, set) in busy.iter().enumerate() {
            set(&mut st, true);
            expire(&mut st);
            assert!(st.notes_ui.trash_check.is_none(), "{i}");
            set(&mut st, false);
        }

        st.now = start;
        st.settings_dirty = true;
        assert!(st.save_all());
        assert_eq!(st.storage.load_settings().0.trash_retention_days, 7);
        expire(&mut st);
        assert_eq!(left(&st), 2, "the first look only takes note of them");
        // Turned off and on again, it starts over.
        st.settings.trash_retention_days = 0;
        expire(&mut st);
        st.settings.trash_retention_days = 7;
        st.now += hour;
        expire(&mut st);
        assert_eq!(left(&st), 2);
        st.now += hour / 2;
        expire(&mut st);
        assert_eq!(left(&st), 2, "looks are an hour apart");
        // The second look can be in another run of the app.
        st.notes_ui.trash_check = None;
        st.now += hour / 2;
        st.notes_ui.trash = Some(st.notes.trash_items());
        expire(&mut st);
        assert_eq!(left(&st), 0);
        assert!(st.notes_ui.trash.is_none() && st.toasts.is_empty());
        assert!(st.store.auto_note_names.is_empty() && st.store.note_aliases.is_empty());
        assert_eq!(fs::read_dir(st.notes.root.join(TRASH_DIR)).unwrap().count(), 1, "only the check's own note is left");
        fs::remove_dir_all(root).unwrap();
    }
}
