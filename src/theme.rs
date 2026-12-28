//! Visual theme and font setup.
//!
//! Text is drawn in seven font families: egui's `Proportional` (the interface)
//! and `Monospace` (code), plus named ones for interface bold, note text, bold
//! note text, note headings and equations. `fonts::definitions` fills them from the font
//! settings; [`builtin_fonts`] maps them all to egui's own fonts. Every family
//! must exist in every `FontDefinitions` given to egui, which panics on a
//! family it doesn't know.

use std::sync::atomic::{AtomicU64, Ordering};

use eframe::egui::{self, Color32, CornerRadius, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Visuals};

use crate::model::{Settings, ThemeChoice};

/// Bold interface text.
pub const BOLD: &str = "bold";
/// Note text.
pub const NOTE: &str = "note";
/// Bold note text.
pub const NOTE_BOLD: &str = "note-bold";
/// Note headings (the heading font's bold face).
pub const HEADING: &str = "heading";

/// The letters and signs of equations in notes.
pub const MATH: &str = "math";

pub fn bold_family() -> FontFamily {
    FontFamily::Name(BOLD.into())
}

pub fn note_family() -> FontFamily {
    FontFamily::Name(NOTE.into())
}

pub fn note_bold_family() -> FontFamily {
    FontFamily::Name(NOTE_BOLD.into())
}

pub fn heading_family() -> FontFamily {
    FontFamily::Name(HEADING.into())
}

pub fn math_family() -> FontFamily {
    FontFamily::Name(MATH.into())
}

/// `FontId` for bold interface text at `size`.
pub fn bold(size: f32) -> FontId {
    FontId::new(size, bold_family())
}

/// Note text at `size`.
pub fn note(size: f32) -> FontId {
    FontId::new(size, note_family())
}

/// Bold note text at `size`.
pub fn note_bold(size: f32) -> FontId {
    FontId::new(size, note_bold_family())
}

/// A note heading at `size`.
pub fn heading(size: f32) -> FontId {
    FontId::new(size, heading_family())
}

/// `font` made strong, for `**bold**` in a note: headings are bold already.
pub fn strong(font: &FontId) -> FontId {
    if font.family == heading_family() { font.clone() } else { note_bold(font.size) }
}

/// egui's own fonts, with every family the app names. Reads no files.
pub fn builtin_fonts() -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    let text = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    for family in [bold_family(), note_family(), note_bold_family(), heading_family()] {
        defs.families.insert(family, text.clone());
    }
    let math = egui::FontData::from_static(include_bytes!("../assets/math/magnetite-math.ttf"));
    defs.font_data.insert(MATH.to_owned(), std::sync::Arc::new(math));
    defs.families.insert(math_family(), vec![MATH.to_owned()]);
    defs
}

static FONT_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Changes whenever the fonts in use change. Anything that keeps laid-out
/// text (a galley) between frames keys it on this as well, since a galley
/// laid out with other fonts points into a font atlas that no longer exists.
pub fn font_generation() -> u64 {
    FONT_GENERATION.load(Ordering::Relaxed)
}

/// Call at the start of the first frame drawn with new fonts: egui applies
/// `Context::set_fonts` when the next frame begins, not at once.
pub fn fonts_changed() {
    FONT_GENERATION.fetch_add(1, Ordering::Relaxed);
}

