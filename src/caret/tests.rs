use super::*;
use eframe::egui::{Context, Key, Modifiers, PointerButton, RawInput, Shape as Painted};

fn font() -> FontId {
    theme::note(16.0)
}

fn context() -> Context {
    let ctx = Context::default();
    ctx.set_fonts(theme::builtin_fonts());
    ctx
}

/// A frame at `time`, and how soon it asks for the next one.
fn frame(ctx: &Context, time: f64, events: Vec<Event>, add: impl FnMut(&mut egui::Ui)) -> (egui::FullOutput, f64) {
    let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(600.0, 400.0));
    let raw = RawInput { screen_rect: Some(screen), time: Some(time), focused: true, events, ..Default::default() };
    let out = ctx.run_ui(raw, add);
    let wake = out.viewport_output.values().map(|v| v.repaint_delay.as_secs_f64()).fold(f64::INFINITY, f64::min);
    (out, wake)
}

/// The caret of a note editor among what a frame drew, if it drew one itself.
pub(crate) fn shown(ctx: &Context, shapes: &[egui::epaint::ClippedShape]) -> Option<Rect> {
    let color = ctx.global_style().visuals.text_cursor.stroke.color;
    shapes.iter().find_map(|s| match &s.shape {
        Painted::Rect(r) if r.fill == color => Some(r.rect),
        _ => None,
    })
}

fn look(shape: Shape) -> Look {
    Look { shape, height: 100.0, at: None }
}

/// The caret painted over `text` at char `at`: its rectangle, the letters
/// drawn on it and the text's galley.
fn drawn(text: &str, at: usize, look: Look) -> (Rect, Vec<Arc<Galley>>, Arc<Galley>) {
    let ctx = context();
    let mut laid = None;
    let mut run = || {
        frame(&ctx, 0.0, vec![], |ui| {
            ui.visuals_mut().text_cursor.blink = false;
            let galley = ui.painter().layout_no_wrap(text.to_owned(), font(), Color32::WHITE);
            paint(ui, look, &galley, egui::pos2(20.0, 20.0), CCursor::new(at), &font());
            laid = Some(galley);
        })
        .0
    };
    run();
    let out = run();
    let mut rects = Vec::new();
    let mut letters = Vec::new();
    for s in out.shapes {
        match s.shape {
            Painted::Rect(r) => rects.push(r.rect),
            Painted::Text(t) => letters.push(t.galley),
            _ => {}
        }
    }
    assert_eq!(rects.len(), 1, "{text:?} at {at}");
    (rects[0].translate(egui::vec2(-20.0, -20.0)), letters, laid.expect("laid out"))
}

#[test]
fn a_block_covers_the_letter_and_draws_it_again() {
    let (rect, letters, galley) = drawn("quick", 1, look(Shape::Block));
    let u = &galley.rows[0].glyphs[1];
    assert!((rect.left() - u.pos.x).abs() <= 1.0 && (rect.width() - u.advance_width).abs() <= 1.0, "{rect:?}");
    assert!((rect.height() - u.font_height).abs() <= 1.0, "{rect:?}");
    // The letter itself, exactly where it was, in one colour that reads on it.
    let [over] = &letters[..] else { panic!("{} texts", letters.len()) };
    let mesh = &over.rows[0].visuals.mesh;
    let was = &galley.rows[0].visuals.mesh;
    let from = u.first_vertex as usize;
    for v in &was.vertices[from..from + 4] {
        assert!(mesh.vertices.iter().any(|w| w.pos == v.pos && w.uv == v.uv), "the u is drawn again");
    }
    let color = mesh.vertices[0].color;
    assert!(color == Color32::BLACK || color == Color32::WHITE);
    assert!(mesh.vertices.iter().all(|v| v.color == color));
}

#[test]
fn a_block_is_a_letter_wide_where_there_is_no_letter() {
    let n = drawn("n", 0, look(Shape::Block)).0.width();
    // An empty note, an empty line, past the end of one, and on a tab.
    for (text, at) in [("", 0), ("one\n\ntwo", 4), ("one", 3), ("one\ntwo", 3), ("one\r\ntwo", 3), ("\ttwo", 0)] {
        let (rect, letters, _) = drawn(text, at, look(Shape::Block));
        assert!((rect.width() - n).abs() <= 1.0, "{text:?}: {rect:?} beside {n}");
        assert!(letters.is_empty(), "{text:?} has no letter there");
    }
    // Further than the text reaches is its end.
    assert_eq!(drawn("one", 99, look(Shape::Block)).0, drawn("one", 3, look(Shape::Block)).0);
}

