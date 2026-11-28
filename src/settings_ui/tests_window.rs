use super::*;
use egui::{epaint::Shape, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2};

/// Find controls by what the user can see and click. A scrolled-off label
/// must never count as an available control.
struct Window {
    ctx: egui::Context,
    st: AppState,
    size: Vec2,
    time: f64,
    labels: Vec<(String, Rect)>,
}

impl Window {
    fn new(tag: &str, size: Vec2) -> Self {
        let root = std::env::temp_dir().join(format!("magnetite-settings-ui-{tag}-{}", std::process::id()));
        let mut st = AppState::new(Storage::new(root));
        let ctx = egui::Context::default();
        ctx.set_fonts(theme::fonts(false));
        theme::apply(&ctx, &st.settings);
        st.show_settings = true;
        let mut window = Self {
            ctx,
            st,
            size,
            time: 0.0,
            labels: Vec::new(),
        };
        window.settle();
        window
    }

    fn frame(&mut self, events: Vec<Event>) {
        self.time += 1.0 / 30.0;
        let screen = Rect::from_min_size(Pos2::ZERO, self.size);
        let raw = RawInput {
            screen_rect: Some(screen),
            time: Some(self.time),
            focused: true,
            events,
            ..Default::default()
        };
        let output = self.ctx.run_ui(raw, |ui| show(ui.ctx(), &mut self.st));
        self.labels.clear();
        for painted in &output.shapes {
            collect_labels(&painted.shape, screen.intersect(painted.clip_rect), &mut self.labels);
        }
    }

    fn settle(&mut self) {
        self.frame(Vec::new());
        self.frame(Vec::new());
    }

    fn position(&self, label: &str) -> Pos2 {
        self.labels
            .iter()
            .find(|(text, _)| text == label)
            .map(|(_, rect)| rect.center())
            .unwrap_or_else(|| {
                panic!(
                    "Missing {label:?} at {:?}. Visible labels: {:?}",
                    self.size, self.labels
                )
            })
    }

    fn click(&mut self, at: Pos2) {
        self.frame(vec![Event::PointerMoved(at)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        self.settle();
    }

    fn click_label(&mut self, label: &str) {
        self.click(self.position(label));
    }

    fn scroll_to(&mut self, label: &str) {
        for _ in 0..16 {
            if self.labels.iter().any(|(text, _)| text == label) {
                return;
            }
            self.frame(vec![
                Event::PointerMoved(Pos2::ZERO + self.size * 0.55),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -80.0),
                    phase: egui::TouchPhase::Move,
                    modifiers: Modifiers::NONE,
                },
            ]);
            self.settle();
        }
        self.position(label);
    }

    fn click_row(&mut self, row: &str, control: &str) {
        let y = self.position(row).y;
        let at = self
            .labels
            .iter()
            .find(|(text, rect)| text == control && (y - rect.center().y).abs() < 5.0)
            .unwrap_or_else(|| panic!("Missing {control:?} on {row:?}. Visible labels: {:?}", self.labels))
            .1
            .center();
        self.click(at);
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.st.storage.root);
    }
}

fn collect_labels(shape: &Shape, clip: Rect, labels: &mut Vec<(String, Rect)>) {
    match shape {
        Shape::Text(t) => {
            let rect = t.galley.rect.translate(t.pos.to_vec2());
            if clip.contains(rect.center()) {
                labels.push((t.galley.text().into(), rect));
            }
        }
        Shape::Vec(items) => items.iter().for_each(|s| collect_labels(s, clip, labels)),
        _ => {}
    }
}

