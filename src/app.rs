//! Top-level window: layout, sidebar, header, global shortcuts, dialogs,
//! toasts, auto-save and repaint scheduling.
//!
//! egui only repaints on input. Timers (reminders, the focus timer,
//! auto-save, toast expiry) ask for a single delayed repaint via
//! `request_repaint_after`, so an idle window uses ~0% CPU.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, Key, KeyboardShortcut, Layout, Modifiers, RichText};

use crate::model::{self, Id, SortBy, ThemeChoice, ViewMode, LIST_COLORS};
use crate::state::{AppState, Confirm, ConfirmAction, NameDialog, Section, Selection, Smart, ToastKind};
use crate::storage::Storage;
use crate::theme;
use crate::views::{self, DragTask};

const TOAST_SECS: f32 = 4.5;
const TASK_SAVE_DEBOUNCE: Duration = Duration::from_millis(600);

/// Count the whole sidebar together. A tag can occur more than once on an
/// imported task; count it once while retaining the first spelling for display.
struct SidebarCounts {
    lists: HashMap<Id, usize>,
    folders: HashMap<Id, usize>,
    tags: Vec<(String, usize)>,
}

impl SidebarCounts {
    fn collect(store: &model::TaskStore) -> Self {
        let mut lists = HashMap::new();
        let mut tags = BTreeMap::new();
        for task in &store.tasks {
            if !task.is_done() {
                *lists.entry(task.list).or_default() += 1;
            }
            for tag in &task.tags {
                let (_, count, last_task) = tags.entry(tag.to_lowercase())
                    .or_insert((tag, 0, None));
                if !task.is_done() && *last_task != Some(task.id) {
                    *count += 1;
                    *last_task = Some(task.id);
                }
            }
        }
        let mut folders = HashMap::new();
        for list in &store.lists {
            if let (Some(folder), Some(&count)) = (list.folder, lists.get(&list.id)) {
                *folders.entry(folder).or_default() += count;
            }
        }
        let tags = tags.into_values().map(|(name, count, _)| (name.clone(), count)).collect();
        Self { lists, folders, tags }
    }
}

pub struct MagnetiteApp {
    st: AppState,
    applied_theme: Option<(ThemeChoice, [u8; 3], u32)>,
    applied_tooltips: Option<(bool, u16)>,
    applied_fonts: Option<bool>,
    /// Deadline for the next automatic task/settings save or retry.
    save_due: Option<Instant>,
    discard_on_exit: bool,
    was_focused: bool,
    keyboard_focus_last_frame: bool,
}

impl MagnetiteApp {
    pub fn new(cc: &eframe::CreationContext<'_>, root: PathBuf) -> Self {
        let st = AppState::new(Storage::new(root));
        let mut app = Self { st, applied_theme: None, applied_tooltips: None, applied_fonts: None, save_due: None, discard_on_exit: false, was_focused: true, keyboard_focus_last_frame: false };
        app.sync_style(&cc.egui_ctx);
        app
    }

    fn sync_style(&mut self, ctx: &egui::Context) {
        let s = &self.st.settings;
        if self.applied_fonts != Some(s.system_fonts) {
            ctx.set_fonts(theme::fonts(s.system_fonts));
            self.applied_fonts = Some(s.system_fonts);
        }
        let tooltips = (s.tool_tips, s.tooltip_delay_ms);
        if self.applied_tooltips != Some(tooltips) {
            theme::apply_tooltips(ctx, s);
            self.applied_tooltips = Some(tooltips);
        }
        let key = (s.theme, s.accent, (s.zoom * 100.0).round() as u32);
        if self.applied_theme != Some(key) {
            theme::apply(ctx, s);
            self.applied_theme = Some(key);
        }
    }

