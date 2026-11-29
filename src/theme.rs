//! Visual theme and font setup.
//!
//! egui's bundled UI font has no bold face. For proper bold headings and
//! **strong** text we look for a regular/bold pair among fonts already installed
//! on the system (nothing is bundled, so the binary stays small). If none is
//! found, the `bold` family simply falls back to the regular font.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Visuals,
};

use crate::model::{Settings, ThemeChoice};

/// Name of the bold font family. Always registered.
pub const BOLD: &str = "bold";

pub fn bold_family() -> FontFamily {
    FontFamily::Name(BOLD.into())
}

/// `FontId` for bold text at `size`.
pub fn bold(size: f32) -> FontId {
    FontId::new(size, bold_family())
}

/// Candidate (regular, bold) font file pairs per platform, best first.
fn candidates() -> &'static [(&'static str, &'static str)] {
    #[cfg(target_os = "macos")]
    {
        &[
            ("/System/Library/Fonts/Supplemental/Arial.ttf", "/System/Library/Fonts/Supplemental/Arial Bold.ttf"),
            ("/Library/Fonts/Arial.ttf", "/Library/Fonts/Arial Bold.ttf"),
            ("/System/Library/Fonts/Supplemental/Verdana.ttf", "/System/Library/Fonts/Supplemental/Verdana Bold.ttf"),
        ]
    }
    #[cfg(windows)]
    {
        &[
            ("C:\\Windows\\Fonts\\segoeui.ttf", "C:\\Windows\\Fonts\\segoeuib.ttf"),
            ("C:\\Windows\\Fonts\\arial.ttf", "C:\\Windows\\Fonts\\arialbd.ttf"),
        ]
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        &[
            ("/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf", "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf"),
            ("/usr/share/fonts/noto/NotoSans-Regular.ttf", "/usr/share/fonts/noto/NotoSans-Bold.ttf"),
            ("/usr/share/fonts/google-noto/NotoSans-Regular.ttf", "/usr/share/fonts/google-noto/NotoSans-Bold.ttf"),
            ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"),
            ("/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf", "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans-Bold.ttf"),
            ("/usr/share/fonts/TTF/DejaVuSans.ttf", "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf"),
            ("/usr/share/fonts/dejavu/DejaVuSans.ttf", "/usr/share/fonts/dejavu/DejaVuSans-Bold.ttf"),
            (
                "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
            ),
            (
                "/usr/share/fonts/liberation-sans/LiberationSans-Regular.ttf",
                "/usr/share/fonts/liberation-sans/LiberationSans-Bold.ttf",
            ),
        ]
    }
}

/// Read the first available system (regular, bold) pair once per process.
/// The bytes are leaked into `'static` slices on purpose: egui then borrows
/// them instead of copying owned buffers, so each font file sits in memory
/// exactly once (and toggling the setting never re-reads or duplicates them).
fn system_font_pair() -> Option<(&'static [u8], &'static [u8])> {
    static PAIR: std::sync::OnceLock<Option<(&'static [u8], &'static [u8])>> = std::sync::OnceLock::new();
    *PAIR.get_or_init(|| {
        candidates().iter().find_map(|(reg, bold)| match (std::fs::read(reg), std::fs::read(bold)) {
            (Ok(r), Ok(b)) => Some((&*Box::leak(r.into_boxed_slice()), &*Box::leak(b.into_boxed_slice()))),
            _ => None,
        })
    })
}

/// Build font definitions. With `system_fonts`, a system regular/bold pair
/// becomes the primary proportional font; egui's bundled fonts stay as
/// fallbacks for symbols and emoji.
pub fn fonts(system_fonts: bool) -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    let mut bold_list: Vec<String> = Vec::new();
    if system_fonts {
        if let Some((r, b)) = system_font_pair() {
            defs.font_data.insert("sys-regular".into(), Arc::new(FontData::from_static(r)));
            defs.font_data.insert("sys-bold".into(), Arc::new(FontData::from_static(b)));
            if let Some(p) = defs.families.get_mut(&FontFamily::Proportional) {
                p.insert(0, "sys-regular".into());
            }
            bold_list.push("sys-bold".into());
        }
    }
    let fallback = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    bold_list.extend(fallback);
    defs.families.insert(bold_family(), bold_list);
    defs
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

/// Apply theme, accent, spacing and zoom.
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
        });
    }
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

pub fn palette(ui: &egui::Ui, settings: &Settings) -> Palette {
    let dark = ui.visuals().dark_mode;
    Palette {
        accent: accent(settings),
        danger: if dark { Color32::from_rgb(240, 98, 88) } else { Color32::from_rgb(200, 40, 30) },
        warn: if dark { Color32::from_rgb(242, 184, 75) } else { Color32::from_rgb(190, 120, 0) },
        ok: if dark { Color32::from_rgb(102, 187, 106) } else { Color32::from_rgb(46, 125, 50) },
        muted: ui.visuals().weak_text_color(),
        card: if dark { Color32::from_rgb(40, 41, 46) } else { Color32::from_rgb(255, 255, 255) },
        card_hover: if dark { Color32::from_rgb(48, 50, 56) } else { Color32::from_rgb(244, 246, 250) },
        border: if dark { Color32::from_rgb(58, 60, 66) } else { Color32::from_rgb(222, 224, 230) },
    }
}
