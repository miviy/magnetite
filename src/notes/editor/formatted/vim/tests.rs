//! Vim mode in formatted editing, through real input events. What the keys
//! mean is tested with the engine (`notes::vim`).

use super::super::tests::{copy_elsewhere, press, H, PLAIN};
use super::*;
use crate::notes::{
    editor::{jump_to, tests::vim_mode::{events, Dice}},
    vim::Mode,
};

/// What shows the cursor in a note's text: `|`, or `^` around tables.
fn mark(text: &str) -> char {
    if text.contains('^') { '^' } else { '|' }
}

impl H {
    /// Vim mode on `text`, with a [`mark`] before the character the cursor is
    /// on.
    fn vim(text: &str) -> Self {
        let mark = mark(text);
        let at = text.find(mark).expect("a cursor");
        let chars = text[..at].chars().count();
        let mut h = Self::new(&text.replacen(mark, "", 1));
        h.settings.vim_mode = true;
        h.frame(Vec::new());
        jump_to(&mut h.ed, chars);
        h.settle()
    }

    fn settle(mut self) -> Self {
        self.wait();
        self
    }

    fn wait(&mut self) {
        for _ in 0..300 {
            self.frame(Vec::new());
            if !self.f().queued() {
                // Typing is laid out in the frame after it.
                self.frame(Vec::new());
                return;
            }
        }
        panic!("input is still waiting");
    }

    /// A key a frame.
    fn keys(&mut self, keys: &str) -> &mut Self {
        for events in events(keys) {
            self.frame(events);
        }
        self.wait();
        self
    }

    /// Every key in one frame.
    fn burst(&mut self, keys: &str) -> &mut Self {
        self.frame(events(keys).concat());
        self.wait();
        self
    }

    /// The note with `|` at the caret, or around what is selected.
    fn shown(&self) -> String {
        self.marked('|')
    }

    fn marked(&self, mark: char) -> String {
        let r = commands::byte_range(&self.note.text, self.ed.selection.clone());
        let t = &self.note.text;
        if r.is_empty() {
            format!("{}{mark}{}", &t[..r.start], &t[r.start..])
        } else {
            format!("{}{mark}{}{mark}{}", &t[..r.start], &t[r.clone()], &t[r.end..])
        }
    }

    fn engine(&self) -> &crate::notes::vim::Vim {
        &self.ed.vim.as_ref().expect("Vim mode").keys
    }
}

/// The keys give the same whether they come one a frame or all at once.
#[track_caller]
fn check(text: &str, keys: &str, want: &str) {
    for burst in [false, true] {
        let mut h = H::vim(text);
        if burst {
            h.burst(keys);
        } else {
            h.keys(keys);
        }
        assert_eq!(h.marked(mark(want)), want, "{keys} on {text:?}, burst: {burst}");
        assert!(h.ed.focused, "{keys} loses the focus, burst: {burst}");
    }
}

#[test]
fn keys_are_commands_until_insert_mode() {
    let mut h = H::vim("|one two");
    assert_eq!(h.engine().mode(), Mode::Normal);
    h.keys("wx");
    assert_eq!(h.shown(), "one |wo");
    h.keys("i");
    assert_eq!(h.engine().mode(), Mode::Insert);
    h.keys("wx");
    assert_eq!(h.shown(), "one wx|wo");
    h.keys("<Esc>");
    assert_eq!((h.shown().as_str(), h.engine().mode()), ("one w|xwo", Mode::Normal));
    h.keys("<Esc><Esc>");
    assert!(h.ed.focused);
    h.keys("x");
    assert_eq!(h.shown(), "one w|wo");
}

#[test]
fn undo_goes_to_where_the_change_starts() {
    for (keys, want) in [("jVGdu", "- a\n- ^b c\n\nd"), ("jwdggu", "- ^a\n- b c\n\nd"), ("jwdbu", "- a\n- ^b c\n\nd"), ("jwddu", "- a\n- b ^c\n\nd")] {
        check("- ^a\n- b c\n\nd", keys, want);
    }
}

