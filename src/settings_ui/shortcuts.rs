//! The Shortcuts page: find an action, change, add or remove its keys,
//! restore its default, and see where two actions compete for the same keys.
//!
//! Clicking a shortcut (or +) starts recording: [`capture`] then takes the
//! next key press before the window's own shortcuts can act on it.

use eframe::egui::{self, Event, Key, Modifiers, RichText, Ui};

use super::controls::{divider, group_title, reset_arrow, rows_card};
use super::SettingsTab;
use crate::icons::{self, Icon};
use crate::model::Settings;
use crate::shortcuts::{self, Action, Chord, Keymap, Recording, Scope, MAC};
use crate::state::AppState;
use crate::theme;

pub(super) const QUERY_ID: &str = "tempo.settings.shortcut_query";
pub(super) const ONLY_CONFLICTS_ID: &str = "tempo.settings.shortcut_conflicts";

/// Take the key press that a shortcut is being recorded from. Runs before
/// the window handles its shortcuts, so ⌘, or F1 can become a shortcut
/// instead of closing Settings or opening help.
pub fn capture(ctx: &egui::Context, st: &mut AppState) {
    if st.recording_shortcut.is_none() {
        return;
    }
    if !st.show_settings || st.settings_tab != SettingsTab::Shortcuts {
        st.recording_shortcut = None;
        return;
    }
    enum Typed {
        Cancel,
        Keys(Chord),
        Unusable,
        Clipboard,
    }
    let mut typed = None;
    ctx.input_mut(|input| {
        input.events.retain(|event| match event {
            // Repeats count: egui marks a press as one when it missed the release.
            Event::Key { key, pressed, modifiers, .. } => {
                if *pressed && typed.is_none() && !shortcuts::is_modifier(*key) {
                    typed = Some(match Chord::from_event(*key, *modifiers) {
                        _ if *key == Key::Escape => Typed::Cancel,
                        Some(chord) => Typed::Keys(chord),
                        None => Typed::Unusable,
                    });
                }
                false
            }
            // egui reports ⌘X/⌘C/⌘V as clipboard events, not keys.
            Event::Copy | Event::Cut | Event::Paste(_) => {
                typed.get_or_insert(Typed::Clipboard);
                false
            }
            Event::Text(_) | Event::Ime(_) => false,
            _ => true,
        });
    });
    let (Some(typed), Some(rec)) = (typed, st.recording_shortcut.as_mut()) else { return };
    ctx.request_repaint();
    match typed {
        Typed::Cancel => st.recording_shortcut = None,
        Typed::Unusable => rec.message = Some("That key can't be part of a shortcut.".into()),
        Typed::Clipboard => {
            let keys = if MAC { "\u{2318}X, \u{2318}C and \u{2318}V" } else { "Ctrl+X, Ctrl+C and Ctrl+V" };
            rec.message = Some(format!("{keys} cut, copy and paste."));
        }
        Typed::Keys(chord) => match shortcuts::record(&mut st.settings.shortcuts, &st.keymap, rec, chord) {
            Ok(()) => {
                st.recording_shortcut = None;
                st.settings_dirty = true;
                st.sync_keymap();
            }
            Err(message) => rec.message = Some(message),
        },
    }
}

