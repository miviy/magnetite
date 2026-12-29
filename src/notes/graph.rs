//! The note graph: every note as a point and every link between two notes
//! as a line, laid out so that linked notes sit near each other.
//!
//! * [`Graph::build`] picks the notes to show (around one note, one notebook
//!   or all of them) from the documents and the links the link index found.
//!   Links are undirected here: a link either way joins two notes once.
//! * [`Layout`] places them with a small force simulation in the manner of
//!   d3-force: links pull like springs, notes push each other apart (summed
//!   with a Barnes–Hut quadtree, so thousands of notes stay cheap) and a weak
//!   pull keeps everything near the middle. It cools down and stops, so a
//!   settled graph costs nothing per frame.
//!
//! Nothing here touches the disk or egui state; the notes UI draws it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};

use eframe::egui::{vec2, Pos2, Rect, Vec2};

use super::store::{display_name as nfc, parent_rel};
use super::ui::is_within;

/// Which notes the graph shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    /// One note and the notes within a few links of it.
    #[default]
    Nearby,
    /// Every note in one notebook or folder.
    Notebook,
    /// Every note.
    All,
}

/// Most links away from the focus that "Nearby" reaches.
pub(crate) const MAX_DEPTH: u8 = 3;

/// What to show: the kind, the note and notebook it is about, and filters.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Filter {
    pub kind: Kind,
    /// The note "Nearby" centres on. Also marked in the other kinds.
    pub focus: Option<String>,
    /// 1 to [`MAX_DEPTH`]: how many links away "Nearby" reaches.
    pub depth: u8,
    /// The notebook or folder "Notebook" shows, with everything in it; ""
    /// holds the notes outside any notebook.
    pub notebook: String,
    /// Keep notes that link to nothing shown and nothing links to.
    pub unlinked: bool,
    /// Show documents other than Markdown notes (plain text, code, data).
    pub documents: bool,
}

impl Default for Filter {
    fn default() -> Self {
        Self { kind: Kind::Nearby, focus: None, depth: 1, notebook: String::new(), unlinked: true, documents: true }
    }
}

/// A document the graph may show.
#[derive(Clone, Debug)]
pub(crate) struct Doc<'a> {
    pub rel: &'a str,
    /// The name people know it by.
    pub label: std::borrow::Cow<'a, str>,
    /// A Markdown note (other documents can be linked to but hold no links).
    pub note: bool,
    /// It is in a notebook, not only in folders or at the top level.
    pub in_notebook: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Node {
    pub rel: String,
    /// The name people know it by: `Intro`, or `List.txt` for other documents.
    pub label: String,
    /// The folder it is in, as shown ("" at the top level).
    pub folder: String,
    pub note: bool,
    /// Notes this one links to, and notes that link to it (all notes, not
    /// only the ones shown).
    pub links_to: u32,
    pub linked_from: u32,
}

impl Node {
    /// Notes it is linked with either way, which sizes its dot.
    pub fn degree(&self) -> u32 {
        self.links_to + self.linked_from
    }
}

/// The notes to show and the links between them.
#[derive(Clone, Debug, Default)]
pub(crate) struct Graph {
    pub nodes: Vec<Node>,
    /// Undirected, each once, with `a < b`.
    pub edges: Vec<(u32, u32)>,
    /// Neighbours of each node, among the nodes shown.
    pub adj: Vec<Vec<u32>>,
    /// The filter's focus, when it is shown.
    pub focus: Option<u32>,
    /// Notes that exist but aren't shown because of the "unlinked" filter.
    pub hidden_unlinked: usize,
}

