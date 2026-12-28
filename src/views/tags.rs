//! Tags of tasks: the coloured label every view draws, the menus that change
//! a tag everywhere, a task's Tags menu and the tag part of the filter.
//!
//! A tag is only its name on each task that has it (`Task::tags`, compared
//! without case). Its colour and its place in the sidebar are in the store
//! (`TaskStore::tag_colors`, `tag_order`).

use std::sync::Arc;

use eframe::egui::containers::menu::{MenuConfig, SubMenuButton};
use eframe::egui::{self, pos2, vec2, Color32, Galley, Painter, Rect, RichText, Sense, Stroke, StrokeKind};

use crate::model::{clean_tag, tag_eq, Id, TaskStore, LIST_COLORS};
use crate::state::{AppState, Confirm, ConfirmAction, NameDialog, Selection};
use crate::theme;
use crate::widgets;

/// Space between a label's text and its left and right edges.
pub const PAD_X: f32 = 5.0;
/// How strongly a label is tinted.
const TINT: f32 = 0.18;
/// Most of the filter's tag rows shown at once, in points; more scroll.
const FILTER_MAX_H: f32 = 76.0;

/// Names of `LIST_COLORS`, for tooltips and screen readers.
pub(crate) const COLOR_NAMES: [&str; LIST_COLORS.len()] =
    ["Blue", "Green", "Red", "Yellow", "Purple", "Teal", "Orange", "Lime", "Pink", "Grey"];

// ---------------------------------------------------------------------------
// The label
// ---------------------------------------------------------------------------

/// Text and fill of a tag's label on a surface of colour `bg`. The text keeps
/// the tag's hue, moved towards black or white only as far as it takes to read.
pub fn colors(store: &TaskStore, tag: &str, bg: Color32) -> (Color32, Color32) {
    let color = theme::rgb(store.tag_color(tag));
    let under = theme::mix(bg, color, TINT);
    let end = widgets::contrast_text(under);
    let text = [0.0, 0.2, 0.4, 0.6, 0.8]
        .into_iter()
        .map(|t| theme::mix(color, end, t))
        .find(|c| widgets::text_contrast(*c, under).abs() >= 50.0)
        .unwrap_or(end);
    (text, color.gamma_multiply(TINT))
}

/// Paint a label's background behind `galley`, whose left edge is at `x`.
pub fn paint_fill(painter: &Painter, x: f32, cy: f32, galley: &Galley, fill: Color32) {
    let size = galley.size();
    let rect = Rect::from_min_max(pos2(x - PAD_X, cy - size.y / 2.0 - 0.5), pos2(x + size.x + PAD_X, cy + size.y / 2.0 + 0.5));
    painter.rect_filled(rect, theme::radius().min(rect.height() / 2.0), fill);
}

/// A label that is picked or not, for the filter.
fn toggle(ui: &mut egui::Ui, store: &TaskStore, tag: &str, on: bool) -> egui::Response {
    let label = format!("#{}", widgets::ellipsize(tag, 28));
    let (text, fill) = colors(store, tag, theme::current(ui).base);
    let solid = theme::rgb(store.tag_color(tag));
    let (text, fill) = if on { (widgets::contrast_text(solid), solid) } else { (text, fill) };
    let galley: Arc<Galley> = ui.painter().layout_no_wrap(label, egui::FontId::proportional(12.0), text);
    let (rect, resp) = ui.allocate_exact_size(galley.size() + vec2(16.0, 6.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, ui.is_enabled(), on, format!("#{tag}")));
    if ui.is_rect_visible(rect) {
        let radius = theme::radius().min(rect.height() / 2.0);
        ui.painter().rect_filled(rect, radius, fill);
        if resp.hovered() || resp.has_focus() {
            ui.painter().rect_stroke(rect, radius, Stroke::new(1.0, text), StrokeKind::Inside);
        }
        ui.painter().galley(rect.center() - galley.size() / 2.0, galley, text);
    }
    resp
}

// ---------------------------------------------------------------------------
// The filter
// ---------------------------------------------------------------------------

