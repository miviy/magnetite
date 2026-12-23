//! Spell checking with the computer's own spell checker, so words are
//! checked in the languages, and with the words, the user already set up
//! there: AppKit's checker on macOS, Windows' spell checking API, and
//! Enchant on Linux when it is installed. Nothing is downloaded or sent
//! anywhere. The checker loads the first time a text field is drawn with
//! Check spelling on, and turning the setting off unloads it.
//!
//! Text fields ask only about the words they show. Each word goes to the
//! system once and its verdict is kept, so a frame costs hash lookups.
//! Everything runs on the UI thread: the state is thread-local.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{HashMap, HashSet},
    ops::Range,
};

use eframe::egui::{self, Color32, Galley, Pos2, Rect, Shape, Stroke};
use unicode_segmentation::UnicodeSegmentation;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

/// Verdicts kept before they are dropped and asked for again.
const MAX_VERDICTS: usize = 50_000;
/// Suggestions a menu shows.
const MAX_SUGGESTIONS: usize = 6;
/// Longer "words" are codes or pasted data, never looked up.
const MAX_WORD_CHARS: usize = 48;

/// A system spell checker.
trait Checker {
    /// Whether the system knows `word` (apostrophes are `'`).
    fn correct(&mut self, word: &str) -> bool;
    /// Its guesses for a misspelled word, best first.
    fn suggest(&mut self, word: &str) -> Vec<String>;
    /// Add `word` to the user's dictionary, where every app using the same
    /// checker finds it. False if it couldn't.
    fn learn(&mut self, word: &str) -> bool;
}

#[derive(Default)]
enum System {
    #[default]
    Unloaded,
    /// Looked for, and there is none (or it failed to start).
    Missing,
    Ready(Box<dyn Checker>),
}

#[derive(Default)]
struct Speller {
    on: bool,
    system: System,
    /// Whether each word asked about is spelled right.
    verdicts: HashMap<Box<str>, bool>,
    /// Words the user chose to ignore, until Magnetite quits.
    ignored: HashSet<Box<str>>,
    generation: u64,
}

thread_local! {
    static SPELLER: RefCell<Speller> = RefCell::new(Speller::default());
}

impl Speller {
    fn ready(&mut self) -> bool {
        if matches!(self.system, System::Unloaded) {
            self.system = match load() {
                Some(checker) => System::Ready(checker),
                None => System::Missing,
            };
        }
        matches!(self.system, System::Ready(_))
    }

    /// Keyed by the dictionary's spelling, so "don't" and "don’t" share a
    /// verdict, a learned word and an ignored word.
    fn wrong(&mut self, word: &str) -> bool {
        let word = plain_apostrophes(word);
        if self.ignored.contains(&*word) {
            return false;
        }
        if let Some(&ok) = self.verdicts.get(&*word) {
            return !ok;
        }
        let System::Ready(checker) = &mut self.system else { return false };
        let ok = checker.correct(&word);
        if self.verdicts.len() >= MAX_VERDICTS {
            self.verdicts.clear();
        }
        self.verdicts.insert(word.into(), ok);
        !ok
    }
}

fn load() -> Option<Box<dyn Checker>> {
    #[cfg(target_os = "macos")]
    return macos::load();
    #[cfg(windows)]
    return windows::load();
    #[cfg(target_os = "linux")]
    return linux::load();
    #[allow(unreachable_code)]
    None
}

/// Whether what is drawn next is checked. The note editor asks for its own
/// note, which may have been opened in this very frame.
pub fn check(on: bool) {
    SPELLER.with_borrow_mut(|s| {
        if s.on != on {
            s.on = on;
            s.generation += 1;
        }
    });
}

/// Follow Settings; called every frame. `keep`: while it is off only for
/// what is shown now (a note that isn't checked), so the checker stays
/// ready. Otherwise turning it off unloads the checker and its dictionaries.
pub fn set_enabled(on: bool, keep: bool) {
    check(on);
    SPELLER.with_borrow_mut(|s| {
        if !on && !keep && !matches!(s.system, System::Unloaded) {
            s.system = System::Unloaded;
            s.verdicts.clear();
        }
    });
}

