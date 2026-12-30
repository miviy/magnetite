# Your data

Everything stays on your computer, in files other apps can read.

## The Magnetite folder

Everything Magnetite keeps is in one folder, called **Magnetite** unless you name it something else.

The first time Magnetite opens, a short welcome asks where to put that folder (Documents, unless you choose another place) and what to call it, lets you pick the theme, accent color, text size, fonts and sidebar sections while you watch them change, and shows how the app works.

Settings > Data & storage has **Run the welcome again…** to go through it later; Cancel there puts everything back.

Inside the folder, each kind of data has its own folder. **New note** always saves into `Notes`. Files created or opened in other folders stay there, so back those folders up separately.

```text
Magnetite/
  .magnetite-folder           marks this folder as Magnetite's, with its layout version
  Notes/                      your notebooks, folders and notes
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
    .trash/                   hidden: deleted notes and folders
  Tasks/
    tasks.json
    plan.json                 which tasks are planned on which day (the Plan view)
    task-history.jsonl        earlier versions of tasks, one per line
    trash.jsonl               deleted tasks and lists, one per line
  Archive/
    Tasks/archive.jsonl       manually and automatically archived tasks
    Lists/archive.jsonl       task lists and their contents
    Calendars/archive.jsonl   calendars and their contents
    Events/archive.jsonl      individual events and series
    Notes/                    original documents in their notebook folders
  Calendar/
    calendar.json
    event-history.jsonl       earlier versions of events, one per line
    trash.jsonl               deleted events and calendars, one per line
  Settings/
    settings.json
    recent-files.json         documents recently opened from other folders (paths only)
    drawing-draft.json        a drawing you haven't inserted yet, gone once you do
    note-order.json           the order you dragged notes and folders into (names only)
    note-marks.json           which notes you pinned and starred (paths only)
    note-titles.json          titles that differ from their file names
    renaming.json             while Rename everything runs, how to finish it
  Exports/                    calendar and task exports
  .magnetite-mcp              while Magnetite is open: how its MCP server reaches the window
  .magnetite-mcp-activity.jsonl  what AI assistants did, for Settings
```

In folders made by Magnetite 0.17 and earlier, `Notes` is called `Notes database`. Updating doesn't rename it. To do that, choose **Rename to Notes** in Settings > Data & storage > File names.

## File names

Magnetite always shows the title you typed. By default the file has the same name, with only what a file name can't hold changed: "Essay: why?" is saved as `Essay- why-.md` and still shows as "Essay: why?".

**Settings > Data & storage > File names** can format the names for you instead. It is off (**As typed**) until you choose a style:

| Style | "Week 1 Intro" is saved as |
| --- | --- |
| As typed | `Week 1 Intro.md` |
| week_1_intro | `week_1_intro.md` |
| week-1-intro | `week-1-intro.md` |
| Week_1_Intro | `Week_1_Intro.md` |
| Custom | your choice of letters and what goes between words |

**Format note names**, **Format folder names** and **Format Magnetite's own folders** choose what the style is for. Code and data files keep their names, as other files may use them. The last one is for `Notes`, `Tasks` and the others in the Magnetite folder, and for that folder too if it has its usual name: in lowercase, a note is then in `magnetite/notes/cs_101/week_1_intro.md`. When a name is taken, the next one gets a number, such as `week_1_intro_2.md`.

Before anything changes, a preview shows your own notes with their names before and after. Then choose:

- **Rename everything** renames the notes and folders you have and updates the links between them. It makes a backup first, unless you untick that, and lists it in Settings > Updates.
- **Only new notes** leaves the files you have alone.
- **Cancel** changes nothing.

To go back, choose **As typed** and **Rename everything**: the files get their normal names again. If Magnetite or the computer stops part way, Magnetite finishes the renaming the next time it opens the folder. If a file can't be renamed, or another app makes one with the same name meanwhile, all of them get their old names back.

Magnetite 0.17 and earlier can't open a folder whose own folders have the new names. They say so and change nothing. If you go back to one of those versions, also choose **Restore data** for a backup from before.