/// The tags the filter offers: those on tasks of the current selection, in
/// the sidebar's order, and any already picked. In a tag's own view that tag
/// is left out, as every task there has it.
fn offered(st: &AppState) -> Vec<String> {
    let mut here = std::collections::HashSet::new();
    for t in st.store.tasks.iter().filter(|t| !t.tags.is_empty() && st.in_selection(t)) {
        here.extend(t.tags.iter().map(|t| t.to_lowercase()));
    }
    if let Selection::Tag(tag) = &st.selection {
        here.remove(&tag.to_lowercase());
    }
    let mut tags = if here.is_empty() { Vec::new() } else { st.store.tags_sorted() };
    tags.retain(|t| here.contains(&t.to_lowercase()));
    for tag in &st.filter.tags {
        if !tags.iter().any(|t| tag_eq(t, tag)) {
            tags.push(tag.clone());
        }
    }
    tags
}

/// The tags to filter the current view by, under the filter's text field.
pub fn filter_row(ui: &mut egui::Ui, st: &mut AppState) {
    let tags = offered(st);
    if tags.is_empty() {
        return;
    }
    egui::ScrollArea::vertical().id_salt("tasks.filter.tags").max_height(FILTER_MAX_H).auto_shrink([false, true]).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
            for tag in tags {
                let on = st.filter.has_tag(&tag);
                let tip = if on { format!("Stop filtering by #{tag}") } else { format!("Show only tasks tagged #{tag}") };
                if toggle(ui, &st.store, &tag, on).on_hover_text(tip).clicked() {
                    st.filter.toggle_tag(&tag);
                }
            }
        });
    });
}

// ---------------------------------------------------------------------------
// Changing a tag everywhere
// ---------------------------------------------------------------------------

/// Something asked of a tag from its menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Show every task with it.
    Show,
    /// Give it a colour, or the automatic one.
    Color(Option<[u8; 3]>),
    Rename,
    Delete,
}

/// "Rename" and "Colour" in a tag's menu.
pub fn menu(ui: &mut egui::Ui, store: &TaskStore, tag: &str) -> Option<Ask> {
    let mut ask = None;
    if ui.button("Rename\u{2026}").clicked() {
        ask = Some(Ask::Rename);
    }
    ui.menu_button("Colour", |ui| {
        let current = store.tag_color(tag);
        ui.horizontal_wrapped(|ui| {
            for (c, name) in LIST_COLORS.into_iter().zip(COLOR_NAMES) {
                let (rect, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, c == current, name));
                ui.painter().circle_filled(rect.center(), if c == current { 6.0 } else { 8.0 }, theme::rgb(c));
                if c == current || resp.hovered() || resp.has_focus() {
                    ui.painter().circle_stroke(rect.center(), 9.0, Stroke::new(1.5, theme::rgb(c)));
                }
                if resp.on_hover_text(name).clicked() {
                    ask = Some(Ask::Color(Some(c)));
                }
            }
        });
        let chosen = store.tag_colors.contains_key(&tag.to_lowercase());
        if ui.add_enabled(chosen, egui::Button::new("Automatic")).on_hover_text("A colour picked from the name").clicked() {
            ask = Some(Ask::Color(None));
        }
    });
    if ask.is_some() {
        ui.close();
    }
    ask
}

/// "Delete tag" at the end of a tag's menu.
pub fn delete_button(ui: &mut egui::Ui) -> Option<Ask> {
    ui.button("Delete tag\u{2026}").clicked().then(|| {
        ui.close();
        Ask::Delete
    })
}

/// Do what a tag's menu asked for.
pub fn apply(st: &mut AppState, tag: &str, ask: Ask) {
    match ask {
        Ask::Show => {
            st.section = crate::state::Section::Tasks;
            st.selected_task = None;
            st.selection = Selection::Tag(tag.to_owned());
            st.filter.clear();
        }
        Ask::Color(color) => st.store.set_tag_color(tag, color),
        Ask::Rename => st.name_dialog = Some((NameDialog::RenameTag(tag.to_owned()), tag.to_owned())),
        Ask::Delete => {
            let n = st.store.tag_count(tag);
            let tasks = if n == 1 { "1 task".to_owned() } else { format!("{n} tasks") };
            st.confirm = Some(Confirm {
                title: "Delete tag?".into(),
                message: format!("#{tag} will be taken off every task that has it ({tasks}), completed ones included. No task is deleted."),
                confirm_label: "Delete tag".into(),
                action: ConfirmAction::DeleteTag(tag.to_owned()),
            });
        }
    }
}

