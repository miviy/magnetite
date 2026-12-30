//! Settings > Command bar.

use eframe::egui::{self, Ui};

use super::controls::{action_row, apply_edit, button, card, choice, group, group_title, menu, muted, order_list, row, row_note, row_warning, switch_row, target, Jump};
use super::SettingsTab;
use crate::customize::{LayoutItem, SidebarLayout};
use crate::icons::{self, Icon};
use crate::model::Settings;
use crate::palette::config::{clean_alias, Fallback, HomePart, Size, Source, MAX_ALIASES, MAX_ALIAS_TEXT};
use crate::palette::favourite_name;
use crate::palette::usage::Usage;
use crate::state::AppState;
use crate::textbox::TextBox;

/// The alias being typed (temp memory): the word, and what it types.
type Draft = (String, String);

pub(super) fn page(ui: &mut Ui, st: &mut AppState, s: &mut Settings, d: &Settings, jump: &mut Jump) {
    let (tasks, events, notes) = (s.tasks_section, s.calendar_section, s.notes_section);
    let (b, d) = (&mut s.command_bar, &d.command_bar);
    layout(ui, "Search in", "Turn off what you never look for. With a fixed order, results come in this one.", &mut b.sources, Source::icon);
    group(ui, "Results", |ui| {
        let help = "Best match first puts whatever fits your words best at the top.";
        row(ui, "Order of results", Some(help), &mut b.fixed_order, d.fixed_order, |ui, v| {
            menu(ui, v, &[(false, "Best match first", "The likeliest result is always the first one"), (true, "As listed above", "Each kind of result keeps its place")])
        });
        switch_row(ui, "Forgive typos", Some("\u{201c}Calender\u{201d} still finds Calendar when little else matches."), &mut b.typos, d.typos);
        let help = "What you open often and lately comes up sooner. Only which things and how often is kept, on this computer. What you type is never kept.";
        switch_row(ui, "Learn what you use", Some(help), &mut b.learn, d.learn);
        let clear = action_row(ui, "Clear what it learned", Some("Results go back to the order they start with."), |ui| button(ui, "Clear"));
        if clear.clicked() {
            match st.storage.save_bar_usage(&Usage::default()) {
                Ok(()) => st.toast_ok("The command bar starts fresh"),
                Err(e) => st.toast_err(format!("Could not clear it: {e}")),
            }
        }
    });
    group(ui, "What you type", |ui| {
        let help = "Sums, percentages, units and dates, like \u{201c}15% of 240\u{201d} or \u{201c}5 miles in km\u{201d}. Worked out here, without the internet.";
        switch_row(ui, "Quick answers", Some(help), &mut b.answers, d.answers);
        let help = "Requests like \u{201c}remind me to call the bank friday\u{201d}, \u{201c}tasks due this week\u{201d} or \u{201c}turn off spelling\u{201d}. Read on this computer, with no AI.";
        switch_row(ui, "Plain language", Some(help), &mut b.plain, d.plain);
        let help = "The last rows offer to make this out of what you typed.";
        row(ui, "Text nothing matches", Some(help), &mut b.fallback, d.fallback.clone(), |ui, id| {
            let mut v = Fallback::from_id(id);
            let response = choice(ui, &mut v, &Fallback::ALL, Fallback::label);
            if Fallback::from_id(id) != v {
                v.id().clone_into(id);
            }
            response
        });
    });
    group(ui, "Creating", |ui| {
        let help = "New tasks and events open when you make them. Off, you stay where you are. New notes always open. Hold Ctrl or Command with Enter for the other way.";
        switch_row(ui, "Open what you create", Some(help), &mut b.open_created, d.open_created);
        let folders: Vec<&str> = st.notes.entries.iter().filter(|e| e.is_dir).map(|e| e.rel.as_str()).collect();
        let gone = !b.notebook.is_empty() && !folders.contains(&b.notebook.as_str());
        let help = "Where notes made from the bar go when you don\u{2019}t say, as in \u{201c}new note Plan in Work\u{201d}.";
        row(ui, "Notebook for new notes", Some(help), &mut b.notebook, d.notebook.clone(), |ui, v| {
            let name = |rel: &str| if rel.is_empty() { "The one that is open".to_owned() } else { crate::widgets::ellipsize(&st.notes.titles.folder_path(rel).replace('/', " / "), 28) };
            let mut response = super::controls::combo_box(ui, "bar_notebook").selected_text(name(v)).show_ui(ui, |ui| {
                // Every row is drawn even after a click (the menu keeps its height).
                for rel in std::iter::once("").chain(folders.iter().copied()) {
                    ui.selectable_value(v, rel.to_owned(), name(rel));
                }
            }).response;
            response = response.on_hover_text(if v.is_empty() { "New notes go beside the note you have open" } else { v.as_str() });
            response
        });
        if gone && notes {
            row_warning(ui, "That notebook isn\u{2019}t there any more, so new notes go beside the one that is open.");
        }
    });
    layout(ui, "Before you type", "What an empty command bar shows, from the top.", &mut b.home, HomePart::icon);
    group(ui, "When it opens", |ui| {
        switch_row(ui, "Keep the last search", Some("Your last search is still there, selected, so typing replaces it."), &mut b.keep_query, d.keep_query);
        row(ui, "Size", None, &mut b.size, d.size.clone(), |ui, id| {
            let mut v = Size::from_id(id);
            let response = choice(ui, &mut v, &Size::ALL, Size::label);
            if Size::from_id(id) != v {
                v.id().clone_into(id);
            }
            response
        });
        if !(tasks && events && notes) {
            row_note(ui, "Sections that are turned off are never searched.");
        }
    });
    jump.link(ui, "Change the keys that open the command bar", SettingsTab::Shortcuts, None);
    aliases(ui, s);
    favourites(ui, st, s);
}

