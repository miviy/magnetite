//! The graph page: notes as dots and the links between them as lines.
//!
//! It opens on the open note and the notes linked to it ("Nearby"), and can
//! show one notebook or every note instead. Clicking a dot or a name opens
//! that note; Back returns to the graph as it was left, with the note just
//! visited marked, so the next link is one click away.
//!
//! The graph is built from the link index (no file is read here) and rebuilt
//! only when the notes, their links or the choices change. Its layout keeps
//! where every note was, so switching views or coming back doesn't shuffle
//! anything. The simulation runs only while the layout settles or a note is
//! dragged; a settled graph repaints only on input.
use super::*;
use std::collections::HashMap;

use eframe::egui::{vec2, Vec2};

use crate::notes::graph::{Doc, Filter, Graph, Kind, Layout as Placement, MAX_DEPTH};
use crate::notes::links::fold;

const MIN_ZOOM: f32 = 0.08;
const MAX_ZOOM: f32 = 4.0;
/// Fitting never zooms in further than this, so a few notes aren't huge.
const FIT_MAX_ZOOM: f32 = 1.8;
/// Room around the notes when fitting them in view.
const FIT_MARGIN: f32 = 60.0;
const LABEL_SIZE: f32 = 12.5;
/// Longer names are shortened (the tooltip has all of it).
const LABEL_CHARS: usize = 36;
/// Names of ordinary notes fade out below this zoom (the dots stay); the
/// most linked ones last to a third of it.
const LABEL_ZOOM: f32 = 0.5;
/// Simulation work per frame while the layout settles.
const STEP_BUDGET: Duration = Duration::from_millis(5);
const STEPS_PER_FRAME: usize = 3;
/// A new layout first cools this far before it is drawn, so it never
/// starts as a tangle, within this much time.
const WARM_ALPHA: f32 = 0.25;
const WARM_BUDGET: Duration = Duration::from_millis(20);
/// Side of the cells that labels are sorted into to find overlaps.
const LABEL_CELL: f32 = 64.0;
/// One mouse-wheel line zooms by this factor.
const WHEEL_ZOOM: f32 = 1.15;

/// What the graph was built from: link index generation, notes scan and
/// the choices.
type BuildKey = (u64, ScanKey, Filter);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drag {
    /// Moving the view.
    Pan,
    /// Moving a note.
    Node(usize),
}

/// Where a search that matches nothing shown would find a note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Elsewhere {
    Nowhere,
    /// All notes would show it.
    InAll,
    /// There is one, but what Show leaves out hides it.
    LeftOut,
}

/// The graph page's state (lives in `NotesUi`).
pub(crate) struct GraphView {
    /// Drawn instead of the note page and the home page.
    pub(super) shown: bool,
    pub(super) filter: Filter,
    query: String,
    /// Nodes whose name matches `query`, best first.
    matches: Vec<usize>,
    /// The match being shown (an index into `matches`).
    current: usize,
    /// The query and graph shape `matches` were found for.
    found_for: Option<(String, u64)>,
    /// Notes outside this view match the query.
    /// With no match here: whether all notes would show one.
    elsewhere: Elsewhere,
    graph: Graph,
    /// Per node: its name as drawn, its folded name (for finding) and the
    /// drawn name's size once measured.
    labels: Vec<String>,
    keys: Vec<String>,
    label_size: Vec<Option<Vec2>>,
    layout: Placement,
    built: Option<BuildKey>,
    shape: u64,
    /// Where each note was last placed, by path, so it stays there.
    known: HashMap<String, Pos2>,
    /// The world point in the middle of the view, and the zoom.
    cam: Pos2,
    zoom: f32,
    /// Where the view is gliding to.
    goal: Option<(Pos2, f32)>,
    /// Keep everything in view while the layout settles (until the view is
    /// moved by hand).
    fit: bool,
    /// Fit at once on the next frame, without gliding.
    snap: bool,
    drag: Option<Drag>,
    /// The node a menu was opened on (`None`: on the background).
    menu: Option<usize>,
    /// Names drawn last frame (node, rect), for pointing at a name.
    drawn: Vec<(usize, Rect)>,
    /// The note last opened from the graph, marked when coming back.
    visited: Option<String>,
    // Reused buffers.
    lit: Vec<bool>,
    order: Vec<(u8, u32, usize)>,
    cells: Vec<Vec<u32>>,
    placed: Vec<Rect>,
    screen: Vec<Pos2>,
    lit_edges: Vec<(Pos2, Pos2)>,
}

impl Default for GraphView {
    fn default() -> Self {
        Self {
            shown: false,
            filter: Filter::default(),
            query: String::new(),
            matches: Vec::new(),
            current: 0,
            found_for: None,
            elsewhere: Elsewhere::Nowhere,
            graph: Graph::default(),
            labels: Vec::new(),
            keys: Vec::new(),
            label_size: Vec::new(),
            layout: Placement::default(),
            built: None,
            shape: 0,
            known: HashMap::new(),
            cam: Pos2::ZERO,
            zoom: 1.0,
            goal: None,
            fit: true,
            snap: true,
            drag: None,
            menu: None,
            drawn: Vec::new(),
            visited: None,
            lit: Vec::new(),
            order: Vec::new(),
            cells: Vec::new(),
            placed: Vec::new(),
            screen: Vec::new(),
            lit_edges: Vec::new(),
        }
    }
}

impl NotesUi {
    /// Leave the graph for the note (or the home page) under it. Returns
    /// whether it was shown.
    pub fn close_graph(&mut self) -> bool {
        std::mem::take(&mut self.graph.shown)
    }

    /// A note was opened: it shows instead of the graph.
    pub(crate) fn note_opened(&mut self) {
        self.graph.shown = false;
    }
}

#[cfg(test)]
impl NotesUi {
    /// Whether the graph is still moving (and asking for frames).
    pub(crate) fn graph_moving(&self) -> bool {
        let view = &self.graph;
        view.layout.running() || view.goal.is_some() || view.drag.is_some()
    }

