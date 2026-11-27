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
- Switch to Notes and use the new-item menu to create a notebook for a class. Write in the Markdown editor, then switch to reading view to follow links and review the formatted note.
- Press Cmd+K (Ctrl+K on other platforms) to search. Inside the note editor this shortcut inserts a link. F1 shows the other shortcuts.
- Open Settings with Cmd+, (Ctrl+, on other platforms) to choose your startup list, adjust the note editor, or set timer and reminder behavior. A small undo arrow appears beside each changed preference to restore its default. The Advanced tab contains autosave, archiving, and the data folder.
- Keep Magnetite open for reminders and the focus timer. Desktop alerts depend on your system's notification settings.

## Data

By default Magnetite uses `~/Documents/Tempo`, or `~/Tempo` when the Documents folder does not exist. This is the original data location. Tasks live in `tasks.json`, settings in `settings.json`, archived tasks in `archive.jsonl`, and notebooks under `notes/`. Back up the entire folder to keep them together.

To try a separate workspace, pass a data folder for that launch:

```sh
cargo run --release --locked -- --data-dir "$HOME/Magnetite-demo"
```

You can also set `MAGNETITE_DIR` or select a folder in Settings for future launches.
