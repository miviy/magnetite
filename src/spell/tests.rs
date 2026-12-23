// The functions take lists of ranges; most tests need only one.
#![allow(clippy::single_range_in_vec_init)]

use super::*;

fn found(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    words(text, &[0..text.len()], |r| out.push(&text[r]));
    out
}

#[test]
fn only_real_words_are_looked_up() {
    assert_eq!(found("The quick brown fox."), ["The", "quick", "brown", "fox"]);
    // Apostrophes stay in their word, typed either way.
    assert_eq!(found("don't won\u{2019}t 'quoted'"), ["don't", "won\u{2019}t", "quoted"]);
    // Acronyms, single letters, numbers, names with digits or underscores.
    assert_eq!(found("NASA I a 2nd 42 mp3 snake_case word"), ["word"]);
    // Dotted names and abbreviations.
    assert_eq!(found("see example.com e.g. notes.md ok"), ["see", "ok"]);
    // Addresses, paths, tags and markup.
    assert_eq!(
        found("visit https://example.org/page or www.test.org, mail me@example.com, open ~/notes /tmp/x #tag @name <b> a=b {x} \\cmd yes"),
        ["visit", "or", "mail", "open", "yes"]
    );
    // Code in backticks, as in a task's Markdown notes.
    assert_eq!(found("run `cargo tset` or `x`, then go"), ["run", "or", "then", "go"]);
    // Mixed case is checked; accents and other scripts are words too.
    assert_eq!(found("iPhone café naïve Straße привет"), ["iPhone", "café", "naïve", "Straße", "привет"]);
    // Hyphenated words are checked part by part.
    assert_eq!(found("well-known"), ["well", "known"]);
    // Very long "words" aren't, accents counted.
    let long = "a".repeat(MAX_WORD_CHARS + 1);
    assert_eq!(found(&long[1..]), [&long[1..]]);
    assert!(found(&long).is_empty());
    let accented = format!("ab{}", "\u{301}".repeat(MAX_WORD_CHARS - 1));
    assert!(found(&accented).is_empty());
}

#[test]
fn pieces_of_a_word_split_by_styles_are_left_alone() {
    // As the note's prose gives them: the style markers left out.
    let text = "he**ll**o **whole** wrd _it_ ~~gone~~";
    let mut out = Vec::new();
    words(text, &[0..2, 4..6, 8..9, 12..17, 19..23, 25..27, 31..35], |r| out.push(&text[r]));
    assert_eq!(out, ["whole", "wrd", "it", "gone"]);
    // Visible text, where inline code `ng` ends "spelling": no "spelli".
    let text = "spelling ok";
    let mut out = Vec::new();
    words(text, &[0..6, 8..11], |r| out.push(&text[r]));
    assert_eq!(out, ["ok"]);
    // A star that is a character, not markup, splits nothing.
    assert_eq!(found("hello*wrld"), ["hello", "wrld"]);
}

#[test]
fn only_the_prose_ranges_are_read() {
    let text = "keep `skip this` keep";
    let mut out = Vec::new();
    words(text, &[0..5, 16..21], |r| out.push(&text[r]));
    assert_eq!(out, ["keep", "keep"]);
}

#[test]
fn misspelled_words_come_back_as_character_ranges() {
    use_words(&["the", "cat", "sat", "on", "mat"]);
    let text = "Thé cat zat on the matt";
    // "Thé" has a two-byte letter: the ranges count characters.
    let wrong = misspelled(text, &[0..text.len()], None);
    let words: Vec<String> = wrong.iter().map(|r| text.chars().skip(r.start).take(r.len()).collect()).collect();
    assert_eq!(words, ["Thé", "zat", "matt"]);
    assert_eq!(wrong[1], 8..11);
}

#[test]
fn the_word_being_typed_waits_for_the_caret_to_leave() {
    use_words(&["hello"]);
    let text = "hello wor";
    assert_eq!(misspelled(text, &[0..text.len()], Some(9)), Vec::<Range<usize>>::new());
    assert_eq!(misspelled(text, &[0..text.len()], Some(5)), [6..9]);
    // Inside the word, it is judged.
    assert_eq!(misspelled(text, &[0..text.len()], Some(7)), [6..9]);
}

#[test]
fn ignored_and_learned_words_stop_being_marked() {
    use_words(&["one"]);
    let text = "one twoo three";
    assert_eq!(misspelled(text, &[0..text.len()], None).len(), 2);
    let before = generation();
    ignore("twoo");
    assert!(generation() > before);
    assert_eq!(misspelled(text, &[0..text.len()], None), [9..14]);
    learn("three");
    assert!(misspelled(text, &[0..text.len()], None).is_empty());
}

#[test]
fn a_word_the_dictionary_cant_take_is_ignored_instead() {
    use_fixed_words(&["one"]);
    let text = "one twoo";
    let before = generation();
    learn("twoo");
    assert!(generation() > before);
    assert!(misspelled(text, &[0..text.len()], None).is_empty());
}

#[test]
fn nothing_is_marked_while_turned_off() {
    use_words(&[]);
    let text = "asdf qwer";
    assert_eq!(misspelled(text, &[0..text.len()], None).len(), 2);
    set_enabled(false, false);
    assert!(!active());
    assert!(misspelled(text, &[0..text.len()], None).is_empty());
    assert!(suggestions("asdf").is_empty());
}

