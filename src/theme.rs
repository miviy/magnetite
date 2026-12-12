//! Visual theme and font setup.
//!
//! Text is drawn in six font families: egui's `Proportional` (the interface)
//! and `Monospace` (code), plus named ones for interface bold, note text, bold
//! note text and note headings. `fonts::definitions` fills them from the font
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

/// Accent colour as `Color32`.
pub fn accent(settings: &Settings) -> Color32 {
    let [r, g, b] = settings.accent;
    Color32::from_rgb(r, g, b)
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

/// Apply theme, accent, spacing, motion, the clock and zoom.
pub fn apply(ctx: &egui::Context, settings: &Settings) {
    let pref = match settings.theme {
        ThemeChoice::Dark => egui::ThemePreference::Dark,
        ThemeChoice::Light => egui::ThemePreference::Light,
        ThemeChoice::System => egui::ThemePreference::System,
    };
    ctx.set_theme(pref);
    let acc = accent(settings);
    ctx.set_visuals_of(egui::Theme::Dark, visuals(true, acc));
    ctx.set_visuals_of(egui::Theme::Light, visuals(false, acc));
    for theme in [egui::Theme::Dark, egui::Theme::Light] {
        ctx.style_mut_of(theme, |style| {
            style.spacing.item_spacing = egui::vec2(8.0, 6.0);
            style.spacing.button_padding = egui::vec2(8.0, 4.0);
            style.spacing.interact_size.y = 24.0;
            style.spacing.scroll.bar_width = 8.0;
            style.text_styles.insert(TextStyle::Heading, FontId::new(22.0, bold_family()));
            style.text_styles.insert(TextStyle::Body, FontId::new(14.0, FontFamily::Proportional));
            style.text_styles.insert(TextStyle::Button, FontId::new(14.0, FontFamily::Proportional));
            style.text_styles.insert(TextStyle::Small, FontId::new(11.5, FontFamily::Proportional));
            style.text_styles.insert(TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace));
            // Reduce motion: panels, menus and scrolling change at once.
            let (animation, scroll) = if settings.reduce_motion {
                (0.0, egui::style::ScrollAnimation::none())
            } else {
                (egui::Style::default().animation_time, egui::style::ScrollAnimation::default())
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

fn visuals(dark: bool, accent: Color32) -> Visuals {
    let mut v = if dark { Visuals::dark() } else { Visuals::light() };
    let r = CornerRadius::same(6);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.widgets.noninteractive.corner_radius = r;
    v.widgets.inactive.corner_radius = r;
    v.widgets.hovered.corner_radius = r;
    v.widgets.active.corner_radius = r;
    v.widgets.open.corner_radius = r;
    v.selection.bg_fill = accent.gamma_multiply(if dark { 0.55 } else { 0.35 });
    v.selection.stroke = Stroke::new(1.0, if dark { Color32::WHITE } else { Color32::BLACK });
    v.hyperlink_color = accent;
    // egui's stock text is dim for reading notes and scanning lists. Lift the
    // body text and pin the muted shade so secondary text stays distinct.
    let (text, button_text, weak) = if dark { (205, 210, 128) } else { (40, 35, 118) };
    v.widgets.noninteractive.fg_stroke.color = Color32::from_gray(text);
    v.widgets.inactive.fg_stroke.color = Color32::from_gray(button_text);
    v.weak_text_color = Some(Color32::from_gray(weak));
    if dark {
        v.panel_fill = Color32::from_rgb(30, 31, 34);
        v.window_fill = Color32::from_rgb(37, 38, 42);
        v.extreme_bg_color = Color32::from_rgb(22, 23, 25);
        v.faint_bg_color = Color32::from_rgb(36, 37, 41);
        v.code_bg_color = Color32::from_rgb(45, 46, 52);
    } else {
        v.panel_fill = Color32::from_rgb(248, 248, 250);
        v.window_fill = Color32::from_rgb(255, 255, 255);
        v.extreme_bg_color = Color32::from_rgb(255, 255, 255);
        v.faint_bg_color = Color32::from_rgb(240, 241, 244);
        v.code_bg_color = Color32::from_rgb(236, 237, 241);
    }
    v
}

/// Background of the current item in any list: a sidebar row, a task row,
/// the open note or a settings page.
pub fn selected_fill(v: &Visuals) -> Color32 {
    v.selection.bg_fill.gamma_multiply(if v.dark_mode { 0.62 } else { 0.55 })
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
    if dark { Color32::from_rgb(242, 184, 75) } else { Color32::from_rgb(190, 120, 0) }
}

pub fn palette(ui: &egui::Ui, settings: &Settings) -> Palette {
    let dark = ui.visuals().dark_mode;
    Palette {
        accent: accent(settings),
        danger: if dark { Color32::from_rgb(240, 98, 88) } else { Color32::from_rgb(200, 40, 30) },
        warn: warn(dark),
        ok: if dark { Color32::from_rgb(102, 187, 106) } else { Color32::from_rgb(46, 125, 50) },
        muted: ui.visuals().weak_text_color(),
        card: if dark { Color32::from_rgb(40, 41, 46) } else { Color32::from_rgb(255, 255, 255) },
        card_hover: if dark { Color32::from_rgb(48, 50, 56) } else { Color32::from_rgb(244, 246, 250) },
        border: if dark { Color32::from_rgb(58, 60, 66) } else { Color32::from_rgb(222, 224, 230) },
    }
}
