# Writing

The note editor: formatting, equations, code, pictures and drawings. Notes are saved as ordinary Markdown.

## Formatting

Markdown notes look formatted while you write, much like a word processor. Use the toolbar and shortcuts, or type `# `, `- `, `1. ` or `[ ] ` at the start of a line for a heading, list or checklist, and `**bold**`, `*italic*`, `` `code` ``, `~~crossed out~~`, `==highlighted==` or `[text](address)` in it (undo turns it back into the characters you typed).

The toolbar shows which styles are on. With nothing selected, Bold and the other styles change the word you're in, or what you type next until you turn them off.

Settings > Notes has switches for formatting as you type and for formatting the word you're in. **Text highlighting** there turns `==highlighted==` text off and on: off, the signs show as written and the Highlight tool goes away, and no file changes. Comparisons such as `a==b and c==d` stay as written either way.

Click a table cell to type in it. Tab moves to the next cell and adds a row after the last one; right-click a cell to add or remove rows and columns, or to put a column left, centred or right (kept as ordinary Markdown; **Column alignment** in Settings > Notes turns it off).

Drag, Shift+click or hold Shift with the arrow keys to select over any number of lines, lists, checklists and tables; copying, deleting, typing and formatting then act on all of it (headings and lists leave tables and code as they are), and one undo brings it back. Cmd+A (Ctrl+A) selects the whole note, or the line you're in first with **Select the line first** on in Settings > Notes.

Cmd+click (Ctrl+click on other platforms) opens a link. PNG and JPEG pictures kept in the notes folder show in place. Pictures from the web are never downloaded.

The file stays ordinary Markdown. To work with the Markdown symbols instead, choose **Edit Markdown source** in a note's "…" menu or set Settings > Notes > Editing to Markdown source. Plain text (unless **Markdown in plain text** is on), LaTeX and code documents always show their source.

## Undo

Use **Undo** and **Redo** at the left of the Notes toolbar to step through edits in any document. They share the history used by Cmd+Z and Cmd+Shift+Z (Ctrl+Z and Ctrl+Shift+Z on other platforms). Opening another document or switching between formatted Markdown and source starts a fresh history.

## Lists

In a list, press Tab anywhere in a bullet, number or to-do to put it under the one above, and Shift+Tab to bring it back out. Items under it come along, several selected items move together, and numbers count again. Enter on an empty item goes out a level, then ends the list.

The arrow beside the toolbar's bulleted list button opens the bullet styles: click a set, or choose the bullet of each level yourself. The one beside the checklist button chooses whether finished items are crossed out. Both change every note, or just the open one with **Only in this note** ticked.

Settings > Notes > Lists has the same choices and how far in each level goes. Styles are only how Magnetite shows and prints a list: the file keeps ordinary Markdown bullets, so other apps read it as before.

## Paste, clear and copy formatting

Paste text from a web page, document or spreadsheet and it keeps its headings, lists, tables, links and text styles, written as Markdown. Nothing is downloaded: a picture becomes a link to it. Cmd+Shift+V (Ctrl+Shift+V) pastes plain text, and Settings > Notes > Formatting can swap the two.

**Clear formatting** (Cmd+\ or Ctrl+\) takes the styles off the selected text, or off the word you're in. To copy a look, click in the text that has it, choose the **Format painter** and select the text to change; double-click the button to keep painting, and press Esc to stop. Cmd+Option+C and Cmd+Option+V (Ctrl+Alt+C and Ctrl+Alt+V) do the same from the keyboard.

Settings > Notes > Formatting also chooses whether clearing covers headings, lists and links.

Copies from apps that share formatting only as rich text (Apple Notes and Pages, for example), and on some Linux desktops under Wayland, paste as plain text.

## Equations

Put equations in a Markdown note with **Equation** in the toolbar, or type `$$` on a line of its own and press Enter. Then type in the drawn equation itself, no LaTeX needed:

- `/` makes a fraction, `^` a power and `_` an index. Space or the right arrow leaves a power or index.
- Names such as `sin`, `sqrt` and `pi` become what they stand for, and so do `<=`, `>=`, `!=` and `->`.
- The buttons put fractions, roots, sums, matrices, Greek letters, symbols and arrows where the cursor is, with boxes to fill in. Select a part first to put it in a fraction or root.
- Click any part to change it. The arrow keys go through all of them, and Tab goes to the next empty box.
- Shift+Enter starts a line below. In a matrix it adds a row, and buttons add and remove rows and columns.

Enter puts the equation in the note, and clicking an equation opens it again. If you know LaTeX, write it in the field below, or between dollar signs in the note: `$E = mc^2$`.

Prices such as $5 and $10 stay text, and LaTeX that can't be read stays as you wrote it, with the reason when you point at it. Equations also show in reading view, in LaTeX documents and in print.

Magnetite draws them itself, so nothing is downloaded, and the file keeps plain LaTeX that other Markdown apps read too. Settings > Notes > Equations turns them off, or only the preview shown while you write in Markdown source.

## Code blocks

Code blocks show code in colour. Add one with the toolbar, which also turns selected lines into code, or type three backticks (with a language if you like, as in ```` ```python ````) and press Enter. Click the language above a block to pick another of 52; type to search the list. The button beside it copies the code.

Enter keeps the indentation and goes one level deeper after a bracket, Tab and Shift+Tab indent, and Enter on a second blank line at the end leaves the block. Long lines scroll sideways. Right-click a block to copy it, change its language, turn it into text or delete it.

Settings > Notes > Code blocks turns the colours off, adds line numbers, wraps long lines, and sets the code's size, its indentation and the language new blocks start with. Code files, the reading view and printed notes are in colour too. The language is saved in the Markdown the way other apps write it.

## Pictures

Drop an image file onto a Markdown note while you write and it goes in at the cursor, on its own line, shown in place. **Insert image…** in the note's "…" menu does the same.

By default Magnetite keeps a copy in a folder beside the note (`Week 1.assets/` for `Week 1.md`); a plain text note edited as Markdown, which has no such folder, keeps its pictures in the shared folder. Settings > Notes > Images can keep copies in one shared folder instead, or link each file where it is. A different picture with a name already taken is saved as `photo 2.png`; the same picture dropped twice is stored once.

Links are ordinary Markdown, such as `![photo](<Week 1.assets/photo.png>)`, so the note opens in other editors, and they follow the note when you rename, move, trash or restore it. Right-click a picture to open it, show it in its folder or remove it from the note (the file is kept).

If a linked file goes missing, the picture's card offers **Find it**, which looks in your notes and, if it isn't there, in Downloads, Desktop, Pictures and Documents, and **Choose file…**.

The same settings choose how pictures show (in place, as links that preview on hover, or as plain links) and how wide and tall they may be.

## Resize and place pictures

Drag a picture's corner to resize it, and drag the picture itself to another line to move it; a line shows where it will land, Esc cancels, and undo takes either back in one step.

Click a picture for a small bar that sets its size and puts it on its own line, or at the left or right with the text after it beside it. Lines, lists, headings and quotes go beside a picture and on below it at full width; tables and code blocks start below it. A picture at a side is dragged across the page to change sides.

The note stays ordinary Markdown: the side and width are written after the picture's description, as in `![photo|left|300](photo.png)`, and other apps and older versions of Magnetite still show the picture.

Settings > Notes > Images can turn text beside pictures and the mouse handles off, and choose where new pictures go. While you edit Markdown source, pictures can be resized but stay under their line. In print, text goes beside pictures on Windows and Linux; on a Mac they print on their own line.

## Drawings

Draw in a Markdown note with the pencil in its toolbar or **New drawing…** in its "…" menu. The canvas has a pen, a highlighter, an eraser that takes whole strokes or parts of them, lines, arrows, shapes and text, any color and thickness, and paper in several sizes, colors and patterns. Select what you drew to move, resize or recolor it, zoom with Ctrl or Cmd and scroll, and undo as far back as you like.

**Insert** puts it at the cursor as an ordinary PNG picture that any app shows. Double-click it, or right-click it and choose **Edit drawing**, to go on drawing: its strokes are kept inside the picture itself, so it stays editable when the note is moved, copied or synced (an app that saves the picture again, or a chat app that shrinks it, takes them out). A drawing you haven't inserted yet comes back after a crash or restart.

Settings > Notes > Drawing sets how new drawings start, and can turn drawing off; drawings then stay in your notes as pictures.

## Zoom

Zoom the open note with the percentage under it, as you would in a word processor: − and + go 10% at a time, and the number opens a menu where you can also type any size from 50% to 300%. Cmd+=, Cmd+- and Cmd+0 (Ctrl on other platforms), pinching on a trackpad and scrolling with Cmd or Ctrl held do the same, and what is under the pointer stays there.

Only the note grows: its text, pictures, column and margins, never its file.

While no note is open, the same keys zoom the whole window, as **Zoom** in Settings > Appearance does. Settings > Notes sets the zoom for all notes, and can turn pinching and scrolling or the control under the note off.

## Margins

Choose how much space a note leaves around its text with **Margins** in Settings > Notes: Narrow, Normal, Wide or your own numbers for the left, right and top, typed in points, inches, centimetres or millimetres. The margins lie inside the page, so wider ones make the lines shorter, and they shrink in a small window. **Text column width** still sets how wide the page gets.

Printed pages have their own **Paper margins** further down the same page.

## Word count

The strip under a note counts its words and characters as you type. Select some text to see how much of the note it is, such as `12 of 340 words`. Click the counter to see every count and tick the ones to keep in the strip: words, characters, characters without spaces, paragraphs, lines and reading time.

Only what a reader sees counts, so Markdown symbols, link addresses, and LaTeX commands and formulas are left out.

Settings > Notes > Word count puts the counts in your order, counts formatting symbols too, sets your reading speed, stops counting selected text or hides the counter.

## Spelling

Misspelled words get a wavy red underline as you write notes, tasks and events. Right-click one for suggestions, **Add to dictionary** or **Ignore**. Magnetite uses your computer's own spell checker and dictionaries, so it checks in the languages you already set up there, and words never leave your computer.

On Linux, install Enchant (`libenchant-2`) and a Hunspell dictionary for your language. Turn it off in Settings > General > Check spelling.

## Vim mode

Turn it on in Settings > Notes > Vim mode to edit notes and documents with Vim's keys, in formatted notes as well as source. It is off by default. The mode (`NORMAL`, `INSERT`, `VISUAL`, `VISUAL LINE`) and the keys of an unfinished command show under the note, and the cursor is a block outside insert mode. It has:

- the motions `h j k l w b e ge 0 ^ $ f t ; , { } ( ) % gg G H M L`, with counts, and `*` and `#`; `gj` and `gk` go by rows of a wrapped line
- the operators `d c y > < gu gU g~`, doubled for whole lines, and the short ones `x X s S D C Y J r ~ p P o O i I a A`
- text objects: words, sentences, paragraphs, quotes, brackets, `iw`, `a"`, `ip` and so on
- `v` and `V`, `u` and Ctrl+R, `.`, `/` and `?` with `n` and `N`, registers (`"a`, `"+` for the clipboard, `"_`), scrolling with Ctrl+D, U, F, B, E and Y, `zz`, `zt` and `zb`, `:w` to save and `:12` to go to a line

In a formatted note, `dd`, `yy`, `p` and `V` work on whole Markdown lines, a table's cells are visited one by one and `dd` in one takes its row. Escape leaves insert or visual mode, then clears the marks of a search, then closes the find bar. Settings has choices for the mode notes open in, `jj`, `jk` or `kj` as another way out of insert mode, `j` and `k` going by rows, one clipboard for everything, and whether Vim's Ctrl keys come before Magnetite's own shortcuts. Not included: blocks of columns (Ctrl+V), macros, marks, replace mode (`R`), patterns in searches, `:s` and other commands, and your `.vimrc`.