    pub(crate) fn graph_filter_mut(&mut self) -> &mut Filter {
        &mut self.graph.filter
    }

    /// The note opened from the graph last (ringed there).
    pub(crate) fn graph_visited(&self) -> Option<&str> {
        self.graph.visited.as_deref()
    }

    /// Type `text` into the sidebar's filter.
    pub(crate) fn set_sidebar_filter(&mut self, text: &str) {
        text.clone_into(&mut self.filter);
        self.filter_dirty = true;
    }

    pub(crate) fn sidebar_filter(&self) -> &str {
        &self.filter
    }
}

/// Show the graph around the open note (or of every note, with none open).
pub(super) fn show(st: &mut AppState) {
    commit_title(st);
    // Its unsaved links belong in the graph, and a new first line names it
    // as saving it anywhere else would. If it can't be saved (that was
    // reported), it stays in view.
    if !st.save_open_note() {
        return;
    }
    st.notes_ui.close_history();
    let focus = st.open_note.as_ref().map(|n| n.rel.clone());
    let notebook = match focus.as_deref() {
        Some(rel) => home_folder(&st.notes.entries, parent_rel(rel)).to_owned(),
        None => st.notes_ui.current_folder.as_deref().map(|f| home_folder(&st.notes.entries, f).to_owned()).unwrap_or_default(),
    };
    let kind = if focus.is_some() { Kind::Nearby } else { Kind::All };
    show_spot(st, kind, focus, notebook);
}

/// Show the graph of `kind` about `focus` and `notebook`.
pub(super) fn show_spot(st: &mut AppState, kind: Kind, focus: Option<String>, notebook: String) {
    let focus = focus.filter(|f| st.notes.entries.iter().any(|e| !e.is_dir && e.rel == *f));
    let kind = if kind == Kind::Nearby && focus.is_none() { Kind::All } else { kind };
    let view = &mut st.notes_ui.graph;
    let f = &mut view.filter;
    let moved = f.kind != kind || f.focus != focus || f.notebook != notebook;
    f.kind = kind;
    f.focus = focus;
    f.notebook = notebook;
    if moved || !view.shown && view.built.is_none() {
        view.fit = true;
        view.snap = true;
    }
    view.shown = true;
    view.menu = None;
}

/// Draws the graph page when it is shown. Returns whether it was.
pub(super) fn page(ui: &mut egui::Ui, st: &mut AppState) -> bool {
    if !st.notes_ui.graph.shown {
        return false;
    }
    prepare(st);
    let pal = theme::palette(ui, &st.settings);
    let mut actions: Vec<Action> = Vec::new();
    egui::Panel::top("graph_bar")
        .resizable(false)
        .frame(egui::Frame::NONE.inner_margin(Margin { left: 0, right: 0, top: 0, bottom: 6 }))
        .show(ui, |ui| header(ui, st, &pal, &mut actions));
    canvas(ui, st, &pal, &mut actions);
    apply_all(ui, st, actions);
    true
}

// ---------------------------------------------------------------------------
// Building
// ---------------------------------------------------------------------------

/// Rebuild the graph if the notes, their links or the choices changed.
fn prepare(st: &mut AppState) {
    let mut key: BuildKey = (st.notes_ui.links.generation(), scan_key(st), st.notes_ui.graph.filter.clone());
    if st.notes_ui.graph.built.as_ref() == Some(&key) {
        return;
    }
    // The note Nearby is about is gone (trashed, or removed outside the
    // app): show every note rather than nothing.
    let f = &key.2;
    if f.kind == Kind::Nearby && !f.focus.as_deref().is_some_and(|rel| st.notes.entries.iter().any(|e| !e.is_dir && e.rel == rel)) {
        show_spot(st, Kind::All, None, key.2.notebook.clone());
        key.2 = st.notes_ui.graph.filter.clone();
    }
    let nui = &mut st.notes_ui;
    let graph = Graph::build(docs(&st.notes.entries), nui.links.note_edges(), &key.2);
    let view = &mut nui.graph;
    let new = &key.2;
    let refocus = view.built.as_ref().is_none_or(|(_, _, f)| {
        f.kind != new.kind || f.focus != new.focus || f.notebook != new.notebook || f.depth != new.depth
    });
    // A note's neighbours are laid out afresh around it, so it is in the
    // middle and its graph looks the same each time it is shown.
    let afresh = new.kind == Kind::Nearby
        && view.built.as_ref().is_none_or(|(_, _, f)| f.kind != Kind::Nearby || f.focus != new.focus);
    view.built = Some(key);
    install(view, graph, refocus, afresh, &st.notes.entries);
}

/// Every document the graph can show.
fn docs(entries: &[NoteEntry]) -> impl Iterator<Item = Doc<'_>> {
    entries
        .iter()
        .filter(|e| !e.is_dir && e.format.is_some())
        .map(|e| Doc { rel: &e.rel, note: e.format == Some(Format::Markdown), in_notebook: !e.notebook().is_empty() })
}

