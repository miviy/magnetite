//! The strip under an open document. `reserve` runs before the editor and
//! lays out its right end; `show` runs after it, so the left end tells of
//! this frame's text and selection.

use eframe::egui::{RectAlign, RichText};

use super::*;
use crate::notes::count::Count;

// Centre the strip on the sidebar's last row, accounting for the page's
// larger bottom inset. Give the counter and zoom buttons a full hit area.
const HEIGHT: f32 = ROW_H - 4.0;

/// What `reserve` laid out.
pub(super) struct Strip {
    /// The room left at the left end.
    room: Rect,
    /// The zoom control and its open menu.
    zoom: [Option<Rect>; 2],
}

/// The panel under the page. `links`: with the button for the notes that
/// link here.
pub(super) fn reserve(ui: &mut egui::Ui, id: &str, st: &AppState, pal: &Palette, links: bool, actions: &mut Vec<Action>) -> Strip {
    let panel = egui::Panel::bottom(crate::split::id(id))
        .resizable(false)
        .frame(egui::Frame::NONE.inner_margin(Margin { left: 0, right: 0, top: 7, bottom: 0 }));
    let laid_out = panel.show(ui, |ui| {
        let row = ui.available_rect_before_wrap();
        let mut free = Rect::from_min_size(row.min, egui::vec2(row.width(), HEIGHT));
        ui.allocate_rect(free, Sense::hover());
        let mut zoom = [None; 2];
        let right = UiBuilder::new().max_rect(free).layout(Layout::right_to_left(Align::Center));
        let used = ui.scope_builder(right, |ui| {
            // Taller buttons would sit below the counter's line.
            ui.spacing_mut().interact_size.y = HEIGHT;
            if st.settings.editor_show_zoom {
                zoom = zoom::control(ui, st, pal, free.width(), actions);
                ui.add_space(8.0);
            }
            if links && st.settings.editor_show_backlinks {
                linking::footer_button(ui, st, pal, actions);
            }
        });
        let used = used.response.rect;
        if used.width() > 1.0 {
            free.max.x = (used.left() - 12.0).max(free.left());
        }
        Strip { room: free, zoom }
    });
    laid_out.inner
}

/// The left end of the strip, in the room `reserve` left.
pub(super) fn show(ui: &mut egui::Ui, st: &mut AppState, strip: &Strip, pal: &Palette) {
    let left = UiBuilder::new().max_rect(strip.room).layout(Layout::left_to_right(Align::Center));
    let mut ui = ui.new_child(left);
    ui.spacing_mut().interact_size.y = HEIGHT;
    if vim_mode(&mut ui, st, pal) {
        return;
    }
    if st.settings.editor_show_word_count {
        counter(&mut ui, st, pal);
    } else {
        st.editor.counter = Default::default();
    }
    if let Some(vim) = editor::vim::status(&st.editor).filter(|vim| !vim.note.is_empty()) {
        // After the counter, which stays where it is as keys come and go.
        ui.add_space(8.0);
        ui.add(egui::Label::new(RichText::new(vim.note).small().monospace()).truncate());
    }
}

/// With Vim mode on, the mode at the very start. While a search or command is
/// typed it takes the whole strip: `true` then.
fn vim_mode(ui: &mut egui::Ui, st: &AppState, pal: &Palette) -> bool {
    let Some(vim) = editor::vim::status(&st.editor) else { return false };
    let font = egui::TextStyle::Small.resolve(ui.style());
    if let Some((kind, text)) = vim.prompt {
        let font = FontId::monospace(font.size + 1.0);
        // A tab is as wide as that when it is drawn.
        let line = format!("{kind}{text}").replace('\t', "    ");
        // Its end shows when it is longer than the strip.
        let letter = ui.fonts_mut(|f| f.glyph_width(&font, 'n')).max(1.0);
        let fits = (ui.available_width() / letter) as usize;
        let from = line.char_indices().rev().nth(fits.saturating_sub(2)).map_or(0, |(i, _)| i);
        let shown = ui.add(egui::Label::new(RichText::new(&line[from..]).font(font)).extend());
        let caret = ui.visuals().text_cursor.stroke;
        ui.painter().vline(shown.rect.right() + 1.5, shown.rect.y_range(), Stroke::new(1.5, caret.color));
        return true;
    }
    // As wide as the longest, so the counter beside it stays in place.
    let layout = |ui: &egui::Ui, mode: &str, color| ui.painter().layout_no_wrap(mode.to_owned(), font.clone(), color);
    let width = editor::vim::MODES.iter().map(|mode| layout(ui, mode, pal.muted).size().x).fold(0.0, f32::max);
    let color = if vim.mode == "NORMAL" { pal.muted } else { pal.accent };
    let name = layout(ui, vim.mode, color);
    // As high as the counter's button, so the two are level.
    let height = ui.available_height().max(ui.spacing().interact_size.y);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width + 6.0, height), Sense::hover());
    ui.painter().galley(egui::pos2(rect.left(), rect.center().y - name.size().y / 2.0), name, color);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, vim.mode));
    response.on_hover_text("Vim mode, from Settings > Notes");
    false
}

