//! The open note's version history, shown in place of the editor.
//!
//! On the right, the versions newest first under day headings, with the
//! current version on top. The page shows the selected version styled like
//! the editor, with the lines it added and removed compared with the version
//! before it ("Show changes"), and offers to copy or restore it. Restoring
//! keeps the text it replaces as a version, so nothing is ever lost.
//!
//! Nothing is read per frame: the list holds file names only, a preview
//! reads at most two versions when it is first shown, and its layout is
//! cached for the column width.

use std::ops::Range;
use std::sync::Arc;

use chrono::NaiveDate;
use eframe::egui::{
    self,
    text::{ByteIndex, CCursor, LayoutJob, LayoutSection},
    Align, Align2, Color32, FontId, Galley, Key, Layout, Margin, Modifiers, RichText, Sense, Stroke,
};

use crate::history::diff::{self, Change};
use crate::history::{day_label, time_label, when_label};
use crate::icons::{self, Icon};
use crate::notes::history::Version;
use crate::notes::format::Format;
use crate::notes::markdown::Style;
#[cfg(test)]
use crate::notes::markdown;
use crate::state::{AppState, Confirm, ConfirmAction};
use crate::theme::{self, Palette};

const PANEL_W: f32 = 264.0;
const ROW_H: f32 = crate::widgets::NAV_ROW_H;

/// State of the history page (lives in `NotesUi::history` while it is open).
pub(crate) struct HistoryView {
    rel: String,
    /// Oldest first, as the store lists them.
    versions: Vec<Version>,
    rows: Vec<Row>,
    /// `None`: the current version.
    selected: Option<usize>,
    show_changes: bool,
    preview: Option<Preview>,
    error: Option<String>,
}

impl HistoryView {
    /// How Markdown is read changed: build the preview again.
    pub(super) fn read_again(&mut self) {
        self.preview = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Current,
    Day(NaiveDate),
    Version(usize),
}

/// What a preview shows: the selection, whether changes are marked, the
/// note's current text (by hash), and the format, text size and zoom it is
/// styled in, with finished items crossed out or not.
type PreviewKey = (Option<usize>, bool, u64, Format, f32, f32, bool);

struct Preview {
    key: PreviewKey,
    /// The selected version's text, for copying.
    text: String,
    /// Restoring would change nothing: this is the note's text now.
    is_current_text: bool,
    summary: String,
    job: LayoutJob,
    /// Changed lines as char ranges of the shown text, for the margin marks.
    marks: Vec<(Range<usize>, Change)>,
    layout: Option<PreviewLayout>,
}

/// The preview laid out for one column width.
struct PreviewLayout {
    width: f32,
    pixels_per_point: f32,
    /// `theme::font_generation` when laid out.
    fonts: u64,
    galley: Arc<Galley>,
    /// Margin marks: top and bottom of each changed line, relative to the text.
    bars: Vec<(f32, f32, Change)>,
}

enum Act {
    Select(Option<usize>),
    ToggleChanges,
    Copy,
    Restore,
    Clear,
    ShowFiles,
    Close,
}

impl HistoryView {
    fn load(st: &AppState, rel: String) -> Self {
        let (versions, error) = match st.notes.versions(&rel) {
            Ok(v) => (v, None),
            Err(e) => (Vec::new(), Some(format!("Could not read the version history: {e}"))),
        };
        let rows = rows(&versions);
        Self { rel, versions, rows, selected: None, show_changes: true, preview: None, error }
    }

