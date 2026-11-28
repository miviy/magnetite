# Notes editor review

The earlier review reported 33 issues. This pass checked them against the current implementation and the regression suite. The desktop smoke test used a separate data folder on macOS.

| Area | Findings checked | Result |
| --- | ---: | --- |
| Reminders and focus | 5 | Notification commands preserve Unicode titles. Snoozing keeps the original offset for the next occurrence. Duplicating an elapsed reminder and adding a calendar task with a past default reminder both avoid a spurious alert. The focus timer uses a wall-clock deadline across sleep. |
| Quick add and search | 4 | Quick add handles weekday names inside titles and trailing punctuation on dates. A task created in a tag view with different Unicode casing stays visible. Opening a note-content search result jumps to its matching line. |
| Window and storage | 6 | Housekeeping runs when the window is hidden. Archive records survive reused task IDs. A desktop launch reports a locked data folder. An unreadable settings file is preserved and suppresses automatic archiving. Keyboard zoom survives preference changes within the supported range. The macOS Quit handler routes termination through the save guard. |
| Task views | 4 | Reordering a board card in its due-date column keeps its schedule. Switching views commits a list rename. Escape cancels inline task entry. Moving a task to a list appends it in manual order. |
| Markdown editing | 8 | Typing with Find open preserves the caret. The active occurrence has a distinct underline. Find handles Greek final sigma. Strikethrough handles the native Shift+Cut event. List commands respect preceding input in the same frame. Italic preserves bold, word expansion preserves combining marks, and paragraph styles preserve enclosing list markers. |
| Note files | 5 | Saving a non-UTF-8 note keeps its original bytes in a backup. The store handles non-ASCII case-only renames, links to decomposed filenames, folders named assets, and opening a filename with leading or trailing spaces. |
| Monthly and yearly recurrence | 1 | The reported month-end drift matches the documented rule. For a monthly task, January 31 advances to February 28 in a non-leap year and then to March 28. The regression suite covers clamping. |

## Typing performance

The release-mode editor probe typed in the middle of a Markdown note, alternating keypress and release frames. Each figure below is the median of 20 keypresses on the test Mac. The measurement covers editor frame processing and excludes display latency.

| Note length | Before cache fix | After cache fix |
| --- | ---: | ---: |
| 1,000 lines, 70 KiB | 16.51 ms | 2.07 ms |
| 5,000 lines, 355 KiB | 85.26 ms | 9.94 ms |

Previously, key releases could evict egui's paragraph layouts. Keeping those layouts available lets the next keypress reuse unchanged paragraphs. The tradeoff is more work on an unchanged frame. In the 5,000-line probe its median rose from 0.10 ms to 1.45 ms. The editor remains event-driven.
