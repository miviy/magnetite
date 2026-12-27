//! Places the parts of an equation, by the rules TeX has for it and the sizes
//! the math font gives ([`super::metrics`]). Everything is in sizes of the
//! equation's letters, with heights counted up from the line they stand on.
use super::metrics::{self as m, Growth, GLYPHS, TALLER, WIDER};
use super::parse::{blank, Align, Mark, Node, Size, Strike, Table};
use super::{Class, Equation, Error, Part, Shape};

/// Larger equations than this aren't drawn (in sizes of their letters).
const MAX_SIDE: f32 = 400.0;
/// Most parts drawn.
const MAX_PARTS: usize = 20_000;
/// The thinnest lines, for the parts drawn small.
const RULE: f32 = m::FRACTION_RULE_THICKNESS;

/// What a character is drawn with.
#[derive(Clone, Copy, Default)]
struct Glyph {
    advance: f32,
    left: f32,
    right: f32,
    height: f32,
    depth: f32,
    italic: f32,
    attach: f32,
}

fn glyph(c: char) -> Option<Glyph> {
    let g = &GLYPHS[GLYPHS.binary_search_by_key(&c, |g| g.0).ok()?];
    let k = |n: i16| f32::from(n) / 1000.0;
    Some(Glyph { advance: k(g.1), left: k(g.2), right: k(g.3), height: k(g.4), depth: k(g.5), italic: k(g.6), attach: k(g.7) })
}

/// Whether the math font has `c`.
pub(super) fn has(c: char) -> bool {
    GLYPHS.binary_search_by_key(&c, |g| g.0).is_ok()
}

/// How wide the math font has `c`.
pub(super) fn advance(c: char) -> f32 {
    glyph(c).map_or(0.0, |g| g.advance)
}

fn growth(table: &'static [Growth], c: char) -> Option<&'static Growth> {
    table.binary_search_by_key(&c, |g| g.0).ok().map(|i| &table[i])
}

/// A placed part of the equation: its size, and what is drawn from its left
/// end on the line.
#[derive(Default)]
struct Bx {
    w: f32,
    h: f32,
    d: f32,
    parts: Vec<Part>,
    /// How far a superscript moves right of the end.
    italic: f32,
    /// Where an accent goes, for a single character.
    attach: Option<f32>,
    /// One ordinary character: scripts go at their usual heights.
    single: bool,
}

impl Bx {
    fn space(w: f32) -> Self {
        Bx { w, ..Self::default() }
    }

    /// Draw `other` here, `x` to the right and `y` up.
    fn put(&mut self, other: Bx, x: f32, y: f32) {
        self.h = self.h.max(other.h + y);
        self.d = self.d.max(other.d - y);
        if self.parts.is_empty() && x == 0.0 && y == 0.0 {
            self.parts = other.parts;
            return;
        }
        self.parts.extend(other.parts.into_iter().map(|p| Part { x: p.x + x, y: p.y + y, ..p }));
    }

    /// Put `other` after what is here.
    fn push(&mut self, other: Bx) {
        let (x, w) = (self.w, other.w);
        self.put(other, x, 0.0);
        self.w = x + w;
    }

    /// Move everything up.
    fn raised(mut self, by: f32) -> Self {
        self.parts.iter_mut().for_each(|p| p.y += by);
        self.h += by;
        self.d -= by;
        self
    }

    fn rule(&mut self, x: f32, bottom: f32, w: f32, h: f32) {
        self.parts.push(Part { x, y: bottom, shape: Shape::Rule { w, h }, color: None });
        self.h = self.h.max(bottom + h);
        self.d = self.d.max(-bottom);
    }
}

/// TeX's styles: 0 display, 1 text, 2 script, 3 script of a script.
#[derive(Clone, Copy)]
struct Style {
    level: u8,
    /// Superscripts are lower, as under a fraction's line.
    cramped: bool,
}

impl Style {
    fn em(self) -> f32 {
        [1.0, 1.0, 0.72, 0.58][usize::from(self.level.min(3))]
    }

    fn display(self) -> bool {
        self.level == 0
    }

    fn cramp(self) -> Self {
        Style { cramped: true, ..self }
    }

    fn sup(self) -> Self {
        Style { level: if self.level < 2 { 2 } else { 3 }, ..self }
    }

    fn sub(self) -> Self {
        self.sup().cramp()
    }

    fn over(self) -> Self {
        Style { level: (self.level + 1).min(3), ..self }
    }

    fn of(size: Size, cramped: bool) -> Self {
        let level = match size {
            Size::Display => 0,
            Size::Text => 1,
            Size::Script => 2,
            Size::ScriptScript => 3,
        };
        Style { level, cramped }
    }
}

/// Space between neighbours, in eighteenths: rows and columns are Ord, Op,
/// Bin, Rel, Open, Close, Punct and Inner. A negative one isn't there in
/// scripts.
const BETWEEN: [[i8; 8]; 8] = [
    [0, 3, -4, -5, 0, 0, 0, -3],
    [3, 3, 0, -5, 0, 0, 0, -3],
    [-4, -4, 0, 0, -4, 0, 0, -4],
    [-5, -5, 0, 0, -5, 0, 0, -5],
    [0, 0, 0, 0, 0, 0, 0, 0],
    [0, 3, -4, -5, 0, 0, 0, -3],
    [-3, -3, 0, -3, -3, -3, -3, -3],
    [-3, 3, -4, -5, -3, 0, -3, -3],
];

fn between(a: Class, b: Class, style: Style) -> f32 {
    let n = BETWEEN[a as usize][b as usize];
    let n = if n < 0 && style.level >= 2 { 0 } else { n.abs() };
    f32::from(n) / 18.0 * style.em()
}

pub(super) struct Maker<'a> {
    /// The width of a character the math font lacks, from the note's font.
    pub width: &'a mut dyn FnMut(char) -> f32,
    pub parts: usize,
}

