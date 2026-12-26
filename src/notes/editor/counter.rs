//! Keeps the counter under the document up to date (what it counts is
//! `notes::count`'s; `ui::footer` draws it).
use super::*;
use crate::customize::SidebarLayout;
use crate::notes::count::{count, Count, Counts};

/// A longer document (some 8,000 words) is counted only once typing or
/// selecting rests. Counting this much takes about a millisecond.
const LIVE_BYTES: usize = 50_000;
const REST: Duration = Duration::from_millis(300);

/// A text, the format it is read in, and whether its markup counts.
type Read = (TextKey, Format, bool);

/// Starts over with the rest of `EditorState` when a document opens.
#[derive(Default)]
pub(in crate::notes) struct Counter {
    /// The document as last seen, and since when.
    seen: Option<(Read, Instant)>,
    /// What `whole` is of.
    counted: Option<Read>,
    pub whole: Counts,
    /// The characters selected, and since when.
    selection: Option<(Range<usize>, Instant)>,
    /// What the selected text holds, and which selection of which text.
    selected: Option<(TextKey, Range<usize>, Counts)>,
    /// The counter as text, and what it was written for.
    label: String,
    labelled: Option<(Counts, Option<Counts>, u32, SidebarLayout)>,
    /// Where the counter and its open menu are. A click there leaves the
    /// text its focus, and so its selection.
    pub places: [Option<egui::Rect>; 2],
}

impl Counter {
    const SEPARATOR: &'static str = "  \u{b7}  ";

    /// What the selected text holds, while there is some.
    pub fn part(&self) -> Option<Counts> {
        self.selection.as_ref().and(self.selected.as_ref()).map(|(.., counts)| *counts)
    }

    /// Keep whole counts in the footer, in the chosen order. The first
    /// remains a button for all counts even when space is very tight.
    pub fn label(&self, fits: impl Fn(&str) -> bool) -> &str {
        let mut label = self.label.as_str();
        while let Some((shorter, _)) = label.rsplit_once(Self::SEPARATOR) {
            if fits(label) {
                break;
            }
            label = shorter;
        }
        label
    }

    fn relabel(&mut self, settings: &Settings) {
        let now = (self.whole, self.part(), settings.reading_speed());
        if self.labelled.as_ref().is_some_and(|(whole, part, wpm, shown)| (*whole, *part, *wpm) == now && *shown == settings.note_counts) {
            return;
        }
        let (whole, part, wpm) = now;
        self.label.clear();
        for item in settings.note_counts.shown::<Count>() {
            if !self.label.is_empty() {
                self.label.push_str(Self::SEPARATOR);
            }
            self.label.push_str(&item.phrase(part.as_ref(), &whole, wpm));
        }
        self.labelled = Some((whole, part, wpm, settings.note_counts.clone()));
    }
}

/// Count the document again if it, the selection or the settings changed.
pub(in crate::notes) fn update(ctx: &egui::Context, note: &OpenNote, ed: &mut EditorState, settings: &Settings) {
    let text = &note.text;
    let key = (note.saved_hash, note.last_edit, text.len());
    let live = text.len() <= LIVE_BYTES;
    // Whether a long document has rested, or else look again when it has.
    let rested = |since: Instant| {
        let left = REST.saturating_sub(since.elapsed());
        if !live && !left.is_zero() {
            // egui wakes a frame early.
            ctx.request_repaint_after(left + Duration::from_secs_f32(ctx.input(|i| i.predicted_dt)));
        }
        live || left.is_zero()
    };
    let markup = settings.count_markup;
    let (format, rich) = (ed.format, &ed.rich);
    let count = |bytes: Range<usize>| count(text, rich.doc_of(text), format, markup, bytes);
    let counter = &mut ed.counter;

    let wanted = (key, format, markup);
    if counter.counted != Some(wanted) {
        let since = match counter.seen {
            Some((seen, since)) if seen == wanted => since,
            _ => counter.seen.insert((wanted, Instant::now())).1,
        };
        // A document just opened, or read another way, is counted at once.
        let typing = counter.counted.is_some_and(|(_, was, marked)| (was, marked) == (format, markup));
        if !typing || rested(since) {
            counter.whole = count(0..text.len());
            counter.counted = Some(wanted);
            counter.selected = None;
        }
    }

    let reading = ed.reading && ed.format.reading_view();
    if !settings.count_selection || reading || !ed.focused || ed.selection.is_empty() {
        counter.selection = None;
    } else if counter.selection.as_ref().is_none_or(|(chars, _)| *chars != ed.selection) {
        counter.selection = Some((ed.selection.clone(), Instant::now()));
    }
    match &counter.selection {
        None => counter.selected = None,
        Some((chars, since)) => {
            let stale = counter.selected.as_ref().is_none_or(|(of, at, _)| *of != key || at != chars);
            if stale && rested(*since) {
                let counts = count(commands::byte_range(text, chars.clone()));
                counter.selected = Some((key, chars.clone(), counts));
            }
        }
    }
    counter.relabel(settings);
}
