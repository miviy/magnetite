# Magnetite

Magnetite is a local desktop app for class notes, assignments, and everyday tasks. Organize tasks into folders and lists, then switch between list, kanban, Eisenhower matrix, and calendar views. Notes live in notebooks and sections as ordinary Markdown files.

## Run

From the project folder with Rust 1.94 installed:

```sh
cargo run --release --locked
```

On macOS, run `./scripts/bundle-macos.sh` to build a standalone **Magnetite.app** in `target/`. To run the tests, use `cargo test --locked`.

## Try it

- Type `Essay fri 5pm !high #english every week` in the quick-add bar. Open the resulting task to adjust its schedule, add subtasks, or link a note. Monthly repeats advance from the previous due date. For example, January 31 becomes February 28 in a non-leap year, then March 28.
- Switch to Notes and use the new-item menu to create a notebook for a class. A new note opens with the cursor in the body. Start typing and its first line becomes the filename. Rename it to keep a fixed name. Use the toolbar or type Markdown for headings, lists, and links.
- Press Cmd+K (Ctrl+K on other platforms) to search. Inside the note editor this shortcut inserts a link. F1 shows the other shortcuts.
- To change a shortcut, open Settings > Shortcuts. Search for an action by name or by keys, click its shortcut and press the new keys, use + to add another, × to remove one, or the undo arrow to restore its default. The same keys can mean different things in different places, such as Cmd+K for search and for a link while typing in a note. Two actions that compete for the same keys in the same place are flagged, with a button to remove the keys from one of them. Menus, tooltips, the command palette and F1 help show your choices.
- Open Settings with Cmd+, (Ctrl+, on other platforms) to choose your startup list, adjust the note editor, or set timer and reminder behavior. A small undo arrow appears beside each changed preference to restore its default. Under General, turn Tool tips on or off and set the hover delay. Advanced contains autosave, archiving, and the data folder.
- The window controls sit in Magnetite's top bar instead of a separate title bar. Drag empty space in the bar to move the window. Double-click that space to maximize or restore the window on Windows and Linux. On macOS, double-clicking follows your system title bar preference. To get the standard title bar back, turn on Settings > General > Standard title bar and reopen Magnetite.
- Settings > Sidebar chooses which items each sidebar shows and in which order, and can turn the Tasks or Notes section off entirely. A turned-off section keeps all of its data; task reminders pause until Tasks is back on. Right-click a sidebar item to hide it. Settings > Notes > Toolbar tools chooses and orders the formatting tools; tools that don't fit the window move into the toolbar's + menu.
- Keep Magnetite open for reminders and the focus timer. Desktop alerts depend on your system's notification settings.

## Data

By default Magnetite uses `~/Documents/Tempo`, or `~/Tempo` when the Documents folder does not exist. This is the original data location. Tasks live in `tasks.json`, settings in `settings.json`, archived tasks in `archive.jsonl`, and notebooks under `notes/`. Back up the entire folder to keep them together.

To try a separate workspace, pass a data folder for that launch:

```sh
cargo run --release --locked -- --data-dir "$HOME/Magnetite-demo"
```

You can also set `MAGNETITE_DIR` or select a folder in Settings for future launches.