    /// The note was renamed or moved (its history moved along).
    pub(super) fn follow(&mut self, old: &str, new: &str) {
        if let Some(rel) = super::rewrite_rel(old, new, &self.rel) {
            self.rel = rel;
        }
    }
}

fn rows(versions: &[Version]) -> Vec<Row> {
    let mut rows = vec![Row::Current];
    let mut day = None;
    for (i, v) in versions.iter().enumerate().rev() {
        if day != Some(v.at.date()) {
            day = Some(v.at.date());
            rows.push(Row::Day(v.at.date()));
        }
        rows.push(Row::Version(i));
    }
    rows
}

/// Open the history of the open note, saving it first so the current
/// version is what's on disk.
pub(super) fn open(st: &mut AppState) {
    super::commit_title(st);
    if !st.save_open_note() {
        return;
    }
    if let Some(rel) = st.open_note.as_ref().map(|n| n.rel.clone()) {
        st.notes_ui.history = Some(HistoryView::load(st, rel));
    }
}

/// Versions changed on disk (cleared, or a reload kept one): list them again.
pub(super) fn reload(st: &mut AppState) {
    let Some(view) = st.notes_ui.history.as_ref() else { return };
    let selected = view.selected.and_then(|i| view.versions.get(i)).map(|v| v.file.clone());
    let show_changes = view.show_changes;
    let mut fresh = HistoryView::load(st, view.rel.clone());
    fresh.selected = selected.and_then(|file| fresh.versions.iter().position(|v| v.file == file));
    fresh.show_changes = show_changes;
    st.notes_ui.history = Some(fresh);
}

/// Draw the history page if it is open for the open note. Returns false
/// (and closes it) when it belongs to another note.
pub(super) fn page(ui: &mut egui::Ui, st: &mut AppState) -> bool {
    let Some(view) = st.notes_ui.history.as_ref() else { return false };
    if st.open_note.as_ref().is_none_or(|n| n.rel != view.rel) {
        st.notes_ui.history = None;
        return false;
    }
    // The editor isn't drawn: its keyboard shortcuts (Cmd+K) go back to the app.
    st.editor.focused = false;
    let pal = theme::palette(ui, &st.settings);
    let mut act = keys(ui, st);
    egui::Panel::right(crate::split::id("note_history"))
        .resizable(false)
        .exact_size(PANEL_W)
        .frame(egui::Frame::NONE.inner_margin(Margin { left: 14, right: 0, top: 0, bottom: 0 }))
        .show(ui, |ui| panel(ui, st, &pal, &mut act));
    refresh_preview(ui, st);
    egui::Panel::top(crate::split::id("note_history_bar"))
        .resizable(false)
        .frame(egui::Frame::NONE.inner_margin(Margin { left: 0, right: 0, top: 0, bottom: 6 }))
        .show(ui, |ui| bar(ui, st, &pal, &mut act));
    preview(ui, st);
    if let Some(act) = act {
        apply(ui, st, act);
        ui.ctx().request_repaint();
    }
    true
}

/// Up and Down move through the versions while no text field has focus.
fn keys(ui: &egui::Ui, st: &AppState) -> Option<Act> {
    if ui.ctx().memory(|m| m.focused().is_some()) || st.show_settings || st.palette.open {
        return None;
    }
    let view = st.notes_ui.history.as_ref()?;
    let step: isize = if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown)) {
        1
    } else if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp)) {
        -1
    } else {
        return None;
    };
    let pickable: Vec<Option<usize>> = view
        .rows
        .iter()
        .filter_map(|r| match r {
            Row::Current => Some(None),
            Row::Version(i) => Some(Some(*i)),
            Row::Day(_) => None,
        })
        .collect();
    let at = pickable.iter().position(|p| *p == view.selected)? as isize;
    let next = (at + step).clamp(0, pickable.len() as isize - 1) as usize;
    Some(Act::Select(pickable[next]))
}

// ---------------------------------------------------------------------------
// Version list
// ---------------------------------------------------------------------------