/// Whether misspelled words are marked: Check spelling is on and the
/// computer has a spell checker. Loads it the first time.
pub fn active() -> bool {
    SPELLER.with_borrow_mut(|s| s.on && s.ready())
}

/// Check spelling is on, but no spell checker could be found.
pub fn missing() -> bool {
    SPELLER.with_borrow_mut(|s| s.on && !s.ready())
}

/// Changes whenever a verdict may have: misspelled words kept elsewhere are
/// found again when it does.
pub fn generation() -> u64 {
    SPELLER.with_borrow(|s| s.generation)
}

/// The suggestions for a misspelled word, best first.
pub fn suggestions(word: &str) -> Vec<String> {
    let curly = word.contains('\u{2019}');
    let mut out: Vec<String> = Vec::new();
    SPELLER.with_borrow_mut(|s| {
        if let (true, System::Ready(checker)) = (s.on, &mut s.system) {
            for guess in checker.suggest(&plain_apostrophes(word)) {
                // The suggestion keeps the word's own apostrophes.
                let guess = if curly { guess.replace('\'', "\u{2019}") } else { guess };
                if guess != word && !guess.is_empty() && !out.contains(&guess) {
                    out.push(guess);
                }
                if out.len() == MAX_SUGGESTIONS {
                    break;
                }
            }
        }
    });
    out
}

/// Add `word` to the user's dictionary.
/// If the dictionary can't take it, the word is ignored until Magnetite
/// quits instead.
pub fn learn(word: &str) {
    SPELLER.with_borrow_mut(|s| {
        let System::Ready(checker) = &mut s.system else { return };
        let word = plain_apostrophes(word);
        if checker.learn(&word) {
            s.verdicts.insert(word.into(), true);
        } else {
            s.ignored.insert(word.into());
        }
        s.generation += 1;
    });
}

/// Stop marking `word` until Magnetite quits.
pub fn ignore(word: &str) {
    SPELLER.with_borrow_mut(|s| {
        s.ignored.insert(plain_apostrophes(word).into());
        s.generation += 1;
    });
}

/// Dictionaries spell "don’t" with a straight apostrophe.
fn plain_apostrophes(word: &str) -> Cow<'_, str> {
    if word.contains('\u{2019}') {
        Cow::Owned(word.replace('\u{2019}', "'"))
    } else {
        Cow::Borrowed(word)
    }
}

// ---------------------------------------------------------------------------
// Finding words
// ---------------------------------------------------------------------------

/// Whether a word (as Unicode splits words) is worth looking up: at least
/// two letters, nothing but letters, accents and apostrophes, and not all
/// capitals (acronyms). Anything with digits, `_`, `.` or `:` inside is a
/// name, number or address.
fn candidate(word: &str) -> bool {
    let mut letters = 0;
    let mut lower = false;
    for (n, c) in word.chars().enumerate() {
        // Accents count toward the length too.
        if n == MAX_WORD_CHARS {
            return false;
        }
        if c.is_alphabetic() {
            letters += 1;
            // Scripts without capitals count as lower case.
            lower |= !c.is_uppercase();
        } else if !matches!(c, '\'' | '\u{2019}' | '\u{0300}'..='\u{036f}') {
            return false;
        }
    }
    letters >= 2 && lower
}

/// Whether a run of text between spaces can hold words to check: web and
/// mail addresses, paths, tags, markup and `code` are left alone.
fn prose_run(run: &str) -> bool {
    !(run.starts_with(['#', '@', '/', '~'])
        || run.starts_with("www.")
        || run.contains("://")
        || run.contains(['@', '<', '>', '=', '{', '}', '\\', '`']))
}

/// Whether the word at bytes `r` of `text`, which ends prose range `range`
/// on one side, goes on past it: only a piece of a longer word, as in
/// `he**ll**o` (read "hello") or `spelli` before inline code `ng`, so not a
/// word of its own. Style markers between the pieces are skipped.
fn piece_of_word(text: &str, r: &Range<usize>, range: &Range<usize>) -> bool {
    const MARKS: [char; 5] = ['*', '_', '~', '=', '`'];
    (r.start == range.start && text[..r.start].trim_end_matches(MARKS).ends_with(char::is_alphanumeric))
        || (r.end == range.end && text[r.end..].trim_start_matches(MARKS).starts_with(char::is_alphanumeric))
}

