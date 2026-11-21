# Tempo developer notes

Tempo is a memory-frugal productivity app in Rust built on **eframe/egui 0.35** with the
**glow** (OpenGL) backend. Rust toolchain: 1.94 (do NOT bump eframe; 0.36+ needs Rust 1.95).

## Design goals (apply to every module)

* **Low memory, low CPU.** No per-frame heap churn where easily avoidable; no caches that grow
  without bound; no background threads unless essential; nothing that forces continuous repaints.
  egui repaints only on input. If you need a timer, return/request a single
  `ctx.request_repaint_after(d)`; never call `request_repaint()` every frame.
* **No new dependencies** unless absolutely unavoidable (ask the integrator first). Current deps:
  `eframe` (glow, default_fonts, wayland, x11), `serde`, `serde_json`, `chrono`.
* **Correctness first.** No panics on user data: no `unwrap()` on anything derived from user input
  or files, careful char vs byte indexing (text is UTF-8; egui cursors are *char* indices).
* Polished UX: consistent spacing, hover tooltips, keyboard support, empty states.

## Module ownership / contracts

Core (owned by the integrator; read but do not edit): `main.rs`, `app.rs`, `model.rs`,
`storage.rs`, `state.rs`, `theme.rs`, `widgets.rs` (except `date_picker_button`, see below),
`views/mod.rs`, `notes/store.rs`, `notes/mod.rs`.

Every view module exposes `pub fn show(ui: &mut egui::Ui, st: &mut AppState)`.
Public signatures already used by `app.rs`/others MUST be kept exactly (see the stub files).
You may add any private items and new public items in files you own.

Key shared APIs:
* `st.store: TaskStore` (model.rs): `add_task`, `insert_task`, `task`, `task_mut` (marks dirty),
  `delete_task`, `set_status` (handles completion + recurrence roll-forward, returns true if rolled),
  `toggle_done`, `reorder(id, before)`, `duplicate_task`, `lists_in(folder)`, `folders_sorted()`,
  `inbox_id()`, `all_tags()`. Mutating through `task_mut` sets `store.dirty`; app.rs saves debounced.
  If you mutate `store.tasks` directly, set `store.dirty = true`.
* `st.query(include_done) -> Vec<Id>`: tasks of the current selection, filtered by `st.filter`
  and sorted by `st.settings.sort`.
* `st.in_selection(&task)`: membership test for the current sidebar selection.
* `st.select_task(id)` opens the detail panel. `st.delete_task_with_undo(id)`.
* `st.toast(..)`, `st.toast_ok(..)`, `st.toast_err(..)`.
* `st.today`, `st.now` are refreshed each frame. `st.settings` (+ set `st.settings_dirty = true`
  after changing it).
* `views::task_context_menu(ui, st, id)`: the shared right-click menu. Use it on every task item:
  `resp.context_menu(|ui| crate::views::task_context_menu(ui, st, id));`
* `views::DragTask(Id)`: the drag-and-drop payload for tasks. Use it for all task drags so
  drops onto sidebar lists work everywhere.
* `theme::palette(ui, &st.settings)` -> shared colours; `theme::bold(size)` -> bold `FontId`
  (a real bold system font if available); `widgets::{due_label, friendly_date, friendly_time,
  priority_color, list_color, pill, ellipsize, date_picker_button, time_picker}`.
* Notes: `st.notes: NoteStore` (notes/store.rs), `st.open_note: Option<OpenNote>`,
  `st.open_note(rel)`, `st.flush_note()`. `OpenNote.last_edit = Some(Instant::now())` after edits
  triggers idle auto-save in app.rs.

## egui 0.35 API facts (differs from older egui!)

Sources: `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/egui-0.35.0/src/` (also
`epaint-0.35.0`, `emath-0.35.0`, `eframe-0.35.0`). **Grep the source when unsure** rather than
guessing from older egui versions.

* `eframe::App::ui(&mut self, ui: &mut egui::Ui, frame)` replaces `update(ctx, frame)`.
* Panels: `egui::Panel::left(id) / right / top / bottom` with `.resizable()`, `.default_size()`,
  `.size_range()`, `.show(ui, |ui| ..)` (nested inside a Ui). `egui::CentralPanel::default().show(ui, ..)`.
* Close a menu/popup from inside: `ui.close()` (not `close_menu`).
* `egui::Button::selectable(selected, text)`; `ui.selectable_label(sel, text)`;
  `ui.toggle_value(&mut b, text)`.