fn panel(ui: &mut egui::Ui, st: &AppState, pal: &Palette, act: &mut Option<Act>) {
    let Some(view) = st.notes_ui.history.as_ref() else { return };
    ui.horizontal(|ui| {
        ui.label(RichText::new("Version history").font(theme::bold(15.0)));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let keys = if ui.ctx().os() == egui::os::OperatingSystem::Mac { "Esc" } else { "Escape" };
            if icons::button(ui, Icon::Close, false, &format!("Back to the note  {keys}")).clicked() {
                *act = Some(Act::Close);
            }
        });
    });
    ui.add_space(4.0);

    // The footer is laid out from the bottom so the list can take the rest.
    egui::Panel::bottom(crate::split::id("note_history_footer"))
        .resizable(false)
        .frame(egui::Frame::NONE.inner_margin(Margin { left: 0, right: 8, top: 8, bottom: 4 }))
        .show(ui, |ui| footer(ui, view, pal, act));

    if let Some(error) = &view.error {
        ui.label(RichText::new(error).color(pal.danger));
    }
    let today = st.today;
    let none = view.versions.is_empty() && view.error.is_none();
    egui::ScrollArea::vertical().id_salt("note_history_rows").auto_shrink([false, none]).show_rows(
        ui,
        ROW_H,
        view.rows.len(),
        |ui, range| {
            for row in view.rows.get(range).unwrap_or_default() {
                match *row {
                    Row::Day(day) => day_row(ui, &day_label(day, today), pal),
                    Row::Current => {
                        if version_row(ui, view.selected.is_none(), "Current version", None, pal).clicked() {
                            *act = Some(Act::Select(None));
                        }
                    }
                    Row::Version(i) => {
                        let v = &view.versions[i];
                        let note = v.restored_from.map(|from| format!("Restored from {}", when_label(from, today)));
                        let r = version_row(ui, view.selected == Some(i), &time_label(v.at), note.as_deref(), pal);
                        if r.clicked() {
                            *act = Some(Act::Select(Some(i)));
                        }
                    }
                }
            }
        },
    );
    if none {
        ui.add_space(6.0);
        ui.label(RichText::new("No earlier versions yet.").color(pal.muted));
    }
}

fn day_row(ui: &mut egui::Ui, label: &str, pal: &Palette) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_H), Sense::hover());
    if ui.is_rect_visible(rect) {
        let pos = egui::pos2(rect.left() + 8.0, rect.bottom() - 6.0);
        ui.painter().text(pos, Align2::LEFT_BOTTOM, label, theme::bold(12.0), pal.muted);
    }
}

fn version_row(ui: &mut egui::Ui, selected: bool, label: &str, note: Option<&str>, pal: &Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_H), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, label));
    if ui.is_rect_visible(rect) {
        crate::widgets::paint_item_bg(ui, rect, selected, resp.hovered() || resp.has_focus());
        let vis = ui.visuals();
        let color = if selected { vis.strong_text_color() } else { vis.text_color() };
        let painter = ui.painter();
        let y = rect.center().y;
        let x = rect.left() + 10.0;
        let shown = painter.text(egui::pos2(x, y), Align2::LEFT_CENTER, label, FontId::proportional(14.0), color);
        if let Some(note) = note {
            let left = shown.right() + 8.0;
            let font = FontId::proportional(12.0);
            super::paint_truncated(painter, egui::pos2(left, y), note, font, pal.muted, rect.right() - 6.0 - left);
        }
    }
    resp
}

fn footer(ui: &mut egui::Ui, view: &HistoryView, pal: &Palette, act: &mut Option<Act>) {
    ui.label(
        RichText::new(
            "A version is kept when you come back after a break, every 10 minutes while you write, \
             before a large deletion and before a restore.",
        )
        .small()
        .color(pal.muted),
    );
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        let any = !view.versions.is_empty();
        let files = if ui.ctx().os() == egui::os::OperatingSystem::Mac { "Show in Finder" } else { "Show files" };
        if ui.add_enabled(any, egui::Button::new(files)).on_hover_text("Open the folder that holds this note's versions").clicked() {
            *act = Some(Act::ShowFiles);
        }
        let delete = egui::Button::new(RichText::new("Delete versions\u{2026}").color(pal.danger));
        if ui.add_enabled(any, delete).on_hover_text("Permanently delete this note's earlier versions").clicked() {
            *act = Some(Act::Clear);
        }
    });
}