pub fn rgb(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

pub fn apply_tooltips(ctx: &egui::Context, settings: &Settings) {
    // egui routes hover text for enabled, disabled and truncated widgets through
    // this delay. Infinite delays do not schedule a repaint timer in egui.
    let delay = if settings.tool_tips { f32::from(settings.tooltip_delay_ms) / 1000.0 } else { f32::INFINITY };
    for theme in [egui::Theme::Dark, egui::Theme::Light] {
        ctx.style_mut_of(theme, |style| {
            style.interaction.tooltip_delay = delay;
            style.interaction.tooltip_grace_time = 0.0;
        });
    }
}


// ---------------------------------------------------------------------------
// Themes
// ---------------------------------------------------------------------------

mod palettes;

pub use palettes::{DEFAULT_DARK, DEFAULT_LIGHT, THEMES};

/// The colours a theme is made of. Every other shade the window uses is
/// mixed from these (`visuals`), so a theme, or a colour changed in
/// Settings > Appearance, reaches everything.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Colors {
    /// Behind notes, lists and the calendar.
    pub base: Color32,
    /// The sidebar and the top bar.
    pub sidebar: Color32,
    /// Cards, menus, dialogs and popups.
    pub surface: Color32,
    /// Fields you type in.
    pub field: Color32,
    /// Borders and dividers.
    pub border: Color32,
    pub text: Color32,
    /// Counts, dates, hints and descriptions.
    pub muted: Color32,
    pub accent: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
    /// The parts of code (see `notes::syntax::Tok`).
    pub keyword: Color32,
    pub string: Color32,
    pub number: Color32,
    pub function: Color32,
    pub types: Color32,
    pub comment: Color32,
}

/// A built-in theme.
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    /// Saved in `settings.json`; never renamed.
    pub id: &'static str,
    pub name: &'static str,
    pub dark: bool,
    /// The palette's name and licence, or empty for Magnetite's own.
    pub credit: &'static str,
    pub colors: Colors,
    /// Named accent colours the palette offers, as `0xrrggbb`.
    pub accents: &'static [(&'static str, u32)],
}

impl Theme {
    /// The named accent colours the palette offers.
    pub fn named_accents(&self) -> impl Iterator<Item = (&'static str, Color32)> {
        self.accents.iter().map(|&(name, v)| (name, palettes::hex(v)))
    }
}

/// One of the colours of [`Colors`], as Settings > Appearance offers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Token {
    Accent,
    Base,
    Sidebar,
    Surface,
    Field,
    Border,
    Text,
    Muted,
    Success,
    Warning,
    Danger,
    Keyword,
    String,
    Number,
    Function,
    Type,
    Comment,
}

impl Token {
    pub const ALL: [Token; 17] = [
        Token::Accent,
        Token::Base,
        Token::Sidebar,
        Token::Surface,
        Token::Field,
        Token::Border,
        Token::Text,
        Token::Muted,
        Token::Success,
        Token::Warning,
        Token::Danger,
        Token::Keyword,
        Token::String,
        Token::Number,
        Token::Function,
        Token::Type,
        Token::Comment,
    ];

