//! The Notes home page, shown while no note is open: the pinned notes, every
//! note by when it was last edited, and the starred notes and notebooks
//! beside them. Opening a notebook or folder shows the same page for what is
//! in it ([`Home::folder`]).
//!
//! The list can be long, so only the rows in view are drawn, and only their
//! notes are read for the words shown under the names ([`Words`]).

use std::collections::HashMap;
use std::ops::Range;

use eframe::egui::{pos2, vec2};

use super::*;
use crate::customize::NoteHome;
use crate::home::{self as shared, shown_of, CAPTION_H, SECTION_GAP};

/// How far the fill of a hovered row goes past its text.
const BLEED: f32 = 8.0;
/// Heights in the list of notes.
const NOTE_H: f32 = 52.0;
const GROUP_GAP: f32 = 16.0;

/// Pinned notes, starred notes and notebooks shown before "Show all".
const FEW_PINNED: usize = 8;
const FEW_STARRED: usize = 8;
const FEW_FOLDERS: usize = 12;

/// Bytes of a note read for the words shown under its name.
const SNIPPET_BYTES: u64 = 2048;
/// Most characters shown of them.
const SNIPPET_CHARS: usize = 200;
/// Most notes whose words are kept (far more than fit in a window).
const WORDS_KEPT: usize = 256;
/// Reading files for one frame stops after this long (a slow disk); the rest
/// are read in the next ones.
const READ_TIME: Duration = Duration::from_millis(6);

#[derive(Default)]
pub(super) struct Home {
    /// The folder whose notes are shown; "" for all of them.
    pub(super) folder: String,
    key: Option<(ScanKey, NaiveDate)>,
    page: Page,
    words: Words,
    /// Which of the shortened sections are shown whole.
    all_pinned: bool,
    all_starred: bool,
    all_folders: bool,
}

/// Leave the note, document or graph for the page of `folder` ("" = Home).
/// What was open is already saved.
pub(super) fn show(st: &mut AppState, folder: &str) {
    st.open_note = None;
    st.outside = None;
    let nui = &mut st.notes_ui;
    nui.graph.shown = false;
    // New notes go where the page is.
    if folder.is_empty() {
        nui.current_folder = Some(String::new());
    } else {
        reveal_folder(nui, folder);
        nui.scroll_to = Some(folder.to_owned());
    }
    nui.home.set_folder(folder);
}

impl Home {
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.page.notes.is_empty()
    }

    fn set_folder(&mut self, folder: &str) {
        if self.folder != folder {
            folder.clone_into(&mut self.folder);
            self.key = None;
            (self.all_pinned, self.all_starred, self.all_folders) = (false, false, false);
        }
    }

    /// Keep showing the folder after it, or one it is in, moved.
    pub(super) fn follow(&mut self, old: &str, new: &str) {
        if let Some(folder) = rewrite_rel(old, new, &self.folder) {
            self.folder = folder;
            self.key = None;
        }
    }
}

// ---------------------------------------------------------------------------
// What the page lists
// ---------------------------------------------------------------------------

/// What the page shows, worked out once per scan. Notes and folders are
/// indices into `NoteStore::entries`.
#[derive(Default)]
struct Page {
    /// Every note in the folder, the last edited first.
    notes: Vec<(usize, Option<NaiveDateTime>)>,
    groups: Vec<Group>,
    pinned: Vec<usize>,
    /// The folders directly in the folder, each with how many notes are in it.
    folders: Vec<(usize, usize)>,
}

/// Notes in a row that were last edited around the same time.
#[derive(Debug, PartialEq, Eq)]
struct Group {
    label: String,
    notes: Range<usize>,
}

impl Group {
    fn height(&self) -> f32 {
        CAPTION_H + self.notes.len() as f32 * NOTE_H
    }

    /// Which of the group's notes are between `top` and `bottom`, measured
    /// from the group's own top.
    fn between(&self, top: f32, bottom: f32) -> Range<usize> {
        let row = |y: f32| ((y - CAPTION_H) / NOTE_H).clamp(0.0, self.notes.len() as f32);
        self.notes.start + row(top).floor() as usize..self.notes.start + row(bottom).ceil() as usize
    }
}

impl Page {
    fn build(entries: &[NoteEntry], is_pinned: impl Fn(&str) -> bool, folder: &str, today: NaiveDate) -> Self {
        let mut page = Page::default();
        for (i, e) in entries.iter().enumerate() {
            if !folder.is_empty() && !is_within(&e.rel, folder) {
                continue;
            }
            if e.is_dir {
                if parent_rel(&e.rel) == folder {
                    page.folders.push((i, 0));
                }
                continue;
            }
            // The tree lists what is in a folder right after it.
            if let Some((dir, count)) = page.folders.last_mut() {
                *count += usize::from(is_within(&e.rel, &entries[*dir].rel));
            }
            if is_pinned(&e.rel) {
                page.pinned.push(i);
            }
            page.notes.push((i, None));
        }
        // Notes edited at the same moment keep the tree's order.
        page.notes.sort_by_key(|(i, _)| std::cmp::Reverse(entries[*i].modified));
        for (n, (i, edited)) in page.notes.iter_mut().enumerate() {
            *edited = entries[*i].modified.and_then(local_time);
            let label = period(edited.map(|t| t.date()), today);
            match page.groups.last_mut() {
                Some(g) if g.label == label => g.notes.end = n + 1,
                _ => page.groups.push(Group { label: label.into_owned(), notes: n..n + 1 }),
            }
        }
        page
    }
}