/// Runs the editor so that a click on the counter, on the zoom control or in
/// their menus leaves the text focused: what is selected stays selected, and
/// counted, and typing goes on after zooming.
pub(super) fn keep_focus<R>(ui: &mut egui::Ui, strip: &Strip, counter: [Option<Rect>; 2], editor: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let ctx = ui.ctx().clone();
    let over = ctx.input(|i| i.pointer.interact_pos()).is_some_and(|p| counter.iter().chain(&strip.zoom).flatten().any(|r| r.contains(p)));
    editor::keep_focus(&ctx, over, || editor(ui))
}

/// The counts Settings chose, as a button that opens all of them.
fn counter(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette) {
    let Some(note) = st.open_note.as_ref().or(st.outside.as_ref().map(|d| &d.note)) else { return };
    editor::update_counter(ui.ctx(), note, &mut st.editor, &st.settings);
    let font = egui::TextStyle::Small.resolve(ui.style());
    let label = st.editor.counter.label(|s| {
        ui.painter().layout_no_wrap(s.to_owned(), font.clone(), pal.muted).size().x <= ui.available_width()
    });
    let label = if label.is_empty() { "Word count" } else { label };
    let button = egui::Button::new(RichText::new(label).small().color(pal.muted)).frame(false).truncate();
    let button = ui.add(button).on_hover_text("Every count, and which to show here");
    let menu = egui::Popup::menu(&button)
        .align(RectAlign::TOP_START)
        .gap(4.0)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| counter_menu(ui, st, pal));
    st.editor.counter.places = [Some(button.rect), menu.map(|m| m.response.rect)];
}