impl Graph {
    /// The graph of `docs` joined by `links` (from, to), narrowed by
    /// `filter`. Links to anything but one of `docs` are ignored.
    pub(crate) fn build<'a>(
        docs: impl IntoIterator<Item = Doc<'a>>,
        links: impl IntoIterator<Item = (&'a str, &'a str)>,
        filter: &Filter,
    ) -> Graph {
        let docs: Vec<Doc<'a>> = docs.into_iter().collect();
        let index: HashMap<&str, u32> = docs.iter().enumerate().map(|(i, d)| (d.rel, i as u32)).collect();
        // Every link once per direction, between two different documents.
        let mut directed: HashSet<(u32, u32)> = HashSet::new();
        for (from, to) in links {
            if let (Some(&a), Some(&b)) = (index.get(from), index.get(to)) {
                if a != b {
                    directed.insert((a, b));
                }
            }
        }
        let n = docs.len();
        let mut links_to = vec![0u32; n];
        let mut linked_from = vec![0u32; n];
        let mut undirected: HashSet<(u32, u32)> = HashSet::with_capacity(directed.len());
        for &(a, b) in &directed {
            links_to[a as usize] += 1;
            linked_from[b as usize] += 1;
            undirected.insert((a.min(b), a.max(b)));
        }
        let mut adj: Vec<Vec<u32>> = vec![Vec::new(); n];
        for &(a, b) in &undirected {
            adj[a as usize].push(b);
            adj[b as usize].push(a);
        }

        let focus = filter.focus.as_deref().and_then(|f| index.get(f).copied());
        // Documents left out are left out before anything else, so "Nearby"
        // doesn't reach notes only through them.
        let allowed: Vec<bool> = docs.iter().enumerate().map(|(i, d)| filter.documents || d.note || Some(i as u32) == focus).collect();
        let mut shown = vec![false; n];
        match filter.kind {
            Kind::Nearby => {
                if let Some(f) = focus {
                    let depth = filter.depth.clamp(1, MAX_DEPTH);
                    let mut queue = VecDeque::from([(f, 0u8)]);
                    shown[f as usize] = true;
                    while let Some((i, d)) = queue.pop_front() {
                        if d == depth {
                            continue;
                        }
                        for &j in &adj[i as usize] {
                            if !shown[j as usize] && allowed[j as usize] {
                                shown[j as usize] = true;
                                queue.push_back((j, d + 1));
                            }
                        }
                    }
                }
            }
            Kind::Notebook => {
                for (i, d) in docs.iter().enumerate() {
                    let here = if filter.notebook.is_empty() { !d.in_notebook } else { is_within(d.rel, &filter.notebook) };
                    shown[i] = allowed[i] && here;
                }
            }
            Kind::All => shown.copy_from_slice(&allowed),
        }
        let mut hidden_unlinked = 0;
        if !filter.unlinked {
            for i in 0..n {
                let alone = !adj[i].iter().any(|&j| shown[j as usize]);
                if shown[i] && alone && Some(i as u32) != focus {
                    shown[i] = false;
                    hidden_unlinked += 1;
                }
            }
        }

        let mut local = vec![u32::MAX; n];
        let mut nodes = Vec::new();
        for (i, d) in docs.iter().enumerate().filter(|(i, _)| shown[*i]) {
            local[i] = nodes.len() as u32;
            nodes.push(Node {
                rel: d.rel.to_owned(),
                label: nfc(&d.label).into_owned(),
                folder: nfc(parent_rel(d.rel)).into_owned(),
                note: d.note,
                links_to: links_to[i],
                linked_from: linked_from[i],
            });
        }
        let mut edges: Vec<(u32, u32)> = undirected
            .iter()
            .filter(|(a, b)| shown[*a as usize] && shown[*b as usize])
            .map(|&(a, b)| {
                let (a, b) = (local[a as usize], local[b as usize]);
                (a.min(b), a.max(b))
            })
            .collect();
        edges.sort_unstable();
        let mut local_adj: Vec<Vec<u32>> = vec![Vec::new(); nodes.len()];
        for &(a, b) in &edges {
            local_adj[a as usize].push(b);
            local_adj[b as usize].push(a);
        }
        let focus = focus.filter(|f| shown[*f as usize]).map(|f| local[f as usize]);
        Graph { nodes, edges, adj: local_adj, focus, hidden_unlinked }
    }

    /// The node showing the note at `rel`.
    #[cfg(test)]
    pub(crate) fn find(&self, rel: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.rel == rel)
    }

    /// Identifies which notes are shown and how they are linked, so a graph
    /// rebuilt with the same shape keeps its layout as it is.
    pub(crate) fn shape(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for n in &self.nodes {
            n.rel.hash(&mut h);
        }
        self.edges.hash(&mut h);
        h.finish()
    }
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

