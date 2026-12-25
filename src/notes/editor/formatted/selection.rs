//! Selecting over several lines and cells.
//!
//! A selection inside one field is its `TextEdit`'s own. Once it leaves that
//! field (dragging, Shift with a click or an arrow key, Select all) it is a
//! [`Span`] this module moves and draws, and the note's keyboard focus sits on
//! an invisible holder until the caret is in a field again.
use eframe::egui::{
    emath::GuiRounding, output::IMEOutput, style::ScrollAnimation, text::CCursorRange, text_selection::visuals::paint_text_selection, Mesh,
    Painter, Shape, Visuals,
};

use super::*;

/// How close to the page's edge a drag scrolls it, and how fast at most (in
/// points, a second).
pub(super) const EDGE: f32 = 14.0;
const EDGE_SPEED: f32 = 2400.0;

impl Sel {
    /// Where selecting started: Shift goes on from here.
    pub(super) fn anchor(&self) -> Spot {
        match self.focus {
            Focus::Field(key) => Spot::new(key, if self.back { self.range.end } else { self.range.start }),
            Focus::Block(b) => Spot::new(FieldKey::body(b), 0),
            Focus::Span(s) => s.anchor,
        }
    }

    /// The end that moves: the caret.
    pub(super) fn head(&self) -> Spot {
        match self.focus {
            Focus::Field(key) => Spot::new(key, if self.back { self.range.start } else { self.range.end }),
            Focus::Block(b) => Spot::new(FieldKey::body(b), 0),
            Focus::Span(s) => s.head,
        }
    }

    pub(super) fn span(&self) -> Span {
        if let Focus::Span(s) = self.focus { s } else { Span::new(self.anchor(), self.head()) }
    }
}

/// Whether a key press goes to the start or end of the note.
pub(super) fn doc_edge(k: Key, m: Modifiers) -> bool {
    m.command && if crate::shortcuts::MAC { matches!(k, Key::ArrowUp | Key::ArrowDown) } else { matches!(k, Key::Home | Key::End) }
}

/// A filled rectangle whose edges meet its neighbours' without a seam.
fn quad(painter: &Painter, rect: Rect, color: Color32) {
    let mut mesh = Mesh::default();
    mesh.add_colored_rect(rect.round_to_pixels(painter.ctx().pixels_per_point()), color);
    painter.add(Shape::mesh(mesh));
}

/// How far the caret can go in its field before it might be at an edge, used
/// up by the keys pressed in one frame. A `TextEdit` selects in its field by
/// itself, several presses a frame, so a held key never lags behind.
#[derive(Clone, Copy, Default)]
pub(super) struct Room {
    left: usize,
    right: usize,
    up: usize,
    down: usize,
}

