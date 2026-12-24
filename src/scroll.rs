//! How far and how smoothly a mouse wheel or a trackpad scrolls
//! (Settings > General > Scrolling).
//!
//! egui already glides: it spreads a wheel's notch over about a tenth of a
//! second, and passes on small steps at once, since a trackpad sends many of
//! them with momentum of its own and more smoothing would only make it lag.
//! [`Scrolling::prepare`] rewrites the input before egui reads it and adds
//! what egui has no option for: a speed for each of the two, and a wheel
//! that jumps instead of gliding, which also saves the redraws of the glide.
//! Everything that scrolls follows, with nothing to do where it is drawn.
//!
//! What zooms (with Ctrl/⌘ held) keeps its size and pace.

use eframe::egui::{self, Event, Modifiers, MouseWheelUnit, RawInput, TouchPhase, Vec2};

use crate::model::Settings;

/// egui moves at once by steps shorter than 8 points, and glides over longer
/// ones that aren't part of a gesture.
const STEP: f32 = 7.5;
/// How soon after a part of a notch a whole one still comes from the same
/// swipe of a trackpad, in seconds.
const SWIPE: f64 = 0.2;

/// What has to be remembered from one frame to the next.
#[derive(Default)]
pub struct Scrolling {
    /// Fingers are scrolling on a trackpad, or its momentum is running.
    gesture: bool,
    /// The keys held in this gesture so far. As in egui, letting go of
    /// Ctrl/⌘ halfway doesn't turn a zoom into scrolling.
    held: Modifiers,
    /// When a part of a notch last came.
    part_at: Option<f64>,
}

/// What the wheel and the trackpad did in this frame, for a view that zooms
/// with the one and moves with the other. Take it, as egui can draw a frame
/// twice.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Turned {
    /// Notches of a wheel as they came, whatever its speed.
    pub notches: f32,
    /// How far a trackpad moved, at its speed.
    pub moved: Vec2,
}

impl Scrolling {
    /// Applies the settings to the scrolling in `input`. Next to nothing to
    /// do in a frame without any.
    pub fn prepare(&mut self, ctx: &egui::Context, input: &mut RawInput, settings: &Settings) -> Turned {
        let mut turned = Turned::default();
        if !input.events.iter().any(|e| matches!(e, Event::MouseWheel { .. })) {
            return turned;
        }
        let now = input.time.unwrap_or_default();
        let (notch, zoom) = ctx.options(|o| (o.input_options.line_scroll_speed, o.input_options.zoom_modifier));
        let mut events = Vec::with_capacity(input.events.len() + 8);
        for event in input.events.drain(..) {
            let Event::MouseWheel { unit, delta, phase, modifiers } = event else {
                events.push(event);
                continue;
            };
            if phase == TouchPhase::Start || !self.gesture {
                self.held = Modifiers::NONE;
            }
            self.held |= modifiers;
            match phase {
                TouchPhase::Start => self.gesture = true,
                TouchPhase::Move => {}
                TouchPhase::End | TouchPhase::Cancel => self.gesture = false,
            }
            if self.held.matches_any(zoom) {
                // With the keys of the whole gesture: each event tells that
                // it zooms (`notes::ui::zoom` reads them one by one).
                events.push(Event::MouseWheel { unit, delta, phase, modifiers: self.held });
                continue;
            }
            // Only a trackpad has gestures. Wayland's first movement comes
            // with the start of one, which egui doesn't scroll by.
            let edge = phase != TouchPhase::Move;
            let trackpad = edge || self.is_trackpad(unit, delta, now);
            if unit == MouseWheelUnit::Line {
                turned.notches += delta.y;
            }
            let delta = delta * settings.scroll_speed(trackpad);
            let points = match unit {
                MouseWheelUnit::Point => delta,
                MouseWheelUnit::Line => delta * notch,
                MouseWheelUnit::Page => delta * ctx.content_rect().height(),
            };
            if unit == MouseWheelUnit::Point {
                turned.moved += points;
            }
            if edge || self.gesture || (settings.wheel_glides() && !trackpad) {
                events.push(Event::MouseWheel { unit, delta, phase, modifiers });
                continue;
            }
            // Both directions count together, as Shift and Alt add them up. The
            // limit is far beyond any screen.
            let steps = ((points.x.abs() + points.y.abs()) / STEP).ceil().clamp(1.0, 2000.0);
            let step = Event::MouseWheel { unit: MouseWheelUnit::Point, delta: points / steps, phase, modifiers };
            events.extend(std::iter::repeat_n(step, steps as usize));
        }
        input.events = events;
        turned
    }