Anything that names one of these folders by its full path isn't changed: links you made yourself (symbolic links or shortcuts), and pictures, fonts or assistants' picture folders that are inside the Magnetite folder but outside your notes. Point those to the new names.

If the Magnetite folder itself got another name and an AI assistant is set up, copy its setup again from Settings > AI assistants.

Notes stay plain files that other apps can open. A link to a note whose title differs from its file name is written with both, such as `[[week_1_intro|Week 1 Intro]]`, which apps such as Obsidian read too. The titles are kept in `Settings/note-titles.json`, not in the notes. A file you rename in another app shows its new file name as its title.

## Back up or move to another computer

**To back up or transfer a workspace**, first choose **Settings > General > Open on launch > Where I left off** in the original workspace if you want to resume the open note, task list, selected task or event and calendar day.

Stop Magnetite MCP servers and pause any editors or sync tools that can change the folder. Assistants can still write when the window is closed.

Quit Magnetite and keep all writers stopped until you finish copying the entire folder, including hidden files and folders.

Choose the copy in the welcome or in **Settings > Data & storage > Move or change folder…**. The copy includes notes, stored attachments, tasks, plans, calendars, preferences, versions, trash and archives. Other launch choices still open the section you picked.

Notes keep their own format and line endings. Settings, tasks and calendar data are readable JSON, and each task history or archive record is one line of JSON. Images keep their original bytes.

Keep backups private, especially if calendars contain subscription links. Files you explicitly linked in place, outside documents, custom font files and system dictionaries depend on the other computer having them too.

If an older workspace links its entire notes folder to another folder, back up that folder separately. Magnetite allows edits there but skips automatic recovery and **Rename everything** through the link.

## Trash

What you delete goes to the **Trash**: tasks, lists, notes, folders, events and calendars. Open it at the bottom of any sidebar, from the command bar or in Settings > Data & storage to see when each item was deleted and where it was.

**Restore** puts an item back where it was and shows it. A list comes back with its tasks, folders, color, settings and place in the sidebar, and a task with its details, plan and earlier versions. If a task's list is gone, the task goes to a list with the same name, or else to the Inbox, and a message says so. An event goes to your default calendar in the same way.

The trash icon beside an item deletes just that one for good, and **Empty trash** deletes everything shown; both ask first. The items of a section that is turned off aren't shown or deleted.

Items stay until you delete them. To have old ones deleted for you, enter a number of days in **Settings > Data & storage > Trash** (0 is **Never**, the default).

It counts for items already in the trash too. Magnetite looks at most once an hour while it is open, and an item goes only when two looks at least an hour apart both find that item past the limit, so a wrong clock or a mistyped number can be put right first. An item without a clear deletion date is never deleted automatically.

Some things don't go to the trash. One deleted day of a repeating event can be brought back from the event's History, and a calendar you unsubscribe from can be subscribed to again by its link. Deleting a folder keeps what is in it: the lists of a list folder, or the tasks of a folder in a list. Versions of Magnetite before the trash leave `trash.jsonl` alone, but what you delete in them is gone, and they remove the plan and earlier versions of what is in the trash.

## Move or rename the folder

To move the folder or give it another name, use **Move or change folder…** in Settings > Data & storage and choose what happens to what is in it now:

- **Move** copies everything to the new place, checks every file against the original, opens the copy, and only then deletes the old folder. A file that changed while it was moving keeps the old folder in place, so nothing is lost. On the same drive this is a quick rename.
- **Copy** does the same and leaves the old folder as it was.
- **Start empty** begins a new, empty folder and leaves the old one where it is.

Choosing a folder that is already a Magnetite folder, such as one synced from another computer, switches to it. Magnetite switches folders without restarting. If an AI assistant is set up, copy its setup again from Settings > AI assistants afterwards, since the setup names the folder.

Where the folder is gets saved outside it, in `data-folder.txt` in Magnetite's own settings folder (`~/Library/Application Support/Magnetite` on macOS, `%APPDATA%\Magnetite` on Windows, `~/.config/magnetite` on Linux).

