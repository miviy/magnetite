# Magnetite developer notes

Magnetite is a memory-frugal productivity app in Rust built on **eframe/egui 0.35** with the
**glow** (OpenGL) backend. Rust toolchain: 1.94 (do NOT bump eframe; 0.36+ needs Rust 1.95).

## Design goals (apply to every module)

* **Low memory, low CPU.** No per-frame heap churn where easily avoidable; no caches that grow
  without bound; no background threads unless essential; nothing that forces continuous repaints.
  egui repaints only on input. If you need a timer, return/request a single
  `ctx.request_repaint_after(d)`; never call `request_repaint()` every frame.
* **No new dependencies** unless absolutely unavoidable (ask the integrator first). Current deps:
  `eframe` (glow, default_fonts, wayland, x11), `serde`, `serde_json`, and `chrono`. The editor uses
  `icu_normalizer` and `unicode-segmentation` for Unicode text, and `image` (PNG, JPEG, GIF, WebP
  and BMP decoders only; eframe already builds it for the clipboard) for pictures in notes. On macOS, `objc2`
  and `objc2-app-kit` connect the Quit menu item to the window’s save-on-close handling, show the print
  panel and reach the system spell checker; `objc2-foundation` (already built as part of
  `objc2-app-kit`) is named for its types. On Windows, `windows-sys` (already built for eframe) makes
  the print folders private to the user and reaches the spell checking API. On Linux, spell checking
  loads Enchant at run time with `dlopen` (through `libc`), so it's not a build or package dependency.
  `minisign-verify` (no dependencies of its own) checks update signatures. `arboard` (already built
  for eframe's own copy and paste) reads the formatted text another app copied.
* **Correctness first.** No panics on user data: no `unwrap()` on anything derived from user input
  or files, careful char vs byte indexing (text is UTF-8; egui cursors are *char* indices).
* Polished UX: consistent spacing, hover tooltips, keyboard support, empty states.

## Equations (`notes/math/`)

Equations are LaTeX in the note's Markdown, `$...$` in a line and `$$...$$` as a block. Nothing else
is saved. We draw them ourselves: a web view or a TeX crate would cost far more than this does.

* `dollars.rs` decides which dollars are equations, for every view. The opening one has no space
  after it, the closing one no space before it and no digit after it, so "$5 and $10" is text.
  `settings.note_equations` reaches it through `dollars::enable` in `AppState::sync_markdown`, like
  "Text highlighting" above; when off, no dollar means anything, and the file is the same either
  way. A note's name is made as if there were none (`dollars::without`).
* `parse.rs` reads LaTeX into a tree, with limits on length, depth and size, and returns a problem
  with its place instead of guessing. `symbols.rs` and `metrics.rs` are tables, the latter written
  by `scripts/math-font.py` with the font. `layout.rs` places the parts by TeX's rules and the
  font's own constants. `draw.rs` fills an egui galley, or a PNG for printing (`Printer`).
* Text beside a picture is laid out in parts (`images/wrap.rs`), so go through `math::lay_out`, which
  gives each part its equations. One on its own line goes below the picture.
* The font (`assets/math`) is a subset of STIX Two Math under a new name, as its licence asks. A new
  symbol needs a line in `symbols.rs` and a run of the script.
* In formatted editing an equation is one character, `math::PLACE`, with its LaTeX in `Attr::math`,
  so the caret, selection, undo and Vim treat it as a letter. A block one is `Kind::Equation`.
  `math::lay_out` replaces the drawn place in the finished galley. Sections of a `LayoutJob` merge
  when their formats are equal, so find a place by its byte offset, never by its section.
* In reading view each equation is a numbered private-use character. `page.rs` is an egui plugin that knows
  what each stands for in this pass, keeps layouts while they are on the page, and puts the LaTeX back into copied text.
  There are 1,024 of them (each is an entry in the bundled font): later equations on a page show, but copying them
  from reading view gives a placeholder instead of the LaTeX.
* An open equation form is written into the note before it is printed, copied or left: `editor::finish_form`.
* `editor/equation.rs` is the form (drawn equation, buttons, LaTeX field) and the preview under the
  caret in source mode; `editor/equation/drawn.rs` is the drawn equation's caret, mouse and keys; `editor/formatted/equations.rs` opens it, and writes the result back.
* The drawn equation is edited through its LaTeX, the only thing there is (`math/edit.rs`). `parse::read`
  is `parse` that also notes where a caret can stand (`Node::Stop`, a byte of the source) and what is
  a row, script or cell; `layout.rs` places the stops with the rest, and must place everything else as
  without them (`braces_and_places_leave_an_equation_as_it_is`). A byte may mean only one place, so
  `edit::braced` first puts braces around bare arguments (`x^2`). A key that would leave LaTeX that
  can't be read does nothing. An equation only looked at, or only moved to its own line, is written
  back as it was, without those braces.
* Printing puts each equation in the page as a PNG with its LaTeX as `alt`. AppKit's
  HTML reader ignores the size and margins the page gives any picture (a pixel becomes a point) and cuts sizes
  down to whole points, so `print/macos.rs` sets them itself (`size_pictures`). It does follow `vertical-align`.
* Tools that a new version adds to the note toolbar need a step in `customize.rs`
  (`TOOLBAR_VERSION`), or people who arranged their toolbar never see them.

## Module contracts

The shell in `app.rs` handles navigation, shortcuts and save scheduling. Task views
share `AppState` and edit the model through `TaskStore`. The note editor works on
one open document at a time. The notes sidebar owns navigation between
documents and `NoteStore` owns filesystem operations.

Key shared APIs:
* `st.store: TaskStore` (model.rs): `add_task`, `insert_task`, `task`, `task_mut` (marks dirty),
  `delete_task`, `set_status` (handles completion + recurrence roll-forward, returns true if rolled),
  `toggle_done`, `reorder(id, before)`, `duplicate_task`, `lists_in(folder)`, `folders_sorted()`,
  `inbox_id()`, `all_tags()`. Mutating through `task_mut` sets `store.dirty`; app.rs saves after
  `settings.autosave_secs`.
  If you mutate `store.tasks` directly, set `store.dirty = true`.
* `st.query(include_done) -> Vec<Id>`: tasks of the current selection, filtered by `st.filter`
  and sorted by `st.sort()`.
* `st.view()`, `st.sort()`, `st.shows_completed()`, `st.compact_task_rows()` and `st.note_look()`:
  the settings in effect for the shown list or open note. Read these, not the fields of
  `st.settings` (see "One note's or list's own settings").
* `st.in_selection(&task)`: membership test for the current sidebar selection.
* `st.select_task(id)` opens the detail panel. `st.delete_task_with_undo(id)`.
* **New tasks** (`quickadd/draft.rs`, on unless `settings.new_task_details` is off). While the
  add-task box has text, `st.new_task` holds the task it describes and the details panel edits it
  (`views::detail::show_new`, id `DRAFT_ID`, not in the store). A detail that differs from what the
  text alone gives was set by hand and wins over later typing; a new detail that can be *typed*
  needs a line in `NewTask::update`, `still_typed` and `whole`, one that only the panel sets needs
  nothing. Details set by hand outlive the text: they wait in an emptied box, and closing the app
  adds the task (`draft::keep`).
  Code that creates a task elsewhere calls `st.show_new_task(id)`. Both need `st.details_fit`: on a
  narrow window the details would cover the box.
* `st.toast(..)`, `st.toast_ok(..)`, `st.toast_err(..)`.
* `st.today`, `st.now` are refreshed each frame. `st.settings` (+ set `st.settings_dirty = true`
  after changing it).
* `views::task_context_menu(ui, st, id)`: the shared right-click menu. Use it on every task item:
  `resp.context_menu(|ui| crate::views::task_context_menu(ui, st, id));`
* `views::DragTask(Id)`: the drag-and-drop payload for tasks. Use it for all task drags so
  drops onto sidebar lists work everywhere.
* `theme::palette(ui, &st.settings)` -> shared colours; `theme::bold(size)` -> bold interface
  `FontId`; `widgets::{due_label, friendly_date, friendly_time,
  priority_color, list_color, pill, ellipsize, date_picker_button}`,
  and `views::calendar::editor::time_select` to pick a time. Show a time with `friendly_time`, which
  follows Settings > General > Clock; never format one with `%H:%M`.
* Notes: `st.notes: NoteStore` (notes/store.rs), `st.open_note: Option<OpenNote>`,
  `st.open_note(rel)`, `st.flush_note()`. `OpenNote.last_edit = Some(Instant::now())` after edits
  triggers idle auto-save in app.rs. `st.outside` is a document opened from another folder (see
  "Documents from other folders"); it and `st.open_note` are never both set.

## Desktop design conventions

Keep new UI consistent with these shared pieces instead of styling each view by hand.

* **Icons are painted, never font glyphs.** The bundled and system fonts lack many symbols
  (✕, ▾, 📂 and others render as empty boxes on macOS). Use `icons::Icon` with `icons::paint` /
  `icons::paint_sized`, `icons::button` (flat 28×26 icon button), `icons::small_button` (in-row
  controls such as removing a tag), `icons::labeled_button` (icon + label), `icons::menu_button`
  (label + chevron; open its menu with `egui::Popup::menu(&response)`) and `icons::disclosure`
  for collapsible rows. Menus and context menus are text only.
* **One selection style.** `theme::selected_fill(visuals)` marks the current item everywhere:
  sidebar rows, task rows, the open note, Settings pages and toggled toolbar buttons. Hover uses
  `visuals.widgets.hovered.weak_bg_fill`. `widgets::paint_item_bg` applies both.
* **Navigation rows.** `widgets::nav_row` (28 pt rows, icon column at `NAV_ICON_X`, label at
  `NAV_LABEL_X`, optional muted count) is used by the task sidebar, the trash and Settings;
  the notes tree uses the same row height and fills.
* **Drag to reorder** (`reorder.rs`). Every sidebar row can be dragged. A row becomes a drag
  source with `reorder::source(response, || SidebarDrag::…)` (the payload, made only when a drag
  starts, for lists, folders, tags, calendars and sidebar items; notes keep `NoteDrag` and tasks
  `DragTask`), and checks drops
  once it is drawn (`drop_on_task_row`, `drop_on_calendar`, `drop_on_note_nav`; a group or open
  folder passes its whole block so "after" lands below its rows). The top half of a row means
  before it, the bottom half after. A note folder's middle half means inside (its top and bottom
  quarters mean before and after); a list dropped anywhere on a list folder's row goes inside it,
  while a folder dropped there goes before or after it by halves. `reorder::paint` draws
  the line or outline on a foreground layer so later rows can't cover it, and `reorder::scrolled`
  scrolls a sidebar while something is dragged near its edge. Orders are stored where the items
  live: `order` of lists, folders and calendars (renumbered densely per group by `place_list`,
  `place_folder`, `place_calendar`, with `model::At` naming the spot), `TaskStore::tag_order`,
  the sidebar layouts (`SidebarLayout::with_moved`), and for notes `notes::order::NoteOrder` in
  `Settings/note-order.json`: names per folder (and which folders are notebooks), applied by
  `NoteStore::scan`, followed through renames and moves in `path_changed`. Reordering notes never touches their files; a drop in
  another folder goes through `move_into`. Each draggable item also has Move up / Move down in
  its menu, except the sidebar's own items (Settings > Layout orders those).
* **Pinned and starred notes** (`notes/marks.rs`, `Settings/note-marks.json`). `NoteMarks` holds
  paths only; nothing is written into a note. It is apart from the sidebar, so any view can ask
  `store.marks.is_pinned(rel)` / `is_starred(rel)` or list `store.starred()` (in the user's order,
  existing notes only). Change marks through `NoteStore::set_pinned`, `set_starred` and
  `place_starred`, which refuse what isn't a note and refresh the list. A pin is about the note's
  own folder: `scan_dir` puts pinned notes first and leaves `NoteOrder` alone, so unpinning puts a
  note back where it was. `NoteStore::place` therefore only takes a place among the note's own
  kind (pinned or not), and `note_drop` doesn't offer others. Whatever gives a note a new path
  must call `marks.follow` where it calls `order.follow`; trashed and archived notes keep their
  marks under `.trash/…` and `.archive/…`, and a note deleted for good or a new note at an old
  path starts with none. The Starred section is `notes/ui/starred.rs`.
* **One note's or list's own settings** (`settings_ui/item.rs`, opened by right-clicking it).
  `NoteOwn` (in `NoteMarks`, so it follows the note as pins do) and `ListOwn` (in `List`, so it
  goes wherever the list does, and covers the folders inside it) hold an `Option` per setting:
  `None` follows the app's. A choice stays the item's own even while it equals the app's, until
  its arrow gives it up. Controls in the window (the task header, the outline button, "Edit
  Markdown source", "Hide folders from sidebar", the toolbar's list menus) change the item's own
  choice where it has one, else the app's: go through `st.set_view`, `set_sort`,
  `set_show_completed`, `hide_sidebar_folders`, `toggle_note_look` and `set_list_choices` (whose
  menus can also start or give up a note's own). To add one: a field read with `read_known` (an
  unreadable value counts as not chosen), its accessor, and an `own_row` named as in Settings.
* **Choices and filters.** `widgets::segmented` for mutually exclusive modes in the window (the
  section switcher, task views, calendar Day/Week/Month); Settings uses menus instead.
  `widgets::search_field` for filter fields.
* **Text fields** (`textbox.rs`). Every field is a `textbox::TextBox` around its `TextEdit` (never
  a bare `TextEdit`, whose own box is tight and has no visible cursor place), and a number is a
  `textbox::Number` around its `DragValue`. Three looks: the soft box is the default;
  `TextBox::title` shows its box only on hover or focus, for a name edited where it is shown;
  `textbox::card` holds fields and buttons that are one thing (the add-task box, an event's place,
  link and notes), with `TextBox::in_card` inside and `card_line` between. Don't put a single
  field in a card. Nothing may move or change size on focus. `textbox::shape` draws the same box
  for something that isn't a `TextEdit`. The fill comes from the theme's `field` colour, except that
  a colour lighter than the page is toned a little towards the text. Dialogs need
  `widgets::dialog_frame`, or their fields touch the edge.
* **Themes** (`theme.rs`, catalog in `theme/palettes.rs`). A theme is seventeen
  colours (`theme::Colors`: background, sidebar, cards, fields, lines, text, secondary text, accent,
  success, warning, danger, and six for code: keywords, strings, numbers, functions, types,
  comments); `theme::visuals` mixes everything else from them, so never hard-code
  a colour: read `theme::current(ui)` (or `theme::colors(dark)` without a `Ui`), `theme::palette`,
  or the egui visuals (`hyperlink_color` is the accent). Text on an accent or danger fill uses
  `widgets::contrast_text` (black or white, by APCA lightness contrast), and a theme colour drawn
  on a fixed or other theme colour goes through `widgets::readable_on`. `settings.light_theme` /
  `dark_theme` are theme ids; `settings.theme_colors[theme id][token id]` holds the colours changed
  in Advanced colours as `#rrggbb`, saved with `theme::set_color` (a colour equal to the theme's
  own is removed). `Settings::accent` is only read when it
  differs from `theme::LEGACY_ACCENT`, a colour chosen before themes, which applies to every theme.
  `theme::radius()` is the corner radius (Settings > Appearance > Corners); use it, plus a little for
  cards, instead of fixed radii. A new palette needs a unique id, readable text (a test checks the
  contrast) and its credit in `palettes.rs` and `docs/credits.md`.
* **Tags** (`views/tags.rs`). A tag is only its name in `Task::tags`, compared with `tag_eq`;
  clean typed ones with `model::clean_tag`. `TaskStore::tag_colors` holds only colours the user
  picked (by lowercase name, left out of the file when empty); `tag_color` gives any other tag one
  from its name. Draw a tag with `tags::colors` (readable text and a tint for the surface under
  it). Change one everywhere through `tags::rename`, `tags::delete` or `tags::apply`, which also
  update the selection and filter. Archived tasks and earlier versions keep the tags they had.
  `AppState::filter` is a `TaskFilter` (text and picked tags): views test tasks with
  `filter.matcher()`, never the text alone.
* **No badges for metadata.** Task rows and cards show list names as a colour dot plus muted text.
  Tags are the exception: small tinted labels, since telling them apart is their purpose. Counts
  are plain muted numbers. Under a day header the row shows only the time, not the date again.
* **Window chrome** (`chrome.rs`): by default the top bar is the title bar. On macOS the window
  uses a full-size content view with a transparent title bar, so the system traffic lights sit in
  the bar (`chrome::leading_inset` keeps 72 pt free, none in full screen). On Windows and Linux the
  window is undecorated and the bar draws minimize/maximize/close; `chrome::resize_edges` resizes
  from the edges. `chrome::title_bar_area` must run before the bar's widgets so they keep their
  clicks. `Settings::standard_title_bar` is read once at startup (`storage::peek_standard_title_bar`),
  so the running mode lives in `AppState::integrated_title_bar`.
* **Notes home** (`notes/ui/home.rs`): the page shown while nothing is open. `Home::folder` is
  the notebook or folder it is about ("" = every note), and each one is a place for Back and
  Forward (`trail::Place::Home`). Go to one with `request_home` (or `Action::OpenFolder`), never by
  clearing `open_note`, so what was typed is saved first. `Page::build` works out the lists once
  per scan; the list of notes is drawn by hand so only rows in view cost anything, and only their
  notes are read (`Words`: a bounded cache, and a time limit per frame for slow disks). Its cards
  are mixed from the page's background, as `Palette::card` is the same colour in some themes.
* **Customization** (`customize.rs`): sidebar layouts and toolbar tools are stored as string ids
  (`LayoutItem::id`), never enum names, so unknown ids are skipped instead of breaking
  `settings.json`, and items a saved layout lacks appear with their default visibility. Check
  `settings.tasks_section` / `settings.notes_section` before offering anything from the other
  section (shortcuts, palette results, cross-links); `AppState::validate_section` keeps the window
  on a section that is on.
* **Settings dialog** (`settings_ui.rs` and `settings_ui/`). A centered `egui::Modal` keeps
  navigation and the close button above the scrolling page. Respect Reduce motion and
  release the search results and page data when the closing transition ends. Pages are listed in
  `pages::NAV` under Personalize, Apps and System; `SettingsTab::label` names them (the
  `Advanced` variant is "Data & storage", `Mcp` is "AI assistants"). Build every page from
  `controls`: `group` (a title over a card of rows), `row` / `switch_row` (label with its
  description under it, a reset arrow while it differs from the default, one control in the
  right-hand column), `wide_row` for a row whose controls sit under its text (theme galleries,
  lists of switches), `menu` / `choice` for any choice (never a segmented control), `slider` for
  sizes judged by eye, `number` for counts and durations, and `button` / `primary_button` /
  `danger_button` for actions. Every menu, number and field is `controls::CONTROL_W` wide (less in
  a narrow window, `control_w`), so the column lines up; a raw `ComboBox` goes through
  `controls::combo_box`. The description is one short sentence, always shown: no "?" icons. A value that can slow Magnetite or use more memory gets a `row_warning`
  under its row while it is set that way. Every row's label must be in `pages::INDEX` (with
  other words people might search for); a test draws each page and compares, so search can't
  miss a setting. Each page's settings go back to their defaults in `pages::reset`, behind the
  page's own "Restore defaults…".