// ---------------------------------------------------------------------------
// Preview
// ---------------------------------------------------------------------------

fn bar(ui: &mut egui::Ui, st: &AppState, pal: &Palette, act: &mut Option<Act>) {
    let Some(view) = st.notes_ui.history.as_ref() else { return };
    let title = match view.selected.and_then(|i| view.versions.get(i)) {
        None => "Current version".to_string(),
        Some(v) => when_label(v.at, st.today),
    };
    let (summary, can_restore, why_not) = match &view.preview {
        Some(p) if p.is_current_text => (p.summary.as_str(), false, "The note already has this text"),
        Some(p) => (p.summary.as_str(), true, ""),
        None => ("", false, ""),
    };
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).font(theme::bold(16.0)));
        ui.add_space(6.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            // The current version has nothing to restore: no button at all.
            if view.selected.is_some() {
                let label = RichText::new("Restore this version");
                let restore = if can_restore {
                    let fill = ui.visuals().hyperlink_color;
                    egui::Button::new(label.color(crate::widgets::contrast_text(fill))).fill(fill)
                } else {
                    egui::Button::new(label)
                };
                let r = ui.add_enabled(can_restore, restore).on_disabled_hover_text(why_not);
                if r.on_hover_text("Replace the note's text with this version. The current text is kept as a version.").clicked() {
                    *act = Some(Act::Restore);
                }
            }
            if ui.button("Copy").on_hover_text("Copy this version's text").clicked() {
                *act = Some(Act::Copy);
            }
            let mut on = view.show_changes;
            if ui.checkbox(&mut on, "Show changes").on_hover_text("Mark what this version changed since the one before it").changed() {
                *act = Some(Act::ToggleChanges);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let label = egui::Label::new(RichText::new(summary).color(pal.muted)).truncate();
                ui.add(label);
            });
        });
    });
}

/// Rebuild the preview when the selection, the changes toggle, the note's
/// text, its text size or its zoom changed.
fn refresh_preview(ui: &egui::Ui, st: &mut AppState) {
    let Some(note) = st.open_note.as_ref() else { return };
    let Some(view) = st.notes_ui.history.as_ref() else { return };
    let format = Format::of(&view.rel).unwrap_or_default().editing(st.settings.markdown_in_text);
    let look = st.settings.note_look(st.notes.marks.own(&view.rel)).fitted(ui.ctx());
    let key = (view.selected, view.show_changes, note.saved_hash, format, look.font_size, look.zoom, look.lists.cross_out);
    if view.preview.as_ref().is_some_and(|p| p.key == key) {
        return;
    }
    let style = Style::from_ui(ui, look.font_size, &st.settings).zoomed(look.zoom).with_lists(look.lists);
    let colors = ChangeColors::new(ui);
    let preview = build_preview(st, view, key, style, &colors);
    if let Some(view) = st.notes_ui.history.as_mut() {
        view.preview = Some(preview);
    }
}

