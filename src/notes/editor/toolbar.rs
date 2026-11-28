use eframe::egui::{self, Key, Modifiers, RichText};

use super::consume;
use crate::icons::{self, Icon};
use crate::notes::markdown::{commands::Lines, List};

#[derive(Clone, Copy)]
pub(super) enum Action {
    Inline(&'static str),
    Lines(Lines),
    Link,
    Block(&'static str),
    /// Today's date at the caret.
    Date,
}

const NUMBER: Action = Action::Lines(Lines::List(List::Number));
const BULLET: Action = Action::Lines(Lines::List(List::Bullet));
const TASK: Action = Action::Lines(Lines::List(List::Task));
const QUOTE: Action = Action::Lines(Lines::List(List::Quote));

const CODE_BLOCK: &str = "```\ncode\n```";
const TABLE: &str = "| Column 1 | Column 2 | Column 3 |\n| --- | --- | --- |\n|  |  |  |\n|  |  |  |";
const DIVIDER: &str = "---";

/// Paragraph styles by heading level (0 = body text).
pub(super) const STYLES: [&str; 7] = ["Text", "Title", "Heading", "Subheading", "Heading 4", "Heading 5", "Heading 6"];

pub(super) fn shortcut(ui: &egui::Ui) -> Option<Action> {
    let cmd = Modifiers::COMMAND;
    let shift = cmd | Modifiers::SHIFT;
    let alt = cmd | Modifiers::ALT;
    let bindings = [
        (shift, Key::S, Action::Inline("~~")),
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

/// The formatting controls for the note bar. `level` is the caret line's
/// heading level. Returns the command the user picked, if any.
pub(super) fn show(ui: &mut egui::Ui, level: u8) -> Option<Action> {
    let mut action = None;
    let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
    // The bundled fonts have ⌘ but not ⌥ or ⇧, so those keys are spelled out.
    let (cmd, alt) = if mac { ("⌘", "⌘Option+") } else { ("Ctrl+", "Ctrl+Alt+") };

    let compact = ui.available_width() < 465.0;
    let style = icons::menu_button(ui, STYLES[usize::from(level.min(6))], "Paragraph style");
    egui::Popup::menu(&style).show(|ui| {
        ui.set_min_width(180.0);
        for (i, name) in STYLES.iter().enumerate() {
            let text = if i == 0 { RichText::new(*name) } else { RichText::new(*name).strong() };
            let item = egui::Button::selectable(i == usize::from(level), text).shortcut_text(format!("{alt}{i}"));
            if ui.add(item).clicked() {
                action = Some(Action::Lines(Lines::Heading(i as u8)));
            }
        }
    });
    icons::separator(ui);

    for (label, tip, op) in [
        (RichText::new("B").strong(), format!("Bold  {cmd}B"), Action::Inline("**")),
        (RichText::new("I").italics(), format!("Italic  {cmd}I"), Action::Inline("*")),
    ] {
        if icons::text_button(ui, label, false, &tip).clicked() {
            action = Some(op);
        }
    }
    let extra_styles = [
        ("Strikethrough", RichText::new("S").strikethrough(), format!("{cmd}Shift+S"), Action::Inline("~~")),
        ("Inline code", RichText::new("</>").monospace(), format!("{cmd}E"), Action::Inline("`")),
        ("Highlight", highlight_label(ui), format!("{cmd}Shift+H"), Action::Inline("==")),
    ];
    if !compact {
        for (name, label, keys, op) in &extra_styles {
            if icons::text_button(ui, label.clone(), false, &format!("{name}  {keys}")).clicked() {
                action = Some(*op);
            }
        }
    }
    icons::separator(ui);

    let blocks = [
        (Icon::Bullets, format!("Bulleted list  {cmd}Shift+8"), BULLET),
        (Icon::Numbers, format!("Numbered list  {cmd}Shift+7"), NUMBER),
        (Icon::Checklist, format!("Checklist  {cmd}Shift+9"), TASK),
        (Icon::Quote, "Quote".to_owned(), QUOTE),
        (Icon::Indent, "Indent list item  Tab".to_owned(), Action::Lines(Lines::Indent)),
        (Icon::Outdent, "Outdent list item  Shift+Tab".to_owned(), Action::Lines(Lines::Outdent)),
    ];
    for (icon, tip, op) in blocks {
        if icons::button(ui, icon, false, &tip).clicked() {
            action = Some(op);
        }
    }
    icons::separator(ui);

    if icons::button(ui, Icon::Link, false, &format!("Link  {cmd}K")).clicked() {
        action = Some(Action::Link);
    }
    let tip = if compact { "More formatting and inserts" } else { "Insert a table, code block, divider or date" };
    let insert = icons::button(ui, Icon::Plus, false, tip);
    egui::Popup::menu(&insert).show(|ui| {
        ui.set_min_width(170.0);
        if compact {
            for (name, _, keys, op) in extra_styles {
                if ui.add(egui::Button::new(name).shortcut_text(keys)).clicked() {
                    action = Some(op);
                }
            }
            ui.separator();
        }
        for (label, op) in [
            ("Table", Action::Block(TABLE)),
            ("Code block", Action::Block(CODE_BLOCK)),
            ("Divider", Action::Block(DIVIDER)),
            ("Today's date", Action::Date),
        ] {
            if ui.button(label).clicked() {
                action = Some(op);
            }
        }
    });
    action
}

/// "A" on a highlighter swatch, so the button shows what it does.
fn highlight_label(ui: &egui::Ui) -> RichText {
    let swatch = if ui.visuals().dark_mode { egui::Color32::from_rgb(120, 98, 30) } else { egui::Color32::from_rgb(255, 236, 140) };
    RichText::new(" A ").background_color(swatch)
}
