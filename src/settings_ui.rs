//! Settings dialog. Pages are grouped in a sidebar (Personalize, Apps,
//! System) with a search field above them that finds any setting by its
//! name or by other words for it, and opens its page with the row marked.
//!
//! The centered modal owns input while open. Only its sidebar and active
//! page scroll. Every page uses the same rows and controls from `controls`.
//! Pages with settings of their own end with "Restore defaults…" for that page.
//!
//! The dialog edits a copy of the settings and writes it back only when
//! something actually changed, so `settings_dirty` is never set just by
//! looking. Sliders use `SliderClamping::Edits` and drag values don't clamp
//! existing values, so merely displaying a widget can never rewrite a value
//! (egui's defaults would silently clamp/round on display).
//!
//! Search results, the archive listing and other temporary state are
//! dropped once the dialog finishes fading out.

use std::fmt::Write as _;
use std::sync::Arc;

use eframe::egui::{self, Align, Layout, RichText};

use crate::icons::{self, Icon};
use crate::model::{List, Priority, Settings, Status, Task, TaskStore};
use crate::state::AppState;
use crate::storage;
#[cfg(test)]
use crate::storage::Storage;
use crate::theme::{self, Palette};
use crate::widgets;

mod apps;
mod archive_ui;
mod bar;
mod controls;
mod file_names;
mod fonts;
mod general;
mod item;
mod mcp;
mod notes;
pub(crate) mod options;
mod pages;
mod shortcuts;
mod updates;

pub use mcp::Pick as PictureFolderPick;
pub(crate) use controls::{order_list, ListEdit};
pub use updates::ask as ask_about_backups;
#[cfg(test)]
mod tests_window;

pub use file_names::State as FileNamesState;
pub use item::{show_item, Item};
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
    CommandBar,
    Notifications,
    Shortcuts,
    Mcp,
    /// "Data & storage": the data folder, exports and the archive.
    Advanced,
    Archive,
    Updates,
}

pub fn open_trash_settings(ctx: &egui::Context, st: &mut AppState) {
    open_tab(st, SettingsTab::Advanced);
    controls::find_row(ctx, "Auto-delete after");
}