/// An order to change, with what is off in it.
fn layout<T: LayoutItem>(ui: &mut Ui, title: &'static str, about: &str, layout: &mut SidebarLayout, icon: impl Fn(T) -> Icon) {
    group_title(ui, title, Some(about));
    card(ui, |ui| {
        let mut rows = layout.items::<T>();
        let paint = |ui: &Ui, c: egui::Pos2, item: T, color: egui::Color32| icons::paint(ui.painter(), c, icon(item), color);
        let len = rows.len();
        if let Some(edit) = order_list(ui, title, &rows, len, |item: T| item.label(), paint) {
            apply_edit(&mut rows, edit);
            *layout = SidebarLayout::from_items(&rows);
        }
        target(ui, title, ui.min_rect());
    });
}

fn aliases(ui: &mut Ui, s: &mut Settings) {
    let list = &mut s.command_bar.aliases;
    group_title(ui, "Aliases", Some("A short word that types something longer. With {} in it, the rest of what you type goes there."));
    card(ui, |ui| {
        let mut remove = None;
        for (word, text) in list.iter() {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(word).strong());
                ui.label(egui::RichText::new(crate::widgets::ellipsize(text, 60)).color(ui.visuals().weak_text_color())).on_hover_text(text);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if icons::button(ui, Icon::Close, false, &format!("Remove \u{201c}{word}\u{201d}")).clicked() {
                        remove = Some(word.clone());
                    }
                });
            });
        }
        if let Some(word) = remove {
            list.remove(&word);
        }
        if !list.is_empty() {
            ui.add_space(6.0);
        }
        let id = egui::Id::new("settings.bar.alias");
        let (mut word, mut text): Draft = ui.data(|d| d.get_temp(id)).unwrap_or_default();
        let mut add = false;
        let checked = clean_alias(&word);
        ui.horizontal(|ui| {
            ui.add(TextBox::new(egui::TextEdit::singleline(&mut word).desired_width(70.0).hint_text("hw")));
            let room = (ui.available_width() - 60.0).max(100.0);
            let field = ui.add(TextBox::new(egui::TextEdit::singleline(&mut text).desired_width(room).char_limit(MAX_ALIAS_TEXT).hint_text("new task {} #homework")));
            let ready = checked.is_ok() && !text.trim().is_empty() && (list.len() < MAX_ALIASES || checked.as_ref().is_ok_and(|w| list.contains_key(w)));
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            add = (ui.add_enabled_ui(ready, |ui| button(ui, "Add")).inner.clicked() || enter) && ready;
        });
        match &checked {
            Err(why) if !word.trim().is_empty() => muted(ui, why),
            Ok(w) if list.contains_key(w) => muted(ui, "This replaces the one above."),
            _ if list.len() >= MAX_ALIASES => muted(ui, "That is as many as it holds. Remove one first."),
            _ => {}
        }
        if let (true, Ok(w)) = (add, checked) {
            list.insert(w, text.trim().to_owned());
            (word, text) = Draft::default();
        }
        ui.data_mut(|d| d.insert_temp(id, (word, text)));
        target(ui, "Aliases", ui.min_rect());
    });
}

fn favourites(ui: &mut Ui, st: &AppState, s: &mut Settings) {
    let list = &mut s.command_bar.favourites;
    group_title(ui, "Favourites", Some("These show first when the command bar opens."));
    card(ui, |ui| {
        if list.is_empty() {
            muted(ui, "None yet. In the command bar, press Tab on anything and choose \u{201c}Add to favourites\u{201d}.");
        }
        let (mut remove, mut up) = (None, None);
        for (i, key) in list.iter().enumerate() {
            let (name, detail) = favourite_name(st, key).unwrap_or_else(|| ("No longer there".into(), key.clone()));
            ui.push_id(i, |ui| {
                ui.horizontal(|ui| {
                    ui.label(crate::widgets::ellipsize(&name, 50));
                    ui.label(egui::RichText::new(crate::widgets::ellipsize(&detail, 40)).color(ui.visuals().weak_text_color()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icons::button(ui, Icon::Close, false, &format!("Remove \u{201c}{name}\u{201d}")).clicked() {
                            remove = Some(i);
                        }
                        if i > 0 && icons::button(ui, Icon::ArrowUp, false, "Move up").clicked() {
                            up = Some(i);
                        }
                    });
                });
            });
        }
        if let Some(i) = remove {
            list.remove(i);
        } else if let Some(i) = up {
            list.swap(i - 1, i);
        }
        target(ui, "Favourites", ui.min_rect());
    });
}
