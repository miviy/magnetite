use eframe::egui::{self, Key, Modifiers, RichText};

use super::{consume, FindBar};
use crate::notes::markdown::{commands::Lines, List};

#[derive(Clone, Copy)]
pub(super) enum Action {
    Inline(&'static str),
    Lines(Lines),
    Link,
    Block(&'static str),
}

const NUMBER: Action = Action::Lines(Lines::List(List::Number));
const BULLET: Action = Action::Lines(Lines::List(List::Bullet));
const TASK: Action = Action::Lines(Lines::List(List::Task));

pub(super) fn shortcut(ui: &egui::Ui) -> Option<Action> {
    let cmd = Modifiers::COMMAND;
    let shift = cmd | Modifiers::SHIFT;
    let alt = cmd | Modifiers::ALT;
    // egui-winit translates Cmd/Ctrl+X to Cut even when Shift is down.
    // Preserve regular Cut and handle the formatting chord before TextEdit.
    if ui.input_mut(|input| {
        if !input.modifiers.matches_exact(shift) { return false; }
        if let Some(i) = input.events.iter().position(|e| matches!(e, egui::Event::Cut)) {
            input.events.remove(i);
            return true;
        }
        false
    }) {
        return Some(Action::Inline("~~"));
    }
    let bindings = [
        (shift, Key::X, Action::Inline("~~")),
        (shift, Key::H, Action::Inline("==")),
        (shift, Key::Num7, NUMBER),
        (shift, Key::Num8, BULLET),
        (shift, Key::Num9, TASK),
        (alt, Key::Num0, Action::Lines(Lines::Heading(0))),
        (alt, Key::Num1, Action::Lines(Lines::Heading(1))),
        (alt, Key::Num2, Action::Lines(Lines::Heading(2))),
        (alt, Key::Num3, Action::Lines(Lines::Heading(3))),
        (alt, Key::Num4, Action::Lines(Lines::Heading(4))),
        (alt, Key::Num5, Action::Lines(Lines::Heading(5))),
        (alt, Key::Num6, Action::Lines(Lines::Heading(6))),
        (cmd, Key::B, Action::Inline("**")),
        (cmd, Key::I, Action::Inline("*")),
        (cmd, Key::E, Action::Inline("`")),
        (cmd, Key::K, Action::Link),
    ];
    bindings
        .into_iter()
        .find_map(|(m, k, op)| consume(ui, m, k).then_some(op))
}

pub(super) fn show(ui: &mut egui::Ui, level: u8, find: &mut FindBar) -> Option<Action> {
    let mut action = None;
    let cmd = if ui.ctx().os() == egui::os::OperatingSystem::Mac {
        "⌘"
    } else {
        "Ctrl+"
    };
    let styles = [
        "Normal text",
        "Heading 1",
        "Heading 2",
        "Heading 3",
        "Heading 4",
        "Heading 5",
        "Heading 6",
    ];
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        egui::ComboBox::from_id_salt("paragraph_style")
            .selected_text(styles[usize::from(level.min(6))])
            .width(100.0)
            .show_ui(ui, |ui| {
                for (i, label) in styles.iter().enumerate() {
                    if ui.selectable_label(i == usize::from(level), *label).clicked() {
                        action = Some(Action::Lines(Lines::Heading(i as u8)));
                    }
                }
            }).response.on_hover_text("Paragraph style");
        for (label, hint, keys, op) in [
            (RichText::new("B").strong(), "Bold", "B", Action::Inline("**")),
            (RichText::new("I").italics(), "Italic", "I", Action::Inline("*")),
            (RichText::new("S").strikethrough(), "Strikethrough", "Shift+X", Action::Inline("~~")),
            (RichText::new("<>").monospace(), "Inline code", "E", Action::Inline("`")),
            (RichText::new("Mark"), "Highlight", "Shift+H", Action::Inline("==")),
            (RichText::new("Link"), "Insert link", "K", Action::Link),
        ] {
            if ui.button(label).on_hover_text(format!("{hint} ({cmd}{keys})")).clicked() { action = Some(op); }
        }
        ui.menu_button("List", |ui| {
            for (label, op) in [("Bulleted list", BULLET), ("Numbered list", NUMBER), ("Checklist", TASK),
                ("Quote", Action::Lines(Lines::List(List::Quote))),
                ("Indent list", Action::Lines(Lines::Indent)), ("Outdent list", Action::Lines(Lines::Outdent))] {
                if ui.button(label).clicked() { action=Some(op); ui.close(); }
            }
        }).response.on_hover_text("List and quote formatting");
        ui.menu_button("Insert", |ui| {
            for (label, block) in [
                ("Code block", "```\ncode\n```"),
                ("Table", "| Column 1 | Column 2 | Column 3 |\n| --- | --- | --- |\n|  |  |  |\n|  |  |  |"),
                ("Horizontal rule", "---"),
            ] {
                if ui.button(label).clicked() { action = Some(Action::Block(block)); ui.close(); }
            }
        }).response.on_hover_text("Insert a Markdown block");
        if ui.selectable_label(find.open, "Find").on_hover_text(format!("Find and replace ({cmd}F)")).clicked() {
            if find.open { find.open = false; } else { find.start(); }
        }
    });
    action
}