pub fn open_counter_settings(ctx: &egui::Context, st: &mut AppState) {
    open_tab(st, SettingsTab::Notes);
    controls::find_row(ctx, "Word count");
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

/// How early an automatic reminder can come: minutes before a due time, and
/// days before a due date.
const REMINDER_CHOICES: [u32; 11] = [0, 5, 10, 15, 30, 60, 120, 180, 1440, 2 * 1440, 7 * 1440];
const DAY_REMINDER_CHOICES: [u32; 5] = [0, 1, 2, 3, 7];
/// Windows narrower than this list the pages in a menu above the page.
/// Wide enough that, beside the page list, controls keep their full width.
const SIDE_NAV_MIN_W: f32 = 640.0;

const MODAL_ID: &str = "tempo.settings.modal";
const OPEN_TAB_ID: &str = "tempo.settings.open";
const CLOSE_ID: &str = "tempo.settings.close";
/// Keep the controls close to their labels even on a large display.
const MAX_SIZE: egui::Vec2 = egui::vec2(1040.0, 784.0);
const ARCHIVE_ID: &str = "tempo.settings.archive";
const ZOOM_ID: &str = "tempo.settings.zoom_pending";
const SEARCH_ID: &str = "tempo.settings.search";

fn temp_id(key: &str) -> egui::Id {
    egui::Id::new(key)
}

/// Only search the index when the text changes, including during a fade.
#[derive(Clone, Default)]
struct Search {
    query: String,
    results: Vec<pages::Entry>,
}

/// Work that needs `&mut AppState`, collected while drawing.
#[derive(Default)]
struct Pending {
    open_folder: Option<std::path::PathBuf>,
    copy_path: bool,
    /// Move or change the Magnetite folder (a dialog).
    change_folder: bool,
    /// Run the welcome again.
    welcome: bool,
    export: bool,
    /// Rename every file in the style chosen.
    rename: Option<crate::notes::restyle::Request>,
    test_notification: bool,
    open_archive: bool,
    open_trash: bool,
    /// Add a font file, or check one again.
    font: Option<fonts::FontRequest>,
    update: Option<updates::Request>,
}

pub fn show(ctx: &egui::Context, st: &mut AppState) {
    // A font file chosen while the window was open still counts if it closed.
    take_font_pick(st);
    let previous_tab = ctx.data(|d| d.get_temp::<SettingsTab>(temp_id(OPEN_TAB_ID)));
    if !st.show_settings && previous_tab.is_none() {
        return;
    }

    let id = temp_id(MODAL_ID);
    if previous_tab.is_none() {
        ctx.memory_mut(|m| {
            if let Some(id) = m.focused() { m.surrender_focus(id); }
        });
        // Start closed even the first time. egui only repaints during the transition.
        ctx.animate_bool_with_time(id, false, 0.0);
    }
    let duration = if st.settings.reduce_motion || st.welcome.is_some() {
        0.0
    } else if st.show_settings {
        0.14
    } else {
        0.09
    };
    let progress = ctx.animate_bool_with_time(id, st.show_settings, duration);
    if !st.show_settings && progress == 0.0 {
        st.file_names_ui.fresh();
        forget_temp_state(ctx);
        return;
    }

    let mut s = st.settings.clone();
    let mut pending = Pending::default();
    let mut jump = controls::Jump::default();
    let mut tab = st.settings_tab;
    let mut recording = st.recording_shortcut.take();
    let mut search = ctx.data_mut(|d| d.remove_temp::<Search>(temp_id(SEARCH_ID))).unwrap_or_default();
    if std::mem::take(&mut st.settings_tab_asked) {
        search.query.clear();
    }
    let open = dialog(ctx, st.show_settings, progress, |ui| {
        let pal = theme::palette(ui, &s);
        let wide = ui.available_width() >= SIDE_NAV_MIN_W;
        let (enter, close) = navigation(ui, &pal, wide, &mut tab, &mut search);
        let inset = page_inset(wide);
        let margin = egui::Margin { left: inset, right: inset - 12, top: 0, bottom: 8 };
        egui::Frame::NONE.inner_margin(margin).show(ui, |ui| {
            let searching = !search.query.trim().is_empty();
            let scroll_id = if searching { temp_id(SEARCH_ID) } else { egui::Id::new(tab) };
            egui::ScrollArea::vertical().id_salt(scroll_id).auto_shrink([false, false]).show(ui, |ui| {
                ui.set_max_width((ui.available_width() - 12.0).max(0.0));
                ui.spacing_mut().item_spacing.y = 6.0;
                if searching {
                    search_results(ui, &search, enter, &s, &mut jump);
                    return;
                }
                let defaults = Settings::default();
                match tab {
                    SettingsTab::General => general::general(ui, &mut s, &defaults),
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
                    SettingsTab::CommandBar => bar::page(ui, st, &mut s, &defaults, &mut jump),
                    SettingsTab::Notifications => pending.test_notification = apps::notifications(ui, &mut s, &defaults, &mut jump),
                    SettingsTab::Shortcuts => shortcuts::page(ui, &mut s, &st.keymap, &mut recording),
                    SettingsTab::Mcp => {
                        if let Some(why) = mcp::page(ui, &mut s.mcp, &defaults.mcp, &pal, &st.storage.root, &mut st.picture_folder_pick) {
                            st.toast_err(why);
                        }
                    }
                    SettingsTab::Advanced => {
                        let mut names = std::mem::take(&mut st.file_names_ui);
                        data_section(ui, st, &mut names, &mut s, &defaults, &mut pending);
                        st.file_names_ui = names;
                    }
                    SettingsTab::Archive => archive_ui::page(ui, st),
                    SettingsTab::Updates => {
                        let data = updates::Data { folder: &st.storage.root, locked: st.folder_chosen.locked_reason() };
                        pending.update = updates::page(ui, &mut s, &defaults, &st.updater, &mut st.backups, data, &pal);
                    }
                }
                if pages::has_restore(tab) && controls::restore_footer(ui, tab, pages::differs(tab, &s, &defaults)) {
                    pages::reset(tab, &mut s, &defaults);
                }
                ui.add_space(20.0);
            });
        });
        close
    });
    if let Some((to, row)) = jump.to {
        tab = to;
        search.query.clear();
        if let Some(row) = row {
            controls::find_row(ctx, row);
        }
    }
    if !search.query.is_empty() {
        ctx.data_mut(|d| d.insert_temp(temp_id(SEARCH_ID), search));
    }
    if !st.show_settings {
        return; // A closing dialog can paint, but can't apply edits or run actions.
    }
    if !open {
        ctx.request_repaint();
    }
    if previous_tab != Some(tab) {
        if tab == SettingsTab::Updates {
            st.backups.refresh();
        }
        ctx.data_mut(|d| {
            if previous_tab == Some(SettingsTab::Archive) {
                d.remove::<archive_ui::View>(temp_id(ARCHIVE_ID));
            }
            if previous_tab == Some(SettingsTab::Appearance) {
                d.remove::<(&'static str, String)>(temp_id(general::IMPORT_ID));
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

/// Draw a non-movable, viewport-sized dialog. Returns whether it should stay open.
fn dialog(ctx: &egui::Context, open: bool, progress: f32, contents: impl FnOnce(&mut egui::Ui) -> bool) -> bool {
    let id = temp_id(MODAL_ID);
    let style = ctx.global_style();
    let dark = style.visuals.dark_mode;
    let frame = egui::Frame::window(&style).fill(theme::colors(dark).base).inner_margin(0);
    let viewport = ctx.content_rect().size();
    let size = (viewport - egui::Vec2::splat(40.0)).max(egui::Vec2::ZERO).min(MAX_SIZE);
    let opacity = egui::emath::easing::quadratic_out(progress);
    // Center using this frame's size. A center anchor uses the previous frame's
    // dimensions, which makes the dialog jump when resizing or changing zoom.
    let offset = (viewport - size) * 0.5 + egui::vec2(0.0, 6.0 * (1.0 - opacity));
    let area = egui::Modal::default_area(id)
        .default_size(size)
        .anchor(egui::Align2::LEFT_TOP, offset)
        .constrain(false)
        .fade_in(false);
    let backdrop = egui::Color32::from_black_alpha(if dark { 120 } else { 75 });
    let modal = egui::Modal::new(id)
        .area(area)
        .backdrop_color(backdrop.gamma_multiply(opacity))
        .frame(frame.multiply_with_opacity(opacity))
        .show(ctx, |ui| {
            // Only the viewport determines the bounds, never the page or its scroll position.
            let inner = (size - frame.total_margin().sum()).max(egui::Vec2::ZERO);
            let (_, bounds) = ui.allocate_space(inner);
            let mut body = ui.new_child(egui::UiBuilder::new().max_rect(bounds));
            body.shrink_clip_rect(bounds);
            if !open {
                body.disable();
            }
            body.set_opacity(opacity);
            contents(&mut body)
        });
    // The app routes Escape to focused fields, menus and shortcut recording first.
    !modal.inner && (modal.any_popup_open || !modal.backdrop_response.clicked())
}

/// Match the page title and controls on either side of the sidebar breakpoint.
fn page_inset(wide: bool) -> i8 {
    if wide { 32 } else { 16 }
}

/// Keep the page name and close button above the scroller. On small screens
/// the same row holds the page menu and search instead of a separate sidebar.
fn navigation(ui: &mut egui::Ui, pal: &Palette, wide: bool, tab: &mut SettingsTab, search: &mut Search) -> (bool, bool) {
    let mut enter = wide && sidebar(ui, pal, tab, search);
    let margin = egui::Margin { left: page_inset(wide), right: 16, top: 16, bottom: 16 };
    let header = egui::Frame::NONE.inner_margin(margin).show(ui, |ui| {
        let size = egui::vec2(ui.available_width(), icons::BUTTON_H);
        ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
            // Reserve the close button first, even with wide fonts or a long query.
            let close = icons::button_with_id(ui, temp_id(CLOSE_ID), Icon::Close, false, "Close Settings (Esc)");
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                if !wide {
                    controls::combo_box(ui, "settings_page_menu")
                        .selected_text(tab.label())
                        .width(150.0)
                        .show_ui(ui, |ui| {
                            for page in SettingsTab::all() {
                                if ui.selectable_label(*tab == page, page.label()).clicked() {
                                    *tab = page;
                                    search.query.clear();
                                }
                            }
                        });
                    enter = search_field(ui, search);
                } else if search.query.trim().is_empty() {
                    controls::page_header(ui, tab.label(), tab.about());
                } else {
                    controls::page_header(ui, "Search results", "Open a result to find it on its page");
                }
            });
            close.clicked()
        }).inner
    });
    let rect = header.response.rect;
    ui.painter().hline(rect.x_range(), rect.bottom(), theme::divider(pal.border));
    (enter, header.inner)
}

fn sidebar(ui: &mut egui::Ui, pal: &Palette, tab: &mut SettingsTab, search: &mut Search) -> bool {
    let round = theme::window_radius().round() as u8;
    let width = (ui.available_width() * 0.24).clamp(208.0, 236.0);
    let frame = egui::Frame::NONE
        .fill(theme::sidebar_fill(ui))
        .corner_radius(egui::CornerRadius { nw: round, sw: round, ne: 0, se: 0 })
        .inner_margin(egui::Margin { left: 12, right: 12, top: 16, bottom: 8 });
    egui::Panel::left("settings_pages")
        .exact_size(width)
        .resizable(false)
        .show_separator_line(false)
        .frame(frame)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(icons::BUTTON_H);
                ui.add_space(widgets::NAV_ICON_X);
                ui.label(RichText::new("Settings").font(theme::bold(18.0)).color(ui.visuals().strong_text_color()));
            });
            ui.add_space(4.0);
            let enter = search_field(ui, search);
            egui::ScrollArea::vertical().id_salt("settings_pages_scroll").auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let compact = ui.available_height() < 560.0;
                if ui.available_height() >= 620.0 {
                    ui.spacing_mut().item_spacing.y = 3.0;
                }
                let gap = if compact { 2.0 } else { 12.0 };
                for (heading, list) in pages::NAV {
                    ui.add_space(gap);
                    let (caption, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), if compact { 17.0 } else { 22.0 }), egui::Sense::hover());
                    ui.painter().text(caption.left_center() + egui::vec2(widgets::NAV_ICON_X, 0.0), egui::Align2::LEFT_CENTER,
                        heading, theme::bold(11.5), pal.muted);
                    for &page in list {
                        let mark = widgets::NavMark::Icon(page.icon(), None);
                        let selected = *tab == page && search.query.trim().is_empty();
                        if widgets::nav_row(ui, selected, mark, page.label(), None, 0.0, pal.accent).clicked() {
                            *tab = page;
                            search.query.clear();
                        }
                    }
                }
            });
            enter
        })
        .inner
}