/// Rest length of a link.
const LINK_DISTANCE: f32 = 70.0;
/// How strongly notes push each other apart.
const CHARGE: f32 = 260.0;
/// The pull towards the middle, which keeps unlinked notes and separate
/// groups from drifting off.
const GRAVITY: f32 = 0.045;
/// Below this "temperature" the layout stops moving.
const ALPHA_MIN: f32 = 0.001;
/// Cooling per step: about 300 steps from 1 to `ALPHA_MIN`, as in d3.
const ALPHA_DECAY: f32 = 0.0228;
/// The temperature held while a note is dragged, so its links follow.
const ALPHA_DRAG: f32 = 0.25;
const VELOCITY_DECAY: f32 = 0.6;
/// Barnes–Hut accuracy (θ²): a cell this small for its distance counts as one.
const THETA2: f32 = 0.81;
/// Pushes are computed as if notes were at least this far apart (squared).
const MIN_DIST2: f32 = 36.0;
/// Quadtree cells stop splitting this deep (notes at almost the same spot).
const MAX_TREE_DEPTH: u8 = 24;
const NONE: u32 = u32::MAX;

/// A quadtree cell, for summing the pushes of far-away notes at once.
#[derive(Clone, Copy, Debug)]
struct Cell {
    center: Pos2,
    half: f32,
    mass: f32,
    /// Sum of the positions inside, for their centre of mass.
    sum: Vec2,
    kids: [u32; 4],
    /// A leaf's notes, chained through `Layout::next`.
    first: u32,
}

impl Cell {
    fn new(center: Pos2, half: f32) -> Self {
        Self { center, half, mass: 0.0, sum: Vec2::ZERO, kids: [NONE; 4], first: NONE }
    }

    fn is_leaf(&self) -> bool {
        self.kids == [NONE; 4]
    }

    fn quadrant(&self, p: Pos2) -> usize {
        usize::from(p.x >= self.center.x) | (usize::from(p.y >= self.center.y) << 1)
    }
}

/// Positions of the nodes of a [`Graph`] and the simulation that moves them.
#[derive(Clone, Debug, Default)]
pub(crate) struct Layout {
    pub pos: Vec<Pos2>,
    vel: Vec<Vec2>,
    edges: Vec<(u32, u32)>,
    /// Each link's pull, and how it is shared between its ends (d3's
    /// strength and bias: well-linked notes move less).
    pull: Vec<(f32, f32)>,
    alpha: f32,
    alpha_target: f32,
    /// The note being dragged and where the pointer holds it.
    held: Option<(usize, Pos2)>,
    /// The note kept in place (the focus of "Nearby"), and where: the
    /// middle, until it is dragged somewhere else.
    anchor: Option<(usize, Pos2)>,
    cells: Vec<Cell>,
    next: Vec<u32>,
    stack: Vec<u32>,
    seed: u32,
}

impl Layout {
    /// Start positions for `graph`: where its notes were last placed
    /// (`known`), else beside notes they link to, else on a spiral.
    pub(crate) fn new(graph: &Graph, known: &HashMap<String, Pos2>) -> Self {
        let n = graph.nodes.len();
        let mut pos: Vec<Option<Pos2>> = graph.nodes.iter().map(|node| known.get(&node.rel).copied()).collect();
        let placed: Vec<Pos2> = pos.iter().flatten().copied().collect();
        let middle = if placed.is_empty() {
            Pos2::ZERO
        } else {
            let sum = placed.iter().fold(Vec2::ZERO, |s, p| s + p.to_vec2());
            (sum / placed.len() as f32).to_pos2()
        };
        let mut seed = 0x9e37_79b9u32 ^ n as u32;
        // Neighbours of placed notes first, outward, so a new note lands
        // next to the notes it links to.
        let mut queue: VecDeque<usize> = (0..n).filter(|&i| pos[i].is_some()).collect();
        while let Some(i) = queue.pop_front() {
            for &j in &graph.adj[i] {
                let j = j as usize;
                if pos[j].is_none() {
                    let base = pos[i].unwrap_or(middle);
                    let angle = unit(&mut seed) * std::f32::consts::TAU;
                    pos[j] = Some(base + vec2(angle.cos(), angle.sin()) * LINK_DISTANCE * 0.6);
                    queue.push_back(j);
                }
            }
        }
        // The rest on a phyllotaxis spiral around the middle.
        let golden = std::f32::consts::PI * (3.0 - 5f32.sqrt());
        let mut k = 0usize;
        let pos: Vec<Pos2> = pos
            .into_iter()
            .map(|p| {
                p.unwrap_or_else(|| {
                    let r = 14.0 * (0.5 + k as f32).sqrt();
                    let a = k as f32 * golden;
                    k += 1;
                    middle + vec2(a.cos(), a.sin()) * r
                })
            })
            .collect();

        // A layout coming from another view keeps its shape, moved so the
        // focus is in the middle where it will be held.
        let mut pos = pos;
        if let Some(f) = graph.focus {
            let shift = pos[f as usize].to_vec2();
            pos.iter_mut().for_each(|p| *p -= shift);
        }
        let degree: Vec<f32> = graph.adj.iter().map(|a| a.len().max(1) as f32).collect();
        let pull = graph
            .edges
            .iter()
            .map(|&(a, b)| {
                let (da, db) = (degree[a as usize], degree[b as usize]);
                (1.0 / da.min(db), da / (da + db))
            })
            .collect();
        let anchor = graph.focus.map(|f| (f as usize, Pos2::ZERO));
        Self {
            vel: vec![Vec2::ZERO; n],
            pos,
            edges: graph.edges.clone(),
            pull,
            alpha: 1.0,
            alpha_target: 0.0,
            held: None,
            anchor,
            cells: Vec::new(),
            next: vec![NONE; n],
            stack: Vec::new(),
            seed,
        }
    }