/// `None` for a time no calendar has (a damaged or foreign disk can claim one).
pub(crate) fn local_time(t: SystemTime) -> Option<NaiveDateTime> {
    let secs = match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).ok()?,
        Err(e) => i64::try_from(e.duration().as_secs()).ok()?.checked_neg()?,
    };
    Some(chrono::DateTime::from_timestamp(secs, 0)?.with_timezone(&chrono::Local).naive_local())
}

/// The caption notes edited on `day` go under.
fn period(day: Option<NaiveDate>, today: NaiveDate) -> std::borrow::Cow<'static, str> {
    let Some(day) = day else { return "No date".into() };
    match (today - day).num_days() {
        ..=0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => "Previous 7 days".into(),
        7..=29 => "Previous 30 days".into(),
        _ if day.year() == today.year() => day.format("%B").to_string().into(),
        _ => day.format("%B %Y").to_string().into(),
    }
}

/// When a note was edited, as short as its caption allows: a time, a
/// weekday or a date.
fn stamp(t: NaiveDateTime, today: NaiveDate) -> String {
    match (today - t.date()).num_days() {
        0 | 1 => crate::widgets::written_time(t.time()),
        2..=6 => t.format("%a").to_string(),
        _ if t.year() == today.year() => t.format("%b %-d").to_string(),
        _ => t.format("%b %-d, %Y").to_string(),
    }
}

// ---------------------------------------------------------------------------
// The first words of notes
// ---------------------------------------------------------------------------

/// The first words of the notes in view, read again only when a file changes.
#[derive(Default)]
struct Words {
    /// Whether .txt documents were read as Markdown.
    markdown_in_text: bool,
    kept: HashMap<String, (Option<SystemTime>, u64, String)>,
    /// When reading for this frame began.
    began: Option<Instant>,
    /// Some notes weren't read this frame.
    late: bool,
}

impl Words {
    fn start_frame(&mut self, markdown_in_text: bool) {
        if self.markdown_in_text != markdown_in_text {
            self.markdown_in_text = markdown_in_text;
            self.kept.clear();
        }
        self.began = None;
        self.late = false;
    }

    fn of(&mut self, notes: &crate::notes::store::NoteStore, e: &NoteEntry) -> &str {
        let current = |k: &(Option<SystemTime>, u64, String)| k.0 == e.modified && k.1 == e.len;
        if !self.kept.get(&e.rel).is_some_and(current) {
            // At least one a frame, however slow.
            if self.began.is_some_and(|t| t.elapsed() > READ_TIME) {
                self.late = true;
                return self.kept.get(&e.rel).map_or("", |k| &k.2);
            }
            self.began.get_or_insert_with(Instant::now);
            if self.kept.len() >= WORDS_KEPT {
                self.kept.clear();
            }
            self.kept.insert(e.rel.clone(), (e.modified, e.len, snippet(notes, e, self.markdown_in_text)));
        }
        self.kept.get(&e.rel).map_or("", |k| &k.2)
    }
}

/// The first words of a note: in Markdown, front matter, its title heading
/// and marks left out; other documents as written. Reads only the start of
/// the file.
fn snippet(store: &crate::notes::store::NoteStore, e: &NoteEntry, markdown_in_text: bool) -> String {
    use std::io::Read;
    let Ok(path) = store.abs(&e.rel) else { return String::new() };
    let mut bytes = Vec::new();
    if std::fs::File::open(path).and_then(|f| f.take(SNIPPET_BYTES).read_to_end(&mut bytes)).is_err() {
        return String::new();
    }
    let markdown = Format::of(&e.rel).unwrap_or_default().editing(markdown_in_text) == Format::Markdown;
    snippet_of(&String::from_utf8_lossy(&bytes), &e.name, markdown)
}