#[test]
fn settings_tabs_are_reachable_and_browsing_keeps_preferences_clean() {
    for (tag, size) in [
        ("small", egui::vec2(560.0, 380.0)),
        ("desktop", egui::vec2(1180.0, 760.0)),
    ] {
        let mut window = Window::new(tag, size);
        let before = window.st.settings.clone();
        let general = window.position("General");
        let tasks = window.position("Tasks");
        if tag == "small" {
            assert!((general.y - tasks.y).abs() < 2.0, "compact tabs should share a row");
        } else {
            assert!(tasks.y > general.y + 12.0, "desktop categories should run down the left");
            assert!(window.position("Theme").x > general.x + 50.0);
        }
        for (tab, label) in [
            ("Tasks", "Compact rows"),
            ("Notes", "Formatting toolbar"),
            ("Focus", "Focus session"),
            ("Advanced", "Saving and storage"),
        ] {
            window.click_label(tab);
            window.scroll_to(label);
        }
        // Browsing the pages must not read the archive. Its in-memory view
        // exists only after an explicit click, and is released on tab change.
        let archive_is_loaded = |w: &Window| {
            w.ctx
                .data(|d| d.get_temp::<Arc<ArchiveView>>(temp_id(ARCHIVE_ID)).is_some())
        };
        assert!(!archive_is_loaded(&window));
        let archive = "📦 Archived tasks…";
        window.scroll_to(archive);
        window.click_label(archive);
        assert!(archive_is_loaded(&window));
        window.scroll_to("About");
        window.click_label("General");
        window.position("Theme");
        assert!(!archive_is_loaded(&window));
        assert_eq!(window.st.settings, before);
        assert!(!window.st.settings_dirty);
    }
}

#[test]
fn setting_changes_and_individual_reset_survive_restart() {
    let mut window = Window::new("reset", egui::vec2(1180.0, 760.0));
    window.st.settings.show_task_tags = false;
    let before = window.st.settings.clone();
    window.click_label("Tasks");
    let reset = egui::Id::new(("settings.reset", "Compact rows"));
    assert!(window.ctx.read_response(reset).is_none());
    window.click_row("Compact rows", "Off");
    assert!(window.st.settings.compact_task_rows);
    assert!(window.st.settings_dirty && window.st.save_all());
    let storage = window.st.storage.clone();
    window.st = AppState::new(storage.clone());
    assert!(window.st.settings.compact_task_rows);
    assert!(!window.st.settings.show_task_tags);

    // Run a closed frame to discard window-local state before reopening.
    window.settle();
    window.st.show_settings = true;
    window.settle();
    window.click_label("Tasks");
    let arrow = window.ctx.read_response(reset).expect("changed preference has a reset arrow");
    window.click(arrow.rect.center());
    assert!(window.ctx.read_response(reset).is_none());
    assert_eq!(window.st.settings, before);
    assert!(window.st.settings_dirty && window.st.save_all());
    assert_eq!(AppState::new(storage).settings, before);
}

#[test]
fn tool_tips_obey_hover_delay_and_saved_switch() {
    let mut window = Window::new("hover-help", egui::vec2(1180.0, 760.0));
    let tip = "Show available shortcuts (F1).";
    let is_visible = |w: &Window| w.labels.iter().any(|(label, _)| label == tip);

    window.st.settings.tooltip_delay_ms = 1200;
    theme::apply_tooltips(&window.ctx, &window.st.settings);
    let target = window.position("Keyboard shortcuts");
    window.frame(vec![Event::PointerMoved(target)]);
    window.time += 0.8;
    window.settle();
    assert!(!is_visible(&window), "tooltip opened before the configured delay");
    window.time += 0.5;
    window.settle();
    assert!(is_visible(&window));

    window.click_row("Tool tips", "On");
    assert!(!window.st.settings.tool_tips);
    assert!(window.st.save_all());
    let saved = window.st.storage.load_settings().0;
    assert!(!saved.tool_tips);
    assert_eq!(saved.tooltip_delay_ms, 1200);
    theme::apply_tooltips(&window.ctx, &saved);
    window.frame(vec![Event::PointerMoved(target)]);
    window.time += 10.0;
    window.settle();
    assert!(!is_visible(&window));
}
