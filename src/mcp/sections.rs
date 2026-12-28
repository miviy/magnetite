//! Parts of a note: `Essay#Sources` as a path is what is under that heading,
//! the heading included, down to the next one of its rank or higher.

use super::tools::{self, newline};
use crate::model::Settings;
use crate::notes::format::Format;
use crate::notes::links::heading_matches;
use crate::notes::store::NoteStore;
use std::ops::Range;

/// Most headings an answer lists.
const MAX_LISTED: usize = 300;
/// Most of them after the first page of a long note, or in an error.
const FEW: usize = 40;

/// A note, or a part of one.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub rel: String,
    /// The headings that lead to the part, each inside the one before.
    /// Empty for the whole note.
    pub under: Vec<String>,
}

pub struct Heading {
    rank: u8,
    pub title: String,
    /// Bytes from the heading to the end of what is under it.
    pub range: Range<usize>,
}

impl Target {
    /// What `path` names. A note with a `#` in its name goes before a part.
    pub fn find(notes: &NoteStore, path: &str) -> Result<Self, String> {
        let whole = tools::resolve_note(notes, path);
        if whole.is_err() {
            for (at, _) in path.match_indices('#') {
                if let Ok(rel) = tools::resolve_note(notes, &path[..at]) {
                    let under: Vec<String> = path[at..].split('#').map(str::trim).filter(|h| !h.is_empty()).map(str::to_owned).collect();
                    return Ok(Self { rel, under });
                }
            }
        }
        whole.map(|rel| Self { rel, under: Vec::new() })
    }

    /// How answers name it.
    pub fn label(&self) -> String {
        self.under.iter().fold(self.rel.clone(), |s, h| s + "#" + h)
    }

    /// Where it is in the note's `text`.
    pub fn range(&self, text: &str, settings: &Settings) -> Result<Range<usize>, String> {
        let mut range = 0..text.len();
        if self.under.is_empty() {
            return Ok(range);
        }
        let all = headings(&self.rel, text, settings);
        for (depth, want) in self.under.iter().enumerate() {
            let inside = |h: &&Heading| range.contains(&h.range.start) && (depth == 0 || h.range.start > range.start);
            let mut found: Vec<&Heading> = all.iter().filter(inside).filter(|h| h.title == *want).collect();
            if found.is_empty() {
                found = all.iter().filter(inside).filter(|h| heading_matches(&h.title, want)).collect();
            }
            range = match found.as_slice() {
                [one] => one.range.clone(),
                [] if all.is_empty() => return Err(format!("{} has no headings", self.rel)),
                [] => return Err(format!("No heading \u{201c}{want}\u{201d} in {}. Its headings:\n{}", self.rel, list(text, &all, FEW))),
                many => {
                    let lines: Vec<String> = many.iter().take(8).map(|h| line_of(text, h.range.start).to_string()).collect();
                    return Err(format!(
                        "{} has several headings \u{201c}{want}\u{201d}, on lines {}. Name the one above it too, as in path#Above#{want}, or work by lines or find",
                        self.rel,
                        lines.join(", ")
                    ));
                }
            };
        }
        Ok(range)
    }

    /// `old` with this part of it changed by `edit`, and a blank line kept
    /// between it and what follows.
    pub fn edit(&self, old: &str, settings: &Settings, edit: impl FnOnce(&str) -> Result<String, String>) -> Result<String, String> {
        let range = self.range(old, settings)?;
        let mut part = edit(&old[range.clone()])?;
        let after = &old[range.end..];
        if !after.is_empty() {
            let nl = newline(old);
            if !part.is_empty() && !part.ends_with('\n') {
                part.push_str(nl);
            }
            let blank = |s: &str| s.len() > s.trim_end_matches(['\r', '\n']).len() + nl.len();
            if blank(&old[range.clone()]) && !blank(&part) && !part.trim().is_empty() {
                part.push_str(nl);
            }
        }
        Ok(format!("{}{part}{after}", &old[..range.start]))
    }
}

/// The headings of a note's `text`, each with what is under it.
pub fn headings(rel: &str, text: &str, settings: &Settings) -> Vec<Heading> {
    let outline = Format::of(rel).map(|f| f.editing(settings.markdown_in_text).outline(text)).unwrap_or_default();
    // Outlines count characters. They come in order, so one pass finds the bytes.
    let mut places = text.char_indices().map(|(b, _)| b).enumerate();
    let mut all: Vec<Heading> = outline
        .into_iter()
        .filter_map(|(rank, title, at)| {
            let start = places.find(|(i, _)| *i == at)?.1;
            Some(Heading { rank, title, range: start..text.len() })
        })
        .collect();
    // The headings still open, going down: each ends the ones it isn't under.
    let mut open: Vec<usize> = Vec::new();
    for i in 0..all.len() {
        while let Some(last) = open.pop_if(|o| all[*o].rank >= all[i].rank) {
            all[last].range.end = all[i].range.start;
        }
        open.push(i);
    }
    all
}

fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

/// A line for each of `all`: where it is, its rank and how long it is.
fn list(text: &str, all: &[Heading], most: usize) -> String {
    let mut out = String::new();
    let (mut line, mut at) = (1, 0);
    for h in all.iter().take(most) {
        line += text[at..h.range.start].matches('\n').count();
        at = h.range.start;
        let lines = text[h.range.clone()].lines().count();
        out.push_str(&format!("{line}: {} {} ({lines} lines)\n", "#".repeat(h.rank.into()), h.title));
    }
    if all.len() > most {
        out.push_str(&format!("({} more headings)\n", all.len() - most));
    }
    out
}

/// The answer to `outline`.
pub fn outline(target: &Target, text: &str, settings: &Settings) -> Result<String, String> {
    let range = target.range(text, settings)?;
    let mut all = headings(&target.rel, text, settings);
    all.retain(|h| range.contains(&h.range.start));
    let lines = text.lines().count();
    if all.is_empty() {
        return Ok(format!("{} ({lines} lines, no headings)\n", target.label()));
    }
    Ok(format!("{} ({lines} lines). By line; path#Heading reads or changes one part:\n{}", target.label(), list(text, &all, MAX_LISTED)))
}

/// What ends the first page of a long note, so the rest can be picked from.
pub fn rest(rel: &str, text: &str, from: usize, settings: &Settings) -> String {
    let mut all = headings(rel, text, settings);
    all.retain(|h| h.range.start >= from);
    if all.is_empty() { String::new() } else { format!("Still to come, readable as path#Heading:\n{}", list(text, &all, FEW)) }
}
