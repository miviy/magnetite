<p align="center">
  <img src="assets/icons/ink.png" width="96" height="96" alt="">
</p>

<h1 align="center">Magnetite</h1>

<p align="center">Tasks, calendar and notes in one fast, private desktop app.</p>

<p align="center">
  <a href="#download"><strong>Download</strong></a> ·
  <a href="docs/README.md">Docs</a> ·
  <a href="https://github.com/miviy/magnetite/releases">Releases</a> ·
  <a href="https://github.com/miviy/magnetite/issues">Report a bug</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/readme/calendar-dark.webp">
    <img src=".github/readme/calendar-light.webp" width="100%" alt="A week in the calendar, with classes, work shifts and task deadlines side by side">
  </picture>
</p>

Magnetite keeps your assignments, schedule and notes together. It runs on macOS, Windows and Linux, works offline and needs no account.

- **Private.** Your data stays in a folder on your computer. There is no tracking, and Magnetite goes online only to check for updates or refresh calendars you subscribe to.
- **Lightweight.** A native app written in Rust, with no browser inside. It sits idle until you do something.
- **Yours.** Notes are ordinary Markdown files that any editor can open.

## Download

| System | Download |
| --- | --- |
| **macOS** | [Apple silicon](https://github.com/miviy/magnetite/releases/latest/download/magnetite-macos-arm64.tar.gz) · [Intel](https://github.com/miviy/magnetite/releases/latest/download/magnetite-macos-x86_64.tar.gz) |
| **Windows** | [64-bit](https://github.com/miviy/magnetite/releases/latest/download/magnetite-windows-x86_64.exe) |
| **Linux** | [64-bit](https://github.com/miviy/magnetite/releases/latest/download/magnetite-linux-x86_64) |

Your system may warn you the first time you open it:

- **macOS:** move Magnetite to Applications and open it once. Then go to **System Settings > Privacy & Security** and choose **Open Anyway**.
- **Windows:** choose **More info**, then **Run anyway**.
- **Linux:** make the file executable with `chmod +x magnetite-linux-x86_64`, then run it.

The [install guide](docs/install.md) has more detail, including updates and backups.

## Tasks

Type `Essay fri 5pm !high #english` and Magnetite fills in the date, priority and tag. See your tasks as a list, board, priority matrix or calendar, and plan what to do each day.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/readme/tasks-dark.webp">
  <img src=".github/readme/tasks-light.webp" width="100%" alt="The next 7 days of tasks, grouped by day, with due times, lists and tags">
</picture>

## Notes

Write in a clean editor with tables, equations, code, pictures and drawings. Link notes to each other, and go back to an earlier version whenever you need to.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/readme/notes-dark.webp">
  <img src=".github/readme/notes-light.webp" width="100%" alt="A physics note with a highlight, a link to another note, equations and a table">
</picture>

## Calendar

Add a class once and it repeats all term. Task deadlines show beside your events, and you can subscribe to Google, Outlook, iCloud and Canvas calendars.

## And more

- A [command bar](docs/customizing.md#command-bar) that finds, creates and changes things, and does quick math
- Reminders and a focus timer
- [Themes, fonts, layout and shortcuts](docs/customizing.md) you can change
- [Vim mode](docs/writing.md#vim-mode) for notes
- Optional [AI assistant access](docs/ai-assistants.md), off until you turn it on

The [docs](docs/README.md) cover every feature.

## Build from source

With [Rust](https://rustup.rs) 1.94 installed:

```sh
git clone https://github.com/miviy/magnetite.git
cd magnetite
cargo run --release --locked
```

Linux needs a few [system packages](docs/install.md#build-from-source) first. The [developer notes](docs/DEV_NOTES.md) explain how the code works.

## Help and security

Found a bug or have an idea? [Open an issue](https://github.com/miviy/magnetite/issues). Please report security problems [privately](.github/SECURITY.md).

## License

[MIT](LICENSE). The bundled font and themes are listed in [Credits](docs/credits.md).