    // ------------------------------------------------------------------
    // Shortcuts
    // ------------------------------------------------------------------

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let st = &mut self.st;
        if st.confirm.is_some() || st.name_dialog.is_some() {
            // The modal owns Enter, Escape and text editing shortcuts.
            return;
        }
        let cmd = Modifiers::COMMAND;
        let cmd_shift = Modifiers::COMMAND | Modifiers::SHIFT;
        let sc = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(m, k)));
        if sc(cmd, Key::Comma) {
            st.show_settings = !st.show_settings;
            return;
        }
        // Cmd+Shift+S is the editor's strikethrough, and consume_shortcut ignores
        // extra Shift: take only S presses whose own modifiers lack Shift.
        let save = ctx.input_mut(|i| {
            let pos = i.events.iter().position(|e| {
                matches!(e, egui::Event::Key { key: Key::S, pressed: true, modifiers, .. } if modifiers.command && !modifiers.shift && !modifiers.alt)
            });
            pos.map(|p| i.events.remove(p)).is_some()
        });
        if save && st.save_all() {
            st.toast_ok("Saved");
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F1)) {
            st.show_shortcuts = !st.show_shortcuts;
        }
        if st.show_settings {
            if !self.keyboard_focus_last_frame && !egui::Popup::is_any_open(ctx)
                && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                if st.show_shortcuts {
                    st.show_shortcuts = false;
                } else {
                    st.show_settings = false;
                }
            }
            return;
        }
        // Most specific (more modifiers) first: consume_shortcut ignores extra
        // Shift, so Cmd+Shift+N must be checked before Cmd+N.
        if sc(cmd_shift, Key::N) {
            st.section = Section::Notes;
            st.notes_ui.request_new_note = true;
        }
        if sc(cmd_shift, Key::T) {
            st.section = Section::Tasks;
        }
        if sc(cmd_shift, Key::E) {
            st.section = Section::Notes;
        }
        if sc(cmd_shift, Key::F) {
            st.focus_mode = !st.focus_mode;
        }
        // While typing in a note, Cmd+K belongs to the editor (insert link).
        let editor_owns_k = st.section == Section::Notes && st.editor.focused;
        let reading_shortcut = st.section == Section::Notes && ctx.input(|i| i.modifiers.shift);
        if (!editor_owns_k && sc(cmd, Key::K)) || (!reading_shortcut && sc(cmd, Key::P)) {
            st.palette.toggle();
        }
        if sc(cmd, Key::N) {
            st.section = Section::Tasks;
            st.focus_quick_add = true;
        }
        if st.section == Section::Tasks {
            for (k, v) in [(Key::Num1, ViewMode::List), (Key::Num2, ViewMode::Kanban), (Key::Num3, ViewMode::Matrix), (Key::Num4, ViewMode::Calendar)] {
                if sc(cmd, k) {
                    st.settings.view = v;
                    st.settings_dirty = true;
                }
            }
        }

        // Keys that only apply when no text field has focus.
        let typing = ctx.memory(|m| m.focused().is_some());
        if !typing {
            // egui clears keyboard focus at the start of an Escape frame. Let
            // the field that just lost focus finish or cancel its edit first.
            if !self.keyboard_focus_last_frame && !egui::Popup::is_any_open(ctx)
                && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                if st.palette.open {
                    st.palette.open = false;
                } else if st.show_shortcuts {
                    st.show_shortcuts = false;
                } else if st.focus_mode {
                    st.focus_mode = false;
                } else {
                    st.selected_task = None;
                }
            }
            if st.section == Section::Tasks {
                if let Some(id) = st.selected_task {
                    let del = ctx.input_mut(|i| {
                        i.consume_key(Modifiers::NONE, Key::Delete) || i.consume_key(Modifiers::NONE, Key::Backspace)
                    });
                    if del {
                        st.delete_task_with_undo(id);
                    }
                    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Space)) && st.store.toggle_done(id) {
                        st.toast_ok("Recurring task: next occurrence scheduled");
                    }
                }
                if sc(cmd, Key::Z) {
                    // Undo the most recent deletion still on screen.
                    if let Some(pos) = st.toasts.iter().rposition(|t| t.undo_task.is_some()) {
                        let t = st.toasts.remove(pos);
                        if let Some(task) = t.undo_task {
                            st.undo_delete(task);
                        }
                    }
                }
                if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Slash)) {
                    st.palette.toggle();
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Timers & persistence
    // ------------------------------------------------------------------

    /// Auto-save and timers. Returns the next time something needs a repaint.
    fn housekeeping(&mut self, ctx: &egui::Context) -> Option<Duration> {
        // The user chose to quit and discard: nothing may be written anymore.
        if self.discard_on_exit {
            return None;
        }
        let mut next: Option<Duration> = None;
        let mut want = |d: Duration| next = Some(next.map_or(d, |n: Duration| n.min(d)));

        let now = Instant::now();
        if self.st.store.dirty || self.st.settings_dirty {
            let due = *self.save_due.get_or_insert(now + TASK_SAVE_DEBOUNCE);
            if now < due {
                want(due - now);
            } else {
                let mut retry = false;
                if let Err(e) = self.st.storage.save_tasks(&mut self.st.store) {
                    self.st.toast_err(format!("Could not save tasks: {e}"));
                    retry = true;
                }
                if self.st.settings_dirty {
                    match self.st.storage.save_settings(&self.st.settings) {
                        Ok(()) => self.st.settings_dirty = false,
                        Err(e) => {
                            self.st.toast_err(format!("Could not save settings: {e}"));
                            retry = true;
                        }
                    }
                }
                self.save_due = retry.then(|| now + Duration::from_secs(5));
                if retry { want(Duration::from_secs(5)); }
            }
        } else {
            self.save_due = None;
        }

        let idle = Duration::from_secs_f32(self.st.settings.autosave_secs);
        if let Some(edited) = self.st.open_note.as_ref().and_then(|note| note.last_edit) {
            let remaining = (edited + idle).saturating_duration_since(now);
            if !remaining.is_zero() || self.st.editor.composing() {
                want(remaining.max(Duration::from_millis(250)));
            } else if self.st.save_open_note() {
                ctx.request_repaint();
            } else {
                if let Some(note) = self.st.open_note.as_mut() {
                    note.last_edit = Some(now + Duration::from_secs(5));
                }
                want(idle + Duration::from_secs(5));
            }
        }

        // Save everything when the window loses focus (cheap insurance).
        let focused = ctx.input(|i| i.focused);
        if self.was_focused && !focused {
            self.st.save_all();
        }
        self.was_focused = focused;

        // Toast expiry.
        let life = Duration::from_secs_f32(TOAST_SECS);
        self.st.toasts.retain(|toast| {
            let lifetime = if toast.kind == ToastKind::Error { life * 2 } else { life };
            let remaining = lifetime.saturating_sub(toast.created.elapsed());
            if remaining.is_zero() { return false; }
            want(remaining);
            true
        });

        if let Some(d) = crate::reminders::tick(&mut self.st) {
            want(d);
        }
        if let Some(d) = crate::pomodoro::tick(&mut self.st) {
            want(d);
        }
        // Refresh relative dates ("Today", overdue colouring) at least each minute.
        want(Duration::from_secs(60));
        next
    }

    fn guard_close(&mut self, ctx: &egui::Context) {
        if self.discard_on_exit || !ctx.input(|i| i.viewport().close_requested()) { return; }
        views::list::finish_pending_rename(ctx, &mut self.st);
        let saved = self.st.save_all();
        // A Dock Quit, logout or shutdown waits for this answer.
        #[cfg(target_os = "macos")]
        crate::macos_quit::answer(saved);
        if !saved {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            self.st.confirm = Some(Confirm {
                title: "Changes could not be saved".into(),
                message: "Keep the window open to retry, or quit and discard the unsaved changes.".into(),
                confirm_label: "Quit without saving".into(),
                action: ConfirmAction::QuitWithoutSaving,
            });
        }
    }

    // ------------------------------------------------------------------
    // Sidebar
    // ------------------------------------------------------------------

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let st = &mut self.st;
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let w = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
            for (sec, label) in [(Section::Tasks, "Tasks"), (Section::Notes, "Notes")] {
                let sel = st.section == sec;
                let b = egui::Button::selectable(sel, RichText::new(label).strong()).min_size(egui::vec2(w, 28.0));
                if ui.add(b).clicked() {
                    st.section = sec;
                }
            }
        });
        ui.add_space(4.0);
        ui.separator();
        match st.section {
            Section::Tasks => {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| Self::task_sidebar(ui, st));
            }
            Section::Notes => crate::notes::ui::sidebar(ui, st),
        }
    }

    fn sidebar_row(
        ui: &mut egui::Ui,
        selected: bool,
        icon: (&str, Option<Color32>),
        label: &str,
        count: usize,
        overdue: bool,
    ) -> egui::Response {
        let pal_danger = if ui.visuals().dark_mode { Color32::from_rgb(240, 98, 88) } else { Color32::from_rgb(200, 40, 30) };
        let h = 26.0;
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), h), egui::Sense::click());
        if ui.is_rect_visible(rect) {
            let vis = ui.visuals();
            if selected {
                ui.painter().rect_filled(rect, 6.0, vis.selection.bg_fill.gamma_multiply(0.6));
            } else if resp.hovered() {
                ui.painter().rect_filled(rect, 6.0, vis.widgets.hovered.weak_bg_fill);
            }
            let text_color = vis.text_color();
            let galley_icon = ui.painter().layout_no_wrap(icon.0.to_string(), egui::FontId::proportional(14.0), icon.1.unwrap_or(text_color));
            ui.painter().galley(egui::pos2(rect.left() + 8.0, rect.center().y - galley_icon.size().y / 2.0), galley_icon, text_color);
            let count_w = if count > 0 { 30.0 } else { 0.0 };
            let max_label_w = (rect.width() - 34.0 - count_w).max(10.0);
            let label = fit_text(ui, label, max_label_w, egui::FontId::proportional(14.0));
            ui.painter().text(egui::pos2(rect.left() + 30.0, rect.center().y), egui::Align2::LEFT_CENTER, label, egui::FontId::proportional(14.0), text_color);
            if count > 0 {
                let c = if overdue { pal_danger } else { vis.weak_text_color() };
                ui.painter().text(egui::pos2(rect.right() - 8.0, rect.center().y), egui::Align2::RIGHT_CENTER, count.to_string(), egui::FontId::proportional(12.0), c);
            }
        }
        resp
    }

    fn task_sidebar(ui: &mut egui::Ui, st: &mut AppState) {
        ui.add_space(4.0);
        let overdue = st.overdue_count();
        for s in Smart::ALL {
            let sel = Selection::Smart(s);
            let count = if s == Smart::Completed { 0 } else { st.count_for(&sel) };
            let r = Self::sidebar_row(ui, st.selection == sel, (s.icon(), None), s.label(), count, s == Smart::Today && overdue > 0);
            if r.clicked() {
                st.selected_task = None;
                st.selection = sel;
                st.filter.clear();
            }
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("LISTS").small().strong().color(ui.visuals().weak_text_color()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.menu_button(RichText::new("+").strong(), |ui| {
                    if ui.button("New list").clicked() {
                        st.name_dialog = Some((NameDialog::NewList { folder: None }, String::new()));
                        ui.close();
                    }
                    if ui.button("New folder").clicked() {
                        st.name_dialog = Some((NameDialog::NewFolder, String::new()));
                        ui.close();
                    }
                })
                .response
                .on_hover_text("New list or folder");
            });
        });

        let counts = SidebarCounts::collect(&st.store);
        // Top-level lists.
        let top: Vec<Id> = st.store.lists_in(None).iter().map(|l| l.id).collect();
        for lid in top {
            Self::list_row(ui, st, lid, 0.0, counts.lists.get(&lid).copied().unwrap_or_default());
        }
        // Folders.
        let folders: Vec<(Id, String, bool)> =
            st.store.folders_sorted().iter().map(|f| (f.id, f.name.clone(), f.collapsed)).collect();
        for (fid, name, collapsed) in folders {
            let sel = Selection::Folder(fid);
            let count = counts.folders.get(&fid).copied().unwrap_or_default();
            let icon = (if collapsed { "▸" } else { "▾" }, None);
            let r = Self::sidebar_row(ui, st.selection == sel, icon, &name, count, false);
            // Clicking the arrow area toggles; clicking the name selects the folder.
            if r.clicked() {
                let on_arrow = r.interact_pointer_pos().is_some_and(|p| p.x < r.rect.left() + 26.0);
                if on_arrow {
                    if let Some(f) = st.store.folder_mut(fid) {
                        f.collapsed = !f.collapsed;
                    }
                } else {
                    st.selected_task = None;
                    st.selection = sel;
                    st.filter.clear();
                }
            }
            if r.double_clicked() {
                if let Some(f) = st.store.folder_mut(fid) {
                    f.collapsed = !f.collapsed;
                }
            }
            r.context_menu(|ui| {
                if ui.button("New list in folder").clicked() {
                    st.name_dialog = Some((NameDialog::NewList { folder: Some(fid) }, String::new()));
                    ui.close();
                }
                if ui.button("Rename").clicked() {
                    st.name_dialog = Some((NameDialog::RenameFolder(fid), name.clone()));
                    ui.close();
                }
                if ui.button("Delete folder").clicked() {
                    st.confirm = Some(Confirm {
                        title: "Delete folder?".into(),
                        message: format!("\u{201c}{name}\u{201d} will be removed. Its lists are kept and moved to the top level."),
                        confirm_label: "Delete folder".into(),
                        action: ConfirmAction::DeleteFolder(fid),
                    });
                    ui.close();
                }
            });
            if !collapsed {
                let lists: Vec<Id> = st.store.lists_in(Some(fid)).iter().map(|l| l.id).collect();
                for lid in lists {
                    Self::list_row(ui, st, lid, 14.0, counts.lists.get(&lid).copied().unwrap_or_default());
                }
            }
        }

        // Tags.
        if !counts.tags.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new("TAGS").small().strong().color(ui.visuals().weak_text_color()));
            for (tag, count) in counts.tags {
                let selected = matches!(&st.selection, Selection::Tag(active) if model::tag_eq(active, &tag));
                let r = Self::sidebar_row(ui, selected, ("#", None), &tag, count, false);
                if r.clicked() {
                    st.selected_task = None;
                    st.selection = Selection::Tag(tag);
                    st.filter.clear();
                }
            }
        }
        ui.add_space(12.0);
    }

    fn list_row(ui: &mut egui::Ui, st: &mut AppState, lid: Id, indent: f32, count: usize) {
        let Some(list) = st.store.list(lid) else { return };
        let name = list.name.clone();
        let color = theme::rgb(list.color);
        let folder = list.folder;
        let sel = Selection::List(lid);
        let r = ui
            .horizontal(|ui| {
                ui.add_space(indent);
                ui.spacing_mut().item_spacing.x = 0.0;
                Self::sidebar_row(ui, st.selection == sel, ("●", Some(color)), &name, count, false)
            })
            .inner;
        // Drop target: dragging a task here moves it to this list.
        if let Some(p) = r.dnd_hover_payload::<DragTask>() {
            let _ = p;
            ui.painter().rect_stroke(r.rect, 6.0, egui::Stroke::new(1.5, color), egui::StrokeKind::Inside);
        }
        if let Some(p) = r.dnd_release_payload::<DragTask>() {
            if st.store.move_to_list(p.0, lid) {
                st.toast(format!("Moved to {name}"));
            }
        }
        if r.clicked() {
            st.selected_task = None;
            st.selection = sel;
            st.filter.clear();
        }
        r.context_menu(|ui| {
            if ui.button("Rename").clicked() {
                st.name_dialog = Some((NameDialog::RenameList(lid), name.clone()));
                ui.close();
            }
            ui.menu_button("Colour", |ui| {
                ui.horizontal_wrapped(|ui| {
                    for c in LIST_COLORS {
                        let (rect, resp) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::click());
                        ui.painter().circle_filled(rect.center(), 8.0, theme::rgb(c));
                        if resp.clicked() {
                            if let Some(l) = st.store.list_mut(lid) {
                                l.color = c;
                            }
                            ui.close();
                        }
                    }
                });
            });
            ui.menu_button("Move to folder", |ui| {
                if ui.add_enabled(folder.is_some(), egui::Button::new("(Top level)")).clicked() {
                    if let Some(l) = st.store.list_mut(lid) {
                        l.folder = None;
                    }
                    ui.close();
                }
                let folders: Vec<(Id, String)> = st.store.folders_sorted().iter().map(|f| (f.id, f.name.clone())).collect();
                for (fid, fname) in folders {
                    if ui.add_enabled(folder != Some(fid), egui::Button::new(fname)).clicked() {
                        if let Some(l) = st.store.list_mut(lid) {
                            l.folder = Some(fid);
                        }
                        ui.close();
                    }
                }
            });
            if ui.button("Move up").clicked() {
                st.store.move_list(lid, -1);
                ui.close();
            }
            if ui.button("Move down").clicked() {
                st.store.move_list(lid, 1);
                ui.close();
            }
            ui.separator();
            let can_delete = st.store.lists.len() > 1;
            if ui.add_enabled(can_delete, egui::Button::new("Delete list…")).on_disabled_hover_text("You need at least one list").clicked() {
                let n = st.store.tasks.iter().filter(|t| t.list == lid).count();
                st.confirm = Some(Confirm {
                    title: "Delete list?".into(),
                    message: format!("\u{201c}{name}\u{201d} and its {n} task(s) will be permanently deleted."),
                    confirm_label: "Delete list".into(),
                    action: ConfirmAction::DeleteList(lid),
                });
                ui.close();
            }
        });
    }

    // ------------------------------------------------------------------
    // Header & central
    // ------------------------------------------------------------------

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let st = &mut self.st;
        let compact = ui.available_width() < 720.0;
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            if crate::widgets::sidebar_toggle(ui, !st.focus_mode).clicked() {
                st.focus_mode = !st.focus_mode;
            }
            let search_w = if compact { 64.0 } else { (ui.available_width() * 0.38).clamp(160.0, 420.0) };
            let hint = if compact { "Search" } else { "Search tasks, notes and commands…" };
            let b = egui::Button::new(RichText::new(hint).color(ui.visuals().weak_text_color())).min_size(egui::vec2(search_w, 24.0));
            if ui.add(b).clicked() {
                st.palette.toggle();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(4.0);
                if ui.add(egui::Button::new("⚙").frame(false)).on_hover_text("Settings").clicked() {
                    st.show_settings = !st.show_settings;
                }
                if ui.add(egui::Button::new("⌨").frame(false)).on_hover_text("Keyboard shortcuts (F1)").clicked() {
                    st.show_shortcuts = !st.show_shortcuts;
                }
                ui.separator();
                crate::pomodoro::compact(ui, st);
            });
        });
    }

    fn tasks_header(ui: &mut egui::Ui, st: &mut AppState) {
        ui.add_space(6.0);
        let compact = ui.available_width() < 700.0;
        let heading = |ui: &mut egui::Ui, st: &AppState| {
            let title = st.selection_title();
            let open = st.count_for(&st.selection);
            let room = if compact { ui.available_width() } else { ui.available_width() - 480.0 };
            ui.add(egui::Label::new(RichText::new(fit_text(ui, &title, (room - 62.0).max(42.0), egui::TextStyle::Heading.resolve(ui.style()))).heading()).truncate())
                .on_hover_text(title);
            if open > 0 { ui.weak(format!("{open} open")); }
        };

        if compact {
            ui.horizontal(|ui| heading(ui, st));
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_id_salt("compact_view")
                    .width(72.0)
                    .selected_text(st.settings.view.label())
                    .show_ui(ui, |ui| {
                        for view in ViewMode::ALL {
                            if ui.selectable_value(&mut st.settings.view, view, view.label()).changed() {
                                st.settings_dirty = true;
                            }
                        }
                    });
                Self::task_filters(ui, st);
            });
        } else {
            ui.horizontal(|ui| {
                heading(ui, st);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    for view in ViewMode::ALL.iter().rev() {
                        if ui.selectable_value(&mut st.settings.view, *view, view.label())
                            .on_hover_text(format!("{} view", view.label())).changed()
                        {
                            st.settings_dirty = true;
                        }
                    }
                    ui.separator();
                    Self::task_filters(ui, st);
                });
            });
        }
        ui.add_space(4.0);
        crate::quickadd::quick_add_bar(ui, st);
        ui.add_space(6.0);
    }

    fn task_filters(ui: &mut egui::Ui, st: &mut AppState) {
        if ui.toggle_value(&mut st.settings.show_completed, "✔").on_hover_text("Show completed tasks").changed() {
            st.settings_dirty = true;
        }
        egui::ComboBox::from_id_salt("sort")
            .selected_text(st.settings.sort.label())
            .width(90.0)
            .show_ui(ui, |ui| {
                for sort in SortBy::ALL {
                    if ui.selectable_value(&mut st.settings.sort, sort, sort.label()).changed() {
                        st.settings_dirty = true;
                    }
                }
            })
            .response.on_hover_text("Sort tasks");
        let width = (ui.available_width() - 4.0).clamp(64.0, 200.0);
        let response = ui.add(egui::TextEdit::singleline(&mut st.filter).hint_text("Filter…").desired_width(width));
        if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
            st.filter.clear();
            response.surrender_focus();
        }
    }

    fn central(&mut self, ui: &mut egui::Ui) {
        let st = &mut self.st;
        match st.section {
            Section::Tasks => {
                Self::tasks_header(ui, st);
                match st.settings.view {
                    ViewMode::List => views::list::show(ui, st),
                    ViewMode::Kanban => views::kanban::show(ui, st),
                    ViewMode::Matrix => views::matrix::show(ui, st),
                    ViewMode::Calendar => views::calendar::show(ui, st),
                }
            }
            Section::Notes => crate::notes::ui::central(ui, st),
        }
    }

    fn content_panels(&mut self, ui: &mut egui::Ui) {
        let width = ui.available_width();
        let sidebar_limit = (width - 350.0).clamp(160.0, 420.0);
        let mut wants_detail = !self.st.focus_mode && self.st.section == Section::Tasks && self.st.selected_task.is_some();
        // On a small screen details replace the task view. Leave a clear path
        // back via the detail header's close button or the quick-add shortcut.
        if wants_detail && self.st.focus_quick_add && width - self.st.settings.sidebar_width < 660.0 {
            self.st.selected_task = None;
            wants_detail = false;
        }
        let detail_replaces_sidebar = wants_detail && width < 700.0;
        if !self.st.focus_mode && !detail_replaces_sidebar {
            let sidebar_id = egui::Id::new("sidebar");
            let preferred = self.st.settings.sidebar_width.clamp(160.0, sidebar_limit);
            let r = egui::Panel::left(sidebar_id)
                .resizable(true)
                .default_size(preferred)
                .size_range(160.0..=sidebar_limit)
                .show(ui, |ui| {
                    // The divider owns this space. Keep child layout and rounding
                    // from feeding a wider content rectangle back into PanelState.
                    let (_, bounds) = ui.allocate_space(ui.available_size());
                    let mut content = ui.new_child(egui::UiBuilder::new().max_rect(bounds));
                    content.shrink_clip_rect(bounds);
                    self.sidebar(&mut content);
                });
            let w = r.response.rect.width();
            if w.round() != preferred.round() && ui.input(|i| i.pointer.primary_released()) {
                self.st.settings.sidebar_width = w.round();
                self.st.settings_dirty = true;
            }
            if self.st.settings.sidebar_width > sidebar_limit {
                // egui caches the rendered width ahead of the panel's default.
                // Drop a window-imposed width so expanding restores the user's choice.
                ui.data_mut(|data| data.remove::<egui::containers::panel::PanelState>(sidebar_id));
            }
        }
        let remaining = ui.available_width();
        let detail_page = detail_replaces_sidebar || (wants_detail && remaining < 660.0);
        if wants_detail && !detail_page {
            egui::Panel::right("detail")
                .resizable(true)
                .default_size(360.0)
                .size_range(280.0..=(remaining - 350.0).min(640.0))
                .show(ui, |ui| views::detail::show(ui, &mut self.st));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(ui.style()).inner_margin(egui::Margin::symmetric(16, 8)))
            .show(ui, |ui| {
                if detail_page { views::detail::show(ui, &mut self.st); } else { self.central(ui); }
            });
        if detail_page || self.st.section != Section::Tasks || self.st.settings.view != ViewMode::List {
            views::list::finish_pending_rename(ui.ctx(), &mut self.st);
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let st = &self.st;
        ui.horizontal(|ui| {
            let weak = ui.visuals().weak_text_color();
            let open = st.store.tasks.iter().filter(|t| !t.is_done()).count();
            let overdue = st.overdue_count();
            ui.label(RichText::new(format!("{open} open")).small().color(weak));
            if overdue > 0 {
                ui.label(RichText::new(format!("{overdue} overdue")).small().color(Color32::from_rgb(230, 90, 80)));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let unsaved = st.store.dirty || st.settings_dirty || st.open_note.as_ref().is_some_and(|n| n.last_edit.is_some());
                let (txt, tip) = if unsaved { ("Saving…", "Changes are saved automatically") } else { ("✔ Saved", "All changes saved") };
                ui.label(RichText::new(txt).small().color(weak))
                    .on_hover_text(format!("{tip}\nData folder: {}", st.storage.root.display()));
            });
        });
    }

    // ------------------------------------------------------------------
    // Overlays
    // ------------------------------------------------------------------

    fn dialogs(&mut self, ctx: &egui::Context) {
        let st = &mut self.st;

        // Confirmation dialog.
        if let Some(c) = st.confirm.clone() {
            let mut close = false;
            let mut confirmed = false;
            let modal = egui::Modal::new(egui::Id::new("confirm")).show(ctx, |ui| {
                ui.set_width(340.0);
                ui.heading(&c.title);
                ui.add_space(6.0);
                ui.label(&c.message);
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let danger = Color32::from_rgb(210, 60, 50);
                    if ui.add(egui::Button::new(RichText::new(&c.confirm_label).color(Color32::WHITE)).fill(danger)).clicked() {
                        confirmed = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
                if !matches!(c.action, ConfirmAction::QuitWithoutSaving) && ui.input(|i| i.key_pressed(Key::Enter)) {
                    confirmed = true;
                }
            });
            if modal.should_close() {
                close = true;
            }
            if confirmed {
                if matches!(c.action, ConfirmAction::QuitWithoutSaving) {
                    self.discard_on_exit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                } else {
                    Self::run_confirm(st, c.action);
                }
                close = true;
            }
            if close {
                st.confirm = None;
            }
        }

        // Name dialog (new/rename list or folder).
        if let Some((kind, mut text)) = st.name_dialog.take() {
            let title = match kind {
                NameDialog::NewList { .. } => "New list",
                NameDialog::NewFolder => "New folder",
                NameDialog::RenameList(_) => "Rename list",
                NameDialog::RenameFolder(_) => "Rename folder",
            };
            let mut done = false;
            let mut cancel = false;
            let modal = egui::Modal::new(egui::Id::new("name_dialog")).show(ctx, |ui| {
                ui.set_width(320.0);
                ui.heading(title);
                ui.add_space(6.0);
                let r = ui.add(egui::TextEdit::singleline(&mut text).hint_text("Name").desired_width(f32::INFINITY));
                if !r.has_focus() && !r.lost_focus() {
                    r.request_focus();
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    done = true;
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(!text.trim().is_empty(), egui::Button::new("OK")).clicked() {
                        done = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
            if modal.should_close() {
                cancel = true;
            }
            if done && !text.trim().is_empty() {
                match kind {
                    NameDialog::NewList { folder } => {
                        let id = st.store.add_list(&text, folder);
                        st.selection = Selection::List(id);
                    }
                    NameDialog::NewFolder => {
                        st.store.add_folder(&text);
                    }
                    NameDialog::RenameList(id) => {
                        if let Some(l) = st.store.list_mut(id) {
                            l.name = model::clean_name(&text, &l.name.clone());
                        }
                    }
                    NameDialog::RenameFolder(id) => {
                        if let Some(f) = st.store.folder_mut(id) {
                            f.name = model::clean_name(&text, &f.name.clone());
                        }
                    }
                }
            } else if !cancel && !done {
                st.name_dialog = Some((kind, text));
            }
        }

        if st.show_shortcuts {
            let mut open = true;
            egui::Window::new("Keyboard shortcuts")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(ctx, shortcuts_help);
            st.show_shortcuts = open;
        }
    }

    fn run_confirm(st: &mut AppState, action: ConfirmAction) {
        match action {
            ConfirmAction::QuitWithoutSaving => {} // Handled by the window.
            ConfirmAction::DeleteList(id) => {
                let n = st.store.delete_list(id);
                st.validate_selection();
                st.toast(format!("List deleted ({n} task(s) removed)"));
            }
            ConfirmAction::DeleteFolder(id) => {
                st.store.delete_folder(id);
                st.validate_selection();
                st.toast("Folder deleted; its lists were kept");
            }
            ConfirmAction::TrashNote(rel) => {
                let closes_note = st.open_note.as_ref().is_some_and(|n| n.rel == rel || n.rel.starts_with(&format!("{rel}/")));
                if closes_note && !st.flush_note() { return; }
                match st.notes.trash(&rel) {
                    Ok(trashed) => {
                        crate::notes::ui::relocate_auto_names(st, &rel, Some(&trashed));
                        if closes_note { st.open_note = None; }
                        st.toast("Moved to trash (restore it from the Trash in the notes sidebar)");
                    }
                    Err(e) => st.toast_err(format!("Could not delete: {e}")),
                }
            }
            ConfirmAction::EmptyNoteTrash(names) => {
                let result = st.notes.empty_trash(&names);
                // Forget names for every item that is really gone, even if a
                // later deletion failed.
                let gone: Vec<&String> = names.iter().map(|(name, _)| name).filter(|name| st.notes.trash_identity(name).is_none()).collect();
                for name in gone {
                    let trashed = format!("{}/{name}", crate::notes::store::TRASH_DIR);
                    crate::notes::ui::relocate_auto_names(st, &trashed, None);
                }
                match result {
                    Ok(n) => st.toast(format!("Trash emptied ({n} item(s))")),
                    Err(e) => st.toast_err(format!("Could not empty trash: {e}")),
                }
            }
        }
    }

    fn toasts(&mut self, ctx: &egui::Context) {
        if self.st.toasts.is_empty() {
            return;
        }
        let mut undo: Option<usize> = None;
        let mut dismiss: Option<usize> = None;
        egui::Area::new(egui::Id::new("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -34.0))
            .order(egui::Order::Foreground)
            .interactable(true)
            .show(ctx, |ui| {
                ui.set_max_width(360.0);
                for (i, t) in self.st.toasts.iter().enumerate() {
                    let (bg, fg) = match t.kind {
                        ToastKind::Error => (Color32::from_rgb(120, 32, 30), Color32::WHITE),
                        ToastKind::Success => (Color32::from_rgb(34, 90, 52), Color32::WHITE),
                        ToastKind::Info => (Color32::from_rgb(52, 54, 62), Color32::WHITE),
                    };
                    egui::Frame::new()
                        .fill(bg)
                        .corner_radius(8)
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .shadow(egui::Shadow { offset: [0, 2], blur: 8, spread: 0, color: Color32::from_black_alpha(60) })
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&t.text).color(fg));
                                if t.undo_task.is_some() && ui.add(egui::Button::new(RichText::new("Undo").strong().color(fg)).frame(false)).clicked() {
                                    undo = Some(i);
                                }
                                if ui.add(egui::Button::new(RichText::new("✕").color(fg)).frame(false)).clicked() {
                                    dismiss = Some(i);
                                }
                            });
                        });
                    ui.add_space(6.0);
                }
            });
        if let Some(i) = undo {
            let t = self.st.toasts.remove(i);
            if let Some(task) = t.undo_task {
                self.st.undo_delete(task);
            }
        } else if let Some(i) = dismiss {
            self.st.toasts.remove(i);
        }
    }
}

