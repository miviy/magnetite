# Notes

Keeping, finding and linking notes. For the editor itself, see [Writing](writing.md).

## Notebooks and folders

Switch to Notes and use the new-item menu to create a notebook for a class. Notebooks and folders go inside each other as you like: a **School** folder can hold a notebook per class, each with a folder per unit, and a notebook can hold other notebooks.

Notes can also sit at the top, outside any notebook (click the empty space below the list first, or choose **New note at the top level**).

Right-click a notebook or folder for **New notebook here**, **New folder here** and **Turn into a folder** or **a notebook**. On disk both are ordinary folders, so turning one into the other never moves a file.

## Notes home

**Home** in Notes shows your pinned notes, every note with the last edited first, and your starred notes and notebooks. Clicking the **Notes** tab while a note is open goes there too, and so does the house icon above a note.

Click a notebook or folder there, or in the path above a note, to see the same page for just what is in it. Right-click a note to pin, star or move it.

Settings > Layout can hide the sidebar's Home row, and Settings > Shortcuts can give **Notes home** keys.

## New notes

A new note opens with the cursor in the body. Start typing and its first line becomes the filename. Rename it to keep a fixed name.

To write on ruled lines, turn on Settings > Notes > Notebook paper. The lines follow the text in both writing and reading view, and they change only how notes look, never the files.

## Link notes

Link notes by typing `[[`. A list of notes appears as you type. Notes that already link to this one, notes nearby and recently edited notes come first. Type `#` after a name to pick one of its headings. Choose with the arrow keys and Enter, or click.

Notes that share a name show their folder, and the link includes the folder only when it has to. When nothing matches, the last row creates the note. The link is plain text in the Markdown file, such as `[[Vectors#Dot product]]`, so other editors can read it.

## Backlinks

The side panel lists the notes that link to the open note, with the line each link sits on. Click one to jump to that link. In a narrow window the same list opens from the footer.

When you rename or move a note, or its first line gives it a new name, Magnetite rewrites the links to it in every note. A link that leads nowhere shows in red; click it to create the note. If a link can't be rewritten, for example because the file isn't plain text, a red warning names the note and offers to try again.

Settings > Notes > Links turns the suggestions, the link updates and the linked-notes list on or off.

## Graph

Click **Graph** in the Notes sidebar (Cmd+Shift+G, Ctrl+Shift+G on other platforms), or the graph button beside a note's "…" menu, to see the open note and the notes it links to or is linked from, drawn as dots joined by lines. Click a name to open that note.