* **New settings** are new fields at the end of `Settings` with a `Default`; the struct is
  `#[serde(default)]`, so a file without them keeps working. Store choices as string ids
  parsed with a fallback (`StartSection::from_id`, `GroupBy::from_id`), never as serde enums,
  so an unknown value can't make `settings.json` unreadable, and read numbers through an
  accessor that clamps them (`Settings::toast_life`, `notes_rescan`, `daily_notebook`).
  `Settings::focus_timer` off hides the timer everywhere (top bar, palette, task menus) and
  stops a running session; `shown_task_details` is what task rows and cards show.
* **Times nobody typed.** When a task gets a due time without one being chosen, start it at
  `Settings::default_due_time(day, now)` (Settings > Tasks > Default due time), which is always
  later than now, until the last minute of the day. Pass a reminder whose time of day wasn't chosen through
  `Settings::upcoming_reminder(at, now)`, so it can't go off the moment it is set. A task with only a
  date stays an all-day task.
* **Keyboard shortcuts** (`shortcuts.rs`) are customizable. Each one is a `shortcuts::Action`
  with a stable string id (saved in `settings.shortcuts`, which holds only changes from the
  defaults), a label, a `Scope` and default `Chord`s. Don't match an action's keys with
  `consume_shortcut`: take them where the action runs with
  `st.keymap.take(input, st.key_scopes, |a| ...)`. `app.rs` takes the Anywhere and Tasks keys and
  completing, deleting and undoing tasks; the list view takes its navigation keys; the note page
  and editor take theirs. `handle_shortcuts` sets `st.key_scopes` before anything draws. An inner
  scope wins (Note editor > Open note > Anywhere, Task list > Tasks > Anywhere), so the same keys
  can mean different things; the same keys twice in one scope is a conflict that Settings >
  Shortcuts flags. Matching is exact: extra Shift or Alt never matches. Keys that type text (no
  ⌘/Ctrl, and on macOS no Option) work only while no widget has focus, and the editor refuses
  them. Show keys with `st.keymap.hint(action)` or `st.keymap.tip(text, action)`; never write key
  text by hand. egui's own zoom keys are off (`zoom_with_keyboard = false`); zooming is a shortcut
  action too, and the same keys zoom an open note (Open note scope) or else the window (Anywhere):
  the note's zoom actions have the window's keys until they get their own (`Action::follows`). Esc, Tab/Shift+Tab, palette navigation and Enter/Esc inside fields stay fixed.
* **Fonts** (`fonts.rs`, families in `theme.rs`). Text uses six families: `Proportional`
  (interface), `theme::bold` (interface bold), `theme::note` / `note_bold` (note text) and
  `theme::heading` (note headings), and `Monospace` (code). Draw note text with those, never
  `FontId::proportional`, so Settings > Fonts reaches it; `theme::strong` makes note text bold.
  Every `FontDefinitions` given to egui must name all six (egui panics on an unknown family):
  tests use `theme::builtin_fonts()`. Choices are string ids (`fonts::Preset::id`, or `file:` +
  absolute path), so unknown ones fall back. Presets are typefaces the OS ships, found from a
  table of paths per platform; nothing new is bundled. A preset moves on to its next typeface
  when one fails to load; once all fail it says why on every rebuild and is disabled in the
  menu. System and Monospace stand in for the built-in fonts only when nothing of theirs is
  installed. A font file is read only when chosen,
  once per process while unchanged, and leaked into `'static` (64 MB budget) because egui copies
  owned font bytes for every font set. egui panics on a font its parser rejects, on a `head`
  with no usable units per em, and on glyphs too large for its atlas. So every file passes
  `fonts::faces` (stricter than skrifa's `FontRef::from_index`), and when it is added, a trial
  render of every character in a child process (`magnetite check-font <file>`, at 1 px per em,
  refusing glyphs over 8 em); a panic there ends the child, not the window. Files are drawn
  unhinted, so outlines scale linearly and the trial bounds a glyph's size in em at every size.
  In pixels it also grows with text size, zoom and the display's scale (8 em at 40 pt, 500%
  and 2× is 3200 px), and the trial doesn't know the GPU's texture limit, which egui's atlas
  can't exceed. So it is a bounded check of what egui panics on, not proof that any text
  renders. Settings keep each file's stamp (size and mtime, its bold siblings' too) from the
  check, with the files it drew identified by the SHA-256 of their bytes (`fonts::sha256`, std only), the bold sibling
  marked; the child is told that file, prints what it drew, and the window loads only those
  bytes. A check reads the files afresh, not bytes kept from before, since another file can
  have the same size and time. A file is loaded only while its stamp and the bytes read match; otherwise the area
  falls back to its default and the file list offers **Check again**. While a choice can't be
  used, `MagnetiteApp` looks at the files every few seconds (waking a visible window for it),
  so a file on a drive that comes back is used again (one that wasn't as its check found it when
  the build read it, missing or with the bold beside it gone, counts as away until then); one
  that is there but can't be read
  (its permissions changed, say) is offered **Check again** instead. The
  `fonts::tests::damaged_*` tests fuzz both checks. Font
  files are opened with `O_NONBLOCK` and capped at 32 MB; the chooser thread reads and checks a
  picked file. egui applies `set_fonts` when the next frame begins, so `MagnetiteApp` calls
  `theme::fonts_changed()` then, and any cache of laid-out galleys must include
  `theme::font_generation()` in its key.
* **Scrolling** (`scroll.rs`, Settings > General > Scrolling). egui glides after a wheel's notch
  (90% there in 0.1 s) and moves a trackpad's scrolling at once; `Scrolling::prepare`, called from
  `raw_input_hook` before egui reads the input, adds the two speeds and turns the glide off (also
  with Reduce motion). A `ScrollArea` needs nothing of its own. Don't read `Event::MouseWheel`
  where something is drawn: a notch can arrive scaled, or split into points. A view that zooms with
  the wheel (the note graph) takes `AppState::wheel` instead. Ctrl/⌘+wheel is untouched
  (`InputState::zoom_delta`). Windows and X11 count a trackpad in parts of a notch, which is how it
  is told from a wheel there.
* **Quick clicks** (`clicks.rs`). A tap on a trackpad, or any click in a slow frame, can press and
  let go within one frame. egui then takes the click where the pointer is by the end of it, and
  nothing sees the button held. `Clicks::prepare`, also called from `raw_input_hook`, leaves each
  frame one press or release at most and hands on the rest in the next, which is drawn at once, with
  the time and the modifiers it came with. So code that reacts to a press
  (`is_pointer_button_down_on`) needs nothing for it. Tests that give a `Context` its input
  themselves have to call it too, or send the press and the release apart.
* **Clicks on a moving page** (`Seen` in `notes/editor.rs`). egui finds what is clicked by where the
  last frame drew it, but a scrolling page has moved on by the frame that takes the click, so a caret
  placed by the new position lands a line off, or at the wrong end of a table cell. In a frame where a
  mouse button goes down or up, both note editors draw the page where it was last, and pictures that
  finished loading wait for the next frame.
* **Save state** is a single indicator in the top bar (a quiet check mark, or "Saving…"), with the
  data folder or note path on hover. There is no separate status bar.

## Document formats

`notes/format.rs` decides everything that differs between kinds of documents. A file's
extension gives its `Format` (Markdown, Text, Latex, or Code with a language from the
`LANGUAGES` table); `Kind` groups formats that share a toolbar. Never branch on `.md`
by hand: use `Format::of`, `format::stem` (name without extension), `format::label`
(what users see: `Intro`, `List.txt`) and `NoteEntry::shown_ext`.

* **Literal text.** The editor and the store never convert text. Saving writes the buffer
  as it is; renames, moves, trash and restore keep the extension; a format change renames
  only the extension (`NoteStore::change_format`, which also moves history).
* **Editing rules** come from `Format::editing(settings.markdown_in_text)`: plain text
  follows Markdown rules only when that setting is on. Ask the note
  (`OpenNote::format`), not `EditorState::format`, outside the editor's own drawing: the
  editor learns of a newly opened note when it draws it. `editor::sync` runs before the
  note bar.
* **Tools.** `Kind::tools` lists what a kind can use, `Format::allows` narrows it per
  language (no comments in JSON), and `Format::tool_label` names a tool in that syntax.
  `editor::format_action` applies a tool in the document's syntax; add new behaviour there.
  `Active::editor_unavailable` lets the keys of tools a format lacks keep their outer
  meaning (Cmd+K searches in a `.txt`).
* **Generic commands** (indent, comment, case, sort, Enter that keeps indentation and
  `\r\n`, URLs under the pointer) live in `notes/lines.rs`; LaTeX styling, outline and
  commands in `notes/latex.rs`. LaTeX's reading view (`notes/latex/reading.rs`) turns the
  source into Markdown and hands it to the Markdown reader, so it shares its look, links
  and Notebook paper; `Reading::position` maps a source caret to the page for scrolling. Every highlighter keeps all source characters and marks
  find matches through `markdown::Paint`.