fn snippet_of(text: &str, title: &str, markdown: bool) -> String {
    let mut lines = text.lines().peekable();
    // YAML front matter.
    if markdown && lines.peek().is_some_and(|l| l.trim() == "---") {
        lines.next();
        for line in lines.by_ref() {
            if line.trim() == "---" {
                break;
            }
        }
    }
    let mut out = String::new();
    let mut fence = Default::default();
    for line in lines {
        let open = fence;
        let code = markdown && crate::notes::markdown::fenced_line(line, &mut fence);
        if code && open != fence {
            // The marks around a code block, and the name of its language.
            continue;
        }
        if !markdown || code {
            // Plain text and code keep every character; only lines join.
            let plain = if code { crate::notes::markdown::quote_prefix(line).1.trim() } else { line.trim() };
            if !plain.is_empty() {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(plain);
            }
            if out.chars().count() >= SNIPPET_CHARS {
                break;
            }
            continue;
        }
        // A picture's code says nothing here.
        let mut shown = std::borrow::Cow::Borrowed(line);
        for image in crate::notes::markdown::images(line).into_iter().rev() {
            let shown = shown.to_mut();
            shown.replace_range(image.markup.clone(), "");
            if shown[..image.markup.start].ends_with(' ') && shown[image.markup.start..].starts_with(' ') {
                shown.remove(image.markup.start);
            }
        }
        if shown.contains("[[") {
            shown = super::linking::links_as_text(&shown).into();
        }
        let plain = shown
            .trim()
            .trim_start_matches(['#', '>', '-', '*', '+'])
            .trim_start()
            .trim_start_matches("[ ] ")
            .trim_start_matches("[x] ")
            .trim();
        if plain.is_empty() || (out.is_empty() && plain.eq_ignore_ascii_case(title.trim())) || plain.chars().all(|c| matches!(c, '-' | '=' | '*' | '_' | '|' | ':' | ' ')) {
            continue;
        }
        if !out.is_empty() {
            // Lines become sentences: "Monday sync. Ship it", not "Monday sync Ship it".
            if out.ends_with(|c: char| c.is_alphanumeric()) {
                out.push('.');
            }
            out.push(' ');
        }
        let mut before = ' ';
        let mut chars = plain.chars().peekable();
        while let Some(c) = chars.next() {
            // An underscore inside a word, such as a file's name, is no mark.
            let inside = c == '_' && before.is_alphanumeric() && chars.peek().is_some_and(|n| n.is_alphanumeric());
            if inside || !matches!(c, '*' | '_' | '`' | '[' | ']') {
                out.push(c);
            }
            before = c;
        }
        if out.chars().count() >= SNIPPET_CHARS {
            break;
        }
    }
    if out.chars().count() > SNIPPET_CHARS {
        let cut: String = out.chars().take(SNIPPET_CHARS).collect();
        return format!("{}\u{2026}", cut.trim_end());
    }
    out
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

pub(super) fn page(ui: &mut egui::Ui, st: &mut AppState) {
    outside::load_recent(st);
    let base = theme::current(ui);
    // A theme's cards can be the colour of the page behind them; these have
    // no border, so they are mixed to stand out in every theme.
    let pal = Palette { card: theme::mix(base.base, base.text, 0.05), card_hover: theme::mix(base.base, base.text, 0.09), ..theme::palette(ui, &st.settings) };
    let mut home = std::mem::take(&mut st.notes_ui.home);
    let key = Some((scan_key(st), st.today));
    if home.key != key {
        // The nearest folder that is still there.
        while !home.folder.is_empty() && !is_dir(&st.notes.entries, &home.folder) {
            home.folder = parent_rel(&home.folder).to_owned();
        }
        home.page = Page::build(&st.notes.entries, |rel| st.notes.marks.is_pinned(rel), &home.folder, st.today);
        home.key = key;
    }
    home.words.start_frame(st.settings.markdown_in_text);
    let mut actions: Vec<Action> = Vec::new();
    // Each folder keeps its own scroll position.
    let salt = ("notes_home", home.folder.clone());
    shared::page(ui, salt, |ui| contents(ui, st, &mut home, &pal, &mut actions));
    if home.words.late {
        ui.ctx().request_repaint();
    }
    st.notes_ui.home = home;
    apply_all(ui, st, actions);
}

fn contents(ui: &mut egui::Ui, st: &AppState, home: &mut Home, pal: &Palette, actions: &mut Vec<Action>) {
    ui.add_space(if ui.available_width() < 465.0 { 4.0 } else { 12.0 });
    header(ui, st, &home.folder, home.page.notes.len(), pal, actions);
    if !st.notes_ui.link_problems.is_empty() {
        ui.add_space(12.0);
        linking::problems_banner(ui, st, pal, actions);
    }
    let at_home = home.folder.is_empty();
    let starred: Vec<&NoteEntry> = if at_home { st.notes.starred().collect() } else { Vec::new() };
    // The page of a folder lists what is in it, whatever Home shows.
    let shown = if at_home { st.settings.note_home.shown() } else { vec![NoteHome::Pinned, NoteHome::Notebooks, NoteHome::Notes] };
    let sections: Vec<NoteHome> = shown
        .into_iter()
        .filter(|s| match s {
            NoteHome::Pinned => !home.page.pinned.is_empty(),
            // Says how to start when there are none.
            NoteHome::Notes => true,
            NoteHome::Starred => !starred.is_empty(),
            NoteHome::Notebooks => !home.page.folders.is_empty(),
            NoteHome::Outside => outside::any_recent(st),
        })
        .collect();
    if sections.is_empty() {
        if shared::nothing::<NoteHome>(ui, &st.settings, pal) {
            actions.push(Action::HomeLayout(Default::default()));
        }
        return;
    }
    ui.add_space(SECTION_GAP - 4.0);
    // On a narrow page the notes come last, as their list can be long.
    shared::columns(ui, &sections, Some(NoteHome::Notes), at_home, |ui, section| match section {
        NoteHome::Pinned => pinned(ui, st, home, pal, actions),
        NoteHome::Notes => notes(ui, st, home, pal, actions),
        NoteHome::Starred => stars(ui, st, &starred, &mut home.all_starred, pal, actions),
        NoteHome::Notebooks if ui.available_width() > shared::RAIL_W => folder_tiles(ui, st, home, pal, actions),
        NoteHome::Notebooks => folder_rows(ui, st, home, pal, actions),
        NoteHome::Outside => outside::recent_section(ui, st, pal, actions),
    });
}

/// The caption of a part of the page.
pub(super) fn caption(ui: &mut egui::Ui, text: &str, pal: &Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), CAPTION_H), Sense::hover());
    paint_caption(ui, rect.left_top(), text, rect.width(), pal);
}

fn paint_caption(ui: &egui::Ui, at: Pos2, text: &str, max_w: f32, pal: &Palette) {
    paint_truncated(ui.painter(), at + vec2(0.0, 8.0), text, theme::bold(12.5), pal.muted, max_w);
}

