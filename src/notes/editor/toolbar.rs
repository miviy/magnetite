use eframe::egui::{self, Key, Modifiers, RichText};

use super::consume;
use crate::customize::{LayoutItem, Tool};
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

/// What a tool does when picked.
fn action(tool: Tool) -> Action {
    match tool {
        // The style menu picks a level itself; this is never used for it.
        Tool::Style => Action::Lines(Lines::Heading(0)),
        Tool::Bold => Action::Inline("**"),
        Tool::Italic => Action::Inline("*"),
        Tool::Strikethrough => Action::Inline("~~"),
        Tool::Code => Action::Inline("`"),
        Tool::Highlight => Action::Inline("=="),
        Tool::Bullets => BULLET,
        Tool::Numbers => NUMBER,
        Tool::Checklist => TASK,
        Tool::Quote => QUOTE,
        Tool::Indent => Action::Lines(Lines::Indent),
        Tool::Outdent => Action::Lines(Lines::Outdent),
        Tool::Link => Action::Link,
        Tool::Table => Action::Block(TABLE),
        Tool::CodeBlock => Action::Block(CODE_BLOCK),
        Tool::Divider => Action::Block(DIVIDER),
        Tool::Date => Action::Date,
    }
}

/// The keyboard shortcut shown beside a tool, if it has one.
fn keys(ui: &egui::Ui, tool: Tool) -> String {
    let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
    // The bundled fonts have ⌘ but not ⌥ or ⇧, so those keys are spelled out.
    let cmd = if mac { "⌘" } else { "Ctrl+" };
    match tool {
        Tool::Bold => format!("{cmd}B"),
        Tool::Italic => format!("{cmd}I"),
        Tool::Strikethrough => format!("{cmd}Shift+S"),
        Tool::Code => format!("{cmd}E"),
        Tool::Highlight => format!("{cmd}Shift+H"),
        Tool::Bullets => format!("{cmd}Shift+8"),
        Tool::Numbers => format!("{cmd}Shift+7"),
        Tool::Checklist => format!("{cmd}Shift+9"),
        Tool::Indent => "Tab".to_owned(),
        Tool::Outdent => "Shift+Tab".to_owned(),
        Tool::Link => format!("{cmd}K"),
        Tool::Style | Tool::Quote | Tool::Table | Tool::CodeBlock | Tool::Divider | Tool::Date => String::new(),
    }
}

/// The painted icon of a tool that has one; the text styles show a letter instead.
fn icon(tool: Tool) -> Option<Icon> {
    Some(match tool {
        Tool::Bullets => Icon::Bullets,
        Tool::Numbers => Icon::Numbers,
        Tool::Checklist => Icon::Checklist,
        Tool::Quote => Icon::Quote,
        Tool::Indent => Icon::Indent,
        Tool::Outdent => Icon::Outdent,
        Tool::Link => Icon::Link,
        Tool::Table => Icon::Table,
        Tool::CodeBlock => Icon::CodeBlock,
        Tool::Divider => Icon::Divider,
        Tool::Date => Icon::Calendar,
        Tool::Style | Tool::Bold | Tool::Italic | Tool::Strikethrough | Tool::Code | Tool::Highlight => return None,
    })
}

/// The letter that stands for a text style on its button.
fn letter(ui: &egui::Ui, tool: Tool) -> RichText {
    match tool {
        Tool::Bold => RichText::new("B").strong(),
        Tool::Italic => RichText::new("I").italics(),
        Tool::Strikethrough => RichText::new("S").strikethrough(),
        Tool::Code => RichText::new("</>").monospace(),
        Tool::Highlight => highlight_label(ui),
        _ => RichText::new("H").strong(),
    }
}

/// Draw `tool`'s icon (or letter) centred on `center`, for menus and Settings.
pub(crate) fn paint_icon(ui: &egui::Ui, center: egui::Pos2, tool: Tool, color: egui::Color32) {
    if let Some(i) = icon(tool) {
        icons::paint(ui.painter(), center, i, color);
        return;
    }
    let mut text = letter(ui, tool);
    if tool == Tool::Code {
        text = text.size(10.0);
    }
    let galley = egui::WidgetText::from(text.color(color)).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Button,
    );
    ui.painter().galley(center - galley.size() / 2.0, galley, color);
}

/// Width of a tool's button.
fn width(ui: &egui::Ui, tool: Tool, level: u8) -> f32 {
    let measure = |text: RichText| {
        egui::WidgetText::from(text)
            .into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Button)
            .size()
            .x
    };
    match tool {
        Tool::Style => measure(RichText::new(STYLES[usize::from(level.min(6))])) + 26.0,
        Tool::Bold | Tool::Italic | Tool::Strikethrough | Tool::Code | Tool::Highlight => {
            (measure(letter(ui, tool)) + 12.0).max(icons::ICON_W)
        }
        _ => icons::ICON_W,
    }
}

const SEPARATOR_W: f32 = 9.0;