#[test]
fn styles_and_links_stay_whole() {
    check("|one **two** three", "wcwfour<Esc>", "one **fou|r** three");
    check("|one **two** three", "wdw", "one |three");
    // At the start of a style the caret is before its marks.
    check("one **|two** three", "x", "one |**wo** three");
    check("one **|two** three", "ywP", "one **two|** **two** three");
    check("|a [[Note]] b", "wx", "a |[[ote]] b");
    check("|one *two* three", "wyiwA <C-R>", "one *two* three |");
    check("one |*two* three", "yiw$p", "one *two* three*tw|o*");
}

#[test]
fn whole_lines_work_on_the_markdown() {
    check("# Tit|le\n\n- a\n- b", "dd", "|\n- a\n- b");
    check("# Tit|le\n- a\n- b", "ddp", "- a\n# |Title\n- b");
    check("- a\n- |b\n- c", "ddkP", "- |b\n- a\n- c");
    check("1. a\n2. |b\n3. c", "dd", "1. a\n2. |c");
    check("1. |a\n2. b\n3. c", "dd", "1. |b\n2. c");
    check("1. |a\n2. b\n3. c", "yyp", "1. a\n2. |a\n3. b\n4. c");
    check("- [ ] |one\n- [x] two", "yyjp", "- [ ] one\n- [x] two\n- [ ] |one");
    check("- |one\n- two", "ccnew<Esc>", "- ne|w\n- two");
    check("|a\nb\nc\nd", "jdj", "a\n|d");
    check("|a\nb\nc\nd", "Vjd", "|c\nd");
    check("|a\nb", "yyG3p", "a\nb\n|a\na\na");
}

#[test]
fn new_lines_go_on_as_enter_does() {
    check("- |one", "otwo<Esc>", "- one\n- tw|o");
    check("- [x] |one", "otwo<Esc>", "- [x] one\n- [ ] tw|o");
    check("- one\n- |two", "Onew<Esc>", "- one\n- ne|w\n- two");
    check("1. |one\n2. two", "onew<Esc>", "1. one\n2. ne|w\n3. two");
    check("|a\n$$\nx\n$$\nb", "jonew<Esc>", "a\n$$\nx\n$$\nne|w\nb");
    check("|a\n$$\nx\n$$\nb", "jOnew<Esc>", "a\nne|w\n$$\nx\n$$\nb");
    // Typed a letter at a time, `- ` makes a list.
    assert_eq!(H::vim("|one").keys("o- two<CR>three<Esc>").shown(), "one\n- two\n- thre|e");
    assert_eq!(H::vim("|one\n\ntwo").keys("ja- a<CR>b<Esc>j0x").shown(), "one\n- a\n- b\n|wo");
}

#[test]
fn what_was_typed_is_repeated() {
    let mut h = H::vim("|\n\n");
    assert_eq!(h.keys("i- a <Esc>jj.").shown(), "- a \n\n- a| ");
    check("|a\nb", "A x<Esc>j.", "a x\nb |x");
    check("|a b", "cwxy<BS>z<Esc>w.", "xz x|z");
    // Also when only a picture is left beside the word.
    check("|b![](a.png)\nzz", "cwxy<Esc>G0.", "xy\n![](a.png)\nx|y");
    check("![](a.png)|b\nzz", "a<BS>def<Esc>", "![](a.png)\nde|f\nzz");
    check("![](a.png)|b\nzz", "a<BS><CR>d<Esc>", "![](a.png)\n\n|d\nzz");
    // A line break in place of the word parts them, no more.
    check("![](a.png)|b\nzz", "r<CR>", "![](a.png)\n|\nzz");
    check("|b![](a.png)\nzz", "r<CR>", "\n|![](a.png)\nzz");
    check("zz\n![](a.png)a|b", "kyyjviwp", "zz\n![](a.png)\n|zz\n");
    check("zz\na|b![](a.png)", "kyyjviwp", "zz\n\n|zz\n![](a.png)");
    check("- |a\n- b", "o<Tab>in<Esc>j.", "- a\n  - in\n- b\n  - i|n");
    check("|one two\nthree", "dwj.", "two\n|");
    check("|a", "3ix<Esc>", "xx|xa");
}