    /// Saved in `settings.json`; never renamed.
    pub fn id(self) -> &'static str {
        match self {
            Token::Accent => "accent",
            Token::Base => "base",
            Token::Sidebar => "sidebar",
            Token::Surface => "surface",
            Token::Field => "field",
            Token::Border => "border",
            Token::Text => "text",
            Token::Muted => "muted",
            Token::Success => "success",
            Token::Warning => "warning",
            Token::Danger => "danger",
            Token::Keyword => "code_keyword",
            Token::String => "code_string",
            Token::Number => "code_number",
            Token::Function => "code_function",
            Token::Type => "code_type",
            Token::Comment => "code_comment",
        }
    }

    pub fn from_id(id: &str) -> Option<Token> {
        Token::ALL.into_iter().find(|t| t.id() == id)
    }

    pub fn name(self) -> &'static str {
        match self {
            Token::Accent => "Accent",
            Token::Base => "Background",
            Token::Sidebar => "Sidebar",
            Token::Surface => "Cards and menus",
            Token::Field => "Text fields",
            Token::Border => "Lines",
            Token::Text => "Text",
            Token::Muted => "Secondary text",
            Token::Success => "Success",
            Token::Warning => "Warning",
            Token::Danger => "Danger",
            Token::Keyword => "Code keywords",
            Token::String => "Code strings",
            Token::Number => "Code numbers",
            Token::Function => "Code functions",
            Token::Type => "Code types",
            Token::Comment => "Code comments",
        }
    }

    /// Where the colour shows.
    pub fn about(self) -> &'static str {
        match self {
            Token::Accent => "The current item, switches, links and main buttons",
            Token::Base => "Behind notes, lists and the calendar",
            Token::Sidebar => "The sidebar and the top bar",
            Token::Surface => "Settings cards, menus, dialogs and popups",
            Token::Field => "Search, filters and other fields you type in",
            Token::Border => "Borders and dividers",
            Token::Text => "Almost all text",
            Token::Muted => "Counts, dates, hints and descriptions",
            Token::Success => "Saved marks and tasks due today",
            Token::Warning => "Tasks due soon and warnings",
            Token::Danger => "Overdue tasks, errors and delete buttons",
            Token::Keyword => "Words of the language, such as if and return",
            Token::String => "Text in quotes",
            Token::Number => "Numbers, and values such as true",
            Token::Function => "Functions, commands and the names in data",
            Token::Type => "Types, and variables such as $HOME",
            Token::Comment => "Comments in code",
        }
    }

    pub fn get(self, c: &Colors) -> Color32 {
        match self {
            Token::Accent => c.accent,
            Token::Base => c.base,
            Token::Sidebar => c.sidebar,
            Token::Surface => c.surface,
            Token::Field => c.field,
            Token::Border => c.border,
            Token::Text => c.text,
            Token::Muted => c.muted,
            Token::Success => c.success,
            Token::Warning => c.warning,
            Token::Danger => c.danger,
            Token::Keyword => c.keyword,
            Token::String => c.string,
            Token::Number => c.number,
            Token::Function => c.function,
            Token::Type => c.types,
            Token::Comment => c.comment,
        }
    }

    pub fn set(self, c: &mut Colors, v: Color32) {
        match self {
            Token::Accent => c.accent = v,
            Token::Base => c.base = v,
            Token::Sidebar => c.sidebar = v,
            Token::Surface => c.surface = v,
            Token::Field => c.field = v,
            Token::Border => c.border = v,
            Token::Text => c.text = v,
            Token::Muted => c.muted = v,
            Token::Success => c.success = v,
            Token::Warning => c.warning = v,
            Token::Danger => c.danger = v,
            Token::Keyword => c.keyword = v,
            Token::String => c.string = v,
            Token::Number => c.number = v,
            Token::Function => c.function = v,
            Token::Type => c.types = v,
            Token::Comment => c.comment = v,
        }
    }
}

/// The accent colour Magnetite had before themes. A saved accent that
/// differs from it was chosen (in Settings or the welcome) and still applies
/// to every theme that has no accent of its own set.
pub const LEGACY_ACCENT: [u8; 3] = [94, 129, 244];

/// Corner radius range offered in Settings, in points.
pub const CORNERS: std::ops::RangeInclusive<f32> = 0.0..=12.0;

/// The built-in theme `id`, if there is one and it is light or dark as asked.
pub fn find(id: &str, dark: bool) -> Option<&'static Theme> {
    THEMES.iter().find(|t| t.id == id && t.dark == dark)
}

/// The theme used while the window is light (`dark` false) or dark: the one
/// chosen, or Magnetite's own when the saved id is unknown.
pub fn chosen(settings: &Settings, dark: bool) -> &'static Theme {
    let id = if dark { &settings.dark_theme } else { &settings.light_theme };
    find(id, dark)
        .or_else(|| find(if dark { DEFAULT_DARK } else { DEFAULT_LIGHT }, dark))
        .unwrap_or(&THEMES[0])
}