    /// Set the temperature: 1 rearranges everything, a little settles
    /// small changes, 0 stops.
    pub(crate) fn heat(&mut self, alpha: f32) {
        self.alpha = alpha.clamp(0.0, 1.0);
    }

    /// The temperature: 1 when everything is being rearranged, falling
    /// to 0 as the layout comes to rest.
    pub(crate) fn alpha(&self) -> f32 {
        self.alpha
    }

    /// Still moving (or a note is held).
    pub(crate) fn running(&self) -> bool {
        self.held.is_some() || self.alpha >= ALPHA_MIN
    }

    /// Hold note `i` at `at` while it is dragged; its links follow.
    pub(crate) fn hold(&mut self, i: usize, at: Pos2) {
        if i < self.pos.len() {
            self.held = Some((i, at));
            self.alpha_target = ALPHA_DRAG;
            self.alpha = self.alpha.max(ALPHA_DRAG);
        }
    }

    /// Let the held note go; the layout settles around where it was left.
    pub(crate) fn release(&mut self) {
        if let Some((i, at)) = self.held.take() {
            self.pos[i] = at;
            self.vel[i] = Vec2::ZERO;
            // The focus stays where it was put rather than jump back.
            if let Some(anchor) = self.anchor.as_mut().filter(|(a, _)| *a == i) {
                anchor.1 = at;
            }
        }
        self.alpha_target = 0.0;
    }

    /// The smallest rectangle holding every note.
    pub(crate) fn bounds(&self) -> Rect {
        let mut r = Rect::NOTHING;
        for p in &self.pos {
            r.extend_with(*p);
        }
        r
    }

    /// Run `steps` steps of the simulation (fewer once it has cooled).
    #[cfg(test)]
    pub(crate) fn run(&mut self, steps: usize) {
        for _ in 0..steps {
            if !self.running() {
                break;
            }
            self.tick();
        }
    }

    /// One step of the simulation.
    pub(crate) fn tick(&mut self) {
        self.alpha += (self.alpha_target - self.alpha) * ALPHA_DECAY;
        let alpha = self.alpha;
        if self.pos.is_empty() {
            return;
        }
        // Links pull their ends towards the rest length.
        for (k, &(a, b)) in self.edges.iter().enumerate() {
            let (a, b) = (a as usize, b as usize);
            let (strength, bias) = self.pull[k];
            let mut d = (self.pos[b] + self.vel[b]) - (self.pos[a] + self.vel[a]);
            if d.length_sq() < 1e-6 {
                d = jiggle(&mut self.seed);
            }
            let len = d.length();
            let f = d * ((len - LINK_DISTANCE) / len * alpha * strength);
            self.vel[b] -= f * bias;
            self.vel[a] += f * (1.0 - bias);
        }
        self.push_apart(alpha);
        // A weak pull towards the middle.
        for (v, p) in self.vel.iter_mut().zip(&self.pos) {
            *v -= p.to_vec2() * (GRAVITY * alpha);
        }
        for (p, v) in self.pos.iter_mut().zip(&mut self.vel) {
            *v *= VELOCITY_DECAY;
            *p += *v;
        }
        // The focus stays put while another note is dragged, so the rest
        // doesn't drift after it (and jump back when it is let go).
        for (i, at) in self.anchor.into_iter().chain(self.held) {
            self.pos[i] = at;
            self.vel[i] = Vec2::ZERO;
        }
    }