#[test]
fn tables_are_cells() {
    const TABLE: &str = "| a | b |\n| --- | --- |\n| c1 | d1 |\n| c2 | d2 |";
    // `TABLE` with `to` in place of `cell`.
    let with = |cell: &str, to: &str| TABLE.replacen(cell, to, 1);
    // Down goes to the cell below, along to the next one.
    check(&with("d1", "^d1"), "j", &with("d2", "^d2"));
    check(&with("d1", "^d1"), "gg", &with("a ", "^a "));
    check(&with("c1", "^c1"), "w", &with("d1", "^d1"));
    // Commands on characters stay in it.
    check(&with("d1", "^d1"), "cwnew<Esc>", &with("d1", "ne^w"));
    check(&with("d1", "^d1"), "x", &with("d1", "^1"));
    // On lines they take its row.
    check(&with("d1", "^d1"), "dd", "| a | b |\n| --- | --- |\n| c2 | ^d2 |");
    check(&with("c1", "^c1"), "yyp", "| a | b |\n| --- | --- |\n| c1 | d1 |\n| ^c1 | d1 |\n| c2 | d2 |");
    check(&with("d1", "^d1"), "onew<Esc>", "| a | b |\n| --- | --- |\n| c1 | d1 |\n|  | ne^w |\n| c2 | d2 |");
    check(&with("c1", "^c1"), "Vjd", "| ^a | b |\n| --- | --- |");
    check(&with("d1", "^d1"), "Vcnew<Esc>", "| a | b |\n| --- | --- |\n| ne^w |  |\n| c2 | d2 |");
    check(&with("d1", "^d1"), "VU", "| a | b |\n| --- | --- |\n| ^C1 | D1 |\n| c2 | d2 |");
    check(&with("d1", "^d1"), "VUj.", "| a | b |\n| --- | --- |\n| C1 | D1 |\n| ^C2 | D2 |");
    // The header stays while there are rows, and from outside it goes whole.
    check(&with("b ", "^b "), "dd", &with("b ", "^b "));
    check(&format!("^x\n\n{TABLE}\n\ny"), "Vjjjd", "^\ny");
    // So does a selection that leaves it, as it shows.
    check(&format!("x\n\n{}\n\ny", with("c2", "^c2")), "Vjjd", "x\n^");
    check(&format!("x\n\n{}\n\ny", with("c1", "^c1")), "Vjjy", &format!("x\n\n{}\n\ny", with("a ", "^a ")));
    check(&format!("x\n\n{}\n\ny", with("c1", "^c1")), "dj", "x\n\n| a | b |\n| --- | --- |\n^\ny");
}

#[test]
fn code_and_what_surrounds_it() {
    check("a\n```\n|one\ntwo\n```\nb", "dd", "a\n```\n|two\n```\nb");
    check("a\n```\n|one\ntwo\n```\nb", "yyp", "a\n```\none\n|one\ntwo\n```\nb");
    check("a\n```\n|one\ntwo\n```\nb", "j>>", "a\n```\none\n    |two\n```\nb");
    check("a\n```\n|one\ntwo\n```\nb", "otre<Esc>", "a\n```\none\ntr|e\ntwo\n```\nb");
    check("a\n```\n|one\ntwo\n```\nb", "J", "a\n```\none| two\n```\nb");
    // From outside it goes whole.
    check("|a\n```\none\ntwo\n```\nb", "Vjjd", "|b");
    check("|a\n```\none\n```\nb", "dG", "|");
}

/// Its lines are indented as typing in it does, by its language.
#[test]
fn code_is_indented_as_typing_in_it_does() {
    let js = "```js\n|f({\nx\n```";
    check(js, "oa<CR>b<Esc>.", "```js\nf({\n  a\n  b\n  a\n  |b\nx\n```");
    check(js, "Oa<Esc>", "```js\n|a\nf({\nx\n```");
    check(js, "j>>.", "```js\nf({\n    |x\n```");
    check(js, "Vj>.", "```js\n    |f({\n    x\n```");
    check(js, "j2>><<", "```js\nf({\n|x\n```");
    check(js, "i<Tab><Esc>j.", "```js\n  f({\n | x\n```");
    check(js, "A<CR>if x:<CR><BS>y<Esc>", "```js\nf({\n  if x:\n|y\nx\n```");
    check(js, "jA<CR><CR><CR>z<Esc>", "```js\nf({\nx\n```\n|z");
    check("- a\n  ```js\n  |b\n  ```", ">>", "- a\n  ```js\n    |b\n  ```");
    check("> ```py\n> |a:\n> ```", "ob<Esc>", "> ```py\n> a:\n>     |b\n> ```");
    check("> ```py\n> |a\n> ```", ">>", "> ```py\n|>     a\n> ```");
}