/// Show `graph`, keeping every note that was already placed where it was
/// (unless `afresh`).
fn install(view: &mut GraphView, graph: Graph, refocus: bool, afresh: bool, entries: &[NoteEntry]) {
    for (node, p) in view.graph.nodes.iter().zip(&view.layout.pos) {
        view.known.insert(node.rel.clone(), *p);
    }
    if view.known.len() > graph.nodes.len() {
        let present: HashSet<&str> = entries.iter().filter(|e| !e.is_dir).map(|e| e.rel.as_str()).collect();
        view.known.retain(|rel, _| present.contains(rel.as_str()));
    }
    view.labels = graph.nodes.iter().map(|n| crate::widgets::ellipsize(&n.label, LABEL_CHARS)).collect();
    view.keys = graph.nodes.iter().map(|n| fold(&n.label)).collect();
    view.label_size = vec![None; graph.nodes.len()];
    view.found_for = None;
    let shape = graph.shape();
    let same = shape == view.shape && !refocus;
    view.shape = shape;
    if same {
        // The same notes and links (Notes rescans every few seconds):
        // nothing moves, a note being dragged stays in hand, an open menu
        // keeps its note and the names can still be clicked where they are.
        view.graph = graph;
        return;
    }
    view.drawn.clear();
    view.drag = None;
    view.menu = None;
    let nowhere = HashMap::new();
    let known = if afresh { &nowhere } else { &view.known };
    let fresh = graph.nodes.iter().filter(|n| !known.contains_key(&n.rel)).count();
    let mut layout = Placement::new(&graph, known);
    layout.heat(if fresh * 2 > graph.nodes.len() {
        1.0
    } else if fresh > 0 || refocus {
        0.5
    } else {
        // Only links changed.
        0.2
    });
    // Cool a fresh layout before it is first drawn.
    let start = Instant::now();
    while layout.alpha() > WARM_ALPHA && start.elapsed() < WARM_BUDGET {
        layout.tick();
    }
    view.layout = layout;
    view.graph = graph;
    if refocus {
        view.fit = true;
    }
}

// ---------------------------------------------------------------------------
// The bar above the graph
// ---------------------------------------------------------------------------

fn header(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette, actions: &mut Vec<Action>) {
    // Narrow pages put the choices on a row of their own.
    let wide = ui.available_width() >= 780.0;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        trail::buttons(ui, st, [true, false], actions);
        ui.add_space(8.0);
        ui.label(RichText::new("Graph").font(theme::bold(15.0)));
        ui.add_space(14.0);
        if wide {
            choices(ui, st, pal);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let tip = if st.open_note.is_some() { "Back to the note  Esc" } else { "Back to your notes  Esc" };
            if icons::button(ui, Icon::Close, false, tip).clicked() {
                actions.push(Action::CloseGraph);
            }
            ui.add_space(4.0);
            find_field(ui, st, pal, actions);
        });
    });
    if !wide {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            choices(ui, st, pal);
        });
    }
}

/// Which notes to show: around the note, a notebook or all; how far, which
/// notebook, and what to leave out.
fn choices(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette) {
    let has_notebooks = st.notes.notebooks().next().is_some();
    let view = &mut st.notes_ui.graph;
    let f = &mut view.filter;
    let mut options: Vec<(Kind, &str, String)> = Vec::with_capacity(3);
    if let Some(focus) = f.focus.as_deref() {
        options.push((Kind::Nearby, "Nearby", format!("\u{201c}{}\u{201d} and the notes linked to it", display_name(focus))));
    }
    if has_notebooks {
        options.push((Kind::Notebook, "Notebook", "Every note in one notebook or folder".to_owned()));
    }
    options.push((Kind::All, "All notes", "Every note and how they link".to_owned()));
    let mut kind = f.kind;
    if crate::widgets::segmented(ui, &mut kind, &options, false) {
        f.kind = kind;
    }
    ui.add_space(6.0);
    match f.kind {
        Kind::Nearby => {
            let r = icons::menu_button(ui, depth_label(f.depth), "How many links away from the note to show");
            egui::Popup::menu(&r).show(|ui| {
                for d in 1..=MAX_DEPTH {
                    if ui.add(egui::Button::selectable(f.depth == d, depth_label(d))).clicked() {
                        f.depth = d;
                        ui.close();
                    }
                }
            });
        }
        Kind::Notebook => {
            let name = if f.notebook.is_empty() { "Outside notebooks".to_owned() } else { crate::notes::store::display_name(&f.notebook).into_owned() };
            let r = icons::menu_button(ui, name, "Which notebook or folder to show");
            let outside = st.notes.notes().any(|e| e.notebook().is_empty());
            egui::Popup::menu(&r).show(|ui| {
                ui.set_min_width(180.0);
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    // Notebooks, and the folders that hold them.
                    for d in st.notes.entries.iter().filter(|e| e.is_dir && (e.is_notebook() || e.notebook().is_empty())) {
                        if ui.add(egui::Button::selectable(f.notebook == d.rel, indented(d))).clicked() {
                            f.notebook.clone_from(&d.rel);
                            ui.close();
                        }
                    }
                });
                if outside {
                    ui.separator();
                    let item = egui::Button::selectable(f.notebook.is_empty(), "Outside notebooks");
                    if ui.add(item).on_hover_text("Notes at the top level or in folders, not in a notebook").clicked() {
                        f.notebook.clear();
                        ui.close();
                    }
                }
            });
        }
        Kind::All => {}
    }
    // Accent while something is left out, so it isn't forgotten.
    let (label, tip) = if f.unlinked && f.documents {
        (RichText::new("Show"), "Leave out notes to see the rest more clearly")
    } else {
        (RichText::new("Show").color(pal.accent), "Some notes are left out")
    };
    let r = icons::menu_button(ui, label, tip);
    egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        ui.set_min_width(220.0);
        ui.checkbox(&mut f.unlinked, "Notes without links")
            .on_hover_text("Notes that link to none of the notes shown, and that none of them link to");
        ui.checkbox(&mut f.documents, "Other documents")
            .on_hover_text("Plain text, LaTeX, code and data files as well as Markdown notes");
    });
}

fn depth_label(depth: u8) -> &'static str {
    match depth {
        1 => "Direct links",
        2 => "Within 2 links",
        _ => "Within 3 links",
    }
}

