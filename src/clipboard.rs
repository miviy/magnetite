//! What another app copied beside the plain text egui hands over: the same
//! text with its formatting, as HTML. It is read from the clipboard only for
//! a paste, only here, and what it holds is untrusted
//! (see `notes::markdown::from_html`).

use std::{borrow::Cow, collections::VecDeque};

use eframe::egui::{Event, Key, Modifiers, RawInput};

use crate::notes::{
    markdown::{commands, rich::insert},
    store::hash_str,
};

/// The clipboard's HTML, if it goes with `text`, the plain text being pasted.
/// An address on its own is only that, whatever app it comes from.
pub(crate) fn html(text: &str) -> Option<String> {
    if commands::is_web_url(text.trim()) { None } else { read(text) }
}

#[cfg(not(test))]
fn read(text: &str) -> Option<String> {
    let mut clipboard = arboard::Clipboard::new().ok()?;
    let html = clipboard.get().html().ok().filter(|h| !h.trim().is_empty())?;
    // Something may have been copied since. On Linux egui can also be
    // reading another clipboard (Wayland's) than this one (X11's).
    let same = clipboard.get().text().is_ok_and(|t| same_text(&t, text));
    same.then_some(html)
}

#[cfg(test)]
thread_local! {
    /// What a test copied: HTML and its plain text.
    pub(crate) static COPIED: std::cell::RefCell<Option<(String, String)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn read(text: &str) -> Option<String> {
    COPIED.with_borrow(|c| c.as_ref().filter(|(_, plain)| same_text(plain, text)).map(|(html, _)| html.clone()))
}

/// Whether two texts differ only in their line breaks (egui pastes `\n`).
fn same_text(a: &str, b: &str) -> bool {
    fn lines(s: &str) -> impl Iterator<Item = &str> {
        s.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l))
    }
    lines(a).eq(lines(b))
}

/// A hash of `text` that is the same with other line breaks.
fn text_hash(text: &str) -> u64 {
    if text.contains('\r') { hash_str(&text.replace("\r\n", "\n")) } else { hash_str(text) }
}

/// Whether a modifier key was held when an event arrived, from the events
/// after it in the frame (`now`: held at the frame's end). egui gives each
/// key press its modifiers, but a cut, copy or paste comes without any.
fn held(after: &[Event], keys: [Key; 2], now: bool) -> bool {
    let next = after.iter().find_map(|e| match e {
        Event::Key { key, pressed, .. } if keys.contains(key) => Some(*pressed),
        _ => None,
    });
    next.map_or(now, |pressed| !pressed)
}

/// The modifiers a cut, copy or paste came with.
pub(crate) fn modifiers(after: &[Event], now: Modifiers) -> Modifiers {
    let ctrl = held(after, [Key::ControlLeft, Key::ControlRight], now.ctrl);
    let mac = cfg!(target_os = "macos");
    let mac_cmd = mac && held(after, [Key::SuperLeft, Key::SuperRight], now.mac_cmd);
    Modifiers {
        alt: held(after, [Key::AltLeft, Key::AltRight], now.alt),
        ctrl,
        shift: held(after, [Key::ShiftLeft, Key::ShiftRight], now.shift),
        mac_cmd,
        command: if mac { mac_cmd || now.command && !now.mac_cmd } else { ctrl || now.command && !now.ctrl },
    }
}

/// egui takes ⌘X, ⌘C and ⌘V for cut, copy and paste whatever else is held.
/// With Alt too, those a shortcut uses (`wanted`) are keys again.
pub(crate) fn free_alt_keys(input: &mut RawInput, wanted: impl Fn(Key, Modifiers) -> bool) {
    for i in 0..input.events.len() {
        let key = match input.events[i] {
            Event::Cut => Key::X,
            Event::Copy => Key::C,
            Event::Paste(_) => Key::V,
            _ => continue,
        };
        let modifiers = modifiers(&input.events[i + 1..], input.modifiers);
        if modifiers.alt && modifiers.command && wanted(key, modifiers) {
            input.events[i] = Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
        }
    }
}

