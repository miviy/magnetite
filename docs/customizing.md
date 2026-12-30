# Customizing Magnetite

Themes, fonts, layout, the command bar and shortcuts. Every setting has a short explanation where you change it.

## Home pages

**Home**, at the top of each sidebar, is a page of its own for each part of the app. In Tasks it shows what is due today and overdue, today's plan, the next 7 days, today's events and your important tasks. In Calendar it lists today and the days ahead, with overdue tasks, today's plan and tasks without a date beside them. Click the name of a section to see everything in it. Clicking the tab of the part you are in goes to its home page too.

Press **Customize** on a home page to choose which sections it shows and in which order; Settings > Layout has the same choices.

To start there, pick Home for **Open on startup** in Settings > Tasks, or **Open in** in Settings > Calendar.

## Split screen

Work in two panes side by side: notes beside your tasks, the calendar beside a note, or two notes. The **Split screen** button in the top bar (Cmd+Shift+\, Ctrl+Shift+\ on other platforms) opens a second pane and closes it again, and **Open beside** in a note's right-click menu opens that note next to what you have.

The name on top of a pane is a menu that switches it between Tasks, Calendar and Notes, swaps the sides or closes it. Click a pane, or press F6, to work in it: the line under its name shows which one the sidebar, the shortcuts and the command search act on.

Drag the divider to resize, or double-click it for equal halves. A window too narrow for both shows one at a time, with a tab for each.

A note is open in one pane at a time, so there is never a second unsaved version of it: opening it again goes to the pane that has it.

Settings > Layout chooses what the second pane opens with and can hide the button, and with **Open on launch** set to Where I left off both panes come back.

## Settings

Open Settings with Cmd+, (Ctrl+, on other platforms). The dialog stays centered over your workspace. Press Esc, click outside it or use the close button to return. Turn on **Reduce motion** in General to skip the transition.

Its pages are grouped as Personalize (General, Appearance, Fonts, Layout), Apps (Tasks, Calendar, Notes, Focus timer, Command bar) and System (Notifications, Shortcuts, AI assistants, Data & storage, Archive, Updates). Type in **Search settings** to find a setting by its name or what it does, and press Enter to jump to it.

Each setting has a short explanation under its name, and every choice is a menu on the right. A small undo arrow appears beside a changed setting to restore its default; the sidebar and toolbar lists have a Restore button of their own instead.