#[test]
fn a_block_covers_a_whole_character() {
    // However many parts it has.
    let long = format!("{}\u{1f466}", "\u{1f469}\u{200d}".repeat(12));
    let (rect, _, galley) = drawn(&format!("né {long}a"), 3, look(Shape::Block));
    let (from, a) = (&galley.rows[0].glyphs[3], galley.rows[0].glyphs.last().unwrap());
    assert!((rect.left() - from.pos.x).abs() <= 1.0 && (rect.right() - a.pos.x).abs() <= 1.0, "{rect:?} up to {}", a.pos.x);
    // An accent of its own belongs to the letter before it.
    let (rect, ..) = drawn("e\u{301}a", 0, look(Shape::Block));
    let (plain, ..) = drawn("ea", 0, look(Shape::Block));
    assert!((rect.width() - plain.width()).abs() <= 1.5, "{rect:?} and {plain:?}");
}

#[test]
fn each_shape_has_its_place_and_size() {
    let row = drawn("on", 1, look(Shape::Block)).2.rows[0].rect();
    let (line, letters, galley) = drawn("on", 1, look(Shape::Line));
    let x = galley.rows[0].glyphs[1].pos.x;
    assert!(line.left() < x && line.right() > x && line.width() <= THIN, "between the letters: {line:?}, {x}");
    assert!(line.height() >= row.height() && letters.is_empty());
    let (under, ..) = drawn("on", 1, look(Shape::Underline));
    assert!(under.height() <= 3.0 && (under.bottom() - row.bottom()).abs() <= 1.0, "{under:?} under {row:?}");
    // Half as tall, about the same middle. An underline has no height to change.
    let half = |shape| drawn("on", 1, Look { height: 50.0, ..look(shape) }).0;
    assert!((half(Shape::Block).height() - row.height() / 2.0).abs() <= 1.0);
    assert!((half(Shape::Block).center().y - row.center().y).abs() <= 1.0);
    assert!(half(Shape::Line).height() < line.height() * 0.6);
    assert_eq!(half(Shape::Underline), under);
}

#[test]
fn a_thick_line_keeps_its_letters_readable() {
    let ctx = context();
    let (out, _) = frame(&ctx, 0.0, vec![], |ui| {
        ui.visuals_mut().text_cursor.blink = false;
        ui.visuals_mut().text_cursor.stroke.width = 6.0;
        let galley = ui.painter().layout_no_wrap("on".to_owned(), font(), Color32::WHITE);
        paint(ui, look(Shape::Line), &galley, egui::pos2(20.0, 20.0), CCursor::new(1), &font());
    });
    assert!(out.shapes.iter().any(|s| matches!(&s.shape, Painted::Text(_))), "the n shows through");
}

#[test]
fn the_colour_can_always_be_found_on_the_page() {
    for t in theme::THEMES {
        let c = t.colors;
        for (color, custom) in [("accent", ""), ("text", ""), ("custom", "#ffffff"), ("custom", "#000000"), ("custom", "#808080"), ("custom", "nonsense")] {
            let s = CaretSettings { color: color.into(), custom: custom.into(), ..Default::default() };
            let shown = style(&s, &c).stroke.color;
            for on in [c.base, c.field] {
                assert!(widgets::text_contrast(shown, on).abs() >= VISIBLE, "{} {color} {custom}", t.name);
            }
            // And a letter can be read on it.
            assert!(widgets::text_contrast(widgets::contrast_text(shown), shown).abs() >= 45.0, "{} {color} {custom}", t.name);
        }
        // A choice that shows is kept as it is.
        let accent = style(&CaretSettings::default(), &c).stroke.color;
        assert_eq!(accent, c.accent, "{}", t.name);
    }
    // Text fields of a colour far from the page's, made in Advanced colours.
    let grey = Color32::from_gray(128);
    let c = theme::Colors { base: Color32::BLACK, field: grey, text: Color32::WHITE, ..theme::THEMES[1].colors };
    let s = CaretSettings { color: "custom".into(), custom: "#808080".into(), ..Default::default() };
    assert_eq!(style(&s, &c).stroke.color, c.text);
}