fn build_preview(st: &AppState, view: &HistoryView, key: PreviewKey, style: Style, colors: &ChangeColors) -> Preview {
    let format = key.3;
    let note_text = st.open_note.as_ref().map_or("", |n| n.text.as_str());
    let read = |i: usize| st.notes.version_text(&view.rel, &view.versions[i]);
    let (text, base) = match view.selected {
        None => (Ok(note_text.to_owned()), view.versions.len().checked_sub(1).map(read)),
        Some(i) => (read(i), i.checked_sub(1).map(read)),
    };
    let text = match text {
        Ok(text) => text,
        Err(e) => {
            let message = format!("Could not read this version: {e}");
            let job = LayoutJob::simple(message.clone(), FontId::proportional(14.0), colors.removed_bar, f32::INFINITY);
            return Preview { key, text: String::new(), is_current_text: true, summary: message, job, marks: Vec::new(), layout: None };
        }
    };
    let is_current_text = text == note_text;
    let mut summary = match (&base, view.selected) {
        (None, None) => "No earlier version to compare with".to_string(),
        (None, Some(_)) => "The oldest version kept".to_string(),
        (Some(Err(e)), _) => format!("Could not read the version before it: {e}"),
        (Some(Ok(_)), _) => String::new(),
    };
    let (job, marks) = match base {
        Some(Ok(base)) if view.show_changes => {
            let shown = Shown::compare(&base, &text);
            summary = shown.summary(view.selected.is_none());
            let job = paint_changes(format.highlight(&shown.text, style, &[], None, &|_| false), &shown.byte_marks, colors);
            (job, shown.char_marks)
        }
        Some(Ok(base)) => {
            summary = Shown::compare(&base, &text).summary(view.selected.is_none());
            (format.highlight(&text, style, &[], None, &|_| false), Vec::new())
        }
        _ => (format.highlight(&text, style, &[], None, &|_| false), Vec::new()),
    };
    if is_current_text && view.selected.is_some() {
        summary = if summary.is_empty() { "Same text as now".into() } else { format!("{summary} \u{b7} same text as now") };
    }
    Preview { key, text, is_current_text, summary, job, marks, layout: None }
}

/// A version with the lines removed since the previous one interleaved.
struct Shown {
    text: String,
    byte_marks: Vec<(Range<usize>, Change)>,
    char_marks: Vec<(Range<usize>, Change)>,
    added: usize,
    removed: usize,
}

impl Shown {
    fn compare(base: &str, text: &str) -> Self {
        let lines = diff::lines(base, text);
        let mut shown = Shown { text: String::with_capacity(text.len()), byte_marks: Vec::new(), char_marks: Vec::new(), added: 0, removed: 0 };
        let mut chars = 0;
        let count = lines.len();
        for (n, (change, line)) in lines.into_iter().enumerate() {
            let body = line.trim_end_matches(['\n', '\r']);
            let (byte_start, char_start) = (shown.text.len(), chars);
            shown.text.push_str(body);
            chars += body.chars().count();
            if change != Change::Same {
                shown.byte_marks.push((byte_start..shown.text.len(), change));
                shown.char_marks.push((char_start..chars, change));
                if change == Change::Added { shown.added += 1 } else { shown.removed += 1 }
            }
            if n + 1 < count || line.ends_with('\n') {
                shown.text.push('\n');
                chars += 1;
            }
        }
        shown
    }

    fn summary(&self, current: bool) -> String {
        let lines = |n: usize| if n == 1 { "1 line".to_string() } else { format!("{n} lines") };
        let since = if current { "since the last version" } else { "since the version before" };
        match (self.added, self.removed) {
            (0, 0) => format!("No changes {since}"),
            (a, 0) => format!("{} added {since}", lines(a)),
            (0, r) => format!("{} removed {since}", lines(r)),
            (a, r) => format!("{} added, {r} removed {since}", lines(a)),
        }
    }
}

struct ChangeColors {
    added: Color32,
    removed: Color32,
    added_bar: Color32,
    removed_bar: Color32,
    removed_text: Color32,
}

impl ChangeColors {
    fn new(ui: &egui::Ui) -> Self {
        let dark = ui.visuals().dark_mode;
        let (added_bar, removed_bar) = if dark {
            (Color32::from_rgb(63, 185, 80), Color32::from_rgb(248, 81, 73))
        } else {
            (Color32::from_rgb(26, 127, 55), Color32::from_rgb(207, 34, 46))
        };
        Self {
            added: added_bar.gamma_multiply(if dark { 0.28 } else { 0.16 }),
            removed: removed_bar.gamma_multiply(if dark { 0.24 } else { 0.13 }),
            added_bar,
            removed_bar,
            removed_text: ui.visuals().weak_text_color(),
        }
    }
}

