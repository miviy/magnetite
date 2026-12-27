//! Equations in formatted editing: a click on one, or the toolbar, opens the
//! form that writes it.
use super::*;
use crate::notes::editor::equation::{Form, Reply};
use math::dollars;

/// The equation being written, and where it goes.
pub(super) struct Editing {
    form: Form,
    /// What it opened with: its LaTeX, and whether on its own line.
    was: (String, bool),
    place: Place,
    /// The note's version ([`Formatted::version`]) it is for.
    version: u64,
    /// Where it opens, relative to the column.
    anchor: Vec2,
    /// It just opened: the click that did that is not one outside it.
    new: bool,
    /// Its block was made for it, and goes when nothing is written in it.
    made: bool,
    /// Write it into the note now: that is about to be printed or left.
    finish: bool,
}

#[derive(Clone)]
enum Place {
    Block(usize),
    /// Characters of a field: one that stands for an equation, or those a new
    /// one takes the place of.
    Field(FieldKey, Range<usize>),
}

/// The equation under point `p` of a field's text. All of it counts, also
/// what is taller than its line.
pub(super) fn equation_at(galley: &Galley, attrs: &[Attr], p: Vec2) -> Option<usize> {
    let mut start = 0;
    for row in &galley.rows {
        let rows = row.rect().y_range();
        let drawn = row.visuals.mesh_bounds.translate(row.pos.to_vec2()).y_range();
        if rows.min.min(drawn.min) <= p.y && p.y < rows.max.max(drawn.max) {
            let x = p.x - row.pos.x;
            let i = start + row.glyphs.iter().position(|g| (g.pos.x..g.max_x()).contains(&x))?;
            return attrs.get(i).filter(|a| a.math.is_some()).map(|_| i);
        }
        start += row.char_count_including_newline().0;
    }
    None
}

impl Formatted {
    pub(super) fn equation_galley(&mut self, ui: &egui::Ui, style: &Style, tex: &Range<usize>, width: f32) -> Arc<Galley> {
        let tex = self.doc.src.get(tex.clone()).unwrap_or_default();
        let id = hash_of(("equation", tex, width.to_bits()));
        self.layouts.get_with(id, || {
            let format = TextFormat { font_id: crate::theme::note(style.size), color: style.text, ..Default::default() };
            if tex.trim().is_empty() {
                let format = TextFormat { color: style.weak, ..format };
                return ui.fonts_mut(|f| f.layout_job(LayoutJob::single_section("Empty equation".into(), format)));
            }
            ui.fonts_mut(|fonts| math::line(fonts, tex, true, style.math(&format), width, math::PLACE))
        })
    }

    /// The pointer is on field `f`: a click on an equation opens it, and
    /// resting there says what is wrong with one that can't be shown.
    pub(super) fn point_at_equation(&self, ui: &egui::Ui, response: &egui::Response, f: &FieldGeo, pos: Pos2, live: bool) -> Option<Do> {
        if self.doc.field_kind(f.key) == Some(FieldKind::Literal) {
            return None;
        }
        let (galley, pos) = match &self.galley {
            Some((key, galley, pos)) if live && *key == f.key => (galley, *pos),
            _ => (&f.galley, pos),
        };
        let p = response.interact_pointer_pos().or_else(|| response.hover_pos())? - pos;
        if !galley.text().contains(math::PLACE) {
            return None;
        }
        let rich = self.doc.rich(f.key);
        let at = equation_at(galley, &rich.content.attr, p)?;
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        if let Some(problem) = rich.content.attr[at].math.as_ref().and_then(|m| math::problem(&m.tex)) {
            response.clone().on_hover_text_at_pointer(problem.message);
        }
        (response.clicked() && !ui.input(|i| i.modifiers.any())).then_some(Do::Equation(f.key, Some(at)))
    }

