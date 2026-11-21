# Magnetite

Magnetite is a Rust desktop app for keeping class notes, assignments, and everyday to-dos together. The app is in development. Its window title and executable still use the original name, Tempo.

## Run locally

With Rust and Cargo installed, run this from the project folder:

```sh
cargo run --locked
```

To run the tests:

```sh
cargo test --locked
```

## Where your work is saved

By default, the app uses `~/Documents/Tempo`, or `~/Tempo` if the Documents folder does not exist. The data folder holds your tasks in `tasks.json` and your Markdown files under `notes/`.

To try the app with a separate set of notes and tasks, choose a data folder for that launch:

```sh
cargo run --locked -- --data-dir "$HOME/Magnetite-demo"
```
