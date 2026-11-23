//! Top-level window: layout, sidebar, header, global shortcuts, dialogs,
//! toasts, auto-save and repaint scheduling.
//!
//! egui only repaints on input. Timers (reminders, the focus timer,
//! auto-save, toast expiry) ask for a single delayed repaint via
//! `request_repaint_after`, so an idle window uses ~0% CPU.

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

pub struct MagnetiteApp {
    st: AppState,
    /// (theme, accent, zoom) last applied to the context.
    applied_theme: Option<(ThemeChoice, [u8; 3], u32)>,
    applied_fonts: Option<bool>,
    /// When the task store first became dirty (debounced save).
    dirty_since: Option<Instant>,
    was_focused: bool,
}

impl MagnetiteApp {
    pub fn new(cc: &eframe::CreationContext<'_>, root: PathBuf) -> Self {
        let st = AppState::new(Storage::new(root));
        let mut app = Self { st, applied_theme: None, applied_fonts: None, dirty_since: None, was_focused: true };
        app.sync_style(&cc.egui_ctx);
        app
    }

    fn sync_style(&mut self, ctx: &egui::Context) {
        let s = &self.st.settings;
        if self.applied_fonts != Some(s.system_fonts) {
            ctx.set_fonts(theme::fonts(s.system_fonts));
            self.applied_fonts = Some(s.system_fonts);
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
        let cmd = Modifiers::COMMAND;
        let cmd_shift = Modifiers::COMMAND | Modifiers::SHIFT;
        let sc = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(m, k)));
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
        if sc(cmd, Key::Comma) {
            st.show_settings = !st.show_settings;
        }
        if sc(cmd, Key::S) && st.save_all() {
            st.toast_ok("Saved");
        }
        if st.section == Section::Tasks {
            for (k, v) in [(Key::Num1, ViewMode::List), (Key::Num2, ViewMode::Kanban), (Key::Num3, ViewMode::Matrix), (Key::Num4, ViewMode::Calendar)] {
                if sc(cmd, k) {
                    st.settings.view = v;
                    st.settings_dirty = true;
                }
            }
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F1)) {
            st.show_shortcuts = !st.show_shortcuts;
        }

        // Keys that only apply when no text field has focus.
        let typing = ctx.memory(|m| m.focused().is_some());
        if !typing {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                if st.palette.open {
                    st.palette.open = false;
                } else if st.show_shortcuts {
                    st.show_shortcuts = false;
                } else if st.show_settings {
                    st.show_settings = false;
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
                    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Space)) {
                        if st.store.toggle_done(id) {
                            st.toast_ok("Recurring task: next occurrence scheduled");
                        }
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
        let mut next: Option<Duration> = None;
        let mut want = |d: Duration| next = Some(next.map_or(d, |n: Duration| n.min(d)));

        // Debounced task save.
        if self.st.store.dirty || self.st.settings_dirty {
            let since = *self.dirty_since.get_or_insert_with(Instant::now);
            let el = since.elapsed();
            if el >= TASK_SAVE_DEBOUNCE {
                if let Err(e) = self.st.storage.save_tasks(&mut self.st.store) {
                    self.st.toast_err(format!("Could not save tasks: {e}"));
                    // Don't hammer the disk on persistent failure.
                    self.dirty_since = Some(Instant::now() + Duration::from_secs(5));
                } else {
                    self.dirty_since = None;
                }
                if self.st.settings_dirty {
                    match self.st.storage.save_settings(&self.st.settings) {
                        Ok(()) => self.st.settings_dirty = false,
                        Err(e) => self.st.toast_err(format!("Could not save settings: {e}")),
                    }
                }
            } else {
                want(TASK_SAVE_DEBOUNCE - el);
            }
        } else {
            self.dirty_since = None;
        }

        // Idle auto-save for the open note.
        let idle = Duration::from_secs_f32(self.st.settings.autosave_secs);
        if let Some(n) = self.st.open_note.as_ref() {
            if let Some(t) = n.last_edit {
                let el = t.elapsed();
                if el >= idle {
                    if !self.st.flush_note() {
                        if let Some(n) = self.st.open_note.as_mut() { n.last_edit = Some(Instant::now() + Duration::from_secs(5)); }
                        want(idle + Duration::from_secs(5));
                    }
                } else {
                    want(idle - el);
                }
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
        self.st.toasts.retain(|t| t.created.elapsed() < life || t.kind == ToastKind::Error && t.created.elapsed() < life * 2);
        if let Some(t) = self.st.toasts.iter().map(|t| t.created.elapsed()).min() {
            want(life.saturating_sub(t).max(Duration::from_millis(50)));
        }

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

    // ------------------------------------------------------------------
    // Sidebar
    // ------------------------------------------------------------------

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let st = &mut self.st;
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 8.0) / 2.0;
            for (sec, label) in [(Section::Tasks, "✔  Tasks"), (Section::Notes, "📝  Notes")] {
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
            let label = fit_text(ui, label, max_label_w);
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
                st.selection = sel;
                st.filter.clear();
            }
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("LISTS").small().strong().color(ui.visuals().weak_text_color()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.menu_button(RichText::new("＋").strong(), |ui| {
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

        // Top-level lists.
        let top: Vec<Id> = st.store.lists_in(None).iter().map(|l| l.id).collect();
        for lid in top {
            Self::list_row(ui, st, lid, 0.0);
        }
        // Folders.
        let folders: Vec<(Id, String, bool)> =
            st.store.folders_sorted().iter().map(|f| (f.id, f.name.clone(), f.collapsed)).collect();
        for (fid, name, collapsed) in folders {
            let sel = Selection::Folder(fid);
            let count = st.count_for(&sel);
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
                    Self::list_row(ui, st, lid, 14.0);
                }
            }
        }

        // Tags.
        let tags = st.store.all_tags();
        if !tags.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new("TAGS").small().strong().color(ui.visuals().weak_text_color()));
            for tag in tags {
                let sel = Selection::Tag(tag.clone());
                let count = st.count_for(&sel);
                let r = Self::sidebar_row(ui, st.selection == sel, ("#", None), &tag, count, false);
                if r.clicked() {
                    st.selection = sel;
                    st.filter.clear();
                }
            }
        }
        ui.add_space(12.0);
    }

    fn list_row(ui: &mut egui::Ui, st: &mut AppState, lid: Id, indent: f32) {
        let Some(list) = st.store.list(lid) else { return };
        let name = list.name.clone();
        let color = theme::rgb(list.color);
        let folder = list.folder;
        let sel = Selection::List(lid);
        let count = st.count_for(&sel);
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
            if let Some(t) = st.store.task_mut(p.0) {
                t.list = lid;
            }
            st.toast(format!("Moved to {name}"));
        }
        if r.clicked() {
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
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            let toggle = ui.add(egui::Button::new(if st.focus_mode { "☰" } else { "◧" }).frame(false));
            if toggle.on_hover_text("Toggle sidebar / focus mode (Ctrl/Cmd+Shift+F)").clicked() {
                st.focus_mode = !st.focus_mode;
            }
            ui.label(RichText::new("Magnetite").strong().color(theme::accent(&st.settings)));
            ui.add_space(12.0);
            let search_w = (ui.available_width() * 0.38).clamp(160.0, 420.0);
            let hint = format!("🔍  Search or run a command…   {}", shortcut_text(ui.ctx(), "K"));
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
        ui.horizontal(|ui| {
            let title = st.selection_title();
            ui.heading(title);
            let open = st.count_for(&st.selection.clone());
            if open > 0 {
                ui.label(RichText::new(format!("{open} open")).color(ui.visuals().weak_text_color()));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // View switcher (segmented).
                for v in ViewMode::ALL.iter().rev() {
                    let sel = st.settings.view == *v;
                    let r = ui.add(egui::Button::selectable(sel, v.label()));
                    if r.on_hover_text(format!("{} view", v.label())).clicked() && !sel {
                        st.settings.view = *v;
                        st.settings_dirty = true;
                    }
                }
                ui.separator();
                let mut sc = st.settings.show_completed;
                if ui.toggle_value(&mut sc, "✔").on_hover_text("Show completed tasks").changed() {
                    st.settings.show_completed = sc;
                    st.settings_dirty = true;
                }
                let cur = st.settings.sort;
                egui::ComboBox::from_id_salt("sort")
                    .selected_text(format!("⇅ {}", cur.label()))
                    .width(110.0)
                    .show_ui(ui, |ui| {
                        for s in SortBy::ALL {
                            if ui.selectable_label(cur == s, s.label()).clicked() {
                                st.settings.sort = s;
                                st.settings_dirty = true;
                            }
                        }
                    });
                let fw = (ui.available_width() - 8.0).clamp(80.0, 200.0);
                let r = ui.add(egui::TextEdit::singleline(&mut st.filter).hint_text("Filter…").desired_width(fw));
                if r.has_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
                    st.filter.clear();
                    r.surrender_focus();
                }
            });
        });
        ui.add_space(4.0);
        crate::quickadd::quick_add_bar(ui, st);
        ui.add_space(6.0);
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

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let st = &self.st;
        ui.horizontal(|ui| {
            let weak = ui.visuals().weak_text_color();
            let open = st.store.tasks.iter().filter(|t| !t.is_done()).count();
            let overdue = st.overdue_count();
            ui.label(RichText::new(format!("{open} open")).small().color(weak));
            if overdue > 0 {
                ui.label(RichText::new(format!("· {overdue} overdue")).small().color(Color32::from_rgb(230, 90, 80)));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let unsaved = st.store.dirty || st.settings_dirty || st.open_note.as_ref().is_some_and(|n| n.last_edit.is_some());
                let (txt, tip) = if unsaved { ("● Saving…", "Changes are saved automatically") } else { ("✔ Saved", "All changes saved") };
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
                if ui.input(|i| i.key_pressed(Key::Enter)) {
                    confirmed = true;
                }
            });
            if modal.should_close() {
                close = true;
            }
            if confirmed {
                Self::run_confirm(st, c.action);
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
                .show(ctx, |ui| shortcuts_help(ui));
            st.show_shortcuts = open;
        }
    }

    fn run_confirm(st: &mut AppState, action: ConfirmAction) {
        match action {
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
                    Ok(_) => {
                        if closes_note { st.open_note = None; }
                        st.toast("Moved to trash (restore it from the Trash in the notes sidebar)");
                    }
                    Err(e) => st.toast_err(format!("Could not delete: {e}")),
                }
            }
            ConfirmAction::EmptyNoteTrash => match st.notes.empty_trash() {
                Ok(n) => st.toast(format!("Trash emptied ({n} item(s))")),
                Err(e) => st.toast_err(format!("Could not empty trash: {e}")),
            },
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
        egui::Panel::bottom("status_bar")
            .frame(egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(10, 2)))
            .show(ui, |ui| self.status_bar(ui));

        if !self.st.focus_mode {
            let r = egui::Panel::left("sidebar")
                .resizable(true)
                .default_size(self.st.settings.sidebar_width)
                .size_range(160.0..=420.0)
                .show(ui, |ui| self.sidebar(ui));
            let w = r.response.rect.width();
            if (w - self.st.settings.sidebar_width).abs() > 2.0 && !ui.input(|i| i.pointer.any_down()) {
                self.st.settings.sidebar_width = w.round();
                self.st.settings_dirty = true;
            }
            if self.st.section == Section::Tasks && self.st.selected_task.is_some() {
                egui::Panel::right("detail")
                    .resizable(true)
                    .default_size(360.0)
                    .size_range(280.0..=640.0)
                    .show(ui, |ui| views::detail::show(ui, &mut self.st));
            }
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(ui.style()).inner_margin(egui::Margin::symmetric(16, 8)))
            .show(ui, |ui| self.central(ui));

        self.dialogs(&ctx);
        crate::settings_ui::show(&ctx, &mut self.st);
        crate::palette::show(&ctx, &mut self.st);
        crate::reminders::show(&ctx, &mut self.st);
        self.toasts(&ctx);

        if let Some(d) = self.housekeeping(&ctx) {
            ctx.request_repaint_after(d);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.st.save_all();
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }
}

// ----------------------------------------------------------------------
// Helpers
// ----------------------------------------------------------------------

/// Truncate `s` to fit `max_w` points in the 14pt proportional font.
fn fit_text(ui: &egui::Ui, s: &str, max_w: f32) -> String {
    let font = egui::FontId::proportional(14.0);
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
        ("— Editor —", String::new()),
        ("Bold / Italic / Strikethrough", format!("{m}B  /  {m}I  /  {m}Shift+X")),
        ("Inline code / Link", format!("{m}E  /  {m}K (in editor)")),
        ("Heading 1–3 / Normal text", format!("{m}Alt+1…3  /  {m}Alt+0")),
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
