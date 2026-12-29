//! Back and forward in Notes, as in a web browser.
//!
//! The places are the notes home page, the page of a notebook or folder, a
//! note, a document from another folder and the graph. Whatever
//! changes the place (the sidebar, a link, search, a task, the graph) is
//! noticed once per frame by [`observe`], so every way of opening a note can
//! be gone back from without each one saying so. Renames and moves rewrite
//! the places ([`Trail::follow`]); a note that is gone is skipped.
use super::*;
use crate::notes::graph::Kind;

/// Most places remembered behind (and ahead).
const MAX_PLACES: usize = 100;

/// Somewhere in Notes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// The home page, or (named) the page of a folder: no note open.
    Home(String),
    Note(String),
    /// A document from outside the Magnetite folder.
    Outside(PathBuf),
    /// The graph, and what it showed.
    Graph { kind: Kind, focus: Option<String>, notebook: String },
}

/// [`Place`] without owning its strings, to compare with every frame.
#[derive(Clone, Copy, Debug)]
enum Now<'a> {
    Home(&'a str),
    Note(&'a str),
    Outside(&'a Path),
    Graph { kind: Kind, focus: Option<&'a str>, notebook: &'a str },
}

impl Now<'_> {
    fn to_place(self) -> Place {
        match self {
            Now::Home(folder) => Place::Home(folder.to_owned()),
            Now::Note(rel) => Place::Note(rel.to_owned()),
            Now::Outside(path) => Place::Outside(path.to_owned()),
            Now::Graph { kind, focus, notebook } => {
                Place::Graph { kind, focus: focus.map(str::to_owned), notebook: notebook.to_owned() }
            }
        }
    }
}

impl Place {
    fn is(&self, now: Now) -> bool {
        match (self, now) {
            (Place::Home(a), Now::Home(b)) => a == b,
            (Place::Note(a), Now::Note(b)) => a == b,
            (Place::Outside(a), Now::Outside(b)) => a == b,
            (Place::Graph { kind, focus, notebook }, Now::Graph { kind: k, focus: f, notebook: n }) => {
                *kind == k && focus.as_deref() == f && notebook == n
            }
            _ => false,
        }
    }

    /// Both are the graph (whatever it shows), or the same place.
    fn same_page(&self, now: Now) -> bool {
        matches!((self, now), (Place::Graph { .. }, Now::Graph { .. })) || self.is(now)
    }

    /// The place after the note or folder `old` became `new`.
    fn follow(&mut self, old: &str, new: &str) {
        match self {
            Place::Outside(_) => {}
            Place::Home(rel) | Place::Note(rel) => {
                if let Some(r) = rewrite_rel(old, new, rel) {
                    *rel = r;
                }
            }
            Place::Graph { focus, notebook, .. } => {
                if let Some(r) = focus.as_deref().and_then(|f| rewrite_rel(old, new, f)) {
                    *focus = Some(r);
                }
                if let Some(r) = rewrite_rel(old, new, notebook) {
                    *notebook = r;
                }
            }
        }
    }

    /// "Back to …": the place in words.
    fn describe(&self, titles: &crate::notes::names::NoteTitles) -> String {
        match self {
            Place::Home(folder) if folder.is_empty() => "Notes home".to_owned(),
            Place::Home(rel) | Place::Note(rel) => format!("\u{201c}{}\u{201d}", shorten(&titles.label(rel), 40)),
            Place::Outside(path) => format!("\u{201c}{}\u{201d}", shorten(&crate::notes::outside::file_name(path), 40)),
            Place::Graph { .. } => "the graph".to_owned(),
        }
    }
}

/// Where Notes is, and the places behind and ahead of it.
#[derive(Debug, Default)]
pub(super) struct Trail {
    here: Option<Place>,
    back: Vec<Place>,
    forward: Vec<Place>,
}

impl Trail {
    /// Note where Notes is now. Arriving somewhere else puts the last place
    /// behind and forgets the places ahead; a change within the graph (what
    /// it shows) only updates it.
    fn observe(&mut self, now: Now) {
        match &mut self.here {
            Some(here) if here.is(now) => {}
            Some(here) if here.same_page(now) => *here = now.to_place(),
            Some(here) => {
                let was = std::mem::replace(here, now.to_place());
                push(&mut self.back, was);
                self.forward.clear();
            }
            None => self.here = Some(now.to_place()),
        }
    }

    /// Keep the places right after the note or folder `old` became `new`.
    pub(super) fn follow(&mut self, old: &str, new: &str) {
        for place in self.here.iter_mut().chain(&mut self.back).chain(&mut self.forward) {
            place.follow(old, new);
        }
    }

    /// The place Back (or Forward) goes to.
    fn next(&self, back: bool) -> Option<&Place> {
        if back { self.back.last() } else { self.forward.last() }
    }
}

fn push(stack: &mut Vec<Place>, place: Place) {
    if stack.last() != Some(&place) {
        stack.push(place);
    }
    if stack.len() > MAX_PLACES {
        stack.remove(0);
    }
}

/// Where Notes is now.
fn now(st: &AppState) -> Now<'_> {
    let graph = &st.notes_ui.graph;
    if graph.shown {
        let f = &graph.filter;
        Now::Graph { kind: f.kind, focus: f.focus.as_deref(), notebook: &f.notebook }
    } else if let Some(doc) = st.outside.as_ref() {
        Now::Outside(&doc.path)
    } else {
        match st.open_note.as_ref() {
            Some(n) => Now::Note(&n.rel),
            None => Now::Home(&st.notes_ui.home.folder),
        }
    }
}