#[test]
fn suggestions_keep_curly_apostrophes_and_skip_the_word_itself() {
    use_words(&["don't", "do", "dont"]);
    assert_eq!(suggestions("don\u{2019}tt"), ["don\u{2019}t", "do", "dont"]);
    assert_eq!(suggestions("dont"), ["don't", "do"]);
    // A curly apostrophe is looked up as a straight one.
    let text = "don\u{2019}t";
    assert!(misspelled(text, &[0..text.len()], None).is_empty());
}

#[test]
fn the_lines_on_screen_are_whole_lines() {
    let text = "first line\nsécond line\nthird";
    // Characters 13..15 are inside the second line.
    assert_eq!(lines_around(text, 13..15), 11..23);
    assert_eq!(&text[lines_around(text, 13..15)], "sécond line");
    assert_eq!(lines_around(text, 0..0), 0..10);
    assert_eq!(lines_around(text, 25..40), 24..text.len());
}

#[test]
fn a_long_paragraph_is_read_only_around_the_screen() {
    let text = "first wordz here sécond wordz there";
    // Characters 8..19 are "rdz here sé": widened to whole words.
    let shown = words_around(text, 8..19);
    assert_eq!(&text[shown.clone()], "wordz here sécond");
    assert_eq!(within(&[0..5, 6..text.len()], &shown), [6..shown.end]);
    assert_eq!(words_around(text, 0..text.chars().count()), 0..text.len());
    // Nothing on screen: nothing to read, not the first word.
    assert!(words_around(text, 0..0).is_empty());
    assert!(words_around(text, 9..9).is_empty());
}

#[test]
fn the_wave_spans_the_word() {
    let w = wave(10.0, 20.0, 5.0);
    assert_eq!(w.first().map(|p| p.x), Some(10.0));
    assert_eq!(w.last().map(|p| p.x), Some(20.0));
    assert!(w.iter().all(|p| (p.y - 5.0).abs() <= 1.5));
    // A one-letter-wide word still gets a line.
    assert!(wave(3.0, 3.5, 0.0).len() >= 2);
}

#[test]
fn only_the_letters_that_differ_are_replaced() {
    assert_eq!(changed_part("recieve", "receive"), (3..5, "ei".to_owned()));
    assert_eq!(changed_part("helo", "hello"), (3..3, "l".to_owned()));
    assert_eq!(changed_part("helllo", "hello"), (4..5, String::new()));
    assert_eq!(changed_part("café", "cafe"), (3..4, "e".to_owned()));
    assert_eq!(changed_part("teh", "the"), (1..3, "he".to_owned()));
    assert_eq!(changed_part("aaa", "aa"), (2..3, String::new()));
}

#[test]
fn still_reads_compares_characters() {
    assert!(still_reads("a wrod here", &(2..6), "wrod"));
    assert!(!still_reads("a word here", &(2..6), "wrod"));
    assert!(!still_reads("a wr", &(2..6), "wrod"));
}

#[test]
fn a_right_click_finds_the_first_letter_after_a_soft_wrap() {
    let ctx = egui::Context::default();
    let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
        let g = ui.painter().layout("hello world again".to_owned(), egui::FontId::proportional(14.0), Color32::WHITE, 45.0);
        assert!(g.rows.len() >= 2, "the text wraps");
        let second = &g.rows[1];
        let first = g.rows[0].char_count_including_newline().0;
        let y = second.min_y() + 1.0;
        let x = second.pos.x + second.glyphs[0].pos.x + 1.0;
        assert_eq!(char_under(&g, egui::vec2(x, y)), Some(first));
        // Past a row's last letter or below the text: nothing.
        assert_eq!(char_under(&g, egui::vec2(1000.0, y)), None);
        assert_eq!(char_under(&g, egui::vec2(x, 1000.0)), None);
    });
}

#[test]
fn curly_and_straight_apostrophes_share_a_verdict() {
    use_words(&["the"]);
    let text = "wrd's wrd\u{2019}s";
    let all = [0..text.len()];
    assert_eq!(misspelled(text, &all, None).len(), 2);
    learn("wrd\u{2019}s");
    assert!(misspelled(text, &all, None).is_empty());
}

#[test]
fn the_word_being_typed_isnt_looked_up() {
    use_words(&["a"]);
    assert!(misspelled("a wor", &[0..5], Some(5)).is_empty());
    assert!(SPELLER.with_borrow(|s| !s.verdicts.contains_key("wor")));
    assert_eq!(misspelled("a wor", &[0..5], None), [2..5]);
}

#[test]
fn a_field_that_shows_other_text_forgets_its_spelling_menu() {
    let ctx = egui::Context::default();
    let field = egui::Id::new("field");
    let hit = Hit { chars: 0..3, word: "wrd".into(), suggestions: vec!["word".into()] };
    ctx.data_mut(|d| d.insert_temp(field.with("spelling"), hit));
    forget(&ctx, field);
    assert!(ctx.data(|d| d.get_temp::<Hit>(field.with("spelling"))).is_none());
}
