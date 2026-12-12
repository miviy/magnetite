//! Settings window. Pages are grouped in a sidebar (Personalize, Apps,
//! System) with a search field above them that finds any setting by its
//! name or by other words for it, and opens its page with the row marked.
//!
//! Every page is built from the same parts (`controls`): groups of rows on
//! cards, each row a label with help on hover and a reset arrow while it
//! differs from its default, and one control. Pages that have settings of
//! their own end with "Restore defaults…" for that page only.
//!
//! The window edits a copy of the settings and writes it back only when
//! something actually changed, so `settings_dirty` is never set just by
//! looking. Sliders use `SliderClamping::Edits` and drag values don't clamp
//! existing values, so merely displaying a widget can never rewrite a value
//! (egui's defaults would silently clamp/round on display).
//!
//! Transient UI state (the search text, the archive listing, the
//! new-location text, a zoom value being dragged) lives in egui temp memory
//! and is dropped as soon as the window closes, so nothing stays in RAM
//! while settings are hidden.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::NaiveDateTime;
use eframe::egui::{self, Align, Layout, RichText};

use crate::model::{Id, List, Priority, Settings, Status, Task, TaskStore};
use crate::state::AppState;
use crate::storage::{self, Storage};
use crate::theme::{self, Palette};
use crate::widgets;

mod apps;
mod controls;
mod fonts;
mod general;
mod mcp;
mod notes;
mod pages;
mod shortcuts;
mod updates;
#[cfg(test)]
mod tests_window;

pub use shortcuts::capture as capture_shortcut;

/// A page of Settings. The order, names and icons are in `pages`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingsTab {
    #[default]
    General,
    Appearance,
    Fonts,
    /// What the window shows: sections, the top bar and the sidebars.
    Layout,
    Tasks,
    Calendar,
    Notes,
    Focus,
    Notifications,
    Shortcuts,
    Mcp,
    /// "Data & storage": the data folder, exports and archived tasks.
    Advanced,
    Updates,
}

pub fn open_focus(st: &mut AppState) {
    open_tab(st, SettingsTab::Focus);
}

/// Open Settings at `tab`.
pub fn open_tab(st: &mut AppState, tab: SettingsTab) {
    st.settings_tab = tab;
    st.settings_tab_asked = true;
    st.show_settings = true;
}

/// Most recent archived tasks listed in the archive viewer.
const ARCHIVE_SHOWN: usize = 200;
/// Choices offered for the default reminder (minutes before a timed due date).
const REMINDER_CHOICES: [u32; 5] = [5, 10, 15, 30, 60];
/// Windows narrower than this list the pages in a menu above the page.
/// Wide enough that, beside the page list, controls keep their full width.
const SIDE_NAV_MIN_W: f32 = 640.0;

const OPEN_TAB_ID: &str = "tempo.settings.open";
const ARCHIVE_ID: &str = "tempo.settings.archive";
const DIR_INPUT_ID: &str = "tempo.settings.dir_input";
const ZOOM_ID: &str = "tempo.settings.zoom_pending";
const SEARCH_ID: &str = "tempo.settings.search";

fn temp_id(key: &str) -> egui::Id {
    egui::Id::new(key)
}

/// One archived task as listed in the viewer (only what is displayed).
#[derive(Clone, Debug, PartialEq)]
struct ArchivedRow {
    record_index: usize,
    id: Id,
    title: String,
    list: Id,
    completed: Option<NaiveDateTime>,
}

/// The archive listing, loaded once when opened.
#[derive(Clone, Debug, Default)]
struct ArchiveView {
    /// Newest first, at most [`ARCHIVE_SHOWN`].
    rows: Vec<ArchivedRow>,
    /// Number of tasks in the archive file.
    total: usize,
    error: Option<String>,
}

/// Work that needs `&mut AppState`, collected while drawing.
#[derive(Default)]
struct Pending {
    open_folder: bool,
    copy_path: bool,
    apply_dir: Option<String>,
    reset_dir: bool,
    export: bool,
    test_notification: bool,
    toggle_archive: bool,
    /// (archived id, reopen as not done)
    restore: Option<(ArchivedRow, bool)>,
    shortcuts: bool,
    /// Add a font file, or check one again.
    font: Option<fonts::FontRequest>,
    update: Option<updates::Request>,
}