    /// Every note pushes every other away, with the force falling off with
    /// distance. Far groups of notes act as one (Barnes–Hut).
    fn push_apart(&mut self, alpha: f32) {
        self.build_tree();
        let k = CHARGE * alpha;
        for i in 0..self.pos.len() {
            let p = self.pos[i];
            let mut force = Vec2::ZERO;
            self.stack.clear();
            self.stack.push(0);
            while let Some(c) = self.stack.pop() {
                let cell = self.cells[c as usize];
                if cell.mass == 0.0 {
                    continue;
                }
                let com = (cell.sum / cell.mass).to_pos2();
                let d = com - p;
                let l2 = d.length_sq();
                let width = cell.half * 2.0;
                if !cell.is_leaf() {
                    if width * width < THETA2 * l2 {
                        force -= d * (k * cell.mass / l2.max(MIN_DIST2));
                    } else {
                        self.stack.extend(cell.kids.iter().copied().filter(|&kid| kid != NONE));
                    }
                    continue;
                }
                let mut q = cell.first;
                while q != NONE {
                    if q as usize != i {
                        let mut d = self.pos[q as usize] - p;
                        if d.length_sq() < 1e-6 {
                            d = jiggle(&mut self.seed);
                        }
                        force -= d * (k / d.length_sq().max(MIN_DIST2));
                    }
                    q = self.next[q as usize];
                }
            }
            self.vel[i] += force;
        }
    }

    fn build_tree(&mut self) {
        self.cells.clear();
        let b = self.bounds();
        let half = (b.width().max(b.height()) * 0.5 + 1.0).max(1.0);
        self.cells.push(Cell::new(b.center(), half));
        self.next.iter_mut().for_each(|n| *n = NONE);
        for i in 0..self.pos.len() {
            let p = self.pos[i];
            if !p.x.is_finite() || !p.y.is_finite() {
                continue;
            }
            let mut c = 0usize;
            let mut depth = 0u8;
            loop {
                self.cells[c].mass += 1.0;
                self.cells[c].sum += p.to_vec2();
                if !self.cells[c].is_leaf() {
                    c = self.child(c, p);
                    depth += 1;
                    continue;
                }
                let first = self.cells[c].first;
                let same = first != NONE && (self.pos[first as usize] - p).length_sq() < 1e-6;
                if first == NONE || same || depth >= MAX_TREE_DEPTH {
                    self.next[i] = first;
                    self.cells[c].first = i as u32;
                    break;
                }
                // Split the leaf: its notes move one level down.
                self.cells[c].first = NONE;
                let mut q = first;
                while q != NONE {
                    let after = self.next[q as usize];
                    let qp = self.pos[q as usize];
                    let kid = self.child(c, qp);
                    self.cells[kid].mass += 1.0;
                    self.cells[kid].sum += qp.to_vec2();
                    self.next[q as usize] = self.cells[kid].first;
                    self.cells[kid].first = q;
                    q = after;
                }
                c = self.child(c, p);
                depth += 1;
            }
        }
    }

    /// The child of cell `c` that holds `p`, made if needed.
    fn child(&mut self, c: usize, p: Pos2) -> usize {
        let q = self.cells[c].quadrant(p);
        let kid = self.cells[c].kids[q];
        if kid != NONE {
            return kid as usize;
        }
        let parent = self.cells[c];
        let h = parent.half * 0.5;
        let center = parent.center + vec2(if q & 1 == 1 { h } else { -h }, if q & 2 == 2 { h } else { -h });
        self.cells.push(Cell::new(center, h));
        let id = self.cells.len() - 1;
        self.cells[c].kids[q] = id as u32;
        id
    }
}

/// A number in [0, 1) from a small deterministic generator.
fn unit(seed: &mut u32) -> f32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    (*seed >> 8) as f32 / (1u32 << 24) as f32
}

/// A tiny push in some direction, to part notes at the same spot.
fn jiggle(seed: &mut u32) -> Vec2 {
    vec2(unit(seed) - 0.5, unit(seed) - 0.5) * 1e-3
}

#[cfg(test)]
mod tests {
    use super::super::format;
    use super::*;

