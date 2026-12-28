//! What `help` answers: how to do more with a tool than its description
//! says. Every chat of a connected assistant carries the descriptions; this
//! is sent only when it is asked for.

const MANY: &str = "\
Several at once: items=[...] runs the action for each, up to 100. An item is an id, a name or an object of fields; \
fields beside items go for every one that doesn't have its own.";

const TASKS: &str = r##"
  {"action":"add","list":"School","items":["Read ch. 4",{"title":"Essay","due":"fri 5pm"}]}
  {"action":"update","status":"done","items":[12,15,19]}
All of them are made, or none.

More fields of add and update:
- merge=true (update): add to tags, notes and subtasks instead of replacing them. A subtask that is there already is
  ticked with "[x] name" or unticked with "[ ] name": {"action":"update","id":12,"merge":true,"subtasks":["[x] Outline"]}
- important: true or false. urgent: true, false, or "auto" (urgent when due soon). They place it in the Matrix view.
- snooze (update): puts off its reminder: "30m", "2h", "1d" from now, or "tomorrow 9am". "" ends it.
- estimate: minutes, 0 = none.
- hide_until: a day; the task stays out of Today until then. "" clears it.
- plan: a day; puts it in that day of the Plan view, last. "" takes it off. Due dates stay as they are.
  With items the order you give is the order of the day. list with plan="today" or "mon..fri" shows a plan.
- note: path of the note that belongs to it. "" takes it off.
- folder: a folder of the task's list, "" = none; list "List/Folder" puts it in both. due "" clears the date.
update with status done moves a repeating task on to its next date. get shows one task in full.
list shows open tasks unless show says done or all, and with tags those that have all of them. important and urgent narrow
it too; sort is due (default), manual (the user's own order), priority, title or created.
A due time is written into due: "2026-05-04 17:00" or "fri 5pm".

organize makes and arranges what tasks are kept in. What isn't there yet is made:
- list "School" or "School/Homework" (a folder in the list School); group "Uni" puts the list in that group of the
  sidebar, "" takes it out; color is #rrggbb or blue, green, red, yellow, purple, teal, orange, lime, pink, grey
- group alone is the group itself; tag is a tag that tasks have
- rename gives any of them another name (a tag renamed to one in use joins it)
- remove=true: a list goes to the trash with its tasks; a folder, group or tag goes and its tasks stay
  {"action":"organize","group":"Uni","items":["Physics",{"list":"History","color":"red"}]}

organize with order puts things in order. Those you name come first, or right behind the one in after; the rest follow as they were:
  {"action":"organize","list":"School","order":[15,12,19]}   tasks of a list; names there are its folders
  {"action":"organize","group":"Uni","order":["Physics","History"]}   lists of a group, "" = those in none
order alone takes groups, or tags written "#exam". With list, sort is how the user sees its tasks: manual, due, priority,
title, created, "" = as everywhere. Only manual shows the order.

archive puts things away without deleting them: id, a list with all in it, or show=done for finished tasks (of a list,
if given). Lists and tasks are saved one after the other: should that fail between them, the answer says how many moved. history with archived=true lists the archive (query narrows it); restore takes archived="..." from there.

focus is the focus timer in Magnetite's window. Without timer it says how it stands. timer is start (id for a task,
minutes for another length than usual), pause, resume, skip (to the break, or past it) or stop. timer=log adds sessions done
without it: id, sessions (default 1, below zero takes back), minutes of each. With Magnetite closed only log with id works.

history with id lists the earlier versions of a task; with version too, that one in full. Without id it lists the trash
(query narrows it). restore takes trash="..." from there, or id and version; what a version replaces is kept as one too.
"##;

const EVENTS: &str = r##"
  {"action":"add","calendar":"School","items":[{"title":"Physics","start":"2026-09-07 10:00","repeat":"every week"},{"title":"Lab","start":"tue 2pm"}]}
All of them are made, or none.

More fields of add and update:
- until: the last day of a repeating event, such as the end of term. "" = no end.
- alert: minutes before the start; -1 = none.
- url: a meeting or course link.
free lists the gaps between events: from, days, minutes (at least, default 30), between "09:00-21:00".
To plan a day: look at agenda and free, then tasks update with plan, or add events for fixed times.
list starts today unless from says another day.
Repeats: "every day", "every 2 weeks", "every mon and wed", "weekdays", "every month", "every year".
update with date changes only the occurrence on that day, which becomes an event of its own; without, the whole series.
organize makes a calendar that isn't there yet, or changes one: calendar, rename, color (#rrggbb or blue, green, red,
yellow, purple, teal, orange, lime, pink, grey), visible. remove=true moves it to the trash with its events. order=["School","Home"] puts those first, or behind the one
in after.
archive puts away an event (id, with all its occurrences) or a calendar without deleting it. history with archived=true
lists the archive (query narrows it); restore takes archived="..." from there.
history with id lists the earlier versions of an event; with version too, that one in full. Without id it lists the trash
(query narrows it; limit, offset). restore takes trash="..." from there, or id and version; what a version replaces is kept as one too.
"##;

const NOTES: &str = r##"
  {"action":"read","items":["School/Essay","School/Sources"]}
  {"action":"edit","path":"Essay","items":[{"find":"teh","replace":"the"},{"find":"1998","replace":"1989"}]}
Changes are made in order and stop at the first that fails; the answer says which are done.

How notes are written (Markdown):
- **bold**, *italic*, ~~crossed out~~, ==highlighted==, `code`, # headings, - lists, 1. lists, - [ ] checklists, > quotes, tables
- [[Note]] or [[Note#Heading]] links to another note; link writes one for you, and move keeps them right
- $x^2$ is an equation in a line; $$ on lines of their own around one shows it large (LaTeX)
- ```python starts a code block with colours
- ![description|300](path) shows a picture 300 wide; |left or |right before the width puts text beside it
draw makes diagrams: call it without text for how. It can change a drawing in a note too, one the user made by hand as well:
{"action":"draw","path":"Essay","file":"Essay.assets/Plan.png"} lists what is in it and says how.
add_picture copies a picture into the notes: file is a full path, an https address, or data:image/png;base64,... .
find_pictures lists the newest of the usual folders, or of the one in path. The user can limit where pictures come from.
read brings the pictures of a note too; with the path of a picture, only that one. links lists links both ways.
link writes a link to `to` around find, or at the end; add_picture too goes at the end without find.

Part of a note: path "Essay#Sources" is the heading Sources and all under it ("Essay#Part 1#Sources" when there are several).
It works for read, write, append, edit, link, add_picture and draw; append then adds at the end of that part. write without
a heading in text keeps the heading, and with empty text removes the part. to "Essay#Sources" links to the heading.
organize with path "School/Physics/" makes the folders that aren't there; kind is notebook or folder. With the path of a
note, pin and star are true or false. Folders are renamed and moved with move, and deleted with delete.
history with path lists the earlier versions of a note; with version too, its text. Without path it lists the trash
(query narrows it). restore takes trash="..." from there, or path and version; what a version replaces is kept as one too.
outline lists the headings of a note. search with a note as path lists its lines with any of the words. read also takes offset
and limit in lines, and column to go on inside a very long line, as the answer says.
"##;

pub fn of(tool: &str) -> String {
    let more = match tool {
        "tasks" => TASKS,
        "calendar" => EVENTS,
        _ => NOTES,
    };
    format!("{MANY}{more}")
}