/// The search field above the pages. Escape clears it. Returns true when
/// Enter was pressed in it (open the first result).
fn search_field(ui: &mut egui::Ui, search: &mut Search) -> bool {
    let id = egui::Id::new("settings_search");
    let response = widgets::search_field_as(ui, Some(id), &mut search.query, "Search settings", ui.available_width());
    if response.changed() {
        search.results = pages::search(&search.query);
    }
    let response = response.on_hover_text("Find a setting by its name or what it does");
    let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        search.query.clear();
    }
    enter
}

/// What a search found: each setting with its page and group. Clicking one
/// (or Enter for the first) opens its page with the row marked.
fn search_results(ui: &mut egui::Ui, search: &Search, enter: bool, s: &Settings, jump: &mut controls::Jump) {
    let found = &search.results;
    let about = match found.len() {
        0 => format!("Nothing matches \u{201c}{}\u{201d}. Try another word, such as \u{201c}dark\u{201d} or \u{201c}reminder\u{201d}.", search.query.trim()),
        1 => "1 setting found. Press Enter to open it.".to_owned(),
        n => format!("{n} settings found. Press Enter to open the first."),
    };
    ui.add_space(12.0);
    controls::muted(ui, &about);
    if found.is_empty() {
        return;
    }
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
                if entry.group == "Advanced colours" {
                    ui.data_mut(|d| d.insert_temp(egui::Id::new(general::ADVANCED_ID), true));
                }
            }
        }
    });
}