    /// Open the form for the block `key` is, or the equation at character
    /// `at` of that field.
    pub(super) fn edit_equation(&mut self, cx: &mut Cx, key: FieldKey, at: Option<usize>) {
        if cx.composing {
            return;
        }
        let (form, place) = match at {
            None => {
                let Some(tex) = rich::equation_of(&self.doc, key.block) else { return };
                let form = Form { tex: tex.trim().replace("\r\n", "\n"), own_line: true, can_own_line: true, ..Form::default() };
                (form, Place::Block(key.block))
            }
            Some(at) => {
                let content = self.doc.rich(key).content;
                let Some(m) = content.attr.get(at).and_then(|a| a.math.as_ref()) else { return };
                let form = Form { tex: dollars::core(&m.tex).to_owned(), can_own_line: self.doc.field_kind(key) == Some(FieldKind::Line), ..Form::default() };
                self.set_sel(Sel::caret(key, at + 1));
                self.scroll = Scroll::None;
                (form, Place::Field(key, at..at + 1))
            }
        };
        self.open_form(Form { existing: true, ..form }, place);
    }

    /// The toolbar's button: edit the equation at the caret, or make one of
    /// what is selected.
    pub(super) fn equation_tool(&mut self, cx: &mut Cx) {
        if !dollars::enabled() {
            return;
        }
        if let Focus::Block(b) = self.sel.focus {
            return self.edit_equation(cx, FieldKey::body(b), None);
        }
        let Some((key, range)) = self.linkable() else { return };
        let content = self.doc.rich(key).content;
        let math = |i: usize| content.attr.get(i).is_some_and(|a| a.math.is_some());
        let here = match range.len() {
            0 => range.start.checked_sub(1).filter(|&i| math(i)).or(Some(range.start).filter(|&i| math(i))),
            1 => Some(range.start).filter(|&i| math(i)),
            _ => None,
        };
        if let Some(at) = here {
            return self.edit_equation(cx, key, Some(at));
        }
        let line = self.doc.line(key.block);
        let selected = content.slice(range.clone());
        let mut tex = String::with_capacity(selected.text.len());
        for (c, a) in selected.text.chars().zip(&selected.attr) {
            match &a.math {
                Some(m) => tex.push_str(dollars::core(&m.tex)),
                None if c == '$' => {}
                None => tex.push(c),
            }
        }
        let form = Form {
            tex: tex.trim().to_owned(),
            own_line: range.is_empty() && content.is_empty() && line.is_some_and(|p| p.style == LineStyle::default()),
            can_own_line: line.is_some(),
            ..Form::default()
        };
        self.open_form(form, Place::Field(key, range));
    }

    fn open_form(&mut self, form: Form, place: Place) {
        let anchor = match &place {
            Place::Block(b) => self.geo.get(*b).map(|g| vec2(0.0, g.top + g.height)),
            Place::Field(key, range) => self.spot_rect(Spot::new(*key, range.start), 2.0).map(|r| vec2(r.min.x, r.max.y + 6.0)),
        };
        self.link = None;
        self.want_focus = false;
        let was = (form.tex.clone(), form.own_line);
        self.equation = Some(Editing { form: Form { focus: true, ..form }, was, place, version: self.version, anchor: anchor.unwrap_or_default(), new: true, made: false, finish: false });
    }