/// Finding a note: matches are marked and the view glides to them.
/// Enter shows the next one, Shift+Enter the one before, ⌘/Ctrl+Enter opens it.
fn find_field(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette, actions: &mut Vec<Action>) {
    let all_kind = st.notes_ui.graph.filter.kind == Kind::All;
    refresh_matches(st);
    let view = &mut st.notes_ui.graph;
    let w = (ui.available_width() - 90.0).clamp(110.0, 210.0);
    // The choices before it change with the view, so its id is fixed.
    let id = Some(egui::Id::new("graph_find"));
    let r = crate::widgets::search_field_as(ui, id, &mut view.query, "Find a note", w);
    if r.changed() {
        view.found_for = None;
        view.current = 0;
        // The first match is shown as soon as it is found (next frame).
        view.goal = None;
        view.fit = false;
    }
    let open_keys = if ui.ctx().os() == egui::os::OperatingSystem::Mac { "\u{2318}Enter" } else { "Ctrl+Enter" };
    let r = r.on_hover_text(format!(
        "Marks the notes whose name contains this text. Enter shows the next one, Shift+Enter the one before, {open_keys} opens it, Esc clears."
    ));
    // The field keeps the focus on ⌘/Ctrl+Enter (a plain Enter ends it).
    let open = r.has_focus() && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::Enter));
    if open {
        // For the text typed with it, too.
        refresh_matches(st);
        let view = &st.notes_ui.graph;
        if let Some(&i) = view.matches.get(view.current) {
            actions.push(Action::GraphOpen(view.graph.nodes[i].rel.clone()));
        }
    }
    let view = &mut st.notes_ui.graph;
    if r.lost_focus() {
        let (enter, shift, escape) = ui.input(|i| (i.key_pressed(Key::Enter), i.modifiers.shift, i.key_pressed(Key::Escape)));
        if escape {
            view.query.clear();
            view.found_for = None;
        } else if enter && !view.matches.is_empty() {
            let n = view.matches.len();
            view.current = if shift { (view.current + n - 1) % n } else { (view.current + 1) % n };
            view.goal = Some((view.layout.pos[view.matches[view.current]], view.zoom.max(0.9)));
            view.fit = false;
            r.request_focus();
        } else if enter && view.elsewhere == Elsewhere::InAll && !all_kind {
            view.filter.kind = Kind::All;
            r.request_focus();
        }
    }
    if view.query.trim().is_empty() {
        return;
    }
    // Laid out right to left: this sits before the field.
    let (text, tip) = match view.matches.len() {
        0 if view.elsewhere == Elsewhere::InAll && !all_kind => {
            ("Not here".to_owned(), "Matching notes aren't in this view. Press Enter to look in all notes.")
        }
        0 if view.elsewhere == Elsewhere::LeftOut => ("Left out".to_owned(), "Matching notes are left out. Choose what to show under Show."),
        0 => ("No match".to_owned(), ""),
        n => (format!("{} of {n}", view.current + 1), ""),
    };
    let label = ui.label(RichText::new(text).small().color(pal.muted));
    if !tip.is_empty() {
        label.on_hover_text(tip);
    }
}

/// Find the notes whose name contains the query, if it or the graph changed.
fn refresh_matches(st: &mut AppState) {
    let nui = &mut st.notes_ui;
    let view = &mut nui.graph;
    let q = fold(view.query.trim());
    if view.found_for.as_ref().is_some_and(|(fq, shape)| *fq == q && *shape == view.shape) {
        return;
    }
    let first = view.found_for.is_none() || view.found_for.as_ref().is_some_and(|(fq, _)| *fq != q);
    view.matches.clear();
    view.elsewhere = Elsewhere::Nowhere;
    if !q.is_empty() {
        let mut found: Vec<(u8, usize, std::cmp::Reverse<u32>, usize)> = view
            .keys
            .iter()
            .enumerate()
            .filter_map(|(i, key)| {
                let at = key.find(&q)?;
                let rank = if key.len() == q.len() { 0 } else if at == 0 { 1 } else { 2 };
                Some((rank, key.len(), std::cmp::Reverse(view.graph.nodes[i].degree()), i))
            })
            .collect();
        found.sort_unstable();
        view.matches.extend(found.into_iter().map(|m| m.3));
        if view.matches.is_empty() && docs(&st.notes.entries).any(|d| fold(crate::notes::format::label(d.rel)).contains(&q)) {
            // All notes would show it, unless what Show leaves out hides it.
            let all = Filter { kind: Kind::All, ..view.filter.clone() };
            let graph = Graph::build(docs(&st.notes.entries), nui.links.note_edges(), &all);
            let shown = graph.nodes.iter().any(|n| fold(&n.label).contains(&q));
            view.elsewhere = if shown { Elsewhere::InAll } else { Elsewhere::LeftOut };
        }
    }
    view.current = view.current.min(view.matches.len().saturating_sub(1));
    if first {
        if let Some(&i) = view.matches.first() {
            view.current = 0;
            view.goal = Some((view.layout.pos[i], view.zoom.max(0.9)));
            view.fit = false;
        }
    }
    view.found_for = Some((q, view.shape));
}

// ---------------------------------------------------------------------------
// The canvas
// ---------------------------------------------------------------------------

/// From graph coordinates to the screen and back.
#[derive(Clone, Copy)]
struct View {
    origin: Pos2,
    cam: Pos2,
    zoom: f32,
}

impl View {
    fn screen(&self, p: Pos2) -> Pos2 {
        self.origin + (p - self.cam) * self.zoom
    }

    fn world(&self, s: Pos2) -> Pos2 {
        self.cam + (s - self.origin) / self.zoom
    }
}

/// A dot's radius on screen: bigger for well-linked notes, shrinking as
/// the view zooms out (but less than the distances do).
fn radius(degree: u32, zoom: f32) -> f32 {
    let r = (4.0 + 1.6 * (degree as f32).sqrt()).min(13.0);
    let scale = if zoom < 1.0 { zoom.powf(0.7) } else { zoom.powf(0.35) };
    (r * scale).max(2.0)
}