pub fn show(ctx: &egui::Context, st: &mut AppState) {
    // A font file chosen while the window was open still counts if it closed.
    take_font_pick(st);
    if !st.show_settings {
        forget_temp_state(ctx);
        return;
    }
    let previous_tab = ctx.data(|d| d.get_temp::<SettingsTab>(temp_id(OPEN_TAB_ID)));
    if previous_tab.is_none() {
        ctx.memory_mut(|m| {
            if let Some(id) = m.focused() { m.surrender_focus(id); }
        });
    }

    let mut s = st.settings.clone();
    let mut pending = Pending::default();
    let mut jump = controls::Jump::default();
    let mut open = true;
    let mut tab = st.settings_tab;
    let mut recording = st.recording_shortcut.take();
    let mut query = ctx.data(|d| d.get_temp::<String>(temp_id(SEARCH_ID))).unwrap_or_default();
    if std::mem::take(&mut st.settings_tab_asked) {
        query.clear();
    }
    egui::Window::new("Settings")
        .fade_in(false)
        .fade_out(false)
        .open(&mut open)
        .default_size([780.0, 580.0])
        .min_size([300.0, 160.0])
        .collapsible(false)
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(ctx.content_rect().center())
        .show(ctx, |ui| {
            let pal = theme::palette(ui, &s);
            let side_navigation = ui.available_width() >= SIDE_NAV_MIN_W;
            let mut enter = false;
            if side_navigation {
                egui::Panel::left("settings_pages")
                    .exact_size(186.0)
                    .resizable(false)
                    .frame(egui::Frame::NONE.inner_margin(egui::Margin { right: 10, top: 4, ..Default::default() }))
                    .show(ui, |ui| {
                        enter = search_field(ui, &mut query, f32::INFINITY);
                        egui::ScrollArea::vertical().id_salt("settings_pages_scroll").auto_shrink([false, false]).show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for (heading, list) in pages::NAV {
                                ui.add_space(10.0);
                                ui.label(RichText::new(heading).small().strong().color(ui.visuals().weak_text_color()));
                                for &page in list {
                                    let mark = widgets::NavMark::Icon(page.icon(), None);
                                    let selected = tab == page && query.trim().is_empty();
                                    if widgets::nav_row(ui, selected, mark, page.label(), None, 0.0, pal.accent).clicked() {
                                        tab = page;
                                        query.clear();
                                    }
                                }
                            }
                        });
                    });
            } else {
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("settings_page_menu")
                        .selected_text(tab.label())
                        .width(150.0)
                        .show_ui(ui, |ui| {
                            for page in SettingsTab::all() {
                                if ui.selectable_label(tab == page, page.label()).clicked() {
                                    tab = page;
                                    query.clear();
                                }
                            }
                        });
                    enter = search_field(ui, &mut query, ui.available_width());
                });
                ui.add_space(4.0);
            }
            let inset = egui::Margin { left: if side_navigation { 18 } else { 2 }, right: 4, ..Default::default() };
            egui::Frame::NONE.inner_margin(inset).show(ui, |ui| {
                if !query.trim().is_empty() {
                    search_results(ui, &query, enter, &s, &mut jump);
                    return;
                }
                controls::page_header(ui, tab.label(), tab.about());
                egui::ScrollArea::vertical().id_salt(tab).auto_shrink([false, false]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    let defaults = Settings::default();
                    match tab {
                        SettingsTab::General => {
                            let keys = st.keymap.hint(crate::shortcuts::Action::Help);
                            pending.shortcuts = general::general(ui, &mut s, &defaults, &keys);
                        }
                        SettingsTab::Appearance => general::appearance(ui, &mut s, &defaults, st.integrated_title_bar),
                        SettingsTab::Fonts => {
                            let page = fonts::FontPage { problems: &st.font_problems, failed: &st.font_failed_files, choosing: st.font_pick.is_some() };
                            pending.font = fonts::page(ui, &mut s, &defaults, page);
                        }
                        SettingsTab::Layout => general::layout(ui, &mut s, &defaults, &mut jump),
                        SettingsTab::Tasks => apps::tasks(ui, &mut s, &defaults),
                        SettingsTab::Calendar => apps::calendar(ui, &mut s, &defaults, &mut jump),
                        SettingsTab::Notes => notes::page(ui, &mut s, &defaults),
                        SettingsTab::Focus => apps::focus(ui, &mut s, &defaults, &mut jump),
                        SettingsTab::Notifications => pending.test_notification = apps::notifications(ui, &mut s, &defaults, &mut jump),
                        SettingsTab::Shortcuts => shortcuts::page(ui, &mut s, &st.keymap, &mut recording),
                        SettingsTab::Mcp => mcp::page(ui, &mut s.mcp, &defaults.mcp, &pal, &st.storage.root),
                        SettingsTab::Advanced => {
                            let archive = ctx.data(|d| d.get_temp::<Arc<ArchiveView>>(temp_id(ARCHIVE_ID)));
                            data_section(ui, st, &pal, archive.as_deref(), &mut pending);
                        }
                        SettingsTab::Updates => pending.update = updates::page(ui, &mut s, &defaults, &st.updater, &pal),
                    }
                    if pages::has_restore(tab) && controls::restore_footer(ui, tab, pages::differs(tab, &s, &defaults)) {
                        pages::reset(tab, &mut s, &defaults);
                    }
                });
            });
        });
    if let Some((to, row)) = jump.to {
        tab = to;
        query.clear();
        if let Some(row) = row {
            controls::find_row(ctx, row);
        }
    }
    let saved_query = ctx.data(|d| d.get_temp::<String>(temp_id(SEARCH_ID)));
    if saved_query.as_deref().unwrap_or_default() != query {
        ctx.data_mut(|d| {
            if query.is_empty() {
                d.remove::<String>(temp_id(SEARCH_ID));
            } else {
                d.insert_temp(temp_id(SEARCH_ID), query);
            }
        });
    }
    if previous_tab != Some(tab) {
        ctx.data_mut(|d| {
            if previous_tab == Some(SettingsTab::Advanced) {
                d.remove::<Arc<ArchiveView>>(temp_id(ARCHIVE_ID));
            }
            if previous_tab == Some(SettingsTab::Mcp) {
                forget_mcp_state(d);
            }
            d.remove::<SettingsTab>(temp_id(controls::RESTORE_ID));
            d.insert_temp(temp_id(OPEN_TAB_ID), tab);
        });
    }
    st.settings_tab = tab;
    // Typing a shortcut ends with the page it started on.
    st.recording_shortcut = recording.filter(|_| open && tab == SettingsTab::Shortcuts);
    if s != st.settings {
        if s.sidebar_width != st.settings.sidebar_width {
            ctx.data_mut(|d| d.remove::<egui::containers::panel::PanelState>(egui::Id::new("sidebar")));
        }
        st.settings = s;
        st.settings_dirty = true;
        st.sync_keymap();
        ctx.request_repaint();
    }
    st.show_settings = open;
    run_pending(ctx, st, pending);
}

/// The search field above the pages. Escape clears it. Returns true when
/// Enter was pressed in it (open the first result).
fn search_field(ui: &mut egui::Ui, query: &mut String, width: f32) -> bool {
    let response = ui.add(
        egui::TextEdit::singleline(query)
            .id_salt("settings_search")
            .hint_text("Search settings")
            .char_limit(80)
            .desired_width(width),
    );
    let response = response.on_hover_text("Find a setting by its name or what it does");
    let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        query.clear();
    }
    enter
}

/// What a search found: each setting with its page and group. Clicking one
/// (or Enter for the first) opens its page with the row marked.
fn search_results(ui: &mut egui::Ui, query: &str, enter: bool, s: &Settings, jump: &mut controls::Jump) {
    let found = pages::search(query);
    let about = match found.len() {
        0 => format!("Nothing matches \u{201c}{}\u{201d}. Try another word, such as \u{201c}dark\u{201d} or \u{201c}reminder\u{201d}.", query.trim()),
        1 => "1 setting found. Press Enter to open it.".to_owned(),
        n => format!("{n} settings found. Press Enter to open the first."),
    };
    controls::page_header(ui, "Search", &about);
    if found.is_empty() {
        return;
    }
    egui::ScrollArea::vertical().id_salt("settings_search_results").auto_shrink([false, false]).show(ui, |ui| {
        controls::card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (i, entry) in found.iter().enumerate() {
                let place = if entry.group.is_empty() || entry.group == entry.label {
                    entry.tab.label().to_owned()
                } else {
                    format!("{} \u{203a} {}", entry.tab.label(), entry.group)
                };
                if result_row(ui, entry.tab.icon(), entry.label, &place).clicked() || (i == 0 && enter) {
                    jump.to = Some((entry.tab, pages::row_to_mark(entry, s)));
                }
            }
        });
    });
}