/// Note where Notes is now (once per frame, before drawing).
pub(super) fn observe(st: &mut AppState) {
    let now = now(st);
    // Borrowing `st` for `now` and `trail` at once needs the split.
    let place = match st.notes_ui.trail.here.as_ref() {
        Some(here) if here.is(now) => return,
        _ => now.to_place(),
    };
    st.notes_ui.trail.observe(place_ref(&place));
}

fn place_ref(place: &Place) -> Now<'_> {
    match place {
        Place::Home(folder) => Now::Home(folder),
        Place::Note(rel) => Now::Note(rel),
        Place::Outside(path) => Now::Outside(path),
        Place::Graph { kind, focus, notebook } => Now::Graph { kind: *kind, focus: focus.as_deref(), notebook },
    }
}

/// Whether `place` can still be gone to.
fn reachable(st: &AppState, place: &Place) -> bool {
    match place {
        Place::Note(rel) => st.notes.entries.iter().any(|e| !e.is_dir && e.rel == *rel),
        Place::Outside(path) => path.is_file(),
        Place::Home(folder) => folder.is_empty() || is_dir(&st.notes.entries, folder),
        Place::Graph { .. } => true,
    }
}

/// Go there, with the open note already saved. Returns false when Notes
/// couldn't get there (that was reported).
fn arrive(st: &mut AppState, place: &Place) -> bool {
    match place {
        Place::Home(folder) => {
            super::home::show(st, folder);
            true
        }
        Place::Outside(path) => super::outside::open_path(st, path) && {
            st.notes_ui.graph.shown = false;
            true
        },
        // Opening a note leaves the graph.
        Place::Note(rel) => open_note(st, rel) && {
            st.notes_ui.graph.shown = false;
            true
        },
        Place::Graph { kind, focus, notebook } => {
            super::graph::show_spot(st, *kind, focus.clone(), notebook.clone());
            true
        }
    }
}

/// Go back (or forward) a place, skipping notes that are gone or can't be
/// opened.
pub(super) fn go(st: &mut AppState, back: bool) {
    observe(st);
    if st.notes_ui.trail.next(back).is_none() {
        return;
    }
    // The open note is saved (and named) before leaving it, so the places
    // follow a new name. If it can't be saved (that was reported), Notes
    // stays where it is and the place can be gone to once it can.
    commit_title(st);
    if !st.save_open_note() || !st.flush_outside() {
        return;
    }
    loop {
        let trail = &mut st.notes_ui.trail;
        let Some(target) = (if back { trail.back.pop() } else { trail.forward.pop() }) else { return };
        if !reachable(st, &target) {
            continue;
        }
        let beside = match &target {
            Place::Note(rel) => st.shown_beside(rel),
            Place::Outside(path) => st.notes_beside() && st.outside_beside().is_some_and(|d| d.path == *path),
            _ => false,
        };
        if beside {
            // The other pane shows it, and becomes active: this one stays.
            arrive(st, &target);
            let trail = &mut st.notes_ui.trail;
            if back { trail.back.push(target) } else { trail.forward.push(target) }
            return;
        }
        if !arrive(st, &target) {
            // The note being left still couldn't be saved (opening another
            // note saves it again, to finish naming it): stay, and keep the
            // place to go to once it can be. Otherwise the place itself
            // couldn't be opened: pass over it.
            if st.open_note.as_ref().is_some_and(|n| n.is_dirty()) || st.outside.as_ref().is_some_and(|d| d.is_dirty()) {
                let trail = &mut st.notes_ui.trail;
                if back { trail.back.push(target) } else { trail.forward.push(target) }
                return;
            }
            continue;
        }
        let trail = &mut st.notes_ui.trail;
        if let Some(was) = trail.here.replace(target) {
            push(if back { &mut trail.forward } else { &mut trail.back }, was);
        }
        return;
    }
}