#[test]
fn unknown_and_extreme_values_fall_back() {
    let s: CaretSettings = serde_json::from_str(r#"{"shape": "beam of light", "color": "plaid", "thickness": 900, "period": 0, "height": 255}"#).unwrap();
    assert_eq!((s.shape(), s.tint()), (Shape::Line, Tint::Accent));
    let style = style(&s, &theme::THEMES[0].colors);
    assert_eq!(style.stroke.width, *THICKNESS.end());
    assert!(style.on_duration >= *PERIOD.start() / 2.0);
    assert_eq!(Look::of(&s, None).height, f32::from(*HEIGHT.end()));
    let bad = CaretSettings { thickness: f32::NAN, period: f32::INFINITY, ..Default::default() };
    let style = super::style(&bad, &theme::THEMES[0].colors);
    assert_eq!((style.stroke.width, style.on_duration), (2.0, 0.5));
    for shape in Shape::ALL {
        assert_eq!(Shape::from_id(shape.id()), shape);
    }
    for tint in Tint::ALL {
        assert_eq!(Tint::from_id(tint.id()), tint);
    }
}

/// A focused text field in a window whose app runs [`tick`], as `field` with
/// `look` draws it (or as egui does, without one).
struct Typing {
    ctx: Context,
    text: String,
    look: Option<Look>,
    blink: bool,
}

impl Typing {
    fn new(look: Option<Look>, blink: bool) -> Self {
        let ctx = context();
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            ctx.style_mut_of(theme, |s| s.visuals.text_cursor = style(&CaretSettings { blink, ..Default::default() }, &theme::THEMES[1].colors));
        }
        let mut t = Self { ctx, text: "one two".into(), look, blink };
        t.frame(0.0, vec![]);
        t.ctx.memory_mut(|m| m.request_focus(egui::Id::new("typing")));
        t
    }

    /// Whether the caret shows at `time`, and how soon the next frame is due.
    fn frame(&mut self, time: f64, events: Vec<Event>) -> (bool, f64) {
        let Self { ctx, text, look, blink } = self;
        let caret = style(&CaretSettings::default(), &theme::THEMES[1].colors).stroke.color;
        let (out, wake) = frame(ctx, time, events, |ui| {
            tick(ui.ctx(), *blink);
            field(ui, *look, &font(), |ui| egui::TextEdit::multiline(text).id(egui::Id::new("typing")).font(font()).show(ui));
        });
        let shown = out.shapes.iter().any(|s| match &s.shape {
            Painted::Rect(r) => r.fill == caret,
            Painted::LineSegment { stroke, .. } => stroke.color == caret,
            _ => false,
        });
        (shown, wake)
    }

    /// Frames as the window would run them, from `from` until `until`: when
    /// each ran, and whether the caret showed in it.
    fn run(&mut self, from: f64, until: f64) -> Vec<(f64, bool)> {
        let (mut time, mut out) = (from, Vec::new());
        while time < until && out.len() < 500 {
            let (shown, wake) = self.frame(time, vec![]);
            out.push((time, shown));
            // As egui asks (a frame of its own after `request_repaint`).
            time += wake.max(1.0 / 60.0);
        }
        out
    }
}

fn press(key: Key) -> Event {
    Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }
}

#[test]
fn an_idle_window_stops_waking_for_the_caret() {
    // The note editors' caret, a frame for each change. egui's own in every
    // other field wakes early and takes up to three.
    for (look, most) in [(Some(look(Shape::Block)), 26), (None, 70)] {
        let mut t = Typing::new(look, true);
        t.frame(1.0, vec![press(Key::ArrowRight)]);
        t.frame(1.02, vec![]);
        let frames = t.run(1.04, 600.0);
        // Two changes a second until it stops, then nothing for ten minutes.
        assert!((18..=most).contains(&frames.len()), "{look:?}: {} frames", frames.len());
        let (last, shown) = *frames.last().unwrap();
        assert!(shown, "{look:?}: it stays on");
        assert!((10.0..13.0).contains(&last), "{look:?}: stopped at {last}");
        assert!(frames.iter().any(|(_, shown)| !shown) && frames.iter().any(|(_, shown)| *shown), "{look:?} blinked");

        // A key starts it again, from on; so does a click.
        for (at, event) in [
            (700.0, press(Key::ArrowLeft)),
            (800.0, Event::PointerButton { pos: egui::pos2(20.0, 20.0), button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }),
        ] {
            assert!(t.frame(at, vec![event]).0);
            let again = t.run(at + 0.02, at + 60.0);
            assert!((18..=most).contains(&again.len()), "{look:?}: {} frames after {at}", again.len());
            assert!(again.iter().any(|(_, shown)| !shown), "{look:?} blinks again");
        }
    }
}

#[test]
fn without_blinking_nothing_wakes_the_window() {
    for look in [Some(look(Shape::Line)), None] {
        let mut t = Typing::new(look, false);
        t.frame(1.0, vec![press(Key::ArrowRight)]);
        let frames = t.run(1.02, 600.0);
        assert!(frames.len() <= 3, "{look:?}: {} frames", frames.len());
        assert!(frames.iter().all(|(_, shown)| *shown));
    }
}

#[test]
fn the_caret_stays_on_while_typing() {
    let mut t = Typing::new(Some(look(Shape::Block)), true);
    for i in 0..40 {
        let (shown, _) = t.frame(1.0 + f64::from(i) * 0.3, vec![Event::Text("a".into())]);
        assert!(shown, "after {i} letters");
    }
}

#[test]
fn only_a_window_with_the_keyboard_shows_a_caret() {
    let ctx = context();
    let raw = RawInput { focused: false, time: Some(0.0), ..Default::default() };
    let out = ctx.run_ui(raw, |ui| {
        let galley = ui.painter().layout_no_wrap("on".to_owned(), font(), Color32::WHITE);
        paint(ui, look(Shape::Block), &galley, Pos2::ZERO, CCursor::new(0), &font());
    });
    assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Painted::Rect(_))));
}