Most pages end with **Restore defaults…**, which restores that page alone. Shortcuts and AI assistants have their own restore buttons, and Data & storage has none because its settings move your data. Settings that can slow Magnetite down say so while they are set that way. Data & storage shows the Magnetite folder, where you can move it or run the welcome again, and how files are named (see [File names](data.md#file-names)).

## General and Tasks

Settings > General chooses which section opens at launch (or where you left off), the week's first day, a 12- or 24-hour clock, how long messages stay, and Reduce motion. Its Scrolling group sets the speed of a mouse wheel and of a trackpad separately, and whether a wheel glides or jumps.

Settings > Tasks chooses what each task shows under its title (due date, repeat, reminder, subtasks, notes, estimate, focus sessions, list and tags), how the board groups its columns, and when completed tasks are archived. It also sets the due time a task starts with when you give it one in its details: some time from now (an hour, unless you change it) or the same time every day, such as 5pm.

## Themes

In Settings > Appearance, choose a **Light theme** and a **Dark theme**. Preview Sandstone, Mist, Evergreen, Velvet or one of the other built-in palettes. Mode switches between them or follows your computer.

Pick an accent, type a hex value or open **Advanced colours** to adjust individual interface and code colours. Changes are kept per theme. **Reset colours** restores the theme's original colours.

Under **Share colours**, **Copy** puts the palette on the clipboard as JSON. Choose **Import…** to paste a palette, preview it and apply it to the current theme. You can share just a few colours, such as `{"accent": "#82b1ff"}`.

Density and Corners set how roomy and how round everything is.

## Fonts

Settings > Fonts chooses the typefaces. Use one font for all text, or pick separate fonts for the interface, note text and headings; code has its own. The choices are System, Sans serif, Serif, Book serif, Wide sans and Monospace, each a typeface your computer already has (SF Pro, Georgia and Menlo on a Mac, for example), plus Built-in, the font compiled into Magnetite. Each menu shows which typeface you'll get.

**Add font file…** uses a `.ttf`, `.otf` or `.ttc` file of your own, read where it is; a bold file beside it (`Name-Bold.ttf`) gives it a bold face.

Magnetite checks a file before using it, by drawing every character once in a separate process, and asks you to check it again if the file changes. A preview shows the choices at your note text size.

## Layout

Settings > Layout chooses what the window shows: it can turn the Tasks, Calendar or Notes section off entirely, hide the search field or the save status from the top bar, turn the focus timer off (which also removes it from task menus and the command palette, and stops a running session), and choose which items each sidebar shows and in which order.

A turned-off section keeps all of its data; task reminders pause until Tasks is back on. Right-click a sidebar item to hide it.

Settings > Notes > Toolbar tools chooses and orders the formatting tools; tools that don't fit the window move into the toolbar's + menu.

## Order of the sidebar

Drag anything in a sidebar to put it where you want it: a list above or below another, a list onto a folder to put it inside (or onto **Lists** for the top level), folders, the smart lists and tags, your calendars, and notebooks, folders and notes. A line shows where it will land, and an outline means it goes inside a folder; Esc cancels. Right-click a list, folder, tag, calendar or note for **Move up** and **Move down** instead.

Reordering notes never changes their files: the order is kept in `Settings/note-order.json`, and a note dropped into another folder moves there as **Move to** does.

Moving a file to another folder asks first, since relative links to pictures and other files may break: **Copy images and move** puts copies of a Markdown note's linked pictures beside it and keeps the originals, and **Move anyway** takes the note with its own image folder. While the notes filter is on, a drop only moves a note into a folder, since the notes between are hidden.

## Settings for one note or list

Right-click a note for **Note settings…** (also in its "…" menu), or a list for **List settings…**, to change how that one is shown and leave the rest alone.

A note can have its own editing mode, font size, text width, margins, zoom, notebook paper, bullet style, crossed-out finished items, outline and spell checking; a list its own view, sorting, completed tasks and row height, and whether its folders show in the sidebar.

What you don't change follows Settings, and the arrow beside a changed one goes back to that. A note's choices are kept in `Settings/note-marks.json`, never in its file, and follow it when it is renamed, moved, archived or restored.

## Command bar

Press Cmd+K (Ctrl+K on other platforms) anywhere except in the text of a note, where it inserts a link. Type what you want: a name, a request or a sum. Up and Down choose, Enter does it, and **Tab lists everything you can do** with the chosen result, such as finishing, moving or starring it. Ctrl+Enter (Cmd+Enter on a Mac) does the second action straight away and Esc goes back. Everything is read on your computer: nothing you type is sent anywhere, and no AI is involved.

| Type | What happens |
| --- | --- |
| `call Sam tomorrow 3pm` | Offers a new task or event with that date |
| `new note Packing in Travel` | A note with that title in that notebook |
| `add oat milk friday to Groceries` | A task in that list, from wherever you are |
| `move essay to monday`, `finish essay` | Changes the task, event or note you name |
| `tasks due this week`, `overdue`, `recent notes`, `notes about Rome` | Lists what fits |
| `15% of 240`, `5 miles in km`, `days until dec 25` | The answer; Enter copies it |
| `dark theme nord`, `turn off check spelling`, `focus session 50` | Changes the setting |
| `histroy essay` | Finds “History essay” all the same |

Words can be in any order, and the text inside your notes is searched too. Start with one of these to look in one place only: `>` commands and settings, `/` notes, `#` tags, `@` lists and folders, `=` sums, `?` help with examples.

Settings > Command bar chooses what is searched and in which order, what an empty bar shows, how big it is, where new notes go, and whether it forgives typos, answers sums or reads requests. There you can also:

- Make an **alias**: with `hw` standing for `new task {} #homework`, typing `hw read chapter 4` adds that task.
- Order your **favourites**, which show first. Add one with Tab in the command bar.
- Turn off or clear **Learn what you use**. It puts what you open often nearer the top by keeping which things those were, in `Settings/command-bar.json`. What you type is never kept.

## Shortcuts

F1 opens Settings > Shortcuts, which lists every shortcut.

To change a shortcut, open Settings > Shortcuts. Search for an action by name or by keys, click its shortcut and press the new keys, use + to add another, × to remove one, or the undo arrow to restore its default.

The same keys can mean different things in different places, such as Cmd+K for search and for a link while typing in a note. Two actions that compete for the same keys in the same place are flagged, with a button to remove the keys from one of them.

Menus, tooltips and the command bar show your choices. Keys that can't be changed, such as Esc and the calendar's arrow keys, are listed at the end of the page.

## Typing cursor

Settings > Appearance > **Typing cursor** changes the cursor that shows where you type: a line, a block over the letter as in a terminal, or an underline, in the accent colour, the text colour or one you pick. Set how thick and how tall it is, and whether and how fast it blinks. A preview shows the result, and the letter under a block stays readable in every theme. The colour, thickness and blinking apply wherever you type; the style and height apply in notes.

A blinking cursor stays on once you stop typing for 10 seconds, so an idle window uses no power for it.

## Window

The window controls sit in Magnetite's top bar instead of a separate title bar. Drag empty space in the bar to move the window. Double-click that space to maximize or restore the window on Windows and Linux. On macOS, double-clicking follows your system title bar preference.

To get the standard title bar back, turn on Settings > Appearance > Standard title bar and reopen Magnetite.