/// `#rrggbb` (or `rrggbb`) as a colour.
pub fn parse_hex(text: &str) -> Option<Color32> {
    let digits = text.trim().trim_start_matches('#');
    if digits.len() != 6 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(digits, 16).ok()?;
    Some(Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

/// A colour as `#rrggbb`.
pub fn to_hex(c: Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

/// `theme`'s colours with the changes made to it in Settings.
pub fn resolve(settings: &Settings, theme: &Theme) -> Colors {
    let mut c = theme.colors;
    if settings.accent != LEGACY_ACCENT {
        c.accent = rgb(settings.accent);
    }
    if let Some(changed) = settings.theme_colors.get(theme.id) {
        for (token, value) in changed {
            if let (Some(token), Some(color)) = (Token::from_id(token), parse_hex(value)) {
                token.set(&mut c, color);
            }
        }
    }
    c
}

/// Save `token` of theme `t` as `value`, or forget the change when it is the
/// theme's own colour again.
pub fn set_color(s: &mut Settings, t: &Theme, token: Token, value: Color32) {
    if token == Token::Accent {
        // An accent chosen before themes applied to all of them and would
        // win over this one: from now on each theme keeps its own.
        s.accent = LEGACY_ACCENT;
    }
    let changes = s.theme_colors.entry(t.id.to_owned()).or_default();
    if value == token.get(&t.colors) {
        changes.remove(token.id());
    } else {
        changes.insert(token.id().to_owned(), to_hex(value));
    }
    if changes.is_empty() {
        s.theme_colors.remove(t.id);
    }
}

/// `a` moved towards `b` by `t` (0 to 1), in sRGB.
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgb(ch(a.r(), b.r()), ch(a.g(), b.g()), ch(a.b(), b.b()))
}

thread_local! {
    /// The light and dark colours in use, set by [`apply`]. Per thread, like
    /// the clock, so tests that draw in parallel don't share them.
    static ACTIVE: std::cell::Cell<[Colors; 2]> = const { std::cell::Cell::new([THEMES[0].colors, THEMES[1].colors]) };
    /// Corner radius of controls, cards and list items, in points.
    static RADIUS: std::cell::Cell<f32> = const { std::cell::Cell::new(6.0) };
}

/// The colours in use while the window is dark or light.
pub fn colors(dark: bool) -> Colors {
    ACTIVE.with(|a| a.get()[usize::from(dark)])
}

/// The colours of the window as `ui` draws it.
pub fn current(ui: &egui::Ui) -> Colors {
    colors(ui.visuals().dark_mode)
}

/// Corner radius of controls, cards and list items.
pub fn radius() -> f32 {
    RADIUS.with(std::cell::Cell::get)
}

/// Nested surfaces share one scale. A square theme stays square at every level.
pub fn card_radius() -> f32 {
    radius() * 1.5
}

pub fn window_radius() -> f32 {
    radius() * 1.75
}

/// Keep the same inset when changing sections or opening a detail pane.
pub fn page_inset(width: f32) -> i8 {
    if width >= 740.0 { 24 } else { 16 }
}

/// Distance between neighbouring panes, and the padding inside a side panel.
pub const PANEL_GAP: f32 = 12.0;
pub const PANEL_PAD: i8 = 12;
/// Of the padding, the part at the right that a panel's scroll bar runs in:
/// see `views::beside_scroll_bar`.
pub const SCROLL_ROOM: i8 = 8;

/// Subordinate separators leave the stronger border for panel edges.
pub fn divider(border: Color32) -> Stroke {
    Stroke::new(1.0, border.gamma_multiply(0.65))
}

/// The sidebar and top bar background.
pub fn sidebar_fill(ui: &egui::Ui) -> Color32 {
    current(ui).sidebar
}

/// Apply theme, colours, spacing, motion, the clock and zoom.
pub fn apply(ctx: &egui::Context, settings: &Settings) {
    let pref = match settings.theme {
        ThemeChoice::Dark => egui::ThemePreference::Dark,
        ThemeChoice::Light => egui::ThemePreference::Light,
        ThemeChoice::System => egui::ThemePreference::System,
    };
    ctx.set_theme(pref);
    let light = resolve(settings, chosen(settings, false));
    let dark = resolve(settings, chosen(settings, true));
    let corners = settings.corners();
    ACTIVE.with(|a| a.set([light, dark]));
    RADIUS.with(|r| r.set(corners));
    for (theme, colors) in [(egui::Theme::Dark, &dark), (egui::Theme::Light, &light)] {
        let mut v = visuals(colors, theme == egui::Theme::Dark, corners);
        v.text_cursor = crate::caret::style(&settings.caret, colors);
        ctx.set_visuals_of(theme, v);
    }
    let (spacing, padding, height) = match settings.density() {
        Density::Compact => (egui::vec2(6.0, 4.0), egui::vec2(7.0, 3.0), 22.0),
        Density::Comfortable => (egui::vec2(8.0, 6.0), egui::vec2(8.0, 4.0), 24.0),
        Density::Roomy => (egui::vec2(10.0, 8.0), egui::vec2(10.0, 5.0), 28.0),
    };
    for theme in [egui::Theme::Dark, egui::Theme::Light] {
        ctx.style_mut_of(theme, |style| {
            style.spacing.item_spacing = spacing;
            style.spacing.button_padding = padding;
            style.spacing.interact_size.y = height;
            style.spacing.menu_margin = egui::Margin::same(6);
            style.spacing.scroll.bar_width = 6.0;
            style.spacing.scroll.floating = true;
            style.text_styles.insert(TextStyle::Heading, FontId::proportional(20.0));
            style.text_styles.insert(TextStyle::Body, FontId::new(14.0, FontFamily::Proportional));
            style.text_styles.insert(TextStyle::Button, FontId::new(14.0, FontFamily::Proportional));
            style.text_styles.insert(TextStyle::Small, FontId::new(12.0, FontFamily::Proportional));
            style.text_styles.insert(TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace));
            // Reduce motion: panels, menus and scrolling change at once.
            let (animation, scroll) = if settings.reduce_motion {
                (0.0, egui::style::ScrollAnimation::none())
            } else {
                (0.12, egui::style::ScrollAnimation::default())
            };
            style.animation_time = animation;
            style.scroll_animation = scroll;
        });
    }
    crate::widgets::set_clock_24h(settings.clock_24h);
    if (ctx.zoom_factor() - settings.zoom).abs() > f32::EPSILON {
        ctx.set_zoom_factor(settings.zoom);
    }
}

/// How much room controls and rows get (Settings > Appearance > Density).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Density {
    Compact,
    Comfortable,
    Roomy,
}