/// What the rename dialog says when another tag already has the typed name.
pub fn rename_note(store: &TaskStore, from: &str, to: &str) -> Option<String> {
    let to = clean_tag(to).filter(|t| !tag_eq(t, from))?;
    let taken = store.tasks.iter().flat_map(|t| &t.tags).find(|t| tag_eq(t, &to))?;
    Some(format!("#{taken} exists already. Its tasks and #{from}\u{2019}s will share it."))
}

/// Rename a tag everywhere, in the current view and filter too.
pub fn rename(st: &mut AppState, from: &str, to: &str) {
    let renamed = st.store.rename_tag(from, to);
    let Some(name) = renamed else {
        if let (Some(new), Some(name)) = (&mut st.new_task, clean_tag(to)) {
            new.replace_tag(from, Some(&name));
        }
        return;
    };
    follow(st, from, Some(&name));
    st.toast_ok(format!("Renamed to #{name}"));
}

/// The tag `from` is now called `to`, or gone: so it is in the task being
/// written, the view and the filter.
pub(crate) fn follow(st: &mut AppState, from: &str, to: Option<&str>) {
    if let Some(new) = &mut st.new_task {
        new.replace_tag(from, to);
    }
    if matches!(&st.selection, Selection::Tag(t) if tag_eq(t, from)) {
        st.selection = to.map_or_else(Selection::default, |to| Selection::Tag(to.to_owned()));
    }
    if st.filter.has_tag(from) {
        st.filter.toggle_tag(from);
        if let Some(to) = to.filter(|to| !st.filter.has_tag(to)) {
            st.filter.toggle_tag(to);
        }
    }
}

/// Take a tag off every task.
pub fn delete(st: &mut AppState, tag: &str) {
    let n = st.store.delete_tag(tag);
    follow(st, tag, None);
    st.toast(format!("#{tag} taken off {n} task{}", if n == 1 { "" } else { "s" }));
}

// ---------------------------------------------------------------------------
// A task's tags
// ---------------------------------------------------------------------------

/// Tag a task with everything in `input` ("a, b" adds two tags).
pub fn add_to_task(st: &mut AppState, id: Id, input: &str) {
    let Some(mut tags) = st.store.task(id).map(|t| t.tags.clone()) else { return };
    if super::detail::add_tags(&mut tags, input) > 0 {
        if let Some(t) = st.store.task_mut(id) {
            t.tags = tags;
        }
    }
}

/// Tag a task, or take the tag off.
fn toggle_on_task(st: &mut AppState, id: Id, tag: &str) {
    if let Some(t) = st.store.task_mut(id) {
        if t.has_tag(tag) {
            t.tags.retain(|x| !tag_eq(x, tag));
        } else {
            t.tags.push(tag.to_owned());
        }
    }
}

