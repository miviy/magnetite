//! Settings > Data & storage > File names: the style of the names that files
//! get (`notes::names`), with what it would make of the notes there are.
//!
//! A style picked here is only a draft until the person says what it is for:
//! new notes, or everything (`notes::restyle`).

use eframe::egui::{self, RichText, Ui};

use super::controls;
use crate::model::Settings;
use crate::notes::names::{FileNames, Letters, Spaces};
use crate::notes::restyle;
use crate::notes::store::NoteStore;

/// Names shown before and after.
const SHOWN: usize = 6;

/// What the group keeps between frames.
#[derive(Debug, Default)]
pub struct State {
    /// The style picked, while it isn't used yet.
    draft: Option<FileNames>,
    /// "Custom" was picked, whatever the choices under it come to.
    custom: bool,
    no_backup: bool,
    preview: Option<Preview>,
}

/// What a style would rename, kept while nothing it depends on changes.
#[derive(Debug)]
struct Preview {
    style: FileNames,
    names: u64,
    scan: Option<std::time::Instant>,
    count: usize,
    some: Vec<(String, String)>,
    error: Option<String>,
}

/// The names and titles of everything, in short.
fn names_of(notes: &NoteStore) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    for e in &notes.entries {
        (&e.rel, &e.name).hash(&mut hash);
    }
    hash.finish()
}

impl State {
    fn preview(&mut self, notes: &NoteStore, style: FileNames) -> &Preview {
        let fresh = |p: &Preview| p.style == style && p.scan == notes.last_scan;
        if !self.preview.as_ref().is_some_and(fresh) {
            let names = names_of(notes);
            // The tree is read again every few seconds, and is mostly the same.
            self.preview = match self.preview.take().filter(|p| p.style == style && p.names == names) {
                Some(p) => Some(Preview { scan: notes.last_scan, ..p }),
                None => {
                    let (found, error) = match restyle::preview(notes, &style, SHOWN) {
                        Ok(found) => (found, None),
                        Err(e) => (Default::default(), Some(format!("Couldn't look through your notes: {e}"))),
                    };
                    Some(Preview { style, names, scan: notes.last_scan, count: found.0, some: found.1, error })
                }
            };
        }
        self.preview.get_or_insert_with(|| Preview { style, names: 0, scan: None, count: 0, some: Vec::new(), error: None })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Preset(Letters, Spaces),
    Custom,
}

const STYLES: [(Style, &str, &str); 5] = [
    (Style::Preset(Letters::AsTyped, Spaces::Space), "As typed", "Week 1 Intro.md"),
    (Style::Preset(Letters::Lowercase, Spaces::Underscore), "week_1_intro", "Lowercase, with _ between words"),
    (Style::Preset(Letters::Lowercase, Spaces::Hyphen), "week-1-intro", "Lowercase, with - between words"),
    (Style::Preset(Letters::AsTyped, Spaces::Underscore), "Week_1_Intro", "Capitals as typed, with _ between words"),
    (Style::Custom, "Custom", "Choose the letters and what is between words"),
];

/// Draw the group. Returns everything to be renamed, if that was asked for.
pub(super) fn group(ui: &mut Ui, state: &mut State, notes: &NoteStore, s: &mut Settings) -> Option<restyle::Request> {
    let saved = s.file_names;
    let mut draft = state.draft.unwrap_or(saved);
    let mut request = None;
    let about = "Magnetite always shows the titles you type. This is what their files are called in your Magnetite folder, and in other apps.";
    controls::group_about(ui, "File names", Some(about), |ui| {
        let preset = |f: &FileNames| if FileNames::STYLES.contains(&(f.letters, f.spaces)) { Style::Preset(f.letters, f.spaces) } else { Style::Custom };
        let was = if state.custom { Style::Custom } else { preset(&draft) };
        let mut style = was;
        let help = "As typed changes only what a file name can't hold. The other choices format the names automatically.";
        controls::row(ui, "Name files", Some(help), &mut style, STYLES[0].0, |ui, v| controls::menu(ui, v, &STYLES));
        if style != was {
            state.custom = style == Style::Custom;
            if let Style::Preset(letters, spaces) = style {
                (draft.letters, draft.spaces) = (letters, spaces);
            }
        }
        if style == Style::Custom {
            controls::row(ui, "Letters", None, &mut draft.letters, Letters::AsTyped, |ui, v| {
                controls::menu(ui, v, &[(Letters::AsTyped, "As typed", ""), (Letters::Lowercase, "Lowercase", "")])
            });
            controls::row(ui, "Between words", None, &mut draft.spaces, Spaces::Space, |ui, v| {
                controls::menu(ui, v, &[(Spaces::Space, "Space", ""), (Spaces::Underscore, "Underscore ( _ )", ""), (Spaces::Hyphen, "Hyphen ( - )", "")])
            });
        }
        if !draft.as_typed() {
            controls::switch_row(ui, "Format note names", Some("Code and data files keep their names, as other files may use them"), &mut draft.notes, true);
            controls::switch_row(ui, "Format folder names", Some("Notebooks and the folders in them"), &mut draft.folders, true);
        }
    });
    let changed = draft != saved;
    state.draft = changed.then_some(draft);
    // Named as typed with no title kept apart, there is nothing to look for.
    if !changed && draft.as_typed() && notes.titles.is_empty() {
        return None;
    }
    let mut backup = !state.no_backup;
    let preview = state.preview(notes, draft);
    let count = preview.count;
    if !changed && count == 0 && preview.error.is_none() {
        return None;
    }
    ui.add_space(6.0);
    let mut cancel = false;
    controls::card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        let items = |n: usize| if n == 1 { "1 note or folder".to_owned() } else { format!("{n} notes and folders") };
        let text = match (count, changed) {
            _ if preview.error.is_some() => preview.error.clone().unwrap_or_default(),
            (0, _) => "Everything you have is named this way already.".to_owned(),
            (n, true) => format!("With this choice, {} would get another file name:", items(n)),
            (n, false) => format!("{} still {} another file name:", items(n), if n == 1 { "has" } else { "have" }),
        };
        ui.add(egui::Label::new(text).wrap());
        let weak = ui.visuals().weak_text_color();
        for (old, new) in &preview.some {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.spacing_mut().interact_size.y = 0.0;
                ui.label(RichText::new(old).monospace().size(12.0).color(weak));
                ui.label(RichText::new("\u{2192}").size(12.0).color(weak)); // →
                ui.label(RichText::new(new).monospace().size(12.0));
            });
        }
        if count > preview.some.len() {
            ui.label(RichText::new(format!("and {} more", count - preview.some.len())).size(12.0).color(weak));
        }
        if count > 0 {
            controls::muted(ui, "Rename everything also updates the links between your notes. They keep showing the titles, and work in other apps such as Obsidian.");
            ui.checkbox(&mut backup, "Back up everything first").on_hover_text("A full copy of your Magnetite folder, listed in Settings > Updates");
        }
        ui.horizontal_wrapped(|ui| {
            if count > 0 && controls::primary_button(ui, "Rename everything").clicked() {
                request = Some(restyle::Request { to: draft, backup });
            }
            if changed {
                let only_new = if count > 0 { controls::button(ui, "Only new notes") } else { controls::primary_button(ui, "Use for new notes") };
                if only_new.on_hover_text("Files you have keep their names until you rename them").clicked() {
                    s.file_names = draft;
                    cancel = true;
                }
                cancel |= controls::button(ui, "Cancel").clicked();
            }
        });
    });
    state.no_backup = !backup;
    if cancel || request.is_some() {
        *state = State::default();
    }
    request
}