/// The words to check in the byte ranges `prose` of `text` (sorted), as
/// byte ranges of `text`.
pub(crate) fn words(text: &str, prose: &[Range<usize>], mut found: impl FnMut(Range<usize>)) {
    for range in prose {
        let Some(part) = text.get(range.clone()) else { continue };
        for run in part.split_whitespace() {
            if !prose_run(run) {
                continue;
            }
            let start = range.start + (run.as_ptr() as usize - part.as_ptr() as usize);
            for (at, word) in run.split_word_bound_indices() {
                let r = start + at..start + at + word.len();
                if candidate(word) && !piece_of_word(text, &r, range) {
                    found(r);
                }
            }
        }
    }
}

/// The misspelled words in the byte ranges `prose` of `text` (sorted), as
/// character ranges, in order. The word ending at character `caret` is
/// being typed: it isn't judged until the caret leaves it.
pub fn misspelled(text: &str, prose: &[Range<usize>], caret: Option<usize>) -> Vec<Range<usize>> {
    SPELLER.with_borrow_mut(|s| {
        let mut out = Vec::new();
        if !s.on || !s.ready() {
            return out;
        }
        // Byte offsets come in order: count characters as they go.
        let (mut byte, mut chars) = (0, 0);
        let mut to_char = |at: usize| {
            chars += text[byte..at].chars().count();
            byte = at;
            chars
        };
        words(text, prose, |r| {
            let a = to_char(r.start);
            let b = to_char(r.end);
            // Not even looked up while it's being typed.
            if caret != Some(b) && s.wrong(&text[r]) {
                out.push(a..b);
            }
        });
        out
    })
}

/// Byte ranges of `text` with each line that a character of `chars`
/// is on: the part of a long text that is on screen.
pub fn lines_around(text: &str, chars: Range<usize>) -> Range<usize> {
    let a = crate::notes::markdown::commands::byte_at(text, chars.start);
    let b = crate::notes::markdown::commands::byte_at(text, chars.end);
    let start = text[..a].rfind('\n').map_or(0, |i| i + 1);
    let end = text[b..].find('\n').map_or(text.len(), |i| b + i);
    start..end
}

/// Bytes of `text` around characters `chars` (the ones on screen), widened
/// to whole words. A long paragraph is checked only that far. Nothing on
/// screen (an empty range) stays empty.
pub fn words_around(text: &str, chars: Range<usize>) -> Range<usize> {
    let a = crate::notes::markdown::commands::byte_at(text, chars.start);
    let b = crate::notes::markdown::commands::byte_at(text, chars.end);
    if a >= b {
        return a..a;
    }
    let start = text[..a].rfind(char::is_whitespace).map_or(0, |i| i + text[i..].chars().next().map_or(1, char::len_utf8));
    let end = text[b..].find(char::is_whitespace).map_or(text.len(), |i| b + i);
    start..end
}

/// The parts of byte ranges `prose` inside `shown`.
pub fn within(prose: &[Range<usize>], shown: &Range<usize>) -> Vec<Range<usize>> {
    prose.iter().map(|r| r.start.max(shown.start)..r.end.min(shown.end)).filter(|r| r.start < r.end).collect()
}