    fn docs<'a>(rels: &[&'a str]) -> Vec<Doc<'a>> {
        rels.iter().map(|rel| Doc { rel, label: format::label(rel).into(), note: rel.ends_with(".md"), in_notebook: rel.contains('/') }).collect()
    }

    fn rels(g: &Graph) -> Vec<&str> {
        g.nodes.iter().map(|n| n.rel.as_str()).collect()
    }

    /// A small class notebook: a syllabus linking each week, weeks linking
    /// forward, and one note in another notebook.
    fn class() -> (Vec<Doc<'static>>, Vec<(&'static str, &'static str)>) {
        let d = docs(&[
            "CS 101/Syllabus.md",
            "CS 101/Week 1.md",
            "CS 101/Week 2.md",
            "CS 101/Week 3.md",
            "CS 101/Lab data.csv",
            "CS 101/Office hours.md",
            "Math/Logic.md",
            "Inbox.md",
        ]);
        let l = vec![
            ("CS 101/Syllabus.md", "CS 101/Week 1.md"),
            ("CS 101/Syllabus.md", "CS 101/Week 2.md"),
            ("CS 101/Syllabus.md", "CS 101/Week 3.md"),
            ("CS 101/Week 1.md", "CS 101/Week 2.md"),
            ("CS 101/Week 2.md", "CS 101/Week 1.md"),
            ("CS 101/Week 2.md", "CS 101/Week 3.md"),
            ("CS 101/Week 3.md", "CS 101/Lab data.csv"),
            ("CS 101/Week 3.md", "Math/Logic.md"),
            ("CS 101/Week 3.md", "CS 101/Week 3.md"),
            ("CS 101/Week 3.md", "Gone.md"),
        ];
        (d, l)
    }

    #[test]
    fn nearby_shows_the_note_and_the_notes_within_its_depth() {
        let (d, l) = class();
        let mut f = Filter { focus: Some("CS 101/Week 1.md".into()), ..Filter::default() };
        let g = Graph::build(d.iter().cloned(), l.iter().copied(), &f);
        assert_eq!(rels(&g), ["CS 101/Syllabus.md", "CS 101/Week 1.md", "CS 101/Week 2.md"]);
        assert_eq!(g.focus, Some(1));
        // A link both ways, a link to itself and a link to nothing add no lines.
        assert_eq!(g.edges, [(0, 1), (0, 2), (1, 2)]);

        f.depth = 2;
        let g = Graph::build(d.iter().cloned(), l.iter().copied(), &f);
        assert_eq!(rels(&g).len(), 4, "Week 3 is two links away");
        f.depth = 3;
        let g = Graph::build(d.iter().cloned(), l.iter().copied(), &f);
        assert!(rels(&g).contains(&"Math/Logic.md") && rels(&g).contains(&"CS 101/Lab data.csv"));
        assert!(!rels(&g).contains(&"Inbox.md"), "an unlinked note is never nearby");

        let alone = Filter { focus: Some("Inbox.md".into()), ..Filter::default() };
        let g = Graph::build(d.iter().cloned(), l.iter().copied(), &alone);
        assert_eq!(rels(&g), ["Inbox.md"]);
        assert!(g.edges.is_empty());
        let missing = Filter { focus: Some("Nope.md".into()), ..Filter::default() };
        assert!(Graph::build(d.iter().cloned(), l.iter().copied(), &missing).nodes.is_empty());
    }

    #[test]
    fn a_notebook_shows_its_own_notes_and_links_count_every_note() {
        let (d, l) = class();
        let f = Filter { kind: Kind::Notebook, notebook: "CS 101".into(), ..Filter::default() };
        let g = Graph::build(d.iter().cloned(), l.iter().copied(), &f);
        assert_eq!(g.nodes.len(), 6);
        let week3 = &g.nodes[g.find("CS 101/Week 3.md").unwrap()];
        // Links into another notebook still count towards its size.
        assert_eq!((week3.links_to, week3.linked_from), (2, 2));
        assert_eq!(week3.label, "Week 3");
        assert_eq!(week3.folder, "CS 101");
        let data = &g.nodes[g.find("CS 101/Lab data.csv").unwrap()];
        assert_eq!(data.label, "Lab data.csv");
        assert!(!data.note);

        let top = Filter { kind: Kind::Notebook, notebook: String::new(), ..Filter::default() };
        assert_eq!(rels(&Graph::build(d.iter().cloned(), l.iter().copied(), &top)), ["Inbox.md"]);
        // A folder shows the notebooks in it, and a loose note in it is outside notebooks.
        let d = docs(&["Folder/CS/Lab.md", "Folder/CS/Unit/Sets.md", "Inbox.md"]);
        let d: Vec<Doc> = d.into_iter().chain([Doc { rel: "Folder/Plan.md", label: "Plan".into(), note: true, in_notebook: false }]).map(|x| Doc { in_notebook: x.rel.contains("/CS/"), ..x }).collect();
        let of = |nb: &str| Graph::build(d.iter().cloned(), [], &Filter { notebook: nb.into(), ..top.clone() }).nodes.len();
        assert_eq!((of("Folder"), of("Folder/CS"), of("Folder/CS/Unit"), of("")), (3, 2, 1, 2));
    }

    #[test]
    fn unlinked_notes_can_be_left_out_but_the_focus_stays() {
        let (d, l) = class();
        let mut f = Filter { kind: Kind::All, unlinked: false, focus: Some("Inbox.md".into()), ..Filter::default() };
        let g = Graph::build(d.iter().cloned(), l.iter().copied(), &f);
        assert!(rels(&g).contains(&"Inbox.md"), "the focus is kept");
        assert!(!rels(&g).contains(&"CS 101/Office hours.md"));
        assert_eq!(g.hidden_unlinked, 1);
        f.focus = None;
        let g = Graph::build(d.iter().cloned(), l.iter().copied(), &f);
        assert_eq!(g.hidden_unlinked, 2);
        assert_eq!(g.nodes.len(), 6);
        // Other documents can be left out; "Nearby" doesn't pass through them.
        let notes_only = Filter { kind: Kind::All, documents: false, ..Filter::default() };
        assert!(!rels(&Graph::build(d.iter().cloned(), l.iter().copied(), &notes_only)).contains(&"CS 101/Lab data.csv"));
        let from_data = Filter { focus: Some("CS 101/Lab data.csv".into()), documents: false, ..Filter::default() };
        assert_eq!(rels(&Graph::build(d.iter().cloned(), l.iter().copied(), &from_data)).len(), 2, "but the focus stays");
        // Linked only to notes outside the notebook counts as unlinked there.
        let nb = Filter { kind: Kind::Notebook, notebook: "Math".into(), unlinked: false, ..Filter::default() };
        assert!(Graph::build(d.iter().cloned(), l.iter().copied(), &nb).nodes.is_empty());
    }

    fn settle(g: &Graph) -> Layout {
        let mut layout = Layout::new(g, &HashMap::new());
        layout.run(1000);
        assert!(!layout.running(), "the layout comes to rest");
        layout
    }

    #[test]
    fn linked_notes_settle_closer_than_unlinked_ones() {
        let (d, l) = class();
        let f = Filter { kind: Kind::All, ..Filter::default() };
        let g = Graph::build(d.iter().cloned(), l.iter().copied(), &f);
        let layout = settle(&g);
        assert!(layout.pos.iter().all(|p| p.x.is_finite() && p.y.is_finite()));
        let dist = |a: usize, b: usize| (layout.pos[a] - layout.pos[b]).length();
        let linked: f32 = g.edges.iter().map(|&(a, b)| dist(a as usize, b as usize)).sum::<f32>() / g.edges.len() as f32;
        let mut far = Vec::new();
        for a in 0..g.nodes.len() {
            for b in a + 1..g.nodes.len() {
                if !g.edges.contains(&(a as u32, b as u32)) {
                    far.push(dist(a, b));
                }
            }
        }
        let unlinked = far.iter().sum::<f32>() / far.len() as f32;
        assert!(linked < unlinked, "linked {linked} vs unlinked {unlinked}");
        // No two notes end up on top of each other.
        for a in 0..g.nodes.len() {
            for b in a + 1..g.nodes.len() {
                assert!(dist(a, b) > 12.0, "{} and {} overlap", g.nodes[a].rel, g.nodes[b].rel);
            }
        }
        // The same notes always settle the same way.
        assert_eq!(settle(&g).pos, layout.pos);
    }

    #[test]
    fn known_places_are_kept_and_new_notes_start_beside_their_links() {
        let (d, l) = class();
        let f = Filter { kind: Kind::All, ..Filter::default() };
        let g = Graph::build(d.iter().cloned(), l.iter().copied(), &f);
        let layout = settle(&g);
        let mut known: HashMap<String, Pos2> = g.nodes.iter().map(|n| n.rel.clone()).zip(layout.pos.iter().cloned()).collect();
        let again = Layout::new(&g, &known);
        assert_eq!(again.pos, layout.pos);

        let week1 = known.remove("CS 101/Week 1.md").unwrap();
        let placed = Layout::new(&g, &known);
        let i = g.find("CS 101/Week 1.md").unwrap();
        let syllabus = layout.pos[g.find("CS 101/Syllabus.md").unwrap()];
        let week2 = layout.pos[g.find("CS 101/Week 2.md").unwrap()];
        let near = (placed.pos[i] - syllabus).length().min((placed.pos[i] - week2).length());
        assert!(near <= LINK_DISTANCE, "starts next to a note it links to, not at {week1:?}");
    }

    #[test]
    fn the_focus_stays_in_the_middle_and_a_held_note_stays_put() {
        let (d, l) = class();
        let f = Filter { focus: Some("CS 101/Week 2.md".into()), depth: 3, ..Filter::default() };
        let g = Graph::build(d.iter().cloned(), l.iter().copied(), &f);
        let mut layout = settle(&g);
        let focus = layout.pos[g.focus.unwrap() as usize];
        assert_eq!(focus, Pos2::ZERO);

        let focus = g.focus.unwrap() as usize;
        let other = (focus + 1) % g.nodes.len();
        let at = Pos2::new(400.0, -300.0);
        layout.hold(other, at);
        layout.run(50);
        assert!(layout.running(), "keeps moving while held");
        assert_eq!(layout.pos[other], at);
        assert_eq!(layout.pos[focus], Pos2::ZERO, "the focus doesn't follow");
        layout.release();
        layout.run(1000);
        assert!(!layout.running());
        assert_eq!(layout.pos[focus], Pos2::ZERO);

        // The focus itself stays where it is dropped.
        let there = Pos2::new(-120.0, 80.0);
        layout.hold(focus, there);
        layout.run(20);
        layout.release();
        layout.run(1000);
        assert_eq!(layout.pos[focus], there);
    }

    #[test]
    fn many_notes_and_notes_at_one_spot_settle_without_trouble() {
        // Notes all starting at the same point must part, not loop forever.
        let names: Vec<String> = (0..60).map(|i| format!("N/{i}.md")).collect();
        let d: Vec<Doc> = names.iter().map(|r| Doc { rel: r, label: format::label(r).into(), note: true, in_notebook: r.contains('/') }).collect();
        let l: Vec<(&str, &str)> = (1..60).map(|i| (names[i].as_str(), names[(i * 7) % i].as_str())).collect();
        let g = Graph::build(d.iter().cloned(), l.iter().copied(), &Filter { kind: Kind::All, ..Filter::default() });
        let known: HashMap<String, Pos2> = names.iter().map(|n| (n.clone(), Pos2::new(5.0, 5.0))).collect();
        let mut layout = Layout::new(&g, &known);
        layout.run(1000);
        assert!(layout.pos.iter().all(|p| p.x.is_finite() && p.y.is_finite()));
        assert!(layout.bounds().width() > 100.0, "the notes spread out: {:?}", layout.bounds());

        // A larger notebook: a few thousand notes in clusters.
        let names: Vec<String> = (0..2000).map(|i| format!("Big/{i}.md")).collect();
        let d: Vec<Doc> = names.iter().map(|r| Doc { rel: r, label: format::label(r).into(), note: true, in_notebook: r.contains('/') }).collect();
        let l: Vec<(&str, &str)> = (1..2000).map(|i| (names[i].as_str(), names[i - 1 - (i % 9).min(i - 1)].as_str())).collect();
        let g = Graph::build(d.iter().cloned(), l.iter().copied(), &Filter { kind: Kind::All, ..Filter::default() });
        let mut layout = Layout::new(&g, &HashMap::new());
        let start = std::time::Instant::now();
        layout.run(20);
        assert!(layout.pos.iter().all(|p| p.x.is_finite() && p.y.is_finite()));
        // Generous for slow, unoptimized test builds: the point is that a step
        // isn't quadratic in the number of notes.
        assert!(start.elapsed() < std::time::Duration::from_secs(4), "20 steps took {:?}", start.elapsed());
    }
}
