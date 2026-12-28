//! Clicks that are over before the window sees them.
//!
//! Tapping a trackpad presses and lets go at almost the same moment, and in
//! a slow frame any click can: both then reach egui in one frame. It finds
//! what was clicked by where the pointer is at the end of that frame, which
//! may be somewhere else by then, and says that nothing is held, so what
//! reacts to the press (the note editor's caret) never sees it. The same
//! goes for letting go and pressing again somewhere else.
//! [`Clicks::prepare`] rewrites the input before egui reads it: no frame
//! has more than one press or release. What came after it waits for the
//! next one, which is drawn at once, so every click looks like a slow one.
//!
//! A press that would take the keyboard from typing that isn't written yet
//! can be held back too, with all that came after it.

use eframe::egui::{self, Event, Pos2, RawInput};

/// What waits for the next frame, in the order it came, with when it did.
#[derive(Default)]
pub struct Clicks(Vec<(Option<f64>, Event)>);

impl Clicks {
    /// Next to nothing to do in a frame without a click. `hold` is asked
    /// about a press that comes next: where it is, and whether something was
    /// typed before it in this frame. To hold it back for a frame it returns
    /// whether text asked of the clipboard goes ahead of it.
    pub fn prepare(&mut self, ctx: &egui::Context, input: &mut RawInput, hold: impl FnOnce(Pos2, bool) -> Option<bool>) {
        // A window that closes may have no next frame.
        let closing = input.viewport().close_requested();
        let is_button = |e: &Event| matches!(e, Event::PointerButton { .. });
        let types = |e: &Event| matches!(e, Event::Text(_) | Event::Key { pressed: true, .. } | Event::Paste(_) | Event::Cut | Event::Ime(_));
        let mut typed = false;
        let next = self.0.iter().map(|(_, e)| e).chain(&input.events).find(|e| {
            typed |= types(e);
            is_button(e)
        });
        let held = match next {
            Some(&Event::PointerButton { pos, pressed: true, .. }) if !closing => hold(pos, typed),
            _ => None,
        };
        if let Some(answer) = held {
            self.hold(ctx, input, answer);
            return;
        }
        if self.0.is_empty() && (closing || input.events.iter().filter(|e| is_button(e)).count() < 2) {
            return;
        }
        self.0.extend(input.events.drain(..).map(|e| (input.time, e)));
        let end = self.0.iter().position(|(_, e)| is_button(e) && !closing);
        if let Some(&(time, Event::PointerButton { modifiers, .. })) = end.map(|i| &self.0[i]) {
            // It takes place when it came, with the keys held then: slow
            // frames don't make a long press of a click, or two clicks of a
            // double click.
            (input.time, input.modifiers) = (time, modifiers);
        }
        let end = end.map_or(self.0.len(), |i| i + 1);
        input.events = self.0.drain(..end).map(|(_, e)| e).collect();
        if !self.0.is_empty() {
            ctx.request_repaint();
        }
    }

    /// Leave this frame what came before the next press, and with `answer`
    /// the clipboard's text.
    fn hold(&mut self, ctx: &egui::Context, input: &mut RawInput, answer: bool) {
        let mut events = std::mem::take(&mut input.events);
        let paste = events.iter().position(|e| answer && matches!(e, Event::Paste(_))).map(|at| events.remove(at));
        self.0.extend(events.into_iter().map(|e| (input.time, e)));
        let end = self.0.iter().position(|(_, e)| matches!(e, Event::PointerButton { .. })).unwrap_or(self.0.len());
        input.events = paste.into_iter().chain(self.0.drain(..end).map(|(_, e)| e)).collect();
        if let Some(&(time, Event::PointerButton { modifiers, .. })) = self.0.first() {
            // Time stands still until the press takes place, when it came:
            // it never goes back, and clicks stay as far apart as they were.
            // Keys let go of since are held until then too, which tells how
            // a paste was made.
            (input.time, input.modifiers) = (time, modifiers);
        }
        ctx.request_repaint();
    }

    #[cfg(test)]
    pub fn waiting(&self) -> bool {
        !self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2, Key, Modifiers, PointerButton, Rect, Sense, ViewportEvent};

