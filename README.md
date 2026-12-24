# Magnetite

[![codecov](https://codecov.io/gh/miviy/magnetite/graph/badge.svg)](https://codecov.io/gh/miviy/magnetite)

Magnetite is a local desktop app for class notes, assignments, and everyday tasks. Organize tasks into folders and lists, then switch between list, kanban, Eisenhower matrix, calendar and planner views. Plan your week in the Calendar, where classes and appointments sit next to assignment deadlines. Notes live in notebooks and folders as ordinary files: Markdown notes side by side with plain text, LaTeX, and code or data files.

## Run

From the project folder with Rust 1.94 installed:

```sh
cargo run --release --locked
```

On macOS, run `./scripts/bundle-macos.sh` to build a standalone **Magnetite.app** in `target/`. To run the tests, use `cargo test --locked`.

## Updates

Settings > Updates shows your version and has **Check for updates**. When a newer release is out, **Install and restart** downloads it from this repository's GitHub Releases, checks its signature, saves your work and reopens Magnetite in the new version. If anything goes wrong, the version you have stays as it was. Magnetite never checks on its own unless you turn on **Check automatically**. Then it checks each time it opens, or once a day, week or month from the time of day you choose; a check missed while Magnetite was closed runs the next time it opens. A check sends nothing about you or your data. **Check for updates** is in the command palette too.

Magnetite can update itself when it can write to the folder it is installed in. On a Mac, keep Magnetite.app in Applications (or another folder of yours) and open it from there. Releases aren't signed with an Apple Developer ID, so the first time you open a downloaded copy, macOS asks you to confirm it (Control-click the app and choose Open, or allow it in System Settings > Privacy & Security). Updates installed from inside Magnetite don't ask again, but macOS may ask again for access to your Documents folder.

### Backups

Before an update, Magnetite asks once whether to back up. **Back up and install** saves everything, then copies your whole Magnetite folder and the version you have now into a new folder, such as `Magnetite 0.11.0 2026-12-22 18.30.05`, and checks each copy against its original. Only then does the update go in. If the backup can't be made, because the drive is full, say, nothing is installed. To stop being asked, turn off **Back up before updating** in Settings > Updates.

Backups go into **Magnetite Backups**, beside your Magnetite folder. Choose another place with **Backups folder**, such as an external drive; it can't be inside the Magnetite folder. Magnetite never deletes or changes a backup, so delete old ones yourself when you no longer need them.

To go back, use **Saved backups** on the same page:

- **Switch to 0.11.0…** puts that version of Magnetite back and restarts it. Your data stays as it is now.
- **Restore data…** copies the data in the backup into a new folder beside the one you use, such as `Magnetite from 2026-12-22`, and opens it. The folder you were using stays as it was.

If Magnetite doesn't open, `How to restore.txt` in each backup has the same steps by hand. Items in your Magnetite folder that are links to somewhere else are saved as links, without what they lead to; the backup says so. Backups aren't encrypted.

## Try it

- Type `Essay fri 5pm !high #english every week` in the quick-add bar. It reads everyday phrases such as `hw due tomorrow night at 8`, `quiz Mon, Nov 30, 11:59 PM` or `remind me to call the library friday`, colours the words it understood, and shows each detail below the box. Click a detail to keep its words in the title instead. The task's details open beside your tasks as you type, so you can set its priority, schedule, subtasks and more before or after pressing Enter. Turn this off with **Settings > Tasks > Show details for new tasks**. Monthly repeats advance from the previous due date. For example, January 31 becomes February 28 in a non-leap year, then March 28.
- Sort a list's tasks into folders, such as **Tests**, **Homework** and **Missing work** in the list for a class. Open the list and click the folder icon above the tasks, or right-click a task and choose **Move to folder**. Drag tasks between folders, press the + beside a folder to add a task to it, or type `@calc/tests` in the quick-add bar. A task doesn't need a folder, and deleting a folder keeps its tasks in the list. The folders also show under the list in the sidebar; turn off **Show folders in the sidebar** in Settings > Tasks, or in one list's settings, to see them only in the list.
- Use the icons above the task list to switch views, filter by text or change the sort order. Hover over a view to see its shortcut. In a narrow window, open the current view's menu to switch views. Press Escape in the filter field to return to the full list.
- Completed tasks collect in a **Completed** group at the bottom of each list. Click it to open or close it. To hide completed tasks altogether, turn off **Show completed tasks** in Settings > Tasks, or in one list's settings.
- Give a task coloured tags: type `#exam` while adding it, right-click it and tick them under **Tags**, or drag it onto a tag in the sidebar. A tag groups tasks from every list; click it in the sidebar to see them all. To narrow the current list, click the filter icon above the tasks and pick one or more tags, which can be combined with typed text. Right-click a tag in the sidebar, or click it in a task's details, to rename it on every task or change its colour. Renaming it to another tag's name joins the two. Deleting a tag never deletes its tasks.
- Click the **Plan** icon above the tasks (Cmd+5, Ctrl+5 on other platforms) to plan what you'll do each day. Choose **Day**, **Week** or **Month** at the right. Drag a task from **To plan** onto a day, or press its + to plan it for the selected day. In the field under a day, type a few letters to find a task and press Enter to plan it, or type a new one; ↓ picks another match or a new task. Planning never copies a task or changes its list or due date: the same task is on the day, and completing it anywhere completes it here. Drag planned tasks to reorder them, onto another day to move them, or back onto **To plan** to take them off. Tasks planned on an earlier day and not done show under today, with **Move all to today**. Right-click any task, in any view, for **Plan** > Today, Tomorrow or another day.
- Open Calendar (Cmd+Shift+D, Ctrl+Shift+D on other platforms) and press Enter. Type `Biology 9-10:15am every mon wed until dec 16` to add a class that repeats until the end of term. In the Day and Week views, drag across empty time to create an event, drag a block to move it, or drag its bottom edge to change when it ends. Tasks with a due date show as check circles: drag one to give it a new deadline, or into the all-day row to remove its time. Events are colored blocks; tasks are check circles.
- Bring in other calendars from the Calendar sidebar. **Import .ics file** adds a file's events; importing it again updates them instead of doubling up. **Subscribe by link** shows a calendar that lives elsewhere and keeps it up to date. That can be Google Calendar's "Secret address in iCal format", an Outlook or iCloud published calendar, or a Canvas calendar feed. **Export** writes an `.ics` file that Google Calendar, Outlook and Apple Calendar can import, optionally with your task deadlines. Subscribed calendars are read-only in Magnetite; right-click an event to copy it into one of your own calendars.
- Switch to Notes and use the new-item menu to create a notebook for a class. Notebooks and folders go inside each other as you like: a **School** folder can hold a notebook per class, each with a folder per unit, and a notebook can hold other notebooks. Notes can also sit at the top, outside any notebook (click the empty space below the list first, or choose **New note at the top level**). Right-click a notebook or folder for **New notebook here**, **New folder here** and **Turn into a folder** or **a notebook**. On disk both are ordinary folders, so turning one into the other never moves a file.
- **Home**, at the top of the Notes sidebar, shows your pinned notes, every note with the last edited first, and your starred notes and notebooks. Clicking the **Notes** tab while a note is open goes there too, and so does the house icon above a note. Click a notebook or folder there, or in the path above a note, to see the same page for just what is in it. Right-click a note to pin, star or move it. Settings > Layout can hide the sidebar's Home row, and Settings > Shortcuts can give **Notes home** keys.
- A new note opens with the cursor in the body. Start typing and its first line becomes the filename. Rename it to keep a fixed name. To write on ruled lines, turn on Settings > Notes > Notebook paper. The lines follow the text in both writing and reading view, and they change only how notes look, never the files.
- Zoom the open note with the percentage under it, as you would in a word processor: − and + go 10% at a time, and the number opens a menu where you can also type any size from 50% to 300%. Cmd+=, Cmd+- and Cmd+0 (Ctrl on other platforms), pinching on a trackpad and scrolling with Cmd or Ctrl held do the same, and what is under the pointer stays there. Only the note grows: its text, pictures, column and margins, never its file. While no note is open, the same keys zoom the whole window, as **Zoom** in Settings > Appearance does. Settings > Notes sets the zoom for all notes, and can turn pinching and scrolling or the control under the note off.
- Choose how much space a note leaves around its text with **Margins** in Settings > Notes: Narrow, Normal, Wide or your own numbers for the left, right and top, typed in points, inches, centimetres or millimetres. The margins lie inside the page, so wider ones make the lines shorter, and they shrink in a small window. **Text column width** still sets how wide the page gets. Printed pages have their own **Paper margins** further down the same page.
- Use **Undo** and **Redo** at the left of the Notes toolbar to step through edits in any document. They share the history used by Cmd+Z and Cmd+Shift+Z (Ctrl+Z and Ctrl+Shift+Z on other platforms). Opening another document or switching between formatted Markdown and source starts a fresh history.
- Markdown notes look formatted while you write, much like a word processor. Use the toolbar and shortcuts, or type `# `, `- `, `1. ` or `[ ] ` at the start of a line for a heading, list or checklist (undo turns it back into the characters you typed). Click a table cell to type in it. Tab moves to the next cell and adds a row after the last one; right-click a cell to add or remove rows and columns. Drag, Shift+click or hold Shift with the arrow keys to select over any number of lines, lists, checklists and tables; copying, deleting, typing and formatting then act on all of it (headings and lists leave tables and code as they are), and one undo brings it back. Cmd+A (Ctrl+A) selects the whole note, or the line you're in first with **Select the line first** on in Settings > Notes. Cmd+click (Ctrl+click on other platforms) opens a link. PNG and JPEG pictures kept in the notes folder show in place. Pictures from the web are never downloaded. The file stays ordinary Markdown. To work with the Markdown symbols instead, choose **Edit Markdown source** in a note's "…" menu or set Settings > Notes > Editing to Markdown source. Plain text (unless **Markdown in plain text** is on), LaTeX and code documents always show their source.
- The strip under a note counts its words and characters as you type. Select some text to see how much of the note it is, such as `12 of 340 words`. Click the counter to see every count and tick the ones to keep in the strip: words, characters, characters without spaces, paragraphs, lines and reading time. Only what a reader sees counts, so Markdown symbols, link addresses, and LaTeX commands and formulas are left out. Settings > Notes > Word count puts the counts in your order, counts formatting symbols too, sets your reading speed, stops counting selected text or hides the counter.
- Link notes by typing `[[`. A list of notes appears as you type. Notes that already link to this one, notes nearby and recently edited notes come first. Type `#` after a name to pick one of its headings. Choose with the arrow keys and Enter, or click. Notes that share a name show their folder, and the link includes the folder only when it has to. When nothing matches, the last row creates the note. The link is plain text in the Markdown file, such as `[[Vectors#Dot product]]`, so other editors can read it.
- The side panel lists the notes that link to the open note, with the line each link sits on. Click one to jump to that link. In a narrow window the same list opens from the footer. When you rename or move a note, or its first line gives it a new name, Magnetite rewrites the links to it in every note. A link that leads nowhere shows in red; click it to create the note. If a link can't be rewritten, for example because the file isn't plain text, a red warning names the note and offers to try again. Settings > Notes > Links turns the suggestions, the link updates and the linked-notes list on or off.
- Click **Graph** in the Notes sidebar (Cmd+Shift+G, Ctrl+Shift+G on other platforms), or the graph button beside a note's "…" menu, to see the open note and the notes it links to or is linked from, drawn as dots joined by lines. Click a name to open that note. Back and Forward (Cmd+[ and Cmd+], Alt+Left and Alt+Right on other platforms, or a mouse's side buttons) move between the notes and graphs you have visited, so you can open a note, go back to the graph and follow another link. **Notebook** (one notebook or folder, with everything in it) and **All notes** show everything at once; the most linked notes keep their names when you zoom out, and the rest appear as you zoom in. Type in **Find a note** to mark the notes whose name matches (Enter goes to the next one, Cmd+Enter, Ctrl+Enter on other platforms, opens it). Choose how many links away the nearby view reaches, and use **Show** to leave out notes without links or documents that aren't Markdown. A mouse wheel or pinch zooms, a trackpad scroll or a drag on the background moves around, and a note can be dragged aside. Right-click a note to show the notes around it or find it in the sidebar.
- Keep other text documents in a notebook too. Use **New document** in the + menu (or a folder's right-click menu) to create plain text, a LaTeX document, or a code or data file such as Python, JSON or CSV. Existing `.txt`, `.tex` and code files in the notes folder show up on their own, with their extension after the name. Each format has its own toolbar: plain text offers case, sorting, indenting and the date and time, LaTeX writes `\textbf{}`, sections and `itemize` lists and shows them styled as you type, with a reading view (Cmd+Shift+P) that sets the document like a page (math as readable symbols such as α ≤ 1/2, not typeset), and code comments lines in its own syntax (Cmd+/). Text is saved exactly as typed, Windows line endings included, so `# not a heading` or `- [ ] milk` in a `.txt` file stays literal. Click the extension beside a document's name to change its format; only the extension changes. Files over 2 MB, and files that aren't text, open in another app from their menu.
- Right-click a note, or open its "…" menu, for **Pin to top** and **Star**. A pinned note stays at the top of the folder it is in. A starred note is also listed under **Starred** at the top of the Notes sidebar, whichever folder it is in; drag starred notes there into the order you like, or drag a note in to star it. A note can be both, and keeps its pin and star when you rename, move, archive or restore it. The command search has both for the open note, Settings > Shortcuts can give them keys, and Settings > Layout can move or hide the Starred section.
- Right-click a note for **Note settings…** (also in its "…" menu), or a list for **List settings…**, to change how that one is shown and leave the rest alone. A note can have its own editing mode, font size, text width, margins, zoom, notebook paper, outline and spell checking; a list its own view, sorting, completed tasks and row height, and whether its folders show in the sidebar. What you don't change follows Settings, and the arrow beside a changed one goes back to that. A note's choices are kept in `Settings/note-marks.json`, never in its file, and follow it when it is renamed, moved, archived or restored.
- Drag anything in a sidebar to put it where you want it: a list above or below another, a list onto a folder to put it inside (or onto **Lists** for the top level), folders, the smart lists and tags, your calendars, and notebooks, folders and notes. A line shows where it will land, and an outline means it goes inside a folder; Esc cancels. Right-click a list, folder, tag, calendar or note for **Move up** and **Move down** instead. Reordering notes never changes their files: the order is kept in `Settings/note-order.json`, and a note dropped into another folder moves there as **Move to** does. Moving a file to another folder asks first, since relative links to pictures and other files may break: **Copy images and move** puts copies of a Markdown note's linked pictures beside it and keeps the originals, and **Move anyway** takes the note with its own image folder. While the notes filter is on, a drop only moves a note into a folder, since the notes between are hidden.
- Settings > Notes > Documents chooses the format of new notes (Markdown by default) and can turn on **Markdown in plain text** to edit `.txt` files with the Markdown tools and reading view. Toolbar tools are chosen separately for Markdown, plain text, LaTeX and code.
- Press Cmd+K (Ctrl+K on other platforms) to search. Inside the note editor this shortcut inserts a link. F1 opens Settings > Shortcuts, which lists every shortcut.
- To change a shortcut, open Settings > Shortcuts. Search for an action by name or by keys, click its shortcut and press the new keys, use + to add another, × to remove one, or the undo arrow to restore its default. The same keys can mean different things in different places, such as Cmd+K for search and for a link while typing in a note. Two actions that compete for the same keys in the same place are flagged, with a button to remove the keys from one of them. Menus, tooltips and the command palette show your choices. Keys that can't be changed, such as Esc and the calendar's arrow keys, are listed at the end of the page.
- Open Settings with Cmd+, (Ctrl+, on other platforms). The dialog stays centered over your workspace. Press Esc, click outside it or use the close button to return. Turn on **Reduce motion** in General to skip the transition. Its pages are grouped as Personalize (General, Appearance, Fonts, Layout), Apps (Tasks, Calendar, Notes, Focus timer) and System (Notifications, Shortcuts, AI assistants, Data & storage, Archive, Updates). Type in **Search settings** to find a setting by its name or what it does, and press Enter to jump to it. Each setting has a short explanation under its name, and every choice is a menu on the right. A small undo arrow appears beside a changed setting to restore its default; the sidebar and toolbar lists have a Restore button of their own instead. Most pages end with **Restore defaults…**, which restores that page alone. Shortcuts and AI assistants have their own restore buttons, and Data & storage has none because its settings move your data. Settings that can slow Magnetite down say so while they are set that way. Data & storage shows the Magnetite folder, where you can move it or run the welcome again.
- Open **Settings > Archive** and choose **Active** to archive tasks, lists, events, calendars or notes. Choose **Archived** to restore them. Search by name or path, filter by type and creation date, or tick individual rows. The bulk button acts on the checked rows, then on matching items if nothing is checked. Clear the filters and selection for **Archive all** or **Restore all**. Review the confirmation before continuing.
- The date range includes both ends. Unknown creation dates, including those of older events and calendars, are excluded from date filters. Notes use the file creation day where available. A repeating event moves as a series. Subscriptions move as whole calendars and resume refreshing when restored.
- Archiving a list or calendar includes its remaining contents. With **Archive all**, individual tasks and editable events move first so you can also restore them separately. Magnetite supplies an empty Inbox and local calendar when needed. It removes these temporary items on restore if they are still empty and unchanged.
- **Show folder** opens the local Archive. The old completed-task file moves from `Tasks/archive.jsonl` to `Archive/Tasks/archive.jsonl`. Notes keep their extensions, bytes, version folders and dedicated image folders. Other notes that use images from a moved image folder cannot display them until you restore its note. Shared attachments stay where they are. If a destination file already exists, both files stay in place. Rename the conflicting file, then refresh and retry. **Restore** keeps a task's completion status. **Reopen** makes it a task to do again.
- Settings > General chooses which section opens at launch (or where you left off), the week's first day, a 12- or 24-hour clock, how long messages stay, and Reduce motion. Its Scrolling group sets the speed of a mouse wheel and of a trackpad separately, and whether a wheel glides or jumps. Settings > Tasks chooses what each task shows under its title (due date, repeat, reminder, subtasks, notes, estimate, focus sessions, list and tags), how the board groups its columns, and when completed tasks are archived. It also sets the due time a task starts with when you give it one in its details: some time from now (an hour, unless you change it) or the same time every day, such as 5pm.
- Settings > Fonts chooses the typefaces. Use one font for all text, or pick separate fonts for the interface, note text and headings; code has its own. The choices are System, Sans serif, Serif, Book serif, Wide sans and Monospace, each a typeface your computer already has (SF Pro, Georgia and Menlo on a Mac, for example), plus Built-in, the font compiled into Magnetite. Each menu shows which typeface you'll get. **Add font file…** uses a `.ttf`, `.otf` or `.ttc` file of your own, read where it is; a bold file beside it (`Name-Bold.ttf`) gives it a bold face. Magnetite checks a file before using it, by drawing every character once in a separate process, and asks you to check it again if the file changes. A preview shows the choices at your note text size.
- In Settings > Appearance, open **Light theme** or **Dark theme** to preview palettes and pick one for each mode. The choices include Magnetite Light and Dark, Catppuccin (Latte, Frappé, Macchiato and Mocha), Nord, Dracula, Gruvbox, Solarized, Rosé Pine and Tokyo Night. Mode chooses light, dark or whatever your computer uses. Each theme comes with its own accent colours, and any other colour works too. **Advanced colours** changes every colour of the theme shown (background, sidebar, cards, fields, lines, text and the colours for success, warnings and danger); **Share colours** copies them as text that another copy of Magnetite can paste. Changes are kept per theme, and **Reset colours** puts a theme back as it comes. Density and Corners set how roomy and how round everything is.
- Settings > Appearance > **Typing cursor** changes the cursor that shows where you type: a line, a block over the letter as in a terminal, or an underline, in the accent colour, the text colour or one you pick. Set how thick and how tall it is, and whether and how fast it blinks. A preview shows the result, and the letter under a block stays readable in every theme. The colour, thickness and blinking apply wherever you type; the style and height apply in notes. A blinking cursor stays on once you stop typing for 10 seconds, so an idle window uses no power for it.
- The window controls sit in Magnetite's top bar instead of a separate title bar. Drag empty space in the bar to move the window. Double-click that space to maximize or restore the window on Windows and Linux. On macOS, double-clicking follows your system title bar preference. To get the standard title bar back, turn on Settings > Appearance > Standard title bar and reopen Magnetite.
- Settings > Layout chooses what the window shows: it can turn the Tasks, Calendar or Notes section off entirely, hide the search field or the save status from the top bar, turn the focus timer off (which also removes it from task menus and the command palette, and stops a running session), and choose which items each sidebar shows and in which order. A turned-off section keeps all of its data; task reminders pause until Tasks is back on. Right-click a sidebar item to hide it. Settings > Notes > Toolbar tools chooses and orders the formatting tools; tools that don't fit the window move into the toolbar's + menu.
- Open **Trash** in the Notes sidebar (or search for it with the command palette) to see when each note or folder was deleted and where **Restore** will put it. The trash icon beside an item deletes just that one for good, and **Empty trash** deletes everything; both ask first. A permanently deleted note takes its earlier versions and its own image folder with it. Items stay until you delete them. To have old ones deleted for you, enter a number of days in **Settings > Notes > Trash** (0 is **Never**, the default). It counts for items already in the trash too. Magnetite looks at most once an hour while it is open, and an item goes only when two looks at least an hour apart both find it past the limit, so a wrong clock or a mistyped number can be put right first. An item without a clear deletion date is never deleted automatically.
- Drop an image file onto a Markdown note while you write and it goes in at the cursor, on its own line, shown in place. **Insert image…** in the note's "…" menu does the same. By default Magnetite keeps a copy in a folder beside the note (`Week 1.assets/` for `Week 1.md`); a plain text note edited as Markdown, which has no such folder, keeps its pictures in the shared folder. Settings > Notes > Images can keep copies in one shared folder instead, or link each file where it is. A different picture with a name already taken is saved as `photo 2.png`; the same picture dropped twice is stored once. Links are ordinary Markdown, such as `![photo](<Week 1.assets/photo.png>)`, so the note opens in other editors, and they follow the note when you rename, move, trash or restore it. Right-click a picture to resize it, open it, show it in its folder or remove it from the note (the file is kept). If a linked file goes missing, the picture's card offers **Find it**, which looks in your notes and, if it isn't there, in Downloads, Desktop, Pictures and Documents, and **Choose file…**. The same settings choose how pictures show (in place, as links that preview on hover, or as plain links) and how wide and tall they may be.
- Misspelled words get a wavy red underline as you write notes, tasks and events. Right-click one for suggestions, **Add to dictionary** or **Ignore**. Magnetite uses your computer's own spell checker and dictionaries, so it checks in the languages you already set up there, and words never leave your computer. On Linux, install Enchant (`libenchant-2`) and a Hunspell dictionary for your language. Turn it off in Settings > General > Check spelling.
- Every task with a due date reminds you: 10 minutes before its due time, or at 9am on the day if it has no time. **Settings > Notifications > Task reminders** changes how early each kind comes, or turns it off. A task made too late for its early reminder reminds you when it's due, never the moment you add it. Under **Reminder** in a task's details, give that task its own time or choose **Quick > No reminder**. Events have their own alerts: set the usual one in Settings > Calendar.
- Keep Magnetite open for reminders and the focus timer; minimized is fine. Reminders you missed while it was closed show when you open it. Desktop alerts depend on your system's notification settings. Settings > Focus timer sets the session and break lengths and what the running timer shows; turning the timer off there hides it everywhere. Settings > Notes > Daily notes names the notebook for daily notes (one inside another is written like `School/Daily`) and whether a new one lists the tasks due that day.
- Print the open note with the printer button above it, **Print…** in its "…" menu, or Cmd+P (Ctrl+P on other platforms; with no note open these keys search). On a Mac the system print panel opens over the window, with a preview, your printers and the PDF menu for saving a PDF. On Windows and Linux the note opens in your default browser, which shows its print dialog; choose a printer there or save as PDF. Markdown and LaTeX print formatted, the way the reading view shows them. Pictures in a Markdown note print with it; a LaTeX figure prints as its file name. Plain text and code print exactly as written. Highlights and code shading print too. Checklists print with empty and ticked boxes. Settings > Notes > Paper margins sets the blank edges of the page. The zoom and margins on screen don't change what prints.
- To create a file outside Magnetite, choose **New file…** on Notes home or **+ → New document → New file anywhere…**. Pick a folder and name, such as `Draft.md` on your Desktop. The suggested extension follows your default note format. Change it to choose another format. The file opens ready to type and saves in place. Magnetite never replaces an existing file with a new one.
- Open a document from anywhere on your computer with **Open file…** in the "…" menu on the Notes home page or in the + menu (Cmd+O, Ctrl+O on other platforms), or drop it onto the window. It opens in the same editor, with its folder shown above the text, and is saved right where it is, with its name, format and permissions unchanged (on Windows, see [Data](#data) for access lists). Relative links in it open the documents they point to the same way. If another app changes the file while you have unsaved edits, Magnetite stops saving and asks whether to keep your version, use theirs, or keep both (yours becomes a new note). Read-only files and files that aren't UTF-8 open for reading only; **Copy into notes** in the "…" menu makes an editable note from one. Documents you opened recently are listed under **From other folders** on the Notes home page.
- Open a note's earlier versions with **Version history** in its "…" menu (Cmd+Alt+Shift+H, Ctrl+Alt+Shift+H on other platforms). Pick a version to see what it changed, then restore it. The text a restore replaces becomes a version too, so a restore can be undone the same way. The details panels of tasks and events have a **History** button that lists what each earlier version would change back, such as a due date or a room. **Preview** shows the old details and **Restore** brings them back; that can be undone from the history too.

## Connect an AI assistant

Magnetite includes a local [MCP](https://modelcontextprotocol.io) server for tasks, events and notes. Your assistant starts it when needed. What it reads can go to the assistant's service like anything else you share in a chat.

1. Keep Magnetite where you plan to run it. On macOS, move Magnetite.app to Applications and open it there before copying the setup.
2. Open the folder you want to share. In **Settings → AI assistants**, check the folder, turn on **Allow assistants** and review the permissions. All clients connected to this folder share them.
3. Use the **Copy** buttons on that page for your system. Choose one setup method per client. The program and data folder must both be accessible where the client runs, including in WSL or a remote session.
4. After restarting the client, ask it to list a task or note you recognize. If it tried connecting while access was off, restart the connection.

The command is the full path to the Magnetite executable. The three separate arguments are `mcp`, `--data-dir` and the full folder path. Keep each path together even if it contains spaces. Without `--data-dir`, the assistant's environment (`MAGNETITE_DIR` or `TEMPO_DIR`) or saved folder can select a different collection. Replace both example paths below or use the generated setup.

### Claude Desktop

Open **Settings → Developer → Edit Config**. Use the entire example only for an empty file. If the file has preferences, merge the `mcpServers` field into the existing object. If it already lists servers, add or update only `magnetite` inside `mcpServers`. Save, fully quit Claude and reopen it.

```json
{
  "mcpServers": {
    "magnetite": {
      "command": "/full/path/to/magnetite",
      "args": ["mcp", "--data-dir", "/full/path/to/data-folder"]
    }
  }
}
```

To remove, delete just the `magnetite` entry, check the commas, save and restart. The [default file](https://modelcontextprotocol.io/docs/develop/connect-local-servers) is `~/Library/Application Support/Claude/claude_desktop_config.json` on macOS, `%APPDATA%\Claude\claude_desktop_config.json` on Windows and `~/.config/Claude/claude_desktop_config.json` on Linux.

### Claude Code

Run the generated command in a terminal (PowerShell on Windows). The default setup applies to all your projects.

```sh
claude mcp add --scope user magnetite -- '/full/path/to/magnetite' mcp --data-dir '/full/path/to/data-folder'
claude mcp get magnetite
```

Check `/mcp` in Claude Code. To remove or replace the user entry, run `claude mcp remove --scope user magnetite` before adding it again. For just the current project, use `--scope local` for both commands.

### ChatGPT desktop and Codex

In **ChatGPT desktop → Settings → MCP servers → Add server**, name the server `magnetite`, choose **STDIO** and enter the program and arguments shown in Magnetite. Save and select **Restart**. ChatGPT on the web cannot launch this local program.

Alternatively, edit the [shared configuration](https://developers.openai.com/codex/mcp/). The default is `~/.codex/config.toml` on macOS and Linux or `%USERPROFILE%\.codex\config.toml` on Windows. If the client sets `CODEX_HOME`, use `config.toml` there. Check for project overrides in trusted projects. Add this section once or update the existing one, then restart the client.

```toml
[mcp_servers.magnetite]
command = "/full/path/to/magnetite"
args = ["mcp", "--data-dir", "/full/path/to/data-folder"]
```

Check with `codex mcp get magnetite`. To pause, set `enabled = false` within the section. To disconnect, remove the server in the app, run `codex mcp remove magnetite` for the user entry, or delete its entire TOML section including optional settings. Keep neighboring sections intact. Restart affected clients.

### Changing folders or turning off access

After updating Magnetite, reopen each shared folder in the updated app and restart the assistant's MCP connection. Older app and server versions can apply different permission and deletion rules. If Magnetite reports a version mismatch, make sure the client points to the updated executable.

**Allow assistants** starts off, including when you start fresh in a new folder. Turning it off stops the listener for this folder, blocks new MCP sessions and refuses data requests in existing sessions. If you switch or copy folders, an existing client entry can still reach the old folder. Turn off access there before switching if you want to stop sharing it. After moving the program or changing folders, update the entry using the new setup. Removing an entry leaves your data intact.

### What assistants can do

The assistant gets four tools, kept small so they take little of its attention: **agenda** (overdue tasks, each day's events and due tasks, tasks in progress), **tasks**, **notes** and **calendar**. Dates can be written as `2026-12-12 17:00` or in words like `fri 5pm`, the same as the quick-add bar. Besides reading and writing notes, an assistant can rename or move a note or folder (into new folders if needed), move it to the trash, add a link to another note, and list what a note links to and what links to it. When a note moves, the links to it in other notes are updated the same way as when you move it yourself.

Magnetite asks the assistant to look at your agenda before it answers anything about your plans, schedule or free time, and to search your notes before answering about what you wrote. It also offers two prompts that put your agenda into the chat up front, with a question if you add one: **Today** and **This week**. In Claude Code they are `/mcp__magnetite__today` and `/mcp__magnetite__week`; other apps that support MCP prompts list them in their own menus.

While Magnetite is open, the assistant's changes go through the window: they show up at once and are saved right away, a note at the bottom says what changed, and a task or a whole event the assistant deleted can be brought back with its **Undo**. Deleting one occurrence of a repeating event has no Undo. Unsaved typing in the open note is saved first, so nothing you wrote is overwritten. While Magnetite is closed, the server works on the files directly, one change at a time. Either way, edited notes, tasks and events keep their earlier versions in their history.

**What an assistant may do** is up to you, in Settings > AI assistants. Each kind of data has its own switches: see, add, change and delete tasks; see, add, change and delete events; read, create and append to, replace or edit (and link), rename and move, and delete notes. An assistant can only add, change or delete where it may also see, since its answers show what is there. The recommended settings let an assistant see and add everything and change what Magnetite keeps earlier versions of (tasks and notes); deleting anything, changing events, and renaming or moving notes (which rewrites links in other notes) are off until you turn them on. A refused call changes nothing. When the window is open it shows which permission blocked the call. These switches cover Magnetite's own tools; an assistant that can also run commands or edit files on your computer isn't limited by them.

For repeating events, supply `date` to change or delete one occurrence. An update without a date changes the series. Deleting the whole series requires `series=true`. For notes, use the full filename or a trailing slash for a folder if their names overlap. Text edits need a unique `find` and an explicit `replace` (empty to remove the match). Large agendas and long notes include instructions for reading the next page. Agenda continuations use the supplied `days`, `offset` and `view`. If the schedule changes, start again from the first page.

## Releases

Pushing a version tag builds Magnetite for macOS (Apple silicon and Intel), Windows and Linux, signs each file and publishes a GitHub release (`.github/workflows/release.yml`). Copies of Magnetite find it from Settings > Updates.

To release a version, change `version` in `Cargo.toml`, run `cargo check` so `Cargo.lock` records the new version too (the release builds use `--locked` and stop on a stale lock file), and commit both files to `main`. Then tag that commit and push the tag:

```sh
git tag v0.2.0 && git push origin v0.2.0
```

The workflow stops if the tag doesn't match `Cargo.toml`.

Releases are signed with [minisign](https://jedisct1.github.io/minisign/). The release key is already set up: its public half is `packaging/update-key.pub`, and its secret half is the `MINISIGN_SECRET_KEY` repository secret. Copies of Magnetite built before the key existed can't check updates, so install the first signed release by hand; later ones update from Settings > Updates.

To set up a new key (only if the secret key is lost or leaked): copies that have the old public key reject releases signed with the new one, so the first release with the new key has to be installed by hand, and people need to be told to do that. Until they do, a leaked old key can still sign updates that their copies would install.

1. Install minisign (`brew install minisign` on a Mac) and make an Ed25519 key without a password, outside the repository:

   ```sh
   minisign -G -E -W -p magnetite-update.pub -s ~/.minisign/magnetite-update.key
   ```

   `-E` asks minisign 2 for an Ed25519 key instead of its default post-quantum one. Older versions make Ed25519 keys anyway and don't know `-E`: if minisign rejects it, run the command without it.
2. Copy `magnetite-update.pub` over `packaging/update-key.pub` and commit it. The public key is built into the app.
3. On GitHub, open the repository's Settings > Secrets and variables > Actions, choose **New repository secret**, name it `MINISIGN_SECRET_KEY`, and paste the whole content of `~/.minisign/magnetite-update.key`.
4. Keep a copy of the secret key somewhere safe, such as a password manager. Never commit it. Anyone with this key can publish updates that copies of Magnetite will install. Without it, no copy that has this public key can be updated again.

The workflow checks each signature against `packaging/update-key.pub` before it publishes, so a wrong key fails the release instead of shipping updates nobody can install.

## Data

Everything Magnetite keeps is in one folder, called **Magnetite** unless you name it something else. The first time Magnetite opens, a short welcome asks where to put that folder (Documents, unless you choose another place) and what to call it, lets you pick the theme, accent color, text size, fonts and sidebar sections while you watch them change, and shows how the app works. Settings > Data & storage has **Run the welcome again…** to go through it later; Cancel there puts everything back.

Inside the folder, each kind of data has its own folder. **New note** always saves into `Notes database`. Files created or opened in other folders stay there, so back those folders up separately.

```text
Magnetite/
  .magnetite-folder           marks this folder as Magnetite's, with its layout version
  Notes database/             your notebooks, folders and notes
    Shopping.md               a note outside notebooks
    Attachments/              shared image folder, when chosen in Settings
    CS 101/
      Syllabus.md
      Syllabus.assets/        images dropped into Syllabus.md
        photo.png
      Reading list.txt
      .history/               hidden: earlier versions of the notes in this folder
        Syllabus/
          2026-12-01 09-14-02.md
          2026-12-01 10-30-07 restored from 2026-12-01 09-14-02.md
        .txt/                 versions of documents other than Markdown notes
          Reading list/
            2026-12-02 08-00-41.txt
    .trash/
  Tasks/
    tasks.json
    plan.json                 which tasks are planned on which day (the Plan view)
    task-history.jsonl        earlier versions of tasks, one per line
  Archive/
    Tasks/archive.jsonl       manually and automatically archived tasks
    Lists/archive.jsonl       task lists and their contents
    Calendars/archive.jsonl   calendars and their contents
    Events/archive.jsonl      individual events and series
    Notes/                    original documents in their notebook folders
  Calendar/
    calendar.json
    event-history.jsonl       earlier versions of events, one per line
  Settings/
    settings.json
    recent-files.json         documents recently opened from other folders (paths only)
    note-order.json           the order you dragged notes and folders into (names only)
    note-marks.json           which notes you pinned and starred (paths only)
  Exports/                    calendar and task exports
  .magnetite-mcp              while Magnetite is open: how its MCP server reaches the window
```

**To back up or transfer a workspace**, first choose **Settings > General > Open on launch > Where I left off** in the original workspace if you want to resume the open note, task list, selected task or event and calendar day. Stop Magnetite MCP servers and pause any editors or sync tools that can change the folder. Assistants can still write when the window is closed. Quit Magnetite and keep all writers stopped until you finish copying the entire folder, including hidden files and folders.

Choose the copy in the welcome or in **Settings > Data & storage > Move or change folder…**. The copy includes notes, stored attachments, tasks, plans, calendars, preferences, versions, trash and archives. Other launch choices still open the section you picked.

Notes keep their own format and line endings. Settings, tasks and calendar data are readable JSON, and each task history or archive record is one line of JSON. Images keep their original bytes. Keep backups private, especially if calendars contain subscription links. Files you explicitly linked in place, outside documents, custom font files and system dictionaries depend on the other computer having them too. If an older workspace links its entire Notes database to another folder, back up that folder separately. Magnetite allows edits there but skips automatic recovery through the link.

**Autosave** writes changes to notes, tasks, events and the plan one second after you make them. Notes wait for a pause in typing, though never longer than 30 seconds (or your interval, if that is longer). Settings > Data & storage has the **Autosave interval**, from 0.2 to 60 seconds, and under **Saved files** the file each kind of data is saved in, when it was last saved and a button that opens its folder. Magnetite also saves when you switch to another app and when you quit.

**After an interruption**, open the folder normally. Each save writes a complete new file beside the original, flushes it to the drive and then gives it the original's name in one step. After a crash or power cut the file is therefore either the earlier version or the new one, never missing or half written. If a save was interrupted before that last step, Magnetite finishes it the next time it opens and says so. If the new version is incomplete, or the file has changed since, Magnetite leaves the file alone and puts what was being saved beside it as `Draft (recovered).md`. If another program edits a note at the same moment, its version is kept as `Draft (external edit).md`; on Windows and on drives that can't swap two files, such as exFAT and network shares, there is a brief moment in which such an edit can still be replaced.

While a file is being saved you may see a hidden `.pending` file beside it and a small `.magnetite-save.json` in `Notes database`, `Tasks`, `Calendar` or `Settings`. Magnetite removes them when the save ends, or the next time it opens. If the drive was full or lost power at the wrong moment, a `.pending` file can stay behind without a message. If your latest edit is missing after a crash, look for one and open it in a text editor.

A save protects one file at a time. Text still waiting for autosave may be missing after a crash, and all of this depends on the drive honoring flushes. Keep a separate backup for disk failure or accidental deletion. Versions of Magnetite without event history leave `event-history.jsonl` alone, but calendar edits made in them keep no versions.

To move the folder or give it another name, use **Move or change folder…** in Settings > Data & storage and choose what happens to what is in it now:

- **Move** copies everything to the new place, checks every file against the original, opens the copy, and only then deletes the old folder. A file that changed while it was moving keeps the old folder in place, so nothing is lost. On the same drive this is a quick rename.
- **Copy** does the same and leaves the old folder as it was.
- **Start empty** begins a new, empty folder and leaves the old one where it is.

Choosing a folder that is already a Magnetite folder, such as one synced from another computer, switches to it. Magnetite switches folders without restarting. If an AI assistant is set up, copy its setup again from Settings > AI assistants afterwards, since the setup names the folder.

Where the folder is gets saved outside it, in `data-folder.txt` in Magnetite's own settings folder (`~/Library/Application Support/Magnetite` on macOS, `%APPDATA%\Magnetite` on Windows, `~/.config/magnetite` on Linux). If the folder isn't there when Magnetite starts, for example on a drive that isn't connected, Magnetite says so, with **Try again**, **Find it…** for a folder you moved, and **Use another folder…**; it never makes a new, empty one in its place. Magnetite won't keep its folder in a temporary folder or inside an app.

Magnetite 0.2 and earlier kept its files at the top of `~/Documents/Tempo`. The welcome finds that folder, and the one chosen in that version's Settings, and offers to move or copy it into the new layout. Only Magnetite's own files are moved: anything else in that folder stays where it is.

A document opened from another folder stays where it is. Magnetite writes only that file: it saves through a temporary file beside it and renames it over the original, keeping its permissions and, on macOS and Linux, its extended attributes and access list. On Linux, an access list the folder would give a new file isn't added to it. On Windows it keeps the read-only setting, but not yet an access list the file had of its own: the saved file gets its folder's. It writes into the file itself instead for a hard-linked file, a file owned by another account, a folder that doesn't allow new files, or attributes it can't copy; if such a write stops part way (a full disk, for example), it puts back what the file held, and says so if even that fails; the next save then finishes it, unless the file changed in the meantime: then Magnetite asks which version to keep, since the file may hold part of your text. If the file, or a folder on its way, is replaced with a link to somewhere else while it is open, Magnetite stops reading and saving it, and offers to copy your text into a note. It never creates a folder, so a document on a drive that was disconnected isn't recreated somewhere else, and a file deleted while open is only saved where it was if its folder is still there, on the same drive, and (on macOS and Linux) if it had no access list of its own, which a new file wouldn't get. Text over 2 MB, the most Magnetite edits, or with a NUL character near its start, isn't saved, since the file wouldn't open as text again. Edits that wait for you (a version to choose, a path that leads elsewhere, text that can't be saved as it is, a save that failed) show **Not saved** instead of the check mark. A link to an attachment, such as a PDF or a picture, opens it with its app only if the file it leads to really is one. These documents have no version history and aren't part of the links between notes. **Clear** beside **From other folders** empties the recent list; documents in a folder whose name isn't valid Unicode open but aren't listed.

Links between notes are stored only as text inside the notes. Magnetite builds its list of links and backlinks from the files when it starts and when they change, so a synced or backed-up `Notes database` folder has everything. When a note gets a new name from its first line, its old name is also remembered in `tasks.json`. Links in files Magnetite couldn't update still open the note.

Each note version is an ordinary copy with the note's own extension, named by when that text was written, so you can open one in any editor. Magnetite keeps a version when you come back to a note after a break of five minutes or more, every ten minutes while you keep writing, before an edit that removes a lot of text, and before a restore. Saves in between keep nothing, so a long writing session adds a handful of versions rather than hundreds. Versions from the last two days are all kept; older ones thin out to one per hour, then per day after a month and per week after a year, and the oldest version is always kept.

A note's history moves with it when you rename, move, trash or restore it in Magnetite, and emptying the trash deletes it. History is tied to the file name: if you rename a note in another app, rename its folder in `.history` the same way (for a `.txt` file, the folder under `.history/.txt`). History folders and files are private to your user account. To remove a note's versions, use **Delete versions** in its version history; the History section of a task or event has the same button.

Tasks and events follow the same rules, with one version per line in `task-history.jsonl` and `event-history.jsonl`. A change you pick rather than type, such as a new date, keeps the details it replaced once they are a minute old. The versions of a deleted task or event are removed the next time Magnetite opens, so **Undo** still finds them until then; archiving keeps them. Events from subscribed calendars have no history, because the next refresh replaces them.

A note's image folder moves with it the same way and is deleted when the trash is emptied. If the note's new place already has an image folder by that name, the two are combined and clashing pictures are numbered. Only a folder that holds nothing but files counts as an image folder: a folder of your own notes named like one is never moved, emptied or hidden. The notes tree leaves out image folders and the shared image folder while it holds only pictures. Other notes that show a picture from a note's image folder, or from a folder you rename or move, keep showing it: their links follow the file. A picture still copying when you type, move or rename the note still goes where you dropped it. The image links in earlier versions follow too, the note's own and other notes', so a restored version still shows its pictures. Magnetite shows PNG, JPEG, GIF, WebP and BMP images up to 100 MB from files on your computer; it never downloads pictures that a note links on the web. On Windows, a picture linked from another computer (`//server/folder/photo.png`) loads only if that network folder is connected to a drive letter or holds your notes or your user folder, because merely looking at it signs you in to that computer. You can still click one to open it.

To try a separate workspace, pass a data folder for that launch:

```sh
cargo run --release --locked -- --data-dir "$HOME/Magnetite-demo"
```

`MAGNETITE_DIR` does the same for every launch. A folder given this way is set up like any other, and a folder from Magnetite 0.2 or earlier is reorganized in place. While one is in use, Settings can't move it.

Anyone with a subscription link may be able to read that calendar. Magnetite masks the address while you enter it unless you select **Show private address**. Closing the form clears the field’s undo history. Magnetite stores the address in `calendar.json` (created readable only by your user account on macOS and Linux) and shows only its host name. Refreshing a subscription uses the system `curl` over HTTPS only. Magnetite never sends your own calendars anywhere.

## Credits

The built-in themes use the colours of these open palettes, all under the MIT license: [Catppuccin](https://github.com/catppuccin/catppuccin), [Nord](https://github.com/nordtheme/nord), [Dracula](https://github.com/dracula/dracula-theme), [Gruvbox](https://github.com/morhetz/gruvbox), [Solarized](https://github.com/altercation/solarized), [Rosé Pine](https://github.com/rose-pine/rose-pine-theme) and [Tokyo Night](https://github.com/enkia/tokyo-night-vscode-theme). Settings > Appearance names the source of the theme in use.