/// One search result: the setting's name, and under it where it is.
fn result_row(ui: &mut egui::Ui, icon: crate::icons::Icon, label: &str, place: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 40.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{label}, {place}")));
    if ui.is_rect_visible(rect) {
        let v = ui.visuals();
        let painter = ui.painter();
        if response.hovered() || response.has_focus() {
            painter.rect_filled(rect.expand2(egui::vec2(6.0, 0.0)), 6, v.widgets.hovered.weak_bg_fill);
        }
        let weak = v.weak_text_color();
        crate::icons::paint(painter, egui::pos2(rect.left() + 9.0, rect.center().y), icon, weak);
        let x = rect.left() + 28.0;
        let width = (rect.right() - x).max(10.0);
        let name = painter.layout(label.to_owned(), egui::TextStyle::Body.resolve(ui.style()), v.text_color(), width);
        let at = painter.layout(place.to_owned(), egui::TextStyle::Small.resolve(ui.style()), weak, width);
        painter.galley(egui::pos2(x, rect.top() + 4.0), name, v.text_color());
        painter.galley(egui::pos2(x, rect.bottom() - 4.0 - at.size().y), at, weak);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Use the font file the chooser returned, once it has.
fn take_font_pick(st: &mut AppState) {
    let Some(pick) = st.font_pick.as_ref() else { return };
    let Some(result) = pick.poll() else { return };
    let purpose = pick.purpose.clone();
    st.font_pick = None;
    match result.and_then(|checked| match checked {
        Some(checked) => crate::fonts::apply_check(&mut st.settings.fonts, purpose, checked),
        None => Ok(false),
    }) {
        Ok(true) => {
            st.settings_dirty = true;
            // A file that passed again with the same stamp leaves the
            // settings as they were, yet can now be used.
            st.fonts_stale = true;
        }
        Ok(false) => {}
        Err(e) => st.toast_err(e),
    }
}

/// Drop everything the window keeps in temp memory (called while closed).
fn forget_temp_state(ctx: &egui::Context) {
    if ctx.data(|d| d.get_temp::<SettingsTab>(temp_id(OPEN_TAB_ID)).is_some()) {
        ctx.data_mut(|d| {
            d.remove::<SettingsTab>(temp_id(OPEN_TAB_ID));
            d.remove::<Arc<ArchiveView>>(temp_id(ARCHIVE_ID));
            d.remove::<Option<DataFolderEdit>>(temp_id(DIR_INPUT_ID));
            d.remove::<f32>(temp_id(ZOOM_ID));
            d.remove::<String>(temp_id(SEARCH_ID));
            d.remove::<SettingsTab>(temp_id(controls::RESTORE_ID));
            d.remove::<(String, f64, bool)>(temp_id(controls::HIGHLIGHT_ID));
            d.remove::<String>(temp_id(shortcuts::QUERY_ID));
            d.remove::<bool>(temp_id(shortcuts::ONLY_CONFLICTS_ID));
            forget_mcp_state(d);
        });
    }
}

fn forget_mcp_state(d: &mut egui::util::IdTypeMap) {
    d.remove::<Arc<mcp::Setup>>(temp_id(mcp::SETUP_ID));
    d.remove::<(egui::Id, f64)>(temp_id(mcp::COPIED_ID));
}

// ===========================================================================
// Sections
// ===========================================================================

fn section(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::CollapsingHeader::new(RichText::new(title).font(theme::bold(15.0))).default_open(true).show(ui, |ui| {
        ui.add_space(2.0);
        add(ui);
        ui.add_space(4.0);
    });
}

fn note(ui: &mut egui::Ui, pal: &Palette, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).small().color(pal.muted)).wrap());
}

fn hex(c: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

/// Zoom changes rescale the whole UI, so a value being dragged is kept
/// aside and applied when the mouse button is released (otherwise the
/// slider would move under the pointer while dragging).
fn zoom_slider(ui: &mut egui::Ui, zoom: &mut f32) -> egui::Response {
    let id = temp_id(ZOOM_ID);
    let shown = (*zoom * 100.0).round().clamp(20.0, 500.0);
    let mut pct = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(shown);
    ui.spacing_mut().slider_width = (controls::control_w(ui) - 60.0).max(40.0);
    let response = ui.add(egui::Slider::new(&mut pct, 20.0..=500.0)
        .step_by(5.0).fixed_decimals(0).suffix("%").clamping(egui::SliderClamping::Edits));
    if (pct - shown).abs() < 0.01 {
        if ui.data(|d| d.get_temp::<f32>(id).is_some()) {
            ui.data_mut(|d| d.remove::<f32>(id));
        }
    } else if ui.input(|i| i.pointer.any_down()) {
        ui.data_mut(|d| d.insert_temp(id, pct));
    } else {
        *zoom = (pct / 100.0).clamp(0.2, 5.0);
        ui.data_mut(|d| d.remove::<f32>(id));
    }
    response
}

fn plural_days(v: f64) -> String {
    let n = v.round() as i64;
    if n == 1 {
        "1 day".to_string()
    } else {
        format!("{n} days")
    }
}

/// Parse "12", "12 days", "never" (= 0).
fn parse_days(s: &str) -> Option<f64> {
    let s = s.trim().to_ascii_lowercase();
    if s == "never" || s == "off" {
        return Some(0.0);
    }
    let digits = s.trim_end_matches(|c: char| c.is_alphabetic()).trim();
    digits.parse::<u32>().ok().map(f64::from)
}

fn reminder_label(m: Option<u32>) -> String {
    match m {
        None => "None".to_string(),
        Some(60) => "1 hour before".to_string(),
        Some(m) if m >= 60 && m.is_multiple_of(60) => format!("{} hours before", m / 60),
        Some(m) => format!("{m} minutes before"),
    }
}

fn data_section(ui: &mut egui::Ui, st: &AppState, pal: &Palette, archive: Option<&ArchiveView>, pending: &mut Pending) {
    section(ui, "Data", |ui| {
        let root = st.storage.root.display().to_string();
        ui.label("Current data folder");
        ui.add(egui::Label::new(RichText::new(&root).monospace()).selectable(true).wrap());
        ui.horizontal(|ui| {
            if ui.button("Open data folder").on_hover_text("Show it in your file manager").clicked() {
                pending.open_folder = true;
            }
            if ui.button("Copy path").clicked() {
                pending.copy_path = true;
            }
        });

        egui::CollapsingHeader::new("Change location\u{2026}").id_salt("tempo.settings.change_dir").show(ui, |ui| {
            let id = temp_id(DIR_INPUT_ID);
            // Take the form out before drawing: TextEdit needs mutable access
            // and egui widgets may lock the same context while they render.
            let mut form = ui.data_mut(|d| d.get_temp_mut_or_default::<Option<DataFolderEdit>>(id).take())
                .unwrap_or_else(DataFolderEdit::load);
            if let Some(error) = &form.read_error {
                ui.colored_label(pal.danger, error);
            } else {
                ui.label("Saved startup folder");
                ui.add(egui::Label::new(RichText::new(&form.saved).monospace()).selectable(true).wrap());
            }
            ui.horizontal(|ui| {
                ui.label("New folder");
                pending.reset_dir |= controls::reset_arrow(ui, "Startup folder", form.has_override || form.draft != form.saved);
            });
            let field = ui.add(egui::TextEdit::singleline(&mut form.draft)
                .hint_text("/full/path/to/folder").desired_width(f32::INFINITY));
            let edited = form.draft != form.saved;
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.horizontal(|ui| {
                if ui.add_enabled(edited, egui::Button::new("Apply")).clicked() || (edited && enter) {
                    pending.apply_dir = Some(form.draft.clone());
                }
            });
            note(ui, pal, "Folder changes apply after a restart. To take your tasks and notes with you: apply the new location, quit Magnetite so it saves everything, copy the current folder's contents to the new location, then start Magnetite again.");
            if let Some(warning) = form.launch_warning {
                ui.colored_label(pal.warn, warning);
            }
            ui.data_mut(|d| *d.get_temp_mut_or_default::<Option<DataFolderEdit>>(id) = Some(form));
        });

        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("\u{2b07} Export tasks to Markdown")
                .on_hover_text("Writes export-YYYY-MM-DD.md into the data folder, grouped by folder and list")
                .clicked()
            {
                pending.export = true;
            }
            let label = if archive.is_some() { "Hide archived tasks" } else { "Archived tasks\u{2026}" };
            if ui.add(egui::Button::selectable(archive.is_some(), label)).clicked() {
                pending.toggle_archive = true;
            }
        });
        if let Some(view) = archive {
            archive_list(ui, st, pal, view, pending);
        }
    });
}