/// Every count of the document (and of the selected text), each with a box
/// that shows or hides it in the strip.
fn counter_menu(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette) {
    let counter = &st.editor.counter;
    let (part, wpm) = (counter.part(), st.settings.reading_speed());
    let rows: Vec<(Count, bool, String)> = st.settings.note_counts.items::<Count>().into_iter()
        .map(|(item, on)| (item, on, item.value(part.as_ref(), &counter.whole, wpm)))
        .collect();
    // As wide as the longest row needs.
    let font = egui::TextStyle::Button.resolve(ui.style());
    let width = |text: &str| ui.painter().layout_no_wrap(text.to_owned(), font.clone(), pal.muted).size().x;
    let longest = rows.iter().map(|(item, _, value)| width(item.label()) + width(value)).fold(0.0, f32::max);
    ui.set_width(longest + ui.spacing().icon_width + 32.0);
    let mut changed = None;
    for (item, mut on, value) in rows {
        ui.horizontal(|ui| {
            if ui.checkbox(&mut on, item.label()).changed() {
                changed = Some((item, on));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.colored_label(pal.muted, value));
        });
    }
    if let Some((item, on)) = changed {
        st.settings.note_counts = st.settings.note_counts.with_shown(item, on);
        st.settings_dirty = true;
    }
    ui.separator();
    if ui.button("Counter settings\u{2026}").clicked() {
        crate::settings_ui::open_counter_settings(ui.ctx(), st);
        ui.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::format::Format;
    use crate::storage::Storage;
    use egui::{Event, Modifiers, PointerButton};

    /// The page of one open document, a frame at a time.
    struct Page {
        ctx: egui::Context,
        st: AppState,
        base: std::path::PathBuf,
        /// Every text the last frame drew, and where.
        drawn: Vec<(Rect, String)>,
    }

    impl Page {
        fn new(name: &str, file: &str, text: &str) -> Self {
            let base = std::env::temp_dir().join(format!("magnetite-footer-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            let ctx = egui::Context::default();
            ctx.set_fonts(theme::builtin_fonts());
            let mut page = Self { ctx, st: AppState::new(Storage::new(base.join("Magnetite"))), base, drawn: Vec::new() };
            let (stem, format) = (display_name(file).trim_end_matches(".txt"), Format::of(file).unwrap());
            page.st.notes.create_note("", stem, format, text).unwrap();
            assert!(open_note(&mut page.st, file));
            editor::jump_to(&mut page.st.editor, text.chars().count());
            page.frames(3);
            assert!(page.st.editor.focused);
            page
        }

        fn frame(&mut self, events: Vec<Event>) {
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 800.0)));
            let input = egui::RawInput { screen_rect, focused: true, events, ..Default::default() };
            let output = self.ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| central(ui, &mut self.st));
            });
            fn walk(shape: &egui::Shape, drawn: &mut Vec<(Rect, String)>) {
                match shape {
                    egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, drawn)),
                    egui::Shape::Text(t) => drawn.push((shape.visual_bounding_rect(), t.galley.text().to_owned())),
                    _ => {}
                }
            }
            self.drawn.clear();
            output.shapes.iter().for_each(|s| walk(&s.shape, &mut self.drawn));
        }

        fn frames(&mut self, n: usize) {
            (0..n).for_each(|_| self.frame(Vec::new()));
        }

        fn click(&mut self, pos: Pos2) {
            let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            self.frame(vec![Event::PointerMoved(pos)]);
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)]);
            self.frames(2);
        }

        fn select(&mut self, chars: std::ops::Range<usize>) {
            editor::set_selection(&mut self.st.editor, chars);
            self.frames(2);
        }

        /// The strip's text, if it shows any.
        fn strip(&self) -> Option<&str> {
            let place = self.st.editor.counter.places[0]?;
            self.drawn.iter().find(|(at, _)| place.expand(1.0).contains_rect(*at)).map(|(_, text)| text.as_str())
        }

        fn find(&self, text: &str) -> Option<Rect> {
            self.drawn.iter().find(|(_, drawn)| drawn == text).map(|(at, _)| *at)
        }
    }

    impl Drop for Page {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn the_strip_follows_typing_and_the_selection() {
        let mut page = Page::new("typing", "Silk.md", "One **two** three");
        assert_eq!(page.strip(), Some("3 words  \u{b7}  13 characters"));
        assert_eq!(page.st.editor.counter.label(|s| s.len() <= 18), "3 words");
        // In the frame it is typed in.
        page.frame(vec![Event::Text(" four".into())]);
        assert_eq!(page.strip(), Some("4 words  \u{b7}  18 characters"));
        page.select(0..9);
        assert_eq!(page.strip(), Some("2 of 4 words  \u{b7}  7 of 18 characters"));
        page.st.settings.count_selection = false;
        page.frames(1);
        assert_eq!(page.strip(), Some("4 words  \u{b7}  18 characters"));
        page.st.settings.count_markup = true;
        page.frames(1);
        assert_eq!(page.strip(), Some("4 words  \u{b7}  22 characters"));
        page.st.settings.editor_show_word_count = false;
        page.frames(1);
        assert_eq!(page.strip(), None);
        assert!(!page.drawn.iter().any(|(_, text)| text.contains("words")));
    }

    #[test]
    fn its_menu_chooses_what_shows_and_leaves_the_selection() {
        let mut page = Page::new("menu", "Silk.md", "One two three\n\nfour");
        page.select(0..3);
        let strip = page.st.editor.counter.places[0].unwrap();
        page.click(strip.center());
        assert!(page.find("Paragraphs").is_some() && page.find("1 of 2").is_some(), "the menu lists every count");
        assert!(page.st.editor.focused);
        page.click(page.find("Paragraphs").unwrap().center());
        page.click(page.find("Characters").unwrap().center());
        assert_eq!(page.strip(), Some("1 of 4 words  \u{b7}  1 of 2 paragraphs"));
        assert!(page.st.settings_dirty && page.st.editor.focused);
        assert_eq!(page.st.editor.selection(), 0..3);
        // Nothing chosen still leaves a way back to the menu.
        page.click(page.find("Paragraphs").unwrap().center());
        page.click(page.find("Words").unwrap().center());
        assert_eq!(page.strip(), Some("Word count"));
        // A click on the text closes the menu.
        page.click(egui::pos2(640.0, 300.0));
        assert!(page.find("Paragraphs").is_none());
    }

    /// Typing in a long document never waits for it to be counted.
    #[test]
    fn a_long_document_is_counted_once_typing_rests() {
        let text = "word ".repeat(12_000);
        let mut page = Page::new("long", "Long.txt", &text);
        assert!(page.strip().unwrap().starts_with("12,000 words"), "at once when it opens");
        page.frame(vec![Event::Text("more".into())]);
        page.frame(vec![Event::Text(" text".into())]);
        assert!(page.strip().unwrap().starts_with("12,000 words"));
        page.select(0..9);
        assert!(page.strip().unwrap().starts_with("12,000 words"));
        std::thread::sleep(std::time::Duration::from_millis(320));
        page.frames(1);
        assert!(page.strip().unwrap().starts_with("2 of 12,002 words"), "{:?}", page.strip());
    }

    #[test]
    fn vim_mode_shows_its_mode_and_what_is_typed() {
        let mut page = Page::new("vim", "Silk.md", "One two three");
        let shows = |page: &Page, text: &str| page.find(text).is_some();
        assert!(!shows(&page, "NORMAL"));
        page.st.settings.vim_mode = true;
        page.frames(2);
        assert!(shows(&page, "NORMAL") && page.strip().is_some());
        let counter = page.st.editor.counter.places[0];
        let text = |page: &mut Page, text: &str| {
            for c in text.chars() {
                page.frame(vec![Event::Text(c.to_string())]);
            }
        };
        text(&mut page, "2d");
        assert!(shows(&page, "2d"));
        assert_eq!(page.st.editor.counter.places[0], counter, "the counter stays in place");
        text(&mut page, "bi");
        assert!(shows(&page, "INSERT") && !shows(&page, "2d"));
        let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        page.frame(vec![key(egui::Key::Escape)]);
        text(&mut page, "V");
        assert!(shows(&page, "VISUAL LINE"));
        text(&mut page, "/th");
        assert!(shows(&page, "/th") && !shows(&page, "VISUAL LINE"));
        // The end of a long one shows.
        text(&mut page, &"long ".repeat(100));
        assert!(page.drawn.iter().any(|(at, text)| text.ends_with("long long ") && at.width() > 400.0 && at.right() < 1280.0));
        page.frame(vec![key(egui::Key::Escape)]);
        page.frame(vec![key(egui::Key::Escape)]);
        text(&mut page, ":w");
        assert!(page.st.open_note.as_ref().unwrap().is_dirty());
        page.frame(vec![key(egui::Key::Enter)]);
        page.frames(1);
        assert!(!page.st.open_note.as_ref().unwrap().is_dirty(), ":w saves");
        page.st.settings.editor_show_word_count = false;
        page.frames(1);
        assert!(shows(&page, "NORMAL") && page.strip().is_none());
        // Reading has no modes.
        editor::toggle_mode(&mut page.st.editor);
        page.frames(2);
        assert!(!shows(&page, "NORMAL"));
    }

    #[test]
    fn documents_from_other_folders_have_it_too() {
        let mut page = Page::new("outside", "Silk.md", "One");
        let doc = page.base.join("Paper.tex");
        std::fs::write(&doc, "\\section{Two words}\n").unwrap();
        assert!(outside::open_path(&mut page.st, &doc));
        page.frames(2);
        assert_eq!(page.strip(), Some("2 words  \u{b7}  9 characters"));
    }
}