/// The "Tags" part of a task's right-click menu. It stays open, so several
/// tags can be ticked at once.
pub fn task_menu(ui: &mut egui::Ui, st: &mut AppState, id: Id) {
    let config = MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    SubMenuButton::new("Tags").config(config).ui(ui, |ui| {
        let tags = st.store.tags_sorted();
        let bg = ui.visuals().window_fill();
        egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
            for tag in &tags {
                let mut on = st.store.task(id).is_some_and(|t| t.has_tag(tag));
                let text = RichText::new(format!("#{}", widgets::ellipsize(tag, 32))).color(colors(&st.store, tag, bg).0);
                if ui.checkbox(&mut on, text).clicked() {
                    toggle_on_task(st, id, tag);
                }
            }
        });
        if !tags.is_empty() {
            ui.separator();
        }
        if ui.button("New tag\u{2026}").clicked() {
            st.name_dialog = Some((NameDialog::NewTag(id), String::new()));
            ui.close();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Storage;

    fn state(name: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("magnetite-tags-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut st = AppState::new(Storage::new(dir.clone()));
        let calc = st.store.add_list("Calc", None);
        let other = st.store.add_list("Other", None);
        for (list, title, tags) in
            [(calc, "Quiz", vec!["Test", "unit 2"]), (calc, "Sheet", vec!["homework"]), (calc, "Read", vec![]), (other, "Lab", vec!["lab", "TEST"])]
        {
            let id = st.store.add_task(list, title);
            st.store.task_mut(id).unwrap().tags = tags.into_iter().map(str::to_owned).collect();
        }
        st.selection = Selection::List(calc);
        (st, dir)
    }

    fn shown(st: &AppState) -> Vec<&str> {
        st.query_tasks(true).into_iter().map(|t| t.title.as_str()).collect()
    }

    #[test]
    fn the_filter_offers_the_views_tags_and_narrows_by_all_picked() {
        let (mut st, dir) = state("filter");
        assert_eq!(offered(&st), ["homework", "Test", "unit 2"]);
        assert_eq!(shown(&st), ["Quiz", "Sheet", "Read"]);
        st.filter.toggle_tag("test");
        assert!(st.filter.is_active() && !st.filter.is_empty());
        assert_eq!(shown(&st), ["Quiz"]);
        st.filter.toggle_tag("homework");
        assert!(shown(&st).is_empty(), "a task needs every picked tag");
        st.filter.toggle_tag("HOMEWORK");
        st.filter.text = " qui ".into();
        assert_eq!(shown(&st), ["Quiz"]);
        st.filter.text = "sheet".into();
        assert!(shown(&st).is_empty());
        st.filter.clear();
        assert!(st.filter.is_empty() && !st.filter.is_active());

        // A tag's own view offers what else its tasks have.
        st.selection = Selection::Tag("test".into());
        assert_eq!(offered(&st), ["lab", "unit 2"]);
        // A picked tag stays, so it can be unpicked.
        st.filter.toggle_tag("homework");
        assert_eq!(offered(&st), ["lab", "unit 2", "homework"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn renames_and_deletions_reach_the_view_and_the_filter() {
        let (mut st, dir) = state("change");
        st.selection = Selection::Tag("test".into());
        st.filter.toggle_tag("TEST");
        assert!(rename_note(&st.store, "test", "#LAB").unwrap().contains("#lab"));
        assert_eq!(rename_note(&st.store, "test", "Test"), None);
        assert_eq!(rename_note(&st.store, "test", "exam"), None);
        rename(&mut st, "test", "Exam");
        assert_eq!(st.selection, Selection::Tag("Exam".into()));
        assert_eq!(st.filter.tags, ["Exam"]);
        assert_eq!(shown(&st), ["Quiz", "Lab"]);

        st.filter.toggle_tag("lab");
        rename(&mut st, "exam", "lab");
        assert_eq!(st.filter.tags, ["lab"]);
        apply(&mut st, "lab", Ask::Delete);
        assert_eq!(st.store.tag_count("lab"), 2, "only asked so far");
        let Some(Confirm { action: ConfirmAction::DeleteTag(tag), message, .. }) = st.confirm.take() else { panic!("no question") };
        assert!(message.contains("2 tasks"));
        delete(&mut st, &tag);
        assert_eq!((st.store.tag_count("lab"), st.store.tasks.len()), (0, 4));
        assert_eq!(st.selection, Selection::default());
        assert!(st.filter.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn labels_read_well_in_every_theme() {
        let (mut st, dir) = state("contrast");
        for theme in crate::theme::THEMES {
            for bg in [theme.colors.base, theme.colors.surface, theme.colors.sidebar] {
                for c in LIST_COLORS {
                    st.store.set_tag_color("test", Some(c));
                    let (text, _) = colors(&st.store, "test", bg);
                    let under = theme::mix(bg, theme::rgb(c), TINT);
                    let contrast = widgets::text_contrast(text, under).abs();
                    assert!(contrast >= 45.0, "{} on {bg:?}: {c:?} reads at {contrast}", theme.id);
                }
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