impl Room {
    /// Whether the field's `TextEdit` can take this selecting key by itself.
    pub(super) fn takes(&mut self, e: &Event) -> bool {
        if !may_change_text_or_selection(e) {
            return false;
        }
        // What comes after any other key could be anywhere.
        let Room { left, right, up, down } = std::mem::take(self);
        let Event::Key { key, modifiers: m, .. } = e else { return false };
        // A Windows line ending is two characters, a word any number.
        let one = |room: usize| if m.alt || m.ctrl || m.command { 0 } else { room.saturating_sub(2) };
        match key {
            _ if !m.shift || doc_edge(*key, *m) => return false,
            Key::ArrowLeft if left > 0 => *self = Room { left: one(left), right: right + 1, ..*self },
            Key::ArrowRight if right > 0 => *self = Room { left: left + 1, right: one(right), ..*self },
            Key::ArrowUp if up > 0 => *self = Room { up: up - 1, down: down + 1, ..*self },
            Key::ArrowDown if down > 0 => *self = Room { up: up + 1, down: down - 1, ..*self },
            _ => return false,
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Moving its ends
// ---------------------------------------------------------------------------

impl Formatted {
    /// Select from `anchor` to `head`, in either order.
    pub(super) fn select_spots(&mut self, anchor: Spot, head: Spot) {
        let sel = self.spanned(anchor, head);
        self.set_sel(sel);
    }

    /// The selection from `anchor` to `head`: a field's own when both are in
    /// one.
    pub(super) fn spanned(&self, anchor: Spot, head: Spot) -> Sel {
        let (anchor, head) = (self.valid(anchor), self.valid(head));
        if anchor.key != head.key {
            return Sel { focus: Focus::Span(Span::new(anchor, head)), range: 0..0, back: false };
        }
        if self.doc.field_kind(anchor.key).is_none() {
            return Sel::block(anchor.key.block);
        }
        Sel { back: head.at < anchor.at, ..Sel::field(anchor.key, anchor.at.min(head.at)..anchor.at.max(head.at)) }
    }

    /// Everything in the note: a note of one plain line is that line.
    pub(super) fn whole_note(&self) -> Sel {
        let span = Span::whole(&self.doc);
        let key = span.head.key;
        if self.doc.field_kind(key) == Some(FieldKind::Line) && self.doc.field_range(key) == Some(0..self.doc.src.len()) {
            return self.spanned(span.anchor, span.head);
        }
        Sel { focus: Focus::Span(span), range: 0..0, back: false }
    }

    /// The whole of a note of one block selected, as a selection of what is
    /// in that block, without the markers.
    fn inside(&self) -> Option<Sel> {
        match &self.sel.focus {
            Focus::Span(s) if s.all && s.anchor.key.block == s.head.key.block => Some(self.spanned(s.anchor, s.head)),
            _ => None,
        }
    }

    /// The text a link would go on: one can't go over several lines.
    pub(super) fn linkable(&self) -> Option<(FieldKey, Range<usize>)> {
        let sel = self.inside().unwrap_or_else(|| self.sel.clone());
        let Focus::Field(key) = sel.focus else { return None };
        matches!(self.doc.field_kind(key), Some(FieldKind::Line | FieldKind::Cell)).then_some((key, sel.range))
    }

    /// `span`, moved to places the note still has.
    pub(super) fn renewed(&self, span: &Span) -> Sel {
        if span.all { self.whole_note() } else { self.spanned(span.anchor, span.head) }
    }

    /// The nearest place to `spot` the note has.
    fn valid(&self, spot: Spot) -> Spot {
        match self.doc.field_kind(spot.key) {
            Some(FieldKind::Literal) => {
                // Never inside a Windows line ending.
                let text = self.doc.rich(spot.key).content.text;
                let at = spot.at.min(text.chars().count());
                Spot::new(spot.key, line_endings::range_outside(&text, &(at..at)).start)
            }
            Some(_) => Spot::new(spot.key, spot.at.min(self.field_len(spot.key))),
            None => self.resolve(Caret::Block(spot.key.block)).head(),
        }
    }

    /// Cmd+A: the whole note, or with `line_first` the caret's line or cell
    /// and only then the note.
    pub(super) fn select_all(&mut self, line_first: bool) {
        let n = self.content.len();
        if line_first && matches!(self.sel.focus, Focus::Field(_)) && self.sel.range != (0..n) {
            self.sel.range = 0..n;
            self.sel.back = false;
            self.pending = None;
            self.push_cursor = true;
            return;
        }
        let sel = self.whole_note();
        self.set_sel(sel);
        self.scroll = Scroll::None;
        self.want_focus = true;
    }

    /// The place `p` (relative to the column's top-left) is at or nearest to.
    pub(super) fn spot_at(&self, p: Vec2) -> Spot {
        let last = self.geo.len().saturating_sub(1);
        if p.y >= self.total {
            return self.end_of(last);
        }
        let b = self.geo.partition_point(|g| g.top + g.height <= p.y).min(last);
        let Some(g) = self.geo.get(b).filter(|_| p.y >= 0.0) else { return Spot::new(FieldKey::body(0), 0) };
        let p = vec2(p.x, p.y - g.top);
        let key = match &g.deco {
            Deco::Rule | Deco::Pictures | Deco::Equation(..) => return Spot::new(FieldKey::body(b), 0),
            Deco::Table { cols, rows, .. } => {
                let at = |edges: &[f32], v: f32| edges.partition_point(|&e| e <= v).clamp(1, edges.len().saturating_sub(1).max(1)) - 1;
                FieldKey { block: b, row: at(rows, p.y), col: at(cols, p.x) }
            }
            Deco::Line { .. } | Deco::Code { .. } => FieldKey::body(b),
        };
        let Some(f) = g.field(key) else { return Spot::new(key, 0) };
        // Beside a line's text is as good as on it.
        let y = (p.y - f.text.y).clamp(0.0, (f.galley.rect.max.y - 1.0).max(0.0));
        Spot::new(key, f.galley.cursor_from_pos(vec2(p.x - f.text.x, y)).index.0)
    }

    /// The end of block `b`.
    fn end_of(&self, b: usize) -> Spot {
        self.doc.last_field(b).map_or(Spot::new(FieldKey::body(b), 0), |key| Spot::new(key, self.field_len(key)))
    }

    /// Where `spot` is drawn (relative to the column's top-left): a caret's
    /// place, or a whole divider or line of pictures.
    pub(super) fn spot_rect(&self, spot: Spot, width: f32) -> Option<Rect> {
        let g = self.geo.get(spot.key.block)?;
        Some(match g.field(spot.key) {
            Some(f) => {
                let at = spot.at.min(f.galley.end().index.0);
                f.galley.pos_from_cursor(CCursor::new(at)).translate(vec2(f.text.x, g.top + f.text.y))
            }
            None => g.whole(width),
        })
    }

    /// Whether any line selected is between `y.min` and `y.max` on screen.
    pub(super) fn selection_shows(&self, y: Rangef) -> bool {
        let Focus::Span(span) = self.sel.focus else { return false };
        let (first, last) = span.blocks().into_inner();
        let (Some(first), Some(last)) = (self.geo.get(first), self.geo.get(last)) else { return false };
        y.intersects(Rangef::new(self.origin.y + first.top, self.origin.y + last.top + last.height))
    }

    /// Go on selecting from an earlier press while the pointer is held:
    /// from one field into others, and back. Inside the field it began in
    /// the `TextEdit` selects by itself.
    pub(super) fn drag_select(&mut self, ui: &egui::Ui, base: Id) {
        let Some(anchor) = self.drag else { return };
        let (down, moved, pos) = ui.input(|i| (i.pointer.primary_down(), i.pointer.is_decidedly_dragging(), i.pointer.interact_pos()));
        if !down {
            // Let go: up to where the button was let go, which may be new.
            self.drag = None;
            self.released = true;
        }
        let Some(pos) = pos.filter(|_| moved) else { return };
        // Past the page's edge it selects up to what the edge shows, and
        // the page scrolls.
        let view = ui.clip_rect();
        let head = self.spot_at(egui::pos2(pos.x, pos.y.clamp(view.top(), view.bottom() - 1.0)) - self.origin);
        let live = !down || ui.ctx().is_being_dragged(base.with(anchor.key));
        let own = head.key == anchor.key && self.sel.focus == Focus::Field(anchor.key) && live;
        if !own {
            let sel = self.spanned(anchor, head);
            if sel != self.sel {
                self.set_sel(sel);
                self.scroll = Scroll::None;
                self.want_focus = true;
            }
        }
        if !down {
            return;
        }
        ui.ctx().set_cursor_icon(CursorIcon::Text);
        self.scroll_at_edge(ui, pos);
    }

    /// Scroll the page while something is dragged to its edge at `pos`.
    pub(super) fn scroll_at_edge(&self, ui: &egui::Ui, pos: Pos2) {
        let (view, dt) = (ui.clip_rect(), ui.input(|i| i.stable_dt));
        let past = (pos.y - (view.bottom() - EDGE)).max(0.0) - ((view.top() + EDGE) - pos.y).max(0.0);
        if past != 0.0 {
            let speed = (past * 24.0).clamp(-EDGE_SPEED, EDGE_SPEED);
            ui.scroll_with_delta_animation(vec2(0.0, -speed * dt.min(0.05)), ScrollAnimation::none());
            ui.ctx().request_repaint();
        }
    }

    /// The selection a press at `spot` leaves: a caret, or with Shift
    /// everything from where the selection started. Dragging goes on from it.
    pub(super) fn press(&mut self, spot: Spot, shift: bool) -> Sel {
        let anchor = if shift { self.sel.anchor() } else { spot };
        self.drag = Some(anchor);
        self.spanned(anchor, spot)
    }

    /// Whether block `b` is taken as a whole by a selection from `anchor`.
    fn whole_block(&self, anchor: Spot, b: usize) -> bool {
        match self.doc.blocks.get(b).map(|b| &b.kind) {
            Some(Kind::Rule | Kind::Image | Kind::Equation(_)) => true,
            Some(Kind::Table(_)) => anchor.key.block != b,
            _ => false,
        }
    }

    /// The nearest end of the block below or above `b`, at `x` when moving
    /// up or down.
    fn beside(&self, b: usize, forward: bool, x: Option<f32>) -> Option<Spot> {
        let next = if forward { Some(b + 1).filter(|&n| n < self.doc.blocks.len()) } else { b.checked_sub(1) }?;
        Some(self.enter_block(next, !forward, x).head())
    }

    /// The cell an arrow key goes to from cell `key`, or what is above or
    /// below its table.
    fn beside_cell(&self, key: FieldKey, k: Key, x: Option<f32>) -> Option<Spot> {
        let t = self.doc.table(key.block)?;
        let next = match k {
            Key::ArrowLeft => FieldKey { col: key.col.checked_sub(1)?, ..key },
            Key::ArrowRight => FieldKey { col: Some(key.col + 1).filter(|&c| c < t.cols)?, ..key },
            Key::ArrowUp if key.row > 0 => FieldKey { row: key.row - 1, ..key },
            Key::ArrowDown if key.row + 1 < t.rows.len() => FieldKey { row: key.row + 1, ..key },
            _ => return self.beside(key.block, k == Key::ArrowDown, x),
        };
        Some(Spot::new(next, 0))
    }

    /// How far this frame's keys can select in the caret's field.
    pub(super) fn room(&self, ui: &egui::Ui) -> Room {
        let Focus::Field(key) = self.sel.focus else { return Room::default() };
        let selects = |e: &Event| matches!(e, Event::Key { pressed: true, modifiers, .. } if modifiers.shift);
        if !ui.input(|i| i.events.iter().any(selects)) {
            return Room::default();
        }
        let at = self.sel.head().at;
        let rows = self.focused_galley(key).map_or((0, 0), |g| {
            let row = g.layout_from_cursor(CCursor::new(at.min(g.end().index.0))).row;
            (row, g.rows.len().saturating_sub(row + 1))
        });
        Room { left: at, right: self.content.len().saturating_sub(at), up: rows.0, down: rows.1 }
    }

    /// Where a key takes the caret inside the field it is in.
    fn moved_in_field(&self, os: egui::os::OperatingSystem, spot: Spot, k: Key, m: Modifiers, x: Option<f32>) -> Spot {
        let Some(f) = self.field_geo(spot.key) else { return spot };
        let mut cursors = CCursorRange::one(CCursor::new(spot.at.min(f.galley.end().index.0)));
        cursors.h_pos = x.map(|x| x - f.text.x);
        cursors.on_key_press(os, &f.galley, &m, k);
        Spot::new(spot.key, cursors.primary.index.0)
    }

    /// Shift with an arrow, Home or End: move the selection's end, into
    /// other fields too. `false`: it stays in its field, whose `TextEdit`
    /// moves it.
    pub(super) fn extend(&mut self, os: egui::os::OperatingSystem, k: Key, m: Modifiers) -> bool {
        let forward = matches!(k, Key::ArrowRight | Key::ArrowDown | Key::End);
        if let Some(inside) = self.inside() {
            if forward {
                // It is at the end already.
                return true;
            }
            self.set_sel(inside);
        }
        let (anchor, head) = (self.sel.anchor(), self.sel.head());
        if doc_edge(k, m) {
            let last = self.doc.blocks.len().saturating_sub(1);
            let to = if forward { self.end_of(last) } else { self.enter_block(0, false, None).head() };
            self.select_spots(anchor, to);
            return true;
        }
        let spanning = matches!(self.sel.focus, Focus::Span(_));
        let key = head.key;
        let whole = self.whole_block(anchor, key.block);
        // Cells of one table are selected one by one, whatever is in them.
        let cells = spanning && anchor.key.block == key.block;
        let is_cell = self.doc.field_kind(key) == Some(FieldKind::Cell);
        let vertical = matches!(k, Key::ArrowUp | Key::ArrowDown);
        let x = if vertical { self.goal_x.or_else(|| self.caret_x(key, head.at).filter(|_| !whole)) } else { None };
        let edge = if forward { self.field_len(key) } else { 0 };
        let at_edge = match k {
            Key::ArrowUp | Key::ArrowDown => self.on_edge_row(key, head.at, forward),
            // On a Mac Cmd goes to the row's ends and stays there.
            Key::ArrowLeft | Key::ArrowRight => head.at == edge && !(crate::shortcuts::MAC && m.command),
            _ => false,
        };
        let to = if whole {
            self.beside(key.block, forward, x).filter(|_| !matches!(k, Key::Home | Key::End))
        } else if cells {
            self.beside_cell(key, k, x).filter(|_| !matches!(k, Key::Home | Key::End))
        } else if at_edge {
            let next = if is_cell { self.beside_cell(key, k, x) } else { self.beside(key.block, forward, x) };
            if next.is_none() && !spanning {
                return false;
            }
            next.or(Some(Spot::new(key, edge)))
        } else if spanning {
            Some(self.moved_in_field(os, head, k, m, x))
        } else {
            return false;
        };
        let Some(to) = to else { return true };
        if cells && to.key == anchor.key {
            // Back in one cell: all of it.
            self.set_sel(Sel::field(to.key, 0..self.field_len(to.key)));
        } else {
            self.select_spots(anchor, to);
        }
        self.goal_x = x;
        true
    }

    /// The caret an arrow key leaves of a selection over several fields: at
    /// its end going forward, else at its start.
    fn collapse(&mut self, span: &Span, forward: bool) {
        let (start, end) = span.ends();
        let to = if span.cells().is_some() {
            Spot::new(span.head.key, if forward { self.field_len(span.head.key) } else { 0 })
        } else if forward {
            if self.whole_block(span.anchor, end.key.block) { self.end_of(end.key.block) } else { end }
        } else if self.whole_block(span.anchor, start.key.block) {
            Spot::new(FieldKey::body(start.key.block), 0)
        } else {
            start
        };
        self.select_spots(to, to);
    }
}

// ---------------------------------------------------------------------------
// Commands on it
// ---------------------------------------------------------------------------

impl Formatted {
    /// The fields selected, each with its selected visible characters.
    pub(super) fn selected(&self) -> Vec<(FieldKey, Range<usize>)> {
        match self.sel.focus {
            Focus::Field(key) if !self.sel.range.is_empty() => vec![(key, self.sel.range.clone())],
            Focus::Field(_) | Focus::Block(_) => Vec::new(),
            Focus::Span(span) => span.fields(&self.doc),
        }
    }

    /// Make `change` to every selected field as one undo step, keeping the
    /// selection. It gets a note holding only that field's line or row.
    pub(super) fn edit_selected(&mut self, cx: &mut Cx, change: impl FnMut(&Doc, FieldKey, Range<usize>) -> rich::Change) {
        let fields = self.selected();
        self.edit_fields(cx, &fields, change);
    }

    /// [`Self::edit_selected`] for only some of the selected fields.
    pub(super) fn edit_fields(
        &mut self,
        cx: &mut Cx,
        fields: &[(FieldKey, Range<usize>)],
        change: impl FnMut(&Doc, FieldKey, Range<usize>) -> rich::Change,
    ) {
        let text = rich::on_fields(&self.doc, fields, change);
        let before = self.sel.clone();
        let (mut anchor, mut head) = (before.anchor(), before.head());
        // The later end stays as far from its field's end (ß becomes SS).
        let end = if anchor > head { &mut anchor } else { &mut head };
        let after = self.field_len(end.key).saturating_sub(end.at);
        let end_key = end.key;
        self.apply_with(
            cx,
            text,
            before,
            |f| {
                let at = f.field_len(end_key).saturating_sub(after);
                if anchor > head { anchor.at = at } else { head.at = at }
                match f.sel.focus {
                    Focus::Span(Span { all: true, .. }) => f.whole_note(),
                    _ => f.spanned(anchor, head),
                }
            },
            EditKind::Other,
        );
    }

    /// Run several edits as one undo step.
    pub(super) fn one_step(&mut self, cx: &mut Cx, edits: impl FnOnce(&mut Self, &mut Cx)) {
        if self.history.grouped() {
            return edits(self, cx);
        }
        self.history.group(true);
        edits(self, cx);
        self.history.group(false);
    }

    /// Take a selection over several fields out for what is typed next: it
    /// gets the style of the first character replaced, and finishes the same
    /// undo step.
    pub(super) fn type_over(&mut self, cx: &mut Cx) {
        let Focus::Span(span) = self.sel.focus else { return };
        let (start, _) = span.ends();
        let first = self.doc.rich(start.key).content;
        let version = self.version;
        self.delete(cx, EditKind::Typing);
        let lines = matches!(self.sel.focus, Focus::Field(key) if self.doc.field_kind(key) == Some(FieldKind::Line));
        if lines && start.at < first.len() && !cx.note.text.is_empty() {
            let from = self.sel.range.start;
            self.pending = Some(Next::new(first.attr[start.at].marks, from, false)).filter(|next| next.marks != self.content.inherit(from).marks);
        }
        // Empty table cells had nothing to take out.
        if self.version != version && !self.history.grouped() {
            self.history.join = Join::Typing;
        }
    }

    /// The blocks a line command goes over. A line the selection only
    /// reaches the start of is left out.
    pub(super) fn covered(&self, span: &Span) -> std::ops::RangeInclusive<usize> {
        let (start, end) = span.ends();
        let short = end.at == 0 && self.doc.line(end.key.block).is_some() && end.key.block > start.key.block;
        start.key.block..=if short { end.key.block - 1 } else { end.key.block }
    }

    /// The source bytes whose lines a line command changes. None when no
    /// line of text is selected: tables, code and dividers stay as they are.
    pub(super) fn selected_lines(&self) -> Option<Range<usize>> {
        match self.sel.focus {
            Focus::Field(key) => Some(self.doc.offset(key, self.sel.range.start)..self.doc.offset(key, self.sel.range.end)),
            Focus::Span(span) if span.cells().is_none() => {
                let r = span.source(&self.doc);
                let covered = self.covered(&span);
                let short = covered.end() < span.blocks().end();
                let lines = self.doc.blocks.get(covered)?;
                let end = if short { lines.last()?.range.end } else { r.end };
                lines.iter().any(|b| matches!(b.kind, Kind::Text(_))).then(|| r.start..end.max(r.start))
            }
            Focus::Span(_) | Focus::Block(_) => None,
        }
    }

    /// A key pressed with several fields selected; `false` leaves it to the
    /// field the caret is in now.
    pub(super) fn span_key(&mut self, cx: &mut Cx, span: Span, k: Key, m: Modifiers) -> bool {
        let cells = span.cells().is_some();
        // On a Mac a few Ctrl keys move the caret and delete, as in any text.
        let ctrl = crate::shortcuts::MAC && m.ctrl;
        match k {
            Key::Backspace | Key::Delete => self.delete_selection(cx),
            Key::H | Key::W | Key::U | Key::K if ctrl => self.delete_selection(cx),
            Key::Enter if cells => self.cell_down(cx, span.head.key),
            Key::Enter => self.one_step(cx, |f, cx| {
                f.delete_selection(cx);
                if let Focus::Field(key) = f.sel.focus {
                    f.field_key(cx, key, k, m);
                }
            }),
            Key::Tab if cells && m.shift => self.cell_prev(span.head.key),
            Key::Tab if cells => self.cell_next(cx, span.head.key),
            Key::Tab => {
                if span.blocks().any(|b| self.doc.line(b).is_some_and(|p| p.style.list.is_some())) {
                    self.line_op(cx, if m.shift { commands::Lines::Outdent } else { commands::Lines::Indent });
                }
            }
            Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown | Key::Home | Key::End => {
                let forward = matches!(k, Key::ArrowRight | Key::ArrowDown | Key::End);
                self.collapse(&span, forward);
                // Up from the first line (Down from the last) stays there.
                let (first, last) = (0, self.doc.blocks.len().saturating_sub(1));
                let stay = match k {
                    Key::ArrowLeft | Key::ArrowRight => m.is_none(),
                    Key::ArrowUp => *span.blocks().start() == first,
                    Key::ArrowDown => *span.blocks().end() == last,
                    _ => false,
                };
                return stay
                    || match self.sel.focus {
                        Focus::Field(key) => self.field_key(cx, key, k, m),
                        Focus::Block(b) => self.block_key(cx, b, k),
                        Focus::Span(_) => true,
                    };
            }
            Key::A | Key::B | Key::P | Key::E | Key::F | Key::N if ctrl => {
                self.collapse(&span, matches!(k, Key::E | Key::F | Key::N));
                return !matches!(k, Key::A | Key::E | Key::P | Key::N);
            }
            _ => return false,
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Drawing it
// ---------------------------------------------------------------------------

impl Formatted {
    /// Keep the keyboard on the note while several fields are selected (no
    /// `TextEdit` is there to have it), and tell input methods where to
    /// write.
    pub(super) fn hold_focus(&mut self, ui: &egui::Ui, base: Id, area: Rect, head: Option<Rect>) {
        let id = base.with("span");
        // Focusable, so egui keeps the focus on it between frames.
        super::super::keep_focus(ui.ctx(), !self.deferred.is_empty(), || ui.interact(area, id, Sense::focusable_noninteractive()));
        self.keep_focus(ui, id);
        if let Some(head) = head.filter(|_| ui.memory(|m| m.has_focus(id))) {
            let to_global = ui.ctx().layer_transform_to_global(ui.layer_id()).unwrap_or_default();
            let ime = IMEOutput { rect: to_global * area, cursor_rect: to_global * head, should_interrupt_composition: false };
            ui.output_mut(|o| o.ime = Some(ime));
        }
    }
}

/// Mark all of `rect` (a cell, a divider, a line of pictures) as selected.
pub(super) fn paint_whole(painter: &Painter, rect: Rect, visuals: &Visuals) {
    quad(painter, rect, visuals.selection.bg_fill);
}

/// Draw characters `range` of `galley` (at `pos`) selected, as a `TextEdit`
/// does. `block` is its block's top and bottom on screen where the selection
/// comes from above or goes on below, so its lines join up; one going on
/// also shows the line break it takes in. The galley to draw over it.
pub(super) fn paint_selected(
    painter: &Painter,
    galley: &Arc<Galley>,
    pos: Pos2,
    range: Range<usize>,
    block: (Option<f32>, Option<f32>),
    visuals: &Visuals,
) -> Arc<Galley> {
    let n = galley.end().index.0;
    let range = range.start.min(n)..range.end.min(n);
    // Only the rows on screen: a long code block has thousands.
    let shown = spell::visible_chars(galley, pos, painter.clip_rect());
    let (from, to) = (range.start.max(shown.start), range.end.min(shown.end));
    let mut out = Arc::clone(galley);
    if from < to {
        paint_text_selection(&mut out, visuals, &CCursorRange::two(CCursor::new(from), CCursor::new(to)), None);
    }
    let fill = visuals.selection.bg_fill;
    let origin = pos.round_to_pixels(painter.ctx().pixels_per_point());
    let (first, last) = (galley.layout_from_cursor(CCursor::new(range.start)), galley.layout_from_cursor(CCursor::new(range.end)));
    // How far across row `i` the selection reaches.
    let across = |i: usize| -> Option<(Rangef, Rangef, f32)> {
        let row = galley.rows.get(i)?;
        let left = if i == first.row { row.x_offset(first.column) } else { 0.0 };
        let right = if i == last.row { row.x_offset(last.column) } else { row.size.x };
        let newline = if i != last.row && row.ends_with_newline || i == last.row && block.1.is_some() { row.height() / 2.0 } else { 0.0 };
        let x = origin.x + row.pos.x;
        Some((Rangef::new(x + left, x + right), Rangef::new(origin.y + row.min_y(), origin.y + row.max_y()), newline))
    };
    if let (Some(top), Some((x, y, newline))) = (block.0, across(first.row)) {
        quad(painter, Rect::from_x_y_ranges(Rangef::new(x.min, x.max + newline), Rangef::new(top, y.min)), fill);
    }
    if let (Some(bottom), Some((x, y, newline))) = (block.1, across(last.row)) {
        quad(painter, Rect::from_x_y_ranges(Rangef::new(x.max, x.max + newline), y), fill);
        quad(painter, Rect::from_x_y_ranges(Rangef::new(x.min, x.max + newline), Rangef::new(y.max, bottom)), fill);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::tests::{cell, press, H};
    use super::*;
    use egui::PointerButton;

    const LIST: &str = "# Shop\n- milk\n- [ ] eggs\n- bread\n\nlater";

    fn spot(block: usize, at: usize) -> Spot {
        Spot::new(FieldKey::body(block), at)
    }

    fn body(block: usize, range: Range<usize>) -> (FieldKey, Range<usize>) {
        (FieldKey::body(block), range)
    }

    impl H {
        /// On screen, a little right of position `at` in a line or cell.
        fn pos_of(&self, at: Spot) -> Pos2 {
            let f = self.f();
            f.spot_rect(at, 0.0).expect("laid out").center() + f.origin.to_vec2() + vec2(1.0, 0.0)
        }

        fn button(&mut self, pos: Pos2, pressed: bool, modifiers: Modifiers) {
            let button = Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers };
            self.frame_with(vec![Event::PointerMoved(pos), button], modifiers);
        }

        /// Drag through `spots`, in steps, and let go at the last.
        fn drag(&mut self, spots: &[Spot]) {
            self.button(self.pos_of(spots[0]), true, Modifiers::NONE);
            for s in &spots[1..] {
                self.frame(vec![Event::PointerMoved(self.pos_of(*s))]);
                self.frame(Vec::new());
            }
            self.button(self.pos_of(*spots.last().unwrap()), false, Modifiers::NONE);
            self.frame(Vec::new());
        }

        fn select(&mut self, anchor: Spot, head: Spot) {
            self.ed.rich.select_spots(anchor, head);
            self.frame(Vec::new());
            assert!(self.ed.focused);
        }

        fn shift(&mut self, key: Key, times: usize) {
            (0..times).for_each(|_| self.key(Modifiers::SHIFT, key));
        }

        fn selected(&self) -> Vec<(FieldKey, Range<usize>)> {
            self.f().selected()
        }

        fn undo(&mut self) {
            self.key(Modifiers::COMMAND, Key::Z);
        }

        fn tool(&mut self, tool: Tool) {
            self.ed.pending = Some(Action::Tool(tool));
            self.frame(Vec::new());
            self.frame(Vec::new());
        }

        /// What Copy puts on the clipboard.
        fn copied(&self) -> String {
            self.f().copied().unwrap_or_default().0
        }
    }

    #[test]
    fn dragging_selects_over_lines_and_back() {
        let mut h = H::new(LIST);
        h.drag(&[spot(1, 2), spot(2, 1), spot(3, 3)]);
        assert_eq!(h.selected(), [body(1, 2..4), body(2, 0..4), body(3, 0..3)]);
        assert!(h.ed.focused);
        // The other parts of the editor see the note's own text for it.
        let (a, b) = super::super::super::selection(&h.ed);
        assert_eq!(&h.note.text[a..b], "lk\n- [ ] eggs\n- bre");
        // Upwards, past where it started, and back into the line it did.
        h.drag(&[spot(2, 2), spot(3, 1), spot(0, 1)]);
        assert_eq!(h.selected(), [body(0, 1..4), body(1, 0..4), body(2, 0..2)]);
        h.drag(&[spot(2, 3), spot(3, 1), spot(2, 1)]);
        assert_eq!(h.sel(), Sel { back: true, ..Sel::field(FieldKey::body(2), 1..3) });
        // Within a line it is the text field's own, and a click lets go.
        h.drag(&[spot(1, 0), spot(1, 3)]);
        assert_eq!(h.sel(), Sel::field(FieldKey::body(1), 0..3));
        h.drag(&[spot(1, 0), spot(3, 1)]);
        h.click_at(h.pos_of(spot(2, 2)));
        assert_eq!(h.sel(), Sel::caret(FieldKey::body(2), 2));
        h.typed("X");
        assert!(h.note.text.contains("- [ ] egXgs"));
    }

    #[test]
    fn a_drag_can_start_and_end_beside_the_text() {
        let mut h = H::new(LIST);
        let left = egui::pos2(h.f().origin.x - 6.0, 0.0);
        let beside = |h: &H, s: Spot| egui::pos2(left.x, h.pos_of(s).y);
        let (from, to) = (beside(&h, spot(1, 0)), beside(&h, spot(3, 0)));
        h.button(from, true, Modifiers::NONE);
        h.frame(vec![Event::PointerMoved(to)]);
        h.button(to, false, Modifiers::NONE);
        assert_eq!(h.selected(), [body(1, 0..4), body(2, 0..4), body(3, 0..0)]);
        // From below the last line up.
        let below = h.pos_of(spot(5, 5)) + vec2(0.0, 80.0);
        h.button(below, true, Modifiers::NONE);
        h.frame(vec![Event::PointerMoved(h.pos_of(spot(3, 2)))]);
        h.button(h.pos_of(spot(3, 2)), false, Modifiers::NONE);
        assert_eq!(h.selected(), [body(3, 2..5), body(4, 0..0), body(5, 0..5)]);
        assert_eq!(h.note.text, LIST, "only a click below the text adds a line");
    }

    #[test]
    fn dragging_past_the_edge_scrolls_the_page() {
        let text: Vec<String> = (0..200).map(|i| format!("- line {i}")).collect();
        let mut h = H::new(&text.join("\n"));
        h.key(Modifiers::COMMAND, if crate::shortcuts::MAC { Key::ArrowUp } else { Key::Home });
        for _ in 0..60 {
            h.frame(Vec::new());
        }
        // Though the page was still on its way to the end.
        assert!(h.f().origin.y > 0.0, "back at the top: {}", h.f().origin.y);
        h.button(h.pos_of(spot(2, 1)), true, Modifiers::NONE);
        for _ in 0..40 {
            h.frame(vec![Event::PointerMoved(egui::pos2(300.0, 640.0))]);
        }
        let far = h.f().sel.head().key.block;
        assert!(h.f().origin.y < -100.0 && far > 30, "scrolled to {} at line {far}", h.f().origin.y);
        assert_eq!(h.f().sel.anchor(), spot(2, 1));
    }

    #[test]
    fn a_change_to_all_of_a_long_note_keeps_the_page_where_it_is() {
        let text: Vec<String> = (0..200).map(|i| format!("- line {i}")).collect();
        let mut h = H::new(&text.join("\n"));
        h.key(Modifiers::COMMAND, if crate::shortcuts::MAC { Key::ArrowUp } else { Key::Home });
        h.key(Modifiers::COMMAND, Key::A);
        h.tool(Tool::Bold);
        for undone in [false, true] {
            if undone {
                h.undo();
            }
            (0..60).for_each(|_| h.frame(Vec::new()));
            assert_eq!(h.note.text.starts_with("- line 0"), undone);
            assert!(h.f().origin.y > 0.0, "still at the top: {}", h.f().origin.y);
        }
        // Moving the selection's end still shows it.
        h.shift(Key::ArrowUp, 1);
        (0..60).for_each(|_| h.frame(Vec::new()));
        assert!(h.f().origin.y < -100.0, "at the end: {}", h.f().origin.y);
    }

    #[test]
    fn shift_click_selects_from_the_caret() {
        let mut h = H::new(LIST);
        h.click_at(h.pos_of(spot(1, 1)));
        for (pressed, at) in [(true, spot(3, 2)), (false, spot(3, 2))] {
            h.button(h.pos_of(at), pressed, Modifiers::SHIFT);
        }
        assert_eq!(h.selected(), [body(1, 1..4), body(2, 0..4), body(3, 0..2)]);
        // Again: from the same place, the other way.
        for pressed in [true, false] {
            h.button(h.pos_of(spot(0, 2)), pressed, Modifiers::SHIFT);
        }
        assert_eq!(h.selected(), [body(0, 2..4), body(1, 0..1)]);
    }

    #[test]
    fn shift_with_the_arrows_crosses_lines_and_comes_back() {
        let mut h = H::new("ab\n\n- cd\nef");
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), 1));
        h.frame(Vec::new());
        h.shift(Key::ArrowRight, 2);
        assert_eq!(h.f().sel.focus, Focus::Span(Span::new(spot(0, 1), spot(1, 0))));
        h.shift(Key::ArrowRight, 2);
        assert_eq!(h.selected(), [body(0, 1..2), body(1, 0..0), body(2, 0..1)]);
        h.shift(Key::ArrowLeft, 3);
        assert_eq!(h.sel(), Sel::field(FieldKey::body(0), 1..2));
        h.shift(Key::ArrowLeft, 2);
        assert_eq!(h.sel(), Sel { back: true, ..Sel::field(FieldKey::body(0), 0..1) });
        // Down and up a line at a time, keeping the column.
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(2), 0));
        h.frame(Vec::new());
        h.shift(Key::ArrowUp, 2);
        assert_eq!(h.f().sel.head().key, FieldKey::body(0));
        assert_eq!(h.f().sel.anchor(), spot(2, 0));
        h.shift(Key::ArrowDown, 3);
        assert_eq!(h.f().sel.head().key, FieldKey::body(3));
        // At the last line it goes to its end, and Home to its start.
        h.shift(Key::ArrowDown, 1);
        assert_eq!(h.selected(), [body(2, 0..2), body(3, 0..2)]);
        h.shift(Key::Home, 1);
        assert_eq!(h.selected(), [body(2, 0..2), body(3, 0..0)]);
        // To the note's ends.
        let start = if crate::shortcuts::MAC { Key::ArrowUp } else { Key::Home };
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, start);
        assert_eq!(h.selected(), [body(0, 0..2), body(1, 0..0), body(2, 0..0)]);
        // Without Shift the caret goes to the side pressed.
        h.key(Modifiers::NONE, Key::ArrowRight);
        assert_eq!(h.sel(), Sel::caret(FieldKey::body(2), 0));
    }