fn archive_list(ui: &mut egui::Ui, st: &AppState, pal: &Palette, view: &ArchiveView, pending: &mut Pending) {
    egui::Frame::new()
        .fill(pal.card)
        .stroke(egui::Stroke::new(1.0, pal.border))
        .corner_radius(8)
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if let Some(e) = &view.error {
                ui.label(RichText::new(format!("Could not read the archive: {e}")).color(pal.danger));
                return;
            }
            if view.rows.is_empty() {
                ui.label(RichText::new("No archived tasks yet.").color(pal.muted));
                return;
            }
            let caption = if view.total > view.rows.len() {
                format!("The {} most recent of {} archived tasks", view.rows.len(), view.total)
            } else if view.total == 1 {
                "1 archived task".to_string()
            } else {
                format!("{} archived tasks", view.total)
            };
            ui.label(RichText::new(caption).small().color(pal.muted));
            let row_h = ui.spacing().interact_size.y + 2.0;
            egui::ScrollArea::vertical()
                .id_salt("tempo.settings.archive_rows")
                .max_height(240.0)
                .auto_shrink([false, true])
                .show_rows(ui, row_h, view.rows.len(), |ui, range| {
                    for row in view.rows.get(range).unwrap_or_default() {
                        archive_row(ui, st, pal, row, row_h, pending);
                    }
                });
        });
}

fn archive_row(ui: &mut egui::Ui, st: &AppState, pal: &Palette, row: &ArchivedRow, row_h: f32, pending: &mut Pending) {
    let size = egui::vec2(ui.available_width(), row_h);
    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
        let reopen = ui.add(egui::Button::new(RichText::new("\u{21ba} Reopen").small())).on_hover_text(
            "Put it back in its list as a task to do",
        );
        if reopen.clicked() {
            pending.restore = Some((row.clone(), true));
        }
        let restore = ui.add(egui::Button::new(RichText::new("Restore").small())).on_hover_text(
            "Put it back as a completed task. It is archived again at the next start if it is older \
             than the auto-archive setting.",
        );
        if restore.clicked() {
            pending.restore = Some((row.clone(), false));
        }
        if let Some(c) = row.completed {
            ui.label(RichText::new(widgets::friendly_date(c.date(), st.today)).small().color(pal.muted));
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let list = st.store.list(row.list).map_or("(deleted list)", |l| l.name.as_str());
            let tip = match row.completed {
                Some(c) => format!("{}\nList: {list}\nCompleted {}", row.title, c.format("%Y-%m-%d %H:%M")),
                None => format!("{}\nList: {list}", row.title),
            };
            ui.add(egui::Label::new(&row.title).truncate()).on_hover_text(tip);
        });
    });
}

// ===========================================================================
// Actions
// ===========================================================================

fn run_pending(ctx: &egui::Context, st: &mut AppState, p: Pending) {
    if let Some(request) = p.font.filter(|_| st.font_pick.is_none()) {
        st.font_pick = Some(match request {
            fonts::FontRequest::Add(area) => crate::fonts::start_pick(ctx.clone(), &st.settings.fonts, area),
            fonts::FontRequest::Check(path) => crate::fonts::start_check(ctx.clone(), path.into()),
        });
    }
    if p.open_folder {
        if let Err(e) = crate::reminders::open_in_file_manager(&st.storage.root) {
            st.toast_err(format!("Could not open the folder: {e}"));
        }
    }
    if p.copy_path {
        ctx.copy_text(st.storage.root.display().to_string());
        st.toast("Path copied");
    }
    if p.reset_dir {
        match storage::reset_data_dir() {
            Ok(()) => {
                ctx.data_mut(|d| d.remove::<Option<DataFolderEdit>>(temp_id(DIR_INPUT_ID)));
                st.toast_ok("Restored the default startup folder");
            }
            Err(e) => st.toast_err(format!("Could not reset the startup folder: {e}")),
        }
    } else if let Some(text) = p.apply_dir {
        apply_data_dir(ctx, st, &text);
    }
    if p.export {
        export_tasks(st);
    }
    if p.test_notification {
        crate::reminders::notify("\u{23f0} Test notification", "Reminders from Magnetite will look like this.");
        st.toast("Test notification sent");
    }
    if p.toggle_archive {
        let id = temp_id(ARCHIVE_ID);
        if ctx.data(|d| d.get_temp::<Arc<ArchiveView>>(id).is_some()) {
            ctx.data_mut(|d| d.remove::<Arc<ArchiveView>>(id));
        } else {
            let view = Arc::new(load_archive(&st.storage));
            ctx.data_mut(|d| d.insert_temp(id, view));
        }
    }
    if let Some((row, reopen)) = p.restore {
        restore_archived(st, &row, reopen);
        let view = Arc::new(load_archive(&st.storage));
        ctx.data_mut(|d| d.insert_temp(temp_id(ARCHIVE_ID), view));
    }
    if p.shortcuts {
        st.show_shortcuts = true;
    }
    match p.update {
        Some(updates::Request::Check) => st.updater.check(false),
        Some(updates::Request::Install) => st.updater.install(),
        Some(updates::Request::Cancel) => st.updater.cancel(),
        // Closing saves everything first; the new version opens after it.
        Some(updates::Request::Restart) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        Some(updates::Request::ReleaseNotes(r)) => {
            if let Err(e) = crate::updates::open_release_notes(r) { st.toast_err(e); }
        }
        Some(updates::Request::DownloadPage) => {
            if let Err(e) = crate::feeds::open_link(&crate::updates::releases_page()) { st.toast_err(e); }
        }
        None => {}
    }
}

fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Validate the text typed as a new data location. Accepts surrounding
/// quotes (pasted paths) and a leading `~` for the home folder; requires an
/// absolute path that differs from the current one.
fn resolve_new_data_dir(input: &str, current: &Path, home: Option<&Path>) -> Result<PathBuf, String> {
    let mut s = input.trim();
    for q in ['"', '\''] {
        if s.len() >= 2 && s.starts_with(q) && s.ends_with(q) {
            s = s[1..s.len() - 1].trim();
        }
    }
    if s.is_empty() {
        return Err("Enter the full path of a folder".to_string());
    }
    let path = match s.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            let home = home.ok_or_else(|| "Could not find your home folder; enter a full path".to_string())?;
            home.join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(s),
    };
    if !path.is_absolute() {
        return Err(format!("\u{201c}{s}\u{201d} is not a full path (it must start from the drive or root folder)"));
    }
    if path == current {
        return Err("That is already the data folder".to_string());
    }
    Ok(path)
}

/// Loaded only while the location editor is in use. Keeps filesystem and
/// environment lookups out of the settings render loop.
#[derive(Clone)]
struct DataFolderEdit {
    saved: String,
    draft: String,
    has_override: bool,
    read_error: Option<String>,
    launch_warning: Option<&'static str>,
}

impl DataFolderEdit {
    fn load() -> Self {
        let configured = storage::configured_data_dir();
        let read_error = configured.as_ref().err().map(|e| format!("Could not read the saved folder: {e}"));
        let path = configured.unwrap_or_default();
        // An unreadable saved pointer is still an override the user can reset.
        let has_override = path.is_some() || read_error.is_some();
        let saved = path.unwrap_or_else(storage::default_data_dir).display().to_string();
        let launch_warning = if std::env::args_os().skip(1).any(|arg| arg == "--data-dir") {
            Some("--data-dir overrides the saved folder for this launch.")
        } else if std::env::var_os("MAGNETITE_DIR").is_some_and(|v| !v.is_empty()) {
            Some("MAGNETITE_DIR overrides the saved folder while it is set.")
        } else if std::env::var_os("TEMPO_DIR").is_some_and(|v| !v.is_empty()) {
            Some("TEMPO_DIR overrides the saved folder while it is set.")
        } else {
            None
        };
        Self { draft: saved.clone(), saved, has_override, read_error, launch_warning }
    }
}

fn apply_data_dir(ctx: &egui::Context, st: &mut AppState, text: &str) {
    let configured = match storage::configured_data_dir() {
        Ok(path) => path.unwrap_or_else(storage::default_data_dir),
        // An undecodable pointer can be replaced; startup falls back to the default.
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => storage::default_data_dir(),
        Err(error) => {
            st.toast_err(format!("Could not read the saved data folder: {error}"));
            return;
        }
    };
    let path = match resolve_new_data_dir(text, &configured, home_dir().as_deref()) {
        Ok(p) => p,
        Err(e) => {
            st.toast_err(e);
            return;
        }
    };
    if path.exists() && !path.is_dir() {
        st.toast_err(format!("{} is a file, not a folder", path.display()));
        return;
    }
    if let Err(e) = std::fs::create_dir_all(&path) {
        st.toast_err(format!("Could not create {}: {e}", path.display()));
        return;
    }
    if let Err(e) = storage::set_data_dir(&path) {
        st.toast_err(format!("Could not save the new location: {e}"));
        return;
    }
    st.toast_ok(format!("Saved {} as the startup folder.", path.display()));
    ctx.data_mut(|d| d.remove::<Option<DataFolderEdit>>(temp_id(DIR_INPUT_ID)));
}

fn export_tasks(st: &mut AppState) {
    let md = export_markdown(&st.store);
    let path = st.storage.root.join(format!("export-{}.md", st.today.format("%Y-%m-%d")));
    match storage::atomic_write(&path, md.as_bytes()) {
        Ok(()) => {
            let n = st.store.tasks.len();
            let tasks = if n == 1 { "1 task".to_string() } else { format!("{n} tasks") };
            st.toast_ok(format!("Exported {tasks} to {}", path.display()));
        }
        Err(e) => st.toast_err(format!("Export failed: {e}")),
    }
}

/// Stream the archive keeping only the newest [`ARCHIVE_SHOWN`] rows.
fn load_archive(storage: &Storage) -> ArchiveView {
    let mut ring: VecDeque<ArchivedRow> = VecDeque::with_capacity(ARCHIVE_SHOWN.min(64));
    let mut total = 0usize;
    let res = storage.for_each_archived(|t| {
        total += 1;
        push_recent(&mut ring, ArchivedRow { record_index: total - 1, id: t.id, title: t.title, list: t.list, completed: t.completed }, ARCHIVE_SHOWN);
    });
    ArchiveView { rows: ring.into_iter().rev().collect(), total, error: res.err().map(|e| e.to_string()) }
}

/// Push onto a ring that keeps at most `cap` newest items.
fn push_recent<T>(ring: &mut VecDeque<T>, item: T, cap: usize) {
    if cap == 0 {
        return;
    }
    if ring.len() == cap {
        ring.pop_front();
    }
    ring.push_back(item);
}