/// Characters of `galley` (drawn at `pos`) on the rows `clip` shows.
pub fn visible_chars(galley: &Galley, pos: Pos2, clip: Rect) -> Range<usize> {
    let (mut first, mut last) = (None, 0);
    let mut at = 0;
    for row in &galley.rows {
        let n = row.char_count_including_newline().0;
        let top = pos.y + row.min_y();
        let bottom = pos.y + row.max_y();
        if bottom >= clip.top() && top <= clip.bottom() {
            first.get_or_insert(at);
            last = at + n;
        } else if top > clip.bottom() {
            break;
        }
        at += n;
    }
    first.unwrap_or(0)..last
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

/// The colour of the line under misspelled words.
pub fn color(ui: &egui::Ui) -> Color32 {
    ui.visuals().error_fg_color
}

/// Draw a wavy line under characters `ranges` (sorted) of `galley`, drawn
/// at `pos`. Rows outside the painter's clip are skipped.
pub fn underline(painter: &egui::Painter, galley: &Galley, pos: Pos2, ranges: &[Range<usize>], color: Color32) {
    if ranges.is_empty() {
        return;
    }
    let clip = painter.clip_rect();
    let stroke = Stroke::new(1.2, color);
    let mut next = 0;
    let mut row_start = 0;
    for row in &galley.rows {
        let n = row.glyphs.len();
        let row_end = row_start + n;
        // Ranges that ended on earlier rows are done.
        while ranges.get(next).is_some_and(|r| r.end <= row_start) {
            next += 1;
        }
        let shown = clip.y_range().intersects(egui::Rangef::new(pos.y + row.min_y(), pos.y + row.max_y()));
        if shown {
            for r in ranges[next..].iter().take_while(|r| r.start < row_end) {
                let (a, b) = (r.start.max(row_start) - row_start, r.end.min(row_end) - row_start);
                if a >= b {
                    continue;
                }
                let (Some(first), Some(last)) = (row.glyphs.get(a), row.glyphs.get(b - 1)) else { continue };
                let x0 = pos.x + row.pos.x + first.pos.x;
                let x1 = pos.x + row.pos.x + last.max_x();
                let descent = (first.font_height - first.font_ascent).max(2.0);
                let y = pos.y + row.pos.y + first.pos.y + descent * 0.55;
                painter.add(Shape::line(wave(x0, x1, y), stroke));
            }
        }
        if pos.y + row.min_y() > clip.bottom() {
            break;
        }
        row_start = row_end + usize::from(row.ends_with_newline);
    }
}

/// A zigzag from `x0` to `x1` around `y`.
fn wave(x0: f32, x1: f32, y: f32) -> Vec<Pos2> {
    const STEP: f32 = 2.5;
    const HEIGHT: f32 = 1.25;
    let n = ((x1 - x0) / STEP).ceil().max(1.0) as usize;
    (0..=n).map(|i| egui::pos2((x0 + i as f32 * STEP).min(x1), if i % 2 == 0 { y + HEIGHT } else { y - HEIGHT })).collect()
}

// ---------------------------------------------------------------------------
// The right-click menu
// ---------------------------------------------------------------------------

/// What changes when `old` becomes `new`: the characters of `old` between
/// their common start and end, and what replaces them. Replacing only these
/// keeps the styles of the rest of the word.
pub fn changed_part(old: &str, new: &str) -> (Range<usize>, String) {
    let (old, new): (Vec<char>, Vec<char>) = (old.chars().collect(), new.chars().collect());
    let start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let room = old.len().min(new.len()) - start;
    let end = old.iter().rev().zip(new.iter().rev()).take(room).take_while(|(a, b)| a == b).count();
    (start..old.len() - end, new[start..new.len() - end].iter().collect())
}

/// A misspelled word that was right-clicked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hit {
    /// Its characters in the text.
    pub chars: Range<usize>,
    pub word: String,
    pub suggestions: Vec<String>,
}

/// The character under point `p` (relative to the galley), if any: found
/// on the row under it, so the first letter after a soft wrap counts too.
fn char_under(galley: &Galley, p: egui::Vec2) -> Option<usize> {
    let mut at = 0;
    for row in &galley.rows {
        if (row.min_y()..row.max_y()).contains(&p.y) {
            let x = p.x - row.pos.x;
            return row.glyphs.iter().position(|g| (g.pos.x..g.pos.x + g.advance_width).contains(&x)).map(|i| at + i);
        }
        at += row.char_count_including_newline().0;
    }
    None
}

/// The misspelled word (one of `wrong`, character ranges of `text`) under
/// screen point `p` of `galley`, drawn at `pos`, with its suggestions.
pub fn hit_at(galley: &Galley, pos: Pos2, p: Pos2, text: &str, wrong: &[Range<usize>]) -> Option<Hit> {
    let at = char_under(galley, p - pos)?;
    let chars = wrong.iter().find(|r| r.contains(&at))?.clone();
    let word: String = text.chars().skip(chars.start).take(chars.len()).collect();
    let suggestions = suggestions(&word);
    Some(Hit { chars, word, suggestions })
}