If the folder isn't there when Magnetite starts, for example on a drive that isn't connected, Magnetite says so, with **Try again**, **Find it…** for a folder you moved, and **Use another folder…**; it never makes a new, empty one in its place. Magnetite won't keep its folder in a temporary folder or inside an app.

Magnetite 0.2 and earlier kept its files at the top of `~/Documents/Tempo`. The welcome finds that folder, and the one chosen in that version's Settings, and offers to move or copy it into the new layout. Only Magnetite's own files are moved: anything else in that folder stays where it is.

## Saving

**Autosave** writes changes to notes, tasks, events and the plan one second after you make them. Notes wait for a pause in typing, though never longer than 30 seconds (or your interval, if that is longer).

Settings > Data & storage has the **Autosave interval**, from 0.2 to 60 seconds, and under **Saved files** the file each kind of data is saved in, when it was last saved and a button that opens its folder. Magnetite also saves when you switch to another app and when you quit.

**After an interruption**, open the folder normally. Each save writes a complete new file beside the original, flushes it to the drive and then gives it the original's name in one step. After a crash or power cut the file is therefore either the earlier version or the new one, never missing or half written.

If a save was interrupted before that last step, Magnetite finishes it the next time it opens and says so. If the new version is incomplete, or the file has changed since, Magnetite leaves the file alone and puts what was being saved beside it as `Draft (recovered).md`.

If another program edits a note at the same moment, its version is kept as `Draft (external edit).md`; on Windows and on drives that can't swap two files, such as exFAT and network shares, there is a brief moment in which such an edit can still be replaced.

While a file is being saved you may see a hidden `.pending` file beside it and a small `.magnetite-save.json` in `Notes`, `Tasks`, `Calendar` or `Settings`. Magnetite removes them when the save ends, or the next time it opens.

If the drive was full or lost power at the wrong moment, a `.pending` file can stay behind without a message. If your latest edit is missing after a crash, look for one and open it in a text editor.

A save protects one file at a time. Text still waiting for autosave may be missing after a crash, and all of this depends on the drive honoring flushes. Keep a separate backup for disk failure. Versions of Magnetite without event history leave `event-history.jsonl` alone, but calendar edits made in them keep no versions.

## History

Each note version is an ordinary copy with the note's own extension, named by when that text was written, so you can open one in any editor. Magnetite keeps a version when you come back to a note after a break of five minutes or more, every ten minutes while you keep writing, before an edit that removes a lot of text, and before a restore. Saves in between keep nothing, so a long writing session adds a handful of versions rather than hundreds.

Versions from the last two days are all kept; older ones thin out to one per hour, then per day after a month and per week after a year, and the oldest version is always kept.

A note's history moves with it when you rename, move, trash or restore it in Magnetite, and emptying the trash deletes it. History is tied to the file name: if you rename a note in another app, rename its folder in `.history` the same way (for a `.txt` file, the folder under `.history/.txt`).

History folders and files are private to your user account.

To remove a note's versions, use **Delete versions** in its version history; the History section of a task or event has the same button.

Tasks and events follow the same rules, with one version per line in `task-history.jsonl` and `event-history.jsonl`. A change you pick rather than type, such as a new date, keeps the details it replaced once they are a minute old.

A task or event keeps its versions in the trash and in the archive. Once it is permanently deleted, they are removed the next time Magnetite opens. Events from subscribed calendars have no history, because the next refresh replaces them.

## Links and pictures

Links between notes are stored only as text inside the notes. Magnetite builds its list of links and backlinks from the files when it starts and when they change, so a synced or backed-up notes folder has everything. When a note gets a new name from its first line, its old name is also remembered in `tasks.json`. Links in files Magnetite couldn't update still open the note.

A note's image folder moves with it the same way and is deleted when the trash is emptied. If the note's new place already has an image folder by that name, the two are combined and clashing pictures are numbered.

Only a folder that holds nothing but files counts as an image folder: a folder of your own notes named like one is never moved, emptied or hidden. The notes tree leaves out image folders and the shared image folder while it holds only pictures.

Other notes that show a picture from a note's image folder, or from a folder you rename or move, keep showing it: their links follow the file. A picture still copying when you type, move or rename the note still goes where you dropped it. The image links in earlier versions follow too, the note's own and other notes', so a restored version still shows its pictures.

