//! Vim mode in the source editor, through real input events. What the keys
//! mean is tested with the engine (`notes::vim`).

use super::*;

/// The events of keys written as Vim writes them.
pub(in crate::notes::editor) fn events(keys: &str) -> Vec<Vec<Event>> {
    let press = |key, modifiers| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
    let mut out = Vec::new();
    let mut rest = keys;
    while let Some(c) = rest.chars().next() {
        let named = rest.strip_prefix('<').and_then(|r| r.split_once('>')).and_then(|(name, after)| {
            let event = match name {
                "Esc" => press(Key::Escape, Modifiers::NONE),
                "CR" => press(Key::Enter, Modifiers::NONE),
                "BS" => press(Key::Backspace, Modifiers::NONE),
                "Tab" => press(Key::Tab, Modifiers::NONE),
                "Up" => press(Key::ArrowUp, Modifiers::NONE),
                "Down" => press(Key::ArrowDown, Modifiers::NONE),
                "Left" => press(Key::ArrowLeft, Modifiers::NONE),
                "Right" => press(Key::ArrowRight, Modifiers::NONE),
                "S-Right" => press(Key::ArrowRight, Modifiers::SHIFT),
                // On a Mac the app's shortcuts are with another key.
                _ => press(Key::from_name(name.strip_prefix("C-")?)?, if crate::shortcuts::MAC { Modifiers::CTRL } else { Modifiers::COMMAND | Modifiers::CTRL }),
            };
            Some((vec![event], after))
        });
        match named {
            Some((events, after)) => {
                out.push(events);
                rest = after;
            }
            None => {
                let mut events = Vec::new();
                if let Some(key) = Key::from_name(&c.to_uppercase().to_string()) {
                    events.push(press(key, if c.is_uppercase() { Modifiers::SHIFT } else { Modifiers::NONE }));
                }
                events.push(Event::Text(c.to_string()));
                out.push(events);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    out
}

impl Harness {
    /// Vim mode on `text`, with `|` before the character the cursor is on.
    fn vim(rel: &str, text: &str) -> Self {
        let at = text.find('|').expect("a cursor");
        let at = text[..at].chars().count();
        let mut h = Self::document(rel, &text.replacen('|', "", 1));
        h.settings.vim_mode = true;
        h.frame(Vec::new(), Modifiers::NONE);
        jump_to(&mut h.editor, at);
        h.frame(Vec::new(), Modifiers::NONE);
        h
    }

    /// A key a frame.
    fn keys(&mut self, keys: &str) -> &mut Self {
        for events in events(keys) {
            self.frame(events, Modifiers::NONE);
        }
        self.settle()
    }

    /// A key a frame, and in the frame after them the clipboard's answer to a
    /// put, or a paste.
    fn answered(&mut self, keys: &str, paste: &str, held: Modifiers) -> &mut Self {
        for events in events(keys) {
            self.frame(events, Modifiers::NONE);
        }
        self.frame(vec![Event::Paste(paste.into())], held);
        self.settle()
    }

    /// Every key in one frame.
    fn burst(&mut self, keys: &str) -> &mut Self {
        self.frame(events(keys).concat(), Modifiers::NONE);
        self.settle()
    }

    fn settle(&mut self) -> &mut Self {
        for _ in 0..200 {
            self.frame(Vec::new(), Modifiers::NONE);
            if settled(&self.editor) {
                return self;
            }
        }
        panic!("input is still waiting");
    }

    /// The note with `|` at the caret, or around what is selected.
    fn shown(&self) -> String {
        let r = commands::byte_range(&self.note.text, self.editor.selection.clone());
        let t = &self.note.text;
        if r.is_empty() {
            format!("{}|{}", &t[..r.start], &t[r.start..])
        } else {
            format!("{}|{}|{}", &t[..r.start], &t[r.clone()], &t[r.end..])
        }
    }

    fn mode(&self) -> crate::notes::vim::Mode {
        self.editor.vim.as_ref().expect("Vim mode").keys.mode()
    }
}

/// The keys give the same whether they come one a frame or all at once.
#[track_caller]
fn check_in(rel: &str, text: &str, keys: &str, want: &str) {
    for burst in [false, true] {
        let mut h = Harness::vim(rel, text);
        if burst {
            h.burst(keys);
        } else {
            h.keys(keys);
        }
        assert_eq!(h.shown(), want, "{keys} on {text:?}, burst: {burst}");
        assert!(h.editor.focused, "{keys} loses the focus");
    }
}

#[track_caller]
fn check(text: &str, keys: &str, want: &str) {
    check_in("a.md", text, keys, want);
}

#[test]
fn keys_are_commands_until_insert_mode() {
    use crate::notes::vim::Mode;
    let mut h = Harness::vim("a.md", "|one two");
    assert_eq!(h.mode(), Mode::Normal);
    h.keys("wx");
    assert_eq!(h.shown(), "one |wo");
    h.keys("i");
    assert_eq!(h.mode(), Mode::Insert);
    h.keys("wx");
    assert_eq!(h.shown(), "one wx|wo");
    h.keys("<Esc>");
    assert_eq!((h.shown().as_str(), h.mode()), ("one w|xwo", Mode::Normal));
    assert!(h.out.changed || h.note.last_edit.is_some());
    // Escape in normal mode does nothing, and the text keeps the focus.
    h.keys("<Esc><Esc>");
    assert!(h.editor.focused);
    h.keys("x");
    assert_eq!(h.shown(), "one w|wo");
}

#[test]
fn off_changes_nothing() {
    let mut h = Harness::new("one");
    assert!(h.editor.vim.is_none());
    h.keys("dd:x");
    assert_eq!(h.shown(), "onedd:x|");
    // Turned on, the keys are commands; off again, letters.
    h.settings.vim_mode = true;
    h.keys("x");
    assert_eq!(h.shown(), "onedd|:");
    h.settings.vim_mode = false;
    h.keys("x");
    assert_eq!(h.shown(), "oneddx|:");
    assert!(h.editor.vim.is_none());
}

#[test]
fn editing_with_operators() {
    check("|one two three", "dwcwx<Esc>", "|x three");
    check("- one\n- t|wo\n- three", "ddp", "- one\n- three\n|- two");
    check("one|", "x", "o|n");
    check("|one\n\ntwo\n", "dapix", "x|two\n");
    check("a\nb|b\nc", "ccx<Esc>", "a\n|x\nc");
    check("(a, |b)", "ci(x<Esc>", "(|x)");
    check("|one two", "vee", "|one two|");
    check("|one two", "veed", "|");
    check("|one\ntwo\nthree", "Vj", "|one\ntwo\n|three");
    check("|one\ntwo\nthree", "VjJ", "one| two\nthree");
    check("|a b c", "dw..", "|");
    check("|a b", "gUUyypguu", "A B\n|a b");
    check("|čaj a káva", "wwrKx", "čaj a |áva");
}

#[test]
fn lists_go_on() {
    check("- one|", "otwo<Esc>", "- one\n- tw|o");
    check("- one|", "Otwo<Esc>", "- tw|o\n- one");
    check("- [x] one|", "otwo<Esc>", "- [x] one\n- [ ] tw|o");
    check("- [x] one|", "Otwo<Esc>", "- [ ] tw|o\n- [x] one");
    check("1. one\n2. two|\n3. three", "Ox<Esc>", "1. one\n2. |x\n3. two\n4. three");
    check("- one\n- |", "ox<Esc>", "- one\n- \n- |x");
    check("- one|", "oa<CR>b<Esc>", "- one\n- a\n- |b");
    check("- a|\n- b", "J", "- a| b");
    check("- a\n- b|", ">>", "- a\n  |- b");
    check("- a\n  - b|", "<<", "- a\n|- b");
    check("```\n  a|\n```", "ob<Esc>", "```\n  a\n  |b\n```");
    check("|a\nb", ">>", "  |a\nb");
    check_in("a.py", "if a:\n    b|", "oc<Esc>", "if a:\n    b\n    |c");
    check_in("a.py", "if a:\n    b|", ">>", "if a:\n        |b");
    // Code in a note goes by its own steps, in a quote too.
    check("```js\n|f({\nx\n```", "oa<CR>b<Esc>.", "```js\nf({\n  a\n  b\n  a\n  |b\nx\n```");
    check("```js\n|f({\nx\n```\ny", "Vjj>", "```js\n  |f({\n  x\n```\ny");
    check("```js\n|x\n```", "i<Tab><Esc>.", "```js\n |  x\n```");
    check("> ```py\n> |a\n> ```", ">>", "> ```py\n|>     a\n> ```");
}

#[test]
fn windows_line_endings_stay() {
    for (text, keys, want) in [
        ("|one\r\ntwo\r\n", "dd", "|two\r\n"),
        ("|one\r\ntwo", "jdd", "|one"),
        ("|one\r\ntwo\r\n", "yyp", "one\r\n|one\r\ntwo\r\n"),
        ("|one\r\ntwo\r\n", "J", "one| two\r\n"),
        ("|one\r\ntwo\r\n", "$x", "o|n\r\ntwo\r\n"),
        ("|one\r\ntwo\r\n", "ox<CR>y<Esc>", "one\r\nx\r\n|y\r\ntwo\r\n"),
        ("|one\r\ntwo\r\n", "Ax<Esc>", "one|x\r\ntwo\r\n"),
        ("|one\r\ntwo\r\n", "VgU", "|ONE\r\ntwo\r\n"),
        ("|one\r\ntwo\r\n", "jbx", "|ne\r\ntwo\r\n"),
    ] {
        check(text, keys, want);
    }
}

#[test]
fn undo_goes_by_commands() {
    for burst in [false, true] {
        let mut h = Harness::vim("a.md", "|one two");
        let mut run = |keys: &str| {
            if burst {
                h.burst(keys);
            } else {
                h.keys(keys);
            }
            h.shown()
        };
        assert_eq!(run("cwa<CR>b<Esc>wx"), "a\nb |wo");
        assert_eq!(run("u"), "a\nb |two");
        assert_eq!(run("u"), "|one two");
        // Moving about doesn't lose what can be redone.
        assert_eq!(run("w<C-R>"), "|a\nb two");
        assert_eq!(run("2<C-R>"), "a\nb |wo");
        assert_eq!(run("9u"), "|one two");
    }
    // It goes to where the change starts, above the cursor too.
    for (keys, want) in [("jVGdu", "a\n|b c\nd"), ("jwdggu", "|a\nb c\nd"), ("jwdbu", "a\n|b c\nd"), ("jwddu", "a\nb |c\nd"), ("jwvG>u", "a\nb |c\nd")] {
        let mut h = Harness::vim("a.md", "|a\nb c\nd");
        h.keys(keys);
        assert_eq!(h.shown(), want, "{keys}");
    }
}

#[test]
fn undo_buttons_and_shortcuts_share_vims_history() {
    let mut h = Harness::vim("a.md", "|one two three");
    h.with_toolbar = true;
    h.keys("dwx");
    assert_eq!(h.shown(), "|wo three");
    h.click_history(HistoryAction::Undo);
    assert_eq!(h.note.text, "two three");
    h.keys("u");
    assert_eq!(h.note.text, "one two three");
    h.click_history(HistoryAction::Redo);
    assert_eq!(h.shown(), "|two three");
    // The cursor goes where the change began, as with Vim's own key.
    h.keys("wixy<Esc>gg");
    h.click_history(HistoryAction::Undo);
    h.keys("gg");
    h.click_history(HistoryAction::Redo);
    assert_eq!(h.shown(), "two |xythree");
    h.keys("ugg");
    // Ctrl+Z while typing too.
    h.keys("iab");
    assert_eq!(h.note.text, "abtwo three");
    h.key(Modifiers::COMMAND, Key::Z);
    assert_eq!(h.note.text, "two three");
    h.keys("c<Esc>u");
    assert_eq!(h.note.text, "two three");
}

#[test]
fn up_and_down_go_by_lines_or_rows() {
    let long = "word ".repeat(60);
    let text = format!("|{long}\nab");
    let mut h = Harness::vim("a.md", &text);
    h.keys("wwj");
    assert_eq!(h.editor.selection.start, long.chars().count() + 1 + 1);
    h.keys("k");
    assert_eq!(h.editor.selection.start, 10, "back at the same place");
    h.keys("gj");
    let below = h.editor.selection.start;
    assert!((50..200).contains(&below), "a row down, at {below}");
    h.keys("gk");
    assert_eq!(h.editor.selection.start, 10);
    h.keys("gjg0");
    let start = h.editor.selection.start;
    h.keys("gkg$");
    assert_eq!(h.editor.selection.start, start - 1);
    // As Settings asks.
    h.settings.vim_rows = true;
    h.keys("0wwj");
    assert_eq!(h.editor.selection.start, below);
    // An operator still takes whole lines.
    h.keys("dj");
    assert_eq!(h.note.text, "");
}

#[test]
fn views_scroll_with_the_cursor() {
    let text = format!("|{}", (0..200).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n"));
    let mut h = Harness::vim("a.md", &text);
    let line = |h: &Harness| h.note.text[..commands::byte_at(&h.note.text, h.editor.selection.start)].matches('\n').count();
    let y = |h: &Harness| {
        let (pos, galley) = h.text("line 0");
        pos.y + galley.pos_from_cursor(CCursor::new(h.editor.selection.start)).center().y
    };
    h.keys("<C-D>");
    let half = line(&h);
    assert!((8..25).contains(&half), "{half}");
    h.keys("<C-F>");
    let page = line(&h);
    assert!(page > half + 15, "{page}");
    h.keys("<C-B><C-U>");
    assert_eq!(line(&h), 0);
    h.keys("G");
    assert_eq!(line(&h), 199);
    assert!(y(&h) < 600.0, "{}", y(&h));
    h.keys("100Gzz");
    assert_eq!(line(&h), 99);
    assert!((250.0..350.0).contains(&y(&h)), "{}", y(&h));
    h.keys("zt");
    assert!(y(&h) < 60.0, "{}", y(&h));
    let top = line(&h);
    h.keys("3<C-E>");
    assert_eq!(line(&h), top + 3, "the cursor stays in view");
    h.keys("L");
    let bottom = line(&h);
    h.keys("H");
    assert!(bottom - line(&h) > 15);
    h.keys("99<C-Y>L");
    assert!(line(&h) < 40, "{}", line(&h));
    // All in one frame, each still finds the view where the last one put it.
    h.keys("G").keys("80Gzt9<C-Y>L");
    let at = line(&h);
    h.keys("G").burst("80Gzt9<C-Y>L");
    assert_eq!(line(&h), at);
    assert!((95..105).contains(&at), "{at}");
}

#[test]
fn searching_marks_the_matches() {
    let mut h = Harness::vim("a.md", "|one two one Two");
    h.keys("/two");
    assert_eq!(h.shown(), "one |two one Two");
    h.keys("<CR>n");
    assert_eq!(h.shown(), "one two one |Two");
    let marked = |h: &Harness| h.editor.layout.as_ref().map(|l| l.needle.text.clone()).unwrap_or_default();
    assert_eq!(marked(&h), "two");
    h.keys("<Esc>");
    assert_eq!(marked(&h), "");
    // A capital asks for one.
    h.keys("0/Two<CR>");
    assert_eq!(h.shown(), "one two one |Two");
    check("|one\ntwo three", "/three<CR>x", "one\ntwo |hree");
    check("|one\ntwo three", "d/three<CR>", "|three");
}

#[test]
fn the_find_bar_and_escape() {
    let mut h = Harness::vim("a.md", "|one two");
    // Ctrl+F is Vim's here; Settings can leave it to the app.
    h.keys("<C-F>");
    assert!(!h.editor.find.open);
    h.settings.vim_ctrl_keys = false;
    h.key(Modifiers::COMMAND, Key::F);
    h.settle();
    assert!(h.editor.find.open);
    focus_body(&mut h.editor);
    h.settle();
    h.keys("v");
    // Escape leaves the selection first, then closes the bar.
    h.keys("<Esc>");
    assert!(h.editor.find.open);
    h.keys("<Esc>");
    assert!(!h.editor.find.open);
    assert!(h.editor.focused);
}

#[test]
fn selections_made_otherwise_are_visual_mode() {
    use crate::notes::vim::Mode;
    let mut h = Harness::vim("a.md", "|one two");
    h.keys("<S-Right><S-Right>");
    assert_eq!((h.mode(), h.shown().as_str()), (Mode::Visual, "|on|e two"));
    h.keys("e");
    assert_eq!(h.shown(), "|one| two");
    h.keys("d");
    assert_eq!(h.shown(), "| two");
    set_selection(&mut h.editor, 1..3);
    h.frame(Vec::new(), Modifiers::NONE);
    h.keys("x");
    assert_eq!(h.shown(), " |o");
}

#[test]
fn clicks_put_the_cursor_on_a_character() {
    let mut h = Harness::vim("a.md", "|one\n\ntwo");
    let (pos, galley) = h.text("one");
    let at = pos + galley.pos_from_cursor(CCursor::new(3)).center().to_vec2() + egui::vec2(40.0, 0.0);
    for pressed in [true, false] {
        h.frame(
            vec![Event::PointerMoved(at), Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE }],
            Modifiers::NONE,
        );
    }
    h.settle();
    assert_eq!(h.shown(), "on|e\n\ntwo");
    h.keys("x");
    assert_eq!(h.shown(), "o|n\n\ntwo");
}

#[test]
fn what_was_typed_is_repeated() {
    check("|a\nb", "ox<BS>y z<Esc>j.", "a\ny z\nb\ny |z");
    check("- a|", "ob<CR>c<Esc>.", "- a\n- b\n- c\n- b\n- |c");
    check("|a b c", "cwx<Esc>w.w.", "x x |x");
    // Only what came after the caret moved.
    check("|one two", "iab<Right>c<Esc>$.", "abocne tw|co");
    let mut h = Harness::vim("a.md", "|one two");
    h.keys("cw");
    h.frame(vec![Event::Paste("six".into())], Modifiers::NONE);
    h.keys("<Esc>w.");
    assert_eq!(h.shown(), "six si|x");
}

#[test]
fn a_pair_of_letters_leaves_insert_mode() {
    use crate::notes::vim::Mode;
    for burst in [false, true] {
        let mut h = Harness::vim("a.md", "|one");
        h.settings.vim_escape = "jk".into();
        if burst {
            h.burst("iajkx");
        } else {
            h.keys("iajkx");
        }
        assert_eq!((h.shown().as_str(), h.mode()), ("|one", Mode::Normal));
        h.keys("ij");
        h.rest();
        h.keys("k");
        assert_eq!((h.shown().as_str(), h.mode()), ("jk|one", Mode::Insert));
    }
}

#[test]
fn the_same_letter_twice_leaves_insert_mode() {
    use crate::notes::vim::Mode;
    for burst in [false, true] {
        for (keys, want, mode) in [
            ("ajj", "|one", Mode::Normal),
            ("aajj.", "oa|ane", Mode::Normal),
            ("ajajj", "oj|ane", Mode::Normal),
            // Something else came between.
            ("aj<BS>j", "oj|ne", Mode::Insert),
            ("aj<CR>j", "oj\nj|ne", Mode::Insert),
        ] {
            let mut h = Harness::vim("a.md", "|one");
            h.settings.vim_escape = "jj".into();
            if burst {
                h.burst(keys);
            } else {
                h.keys(keys);
            }
            assert_eq!((h.shown().as_str(), h.mode()), (want, mode), "{keys}, burst: {burst}");
        }
    }
}

#[test]
fn keys_after_a_put_wait_for_the_clipboard() {
    let mut h = Harness::vim("a.md", "|one two");
    h.settings.vim_clipboard = true;
    // All in one frame, some of it as one text.
    h.frame([events("P0x"), vec![vec![Event::Text("x$".into())]]].concat().concat(), Modifiers::NONE);
    assert_eq!(h.note.text, "one two");
    // The answer comes after what is waiting, and before new keys.
    h.frame([vec![vec![Event::Paste("six ".into())]], events("x")].concat().concat(), Modifiers::NONE);
    h.settle();
    assert_eq!(h.shown(), "x one t|w");
    // Without an answer the keys go on.
    h.burst("Pix");
    assert_eq!(h.shown(), "x one tx|w");
}

#[test]
fn pastes_follow_the_editors_rules() {
    let plain = Modifiers { shift: true, ..Modifiers::COMMAND };
    let paste = |rel: &str, text: &str, keys: &str, held| {
        crate::clipboard::COPIED.set(Some(("<b>six</b> | x".into(), "six | x".into())));
        let mut h = Harness::vim(rel, text);
        h.answered(keys, "six | x", held);
        h.shown()
    };
    assert_eq!(paste("a.md", "|one", "", Modifiers::NONE), "o**six** | |xne");
    assert_eq!(paste("a.md", "|one", "\"+P", Modifiers::NONE), "**six** | |xone");
    assert_eq!(paste("a.md", "|one", "", plain), "osix | |xne");
    // In a table's cell.
    assert_eq!(paste("a.md", "|| a |\n| --- |", "ll", Modifiers::NONE), "| a**six** \\| |x |\n| --- |");
    assert_eq!(paste("a.txt", "|one", "", Modifiers::NONE), "osix | |xne");
    // No more than a document can have.
    let mut h = Harness::vim("a.md", &format!("|{}", "a".repeat(1000)));
    h.keys("yy2999p");
    assert_eq!(h.note.text.len(), 1000);
    h.keys("2p");
    assert_eq!(h.note.text.len(), 3002);
    // The line breaks count.
    for (room, puts) in [(1000, false), (1001, false), (1002, true)] {
        let max = crate::notes::store::MAX_EDIT_BYTES as usize;
        let mut h = Harness::vim("a.txt", &format!("|{}\n{}", "a".repeat(1000), "b".repeat(max - 1001 - room)));
        h.keys("yyp");
        assert_eq!(h.note.text.len(), if puts { max - room + 1001 } else { max - room }, "{room}");
    }
}

#[test]
fn a_search_does_not_outlive_its_text() {
    let mut h = Harness::vim("a.md", "one\ntwo\nthre|e");
    h.keys("/tw");
    h.note.text = "on".into();
    h.editor.text_replaced(1..1, "one\ntwo\nthree", &[], "on");
    h.keys("<Esc>");
    assert_eq!(h.shown(), "o|n");
}

#[test]
fn the_clipboard_register() {
    let mut h = Harness::vim("a.md", "|one two");
    let copied = |h: &Harness| {
        h.commands.iter().find_map(|c| match c {
            egui::OutputCommand::CopyText(t) => Some(t.clone()),
            _ => None,
        })
    };
    for events in events("\"+yw") {
        h.frame(events, Modifiers::NONE);
    }
    assert_eq!(copied(&h).as_deref(), Some("one "));
    h.answered("\"+p", "six\n", Modifiers::NONE);
    assert_eq!(h.shown(), "one two\n|six");
    // The system's paste puts too.
    h.answered("", "x", Modifiers::NONE);
    assert_eq!(h.shown(), "one two\ns|xix");
}

#[test]
fn a_put_waits_a_frame_for_the_clipboard() {
    let mut h = Harness::vim("a.md", "|one two");
    h.settings.vim_clipboard = true;
    h.settle();
    let message = |h: &Harness| h.editor.vim.as_ref().unwrap().keys.message().map(str::to_owned);
    h.frame(events("p").concat(), Modifiers::NONE);
    assert!(!settled(&h.editor), "the note isn't as it will be saved yet");
    assert_eq!(message(&h), None);
    // Without text on the clipboard there is no answer.
    h.frame(Vec::new(), Modifiers::NONE);
    assert!(settled(&h.editor) && h.note.text == "one two");
    assert_eq!(message(&h).as_deref(), Some("There is no text on the clipboard"));
    h.frame(events("x").concat(), Modifiers::NONE);
    assert_eq!((h.note.text.as_str(), message(&h)), ("ne two", None));
    // An answer isn't for a note opened since.
    h.frame(events("p").concat(), Modifiers::NONE);
    h.note = OpenNote { rel: "b.md".into(), title: None, text: "b".into(), saved_hash: hash_str("b"), last_edit: None, disk_mtime: None, checkpoint: None };
    h.editor.on_note_opened();
    focus_body(&mut h.editor);
    h.frame(vec![Event::Paste("six".into())], Modifiers::NONE);
    h.settle();
    assert_eq!(h.note.text, "b");
    h.answered("p", "six", Modifiers::NONE);
    assert_eq!(h.note.text, "bsix");
}

#[test]
fn escape_after_an_input_methods_text_leaves_insert_mode() {
    use crate::notes::vim::Mode;
    let preedit = |text: &str| Event::Ime(egui::ImeEvent::Preedit { text: text.into(), active_range_chars: None });
    let escape = || events("<Esc>").concat();
    for markdown in [false, true] {
        let mut h = Harness::vim("a.md", "|one");
        h.settings.editor_markdown = markdown;
        h.settle();
        h.keys("i");
        h.frame(vec![preedit("に")], Modifiers::NONE);
        h.frame([vec![Event::Ime(egui::ImeEvent::Commit("日".into()))], escape()].concat(), Modifiers::NONE);
        h.settle();
        assert_eq!((h.note.text.as_str(), h.mode()), ("日one", Mode::Normal), "Markdown: {markdown}");
        // What drops the method's own text is for the method.
        h.keys("i");
        h.frame(vec![preedit("に")], Modifiers::NONE);
        h.frame([vec![preedit("")], escape()].concat(), Modifiers::NONE);
        h.settle();
        assert_eq!((h.note.text.as_str(), h.mode()), ("日one", Mode::Insert), "Markdown: {markdown}");
    }
}

#[test]
fn turned_off_in_insert_mode_typing_has_steps_again() {
    for markdown in [false, true] {
        let mut h = Harness::vim("a.md", "|one");
        h.settings.editor_markdown = markdown;
        h.settle();
        h.keys("ia");
        h.settings.vim_mode = false;
        h.settle();
        h.keys("b");
        h.rest();
        h.keys("c");
        h.rest();
        assert_eq!(h.note.text, "abcone");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "abone", "Markdown: {markdown}");
    }
}

#[test]
fn the_other_editor_goes_on_in_insert_mode() {
    use crate::notes::vim::Mode;
    for (markdown, typed) in [(false, ""), (true, ""), (false, "a"), (true, "a")] {
        let mut h = Harness::vim("a.md", "|one");
        h.settings.editor_markdown = markdown;
        h.settle();
        h.keys("i").keys(typed);
        h.settings.editor_markdown = !markdown;
        h.settle();
        assert_eq!(h.mode(), Mode::Insert);
        // What is typed there is one step.
        h.keys("bc ");
        h.rest();
        h.keys("d<Esc>");
        assert_eq!(h.note.text, format!("{typed}bc done"), "Markdown: {markdown}");
        h.keys("u");
        assert_eq!(h.note.text, format!("{typed}one"), "Markdown: {markdown}");
    }
}

#[test]
fn another_note_starts_in_normal_mode_or_as_settings_ask() {
    use crate::notes::vim::Mode;
    let mut h = Harness::vim("a.md", "|one two");
    h.keys("ywix");
    let open = |h: &mut Harness| {
        h.note = OpenNote { rel: "b.md".into(), title: None, text: "b".into(), saved_hash: hash_str("b"), last_edit: None, disk_mtime: None, checkpoint: None };
        h.editor.on_note_opened();
        focus_body(&mut h.editor);
        h.settle();
    };
    open(&mut h);
    assert_eq!(h.mode(), Mode::Normal);
    // Registers stay, undo doesn't reach the other note.
    h.keys("P");
    assert_eq!(h.note.text, "one b");
    h.keys("uuuu");
    assert_eq!(h.note.text, "b");
    h.settings.vim_start_insert = true;
    h.settle();
    open(&mut h);
    assert_eq!(h.mode(), Mode::Insert);
    // A note just made is for typing in.
    h.settings.vim_start_insert = false;
    h.settle();
    open(&mut h);
    assert_eq!(h.mode(), Mode::Normal);
    start_writing(&mut h.editor, 0);
    h.settle();
    assert_eq!(h.mode(), Mode::Insert);
    // Keys that came by then are typed.
    open(&mut h);
    start_writing(&mut h.editor, 1);
    h.burst("x<Esc>");
    assert_eq!((h.shown().as_str(), h.mode()), ("b|x", Mode::Normal));
}

#[test]
fn the_first_note_made_after_a_start_is_for_typing_in() {
    use crate::notes::vim::Mode;
    let mut h = Harness::document("a.md", "one");
    h.editor = EditorState::default();
    h.settings.vim_mode = true;
    start_writing(&mut h.editor, 3);
    h.settle();
    assert_eq!(h.mode(), Mode::Insert);
    // It isn't kept for later while Vim mode is off.
    h.settings.vim_mode = false;
    h.settle();
    start_writing(&mut h.editor, 3);
    h.settle();
    h.settings.vim_mode = true;
    h.settle();
    assert_eq!(h.mode(), Mode::Normal);
}

#[test]
fn a_note_changed_on_disk_keeps_the_mode() {
    use crate::notes::vim::Mode;
    let mut h = Harness::vim("a.md", "|one two");
    let reload = |h: &mut Harness| {
        h.note.text = "three".into();
        h.editor.on_note_reloaded();
        focus_body(&mut h.editor);
        h.settle();
    };
    h.settings.vim_start_insert = true;
    h.settle();
    reload(&mut h);
    assert_eq!(h.mode(), Mode::Normal);
    h.keys("i");
    reload(&mut h);
    assert_eq!(h.mode(), Mode::Insert);
    h.keys("x");
    assert_eq!(h.note.text, "xthree");
}

#[test]
fn tools_work_from_normal_and_visual_mode() {
    let mut h = Harness::vim("a.md", "|one two");
    h.keys("ve");
    h.key(Modifiers::COMMAND, Key::I);
    assert_eq!(h.note.text, "*one* two");
    h.keys("<Esc>u");
    assert_eq!(h.note.text, "one two");
}

#[test]
fn saving_and_what_isnt_covered() {
    let mut h = Harness::vim("a.md", "|one");
    for e in events(":w<CR>") {
        h.frame(e, Modifiers::NONE);
    }
    assert!(h.out.save);
    h.keys("qaq");
    assert_eq!(h.shown(), "|one");
}

/// Any keys leave text and caret in order, and undo leads back.
/// Random numbers, the same every time.
pub(in crate::notes::editor) struct Dice(u64);

impl Dice {
    pub(in crate::notes::editor) fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub(in crate::notes::editor) fn roll(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    /// So many keys.
    pub(in crate::notes::editor) fn keys(&mut self, n: usize) -> String {
        (0..n).map(|_| KEYS[self.roll(KEYS.len())]).collect()
    }
}

const KEYS: &[&str] = &[
    "h", "j", "k", "l", "w", "b", "e", "0", "$", "gg", "G", "{", "}", "gj", "gk", "x", "X", "dd", "dw", "cw", "cc", "D", "C", "J", "p", "P",
    "yy", "yiw", "o", "O", "i", "a", "I", "A", "<Esc>", "<Esc>", "<CR>", "<Tab>", "<BS>", "v", "V", "d", "c", ">>", "<<", ">", "<", "~", "g~~",
    ".", "u", "<C-R>", "2", "3", "ci(", "dap", "yip", "ff", "t ", ";", "/o<CR>", "n", "N", "r-", "s", "gUw", "é", "- ", "*a*", "_", "`", "**", "https://a.b/", "**.", "zz", "<C-D>", "<C-Y>", "H",
];

#[test]
fn any_keys_can_be_undone() {
    let mut dice = Dice::new(7);
    for (rel, text) in [
        ("a.md", "|# Title\n\n- one\n  - two (three)\n1. a\n2. b\n\n```js\ncode {\n```\n| a | b |\n| --- | --- |\n| 1 | 2 |\n"),
        ("a.md", "|# Čaj\r\n\r\n- [ ] one\r\n- [x] two 👩‍👩‍👧\r\n\r\nlast"),
        ("a.py", "|if a:\n    b(c)\n\n    d\n"),
        ("a.tex", "|\\begin{itemize}\n\\item one\n\\end{itemize}"),
        ("a.md", "|"),
    ] {
        for _ in 0..25 {
            let mut h = Harness::vim(rel, text);
            let keys = dice.keys(30);
            if dice.roll(2) == 0 {
                h.burst(&keys);
            } else {
                h.keys(&keys);
            }
            let (len, at) = (h.note.text.chars().count(), h.editor.selection.clone());
            assert!(at.start <= at.end && at.end <= len, "{keys}: {at:?} of {len}");
            assert!(h.editor.focused, "{keys}");
            h.keys("<Esc><Esc><Esc>999u");
            assert_eq!(h.note.text, text.replacen('|', "", 1), "{keys}");
        }
    }
}

#[test]
fn a_block_stands_on_the_cursor_outside_insert_mode() {
    let block = |at| Some(caret::Mode { shape: caret::Shape::Block, at });
    let mut h = Harness::vim("a.md", "o|ne\ntwo");
    h.settle();
    assert_eq!(h.editor.caret_mode, block(Some(1)));
    // On the last character selected, not after it.
    h.keys("vl");
    assert_eq!((h.shown().as_str(), h.editor.caret_mode), ("o|ne|\ntwo", block(Some(2))));
    h.keys("Vj");
    assert_eq!(h.editor.caret_mode, block(Some(6)));
    h.keys("<Esc>i");
    assert_eq!(h.editor.caret_mode, None, "typing has the caret chosen in Settings");
    h.keys("<Esc>");
    h.settings.vim_mode = false;
    h.frame(Vec::new(), Modifiers::NONE);
    assert_eq!(h.editor.caret_mode, None);
}

#[test]
fn a_put_answered_without_the_keyboard_is_given_up() {
    for markdown in [true, false] {
        let mut h = Harness::vim("a.md", "|one two");
        h.settings.editor_markdown = markdown;
        h.settings.vim_clipboard = true;
        h.settle();
        h.frame(events("p").concat(), Modifiers::NONE);
        assert!(!settled(&h.editor));
        h.ctx.memory_mut(|m| m.focused().map(|id| m.surrender_focus(id)));
        h.frame(vec![Event::Paste("six".into())], Modifiers::NONE);
        h.frame(Vec::new(), Modifiers::NONE);
        assert!(settled(&h.editor), "Markdown: {markdown}: the note can be left");
        assert_eq!(h.note.text, "one two");
        assert_eq!(h.editor.vim.as_ref().unwrap().keys.message(), None);
        focus_body(&mut h.editor);
        h.settle();
        h.answered("p", "six", Modifiers::NONE);
        assert_eq!(h.note.text, "osixne two");
    }
}