/// Tint the marked byte ranges of a styled job: added lines get a green
/// background, removed lines a red one and a strike-through.
fn paint_changes(mut job: LayoutJob, marks: &[(Range<usize>, Change)], colors: &ChangeColors) -> LayoutJob {
    let sections = std::mem::take(&mut job.sections);
    job.sections.reserve(sections.len() + 2 * marks.len());
    let mut marks = marks.iter().peekable();
    for section in sections {
        let (mut start, end) = (section.byte_range.start.0, section.byte_range.end.0);
        while start < end {
            while marks.next_if(|(r, _)| r.end <= start).is_some() {}
            let next_mark = marks.peek().map(|(r, c)| (r.clone(), *c));
            let inside = next_mark.clone().filter(|(r, _)| r.start <= start);
            let stop = match (&inside, &next_mark) {
                (Some((r, _)), _) => r.end.min(end),
                (None, Some((r, _))) => r.start.min(end),
                (None, None) => end,
            };
            let mut format = section.format.clone();
            match inside.map(|(_, c)| c) {
                Some(Change::Added) => format.background = colors.added,
                Some(Change::Removed) => {
                    format.background = colors.removed;
                    format.color = colors.removed_text;
                    format.strikethrough = Stroke::new(1.0, colors.removed_text);
                }
                _ => {}
            }
            let leading_space = if start == section.byte_range.start.0 { section.leading_space } else { 0.0 };
            job.sections.push(LayoutSection { leading_space, byte_range: ByteIndex(start)..ByteIndex(stop), format });
            start = stop;
        }
    }
    job
}

fn preview(ui: &mut egui::Ui, st: &mut AppState) {
    let Some(view) = st.notes_ui.history.as_mut() else { return };
    let look = st.settings.note_look(st.notes.marks.own(&view.rel)).fitted(ui.ctx());
    let colors = ChangeColors::new(ui);
    let Some(preview) = view.preview.as_mut() else { return };
    egui::ScrollArea::vertical().id_salt("note_history_preview").auto_shrink([false, false]).show(ui, |ui| {
        // The same column as the editor.
        let place = look.place(ui.available_width());
        ui.add_space(place.top);
        ui.scope_builder(place.column(ui), |ui| {
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                let layout = laid_out(ui, preview, place.width);
                let response = ui.add(egui::Label::new(Arc::clone(&layout.galley)).selectable(true));
                let x = response.rect.left() - place.left.min(10.0);
                let top = response.rect.top();
                for (y0, y1, change) in &layout.bars {
                    let color = if *change == Change::Added { colors.added_bar } else { colors.removed_bar };
                    let bar = egui::Rect::from_min_max(egui::pos2(x, top + y0), egui::pos2(x + 3.0, top + y1));
                    if ui.is_rect_visible(bar) {
                        ui.painter().rect_filled(bar, 1.5, color);
                    }
                }
                ui.add_space(24.0);
            });
        });
    });
}

/// The preview's galley and margin marks for `width`, laid out once.
fn laid_out<'a>(ui: &egui::Ui, preview: &'a mut Preview, width: f32) -> &'a PreviewLayout {
    let ppp = ui.ctx().pixels_per_point();
    let fonts = crate::theme::font_generation();
    if preview.layout.as_ref().is_none_or(|l| l.width != width || l.pixels_per_point != ppp || l.fonts != fonts) {
        let mut job = preview.job.clone();
        job.wrap.max_width = width;
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        let bars = preview
            .marks
            .iter()
            .map(|(range, change)| {
                let a = galley.pos_from_cursor(CCursor::new(range.start));
                let b = galley.pos_from_cursor(CCursor::new(range.end));
                (a.top(), b.bottom().max(a.bottom()), *change)
            })
            .collect();
        preview.layout = Some(PreviewLayout { width, pixels_per_point: ppp, fonts, galley, bars });
    }
    preview.layout.as_ref().expect("laid out above")
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