Magnetite shows PNG, JPEG, GIF, WebP and BMP images up to 100 MB from files on your computer; it never downloads pictures that a note links on the web. (An assistant you connected can download one that it names itself, unless you turn that off: see [AI assistants](ai-assistants.md#what-assistants-can-do).)

On Windows, a picture linked from another computer (`//server/folder/photo.png`) loads only if that network folder is connected to a drive letter or holds your notes or your user folder, because merely looking at it signs you in to that computer. You can still click one to open it.

## Files opened from other folders

A document opened from another folder stays where it is. Magnetite writes only that file: it saves through a temporary file beside it and renames it over the original, keeping its permissions and, on macOS and Linux, its extended attributes and access list. On Linux, an access list the folder would give a new file isn't added to it. On Windows it keeps the read-only setting, but not yet an access list the file had of its own: the saved file gets its folder's.

It writes into the file itself instead for a hard-linked file, a file owned by another account, a folder that doesn't allow new files, or attributes it can't copy; if such a write stops part way (a full disk, for example), it puts back what the file held, and says so if even that fails; the next save then finishes it, unless the file changed in the meantime: then Magnetite asks which version to keep, since the file may hold part of your text.

If the file, or a folder on its way, is replaced with a link to somewhere else while it is open, Magnetite stops reading and saving it, and offers to copy your text into a note.

It never creates a folder, so a document on a drive that was disconnected isn't recreated somewhere else, and a file deleted while open is only saved where it was if its folder is still there, on the same drive, and (on macOS and Linux) if it had no access list of its own, which a new file wouldn't get.

Text over 2 MB, the most Magnetite edits, or with a NUL character near its start, isn't saved, since the file wouldn't open as text again. Edits that wait for you (a version to choose, a path that leads elsewhere, text that can't be saved as it is, a save that failed) show **Not saved** instead of the check mark.

A link to an attachment, such as a PDF or a picture, opens it with its app only if the file it leads to really is one.

These documents have no version history and aren't part of the links between notes. **Clear** beside **From other folders** empties the recent list; documents in a folder whose name isn't valid Unicode open but aren't listed.

## Archive

Open **Settings > Archive** and choose **Active** to archive tasks, lists, events, calendars or notes. Choose **Archived** to restore them. Search by name or path, filter by type and creation date, or tick individual rows. The bulk button acts on the checked rows, then on matching items if nothing is checked. Clear the filters and selection for **Archive all** or **Restore all**.

Review the confirmation before continuing.

The date range includes both ends. Unknown creation dates, including those of older events and calendars, are excluded from date filters. Notes use the file creation day where available. A repeating event moves as a series. Subscriptions move as whole calendars and resume refreshing when restored.

Archiving a list or calendar includes its remaining contents. With **Archive all**, individual tasks and editable events move first so you can also restore them separately. Magnetite supplies an empty Inbox and local calendar when needed. It removes these temporary items on restore if they are still empty and unchanged.

**Show folder** opens the local Archive. The old completed-task file moves from `Tasks/archive.jsonl` to `Archive/Tasks/archive.jsonl`. Notes keep their extensions, bytes, version folders and dedicated image folders.

Other notes that use images from a moved image folder cannot display them until you restore its note. Shared attachments stay where they are. If a destination file already exists, both files stay in place. Rename the conflicting file, then refresh and retry. **Restore** keeps a task's completion status. **Reopen** makes it a task to do again.

## Use a separate folder

To try a separate workspace, start Magnetite from a terminal with a data folder for that launch. On Linux, from the folder with the download:

```sh
./magnetite-linux-x86_64 --data-dir "$HOME/Magnetite-demo"
```

On Windows, use the path of the `.exe` you downloaded, and on a Mac `/Applications/Magnetite.app/Contents/MacOS/magnetite`.

`MAGNETITE_DIR` does the same for every launch. A folder given this way is set up like any other, and a folder from Magnetite 0.2 or earlier is reorganized in place. While one is in use, Settings can't move it.
