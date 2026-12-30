---
name: verify
description: Build Magnetite and drive the real app headless (Xvfb + xdotool) to check a change works.
---

# Verifying Magnetite in the running app

Magnetite is an eframe/egui desktop app. In a cloud container, run it under Xvfb
and drive it with xdotool; look at screenshots taken with ImageMagick `import`.

## Setup (once per container)

```bash
apt-get install -y xvfb xdotool imagemagick   # if missing
cargo build --locked
```

## Launch

Use a throwaway data dir so your own notes and tasks are untouched:

```bash
export DISPLAY=:99
Xvfb :99 -screen 0 1440x900x24 &
LIBGL_ALWAYS_SOFTWARE=1 ./target/debug/magnetite --data-dir /tmp/mag-verify &
sleep 4
WID=$(xdotool search --name Magnetite | head -1)
xdotool windowsize $WID 1400 860 windowmove $WID 0 0 windowfocus $WID
```

Notes live in `<data-dir>/Notes/<Notebook>/<Title>.md`; to get
something to look at, launch once so the folder is set up, quit, write a few
linked `[[...]]` notes there, and launch again.

## Drive and capture

```bash
xdotool mousemove 190 55 click 1        # Notes tab (at 1400x860)
xdotool key ctrl+shift+g                # note graph for the open note
xdotool key Return                      # plain Enter for text fields
import -window root shot.png            # screenshot
import -window root -crop 900x140+240+30 header.png
```

## Gotchas

* `xdotool key --clearmodifiers Return` can be swallowed by a focused text field; send a
  plain `xdotool key Return`.
* Notes rescans the notes folder every 5 s and when the window gets focus back, and the
  next event after an idle stretch triggers it in that same frame. Taking a screenshot can
  change focus. To catch bugs around rescans, wait 6 s, then do the action in one xdotool
  command (`mousemove X Y click 1`).
* To see whether the app is idle (it should not repaint when nothing moves), compare
  `utime+stime` in `/proc/<pid>/stat` over 5 s: a few ticks is idle, hundreds is a
  repaint loop.
* Don't run `cargo fmt`: the repo isn't rustfmt-formatted.
