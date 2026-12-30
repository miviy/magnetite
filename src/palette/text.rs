//! Searching inside notes for what is typed. The files are read on a thread
//! of their own, so typing never waits for the disk; a search that is no
//! longer wanted stops at the next file.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;

use eframe::egui;

use crate::notes::store::{Hit, NoteStore};

struct Running {
    needle: String,
    stop: Arc<AtomicBool>,
    /// The lines found, and whether no note has the words at all.
    done: Receiver<(Vec<Hit>, bool)>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub struct TextSearch {
    running: Option<Running>,
    /// What was found, and for which text.
    pub hits: Vec<Hit>,
    pub needle: String,
    /// No note has it, in its name or its text.
    nowhere: bool,
}

/// The words of a search; "quoted words" stay together.
pub fn terms(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut out: Vec<String> = Vec::new();
    for (i, part) in lower.split('"').enumerate() {
        let quoted = i % 2 == 1;
        let words: Vec<&str> = if quoted { vec![part.trim()] } else { part.split_whitespace().collect() };
        for w in words {
            if !w.is_empty() && !out.iter().any(|o| o == w) {
                out.push(w.to_owned());
            }
        }
    }
    out.truncate(12);
    out
}

impl TextSearch {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn is_for(&self, needle: &str) -> bool {
        self.needle == needle
    }

    /// Whether it is known what `needle` finds. When its start is nowhere,
    /// all of it is neither.
    pub fn settled(&self, needle: &str) -> bool {
        self.is_for(needle) || (self.nowhere && !self.needle.is_empty() && needle.starts_with(&self.needle))
    }

    /// Look for `needle`, unless that is under way or done. `true` when it
    /// can't be, so nothing will come for it.
    pub fn start(&mut self, ctx: &egui::Context, notes: &NoteStore, needle: &str) -> bool {
        if self.is_for(needle) || self.running.as_ref().is_some_and(|r| r.needle == needle) {
            return false;
        }
        let searcher = notes.searcher(|_| true);
        let terms = terms(needle);
        let stop = Arc::new(AtomicBool::new(false));
        let (send, done) = channel();
        let (flag, ctx) = (Arc::clone(&stop), ctx.clone());
        let work = move || {
            if let Some(hits) = searcher.run(&terms, || !flag.load(Ordering::Relaxed)) {
                // The name alone is what the note results are for.
                let nowhere = hits.is_empty();
                let _ = send.send((hits.into_iter().filter(|h| h.line.is_some()).take(super::MAX_RESULTS).collect(), nowhere));
                ctx.request_repaint();
            }
        };
        // Without a thread to spare the search is skipped, not done here.
        if std::thread::Builder::new().name("bar-search".into()).spawn(work).is_ok() {
            self.running = Some(Running { needle: needle.to_owned(), stop, done });
            false
        } else {
            self.give_up(needle.to_owned());
            true
        }
    }

    /// Nothing will come for `needle`: don't wait for it.
    fn give_up(&mut self, needle: String) {
        *self = Self { needle, ..Self::default() };
    }

    /// Take the results that came in. `true` when there are new ones.
    pub fn poll(&mut self) -> bool {
        let Some(running) = &mut self.running else { return false };
        match running.done.try_recv() {
            Ok((hits, nowhere)) => {
                self.needle = std::mem::take(&mut running.needle);
                self.hits = hits;
                self.nowhere = nowhere;
                self.running = None;
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                let needle = std::mem::take(&mut running.needle);
                self.give_up(needle);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_words_are_one_term() {
        assert_eq!(terms("Call  STACK call"), ["call", "stack"]);
        assert_eq!(terms("\"base case\" stack"), ["base case", "stack"]);
        assert_eq!(terms("say \"unfinished bus"), ["say", "unfinished bus"]);
        assert!(terms(" \"\" ").is_empty());
    }
}