/// The page. `keymap` is the shortcuts in effect (built from `s` as it was
/// when the frame began); changes go to `s.shortcuts`.
pub(super) fn page(ui: &mut Ui, s: &mut Settings, keymap: &Keymap, recording: &mut Option<Recording>) {
    let pal = theme::palette(ui, s);
    let query_id = egui::Id::new(QUERY_ID);
    let conflicts_id = egui::Id::new(ONLY_CONFLICTS_ID);
    let mut query = ui.data(|d| d.get_temp::<String>(query_id)).unwrap_or_default();
    let mut only_conflicts = ui.data(|d| d.get_temp::<bool>(conflicts_id)).unwrap_or(false);

    ui.add_space(8.0);
    // Leave room for the button as the current font measures it: a row wider
    // than the window would widen the window, and the field with it, every frame.
    // When even the narrowest field doesn't fit, the button wraps instead.
    let restore_label = "Restore all defaults";
    let button_w = egui::WidgetText::from(restore_label)
        .into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Button)
        .size()
        .x
        + 2.0 * ui.spacing().button_padding.x;
    ui.horizontal_wrapped(|ui| {
        let room = ui.available_width() - button_w - ui.spacing().item_spacing.x;
        let width = room.clamp(140.0, 320.0).min(ui.available_width());
        crate::widgets::search_field(ui, &mut query, "Find an action or keys", width)
            .on_hover_text("Search by name, by where it works, or by keys such as Cmd+K");
        let restore = ui.add_enabled(!s.shortcuts.is_empty(), egui::Button::new(restore_label));
        if restore.on_disabled_hover_text("Every shortcut has its default").clicked() {
            s.shortcuts.clear();
            *recording = None;
        }
    });
    let modified = if MAC { "\u{2318}, Ctrl or Option" } else { "Ctrl or Alt" };
    let help = format!("Click a shortcut to change it, or + to add another. Keys without {modified} work when no text field has focus.");
    ui.add(egui::Label::new(RichText::new(help).small().color(pal.muted)).wrap());

    let conflicted = keymap.conflicted();
    if conflicted.is_empty() {
        only_conflicts = false;
    } else {
        ui.horizontal_wrapped(|ui| {
            let n = conflicted.len();
            ui.label(RichText::new(format!("{n} shortcuts compete with another in the same place.")).color(pal.warn));
            ui.checkbox(&mut only_conflicts, "Show only these");
        });
    }

    let found = keymap.search(&query);
    let mut shown = 0;
    for scope in Scope::ALL {
        let actions: Vec<Action> = found
            .iter()
            .copied()
            .filter(|a| a.scope() == scope && (!only_conflicts || conflicted.contains(a)))
            .collect();
        if actions.is_empty() {
            continue;
        }
        shown += actions.len();
        group_title(ui, scope.label(), Some(scope.description()));
        rows_card(ui, |ui| {
            for action in actions {
                divider(ui);
                ui.add_space(6.0);
                action_row(ui, s, keymap, recording, action, &pal);
                ui.add_space(6.0);
            }
        });
    }
    if !only_conflicts {
        shown += fixed_keys(ui, s, &query, &pal);
    }
    if shown == 0 {
        ui.add_space(12.0);
        ui.label(RichText::new(format!("No shortcuts match \u{201c}{}\u{201d}.", query.trim())).color(pal.muted));
    }
    ui.data_mut(|d| {
        d.insert_temp(query_id, query);
        d.insert_temp(conflicts_id, only_conflicts);
    });
}

/// Keys that work but can't be changed, as many as match `query` (by what
/// they do, their keys or where they work). Returns how many it showed.
fn fixed_keys(ui: &mut Ui, s: &Settings, query: &str, pal: &theme::Palette) -> usize {
    // What the keys do, the keys, and where they work (as the scopes name it).
    let mut keys: Vec<(&str, &str, &str)> = vec![("Close, cancel or deselect", "Esc", Scope::Anywhere.label())];
    let paste = Chord::from_event(Key::V, Modifiers::COMMAND | Modifiers::SHIFT).map(|c| c.label()).unwrap_or_default();
    if s.notes_section {
        keys.push(("Indent or outdent a list item", "Tab, Shift+Tab", Scope::Editor.label()));
        // The other of the two ways to paste.
        let label = if s.editor_paste_plain { "Paste with formatting" } else { "Paste without formatting" };
        keys.push((label, &paste, Scope::Editor.label()));
    }
    let calendar = Scope::Calendar.label();
    if s.calendar_section {
        keys.extend([
            ("New event on the selected day", "Enter", calendar),
            ("Day, Week or Month view", "D, W, M", calendar),
            ("Previous or next period", "PgUp, PgDn", calendar),
            ("Go to today", "T or Home", calendar),
            ("Move the selected day", "Arrow keys", calendar),
        ]);
    }
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    keys.retain(|(label, keys, place)| {
        let all = format!("{label} {keys} {place} fixed").to_lowercase();
        words.iter().all(|w| all.contains(w.as_str()))
    });
    if keys.is_empty() {
        return 0;
    }
    group_title(ui, "Fixed keys", Some("Built in, so they can't be changed. A shortcut you give the same key wins where both work."));
    rows_card(ui, |ui| {
        for (label, chord, place) in &keys {
            divider(ui);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.set_min_height(26.0);
                let label_w = (ui.available_width() * 0.42).clamp(120.0, 260.0);
                ui.allocate_ui_with_layout(egui::vec2(label_w, 26.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_min_size(egui::vec2(label_w, 26.0));
                    ui.add(egui::Label::new(*label).truncate());
                });
                ui.label(RichText::new(*chord).monospace().color(pal.muted));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(*place).small().color(pal.muted));
                });
            });
            ui.add_space(6.0);
        }
    });
    if keys.iter().any(|(_, _, place)| *place == calendar) {
        super::controls::notice(ui, "Calendar keys work in the Calendar section and in the Tasks calendar view. There, Enter adds a task and D does nothing.");
    }
    keys.len()
}