/// The page's name (and for a folder, where it is), how many notes there
/// are, and what can be made or opened.
fn header(ui: &mut egui::Ui, st: &AppState, folder: &str, count: usize, pal: &Palette, actions: &mut Vec<Action>) {
    let narrow = ui.available_width() < 465.0;
    if !folder.is_empty() {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            let mut crumb = |ui: &mut egui::Ui, text: &str, to: &str| {
                let r = ui.add(egui::Button::new(RichText::new(text).size(13.0).color(pal.muted)).frame(false).truncate());
                if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    actions.push(Action::OpenFolder(to.to_owned()));
                }
                ui.label(RichText::new("\u{203a}").color(pal.muted));
            };
            crumb(ui, "Home", "");
            for (end, _) in folder.match_indices('/') {
                if ui.available_width() < 60.0 {
                    break;
                }
                crumb(ui, st.notes.titles.folder_label(&folder[..end]), &folder[..end]);
            }
        });
    }
    let name = |ui: &mut egui::Ui| {
        let title = if folder.is_empty() { "Notes" } else { st.notes.titles.folder_label(folder) };
        let title = RichText::new(title).size(20.0).color(ui.visuals().strong_text_color());
        // Leaves the count its room beside a long name.
        ui.scope(|ui| {
            ui.set_max_width((ui.available_width() - 80.0).max(60.0));
            ui.add(egui::Label::new(title).truncate());
        });
        if count > 0 {
            ui.label(RichText::new(plural(count, "note")).size(13.0).color(pal.muted));
        }
    };
    let buttons = |ui: &mut egui::Ui, actions: &mut Vec<Action>| {
        let (target, place) = if folder.is_empty() { (None, target_folder(st)) } else { (Some(folder.to_owned()), folder.to_owned()) };
        let tip = if place.is_empty() { "A new note outside your notebooks".to_owned() } else { format!("A new note in \u{201c}{}\u{201d}", st.notes.titles.folder_path(&place)) };
        if ui.add(crate::widgets::primary(ui, "New note")).on_hover_text(st.keymap.tip(&tip, Shortcut::NewNote)).clicked() {
            actions.push(Action::NewNote(target));
        }
        if folder.is_empty() && icons::labeled_button(ui, Icon::Calendar, "Today\u{2019}s note").on_hover_text("Open or create today\u{2019}s daily note").clicked() {
            actions.push(Action::Daily);
        }
        let more = icons::button(ui, Icon::More, false, "New document, notebook or template, or open a file");
        let keys = [st.keymap.hint(Shortcut::NewNote), st.keymap.hint(Shortcut::OpenFile)];
        egui::Popup::menu(&more).show(|ui| {
            let default = st.settings.note_kind().note_format();
            let target = target_folder(st);
            actions_menu(ui, |ui| new_menu(ui, [&keys[0], &keys[1]], default, &target, &st.settings.daily_notebook(), &st.notes.titles.folder_path(&target), actions));
        });
    };
    // The buttons first: a long name is cut short beside them.
    shared::header_row(ui, |ui| {
        if folder.is_empty() {
            if let Some(layout) = shared::customize_button::<NoteHome>(ui, &st.settings) {
                actions.push(Action::HomeLayout(layout));
            }
        }
        if !narrow {
            buttons(ui, actions);
        }
        ui.with_layout(Layout::left_to_right(Align::Center), name);
    });
    if narrow {
        ui.horizontal_wrapped(|ui| buttons(ui, actions));
    }
}

/// "Show all 14" / "Show fewer" under a shortened section.
fn more_button(ui: &mut egui::Ui, len: usize, few: usize, all: &mut bool, pal: &Palette) {
    if shown_of(len, few, false) == len {
        return;
    }
    let text = if *all { "Show fewer".to_owned() } else { format!("Show all {len}") };
    ui.add_space(4.0);
    if ui.add(egui::Button::new(RichText::new(text).size(12.5).color(pal.muted)).frame(false)).clicked() {
        *all = !*all;
    }
}

fn pinned(ui: &mut egui::Ui, st: &AppState, home: &mut Home, pal: &Palette, actions: &mut Vec<Action>) {
    let Home { page, words, all_pinned, .. } = home;
    caption(ui, "Pinned", pal);
    ui.add_space(4.0);
    let shown = shown_of(page.pinned.len(), FEW_PINNED, *all_pinned);
    // Up to three share a wide page; more make a fourth column.
    let min_w = if shown <= 3 { 260.0 } else { 200.0 };
    card_grid(ui, shown, min_w, 112.0, |ui, n, rect| {
        if let Some(e) = page.pinned.get(n).and_then(|&i| st.notes.entries.get(i)) {
            note_card(ui, st, rect, e, words, pal, actions);
        }
    });
    more_button(ui, page.pinned.len(), FEW_PINNED, all_pinned, pal);
}

/// Lays out `count` cards at least `min_w` wide, as many to a line as fit,
/// and draws each with `card(ui, index, rect)`.
fn card_grid(ui: &mut egui::Ui, count: usize, min_w: f32, h: f32, mut card: impl FnMut(&mut egui::Ui, usize, Rect)) {
    const GAP: f32 = 12.0;
    let width = ui.available_width();
    let per_line = (((width + GAP) / (min_w + GAP)).floor() as usize).clamp(1, 4);
    let card_w = (width - GAP * (per_line - 1) as f32) / per_line as f32;
    let lines = count.div_ceil(per_line) as f32;
    let (area, _) = ui.allocate_exact_size(vec2(width, (lines * (h + GAP) - GAP).max(0.0)), Sense::hover());
    for n in 0..count {
        let at = vec2((n % per_line) as f32 * (card_w + GAP), (n / per_line) as f32 * (h + GAP));
        let rect = Rect::from_min_size(area.min + at, vec2(card_w, h));
        if ui.is_rect_visible(rect) {
            card(ui, n, rect);
        }
    }
}

fn paint_card(ui: &egui::Ui, rect: Rect, resp: &egui::Response, pal: &Palette) {
    let lit = resp.hovered() || resp.has_focus();
    ui.painter().rect_filled(rect, theme::card_radius(), if lit { pal.card_hover } else { pal.card });
}