/// The view that shows every note in `rect`.
fn fitted(layout: &Placement, rect: Rect) -> (Pos2, f32) {
    let b = layout.bounds();
    if !b.is_finite() {
        return (Pos2::ZERO, 1.0);
    }
    let room = (rect.size() - Vec2::splat(2.0 * FIT_MARGIN)).max(Vec2::splat(40.0));
    let zoom = (room.x / b.width().max(1.0)).min(room.y / b.height().max(1.0)).clamp(MIN_ZOOM, FIT_MAX_ZOOM);
    (b.center(), zoom)
}

fn zoom_at(view: &mut GraphView, origin: Pos2, at: Pos2, factor: f32) {
    let world = view.cam + (at - origin) / view.zoom;
    view.zoom = (view.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
    view.cam = world - (at - origin) / view.zoom;
    view.fit = false;
    view.goal = None;
}

/// The note under `p`: a name drawn last frame, else the nearest dot.
fn hit(view: &GraphView, v: &View, p: Pos2) -> Option<usize> {
    if let Some(&(i, _)) = view.drawn.iter().rev().find(|(i, r)| *i < view.graph.nodes.len() && r.contains(p)) {
        return Some(i);
    }
    let mut best: Option<(f32, usize)> = None;
    for (i, wp) in view.layout.pos.iter().enumerate() {
        let r = radius(view.graph.nodes[i].degree(), v.zoom) + 5.0;
        let d = (v.screen(*wp) - p).length_sq();
        if d <= r * r && best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, i));
        }
    }
    best.map(|(_, i)| i)
}