* **Code files** are drawn by `lines::code` in the colours of `Format::language` (see "Code
  blocks" below); a data format without a language, such as CSV, stays plain.
* **History** of a non-Markdown document lives in `.history/.<ext>/<name>` with versions
  named `<stamp>.<ext>`, so it can't collide with a Markdown note's `.history/<name>`.
* Files over `MAX_EDIT_BYTES` and files that aren't text are refused by `NoteStore::open`
  with a message, and skipped by search.

## A note's page: margins and zoom (`notes/page.rs`, `notes/ui/zoom.rs`)

`NoteLook::place(pane)` is the one place that decides where a note's text goes; every view of a
note (formatted, source, reading, version preview) asks it. The page is the text column's width
plus the *normal* margins, centred in the pane and never wider than it. The margins lie inside the
page, so a margin moves its edge of the text in any window. In a pane under 640 pt they shrink in
proportion, and together they never take more than half the page. The defaults look as Magnetite
did before margins could be chosen.

* **Zoom** (`note_zoom`, or a note's own) multiplies the page: `Style::zoomed` for text, `Style::zoom`
  for padding and `images::view::Look::zoom` for pictures. Anything new that has a size in a note
  multiplies it by `style.zoom`. Controls drawn in a note (table strips, picture cards' buttons) and
  the rest of the window keep their size. `font_size` and `max_width` mean 100%. Draw with
  `NoteLook::fitted`, which holds back a zoom at which a letter could outgrow the glyph atlas.
* `st.set_note_zoom` changes the note's own zoom if it has one, else the zoom of all notes.
* **Steps.** Each zoom level lays out the whole note again (about 15 ms for 1 MB) and adds its glyph
  sizes to egui's atlas, which egui empties only when it is nearly full. So keys go to the next 10%,
  and pinching and the wheel to the next 5%. `zoom::pointer_factor` reads the wheel's own events:
  egui's `zoom_delta` spreads one notch over several frames, each a new layout.
* **The text stays put** (`editor::Zoomed`): what is under the pointer, or the top of the view for
  keys and the control. Before drawing at a new zoom the editor notes what the last frame drew there
  (a character's line, or a share of a block's height), lays out, and scrolls by the difference with
  `ctx.request_discard`, so no frame shows the text elsewhere. That needs the scroll area not to
  animate in that pass, and egui's `Grid` still has the old row heights in it, so the reading view
  is put right once more in the next frame (`Zoomed::settling`).

## Printing (`notes/print.rs`)

Print (button in the note bar, "…" menu, ⌘P/Ctrl+P while a note is open, palette) turns the open
document into one HTML page: Markdown through `markdown::html` (the reading view's block and inline
rules, every character escaped), LaTeX through its reading view, plain text and code as written.
Code is in colour (`html::code`) unless Settings > Notes > Colour code is off, in fixed colours that
read on the page's light grey, not the theme's.
Pictures go in as data URLs, sized to fit the page; files over 16 MB, web images and kinds a page
can't show print as their alt text. Every way in sets `notes_ui.request_print` to the open note's
path; `ui::leave` prints after the editor has taken what was typed before, and only if that note is
still open. A new note or version history asked for meanwhile waits for it. Margins are
`settings.paper_margins` (points on paper), not the margins on screen; pictures get what they leave
of the page (`picture_box`).

* **macOS:** `print/macos.rs` reads the HTML into an `NSAttributedString`, lays it out in an
  `NSTextView` the paper's width (light appearance, so dark mode still prints black on white) and
  runs an `NSPrintOperation` as a sheet on the window. AppKit turns a CSS pixel into a point, so
  the page uses `px` there (`Medium::TextView`) and `pt` for browsers. If AppKit can't read the
  page, it falls back to the browser. AppKit's HTML reader drops `text-indent` (keeping
  `margin-left` only for wrapped lines) and a paragraph's `border-left`, so `hang_list_items`
  gives each list item back its hanging mark (first line at its parent's text, which
  `markdown::html::mark_edges` reads from the page, and a tab stop where its wrapped lines start), quotes are a one-cell table, and a done item strikes only its text.
  Sibling items share one hang, widened for numbers from 10 up (`markdown::html::list_hangs`).
  Check layout changes on a real Mac.
* **Windows and Linux:** the page goes in a new folder inside the temp directory's private
  `magnetite-print` folder (`magnetite-print-<uid>` on Unix, refused if someone else made it or
  others can open it). On Windows both folders get their own access list, owned by and open to the
  user alone (`print/windows.rs`), since `TEMP` may be shared. The page
  opens in the default browser, whose `window.print()` shows its dialog; the Notes opener reports
  an opener that fails. The next print removes page folders over an hour old. Snap-packaged
  browsers (Firefox on Ubuntu) can't read the temp directory.

## Spell checking (`spell.rs`, `spell/{macos,windows,linux}.rs`)

Settings > General > Check spelling (on by default) underlines misspelled words with a wavy line in
the note editor (both modes), task titles, subtasks and notes, and event titles and notes.
Right-click a marked word for suggestions, Add to dictionary and Ignore (until Magnetite quits).
Everything is offline: words go to the computer's own checker and nowhere else.

* **Checkers.** macOS: `NSSpellChecker` with its own spell document tag (languages from System
  Settings). Windows: `ISpellCheckerFactory` through raw COM function tables (`windows-sys` has
  only the names), for the user's locale, its language, then `en-US`; each `CoInitializeEx` that
  succeeds is balanced when the checker is dropped. Linux: Enchant 2
  (`libenchant-2.so.2`) opened with `dlopen` for `LC_ALL`/`LC_MESSAGES`/`LANG`, the language, then
  English; with no Enchant or dictionary nothing is marked and Settings says what to install.
  "Add to dictionary" writes to that checker's user dictionary, shared with other apps; if the
  checker can't take the word, it is ignored for the session instead.
* **Cost.** The state is thread-local (UI thread only). The checker loads the first time a field
  needs it and turning the setting off unloads it. Each word goes to the system once; verdicts are
  cached (capped at 50,000, then cleared). Only the words on screen are looked at, even in a long
  paragraph, and the word at the caret isn't judged until the caret leaves it. `spell::generation()` changes whenever a
  verdict may have (setting toggled, word learned or ignored); caches keyed on it refresh.
* **What counts as a word.** UAX #29 words inside whitespace runs. Skipped: anything with digits,
  `_`, `.` or `:`, all caps, one letter, and runs that look like addresses, paths, emails, tags,
  mentions or markup (`spell::prose_run`), and pieces of a word cut by markup or inline code
  (`he**ll**o`). Curly apostrophes are looked up (and cached, learned, ignored) as `'`;
  suggestions keep the user's style.
* **Which text.** Markdown source: `markdown::prose` keeps body text and link labels (not code,
  URLs, wiki targets or markup). LaTeX source: `latex::prose` skips commands, math, comments,
  verbatim, `\verb`, `\texttt`, definitions (`\newcommand*`, `\def\foo#1`) and the arguments of naming commands (`\label`, `\ref`, `\cite`, `\begin`, …), following
  each across lines from the top of the file, a definition's body or the environment name of
  `\begin`/`\end` too when it starts on the next line (whatever is left open stops at a blank line). Formatted
  mode: each field's visible text minus code and bare/auto links. Code documents aren't checked.
* **Replacing.** The source editor sends a `Change` (undoable, checked against the word still being
  there); the formatted editor uses `rich::respell`: only the letters that change, each taking
  the styles of the letter at its place (a letter added at an end takes its neighbour's), so
  `re**ci**eve` becomes `re**ce**ive` and a link keeps its whole word, in one undo step;
  plain fields use `spell::field` (`spell::markdown_field` for task notes, which are Markdown), which
  saves an undo point, replaces the word and moves the caret after it. The note editors don't
  replace (nor do plain fields) while an input method is composing, and neither marks its
  text. The task view closes a field's spelling menu (`spell::forget`) when it switches tasks. Table
  cells add the spelling items to the top of their own right-click menu.

## The Magnetite folder (`folder.rs`, `folder/transfer.rs`, `shell.rs`, `welcome.rs`)

Everything Magnetite keeps is in one folder. Treat this as the most important code in the app:
nothing here may lose a file, and nothing may leave the folder half-moved.

* **Layout.** `storage.rs` names every path (`NOTES_DIR` is `Notes`, or `Notes database` in older folders, see "Magnetite's own folders"; then `Tasks`,
  `Calendar`, `Settings`, `Exports`; `Storage::tasks_path` and friends). Add a `Storage` method
  for a new file rather than joining a name onto the root. `.magnetite-folder` (`{"layout":1}`)
  marks the folder, and `folder::kind` sorts any folder into `Magnetite`, `Older` (0.2 and earlier:
  files at the top, notes in `notes/`), `Empty`, `Newer` (refused), `Other` (someone else's),
  `Missing` or `NotAFolder`. A new layout bumps `LAYOUT` and adds a conversion; layout 1 keeps its
  meaning.
* **Where.** `folder::Config` keeps only the path, in `data-folder.txt` in the per-user config
  folder, never inside the folder itself. `startup` tries `--data-dir`, then `MAGNETITE_DIR` /
  `TEMPO_DIR`, then the saved path. A folder named by a flag or variable may be made and adopted
  (`prepare(root, adopt)`; a lock file this launch made, `lock_data_dir_made`, is no sign of a
  folder from before, `kind_of`), and Settings can't change it (`Chosen::Flag` / `Chosen::Env`). A saved
  folder that is gone is never made again (`Startup::Missing`: the problem screen asks). `check`
  refuses temporary folders, folders inside an app, and the home folder, a standard folder in it
  (Documents, Desktop…), a system folder or a drive's top as the folder itself (they can hold it).
* **Folders from before** are reorganized item by item (`older_items`: data files by name, the
  notes folder, tasks exports at the top, and from an exports folder only the exports Magnetite
  wrote: a dated `.ics` must carry Magnetite's `PRODID`), never as a whole, since one may be the Desktop: other files stay where they are.
  `convert_in_place` can be interrupted and run again (`.magnetite-converting` marks it until the
  marker is written, and with any of the data already in its new folder `kind` says Older, so it
  finishes); when an old file and its new place both exist it stops and names them
  rather than choose, and it never moves a file through a layout folder that is a link. A file
  where a layout folder goes, or a link by a relative path that would go one folder down (and lead
  nowhere there), stops it before anything moves.
* **Copy and move** (`transfer.rs`) copy into a hidden staging folder beside the target, read
  every file back and compare it with its original, then publish with one `rename_no_replace`,
  so the target is complete or absent; every folder in it is flushed first, and the staging mark
  stays, locked, until the rename (so a crash's leftovers are swept, and only those: the sweep skips a
  mark someone holds; Windows lets go of it just before the rename, as a folder with a file open
  in it may not rename there). The folder put in place is a `transfer::Made` (its identity taken before the
  rename): it opens, and its originals go, only while the folder at that name is still that one. The lock, the MCP endpoint, a move's
  mark and unfinished saves and copies are never copied, told by their exact generated names and
  kind (`unfinished`), so a note named like one still is. Files are opened without following a link
  (`O_NOFOLLOW`) and checked against the bytes read through that handle; a file replaced meanwhile
  fails the copy. Copies are flushed before they count, on Windows through a handle that may write
  (a read-only copy is made writable for that moment). Nothing is written through a link copied
  where a folder goes (`real_folders`), and a copied link leads where its original did
  (`Places::link_target`: to the copy of what it led to, else by its full path; a target with `..`
  is looked up on the drive, since `..` after a link goes above where the link leads). A same-drive
  move of a Magnetite folder is one `rename`. For a
  move, the new path is saved first (with `data-folder-moving.txt` as a journal that
  `Config::recover_move` finishes after a crash, and keeps while the old folder is locked or the new
  one can't be reached; the note and the saved path are flushed with their folder, and the note
  holds a mark, `begin_move`, written as `.magnetite-moved` into the folder the move makes before it
  appears: recovery takes a folder at the new place only with that mark; every read, write and removal of it holds `data-folder-moving.lock`, a
  move removes only its own note, and one never replaces the note of another window's move that may
  still need it: a note for a folder that isn't the saved one is out of date only once no window
  holds that folder or the one it goes to, `storage::is_held`; after a same-drive rename the new
  app keeps the lock it already held, `storage::keep_lock`, so the folder is never let go of), and only then does `remove_originals` delete the originals still exactly
  as copied (size, modified time and a hash of the bytes; a link's target), only while the new
  folder is the one the copy went into (`Made::is_at`) and each copy still holds those bytes (a
  copied link, where it was made to lead; the settings file, given the welcome's look just before,
  need only be there), and never when the drive didn't confirm the new folder's name
  (`storage::flush_dir`, strict: a drive or system that can't flush a folder doesn't confirm it) or
  the saved location (`Config::save` gives `Ok(false)`: saved, and opened, but not confirmed); both
  are said instead. Each file or link is
  renamed aside first, so a new version put at its name meanwhile is never the one deleted, then
  checked and deleted there (`remove_if_copied`): on Windows through one handle that no one else
  may write, rename or delete through meanwhile; elsewhere the bytes are read through an open file
  and the hidden name must still be that file (device and inode), not written since it was
  looked at (size, modified and changed times), just before the unlink. What
  isn't deleted, changed or not, goes back to its name, and anything that changed or appeared
  (in the old folder's top too) stays and is named.
  Two items for one place, or an item that would land inside a copied link, refuse the copy before
  anything is written. Free space is checked first, and Stop leaves nothing: an empty folder chosen
  as the destination is removed only just before the copy goes in (and comes back if that fails),
  and `Progress` holds the phase and the stop request in one atomic, so Stop and `commit` (the
  start of putting the copy in place) never both win; a Stop turned down that way is said on the
  progress screen, since a same-drive rename that fails goes back to copying. A lock file is only ever removed by whoever holds it, while
  holding it (`remove_if_emptied`, `ready_destination`): removed after letting go, a window that
  already holds it and one that makes a new file could both write. And `storage::lock_data_dir`
  checks after locking that the name still leads to the file it locked (else it starts again), so a
  window that opened the file just before it was removed never locks the removed one.
* **Shell.** `shell::Shell` is the eframe app; `MagnetiteApp` is one stage of it (`Welcome`,
  `Problem`, `Running`, `Working`). The shell takes the folder's lock (`lock_waiting` retries a
  busy lock for 3 s, as an assistant's call holds it briefly; for a change of folder on the helper
  thread, handed back in `Done`) and runs `folder::prepare`. A change
  of folder needs no restart: `MagnetiteApp::leave` saves everything (it refuses while pictures
  are copying, a file chooser whose answer only it takes is open, a font file is still being
  chosen, or an update is installing), the work runs on one helper thread, and the new folder
  opens in a new `MagnetiteApp` while the old lock is still held. Nothing starts without a place
  to save the folder (`config`), and a move's note goes if its work can't start. What must be at
  the folder once locked is `Expect`: a folder confirmed as it was (`Action::Use`) still so, one
  made, copied or renamed there still the one put there (`Made`); a folder from before being
  brought in is looked at again once locked. A folder found not to be what was expected is let go
  of (`let_go`), and a lock file this launch made there goes with it, so it is never later taken
  for a sign of an older Magnetite. A settings file that can't be read gets the look on the defaults, and says so. On failure the old app comes back unchanged
  (`resume`) with the reason, in the welcome it came from (choices kept) if it did. No second
  change starts while a move's old copy is still being removed. Try again after a move that
  couldn't open its new folder still gives it the welcome's look (`Problem::look`), and on the
  saved folder follows a move note or what another window saved since (`Config::where_now`); a
  folder chosen with Find it (`Next::Found`, with the kind found there, checked again once locked;
  `Problem::want` keeps Try again on it, as it keeps it on the folder a rename put there) is opened
  as it is or reported missing, even if it is the saved one. Messages never tell the user to
  delete a folder from before (it may be the Desktop); only a Magnetite folder copied whole.
  `leave` first takes a picture chooser's answer that came while another section was shown, and a
  font file added in Settings while the welcome was open stays in the welcome's look unless the
  welcome chose fonts itself. The window repaints every 100 ms only while work runs.
* **Welcome.** `welcome::Wizard` runs first-run (drawn by the shell, before any folder is open)
  and again from Settings (a modal in the app, `st.welcome`). The look is applied to
  `st.settings` as it changes (not the sections), and Cancel restores the copy taken when it opened.
  Saves while it is open write the look from before (`AppState::committed_settings`). Done with a
  change of folder gives the look to the folder that opens (`FolderChange`), not the one in use. The folder step
  re-runs `folder::check` only when what it checks changes (the place and name, or a Magnetite
  folder chosen with Choose…, checked by its exact path with `folder::check_folder`, until either
  field is typed in, even back to the same text). A font check
  that finishes while the welcome is open waits for it to close. The last step looks once on arriving,
  and Done goes ahead only if a fresh look matches what was first drawn in an earlier pass
  (`Wizard::present`, `Wizard::finish`); otherwise it draws the new choice to confirm. When the
  folder that will be used has other settings by then (another file, or another look saved in the
  same one), Done goes back to the look step with them.
  The folder dialog does the same (`FolderDialog::drawn`, `confirm`). Its result goes to
  `st.folder_request`, which the shell takes with `take_folder_request`.

## Saving files (`storage.rs`, `storage/recovery.rs`)

* **One step.** A save writes a new file beside its destination, flushes it, gives it the name in
  one rename or swap, and flushes the folder. At every moment the name holds a complete file. Never
  move the original out of the way first, on any platform or drive: a crash in between leaves none.
* **Which function.** Workspace JSON goes through `Storage::save_*` (`recovery::store`) and notes in
  the database through `recovery::note`. `atomic_write` is the same step without a
  record, for exports, marks and the recent files; `atomic_create` never replaces.
* **Once the name is given, the save has succeeded.** A folder the drive can't flush is a warning
  (`storage::confirm`, shown in "Check your saved files" or in an assistant's answer), never an error:
  the caller would repeat the save, or refuse its own file as someone else's edit. (The archive is
  the exception: `append_records` fails, so that the caller keeps the original.) Don't flush again
  after a failure; a second flush can report success for data the drive has dropped.
* **The record** (`.magnetite-save.json` in the top-level folder of the file saved) names the staged
  `.pending` file, its destination and fingerprints of the content before and after. `recover` runs
  with the folder lock before anything is loaded, and only finishes a complete staged file whose
  destination is unchanged. Everything else gets a visible name beside the file. Treat a record as
  untrusted input, since the folder may have come from elsewhere.
* The record is best effort: a leftover, damaged or unwritable one must never stop a save, and it
  isn't flushed, since losing it costs only the edit being saved. The staged file then stays behind.
* **History comes second.** A version that can't be recorded is a warning; the tasks are saved
  anyway, and the next change to a task records it. `versions()` skips a row recorded twice.
* Flush user files with `storage::flush`, not `sync_all`: macOS network shares refuse the latter.
* To check a change here, stop the program at each file call of a save (`strace -e inject`, also with
  `renameat2` and `link` failing as on exFAT) and look at what is on disk before and after recovery.

## Documents from other folders (`notes/outside.rs`, `notes/ui/outside.rs`)

**New file…** (home page, + → New document, palette) uses the system save dialog to
choose a path. The chooser never writes. Its answer sets `request_new` to `NewItem::Outside`.
After pending edits and `saved_before_new`, `OutsideDoc::create` resolves the parent, refuses
managed folders and exclusively creates the file (mode 0600 on Unix). Linux and Windows
walk from the root using directory handles, and macOS refuses links with `O_NOFOLLOW_ANY`.
The editor takes the file only after verifying the handle against the resolved path. If
verification fails, leave the path alone since it may already belong to another file.
A confirmed New file takes precedence over simultaneous navigation or drops. Only the path
goes in the recent list.

**Open file…** (home page, + menu, palette, `Shortcut::OpenFile`), a dropped document, a link in
such a document, the recent list and Back/Forward all go through `ui::outside::open_path`. A drop,
the chooser's answer and the recent list set `request_open` (`request_open()`), and `leave` opens
it once the editor has applied what was typed, like Back/Forward. New note, a new document, a
template, the daily note (`request_new`, a `NewItem`) and a note picked in the sidebar or a list
(`Action::Open` sets `request_note`, as does Enter in the sidebar filter) wait there too: the sidebar acts before the editor draws. Returning to all
notes (`Action::OpenFolder`, `Cmd::Close`) sets `request_home` and goes the same way. Everything that makes a note first
saves what is open (`saved_before_new`), so a document that can't be saved keeps the Notes
database unchanged, folders included.
`outside::place` canonicalizes the path first: a file inside the notes folder opens as a note, a
hidden one there (`.history`, `.trash`, dotfiles) or anything else inside the Magnetite folder is
refused, and only the rest becomes `Place::Outside`. So nothing reaches Magnetite's own files by
this route, and a `..` or a symlink can't make a note look like an outside file or the reverse.

* **One open document.** `st.outside: Option<Box<OutsideDoc>>` holds an `OpenNote` (its `rel` is
  the file name, plus `.txt` when the extension has no `Format`, so it is edited as plain text) and
  the folder its picture links resolve against. A link to an attachment (`is_file_link`) opens
  with the system's app only once the resolved file is a regular file whose own name is an
  attachment kind (`openable_attachment`), so `photo.png` that links to a script isn't run. A
  picture's Open does the same with `attach::looks_like_image`, and opens the resolved file. Opening a note saves it (`flush_outside`) and
  closes it only once the note is open; opening it saves and closes the note. Going to Notes home
  (`request_home`) saves and closes either. The editor gets `links: None`, so
  it never suggests or rewrites note links, and it never writes: dropped pictures are refused with
  a toast, since copying them would mean writing beside the file.
* **Writing only the file.** `OutsideDoc::save` writes through `storage::temp_file_in` beside the
  file and renames it over, after copying the permissions (and group, extended attributes and
  access list on macOS and Linux; on Linux, attributes the temporary file got from the folder, such
  as a default access list, are removed, and the mode is set again after). It writes in place
  instead (`write_in_place`: write, `set_len`, sync) when a rename would change what the file is
  (`replace_keeps_identity`): a hard link (on Windows too, from `GetFileInformationByHandle`), a
  file owned by another account, a group that can't be set, a folder that refuses new files, or a
  file whose extended attributes or access list can't be copied to the new one (`copy_attributes`).
  An in-place write opens the file without following a link (`O_NOFOLLOW` on macOS and Linux) and
  checks that what it opened is the file it checked (`unchanged_since` on the open handle), so a
  link or file put in its place meanwhile is never written. It reads what the file held first and
  writes it back if the write fails part way;
  only if that fails too is the error `PartlyWritten` (`SaveError::Unfinished`): the doc is
  `unfinished` (dirty even after an undo), keeps the `Version` of what was `left`, read from the
  handle it wrote through (never a second look at the path), and clears any conflict. Its text is
  never offered as another app's version, and the next save finishes it, but only while the file
  is still what the stopped save left. When the file changed since (another app, or only its
  permissions: the change time moves either way) or the handle couldn't say what it left, nothing
  is assumed (`ask_after_stopped_save`): `conflict` is set but `unfinished` stays, so the page says
  the file may hold part of this text, offers Keep mine, Use the file as it is and Keep both, and
  the text stays unsaved (even after an undo) until a save works or the user chooses. The stamp kept after a save is the written file's own metadata, never a
  second look at the path. Text over `MAX_EDIT_BYTES`, or with a NUL in its first 8 KB, isn't saved
  (`SaveError::Refused`, `refused`): written, the file couldn't be opened again. A failed save is
  kept in `failed` for the indicator until one works. It never makes a folder. `save` passes the
  `Version` of what it read, and `write_over` refuses (`ChangedMeanwhile`, which becomes a
  conflict) when the file changed since (same file, size, modification time and, on Unix, change
  time, which a sync tool that puts the old time back can't keep), checking again just before the
  rename. A `Version` is the metadata plus, on Windows, the volume serial number and file index
  from the handle (`file_info`), so a file put in its place there with the same size and times
  isn't taken for it. A write
  by another app in the instant between that last check and the rename is still replaced: no
  system offers a rename that replaces only an unchanged file. A file deleted while open is made again only if
  its folder is still there, on the same device (`folder_there`, `dir_dev`: an empty mount point
  left by a removed drive isn't; on Windows the volume serial number, so a drive letter given to
  another volume isn't either), with `rename_no_replace` (`MoveFileExW` without replacing on
  Windows) and its old permissions, and the doc says so. One with an access list of its own
  (`own_access`, `has_access_list`: macOS and Linux) isn't made again, since a new file wouldn't
  get that list; the page offers Copy into notes instead (`saves_again`).
* **Never writing what can't be written.** A read-only file (permissions, macOS locked flags or
  `access(W_OK)`) or one that isn't UTF-8 opens `locked` (`lock_for`; `Encoding` first, since it
  stays when the file is made writable): the editor is read-only, edits are put back with
  `take_back` and one toast, and saving does nothing. Reads use `O_NONBLOCK`, accept
  only regular files and stop at `MAX_EDIT_BYTES`, so a FIFO or a huge file can't hang the window.
  `check_disk` follows permission changes (`refresh_lock`), but never locks unsaved edits, and
  keeps the latest permissions for a file saved again after it is deleted. Text that reads the
  same but whose bytes became (or stopped being) UTF-8 counts as changed.
* **Where the path leads.** `path` and `dir` were resolved when the file opened. Every look and
  every save resolves them again (`moved_away`): if the file or a folder on its way became a link
  to another place (perhaps into the Magnetite folder), `elsewhere` is set and nothing is read or
  written there until it leads back. The page offers Copy into notes and Close without saving.
* **Other apps.** `check_disk` runs on the Notes rescan cadence (a stamp check, with a full read
  when the window regains focus). Without unsaved edits the doc takes the new text (`Disk::Reloaded`). With
  unsaved edits it sets `conflict` and nothing is written until the user picks Keep mine, Use
  theirs or Keep both (theirs stays in the file, ours becomes a new note in the notes folder).
  Keep both reads theirs first (`theirs`, then `take_theirs`), so a failed read makes no note.
  Autosave in `app.rs` skips a doc in conflict, and the save indicator shows Not saved while edits
  wait for the user (`OutsideDoc::held`). Copy into notes and Keep both are done in `leave`
  (`request_keep`), once what was typed is in the text they copy. `load` (Use theirs, a reload)
  takes the access list state of the version it loads. Copy into notes saves first where it can; where it
  can't, the note keeps the edits. It refuses text a note can't hold (too large, or a NUL in its
  first 8 KB) and keeps the document open, with its edits still waiting to be saved, unless the
  note opened: what the copy set aside (`set_aside`, an `Aside`: saved state, a stopped save, a
  failed one) is put back with `restore`.
* **Recent list.** `Settings/recent-files.json` (`Storage::recent_files_path`) keeps up to
  `RECENT_MAX` absolute paths, read the first time the home page shows. Only paths: no text. A
  path that isn't valid Unicode is left out (`listable`), so it never stops the list saving.
* No version history, no link index entry and no backlinks for these documents. Print goes
  through `print::print_outside` with the document's folder as the root for pictures.

## MCP server (`mcp/`)

`magnetite mcp` serves the Model Context Protocol on stdio for AI assistants. `tools.rs` holds the
four tools (agenda, tasks, notes, calendar), `server.rs` the JSON-RPC (both the `initialize`
handshake of MCP 2025-11-25 and earlier and the stateless 2026-07-28 requests), `bridge.rs` where a
call runs.

* **Context is the budget, above all in chats that don't use Magnetite.** Clients send the
  instructions and the tool list with every conversation. So `tools::list` is built from the user's
  permissions: actions that are off are only named, and fields that only they take are left out.
  `the_tool_list_stays_small` caps its size; make room before adding to it, add an `action` or a
  field before a tool, and put what is needed only in use into an answer or an error. The instructions say to leave Magnetite alone unless asked.
  Once it is used, an answer may be as long as it is useful: compact text lines, not JSON. After a
  call, a client that shook hands hears `tools/list_changed` when the user has changed what is allowed.
* **One writer.** While the window runs it holds the data folder's lock, so the server sends calls
  to it over a localhost socket (port and token in `<data>/.magnetite-mcp`, readable only by the
  user). `MagnetiteApp::logic` runs them between frames with `bridge::answer_in_app`, also while the
  window is hidden; the window saves a task or calendar change before answering, and a failed
  save is named in the answer (it stays queued, like any edit). With no window the server takes the lock
  for one call and works on the files (`run_on_files`), never moving an unreadable file aside.
  `shell::lock_waiting` retries a busy lock for 3 s for that reason.
* **Versions.** A server never sends a call to a window with an older `BRIDGE_VERSION`, and a window
  takes calls from servers back to `OLDEST_SERVER`. Bump the first for changes to permissions or tool
  behavior; raise the second to it when a call an older server knows means something else now.
* **After an update** the assistant's app keeps the old server running. `handover.rs` notices that the
  file it was started from was replaced, and has the new program there answer each request (one short
  process per request), so an update needs no restart. It starts only that path, never one named in
  the data folder, and once the new program has the request it is never run here as well. Nor does the
  old one take over when the new one doesn't start: it may not know today's rules or folder layout.
  While a window of the old version is open, the old server goes on by itself, but only through that
  window: a replaced server never works on the files (`bridge::reach`). What is left, another
  copy or a window that needs a restart, `bridge::mismatch` explains. Don't write the program's path
  to the data folder: it names the user, and the folder may be shared.
* When the app opens a shared folder, it migrates
  `mcp.enabled` and `mcp.enabled_v2` (up to 0.17, which knows only the first folder names) to
  `mcp.enabled_v3` so legacy servers see their default of no access even
  after the window releases the lock. Keep old permission choices during migration.
* Tools work on plain stores (`tools::Cx`), never on `AppState`, with one exception:
  **`manage.rs`** runs notes `move`, `delete` and `links` on an `AppState`, through the sidebar's
  own operations in `notes/ui/manage.rs` (`rename_item`, `move_into`, `send_to_trash`,
  `note_links`), so links in other notes, task links and automatic names follow exactly as when the
  user moves a note. The sidebar, the trash dialog and assistants all call those functions: change
  them, not a copy. In the window this is the live state; with the window closed,
  `bridge::manage_on_files` loads one with `AppState::from_parts`, which skips the window's
  start-up housekeeping (archiving, tidying the task history). What the operation toasted
  (`AppState::toast_log`) ends the answer. `link` stays in `tools.rs`: it is a text edit, and
  writes the link `Names::wiki_dest` gives.
* `server.rs` also offers prompts (`PROMPTS`). Those with `days` run the agenda tool through the
  same call (and permissions) and hand its text to the chat; `quiz` reads the note it is given and
  sends its pictures along. `INSTRUCTIONS` asks the assistant to
  call the agenda before answering about plans. Prompts cost no context until the user picks one.
* **Activity.** After each answer the server process, not the window, adds a line to
  `<data>/.magnetite-mcp-activity.jsonl` (`activity.rs`): when, the name the client gave itself, and
  what it did, never what a note or an answer said beyond a change's first line. It is off with the setting, cut to its
  newest half past 256 KB, moved and copied with the folder, and Settings reads it again when it changed.
  Each assistant has a server of its own, so writing, cutting and clearing happen in place under the
  file's own lock: replacing the file would lose what another server adds meanwhile.
  The client's name is whatever the client says: show it, don't trust it.
* **`help` and `items`.** `help.rs` is what each tool answers to `help`: the fields that aren't in the
  tool list (`tools::UNLISTED`, a test keeps the two in step) and how notes are written. `items` runs
  the call's action once for each entry (`tools::items`), with the fields beside it as defaults.
  Tasks and events do it inside one call, so one mistake takes back all of it. For notes the server
  makes a call of each (`bridge::run_items`), since files can't be taken back together: it checks the
  fields of all first, stops at the first change that fails and says which are done.
* **Parts of a note (`sections.rs`).** `Essay#Sources` as a path is a `Target`: the note and the headings
  that lead to the part. `Target::find` tries the whole path as a note first, since a name may hold a `#`.
  Changes to a note's text go through `change_part`, so each works on a part too. The version of
  a part leaves out the blank lines that end it, as its read does.
* **Plan and free time (`planning.rs`).** Tasks take `plan`, a day, and `Cx::plan` is rolled back with the
  tasks. It is saved after them, since an entry points to its task. With the window closed an
  unreadable `plan.json` is left alone: `Cx::plan_problem` refuses calls that need it.
* **Organizing (`organize.rs`, notes in `manage.rs`).** One action per tool makes what isn't there and
  changes what is. `access::check` asks only for the add permission, since what else is needed depends on
  what is there: every change to something that exists calls `access::require` first. Removing takes
  `remove=true` alone, and a folder that isn't found is an error, so it never widens to its list.
* **History and trash (`history.rs`).** `history` lists earlier versions, or the trash when nothing is
  named; `restore` takes a name from either. Tasks, events and the notes trash run on an `AppState`
  through `trash::restore`, the version histories and `notes::ui::bring_back`; a note's versions need
  only the note store. The trash asks for the add permission, a version for the change one too.
* A tasks or calendar call that
  returns an error restores the task and event stores, so the window never keeps half a change.
  That covers memory only: a note call can leave a folder it made, and a later save can still
  fail. Note changes go through `NoteStore::rewrite` / `create_file`, which keep versions; a task
  or whole event deleted in the window gets an Undo toast.
* Unknown fields and actions are errors, and so is a field that does nothing for the action
  (`tools::write_fields`, `read_fields`): an ignored filter would pass off everything as what was
  asked for. Nulls are let through in looks, since some clients send every field.
  Disallow misplaced filters before saving the open note. A recurring deletion needs a date or
  explicit `series=true`. Resolve a folder with a trailing slash if a note matches too.
* Notes `write` needs the `version` of the text it replaces, a short hash given by a read
  that gets to the note's end, so a first page alone never passes for the whole note.
  The check runs inside `NoteStore::rewrite`, after the open note was saved, so text typed since the
  read is never written over. `edit` and `append` don't need it.
* Pictures (`mcp/pictures.rs`): a note read only names them, as paths in the notes folder; the server
  process opens, shrinks and encodes them once the call is done, so the window never waits for one.
  Where else they may be is the user's choice, `McpSettings::pictures_from`, which no tool can change:
  anywhere (the default), this computer, or only `picture_folders`. `picture_in` checks every path with
  its links followed: never a hidden folder among the notes (the trash), never another computer's
  share, only files that are pictures. An assistant can write a link to any file into a note, so a read
  goes by the same rule. A web picture is downloaded (`mcp/web.rs`, with curl like the calendar feeds)
  only when the call itself names its address, never for a link in a note: https, public names, no
  redirect away from https. `bridge::ready` does that in the server process and passes the file on in
  the field `tools::MADE`, which it refuses from an assistant.
  `add_picture` always leaves a copy with the note (`NoteStore::add_image`), and takes it back if the
  note can't be changed. `find_pictures` runs in the server process too.
  `draw` (`mcp/draw.rs`) turns lines of text into a `notes::drawing::Drawing`: shapes without a
  place are put in layers along their arrows. The server process does that and paints the PNG
  (`bridge::ready`), so the window only keeps the file. How to write one is what `draw` answers
  without a text, not in the tool list, which every chat pays for.
  With `file` it changes a drawing (`mcp/redraw.rs`): without a text it lists the items by number, and
  with one it applies the lines to them, numbers staying what the listing said. New things are laid out
  by `draw::pieces` around what is there. The result is always a new file that the note's link is moved
  to (`redraw::relink`): a drawing has no history, so the old file is what an earlier version of the
  note shows. `redraw::version` keeps a change from landing on a drawing saved since, and the window
  refuses one while its canvas is open. Each picture is encoded anew, which drops its metadata.
* The archive (`mcp/archive.rs`): `archive`, `history archived=true` and `restore archived=…` run
  `archive::run`, which saves each kind itself. So one call is one run with every item checked before
  it, never a loop with a rollback, and with the window closed `history_on_files` first loads the plan
  (a restore would otherwise replace `plan.json`) and refuses when it can't be read. A name in the
  answers is the record's fingerprint, which stays right when others leave the file.
* The focus timer (`mcp/focus.rs`) is only in the window's memory. `focus::without_window` answers for
  it when the server works on the files; nothing starts the window. Without `timer` the call is a look.
* `organize` with `order` (`organize::in_order`) places what it names and keeps the rest, by the
  sidebar's own `place_*`. `snooze` is applied after `due` and `remind`, and works the automatic
  reminder out first, or the next `reminders::tick` would end it.
* Lists of finished tasks also stream `Archive/` (`Storage::for_each_archived`), only when finished
  tasks are asked for. Archived rows have no id, since no other action can reach them.
* Agenda pages keep dates on continuation pages. Each nonzero offset requires the same `view`
  fingerprint of the visible schedule. Prompts that send the agenda must flag partial results. Note reads use 1-based
  lines and Unicode scalar columns. Edits match the LF read view and keep original bytes outside
  the match. The first newline sets the style for inserted text in mixed files.
* `server::serve` runs calls one at a time while a thread reads stdin, so a
  `notifications/cancelled` drops a call still in the queue and keeps back the answer of the one
  running. A call that has started always finishes; a change is never stopped halfway.
* **Permissions (`access.rs`, Settings > MCP).** `Settings::mcp` holds a master switch (off by
  default: nothing listens or answers until the user turns it on) and one flag per `access::Perm`.
  Tests use `access::recommended()` / `everything()`, which turn it on. `tools::call` runs `access::check` before anything else, so the window
  and the file path both enforce it; `run_in_app` also checks first so a refused call has no side
  effects (not even saving the open note) and toasts the user. An action `access::needs` doesn't
  map is refused: **a new action needs a `Perm`** (and a row in the page, which lists
  `Perm::ALL`). Every permission also needs its area's "see" one (`Perm::read`): answers and
  errors about a change show what is there. Settings recovered from an unreadable file have
  assistants off. What came after people chose their permissions must not widen them: `model::read_mcp`
  gives archiving and the focus timer the file's answer about changes. A new `McpSettings` field takes its `Default` when missing from a saved file, so
  give destructive ones `false` (notes `move` is off too: it rewrites links in other notes). Off: the window drops its listener (endpoint file and port go at
  once), `magnetite mcp` refuses to start, and every call is refused. An unreadable
  `settings.json` blocks assistants rather than falling back to the defaults. Tools only get
  `&Settings` and notes stay under the notes folder, so no call can change the permissions.

## Updates (`updates.rs`, `updates/install.rs`, `updates/backup.rs`)

Settings > Updates, the palette's "Check for updates" and the opt-in automatic check
(`settings.check_for_updates`, when `updates::check_due` says from `update_frequency` (launch,
daily, weekly, monthly), `update_weekday` and `update_hour`, at most once per local
`update_checked_on` day while the window is open; a missed slot runs at the next launch; a failed
automatic check is silent and keeps a release found earlier) drive `st.updater`
(`updates::Updater`). Work runs on one helper thread; `MagnetiteApp::updates` calls `tick` every
frame, which starts what was asked and takes in results. Nothing touches the network until asked.

* **Releases** come from `.github/workflows/release.yml` when a pull request titled
  `Release X.Y.Z` is merged (`scripts/release-plan.sh` decides; see `releasing.md`), with no
  question in between. The publish job makes the tag, since a tag pushed with GitHub's workflow
  token starts no other workflow. One file per platform
  (`updates::asset`; a tarred `.app` on macOS, the bare program elsewhere) plus `<file>.minisig`.
  The trusted comment is exactly `magnetite <version> <file> <bytes>`. Only the publish job sees
  the `MINISIGN_SECRET_KEY` secret; it verifies each signature against `packaging/update-key.pub`.
* **Release privacy.** Before upload, each build remaps Rust paths, checks printable and
  wide strings with local rules and Gitleaks, and inspects executable metadata with LLVM.
  The macOS archives use a fixed file list and anonymous headers. If the bundle layout
  changes, review the new files before updating that list in `scripts/release_privacy.py`.
  The publish job checks the scanned digests before signing and screens generated notes.
  Investigate failures locally without posting matching strings. Run
  `python3 -B scripts/test_release_privacy.py` for the rule tests. Pull requests touching
  release tooling or `Cargo.toml` (so every release PR) also build and scan all four targets
  without publishing.
* **Check:** `curl` (HTTPS only, `-q`, limits; `feeds::system_tool`) fetches
  `releases/latest/download/<file>.minisig` and reads the version from its comment, for display
  only. No GitHub API, no JSON.
* **Install:** the signature is fetched again from the tagged release and must describe the same
  release. The file streams through `copy_verified` (64 KB buffer, exact size, prehashed Ed25519
  or SLH-DSA via `minisign-verify`'s stream verifier) into a staging folder beside the app
  (`.magnetite-update-<pid>-<n>`, private to the user: 0700 on Unix, a protected user-only access
  list on Windows via `notes::print::new_private_dir`; it holds a `.magnetite-stage` marker naming the
  program it updates; only marked folders with that exact name are swept, and only while the
  program they name is in place). On Windows the installed program then
  gets the old program's access list back (`Access`, read before the old program is moved aside), so others who ran it still can. Only a file that passed is unpacked (macOS:
  `/usr/bin/tar`), its program must print `magnetite <version>` for `--version` (time-limited,
  output read on the side), then one rename puts it in place (`renamex_np(RENAME_SWAP)` on macOS,
  falling back to two renames that undo; `rename` on Linux; move aside and rename back on failure
  on Windows). The renames run under the `install::COMMIT` lock, which also refuses a swap once
  `close` has run (process exiting), after Cancel, or when the installed copy's identity changed
  since the download began (another window's update), and records the restart. An error at any
  step leaves the installed copy alone and removes the staging folder, except when the previous
  version couldn't be put back: that folder loses its marker, is kept, and the message names it
  (if removing the marker fails, the sweep still skips it while its program is missing).
* **Quitting with typing queued:** while the editor was drawn this pass (`editor_pass`) and isn't
  `editor::settled` (input queued, or an input method composition, whose text is in the buffer
  but not yet typed), `guard_close` cancels the close and waits while `editor::queued` goes down
  (`close_wait`), then closes; if it stops for `CLOSE_WAIT_FRAMES`, it brings the window back
  and asks before quitting and discarding all unsaved changes.
* **Restart:** `Event::Installed` sends `ViewportCommand::Close`, so `guard_close` saves as for
  any quit (a failed save keeps the window, and the page offers Restart now). After
  `run_native` returns (the shell's `on_exit` has freed the folder and its lock), `main` calls `restart_if_installed` (via
  `install::close`, so a swap finishing while the window closed still restarts) starts the
  new version (`open -n` on macOS) with the same arguments plus `--finish-update <staging
  folder>`. The new process removes that folder (it holds the old copy; on Windows only once the
  old process exits) and shows "Magnetite X is installed".
* **Backups** (`backup.rs`): with `settings.backup_before_update` (on by default), Install opens one
  question (`st.backups.ask`, drawn by `settings_ui::updates::ask` over Settings). The backup is made
  after the new version has passed every check and just before the swap (`put_in_place`'s `ready`),
  so a failed download makes none and a failed or cancelled backup installs nothing. A backup holds what is on
  disk, so the helper sends `Outcome::Save` and waits; the window gets `Event::Save`, runs
  `save_all` and answers with `Updater::saved` (a failed save stops the update). A backup is
  `<backups folder>/Magnetite <version> <date time>/` with `App/`, `Data/` (a Magnetite folder that
  opens), `backup.json` and `How to restore.txt`, made whole by `transfer::make_whole` (hidden
  staging folder, then one `rename_no_replace`) with every file read back. Nothing ever writes to
  a finished one. `settings.backup_folder` is empty for "Magnetite Backups" beside the Magnetite
  folder; `backup::refused` keeps it out of the data (through links too), temporary folders and
  apps. A chosen folder that is gone is not made again (its drive may be unplugged). A layout
  folder that is a link refuses the backup; other links out of the folder are counted and said.
  On a drive without attributes (exFAT, say) macOS keeps them in `._name` files; `transfer::list`
  passes over those, since copying `name` brings them back.
  Closing the window stops a backup and waits up to 3 s for it to clean up; what a crash leaves is
  swept by a backup made over a day later.
* **Going back:** "Switch to X" (`Target::put_back`) copies the kept program into a staging folder and
  goes through the same `--version` check and swap as an update, with a backup offered first. The kept
  program isn't signed for again: it is trusted as much as the backups folder is. Only
  backups made on the same system offer it. "Restore data" is a folder change (`Mode::Copy` from
  the backup's `Data`, the only source besides the open folder that `may_change` takes) into a new folder.
* macOS: running from App Translocation or outside a `.app` is refused with a message. Releases
  are ad-hoc signed, not notarized; files written by the updater carry no quarantine, so
  Gatekeeper only asks on the first, browser-downloaded copy.

## App icon (`app_icon.rs`)

- The icon is a horseshoe M whose two tips are the magnet's poles. Five colourways ship in the
  binary as 256 px PNGs in `assets/icons/` (rounded corners already in the alpha, about 45 KB
  each); `settings.app_icon` holds the chosen id and an unknown id shows `app_icon::DEFAULT`.
- `shell::run` reads the choice before the window opens (`storage::peek_app_icon`) so eframe
  sets it everywhere at launch. A change while open goes through `app_icon::apply`: the window
  icon on every platform, plus `NSApplication.setApplicationIconImage` for the Dock on macOS.
  The Windows taskbar keeps the launch icon until Magnetite reopens (winit only replaces the
  small icon); Wayland desktops usually show the launcher's icon.
- On macOS the icon is shrunk onto Apple's grid (the tile fills 824 of 1024) so it matches the
  Dock. The Settings previews draw the same PNGs (`app_icon::paint`).
- `packaging/icons/Magnetite.icns` is the Ink colourway for the bundle's Finder and Launchpad
  icon; `scripts/release_privacy.py` lists it among the bundle's files.
- To add a colourway: a 256 px PNG with the same corner radius (22.5% of the side) and no
  metadata, a `Choice` in `CHOICES`, and nothing else.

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
  (App actions go through `shortcuts::Keymap` instead; see Desktop design conventions.)
  `Modifiers::COMMAND` is Cmd on macOS and Ctrl elsewhere. `consume_shortcut` matches even if extra
  Shift is held ⇒ check the Shift variant FIRST.
* `ctx.memory(|m| m.focused())` → focused widget id, if any.
* TextEdit: `egui::TextEdit::multiline(&mut String)`, `.id(id)`, `.layouter(&mut layouter)`
  where `layouter: &mut dyn FnMut(&Ui, &dyn TextBuffer, f32) -> Arc<Galley>`; inside use
  `ui.fonts_mut(|f| f.layout_job(job))`. `.show(ui)` → `TextEditOutput { response, galley,
  galley_pos, text_clip_rect, state, cursor_range }`. `response` is an `AtomLayoutResponse`
  (use `.response` field on it for a plain `Response` if needed).
* Cursor/selection: `egui::text::CCursorRange::two(CCursor::new(a), CCursor::new(b))`,
  `egui::text::CCursor { index: CharIndex(usize) }` (`CharIndex` is a newtype in epaint
  `text/index.rs`). Load/modify/store state: `egui::TextEdit::load_state(ctx, id)`,
  `state.cursor.set_char_range(Some(range))`, `state.store(ctx, id)` / `TextEdit::store_state`.
* `TextFormat { font_id, color, background, italics, underline, strikethrough, valign, line_height,
  extra_letter_spacing, coords, expand_bg }`. Italic is synthetic (`italics: true`).
  Bold: use `theme::bold(size)` font id.
* `ui.ctx().os() == egui::os::OperatingSystem::Mac` to show ⌘ vs Ctrl.

## Building & checking

Use the pinned dependency versions when checking the integrated app.

```sh
cargo check --locked
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
```

GitHub runs the tests on Linux, macOS and Windows. In tests, compare a path the app worked out with
`fs::canonicalize` of the temporary folder (on macOS that folder is reached through a link), and
don't count on two names that differ only in letter case being two files. A path given to Windows'
own functions goes through `storage::wide_path`, or they refuse one of 260 characters or more.

Use a temporary `--data-dir` for desktop smoke tests.

## Keeping commit metadata anonymous

The repository is public, and every commit and annotated tag records the UTC offset of whoever
made it. Keep new ones at `+0000`:

* **Merging:** Pass the full reviewed commit ID to `scripts/merge-pr.sh <number> <reviewed-sha>`
  to reject a changed PR head. The script checks that every commit on the pull request is
  dated `+0000`, rebase-merges it through the API, and checks what landed. A squash or
  merge-commit merge is dated in the merging account's last known time zone, which GitHub takes
  from the browser on github.com (a `Time-Zone: Etc/UTC` header on the API call didn't change
  that); a rebase merge keeps each commit's own author date and records GitHub as committer.
  To land one commit, squash the branch first. The same last known time zone dates other
  commits GitHub writes ("Update branch", file edits), and anything done on the website
  (merging, committing a suggestion, resolving conflicts) uses the browser's time zone, so make
  no commits there.
* **Local commits:** git takes the offset from `TZ`. Cloud sessions and CI already run in UTC;
  elsewhere use `TZ=UTC git commit`, or make that the default in your shell
  (`git() { TZ=UTC command git "$@"; }` in `~/.zshenv`). `TZ` only covers dates git makes now:
  amending, rebasing or cherry-picking keeps a commit's original author date and offset, so
  renew it too (`git commit --amend --reset-author`, `git rebase --reset-author-date`). Bring a
  branch up to date by merging `main` locally, not with GitHub's "Update branch" button.
* **Tags:** the release workflow makes lightweight tags, which carry no date. An annotated tag
  (`git tag -a`) records the tagger's date and offset.
* **Names and emails:** commit as a GitHub login with that account's noreply email, never a
  real name or personal address. Set them in each clone, and in any cloud agent's setup script:
  `git config user.name <login>` and
  `git config user.email <id>+<login>@users.noreply.github.com` (the address is listed at
  github.com/settings/emails). `scripts/check-commit-privacy.sh <revisions>` rejects any other
  author or committer, and any other identity in a `Co-authored-by`, `Signed-off-by` or similar
  line anywhere in the message; it allows Claude's `noreply@anthropic.com` and GitHub's own
  `noreply@github.com` committer. CI runs it on every pull request and push to
  `main`, and `scripts/merge-pr.sh` runs it before and after merging. Run
  `git config core.hooksPath .githooks` once per clone to have `git push` refuse such commits
  too. The hook checks only commits that no remote-tracking branch has yet, so check a commit
  fetched from another remote yourself before pushing it here. The script prints commit IDs
  only, since CI logs are public. To fix commits on your own branch, set the identity, then:
  * If `git log --merges origin/main..` lists nothing, run
    `git rebase --exec 'scripts/check-commit-privacy.sh -1 HEAD 2>/dev/null || git commit --amend --no-edit --reset-author' origin/main`.
    It amends only the commits that fail, so other authors stay as they are.
  * If the branch has merge commits, a rebase would drop changes made in them. Squash it into
    one commit instead: `git merge origin/main`, `git reset --soft origin/main`, `git commit`.

  A failing `Co-authored-by` or similar line needs its message edited
  (`git rebase -i origin/main`, then `reword`). Push the fixed branch with `--force-with-lease`.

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
Change a task's reminder with `Task::set_reminder` (automatic, never, or its own moment).

## Reminders

* **Automatic reminders.** `Settings::automatic_reminder` says when a task with a due date reminds
  (`task_reminder_min` before a due time, or `day_reminder_days` and `day_reminder_hour` for a date
  alone). `reminders::tick` writes it into `Task::reminder` and remembers the moment asked for in
  `Task::auto_reminder`; only when that no longer matches (new task, other due date, other settings)
  is it worked out again. So code that makes or moves tasks does nothing about it.
* A task with its own reminder has `auto_reminder: None`; one that wants none has `no_reminder`.
  Rows and cards show a task's own reminder only (`views::list::own_reminder`).
* **Nothing alerts the moment it is set.** An automatic reminder whose early moment has passed falls
  back to the due time. Any other reminder from before the previous tick (`st.reminders_checked`)
  that hadn't fired was set for a past time and is marked shown silently. An event alert set too
  late comes as the event starts (`event_alerts`).
* Reminders need Magnetite running (minimized is fine). `tick` returns the wait until the next one,
  so an idle window sleeps instead of polling. Those due while it was closed show at launch.

## Version history

`history/` holds the shared rules: `worth_keeping` (when the text an edit replaces becomes a
version), `retained` (thinning by age) and a line `diff`. A version is always *replaced* content,
so the newest state is the note or task itself.

* Notes (`notes/history.rs`): `NoteStore::save` calls `checkpoint` with the bytes it already read
  for conflict detection; `rename`, `move_to`, `trash`, `restore` and `empty_trash` move or delete
  the note's `.history/<name>` folder. Add the same to any new operation that moves a note file.
  History problems never fail the main operation: they land in `NoteStore::history_warning`, which
  app.rs turns into a toast. Read and delete only through `version_path` (it refuses links and
  anything not named like a version).
* Tasks and events share `history/log.rs`: `History<T>` keeps the versions of any `Versioned` item
  in one JSON-lines file, and `history/tasks.rs` and `history/events.rs` only say what counts as a
  change. Versions are recorded in one place each, `AppState::save_tasks` and
  `AppState::save_events`, by comparing every item with how it was last saved. Always save through
  those, never `st.storage` directly, or edits skip the history. The MCP bridge does the same
  itself when no window is open.
* A changed typed field (title, notes) keeps a version after `PAUSE`; a picked one (date, priority)
  after `SETTLED`. Events of subscribed calendars are never recorded.
* A store that couldn't be read, or has an unfinished save, must not prune its history (`tasks_read`, `events_read`): to the
  history an empty store looks like everything was deleted.
* The UI lives in `notes/ui/history.rs` (replaces the editor while open) and, for the History
  section in the details panels, `views/history.rs`.

## Autosave

`settings.autosave_secs` (0.2 to 60) sets when notes, tasks, the calendar and the plan are written.
Tasks, calendar and plan save that long after the first unsaved change, so steady editing can't put
a save off. Notes wait for that long a pause in typing, up to the longer of `LONGEST_TYPING` and the
interval. Settings save after `SETTINGS_SAVE` whatever the interval, and a failed save is tried
again after `SAVE_RETRY`. Losing focus and closing the window save at once.

What gives a note or folder another path (a rename, move, trash, restore or archive) must also set
`NoteStore::moved`. The order, pins, stars and notes' own settings are kept by path, so they are
then saved in that frame, without the rest, or a crash would leave them at a path that is gone.

## Notes trash

`NoteStore::trash` moves an item to `.trash/<YYYYmmdd-HHMMSS> <name>` and writes where it came
from to `.<that name>.origin`. The dialog (`trash/dialog.rs`) shows it with everything else deleted.

* Everything that deletes for good goes through `notes::ui::delete_trashed` with (name, identity) pairs, so a
  different item that took a name is never deleted. The item is renamed to `.<name>.delete`, checked
  again and then deleted; `trash_names` gives one left like that its name back, so nothing stays
  on disk out of sight.
* Automatic deletion (`Settings::trash_retention_days`, 0 = Never) asks nobody, so
  `expired_trash` leaves whatever it isn't sure of: no origin file, no time in the name, a link, a
  time before 2026, or anything in the item changed since. An item must be past the limit at two
  checks an hour or more apart (`storage::trash::past_limit`; `.trash/.auto-delete` keeps the first,
  with the items it found, across runs). Keep it this
  way round: an item deleted late is harmless.
* `trash::expire` runs in the housekeeping pass and never wakes the app for it. It waits while
  Settings, the trash, a confirmation or a folder change is open, until a changed limit is saved,
  and skips a section that is turned off.

## Tasks, lists, events and calendars in the trash

`TaskStore::delete_task` and `delete_list`, and `EventStore::delete` and `delete_calendar`, put a
`trash::Record` in the store's `trash::Queue`, so the window, shortcuts and assistants can't forget
to. `Storage::save_tasks` and `save_events` move the queue to `Tasks/trash.jsonl` and
`Calendar/trash.jsonl`. These are files of their own because an older Magnetite drops fields it
doesn't know from `tasks.json`.

* The order of writes is what keeps data safe: add the deleted items to the trash, save the store
  without them, then take restored items out of the trash. If the first fails, the store isn't
  saved and stays dirty. So an item is always in at least one of the two. Never write a deletion
  any other way.
* After a stop in between, an item is in both. `Live::has` hides such a record and has the next save
  remove it, only if the store's item is the same; if it differs, the record stays, and restoring
  it makes a copy with new ids.
* A record has a random `key`. Undo, Restore and permanent deletion all name records by key, so
  they never act on another one. Lines this version can't read are kept byte for byte.
* `put_back` keeps ids that are free (loading a store skips the ids in the trash, so new items don't
  take them), and finds a parent by id and creation time, then by the name in the record. It
  sets `keep_completed`, or automatic archiving would take an old completed task at once.
* History and plan of a trashed item stay: startup passes the trash to `History::compact` and
  `Plan::prune`, and does neither when a record can't be read (`trash_records` returns false).
  Whatever else gets tied to a task's id must do the same.
* Nothing is kept for an unsubscribed calendar: its address is private.

## Formatted note editing

`settings.editor_markdown == false` (the default) edits notes formatted; `true` is the Markdown
source editor. The Markdown text stays the only document either way. Only documents whose editing
format is Markdown (`.md`, and `.txt` with "Markdown in plain text") are edited formatted; plain
text, LaTeX and code always use the source editor, and the "Edit Markdown source" menu item shows
only for Markdown. In formatted mode the toolbar's commands act on what the reader sees: a change
of case keeps each character's styles (`rich::set_text`) when the number of characters stays the
same; one that changes it (`ß` to `SS`) is typed over the word in the style of its first
character. Sort orders the neighbouring lines
of the same kind by their visible text, keeping checkboxes with their items and a numbered list's
numbers in place.

* `markdown/rich.rs` is the model: `Doc::parse` splits the note into blocks (one per line, plus
  tables, fenced code, lines of pictures and rules) whose fields hold visible text with
  per-character styles and source spans. Every edit (`edit`, `split`, `table_op`, …) returns new
  Markdown that changes only the affected source, so text the editor didn't touch is kept byte for
  byte. Edits to the text of a line or cell try the user's own Markdown first and keep a candidate
  only if parsing it again gives the wanted text and styles. When no candidate can hold the
  styles (inline code can't start with a backtick: the reader takes a code span exactly as
  written), a change of style leaves the field as it was, and typing writes the typed text plain
  with the rest of the field as it was, then also the code or link run the edit touches, one side
  before both (a deletion that leaves code ending with a backtick next to a picture loosens the
  code, not the picture); failing that, the first way that shows the wanted text and keeps the
  note's structure wins, so a line never turns into a code fence and a cell never splits. A paste
  into a cell that would split it (a pipe after a backslash in code) is typed as text instead. Row
  and column changes (`table_op`) and code fields are written directly; a code block's fences get
  longer when its new code has a line that would close it (`Doc::keep_fenced`). `Attr::link_at`
  tells links apart, so two side by side (`[[Alpha]][[Beta]]`) stay two. A web address takes all
  Markdown up to the next space, so one that touches a link, code, a picture, an equation or a word
  in another style is written as text (`https\://…`); `addresses_again` makes it a link again once
  it touches nothing. Every change in the editor goes through that but Replace in the find bar and a
  picture dropped or pasted in, which leave it text. One escaped by hand stays text, unless it
  touched something: the note doesn't say who wrote that backslash.
* `editor/formatted.rs` draws it. Every block is laid out each frame from a cache keyed by its
  content, so heights are exact; only visible blocks, and a table's visible cells, are painted. A
  table stores geometry only for the cells its rows hold (`Geo::field` places a cell a short row
  leaves out from the grid), so a long header over short rows costs what its text does. Only the
  caret's field is a live `TextEdit`, sharing its egui `Id` with the painted text so a press
  starts a drag selection; a cell's text is clipped to its cell.
  At most one command key is handled per frame and keys behind it wait for the next frame, so
  fast typing never runs out of order; a mode switch waits until those are written in the mode
  they were typed in. Input-method text is left to the `TextEdit` until it is committed. Undo is
  the editor's own history of text splices (500 steps / 8 MB); switching modes or a change from
  outside starts it over, except changes it records (`changed_outside`: picture drops and menus,
  a box ticked in reading view).
* Two things turn typed Markdown into formatting, each as its own undo step and both off with
  `editor_format_as_you_type`: `autoformat` a marker at the start of a line (`rich::shortcut`,
  also in a list item, which changes its kind), and `autostyle` marks around text, when their last
  character is typed (`Next::name`: a letter typed right after underscores, or after marks in a web
  address, shows they are part of a name such as `_foo_bar` or of the address, so `commit` puts
  them back).
  `rich::Typed` finds those, only where Markdown would (not in a word, after a backslash, or in
  code or a link still being typed), and gives up when the result wouldn't read as what was meant.
* A style turned on for what is typed next is `Formatted::pending`. It stays on while typing goes
  on, and `Next::from` keeps the spaces typed since: Markdown can't style a space at the end of a
  line, so those join the style with the next word. Moving the caret or undoing drops it.
* What the toolbar shows as on is `Formatted::styles_on`, looked up again only when the text, the
  selection or the pending style changed.
* A selection inside one field is its `TextEdit`'s own. One over several fields is
  `Focus::Span(rich::Span)`: two `Spot`s (a field and a visible position in it), where selecting
  started and where it is now. No field is live then, so nothing draws a caret, and an invisible
  widget holds the keyboard focus. Inside one table it is the rectangle of cells between its ends;
  a table reached from outside, a divider or a line of pictures is taken whole.
  `Span::whole` (Select all) sets `all`, which takes the markers too: a note of one heading or
  one table is then all gone, not only its text or cells. Links and Shift with the arrow keys work
  on what is `inside` them.
  `editor/formatted/selection.rs` moves and draws it (`select_spots` picks the right kind of
  selection for any two spots, `drag_select` follows a held mouse button, `extend` is Shift with
  the arrow keys), and `markdown/rich/span.rs` does its edits on the Markdown: `delete_span`,
  `copy_span`, `paste_items`, and `on_fields`, which makes one change to many fields at the cost
  of the lines it touches. `Formatted::edit_selected` applies such a change to whatever is
  selected and keeps the selection. Line commands go through `commands::format_lines` once for
  all the lines, which leaves code and tables alone, and blank lines unless there is no other text.
* Several edits make one undo step inside `Formatted::one_step`. Typing over a `Span` deletes it
  first and lets the `TextEdit` type into the line left (`type_over`), which joins the same step.
  An input method does so at its first unfinished text; `replacing` remembers that, and the lines
  come back if the composition is given up, the mode switched or the note left (`give_back`).
* A change to several lines tells the picture marks what happened in each (`Formatted::lead`), so
  a picture still being copied goes in at its own line.
* **Lists** (`markdown/lists.rs`, for both editors). `Nesting` is the one rule for an item's level:
  it nests in the nearest item above whose marker is at least two columns further left (a tab
  reaches the next multiple of four), blank lines don't end a list, and a line of text no further
  in than a marker does. Formatted editing (`Doc::levels`), the reading view and print all ask it,
  so they show the same levels however a file is indented. `shift` is Tab and Shift+Tab: an item
  goes at most one level under the one above it, level with the items already there or else as far
  in as other Markdown apps need (four columns under a number), with a tab where the note's lists
  have them. What is nested in it moves along (code written further out than its fence stays as it
  is, so moving an item never changes code), and `number` counts again only where an item's
  neighbours changed, so numbers written on purpose stay. `numbered` does the same for lines made a
  numbered list (the toolbar, the format painter), and `step_out` is Enter on an empty nested item. None of them change how many
  lines there are.
* **Code blocks in lists.** `Fences` with `fenced_line` is the one rule for what is code. A fence
  may be any number of columns in, since a list item can be, and ends with one at most three
  columns further in. Give it every line from the start of the note: a fence beside an item's marker
  (`` - ``` ``) starts no block, and neither does the one that ends it.
  The indentation such code shares with its fence isn't part of it: `markdown::code_line` takes it
  off in the reading view, in print and for Copy, while formatted editing shows the lines as saved.
* **Bullets** (`notes/bullets.rs`): the look of lists is `ListLook`, part of `NoteLook` (the
  note's own choice, else Settings > Notes > Lists) and of the `Style` the views draw with, so a
  change lays text out again. It is never written to the file. Bullets are painted, since fonts
  lack many of them; print writes `Bullet::glyph` and leaves the font to the browser. They are
  saved by name (`Bullet::id`), and a name this version doesn't know shows that level's default.
  `picker` is the choice itself, in the toolbar menu, Settings and Note settings. Clicking a set
  in the toolbar also makes the plain lines at the caret bullets (`Lines::Make`).
* The Undo and Redo buttons (`toolbar::history`) stay at the left of the note bar, outside the
  customizable tools, and take the same steps as the keys. In source editing the history is the
  `TextEdit`'s own: `step_history` passes over its points where only the caret moved, and
  `SourceHistory` remembers whether there is more to undo or redo, because reading the
  `TextEdit`'s history copies every text in it. That is done for a step, an editor command
  (`checkpoint`) or links rewritten from outside, never for a frame or plain typing.
* Pictures come from `notes/images`, as in the source editor and reading view (see "Images in
  notes" below). A plain line of nothing but images (`rich::pictures_line`) is a block of
  pictures; images in a line or table are drawn under it (`Formatted::place_pictures`), lined up
  with a list item's text, and every block's height includes them. They are `view::draw` tiles,
  with the same cards, menus and Settings; shown as links (or for a web address), a line of
  pictures shows labels instead. Cmd+click on an image's text opens its file. Picture menus,
  finished drops and relinks change the text as steps of formatted undo (`apply_change` →
  `Formatted::changed_outside`); drops wait while typed text is unwritten.
* Find in formatted mode searches the text the reader sees, field by field
  (`rich::visible_matches`): markup, escapes and link addresses never match, and words split by
  markup do. Replace All works by field and visible position (`rich::replace_visible`), a line
  or table row at a time. Each part first gets every match replaced at once where it is written
  (`replace_plainly`) and is read again once; that is kept only if every field shows what typing
  over each match shows and each line passes typing's own line test (`line_reads_as`). Otherwise
  the part's matches go through `edit` one by one, last first, reading the part again after each,
  which is slower on a long line. A field is read once for all its matches (`Field`), so on the
  one-pass path thousands of matches in one long line take milliseconds. The edits are reported
  on the text as it was so drop marks follow: one per match on the one-pass path; one by one, a
  match's edit is its own source where nothing around it changed, a grown code fence is an edit of
  its own, edits that overlap merge, and a replacement that puts back the same text is no edit.
* Links between notes work the same in both modes: `[[` suggestions follow the caret's field
  (`LinkPopup::track_field`, with the note's full text for context), broken links are drawn red
  (the galley cache key includes `LinkIndex::generation` only for fields containing `[`), and a
  typed `[[name]]` or `[[name|text]]` becomes a link as its own undo step. Notebook paper rules
  come from the laid-out rows, table row bottoms and block bottoms.

### Alignment

* Only table columns can be left, centred or right. Markdown stores that in a table's divider row
  (`:---`, `:---:`, `---:`), so other apps show it too and older versions of Magnetite keep it.
* **Paragraphs can't be aligned, on purpose.** Markdown has no way to write it. HTML around a
  paragraph (`<div align="center">`) shows as tags in many apps, and some, Obsidian among them, stop
  reading the Markdown inside it: bold and links there become plain characters. A mark of our own
  would be noise everywhere else.
* `reading::column_aligns` reads the divider row for every view. `markdown::aligned` moves the lines
  of a finished layout inside its width, so carets, clicks and selections need no special case
  (egui's own `halign` puts lines on both sides of the origin). `TableOp::Align` rewrites only the
  chosen columns' divider cells, as wide as they were.
* The reading view learns a column's width by drawing it, so an aligned table is laid out once more
  (`request_discard`) when its widths change. A table without alignment costs nothing extra.
* `editor_align_columns` off (`Style::columns`, `Paper::columns`) draws every column on the left and
  hides the menu items. It never changes a note.

### Text highlighting

* `==text==` isn't standard Markdown, but other apps read it too and it is legible as plain text.
  `Settings::text_highlighting` turns it off. `AppState::sync_markdown` hands that to
  `markdown::set_highlighting` before each frame is drawn, and `inline`, the one tokenizer, asks
  `markdown::highlighting()`, so every view, print and the counter agree. It is kept per thread:
  read notes on the UI thread only, or pass the setting on.
* Off, `=` is an ordinary character for writing too: nothing escapes it (`==` in a line that is
  written again is a highlight once more when the setting is back on), pasted HTML loses its
  highlights, and `Format::allows` refuses `Tool::Highlight`, which takes away its button and keys.
* What was read before a change of the setting is out of date though the text is the same: anything
  that caches parsed Markdown by its text must be dropped in `EditorState::read_again` (or
  `NotesUi::read_again`).
* A name made from a note's first line reads `==` the same either way (`with_highlighting`), so the
  setting never renames a file.
* On, a run of four or more `=` is no mark, nor are three between two things (`a===b`), and
  `comparisons` leaves `a==b and c==d` or `a==b && c==d` alone. It asks for a joining word or sign
  because a highlight it takes for a comparison can't be written: `x==a b==y`, what is left when
  the spaces around a highlight are deleted, must stay one.
* Highlight's keys do nothing where the tool is off (`Keymap::drop_unused`): egui would read
  Ctrl+Shift+H as Backspace.

### Pasting, clearing and copying formatting

* egui only ever hands over the clipboard's plain text, so `clipboard::html` asks `arboard` for the
  HTML that goes with it when a paste arrives, and uses it only if that copy's plain text is the
  text pasted. A bare web address is never looked up. RTF is not read: apps that offer nothing else
  (some of the Mac's own) paste as plain text. On Linux `arboard` asks the X11 clipboard: under
  Wayland the formatting is there only while the desktop shares its clipboard with X11. Its
  `wayland-data-control` feature would read Wayland's own at the cost of several more crates.
* A paste that would make a document too large to open again (`MAX_EDIT_BYTES`) is refused with a
  message (`EditorOutput::too_large`); formatting that doesn't fit where the plain text does is left
  out.
* `markdown/from_html.rs` turns that HTML into Markdown. **It is untrusted.** It is read as text
  only: no script, style sheet, frame or form is kept, nothing is fetched, a link stays only with an
  http, https or mailto address, and a picture becomes its description, linked to its web address if
  it has one. Characters Markdown would read as markup are escaped. Its limits (input size, nesting,
  table size, output size) are constants at the top; past one it returns `None` and the plain text
  is pasted instead. It goes through the HTML once, so its time grows with the size of the copy.
* `editor_paste_plain` says which paste the paste key does and Shift does the other. egui-winit
  turns every command+V into `Event::Paste` whatever else is held, so `clipboard::Pastes` keeps the
  Shift state each paste arrived with, in order, for pastes that wait a frame behind typing. Text
  Magnetite itself copied is Markdown (`Pastes::copied` remembers a hash of it, never the text), so
  a plain paste of it is its visible text (`insert::unformatted`).
* The same quirk hides command+Alt+C and V, the painter's keys. `clipboard::free_alt_keys`, called
  from `App::raw_input_hook`, turns those events back into keys while a shortcut uses them. When the
  clipboard holds no text there is no event at all, so Paste formatting's default key does nothing
  then; the painter button still works.
* `markdown/rich/insert.rs` puts either kind of paste into a formatted note, and
  `markdown/rich/look.rs` does Clear formatting and the format painter (`Restyle`) for both editors:
  `Target` works out the fields and whole lines a selection covers, `pick` reads the look at a caret
  or selection, and headings and lists change through `commands::Lines::Style`. The source editor
  goes through `restyle_source`.
* The painter's look lives in `EditorState::painter`, so it goes from note to note. While it is
  painting, a mouse selection or a click on a word paints when the button is let go; it stops after
  one unless the button was double-clicked, and on Escape.
* A toolbar saved by an earlier version gets new default tools only if it was the default of its
  time (`customize::update_toolbar`, `Settings::toolbar_version`).

## Vim mode (`notes/vim.rs`, `editor/vim.rs`, `editor/formatted/vim.rs`)

Off (the default), `EditorState::vim` is `None` and nothing of it runs. On, three parts:

* **The engine** (`notes::vim`, with `motions.rs`) knows modes, counts, operators, motions, text
  objects, registers and repeat, and nothing about egui or Markdown. It works on lines and
  characters through the `Surface` trait and has its own tests against a plain list of lines.
* **The input** (`editor/vim.rs`). `VimMode::feed` takes Vim's keys out of the frame's events before
  the text field or a shortcut sees them; Cmd, Alt and the Ctrl chords Vim doesn't use pass by. A
  key that needs the text laid out again, or the view scrolled, waits for the next frame
  (`Surface::stale`, `sees_view`), so fast typing gives the same as slow typing. In insert mode the
  text field types by itself, with lists, shortcuts and suggestions as always, and the engine is
  only told what was typed (`note`) for `.`. `Turn` ends a frame's input where typing turns into
  something else, so a caret that moved without a key of ours is noticed (`given`, `spots`): the
  engine follows it (`Vim::moved`, `Vim::selected`).
  A put from the clipboard asks the window for its text, which comes in the very next frame, or never
  when the clipboard has none. Until then keys wait and the note isn't `settled` (`Vim::asking`);
  `VimMode::new_frame` gives up after that frame, and drops an answer to the note open before.
  Text from another program goes in as a paste would put it (`Surface::foreign`); what Vim took itself
  goes in whole. Every paste Vim takes has to be counted off (`Surface::paste_is_plain`).
* **The two texts.** `Source` is the source editor's. `formatted::vim::Page` is a formatted note: a
  line of it is a paragraph or item, a line of code, a table cell, or a divider or picture (one
  character). Commands on characters use the edits of `rich`, so styles and links stay whole.
  Commands on whole lines change the Markdown lines through a `Source`, keep a code block's fences
  and a table's header while something is left in them, and number lists again.

Rules worth keeping:

* One command, or one insert from `i` to Escape, is one undo step (`History::group`). While Vim mode
  is on the source editor uses that history too, in place of the `TextEdit`'s, for the buttons and
  Cmd+Z as well. The cursor goes back to where the change began. A history that starts over in insert
  mode, or outlives it, needs its group set again (`VimMode::forget`, `Formatted::group_typing`).
* Shortcuts are looked up before the editor draws, so `Keymap::resolve` leaves Vim's Ctrl chords
  alone while `shortcuts::Active::vim` is set. A shortcut read any other way has to check it too.
* Escape never takes the focus from the text. It ends what is unfinished, then clears search marks,
  and only then closes the find bar.
* What shows as selected is what a command takes: a selection of lines that leaves a table has all of
  the table and one in it whole rows (`Surface::selected`), and Select all has every line with its
  markup.
* The cursor is a character in the engine and `caret::Mode` on screen; the selection is given to the
  text field with its end after the last character.
* `scroll.animated(false)`: an animated scroll still on its way would take back the next key's.
* Typing in insert mode goes through `Formatted::commit`, so what turns Markdown into formatting
  works there as without Vim. It all is one undo step, though, so nothing there may use undo to take
  back a part: marks that turn out to be part of a name are put back from `Name::was`, and the `j`
  typed for `jk` goes with `Surface::untype`, which looks at the text before it again.
* Code is indented as `notes::code` does it for the block's language, by `>>`, `o`, Enter and Tab
  alike. A long line of code may be scrolled sideways: columns there count from `FieldGeo::left`.
* `any_keys_can_be_undone` presses random keys in both editors and undoes them all. After a change
  here run it longer: `VIM_ROUNDS=600 VIM_SEED=11 cargo test formatted::vim`.

Not covered, and said so in `docs/writing.md`: visual block, macros, marks and the jump list, replace mode,
patterns, `:s` and other commands, tag objects, Ctrl+A and Ctrl+X. Keys that would start a macro or
use a mark say so under the note and take their second letter with them.

## The strip under a document (`notes/ui/footer.rs`, `notes/count.rs`)

Notes and documents from other folders share one strip. `footer::reserve` runs before the editor
and lays out the right end, from the right edge in; `footer::show` runs after it, so the left end
tells of this frame's text and selection without another repaint. Something new goes in one of the
two, never in a panel of its own. `show` runs with the word count turned off too.

* `count::count` counts what a reader sees. Markdown goes through formatted editing's own model
  (`rich::Doc`, borrowed from the editor when it has the same text), so a new kind of block needs
  a line in `read_markdown`. LaTeX goes through `latex::shown`: the spell checker's `prose` plus
  the code and escaped symbols a reader sees. A command whose argument is no text belongs in
  `latex::NAMING`, for both.
  A word is a run between spaces with a letter or digit in it; a Chinese or Japanese character is
  one by itself. Characters are graphemes, found the slow way only in text that can hold joined
  ones. A new count is a `Count` item: the strip, its menu and Settings list them all.
* `editor/counter.rs` decides when. A document up to 50 KB is counted in the frame it changes
  (about a millisecond). A longer one is counted when it opens and then only once typing or
  selecting has rested for 0.3 seconds: a full 2 MB Markdown note takes some 50 ms, which must never
  land between two keystrokes. Nothing is counted, laid out or repainted while nothing changes.
* A click on the counter, on the zoom control or in their menus leaves the text focused
  (`footer::keep_focus`), or the selection the counter is about to describe would be gone.

## The typing cursor (`caret.rs`)

Settings > Appearance > Typing cursor (`settings.caret`). egui draws the text cursor as a line and
nothing else, so the settings reach it two ways:

* **Colour, thickness and blinking** are part of egui's style (`caret::style`, set by
  `theme::apply`), so every text field has them. A colour too close to the page's or a field's
  becomes the text colour.
* **Shape and height** need drawing of our own, in the note editors only: `caret::field` shows the
  `TextEdit` with egui's cursor hidden and paints ours over it. `caret::paint` takes a galley, where
  it is drawn and a character, and knows nothing of the editors. The letters a block (or a thick
  line) covers are drawn once more on it, clipped to it, in `widgets::contrast_text`. They are the
  row's own glyph quads, not a new layout, so bold, italic and raised letters match to the pixel.
  While an input method composes, egui's own line shows, as it follows the composed text.
* **A mode of the editor** (such as Vim's normal mode) sets `EditorState::caret_mode` before the
  editor draws. It replaces the shape and, with `at`, the character it stands on; colour, size and
  blinking stay the user's. `at` counts characters of the live text field: the whole note in source
  editing, the caret's line, cell or code block in formatted editing.

Blinking is the one thing that wakes an idle window. `caret::tick`, once a frame, turns it off in
the style 10 seconds after the last key or click and leaves the cursor on, for our cursor and
egui's alike. With **Blinking** off nothing here asks for a repaint. egui wakes a frame *before* the
time given to `request_repaint_after`, so a timer that must find its moment passed adds
`predicted_dt`; without that each change took three frames.

## Code blocks (`notes/code.rs`, `notes/syntax.rs`)

A code block is ordinary Markdown: its language is the first word of the fence's info string, so
other apps see it too. Whatever else stands there (`rust,ignore`, `{.python .numberLines}`) stays
when the language changes (`syntax::renamed`). Nothing about a block is saved anywhere else.

* `syntax.rs` finds the coloured parts of code: `spans(language, code)` returns byte ranges with a
  `Tok`, in order, on character boundaries. It reads tokens, it doesn't parse: one pass from the
  start, never failing, whatever the code (`any_text_is_read_without_harm` feeds it every language's
  worst). The languages are data in `syntax/languages.rs`, in the picker's order; a new one is an
  entry there (its id must be a name other apps know) and a line in the tests. It is our own because
  the usual highlighters bring megabytes of grammars and a regex engine, and cost a frame or more.
* `code::Look` is how code looks, made from the theme and `settings.code_blocks` and carried by
  `markdown::Style`. It lays code out (`job`), measures and draws the block (`frame`, `paint_frame`,
  `paint_numbers`, `paint_bar`, `scroll_bar`) and, for the reading view, does all of it (`show`).
  Formatted editing draws the same parts around its live field. Its colours are moved towards the
  text colour until they read on the block's fill, whatever the theme or Advanced colours say.
* Long lines scroll sideways unless "Wrap long lines" is on: the code is laid out as wide as it is
  and drawn through `Frame::view`. `Formatted::code_x` keeps each block's offset (by its place among
  the note's code blocks); the caret pulls the view along (`follow_caret`). The wheel scrolls a block
  only sideways, so scrolling the note never gets stuck on one.
* Enter, Tab, Shift+Tab and Backspace in code are `code::{enter, tab, shift, backspace}`, the same
  in formatted and source editing (where Backspace stays the text field's own). `code::Body` says
  which lines of the text are code and how many `>` start them, so a fence never moves and a quote
  stays whole. One level of indentation is `code::unit`: the setting, else what the code already
  uses, else its language's. Enter on a second blank line at the end of a block leaves it
  (`code::leaves`), as Shift+Enter does anywhere in it.
* The language button opens `editor/language.rs`, a searchable list with the note's own languages
  first. A language it doesn't know can still be typed and is written as it is; the block is then
  shown without colours.
* Speed: a block is laid out again only when its code, language, look or width changes, and typing
  hands the live field's layout to the cache (`Layouts::put`), so long code is read once per key.
  The reading view keeps its blocks' layouts while they are on the page (`code::Blocks`). Colours
  cost layout time and a little every frame, so a block over `LONG_BLOCK` (128 KB) has none, and a
  code file has them only around what is on screen (`LIT_AROUND` in `editor.rs`). A layout takes
  about a hundred times its text in memory: `Layouts` keeps old ones by size, not by count.

## Images in notes

`notes/images/` is split by job: `links` (pure Markdown parsing, formatting and rewriting),
`attach` (the store's file operations), `import` (copies off the UI thread), `cache` (probing,
decoding, textures), `view` (layout and drawing in the editor and reading view) and `wrap` (text
beside pictures).

* Links are plain Markdown relative to the note (`<…>` when the path has spaces), so notes open
  in other apps. `NoteStore::rename`, `move_to`, `trash` and `restore` call `follow_images` /
  `follow_images_in_folder`, which move `X.assets` and rewrite relative links in the file. Each
  rewrite is recorded in `NoteStore::link_rewrites` so `path_changed` can apply the same edits to
  the open note (only when its text is the one the store rewrote). Add the same hook to any new
  operation that moves a note. Like history, problems become warnings, never a failed move.
* Other notes can link pictures kept with a note, or in a folder (linking files where they are).
  After a rename or move, `path_changed` passes the files that moved (`NoteStore::image_moves`, or
  the folder) to `linking::image_links_after`, which rewrites only links to those files
  (`links::follow_files`) on disk through `NoteStore::rewrite_unversioned`; the open note's in
  the editor too, and its saved text on disk unless another program changed it there (unsaved
  changes stay unsaved). Their earlier versions follow afterwards (`follow_files_in_versions`),
  even where the text no longer shows the picture: unlike note links, a restored version would
  otherwise show a missing picture. No version keeps the old links, since followed they would be
  the new text. The trash leaves them alone, like note links.
* Pictures belong to Markdown. They are shown, dropped and inserted only where the text is edited as
  Markdown (`Format::editing`, so a `.txt` with Markdown in plain text too); elsewhere a drop is
  refused with a toast. Only `.md` notes have an image folder (`links::assets_owner`): a
  `.markdown` beside one would claim the same folder. Any other note keeps the pictures added to it
  in the shared folder when Settings says "beside the note" (`attach::storage_for`). Pictures that
  finish after the text stopped being Markdown are not added (`finish_import`), and queued ones
  wait in the editor until it is Markdown again. Moves rewrite image links only in text edited as
  Markdown (`NoteStore::holds_image_links`, which knows the Markdown in plain text setting, kept in
  step by `images_tick`), so other formats keep their text exactly, and a folder holding a document
  of any format is never taken for an image folder (`store::files_only`).
* Never read an image file on the UI thread. `ImageCache` sends header probes and decodes to one
  worker thread (it exits when idle); a probe whose file stamp is unchanged is answered without
  reading. Textures are decoded at the drawn size, dropped after 45 s off screen, and kept under a
  128 MiB budget. JPEG sizes come from the markers (`jpeg_size`), never a full read.
* Drops come from `raw.dropped_files`. The editor takes everything except `.ics`, which stays for
  the calendar. `Imports` copies on a background thread and answers per file; finished copies
  are inserted through `EditorState::insert_image`, one undo step each. A picture goes on a line
  of its own (`view::insertion`); on an empty line it goes above it, so the blank line that parts
  two paragraphs survives a run of drops.
* `add_image` opens the source once (`open_image`) and sniffs, compares and copies from that
  handle, never the path again. Copies are written into a unique `create_new` file in the hidden
  `.incoming` folder (checked to be a real folder) and only then published under their name
  with `rename_no_replace`, so two copies never share a file and a moving note takes no
  half-written file along. Copies a crash left there (`part_name` files only) go after a day.
* `Imports::take` runs `NoteStore::settle` on the UI thread: it applies only the moves recorded
  after the batch started (notes, folders, and the image files of `NoteStore::image_moves`, files
  first), links the file where it is, and adopts a note-folder copy into the note's current
  `.assets` folder. A copy for a closed note goes through `Imports::discard`, which waits until no
  running import could reuse it and keeps it if another result links it. It records the
  copy's file identity and deletes only that file, never one that replaced it at that name.
* A drop point (a point) and the link of the image a found file is for (a span over its
  destination) are `Marks` in the editor while copies run. They follow every frame's change by
  prefix/suffix diff, and known edits exactly: the find bar's replacements (`follow_edits`), the
  note-link updates `links_after` and `links_after_retitle` make to the open note
  (`text_edited`, which first follows any change it hasn't seen yet), and a move's image-link
  rewrite (`text_replaced` → `follow_rewrite`, after following the text it applies to). Any
  outside change to the open text with more than one edit must report them this way. Any
  edit inside a span except a rewrite loses it, so a relink never overwrites a link changed
  meanwhile; a lost drop point still takes its picture where the text around it was deleted.
  A file chosen again for the same image supersedes the earlier request (`superseded`), so the
  latest choice wins whichever copy finishes first; for the file chooser only once it returns a
  file (`choosing`, `EditorState::chosen`). A finished file whose mark is gone (its note was
  closed, even if it was opened again) is never placed by guessing: `finish_import` takes the
  copy back, and a relink never falls back to searching by destination. A reload keeps the
  marks and the finished pictures still queued. The start of each frame follows the last
  frame's typing with the caret as a hint (`Marks::follow_near`), so a drop inside a run of the
  same letters stays between the same ones.
  Release a mark on every path that drops its file. Queued pictures follow a move (`note_moved`).
* Only a folder holding nothing but files (`store::files_only`) is treated as a note's image
  folder: moved, deleted, hidden in the tree and in trash items. A folder inside it, even a hidden
  one, or an entry that can't be read makes it the user's folder. The shared folder is hidden only
  while it holds pictures alone (`store::pictures_only`, by name), and Settings can never name it
  like a note's own folder (`clean_folder` refuses `*.assets`), so no folder serves both. Moving onto a taken image folder
  merges into it (`FolderMove::Merged`): only ordinary files move, each mapped one by one (also
  when the merge stops part way), clashes numbered. Links to files that weren't there keep naming
  the old folder, never the other folder's file of that name. A folder with notes in the way stays put and
  the links point to where the images stayed.
* A move rewrites image links in the note's earlier versions too (`rewrite_version_links`), so a
  restored version finds its pictures. `follow_images` therefore runs before `follow_history`.
* Moving a file to another folder in the sidebar asks first (`ConfirmAction::MoveNote`). The question
  holds the identity of the note and the folder (`store::Chosen`). Magnetite's own saves, renames
  and link rewrites carry it along, but only from the file it named, and `NoteStore::move_chosen`
  checks both again around the move, so an item put in their place meanwhile never moves.
* **Copy images and move** (`copy_images_and_move`) copies what the note's text links to in the notes
  folder, never through a link, and what its versions show from its own image folder. An image that
  is already missing is reported and passed over; one that can't be read stops the move. A note whose
  links change is written complete under its new name before the original is removed. If it can't
  move, new copies go again. A crash in between can leave spare copies, which a second try reuses.
  Versions are copied for again while their links are rewritten, as a sync app may bring one
  meanwhile; a picture that can't be copied then is a warning. It is refused while `Imports` run: an
  import may take its file back, so nothing else may start to share it.
* In the editor, pictures are room opened under their line by shifting galley rows (`open_gaps`),
  so the TextEdit's caret, selection and undo keep working on the plain text. The gapped galley is
  cached by base galley, cache generation and look; never rebuild it every frame. The generation
  changes whenever the room a picture needs may have: a size becomes known or changes, a card
  takes its place (a failed decode), or search results change a card's height.
* A picture's side and width are the last parts of its alt text, `![alt|left|300](…)`
  (`links::read_alt`, which takes them in either order; `write_alt` writes side, then width). No
  side means a line of its own. The width stays last because older versions and other apps read it
  there. In a table row the pipes are written `\|` (`Embed::cell`). A width in the note wins over
  Widest and Tallest in Settings, never over the column. Without one, a picture at a side takes at
  most `BESIDE_PCT` of the column.
* `wrap::Floats` is walked down the page as the lines are placed, in the formatted editor and the
  reading view: `put` a picture, ask what is `beside` a line, or go `below` them all (tables, code,
  rules and pictures of their own line do). `Beside::layout` makes one galley of a line whose rows
  have different widths, by laying the rest of the line out again at each width; row positions are
  the galley's own, so carets, selection and clicks need nothing special. With nothing beside a
  line it is the plain layout, and the layout cache's key holds what is beside. A line of nothing
  but such pictures has no height (`Geo::whole` is what it covers), and these pictures are drawn
  after all lines, because the lines' click areas reach under them.
* Resizing and moving with the mouse: `ImageCache::held` is what is held, by where its markup starts.
  Nothing is written until it is let go; the page is laid out with the held width meanwhile.
  `Pictures::hands` says what a view allows: source editing only resizes, the reading view neither.
  `view::moved` is one undo step, takes the lines between along with their marks, and adds a blank
  line where other apps would read the picture as part of a table or quote, or a line of dashes
  below it as a heading's. The handles sense clicks as well as drags: with drags alone, egui gives
  the press to the text under them too.
* Print puts text beside pictures with CSS floats in the browser only; an AppKit text view has none.
* Security: `Request::Open` reaches the system opener only for an existing file that
  `attach::looks_like_image`; the search for a missing file is bounded and skips hidden folders and
  links. Web and `data:` images are shown as links, never fetched.
* **Find it** searches the notes first and goes on to Downloads, Desktop, Pictures and Documents
  only for a name the notes don't have: macOS asks the user before an app first reads those
  folders, and the search waits on that question. One search runs at a time; paths asked for
  meanwhile wait in `ImageCache::found` and are searched for together next (`next_search`).

## Drawings (`notes/drawing/`)

A drawing is an ordinary PNG in the note's image folder, linked like any picture.
Its strokes, shapes and text are inside it, so a drawing is one file that moves,
copies and syncs with the note and never loses its other half.

* **Format** (`file.rs`): a private PNG chunk, `mgDW`, right after the header. By its
  name other programs may ignore it, and drop it when they change the picture. It is
  JSON with whole numbers (tenths of a point, each point relative to the one before).
  `pixels` is a hash of the picture's data: when it no longer matches, another app
  changed the picture, and the canvas says so. A newer version (`v`) or an unknown kind
  of item is refused, never dropped. Every drawing has a random `id`, so two that look
  the same are never stored as one shared file.
* **It is untrusted.** Sizes, counts, numbers and text are bounded while reading
  (`MAX_ITEMS`, `MAX_POINTS`, ...), a test feeds it damaged files, and a network path is
  refused before it is touched. Opening, drawing and saving happen on a helper thread.
* **Pixels** (`raster.rs`): our own small rasterizer, so the canvas shows exactly what the
  picture will be, with no new dependency. Each item is a mask that is then coloured, so
  a see-through stroke stays even where it crosses itself. Only the rectangle that
  changed is drawn and sent to the graphics card again. The paper is painted by egui
  below it, and flattened in when saving.
* **Editing** (`board.rs`) knows nothing of the window. Undo keeps lists of shared items
  (`Arc`), so a step costs a pointer per item. Changes in a row with one name (a slider)
  are one step.
* **Saving** (`session.rs`): an edited drawing replaces its own file only if that still
  holds what was opened (`recovery::replace`, which also keeps a change that lands during
  the save, beside it). If not, or if it is gone, it is added as a new picture and the link
  follows: the link the edit began from, by its mark, never another one to the same file.
  If that link is gone, the drawing goes in where it was. New ones go through `Imports`, as
  dropped pictures do, except that a drawing is never stored once for two that were added
  apart, since editing one would change the other. The markup gets the drawing's width in
  points (`Drawing|480`), since the file has more pixels than that; a drawing that got wider
  keeps its scale in the note.
* **Done means in the note.** The canvas closes once the note's text links the picture, and
  the copy below goes once that note is saved. While the canvas is open the note stays open
  too: `leave` waits, and a dropped document is refused.
* **Unfinished drawings** are kept in `Settings/drawing-draft.json` every autosave interval
  and when the window closes, with text still being written, and open again at the next
  start (or, while drawing is off, once it is on). One that can't be read is renamed, never
  deleted or written over.
* Whether a picture is a drawing is found by the image worker when it reads the header
  (`ImageCache::is_drawing`), never while drawing a frame.
* While the canvas is open, `NotesUi::drawing` counts as an open dialog: shortcuts, going
  back and changing the folder wait for it.

## Split screen (`split.rs`)

Two panes in the content area, each on Tasks, Calendar or Notes. Not a tiling
system: there are never more than two, always side by side.

- `AppState`'s own fields are the *active* pane. The other one's wait in
  `split.beside` and are swapped in (`in_other`) while it is drawn, saved or
  followed through a rename. Pages need not know about panes, and without a
  split the only cost is a check that there is none.
- **A new field of `AppState`, `CalendarUi` or `NotesUi` that belongs to what one
  page shows** (a selection, an open thing, half-typed text) goes in `Pane` and
  `change_places`, or in `NotesUi::swap_page`. Data and caches stay shared.
- **An id made with `Id::new` for something on a page** must be made with
  `split::id`, or both panes share its focus, scroll place or drag. Ids made
  from the page's `Ui` are apart already. Dialogs and the palette, of which
  there is one, keep `Id::new`.
- A note or outside document is open in one pane at a time (`note_to_open`,
  `outside_to_open`). Showing one note twice would need two editors on one
  text, with two carets, undo histories and saves to keep in step; it was left
  out so that no edit can overwrite another.
- The other pane is drawn without the frame's keys, text, dropped files and
  `key_scopes`. `split::tick` runs before anything reads the input, and makes a
  pane active when it is clicked, gets the focus by Tab, or has files dragged
  over it.
- An editor writes queued typing a command a frame, and drops it without the
  keyboard. So a press on the other pane waits (`split::hold_press`, asked by
  `Clicks::prepare`) until that is through, with all input that came after it.
- What works on every open note (autosave, closing the window, files that
  changed on disk, renames, link rewriting, the assistant's tools, the archive)
  goes through `in_each`, or looks at `note_beside` too.
- Panes change only through `split.ask`, at the start of the next frame. Closing
  one waits for its editor to settle and saves first; if that fails, it stays
  open. A drawing being made keeps its pane active until it is inserted or
  closed.
- `Resume` holds where both panes were. `split_ratio` keeps the divider's place;
  below two `MIN_PANE`s one pane shows, with tabs.

## Home pages (`home.rs`, `views/home.rs`, `views/calendar/home.rs`, `notes/ui/home.rs`)

* A home page is a list of sections: an enum per page in `customize.rs` (`TaskHome`,
  `CalendarHome`, `NoteHome`) that implements `HomeSection`. The order and what is hidden are a
  `SidebarLayout` in Settings (`task_home`, `calendar_home`, `note_home`), with the same rules as the
  sidebars: ids are saved, unknown ones are skipped, and a new section appears with its default. A
  hidden section that becomes shown by default needs a new id.
* Each section belongs to the main column or the one beside it (`HomeSection::beside`), so an arrow
  always moves something the user can see. `ALL` lists the main ones first. `home::columns` lays them
  out, in one column below 700 pt. The Notes list has no end: what the user put before it takes the
  whole width, and on a narrow page it comes last.
* Callers pass only the sections with something in them. Those that say "Nothing due today" always
  have something.
* The Customize menu on the page and the groups in Settings > Layout are both `home::sections_list`.
* **Tasks** is at home while `Selection::Home`. It is no list: `in_selection` is false for every
  task and `set_view` leaves it for Today. Older versions can't read that selection, so `Resume` saves
  the default one and a `home` flag beside it; do the same for any new variant.
* **Calendar** is at home while `settings.calendar_at_home`. `calendar_view` keeps the last view, so
  older versions open in it. Change it with `planner::set_home`.
* Ids come from the `ui` the page is drawn in, never a fixed `Id::new`, so a page can be on screen
  twice. Pages must fit in 350 pt.
* A task checked off on a home page stays for `LINGER_SECS`, so the next row doesn't slide under the
  pointer. That is the only repaint a page asks for.

## Command bar (`palette.rs`, `palette/`)

* `palette.rs` holds the state and draws the window. `results.rs` turns a query into rows
  (`build`) and fills the pages behind Tab (`page`); it only reads `AppState`, so tests call it
  without a window. `actions.rs` does things: `activate` is Enter, `perform` one of the actions
  from `Target::acts`, and what they return (`After`) says whether the bar closes, stays or opens
  a page. Nothing else in the palette changes data.
* `ask.rs` reads requests ("move essay to friday", "tasks due this week"). It only splits words;
  dates go through `quickadd`, so both boxes read a date alike. It gives every way to read a
  line, and `results.rs` keeps the first that names something there is. `math.rs` is the
  calculator, units and date sums. No network, no model, no dependency.
* **Ranking.** Each source scores with `fuzzy::Query`; the group with the best row comes first, or
  the user's order when that is fixed. An explicit request counts as 22 a letter and one guessed
  from a date as 20, under a name typed from its start (about 26), so names win. Typos are only
  tried when little else matched.
* **Speed.** Results are rebuilt when the query, the page or the data change, never per frame.
  Text inside notes is read by one background thread (`text.rs`, `NoteStore::searcher`), dropped
  as soon as the query moves on; hits that still fit a longer query stay meanwhile.
  Closing the bar frees its rows.
* **Changing settings.** `settings_ui/options.rs` says how each row of the Settings index is read
  and set. A new Settings row must be in its `KNOWN` table or, when it can't be changed from
  here, in the test's `PAGE_ONLY` list; a test fails until it is. Rows that let an AI assistant
  do more, or delete something by themselves, are only ever opened.
* **What is kept.** `Settings/command-bar.json` has the key of each thing used (`Target::key`),
  a count and a day, never a query. Keys use the names of `Cmd` variants: renaming one loses its
  count and its place in the favourites. Favourites and the notebook for new
  notes follow what they name when it moves (`CommandBar::notes_moved`).

## Folders inside lists

* `model::Folder` holds lists. `model::TaskFolder` is a folder inside one list, kept in
  `List::folders` in the order shown. The UI calls both "folder"; code must not mix their ids.
* `Task::folder` is a folder of the task's own list, `None` when it is loose. Change the two
  together with `TaskStore::move_task(id, TaskPlace)`; code that sets `list` itself must clear
  `folder`. `normalize` makes a task loose if its list lacks the folder, and `valid_place` does
  the same for a place that may be out of date (a version, an undo, the archive).
* Folder ids mean something only within their list but come from `alloc_id`, so the id of a
  deleted folder never leads into another one.
* Nothing is written for lists and tasks without folders, so older files load and save as before.
  0.12.0 and earlier ignore the fields and drop them when they save: the tasks stay, loose.
* The list's own window always shows every folder, empty ones too, except while filtering.
  `Settings::sidebar_list_folders`, or the list's own `sidebar_folders`, only decides about the
  sidebar, in `MagnetiteApp::list_row`; `List::folders_collapsed` folds one list's away there.
* An archived task whose folder is gone goes into the list's folder of that name, or gets it back
  from the list saved with it. One that lands in a folder of another name says so: after an older
  tasks file is put back, the id may be another folder's.
* egui's `dnd_release_payload::<T>` takes away a payload of any type. Ask `dnd_hover_payload::<T>`
  first where a row also takes other drops.

## Notebooks and folders

* Both are ordinary directories of the notes folder, nested up to `store::MAX_DEPTH`, and either
  can hold notes, notebooks and folders. Notes may sit at any level, the top included. Which one a
  directory is (`FolderKind`) only changes how it is shown and grouped, and what links by name
  prefer; changing it never touches a file.
* `NoteOrder::kinds` in `Settings/note-order.json` keeps what the user chose. A directory it
  doesn't name is a notebook unless it is inside one, so trees from before kinds, and folders made
  in another app, look right with nothing saved. A kind id this version doesn't know is kept and
  counts as none.
* `NoteStore::scan` works out each entry's nearest notebook once (`NoteEntry::notebook_len`).
  Use `is_notebook()` and `notebook()`; `depth == 0` or the first path component say nothing about
  notebooks. `NoteStore::notebooks()` lists them at every depth.
* Saved kinds follow renames and moves (`NoteOrder::follow`), and the trash and back
  (`move_kinds`). Moving into or out of a notebook saves the kinds that would change by being
  there (`keep_kinds`), so a moved notebook stays one. Turning a folder into the other kind doesn't
  save anything for the unnamed folders in it: turn "School" into a folder and its classes become
  notebooks. It goes through `manage::set_kind`, which keeps links leading where they did.
* `notes_ui.current_folder` is where new notes go; `Some("")` is the top level.
* The daily notes setting is a path (`School/Daily`) and follows moves (`follow_daily`), but not a
  new name for the notebook itself.

## Links between notes

* `notes/links.rs` holds the logic, with no UI. `markdown::for_each_link` finds links outside
  code. `Names` resolves a destination in this order: a path relative to the note, then from the
  root, then old paths in `note_aliases`, then the note name, preferring the note's own notebook, then the ones that notebook is in
  (`shared_notebooks`). So a folder's kind is part of what a link means: see "Notebooks and folders".
  `LinkIndex` keeps each note's links, the backlinks, and a `generation` that changes whenever a
  link may lead somewhere else. `plan` works out the rewrites that keep every link leading where it
  led after an operation.
* Nothing is stored besides the notes. The index lives in memory and is rebuilt from the files
  when the store is rescanned, re-reading only notes whose mtime changed.
* Every operation that moves, renames, creates, trashes or restores a note calls
  `notes::ui::links_before(st)` before it and `links_after(st, moves, created)` after it. Add both
  to any new operation of that kind. The open note is rewritten in the editor buffer, then
  autosaved. Other notes go through `NoteStore::rewrite`, which keeps the replaced text as a
  version and refuses files that aren't UTF-8. Rewrites that fail go to `NotesUi.link_problems`,
  shown as the red warning above the note.
* Renaming the open note also rewrites its first-line `# Title` (`sync_open_heading`), so the
  rename calls `links_after_retitle` with a `links::Retitle`. `LinkIndex::retitle` then adds to the
  plan: an anchor that named the old title gets the new one in the form it used, text or slug
  (titles as Markdown reads the heading, so `# Cells #` is "Cells")
  (`[[Cells#Cells]]` → `[[Cell biology#Cell biology]]`, `[x](Cells.md#cells)` →
  `[x](Cell%20biology.md#cell-biology)`). The note's own `[[#Title]]` links count too, though
  they aren't indexed. Anchors to other headings stay. A rename that leaves the heading alone (the
  note wasn't open) leaves anchors alone. A fix that has to wait keeps its new anchor (`retarget`),
  and follows later renames of the heading (`retitle_fix`).
* The editor receives `editor::Links { index, notes }`. It uses them for the `[[` suggestions
  (`editor/suggest.rs`) and to show links in red where `LinkIndex::broken` is true. The layout
  cache includes the index generation in its key, so the red marks follow renames.

## Titles and file names (`notes/names.rs`, `notes/restyle.rs`)

* What the app shows and what a file is called are two things. `FileNames` (`settings.file_names`)
  turns a title into a file name; `NoteTitles` (`NoteStore::titles`, `Settings/note-titles.json`)
  keeps, by path, only the titles that differ from what the file name says. Nothing is added to
  the notes. Show `NoteEntry::name`, `NoteStore::label` or `titles.folder_path`, never a
  piece of a path; a path is for finding a file.
* `FileNames::for_ext` names code and data files as typed, since other files may use them by name.
* A title follows its file through renames, moves, trash and archive, as marks do (`follow`).
  A path without one shows its file name, so a file renamed elsewhere needs no repair.
* Links find a note by file name first, then by title. New and rewritten wiki links carry the title as
  their label when it differs (`Names::shown_as`), so other apps open them and show the same words.
* Changing the setting is a draft in `AppState::file_names_ui` until one of its buttons is
  pressed. "Rename everything" sets `rename_request`; `shell` saves and closes the folder, backs it
  up (`backup::make_now`), runs `restyle::run` on a thread and opens the folder again.
* `restyle` saves its whole plan in `Settings/renaming.json` before the first rename: renames, then
  text edits (with a hash of the text before and after), then what is kept by path. Every step
  can tell done from not done, so `finish`, which runs before a folder opens, can repeat them
  all. A rename that fails sets `undo` in the plan and takes back the others before any link is
  touched. No new name is one that something in that folder has or had, so the order doesn't
  matter; a file that another app puts there meanwhile stops it, and marks left at a path
  about to be used are dropped first (`drop_stale`). The plan is read as untrusted: a path
  outside the notes folder is refused, and so is a notes folder that is a link.
* Anything new that is kept by a note's path must be added to `restyle::carry_out`, beside
  `remap` for order, marks and titles. MCP requests are refused while a renaming is unfinished.

## Magnetite's own folders (`storage/layout.rs`)

* `Layout` is how a folder spells `Notes`, `Tasks` and the rest: `Old` ("Notes database", …),
  `Capitals` (what new folders get) or `Lowercase`. The constants such as `NOTES_DIR` only say
  which folder is meant: get its path from `Storage::dir` or its name from `Layout::name`.
* `.magnetite-folder` holds it. `Old` is `"layout":1`, as always. The others are `"layout":2` with
  `names`, so versions that know only the old names refuse the folder rather than start empty ones.
* `layout::rename` writes the marker with the spelling it comes from (`renaming`), renames each
  folder, then takes `renaming` out. A marker that still has it means a cut off renaming:
  `folder::prepare` finishes it (`layout::settle`) before any folder is made. It also renames
  notes or data left under another spelling by a sync app. MCP requests wait for that (`unsettled`).
* Without a marker, `Layout::seen` goes by Magnetite's own files: "Notes" or "tasks" alone can be
  anyone's.
* The Magnetite folder itself is renamed by `folder::rename_top`, only if it has its usual name in
  other letters and is the saved folder. It uses the note that moves use, so a crash finds it.
* Updating renames none of these. `FileNames::own_folders` says what a style asks for.

## Note graph and Back/Forward

* `notes/graph.rs` is the model, with no UI. `Graph::build` takes the scanned entries and
  `LinkIndex::note_edges()` (it never reads a file) and a `Filter`: nearby (within `depth` links
  of the focus), one notebook or folder with all in it, or everything, optionally without unlinked notes or non-Markdown
  documents. `Layout` is a force simulation (link springs, Barnes–Hut repulsion, weak gravity)
  that is seeded, so the same graph lays out the same way. It cools on its own and stops below
  `ALPHA_MIN`; the page steps it a few ticks a frame within a 5 ms budget and asks for repaints
  only while it moves, a drag holds a note, or the view glides.
* `notes/ui/graph.rs` is the page (`GraphView` inside `NotesUi`). It replaces the note page in
  `central` while `shown`. It is rebuilt when the link generation, the scan or the filter changes,
  keeping each note where it was by path (`known`), except that Nearby around a new note starts
  afresh so that note is in the middle. Notes rescans every few seconds, so a rebuild with the
  same notes and links (`Graph::shape`) only swaps the graph in: a drag, an open menu and the
  clickable names stay as they are. A drag that ends out of sight (the page was left with the
  button down) still lets go of the note, or the layout would never stop. Names are placed in order (the note under the pointer and the
  current match, then the focus and the open note, then notes lit by the hover or the search,
  then the rest by degree) and tried below, above and beside the dot; one that fits nowhere is
  left out.
* `NotesUi::note_opened` hides the graph; `AppState::open_note` calls it, so opening a note from
  anywhere leaves the graph. `st.notes_ui.request_graph` (shortcut, palette) shows it.
* `notes/ui/trail.rs` is Back/Forward. `trail::observe` runs once a frame in `tick` and notices
  where Notes is (home, a note, or the graph and what it shows), so a new way of opening a note
  needs nothing extra: don't push places by hand. `path_changed` calls `Trail::follow` and
  `graph::follow` after a rename or move; places that no longer exist are skipped.
  `st.notes_ui.request_nav.push(back)` goes back or forward (shortcuts, mouse side buttons;
  every press counts, in order). It and `request_graph` are carried out in `leave`, after the
  note page is drawn and once `editor::settled`, so text typed just before the key is in the
  note that is saved and left (input queued behind commands is written a command a frame and
  waited for while it goes down; if it stops, Notes stays and says so rather than drop it. An
  input method composition is waited for a few frames). While input is queued, both editors keep
  the focus through a click on something that takes no typing (`editor::keep_focus`), so a click
  on a sidebar row doesn't drop it. Going saves the open note
  first (and names it) and stays if it can't be saved; a note that can't be opened is passed over.
* `Action::GoBack`/`GoForward` are only taken while Notes is showing, so Alt+Left keeps its usual
  meaning elsewhere.

## Other contracts added

* `st.editor.focused` (EditorState): set by the editor each frame; app.rs leaves Cmd+K to the
  editor while it is focused.
* `st.reminder_alerts: Vec<Id>`: reminders module queues fired reminders here and shows them via
  `reminders::show(ctx, st)` (called by app.rs every frame).
* `reminders::notify(title, body)`: best-effort desktop notification (used by pomodoro too).
* `st.notes_ui.request_new_note`: set by Cmd+Shift+N and the palette; notes UI creates a note.
* `st.name_dialog = Some((NameDialog::NewList{folder: None}, String::new()))` opens the app's
  name dialog (new list/folder, rename).
* Calendar section (`views/calendar/planner.rs`, `timegrid.rs`, `editor.rs`): events live in
  `st.events: EventStore` (`events.rs`, saved as `calendar.json` with the same crash-safe
  pattern as tasks). Mutate through `insert`, `event_mut` (marks dirty), `move_to`, `resize`,
  `delete_occurrence`. A repeating event stores its `Recurrence` once; `Event::occurrences`
  projects only the visible range, so never expand a series made here into stored copies.
  The one exception is `.ics` import: a rule the native `Recurrence` can't represent exactly
  (nth weekday, month-end days, a non-Monday week start, or a zone whose daylight time differs
  from local time) is written out as separate events, bounded by `ics::MAX_EXPANDED`. Edits from a
  drag go through `planner::change_event`, which asks "this one or all" for a repeating event.
  `st.selected_event` opens the editor panel (the task detail panel's slot). Subscribed calendars
  (`Calendar::feed`) are read-only; `replace_feed_events` swaps in a fresh copy and keeps ids by UID.
* Drop targets that accept both `DragTask` and `calendar::DragEvent` must use
  `calendar::released::<T>()`: egui's `dnd_release_payload` throws away a payload of the wrong type.
* `ics.rs` parses untrusted input: keep its size, line, field and event caps, and never follow
  anything a file asks for (alarm actions, attachments). `feeds.rs` runs `curl` directly with
  `-q`, HTTPS-only protocols and size/time limits; subscription URLs are secrets, so the UI shows
  only `feeds::display_url`, never the full address.
* Notebook paper (`notes/paper.rs`) is display only. The rules are painted into a shape slot
  reserved before the text (`paper::reserve`), placed from the rows the text was laid out in, so
  they never touch the buffer, the layout job or the editor's layout cache. Writing mode rules each
  galley row (`paper::under_text`). The reading view collects the bottom of each block and wrapped
  row in `paper::Lines` and, while the paper is on, lays blocks out without vertical spacing so
  every line sits on a rule. Only the rules in view are made.
* `st.confirm = Some(Confirm{..})` with `ConfirmAction::{DeleteList, DeleteFolder, TrashNote(rel),
  EmptyTrash}` opens a confirmation dialog handled by app.rs.
* Plan view (`plan.rs` for the data, `views/plan.rs` for the view): `st.plan: Plan` maps days
  to task ids, saved as `Tasks/plan.json` (one line per day, crash-safe like `tasks.json`; an
  unreadable file is moved aside and never saved over). It only points at tasks: never copy a
  task into it or change a task to plan it. A task has at most one open entry; a repeating
  task's done days stay as records (`Entry::seen` is its completion count when planned, so the
  day shows done after the task rolls forward; `Entry::repeats` keeps a record one if the task
  stops repeating). A record and the task's next entry never share a day. Mutate through `plan`, `move_entry`, `unplan`,
  `unplan_task`, `reopen` and `carry_to`, which set `plan.dirty`; app.rs saves it with the tasks.
  `prune` runs at startup only when `tasks.json` was there and read, so a missing or failed
  load never empties the plan; at runtime, entries whose task is missing are skipped (undo can bring the task back).
  `Settings::view` is written as a view older versions know (Plan as List) and the real view
  goes in `task_view`; `sanitize_settings` puts it back. New views follow the same pattern.