/// The pastes still in an editor's input, and what was last copied from it.
#[derive(Default)]
pub(crate) struct Pastes {
    /// How each was asked for, in their order: `true` with Shift
    /// (Cmd+Shift+V), which pastes the other way.
    shifted: VecDeque<bool>,
    /// The hash of the Markdown last copied from formatted editing: as plain
    /// text it is what that Markdown shows.
    own: Option<u64>,
}

impl Pastes {
    /// Note the pastes among a frame's new events. `waiting`: some of an
    /// earlier frame's are still to come before them.
    pub(crate) fn arrived(&mut self, events: &[Event], now: Modifiers, waiting: bool) {
        if !waiting {
            self.shifted.clear();
        }
        for (i, event) in events.iter().enumerate() {
            if matches!(event, Event::Paste(_)) {
                let m = modifiers(&events[i + 1..], now);
                // Not Shift+Insert, a paste like any other.
                self.shifted.push_back(m.shift && m.command);
            }
        }
    }

    /// Whether the next paste is to be plain text (`usual`: as pastes are
    /// without Shift).
    pub(crate) fn next_is_plain(&mut self, usual: bool) -> bool {
        self.shifted.pop_front().unwrap_or(false) != usual
    }

    /// `text` was copied; `markdown`: it is written as Markdown.
    pub(crate) fn copied(&mut self, text: &str, markdown: bool) {
        self.own = markdown.then(|| text_hash(text));
    }

    /// `pasted` without the Markdown it was copied with here.
    pub(crate) fn plain<'a>(&self, pasted: &'a str) -> Cow<'a, str> {
        if self.own.is_none_or(|own| own != text_hash(pasted)) {
            return Cow::Borrowed(pasted);
        }
        // A divider shows no text.
        Some(insert::unformatted(pasted)).filter(|t| !t.is_empty()).map_or(Cow::Borrowed(pasted), Cow::Owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(key: Key, pressed: bool) -> Event {
        Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }
    }

    #[test]
    fn alt_makes_the_clipboard_keys_a_shortcuts_own() {
        const CMD: Key = if cfg!(target_os = "macos") { Key::SuperLeft } else { Key::ControlLeft };
        let freed = |events: Vec<Event>, modifiers: Modifiers| {
            let mut input = RawInput { events, modifiers, ..RawInput::default() };
            free_alt_keys(&mut input, |key, _| key != Key::X);
            input.events.iter().filter_map(|e| if let Event::Key { key, pressed: true, modifiers: m, .. } = e { Some((*key, m.alt && m.command)) } else { None }).collect::<Vec<_>>()
        };
        let alt = Modifiers { alt: true, ..Modifiers::COMMAND };
        assert_eq!(freed(vec![Event::Copy, Event::Paste("a".into())], alt), [(Key::C, true), (Key::V, true)]);
        // Nothing uses this one, and these have no Alt.
        assert_eq!(freed(vec![Event::Cut], alt), []);
        assert_eq!(freed(vec![Event::Copy], Modifiers::COMMAND), []);
        // Held then, and up again by the end of the frame; or the other way round.
        assert_eq!(freed(vec![Event::Copy, key(Key::AltLeft, false), key(CMD, false)], Modifiers::NONE), [(Key::C, true)]);
        assert_eq!(freed(vec![Event::Copy, key(Key::AltLeft, true)], alt), [(Key::AltLeft, false)]);
    }

    #[test]
    fn own_copies_are_known_with_other_line_breaks() {
        let mut pastes = Pastes::default();
        pastes.copied("## *a*\r\n- b", true);
        assert_eq!(pastes.plain("## *a*\n- b"), "a\nb");
        assert_eq!(pastes.plain("## *a*"), "## *a*");
        pastes.copied("*a*", false);
        assert_eq!(pastes.plain("*a*"), "*a*");
    }

    #[test]
    fn the_same_text_with_other_line_breaks_is_the_same_copy() {
        assert!(same_text("a\r\nb\n", "a\nb\n") && same_text("", ""));
        assert!(!same_text("a\nb", "a\nb\n") && !same_text("a", "b"));
    }
}