fn note_card(ui: &mut egui::Ui, st: &AppState, rect: Rect, e: &NoteEntry, words: &mut Words, pal: &Palette, actions: &mut Vec<Action>) {
    let resp = ui.interact(rect, ui.id().with(("note_card", &e.rel)), Sense::click());
    paint_card(ui, rect, &resp, pal);
    let inner = rect.shrink2(vec2(16.0, 14.0));
    let painter = ui.painter_at(rect);
    paint_label(&painter, inner.left_top() + vec2(0.0, 8.0), &e.name, e.shown_ext(), theme::bold(14.5), ui.visuals().strong_text_color(), pal.muted, inner.width());
    let color = theme::mix(ui.visuals().text_color(), pal.muted, 0.55);
    let format = TextFormat { line_height: Some(17.0), ..TextFormat::simple(FontId::proportional(12.5), color) };
    let mut job = LayoutJob::single_section(words.of(&st.notes, e).to_owned(), format);
    job.wrap = TextWrapping { max_width: inner.width(), max_rows: 2, break_anywhere: false, overflow_character: Some('\u{2026}') };
    painter.galley(inner.left_top() + vec2(0.0, 23.0), painter.layout_job(job), color);
    let folder = st.notes.titles.folder_label(parent_rel(&e.rel));
    let when = e.modified.map(|t| relative_time(t, SystemTime::now())).unwrap_or_default();
    let about = if folder.is_empty() || when.is_empty() { format!("{folder}{when}") } else { format!("{folder}  \u{b7}  {when}") };
    paint_truncated(&painter, pos2(inner.left(), inner.bottom() - 6.0), &about, FontId::proportional(11.5), pal.muted, inner.width());
    note_clicks(ui, st, &resp, e, pal, actions);
}

/// Every note under captions that say when it was edited. Only the rows in
/// view are drawn.
fn notes(ui: &mut egui::Ui, st: &AppState, home: &mut Home, pal: &Palette, actions: &mut Vec<Action>) {
    let Home { folder, page, words, .. } = home;
    if page.notes.is_empty() {
        if folder.is_empty() {
            empty(ui, pal, &st.keymap.hint(Shortcut::NewNote));
        } else {
            let what = if st.notes.entries.iter().any(|e| e.rel == *folder && e.is_notebook()) { "notebook" } else { "folder" };
            ui.label(RichText::new(format!("No notes in this {what} yet.")).color(pal.muted));
        }
        return;
    }
    let gaps = GROUP_GAP * page.groups.len().saturating_sub(1) as f32;
    let height = page.groups.iter().map(Group::height).sum::<f32>() + gaps;
    let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let view = ui.clip_rect();
    let mut top = area.top();
    for g in &page.groups {
        if top > view.bottom() {
            break;
        }
        if top + g.height() >= view.top() {
            paint_caption(ui, pos2(area.left(), top), &g.label, area.width(), pal);
            for n in g.between(view.top() - top, view.bottom() - top) {
                let y = top + CAPTION_H + (n - g.notes.start) as f32 * NOTE_H;
                let rect = Rect::from_min_size(pos2(area.left(), y), vec2(area.width(), NOTE_H));
                if let Some((e, edited)) = page.notes.get(n).and_then(|&(i, edited)| Some((st.notes.entries.get(i)?, edited))) {
                    note_row(ui, st, rect, e, edited, folder, words, pal, actions);
                }
            }
        }
        top += g.height() + GROUP_GAP;
    }
}

#[allow(clippy::too_many_arguments)]
fn note_row(ui: &mut egui::Ui, st: &AppState, rect: Rect, e: &NoteEntry, edited: Option<NaiveDateTime>, folder: &str, words: &mut Words, pal: &Palette, actions: &mut Vec<Action>) {
    let resp = ui.interact(rect, ui.id().with(("note_row", &e.rel)), Sense::click());
    paint_hover(ui, rect, &resp, pal);
    let painter = ui.painter();
    let (name_y, words_y) = (rect.top() + 17.0, rect.top() + 36.0);
    let mut right = rect.right();
    if let Some(t) = edited {
        let when = painter.layout_no_wrap(stamp(t, st.today), FontId::proportional(12.0), pal.muted);
        right -= when.size().x;
        painter.galley(pos2(right, name_y - when.size().y / 2.0), when, pal.muted);
        right -= 12.0;
    }
    paint_label(painter, pos2(rect.left(), name_y), &e.name, e.shown_ext(), theme::bold(14.0), ui.visuals().strong_text_color(), pal.muted, right - rect.left());
    let font = FontId::proportional(12.5);
    let mut job = LayoutJob::default();
    let parent = parent_rel(&e.rel);
    if parent != folder {
        job.append(st.notes.titles.folder_label(parent), 0.0, TextFormat::simple(font.clone(), ui.visuals().text_color()));
    }
    let gap = if job.is_empty() { 0.0 } else { 10.0 };
    job.append(words.of(&st.notes, e), gap, TextFormat::simple(font, pal.muted));
    job.wrap = TextWrapping::truncate_at_width(rect.width());
    let line = painter.layout_job(job);
    painter.galley(pos2(rect.left(), words_y - line.size().y / 2.0), line, pal.muted);
    note_clicks(ui, st, &resp, e, pal, actions);
}

pub(super) fn paint_hover(ui: &egui::Ui, rect: Rect, resp: &egui::Response, pal: &Palette) {
    if resp.hovered() || resp.has_focus() {
        ui.painter().rect_filled(rect.expand2(vec2(BLEED, 0.0)), theme::radius(), pal.card_hover);
    }
}

/// What a note's card or row does: a click opens it, a right-click shows
/// its options, and hovering says where it is.
fn note_clicks(ui: &egui::Ui, st: &AppState, resp: &egui::Response, e: &NoteEntry, pal: &Palette, actions: &mut Vec<Action>) {
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), e.label()));
    if resp.clicked() {
        actions.push(Action::Open(e.rel.clone()));
    }
    resp.context_menu(|ui| actions_menu(ui, |ui| note_menu(ui, st, e, pal, actions)));
    resp.clone().on_hover_ui(|ui| {
        ui.label(&e.rel);
        if let Some(t) = e.modified {
            ui.label(RichText::new(format!("Edited {}", relative_time(t, SystemTime::now()))).small().color(pal.muted));
        }
    });
}

