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
        controls::SWITCHES.with(|s| s.borrow_mut().clear());
        controls::CONTROLS.with(|c| c.borrow_mut().clear());
        // As in the window: a shortcut being typed takes its keys first.
        let output = self.ctx.run_ui(raw, |ui| {
            capture_shortcut(ui.ctx(), &mut self.st);
            show(ui.ctx(), &mut self.st);
            ask_about_backups(ui.ctx(), &mut self.st);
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

    /// Six frames at 30 Hz allow both the transition and a final idle frame.
    fn finish_transition(&mut self) {
        for _ in 0..6 {
            self.frame(Vec::new());
        }
    }

    fn dialog(&self) -> Rect {
        self.ctx.memory(|m| m.area_rect(temp_id(MODAL_ID))).expect("Settings has been shown")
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

    /// The last `label` painted: on a menu that is open, the menu's.
    fn click_last(&mut self, label: &str) {
        let at = self.labels.iter().rev().find(|(text, _)| text == label).map(|(_, rect)| rect.center());
        self.click(at.unwrap_or_else(|| panic!("Missing {label:?}. Visible labels: {:?}", self.labels)));
    }

    /// Open a page: from the sidebar, or from the page menu in a narrow window.
    fn open_page(&mut self, tab: SettingsTab) {
        if self.size.x >= SIDE_NAV_MIN_W + 40.0 {
            self.click_label(tab.label());
        } else {
            self.click_label(self.st.settings_tab.label());
            // The menu scrolls when the window is short.
            let menu = self.labels.iter().rev().find(|(text, _)| SettingsTab::all().any(|t| t.label() == text)).map(|(_, r)| r.center());
            let at = menu.expect("the page menu is open");
            // From the top of the menu, down until the page shows.
            for step in [2000.0, -60.0, -60.0, -60.0, -60.0, -60.0, -60.0, -60.0] {
                if step < 0.0 && self.labels.iter().filter(|(text, _)| text == tab.label()).count() > usize::from(tab == self.st.settings_tab) {
                    break;
                }
                self.frame(vec![
                    Event::PointerMoved(at),
                    Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, step), phase: egui::TouchPhase::Move, modifiers: Modifiers::NONE },
                ]);
                self.settle();
            }
            self.click_last(tab.label());
        }
        assert_eq!(self.st.settings_tab, tab);
    }

    /// Flip the switch on the row `label` (scrolled into view first).
    fn click_switch(&mut self, label: &str) {
        self.scroll_to(label);
        let rect = controls::SWITCHES
            .with(|s| s.borrow().iter().rev().find(|(l, _)| l == label).map(|(_, r)| *r))
            .unwrap_or_else(|| panic!("No switch for {label:?}"));
        self.click(rect.center());
    }

    fn type_text(&mut self, text: &str) {
        self.frame(vec![Event::Text(text.into())]);
        self.settle();
    }

    fn scroll_to(&mut self, label: &str) {
        self.scroll_until(label, -80.0);
    }

    fn scroll_back_to(&mut self, label: &str) {
        self.scroll_until(label, 80.0);
    }

    fn scroll_until(&mut self, label: &str, step: f32) {
        for _ in 0..40 {
            // A two-line row can show its label before the centre of
            // the switch beside it has scrolled into the clickable area.
            let reachable = controls::CONTROLS.with(|controls| {
                controls.borrow().iter().rev().find(|(name, _, _)| name == label)
                    .is_none_or(|(_, control, clip)| clip.contains(control.center()))
            });
            if reachable && self.visible(label) {
                return;
            }
            self.frame(vec![
                Event::PointerMoved(Pos2::ZERO + self.size * 0.55),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, step),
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

    /// Where the control of the settings row `row` was drawn last frame.
    fn control_of(&mut self, row: &str) -> Rect {
        controls::CONTROLS.with(|c| c.borrow_mut().clear());
        self.settle();
        controls::CONTROLS
            .with(|c| c.borrow().iter().rev().find(|(label, _, _)| label == row).map(|(_, rect, _)| *rect))
            .unwrap_or_else(|| panic!("No row {row:?}. Visible labels: {:?}", self.labels))
    }

    /// Click the text `control` shows in the control of row `row`.
    fn click_row(&mut self, row: &str, control: &str) {
        let area = self.control_of(row).expand(4.0);
        let at = self
            .labels
            .iter()
            .find(|(text, rect)| text == control && area.contains(rect.center()))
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
fn settings_stays_centered_on_drag_resize_and_scroll() {
    let mut w = Window::new("fixed", egui::vec2(1180.0, 760.0));
    w.finish_transition();
    for size in [w.size, egui::vec2(560.0, 380.0), egui::vec2(1600.0, 960.0)] {
        w.size = size;
        w.settle();
        let rect = w.dialog();
        assert_eq!(rect.center(), Pos2::ZERO + size * 0.5);
        assert!(rect.width() < size.x && rect.height() < size.y);
        let close = w.ctx.read_response(temp_id(CLOSE_ID)).unwrap().rect;
        assert!(rect.contains_rect(close), "close button {close:?} outside dialog {rect:?} at {size:?}");

        // Try to move the header and resize from the bottom right.
        for start in [rect.center_top() + egui::vec2(0.0, 5.0), rect.max - egui::Vec2::splat(3.0)] {
            let end = start - egui::vec2(80.0, 40.0);
            let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            w.frame(vec![Event::PointerMoved(start), button(start, true)]);
            w.frame(vec![Event::PointerMoved(start.lerp(end, 0.5))]);
            w.frame(vec![Event::PointerMoved(end)]);
            w.frame(vec![button(end, false)]);
            w.settle();
            assert_eq!(w.dialog(), rect);
            assert!(w.st.show_settings);
        }

        w.open_page(SettingsTab::Tasks);
        w.scroll_to("Restore defaults\u{2026}");
        assert_eq!(w.ctx.read_response(temp_id(CLOSE_ID)).unwrap().rect, close);
        assert_eq!(w.dialog(), rect);
    }
    w.click(w.ctx.read_response(temp_id(CLOSE_ID)).unwrap().rect.center());
    assert!(!w.st.show_settings);
}

#[test]
fn transition_stops_repainting_and_respects_reduce_motion() {
    let mut w = Window::new("motion", egui::vec2(1180.0, 760.0));
    let center = Pos2::ZERO + w.size * 0.5;
    assert!(w.dialog().center().y > center.y);
    w.finish_transition();
    assert_eq!(w.dialog().center(), center);
    assert!(!w.ctx.has_requested_repaint());
    w.st.show_settings = false;
    w.settle();
    assert!(w.visible("Open on launch"), "the contents fade out with the frame");
    w.finish_transition();
    assert!(w.labels.is_empty());
    assert!(!w.ctx.has_requested_repaint());

    w.st.settings.reduce_motion = true;
    theme::apply(&w.ctx, &w.st.settings);
    w.st.show_settings = true;
    w.frame(vec![]);
    assert_eq!(w.dialog().center(), center);
    assert!(w.visible("Open on launch"));
    w.st.show_settings = false;
    w.frame(vec![]);
    assert!(w.labels.is_empty());
    assert!(!w.st.settings_dirty);
}

#[test]
fn outside_click_dismisses_a_menu_before_settings() {
    let mut w = Window::new("outside", egui::vec2(1180.0, 760.0));
    let menu = w.control_of("Week starts on");
    w.click(menu.center());
    assert!(egui::Popup::is_any_open(&w.ctx));
    let outside = egui::pos2(40.0, 150.0);
    w.click(outside);
    assert!(!egui::Popup::is_any_open(&w.ctx));
    assert!(w.st.show_settings);
    w.click(outside);
    assert!(!w.st.show_settings);
    w.finish_transition();
    assert!(w.ctx.memory(|m| m.top_modal_layer().is_none()));
    assert!(!w.st.settings_dirty);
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
        window.position("Search settings");
        if tag == "small" {
            assert!(!window.visible("Personalize"), "a narrow window lists the pages in a menu");
        } else {
            let tasks = window.position("Tasks");
            assert!(tasks.y > general.y + 12.0, "desktop pages should run down the left");
            for heading in ["Personalize", "Apps", "System"] {
                window.position(heading);
            }
            assert!(window.position("Open on launch").x > general.x + 50.0);
        }
        for (tab, label) in [
            (SettingsTab::Appearance, "Accent colour"),
            (SettingsTab::Fonts, "Preview"),
            (SettingsTab::Layout, "Top bar"),
            (SettingsTab::Tasks, "Compact rows"),
            (SettingsTab::Calendar, "Hour height"),
            (SettingsTab::Notes, "Formatting toolbar"),
            (SettingsTab::Focus, "Focus session"),
            (SettingsTab::Notifications, "Tasks with a due time"),
            (SettingsTab::Shortcuts, "Search and commands"),
            (SettingsTab::Mcp, "Add or remove an assistant"),
            (SettingsTab::Updates, concat!("Magnetite ", env!("CARGO_PKG_VERSION"))),
            (SettingsTab::Advanced, "Move or change"),
        ] {
            window.open_page(tab);
            window.scroll_to(label);
        }
        // Browsing the pages must not read the archive. Its in-memory view
        // exists only after an explicit click, and is released on tab change.
        let archive_is_loaded = |w: &Window| {
            w.ctx
                .data(|d| d.get_temp::<archive_ui::View>(temp_id(ARCHIVE_ID)).is_some())
        };
        assert!(!archive_is_loaded(&window));
        let archive = "Open archive";
        window.scroll_to(archive);
        window.click_label(archive);
        assert!(archive_is_loaded(&window));
        window.open_page(SettingsTab::General);
        window.position("Open on launch");
        assert!(!archive_is_loaded(&window));
        assert_eq!(window.st.settings, before);
        assert!(!window.st.settings_dirty);
    }
}

#[test]
fn theme_menus_keep_dark_and_light_choices_separate() {
    let mut window = Window::new("theme-menu", egui::vec2(1180.0, 760.0));
    window.open_page(SettingsTab::Appearance);
    let dark = window.st.settings.dark_theme.clone();
    let menu = window.position("Magnetite Light");
    assert!(window.visible("Accent colour"));
    assert!(!window.visible("Nord Light"));
    window.click(menu);
    window.click_label("Nord Light");
    assert_eq!(window.st.settings.light_theme, "nord-light");
    assert_eq!(window.st.settings.dark_theme, dark);
    assert_eq!(window.st.settings.theme, crate::model::ThemeChoice::Light);
    assert!(window.st.settings_dirty);
}

#[test]
fn theme_menus_keep_their_height_after_a_choice() {
    let mut window = Window::new("theme-height", egui::vec2(1180.0, 760.0));
    window.open_page(SettingsTab::Appearance);
    for dark in [false, true] {
        let mut chosen = theme::chosen(&window.st.settings, dark).name;
        let mut first = None;
        // From the top of the menu, where the most options come after.
        for t in theme::THEMES.iter().filter(|t| t.dark == dark).take(3).cycle().skip(1).take(4) {
            // The closed menu's name comes before the open menu's options.
            window.click_label(chosen);
            let option = window.position(t.name);
            let menu = window.ctx.layer_id_at(option).unwrap();
            let height = window.ctx.memory(|m| m.area_rect(menu.id)).unwrap().height();
            assert_eq!(height, *first.get_or_insert(height), "the menu changed height after choosing {chosen}");
            window.click(option);
            assert_eq!(theme::chosen(&window.st.settings, dark).id, t.id);
            chosen = t.name;
        }
    }
}

#[test]
fn theme_menu_fits_after_the_window_shrinks() {
    let mut window = Window::new("theme-resize", egui::vec2(660.0, 720.0));
    window.open_page(SettingsTab::Appearance);
    window.click_label("Magnetite Light");
    window.click_label("Sandstone");
    window.size.x = 420.0;
    window.settle();
    window.click_label("Sandstone");
    let option = window.position("Mist");
    let menu = window.ctx.layer_id_at(option).unwrap();
    let panel = window.ctx.memory(|m| m.area_rect(menu.id)).unwrap();
    assert!(window.dialog().x_range().contains(panel.right()), "menu exceeds the dialog: {panel:?}");
    window.click(option);
    assert_eq!(window.st.settings.light_theme, "mist");
}

#[test]
fn a_partial_hex_edit_keeps_the_shared_accent() {
    let mut window = Window::new("accent-hex", egui::vec2(1180.0, 760.0));
    window.st.settings.accent = [17, 34, 51];
    window.open_page(SettingsTab::Appearance);
    window.click_label("#112233");
    window.key(egui::Key::A, Modifiers::COMMAND);
    window.type_text("#a1");
    assert!(window.visible("#a1"));
    assert_eq!(window.st.settings.accent, [17, 34, 51]);
    assert!(window.st.settings.theme_colors.is_empty());
    assert!(!window.st.settings_dirty);
    window.type_text("d4b3");
    assert_eq!(window.st.settings.theme_colors[theme::DEFAULT_DARK]["accent"], "#a1d4b3");
    assert!(window.st.settings_dirty);
}

#[test]
fn palette_import_needs_a_valid_colour_and_explicit_confirmation() {
    let mut window = Window::new("import-colours", egui::vec2(1180.0, 760.0));
    window.open_page(SettingsTab::Appearance);
    let before = window.st.settings.clone();
    window.click_label("Import…");
    window.type_text("malformed");
    window.click_label("Apply");
    assert!(window.visible("No valid colours found."));
    window.click_label("Cancel");
    assert!(!window.visible("Apply"));

    window.click_label("Import…");
    window.type_text(r##"{"accent": "#a1d4b3", "unknown": "#ff0000"}"##);
    assert!(window.visible("1 colour for Magnetite Dark"));
    assert_eq!(window.st.settings, before);
    assert!(!window.st.settings_dirty);
    window.click_label("Apply");
    let after = &window.st.settings;
    assert_eq!(after.theme_colors[theme::DEFAULT_DARK]["accent"], "#a1d4b3");
    assert_eq!(after.theme_colors.len(), 1);
    assert!(window.st.settings_dirty);
    assert!(!window.visible("Apply"));
}

#[test]
fn an_import_draft_stays_with_the_selected_palette() {
    let mut window = Window::new("palette-draft", egui::vec2(1180.0, 760.0));
    window.open_page(SettingsTab::Appearance);
    window.click_label("Import…");
    window.type_text(r##"{"accent": "#dba9ba"}"##);
    window.click_label("Magnetite Dark");
    window.click_label("Evergreen");
    assert!(!window.visible("Apply"));
    assert!(window.st.settings.theme_colors.is_empty());
    window.click_label("Import…");
    assert!(window.visible("Preview for Evergreen"));
    window.click_label("General");
    window.click_label("Appearance");
    assert!(!window.visible("Apply"));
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
    window.click_row("Fonts for", "All text");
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
    window.scroll_to("couldn't be used");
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
    window.scroll_back_to("Fonts for");
    window.click_row("Fonts for", "Each area");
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
    window.click_switch("Compact rows");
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
    window.scroll_to("Compact rows");
    let arrow = window.ctx.read_response(reset).expect("changed preference has a reset arrow");
    window.click(arrow.rect.center());
    assert!(window.ctx.read_response(reset).is_none());
    assert_eq!(window.st.settings, before);
    assert!(window.st.settings_dirty && window.st.save_all());
    assert_eq!(AppState::new(storage).settings, before);
}

#[test]
fn picture_folders_are_picked_and_removed() {
    let mut window = Window::new("mcp-folders", egui::vec2(1180.0, 760.0));
    window.click_label("AI assistants");
    window.click_switch("Allow assistants");
    let choose = |w: &mut Window, picked: crate::feeds::Picked| {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(picked).unwrap();
        w.st.picture_folder_pick = Some(rx);
        w.settle();
        assert!(w.st.picture_folder_pick.is_none());
    };
    for picked in [Ok(Some("/photos".into())), Ok(Some("/photos".into())), Ok(None), Err("No folder chooser".into()), Ok(Some("/scans".into()))] {
        choose(&mut window, picked);
    }
    assert_eq!(window.st.settings.mcp.picture_folders, ["/photos", "/scans"]);
    window.scroll_to("/scans");
    window.click_label("Remove");
    assert_eq!(window.st.settings.mcp.picture_folders, ["/scans"]);
    window.scroll_to("Pictures from");
    window.click_label("Anywhere");
    window.click_label("Picked folders");
    assert_eq!(window.st.settings.mcp.pictures_from, crate::model::PictureSource::Folders);
}

#[test]
fn the_mcp_page_sets_permissions_and_turns_assistants_off() {
    use crate::model::McpSettings;
    let mut window = Window::new("mcp", egui::vec2(1180.0, 760.0));
    window.click_label("AI assistants");
    // Off until the user lets assistants in; the permissions wait greyed out.
    assert!(window.labels.iter().any(|(l, _)| l.starts_with("Off: no assistant can connect")));
    window.click_switch("Delete tasks");
    assert!(!window.st.settings.mcp.tasks_delete);
    window.scroll_back_to("AI assistants (MCP)");
    window.finish_transition();
    window.click_switch("Allow assistants");
    assert!(window.st.settings.mcp.enabled);
    window.click_switch("Delete tasks");
    assert!(window.st.settings.mcp.tasks_delete);
    window.scroll_back_to("Custom");
    window.click_label("Custom");
    window.click_label("Look only");
    assert!(!window.st.settings.mcp.notes_add && window.st.settings.mcp.notes_read);
    window.click_label("Look only");
    window.click_label("Recommended");
    assert_eq!(window.st.settings.mcp, McpSettings { enabled: true, ..McpSettings::default() });

    window.click_switch("Replace and edit text");
    assert!(!window.st.settings.mcp.notes_change);
    window.click_switch("Replace and edit text");

    // What assistants did, as the server writes it down.
    window.scroll_to("No assistant has used this folder yet.");
    let root = window.st.storage.root.clone();
    let line = r#"{"at":"2020-01-02T10:00:00","who":"Claude","what":"Notes, read: Diary"}"#;
    std::fs::write(root.join(crate::mcp::activity::FILE), format!("{line}\n")).unwrap();
    window.scroll_to("Program to run");
    assert!(window.labels.iter().any(|(l, _)| l.contains("Claude") && l.contains("Notes, read: Diary")), "{:?}", window.labels);
    window.click_label("Clear");
    assert!(crate::mcp::activity::read(&root).is_empty());

    window.scroll_to("Claude Code");
    // Scrolled past its end, the page glides back.
    window.finish_transition();
    window.click_label("Claude Code");
    window.scroll_to("claude mcp remove --scope user magnetite");
    let setup = |w: &Window| w.ctx.data(|d| d.get_temp::<Arc<mcp::Setup>>(temp_id(mcp::SETUP_ID)));
    assert!(setup(&window).is_some(), "worked out once while the page is open");

    window.click_label("General");
    assert!(setup(&window).is_none(), "and let go when it closes");
    window.click_label("AI assistants");
    // The page keeps its scroll position: back to the top.
    window.frame(vec![
        Event::PointerMoved(Pos2::ZERO + window.size * 0.55),
        Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, 9000.0), phase: egui::TouchPhase::Move, modifiers: Modifiers::NONE },
    ]);
    window.settle();
    window.click_switch("Allow assistants");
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
    let tip = "Restore the default for Clock";
    let is_visible = |w: &Window| w.labels.iter().any(|(label, _)| label == tip);

    window.st.settings.tooltip_delay_ms = 1200;
    // A changed setting has a reset arrow beside its name, with a tool tip.
    window.st.settings.clock_24h = !Settings::default().clock_24h;
    theme::apply_tooltips(&window.ctx, &window.st.settings);
    window.settle();
    let clock = window.labels.iter().find(|(label, _)| label == "Clock").expect("the Clock row").1;
    let target = egui::pos2(clock.right() + 14.0, clock.center().y);
    window.frame(vec![Event::PointerMoved(target)]);
    window.time += 0.8;
    window.settle();
    assert!(!is_visible(&window), "tooltip opened before the configured delay");
    window.time += 0.5;
    window.settle();
    assert!(is_visible(&window));

    window.click_switch("Tool tips");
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

#[test]
fn margins_come_from_a_preset_or_a_typed_length() {
    use crate::notes::page::{Margins, PaperMargins};
    let mut window = Window::new("margins", egui::vec2(1180.0, 760.0));
    window.open_page(SettingsTab::Notes);
    window.scroll_to("Margins");
    window.click_row("Margins", "Normal");
    window.click_last("Wide");
    assert_eq!(window.st.settings.note_margins, Margins::WIDE);
    assert!(!window.visible("Top"), "choosing one closes the menu");

    window.click_row("Margins", "Wide");
    let type_over = |window: &mut Window, old: &str, new: &str| {
        window.click_label(old);
        window.key(egui::Key::A, Modifiers::COMMAND);
        window.type_text(new);
    };
    type_over(&mut window, "48", "1");
    assert_eq!(window.st.settings.note_margins, Margins::WIDE, "nothing moves while a length is typed");
    window.type_text(".5 in");
    window.key(egui::Key::Enter, Modifiers::NONE);
    assert_eq!(window.st.settings.note_margins, Margins { top: 108.0, ..Margins::WIDE });
    // The menu stays open for the next side, and a length stays in range.
    type_over(&mut window, "108", "9 in");
    window.key(egui::Key::Enter, Modifiers::NONE);
    assert_eq!(window.st.settings.note_margins, Margins { top: 300.0, ..Margins::WIDE });
    window.click(window.position("Notes"));
    assert!(window.control_of("Margins").is_positive());
    assert!(window.visible("Custom") && !window.visible("Top"));
    assert_eq!(window.st.settings.paper_margins, PaperMargins::NORMAL, "paper has its own");

    window.scroll_until("Paper margins", -240.0);
    window.click_row("Paper margins", "Normal");
    window.click_last("Narrow");
    assert_eq!(window.st.settings.paper_margins, PaperMargins::NARROW);
    assert!(window.st.settings_dirty);
}

#[test]
fn a_style_for_file_names_waits_until_what_it_is_for_is_chosen() {
    use crate::notes::{format::Format, names::{FileNames, Letters, Spaces}};
    let mut window = Window::new("file-names", egui::vec2(1180.0, 900.0));
    window.st.notes.create_note("", "Week 1 Intro", Format::Markdown, "").unwrap();
    let before = window.st.settings.file_names;
    window.open_page(SettingsTab::Advanced);
    window.scroll_until("Name files", -240.0);
    window.finish_transition();
    assert!(!window.visible("Rename everything") && !window.visible("Format note names"));
    let pick = |window: &mut Window, from: &str, to: &str| {
        window.click_row("Name files", from);
        window.click_last(to);
    };
    pick(&mut window, "As typed", "week_1_intro");
    window.scroll_until("Rename everything", -240.0);
    window.finish_transition();
    assert!(window.visible("Week 1 Intro.md") && window.visible("week_1_intro.md"), "{:?}", window.labels);
    assert_eq!(window.st.settings.file_names, before, "only a draft");
    window.click_label("Cancel");
    assert!(!window.visible("Rename everything"), "{:?}", window.labels);
    assert_eq!(window.st.settings.file_names, before);
    // Only new notes: what there is keeps its name, and can follow later.
    pick(&mut window, "As typed", "week_1_intro");
    window.scroll_until("Only new notes", -240.0);
    window.finish_transition();
    window.click_label("Only new notes");
    let style = FileNames { letters: Letters::Lowercase, spaces: Spaces::Underscore, ..before };
    assert_eq!(window.st.settings.file_names, style);
    assert!(window.st.rename_request.is_none() && window.st.notes.exists("Week 1 Intro.md"));
    assert!(!window.visible("Only new notes") && window.visible("Rename everything"));
    // Custom starts from the style in use.
    pick(&mut window, "week_1_intro", "Custom");
    window.click_row("Between words", "Underscore ( _ )");
    window.click_last("Hyphen ( - )");
    window.scroll_until("Rename everything", -240.0);
    window.finish_transition();
    assert!(window.visible("week-1-intro.md"), "{:?}", window.labels);
    window.click_label("Rename everything");
    let to = FileNames { spaces: Spaces::Hyphen, ..style };
    assert_eq!(window.st.rename_request, Some(crate::notes::restyle::Request { to, files: true, own: Some(crate::storage::Layout::Lowercase), backup: true }));
    assert!(!window.st.show_settings);
    let _ = std::fs::remove_dir_all(&window.st.storage.root);
}

#[test]
fn search_finds_every_setting_that_the_pages_show() {
    use crate::{caret::{Shape, Tint}, model::{DueStart, ImageStorage}};
    let mut window = Window::new("index", egui::vec2(1180.0, 760.0));
    let perms: Vec<&str> = crate::mcp::access::Perm::ALL.into_iter().map(|p| p.label()).collect();
    for tab in SettingsTab::all() {
        let mut drawn = std::collections::BTreeSet::new();
        // Rows that show only for some values: one font for all text or one
        // per area, a shared images folder, a weekly update check, the
        // advanced colours, a set due time, a cursor colour of one's own and its height,
        // Vim mode.
        for per_area in [false, true] {
            window.st.settings.fonts.per_area = per_area;
            window.st.settings.image_storage = if per_area { ImageStorage::SharedFolder } else { ImageStorage::default() };
            window.st.settings.vim_mode = per_area;
            window.st.settings.file_names.letters = if per_area { crate::notes::names::Letters::Lowercase } else { Default::default() };
            window.st.settings.update_frequency = if per_area { "weekly" } else { "launch" }.to_owned();
            window.st.settings.due_start = if per_area { DueStart::SetTime } else { DueStart::FromNow }.id().to_owned();
            window.st.settings.caret.color = if per_area { Tint::Custom } else { Tint::Accent }.id().to_owned();
            window.st.settings.caret.shape = if per_area { Shape::Underline } else { Shape::Block }.id().to_owned();
            window.ctx.data_mut(|d| d.insert_temp(egui::Id::new(general::ADVANCED_ID), per_area));
            window.st.settings_tab = tab;
            window.settle();
            controls::DRAWN.with(|d| d.borrow_mut().clear());
            window.frame(Vec::new());
            drawn.extend(controls::DRAWN.with(|d| d.take()));
        }
        let mut indexed: std::collections::BTreeSet<String> =
            pages::INDEX.iter().filter(|e| e.tab == tab).map(|e| e.label.to_owned()).collect();
        if tab == SettingsTab::Mcp {
            indexed.extend(perms.iter().map(|p| (*p).to_owned()));
        }
        assert_eq!(drawn, indexed, "{tab:?}: the search index and the page differ");
    }
}

#[test]
fn searching_opens_the_page_and_marks_the_setting() {
    let mut window = Window::new("search", egui::vec2(1180.0, 760.0));
    window.click_label("Search settings");
    window.type_text("24 hour");
    assert!(window.visible("Clock") && window.visible("General \u{203a} Date and time"));
    assert!(!window.visible("Open on launch"), "results take the page's place");
    // Enter opens the first result.
    window.key(egui::Key::Enter, Modifiers::NONE);
    assert_eq!(window.st.settings_tab, SettingsTab::General);
    let marked = |w: &Window| w.ctx.data(|d| d.get_temp::<(String, f64, bool)>(temp_id(controls::HIGHLIGHT_ID))).map(|m| m.0);
    assert_eq!(marked(&window).as_deref(), Some("Clock"));
    assert!(window.visible("Open on launch") && window.visible("Search settings"), "the search was cleared");

    // A click on a result on another page scrolls to it there.
    window.click_label("Search settings");
    window.type_text("snooze");
    window.click_label("Snooze for");
    assert_eq!(window.st.settings_tab, SettingsTab::Notifications);
    assert_eq!(marked(&window).as_deref(), Some("Snooze for"));
    window.position("Snooze for");
    // The mark goes after a moment, and searching changes no setting.
    window.time += 3.0;
    window.settle();
    assert_eq!(marked(&window), None);
    window.click_label("Search settings");
    window.type_text("nothing like this");
    assert!(window.labels.iter().any(|(l, _)| l.starts_with("Nothing matches")));
    window.key(egui::Key::Escape, Modifiers::NONE);
    assert!(window.visible("Tasks with a due time"), "Esc clears the search");
    assert!(window.st.show_settings, "and keeps Settings open");
    assert!(!window.st.settings_dirty);
    // Closing forgets the search and the window's other temporary state.
    window.click_label("Search settings");
    window.type_text("theme");
    window.st.show_settings = false;
    window.finish_transition();
    assert!(window.ctx.data(|d| d.get_temp::<Search>(temp_id(SEARCH_ID))).is_none());
}

#[test]
fn restore_defaults_asks_first_and_restores_only_its_page() {
    let mut window = Window::new("restore", egui::vec2(1180.0, 760.0));
    window.st.settings.compact_task_rows = true;
    window.st.settings.task_details.due = false;
    window.st.settings.zoom = 1.25;
    window.open_page(SettingsTab::Tasks);
    window.scroll_to("Restore defaults\u{2026}");
    window.click_label("Restore defaults\u{2026}");
    assert!(window.visible("Put every setting on this page back to its default?"));
    assert!(window.st.settings.compact_task_rows, "nothing changes before the answer");
    window.click_label("Cancel");
    assert!(window.st.settings.compact_task_rows);
    window.click_label("Restore defaults\u{2026}");
    window.click_label("Restore defaults");
    let s = &window.st.settings;
    assert!(!s.compact_task_rows && s.task_details.due);
    assert_eq!(s.zoom, 1.25, "other pages keep their settings");
    assert!(window.st.settings_dirty);
}

#[test]
fn an_update_asks_once_whether_to_back_up() {
    use crate::updates::{State, Updater};
    let mut window = Window::new("backup-ask", egui::vec2(1180.0, 760.0));
    window.open_page(SettingsTab::Updates);
    window.st.updater = Updater::with_release("9.0.0");
    window.settle();
    let question = "Back up before updating to 9.0.0?";
    for (answer, backup) in [("Back up and install", true), ("Install without a backup", false)] {
        window.click_label("Install and restart");
        assert!(window.visible(question));
        assert!(matches!(window.st.updater.state(), State::Available(_)), "nothing starts before the answer");
        window.click_label("Cancel");
        assert!(!window.visible(question) && !window.st.updater.busy());
        // A quick tap: pressed and released in one frame, once Settings was
        // the window clicked last.
        window.click_label("Backups");
        let at = window.position("Install and restart");
        window.frame(vec![Event::PointerMoved(at)]);
        let tap = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        window.frame(vec![tap(true), tap(false)]);
        window.settle();
        window.click_label(answer);
        assert!(!window.visible(question));
        assert!(matches!(window.st.updater.state(), State::Downloading(_)));
        assert_eq!(window.st.updater.backs_up(), backup);
        window.st.updater = Updater::with_release("9.0.0");
        window.settle();
    }
    // Turned off: no question and no backup.
    window.click_switch("Back up before updating");
    assert!(!window.st.settings.backup_before_update && window.st.settings_dirty);
    window.scroll_back_to("Install and restart");
    window.click_label("Install and restart");
    assert!(!window.visible(question) && window.st.updater.busy() && !window.st.updater.backs_up());
}

#[test]
fn layout_switches_hide_parts_of_the_window() {
    let mut window = Window::new("layout", egui::vec2(1180.0, 760.0));
    window.open_page(SettingsTab::Layout);
    window.click_switch("Search");
    window.click_switch("Save status");
    window.click_switch("Focus timer");
    let s = &window.st.settings;
    assert!(!s.top_bar.search && !s.top_bar.save_status && !s.focus_timer);
    // At least one section stays on.
    window.click_switch("Tasks");
    window.click_switch("Calendar");
    assert!(!window.st.settings.tasks_section && !window.st.settings.calendar_section);
    window.click_switch("Notes");
    assert!(window.st.settings.notes_section, "the last section on can't be turned off");
    // The same switch is on the Focus timer page.
    window.open_page(SettingsTab::Focus);
    window.click_switch("Focus timer");
    assert!(window.st.settings.focus_timer);
}

#[test]
fn open_on_launch_picks_the_section_and_remembers_the_last_one() {
    use crate::state::Section;
    let root = std::env::temp_dir().join(format!("magnetite-settings-launch-{}", std::process::id()));
    let storage = Storage::new(root.clone());
    let mut st = AppState::new(storage.clone());
    assert_eq!(st.section, Section::Tasks);
    let relaunch = |st: &mut AppState| {
        st.settings_dirty = true;
        assert!(st.save_all());
        AppState::new(storage.clone()).section
    };
    "calendar".clone_into(&mut st.settings.startup_section);
    assert_eq!(relaunch(&mut st), Section::Calendar);
    // A section that is off is skipped.
    st.settings.calendar_section = false;
    assert_eq!(relaunch(&mut st), Section::Tasks);
    st.settings.calendar_section = true;
    // Where I left off: the section open last.
    "last".clone_into(&mut st.settings.startup_section);
    st.section = Section::Notes;
    st.settings_dirty = false;
    st.remember_section();
    assert!(st.settings_dirty && st.settings.last_section == "notes");
    assert_eq!(relaunch(&mut st), Section::Notes);
    // Only while that is the choice.
    "tasks".clone_into(&mut st.settings.startup_section);
    st.section = Section::Calendar;
    st.settings_dirty = false;
    st.remember_section();
    assert!(!st.settings_dirty && st.settings.last_section == "notes");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn browsing_keeps_choices_this_version_does_not_know() {
    let mut window = Window::new("unknown-ids", egui::vec2(1180.0, 760.0));
    // Saved by a newer Magnetite, say.
    "agenda".clone_into(&mut window.st.settings.startup_section);
    "colour".clone_into(&mut window.st.settings.board_group);
    "org".clone_into(&mut window.st.settings.note_format);
    window.st.settings_dirty = false;
    let before = window.st.settings.clone();
    for tab in SettingsTab::all() {
        window.open_page(tab);
    }
    assert_eq!(window.st.settings, before);
    assert!(!window.st.settings_dirty);
    // Until another choice is made.
    window.open_page(SettingsTab::Tasks);
    window.scroll_to("Columns");
    let menu = window.control_of("Columns").center();
    window.click(menu);
    window.click_label("Priority");
    assert_eq!(window.st.settings.board_group, "priority");
}

#[test]
fn controls_fit_the_window_beside_the_page_list_and_below_the_page_menu() {
    // Just wide enough for the page list, and Magnetite's narrowest window (page menu).
    for (tag, width) in [("beside-list", SIDE_NAV_MIN_W + 50.0), ("menu", 560.0)] {
        let mut window = Window::new(&format!("fit-{tag}"), egui::vec2(width, 700.0));
        for tab in SettingsTab::all() {
            window.open_page(tab);
            controls::CONTROLS.with(|c| c.borrow_mut().clear());
            window.settle();
            let shown = window.dialog();
            assert!(shown.left() >= 0.0 && shown.right() <= width, "{tag}: {tab:?} makes Settings wider than the window: {shown:?}");
            let drawn = controls::CONTROLS.with(|c| c.borrow().clone());
            assert!(!drawn.is_empty() || !pages::has_restore(tab), "{tag}: {tab:?} has rows");
            for (label, control, visible) in drawn {
                assert!(
                    control.right() <= visible.right() + 0.5,
                    "{tag}: {tab:?} cuts off the control of {label:?} ({control:?} in {visible:?})"
                );
            }
        }
    }
}

#[test]
fn a_page_asked_for_while_searching_shows_that_page() {
    let mut window = Window::new("asked-page", egui::vec2(1180.0, 760.0));
    window.click_label("Search settings");
    window.type_text("reminder");
    assert!(window.visible("Tasks with a due time"));
    // Help > Customize shortcuts, say, while the search is open.
    open_tab(&mut window.st, SettingsTab::Shortcuts);
    window.settle();
    window.position("Search and commands");
    // Also when it is the page already open under the results.
    window.click_label("Search settings");
    window.type_text("reminder");
    open_tab(&mut window.st, SettingsTab::Shortcuts);
    window.settle();
    window.position("Search and commands");
}

#[test]
fn archive_bulk_actions_require_confirmation_and_restore_the_selection() {
    let mut window = Window::new("archive", egui::vec2(1180.0, 760.0));
    let list = window.st.store.inbox_id();
    let id = window.st.store.add_task(list, "Draft outline");
    window.st.store.add_task(list, "Unrelated");
    window.open_page(SettingsTab::Archive);
    window.click_label("Active");
    window.click_label("Search names and paths");
    window.type_text("outline");
    assert!(window.visible("Draft outline") && !window.visible("Unrelated"));
    window.click_label("Archive matching");
    window.click_label("Cancel");
    assert!(window.st.store.task(id).is_some());
    window.click_label("Archive matching");
    window.click_label("Confirm archive");
    assert_eq!(window.st.store.tasks.len(), 1);
    assert!(window.st.store.task(id).is_none());
    window.click_label("Archived");
    window.click_label("Clear filters");
    window.click_label("Restore all");
    window.click_label("Confirm restore");
    assert_eq!(window.st.store.tasks.len(), 2);
    assert_eq!(window.st.store.task(id).unwrap().title, "Draft outline");
    assert!(crate::archive::browse(&window.st, true).0.is_empty());
}