    /// Two buttons side by side, 100 points wide each. Sends `events` and
    /// draws until nothing waits, `took` seconds for each frame. Returns
    /// what each frame saw: the button that is held or was clicked, and where.
    fn seen_at(took: f64, batches: Vec<Vec<Event>>) -> Vec<String> {
        let (ctx, mut clicks) = (egui::Context::default(), Clicks::default());
        let mut seen = Vec::new();
        let mut batches = std::iter::once(Vec::new()).chain(batches);
        for i in 0.. {
            let batch = batches.next();
            if batch.is_none() && !clicks.waiting() {
                break;
            }
            let mut input = RawInput { time: Some(f64::from(i) * took), events: batch.unwrap_or_default(), ..Default::default() };
            clicks.prepare(&ctx, &mut input, |_, _| None);
            let mut frame = String::new();
            let out = ctx.run_ui(input, |ui| {
                for (i, name) in ["a", "b"].into_iter().enumerate() {
                    let rect = Rect::from_min_size(pos2(i as f32 * 100.0, 0.0), vec2(100.0, 100.0));
                    let r = ui.interact(rect, egui::Id::new(name), Sense::click_and_drag());
                    let state = if r.is_pointer_button_down_on() {
                        "holds"
                    } else if r.double_clicked() {
                        "double-clicks"
                    } else if r.clicked() {
                        "clicks"
                    } else if r.secondary_clicked() {
                        "right-clicks"
                    } else {
                        continue;
                    };
                    let at = r.interact_pointer_pos().unwrap();
                    frame += &format!("{state} {name} at {} ", at.x);
                }
            });
            if clicks.waiting() {
                let next = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
                assert!(next.is_zero(), "the rest of the click is drawn at once");
            }
            seen.push(frame.trim_end().to_owned());
        }
        seen.remove(0);
        seen
    }

    fn seen(batches: Vec<Vec<Event>>) -> Vec<String> {
        seen_at(1.0 / 60.0, batches)
    }

    fn button(x: f32, button: PointerButton, pressed: bool) -> Event {
        Event::PointerButton { pos: pos2(x, 50.0), button, pressed, modifiers: Modifiers::NONE }
    }

    fn press(x: f32) -> Event {
        button(x, PointerButton::Primary, true)
    }

    fn release(x: f32) -> Event {
        button(x, PointerButton::Primary, false)
    }

    fn click(x: f32) -> Vec<Event> {
        vec![press(x), release(x)]
    }

    fn moved(x: f32) -> Event {
        Event::PointerMoved(Pos2::new(x, 50.0))
    }

    #[test]
    fn a_click_within_one_frame_is_seen_as_a_press_and_a_release() {
        assert_eq!(seen(vec![click(20.0)]), ["holds a at 20", "clicks a at 20"]);
        // The same as one that came in two frames.
        assert_eq!(seen(vec![vec![press(20.0)], vec![release(20.0)]]), ["holds a at 20", "clicks a at 20"]);
        let secondary = [true, false].map(|p| button(20.0, PointerButton::Secondary, p)).to_vec();
        assert_eq!(seen(vec![secondary]), ["holds a at 20", "right-clicks a at 20"]);
        // Two of them are a double click, and what came meanwhile waits.
        let twice = [click(20.0), click(20.0)].concat();
        let all = ["holds a at 20", "clicks a at 20", "holds a at 20", "double-clicks a at 20", "holds b at 130", "clicks b at 130"];
        assert_eq!(seen(vec![twice.clone(), click(130.0)]), all);
        assert_eq!(seen(vec![[twice, click(130.0)].concat()]), all);
        // Letting go and pressing somewhere else.
        assert_eq!(seen(vec![vec![press(20.0)], vec![release(20.0), press(130.0)]]), ["holds a at 20", "clicks a at 20", "holds b at 130"]);
        // A press that is still held is left as it is.
        assert_eq!(seen(vec![vec![press(20.0), moved(22.0)]]), ["holds a at 22"]);
    }

    #[test]
    fn a_click_counts_where_it_was_and_not_where_the_pointer_went() {
        let batch = [click(20.0), vec![moved(150.0)]].concat();
        assert_eq!(seen(vec![batch]), ["holds a at 20", "clicks a at 20", ""]);
    }

    #[test]
    fn slow_frames_do_not_change_what_a_click_is() {
        let twice = [click(20.0), click(20.0)].concat();
        assert_eq!(seen_at(0.9, vec![twice]), ["holds a at 20", "clicks a at 20", "holds a at 20", "double-clicks a at 20"]);
        // Two clicks well apart are two, though the second waits.
        let apart = seen_at(0.9, vec![click(20.0), click(20.0)]);
        assert_eq!(apart, ["holds a at 20", "clicks a at 20", "holds a at 20", "clicks a at 20"]);
    }