/// A long line of code scrolls sideways with the cursor, which keeps its
/// column meanwhile.
#[test]
fn the_cursor_stays_in_sight_in_code_wider_than_the_page() {
    let long = "word ".repeat(80);
    let mut h = H::vim(&format!("```\n|{long}\nshort\n{long}\n```\nb"));
    let shown = |h: &H| {
        let field = &h.f().geo[0].fields[0];
        let x = field.galley.pos_from_cursor(CCursor::new(h.f().sel.head().at)).left() - h.f().code_x[0];
        (0.0..=field.view.expect("code").width()).contains(&x)
    };
    h.keys("$");
    assert!(h.f().code_x[0] > 100.0 && shown(&h));
    h.keys("0");
    assert_eq!(h.f().code_x, [0.0]);
    let col = |h: &H| h.engine().cursor;
    h.keys("300l");
    let (at, scrolled) = (col(&h), h.f().code_x[0]);
    assert!(at.col == 300 && scrolled > 100.0 && shown(&h));
    h.keys("j");
    assert!(h.f().code_x[0] < scrolled && shown(&h));
    h.keys("j");
    assert_eq!((col(&h).line, col(&h).col), (at.line + 2, 300));
    assert!(shown(&h));
    h.keys("kk");
    assert_eq!(col(&h), at);
    // The cursor of a selection that leaves the block doesn't leave it.
    h.keys("Vjjj");
    assert!(matches!(h.f().sel.focus, Focus::Span(_)));
}

/// The list of languages has the keys while it is open.
#[test]
fn keys_go_to_the_list_of_languages() {
    let mut h = H::vim("```js\n|x\n```");
    let Deco::Code(c) = &h.f().geo[0].deco else { panic!("code") };
    let button = h.f().origin + c.frame.all.min.to_vec2() + vec2(30.0, 12.0);
    h.click_at(button);
    assert!(h.f().languages.is_some() && !h.ed.focused);
    h.typed("rust");
    h.key(Modifiers::NONE, Key::Enter);
    h.wait();
    assert_eq!(h.note.text, "```rust\nx\n```");
    assert!(h.ed.focused && h.engine().mode() == Mode::Normal);
    h.keys("x");
    assert_eq!(h.note.text, "```rust\n\n```");
}

#[test]
fn dividers_and_pictures_are_one_character() {
    check("|a\n\n---\n\nb", "jjdd", "a\n\n|\nb");
    check("|a\n---\nb", "jx", "a\n|b");
    check("|a\n---\nb", "jyyP", "a\n|---\n---\nb");
    check("|a\n---\nb", "jonew<Esc>", "a\n---\nne|w\nb");
}

#[test]
fn visual_mode_over_lines() {
    check("one\ntw|o\nthree", "vjd", "one\ntw|e");
    check("|one\ntwo\nthree", "vjy", "|one\ntwo\nthree");
    check("|one\ntwo\nthree", "wvjeU", "one\n|TWO\nTHREE");
    let mut h = H::vim("|one\ntwo\nthree");
    h.keys("lvj");
    assert_eq!((h.engine().mode(), h.shown().as_str()), (Mode::Visual, "o|ne\ntw|o\nthree"));
    h.keys("V");
    assert_eq!(h.shown(), "|one\ntwo|\nthree");
    h.keys("<Esc>");
    assert_eq!((h.engine().mode(), h.shown().as_str()), (Mode::Normal, "one\nt|wo\nthree"));
}

#[test]
fn undo_goes_by_commands() {
    let mut h = H::vim("|one two\n- three");
    h.keys("dwji- x<Esc>jddu");
    assert!(h.note.text.contains("three"), "{:?}", h.note.text);
    h.keys("uu");
    assert_eq!(h.shown(), "|one two\n- three");
    h.keys("<C-R>");
    assert_eq!(h.shown(), "|two\n- three");
    // A whole insert is one step, with what it turned into a list.
    let mut h = H::vim("|\nend");
    h.keys("i- a<CR>b<Esc>");
    assert_eq!(h.note.text, "- a\n- b\nend");
    h.keys("u");
    assert_eq!(h.shown(), "|\nend");
}