impl eframe::App for MagnetiteApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // eframe skips ui() for an occluded or minimized window. Keep deadlines
        // alive there too. Visible frames schedule after processing user edits.
        if ctx.input(|i| i.viewport().visible() == Some(false)) {
            self.st.today = model::today();
            self.st.now = model::now();
            self.guard_close(ctx);
            if let Some(delay) = self.housekeeping(ctx) {
                ctx.request_repaint_after(delay);
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.st.today = model::today();
        self.st.now = model::now();

        // Keep settings.zoom in sync with built-in Cmd +/- zooming.
        let z = ctx.zoom_factor();
        if (z - self.st.settings.zoom).abs() > 0.001 && self.applied_theme.is_some_and(|a| a.2 == (self.st.settings.zoom * 100.0).round() as u32) {
            self.st.settings.zoom = z;
            self.st.settings_dirty = true;
            self.applied_theme = self.applied_theme.map(|(t, a, _)| (t, a, (z * 100.0).round() as u32));
        }
        self.sync_style(&ctx);
        self.handle_shortcuts(&ctx);
        self.st.validate_selection();

        egui::Panel::top("top_bar")
            .frame(egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(6, 5)))
            .show(ui, |ui| self.top_bar(ui));
        // The open editor has its own save indicator and word count.
        if self.st.section != Section::Notes || self.st.open_note.is_none() {
            egui::Panel::bottom("status_bar")
                .frame(egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(10, 2)))
                .show(ui, |ui| self.status_bar(ui));
        }

        self.content_panels(ui);

        self.guard_close(&ctx);
        self.dialogs(&ctx);
        crate::settings_ui::show(&ctx, &mut self.st);
        crate::palette::show(&ctx, &mut self.st);
        crate::reminders::show(&ctx, &mut self.st);
        self.toasts(&ctx);

        self.keyboard_focus_last_frame = ctx.memory(|m| m.focused().is_some());
        if let Some(d) = self.housekeeping(&ctx) {
            ctx.request_repaint_after(d);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if !self.discard_on_exit { self.st.save_all(); }
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }
}

