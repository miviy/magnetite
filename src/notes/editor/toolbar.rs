use eframe::egui::{self, RichText};

use crate::customize::Tool;
use crate::icons::{self, Icon};
use crate::notes::bullets::{self, ListChoices};
use crate::notes::format::Format;
use crate::notes::lines::Case;
use crate::notes::markdown::{rich, List};
use crate::shortcuts::{Action as Shortcut, Chord, Keymap};

/// Which history buttons have something to do.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct HistoryButtons {
    pub undo: bool,
    pub redo: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum HistoryAction {
    Undo,
    Redo,
}

impl HistoryAction {
    pub(super) fn id(self) -> egui::Id {
        crate::split::id(("note_history_button", self))
    }

    /// What a key press does in a text field, by the same rules as egui's.
    pub(super) fn from_key(key: egui::Key, modifiers: egui::Modifiers) -> Option<Self> {
        if !modifiers.matches_logically(egui::Modifiers::COMMAND) {
            return None;
        }
        match key {
            egui::Key::Z if modifiers.shift => Some(Self::Redo),
            egui::Key::Z => Some(Self::Undo),
            egui::Key::Y => Some(Self::Redo),
            _ => None,
        }
    }

    /// The keys shown on the button.
    fn keys(self) -> String {
        let modifiers = egui::Modifiers { shift: self == Self::Redo, ..egui::Modifiers::COMMAND };
        Chord::from_event(egui::Key::Z, modifiers).map(|chord| chord.label()).unwrap_or_default()
    }
}

/// The styles at the caret, or that all of the selection has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct On {
    /// The paragraph style (0 = body text).
    pub level: u8,
    pub list: Option<List>,
    /// Bold and the like, as [`rich::Attr::marks`].
    pub marks: u8,
    pub link: bool,
    /// The format painter.
    pub painting: bool,
}

impl On {
    /// Whether `tool`'s button shows as pressed.
    fn has(self, tool: Tool) -> bool {
        match tool {
            Tool::Bold => self.marks & rich::BOLD != 0,
            Tool::Italic => self.marks & rich::ITALIC != 0,
            Tool::Strikethrough => self.marks & rich::STRIKE != 0,
            Tool::Code => self.marks & rich::CODE != 0,
            Tool::Highlight => self.marks & rich::MARK != 0,
            Tool::Bullets => self.list == Some(List::Bullet),
            Tool::Numbers => self.list == Some(List::Number),
            Tool::Checklist => self.list == Some(List::Task),
            Tool::Quote => self.list == Some(List::Quote),
            Tool::Link => self.link,
            Tool::Painter => self.painting,
            _ => false,
        }
    }
}

/// Keep the history buttons together, ahead of the customizable tools.
pub(super) fn history(ui: &mut egui::Ui, buttons: HistoryButtons) -> Option<HistoryAction> {
    let mut picked = None;
    for (action, icon, label, enabled) in [
        (HistoryAction::Undo, Icon::Undo, "Undo", buttons.undo),
        (HistoryAction::Redo, Icon::Redo, "Redo", buttons.redo),
    ] {
        let tip = format!("{label}  {}", action.keys());
        let response = ui.add_enabled_ui(enabled, |ui| icons::button_with_id(ui, action.id(), icon, false, &tip)).inner;
        if response.on_disabled_hover_text(tip).clicked() {
            picked = Some(action);
        }
    }
    picked
}

/// A command for the open document, applied in its format's own way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Tool(Tool),
    /// A paragraph style, by level (0 = body text).
    Heading(u8),
    Case(Case),
    /// Plain lines become items of this list; list items stay as they are.
    Make(List),
    /// The Tab key outside Markdown lists.
    Tab,
    /// The format painter, until it is turned off ([`Tool::Painter`] turns
    /// it on for one use, or off).
    KeepPainting,
    /// The mouse selected something for it to paint.
    Paint,
    CopyFormatting,
    PasteFormatting,
}

/// The command a formatting shortcut runs.
pub(super) fn for_shortcut(shortcut: Shortcut) -> Option<Action> {
    match shortcut {
        Shortcut::Format(tool) => Some(Action::Tool(tool)),
        Shortcut::Heading(level) => Some(Action::Heading(level.min(6))),
        Shortcut::CopyFormatting => Some(Action::CopyFormatting),
        Shortcut::PasteFormatting => Some(Action::PasteFormatting),
        _ => None,
    }
}