Back and Forward (Cmd+[ and Cmd+], Alt+Left and Alt+Right on other platforms, or a mouse's side buttons) move between the notes and graphs you have visited, so you can open a note, go back to the graph and follow another link.

**Notebook** (one notebook or folder, with everything in it) and **All notes** show everything at once; the most linked notes keep their names when you zoom out, and the rest appear as you zoom in. Type in **Find a note** to mark the notes whose name matches (Enter goes to the next one, Cmd+Enter, Ctrl+Enter on other platforms, opens it).

Choose how many links away the nearby view reaches, and use **Show** to leave out notes without links or documents that aren't Markdown.

A mouse wheel or pinch zooms, a trackpad scroll or a drag on the background moves around, and a note can be dragged aside. Right-click a note to show the notes around it or find it in the sidebar.

## Pin and star

Right-click a note, or open its "…" menu, for **Pin to top** and **Star**. A pinned note stays at the top of the folder it is in. A starred note is also listed under **Starred** at the top of the Notes sidebar, whichever folder it is in; drag starred notes there into the order you like, or drag a note in to star it.

A note can be both, and keeps its pin and star when you rename, move, archive or restore it. The command search has both for the open note, Settings > Shortcuts can give them keys, and Settings > Layout can move or hide the Starred section.

## Plain text, LaTeX and code files

Keep other text documents in a notebook too. Use **New document** in the + menu (or a folder's right-click menu) to create plain text, a LaTeX document, or a code or data file such as Python, JSON or CSV.

Existing `.txt`, `.tex` and code files in the notes folder show up on their own, with their extension after the name.

Each format has its own toolbar: plain text offers case, sorting, indenting and the date and time, LaTeX writes `\textbf{}`, sections and `itemize` lists and shows them styled as you type, with a reading view (Cmd+Shift+P) that sets the document like a page (math as readable symbols such as α ≤ 1/2, not typeset), and code comments lines in its own syntax (Cmd+/). Text is saved exactly as typed, Windows line endings included, so `# not a heading` or `- [ ] milk` in a `.txt` file stays literal.

Click the extension beside a document's name to change its format; only the extension changes. Files over 2 MB, and files that aren't text, open in another app from their menu.

## Format of new notes

Settings > Notes > Documents chooses the format of new notes (Markdown by default) and can turn on **Markdown in plain text** to edit `.txt` files with the Markdown tools and reading view. Toolbar tools are chosen separately for Markdown, plain text, LaTeX and code.

## Files outside Magnetite

Open a document from anywhere on your computer with **Open file…** in the "…" menu on the Notes home page or in the + menu (Cmd+O, Ctrl+O on other platforms), or drop it onto the window. It opens in the same editor, with its folder shown above the text, and is saved right where it is, with its name, format and permissions unchanged (on Windows, see [Your data](data.md#files-opened-from-other-folders) for access lists). Relative links in it open the documents they point to the same way.

If another app changes the file while you have unsaved edits, Magnetite stops saving and asks whether to keep your version, use theirs, or keep both (yours becomes a new note).

Read-only files and files that aren't UTF-8 open for reading only; **Copy into notes** in the "…" menu makes an editable note from one. Documents you opened recently are listed under **From other folders** on the Notes home page.

To create a file outside Magnetite, choose **New file…** on Notes home or **+ → New document → New file anywhere…**. Pick a folder and name, such as `Draft.md` on your Desktop. The suggested extension follows your default note format. Change it to choose another format.

The file opens ready to type and saves in place. Magnetite never replaces an existing file with a new one.

## Earlier versions

Open a note's earlier versions with **Version history** in its "…" menu (Cmd+Alt+Shift+H, Ctrl+Alt+Shift+H on other platforms). Pick a version to see what it changed, then restore it. The text a restore replaces becomes a version too, so a restore can be undone the same way.

The details panels of tasks and events have a **History** button that lists what each earlier version would change back, such as a due date or a room. **Preview** shows the old details and **Restore** brings them back; that can be undone from the history too.

## Trash

Open **Trash** in the Notes sidebar (or search for it with the command palette) to see when each note or folder was deleted and where **Restore** will put it. The trash icon beside an item deletes just that one for good, and **Empty trash** deletes everything; both ask first. A permanently deleted note takes its earlier versions and its own image folder with it.

Items stay until you delete them. To have old ones deleted for you, enter a number of days in **Settings > Notes > Trash** (0 is **Never**, the default).

It counts for items already in the trash too. Magnetite looks at most once an hour while it is open, and an item goes only when two looks at least an hour apart both find it past the limit, so a wrong clock or a mistyped number can be put right first. An item without a clear deletion date is never deleted automatically.

## Print

Print the open note with the printer button above it, **Print…** in its "…" menu, or Cmd+P (Ctrl+P on other platforms; with no note open these keys search). On a Mac the system print panel opens over the window, with a preview, your printers and the PDF menu for saving a PDF. On Windows and Linux the note opens in your default browser, which shows its print dialog; choose a printer there or save as PDF.

Markdown and LaTeX print formatted, the way the reading view shows them. Pictures in a Markdown note print with it; a LaTeX figure prints as its file name. Plain text and code print exactly as written. Highlights, code shading and the colours of code print too. Checklists print with empty and ticked boxes.

Settings > Notes > Paper margins sets the blank edges of the page. The zoom and margins on screen don't change what prints.