    /// The open form, under its equation.
    pub(super) fn equation_form(&mut self, ui: &egui::Ui, origin: Pos2, cx: &mut Cx) {
        // The note may have changed under it.
        let Some(mut edit) = self.equation.take().filter(|e| e.version == self.version && dollars::enabled()) else { return };
        let id = cx.base.with("equation");
        let area = egui::Area::new(id).order(egui::Order::Foreground).fixed_pos(origin + edit.anchor).show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| edit.form.show(ui, id)).inner
        });
        let outside = !std::mem::take(&mut edit.new)
            && ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !area.response.rect.contains(p)));
        let reply = if std::mem::take(&mut edit.finish) && area.inner == Reply::Nothing { Reply::Done } else { area.inner };
        match reply {
            // A click elsewhere keeps what was written.
            Reply::Nothing if !outside => self.equation = Some(edit),
            Reply::Cancel => {
                self.want_focus = true;
                if edit.made {
                    self.drop_empty(cx, &edit.place);
                }
            }
            Reply::Remove => {
                self.want_focus = true;
                self.write_equation(cx, edit.place, "", true);
            }
            Reply::Nothing | Reply::Done => {
                self.want_focus |= !outside;
                let later = std::mem::take(&mut edit.form.later);
                // One only looked at stays as the note has it.
                if edit.form.existing && !edit.was.0.trim().is_empty() && edit.was.1 == edit.form.own_line && !edit.form.changed(&edit.was.0) {
                    return self.type_on(ui, cx, later);
                }
                let tex = if edit.form.changed(&edit.was.0) { &edit.form.tex } else { &edit.was.0 };
                if !self.write_equation(cx, edit.place.clone(), tex, edit.form.own_line) {
                    // What was written stays, to be made shorter.
                    self.want_focus = false;
                    edit.form.later = later;
                    self.equation = Some(edit);
                } else {
                    self.type_on(ui, cx, later);
                }
            }
        }
    }

    /// What was typed right after the Enter that closed the form goes in the
    /// note, in the next frame.
    fn type_on(&mut self, ui: &egui::Ui, cx: &Cx, later: Vec<Event>) {
        if !later.is_empty() {
            self.deferred.extend(later);
            ui.memory_mut(|m| m.request_focus(self.focus_id(cx.base)));
        }
    }

    /// Write the equation of an open form into the note when it shows next.
    pub(in crate::notes::editor) fn finish_equation(&mut self) {
        if let Some(edit) = &mut self.equation {
            edit.finish = true;
        }
    }

    pub(super) fn finishing_equation(&self) -> bool {
        self.equation.as_ref().is_some_and(|edit| edit.finish)
    }

    /// An equation given up before anything was written in it goes.
    fn drop_empty(&mut self, cx: &mut Cx, place: &Place) {
        if let Place::Block(b) = *place {
            if rich::equation_of(&self.doc, b).is_some_and(|tex| tex.trim().is_empty()) {
                self.write_equation(cx, Place::Block(b), "", true);
            }
        }
    }

    /// Whether the note has room for it.
    fn write_equation(&mut self, cx: &mut Cx, place: Place, tex: &str, own_line: bool) -> bool {
        let change = match place {
            Place::Block(b) if !own_line || tex.trim().is_empty() => rich::equation_in_line(&self.doc, b, tex),
            Place::Block(b) => {
                let Some(text) = rich::write_equation(&self.doc, b, tex) else { return true };
                rich::Change { text, caret: Caret::Block(b) }
            }
            Place::Field(key, range) if own_line && !tex.trim().is_empty() => rich::equation_below(&self.doc, key, range, tex),
            Place::Field(_, range) if range.is_empty() && tex.trim().is_empty() => return true,
            Place::Field(key, range) => rich::set_equation(&self.doc, key, range, &dollars::tidy(tex), false),
        };
        if !has_room(&change.text, 0, 0) && change.text.len() > cx.note.text.len() {
            cx.output.too_large = true;
            return false;
        }
        self.apply(cx, change.text, change.caret, EditKind::Other);
        true
    }

    /// The equation blocks typing just made without anything in them.
    pub(super) fn fill_new_equation(&mut self, cx: &mut Cx) {
        if let Focus::Block(b) = self.sel.focus {
            if rich::equation_of(&self.doc, b).is_some_and(|tex| tex.trim().is_empty()) {
                self.edit_equation(cx, FieldKey::body(b), None);
                if let Some(edit) = &mut self.equation {
                    edit.made = true;
                }
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::super::tests::H;
    use super::*;
    use crate::customize::Tool;
    use crate::notes::editor::toolbar::Action;

    #[track_caller]
    fn form(h: &mut H) -> &mut Form {
        &mut h.ed.rich.equation.as_mut().expect("the form is open").form
    }

    /// Where the first equation of a line is drawn.
    fn over(h: &H, key: FieldKey) -> Pos2 {
        let g = &h.f().geo[key.block].field(key).expect("field").galley;
        let at = g.text().chars().position(|c| c == math::PLACE).expect("an equation");
        h.field_pos(key, g.pos_from_cursor(CCursor::new(at)).center().to_vec2() + vec2(4.0, 0.0))
    }

    fn tool(h: &mut H) {
        h.ed.pending = Some(Action::Tool(Tool::Math));
        h.frame(Vec::new());
        h.frame(Vec::new());
    }

    #[test]
    fn typed_dollars_become_an_equation_and_undo_brings_them_back() {
        let mut h = H::new("");
        for c in "so $x^2$ is".chars() {
            h.typed(&c.to_string());
        }
        assert_eq!(h.note.text, "so $x^2$ is");
        assert_eq!(h.f().content.text, format!("so {} is", math::PLACE));
        let mut h = H::new("");
        for c in "from $5 to $10, or 5$ a day$ ".chars() {
            h.typed(&c.to_string());
        }
        assert!(!h.f().content.text.contains(math::PLACE), "{}", h.note.text);
        assert!(!h.note.text.contains('\\') || Doc::parse(&h.note.text).rich(FieldKey::body(0)).content.text == "from $5 to $10, or 5$ a day$ ");
    }

    #[test]
    fn a_click_opens_an_equation_and_enter_writes_it() {
        let mut h = H::new("Then $x$ holds.");
        let key = FieldKey::body(0);
        h.click_at(over(&h, key));
        assert_eq!(form(&mut h).tex, "x");
        h.frame(Vec::new());
        h.typed("^2+1");
        assert_eq!(form(&mut h).tex, "x^{2+1}");
        assert_eq!(h.note.text, "Then $x$ holds.", "nothing is written yet");
        h.key(Modifiers::NONE, Key::Enter);
        h.frame(Vec::new());
        assert_eq!(h.note.text, "Then $x^{2+1}$ holds.");
        assert!(h.ed.rich.equation.is_none());
        // Typing goes on in the note, after it.
        h.typed("!");
        assert_eq!(h.note.text, "Then $x^{2+1}$! holds.");
        // Escape changes nothing.
        h.click_at(over(&h, key));
        h.frame(Vec::new());
        h.typed("abc");
        h.key(Modifiers::NONE, Key::Escape);
        h.frame(Vec::new());
        assert_eq!(h.note.text, "Then $x^{2+1}$! holds.");
        // Undo is one step for all of it.
        h.key(Modifiers::COMMAND, Key::Z);
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "Then $x$ holds.");
    }

    #[test]
    fn an_equation_only_looked_at_is_not_rewritten() {
        for text in ["Then ${x}$ and $a  % b$ hold.", "Then $$ x $$ holds."] {
            let mut h = H::new(text);
            let key = FieldKey::body(0);
            h.click_at(over(&h, key));
            h.frame(Vec::new());
            assert!(!form(&mut h).own_line);
            h.key(Modifiers::NONE, Key::Enter);
            h.frame(Vec::new());
            assert!(h.ed.rich.equation.is_none());
            assert_eq!(h.note.text, text);
        }
    }

    #[test]
    fn the_tool_makes_an_equation_and_moves_it_to_its_own_line_and_back() {
        let mut h = H::new("Area: ");
        tool(&mut h);
        assert!(!form(&mut h).own_line);
        h.typed(r"\pi r^2");
        h.key(Modifiers::NONE, Key::Enter);
        h.frame(Vec::new());
        assert_eq!(h.note.text, r"Area: $\pi r^2$");
        tool(&mut h);
        assert!(form(&mut h).existing);
        form(&mut h).own_line = true;
        h.key(Modifiers::NONE, Key::Enter);
        h.frame(Vec::new());
        assert_eq!(rich::equation_of(&h.f().doc, 2).map(str::trim), Some(r"\pi r^2"), "{}", h.note.text);
        assert_eq!(h.sel().focus, Focus::Block(2));
        // Enter on it opens it again.
        h.key(Modifiers::NONE, Key::Enter);
        h.frame(Vec::new());
        assert!(form(&mut h).own_line && form(&mut h).existing);
        form(&mut h).own_line = false;
        h.key(Modifiers::NONE, Key::Enter);
        h.frame(Vec::new());
        assert!(h.note.text.ends_with("\n$\\pi r^2$"), "{}", h.note.text);
    }

    /// A click in the drawn equation puts the caret there, and a button writes
    /// at it.
    #[test]
    fn the_drawn_equation_is_typed_in_where_it_is_clicked() {
        let mut h = H::new("");
        tool(&mut h);
        h.typed("1/2");
        h.frame(Vec::new());
        let drawn = h.ctx().memory(|m| m.focused()).expect("the drawn equation");
        let rect = h.ctx().read_response(drawn).expect("shown").rect;
        assert_eq!(form(&mut h).caret.at(), r"\frac{1}{2".len());
        // Right above the middle: the end of the top.
        h.click_at(rect.center() + vec2(5.0, -12.0));
        assert_eq!(form(&mut h).caret.at(), r"\frac{1".len());
        h.typed("+x^2");
        assert_eq!(form(&mut h).tex, r"\frac{1+x^{2}}{2}");
        // Dragged over, it is typed over.
        let (left, right) = (rect.center() + vec2(-60.0, -12.0), rect.center() + vec2(60.0, -12.0));
        let button = |pos, pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        h.frame(vec![Event::PointerMoved(left), button(left, true)]);
        h.frame(vec![Event::PointerMoved(rect.center() + vec2(0.0, -12.0))]);
        h.frame(vec![Event::PointerMoved(right)]);
        h.frame(vec![button(right, false)]);
        h.typed("a");
        assert!(form(&mut h).tex.len() < 13, "{}", form(&mut h).tex);
        // LaTeX typed there goes on in the LaTeX.
        h.typed(r"\pi");
        h.typed("r");
        assert!(form(&mut h).in_source && form(&mut h).tex.contains(r"\pir"), "{}", form(&mut h).tex);
    }

    /// Keys that come in one frame do what they do one by one.
    #[test]
    fn keys_in_one_frame_all_count() {
        let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        let text = |s: &str| Event::Text(s.into());
        let mut h = H::new("Then $x$ holds.");
        h.click_at(over(&h, FieldKey::body(0)));
        h.frame(Vec::new());
        // What is selected is written over, by LaTeX too.
        h.key(Modifiers::COMMAND, Key::A);
        h.frame(vec![text(r"\pi"), key(Key::Backspace), Event::Paste("si".into())]);
        h.frame(Vec::new());
        assert_eq!(form(&mut h).tex, r"\psi");
        h.key(Modifiers::NONE, Key::Escape);
        h.frame(Vec::new());
        for (typed, note) in [("", "Then $x$! holds."), ("2", "Then $x2$!! holds.")] {
            h.click_at(over(&h, FieldKey::body(0)));
            h.frame(Vec::new());
            let mut events = vec![key(Key::End), key(Key::Enter), text("!")];
            if !typed.is_empty() {
                events.insert(1, text(typed));
            }
            h.frame(events);
            h.frame(Vec::new());
            h.frame(Vec::new());
            assert_eq!(h.note.text, note);
        }
    }

    #[test]
    fn two_dollar_signs_and_enter_start_one_on_its_own_line() {
        let mut h = H::new("a\n");
        h.typed("$");
        h.typed("$");
        h.key(Modifiers::NONE, Key::Enter);
        h.frame(Vec::new());
        assert_eq!(form(&mut h).tex, "");
        h.typed("e = mc^2");
        h.key(Modifiers::NONE, Key::Enter);
        h.frame(Vec::new());
        assert_eq!(h.note.text, "a\n$$\ne=mc^{2}\n$$");
        // Given up before anything is written, it leaves an empty line.
        let mut h = H::new("a\n$$");
        h.key(Modifiers::NONE, Key::Enter);
        h.frame(Vec::new());
        h.key(Modifiers::NONE, Key::Escape);
        h.frame(Vec::new());
        assert_eq!(h.note.text, "a\n");
    }

    #[test]
    fn a_selection_becomes_an_equation_and_a_cell_keeps_its_line() {
        let mut h = H::new("a+b more");
        h.ed.rich.set_sel(Sel::field(FieldKey::body(0), 0..3));
        tool(&mut h);
        assert_eq!(form(&mut h).tex, "a+b");
        h.key(Modifiers::NONE, Key::Enter);
        h.frame(Vec::new());
        assert_eq!(h.note.text, "$a+b$ more");
        let mut h = H::new("| a | b |\n| --- | --- |\n| c | d |");
        let cell = FieldKey { block: 0, row: 1, col: 0 };
        h.ed.rich.set_sel(Sel::caret(cell, 1));
        tool(&mut h);
        assert!(!form(&mut h).can_own_line);
        h.typed(r"\|x\| | y");
        h.key(Modifiers::NONE, Key::Enter);
        h.frame(Vec::new());
        let doc = Doc::parse(&h.note.text);
        assert_eq!(doc.table(0).map(|t| t.rows.len()), Some(2), "{}", h.note.text);
        assert!(doc.rich(cell).content.text.contains(math::PLACE), "{}", h.note.text);
        assert_eq!(doc.field_source(FieldKey { col: 1, ..cell }), "d");
    }

    #[test]
    fn copying_and_deleting_take_the_whole_equation() {
        let mut h = H::new(r"a $\frac{1}{2}$ b");
        h.key(Modifiers::COMMAND, Key::A);
        h.frame(vec![Event::Copy]);
        assert_eq!(h.copied.as_deref(), Some(r"a $\frac{1}{2}$ b"));
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), 3));
        h.frame(Vec::new());
        h.key(Modifiers::NONE, Key::Backspace);
        assert_eq!(h.note.text, "a  b");
    }

    #[test]
    fn turned_off_a_note_is_only_text() {
        dollars::enable(false);
        let mut h = H::new("so $x$ is\n$$\ny\n$$");
        assert_eq!(h.f().doc.blocks.len(), 4);
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), 9));
        h.typed("!");
        assert_eq!(h.note.text, "so $x$ is!\n$$\ny\n$$");
        tool(&mut h);
        assert!(h.ed.rich.equation.is_none());
        assert!(dollars::enable(true));
        h.ed.read_again();
        h.frame(Vec::new());
        assert_eq!(h.f().doc.blocks.len(), 2, "turned on again, it shows them at once");
    }

    #[test]
    fn a_broken_equation_shows_its_source_and_loses_nothing() {
        let text = "a $\\frac{1$ b\n$$\n\\nope{x}\n$$\nend";
        let mut h = H::new(text);
        assert!(math::problem(r"\frac{1").is_some());
        h.typed("!");
        assert_eq!(h.note.text, format!("{text}!"));
    }

    #[test]
    fn a_selection_keeps_what_its_equations_say() {
        let mut h = H::new(r"$\$5$ + $x$");
        h.ed.rich.set_sel(Sel::field(FieldKey::body(0), 0..5));
        tool(&mut h);
        assert_eq!(form(&mut h).tex, r"\$5 + x");
    }

    #[test]
    fn an_equation_too_large_for_the_note_stays_in_its_form() {
        let mut h = H::new(&format!("$x$\n{}", format!("{}\n", "w".repeat(10_000)).repeat(209) + &"w".repeat(crate::notes::store::MAX_EDIT_BYTES as usize - 209 * 10_001 - 6)));
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), 1));
        tool(&mut h);
        form(&mut h).tex = "y".repeat(100);
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(form(&mut h).tex.len(), 100);
        assert!(h.note.text.starts_with("$x$\n"));
    }

    #[test]
    fn printing_or_leaving_takes_what_is_in_the_form() {
        let mut h = H::new("Then $x$ holds.");
        h.click_at(over(&h, FieldKey::body(0)));
        h.frame(Vec::new());
        h.typed("^2");
        assert!(crate::notes::editor::settled(&h.ed));
        crate::notes::editor::finish_form(&mut h.ed);
        assert!(!crate::notes::editor::settled(&h.ed));
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert!(crate::notes::editor::settled(&h.ed));
        assert_eq!(h.note.text, "Then $x^{2}$ holds.");
    }

    #[test]
    fn an_input_methods_enter_leaves_the_form_open() {
        let mut h = H::new("Then $x$ holds.");
        h.click_at(over(&h, FieldKey::body(0)));
        h.frame(Vec::new());
        h.frame(vec![Event::Ime(egui::ImeEvent::Preedit { text: "k".into(), active_range_chars: None })]);
        h.key(Modifiers::NONE, Key::Enter);
        h.frame(vec![Event::Ime(egui::ImeEvent::Commit("k".into()))]);
        assert!(h.ed.rich.equation.is_some());
        h.key(Modifiers::NONE, Key::Enter);
        h.frame(Vec::new());
        assert!(h.ed.rich.equation.is_none());
    }

    #[test]
    fn giving_up_leaves_an_empty_equation_that_was_there() {
        let mut h = H::new("a\n$$\n$$\nb");
        h.ed.rich.set_sel(Sel::block(1));
        tool(&mut h);
        h.key(Modifiers::NONE, Key::Escape);
        h.frame(Vec::new());
        assert!(h.ed.rich.equation.is_none());
        assert_eq!(h.note.text, "a\n$$\n$$\nb");
    }

    /// Random keys in a note with equations: what is written always reads
    /// as it shows, and equations not touched stay.
    #[test]
    fn random_editing_keeps_the_note_and_what_shows_the_same() {
        let mut seed = 7u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for _ in 0..12 {
            let mut h = H::new("cost $5, $x$ and $\\frac12$**b**\n$$\ny^2\n$$\n- item $z_1$\n\n$$w$$");
            for _ in 0..60 {
                match next(12) {
                    0 => h.key(Modifiers::NONE, Key::Backspace),
                    1 => h.key(Modifiers::NONE, Key::Delete),
                    2 => h.key(Modifiers::NONE, Key::Enter),
                    3 => h.key(Modifiers::SHIFT, Key::ArrowLeft),
                    4 | 5 => h.key(Modifiers::NONE, Key::ArrowLeft),
                    6 => h.key(Modifiers::NONE, Key::ArrowUp),
                    7 => h.key(Modifiers::NONE, Key::ArrowRight),
                    8 => h.key(Modifiers::COMMAND, Key::Z),
                    9 => h.key(Modifiers::NONE, Key::Escape),
                    _ => h.typed(["$", "x", "5", " ", "\\", "^", "{", "*", "a+b"][next(9)]),
                }
                if h.ed.rich.equation.is_none() {
                    let f = h.f();
                    assert_eq!(f.doc.src, h.note.text);
                    if let Focus::Field(key) = f.sel.focus {
                        assert_eq!(f.content.text, Doc::parse(&h.note.text).rich(key).content.text);
                    }
                }
            }
        }
    }
}