/// Move an archived task back into the store. The store is saved *before*
/// the record is removed from the archive. The restored task remembers the
/// record's fingerprint, so a retry after an interrupted cleanup finishes the
/// removal without inserting a second task, even if the task was edited.
fn restore_archived(st: &mut AppState, row: &ArchivedRow, reopen: bool) {
    let mut found = None;
    let mut index = 0;
    // A restored copy may itself have been archived again at a later start.
    let mut archived_copies = std::collections::HashMap::new();
    if let Err(e) = st.storage.for_each_archived_record(|task, record| {
        if let Some(from) = task.restored_from {
            archived_copies.insert(from, (task.clone(), record.to_vec()));
        }
        if index == row.record_index && task.id == row.id && task.title == row.title
            && task.completed == row.completed && task.list == row.list
        {
            found = Some((task, record.to_vec()));
        }
        index += 1;
    }) {
        st.toast_err(format!("Could not read the archive: {e}"));
        return;
    }
    let Some((original, record)) = found else {
        st.toast_err("That archive entry is no longer in this position. The list has been refreshed.");
        return;
    };
    let key = storage::record_fingerprint(&record);
    let now = st.now;
    let reopen_task = |task: &mut Task| {
        task.snoozed_until = None;
        task.status = Status::Todo;
        task.completed = None;
        if task.reminder.is_some_and(|at| at <= now) {
            task.reminder_fired = true;
        }
    };
    let title = widgets::ellipsize(&original.title, 40);
    let already_saved = st.store.tasks.iter().position(|t| t.restored_from == Some(key));
    if let Some((copy, copy_record)) = archived_copies.remove(&key).filter(|_| already_saved.is_none()) {
        // Restored before, then archived again with any edits.
        if reopen {
            // Bring back the edited copy, reopened, then drop both records.
            let mut task = copy;
            if st.store.list(task.list).is_none() {
                task.list = st.store.inbox_id();
            }
            reopen_task(&mut task);
            if st.store.task(task.id).is_some() || st.store.list(task.id).is_some() || st.store.folder(task.id).is_some() {
                task.id = st.store.alloc_id();
            }
            let id = task.id;
            st.store.next_id = st.store.next_id.max(id.saturating_add(1));
            st.store.tasks.push(task);
            st.store.dirty = true;
            if let Err(e) = st.save_tasks() {
                st.store.delete_task(id);
                st.toast_err(format!("Could not restore: {e}"));
                return;
            }
            let cleaned = st.storage.remove_from_archive(&copy_record).and_then(|_| st.storage.remove_from_archive(&record));
            match cleaned {
                Ok(_) => st.toast_ok(format!("Restored \u{201c}{title}\u{201d} with your changes")),
                Err(e) => st.toast_err(format!("Restored \u{201c}{title}\u{201d}, but it is still listed in the archive: {e}")),
            }
            return;
        }
        // Otherwise only the original record is left to clean up.
        match st.storage.remove_from_archive(&record) {
            Ok(_) => st.toast_ok(format!("\u{201c}{title}\u{201d} was already restored; it is archived again with your changes")),
            Err(e) => st.toast_err(format!("Could not update the archive: {e}")),
        }
        return;
    }
    let inserted_id = if let Some(pos) = already_saved {
        if reopen {
            reopen_task(&mut st.store.tasks[pos]);
            st.store.dirty = true;
        }
        None
    } else {
        let mut task = original;
        if st.store.list(task.list).is_none() {
            task.list = st.store.inbox_id();
        }
        if reopen {
            reopen_task(&mut task);
        }
        task.restored_from = Some(key);
        let id = task.id;
        // Old workspaces can contain different tasks under one ID.
        let occupied = id == 0 || id == Id::MAX || st.store.task(id).is_some()
            || st.store.list(id).is_some() || st.store.folder(id).is_some();
        task.id = if occupied { st.store.alloc_id() } else { id };
        let new_id = task.id;
        st.store.next_id = st.store.next_id.max(new_id.saturating_add(1));
        st.store.tasks.push(task);
        st.store.dirty = true;
        Some(new_id)
    };
    if let Err(e) = st.save_tasks() {
        if let Some(id) = inserted_id { st.store.delete_task(id); }
        st.toast_err(format!("Could not restore: {e}"));
        return;
    }
    // A retry after a failed cleanup may also find the task's archived copy:
    // it is already active, so the copy goes too.
    let leftover = archived_copies.remove(&key).map(|(_, copy_record)| copy_record);
    let cleaned = leftover
        .map_or(Ok(()), |copy_record| st.storage.remove_from_archive(&copy_record))
        .and_then(|_| st.storage.remove_from_archive(&record));
    match cleaned {
        Ok(_) => st.toast_ok(format!("Restored \u{201c}{title}\u{201d}")),
        Err(e) => st.toast_err(format!("Restored \u{201c}{title}\u{201d}, but it is still listed in the archive: {e}")),
    }
}

// ===========================================================================
// Markdown export
// ===========================================================================

/// Replace control characters (newlines in hand-edited data) with spaces.
fn one_line(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().trim().to_string()
}

fn lowercase_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// All tasks as Markdown: top-level lists first (`##`), then each folder
/// (`##`) with its lists (`###`), in sidebar order. Each task is a checkbox
/// line with its metadata, followed by indented subtasks and notes.
pub fn export_markdown(store: &TaskStore) -> String {
    let mut out = String::with_capacity(64 + store.tasks.len() * 80);
    out.push_str("# Magnetite tasks\n");
    for l in store.lists_in(None) {
        write_list(&mut out, store, l, "##");
    }
    for f in store.folders_sorted() {
        let _ = write!(out, "\n## {}\n", one_line(&f.name));
        let lists = store.lists_in(Some(f.id));
        if lists.is_empty() {
            out.push_str("\n_No lists_\n");
        }
        for l in lists {
            write_list(&mut out, store, l, "###");
        }
    }
    out
}

fn write_list(out: &mut String, store: &TaskStore, list: &List, heading: &str) {
    let _ = write!(out, "\n{heading} {}\n\n", one_line(&list.name));
    let mut tasks: Vec<&Task> = store.tasks.iter().filter(|t| t.list == list.id).collect();
    if tasks.is_empty() {
        out.push_str("_No tasks_\n");
        return;
    }
    tasks.sort_by_key(|t| (t.is_done(), t.order, t.id));
    for t in tasks {
        write_task(out, t);
    }
}