/// How many of the tools fit in `budget` points, keeping their order. When
/// some don't fit, room is kept for the + button that holds them.
fn fitting(widths: &[f32], groups: &[u8], spacing: f32, budget: f32) -> usize {
    let mut used = 0.0;
    let mut ends = Vec::with_capacity(widths.len());
    for (i, w) in widths.iter().enumerate() {
        if i > 0 {
            used += spacing;
            if groups[i] != groups[i - 1] {
                used += SEPARATOR_W + spacing;
            }
        }
        used += w;
        ends.push(used);
    }
    if ends.last().is_none_or(|&total| total <= budget) {
        return widths.len();
    }
    let plus = spacing + icons::ICON_W;
    ends.iter().take_while(|&&end| end + plus <= budget).count()
}

/// The formatting controls for the note bar: the chosen `tools`, in order,
/// as many as fit in `budget` points; the rest go into a + menu. `level` is
/// the caret line's heading level. Returns the command the user picked.
pub(super) fn show(ui: &mut egui::Ui, level: u8, tools: &[Tool], budget: f32) -> Option<Action> {
    let mut action = None;
    let alt = if ui.ctx().os() == egui::os::OperatingSystem::Mac { "⌘Option+" } else { "Ctrl+Alt+" };
    let styles = |ui: &mut egui::Ui, action: &mut Option<Action>| {
        ui.set_min_width(180.0);
        for (i, name) in STYLES.iter().enumerate() {
            let text = if i == 0 { RichText::new(*name) } else { RichText::new(*name).strong() };
            let item = egui::Button::selectable(i == usize::from(level), text).shortcut_text(format!("{alt}{i}"));
            if ui.add(item).clicked() {
                *action = Some(Action::Lines(Lines::Heading(i as u8)));
                ui.close();
            }
        }
    };

    let widths: Vec<f32> = tools.iter().map(|t| width(ui, *t, level)).collect();
    let groups: Vec<u8> = tools.iter().map(|t| t.group()).collect();
    let shown = fitting(&widths, &groups, ui.spacing().item_spacing.x, budget);
    let (visible, overflow) = tools.split_at(shown);

    for (i, &tool) in visible.iter().enumerate() {
        if i > 0 && tool.group() != visible[i - 1].group() {
            icons::separator(ui);
        }
        let shortcut = keys(ui, tool);
        let tip = if shortcut.is_empty() { tool.label().to_owned() } else { format!("{}  {shortcut}", tool.label()) };
        let response = match (tool, icon(tool)) {
            (Tool::Style, _) => {
                let menu = icons::menu_button(ui, STYLES[usize::from(level.min(6))], tool.label());
                egui::Popup::menu(&menu).show(|ui| styles(ui, &mut action));
                continue;
            }
            (_, Some(i)) => icons::button(ui, i, false, &tip),
            (_, None) => icons::text_button(ui, letter(ui, tool), false, &tip),
        };
        if response.clicked() {
            action = Some(self::action(tool));
        }
    }

    if !overflow.is_empty() {
        let more = icons::button(ui, Icon::Plus, false, "More formatting");
        egui::Popup::menu(&more).show(|ui| {
            use egui::containers::menu::SubMenuButton;
            ui.set_min_width(200.0);
            for &tool in overflow {
                let label = (icons::slot(ui), tool.label());
                let response = if tool == Tool::Style {
                    let button = egui::Button::new(label).right_text(SubMenuButton::RIGHT_ARROW);
                    SubMenuButton::from_button(button).ui(ui, |ui| styles(ui, &mut action)).0
                } else {
                    let response = ui.add(egui::Button::new(label).shortcut_text(keys(ui, tool)));
                    if response.clicked() {
                        action = Some(self::action(tool));
                    }
                    response
                };
                let x = response.rect.left() + ui.spacing().button_padding.x + 7.0;
                let color = ui.style().interact(&response).text_color();
                paint_icon(ui, egui::pos2(x, response.rect.center().y), tool, color);
            }
        });
    }
    action
}

/// "A" on a highlighter swatch, so the button shows what it does.
fn highlight_label(ui: &egui::Ui) -> RichText {
    let swatch = if ui.visuals().dark_mode { egui::Color32::from_rgb(120, 98, 30) } else { egui::Color32::from_rgb(255, 236, 140) };
    RichText::new(" A ").background_color(swatch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_keep_their_order_and_only_the_overflow_moves() {
        let widths = [60.0, 28.0, 28.0, 28.0, 28.0];
        let groups = [0, 1, 1, 2, 2];
        // 60 + 2 + 9 + 2 + 28 + 2 + 28 + 2 + 9 + 2 + 28 + 2 + 28 = 202
        assert_eq!(fitting(&widths, &groups, 2.0, 202.0), 5);
        assert_eq!(fitting(&widths, &groups, 2.0, 500.0), 5);
        // One short: keep room for the + button (2 + 28) after the last shown tool.
        assert_eq!(fitting(&widths, &groups, 2.0, 201.0), 3);
        assert_eq!(fitting(&widths, &groups, 2.0, 60.0), 0);
        assert_eq!(fitting(&widths, &groups, 2.0, 92.0), 1);
        assert_eq!(fitting(&[], &[], 2.0, 0.0), 0);
    }
}