impl Density {
    pub const ALL: [Density; 3] = [Density::Compact, Density::Comfortable, Density::Roomy];

    pub fn id(self) -> &'static str {
        match self {
            Density::Compact => "compact",
            Density::Comfortable => "comfortable",
            Density::Roomy => "roomy",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Density::Compact => "Compact",
            Density::Comfortable => "Comfortable",
            Density::Roomy => "Roomy",
        }
    }

    /// The choice saved as `id`; anything else means Comfortable.
    pub fn from_id(id: &str) -> Density {
        Density::ALL.into_iter().find(|d| d.id() == id).unwrap_or(Density::Comfortable)
    }
}

fn visuals(c: &Colors, dark: bool, corners: f32) -> Visuals {
    let mut v = if dark { Visuals::dark() } else { Visuals::light() };
    let round = |r: f32| CornerRadius::same(r.round() as u8);
    // Shades of the text over the background: how strongly each state shows.
    let tint = |t: f32| mix(c.base, c.text, t);
    let strong = if dark { mix(c.text, Color32::WHITE, 0.5) } else { mix(c.text, Color32::BLACK, 0.5) };
    v.window_corner_radius = round(window_radius());
    v.menu_corner_radius = round(card_radius());
    v.panel_fill = c.base;
    v.window_fill = c.surface;
    v.window_stroke = Stroke::new(1.0, c.border);
    v.extreme_bg_color = c.field;
    v.text_edit_bg_color = Some(c.field);
    v.faint_bg_color = tint(if dark { 0.03 } else { 0.035 });
    v.code_bg_color = tint(if dark { 0.08 } else { 0.06 });
    v.hyperlink_color = c.accent;
    v.warn_fg_color = c.warning;
    v.error_fg_color = c.danger;
    v.weak_text_color = Some(c.muted);
    v.slider_trailing_fill = true;
    v.window_shadow = egui::Shadow { offset: [0, 7], blur: 24, spread: 0, color: Color32::from_black_alpha(if dark { 98 } else { 32 }) };
    v.popup_shadow = egui::Shadow { offset: [0, 3], blur: 12, spread: 0, color: Color32::from_black_alpha(if dark { 85 } else { 24 }) };

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = c.surface;
    w.noninteractive.weak_bg_fill = c.surface;
    w.noninteractive.bg_stroke = Stroke::new(1.0, c.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, c.text);
    w.inactive.bg_fill = tint(if dark { 0.16 } else { 0.12 });
    w.inactive.weak_bg_fill = tint(if dark { 0.065 } else { 0.045 });
    w.inactive.bg_stroke = Stroke::new(1.0, c.border);
    w.inactive.fg_stroke = Stroke::new(1.25, c.text);
    w.hovered.bg_fill = tint(if dark { 0.2 } else { 0.16 });
    w.hovered.weak_bg_fill = tint(if dark { 0.09 } else { 0.07 });
    w.hovered.bg_stroke = Stroke::new(1.0, mix(c.border, c.text, 0.14));
    w.hovered.fg_stroke = Stroke::new(1.25, strong);
    w.active.bg_fill = tint(if dark { 0.24 } else { 0.2 });
    w.active.weak_bg_fill = tint(if dark { 0.15 } else { 0.11 });
    w.active.bg_stroke = Stroke::new(1.0, c.accent);
    w.active.fg_stroke = Stroke::new(1.25, strong);
    w.open.bg_fill = tint(if dark { 0.14 } else { 0.1 });
    w.open.weak_bg_fill = tint(if dark { 0.1 } else { 0.07 });
    w.open.bg_stroke = Stroke::new(1.0, c.border);
    w.open.fg_stroke = Stroke::new(1.25, c.text);
    for state in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        state.corner_radius = round(corners);
        // Hovering doesn't grow a widget, so nothing beside it moves.
        state.expansion = 0.0;
    }
    v.selection.bg_fill = c.accent.gamma_multiply(if dark { 0.42 } else { 0.3 });
    v.selection.stroke = Stroke::new(1.0, strong);
    v
}