/// Whether characters `chars` of `text` still read `word`.
pub fn still_reads(text: &str, chars: &Range<usize>, word: &str) -> bool {
    text.chars().skip(chars.start).take(chars.len()).eq(word.chars())
}

/// The menu's items for `hit`: its suggestions, then Add to dictionary and
/// Ignore, which are done here. Returns the suggestion picked.
pub fn menu(ui: &mut egui::Ui, hit: &Hit) -> Option<String> {
    let mut picked = None;
    if hit.suggestions.is_empty() {
        ui.add_enabled(false, egui::Button::new("No suggestions"));
    }
    for s in &hit.suggestions {
        if ui.button(egui::RichText::new(s).strong()).clicked() {
            picked = Some(s.clone());
            ui.close();
        }
    }
    ui.separator();
    if ui.button("Add to dictionary").on_hover_text("Your computer's dictionary, shared with its other apps").clicked() {
        learn(&hit.word);
        ui.close();
    }
    if ui.button("Ignore").on_hover_text("Stop marking this word until Magnetite closes").clicked() {
        ignore(&hit.word);
        ui.close();
    }
    picked
}

/// A menu of suggestions for the misspelled word right-clicked in a text
/// field. `find` gets the pointer when `response` is right-clicked and
/// says which misspelled word is under it; another right-click closes the
/// menu. Returns the word and the suggestion picked.
pub fn popup(response: &egui::Response, find: impl FnOnce(Pos2) -> Option<Hit>) -> Option<(Hit, String)> {
    let id = response.id.with("spelling");
    let ctx = &response.ctx;
    let mut open = None;
    if response.secondary_clicked() {
        let hit = response.interact_pointer_pos().and_then(find);
        open = Some(egui::SetOpenCommand::Bool(hit.is_some()));
        ctx.data_mut(|d| match hit {
            Some(hit) => {
                d.insert_temp(id, hit);
            }
            None => {
                d.remove::<Hit>(id);
            }
        });
    }
    let hit: Option<Hit> = ctx.data(|d| d.get_temp(id));
    if hit.is_none() && egui::Popup::is_id_open(ctx, id) {
        egui::Popup::close_id(ctx, id);
    }
    let hit = hit?;
    let mut picked = None;
    egui::Popup::menu(response).id(id).open_memory(open).at_pointer_fixed().show(|ui| {
        picked = menu(ui, &hit);
    });
    picked.map(|p| (hit, p))
}

/// Close the spelling menu of the text field `field`, when the field is
/// about to show other text (another task's), so a suggestion picked from
/// it can't land there.
pub fn forget(ctx: &egui::Context, field: egui::Id) {
    ctx.data_mut(|d| d.remove::<Hit>(field.with("spelling")));
}

/// Mark the misspelled words a plain text field shows, and offer
/// suggestions on right-click. `text` is the field's text, which is
/// changed when a suggestion is picked: returns true then.
pub fn field(ui: &egui::Ui, out: &egui::text_edit::TextEditOutput, text: &mut String) -> bool {
    checked_field(ui, out, text, |_, shown| vec![shown])
}

/// [`field`] for a field written in Markdown: code, addresses and markup
/// aren't checked.
pub fn markdown_field(ui: &egui::Ui, out: &egui::text_edit::TextEditOutput, text: &mut String) -> bool {
    checked_field(ui, out, text, crate::notes::markdown::prose)
}

/// Whether an input method is composing text in the field of `response`,
/// as this frame's events say, remembered between frames.
fn composing(response: &egui::Response) -> bool {
    let id = response.id.with("composing");
    let ctx = &response.ctx;
    if !response.has_focus() {
        ctx.data_mut(|d| d.remove::<bool>(id));
        return false;
    }
    let mut now = ctx.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    ctx.input(|i| {
        for event in &i.events {
            if let egui::Event::Ime(ime) = event {
                now = matches!(ime, egui::ImeEvent::Preedit { text, .. } if !text.is_empty());
            }
        }
    });
    ctx.data_mut(|d| d.insert_temp(id, now));
    now
}

