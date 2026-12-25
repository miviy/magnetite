//! Equations on a page that is only read. Their layouts are kept while they
//! show, and copied text has their source again.
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use eframe::egui::{text::{ByteIndex, LayoutJob, LayoutSection}, Context, FullOutput, Galley, OutputCommand, Plugin, Ui};

use super::draw::{self, number, numbered, Look, Placeholder};
use crate::notes::images::wrap::Beside;
use crate::theme;

/// An equation in a paragraph's text.
#[derive(Clone, Debug)]
pub(crate) struct Written {
    /// The byte of the paragraph's text where its [`numbered`] character is.
    pub at: usize,
    pub tex: String,
    pub display: bool,
    pub look: Look,
}

/// What is known about the equations shown.
#[derive(Default)]
struct Shown {
    /// The sources on this frame's page as notes have them, by number.
    sources: Vec<String>,
    /// Laid-out text, and the frame it last showed in.
    kept: HashMap<u64, (Arc<Galley>, u64)>,
    /// The pixels per point and fonts it was laid out for.
    made_for: (u32, u64),
    frame: u64,
    used: usize,
}

impl Plugin for Shown {
    fn debug_name(&self) -> &'static str {
        "equations"
    }

    fn on_begin_pass(&mut self, ui: &mut Ui) {
        let now = (ui.ctx().pixels_per_point().to_bits(), theme::font_generation());
        if self.made_for != now {
            self.kept.clear();
            self.made_for = now;
        }
        if self.kept.len() > self.used * 2 + 64 {
            let frame = self.frame;
            self.kept.retain(|_, (_, used)| *used == frame);
        }
        self.sources.clear();
        self.frame += 1;
        self.used = 0;
    }

    fn output_hook(&mut self, _ctx: &Context, output: &mut FullOutput) {
        for command in &mut output.platform_output.commands {
            if let OutputCommand::CopyText(text) = command {
                if text.chars().any(|c| number(c).is_some()) {
                    *text = with_sources(text, &self.sources);
                }
            }
        }
    }
}

fn with_sources(text: &str, sources: &[String]) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    for c in text.chars() {
        match number(c).and_then(|n| sources.get(n)) {
            Some(source) => out.push_str(source),
            None => out.push(c),
        }
    }
    out
}

/// The character that stands for this equation on the page.
pub(crate) fn place(ctx: &Context, tex: &str, display: bool) -> char {
    let shown = ctx.plugin_or_default::<Shown>();
    let mut shown = shown.lock();
    let marks = if display { "$$" } else { "$" };
    shown.sources.push(format!("{marks}{tex}{marks}"));
    numbered(shown.sources.len() - 1)
}

/// `job` laid out around the pictures `beside` it, with its equations drawn.
pub(crate) fn lay_out(ui: &Ui, mut job: LayoutJob, equations: &[Written], beside: &Beside) -> Arc<Galley> {
    if equations.is_empty() {
        return beside.layout(job, |job| ui.fonts_mut(|fonts| fonts.layout_job(job)));
    }
    let mut key = std::collections::hash_map::DefaultHasher::new();
    (&job, beside.key()).hash(&mut key);
    for e in equations {
        (e.at, &e.tex, e.display, e.look.broken, e.look.on).hash(&mut key);
    }
    let key = key.finish();
    let shown = ui.ctx().plugin_or_default::<Shown>();
    {
        let mut shown = shown.lock();
        let frame = shown.frame;
        shown.used += 1;
        if let Some((galley, used)) = shown.kept.get_mut(&key) {
            *used = frame;
            return Arc::clone(galley);
        }
    }
    let room = beside.narrowest(job.wrap.max_width);
    let galley = ui.fonts_mut(|fonts| {
        let mut drawn = Vec::with_capacity(equations.len());
        for e in equations {
            let Some(i) = job.sections.iter().position(|s| (s.byte_range.start.0..s.byte_range.end.0).contains(&e.at)) else { continue };
            let eq = Placeholder::new(fonts, &e.tex, e.display, e.look.clone(), room);
            // Its character gets a section of its own.
            let whole = job.sections[i].clone();
            let end = e.at + job.text[e.at..].chars().next().map_or(0, char::len_utf8);
            let part = |from: usize, to: usize| {
                let first = from == whole.byte_range.start.0;
                LayoutSection {
                    leading_space: if first { whole.leading_space } else { 0.0 },
                    byte_range: ByteIndex(from)..ByteIndex(to),
                    format: whole.format.clone(),
                }
            };
            let place = LayoutSection { format: eq.format(fonts, &whole.format), ..part(e.at, end) };
            let parts = [part(whole.byte_range.start.0, e.at), place, part(end, whole.byte_range.end.0)];
            job.sections.splice(i..=i, parts.into_iter().filter(|s| s.byte_range.start < s.byte_range.end));
            drawn.push((job.text[..e.at].chars().count(), eq));
        }
        draw::lay_out(fonts, job, &drawn, beside)
    });
    let mut shown = shown.lock();
    let frame = shown.frame;
    shown.kept.insert(key, (Arc::clone(&galley), frame));
    galley
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui;

    #[test]
    fn copied_text_has_the_sources_again() {
        let ctx = Context::default();
        ctx.set_fonts(theme::builtin_fonts());
        let page = |ui: &mut Ui, copy: &str| {
            let c = place(ui.ctx(), r"\frac12", false);
            let d = place(ui.ctx(), "x", true);
            if !copy.is_empty() {
                ui.ctx().copy_text(copy.replace('1', &c.to_string()).replace('2', &d.to_string()));
            }
        };
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| page(ui, ""));
        let out = ctx.run_ui(egui::RawInput::default(), |ui| page(ui, "a 1 b 2 \u{f0001}\u{ffb00}"));
        let copied: Vec<_> = out.platform_output.commands.iter().collect();
        assert!(matches!(copied[..], [OutputCommand::CopyText(t)] if t == "a $\\frac12$ b $$x$$ \u{f0001}\u{ffb00}"), "{copied:?}");
    }
    /// The reading view draws equations, and layouts are made once.
    #[test]
    fn reading_view_keeps_its_layouts() {
        use crate::notes::markdown::{self, Style};
        let ctx = Context::default();
        ctx.set_fonts(theme::builtin_fonts());
        let text = "It is $5 or $6, so $x^2$ and $\\nope$.\n\n$$\\frac12$$\n$$\ny\n$$\n| a | $z$ |\n| --- | --- |\n| $\\|v\\|$ | 1 |\n";
        let settings = crate::model::Settings::default();
        for _ in 0..3 {
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let style = Style::from_ui(ui, settings.editor_font_size, &settings);
                    markdown::render(ui, text, style, None, None, &|_| false, None);
                });
            });
        }
        ctx.with_plugin(|shown: &mut Shown| {
            assert_eq!(shown.sources, ["$x^2$", "$\\nope$", "$$\\frac12$$", "$$y$$", "$z$", "$\\|v\\|$"]);
            assert_eq!(shown.kept.len(), 5, "one for each paragraph");
        });
    }
}