/// Behind the code of a code block: closer to the page than the fill of code
/// in a line, as the block has a border too.
pub fn code_fill(c: &Colors, dark: bool) -> Color32 {
    mix(c.base, c.text, if dark { 0.05 } else { 0.035 })
}

/// Background of the current item in any list: a sidebar row, a task row,
/// the open note or a settings page.
pub fn selected_fill(v: &Visuals) -> Color32 {
    colors(v.dark_mode).accent.gamma_multiply(if v.dark_mode { 0.15 } else { 0.10 })
}

/// Colours that views share, resolved for the current theme.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub accent: Color32,
    pub danger: Color32,
    pub warn: Color32,
    pub ok: Color32,
    pub muted: Color32,
    /// Card / row background slightly off the panel fill.
    pub card: Color32,
    pub card_hover: Color32,
    pub border: Color32,
}

/// The colour of warnings: something to know before going on.
pub fn warn(dark: bool) -> Color32 {
    colors(dark).warning
}

pub fn palette(ui: &egui::Ui, _settings: &Settings) -> Palette {
    let c = current(ui);
    Palette {
        accent: c.accent,
        danger: c.danger,
        warn: c.warning,
        ok: c.success,
        muted: c.muted,
        card: c.surface,
        card_hover: mix(c.surface, c.text, 0.06),
        border: c.border,
    }
}