/// The keyboard shortcut shown beside a tool, if it has one.
fn keys(keymap: &Keymap, tool: Tool) -> String {
    match tool {
        // Tab indents; it can't be changed.
        Tool::Indent => "Tab".to_owned(),
        Tool::Outdent => "Shift+Tab".to_owned(),
        Tool::Style | Tool::Case | Tool::Painter => String::new(),
        Tool::Drawing => keymap.hint(Shortcut::InsertDrawing),
        _ => keymap.hint(Shortcut::Format(tool)),
    }
}

/// The painted icon of a tool that has one; the others show text instead.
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
        Tool::Drawing => Icon::Drawing,
        Tool::Date => Icon::Calendar,
        Tool::Time => Icon::Clock,
        Tool::Sort => Icon::Sort,
        Tool::ClearFormatting => Icon::ClearFormatting,
        Tool::Painter => Icon::Painter,
        Tool::Style
        | Tool::Bold
        | Tool::Italic
        | Tool::Strikethrough
        | Tool::Code
        | Tool::Highlight
        | Tool::Case
        | Tool::Comment
        | Tool::Math => return None,
    })
}

/// The text that stands for a tool on its button. A comment button shows
/// the document's own comment mark.
fn letter(ui: &egui::Ui, tool: Tool, format: Format) -> RichText {
    match tool {
        Tool::Bold => RichText::new("B").strong(),
        Tool::Italic => RichText::new("I").italics(),
        Tool::Strikethrough => RichText::new("S").strikethrough(),
        Tool::Code => RichText::new("</>").monospace(),
        Tool::Highlight => highlight_label(ui),
        Tool::Case => RichText::new("Aa"),
        Tool::Math => RichText::new("x\u{b2}").italics(),
        Tool::Comment => RichText::new(format.comment().map_or("//", |(open, _)| open)).monospace(),
        _ => RichText::new("H").strong(),
    }
}

/// Draw `tool`'s icon (or text) centred on `center`, for menus and Settings.
pub(crate) fn paint_icon(ui: &egui::Ui, center: egui::Pos2, tool: Tool, format: Format, color: egui::Color32) {
    if let Some(i) = icon(tool) {
        icons::paint(ui.painter(), center, i, color);
        return;
    }
    let mut text = letter(ui, tool, format);
    if matches!(tool, Tool::Code | Tool::Comment) {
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
fn width(ui: &egui::Ui, tool: Tool, format: Format, level: u8) -> f32 {
    let arrow = list_menu(tool, format).map_or(0.0, |_| icons::ARROW_W);
    let measure = |text: RichText| {
        egui::WidgetText::from(text)
            .into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Button)
            .size()
            .x
    };
    match (tool, icon(tool)) {
        (Tool::Style, _) => measure(RichText::new(style_label(format, level))) + 26.0,
        (Tool::Case, _) => measure(letter(ui, tool, format)) + 26.0,
        (_, None) => (measure(letter(ui, tool, format)) + 12.0).max(icons::ICON_W),
        (_, Some(_)) => icons::ICON_W + arrow,
    }
}

/// The list whose look a tool has a menu for, and the menu's name.
fn list_menu(tool: Tool, format: Format) -> Option<(List, &'static str)> {
    match tool {
        Tool::Bullets if format == Format::Markdown => Some((List::Bullet, "Bullet style")),
        Tool::Checklist if format == Format::Markdown => Some((List::Task, "Checklist style")),
        _ => None,
    }
}

/// The menu of [`list_menu`]. A clicked look also makes the lines at the
/// caret such a list and closes the menu.
fn show_list_menu(ui: &mut egui::Ui, list: List, lists: &mut ListChoices, action: &mut Option<Action>) {
    let picked = match list {
        List::Task => bullets::checklist_menu(ui, lists),
        _ => bullets::bullets_menu(ui, lists),
    };
    if picked {
        *action = Some(Action::Make(list));
        ui.close();
    }
}

fn style_label(format: Format, level: u8) -> &'static str {
    let labels = format.styles().labels;
    labels[usize::from(level).min(labels.len() - 1)]
}

const PAINTER_TIP: &str = "Format painter\nCopies the formatting here to the text you select next. Double-click to keep painting.";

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

/// The paragraph styles of `format`, for the style menu.
fn styles_menu(ui: &mut egui::Ui, format: Format, level: u8, keymap: &Keymap, action: &mut Option<Action>) {
    crate::widgets::menu(ui);
    ui.set_min_width(180.0);
    let styles = format.styles();
    for (i, name) in styles.labels.iter().take(styles.menu).enumerate() {
        let text = if i == 0 { RichText::new(*name) } else { RichText::new(*name).strong() };
        let item = egui::Button::selectable(i == usize::from(level), text).shortcut_text(keymap.hint(Shortcut::Heading(i as u8)));
        if ui.add(item).clicked() {
            *action = Some(Action::Heading(i as u8));
            ui.close();
        }
    }
}