fn note_menu(ui: &mut egui::Ui, st: &AppState, e: &NoteEntry, pal: &Palette, actions: &mut Vec<Action>) {
    ui.set_min_width(180.0);
    // The keys act on the open note, so they aren't shown here.
    mark_items(ui, &e.rel, &st.notes.marks, ["", ""], actions);
    ui.separator();
    ui.menu_button("Move to", |ui| move_menu(ui, e, &st.notes.entries, actions));
    if ui.button("Show in sidebar").clicked() {
        actions.push(Action::RevealNote(e.rel.clone()));
        ui.close();
    }
    settings_item(ui, &e.rel, actions);
    ui.separator();
    if ui.button("Archive").clicked() {
        actions.push(Action::Archive(e.rel.clone()));
        ui.close();
    }
    if ui.button(RichText::new("Delete\u{2026}").color(pal.danger)).clicked() {
        actions.push(Action::Delete(e.rel.clone()));
        ui.close();
    }
}

/// A row beside the notes: an icon, a name and a count.
fn rail_row(ui: &mut egui::Ui, e: &NoteEntry, icon: Icon, color: Color32, count: Option<usize>, pal: &Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
    if ui.is_rect_visible(rect) {
        paint_hover(ui, rect, &resp, pal);
        paint_item(ui, rect, e, icon, color, count, pal);
    }
    resp
}

fn paint_item(ui: &egui::Ui, rect: Rect, e: &NoteEntry, icon: Icon, color: Color32, count: Option<usize>, pal: &Palette) {
    let (painter, y) = (ui.painter(), rect.center().y);
    icons::paint(painter, pos2(rect.left() + 8.0, y), icon, color);
    let mut right = rect.right();
    if let Some(n) = count {
        let n = painter.layout_no_wrap(n.to_string(), FontId::proportional(12.0), pal.muted);
        right -= n.size().x;
        painter.galley(pos2(right, y - n.size().y / 2.0), n, pal.muted);
        right -= 10.0;
    }
    let x = rect.left() + 26.0;
    paint_label(painter, pos2(x, y), &e.name, e.shown_ext(), FontId::proportional(14.0), ui.visuals().text_color(), pal.muted, right - x);
}

fn stars(ui: &mut egui::Ui, st: &AppState, starred: &[&NoteEntry], all: &mut bool, pal: &Palette, actions: &mut Vec<Action>) {
    caption(ui, "Starred", pal);
    for e in &starred[..shown_of(starred.len(), FEW_STARRED, *all)] {
        let resp = rail_row(ui, e, Icon::StarFilled, pal.warn, None, pal);
        note_clicks(ui, st, &resp, e, pal, actions);
    }
    more_button(ui, starred.len(), FEW_STARRED, all, pal);
}

fn folder_rows(ui: &mut egui::Ui, st: &AppState, home: &mut Home, pal: &Palette, actions: &mut Vec<Action>) {
    let folders = &home.page.folders;
    caption(ui, "Notebooks", pal);
    for &(i, count) in &folders[..shown_of(folders.len(), FEW_FOLDERS, home.all_folders)] {
        if let Some(e) = st.notes.entries.get(i) {
            let resp = rail_row(ui, e, entry_icon(e), pal.accent, Some(count), pal);
            folder_clicks(ui, &resp, e, count, actions);
        }
    }
    more_button(ui, folders.len(), FEW_FOLDERS, &mut home.all_folders, pal);
}

fn folder_tiles(ui: &mut egui::Ui, st: &AppState, home: &mut Home, pal: &Palette, actions: &mut Vec<Action>) {
    let folders = &home.page.folders;
    let entry = |n: usize| folders.get(n).and_then(|&(i, count)| Some((st.notes.entries.get(i)?, count)));
    let plain = (0..folders.len()).all(|n| entry(n).is_some_and(|(e, _)| !e.is_notebook()));
    caption(ui, if plain { "Folders" } else { "Notebooks" }, pal);
    ui.add_space(4.0);
    card_grid(ui, shown_of(folders.len(), FEW_FOLDERS, home.all_folders), 170.0, 44.0, |ui, n, rect| {
        if let Some((e, count)) = entry(n) {
            let resp = ui.interact(rect, ui.id().with(("folder_tile", &e.rel)), Sense::click());
            paint_card(ui, rect, &resp, pal);
            paint_item(ui, rect.shrink2(vec2(12.0, 0.0)), e, entry_icon(e), pal.accent, Some(count), pal);
            folder_clicks(ui, &resp, e, count, actions);
        }
    });
    more_button(ui, folders.len(), FEW_FOLDERS, &mut home.all_folders, pal);
}

fn folder_clicks(ui: &egui::Ui, resp: &egui::Response, e: &NoteEntry, count: usize, actions: &mut Vec<Action>) {
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &e.name));
    if resp.clicked() {
        actions.push(Action::OpenFolder(e.rel.clone()));
    }
    resp.context_menu(|ui| {
        crate::widgets::menu(ui);
        if ui.button("New note here").clicked() {
            actions.push(Action::NewNote(Some(e.rel.clone())));
            ui.close();
        }
        if ui.button("Show in sidebar").clicked() {
            actions.push(Action::RevealDir(e.rel.clone()));
            ui.close();
        }
    });
    resp.clone().on_hover_ui(|ui| {
        ui.label(format!("{}: {}", e.name, plural(count, "note")));
    });
}