/// One search result: the setting's name, and under it where it is.
fn result_row(ui: &mut egui::Ui, icon: crate::icons::Icon, label: &str, place: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 48.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{label}, {place}")));
    if ui.is_rect_visible(rect) {
        let v = ui.visuals();
        let painter = ui.painter();
        if response.hovered() || response.has_focus() {
            painter.rect_filled(rect.expand2(egui::vec2(6.0, 0.0)), theme::radius(), v.widgets.hovered.weak_bg_fill);
        }
        let weak = v.weak_text_color();
        crate::icons::paint(painter, egui::pos2(rect.left() + 9.0, rect.center().y), icon, weak);
        let x = rect.left() + 28.0;
        let width = (rect.right() - x - 24.0).max(10.0);
        let line = |text: &str, style: egui::TextStyle, color| {
            let mut job = egui::text::LayoutJob::single_section(text.to_owned(), egui::TextFormat::simple(style.resolve(ui.style()), color));
            job.wrap = egui::text::TextWrapping::truncate_at_width(width);
            painter.layout_job(job)
        };
        let name = line(label, egui::TextStyle::Body, v.text_color());
        let at = line(place, egui::TextStyle::Small, weak);
        painter.galley(egui::pos2(x, rect.top() + 6.0), name, v.text_color());
        painter.galley(egui::pos2(x, rect.bottom() - 6.0 - at.size().y), at, weak);
        crate::icons::paint_sized(painter, rect.right_center() - egui::vec2(8.0, 0.0), crate::icons::Icon::Forward, weak, 12.0);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Use the font file the chooser returned, once it has.
pub(crate) fn take_font_pick(st: &mut AppState) {
    // The welcome shows its own copy of the fonts: the result waits for it
    // to close, so neither replaces the other.
    if st.welcome.is_some() {
        return;
    }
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

/// Drop transient data once, at the end of the close transition.
fn forget_temp_state(ctx: &egui::Context) {
    ctx.data_mut(|d| {
        d.remove::<SettingsTab>(temp_id(OPEN_TAB_ID));
        d.remove::<archive_ui::View>(temp_id(ARCHIVE_ID));
        d.remove::<f32>(temp_id(ZOOM_ID));
        d.remove::<(&'static str, String)>(temp_id(general::IMPORT_ID));
        d.remove::<Search>(temp_id(SEARCH_ID));
        d.remove::<SettingsTab>(temp_id(controls::RESTORE_ID));
        d.remove::<(String, f64, bool)>(temp_id(controls::HIGHLIGHT_ID));
        d.remove::<String>(temp_id(shortcuts::QUERY_ID));
        d.remove::<bool>(temp_id(shortcuts::ONLY_CONFLICTS_ID));
        forget_mcp_state(d);
    });
}

fn forget_mcp_state(d: &mut egui::util::IdTypeMap) {
    d.remove::<Arc<mcp::Setup>>(temp_id(mcp::SETUP_ID));
    d.remove::<(egui::Id, f64)>(temp_id(mcp::COPIED_ID));
    d.remove::<Arc<mcp::Calls>>(temp_id(mcp::CALLS_ID));
}

// ===========================================================================
// Sections
// ===========================================================================

/// Zoom changes rescale the whole UI, so a value being dragged is kept
/// aside and applied when the mouse button is released (otherwise the
/// slider would move under the pointer while dragging).
fn zoom_slider(ui: &mut egui::Ui, zoom: &mut f32) -> egui::Response {
    let id = temp_id(ZOOM_ID);
    let shown = (*zoom * 100.0).round().clamp(20.0, 500.0);
    let mut pct = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(shown);
    ui.spacing_mut().interact_size.x = 64.0;
    ui.spacing_mut().slider_width = (controls::control_w(ui) - 64.0 - ui.spacing().item_spacing.x).max(40.0);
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

/// Settings > Data & storage: autosave, the Magnetite folder and what is
/// saved where in it, exports and the archive.
fn data_section(ui: &mut egui::Ui, st: &AppState, names: &mut FileNamesState, s: &mut Settings, d: &Settings, pending: &mut Pending) {
    controls::group(ui, "Autosave", |ui| {
        let help = "Changes are saved this long after you make them; notes wait for a pause in typing. Everything also saves when you switch apps or quit.";
        controls::row(ui, "Autosave interval", Some(help), &mut s.autosave_secs, d.autosave_secs, |ui, v| {
            controls::number(ui, v, 0.2..=60.0, " s", 0.1)
        });
        if s.autosave_secs < 0.5 {
            controls::row_warning(ui, "Saves while you are still typing: many more writes to disk, which long notes feel.");
        } else if s.autosave_secs > 10.0 {
            controls::row_warning(ui, "If Magnetite or the computer stops suddenly, changes newer than this can be lost.");
        }
    });
    let called = |dir| st.storage.layout.name(dir);
    let about = format!(
        "Everything Magnetite keeps is in one folder: notes in {}, with {}, {}, {}, {} and {} beside them.",
        called(storage::NOTES_DIR),
        called(storage::TASKS_DIR),
        called(storage::CALENDAR_DIR),
        called(storage::SETTINGS_DIR),
        called(storage::EXPORTS_DIR),
        called(storage::ARCHIVE_DIR)
    );
    let locked = st.folder_chosen.locked_reason();
    controls::group_about(ui, "Magnetite folder", Some(&about), |ui| {
        let root = st.storage.root.display().to_string();
        controls::wide_row(ui, "Folder", None, false, |ui| {
            let field = ui.visuals().text_edit_bg_color();
            egui::Frame::new()
                .fill(field)
                .stroke(ui.visuals().widgets.inactive.bg_stroke)
                .corner_radius(theme::radius())
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::Label::new(RichText::new(&root).monospace()).selectable(true).wrap());
                });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if controls::button(ui, "Show folder").on_hover_text("Show it in your file manager").clicked() {
                    pending.open_folder = Some(st.storage.root.clone());
                }
                if controls::button(ui, "Copy path").clicked() {
                    pending.copy_path = true;
                }
            });
        });
        let help = "Move or copy everything to another place, or use another folder";
        controls::action_row(ui, "Move or change", Some(help), |ui| {
            let change = ui.add_enabled(locked.is_none(), egui::Button::new("Move or change\u{2026}").min_size(egui::vec2(0.0, controls::ROW_H)));
            let change = match &locked {
                Some(why) => change.on_disabled_hover_text(why.as_str()),
                None => change.on_hover_text(help),
            };
            if change.clicked() {
                pending.change_folder = true;
            }
            change
        });
        let help = "The setup shown the first time: folder, look and sections";
        controls::action_row(ui, "Welcome", Some(help), |ui| {
            let again = controls::button(ui, "Run again\u{2026}").on_hover_text(help);
            if again.clicked() {
                pending.welcome = true;
            }
            again
        });
    });
    if let Some(why) = &locked {
        controls::warning(ui, why);
    }

    let own = file_names::Own { layout: st.storage.layout, root: &st.storage.root, top: st.folder_chosen == crate::folder::Chosen::Saved };
    pending.rename = file_names::group(ui, names, &st.notes, &own, s);

    controls::group(ui, "Saved files", |ui| {
        let storage = &st.storage;
        let saved = |file: std::path::PathBuf, history: &str| {
            let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let when = match std::fs::metadata(&file).and_then(|m| m.modified()) {
                Ok(at) => {
                    let at = chrono::DateTime::<chrono::Local>::from(at).naive_local();
                    format!("Last saved {} in {name}.", crate::history::when_label(at, st.today).replacen("Today", "today", 1).replacen("Yesterday", "yesterday", 1))
                }
                Err(_) => format!("Nothing saved yet. It will be in {name}."),
            };
            format!("{when} Earlier versions are in {history}.")
        };
        let notes = format!("Each note is a file in {}. Earlier versions are in a hidden .history folder beside it.", called(storage::NOTES_DIR));
        let rows = [
            ("Notes", storage.notes_root(), notes),
            ("Tasks", storage.dir(storage::TASKS_DIR), saved(storage.tasks_path(), crate::history::tasks::FILE)),
            ("Calendar", storage.dir(storage::CALENDAR_DIR), saved(storage.calendar_path(), crate::history::events::FILE)),
        ];
        for (label, folder, help) in rows {
            controls::action_row(ui, label, Some(&help), |ui| {
                let show = controls::button(ui, "Show folder").on_hover_text(folder.display().to_string());
                if show.clicked() {
                    pending.open_folder = Some(folder);
                }
                show
            });
        }
    });

    controls::group(ui, "Trash", |ui| {
        let help = "Permanently deletes tasks, lists, notes, folders, events and calendars after this many days in the trash, including those already there. Enter 0 for Never.";
        controls::row(ui, "Auto-delete after", Some(help), &mut s.trash_retention_days, d.trash_retention_days, |ui, v| {
            ui.add(
                crate::textbox::Number(egui::DragValue::new(v)
                    .range(0..=3650)
                    .clamp_existing_to_range(false)
                    .speed(0.25)
                    .custom_formatter(|n, _| if n < 0.5 { "Never".into() } else { plural_days(n) })
                    .custom_parser(parse_days)),
            )
        });
        controls::action_row(ui, "Deleted items", Some("Restore them, or delete them for good"), |ui| {
            let open = controls::button(ui, "Open trash");
            pending.open_trash = open.clicked();
            open
        });
    });

    controls::group(ui, "Exports and archive", |ui| {
        let help = "Writes export-YYYY-MM-DD.md into the Exports folder, grouped by folder and list";
        controls::action_row(ui, "Export tasks", Some(help), |ui| {
            let export = controls::button(ui, "Export to Markdown").on_hover_text(help);
            if export.clicked() {
                pending.export = true;
            }
            export
        });
        controls::action_row(ui, "Manage archived items", Some("Browse archived items or move items by creation date"), |ui| {
            let open = controls::button(ui, "Open archive");
            pending.open_archive = open.clicked();
            open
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
    if let Some(folder) = p.open_folder {
        if let Err(e) = crate::reminders::open_in_file_manager(&folder) {
            st.toast_err(format!("Could not open the folder: {e}"));
        }
    }
    if p.copy_path {
        ctx.copy_text(st.storage.root.display().to_string());
        st.toast("Path copied");
    }
    if p.change_folder && st.folder_chosen.locked_reason().is_none() {
        st.folder_dialog = Some(Box::new(crate::welcome::FolderDialog::new(st.storage.root.clone())));
    }
    if p.welcome {
        let wizard = crate::welcome::Wizard::again(&st.settings, st.storage.root.clone(), st.folder_chosen.locked_reason());
        st.welcome = Some(Box::new(wizard));
        st.show_settings = false;
    }
    if p.rename.is_some() {
        st.rename_request = p.rename;
        st.show_settings = false;
    }
    if p.export {
        export_tasks(st);
    }
    if p.test_notification {
        crate::reminders::notify("\u{23f0} Test notification", "Reminders from Magnetite will look like this.");
        st.toast("Test notification sent");
    }
    if p.open_archive { open_tab(st, SettingsTab::Archive); }
    if p.open_trash {
        st.show_settings = false;
        crate::trash::dialog::open(st);
    }
    match p.update {
        Some(updates::Request::Check) => st.updater.check(false),
        // One question before each update, unless backups are off.
        Some(updates::Request::Install) => match st.updater.state() {
            crate::updates::State::Available(r) if st.settings.backup_before_update => st.backups.ask = Some(crate::updates::backup::Ask::Install(*r)),
            _ => st.updater.install(None),
        },
        Some(updates::Request::GoBack(saved)) => st.backups.ask = Some(crate::updates::backup::Ask::GoBack(saved)),
        Some(updates::Request::Restore(saved)) => {
            if let Err(e) = st.backups.ask_restore(saved, &st.storage.root) { st.toast_err(e); }
        }
        Some(updates::Request::ShowBackup(folder)) => {
            if let Err(e) = crate::reminders::open_in_file_manager(&folder) { st.toast_err(format!("Could not open the folder: {e}")); }
        }
        Some(updates::Request::ChooseBackupFolder) => {
            if st.backups.pick.is_none() {
                st.backups.pick = Some(crate::feeds::start_pick(ctx.clone(), crate::feeds::PickKind::Folder));
            }
        }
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

fn export_tasks(st: &mut AppState) {
    let md = export_markdown(&st.store);
    let path = st.storage.exports_dir().join(format!("export-{}.md", st.today.format("%Y-%m-%d")));
    match storage::atomic_write(&path, md.as_bytes()) {
        Ok(()) => {
            let n = st.store.tasks.len();
            let tasks = if n == 1 { "1 task".to_string() } else { format!("{n} tasks") };
            st.toast_ok(format!("Exported {tasks} to {}", path.display()));
        }
        Err(e) => st.toast_err(format!("Export failed: {e}")),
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
/// (`##`) with its lists (`###`), in sidebar order. The folders inside a list
/// are one heading level below it. Each task is a checkbox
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
    // Loose tasks, then each folder's under its own heading.
    for t in tasks.iter().filter(|t| t.folder.is_none()) {
        write_task(out, t);
    }
    for f in &list.folders {
        let mut tasks = tasks.iter().filter(|t| t.folder == Some(f.id)).peekable();
        if tasks.peek().is_some() {
            let _ = write!(out, "\n{heading}# {}\n\n", one_line(&f.name));
            tasks.for_each(|t| write_task(out, t));
        }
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
    fn export_puts_folders_inside_a_list_under_it() {
        let mut s = TaskStore::with_defaults();
        let inbox = s.inbox_id();
        let tests = s.add_task_folder(inbox, "Tests").unwrap();
        s.add_task_folder(inbox, "Empty").unwrap();
        s.add_task_in(crate::model::TaskPlace { list: inbox, folder: Some(tests) }, "Unit 1");
        s.add_task(inbox, "Loose");
        assert_eq!(export_markdown(&s), "# Magnetite tasks\n\n## Inbox\n\n- [ ] Loose\n\n### Tests\n\n- [ ] Unit 1\n");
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
        assert_eq!(plural_days(1.0), "1 day");
        assert_eq!(plural_days(0.0), "0 days");
        assert_eq!(plural_days(14.0), "14 days");
        assert_eq!(parse_days("30"), Some(30.0));
        assert_eq!(parse_days(" 7 days "), Some(7.0));
        assert_eq!(parse_days("Never"), Some(0.0));
        assert_eq!(parse_days("abc"), None);
        assert_eq!(parse_days("-3"), None);
        use crate::reminders::{day_lead_label, lead_label};
        assert_eq!(lead_label(None), "None");
        assert_eq!(lead_label(Some(0)), "When it's due");
        assert_eq!(lead_label(Some(15)), "15 minutes before");
        assert_eq!(lead_label(Some(120)), "2 hours before");
        assert_eq!(day_lead_label(Some(0)), "On the day");
        assert_eq!(day_lead_label(Some(7)), "7 days before");
        assert_eq!(lowercase_first("Every week"), "every week");
        assert_eq!(lowercase_first(""), "");
        assert_eq!(one_line("  a\nb  "), "a b");
    }

    fn tmp_storage(tag: &str) -> (Storage, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("tempo-settings-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (Storage::new(dir.clone()), dir)
    }

    fn load_archive(st: &AppState) -> Vec<crate::archive::Row> {
        crate::archive::browse(st, true).0
    }

    fn restore_archived(st: &mut AppState, row: &crate::archive::Row, reopen: bool) {
        let result = crate::archive::run(st, std::slice::from_ref(&row.key), true, reopen);
        for message in result.warnings { st.toast_err(message); }
    }

    #[test]
    fn archive_listing_includes_older_items_too() {
        let (storage, dir) = tmp_storage("archive");
        let st = AppState::new(storage);
        assert!(load_archive(&st).is_empty());
        let tasks: Vec<Task> = (1..=205).map(|i| Task::new(i, 1, format!("t{i}"))).collect();
        st.storage.append_archive(&tasks).unwrap();
        let view = load_archive(&st);
        assert_eq!(view.len(), 205);
        assert_eq!(view[0].title, "t205", "newest first");
        assert_eq!(view.last().unwrap().title, "t1");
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
        let newest = load_archive(&st).remove(0);
        restore_archived(&mut st, &newest, false);
        assert_eq!(st.store.task(90).unwrap().title, "New homework");
        let older = load_archive(&st).remove(0);
        restore_archived(&mut st, &older, false);
        assert!(st.store.tasks.iter().any(|t| t.id != 90 && t.title == "Old homework"));
        assert_eq!(load_archive(&st).len(), 0);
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

        let row = load_archive(&st).into_iter().find(|row| row.title == "Old essay").unwrap();
        restore_archived(&mut st, &row, true);
        let t = st.store.tasks.iter().find(|t| t.title == "Old essay").expect("restored");
        assert_eq!((t.status, t.completed), (Status::Todo, None));
        assert!(!st.store.dirty, "saved before the archive is rewritten");
        let left = load_archive(&st);
        assert_eq!(left.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), vec!["Other"]);

        // Simulate interruption after tasks.json was committed but before
        // archive.jsonl was cleaned up. A second restore must keep one task.
        st.storage.append_archive(std::slice::from_ref(&done)).unwrap();
        let row = load_archive(&st).into_iter().find(|row| row.title == "Old essay").unwrap();
        restore_archived(&mut st, &row, true);
        assert_eq!(st.store.tasks.iter().filter(|task| task.id == 500).count(), 1);
        assert!(st.store.next_id > 500);

        let row = load_archive(&st).into_iter().find(|row| row.title == "Other").unwrap();
        restore_archived(&mut st, &row, false);
        assert!(st.store.tasks.iter().any(|t| t.title == "Other"));
        assert_eq!(load_archive(&st).len(), 0);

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
        let row = load_archive(&st).remove(0);
        restore_archived(&mut st, &row, false);
        // The cleanup is interrupted: the record is still archived.
        st.storage.append_archive(std::slice::from_ref(&done)).unwrap();
        st.store.task_mut(700).unwrap().title = "Lab report (edited)".into();
        st.storage.save_tasks(&mut st.store).unwrap();
        let row = load_archive(&st).remove(0);
        restore_archived(&mut st, &row, true);
        let restored: Vec<&Task> = st.store.tasks.iter().filter(|t| t.title.starts_with("Lab report")).collect();
        assert_eq!(restored.len(), 1, "no second copy");
        assert_eq!(restored[0].status, Status::Todo, "Reopen applies to the saved copy");
        assert_eq!(load_archive(&st).len(), 0);
        // An unrelated task with identical fields does not block a restore.
        let mut twin = Task::new(701, st.store.inbox_id(), "Quiz");
        twin.status = Status::Done;
        st.store.tasks.push(twin.clone());
        st.storage.append_archive(std::slice::from_ref(&twin)).unwrap();
        let row = load_archive(&st).remove(0);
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
        let row = load_archive(&st).remove(0);
        restore_archived(&mut st, &row, false);
        // Cleanup was interrupted, then a later start archived the edited copy.
        st.storage.append_archive(std::slice::from_ref(&done)).unwrap();
        let mut copy = st.store.delete_task(800).unwrap();
        copy.title = "Essay (edited)".into();
        st.storage.append_archive(std::slice::from_ref(&copy)).unwrap();
        st.storage.save_tasks(&mut st.store).unwrap();
        let row = load_archive(&st).into_iter().find(|r| r.title == "Essay").unwrap();
        restore_archived(&mut st, &row, false);
        assert!(st.store.tasks.iter().all(|t| !t.title.starts_with("Essay")));
        let left = load_archive(&st);
        assert_eq!(left.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Essay (edited)"]);
        // With Reopen instead, the edited copy comes back as a Todo.
        st.storage.append_archive(std::slice::from_ref(&done)).unwrap();
        let row = load_archive(&st).into_iter().find(|r| r.title == "Essay").unwrap();
        restore_archived(&mut st, &row, true);
        let back: Vec<&Task> = st.store.tasks.iter().filter(|t| t.title.starts_with("Essay")).collect();
        assert_eq!(back.len(), 1);
        assert_eq!((back[0].title.as_str(), back[0].status), ("Essay (edited)", Status::Todo));
        assert_eq!(load_archive(&st).len(), 0);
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