type Made<T> = Result<T, Error>;

/// Place an equation's nodes.
pub(super) fn equation(nodes: &[Node], display: bool, width: &mut dyn FnMut(char) -> f32) -> Made<Equation> {
    let mut maker = Maker { width, parts: 0 };
    let b = maker.list(nodes, Style { level: u8::from(!display), cramped: false }, false)?;
    if b.w > MAX_SIDE || b.h + b.d > MAX_SIDE {
        return Err(too_large());
    }
    Ok(Equation { width: b.w.max(0.0), height: b.h.max(0.0), depth: b.d.max(0.0), parts: b.parts })
}

fn too_large() -> Error {
    Error { message: "This equation is too large".into(), at: 0 }
}

impl Maker<'_> {
    fn count(&mut self, n: usize) -> Made<()> {
        self.parts += n;
        if self.parts > MAX_PARTS { Err(too_large()) } else { Ok(()) }
    }

    fn character(&mut self, c: char, size: f32) -> Made<Bx> {
        self.count(1)?;
        let g = glyph(c).unwrap_or_else(|| {
            let advance = (self.width)(c);
            Glyph { advance, right: advance, height: 0.75, depth: 0.2, attach: advance / 2.0, ..Glyph::default() }
        });
        let parts = if c.is_whitespace() { Vec::new() } else { vec![Part { x: 0.0, y: 0.0, shape: Shape::Char(c, size), color: None }] };
        Ok(Bx {
            w: g.advance * size,
            h: g.height * size,
            d: g.depth * size,
            parts,
            italic: g.italic * size,
            attach: Some(g.attach * size),
            single: true,
        })
    }

    fn words(&mut self, s: &str, size: f32) -> Made<Bx> {
        let mut out = Bx::default();
        for c in s.chars() {
            let c = self.character(c, size)?;
            out.push(c);
        }
        Ok(out)
    }

    /// Nodes side by side. `after` spaces the first as if something stood
    /// before it: the right half of a line lined up at its `=`.
    fn list(&mut self, nodes: &[Node], style: Style, after: bool) -> Made<Bx> {
        self.list_in(nodes, style, after, None)
    }

    /// [`Self::list`]; `fence` is the height and depth that a `\middle` takes.
    fn list_in(&mut self, nodes: &[Node], mut style: Style, after: bool, fence: Option<f32>) -> Made<Bx> {
        // Where a caret can stand takes no part in how the rest is placed.
        let stops = nodes.iter().any(|n| matches!(n, Node::Stop(_)));
        if stops && blank(nodes) {
            return Ok(self.empty(nodes, style));
        }
        let shown: Vec<&Node> = nodes.iter().filter(|n| !matches!(n, Node::Stop(_))).collect();
        let mut places = nodes.iter().filter(|_| stops).peekable();
        let mut at: Vec<(usize, f32)> = Vec::new();
        let mut stand = |x: f32| {
            while let Some(Node::Stop(byte)) = places.peek() {
                at.push((*byte, x));
                places.next();
            }
            places.next();
        };
        let nodes = shown;
        let em = style.em();
        let mut classes: Vec<Option<Class>> = nodes.iter().map(|n| class(n)).collect();
        // A sign with nothing to join is no operator: -x, (-1), a = -b.
        let mut last: Option<usize> = None;
        for i in 0..classes.len() {
            let Some(class) = classes[i] else { continue };
            let before = last.map_or(after.then_some(Class::Ord), |l| classes[l]);
            match class {
                Class::Bin if matches!(before, None | Some(Class::Op | Class::Bin | Class::Rel | Class::Open | Class::Punct)) => classes[i] = Some(Class::Ord),
                Class::Rel | Class::Close | Class::Punct if before == Some(Class::Bin) => {
                    if let Some(l) = last {
                        classes[l] = Some(Class::Ord);
                    }
                }
                _ => {}
            }
            last = Some(i);
        }
        if let Some(l) = last.filter(|&l| classes[l] == Some(Class::Bin)) {
            classes[l] = Some(Class::Ord);
        }
        let mut out = Bx::default();
        let mut before = after.then_some(Class::Ord);
        let mut color = None;
        for (i, &node) in nodes.iter().enumerate() {
            // A colour or size shows nothing: a caret there is one before what follows.
            match node {
                Node::Size(size) => {
                    style = Style::of(*size, style.cramped);
                    stand(out.w);
                    continue;
                }
                Node::Color(rgb) => {
                    color = Some(*rgb);
                    stand(out.w);
                    continue;
                }
                _ => {}
            }
            let mut b = match (node, fence) {
                (Node::Middle(Some(c)), Some(need)) => self.fence(*c, need, style)?,
                (Node::Middle(_), _) => Bx::default(),
                _ => self.node(node, style)?,
            };
            if let Some(class) = classes[i] {
                if let Some(before) = before {
                    out.w += between(before, class, style);
                }
                before = Some(class);
            }
            stand(out.w);
            // An italic letter leans over what comes next, unless that leans too.
            let leans = |n: &Node| matches!(n, Node::Symbol(c, _) if ('\u{1d434}'..='\u{1d755}').contains(c) || *c == 'ℎ');
            if b.single && b.italic > 0.0 && !nodes.get(i + 1).is_some_and(|n| leans(n)) {
                b.w += b.italic;
                b.italic = 0.0;
            }
            if let Some(rgb) = color {
                b.parts.iter_mut().for_each(|p| p.color = p.color.or(Some(rgb)));
            }
            let (italic, attach, single) = (b.italic, b.attach, b.single);
            out.push(b);
            if nodes.len() == 1 {
                (out.italic, out.attach, out.single) = (italic, attach, single);
            }
        }
        stand(out.w);
        let (h, d) = (out.h, out.d);
        out.parts.extend(at.into_iter().map(|(at, x)| Part { x, y: 0.0, shape: Shape::Stop { at, em, h, d, empty: false }, color: None }));
        Ok(out)
    }

    /// The box that shows where something can be written.
    fn empty(&mut self, stops: &[Node], style: Style) -> Bx {
        let em = style.em();
        let mut out = Bx { w: 0.62 * em, h: 0.68 * em, d: 0.08 * em, ..Bx::default() };
        if let Some(Node::Stop(at)) = stops.first() {
            out.parts.push(Part { x: 0.0, y: 0.0, shape: Shape::Stop { at: *at, em, h: out.h, d: out.d, empty: true }, color: None });
        }
        out
    }

    fn node(&mut self, node: &Node, style: Style) -> Made<Bx> {
        let em = style.em();
        Ok(match node {
            Node::Symbol(c, Class::Op) => self.operator(*c, style)?,
            Node::Symbol(c, _) => self.character(*c, em)?,
            Node::Text(s) => self.words(s, em)?,
            Node::Function(s, _) => self.words(s, em)?,
            Node::Group(nodes) | Node::As(_, nodes) => self.list(nodes, style, false)?,
            Node::Space(w) => Bx::space(w * em),
            Node::Size(_) | Node::Color(_) | Node::Middle(_) | Node::Stop(_) => Bx::default(),
            Node::Scripts { base, sub, sup, limits, end } => self.scripts(base.as_deref(), sub.as_deref(), sup.as_deref(), *limits, *end, style)?,
            Node::Fraction { over, under, line, size, around } => self.fraction(over, under, *line, *size, *around, style)?,
            Node::Root { of, degree } => self.root(of, degree.as_deref(), style)?,
            Node::Fence { left, body, right } => self.fenced(*left, body, *right, style)?,
            Node::Big(None, ..) => Bx::default(),
            Node::Big(Some(c), height, _) => self.fence(*c, *height * em, style)?,
            Node::Accent { mark, over, wide } => self.accent(*mark, over, *wide, style)?,
            Node::Stretch { mark, body, above } => self.stretch(*mark, body, *above, style)?,
            Node::Stack { base, above, below } => {
                let base = self.list(base, style, false)?;
                self.limits(base, above.as_deref(), below.as_deref(), style)?
            }
            Node::Arrow { mark, above, below } => {
                let above = self.list(above, style.sup(), false)?;
                let below = self.list(below, style.sub(), false)?;
                let w = (above.w.max(below.w) + 0.9 * em).max(1.6 * em);
                let arrow = self.wide(*mark, w, em)?;
                self.around(arrow, (!above.parts.is_empty()).then_some(above), (!below.parts.is_empty()).then_some(below), 0.12 * em)
            }
            Node::Table(table) => self.table(table, style)?,
            Node::Boxed(body) => {
                let inner = self.list(body, Style { level: style.level.min(1), ..style }, false)?;
                let (pad, line) = (0.3 * em, 0.05 * em);
                let (w, h, d) = (inner.w + 2.0 * pad, inner.h.max(0.6 * em) + pad, inner.d + pad);
                let mut out = Bx::space(w);
                out.put(inner, pad, 0.0);
                out.rule(0.0, h - line, w, line);
                out.rule(0.0, -d, w, line);
                out.rule(0.0, -d, line, h + d);
                out.rule(w - line, -d, line, h + d);
                self.count(4)?;
                out
            }
            Node::Phantom(body, width, height) => {
                let b = self.list(body, style, false)?;
                Bx { w: if *width { b.w } else { 0.0 }, h: if *height { b.h } else { 0.0 }, d: if *height { b.d } else { 0.0 }, ..Bx::default() }
            }
            Node::Struck(body, how) => {
                let mut b = self.list(body, style, false)?;
                self.count(2)?;
                let (w, h, d) = (b.w, b.h, b.d);
                let mut line = |x0: f32, y0: f32, x1: f32, y1: f32| {
                    b.parts.push(Part { x: x0, y: y0, shape: Shape::Line { dx: x1 - x0, dy: y1 - y0, width: 0.055 * em }, color: None });
                };
                match how {
                    Strike::Not => {
                        let (mid, up, across) = (m::AXIS_HEIGHT * em, 0.4 * em, 0.17 * em);
                        line(w / 2.0 - across, mid - up, w / 2.0 + across, mid + up);
                        // It reaches past low signs.
                        b.h = h.max(mid + up + 0.03 * em);
                        b.d = d.max(up - mid + 0.03 * em);
                    }
                    Strike::Up => line(0.0, -d, w, h),
                    Strike::Down => line(0.0, h, w, -d),
                    Strike::Cross => {
                        line(0.0, -d, w, h);
                        line(0.0, h, w, -d);
                    }
                }
                Bx { single: false, ..b }
            }
        })
    }

    /// A sum, an integral and the like: larger in a displayed equation, and
    /// centred on the line fractions have theirs on.
    fn operator(&mut self, c: char, style: Style) -> Made<Bx> {
        let em = style.em();
        let large = growth(&TALLER, c).filter(|_| style.display()).and_then(|g| g.1.last()).map_or(c, |v| v.0);
        let b = self.character(large, em)?;
        let up = m::AXIS_HEIGHT * em - (b.h - b.d) / 2.0;
        Ok(Bx { single: false, ..b.raised(up) })
    }

    /// `c` at least `need` tall, with its own bottom and top.
    fn tall(&mut self, c: char, need: f32, em: f32) -> Made<Bx> {
        let own = glyph(c).map_or(0.0, |g| g.height + g.depth) * em;
        let Some((_, sizes, pieces)) = growth(&TALLER, c).filter(|_| own < need) else { return self.character(c, em) };
        if let Some(&(c, _)) = sizes.iter().find(|(_, size)| f32::from(*size) / 1000.0 * em >= need) {
            return self.character(c, em);
        }
        if pieces.is_empty() {
            return self.character(sizes.last().map_or(c, |v| v.0), em);
        }
        let mut out = Bx::default();
        for (c, at) in self.assembled(pieces, need / em)? {
            let b = self.character(c, em)?;
            out.w = out.w.max(b.w);
            let up = at * em + b.d;
            out.put(b, 0.0, up);
        }
        // It stands on the line.
        out.d = 0.0;
        Ok(out)
    }

    /// Where the parts of an endless bracket or arrow go so that it is `need`
    /// long: each with its start.
    fn assembled(&mut self, pieces: &[(char, i16, i16, i16, bool)], need: f32) -> Made<Vec<(char, f32)>> {
        const OVERLAP: f32 = 0.1;
        let k = |n: i16| f32::from(n) / 1000.0;
        let once: f32 = pieces.iter().map(|p| k(p.3) - OVERLAP).sum::<f32>() + OVERLAP;
        let more: f32 = pieces.iter().filter(|p| p.4).map(|p| k(p.3) - OVERLAP).sum();
        // Repeated parts are there none or more times.
        let least = once - more;
        let times = if more > 0.0 { ((need - least) / more).ceil().clamp(0.0, 500.0) as usize } else { 1 };
        let mut run: Vec<&(char, i16, i16, i16, bool)> = Vec::new();
        for p in pieces {
            for _ in 0..if p.4 { times } else { 1 } {
                run.push(p);
            }
        }
        self.count(run.len())?;
        let joints = run.len().saturating_sub(1).max(1) as f32;
        let total = run.iter().map(|p| k(p.3) - OVERLAP).sum::<f32>() + OVERLAP;
        let spare = ((total - need) / joints).max(0.0);
        let mut at = 0.0;
        let mut out = Vec::with_capacity(run.len());
        for (i, p) in run.iter().enumerate() {
            out.push((p.0, at));
            let most = run.get(i + 1).map_or(0.0, |next| k(p.2).min(k(next.1)));
            at += k(p.3) - (OVERLAP + spare).min(most.max(OVERLAP));
        }
        Ok(out)
    }

    /// A bracket at least `need` tall, centred on the line fractions have
    /// theirs on.
    fn fence(&mut self, c: char, need: f32, style: Style) -> Made<Bx> {
        let b = self.tall(c, need, style.em())?;
        let up = m::AXIS_HEIGHT * style.em() - (b.h - b.d) / 2.0;
        Ok(Bx { single: false, ..b.raised(up) })
    }

    fn fenced(&mut self, left: Option<char>, body: &[Node], right: Option<char>, style: Style) -> Made<Bx> {
        let axis = m::AXIS_HEIGHT * style.em();
        let need = |b: &Bx| {
            let half = (b.h - axis).max(b.d + axis);
            (2.0 * half * 0.92).max(2.0 * half - 0.4)
        };
        let mut inner = self.list(body, style, false)?;
        let need = need(&inner);
        if body.iter().any(|n| matches!(n, Node::Middle(_))) {
            inner = self.list_in(body, style, false, Some(need))?;
        }
        let mut out = Bx::default();
        let edge = Bx::space(0.1 * style.em());
        match left {
            Some(c) => out.push(self.fence(c, need, style)?),
            None => out.push(edge),
        }
        out.push(inner);
        match right {
            Some(c) => out.push(self.fence(c, need, style)?),
            None => out.w += 0.1 * style.em(),
        }
        Ok(out)
    }

    fn scripts(&mut self, base: Option<&Node>, sub: Option<&[Node]>, sup: Option<&[Node]>, limits: Option<bool>, stop: Option<usize>, style: Style) -> Made<Bx> {
        let em = style.em();
        let stacked = match base {
            Some(node) => limits.unwrap_or_else(|| match node {
                Node::Symbol(c, Class::Op) => style.display() && !('\u{222b}'..='\u{2230}').contains(c) && *c != '\u{2a0c}',
                Node::Function(_, limits) => *limits && style.display(),
                Node::As(Class::Op, _) => style.display(),
                Node::Stretch { mark: Mark::Symbol(_), .. } => true,
                _ => false,
            }),
            None => false,
        };
        let mut nucleus = match base {
            Some(node) => self.node(node, style)?,
            None => Bx::default(),
        };
        if let Some(at) = stop {
            let (x, h, d) = (nucleus.w, nucleus.h, nucleus.d);
            nucleus.parts.push(Part { x, y: 0.0, shape: Shape::Stop { at, em, h, d, empty: false }, color: None });
        }
        if stacked {
            return self.limits(nucleus, sup, sub, style);
        }
        let sup = sup.map(|s| self.list(s, style.sup(), false)).transpose()?;
        let sub = sub.map(|s| self.list(s, style.sub(), false)).transpose()?;
        let shift_up = if style.cramped { m::SUPERSCRIPT_SHIFT_UP_CRAMPED } else { m::SUPERSCRIPT_SHIFT_UP } * em;
        let (mut up, mut down) = (shift_up, m::SUBSCRIPT_SHIFT_DOWN * em);
        if !nucleus.single {
            up = up.max(nucleus.h - m::SUPERSCRIPT_BASELINE_DROP_MAX * em);
            down = down.max(nucleus.d + m::SUBSCRIPT_BASELINE_DROP_MIN * em);
        }
        if let Some(s) = &sup {
            up = up.max(s.d + m::SUPERSCRIPT_BOTTOM_MIN * em);
        }
        if let Some(s) = &sub {
            down = down.max(s.h - m::SUBSCRIPT_TOP_MAX * em);
        }
        if let (Some(a), Some(b)) = (&sup, &sub) {
            let gap = (up - a.d) - (b.h - down);
            let least = m::SUB_SUPERSCRIPT_GAP_MIN * em;
            if gap < least {
                down += least - gap;
                let lift = m::SUPERSCRIPT_BOTTOM_MAX_WITH_SUBSCRIPT * em - (up - a.d);
                if lift > 0.0 {
                    let lift = lift.min(least - gap);
                    up += lift;
                    down -= lift;
                }
            }
        }
        // An integral leans: its lower end is further left.
        let integral = matches!(base, Some(Node::Symbol(c, Class::Op)) if ('\u{222b}'..='\u{2230}').contains(c) || *c == '\u{2a0c}');
        let (w, italic) = (nucleus.w, nucleus.italic);
        let (above, below) = if integral { (w, w - italic) } else { (w + italic, w) };
        let mut end = w;
        nucleus.italic = 0.0;
        for (script, x, y) in [(sup, above, up), (sub, below, -down)] {
            if let Some(s) = script {
                end = end.max(x + s.w + m::SPACE_AFTER_SCRIPT * em);
                nucleus.put(s, x, y);
            }
        }
        nucleus.w = end;
        nucleus.single = false;
        nucleus.attach = None;
        Ok(nucleus)
    }

    /// `above` and `below` centred over and under `base`.
    fn limits(&mut self, base: Bx, above: Option<&[Node]>, below: Option<&[Node]>, style: Style) -> Made<Bx> {
        let em = style.em();
        let above = above.map(|s| self.list(s, style.sup(), false)).transpose()?;
        let below = below.map(|s| self.list(s, style.sub(), false)).transpose()?;
        Ok(self.around(base, above, below, m::UPPER_LIMIT_GAP_MIN * em))
    }

    fn around(&mut self, base: Bx, above: Option<Bx>, below: Option<Bx>, gap: f32) -> Bx {
        let w = [&above, &below].into_iter().flatten().map(|b| b.w).fold(base.w, f32::max);
        let (h, d) = (base.h, base.d);
        let mut out = Bx::space(w);
        let x = (w - base.w) / 2.0;
        out.put(base, x, 0.0);
        if let Some(b) = above {
            let (x, y) = ((w - b.w) / 2.0, h + gap + b.d.max(0.0));
            out.put(b, x, y);
        }
        if let Some(b) = below {
            let (x, y) = ((w - b.w) / 2.0, -(d + gap + b.h));
            out.put(b, x, y);
        }
        out
    }

    fn fraction(&mut self, over: &[Node], under: &[Node], line: bool, size: Option<Size>, around: Option<(char, char)>, style: Style) -> Made<Bx> {
        let style = size.map_or(style, |s| Style::of(s, style.cramped));
        let em = style.em();
        let n = self.list(over, style.over(), false)?;
        let d = self.list(under, style.over().cramp(), false)?;
        let show = style.display();
        let pick = |a: f32, b: f32| if show { a } else { b } * em;
        let axis = m::AXIS_HEIGHT * em;
        let rule = RULE * em;
        let (mut up, mut down);
        if line {
            up = pick(m::FRACTION_NUMERATOR_DISPLAY_STYLE_SHIFT_UP, m::FRACTION_NUMERATOR_SHIFT_UP);
            down = pick(m::FRACTION_DENOMINATOR_DISPLAY_STYLE_SHIFT_DOWN, m::FRACTION_DENOMINATOR_SHIFT_DOWN);
            up = up.max(axis + rule / 2.0 + pick(m::FRACTION_NUM_DISPLAY_STYLE_GAP_MIN, m::FRACTION_NUMERATOR_GAP_MIN) + n.d);
            down = down.max(d.h + pick(m::FRACTION_DENOM_DISPLAY_STYLE_GAP_MIN, m::FRACTION_DENOMINATOR_GAP_MIN) + rule / 2.0 - axis);
        } else {
            up = pick(m::STACK_TOP_DISPLAY_STYLE_SHIFT_UP, m::STACK_TOP_SHIFT_UP);
            down = pick(m::STACK_BOTTOM_DISPLAY_STYLE_SHIFT_DOWN, m::STACK_BOTTOM_SHIFT_DOWN);
            let least = pick(m::STACK_DISPLAY_STYLE_GAP_MIN, m::STACK_GAP_MIN);
            let short = least - ((up - n.d) - (d.h - down));
            if short > 0.0 {
                up += short / 2.0;
                down += short / 2.0;
            }
        }
        let side = if line { 0.06 * em } else { 0.0 };
        let inner = n.w.max(d.w);
        let w = inner + 2.0 * side;
        let mut out = Bx::space(w + 2.0 * side);
        let (nx, dx) = ((out.w - n.w) / 2.0, (out.w - d.w) / 2.0);
        out.put(n, nx, up);
        out.put(d, dx, -down);
        if line {
            self.count(1)?;
            out.rule(side, axis - rule / 2.0, w, rule);
        }
        let Some((left, right)) = around else { return Ok(out) };
        let need = if show { 2.4 } else { 1.2 } * em;
        let need = need.max((out.h + out.d) * 0.95);
        let mut whole = self.fence(left, need, style)?;
        whole.push(out);
        whole.push(self.fence(right, need, style)?);
        Ok(Bx { italic: 0.0, attach: None, single: false, ..whole })
    }

    fn root(&mut self, of: &[Node], degree: Option<&[Node]>, style: Style) -> Made<Bx> {
        let em = style.em();
        let inner = self.list(of, style.cramp(), false)?;
        let rule = m::RADICAL_RULE_THICKNESS * em;
        let mut gap = if style.display() { m::RADICAL_DISPLAY_STYLE_VERTICAL_GAP } else { m::RADICAL_VERTICAL_GAP } * em;
        // Small letters under it all get the same room.
        let (h, d) = (inner.h.max(0.45 * em), inner.d.max(0.0));
        let sign = self.tall('√', h + d + gap + rule, em)?;
        let size = sign.h + sign.d;
        gap = gap.max((gap + size - rule - h - d) / 2.0);
        let top = h + gap + rule;
        let up = top - sign.h;
        let (bottom, sign_w) = (top - size, sign.w);
        let mut out = Bx::default();
        if let Some(degree) = degree {
            let b = self.list(degree, Style { level: 3, cramped: true }, false)?;
            let kern = (m::RADICAL_KERN_BEFORE_DEGREE * em + b.w + m::RADICAL_KERN_AFTER_DEGREE * em).max(0.0);
            let x = kern - b.w - m::RADICAL_KERN_AFTER_DEGREE * em;
            let y = bottom + m::RADICAL_DEGREE_RAISE * size + b.d;
            out.put(b, x.max(0.0), y);
            out.w = kern;
        }
        let x = out.w;
        out.put(sign, x, up);
        let x = x + sign_w;
        let w = inner.w;
        out.put(inner, x, 0.0);
        self.count(1)?;
        out.rule(x - 0.01 * em, top - rule, w + 0.05 * em, rule);
        out.w = x + w + 0.05 * em;
        out.h += 0.05 * em;
        Ok(out)
    }

    fn accent(&mut self, mark: char, over: &[Node], wide: bool, style: Style) -> Made<Bx> {
        let em = style.em();
        let base = self.list(over, style.cramp(), false)?;
        let mut c = mark;
        if wide {
            let fits = |v: &&(char, i16)| f32::from(v.1) / 1000.0 * em <= base.w.max(0.6 * em);
            c = growth(&WIDER, mark).and_then(|g| g.1.iter().rfind(fits)).map_or(mark, |v| v.0);
        }
        let g = glyph(c).unwrap_or_default();
        let middle = base.attach.unwrap_or(base.w / 2.0);
        let up = base.h - base.h.min(m::ACCENT_BASE_HEIGHT * em);
        let x = middle - if wide { (g.left + g.right) / 2.0 } else { g.attach } * em;
        let mut b = self.character(c, em)?;
        b.d = 0.0;
        let (w, italic, single) = (base.w, base.italic, base.single);
        let mut out = Bx::space(w);
        out.put(base, 0.0, 0.0);
        out.put(b, x, up);
        // Scripts go beside the letter, not its accent.
        Ok(Bx { italic, single, ..out })
    }

    /// `c` at least `need` wide.
    fn wide(&mut self, c: char, need: f32, em: f32) -> Made<Bx> {
        let Some((_, sizes, pieces)) = growth(&WIDER, c) else { return self.character(c, em) };
        let own = glyph(c).map_or(0.0, |g| g.right - g.left) * em;
        let sized = if own >= need { Some(c) } else { sizes.iter().find(|(_, size)| f32::from(*size) / 1000.0 * em >= need).map(|v| v.0) };
        if sized.is_some() || pieces.is_empty() {
            let c = sized.unwrap_or_else(|| sizes.last().map_or(c, |v| v.0));
            let g = glyph(c).unwrap_or_default();
            let b = self.character(c, em)?;
            let mut out = Bx::space((g.right - g.left) * em);
            out.put(b, -g.left * em, 0.0);
            return Ok(out);
        }
        let mut out = Bx { h: f32::MIN, d: f32::MIN, ..Bx::default() };
        for (c, at) in self.assembled(pieces, need / em)? {
            let g = glyph(c).unwrap_or_default();
            let b = self.character(c, em)?;
            out.w = out.w.max((at + g.right - g.left) * em);
            out.put(b, (at - g.left) * em, 0.0);
        }
        Ok(out)
    }

    fn stretch(&mut self, mark: Mark, body: &[Node], above: bool, style: Style) -> Made<Bx> {
        let em = style.em();
        let base = self.list(body, style.cramp(), false)?;
        let Mark::Symbol(c) = mark else {
            self.count(1)?;
            let mut out = base;
            let (gap, line) = (0.13 * em, 0.05 * em);
            let (w, at) = (out.w + out.italic, if above { out.h + gap } else { -(out.d + gap + line) });
            out.rule(0.0, at, w, line);
            return Ok(Bx { single: false, attach: None, ..out });
        };
        let w = base.w;
        let b = self.wide(c, w.max(0.6 * em), em)?;
        let gap = 0.1 * em;
        let bw = b.w;
        let y = if above { base.h + gap + b.d } else { -(base.d + gap + b.h) };
        let whole = w.max(bw);
        let mut out = Bx::space(whole);
        out.put(base, (whole - w) / 2.0, 0.0);
        out.put(b, (whole - bw) / 2.0, y);
        Ok(out)
    }

    fn table(&mut self, t: &Table, style: Style) -> Made<Bx> {
        let cell = match (t.small, t.aligned) {
            (true, _) => Style { level: style.level.max(2), ..style },
            (_, true) => Style { level: style.level.min(1), ..style },
            _ => Style { level: style.level.max(1), ..style },
        };
        let em = cell.em();
        let columns = t.rows.iter().map(Vec::len).max().unwrap_or(0).max(t.columns.len());
        let align = |c: usize| match t.columns.get(c).or(if t.columns.len() == 1 { t.columns.first() } else { None }) {
            Some(a) => *a,
            None if t.aligned => if c.is_multiple_of(2) { Align::Right } else { Align::Left },
            None => Align::Center,
        };
        // Lines of text are this far apart when nothing in them is taller.
        let (height, depth, jot) = match (t.small, t.aligned) {
            (true, _) => (0.75, 0.25, 0.1),
            (_, true) => (0.8, 0.35, 0.3),
            _ => (0.84, 0.36, 0.06),
        };
        let mut widths = vec![0.0f32; columns];
        let mut rows = Vec::with_capacity(t.rows.len());
        for row in &t.rows {
            let (mut h, mut d) = (height * em, depth * em);
            let mut cells = Vec::with_capacity(row.len());
            for (c, nodes) in row.iter().enumerate() {
                let b = self.list(nodes, cell, t.aligned && t.columns.is_empty() && c % 2 == 1)?;
                widths[c] = widths[c].max(b.w);
                h = h.max(b.h);
                d = d.max(b.d);
                cells.push(b);
            }
            rows.push((cells, h, d));
        }
        let gap = |c: usize| match (t.small, t.aligned) {
            _ if c == 0 => 0.0,
            (true, _) => 0.5 * em,
            (_, true) => if c % 2 == 1 { 0.0 } else { 2.0 * em },
            _ => em,
        };
        // Columns between lines have room before the first and after the last.
        let edge = if t.bars.is_empty() && t.rules.is_empty() { 0.0 } else { 0.4 * em };
        let mut xs = Vec::with_capacity(columns + 1);
        let mut x = edge;
        for (c, w) in widths.iter().enumerate() {
            x += gap(c);
            xs.push(x);
            x += w;
        }
        let total = x + edge;
        let mut out = Bx::space(total);
        let mut y = 0.0;
        let mut edges = vec![0.0];
        let last = rows.len().saturating_sub(1);
        for (r, (cells, h, d)) in rows.into_iter().enumerate() {
            y -= h;
            for (c, b) in cells.into_iter().enumerate() {
                let spare = widths[c] - b.w;
                let x = xs[c] + match align(c) {
                    Align::Left => 0.0,
                    Align::Center => spare / 2.0,
                    Align::Right => spare,
                };
                out.put(b, x, y);
            }
            y -= d;
            edges.push(y);
            if r < last {
                y -= jot * em;
            }
        }
        let line = 0.045 * em;
        self.count(t.rules.len() + t.bars.len())?;
        for &r in &t.rules {
            out.rule(0.0, edges.get(r).copied().unwrap_or(y) - line / 2.0, total, line);
        }
        for &c in &t.bars {
            let x = match c {
                0 => 0.0,
                c if c >= columns => total - line,
                c => xs[c] - gap(c) / 2.0 - line / 2.0,
            };
            out.rule(x, y, line, -y);
        }
        out.h = 0.0;
        out.d = -y;
        let up = m::AXIS_HEIGHT * style.em() - y / 2.0;
        Ok(out.raised(up))
    }
}

/// How a node is spaced, `None` for what takes no part in it.
pub(super) fn class(node: &Node) -> Option<Class> {
    Some(match node {
        Node::Symbol(_, class) | Node::Big(_, _, class) | Node::As(class, _) => *class,
        Node::Function(..) => Class::Op,
        Node::Scripts { base: Some(base), .. } => class(base).unwrap_or(Class::Ord),
        Node::Stack { base, .. } => {
            let mut parts = base.iter().filter(|n| !matches!(n, Node::Stop(_)));
            match (parts.next(), parts.next()) {
                (Some(one), None) => class(one).unwrap_or(Class::Ord),
                _ => Class::Ord,
            }
        }
        Node::Struck(body, Strike::Not) => body.first().and_then(class).unwrap_or(Class::Rel),
        Node::Fraction { .. } | Node::Fence { .. } => Class::Inner,
        Node::Middle(_) | Node::Arrow { .. } => Class::Rel,
        Node::Space(_) | Node::Size(_) | Node::Color(_) | Node::Stop(_) => return None,
        _ => Class::Ord,
    })
}
