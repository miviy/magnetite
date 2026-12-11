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
        ctx.set_fonts(theme::builtin_fonts());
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
        // As in the window: a shortcut being typed takes its keys first.
        let output = self.ctx.run_ui(raw, |ui| {
            capture_shortcut(ui.ctx(), &mut self.st);
            show(ui.ctx(), &mut self.st);
        });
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

    fn key(&mut self, key: egui::Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.frame(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }]);
        }
        self.settle();
    }

    fn visible(&self, label: &str) -> bool {
        self.labels.iter().any(|(text, _)| text == label)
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
            ("Fonts", "Preview"),
            ("Tasks", "Compact rows"),
            ("Notes", "Formatting toolbar"),
            ("Focus", "Focus session"),
            ("Shortcuts", "Search and commands"),
            ("MCP", "Add or remove an assistant"),
            ("Updates", env!("CARGO_PKG_VERSION")),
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
        let archive = "Archived tasks…";
        window.scroll_to(archive);
        window.click_label(archive);
        assert!(archive_is_loaded(&window));
        window.click_label("General");
        window.position("Theme");
        assert!(!archive_is_loaded(&window));
        assert_eq!(window.st.settings, before);
        assert!(!window.st.settings_dirty);
    }
}

#[test]
fn the_fonts_page_sets_one_font_for_all_text_or_one_per_area() {
    use crate::fonts::{Area, Preset};
    let mut window = Window::new("fonts", egui::vec2(1180.0, 760.0));
    window.click_label("Fonts");
    assert!(window.visible("Text") && window.visible("Code") && window.visible("Preview"));
    assert!(!window.visible("Note text"), "one font for all text until asked otherwise");
    let shown = |p: Preset, area: Area| format!("{} ({})", p.label(), p.detail(area));

    // All text in the built-in font.
    window.click_row("Text", &shown(Preset::System, Area::Interface));
    window.click_label("Built-in");
    assert_eq!(window.st.settings.fonts.interface, "builtin");
    assert!(window.st.settings_dirty);

    // Each area starts from the font all text had.
    window.click_label("Each area");
    let fonts = &window.st.settings.fonts;
    assert!(fonts.per_area);
    assert_eq!((fonts.notes.as_str(), fonts.headings.as_str()), ("builtin", "builtin"));
    assert!(window.visible("Interface") && window.visible("Note text") && window.visible("Headings"));
    window.click_row("Headings", &shown(Preset::Builtin, Area::Headings));
    window.click_label("Monospace");
    assert_eq!(window.st.settings.fonts.headings, "mono");
    assert_eq!(window.st.settings.fonts.notes, "builtin", "only headings changed");
    // The code menu names egui's code font.
    window.position(&shown(Preset::Builtin, Area::Code));

    // A font file chosen meanwhile is listed and used for the area that asked.
    let dir = std::env::temp_dir().join(format!("magnetite-window-fonts-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("Reading.ttf");
    std::fs::write(&path, &*egui::FontDefinitions::default().font_data["Ubuntu-Light"].font).unwrap();
    let text = path.to_string_lossy().into_owned();
    let checked = crate::fonts::Checked { stamp: crate::fonts::check(&path).unwrap(), path: path.clone() };
    let per_area = window.st.settings.fonts.per_area;
    let add = |area: Area, was: &str| crate::fonts::Purpose::Add { area: Some(area), was: was.into(), per_area };
    window.st.font_pick = Some(crate::fonts::Pick::finished(add(Area::Notes, "builtin"), Ok(Some(checked))));
    window.settle();
    assert!(window.st.font_pick.is_none());
    assert_eq!(window.st.settings.fonts.notes, format!("file:{text}"));
    assert_eq!(window.st.settings.fonts.files, std::slice::from_ref(&text));
    window.position("Reading.ttf");
    assert!(!window.visible("Check again"), "it passed and hasn't changed");
    // Unchanged, but it couldn't be read when fonts were last applied.
    window.st.font_failed_files = vec![text.clone()];
    window.settle();
    window.position("couldn't be used");
    window.position("Check again");
    window.st.font_failed_files.clear();
    // A file that no longer matches its check offers another.
    window.st.settings.fonts.checked.clear();
    window.settle();
    window.position("Check again");
    // A file that can't be used is named in a message instead.
    window.st.font_pick = Some(crate::fonts::Pick::finished(add(Area::Code, "builtin"), Err("\u{201c}Broken.ttf\u{201d} can't be used".into())));
    window.settle();
    assert_eq!(window.st.settings.fonts.code, "builtin");
    assert!(window.st.toasts.iter().any(|t| t.text.contains("Broken.ttf")));

    // Back to one font: notes and headings follow it again.
    window.click_label("All text");
    assert_eq!(crate::fonts::Area::Notes.choice(&window.st.settings.fonts), "builtin");
    assert!(window.st.save_all());
    let reopened = AppState::new(window.st.storage.clone());
    assert_eq!(reopened.settings.fonts, window.st.settings.fonts);
    std::fs::remove_dir_all(dir).unwrap();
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
fn the_mcp_page_sets_permissions_and_turns_assistants_off() {
    use crate::model::McpSettings;
    let mut window = Window::new("mcp", egui::vec2(1180.0, 760.0));
    window.click_label("MCP");
    // Off until the user lets assistants in; the permissions wait greyed out.
    assert!(window.labels.iter().any(|(l, _)| l.starts_with("Off: no assistant can connect")));
    window.click_row("Delete tasks", "Off");
    assert!(!window.st.settings.mcp.tasks_delete);
    window.click_row("Allow assistants", "Off");
    assert!(window.st.settings.mcp.enabled);
    window.click_row("Delete tasks", "Off");
    assert!(window.st.settings.mcp.tasks_delete);
    window.scroll_to("Replace and edit text");
    window.click_row("Replace and edit text", "On");
    assert!(!window.st.settings.mcp.notes_change);
    window.scroll_to("Use recommended permissions");
    window.click_label("Use recommended permissions");
    assert_eq!(window.st.settings.mcp, McpSettings { enabled: true, ..McpSettings::default() });

    window.scroll_to("Claude Code");
    window.click_label("Claude Code");
    window.scroll_to("claude mcp remove magnetite");
    let setup = |w: &Window| w.ctx.data(|d| d.get_temp::<Arc<mcp::Setup>>(temp_id(mcp::SETUP_ID)));
    assert!(setup(&window).is_some(), "worked out once while the page is open");

    window.click_label("General");
    assert!(setup(&window).is_none(), "and let go when it closes");
    window.click_label("MCP");
    // The page keeps its scroll position: back to the top.
    window.frame(vec![
        Event::PointerMoved(Pos2::ZERO + window.size * 0.55),
        Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, 4000.0), phase: egui::TouchPhase::Move, modifiers: Modifiers::NONE },
    ]);
    window.settle();
    window.click_row("Allow assistants", "On");
    assert!(!window.st.settings.mcp.enabled);
    assert!(window.labels.iter().any(|(l, _)| l.starts_with("Off: no assistant can connect")));
    // The rest of the page keeps its values while access is off.
    assert_eq!(window.st.settings.mcp, McpSettings { enabled: false, ..McpSettings::default() });
    assert!(window.st.settings_dirty && window.st.save_all());
    assert!(!AppState::new(window.st.storage.clone()).settings.mcp.enabled);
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

#[test]
fn shortcuts_can_be_found_changed_cleared_and_restored() {
    use crate::customize::Tool;
    use crate::shortcuts::{Action, Chord};
    let keys = |text: &str| Chord::parse(text).unwrap();
    let (bold, italic) = (Action::Format(Tool::Bold), Action::Format(Tool::Italic));
    let (cmd_b, cmd_i) = (keys("Cmd+B"), keys("Cmd+I"));
    let mut window = Window::new("shortcuts", egui::vec2(1180.0, 760.0));
    window.click_label("Shortcuts");
    assert!(window.visible("Anywhere") && window.visible("Search and commands"));

    // Find an action by name.
    window.click_label("Find an action or keys");
    window.frame(vec![Event::Text("italic".into())]);
    window.settle();
    assert!(window.visible("Italic") && !window.visible("Bold") && !window.visible("Search and commands"));

    // Change it: click its keys, then press the new ones.
    window.click_label(&cmd_i.label());
    assert!(window.visible("Press the new shortcut, or Esc to cancel."));
    window.key(egui::Key::B, Modifiers::COMMAND);
    assert_eq!(window.st.recording_shortcut, None);
    assert_eq!(window.st.keymap.keys(italic), [cmd_b]);
    assert!(window.st.settings_dirty);

    // Find both actions by their keys: they now compete in the editor.
    window.click_label("italic");
    window.key(egui::Key::A, Modifiers::COMMAND);
    window.frame(vec![Event::Text("cmd b".into())]);
    window.settle();
    assert!(window.visible("Bold") && window.visible("Italic"));
    assert!(window.visible("2 shortcuts compete with another in the same place."));
    let conflict = |other: &str| format!("{} is also used by {other}.", cmd_b.label());
    assert!(window.visible(&conflict("Bold")) && window.visible(&conflict("Italic")));

    // Take the keys away from Bold, which is left without a shortcut.
    window.click_label("Remove from Bold");
    assert_eq!(window.st.keymap.keys(bold), []);
    assert!(!window.visible("Bold"), "Bold no longer has these keys");
    assert!(!window.visible(&conflict("Bold")));

    // Its own reset arrow brings Bold's default back; the conflict returns.
    window.click_label("cmd b");
    window.key(egui::Key::A, Modifiers::COMMAND);
    window.frame(vec![Event::Text("bold".into())]);
    window.settle();
    assert!(window.visible("None"));
    let reset = egui::Id::new(("settings.reset", "Bold"));
    let arrow = window.ctx.read_response(reset).expect("a changed shortcut has a reset arrow");
    window.click(arrow.rect.center());
    assert_eq!(window.st.keymap.keys(bold), [cmd_b]);
    assert!(window.visible(&conflict("Italic")));

    // Keys that would type in the editor are refused with the reason; Esc cancels.
    window.click_label(&cmd_b.label());
    window.key(egui::Key::B, Modifiers::NONE);
    let refused = if crate::shortcuts::MAC { "In the note editor, B types text. Add \u{2318} or Ctrl." } else { "In the note editor, B types text. Add Ctrl or Alt." };
    assert!(window.visible(refused), "{:?}", window.labels);
    assert!(window.st.recording_shortcut.is_some());
    window.key(egui::Key::Escape, Modifiers::NONE);
    assert_eq!(window.st.recording_shortcut, None);
    assert!(window.st.show_settings, "Esc cancels typing a shortcut, not Settings");
    assert_eq!(window.st.keymap.keys(bold), [cmd_b]);

    // Restore everything at once.
    window.click_label("Restore all defaults");
    assert!(window.st.settings.shortcuts.is_empty());
    assert_eq!(window.st.keymap.keys(italic), [cmd_i]);
    assert!(window.st.save_all());
    assert!(AppState::new(window.st.storage.clone()).settings.shortcuts.is_empty());
}

#[test]
fn the_shortcuts_page_keeps_its_width_with_wide_fonts() {
    // Wide fonts (DejaVu on Linux) once made the search row overflow, and the
    // window grew a little every frame. Enlarged glyphs reproduce that.
    let mut window = Window::new("shortcuts-width", egui::vec2(1180.0, 760.0));
    let mut fonts = theme::builtin_fonts();
    for data in fonts.font_data.values_mut() {
        Arc::make_mut(data).tweak.scale = 1.35;
    }
    window.ctx.set_fonts(fonts);
    window.settle();
    // The window is centred, so a wider window moves its left-hand page list.
    let width = |w: &Window| w.position("General").x;
    let before = width(&window);
    window.click_label("Shortcuts");
    for _ in 0..6 {
        window.frame(Vec::new());
    }
    let after = width(&window);
    assert!((after - before).abs() < 0.5, "the window widened: its page list moved from x={before} to x={after}");
}