fn write_task(out: &mut String, t: &Task) {
    let _ = write!(out, "- [{}] {}", if t.is_done() { 'x' } else { ' ' }, one_line(&t.title));
    let mut meta: Vec<String> = Vec::new();
    if let Some(d) = t.due {
        match t.due_time {
            Some(tm) => meta.push(format!("due {} {}", d.format("%Y-%m-%d"), tm.format("%H:%M"))),
            None => meta.push(format!("due {}", d.format("%Y-%m-%d"))),
        }
    }
    if let Some(s) = t.start {
        meta.push(format!("starts {}", s.format("%Y-%m-%d")));
    }
    match t.status {
        Status::Doing => meta.push("in progress".to_string()),
        Status::Waiting => meta.push("waiting".to_string()),
        Status::Todo | Status::Done => {}
    }
    if t.priority != Priority::None {
        meta.push(format!("{} priority", t.priority.label().to_lowercase()));
    }
    if t.important {
        meta.push("important".to_string());
    }
    if let Some(r) = t.recurrence {
        meta.push(format!("repeats {}", lowercase_first(&r.describe())));
    }
    if let Some(m) = t.estimate_min {
        meta.push(format!("~{}", crate::quickadd::format_minutes(m)));
    }
    if let (true, Some(c)) = (t.is_done(), t.completed) {
        meta.push(format!("done {}", c.format("%Y-%m-%d")));
    }
    if !meta.is_empty() {
        out.push_str(" (");
        out.push_str(&meta.join(", "));
        out.push(')');
    }
    for tag in &t.tags {
        let tag: String = one_line(tag).chars().map(|c| if c.is_whitespace() { '-' } else { c }).collect();
        if !tag.is_empty() {
            let _ = write!(out, " #{tag}");
        }
    }
    out.push('\n');
    for s in &t.subtasks {
        let _ = writeln!(out, "  - [{}] {}", if s.done { 'x' } else { ' ' }, one_line(&s.title));
    }
    if !t.notes.trim().is_empty() {
        for line in t.notes.trim_end().lines() {
            let line = line.trim_end();
            if line.is_empty() {
                out.push_str("  >\n");
            } else {
                let _ = writeln!(out, "  > {line}");
            }
        }
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{RecurUnit, Recurrence, Subtask};
    use chrono::{NaiveDate, NaiveTime};

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn export_groups_by_folder_and_list() {
        let mut s = TaskStore::with_defaults();
        let inbox = s.inbox_id();
        let school = s.add_folder("School");
        let math = s.add_list("Math", Some(school));
        s.add_folder("Empty folder");
        let _empty_list = s.add_list("Errands", None);

        let a = s.add_task(inbox, "Buy milk");
        let b = s.add_task(math, "Problem set 3");
        {
            let t = s.task_mut(b).unwrap();
            t.due = Some(d(2026, 11, 20));
            t.due_time = NaiveTime::from_hms_opt(17, 0, 0);
            t.priority = Priority::High;
            t.important = true;
            t.tags = vec!["math".into(), "two words".into()];
            t.recurrence = Some(Recurrence::simple(1, RecurUnit::Week));
            t.estimate_min = Some(90);
            t.subtasks = vec![Subtask { title: "Q1".into(), done: true }, Subtask { title: "Q2".into(), done: false }];
            t.notes = "Line one\n\nLine three\n".into();
            t.status = Status::Doing;
        }
        let c = s.add_task(math, "Old quiz");
        s.set_status(c, Status::Done);
        s.task_mut(c).unwrap().completed = d(2026, 11, 18).and_hms_opt(9, 0, 0);
        s.task_mut(a).unwrap().start = Some(d(2026, 11, 25));

        let md = export_markdown(&s);
        let expected = "# Magnetite tasks\n\
            \n## Inbox\n\n\
            - [ ] Buy milk (starts 2026-11-25)\n\
            \n## Errands\n\n\
            _No tasks_\n\
            \n## School\n\
            \n### Math\n\n\
            - [ ] Problem set 3 (due 2026-11-20 17:00, in progress, high priority, important, repeats every week, ~1h 30m) #math #two-words\n\
            \x20 - [x] Q1\n\
            \x20 - [ ] Q2\n\
            \x20 > Line one\n\
            \x20 >\n\
            \x20 > Line three\n\
            - [x] Old quiz (done 2026-11-18)\n\
            \n## Empty folder\n\
            \n_No lists_\n";
        assert_eq!(md, expected);
    }

    #[test]
    fn export_is_safe_with_odd_text() {
        let mut s = TaskStore::with_defaults();
        let inbox = s.inbox_id();
        let id = s.add_task(inbox, "x");
        s.task_mut(id).unwrap().title = "multi\nline\ttitle".into();
        let md = export_markdown(&s);
        assert!(md.contains("- [ ] multi line title\n"));
        assert_eq!(md.lines().filter(|l| l.starts_with("- [")).count(), 1);
    }

    #[test]
    fn helpers() {
        assert_eq!(hex([94, 129, 244]), "#5E81F4");
        assert_eq!(plural_days(1.0), "1 day");
        assert_eq!(plural_days(0.0), "0 days");
        assert_eq!(plural_days(14.0), "14 days");
        assert_eq!(parse_days("30"), Some(30.0));
        assert_eq!(parse_days(" 7 days "), Some(7.0));
        assert_eq!(parse_days("Never"), Some(0.0));
        assert_eq!(parse_days("abc"), None);
        assert_eq!(parse_days("-3"), None);
        assert_eq!(reminder_label(None), "None");
        assert_eq!(reminder_label(Some(15)), "15 minutes before");
        assert_eq!(reminder_label(Some(60)), "1 hour before");
        assert_eq!(reminder_label(Some(120)), "2 hours before");
        assert_eq!(lowercase_first("Every week"), "every week");
        assert_eq!(lowercase_first(""), "");
        assert_eq!(one_line("  a\nb  "), "a b");
    }

    #[test]
    fn ring_keeps_newest() {
        let mut ring = VecDeque::new();
        for i in 0..10 {
            push_recent(&mut ring, i, 3);
        }
        assert_eq!(ring.iter().copied().collect::<Vec<_>>(), vec![7, 8, 9]);
        let mut none = VecDeque::new();
        push_recent(&mut none, 1, 0);
        assert!(none.is_empty());
    }

    #[test]
    fn new_data_dir_validation() {
        let (cur, home) = if cfg!(windows) {
            (PathBuf::from(r"C:\Users\me\Documents\Magnetite"), PathBuf::from(r"C:\Users\me"))
        } else {
            (PathBuf::from("/home/me/Documents/Magnetite"), PathBuf::from("/home/me"))
        };
        let h = Some(home.as_path());
        assert!(resolve_new_data_dir("", &cur, h).is_err());
        assert!(resolve_new_data_dir("   ", &cur, h).is_err());
        assert!(resolve_new_data_dir("relative/dir", &cur, h).is_err());
        assert!(resolve_new_data_dir("\"\"", &cur, h).is_err());
        assert_eq!(resolve_new_data_dir("~/Sync/Magnetite", &cur, h), Ok(home.join("Sync/Magnetite")));
        assert_eq!(resolve_new_data_dir("~", &cur, h), Ok(home.join("")));
        assert!(resolve_new_data_dir("~other/x", &cur, h).is_err(), "~user is not expanded");
        assert!(resolve_new_data_dir("~/x", &cur, None).is_err());
        assert_eq!(
            resolve_new_data_dir(&cur.display().to_string(), &cur, h),
            Err("That is already the data folder".to_string())
        );
        if !cfg!(windows) {
            assert_eq!(resolve_new_data_dir("  '/mnt/My Data'  ", &cur, h), Ok(PathBuf::from("/mnt/My Data")));
            assert_eq!(resolve_new_data_dir("\"/tmp/x\"", &cur, h), Ok(PathBuf::from("/tmp/x")));
        }
    }

    fn tmp_storage(tag: &str) -> (Storage, PathBuf) {
        let dir = std::env::temp_dir().join(format!("tempo-settings-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (Storage::new(dir.clone()), dir)
    }

    #[test]
    fn archive_listing_keeps_most_recent() {
        let (storage, dir) = tmp_storage("archive");
        let empty = load_archive(&storage);
        assert!(empty.rows.is_empty() && empty.total == 0 && empty.error.is_none());
        let tasks: Vec<Task> = (1..=(ARCHIVE_SHOWN as u64 + 5)).map(|i| Task::new(i, 1, format!("t{i}"))).collect();
        storage.append_archive(&tasks).unwrap();
        let view = load_archive(&storage);
        assert_eq!(view.total, ARCHIVE_SHOWN + 5);
        assert_eq!(view.rows.len(), ARCHIVE_SHOWN);
        assert_eq!(view.rows[0].id, ARCHIVE_SHOWN as u64 + 5, "newest first");
        assert_eq!(view.rows.last().map(|r| r.id), Some(6));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn old_archive_rows_with_the_same_id_restore_independently() {
        let (storage, dir) = tmp_storage("reused-ids");
        let mut st = AppState::new(storage);
        let inbox = st.store.inbox_id();
        let first = Task::new(90, inbox, "Old homework");
        let second = Task::new(90, inbox, "New homework");
        st.storage.append_archive(&[first, second]).unwrap();
        let newest = load_archive(&st.storage).rows.remove(0);
        restore_archived(&mut st, &newest, false);
        assert_eq!(st.store.task(90).unwrap().title, "New homework");
        let older = load_archive(&st.storage).rows.remove(0);
        restore_archived(&mut st, &older, false);
        assert!(st.store.tasks.iter().any(|t| t.id != 90 && t.title == "Old homework"));
        assert_eq!(load_archive(&st.storage).total, 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restore_moves_task_back() {
        let dir = std::env::temp_dir().join(format!("tempo-settings-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut st = AppState::new(Storage::new(dir.clone()));
        st.toasts.clear();
        let mut done = Task::new(500, st.store.inbox_id(), "Old essay");
        done.status = Status::Done;
        done.completed = d(2025, 1, 1).and_hms_opt(8, 0, 0);
        let other = Task::new(501, st.store.inbox_id(), "Other");
        st.storage.append_archive(&[done.clone(), other]).unwrap();

        let row = load_archive(&st.storage).rows.into_iter().find(|row| row.id == 500).unwrap();
        restore_archived(&mut st, &row, true);
        let t = st.store.tasks.iter().find(|t| t.title == "Old essay").expect("restored");
        assert_eq!((t.status, t.completed), (Status::Todo, None));
        assert!(!st.store.dirty, "saved before the archive is rewritten");
        let left = load_archive(&st.storage);
        assert_eq!(left.rows.iter().map(|r| r.id).collect::<Vec<_>>(), vec![501]);

        // Simulate interruption after tasks.json was committed but before
        // archive.jsonl was cleaned up. A second restore must keep one task.
        st.storage.append_archive(std::slice::from_ref(&done)).unwrap();
        let row = load_archive(&st.storage).rows.into_iter().find(|row| row.id == 500).unwrap();
        restore_archived(&mut st, &row, true);
        assert_eq!(st.store.tasks.iter().filter(|task| task.id == 500).count(), 1);
        assert!(st.store.next_id > 500);

        let row = load_archive(&st.storage).rows.into_iter().find(|row| row.id == 501).unwrap();
        restore_archived(&mut st, &row, false);
        assert!(st.store.tasks.iter().any(|t| t.title == "Other"));
        assert_eq!(load_archive(&st.storage).total, 0);

        restore_archived(&mut st, &row, false);
        assert!(st.toasts.last().is_some_and(|t| t.text.contains("no longer")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn interrupted_restore_resumes_after_the_task_was_edited_and_honors_reopen() {
        let (storage, dir) = tmp_storage("restore-resume");
        let mut st = AppState::new(storage);
        let mut done = Task::new(700, st.store.inbox_id(), "Lab report");
        done.status = Status::Done;
        done.completed = d(2025, 2, 1).and_hms_opt(9, 0, 0);
        st.storage.append_archive(std::slice::from_ref(&done)).unwrap();
        let row = load_archive(&st.storage).rows.remove(0);
        restore_archived(&mut st, &row, false);
        // The cleanup is interrupted: the record is still archived.
        st.storage.append_archive(std::slice::from_ref(&done)).unwrap();
        st.store.task_mut(700).unwrap().title = "Lab report (edited)".into();
        st.storage.save_tasks(&mut st.store).unwrap();
        let row = load_archive(&st.storage).rows.remove(0);
        restore_archived(&mut st, &row, true);
        let restored: Vec<&Task> = st.store.tasks.iter().filter(|t| t.title.starts_with("Lab report")).collect();
        assert_eq!(restored.len(), 1, "no second copy");
        assert_eq!(restored[0].status, Status::Todo, "Reopen applies to the saved copy");
        assert_eq!(load_archive(&st.storage).total, 0);
        // An unrelated task with identical fields does not block a restore.
        let mut twin = Task::new(701, st.store.inbox_id(), "Quiz");
        twin.status = Status::Done;
        st.store.tasks.push(twin.clone());
        st.storage.append_archive(std::slice::from_ref(&twin)).unwrap();
        let row = load_archive(&st.storage).rows.remove(0);
        restore_archived(&mut st, &row, false);
        assert_eq!(st.store.tasks.iter().filter(|t| t.title == "Quiz").count(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_restored_copy_archived_again_is_not_restored_twice() {
        let (storage, dir) = tmp_storage("restore-rearchived");
        let mut st = AppState::new(storage);
        let mut done = Task::new(800, st.store.inbox_id(), "Essay");
        done.status = Status::Done;
        st.storage.append_archive(std::slice::from_ref(&done)).unwrap();
        let row = load_archive(&st.storage).rows.remove(0);
        restore_archived(&mut st, &row, false);
        // Cleanup was interrupted, then a later start archived the edited copy.
        st.storage.append_archive(std::slice::from_ref(&done)).unwrap();
        let mut copy = st.store.delete_task(800).unwrap();
        copy.title = "Essay (edited)".into();
        st.storage.append_archive(std::slice::from_ref(&copy)).unwrap();
        st.storage.save_tasks(&mut st.store).unwrap();
        let row = load_archive(&st.storage).rows.into_iter().find(|r| r.title == "Essay").unwrap();
        restore_archived(&mut st, &row, false);
        assert!(st.store.tasks.iter().all(|t| !t.title.starts_with("Essay")));
        let left = load_archive(&st.storage);
        assert_eq!(left.rows.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Essay (edited)"]);
        // With Reopen instead, the edited copy comes back as a Todo.
        st.storage.append_archive(std::slice::from_ref(&done)).unwrap();
        let row = load_archive(&st.storage).rows.into_iter().find(|r| r.title == "Essay").unwrap();
        restore_archived(&mut st, &row, true);
        let back: Vec<&Task> = st.store.tasks.iter().filter(|t| t.title.starts_with("Essay")).collect();
        assert_eq!(back.len(), 1);
        assert_eq!((back[0].title.as_str(), back[0].status), ("Essay (edited)", Status::Todo));
        assert_eq!(load_archive(&st.storage).total, 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sanitize_keeps_values_the_ui_can_produce() {
        let s = Settings {
            zoom: 0.5,
            editor_font_size: 28.0,
            editor_max_width: 1600.0,
            autosave_secs: 0.5,
            pomodoro_work_min: 180,
            pomodoro_short_break_min: 60,
            pomodoro_long_break_min: 120,
            pomodoro_long_every: 12,
            auto_urgent_days: 14,
            auto_archive_days: 365,
            ..Settings::default()
        };
        assert_eq!(storage::sanitize_settings(s.clone()), s);
        let s2 = Settings { zoom: 2.0, editor_font_size: 10.0, editor_max_width: 500.0, autosave_secs: 10.0, ..Settings::default() };
        assert_eq!(storage::sanitize_settings(s2.clone()), s2);
    }
}