#[test]
fn windows_line_endings_stay() {
    check("|a\r\nb\r\nc", "jddP", "a\r\n|b\r\nc");
    check("|a\r\nb", "ox<Esc>", "a\r\n|x\r\nb");
    check("```\r\n|one\r\ntwo\r\n```", "yyjp", "```\r\none\r\ntwo\r\n|one\r\n```");
    check("```\r\n|one\r\ntwo\r\n```", "$j", "```\r\none\r\ntw|o\r\n```");
}

#[test]
fn clicks_and_shift_select() {
    let mut h = H::vim("|one two\nthree");
    let pos = h.field_pos(FieldKey::body(1), vec2(400.0, 5.0));
    h.click_at(pos);
    h.wait();
    // After the end is the last character.
    assert_eq!(h.shown(), "one two\nthre|e");
    h.frame_with(vec![press(Key::ArrowLeft, Modifiers::SHIFT)], Modifiers::SHIFT);
    h.wait();
    assert_eq!(h.engine().mode(), Mode::Visual);
    h.keys("d");
    assert_eq!(h.shown(), "one two\nthr|e");
}

#[test]
fn searching_and_the_find_bar() {
    let mut h = H::vim("|one two\n- **two** x");
    h.keys("/two<CR>");
    assert_eq!(h.shown(), "one |two\n- **two** x");
    h.keys("nx");
    assert_eq!(h.shown(), "one two\n- |**wo** x");
    assert!(h.engine().marked().is_some());
    h.keys("<Esc>");
    assert!(h.engine().marked().is_none());
    assert!(h.ed.focused);
}