    #[test]
    fn typing_enter_and_delete_replace_the_lines_in_one_step() {
        let start = |h: &mut H| h.select(spot(1, 2), spot(3, 3));
        let mut h = H::new(LIST);
        start(&mut h);
        h.typed("n");
        h.typed("t");
        assert_eq!(h.note.text, "# Shop\n- mintad\n\nlater");
        h.undo();
        assert_eq!(h.note.text, LIST);
        // Undo brings the selection back too.
        assert_eq!(h.selected(), [body(1, 2..4), body(2, 0..4), body(3, 0..3)]);
        h.key(Modifiers::NONE, Key::Backspace);
        assert_eq!(h.note.text, "# Shop\n- miad\n\nlater");
        assert_eq!(h.sel(), Sel::caret(FieldKey::body(1), 2));
        h.undo();
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, "# Shop\n- mi\n- ad\n\nlater");
        h.undo();
        assert_eq!(h.note.text, LIST);
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
        assert_eq!(h.note.text, "# Shop\n- mi\n- ad\n\nlater");
        // Text over the whole note.
        h.key(Modifiers::COMMAND, Key::A);
        h.typed("new");
        assert_eq!(h.note.text, "new");
        h.undo();
        assert_eq!(h.note.text, "# Shop\n- mi\n- ad\n\nlater");
    }

    #[test]
    fn typing_over_styled_text_keeps_its_style() {
        let mut h = H::new("a **bold** one\ntwo");
        h.select(spot(0, 2), spot(1, 1));
        h.typed("x");
        h.typed("y");
        assert_eq!(h.note.text, "a **xy**wo");
        h.undo();
        assert_eq!(h.note.text, "a **bold** one\ntwo");
    }

    #[test]
    fn copy_cut_and_paste_over_lines() {
        let mut h = H::new(LIST);
        h.select(spot(1, 0), spot(3, 5));
        assert_eq!(h.copied(), "- milk\n- [ ] eggs\n- bread");
        h.frame(vec![Event::Cut]);
        h.frame(Vec::new());
        assert_eq!(h.note.text, "# Shop\n- \n\nlater");
        // Pasted into an empty item, the items keep one marker each.
        h.frame(vec![Event::Paste("- milk\n- [ ] eggs\n- bread".into())]);
        h.frame(Vec::new());
        assert_eq!(h.note.text, LIST);
        h.undo();
        h.undo();
        assert_eq!(h.note.text, LIST);
        // Over a selection, in one step.
        h.select(spot(2, 1), spot(5, 2));
        h.frame(vec![Event::Paste("ab".into())]);
        h.frame(Vec::new());
        assert_eq!(h.note.text, "# Shop\n- milk\n- [ ] eabter");
        h.undo();
        assert_eq!(h.note.text, LIST);
    }

    #[test]
    fn formatting_goes_on_every_line_selected_and_off_again() {
        let mut h = H::new(LIST);
        h.select(spot(5, 3), spot(1, 2));
        let selection = h.sel();
        h.key(Modifiers::COMMAND, Key::B);
        assert_eq!(h.note.text, "# Shop\n- mi**lk**\n- [ ] **eggs**\n- **bread**\n\n**lat**er");
        assert_eq!(h.sel(), selection);
        h.key(Modifiers::COMMAND, Key::B);
        assert_eq!(h.note.text, LIST);
        h.undo();
        h.undo();
        assert_eq!(h.note.text, LIST);
        // The kind of line: blank lines stay, and the markers go again.
        h.tool(Tool::Checklist);
        assert_eq!(h.note.text, "# Shop\n- [ ] milk\n- [ ] eggs\n- [ ] bread\n\n- [ ] later");
        h.tool(Tool::Checklist);
        assert_eq!(h.note.text, "# Shop\nmilk\neggs\nbread\n\nlater");
        assert_eq!(h.sel(), selection);
        h.undo();
        h.undo();
        h.key(Modifiers::NONE, Key::Tab);
        assert_eq!(h.note.text, "# Shop\n  - milk\n  - [ ] eggs\n  - bread\n\nlater");
        h.key(Modifiers::SHIFT, Key::Tab);
        assert_eq!(h.note.text, LIST);
        h.ed.pending = Some(Action::Case(Case::Upper));
        h.frame(Vec::new());
        assert_eq!(h.note.text, "# Shop\n- miLK\n- [ ] EGGS\n- BREAD\n\nLATer");
        h.undo();
        // A line only reached at its start isn't changed.
        h.select(spot(1, 1), spot(3, 0));
        h.tool(Tool::Quote);
        assert_eq!(h.note.text, "# Shop\n> milk\n> eggs\n- bread\n\nlater");
    }

    #[test]
    fn tab_moves_every_item_selected_in_one_step() {
        let text = "1. one\n2. two\n3. three\n    - four\n4. five";
        let mut h = H::new(text);
        h.select(spot(1, 1), spot(2, 3));
        h.frame(Vec::new()); // egui keeps Tab from moving the focus from the next frame on
        h.key(Modifiers::NONE, Key::Tab);
        assert_eq!(h.note.text, "1. one\n    1. two\n    2. three\n        - four\n2. five");
        assert_eq!(h.selected(), [body(1, 1..3), body(2, 0..3)]);
        // As far in as they go, all of them stay.
        h.key(Modifiers::NONE, Key::Tab);
        assert_eq!(h.note.text, "1. one\n    1. two\n    2. three\n        - four\n2. five");
        h.key(Modifiers::SHIFT, Key::Tab);
        assert_eq!(h.note.text, text);
        h.undo();
        h.undo();
        assert_eq!(h.note.text, text);
    }

    #[test]
    fn sorting_only_moves_the_lines_selected() {
        let mut h = H::new("- d\n- c\n- b\n- a");
        h.select(spot(1, 0), spot(2, 1));
        h.tool(Tool::Sort);
        assert_eq!(h.note.text, "- d\n- b\n- c\n- a");
        assert_eq!(h.selected(), [body(1, 0..1), body(2, 0..1)]);
    }

    #[test]
    fn cells_are_selected_as_a_rectangle_and_tables_whole_from_outside() {
        let table = "| a | b | c |\n| --- | --- | --- |\n| d | e | f |";
        let text = format!("top\n{table}\nend");
        let mut h = H::new(&text);
        h.click_end(cell(1, 0, 1));
        h.shift(Key::ArrowRight, 1);
        h.shift(Key::ArrowDown, 1);
        assert_eq!(h.selected(), [(cell(1, 0, 1), 0..1), (cell(1, 0, 2), 0..1), (cell(1, 1, 1), 0..1), (cell(1, 1, 2), 0..1)]);
        assert_eq!(h.copied(), "b\tc\ne\tf");
        h.key(Modifiers::COMMAND, Key::B);
        assert_eq!(h.note.text, "top\n| a | **b** | **c** |\n| --- | --- | --- |\n| d | **e** | **f** |\nend");
        h.undo();
        h.key(Modifiers::NONE, Key::Delete);
        assert_eq!(h.note.text, "top\n| a |  |  |\n| --- | --- | --- |\n| d |  |  |\nend");
        h.undo();
        assert_eq!(h.note.text, text);
        // Down out of the table: now all of it is selected.
        h.shift(Key::ArrowDown, 1);
        assert_eq!(h.f().sel.head().key, FieldKey::body(2));
        assert_eq!(h.selected().len(), 7);
        h.drag(&[spot(0, 1), Spot::new(cell(1, 0, 1), 0), spot(2, 1)]);
        assert_eq!(h.copied(), format!("op\n{table}\ne"));
        // A drag inside one cell selects its text.
        h.drag(&[Spot::new(cell(1, 0, 0), 0), Spot::new(cell(1, 0, 1), 0), Spot::new(cell(1, 0, 0), 1)]);
        assert_eq!(h.sel(), Sel::field(cell(1, 0, 0), 0..1));
    }

    #[test]
    fn dividers_and_code_are_part_of_a_selection() {
        let text = "one\n---\n```\nlet a;\nlet b;\n```\ntwo";
        let mut h = H::new(text);
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), 3));
        h.frame(Vec::new());
        h.shift(Key::ArrowDown, 2);
        assert_eq!(h.f().sel.head().key, FieldKey::body(2));
        h.shift(Key::ArrowDown, 1);
        h.shift(Key::Home, 1);
        assert_eq!(h.f().sel.head(), spot(2, 7));
        assert_eq!(h.copied(), "\n---\n```\nlet a;\n```");
        // Styles skip code.
        h.select(spot(0, 0), spot(3, 3));
        h.key(Modifiers::COMMAND, Key::I);
        assert_eq!(h.note.text, "*one*\n---\n```\nlet a;\nlet b;\n```\n*two*");
        h.undo();
        h.select(spot(1, 0), spot(2, 7));
        h.key(Modifiers::NONE, Key::Backspace);
        assert_eq!(h.note.text, "one\n```\nlet b;\n```\ntwo");
    }

    #[test]
    fn an_input_method_writes_over_the_selection() {
        let mut h = H::new("one\ntwo");
        h.select(spot(0, 1), spot(1, 1));
        let preedit = |text: &str| Event::Ime(egui::ImeEvent::Preedit { text: text.into(), active_range_chars: None });
        h.frame(vec![preedit("に")]);
        assert!(h.ed.composing && h.ed.focused);
        h.frame(vec![Event::Ime(egui::ImeEvent::Commit("日".into()))]);
        h.frame(Vec::new());
        assert_eq!(h.note.text, "o日wo");
        h.undo();
        assert_eq!(h.note.text, "one\ntwo");
        // Given up: the text is back, and selected again.
        let selected = h.selected();
        assert_eq!(selected.len(), 2);
        h.frame(vec![preedit("に")]);
        h.frame(vec![preedit("にほ")]);
        h.frame(vec![preedit("")]);
        h.frame(Vec::new());
        assert_eq!((h.note.text.as_str(), h.selected()), ("one\ntwo", selected.clone()));
        assert!(h.f().history.steps() == 0 && h.ed.focused);
        // What is typed next is a step of its own.
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), 3));
        h.frame(Vec::new());
        h.typed("!");
        h.select(spot(0, 1), spot(1, 1));
        h.frame(vec![preedit("に")]);
        h.frame(vec![preedit("")]);
        h.frame(Vec::new());
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), 0));
        h.typed("?");
        assert_eq!(h.note.text, "?one!\ntwo");
        // Leaving the note brings the lines back too, and if it stays open
        // after all, so does what can be undone.
        h.select(spot(0, 1), spot(1, 1));
        h.frame(vec![preedit("に")]);
        crate::notes::editor::give_back(&mut h.ed, &mut h.note);
        h.frame(Vec::new());
        assert_eq!((h.note.text.as_str(), h.selected()), ("?one!\ntwo", vec![body(0, 1..5), body(1, 0..1)]));
        assert!(h.f().history.steps() == 2 && !h.ed.composing);
        h.undo();
        assert_eq!(h.note.text, "one!\ntwo");
        h.undo();
        h.select(spot(0, 1), spot(1, 1));
        // And when the mode is switched in the middle.
        h.frame(vec![preedit("に")]);
        assert_eq!(h.note.text, "owo");
        h.settings.editor_markdown = true;
        h.frame(Vec::new());
        assert_eq!(h.note.text, "one\ntwo");
    }

    #[test]
    fn a_picture_waiting_in_a_table_keeps_its_cell_when_a_composition_is_given_up() {
        let text = "| ab | cd |\n| --- | --- |\n| ef | gh |";
        let mut h = H::new(text);
        let at = text.find("cd").unwrap() + 1;
        let mark = h.ed.marks.add(text, at, crate::notes::images::marks::Gravity::Before, 1);
        h.frame(Vec::new());
        h.select(Spot::new(cell(0, 0, 0), 0), Spot::new(cell(0, 1, 0), 2));
        let preedit = |text: &str| Event::Ime(egui::ImeEvent::Preedit { text: text.into(), active_range_chars: None });
        h.frame(vec![preedit("に")]);
        assert!(!h.note.text.contains("ef"));
        h.frame(vec![preedit("")]);
        h.frame(Vec::new());
        assert_eq!(h.note.text, text);
        assert_eq!(h.ed.marks.get(mark), Some((at, false)));
    }

    #[test]
    fn select_all_takes_the_markers_of_a_note_of_one_block_too() {
        for text in ["```rust\nlet a;\n```", "# Plan", "- [ ] milk", "| a |\n| --- |", "---"] {
            let mut h = H::new(text);
            h.key(Modifiers::COMMAND, Key::A);
            assert_eq!(h.copied(), text);
            h.typed("x");
            assert_eq!(h.note.text, "x");
            h.undo();
            assert_eq!(h.note.text, text);
        }
        // Formatted, it stays selected; a plain line is only its text.
        let mut h = H::new("- one");
        h.key(Modifiers::COMMAND, Key::A);
        h.tool(Tool::Bold);
        h.tool(Tool::Numbers);
        assert_eq!((h.note.text.as_str(), h.copied().as_str()), ("1. **one**", "1. **one**"));
        let mut h = H::new("one");
        h.key(Modifiers::COMMAND, Key::A);
        assert_eq!(h.sel(), Sel::field(FieldKey::body(0), 0..3));
    }

    #[test]
    fn a_quick_drag_ends_where_the_button_was_let_go() {
        let mut h = H::new(LIST);
        h.button(h.pos_of(spot(1, 2)), true, Modifiers::NONE);
        h.button(h.pos_of(spot(3, 3)), false, Modifiers::NONE);
        h.frame(Vec::new());
        assert_eq!(h.selected(), [body(1, 2..4), body(2, 0..4), body(3, 0..3)]);
    }

    #[test]
    fn line_commands_never_take_tables_code_or_dividers_apart() {
        for text in ["| a |\n| --- |", "```rust\nlet a;\n```", "---", "| a |\n| --- |\n---\n***", "| a |\n| --- |\n\n---"] {
            let mut h = H::new(text);
            h.key(Modifiers::COMMAND, Key::A);
            h.ed.pending = Some(Action::Heading(2));
            h.frame(Vec::new());
            for block in text.split('\n').filter(|line| !line.is_empty()) {
                assert!(h.note.text.split('\n').any(|line| line == block), "{text:?} became {:?}", h.note.text);
            }
        }
        // Lines that turn into a table without their markers stay selected.
        let mut h = H::new("- | a |\n- | --- |");
        h.key(Modifiers::COMMAND, Key::A);
        h.shift(Key::ArrowRight, 1);
        assert!(matches!(h.f().sel.focus, Focus::Span(Span { all: false, .. })));
        h.tool(Tool::Bullets);
        assert_eq!((h.note.text.as_str(), h.f().doc.blocks.len()), ("| a |\n| --- |", 1));
        assert_eq!(h.sel(), Sel::field(cell(0, 0, 0), 0..1));
        let mut h = H::new("> | a |\n> | --- |\nkeep me");
        h.select(spot(0, 0), spot(1, 7));
        h.tool(Tool::Quote);
        h.key(Modifiers::NONE, Key::Delete);
        assert_eq!(h.note.text, "|  |\n| --- |\nkeep me");
        // Blank lines alone still take one, but for the last one reached.
        let mut h = H::new("a\n\n\nb");
        h.select(spot(1, 0), spot(2, 0));
        h.tool(Tool::Bullets);
        assert_eq!(h.note.text, "a\n- \n\nb");
    }

    #[test]
    fn a_note_of_one_line_is_changed_like_any_line_after_select_all() {
        let mut h = H::new("- Rust book");
        h.key(Modifiers::COMMAND, Key::A);
        h.shift(Key::ArrowLeft, 5);
        assert_eq!(h.copied(), "Rust");
        h.key(Modifiers::COMMAND, Key::A);
        h.shift(Key::ArrowRight, 1);
        h.shift(Key::End, 1);
        h.frame(vec![Event::Paste("https://a.b".into())]);
        assert_eq!(h.note.text, "- [Rust book](https://a.b)");
        // All of it stays selected, also once it is undone.
        h.undo();
        assert_eq!(h.copied(), "- Rust book");
        h.tool(Tool::Link);
        assert!(h.f().link.is_some());
        let mut h = H::new("# Straße");
        h.key(Modifiers::COMMAND, Key::A);
        h.tool(Tool::Bold);
        h.ed.pending = Some(Action::Case(Case::Upper));
        h.frame(Vec::new());
        assert_eq!(h.copied(), "# **STRASSE**");
        h.undo();
        h.undo();
        assert_eq!(h.copied(), "# Straße");
        h.tool(Tool::Divider);
        assert_eq!(h.note.text, "# Straße\n\n---\n");
        // The date takes the place of all of it, as typing does.
        h.key(Modifiers::COMMAND, Key::A);
        h.tool(Tool::Date);
        assert!(!h.note.text.contains(['#', '-']), "{}", h.note.text);
        // The keys that take all of it, and the cells of a table.
        let mut h = H::new("| a | b |\n| --- | --- |");
        h.key(Modifiers::COMMAND, Key::A);
        h.shift(Key::ArrowLeft, 1);
        assert_eq!(h.sel(), Sel::field(cell(0, 0, 0), 0..1));
    }

    #[test]
    fn pictures_waiting_between_changed_lines_keep_their_place() {
        let text = "one\n![a](a.png)\ntwo";
        let mut h = H::new(text);
        let at = text.find("![").unwrap();
        let mark = h.ed.marks.add_span(text, at..at + 11);
        h.key(Modifiers::COMMAND, Key::A);
        h.tool(Tool::Bold);
        h.frame(Vec::new());
        assert_eq!(h.note.text, "**one**\n![a](a.png)\n**two**");
        assert_eq!(h.ed.marks.span(mark), Some((at + 4..at + 15, false)));
        h.undo();
        h.frame(Vec::new());
        assert_eq!(h.note.text, text);
        assert_eq!(h.ed.marks.span(mark), Some((at..at + 11, false)));
    }

    #[test]
    fn keys_pressed_in_one_frame_keep_their_order() {
        let mut h = H::new("ab\ncd");
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), 2));
        h.frame(Vec::new());
        let shift = |k| press(k, Modifiers::SHIFT);
        h.frame(vec![shift(Key::ArrowRight), shift(Key::ArrowRight), Event::Text("x".into()), Event::Text("y".into())]);
        for _ in 0..6 {
            h.frame(Vec::new());
        }
        assert_eq!(h.note.text, "abxyd");
    }

    #[test]
    fn windows_line_endings_stay_whole_at_a_selections_ends() {
        let mut h = H::new("```\r\nab\r\ncd\r\n```\r\nend");
        h.select(spot(0, 3), spot(1, 2));
        assert_eq!(h.f().sel.anchor(), spot(0, 2));
        h.key(Modifiers::NONE, Key::Backspace);
        assert_eq!(h.note.text, "```\r\nab\r\n```\r\nd");
    }
}