fn case_menu(ui: &mut egui::Ui, action: &mut Option<Action>) {
    crate::widgets::menu(ui);
    for case in Case::ALL {
        if ui.button(case.label()).clicked() {
            *action = Some(Action::Case(case));
            ui.close();
        }
    }
}

/// The formatting controls for the note bar: the chosen `tools` that work in
/// `format`, in order, as many as fit in `budget` points; the rest go into
/// the plus menu. Those of the styles in `on` show as pressed; `lists` is
/// the look its menus change. Returns the command the user picked.
pub(super) fn show(
    ui: &mut egui::Ui,
    format: Format,
    on: On,
    tools: &[Tool],
    budget: f32,
    keymap: &Keymap,
    lists: &mut ListChoices,
) -> Option<Action> {
    let mut action = None;
    let level = on.level;
    let widths: Vec<f32> = tools.iter().map(|t| width(ui, *t, format, level)).collect();
    let groups: Vec<u8> = tools.iter().map(|t| t.group()).collect();
    let shown = fitting(&widths, &groups, ui.spacing().item_spacing.x, budget);
    let (visible, overflow) = tools.split_at(shown);

    for (i, &tool) in visible.iter().enumerate() {
        if i > 0 && tool.group() != visible[i - 1].group() {
            icons::separator(ui);
        }
        let label = format.tool_label(tool);
        let shortcut = keys(keymap, tool);
        let tip = match tool {
            Tool::Painter => PAINTER_TIP.to_owned(),
            _ if shortcut.is_empty() => label.to_owned(),
            _ => format!("{label}  {shortcut}"),
        };
        let list = list_menu(tool, format);
        let spacing = ui.spacing().item_spacing.x;
        if list.is_some() {
            ui.spacing_mut().item_spacing.x = 0.0; // its arrow touches it
        }
        let response = match (tool, icon(tool)) {
            (Tool::Style, _) => {
                let menu = icons::menu_button(ui, style_label(format, level), label);
                egui::Popup::menu(&menu).show(|ui| styles_menu(ui, format, level, keymap, &mut action));
                continue;
            }
            (Tool::Case, _) => {
                let menu = icons::menu_button(ui, letter(ui, tool, format), label);
                egui::Popup::menu(&menu).show(|ui| case_menu(ui, &mut action));
                continue;
            }
            (_, Some(i)) => icons::button(ui, i, on.has(tool), &tip),
            (_, None) => icons::text_button(ui, letter(ui, tool, format), on.has(tool), &tip),
        };
        if response.clicked() {
            action = Some(if tool == Tool::Painter && response.double_clicked() { Action::KeepPainting } else { Action::Tool(tool) });
        }
        if let Some((list, name)) = list {
            ui.spacing_mut().item_spacing.x = spacing;
            let arrow = icons::menu_arrow(ui, name);
            egui::Popup::menu(&arrow)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| show_list_menu(ui, list, lists, &mut action));
        }
    }

    if !overflow.is_empty() {
        let more = icons::button(ui, Icon::Plus, false, "More formatting");
        egui::Popup::menu(&more).show(|ui| crate::widgets::actions_menu(ui, |ui| {
            use egui::containers::menu::{MenuConfig, SubMenuButton};
            ui.set_min_width(200.0);
            for &tool in overflow {
                let label = (icons::slot(ui), format.tool_label(tool));
                let response = match tool {
                    Tool::Style | Tool::Case => {
                        let button = egui::Button::new(label).right_text(SubMenuButton::RIGHT_ARROW);
                        SubMenuButton::from_button(button)
                            .ui(ui, |ui| {
                                if tool == Tool::Style {
                                    styles_menu(ui, format, level, keymap, &mut action);
                                } else {
                                    case_menu(ui, &mut action);
                                }
                            })
                            .0
                    }
                    _ => {
                        let response = ui.add(egui::Button::new(label).selected(on.has(tool)).shortcut_text(keys(keymap, tool)));
                        if response.clicked() {
                            action = Some(Action::Tool(tool));
                        }
                        response
                    }
                };
                let x = response.rect.left() + ui.spacing().button_padding.x + 7.0;
                let color = ui.style().interact(&response).text_color();
                paint_icon(ui, egui::pos2(x, response.rect.center().y), tool, format, color);
                if let Some((list, name)) = list_menu(tool, format) {
                    let config = MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
                    let button = egui::Button::new((icons::slot(ui), name)).right_text(SubMenuButton::RIGHT_ARROW);
                    SubMenuButton::from_button(button).config(config).ui(ui, |ui| show_list_menu(ui, list, lists, &mut action));
                }
            }
        }));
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