/// Back and forward buttons, added in `order` (`[true, false]` puts Back
/// first: reversed for a right-to-left row).
pub(super) fn buttons(ui: &mut egui::Ui, st: &AppState, order: [bool; 2], actions: &mut Vec<Action>) {
    let trail = &st.notes_ui.trail;
    for back in order {
        let (icon, word, shortcut) =
            if back { (Icon::Back, "Back", Shortcut::GoBack) } else { (Icon::Forward, "Forward", Shortcut::GoForward) };
        let next = trail.next(back);
        let tip = match next {
            Some(place) => st.keymap.tip(&format!("{word} to {}", place.describe(&st.notes.titles)), shortcut),
            None => st.keymap.tip(word, shortcut),
        };
        let r = ui.add_enabled_ui(next.is_some(), |ui| icons::button(ui, icon, false, &tip)).inner;
        if r.clicked() {
            actions.push(Action::Go(back));
        }
    }
}

/// Whether there is anywhere to go back or forward to.
pub(super) fn any(st: &AppState) -> bool {
    let trail = &st.notes_ui.trail;
    !trail.back.is_empty() || !trail.forward.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(rel: &str) -> Place {
        Place::Note(rel.into())
    }

    fn graph(focus: &str) -> Place {
        Place::Graph { kind: Kind::Nearby, focus: Some(focus.into()), notebook: String::new() }
    }

    #[test]
    fn new_places_go_behind_and_changes_in_the_graph_do_not() {
        let mut t = Trail::default();
        for p in [note("A.md"), note("A.md"), graph("A.md")] {
            t.observe(place_ref(&p));
        }
        assert_eq!(t.back, [note("A.md")]);
        // Showing all notes instead is still the graph.
        let all = Place::Graph { kind: Kind::All, focus: Some("A.md".into()), notebook: String::new() };
        t.observe(place_ref(&all));
        assert_eq!(t.back, [note("A.md")]);
        assert_eq!(t.here, Some(all));
        t.observe(Now::Note("B.md"));
        assert_eq!(t.back.len(), 2);
        assert_eq!(t.next(true).map(|p| p.describe(&Default::default())).as_deref(), Some("the graph"));

        t.forward.push(note("C.md"));
        t.observe(Now::Home(""));
        assert!(t.forward.is_empty(), "a new place forgets the way forward");
        assert_eq!(t.next(true), Some(&note("B.md")));
    }

    #[test]
    fn places_follow_renames_and_moves() {
        let mut t = Trail::default();
        for p in [note("Bio/Cells.md"), graph("Bio/Cells.md"), note("Bio/Lab.md")] {
            t.observe(place_ref(&p));
        }
        t.follow("Bio", "Biology");
        assert_eq!(t.back, [note("Biology/Cells.md"), Place::Graph { kind: Kind::Nearby, focus: Some("Biology/Cells.md".into()), notebook: String::new() }]);
        assert_eq!(t.here, Some(note("Biology/Lab.md")));
        let mut nb = Place::Graph { kind: Kind::Notebook, focus: None, notebook: "Bio".into() };
        nb.follow("Bio", "Biology");
        assert_eq!(nb, Place::Graph { kind: Kind::Notebook, focus: None, notebook: "Biology".into() });
        // Moved into another notebook, it is still a notebook of its own.
        nb.follow("Biology", "Archive/Biology");
        assert_eq!(nb, Place::Graph { kind: Kind::Notebook, focus: None, notebook: "Archive/Biology".into() });
        nb.follow("Bio", "Elsewhere");
        assert_eq!(nb, Place::Graph { kind: Kind::Notebook, focus: None, notebook: "Archive/Biology".into() }, "another notebook");
    }

    #[test]
    fn the_trail_stays_short() {
        let mut t = Trail::default();
        for i in 0..(MAX_PLACES + 20) {
            t.observe(Now::Note(&format!("{i}.md")));
        }
        assert_eq!(t.back.len(), MAX_PLACES);
        assert_eq!(t.back[0], note("19.md"));
    }
}