fn action_row(ui: &mut Ui, s: &mut Settings, keymap: &Keymap, recording: &mut Option<Recording>, action: Action, pal: &theme::Palette) {
    let keys = keymap.keys(action);
    let here = recording.as_ref().filter(|r| r.action == action).cloned();
    let muted = pal.muted;
    let label_w = (ui.available_width() * 0.42).clamp(120.0, 260.0);
    ui.push_id(action.id(), |ui| {
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(egui::vec2(label_w, 26.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_min_size(egui::vec2(label_w, 26.0));
                ui.add(egui::Label::new(action.label()).truncate());
                let starting = keymap.starting_keys(action);
                if reset_arrow(ui, action.label(), keys != starting) {
                    shortcuts::set_keys(&mut s.shortcuts, action, &starting);
                    *recording = None;
                }
            });
            ui.vertical(|ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let typing_here = |i: Option<usize>| here.as_ref().is_some_and(|r| r.replace == i);
                    for (i, chord) in keys.iter().enumerate() {
                        let label = chord.label();
                        let text = if typing_here(Some(i)) { "Press keys\u{2026}".to_owned() } else { label.clone() };
                        let chip = ui.add(egui::Button::new(RichText::new(text).monospace()).selected(typing_here(Some(i))));
                        if chip.on_hover_text(format!("Change {label}")).clicked() {
                            *recording = Some(Recording { action, replace: Some(i), message: None });
                        }
                        if icons::small_button(ui, Icon::Close, muted, &format!("Remove {label}")).clicked() {
                            let mut rest = keys.to_vec();
                            rest.remove(i);
                            shortcuts::set_keys(&mut s.shortcuts, action, &rest);
                            *recording = None;
                        }
                        ui.add_space(4.0);
                    }
                    if typing_here(None) {
                        ui.add(egui::Button::new("Press keys\u{2026}").selected(true));
                    } else {
                        if keys.is_empty() {
                            ui.label(RichText::new("None").color(muted));
                        }
                        let tip = if keys.is_empty() { "Add a shortcut" } else { "Add another shortcut" };
                        if icons::small_button(ui, Icon::Plus, muted, tip).clicked() {
                            *recording = Some(Recording { action, replace: None, message: None });
                        }
                    }
                    if here.is_some() && ui.small_button("Cancel").clicked() {
                        *recording = None;
                    }
                });
                if let Some(rec) = &here {
                    match &rec.message {
                        Some(message) => note(ui, message, pal.warn),
                        None => note(ui, "Press the new shortcut, or Esc to cancel.", muted),
                    }
                }
                for (chord, other) in keymap.conflicts(action) {
                    ui.horizontal_wrapped(|ui| {
                        let text = format!("{} is also used by {}.", chord.label(), other.label());
                        note(ui, &text, pal.warn);
                        if ui.small_button(format!("Remove from {}", other.label())).clicked() {
                            let rest: Vec<Chord> = keymap.keys(other).iter().copied().filter(|k| *k != chord).collect();
                            shortcuts::set_keys(&mut s.shortcuts, other, &rest);
                            if recording.as_ref().is_some_and(|r| r.action == other) {
                                *recording = None;
                            }
                        }
                    });
                }
                for (chord, other) in keymap.overlaps(action) {
                    note(ui, &shortcuts::overlap_note(action, chord, other), muted);
                }
            });
        });
    });
}

fn note(ui: &mut Ui, text: &str, color: egui::Color32) {
    ui.add(egui::Label::new(RichText::new(text).small().color(color)).wrap());
}