fn canvas(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette, actions: &mut Vec<Action>) {
    let rect = ui.available_rect_before_wrap();
    if rect.width() < 40.0 || rect.height() < 40.0 {
        return;
    }
    let resp = ui.allocate_rect(rect, Sense::click_and_drag());
    let ctx = ui.ctx().clone();
    let open_rel = st.open_note.as_ref().map(|n| n.rel.clone());
    let view = &mut st.notes_ui.graph;

    // Let the layout settle a little more.
    if view.layout.running() {
        let start = Instant::now();
        for _ in 0..STEPS_PER_FRAME {
            view.layout.tick();
            if !view.layout.running() || start.elapsed() > STEP_BUDGET {
                break;
            }
        }
        ctx.request_repaint();
    }

    // Where to look.
    if view.snap {
        (view.cam, view.zoom) = fitted(&view.layout, rect);
        view.snap = false;
        view.goal = None;
    } else if view.fit {
        view.goal = Some(fitted(&view.layout, rect));
    }
    let origin = rect.center();
    if resp.hovered() {
        let (pinch, lines, points, at) = ui.input(|i| {
            let mut lines = 0.0;
            let mut points = Vec2::ZERO;
            for e in &i.events {
                if let egui::Event::MouseWheel { unit, delta, modifiers, .. } = e {
                    // With ⌘/Ctrl held egui reports the wheel as a zoom.
                    if modifiers.command || modifiers.ctrl {
                        continue;
                    }
                    match unit {
                        egui::MouseWheelUnit::Point => points += *delta,
                        _ => lines += delta.y,
                    }
                }
            }
            (i.zoom_delta(), lines, points, i.pointer.hover_pos())
        });
        let at = at.unwrap_or(origin);
        if (pinch - 1.0).abs() > 1e-4 {
            zoom_at(view, origin, at, pinch);
        }
        // A mouse wheel zooms; a trackpad's two-finger scroll moves around.
        if lines != 0.0 {
            zoom_at(view, origin, at, WHEEL_ZOOM.powf(lines));
        }
        if points != Vec2::ZERO {
            view.cam -= points / view.zoom;
            view.fit = false;
            view.goal = None;
        }
    }
    if let Some((cam, zoom)) = view.goal {
        let t = 0.25;
        view.cam = view.cam.lerp(cam, t);
        view.zoom += (zoom - view.zoom) * t;
        let close = (view.cam - cam).length() * view.zoom < 0.5 && (view.zoom - zoom).abs() < 0.002;
        if close {
            view.cam = cam;
            view.zoom = zoom;
            view.goal = None;
            if !view.layout.running() {
                view.fit = false;
            }
        } else {
            ctx.request_repaint();
        }
    }
    let v = View { origin, cam: view.cam, zoom: view.zoom };

    // Pointing, dragging and clicking.
    let pointer = resp.hover_pos().or_else(|| resp.interact_pointer_pos());
    if resp.drag_started_by(egui::PointerButton::Primary) {
        let from = ctx.input(|i| i.pointer.press_origin()).or(pointer);
        view.drag = Some(match from.and_then(|p| hit(view, &v, p)) {
            Some(i) => Drag::Node(i),
            None => Drag::Pan,
        });
        view.fit = false;
        view.goal = None;
    }
    if resp.dragged_by(egui::PointerButton::Primary) {
        match view.drag {
            Some(Drag::Node(i)) => {
                if let Some(p) = pointer {
                    view.layout.hold(i, v.world(p));
                    ctx.request_repaint();
                }
            }
            Some(Drag::Pan) => view.cam -= resp.drag_delta() / view.zoom,
            None => {}
        }
    }
    // Also when the drag ended out of sight (the page was left with the
    // button down, or the release was lost): a note held for good would
    // keep the layout running.
    if resp.drag_stopped() || (view.drag.is_some() && !resp.dragged()) {
        if let Some(Drag::Node(_)) = view.drag {
            view.layout.release();
            ctx.request_repaint();
        }
        view.drag = None;
    }
    let hot = match view.drag {
        Some(Drag::Node(i)) => Some(i),
        Some(Drag::Pan) => None,
        None => pointer.filter(|p| rect.contains(*p)).and_then(|p| hit(view, &v, p)),
    };
    let v = View { origin, cam: view.cam, zoom: view.zoom };
    if view.drag.is_some() {
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if hot.is_some() {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if resp.clicked() {
        if let Some(i) = hot {
            actions.push(Action::GraphOpen(view.graph.nodes[i].rel.clone()));
        }
    }
    if resp.secondary_clicked() {
        view.menu = hot;
    }
    let menu_node = view.menu.filter(|&i| i < view.graph.nodes.len());

    paint(ui, view, &v, rect, hot, open_rel.as_deref(), pal);

    let graph = &st.notes_ui.graph;
    resp.context_menu(|ui| {
        ui.set_min_width(190.0);
        match menu_node {
            Some(i) => node_menu(ui, &graph.graph.nodes[i], graph.filter.kind, graph.filter.focus.as_deref(), actions),
            None => {
                if ui.button("Fit everything in view").clicked() {
                    actions.push(Action::GraphFit);
                    ui.close();
                }
                if ui.button("Lay out again").on_hover_text("Forget where notes were moved and arrange them afresh").clicked() {
                    actions.push(Action::GraphRelayout);
                    ui.close();
                }
            }
        }
    });
    overlay(ui, st, rect, hot, pal, actions);
}

/// Where `node` is and how it is linked, for the line under the graph.
fn node_status(node: &crate::notes::graph::Node) -> String {
    let place = if node.folder.is_empty() { "Top level" } else { node.folder.as_str() };
    let links = match (node.links_to, node.linked_from) {
        (0, 0) => "no links yet".to_owned(),
        (to, 0) => format!("links to {}", plural(to as usize, "note")),
        (0, from) => format!("linked from {}", plural(from as usize, "note")),
        (to, from) => format!("links to {}, linked from {}", plural(to as usize, "note"), from),
    };
    format!("{place} \u{b7} {links}")
}

fn node_menu(ui: &mut egui::Ui, node: &crate::notes::graph::Node, kind: Kind, focus: Option<&str>, actions: &mut Vec<Action>) {
    if ui.button("Open").clicked() {
        actions.push(Action::GraphOpen(node.rel.clone()));
        ui.close();
    }
    let centred = kind == Kind::Nearby && focus == Some(node.rel.as_str());
    let nearby = ui.add_enabled(!centred, egui::Button::new("Show nearby notes"));
    if nearby.on_hover_text("This note and the notes linked to it").clicked() {
        actions.push(Action::GraphAround(node.rel.clone()));
        ui.close();
    }
    if ui.button("Show in sidebar").clicked() {
        actions.push(Action::RevealNote(node.rel.clone()));
        ui.close();
    }
}

fn plural(n: usize, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{n} {what}s") }
}

/// Zoom buttons, the count of notes and links, and what to do when there
/// is nothing to show.
fn overlay(ui: &mut egui::Ui, st: &AppState, rect: Rect, hot: Option<usize>, pal: &Palette, actions: &mut Vec<Action>) {
    let view = &st.notes_ui.graph;
    let g = &view.graph;
    let painter = ui.painter_at(rect);
    let small = FontId::proportional(12.0);

    // The counts, or the note under the pointer: its full name, where it
    // is and how it is linked.
    let (name, status) = match hot.and_then(|i| g.nodes.get(i)) {
        Some(node) => (Some(node.label.clone()), node_status(node)),
        None if g.nodes.is_empty() => (None, String::new()),
        None => {
            let mut status = format!("{}, {}", plural(g.nodes.len(), "note"), plural(g.edges.len(), "link"));
            if g.hidden_unlinked > 0 {
                status.push_str(&format!(" \u{b7} {} without links hidden", g.hidden_unlinked));
            }
            (None, status)
        }
    };
    if !status.is_empty() {
        let name = name.map(|n| painter.layout_no_wrap(n, theme::bold(12.0), ui.visuals().strong_text_color()));
        let rest = painter.layout_no_wrap(status, small.clone(), pal.muted);
        let gap = if name.is_some() { 8.0 } else { 0.0 };
        let w = name.as_ref().map_or(0.0, |n| n.size().x) + gap + rest.size().x;
        let h = rest.size().y.max(name.as_ref().map_or(0.0, |n| n.size().y));
        let line = Rect::from_min_size(rect.left_bottom() + vec2(4.0, -10.0 - h), vec2(w, h));
        // Kept readable over the lines behind it.
        painter.rect_filled(line.expand2(vec2(5.0, 3.0)), 4.0, ui.visuals().panel_fill.gamma_multiply(0.85));
        let mut x = line.left();
        if let Some(name) = name {
            x += name.size().x + gap;
            painter.galley(line.left_top(), name, pal.muted);
        }
        painter.galley(Pos2::new(x, line.bottom() - rest.size().y), rest, pal.muted);
    }

    let empty = match (g.nodes.len(), view.filter.kind) {
        (0, _) if g.hidden_unlinked > 0 => Some("None of these notes link to each other yet.\nTurn on \u{201c}Notes without links\u{201d} under Show to see them."),
        (0, Kind::Notebook) => Some("There are no notes here yet."),
        (0, _) => Some("No notes yet."),
        (1, Kind::Nearby) => Some("No links here yet. Type [[ in the note to link it to another note."),
        _ => None,
    };
    if let Some(text) = empty {
        let at = if g.nodes.is_empty() { rect.center() } else { rect.center_bottom() - vec2(0.0, 64.0) };
        for (k, line) in text.lines().enumerate() {
            let pos = at + vec2(0.0, k as f32 * 20.0);
            painter.text(pos, Align2::CENTER_CENTER, line, FontId::proportional(13.5), pal.muted);
        }
    }

    if g.nodes.is_empty() {
        return;
    }
    // Zoom out, zoom in and fit, bottom right.
    let w = icons::ICON_W * 3.0 + 12.0;
    let bar = Rect::from_min_size(rect.right_bottom() - vec2(w + 4.0, icons::BUTTON_H + 12.0), vec2(w, icons::BUTTON_H + 6.0));
    painter.rect_filled(bar, 8.0, pal.card);
    painter.rect_stroke(bar, 8.0, Stroke::new(1.0, pal.border), egui::StrokeKind::Inside);
    ui.scope_builder(UiBuilder::new().max_rect(bar.shrink2(vec2(4.0, 3.0))).layout(Layout::left_to_right(Align::Center)), |ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        if icons::button(ui, Icon::Minus, false, "Zoom out").clicked() {
            actions.push(Action::GraphZoom(1.0 / 1.4));
        }
        if icons::button(ui, Icon::Plus, false, "Zoom in").clicked() {
            actions.push(Action::GraphZoom(1.4));
        }
        if icons::button(ui, Icon::Fit, false, "Fit everything in view").clicked() {
            actions.push(Action::GraphFit);
        }
    });
}

/// How each note is drawn this frame.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    Normal,
    /// The pointer is on it (or it is dragged).
    Hot,
    /// Linked to the hot note, or matching the search.
    Lit,
    /// Something else is being looked at.
    Dim,
}