#[test]
fn any_keys_can_be_undone() {
    let rounds = std::env::var("VIM_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(25);
    let mut dice = Dice::new(std::env::var("VIM_SEED").ok().and_then(|n| n.parse().ok()).unwrap_or(7));
    for text in [
        "^# Title\n\n- **one**\n  - two (three)\n1. a\n2. b\n\n```js\ncode {\n  more\n```\n| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | *4* |\n",
        "^# Čaj\r\n\r\n- [ ] one\r\n- [x] two 👩‍👩‍👧\r\n\r\n```\r\nx\r\n\r\ny\r\n```\r\nlast",
        "a [[link|here]] and [web](https://a.b) ^`code`\n---\n> quote\n> - x\n\n> ```\n> a\n> ```\n\n    raw\n\n![p](x.png)\n\nz",
        "^| a |\n| --- |",
        "^x ![](a.png) **y** [](b.md)z\n- ![](c.png)*d* e\n\n| f ![](g.png)h |\n| --- |\ni ![](j.png)",
        "^",
    ] {
        for _ in 0..rounds {
            let keys = dice.keys(30);
            let burst = dice.roll(2) == 0;
            let run = std::panic::catch_unwind(|| {
                let mut h = H::vim(text);
                if burst {
                    h.burst(&keys);
                } else {
                    h.keys(&keys);
                }
                let (len, at) = (h.note.text.chars().count(), h.ed.selection.clone());
                assert!(at.start <= at.end && at.end <= len, "{at:?} of {len}");
                assert!(h.ed.focused, "lost the focus");
                h.keys("<Esc><Esc><Esc>999u");
                assert_eq!(h.note.text, text.replacen('^', "", 1));
            });
            assert!(run.is_ok(), "{keys} on {text:?}, burst: {burst}");
        }
    }
}

#[test]
fn select_all_takes_every_line_whole() {
    for text in ["# |Plan", "- one\n- t|wo", "> |a\n\n---"] {
        for (keys, want) in [("d", String::new()), ("yP", text.replace('|', "")), ("chi<Esc>", "hi".into())] {
            let mut h = H::vim(text);
            h.key(Modifiers::COMMAND, Key::A);
            assert_eq!(h.engine().mode(), Mode::VisualLine);
            h.keys(keys);
            assert!(h.note.text.starts_with(&want) || h.note.text.ends_with(&want), "{keys} on {text}: {}", h.note.text);
            assert!(keys != "d" || h.note.text.is_empty(), "{text} became {:?}", h.note.text);
            h.keys("u");
            assert_eq!(h.note.text, text.replace('|', ""), "{keys}");
        }
    }
    // The page's own commands have it too.
    let mut h = H::vim("# |Plan");
    h.key(Modifiers::COMMAND, Key::A);
    h.wait();
    assert_eq!(h.f().sel.focus, Focus::Span(Span::whole(&h.f().doc)));
}

#[test]
fn a_block_stands_on_the_cursor_outside_insert_mode() {
    let block = |at| Some(crate::caret::Mode { shape: crate::caret::Shape::Block, at });
    let mut h = H::vim("# o|ne\n- two");
    assert_eq!(h.ed.caret_mode, block(Some(1)));
    // On the last character selected, not after it.
    h.keys("vl");
    assert_eq!((h.shown().as_str(), h.ed.caret_mode), ("# o|ne|\n- two", block(Some(2))));
    // Over several lines no text field draws it.
    h.keys("j");
    assert_eq!((h.f().sel.focus, h.ed.caret_mode), (Focus::Span(Span::new(Spot::new(FieldKey::body(0), 1), Spot::new(FieldKey::body(1), 3))), block(None)));
    assert_eq!(h.ed.vim.as_ref().unwrap().at, Some(Spot::new(FieldKey::body(1), 2)));
    h.keys("<Esc>i");
    assert_eq!(h.ed.caret_mode, None, "typing has the caret chosen in Settings");
    h.keys("<Esc>");
    h.settings.vim_mode = false;
    h.frame(Vec::new());
    assert_eq!(h.ed.caret_mode, None);
}

#[test]
fn text_that_starts_with_a_number_is_no_item() {
    check("^2024 goals\n- a\n1. b", "ddjp", "- a\n1. b\n^2024 goals");
    check("- a\n^2024 goals\n1. b\n2. c", "dd", "- a\n1. ^b\n2. c");
    check("^2024 goals\n\n1. b", "ddP", "^2024 goals\n\n1. b");
    // An item's number goes on.
    check("3. ^a\n4. b", "dd", "3. ^b");
}

#[test]
fn control_keys_come_before_the_apps() {
    use crate::shortcuts::MAC;
    let text = format!("^one{}", "\n\nline".repeat(60));
    let mut h = H::vim(&text);
    h.keys("<C-F>");
    assert!(!h.ed.find.open);
    assert_ne!(h.marked('^'), text, "a page on");
    // While typing they are the app's.
    let app = |h: &mut H| h.frame(vec![press(Key::F, if MAC { Modifiers::COMMAND } else { Modifiers::COMMAND | Modifiers::CTRL })]);
    h.keys("i");
    app(&mut h);
    assert!(h.ed.find.open);
    h.ed.find.open = false;
    crate::notes::editor::focus_body(&mut h.ed);
    h.wait();
    // And as Settings asks.
    h.keys("<Esc>");
    h.settings.vim_ctrl_keys = false;
    h.wait();
    app(&mut h);
    assert!(h.ed.find.open);
}

/// A key a frame, and in the frame after them the clipboard's answer to a put,
/// or a paste.
fn answer(h: &mut H, keys: &str, event: Event, held: Modifiers) {
    for events in events(keys) {
        h.frame(events);
    }
    h.frame_with(vec![event], held);
    h.wait();
}

#[test]
fn pastes_from_elsewhere_have_their_formatting() {
    for (text, keys, held, want) in [
        ("^one", "", Modifiers::NONE, "o**six** | ^\\*ne"),
        ("^one", "", PLAIN, "osix | ^\\*ne"),
        ("^one", "\"+p", Modifiers::NONE, "o**six** | ^\\*ne"),
        ("^one", "viw", Modifiers::NONE, "**six** | ^\\*"),
        ("| ^a |\n| --- |", "", Modifiers::NONE, "| a**six** \\| ^\\* |\n| --- |"),
        ("```\n^a\n```", "", Modifiers::NONE, "```\nasix | ^*\n```"),
        // Something to look for is only text.
        ("^one six | *", "/", Modifiers::NONE, "one ^six | *"),
    ] {
        let mut h = H::vim(text);
        answer(&mut h, keys, copy_elsewhere("<b>six</b> | *", "six | *"), held);
        assert_eq!(h.marked('^'), want, "{keys} on {text:?}, {held:?}");
    }
}

#[test]
fn what_vim_took_is_put_whole_also_where_pastes_are_plain() {
    let mut h = H::vim("- ^**a** b\n- c");
    h.settings.vim_clipboard = true;
    h.settings.editor_paste_plain = true;
    answer(&mut h, "yyp", Event::Paste("- **a** b\n".into()), Modifiers::NONE);
    assert_eq!(h.note.text, "- **a** b\n- **a** b\n- c");
    // Text from elsewhere isn't.
    answer(&mut h, "p", Event::Paste("*x*".into()), Modifiers::NONE);
    assert_eq!(h.note.text, "- **a** b\n- **a\\*x\\*** b\n- c");
}

#[test]
fn a_put_keeps_to_the_size_a_note_can_have() {
    let mut h = H::vim(&format!("^{}", "a".repeat(1000)));
    h.keys("yy2999p");
    assert_eq!(h.note.text.len(), 1000);
    assert!(h.engine().message().is_some_and(|m| m.contains("too much text")));
    h.keys("2p");
    assert_eq!(h.note.text.len(), 3002);
}

#[test]
fn redo_from_the_toolbar_goes_where_the_change_began() {
    use crate::notes::editor::HistoryAction;
    let mut h = H::vim("^one two\n\nthree");
    h.keys("wixy<Esc>u");
    for ctrl_r in [true, false] {
        h.keys("G");
        if ctrl_r {
            h.keys("<C-R>");
        } else {
            h.ed.history_action = Some(HistoryAction::Redo);
            h.wait();
        }
        assert_eq!(h.marked('^'), "one ^xytwo\n\nthree", "Ctrl+R: {ctrl_r}");
        h.keys("u");
    }
}

#[test]
fn escape_puts_the_painter_down_first() {
    use crate::notes::editor::Painting;
    let mut h = H::vim("**^a** b");
    h.keys("v");
    h.ed.painter.painting = Painting::Once;
    h.keys("<Esc>");
    assert!(!h.ed.painter.on() && h.engine().mode() == Mode::Visual);
    h.keys("<Esc>");
    assert_eq!(h.engine().mode(), Mode::Normal);
    assert!(h.ed.focused);
}

#[test]
fn off_nothing_of_it_runs() {
    let mut h = H::new("one");
    h.keys("x<Esc>");
    assert!(h.ed.vim.is_none() && h.note.text == "onex");
}

#[test]
fn a_note_picked_from_the_suggestions_is_repeated_whole() {
    let mut h = H::vim("|a\nb");
    let root = h.with_notes("vim", &[("Calculus.md", "x")]);
    h.keys("A [[Calc");
    assert!(h.ed.links.choosing());
    h.keys("<CR> x<Esc>");
    assert_eq!(h.note.text, "a [[Calculus]] x\nb");
    h.keys("j.");
    assert_eq!(h.note.text, "a [[Calculus]] x\nb [[Calculus]] x");
    h.keys("uu");
    assert_eq!(h.note.text, "a\nb");
    let _ = std::fs::remove_dir_all(root);
}

/// Markdown can't keep a space at the start of a heading, an item or a cell:
/// it comes back with the new word.
#[test]
fn the_space_after_a_changed_first_word_stays() {
    for before in ["", "# ", "- ", "> ", "1. ", "- [ ] ", "| h | i |\n| --- | --- |\n| ", "| h | i |\n| --- | --- |\n| z | "] {
        let after = if before.contains('|') { " |" } else { "" };
        check(&format!("{before}^cell one{after}"), "cwnew<Esc>", &format!("{before}ne^w one{after}"));
        // Letter by letter, and again with `.`.
        check(&format!("{before}^cell one{after}"), "ea<BS><BS><BS><BS>new<Esc>", &format!("{before}ne^w one{after}"));
        check(&format!("{before}^cell one{after}"), "cwnew<Esc>0.", &format!("{before}ne^w one{after}"));
        check(&format!("{before}^cell one{after}"), "cwnew<Esc>u", &format!("{before}^cell one{after}"));
    }
    check("# |**cell** one", "cwnew<Esc>", "# **ne|w** one");
    // Code and links show theirs.
    check("# ` ^a`", "iX<Esc>", "# ` ^Xa`");
}

#[test]
fn nested_lists_move_and_count_as_with_tab() {
    // An item takes the ones under it along.
    check("1. a\n2. ^b\n    - c\n3. d", ">>", "1. a\n    1. ^b\n        - c\n2. d");
    check("1. a\n2. ^b\n    - c\n3. d", ">><<", "1. a\n2. ^b\n    - c\n3. d");
    check("- a\n- ^b\n- c", "Vj>", "- a\n  - ^b\n  - c");
    check("1. a\n    1. ^b\n    2. c\n2. d", "dd", "1. a\n    1. ^c\n2. d");
    check("1. ^a\n    1. b\n    2. c\n2. d", "yyjp", "1. a\n    1. b\n2. ^a\n    2. c\n3. d");
    // Enter on an empty one goes out a level.
    check("1. a\n    - ^b", "o<CR>x<Esc>", "1. a\n    - b\n2. ^x");
    check("- ^a\n- b", "jA<CR><Tab>x<Esc>u", "- a\n- ^b");
}

/// What is typed in insert mode becomes what it does without Vim mode, and
/// so does what `.` types.
#[test]
fn typing_turns_into_the_same_as_without_vim_mode() {
    for text in [
        "**b** c", "a _b_ c", "one _b_c two", "_b__c", "__init__ and __x___", "`x` ==y==z ~~q~~", "[t](u) v", "- a **b** c", "## a b", "1. [ ] x",
        "a*b*c*", "***x*** _y_", "**a `b*` c**", "(_x_)", "_a_ _b_c_ d", "_b__b__b_",
        "*https://a.test/*", "x *https://a.test/*/b c", "**https://a.test**, b", "*see https://a.test/b*c d", "a *see https://a.test/*.js b",
        "**see https://a.test/**.js", "**see https://a.test/**. So", "a _b https://a.test/_?c=d", "**https://a.test**.b*c*", "_b_.c", "# a ## b #",
    ] {
        let mut plain = H::new("");
        for c in text.chars() {
            plain.typed(&c.to_string());
        }
        // Characters that could be marks may be written in other ways.
        let read = |h: &H| h.note.text.replace('\\', "");
        let want = read(&plain);
        for burst in [false, true] {
            let mut h = H::vim("|");
            let keys = format!("i{text}<Esc>");
            if burst { h.burst(&keys) } else { h.keys(&keys) };
            assert_eq!(read(&h), want, "{text}, burst: {burst}");
            h.keys("u");
            assert_eq!(h.note.text, "", "{text} is one step");
            h.keys(".");
            assert_eq!(read(&h), want, "{text} again");
            h.keys("u<C-r>");
            assert_eq!(read(&h), want, "{text} redone");
        }
    }
    check("|a\nb", "A `x`<Esc>j.", "a `x`\nb |`x`");
    check("|", "i- a<CR>1. b<Esc>", "- a\n1. |b");
    check("|a", "2i*x* <Esc>", "*x* *x|* a");
    // Off, it stays as it is typed.
    let mut h = H::vim("|a");
    h.settings.editor_format_as_you_type = false;
    let typed = &h.keys("i**b** <Esc>").f().content;
    assert!(typed.text == "**b** a" && !typed.styled());
}

/// A letter right after `_b_` makes it a name. Only the underscores come
/// back: undo would take all that insert mode typed.
#[test]
fn underscores_put_back_in_insert_mode_leave_the_rest_alone() {
    let mut h = H::vim("|z");
    h.keys("ione _b_c two");
    assert_eq!(h.f().content.text, "one _b_c twoz");
    h.keys("<Esc>u");
    assert_eq!(h.note.text, "z");
    // As `_b__b__b_` typed at once.
    assert_eq!(h.keys("3i_b_<Esc>").f().content.text, "b__b__bz");
    // The letters that leave insert mode aren't part of it.
    let mut h = H::vim("|");
    h.settings.vim_escape = "jk".to_owned();
    assert_eq!(h.keys("ia _b_jk").shown(), "a |*b*");
    assert_eq!(h.keys("A cjk").shown(), "a *b* |c");
    assert_eq!(h.keys("uu").shown(), "|");
    assert_eq!(h.keys("i_b_c_jk").f().content.text, "b_c");
    // Nor is what was typed after a web address.
    for (keys, want) in [("*jk", "*https://a.test/*"), ("*.jk", "*https://a.test/*."), ("*.jsjk", "\\*https://a.test/*.js"), ("*/bjk", "\\*https://a.test/*/b")] {
        let mut h = H::vim("|");
        h.settings.vim_escape = "jk".to_owned();
        assert_eq!(h.keys(&format!("i*https://a.test/{keys}")).note.text, want);
        assert_eq!(h.keys("u").note.text, "");
    }
}