/// What the page shows before there is any note: a way to start.
fn empty(ui: &mut egui::Ui, pal: &Palette, shortcut: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(32.0);
        crate::widgets::empty_art(ui, Icon::Page);
        ui.add_space(8.0);
        ui.label(RichText::new("No notes yet").size(17.0));
        let hint = if shortcut.is_empty() {
            "Choose New note, or create or open a file in another folder.".to_owned()
        } else {
            format!("Press {shortcut} to write a note, or create or open a file in another folder.")
        };
        ui.label(RichText::new(hint).color(pal.muted));
        ui.label(RichText::new("Notes are saved as local files.").small().color(pal.muted));
        ui.add_space(32.0);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 86_400;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn note(rel: &str, edited: Option<SystemTime>) -> NoteEntry {
        NoteEntry { modified: edited, ..NoteEntry::test(rel, false) }
    }

    #[test]
    fn notes_are_listed_newest_first_under_when_they_were_edited() {
        let now = chrono::Local::now().naive_local().date().and_hms_opt(12, 0, 0).unwrap();
        let noon = SystemTime::from(now.and_local_timezone(chrono::Local).earliest().unwrap());
        let ago = |days: u64| Some(noon - Duration::from_secs(days * DAY));
        let entries = [
            NoteEntry { modified: ago(0), ..NoteEntry::test("School", true) }, // folders aren't listed
            note("School/Old.md", ago(3)),
            note("School/New.md", ago(0)),
            note("Lost.md", None),
            note("Same time.md", ago(3)),
            note("Yesterday.md", ago(1)),
        ];
        let page = Page::build(&entries, |rel| rel == "Lost.md", "", now.date());
        assert_eq!(page.notes.iter().map(|n| n.0).collect::<Vec<_>>(), [2, 5, 1, 4, 3]);
        let groups: Vec<_> = page.groups.iter().map(|g| (g.label.as_str(), g.notes.clone())).collect();
        assert_eq!(groups, [("Today", 0..1), ("Yesterday", 1..2), ("Previous 7 days", 2..4), ("No date", 4..5)]);
        assert_eq!(page.pinned, [3]);
        assert_eq!(page.folders, [(0, 2)]);
        // A folder's page has only what is in it.
        let page = Page::build(&entries, |_| true, "School", now.date());
        assert_eq!(page.notes.iter().map(|n| n.0).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(page.pinned, [1, 2]);
        assert!(page.folders.is_empty());
    }

    #[test]
    fn captions_and_times_get_less_exact_with_age() {
        let today = day(2026, 3, 10);
        let label = |d| period(Some(d), today).into_owned();
        assert_eq!(label(day(2026, 3, 12)), "Today"); // a clock set ahead
        assert_eq!(label(day(2026, 3, 9)), "Yesterday");
        assert_eq!(label(day(2026, 3, 4)), "Previous 7 days");
        assert_eq!(label(day(2026, 3, 3)), "Previous 30 days");
        assert_eq!(label(day(2026, 2, 8)), "February");
        assert_eq!(label(day(2025, 12, 31)), "December 2025");
        let at = |d: NaiveDate| stamp(d.and_hms_opt(9, 5, 0).unwrap(), today);
        assert_eq!(at(today), at(day(2026, 3, 9)));
        assert_eq!(at(day(2026, 3, 4)), "Wed");
        assert_eq!(at(day(2026, 3, 3)), "Mar 3");
        assert_eq!(at(day(2026, 3, 12)), "Mar 12");
        assert_eq!(at(day(2025, 12, 31)), "Dec 31, 2025");
    }

    #[test]
    fn times_outside_the_calendar_do_not_panic() {
        assert!(local_time(SystemTime::UNIX_EPOCH - Duration::from_secs(DAY)).is_some());
        for secs in [u64::from(u32::MAX) * 1_000_000, i64::MAX as u64] {
            for t in [SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(secs)), SystemTime::UNIX_EPOCH.checked_sub(Duration::from_secs(secs))] {
                assert!(t.and_then(local_time).is_none());
            }
        }
    }

    #[test]
    fn folders_count_the_notes_at_every_level_below() {
        let e = NoteEntry::test;
        let entries = [
            e("School", true),
            e("School/Biology", true),
            e("School/Biology/Cells.md", false),
            e("School/Essay.md", false),
            e("Schoolwork.md", false),
            e("Work", true),
            e("Reading.md", false),
        ];
        let page = |folder| Page::build(&entries, |_| false, folder, day(2026, 3, 10));
        assert_eq!(page("").folders, [(0, 2), (5, 0)]);
        assert_eq!(page("").notes.len(), 4);
        assert_eq!(page("School").folders, [(1, 1)]);
        assert_eq!(page("School").notes.len(), 2);
        assert_eq!(page("Work").notes.len(), 0);
    }

    #[test]
    fn only_rows_in_view_are_drawn() {
        let g = Group { label: String::new(), notes: 10..110 };
        assert_eq!(g.between(-500.0, 0.0), 10..10);
        assert_eq!(g.between(0.0, CAPTION_H + 1.0), 10..11);
        assert_eq!(g.between(CAPTION_H + 2.5 * NOTE_H, CAPTION_H + 4.5 * NOTE_H), 12..15);
        assert_eq!(g.between(g.height() - 1.0, 1e6), 109..110);
        assert_eq!(g.between(1e6, 2e6), 110..110);
    }

    #[test]
    fn a_shortened_section_never_hides_a_single_item() {
        assert_eq!([7, 8, 9, 10].map(|n| shown_of(n, 8, false)), [7, 8, 9, 8]);
        assert_eq!(shown_of(10, 8, true), 10);
    }

    fn state(tag: &str) -> (PathBuf, AppState) {
        let root = std::env::temp_dir().join(format!("magnetite-home-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        st.notes.create_dir("", "School").unwrap();
        st.notes.create_dir("School", "Biology").unwrap();
        st.notes.create_note("School/Biology", "Cells", Format::Markdown, "Small and many").unwrap();
        (root, st)
    }

    /// Draws the page, then goes where was asked, as the app does.
    fn frame(ctx: &egui::Context, st: &mut AppState) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0))),
            focused: true,
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| central(ui, st));
        });
    }

    fn go(ctx: &egui::Context, st: &mut AppState, folder: &str) {
        st.notes_ui.request_home = Some(folder.to_owned());
        frame(ctx, st);
        frame(ctx, st);
    }

    #[test]
    fn a_folders_page_follows_it_and_back_returns_to_it() {
        let (root, mut st) = state("nav");
        let ctx = egui::Context::default();
        ctx.set_fonts(theme::builtin_fonts());
        frame(&ctx, &mut st);
        go(&ctx, &mut st, "School/Biology");
        assert_eq!(st.notes_ui.home.folder, "School/Biology");
        assert_eq!(st.notes_ui.home.page.notes.len(), 1);
        // New notes go there.
        assert_eq!(target_folder(&st), "School/Biology");

        // Renamed while it is shown, or behind an open note.
        let new = st.notes.rename("School", "Uni").unwrap();
        path_changed(&mut st, "School", &new);
        frame(&ctx, &mut st);
        assert_eq!(st.notes_ui.home.folder, "Uni/Biology");
        assert!(open_note(&mut st, "Uni/Biology/Cells.md"));
        frame(&ctx, &mut st);
        go(&ctx, &mut st, "");
        assert!(st.open_note.is_none() && at_home(&st));
        assert_eq!(target_folder(&st), "");
        trail::go(&mut st, true);
        assert_eq!(st.open_note.as_ref().map(|n| n.rel.as_str()), Some("Uni/Biology/Cells.md"));
        frame(&ctx, &mut st);
        trail::go(&mut st, true);
        frame(&ctx, &mut st);
        assert!(st.open_note.is_none());
        assert_eq!(st.notes_ui.home.folder, "Uni/Biology");

        // Gone from the disk: the nearest folder that is left.
        std::fs::remove_dir_all(st.notes.abs("Uni/Biology").unwrap()).unwrap();
        st.notes.scan();
        frame(&ctx, &mut st);
        assert_eq!(st.notes_ui.home.folder, "Uni");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn words_are_read_once_until_the_file_changes_and_few_are_kept() {
        let (root, mut st) = state("words");
        let e = st.notes.notes().next().unwrap().clone();
        let mut words = Words::default();
        words.start_frame(true);
        assert_eq!(words.of(&st.notes, &e), "Small and many");
        // The scan didn't see a change, so the file isn't read again.
        st.notes.write(&e.rel, "Round").unwrap();
        words.start_frame(true);
        assert_eq!(words.of(&st.notes, &e), "Small and many");
        st.notes.scan();
        let e = st.notes.notes().next().unwrap().clone();
        assert_eq!(words.of(&st.notes, &e), "Round");
        for n in 0..WORDS_KEPT * 2 {
            words.start_frame(true);
            words.of(&st.notes, &note(&format!("{n}.md"), None));
            assert!(words.kept.len() <= WORDS_KEPT);
        }
        // Out of time: the rest wait for the next frame.
        words.start_frame(true);
        words.began = Instant::now().checked_sub(READ_TIME * 2);
        assert_eq!(words.of(&st.notes, &note("Late.md", None)), "");
        assert!(words.late && !words.kept.contains_key("Late.md"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn note_cards_show_the_first_words_without_markdown() {
        let text = "---\ntags: [a]\n---\n# Meeting notes\n\n## Monday sync\n- [ ] Ship **the** redesign\n> Follow up\n";
        assert_eq!(snippet_of(text, "Meeting notes", true), "Monday sync. Ship the redesign. Follow up");
        assert_eq!(snippet_of("", "Empty", true), "");
        assert_eq!(snippet_of("Plan:\n\n![Board|208](<x.assets/a b.png>)\n\nSee ![x](y.png) it", "x", true), "Plan: See it");
        assert_eq!(snippet_of("See [[week_1_intro|Week 1 Intro]] and _the_ [[Math/a_b#Top]], my_file", "x", true), "See Week 1 Intro and the a_b \u{203a} Top, my_file");
        assert_eq!(snippet_of("# Title only\n", "Title only", true), "");
        // Code as it is written, without the marks around it.
        let code = "Try this:\n```python\n__x__ = [1]\n```\n> ```\n> y\n> ```\nDone\n";
        assert_eq!(snippet_of(code, "x", true), "Try this: __x__ = [1] y. Done");
        let long = "word ".repeat(100);
        for markdown in [true, false] {
            let cut = snippet_of(&long, "x", markdown);
            assert!(cut.ends_with('\u{2026}') && cut.chars().count() <= SNIPPET_CHARS + 1);
            // Never splits a character.
            assert!(snippet_of(&"\u{e9}".repeat(300), "x", markdown).chars().all(|c| c == '\u{e9}' || c == '\u{2026}'));
        }
    }

    #[test]
    fn plain_text_and_code_cards_keep_every_character() {
        assert_eq!(snippet_of("-42\n\nuser_id = a_b\n", "Numbers.txt", false), "-42 user_id = a_b");
        assert_eq!(snippet_of("---\n# not a title\n[x] done\n", "Numbers.txt", false), "--- # not a title [x] done");
    }
}
