# Connect an AI assistant

Magnetite includes a local [MCP](https://modelcontextprotocol.io) server for tasks, events and notes. Your assistant starts it when needed. What it reads can go to the assistant's service like anything else you share in a chat.

## Set up

1. Keep Magnetite where you plan to run it. On macOS, move Magnetite.app to Applications and open it there before copying the setup.
2. Open the folder you want to share. In **Settings → AI assistants**, check the folder, turn on **Allow assistants** and review the permissions. All clients connected to this folder share them.
3. Use the **Copy** buttons on that page for your system. Choose one setup method per client. The program and data folder must both be accessible where the client runs, including in WSL or a remote session.
4. After restarting the client, ask it to list a task or note you recognize. If it tried connecting while access was off, restart the connection.

The command is the full path to the Magnetite executable. The three separate arguments are `mcp`, `--data-dir` and the full folder path. Keep each path together even if it contains spaces. Without `--data-dir`, the assistant's environment (`MAGNETITE_DIR` or `TEMPO_DIR`) or saved folder can select a different collection. Replace both example paths below or use the generated setup.

## Claude Desktop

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

## Claude Code

Run the generated command in a terminal (PowerShell on Windows). The default setup applies to all your projects.

```sh
claude mcp add --scope user magnetite -- '/full/path/to/magnetite' mcp --data-dir '/full/path/to/data-folder'
claude mcp get magnetite
```

Check `/mcp` in Claude Code. To remove or replace the user entry, run `claude mcp remove --scope user magnetite` before adding it again. For just the current project, use `--scope local` for both commands.

## ChatGPT desktop and Codex

In **ChatGPT desktop → Settings → MCP servers → Add server**, name the server `magnetite`, choose **STDIO** and enter the program and arguments shown in Magnetite. Save and select **Restart**. ChatGPT on the web cannot launch this local program.

Alternatively, edit the [shared configuration](https://developers.openai.com/codex/mcp/). The default is `~/.codex/config.toml` on macOS and Linux or `%USERPROFILE%\.codex\config.toml` on Windows. If the client sets `CODEX_HOME`, use `config.toml` there. Check for project overrides in trusted projects. Add this section once or update the existing one, then restart the client.

```toml
[mcp_servers.magnetite]
command = "/full/path/to/magnetite"
args = ["mcp", "--data-dir", "/full/path/to/data-folder"]
```

Check with `codex mcp get magnetite`. To pause, set `enabled = false` within the section. To disconnect, remove the server in the app, run `codex mcp remove magnetite` for the user entry, or delete its entire TOML section including optional settings. Keep neighboring sections intact. Restart affected clients.

## Changing folders or turning off access

After updating Magnetite from 0.17.0 or older, fully quit the assistant's app once and open it again (on a Mac with Cmd+Q). Later updates need no restart: a connected assistant switches to the updated Magnetite by itself. If Magnetite still reports different versions, the message says which side is old and what to restart. If you have two copies of Magnetite, copy the setup from Settings > AI assistants in the one you use into the assistant.

**Allow assistants** starts off, including when you start fresh in a new folder. Turning it off stops the listener for this folder, blocks new MCP sessions and refuses data requests in existing sessions. If you switch or copy folders, an existing client entry can still reach the old folder. Turn off access there before switching if you want to stop sharing it. After moving the program or changing folders, update the entry using the new setup. Removing an entry leaves your data intact.

## What assistants can do

The assistant gets four tools, kept small so they take little of its attention: **agenda** (overdue tasks, each day's events and due tasks, tasks in progress), **tasks**, **notes** and **calendar**. Dates can be written as `2026-12-12 17:00` or in words like `fri 5pm`, the same as the quick-add bar. Besides reading and writing notes, an assistant can rename or move a note or folder (into new folders if needed), move it to the trash, add a link to another note, and list what a note links to and what links to it. When a note moves, the links to it in other notes are updated the same way as when you move it yourself. Tasks can be listed by due day, priority, status, list and tag, and finished tasks include the archived ones. A note search finds notes with all of its words, in any order, or an exact phrase in quotes. A calendar search by name looks at every date.

When an assistant reads a note, it also gets the pictures and drawings on the lines it reads, so it can answer questions about a graph, a photo of a whiteboard or a diagram. They are made smaller first, and what a photo's file says about where and when it was taken is left out. A picture that a note links to on the web is never downloaded by itself. In Settings > AI assistants you can turn pictures off, choose their size, and choose where they may come from.

An assistant can also add pictures to your notes, always as a copy. **Pictures from** in Settings > AI assistants says where it may look at and copy them from:

- **Anywhere** (the default): any folder on this computer, and pictures on the web that it names by address. Magnetite downloads those itself, over https only, from public sites only, up to 40 MB each. The site sees that someone downloaded the picture, as with a browser, and the note at the bottom and the Activity list name the site.
- **This computer**: any folder, but nothing is downloaded.
- **Picked folders**: only the folders under **Picture folders**. Until you pick one, an assistant can't add pictures, and it can't pick one itself.

In every setting it can only open files that really are pictures, and never what is in your notes' trash. Asked for a picture without a place, it looks through your picture folders first, and unless you chose **Picked folders** also Pictures, Downloads and Desktop. A picture you only attached to the chat usually stays in the chat, since most assistants can't pass it on: save it to a folder first.

It can draw too: flowcharts, mind maps, family trees, cycles and simple sketches with lines and curves. It says what is connected to what, and Magnetite places the shapes. The result is an ordinary Magnetite drawing that you can open and change yourself.

It can change a drawing that is already in a note, whether you or an assistant made it: move, remove, recolor, resize or rename what is in it, and add to it. Labels and arrows go along with the shape they belong to, and whatever it doesn't touch, such as your pen strokes, stays exactly as it was. The changed drawing is a new file next to the old one, so restoring an earlier version of the note brings the old drawing back. It needs the permissions to add to notes, change notes and see pictures, and it waits while you have a drawing open.

One call can make many changes: add a week of homework, mark ten tasks done or read several notes. For tasks and events either all of them happen or none. Note changes happen one after the other, and if one fails the assistant is told which are done. It can also tick a single subtask, add to a task's notes or tags without rewriting them, mark a task important, set how long it should take, hide it until a day and attach a note, and give an event a last day, an alert and a link.

In a long note, an assistant can look at the list of headings first and then read or change only the part under one of them, which is faster and leaves the rest alone. It can also search inside one note and link to a heading of another.

It can set a task as urgent or not, or back to automatic, and snooze a task's reminder for a while or until a time you say. It can put things in the order you want: the tasks in a list, folders, lists, groups, tags and calendars. A list shows that order when it is sorted by **Manual**, which the assistant can set for a list too.

It can tidy up without deleting: move single tasks, a whole list, only the finished tasks, events or whole calendars to the [Archive](data.md#archive), look through what is archived, and bring things back.

It can run the focus timer for you: start a session on a task (of the usual length or another), pause, skip to the break, stop, say how much is left, and log sessions you did without the timer. The timer lives in Magnetite's window. While Magnetite is closed, the assistant is told so and can only log sessions on a task. It never opens Magnetite by itself.

Ask it to plan your day and it can look at your deadlines, find the free time between your events, and put tasks on a day in the [Plan view](tasks.md#plan-your-days) in the order you'll do them. Due dates stay as they are.

It can also set things up for you: make lists, folders and calendars, group and color lists, rename tags, make notebooks, and pin or star notes. Making something new needs only the add switch of its area; changing or removing what you already have needs the change or delete switch too. A list or calendar it removes goes to the trash.

If something went wrong, ask it to bring things back: it can look in the trash and at the earlier versions of a task, event or note, show you what one said, and restore it. What a restored version replaces is kept as a version too. An assistant that may see an area can also see its trash and earlier versions, but it can never empty the trash or delete versions.

Magnetite asks the assistant to use it only when you ask about your own tasks, calendar or notes, and to leave it alone otherwise. For your plans or free time it should start with your agenda, and for what you wrote it should search your notes. An assistant is told only about the actions you allow, plus the names of the ones you turned off, so a chat that never touches Magnetite carries as little of it as possible. If you allow something new and the assistant doesn't notice, start a new chat or restart it. It also offers prompts, ready-made requests you pick in the assistant's app: **Today** and **This week** put your agenda into the chat, with a question if you add one; **Plan my day** fits today's tasks into your free time; **Weekly review** goes through what is overdue, done and coming up; and **Quiz me on a note** asks you questions about one of your notes. In Claude Code they are `/mcp__magnetite__today`, `week`, `plan_day`, `review_week` and `quiz`; other apps that support MCP prompts list them in their own menus.

While Magnetite is open, the assistant's changes go through the window: they show up at once and are saved right away, a note at the bottom says what changed, and a task or a whole event the assistant deleted can be brought back with its **Undo**. Whether Magnetite is open or not, what an assistant deletes goes to the [Trash](data.md#trash). The exception is one occurrence of a repeating event: it has no Undo, and the event's History brings it back. Unsaved typing in the open note is saved first, so nothing you wrote is overwritten. While Magnetite is closed, the server works on the files directly, one change at a time. Either way, edited notes, tasks and events keep their earlier versions in their history.

**What an assistant may do** is up to you, in Settings > AI assistants. Choose **Look only**, **Recommended** or **Everything**, or set each permission yourself. Each kind of data has its own switches: see, add, change, archive and delete tasks, and use the focus timer; see, add, change, archive and delete events; read, see pictures in, create and append to, replace or edit (and link), rename and move, and delete notes. An assistant can only add, change or delete where it may also see, since its answers show what is there. The recommended settings let an assistant see and add everything and change what Magnetite keeps earlier versions of (tasks and notes), archive tasks and use the focus timer; deleting anything, changing or archiving events, and renaming or moving notes (which rewrites links in other notes) are off until you turn them on. A refused call changes nothing. When the window is open it shows which permission blocked the call. These switches cover Magnetite's own tools; an assistant that can also run commands or edit files on your computer isn't limited by them.

If you chose your permissions before archiving and the focus timer were added, those two follow your choice about changing: an assistant that could only look still can only look.

**What assistants did** is listed there too, under **Activity**: which assistant, when, and what it looked at or changed. The list is a file in your Magnetite folder and is never sent anywhere. You can clear it or turn it off.

For repeating events, supply `date` to change or delete one occurrence. An update without a date changes the series. Deleting the whole series requires `series=true`. For notes, use the full filename or a trailing slash for a folder if their names overlap. Text edits need a unique `find` and an explicit `replace` (empty to remove the match). Replacing a whole note needs the `version` shown once it was read to its end, so text you typed since then is never written over. Large agendas and long notes include instructions for reading the next page. Agenda continuations use the supplied `days`, `offset` and `view`. If the schedule changes, start again from the first page.