    /// Whether a trackpad scrolled rather than a mouse wheel.
    ///
    /// * macOS says when a trackpad's gesture starts and ends; outside one it
    ///   is a mouse that counts in points. Its wheels send parts of a notch
    ///   too, as the system speeds them up and slows them down.
    /// * Wayland counts wheels in notches and trackpads in points, and can
    ///   leave out the start of a gesture.
    /// * Windows and X11 count everything in notches, but only a trackpad (or
    ///   a wheel that turns without clicks, and is as smooth) sends parts of
    ///   one. Now and then such a part happens to be whole.
    fn is_trackpad(&mut self, unit: MouseWheelUnit, delta: Vec2, now: f64) -> bool {
        let mac = cfg!(target_os = "macos");
        match unit {
            MouseWheelUnit::Point => self.gesture || !mac,
            MouseWheelUnit::Line if !mac => {
                if [delta.x, delta.y].iter().any(|d| (d - d.round()).abs() > 1e-3) {
                    self.part_at = Some(now);
                }
                self.part_at.is_some_and(|at| now - at < SWIPE)
            }
            MouseWheelUnit::Line | MouseWheelUnit::Page => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f64 = 1.0 / 60.0;

    /// A window with one long page under the pointer, drawn at 60 frames a
    /// second for as long as egui asks for more.
    struct Page {
        ctx: egui::Context,
        scrolling: Scrolling,
        settings: Settings,
        time: f64,
        offset: f32,
        zoom: f32,
        /// How far the last frame's events zoom, one by one.
        zooming: f32,
        turned: Turned,
    }

    impl Page {
        fn new(settings: Settings) -> Self {
            let mut page = Page { ctx: egui::Context::default(), scrolling: Scrolling::default(), settings, time: 0.0, offset: 0.0, zoom: 1.0, zooming: 1.0, turned: Turned::default() };
            // Until the scroll bar has faded in.
            page.settle(vec![Event::PointerMoved(egui::pos2(200.0, 200.0))]);
            page.settle(Vec::new());
            page
        }

        /// Draws one frame; returns whether egui wants the next at once.
        fn frame(&mut self, events: Vec<Event>) -> bool {
            self.time += DT;
            let mut input = RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 400.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            self.turned = self.scrolling.prepare(&self.ctx, &mut input, &self.settings);
            let ctx = self.ctx.clone();
            let out = ctx.run_ui(input, |ui| {
                self.zoom *= ui.input(|i| i.zoom_delta());
                self.zooming = crate::notes::ui::zoom::pointer_factor(ui.ctx());
                let area = egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| ui.set_min_height(100_000.0));
                self.offset = area.state.offset.y;
            });
            out.viewport_output[&egui::ViewportId::ROOT].repaint_delay.is_zero()
        }

        /// Sends `events` and draws until nothing moves. Returns how far the
        /// page was after each frame.
        fn settle(&mut self, events: Vec<Event>) -> Vec<f32> {
            let start = self.offset;
            let mut at = Vec::new();
            let mut more = self.frame(events);
            at.push(self.offset - start);
            while more {
                assert!(at.len() < 200, "it never stops redrawing");
                more = self.frame(Vec::new());
                at.push(self.offset - start);
            }
            at
        }
    }

    fn scroll(unit: MouseWheelUnit, y: f32, phase: TouchPhase, modifiers: Modifiers) -> Event {
        Event::MouseWheel { unit, delta: egui::vec2(0.0, y), phase, modifiers }
    }

    /// A notch towards the user, which scrolls down.
    fn notch() -> Event {
        scroll(MouseWheelUnit::Line, -1.0, TouchPhase::Move, Modifiers::NONE)
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.6
    }

    #[test]
    fn a_wheel_glides_unless_turned_off() {
        let mut page = Page::new(Settings::default());
        let glide = page.settle(vec![notch()]);
        assert!(close(*glide.last().unwrap(), 40.0), "{glide:?}");
        assert!(glide[0] > 5.0 && glide[0] < 20.0, "it starts at once and arrives later: {glide:?}");
        assert!(glide.windows(2).all(|w| w[1] >= w[0] - 0.01), "never back: {glide:?}");
        assert!(glide.len() < 16, "about a tenth of a second and no more: {glide:?}");

        for s in [Settings { smooth_scrolling: false, ..Settings::default() }, Settings { reduce_motion: true, ..Settings::default() }] {
            let mut page = Page::new(s);
            let jump = page.settle(vec![notch()]);
            assert!(close(jump[0], 40.0), "{jump:?}");
            assert!(close(*jump.last().unwrap(), 40.0), "and stays: {jump:?}");
            assert!(jump.len() < 6 && jump.len() * 2 < glide.len(), "it saves redraws: {jump:?}");
            // Many at once, and in every frame, all count.
            let before = page.offset;
            for _ in 0..5 {
                page.frame(vec![notch(), notch()]);
            }
            assert!(close(page.offset - before, 400.0), "{}", page.offset - before);
        }
    }

    #[test]
    fn each_device_has_its_own_speed() {
        let s = Settings { wheel_speed: 250.0, trackpad_speed: 50.0, ..Settings::default() };
        let mut page = Page::new(s);
        assert!(close(*page.settle(vec![notch()]).last().unwrap(), 100.0));
        // Points outside a gesture: some mice on macOS; elsewhere a trackpad
        // whose gesture's start was left out (Wayland, after a wheel).
        let points = |y, phase| scroll(MouseWheelUnit::Point, y, phase, Modifiers::NONE);
        let alone = page.settle(vec![points(-140.0, TouchPhase::Move)]);
        let mac = cfg!(target_os = "macos");
        assert!(close(*alone.last().unwrap(), if mac { 350.0 } else { 70.0 }), "{alone:?}");
        assert_eq!(close(alone[0], 70.0), !mac, "{alone:?}");
        // A trackpad moves at once, however fast.
        page.frame(vec![points(0.0, TouchPhase::Start)]);
        let before = page.offset;
        page.frame(vec![points(-60.0, TouchPhase::Move)]);
        assert!(close(page.offset - before, 30.0));
        page.frame(vec![points(-60.0, TouchPhase::Move)]);
        assert!(close(page.offset - before, 60.0));
        page.settle(vec![points(0.0, TouchPhase::End)]);
        assert!(close(page.offset - before, 60.0));
        // And the wheel after it glides again, at its own speed.
        let glide = page.settle(vec![notch()]);
        assert!(glide[0] < 50.0 && close(*glide.last().unwrap(), 100.0), "{glide:?}");
    }

    /// Windows and X11 send a trackpad's scrolling as parts of a notch.
    #[test]
    #[cfg(not(target_os = "macos"))]
    fn parts_of_a_notch_come_from_a_trackpad() {
        let part = |y| scroll(MouseWheelUnit::Line, y, TouchPhase::Move, Modifiers::NONE);
        let mut page = Page::new(Settings::default());
        let mut sent = 0.0;
        for y in [0.05, 0.4, 1.325, 2.75, 0.9, 0.2] {
            let before = page.offset;
            page.frame(vec![part(-y)]);
            sent += y * 40.0;
            assert!(close(page.offset - before, y * 40.0), "{y} lags: {}", page.offset - before);
        }
        page.settle(Vec::new());
        assert!((page.offset - sent).abs() < 0.6);
        page.settings.trackpad_speed = 200.0;
        assert!(close(*page.settle(vec![part(-0.5)]).last().unwrap(), 40.0));
        page.time += SWIPE;
        assert!(close(*page.settle(vec![notch()]).last().unwrap(), 40.0), "the wheel keeps its own speed");
    }

    /// Whatever comes together or right after one another, all of it counts,
    /// each at its own device's speed.
    #[test]
    #[cfg(not(target_os = "macos"))]
    fn nothing_is_lost_between_a_wheel_and_a_trackpad() {
        let line = |y: f32| scroll(MouseWheelUnit::Line, -y, TouchPhase::Move, Modifiers::NONE);
        // A trackpad while a notch still glides.
        let mut page = Page::new(Settings { trackpad_speed: 50.0, ..Settings::default() });
        page.frame(vec![line(1.0)]);
        page.frame(vec![line(0.3)]);
        page.settle(Vec::new());
        assert!(close(page.offset, 46.0), "{}", page.offset);
        // A whole notch in the middle of a swipe is part of it.
        let mut page = Page::new(Settings { wheel_speed: 400.0, trackpad_speed: 25.0, ..Settings::default() });
        page.frame(vec![line(0.4), line(0.7), line(1.0)]);
        assert!(close(page.offset, 21.0), "{}", page.offset);
        page.frame(vec![line(2.0)]);
        assert!(close(page.offset, 41.0), "{}", page.offset);
        // The wheel is itself again once the swipe is over.
        page.time += SWIPE;
        assert!(close(*page.settle(vec![line(1.0)]).last().unwrap(), 160.0));
    }

    #[test]
    fn the_zoom_keys_are_left_alone() {
        let move_by = |unit, y, held| scroll(unit, y, TouchPhase::Move, held);
        let zoomed = |s: Settings| {
            let mut page = Page::new(s);
            for unit in [MouseWheelUnit::Line, MouseWheelUnit::Point] {
                page.settle(vec![move_by(unit, 1.0, Modifiers::COMMAND)]);
            }
            // Let go of halfway through a gesture, it still zooms.
            for (y, phase, held) in [
                (2.0, TouchPhase::Start, Modifiers::COMMAND),
                (9.0, TouchPhase::Move, Modifiers::COMMAND),
                (9.0, TouchPhase::Move, Modifiers::NONE),
                (2.0, TouchPhase::End, Modifiers::NONE),
            ] {
                page.frame(vec![scroll(MouseWheelUnit::Point, y, phase, held)]);
                assert_eq!(page.turned, Turned::default(), "{phase:?}");
                assert!(page.zooming > 1.0, "a note zooms as long, {phase:?}");
            }
            page.settle(Vec::new());
            assert_eq!(page.offset, 0.0);
            // The next one is its own.
            page.frame(vec![move_by(MouseWheelUnit::Line, 1.0, Modifiers::NONE)]);
            assert_eq!((page.turned.notches, page.zooming), (1.0, 1.0));
            page.zoom
        };
        let plain = zoomed(Settings::default());
        assert!(plain > 1.1);
        let fast = Settings { wheel_speed: 400.0, trackpad_speed: 400.0, smooth_scrolling: false, ..Settings::default() };
        assert!((zoomed(fast) - plain).abs() < 1e-3);
    }

    #[test]
    fn a_view_that_zooms_with_the_wheel_gets_its_notches_as_they_came() {
        for smooth_scrolling in [true, false] {
            let mut page = Page::new(Settings { wheel_speed: 300.0, trackpad_speed: 50.0, smooth_scrolling, ..Settings::default() });
            page.frame(vec![notch(), notch()]);
            assert!((page.turned.notches + 2.0).abs() < 1e-4 && page.turned.moved == Vec2::ZERO, "{:?}", page.turned);
            page.frame(vec![scroll(MouseWheelUnit::Point, 0.0, TouchPhase::Start, Modifiers::NONE)]);
            page.frame(vec![scroll(MouseWheelUnit::Point, 30.0, TouchPhase::Move, Modifiers::NONE)]);
            assert_eq!(page.turned, Turned { notches: 0.0, moved: egui::vec2(0.0, 15.0) });
            page.frame(Vec::new());
            assert_eq!(page.turned, Turned::default(), "only in its own frame");
            // Movement that comes with a gesture's start or end counts too.
            for phase in [TouchPhase::End, TouchPhase::Start, TouchPhase::Cancel] {
                page.frame(vec![scroll(MouseWheelUnit::Point, 4.0, phase, Modifiers::NONE)]);
                assert_eq!(page.turned, Turned { notches: 0.0, moved: egui::vec2(0.0, 2.0) }, "{phase:?}");
            }
        }
    }

    #[test]
    fn other_input_keeps_its_place_and_odd_values_do_no_harm() {
        let ctx = egui::Context::default();
        let s = Settings { smooth_scrolling: false, ..Settings::default() };
        let mut scrolling = Scrolling::default();
        let odd = |y| scroll(MouseWheelUnit::Line, y, TouchPhase::Move, Modifiers::NONE);
        let events = vec![Event::Text("a".into()), notch(), odd(f32::NAN), odd(1e30), Event::PointerGone];
        let mut input = RawInput { events, ..Default::default() };
        scrolling.prepare(&ctx, &mut input, &s);
        assert_eq!(input.events.first(), Some(&Event::Text("a".into())));
        assert_eq!(input.events.last(), Some(&Event::PointerGone));
        let steps: Vec<Vec2> = input.events.iter().filter_map(|e| match e { Event::MouseWheel { delta, .. } => Some(*delta), _ => None }).collect();
        assert_eq!(steps.len(), 6 + 2000, "none for the one that is no number");
        assert!(steps.iter().all(|d| d.is_finite()));
    }

    /// egui adds up both directions while Alt (or Shift) is held, which could
    /// make a slanted step long enough to glide.
    #[test]
    fn a_slanted_jump_with_alt_held_does_not_glide() {
        let mut page = Page::new(Settings { smooth_scrolling: false, ..Settings::default() });
        for (modifiers, far) in [(Modifiers::NONE, 40.0), (Modifiers::ALT, 80.0)] {
            let jump = page.settle(vec![Event::MouseWheel { unit: MouseWheelUnit::Line, delta: egui::vec2(-1.0, -1.0), phase: TouchPhase::Move, modifiers }]);
            assert!(close(jump[0], far) && close(*jump.last().unwrap(), far), "{modifiers:?}: {jump:?}");
        }
    }
}