fn apply(ui: &egui::Ui, st: &mut AppState, act: Act) {
    let Some(view) = st.notes_ui.history.as_mut() else { return };
    match act {
        Act::Select(selected) => view.selected = selected,
        Act::ToggleChanges => view.show_changes = !view.show_changes,
        Act::Close => st.notes_ui.history = None,
        Act::Copy => {
            if let Some(p) = &view.preview {
                ui.ctx().copy_text(p.text.clone());
                st.toast("Copied this version's text");
            }
        }
        Act::ShowFiles => match st.notes.history_location(&view.rel) {
            Ok(dir) => super::spawn_helper(st, super::open_command(&dir), "the version history folder"),
            Err(e) => st.toast_err(format!("Could not open the version history folder: {e}")),
        },
        Act::Clear => {
            let n = view.versions.len();
            let name = super::display_name(&view.rel).to_string();
            st.confirm = Some(Confirm {
                title: "Delete earlier versions?".into(),
                message: format!(
                    "{n} earlier version{} of \u{201c}{name}\u{201d} will be permanently deleted. The note itself stays as it is. This can't be undone.",
                    if n == 1 { "" } else { "s" }
                ),
                confirm_label: "Delete versions".into(),
                action: ConfirmAction::ClearNoteHistory(view.rel.clone()),
            });
        }
        Act::Restore => restore(st),
    }
}

fn restore(st: &mut AppState) {
    let Some(view) = st.notes_ui.history.as_ref() else { return };
    let Some(version) = view.selected.and_then(|i| view.versions.get(i)).cloned() else { return };
    let Some(note) = st.open_note.as_mut() else { return };
    match st.notes.restore_version(note, &version) {
        Ok(()) => {
            st.notes_ui.history = None;
            st.editor.on_note_opened();
            st.notes_ui.outline.stale = true;
            super::note_saved(st);
            // A note named after its first line follows the restored text.
            super::follow_first_line(st);
            let when = when_label(version.at, st.today);
            st.toast_ok(format!("Restored the version from {when}. The text it replaced is in the version history."));
        }
        Err(e) => st.toast_err(format!("Could not restore this version: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removed_lines_are_shown_between_the_version_lines() {
        let shown = Shown::compare("# Cells\nMitosis\nSummary", "# Cells\nMitosis has four phases\nSummary");
        assert_eq!(shown.text, "# Cells\nMitosis\nMitosis has four phases\nSummary");
        let marked: Vec<(&str, Change)> = shown.byte_marks.iter().map(|(r, c)| (&shown.text[r.clone()], *c)).collect();
        assert_eq!(marked, [("Mitosis", Change::Removed), ("Mitosis has four phases", Change::Added)]);
        assert_eq!(shown.char_marks[1].0, 16..39);
        assert_eq!(shown.summary(false), "1 line added, 1 removed since the version before");
        assert_eq!(Shown::compare("a", "a").summary(true), "No changes since the last version");
    }

    #[test]
    fn marks_split_styled_sections_without_losing_text() {
        let ctx = egui::Context::default();
        let mut job = None;
        let _ = ctx.run_ui(Default::default(), |ui| {
            let style = {
                let settings = crate::model::Settings::default();
                Style::from_ui(ui, settings.editor_font_size, &settings)
            };
            let shown = Shown::compare("**Bold** start\nkept", "**Bold** end\nkept");
            let colors = ChangeColors::new(ui);
            job = Some((paint_changes(markdown::highlight(&shown.text, style, &[], None), &shown.byte_marks, &colors), colors.added));
        });
        let (job, added) = job.unwrap();
        let mut covered = 0;
        for s in &job.sections {
            assert_eq!(s.byte_range.start.0, covered, "sections stay contiguous");
            covered = s.byte_range.end.0;
        }
        assert_eq!(covered, job.text.len());
        let end_line = job.text.find("**Bold** end").unwrap();
        let tinted = job.sections.iter().find(|s| s.byte_range.start.0 >= end_line).unwrap();
        assert_eq!(tinted.format.background, added);
        let kept = job.sections.last().unwrap();
        assert_eq!(kept.format.background, Color32::TRANSPARENT);
    }
}