// ----------------------------------------------------------------------
// Helpers
// ----------------------------------------------------------------------

/// Truncate a label at a character boundary using its actual font metrics.
fn fit_text(ui: &egui::Ui, s: &str, max_w: f32, font: egui::FontId) -> String {
    let w = ui.painter().layout_no_wrap(s.to_string(), font.clone(), Color32::WHITE).size().x;
    if w <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cand: String = chars[..mid].iter().collect::<String>() + "…";
        if ui.painter().layout_no_wrap(cand, font.clone(), Color32::WHITE).size().x <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    chars[..lo].iter().collect::<String>() + "…"
}

/// "Ctrl+K" or "⌘K" depending on platform.
pub fn shortcut_text(ctx: &egui::Context, key: &str) -> String {
    if ctx.os() == egui::os::OperatingSystem::Mac { format!("⌘{key}") } else { format!("Ctrl+{key}") }
}

fn shortcuts_help(ui: &mut egui::Ui) {
    let m = if ui.ctx().os() == egui::os::OperatingSystem::Mac { "⌘" } else { "Ctrl+" };
    let rows: &[(&str, String)] = &[
        ("Search / command palette", format!("{m}K  or  /")),
        ("New task (quick add)", format!("{m}N")),
        ("New note", format!("{m}Shift+N")),
        ("Go to Tasks / Notes", format!("{m}Shift+T  /  {m}Shift+E")),
        ("List / Board / Matrix / Calendar", format!("{m}1 … {m}4")),
        ("Save now", format!("{m}S")),
        ("Settings", format!("{m},")),
        ("Focus mode (hide sidebar)", format!("{m}Shift+F")),
        ("Zoom in / out / reset", format!("{m}+  {m}-  {m}0")),
        ("Complete selected task", "Space".into()),
        ("Delete selected task", "Delete".into()),
        ("Undo delete", format!("{m}Z")),
        ("Close / deselect", "Esc".into()),
        ("Note editor", String::new()),
        ("Bold / Italic / Strikethrough", format!("{m}B  /  {m}I  /  {m}Shift+S")),
        ("Inline code / Link", format!("{m}E  /  {m}K (in editor)")),
        ("Heading 1–6 / Normal text", format!("{m}Alt+1…6  /  {m}Alt+0")),
        ("Bulleted / numbered / checklist", format!("{m}Shift+8  /  {m}Shift+7  /  {m}Shift+9")),
        ("Find in note", format!("{m}F")),
        ("Toggle reading view", format!("{m}Shift+P")),
    ];
    egui::Grid::new("shortcuts").num_columns(2).spacing([24.0, 6.0]).striped(true).show(ui, |ui| {
        for (a, b) in rows {
            if b.is_empty() {
                ui.label(RichText::new(*a).strong());
            } else {
                ui.label(*a);
            }
            ui.label(RichText::new(b).monospace());
            ui.end_row();
        }
    });
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use eframe::egui::{epaint::Shape, Event, FullOutput, Id, PointerButton, Pos2, RawInput, Rect};
    use eframe::App;

    fn label_center(frame: &FullOutput, title: &str) -> Pos2 {
        fn find(shape: &Shape, title: &str) -> Option<Rect> {
            match shape {
                Shape::Text(t) if t.galley.text() == title => Some(t.galley.rect.translate(t.pos.to_vec2())),
                Shape::Vec(shapes) => shapes.iter().find_map(|s| find(s, title)),
                _ => None,
            }
        }
        frame.shapes.iter().find_map(|clipped| {
            let rect = find(&clipped.shape, title)?.intersect(clipped.clip_rect);
            rect.is_positive().then(|| rect.center())
        }).unwrap_or_else(|| panic!("No visible label {title:?}"))
    }

    #[test]
    fn tasks_sidebar_keeps_its_width_until_the_divider_is_dragged() {
        let root = std::env::temp_dir().join(format!("magnetite-sidebar-width-{}", std::process::id()));
        let ctx = egui::Context::default();
        let mut app = MagnetiteApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), root.clone());
        let mut frame = eframe::Frame::_new_kittest();
        let folder = app.st.store.add_folder("Classes");
        for i in 0..30 {
            app.st.store.add_list(&format!("Class {i} with a long name"), Some(folder));
        }
        app.st.section = Section::Notes;
        let preferred = 231.0;
        app.st.settings.sidebar_width = preferred;

        let mut run = |app: &mut MagnetiteApp, events| {
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1100.0, 640.0))),
                events,
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| app.ui(ui, &mut frame))
        };
        let pointer = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        run(&mut app, vec![]);
        let output = run(&mut app, vec![]);
        let tasks = label_center(&output, "Tasks");
        run(&mut app, vec![Event::PointerMoved(tasks), pointer(tasks, true)]);
        run(&mut app, vec![pointer(tasks, false)]);
        assert_eq!(app.st.section, Section::Tasks);

        let sidebar = || egui::containers::panel::PanelState::load(&ctx, Id::new("sidebar")).unwrap().outer_rect;
        for _ in 0..60 {
            run(&mut app, vec![]);
            assert!((sidebar().width() - preferred).abs() < 0.1, "sidebar grew to {}", sidebar().width());
            assert_eq!(app.st.settings.sidebar_width, preferred);
        }

        let divider = sidebar().right_center();
        let wider = divider + egui::vec2(46.0, 0.0);
        run(&mut app, vec![Event::PointerMoved(divider), pointer(divider, true)]);
        run(&mut app, vec![Event::PointerMoved(wider)]);
        run(&mut app, vec![pointer(wider, false)]);
        for _ in 0..5 { run(&mut app, vec![]); }
        assert!((sidebar().width() - preferred - 46.0).abs() < 1.0);
        assert_eq!(app.st.settings.sidebar_width, sidebar().width().round());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn task_and_notes_navigation_survives_minimum_window_and_resize() {
        let root = std::env::temp_dir().join(format!("magnetite-shell-layout-{}", std::process::id()));
        let ctx = egui::Context::default();
        let mut app = MagnetiteApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), root.clone());
        let mut frame = eframe::Frame::_new_kittest();
        let inbox = app.st.store.inbox_id();
        app.st.store.add_task(inbox, "Study project");
        app.st.selection = Selection::List(inbox);
        let initial_sidebar = 330.0;
        app.st.settings.sidebar_width = initial_sidebar;

        let mut run = |app: &mut MagnetiteApp, width: f32, events| {
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(width, 380.0))),
                events,
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| app.ui(ui, &mut frame))
        };
        let mut click = |app: &mut MagnetiteApp, width: f32, label: &str| {
            run(app, width, vec![]);
            let output = run(app, width, vec![]);
            let pos = label_center(&output, label);
            for pressed in [true, false] {
                run(app, width, vec![Event::PointerMoved(pos), Event::PointerButton {
                    pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
                }]);
            }
        };
        // On a narrow window a task takes over the center, so its title has real editing space.
        click(&mut app, 560.0, "Study project");
        assert!(app.st.selected_task.is_some());
        click(&mut app, 560.0, "✕");
        assert!(app.st.selected_task.is_none());
        click(&mut app, 560.0, "Notes");
        assert_eq!(app.st.section, Section::Notes);
        click(&mut app, 560.0, "New note");
        assert!(app.st.open_note.is_some());
        click(&mut app, 560.0, "Tasks");
        assert_eq!(app.st.section, Section::Tasks);
        click(&mut app, 560.0, "Study project");

        let title = Id::new("tempo.detail.title");
        let quick_add = Id::new("tempo.quick_add");
        run(&mut app, 560.0, vec![]);
        run(&mut app, 560.0, vec![]);
        assert!(ctx.read_response(title).unwrap().interact_rect.width() > 300.0);
        assert!(ctx.read_response(quick_add).is_none());
        assert_eq!(app.st.settings.sidebar_width, initial_sidebar);

        // Expanding the window restores side-by-side editing while preserving the selected task.
        run(&mut app, 1280.0, vec![]);
        run(&mut app, 1280.0, vec![]);
        let detail = ctx.read_response(title).unwrap().interact_rect;
        let quick = ctx.read_response(quick_add).unwrap().interact_rect;
        assert!(quick.width() > 100.0 && detail.width() > 100.0 && quick.right() < detail.left());
        assert_eq!(app.st.settings.sidebar_width, initial_sidebar);
        let sidebar = egui::containers::panel::PanelState::load(&ctx, Id::new("sidebar")).unwrap();
        assert_eq!(sidebar.size().x, initial_sidebar);

        // Cmd/Ctrl+N must bring the entry field back even if the small-screen editor was open.
        app.st.focus_quick_add = true;
        run(&mut app, 560.0, vec![]);
        run(&mut app, 560.0, vec![]);
        assert!(app.st.selected_task.is_none());
        assert!(ctx.memory(|m| m.has_focus(quick_add)));
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod entry_tests {
    use super::*;
    use crate::model::{Priority, RecurUnit};
    use chrono::NaiveTime;
    use eframe::egui::{Event, Id, Pos2, RawInput, Rect};
    use eframe::App;

    /// The whole window, driven only by keyboard events the way a person types.
    struct Window {
        ctx: egui::Context,
        app: MagnetiteApp,
        frame: eframe::Frame,
        time: f64,
    }

    impl Window {
        fn open(root: &std::path::Path) -> Self {
            let ctx = egui::Context::default();
            let app = MagnetiteApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), root.to_path_buf());
            Self { ctx, app, frame: eframe::Frame::_new_kittest(), time: 0.0 }
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 0.05;
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1180.0, 790.0))),
                time: Some(self.time),
                focused: true,
                events,
                ..Default::default()
            };
            let (app, frame) = (&mut self.app, &mut self.frame);
            let _ = self.ctx.run_ui(raw, |ui| app.ui(ui, frame));
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) {
            for pressed in [true, false] {
                self.frame(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }]);
            }
        }

        fn type_task(&mut self, text: &str) {
            self.frame(vec![Event::Text(text.into())]);
            self.key(Key::Enter, Modifiers::NONE);
        }
    }

    #[test]
    fn a_new_note_accepts_typing_without_a_title_or_mouse_click() {
        let root = std::env::temp_dir().join(format!("magnetite-new-note-keys-{}", std::process::id()));
        let mut w = Window::open(&root);
        w.frame(vec![]);
        w.key(Key::N, Modifiers::COMMAND | Modifiers::SHIFT);
        w.frame(vec![Event::Text("Cell division".into())]);
        w.key(Key::Enter, Modifiers::NONE);
        w.frame(vec![Event::Text("Mitosis".into())]);
        w.key(Key::S, Modifiers::COMMAND);
        let note = w.app.st.open_note.as_ref().unwrap();
        assert_eq!(note.text, "Cell division\nMitosis");
        assert_eq!(note.rel, "Notes/Cell division.md");
        w.frame(vec![]);
        w.frame(vec![Event::Text(" review".into())]);
        w.key(Key::S, Modifiers::COMMAND);
        assert_eq!(
            std::fs::read_to_string(root.join("notes/Notes/Cell division.md")).unwrap(),
            "Cell division\nMitosis review"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn switching_views_commits_inline_title_and_escape_cancels_calendar_entry() {
        let root = std::env::temp_dir().join(format!("magnetite-view-keys-{}", std::process::id()));
        let mut w = Window::open(&root);
        let inbox = w.app.st.store.inbox_id();
        let id = w.app.st.store.add_task(inbox, "Original title");
        w.app.st.selection = Selection::List(inbox);
        w.app.st.select_task(id);
        w.frame(vec![]);
        w.frame(vec![]);

        w.key(Key::Enter, Modifiers::NONE);
        w.frame(vec![]);
        let rename = Id::new("tempo.list.rename");
        assert!(w.ctx.memory(|m| m.has_focus(rename)));
        w.key(Key::A, Modifiers::COMMAND);
        w.frame(vec![Event::Text("Revised title".into())]);
        w.key(Key::Num4, Modifiers::COMMAND);
        assert_eq!(w.app.st.settings.view, ViewMode::Calendar);
        assert_eq!(w.app.st.store.task(id).unwrap().title, "Revised title");

        w.key(Key::Enter, Modifiers::NONE);
        w.frame(vec![Event::Text("Draft task".into())]);
        assert!(w.ctx.memory(|m| m.focused().is_some()));
        w.key(Key::Escape, Modifiers::NONE);
        assert_eq!(w.app.st.selected_task, Some(id));
        w.frame(vec![]);
        assert!(w.ctx.read_response(Id::new("cal_quick_add")).is_none());
        assert_eq!(w.app.st.store.tasks.len(), 1);
        w.key(Key::Num1, Modifiers::COMMAND);
        w.frame(vec![]);
        assert!(w.ctx.read_response(rename).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn settings_keeps_background_tasks_out_of_keyboard_actions() {
        let root = std::env::temp_dir().join(format!("magnetite-settings-keys-{}", std::process::id()));
        let mut window = Window::open(&root);
        let st = &mut window.app.st;
        let inbox = st.store.inbox_id();
        let id = st.store.add_task(inbox, "Read chapter four");
        st.store.add_task(inbox, "Prepare class notes");
        st.selection = Selection::List(inbox);
        st.select_task(id);
        window.frame(vec![]);
        window.frame(vec![]);

        window.key(Key::Comma, Modifiers::COMMAND);
        assert!(window.app.st.show_settings);
        for (key, modifiers) in [
            (Key::ArrowDown, Modifiers::NONE),
            (Key::D, Modifiers::COMMAND),
            (Key::Space, Modifiers::NONE),
            (Key::Delete, Modifiers::NONE),
        ] {
            window.key(key, modifiers);
            let st = &window.app.st;
            assert_eq!(st.selected_task, Some(id), "selection changed on {key:?}");
            assert_eq!(st.store.tasks.len(), 2, "task count changed on {key:?}");
            assert_eq!(st.store.task(id).unwrap().status, model::Status::Todo);
        }
        window.key(Key::Comma, Modifiers::COMMAND);
        assert!(!window.app.st.show_settings);
        window.key(Key::D, Modifiers::COMMAND);
        assert_eq!(window.app.st.store.tasks.len(), 3);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hidden_window_fires_reminder_and_saves_without_a_ui_frame() {
        let root = std::env::temp_dir().join(format!("magnetite-hidden-{}", std::process::id()));
        let mut window = Window::open(&root);
        let app = &mut window.app;
        app.st.settings.notifications = false;
        let id = app.st.store.add_task(app.st.store.inbox_id(), "Review notes");
        app.st.store.task_mut(id).unwrap().reminder = Some(model::now());
        app.save_due = Some(Instant::now());
        for _ in 0..2 {
            let mut raw = RawInput::default();
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().minimized = Some(true);
            let _ = window.ctx.run_ui(raw, |ui| app.logic(ui.ctx(), &mut window.frame));
        }
        assert!(app.st.reminder_alerts.contains(&id));
        assert!(root.join("tasks.json").is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn typed_tasks_reach_disk_and_survive_a_restart() {
        let root = std::env::temp_dir().join(format!("magnetite-entry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut window = Window::open(&root);
        window.frame(vec![]);
        window.frame(vec![]);

        // Cmd/Ctrl+N focuses the entry bar; Enter adds and keeps the cursor there for the next task.
        window.key(Key::N, Modifiers::COMMAND);
        window.type_task("Geology quiz today 5pm !high #science every week");
        window.type_task("Read chapter 4 tomorrow");
        assert!(window.ctx.memory(|m| m.has_focus(Id::new("tempo.quick_add"))));
        assert!(window.app.st.quick_add_text.is_empty());

        // Saves are debounced; the next frame after the deadline writes the file.
        std::thread::sleep(TASK_SAVE_DEBOUNCE + Duration::from_millis(150));
        window.frame(vec![]);
        assert!(!window.app.st.store.dirty);
        let on_disk = std::fs::read_to_string(root.join("tasks.json")).unwrap();
        assert!(on_disk.contains("Geology quiz") && on_disk.contains("Read chapter 4"));
        drop(window);

        let reopened = Window::open(&root);
        let store = &reopened.app.st.store;
        let find = |title: &str| store.tasks.iter().find(|t| t.title == title).unwrap_or_else(|| panic!("{title:?} was not saved"));
        let today = model::today();
        let quiz = find("Geology quiz");
        assert_eq!(quiz.due, Some(today));
        assert_eq!(quiz.due_time, NaiveTime::from_hms_opt(17, 0, 0));
        assert_eq!(quiz.priority, Priority::High);
        assert_eq!(quiz.tags, ["science"]);
        let repeat = quiz.recurrence.as_ref().expect("weekly repeat was not saved");
        assert_eq!((repeat.every, repeat.unit), (1, RecurUnit::Week));
        assert_eq!(find("Read chapter 4").due, today.succ_opt());
        assert_eq!(store.tasks.len(), 2);
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }
}