    #[test]
    fn a_click_has_the_keys_held_when_it_was_made() {
        let (ctx, mut clicks) = (egui::Context::default(), Clicks::default());
        let mut frame = |events, modifiers| {
            let mut input = RawInput { events, modifiers, ..Default::default() };
            clicks.prepare(&ctx, &mut input, |_, _| None);
            (input.events, input.modifiers)
        };
        let button = |pressed| Event::PointerButton { pos: Pos2::ZERO, button: PointerButton::Primary, pressed, modifiers: Modifiers::CTRL };
        let up = Event::Key { key: Key::ControlLeft, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE };
        // Let go of right after the click, or before the next frame.
        assert_eq!(frame(vec![button(true), button(false), up.clone()], Modifiers::NONE), (vec![button(true)], Modifiers::CTRL));
        assert_eq!(frame(vec![Event::Copy], Modifiers::NONE), (vec![button(false)], Modifiers::CTRL));
        assert_eq!(frame(vec![Event::Cut], Modifiers::SHIFT), (vec![up, Event::Copy, Event::Cut], Modifiers::SHIFT));
        assert_eq!(frame(Vec::new(), Modifiers::NONE), (Vec::new(), Modifiers::NONE));
    }

    #[test]
    fn a_press_held_back_keeps_what_came_after_it() {
        let (ctx, mut clicks) = (egui::Context::default(), Clicks::default());
        let mut frame = |time: f64, events: Vec<Event>, held: Option<bool>| {
            let mut input = RawInput { time: Some(time), events, ..Default::default() };
            let mut asked = None;
            clicks.prepare(&ctx, &mut input, |pos, typed| {
                asked = Some((pos.x, typed));
                held
            });
            (input.events, input.time.unwrap(), asked)
        };
        let text = |t: &str| Event::Text(t.into());
        let paste = || Event::Paste("p".into());
        let batch = vec![text("a"), press(20.0), text("b"), release(20.0), paste()];
        assert_eq!(frame(1.0, batch, Some(false)), (vec![text("a")], 1.0, Some((20.0, true))));
        // The clipboard's answer goes ahead only if it is asked for.
        assert_eq!(frame(2.0, vec![paste()], Some(true)), (vec![paste()], 1.0, Some((20.0, false))));
        assert_eq!(frame(3.0, vec![text("c")], None), (vec![press(20.0)], 1.0, Some((20.0, false))));
        assert_eq!(frame(4.0, vec![], None), (vec![text("b"), release(20.0)], 1.0, None));
        assert_eq!(frame(5.0, vec![], None), (vec![paste(), text("c")], 5.0, None));
        // What came before a press has the keys held then.
        let pos = pos2(20.0, 50.0);
        let shifted = Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::SHIFT };
        let up = Event::Key { key: Key::ShiftLeft, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE };
        let mut input = RawInput { events: vec![paste(), shifted, up], ..Default::default() };
        Clicks::default().prepare(&ctx, &mut input, |_, _| Some(false));
        assert_eq!((input.events, input.modifiers), (vec![paste()], Modifiers::SHIFT));
        // Two clicks held back together are as far apart as they were made.
        assert_eq!(frame(6.0, vec![press(20.0)], Some(false)), (vec![], 6.0, Some((20.0, false))));
        assert_eq!(frame(6.1, vec![release(20.0)], Some(false)), (vec![], 6.0, Some((20.0, false))));
        assert_eq!(frame(6.9, click(20.0), Some(false)), (vec![], 6.0, Some((20.0, false))));
        let times: Vec<f64> = (0..4).map(|i| frame(7.0 + f64::from(i), vec![], None).1).collect();
        assert_eq!(times, [6.0, 6.1, 6.9, 6.9]);
    }

    #[test]
    fn nothing_waits_when_the_window_closes() {
        let (ctx, mut clicks) = (egui::Context::default(), Clicks::default());
        let typed = [click(20.0), vec![Event::Text("a".into())]].concat();
        let mut frame = |events: &[Event], close: bool| {
            let mut input = RawInput { events: events.to_vec(), ..Default::default() };
            if close {
                input.viewports.get_mut(&input.viewport_id).unwrap().events.push(ViewportEvent::Close);
            }
            clicks.prepare(&ctx, &mut input, |_, _| None);
            input.events
        };
        assert_eq!(frame(&typed, true), typed);
        assert_eq!(frame(&typed, false), typed[..1]);
        assert_eq!(frame(&[Event::Copy], true), [&typed[1..], &[Event::Copy]].concat());
        assert!(frame(&[], false).is_empty());
    }
}
