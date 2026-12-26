# Calendar

Classes, appointments and task deadlines on one page, by day, week or month.

## Add and move events

Open Calendar (Cmd+Shift+D, Ctrl+Shift+D on other platforms) and press Enter. Type `Biology 9-10:15am every mon wed until dec 16` to add a class that repeats until the end of term.

In the Day and Week views, drag across empty time to create an event, drag a block to move it, or drag its bottom edge to change when it ends.

Tasks with a due date show as check circles: drag one to give it a new deadline, or into the all-day row to remove its time. Events are colored blocks; tasks are check circles.

A deleted event or calendar goes to the **Trash** at the bottom of the sidebar, where you can restore it. Deleting one day of a repeating event only skips that day. See [Trash](data.md#trash).

## Import, subscribe and export

Bring in other calendars from the Calendar sidebar. **Import .ics file** adds a file's events; importing it again updates them instead of doubling up.

**Subscribe by link** shows a calendar that lives elsewhere and keeps it up to date. That can be Google Calendar's "Secret address in iCal format", an Outlook or iCloud published calendar, or a Canvas calendar feed.

**Export** writes an `.ics` file that Google Calendar, Outlook and Apple Calendar can import, optionally with your task deadlines.

Subscribed calendars are read-only in Magnetite; right-click an event to copy it into one of your own calendars.

## Subscription links are private

Anyone with a subscription link may be able to read that calendar. Magnetite masks the address while you enter it unless you select **Show private address**. Closing the form clears the field’s undo history. Magnetite stores the address in `calendar.json` (created readable only by your user account on macOS and Linux) and shows only its host name. Refreshing a subscription uses the system `curl` over HTTPS only. Magnetite never sends your own calendars anywhere.
