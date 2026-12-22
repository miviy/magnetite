//! Trash stays separate from the notebook tree and the open editor.

use super::{ago_naive, apply, display_name, document_icon, paint_truncated, relocate_auto_names, Action};
use crate::icons::{self, Icon};
use crate::notes::format::Format;
use crate::notes::store::{parent_rel, trash_deleted_at, TRASH_DIR};
use crate::state::AppState;
use crate::theme::{self, Palette};
use chrono::NaiveDateTime;
use eframe::egui::{self, pos2, vec2, Align, FontId, Layout, Rect, RichText, Sense};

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

/// Use the existing housekeeping pass, without an extra wake-up. Never
/// act on a value being dragged in Settings or interrupt a restore.
pub(crate) fn expire(st: &mut AppState) {
    let days = st.settings.trash_retention_days;
    if days == 0 {
        st.notes_ui.trash_check = None;
        return;
    }
    if st.show_settings || st.settings_dirty || st.notes_ui.show_trash || st.confirm.is_some() {
        return;
    }
    if let Some((last, previous)) = st.notes_ui.trash_check {
        if days == previous && st.now >= last && st.now - last < chrono::Duration::hours(1) {
            return;
        }
    }
    st.notes_ui.trash_check = Some((st.now, days));
    let Some(cutoff) = st.now.checked_sub_days(chrono::Days::new(days.into())) else { return };
    let result = st.notes.expired_trash(cutoff).and_then(|items| {
        if items.is_empty() { Ok(0) } else { delete(st, &items) }
    });
    if let Err(e) = result {
        st.toast_err(format!("Could not automatically delete expired items from Trash: {e}"));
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
            ui.label(RichText::new(if n == 1 { "1 item".into() } else { format!("{n} items") }).color(pal.muted));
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
                            if row(ui, name, origin, st.now, &pal) {
                                action = Some(Action::Restore(name.clone()));
                            }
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
                        action = Some(Action::EmptyTrash);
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

fn row(ui: &mut egui::Ui, name: &str, origin: &str, now: NaiveDateTime, pal: &Palette) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::hover());
    let p = ui.painter();
    if response.hovered() {
        p.rect_filled(rect, theme::radius(), pal.card_hover);
    }
    let y = rect.center().y;
    let icon = Format::of(origin).map_or(Icon::Folder, |doc| document_icon(Some(doc)));
    icons::paint(p, pos2(rect.left() + 16.0, y), icon, pal.muted);
    let button = Rect::from_center_size(pos2(rect.right() - 48.0, y), vec2(72.0, 26.0));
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
            ui.label(format!("Deleted {}", t.format("%b %-d, %Y at %H:%M")));
        }
    });
    ui.place(button, egui::Button::new("Restore")).on_hover_text(format!("Restore to {origin}")).clicked()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Storage;
    use std::fs;

    #[test]
    fn expiry_uses_time_in_trash_and_only_removes_recognised_items() {
        let root = std::env::temp_dir().join(format!("magnetite-trash-expiry-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut st = AppState::new(Storage::new(root.clone()));
        let trash = st.notes.root.join(TRASH_DIR);
        fs::create_dir_all(&trash).unwrap();
        let old = "20260101-090000-2 Draft.md";
        let folder = "20251230-100000 Notebook";
        let recent = "20260101-090001 New.txt";
        let unknown = "20240101-010101bad Unrecognised.md";
        let orphan = "20240101-010101 Orphan.assets";
        for name in [old, folder, recent, unknown] {
            fs::write(trash.join(format!(".{name}.origin")), "Draft.md").unwrap();
        }
        for name in [old, recent, unknown] {
            fs::write(trash.join(name), "contents").unwrap();
        }
        for name in [orphan, folder] {
            fs::create_dir(trash.join(name)).unwrap();
            fs::write(trash.join(name).join("Child.md"), "contents").unwrap();
        }
        let key = format!("{TRASH_DIR}/{old}");
        st.store.auto_note_names.insert(key.clone(), crate::model::AutoName::new("Draft", None));
        st.store.note_aliases.insert("First".into(), format!("{TRASH_DIR}/{folder}/Child.md"));
        st.notes_ui.trash = Some(st.notes.trash_items());
        st.now = trash_deleted_at(old).unwrap() + chrono::Duration::days(7);
        expire(&mut st);
        assert!(st.notes_ui.trash_check.is_none());
        assert!(trash.join(old).exists());

        st.settings.trash_retention_days = 7;
        st.show_settings = true;
        expire(&mut st);
        st.show_settings = false;
        st.settings_dirty = true;
        expire(&mut st);
        assert!(trash.join(old).exists());
        assert!(st.save_all());
        assert_eq!(st.storage.load_settings().0.trash_retention_days, 7);
        expire(&mut st);
        assert!(st.notes_ui.trash.is_none());
        assert!(!st.store.auto_note_names.contains_key(&key));
        assert!(st.store.note_aliases.is_empty());
        for name in [old, folder] {
            assert!(!trash.join(name).exists());
            assert!(!trash.join(format!(".{name}.origin")).exists());
        }
        for name in [recent, unknown, orphan] {
            assert!(trash.join(name).exists());
        }

        st.now += chrono::Duration::minutes(1);
        expire(&mut st);
        assert!(trash.join(recent).exists(), "checks are throttled");
        st.now += chrono::Duration::hours(1);
        expire(&mut st);
        assert!(!trash.join(recent).exists());
        fs::remove_dir_all(root).unwrap();
    }
}