/// [`field`] and [`markdown_field`]. `prose`: the byte ranges to read,
/// given the text and the bytes of the lines on screen.
fn checked_field(
    ui: &egui::Ui,
    out: &egui::text_edit::TextEditOutput,
    text: &mut String,
    prose: impl FnOnce(&str, Range<usize>) -> Vec<Range<usize>>,
) -> bool {
    if !active() {
        return false;
    }
    let response = &out.response.response;
    let clip = out.text_clip_rect.intersect(ui.clip_rect());
    let visible = visible_chars(&out.galley, out.galley_pos, clip);
    let read = within(&prose(text, lines_around(text, visible.clone())), &words_around(text, visible));
    let caret = out.cursor_range.filter(|_| response.has_focus()).map(|c| c.primary.index.0);
    let mut wrong = misspelled(text, &read, caret);
    let composing = composing(response);
    if let Some(range) = out.cursor_range.filter(|_| composing) {
        // The input method's text (which the field selects) isn't final.
        let range = range.as_sorted_char_range();
        wrong.retain(|w| w.end < range.start.0 || w.start > range.end.0);
    }
    underline(&ui.painter().with_clip_rect(clip), &out.galley, out.galley_pos, &wrong, color(ui));
    if composing {
        // The input method's text is in the field already: replacing a word
        // now would leave its old characters behind when it commits.
        return false;
    }
    let galley = &out.galley;
    let Some((hit, word)) = popup(response, |p| hit_at(galley, out.galley_pos, p, text, &wrong)) else { return false };
    if !still_reads(text, &hit.chars, &hit.word) {
        return false;
    }
    use egui::text::{CCursor, CCursorRange};
    let mut state = egui::TextEdit::load_state(&response.ctx, response.id);
    // An undo point first, so Ctrl+Z brings the word back even when it was
    // typed too recently for the field to have saved one.
    if let Some(state) = &mut state {
        let mut undoer = state.undoer();
        let cursor = state.cursor.char_range().unwrap_or(CCursorRange::one(CCursor::new(hit.chars.end)));
        undoer.add_undo(&(cursor, text.clone()));
        state.set_undoer(undoer);
    }
    let bytes = crate::notes::markdown::commands::byte_range(text, hit.chars.clone());
    text.replace_range(bytes, &word);
    // The caret goes after the word put in.
    let end = hit.chars.start + word.chars().count();
    if let Some(mut state) = state {
        state.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(end))));
        state.store(&response.ctx, response.id);
    }
    // Picking from the menu took focus from the field: give it back.
    response.request_focus();
    true
}

#[cfg(test)]
mod tests;

/// A checker that knows a fixed list of words, for tests.
#[cfg(test)]
pub(crate) fn use_words(words: &[&str]) {
    use_checker(words, true);
}

/// Like [`use_words`], with a dictionary that can't learn words.
#[cfg(test)]
pub(crate) fn use_fixed_words(words: &[&str]) {
    use_checker(words, false);
}

#[cfg(test)]
fn use_checker(words: &[&str], learns: bool) {
    struct Words(Vec<String>, bool);
    impl Checker for Words {
        fn correct(&mut self, word: &str) -> bool {
            self.0.iter().any(|w| w == word || w.eq_ignore_ascii_case(word) && word.chars().next().is_some_and(char::is_uppercase))
        }
        fn suggest(&mut self, word: &str) -> Vec<String> {
            // Known words sharing the first letter, as a stand-in for guesses.
            self.0.iter().filter(|w| w.chars().next() == word.chars().next()).cloned().collect()
        }
        fn learn(&mut self, word: &str) -> bool {
            if self.1 {
                self.0.push(word.to_owned());
            }
            self.1
        }
    }
    SPELLER.with_borrow_mut(|s| {
        *s = Speller {
            on: true,
            system: System::Ready(Box::new(Words(words.iter().map(|w| (*w).to_owned()).collect(), learns))),
            ..Speller::default()
        };
    });
}