* `ui.push_id(salt, ..)` requires `salt: Hash + Debug`.
* `egui::Modal::new(id).show(ctx, |ui| ..)` → `ModalResponse { response, backdrop_response, inner }`,
  `.should_close()`.
* `egui::Window::new(title).open(&mut bool).show(ctx, ..)` (takes `&Context`).
* `egui::Frame::new().fill(..).corner_radius(..).inner_margin(egui::Margin::symmetric(i8, i8))`
  (Margin uses `i8`, CornerRadius uses `u8`).
* `painter.rect_stroke(rect, radius, stroke, egui::StrokeKind::Inside)` (StrokeKind is required).
* Drag & drop: `ui.dnd_drag_source(id, payload, |ui| ..)`, `response.dnd_hover_payload::<T>()`,
  `response.dnd_release_payload::<T>()`, `ui.dnd_drop_zone::<T, _>(frame, |ui| ..)`.
* Keyboard: `ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::B)))`.
  `Modifiers::COMMAND` is Cmd on macOS and Ctrl elsewhere. `consume_shortcut` matches even if extra
  Shift is held ⇒ check the Shift variant FIRST.
* `ctx.memory(|m| m.focused())` → focused widget id, if any.
* TextEdit: `egui::TextEdit::multiline(&mut String)`, `.id(id)`, `.layouter(&mut layouter)`
  where `layouter: &mut dyn FnMut(&Ui, &dyn TextBuffer, f32) -> Arc<Galley>`; inside use
  `ui.fonts_mut(|f| f.layout_job(job))`. `.show(ui)` → `TextEditOutput { response, galley,
  galley_pos, text_clip_rect, state, cursor_range }`. `response` is an `AtomLayoutResponse`
  (use `.response` field on it for a plain `Response` if needed — check the source).
* Cursor/selection: `egui::text::CCursorRange::two(CCursor::new(a), CCursor::new(b))`,
  `egui::text::CCursor { index: CharIndex(usize) }` (`CharIndex` is a newtype in epaint
  `text/index.rs`). Load/modify/store state: `egui::TextEdit::load_state(ctx, id)`,
  `state.cursor.set_char_range(Some(range))`, `state.store(ctx, id)` / `TextEdit::store_state`.
* `TextFormat { font_id, color, background, italics, underline, strikethrough, valign, line_height,
  extra_letter_spacing, coords, expand_bg }`. Italic is synthetic (`italics: true`).
  Bold: use `theme::bold(size)` font id.
* `ui.ctx().os() == egui::os::OperatingSystem::Mac` to show ⌘ vs Ctrl.

## Building & checking

You work in your OWN isolated copy of the repo (given in your prompt). Use:

```
cargo check 2>&1 | grep -E '^(error|warning)' -A 12 | head -100
cargo test <your_module>
cargo clippy 2>&1 | grep -A 8 'src/<your file>'
```

Warnings about unused items in *other* (stub) modules are expected; keep YOUR files warning-free
(clippy too). Write unit tests for all pure logic you add (`#[cfg(test)] mod tests`).

## IMPORTANT: never mark the store dirty every frame

`TaskStore::task_mut`, `list_mut`, `folder_mut` set `store.dirty = true` unconditionally (which
triggers a disk write). Never call them just to *render* or to bind a widget directly every frame.
Pattern for editors:

```rust
let Some(orig) = st.store.task(id).cloned() else { return };
let mut t = orig.clone();
// ... widgets edit `t` ...
if t != orig { if let Some(dst) = st.store.task_mut(id) { *dst = t; } }
```

Use `st.store.set_status` / `toggle_done` for completion (handles recurrence + bookkeeping).
When a task's `reminder` changes, reset `reminder_fired = false`.

## Other contracts added

* `st.editor.focused` (EditorState): set by the editor each frame; app.rs leaves Cmd+K to the
  editor while it is focused.
* `st.reminder_alerts: Vec<Id>`: reminders module queues fired reminders here and shows them via
  `reminders::show(ctx, st)` (called by app.rs every frame).
* `reminders::notify(title, body)`: best-effort desktop notification (used by pomodoro too).
* `st.notes_ui.request_new_note`: set by Cmd+Shift+N and the palette; notes UI creates a note.
* `st.name_dialog = Some((NameDialog::NewList{folder: None}, String::new()))` opens the app's
  name dialog (new list/folder, rename).
* `st.confirm = Some(Confirm{..})` with `ConfirmAction::{DeleteList, DeleteFolder, TrashNote(rel),
  EmptyNoteTrash}` opens a confirmation dialog handled by app.rs.