/// A small picture of a window in `c`'s colours: a sidebar, a heading, a
/// few lines of text and an accent button. For choosing a theme.
pub fn paint_preview(painter: &egui::Painter, rect: egui::Rect, c: &Colors, corners: f32) {
    let r = CornerRadius::same(corners.round().clamp(0.0, 255.0) as u8);
    painter.rect_filled(rect, r, c.base);
    let side = egui::Rect::from_min_max(rect.min, egui::pos2(rect.left() + rect.width() * 0.3, rect.bottom()));
    painter.rect_filled(side, CornerRadius { ne: 0, se: 0, ..r }, c.sidebar);
    let line = |x: f32, y: f32, w: f32, h: f32, color: Color32| {
        painter.rect_filled(egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h)), 1.5, color);
    };
    let unit = rect.height() / 10.0;
    // The sidebar: the current item, then two more.
    let sx = side.left() + unit * 0.8;
    let sw = side.width() - unit * 1.6;
    painter.rect_filled(
        egui::Rect::from_min_size(egui::pos2(side.left() + unit * 0.4, rect.top() + unit * 1.2), egui::vec2(side.width() - unit * 0.8, unit * 1.3)),
        2.0,
        c.accent.gamma_multiply(0.35),
    );
    line(sx, rect.top() + unit * 1.65, sw * 0.7, unit * 0.45, c.text);
    line(sx, rect.top() + unit * 3.2, sw * 0.8, unit * 0.45, c.muted);
    line(sx, rect.top() + unit * 4.6, sw * 0.6, unit * 0.45, c.muted);
    // The page: a heading, text and a card with an accent button.
    let px = side.right() + unit;
    let pw = rect.right() - px - unit;
    line(px, rect.top() + unit * 1.3, pw * 0.55, unit * 0.8, c.text);
    line(px, rect.top() + unit * 3.0, pw * 0.9, unit * 0.45, c.muted);
    line(px, rect.top() + unit * 4.1, pw * 0.75, unit * 0.45, c.muted);
    let card = egui::Rect::from_min_max(egui::pos2(px, rect.top() + unit * 5.5), egui::pos2(px + pw, rect.bottom() - unit * 1.1));
    painter.rect(card, 2.0, c.surface, Stroke::new(1.0, c.border), egui::StrokeKind::Inside);
    let button = egui::Rect::from_min_size(egui::pos2(card.right() - unit * 3.6, card.center().y - unit * 0.6), egui::vec2(unit * 2.8, unit * 1.2));
    painter.rect_filled(button, 2.0, c.accent);
    line(card.left() + unit * 0.6, card.center().y - unit * 0.22, pw * 0.35, unit * 0.45, c.text);
    painter.rect_stroke(rect, r, Stroke::new(1.0, mix(c.border, c.text, 0.15)), egui::StrokeKind::Inside);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_theme_has_a_unique_id_and_readable_text() {
        for (i, t) in THEMES.iter().enumerate() {
            assert!(THEMES[..i].iter().all(|o| o.id != t.id), "{} twice", t.id);
            assert!(!t.accents.is_empty(), "{}", t.id);
            // Text stands out from the background it sits on.
            let luma = |c: Color32| 0.299 * f32::from(c.r()) + 0.587 * f32::from(c.g()) + 0.114 * f32::from(c.b());
            assert!((luma(t.colors.text) - luma(t.colors.base)).abs() > 90.0, "{}", t.id);
            assert_eq!(t.dark, luma(t.colors.base) < 128.0, "{}", t.id);
        }
        assert!(find(DEFAULT_LIGHT, false).is_some() && find(DEFAULT_DARK, true).is_some());
    }

    #[test]
    fn default_themes_keep_small_labels_and_accents_readable() {
        // Check WCAG contrast for normal text as well as perceptual contrast.
        // The default palette tokens are opaque, and egui::Rgba is linear.
        let luminance = |color| {
            let c = egui::Rgba::from(color);
            0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b()
        };
        for t in &THEMES[..2] {
            let c = t.colors;
            assert_eq!(palettes::hex(t.accents[0].1), c.accent);
            for background in [c.base, c.sidebar, c.surface, c.field] {
                let bg = luminance(background);
                for (ink, minimum) in [(c.text, 80.0), (c.muted, 50.0), (c.accent, 55.0)] {
                    let fg = luminance(ink);
                    let ratio = (fg.max(bg) + 0.05) / (fg.min(bg) + 0.05);
                    assert!(ratio >= 4.5, "{} {ink:?} on {background:?} has WCAG contrast {ratio}", t.name);
                    let contrast = crate::widgets::text_contrast(ink, background).abs();
                    assert!(contrast >= minimum, "{} {ink:?} on {background:?} has contrast {contrast}", t.name);
                }
            }
        }
    }

    #[test]
    fn widget_states_keep_their_shape() {
        for t in &THEMES[..2] {
            for corners in [0.0, 6.0, 12.0] {
                let w = visuals(&t.colors, t.dark, corners).widgets;
                for state in [w.inactive, w.hovered, w.active, w.open] {
                    assert_eq!(state.expansion, 0.0);
                    assert_eq!(state.corner_radius, CornerRadius::same(corners as u8));
                    assert_eq!(state.fg_stroke.width, w.inactive.fg_stroke.width);
                    assert_eq!(state.bg_stroke.width, w.inactive.bg_stroke.width);
                }
            }
        }
    }

    #[test]
    fn unknown_ids_and_bad_colours_fall_back() {
        let mut s = Settings { light_theme: "no-such-theme".into(), dark_theme: DEFAULT_LIGHT.into(), ..Settings::default() };
        assert_eq!(chosen(&s, false).id, DEFAULT_LIGHT);
        // A light theme can't be the dark one.
        assert_eq!(chosen(&s, true).id, DEFAULT_DARK);
        s.dark_theme = "catppuccin-mocha".into();
        let mocha = find("catppuccin-mocha", true).unwrap();
        let mut changed = std::collections::BTreeMap::new();
        changed.insert("base".to_owned(), "#102030".to_owned());
        changed.insert("text".to_owned(), "not a colour".to_owned());
        changed.insert("nonsense".to_owned(), "#ffffff".to_owned());
        s.theme_colors.insert("catppuccin-mocha".into(), changed);
        let c = resolve(&s, chosen(&s, true));
        assert_eq!(c.base, Color32::from_rgb(0x10, 0x20, 0x30));
        assert_eq!(c.text, mocha.colors.text);
        assert_eq!(c.accent, mocha.colors.accent);
    }

    #[test]
    fn a_chosen_accent_from_before_themes_still_applies() {
        let s = Settings { accent: [52, 168, 83], ..Settings::default() };
        assert_eq!(resolve(&s, chosen(&s, true)).accent, Color32::from_rgb(52, 168, 83));
        let d = Settings::default();
        assert_eq!(resolve(&d, chosen(&d, true)).accent, chosen(&d, true).colors.accent);
    }

    #[test]
    fn hex_round_trips() {
        for c in [Color32::from_rgb(0, 0, 0), Color32::from_rgb(255, 128, 7)] {
            assert_eq!(parse_hex(&to_hex(c)), Some(c));
        }
        assert_eq!(parse_hex("abcdef"), Some(Color32::from_rgb(0xab, 0xcd, 0xef)));
        for bad in ["", "#12345", "#1234567", "#gggggg", "#ééé"] {
            assert_eq!(parse_hex(bad), None, "{bad}");
        }
    }
}