fn paint(ui: &egui::Ui, view: &mut GraphView, v: &View, rect: Rect, hot: Option<usize>, open: Option<&str>, pal: &Palette) {
    let n = view.graph.nodes.len();
    let painter = ui.painter_at(rect);
    let vis = ui.visuals();
    let text = vis.text_color();
    let strong = vis.strong_text_color();
    let bg = vis.panel_fill;
    let searching = !view.query.trim().is_empty() && !view.matches.is_empty();
    let current = searching.then(|| view.matches[view.current.min(view.matches.len() - 1)]);

    // What is being looked at: the hot note and its links, else the matches.
    view.lit.clear();
    view.lit.resize(n, false);
    if let Some(h) = hot {
        view.lit[h] = true;
        for &j in &view.graph.adj[h] {
            view.lit[j as usize] = true;
        }
    } else if searching {
        for &m in &view.matches {
            view.lit[m] = true;
        }
    }
    let focusing = hot.is_some() || searching;
    let look = |i: usize| -> Look {
        if Some(i) == hot {
            Look::Hot
        } else if !focusing {
            Look::Normal
        } else if view.lit[i] {
            Look::Lit
        } else {
            Look::Dim
        }
    };
    let mut screen = std::mem::take(&mut view.screen);
    screen.clear();
    screen.extend(view.layout.pos.iter().map(|p| v.screen(*p)));
    let near = rect.expand(30.0);

    // Lines first, the ones being looked at on top.
    let line = Stroke::new(1.0, text.gamma_multiply(if focusing { 0.08 } else { 0.22 }));
    let lit_line = Stroke::new(1.6, text.gamma_multiply(0.6));
    let mut lit_edges = std::mem::take(&mut view.lit_edges);
    lit_edges.clear();
    for &(a, b) in &view.graph.edges {
        let (pa, pb) = (screen[a as usize], screen[b as usize]);
        if !near.intersects(Rect::from_two_pos(pa, pb)) {
            continue;
        }
        let lit = match hot {
            Some(h) => a as usize == h || b as usize == h,
            None => searching && view.lit[a as usize] && view.lit[b as usize],
        };
        if lit {
            lit_edges.push((pa, pb));
        } else {
            painter.line_segment([pa, pb], line);
        }
    }
    for &(pa, pb) in &lit_edges {
        painter.line_segment([pa, pb], lit_line);
    }
    view.lit_edges = lit_edges;

    // Dots.
    let base = text.gamma_multiply(0.58);
    // One note is "here": the middle of Nearby, else the open note. The
    // open note and the one last opened from the graph get a ring.
    let open = open.and_then(|rel| view.graph.nodes.iter().position(|n| n.rel == rel));
    let focus = view.graph.focus.map(|f| f as usize).or(open);
    let visited = view.visited.as_deref().and_then(|rel| view.graph.nodes.iter().position(|n| n.rel == rel));
    let ringed = |i: usize| Some(i) != focus && (Some(i) == open || Some(i) == visited);
    for (i, (&s, node)) in screen.iter().zip(&view.graph.nodes).enumerate() {
        if !near.contains(s) {
            continue;
        }
        let r = radius(node.degree(), v.zoom);
        let here = Some(i) == focus;
        let look = look(i);
        let mut color = if here { pal.accent } else if look == Look::Hot { strong } else { base };
        if look == Look::Dim {
            color = color.gamma_multiply(0.25);
        }
        if node.note {
            painter.circle_filled(s, r, color);
        } else {
            // Other documents are rings.
            painter.circle(s, r - 0.7, bg, Stroke::new(1.5, color));
        }
        if look == Look::Hot {
            painter.circle_stroke(s, r + 3.0, Stroke::new(1.5, text.gamma_multiply(0.35)));
        }
        if searching && view.lit[i] && hot.is_none() {
            let w = if Some(i) == current { 2.5 } else { 1.5 };
            painter.circle_stroke(s, r + 3.5, Stroke::new(w, pal.accent));
        }
        if ringed(i) {
            painter.circle_stroke(s, r + 3.0, Stroke::new(1.2, pal.accent.gamma_multiply(0.7)));
        }
    }

    // Names: the ones that matter most first, then by how linked the note
    // is; a name that would cover another is left out.
    // The most linked notes keep their names further out, as landmarks.
    let most = view.graph.nodes.iter().map(|n| n.degree()).max().unwrap_or(1).max(1) as f32;
    let fade_of = |degree: u32| {
        let reach = 1.0 + 2.0 * (degree as f32 / most).powi(4);
        ((v.zoom * reach - LABEL_ZOOM * 0.85) / (LABEL_ZOOM * 0.3)).clamp(0.0, 1.0)
    };
    view.order.clear();
    for (i, (&s, node)) in screen.iter().zip(&view.graph.nodes).enumerate() {
        if !rect.contains(s) {
            continue;
        }
        let rank = match look(i) {
            Look::Hot => 0,
            _ if Some(i) == current => 0,
            _ if Some(i) == focus || ringed(i) => 1,
            Look::Lit => 2,
            Look::Normal if fade_of(node.degree()) > 0.0 => 3,
            _ => continue,
        };
        view.order.push((rank, u32::MAX - node.degree(), i));
    }
    view.order.sort_unstable();
    let cols = (rect.width() / LABEL_CELL).ceil().max(1.0) as usize;
    let rows = (rect.height() / LABEL_CELL).ceil().max(1.0) as usize;
    view.cells.resize_with(cols * rows, Vec::new);
    view.cells.truncate(cols * rows);
    view.cells.iter_mut().for_each(Vec::clear);
    view.placed.clear();
    view.drawn.clear();
    let font = FontId::proportional(LABEL_SIZE);
    let bold = theme::bold(LABEL_SIZE);
    let cell_of = |p: Pos2| -> (usize, usize) {
        let c = ((p.x - rect.left()) / LABEL_CELL).floor().clamp(0.0, cols as f32 - 1.0) as usize;
        let r = ((p.y - rect.top()) / LABEL_CELL).floor().clamp(0.0, rows as f32 - 1.0) as usize;
        (c, r)
    };
    for k in 0..view.order.len() {
        let (rank, _, i) = view.order[k];
        let node = &view.graph.nodes[i];
        let here = Some(i) == focus;
        let f = if here || rank == 0 { bold.clone() } else { font.clone() };
        let size = match view.label_size[i] {
            Some(size) if !here && rank != 0 => size,
            _ => {
                let size = painter.layout_no_wrap(view.labels[i].clone(), f.clone(), Color32::PLACEHOLDER).size();
                if !here && rank != 0 {
                    view.label_size[i] = Some(size);
                }
                size
            }
        };
        let s = screen[i];
        let r = radius(node.degree(), v.zoom);
        // Under the dot if there is room, else above it, else beside it.
        let below = s + vec2(0.0, r + 3.0 + size.y / 2.0);
        let spots = [
            below,
            s - vec2(0.0, r + 3.0 + size.y / 2.0),
            s + vec2(r + 6.0 + size.x / 2.0, 0.0),
            s - vec2(r + 6.0 + size.x / 2.0, 0.0),
        ];
        let free = |room: Rect| {
            let (c0, r0) = cell_of(room.min);
            let (c1, r1) = cell_of(room.max);
            (r0..=r1).all(|row| {
                (c0..=c1).all(|col| view.cells[row * cols + col].iter().all(|&j| !view.placed[j as usize].intersects(room)))
            })
        };
        let spot = spots.into_iter().find(|&c| free(Rect::from_center_size(c, size).expand2(vec2(3.0, 1.0))));
        // The note under the pointer and the current match always show.
        let Some(spot) = spot.or((rank == 0).then_some(below)) else {
            continue;
        };
        let label = Rect::from_center_size(spot, size);
        let room = label.expand2(vec2(3.0, 1.0));
        let (c0, r0) = cell_of(room.min);
        let (c1, r1) = cell_of(room.max);
        let id = view.placed.len() as u32;
        view.placed.push(room);
        for row in r0..=r1 {
            for col in c0..=c1 {
                view.cells[row * cols + col].push(id);
            }
        }
        let look = look(i);
        let mut color = match look {
            Look::Hot => strong,
            _ if here => strong,
            Look::Dim => text.gamma_multiply(0.4),
            _ => text,
        };
        let mut halo = bg.gamma_multiply(0.85);
        if rank == 3 {
            let fade = fade_of(node.degree());
            color = color.gamma_multiply(fade);
            halo = halo.gamma_multiply(fade);
        }
        painter.rect_filled(room, 4.0, halo);
        let galley = painter.layout_no_wrap(view.labels[i].clone(), f, color);
        painter.galley(label.min, galley, color);
        view.drawn.push((i, room));
    }
    view.screen = screen;
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

/// Zoom the view about its middle.
pub(super) fn zoom(st: &mut AppState, factor: f32) {
    let view = &mut st.notes_ui.graph;
    view.zoom = (view.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
    view.fit = false;
    view.goal = None;
}

/// Glide to show every note.
pub(super) fn fit(st: &mut AppState) {
    let view = &mut st.notes_ui.graph;
    view.fit = true;
}

/// Forget where notes were placed and arrange them afresh.
pub(super) fn relayout(st: &mut AppState) {
    let view = &mut st.notes_ui.graph;
    view.known.clear();
    view.graph.nodes.clear();
    view.layout = Placement::default();
    view.built = None;
    view.shape = 0;
    view.fit = true;
}

/// Open the note at `rel`, marked in the graph to come back to.
pub(super) fn open(st: &mut AppState, rel: String) {
    if open_note(st, &rel) {
        st.notes_ui.graph.visited = Some(rel);
    }
}

/// Show the notes around the note at `rel`.
pub(super) fn around(st: &mut AppState, rel: String) {
    let notebook = home_folder(&st.notes.entries, parent_rel(&rel)).to_owned();
    show_spot(st, Kind::Nearby, Some(rel), notebook);
}

/// The note or folder `old` is now at `new`.
pub(super) fn follow(nui: &mut NotesUi, old: &str, new: &str) {
    let view = &mut nui.graph;
    if let Some(r) = view.filter.focus.as_deref().and_then(|f| rewrite_rel(old, new, f)) {
        view.filter.focus = Some(r);
    }
    if let Some(r) = rewrite_rel(old, new, &view.filter.notebook) {
        view.filter.notebook = r;
    }
    if let Some(r) = view.visited.as_deref().and_then(|f| rewrite_rel(old, new, f)) {
        view.visited = Some(r);
    }
    if view.known.keys().any(|k| rewrite_rel(old, new, k).is_some()) {
        view.known = view.known.drain().map(|(k, p)| (rewrite_rel(old, new, &k).unwrap_or(k), p)).collect();
    }
    for node in &mut view.graph.nodes {
        if let Some(r) = rewrite_rel(old, new, &node.rel) {
            node.rel = r;
        }
    }
}
