//! Read-only rendering with live checkboxes and explicitly activated links.
use std::{ops::Range, sync::Arc};

use super::{classify, fenced_line, inline, lists::Nesting, Block, Face, Fences, Ink, List, Span, Style};
use crate::model::ImageDisplay;
use crate::notes::images::{
    links,
    view::{self, Embed, Pictures, Request},
    wrap::{Beside, Floats},
};
use crate::notes::math::{self, dollars, page::Written};
use crate::notes::paper;
use eframe::egui::{self, text::LayoutJob, Align, CursorIcon, Galley, Label, Layout, Response, Sense};

#[derive(Default)]
pub(crate) struct ResponseData {
    pub toggle_task: Option<usize>,
    pub link: Option<String>,
    /// Notebook paper rules, collected while the page is laid out.
    rules: Option<paper::Lines>,
    /// Where each block starts on screen, and where the last one ends.
    pub tops: Vec<f32>,
}

fn paragraph(ui: &mut egui::Ui, text: &str, kind: Block, style: Style, out: &mut Out<'_, '_>) -> Response {
    paragraph_with(ui, text, kind, style, out, false)
}

/// Where a link in the reading view goes.
#[derive(Clone, Copy)]
enum Target<'a> {
    /// An address, and whether it leads nowhere (a note not written yet).
    Url(&'a str, bool),
    /// The image at this index of the paragraph's images.
    Image(usize),
}

/// What rendering collects, and what drawing images and marking links needs.
pub(crate) struct Out<'r, 'p> {
    data: ResponseData,
    pics: Option<&'r mut Pictures<'p>>,
    /// Whether a link destination, as written, leads nowhere.
    broken: &'r dyn Fn(&str) -> bool,
    /// The whole note: an image is found by where its text is in it.
    note: &'r str,
    /// How far below its top the first line of the last paragraph starts: a
    /// tall equation in it makes room above.
    rise: f32,
    /// In a table, images are links, so each cell stays one line.
    table: bool,
    /// The table cell being drawn.
    cell: Cell,
    /// The pictures at the sides of the page, and where its left edge is.
    floats: Floats,
    left: f32,
    /// Those pictures and their places, drawn over the lines beside them.
    beside: Vec<(Embed, egui::Rect)>,
    /// Lines beside a picture stay as narrow all the way down (quotes).
    narrow: bool,
    /// The text is a list item's or a quote's.
    item: bool,
    /// How far right of its own place the text starts, beside a picture.
    shift: f32,
}

/// How a table cell's text sits in its column.
#[derive(Clone, Copy, Default)]
struct Cell {
    align: Align,
    /// The column's width, once it is known.
    width: f32,
    /// How wide the text is by itself.
    natural: f32,
}


/// An image link's text: its alt text without a width, or its file name.
fn image_label(alt: &str, embed: &Embed) -> String {
    let (alt, _) = links::read_alt(alt, embed.cell);
    let alt = unescape(alt.trim());
    if !alt.is_empty() {
        return alt.into_owned();
    }
    match embed.file.as_deref().and_then(|f| f.file_name()) {
        Some(name) => name.to_string_lossy().into_owned(),
        None => "image".to_owned(),
    }
}

/// `strong` sets the whole paragraph in bold (table headers), keeping code
/// spans monospace.
fn paragraph_with(ui: &mut egui::Ui, text: &str, kind: Block, style: Style, out: &mut Out<'_, '_>, strong: bool) -> Response {
    let display = out.pics.as_ref().map(|p| p.look.display);
    let inline_images = display == Some(ImageDisplay::Inline) && !out.table && !matches!(kind, Block::Heading(_));
    let mut job = LayoutJob::default();
    let mut links = Vec::new();
    let mut images: Vec<Embed> = Vec::new();
    let mut shown_inline: Vec<Embed> = Vec::new();
    let mut equations: Vec<Written> = Vec::new();
    let mut char_pos = 0;
    let ctx = ui.ctx().clone();
    let (note, broken_link, table) = (out.note, out.broken, out.table);
    let pics = out.pics.as_deref();
    inline(text, |mut span| {
        if span.ink == Ink::Marker {
            return;
        }
        if let Ink::Image(dest) = span.ink {
            match pics.and_then(|p| view::embed_in(note, span.text, dest, p.root, p.note)) {
                Some(e) if inline_images && e.file.is_some() => {
                    // Drawn below the text instead of its alt text.
                    shown_inline.push(e);
                    return;
                }
                Some(e) => {
                    let label = image_label(span.text, &e);
                    let end = char_pos + label.chars().count();
                    links.push((char_pos..end, Target::Image(images.len())));
                    images.push(e);
                    let link = Span { ink: Ink::Link(dest), face: Face { code: false, ..span.face }, ..span };
                    job.append(&label, 0.0, style.format(kind, link));
                    char_pos = end;
                    return;
                }
                None => {}
            }
        }
        if let Ink::Math(display) = span.ink {
            let tex = if table { decode_pipes(span.text) } else { span.text.into() };
            let mut format = style.format(kind, Span { ink: Ink::Body, ..span });
            if strong {
                format.font_id = crate::theme::strong(&format.font_id);
            }
            if math::too_long_to_show(&tex) {
                let marks = if display { "$$" } else { "$" };
                let source = format!("{marks}{tex}{marks}");
                char_pos += source.chars().count();
                format.color = style.math(&format).broken;
                job.append(&source, 0.0, format);
                return;
            }
            equations.push(Written { at: job.text.len(), tex: tex.to_string(), display, look: style.math(&format) });
            job.append(&String::from(math::page::place(&ctx, span.text, display)), 0.0, format);
            char_pos += 1;
            return;
        }
        // A link label keeps its backslash escapes in the source ("\\["):
        // show the characters they stand for.
        let shown = match span.ink {
            Ink::Link(_) => unescape(span.text),
            // In a table cell `\|` is a pipe, in code too (elsewhere the
            // backslash is an escape, which reads as a marker).
            _ if table => decode_pipes(span.text),
            _ => std::borrow::Cow::Borrowed(span.text),
        };
        let end = char_pos + shown.chars().count();
        if let Ink::Image(_) = span.ink {
            span.face.code = true;
        }
        let mut format = style.format(kind, span);
        if let Ink::Link(url) = span.ink {
            let broken = broken_link(url);
            if broken {
                format.color = style.broken;
                format.underline = egui::Stroke::new(1.0, style.broken);
            }
            links.push((char_pos..end, Target::Url(url, broken)));
        }
        if strong && !span.face.code {
            format.font_id = crate::theme::strong(&format.font_id);
        }
        job.append(&shown, 0.0, format);
        char_pos = end;
    });
    // Pictures at the sides come first: the text goes beside them.
    shown_inline.retain(|e| !place_beside(ui, e, out));
    if shown_inline.is_empty() {
        if job.text.is_empty() && !text.trim().is_empty() && links.is_empty() && !out.beside.is_empty() {
            // A line of nothing but such pictures.
            return ui.allocate_exact_size(egui::Vec2::ZERO, Sense::hover()).1;
        }
        // An item made room for itself, its mark included.
        if !out.table && !out.item {
            make_room(ui, 0.0, out);
        }
        return linked_label(ui, job, &links, &images, &equations, style, out);
    }
    // A line of only images shows no empty line of text above them.
    let label = (!job.text.trim().is_empty()).then(|| linked_label(ui, job, &links, &images, &equations, style, out));
    if let (Some(label), Some(rules)) = (&label, out.data.rules.as_mut()) {
        // The text sits on its own rule; the block's rule is below the pictures.
        rules.add(label.rect.bottom());
    }
    let row = ui
        .scope(|ui| {
            clear(ui, out);
            if let Some(pics) = out.pics.as_deref_mut() {
                view::row(ui, &shown_inline, note, pics);
            }
        })
        .response;
    match label {
        Some(label) => label.union(row),
        None => row,
    }
}

/// An equation on lines of its own, in the middle.
fn displayed(ui: &mut egui::Ui, tex: &str, style: Style) -> Response {
    let mut job = LayoutJob::default();
    job.wrap.max_width = ui.available_width().max(1.0);
    let format = style.format(Block::Plain, Span { text: "", face: Face::default(), ink: Ink::Body });
    let look = style.math(&format);
    let galley = if math::too_long_to_show(tex) {
        job.append(tex, 0.0, egui::TextFormat { color: look.broken, ..format });
        ui.fonts_mut(|fonts| fonts.layout_job(job))
    } else {
        job.append(&String::from(math::page::place(ui.ctx(), tex, true)), 0.0, format);
        math::page::lay_out(ui, job, &[Written { at: 0, tex: tex.to_owned(), display: true, look }], &Beside::default())
    };
    ui.add_space(style.size * 0.2);
    let response = ui.vertical_centered(|ui| ui.add(Label::new(galley))).inner;
    ui.add_space(style.size * 0.2);
    if response.hovered() {
        if let Some(problem) = math::problem(tex) {
            response.clone().on_hover_text_at_pointer(problem.message);
        }
    }
    response
}

/// Put the image of `embed` at its side of the page, if it has one and isn't
/// there yet.
fn place_beside(ui: &egui::Ui, embed: &Embed, out: &mut Out<'_, '_>) -> bool {
    if out.beside.iter().any(|(e, _)| e.markup.start == embed.markup.start) {
        return true;
    }
    let Some(pics) = out.pics.as_deref_mut() else { return false };
    let Some(side) = pics.look.side(embed) else { return false };
    let Some(size) = view::size_of(pics, ui.ctx(), embed, out.floats.column()) else { return false };
    let rect = out.floats.put(side, ui.cursor().top(), size);
    out.beside.push((embed.clone(), rect.translate(egui::vec2(out.left, 0.0))));
    true
}

/// Go on where there is room beside them for text `indent` further in.
fn make_room(ui: &mut egui::Ui, indent: f32, out: &Out<'_, '_>) {
    let y = ui.cursor().top();
    let from = out.floats.line(y, indent);
    if from > y {
        ui.add_space(from - y);
    }
}

/// Go on below the pictures at the sides.
fn clear(ui: &mut egui::Ui, out: &Out<'_, '_>) {
    let y = ui.cursor().top();
    let below = out.floats.below(y);
    if below > y {
        ui.add_space(below - y);
    }
}

/// Follow a link: open an image's file, or hand the address on.
fn follow(target: Target<'_>, images: &[Embed], out: &mut Out<'_, '_>) {
    match target {
        Target::Url(url, _) => out.data.link = Some(url.to_owned()),
        Target::Image(i) => {
            let Some(e) = images.get(i) else { return };
            match (&e.file, out.pics.as_deref_mut()) {
                (Some(file), Some(pics)) => pics.out.push(Request::Open(file.clone())),
                _ => out.data.link = view::link_text(e, out.note),
            }
        }
    }
}

fn linked_label(
    ui: &mut egui::Ui,
    mut job: LayoutJob,
    links: &[(Range<usize>, Target<'_>)],
    images: &[Embed],
    equations: &[Written],
    style: Style,
    out: &mut Out<'_, '_>,
) -> Response {
    let beside = if out.table { Beside::default() } else { out.floats.beside(ui.cursor().top()) };
    if !beside.is_none() {
        // The rows below the picture start further left than those beside it.
        let full = ui.available_rect_before_wrap();
        let place = egui::Rect::from_min_max(full.min - egui::vec2(out.shift, 0.0), full.max);
        let beside = if out.narrow { beside.throughout() } else { beside };
        job.wrap.max_width = place.width().max(1.0);
        let galley = math::page::lay_out(ui, job, equations, &beside);
        out.rise = galley.rows.first().map_or(0.0, |row| row.pos.y);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(place).layout(Layout::top_down(Align::Min)));
        let response = shown_label(&mut child, galley, links, images, equations, style, out);
        ui.advance_cursor_after_rect(response.rect);
        return response;
    }
    job.wrap.max_width = ui.available_width().max(1.0);
    // Laid out here so its rows can be ruled; the label keeps it as it is.
    let galley = math::page::lay_out(ui, job, equations, &Beside::default());
    out.rise = galley.rows.first().map_or(0.0, |row| row.pos.y);
    out.cell.natural = galley.size().x;
    let galley = aligned(galley, out.cell.align, out.cell.width);
    shown_label(ui, galley, links, images, equations, style, out)
}

/// Resting on an equation that can't be shown says what is wrong with it.
fn equation_problem(response: &Response, galley: &egui::Galley, pos: egui::Pos2, equations: &[Written]) {
    let Some(p) = response.hover_pos().filter(|_| !equations.is_empty()) else { return };
    let at = glyph_at(galley, (p - pos).to_pos2());
    let byte = at.and_then(|at| galley.text().char_indices().nth(at)).map(|(b, _)| b);
    let here = byte.and_then(|b| equations.iter().find(|e| e.at == b));
    if let Some(problem) = here.and_then(|e| math::problem(&e.tex)) {
        response.clone().on_hover_text_at_pointer(problem.message);
    }
}

fn shown_label(
    ui: &mut egui::Ui,
    galley: std::sync::Arc<egui::Galley>,
    links: &[(Range<usize>, Target<'_>)],
    images: &[Embed],
    equations: &[Written],
    style: Style, out: &mut Out<'_, '_>) -> Response {
    if links.is_empty() {
        let response = ui.add(Label::new(galley.clone()));
        equation_problem(&response, &galley, response.rect.min, equations);
        if let Some(rules) = &mut out.data.rules {
            rules.wraps(response.rect.top(), &galley);
        }
        return response;
    }
    let (pos, galley, response) = Label::new(galley).sense(Sense::click()).layout_in_ui(ui);
    if let Some(rules) = &mut out.data.rules {
        rules.wraps(pos.y, &galley);
    }
    equation_problem(&response, &galley, pos, equations);
    // Keyboard activation (Enter on the focused paragraph) has no pointer
    // position: open its only link, or list its links as focusable buttons.
    let chooser = response.id.with("links");
    if response.clicked() && response.interact_pointer_pos().is_none() {
        if let [(_, target)] = links {
            follow(*target, images, out);
        } else {
            let open = !ui.data(|d| d.get_temp::<bool>(chooser).unwrap_or(false));
            ui.data_mut(|d| d.insert_temp(chooser, open));
        }
    }
    // A cursor snaps to the nearest caret, including blank space past a row.
    // Links only respond over one of their actual glyphs.
    let link_at = |p: egui::Pos2| {
        glyph_at(&galley, (p - pos).to_pos2()).and_then(|index| links.iter().find(|(r, _)| r.contains(&index)))
    };
    if let Some((_, target)) = response.hover_pos().and_then(link_at) {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        match *target {
            Target::Url(url, true) => {
                response.clone().on_hover_text(format!("{url}\nNothing here yet. Click to create it."));
            }
            Target::Url(url, false) => {
                response.clone().on_hover_text(url);
            }
            Target::Image(i) => {
                if let (Some(e), Some(pics)) = (images.get(i), out.pics.as_deref_mut()) {
                    if pics.look.display == ImageDisplay::OnHover {
                        response.clone().on_hover_ui_at_pointer(|ui| view::preview(ui, e, pics));
                    } else if let Some(file) = &e.file {
                        response.clone().on_hover_text(file.display().to_string());
                    }
                }
            }
        }
    }
    // Follow a link only for a pointer click on it, at the click's position.
    if response.clicked() {
        if let Some((_, target)) = response.interact_pointer_pos().and_then(link_at) {
            follow(*target, images, out);
        }
    }
    ui.painter().galley(pos, galley.clone(), style.text);
    if links.len() > 1 && ui.data(|d| d.get_temp::<bool>(chooser).unwrap_or(false)) {
        ui.horizontal_wrapped(|ui| {
            for (range, target) in links {
                let label: String = text_of(&galley, range.clone());
                let tip = match *target {
                    Target::Url(url, _) => url.to_owned(),
                    Target::Image(i) => images.get(i).and_then(|e| e.file.as_ref()).map(|f| f.display().to_string()).unwrap_or_default(),
                };
                let b = ui.small_button(if label.trim().is_empty() { tip.clone() } else { label });
                if b.on_hover_text(tip).clicked() {
                    follow(*target, images, out);
                    ui.data_mut(|d| d.remove::<bool>(chooser));
                }
            }
        });
    }
    response
}

/// The characters of `range` in a laid-out paragraph.
fn text_of(galley: &egui::Galley, range: std::ops::Range<usize>) -> String {
    galley.text().chars().skip(range.start).take(range.len()).collect()
}

/// `s` with Markdown backslash escapes of ASCII punctuation removed.
pub(super) fn unescape(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.contains('\\') {
        return s.into();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek().is_some_and(char::is_ascii_punctuation) {
            out.extend(chars.next());
        } else {
            out.push(c);
        }
    }
    out.into()
}

fn glyph_at(galley: &egui::Galley, p: egui::Pos2) -> Option<usize> {
    let mut start = 0;
    for row in &galley.rows {
        if row.rect().contains(p) {
            let x = p.x - row.pos.x;
            return row
                .glyphs
                .iter()
                .position(|g| (g.pos.x..g.max_x()).contains(&x))
                .map(|i| start + i);
        }
        start += row.char_count_including_newline().0;
    }
    None
}

/// Whether the byte at `at` is escaped by an odd run of backslashes before it.
pub(super) fn escaped_at(s: &str, at: usize) -> bool {
    !s.as_bytes()[..at].iter().rev().take_while(|&&b| b == b'\\').count().is_multiple_of(2)
}

/// Cells of a table row. At most one unescaped border pipe is removed at each
/// edge, so `|| Name |` keeps its empty first cell.
pub(super) fn table_cells(line: &str) -> impl Iterator<Item = &str> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let row = match line.strip_suffix('|') {
        Some(inner) if !escaped_at(line, inner.len()) => inner,
        _ => line,
    };
    let mut escaped = false;
    row.split(move |ch| {
        let delimiter = ch == '|' && !escaped;
        escaped = ch == '\\' && !escaped;
        delimiter
    })
}

/// Text of a table cell with escaped pipes decoded. GFM requires `\|` for
/// a literal pipe in a cell, inside code spans too, and drops the backslash.
pub(super) fn decode_pipes(cell: &str) -> std::borrow::Cow<'_, str> {
    if !cell.contains("\\|") {
        return cell.into();
    }
    let mut out = String::with_capacity(cell.len());
    for (at, c) in cell.char_indices() {
        if c == '\\' && cell[at + 1..].starts_with('|') && !escaped_at(cell, at) {
            continue;
        }
        out.push(c);
    }
    out.into()
}

pub(super) fn separator_row(line: &str) -> bool {
    table_cells(line).all(|c| {
        let s = c.trim().trim_matches(':');
        !s.is_empty() && s.bytes().all(|c| c == b'-')
    })
}

/// Where the columns of a table are, as its divider row says: `:---` left,
/// `:---:` centred, `---:` right, and left where it says nothing.
pub(super) fn column_aligns(divider: &str) -> Vec<Align> {
    table_cells(divider)
        .map(|cell| {
            let cell = cell.trim();
            match (cell.starts_with(':'), cell.ends_with(':')) {
                (true, true) => Align::Center,
                (false, true) => Align::Max,
                _ => Align::Min,
            }
        })
        .collect()
}

/// `galley`, laid out from the left in `width`, with its lines at `align`.
/// Its place stays that of the whole width, so nothing else has to know: a
/// `LayoutJob`'s own `halign` puts lines on both sides of its origin instead.
/// Spaces at the end of a line hang past it.
pub(crate) fn aligned(galley: Arc<Galley>, align: Align, width: f32) -> Arc<Galley> {
    aligned_at(galley, align, width, 0, 0.0)
}

/// The same for a field being typed in, with the caret at character `caret`:
/// spaces at the end of the text move it once those before the caret hang out
/// further than `hang`, so the caret stays in sight.
pub(crate) fn aligned_at(mut galley: Arc<Galley>, align: Align, width: f32, caret: usize, hang: f32) -> Arc<Galley> {
    if align == Align::Min || !width.is_finite() {
        return galley;
    }
    let out = Arc::make_mut(&mut galley);
    let (mut right, mut drawn) = (0.0_f32, egui::Rect::NOTHING);
    let mut last = out.rows.len();
    let mut start = 0;
    for row in &mut out.rows {
        last -= 1;
        let end = start + row.glyphs.len();
        let ending = || row.glyphs.iter().rev().take_while(|g| g.chr.is_whitespace());
        let spaces: f32 = ending().map(|g| g.advance_width).sum();
        let typed: f32 = match last {
            0 => ending().skip(end.saturating_sub(caret)).map(|g| g.advance_width).sum(),
            _ => 0.0,
        };
        start = end;
        let text = row.size.x - spaces + (typed - hang).max(0.0);
        let room = (width - text).max(0.0) * align.to_factor();
        row.pos.x += (room * out.pixels_per_point).round() / out.pixels_per_point;
        right = right.max(row.pos.x + row.size.x - spaces);
        drawn |= row.visuals.mesh_bounds.translate(row.pos.to_vec2());
    }
    out.rect.max.x = right;
    out.mesh_bounds = drawn;
    galley
}

/// The reading view of `text`. Links for which `broken` returns true (given
/// the destination as written) are drawn in the warning colour.
///
/// `page`: the width of the page when it is ruled as notebook paper. Then
/// each line sits on a rule: blocks follow one another without gaps and a
/// blank line is one ruled line.
///
/// `pics`: what showing the note's images needs; without it, images show
/// as their alt text.
pub(crate) fn render(
    ui: &mut egui::Ui,
    text: &str,
    style: Style,
    jump: Option<usize>,
    page: Option<egui::Rangef>,
    broken: &dyn Fn(&str) -> bool,
    pics: Option<&mut Pictures<'_>>,
) -> ResponseData {
    let mut out = Out {
        data: ResponseData::default(),
        pics,
        broken,
        note: text,
        rise: 0.0,
        table: false,
        cell: Cell::default(),
        floats: Floats::new(ui.available_width().max(1.0), style.size),
        left: ui.cursor().left(),
        beside: Vec::new(),
        narrow: false,
        item: false,
        shift: 0.0,
    };
    let pitch = style.line_height(ui);
    let ruled = page.is_some();
    let zoom = style.zoom;
    if zoom != 1.0 {
        // List marks, checkboxes and the space between blocks are sized by
        // the interface's style.
        let s = ui.style_mut();
        s.text_styles.values_mut().for_each(|f| f.size *= zoom);
        let spacing = &mut s.spacing;
        spacing.item_spacing *= zoom;
        spacing.interact_size *= zoom;
        for size in [&mut spacing.icon_width, &mut spacing.icon_width_inner, &mut spacing.icon_spacing] {
            *size *= zoom;
        }
    }
    let slot = page.map(|page| {
        out.data.rules = Some(paper::Lines::new(ui, page));
        // List rows, table rows and checkboxes one line of text tall.
        let spacing = ui.spacing_mut();
        spacing.item_spacing.y = 0.0;
        spacing.interact_size.y = pitch;
        paper::reserve(ui)
    });
    let mut input = text.split_inclusive('\n').enumerate().peekable();
    let mut offset = 0;
    let mut fence = Fences::of(text);
    let mut nesting = Nesting::default();
    // Code blocks so far, which keeps each one's place when it is scrolled.
    let mut blocks = 0usize;
    let view = ui.id();
    while let Some((index, line)) = input.next() {
        let start = offset;
        offset += line.chars().count();
        let line = line.trim_end_matches(['\r', '\n']);
        let code = fenced_line(line, &mut fence);
        let equation = code && fence.equation(line);
        let area = ui
            .vertical(|ui| {
                if code {
                    clear(ui, &out);
                    nesting.other(line);
                    // Code inside a block quote is shown without its quote markers
                    // and, in a list, without the item's indentation.
                    let depth = super::fence_depth(fence);
                    let column = fence.column();
                    let mut code = String::new();
                    while let Some((_, next)) = input.peek() {
                        if depth > 0 && super::quote_prefix(next).0 < depth {
                            break; // the quote ended: that line is not part of the block
                        }
                        let mut after = fence;
                        fenced_line(next, &mut after);
                        let (_, next) = input.next().expect("peeked");
                        offset += next.chars().count();
                        fence = after;
                        if fence.is_none() {
                            break;
                        }
                        code.push_str(super::code_line(next.trim_end_matches(['\r', '\n']), depth, column));
                        code.push('\n');
                    }
                    if equation {
                        displayed(ui, code.trim_end_matches('\n'), style);
                        return;
                    }
                    // A code block covers the rules behind it.
                    let id = view.with(("code", blocks));
                    blocks += 1;
                    style.code.show(ui, id, super::fence_info(line), code.trim_end_matches('\n'));
                    return;
                }
                let b = classify(line);
                let body = &line[b.indent + b.prefix..];
                let level = nesting.line(line).unwrap_or(0);
                match b.kind {
                    Block::Rule if ruled => {
                        clear(ui, &out);
                        // A line of its own, the break drawn over its rule.
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), pitch), Sense::hover());
                        let color = ui.visuals().widgets.noninteractive.bg_stroke.color;
                        ui.painter().add(paper::sharp_hline(ui, rect.x_range(), rect.bottom(), color));
                    }
                    Block::Rule => {
                        clear(ui, &out);
                        ui.separator();
                    }
                    Block::Heading(n) => {
                        ui.add_space(if n <= 2 { 5.0 } else { 2.0 } * zoom);
                        paragraph(
                            ui,
                            super::heading_title(body).unwrap_or(""),
                            b.kind,
                            style,
                            &mut out,
                        );
                    }
                    Block::Item(list, checked) => {
                        if body.contains("![") && !matches!(super::paragraph_style(line).kind, Block::Heading(_)) {
                            // Its mark goes beside its pictures too.
                            inline(body, |span| {
                                let Ink::Image(dest) = span.ink else { return };
                                let found = out.pics.as_deref().and_then(|p| view::embed_in(out.note, span.text, dest, p.root, p.note));
                                if let Some(e) = found.filter(|e| e.file.is_some()) {
                                    place_beside(ui, &e, &mut out);
                                }
                            });
                        }
                        make_room(ui, out.floats.item_indent(level, style.lists.step), &out);
                        out.item = true;
                        out.shift = out.floats.beside(ui.cursor().top()).first_left();
                        out.narrow = list == List::Quote;
                        // A mark stands beside its first line, which is lower
                        // than the item's top when an equation in it is tall.
                        let risen = view.with(("rise", index));
                        let rise = ui.data(|d| d.get_temp::<f32>(risen).unwrap_or(0.0));
                        out.rise = 0.0;
                        ui.horizontal_top(|ui| {
                            ui.add_space(out.shift);
                            ui.add_space(
                                (level as f32 * style.size * style.lists.step)
                                    .min(ui.available_width() / 3.0),
                            );
                            let mut mark = |ui: &mut egui::Ui| match list {
                                List::Task => {
                                    let mut value = checked;
                                    if ui.checkbox(&mut value, "").changed() {
                                        out.data.toggle_task = Some(index);
                                    }
                                }
                                List::Quote => {
                                    // Painted: "┃" is missing from some fonts.
                                    let h = style.line_height(ui);
                                    let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0 * zoom, h), Sense::hover());
                                    let bar = egui::Rect::from_center_size(rect.center(), egui::vec2(3.0 * zoom, h * 0.9));
                                    ui.painter().rect_filled(bar, 1.5, style.accent);
                                }
                                List::Number => {
                                    ui.colored_label(
                                        style.accent,
                                        line[b.indent..b.indent + b.prefix].trim_end(),
                                    );
                                }
                                List::Bullet => {
                                    // Text starts where the text of a formatted note does.
                                    let size = egui::vec2(style.size * 1.4 - ui.spacing().item_spacing.x, style.line_height(ui));
                                    let (rect, _) = ui.allocate_exact_size(size.max(egui::Vec2::ZERO), Sense::hover());
                                    let center = rect.left_center() + egui::vec2(style.size * 0.63, 0.0);
                                    style.lists.bullets.at(level).paint(ui.painter(), center, style.size, style.accent);
                                }
                            };
                            if rise > 0.0 {
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    ui.add_space(rise);
                                    mark(ui);
                                });
                            } else {
                                mark(ui);
                            }
                            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                let para = super::paragraph_style(line);
                                if matches!(para.kind, Block::Heading(_)) {
                                    let title = &line[para.indent + para.prefix..];
                                    paragraph(
                                        ui,
                                        super::heading_title(title).unwrap_or(""),
                                        para.kind,
                                        style,
                                        &mut out,
                                    );
                                } else {
                                    paragraph(ui, body, b.kind, style, &mut out);
                                }
                            });
                        });
                        (out.shift, out.narrow, out.item) = (0.0, false, false);
                        if out.rise != rise {
                            ui.data_mut(|d| d.insert_temp(risen, out.rise));
                            ui.ctx().request_discard("a list mark moved");
                        }
                    }
                    Block::Table => {
                        // Only treat a pipe block as a table when it has a Markdown divider
                        // row with as many cells as the header.
                        if !input.peek().is_some_and(|(_, s)| {
                            s.contains('|')
                                && separator_row(s)
                                && table_cells(s).count() == table_cells(line).count()
                        }) {
                            paragraph(ui, line, Block::Plain, style, &mut out);
                            return;
                        }
                        clear(ui, &out);
                        let cols = table_cells(line).count();
                        let space = ui.available_width() / cols.max(1) as f32;
                        out.table = true;
                        let aligns = match input.peek() {
                            Some((_, divider)) if style.columns => column_aligns(divider),
                            _ => Vec::new(),
                        };
                        // A column is as wide as its widest cell, which is
                        // known once all are drawn: an aligned table is drawn
                        // again when that changes, before anything shows.
                        let widths_id = ui.id().with(("md-table-columns", index));
                        let is_aligned = aligns.iter().any(|&a| a != Align::Min);
                        let known: Vec<f32> = match is_aligned {
                            true => ui.data(|d| d.get_temp(widths_id)).unwrap_or_default(),
                            false => Vec::new(),
                        };
                        let mut widths = vec![0.0_f32; if is_aligned { cols } else { 0 }];
                        let cell_at = |col: usize| Cell {
                            align: aligns.get(col).copied().unwrap_or_default(),
                            // Never more than there is room for now: a wide
                            // cell would keep the column wide for the rest.
                            width: known.get(col).copied().unwrap_or(0.0).min(space.max(24.0)),
                            natural: 0.0,
                        };
                        // On paper the rules mark the rows instead of stripes.
                        egui::Grid::new(("md-table", index))
                            .striped(!ruled)
                            .min_col_width(0.0)
                            .max_col_width(space.max(24.0))
                            .show(ui, |ui| {
                                let mut bottom = f32::NEG_INFINITY;
                                // Cells stay slices of the note, so their
                                // images are found in it.
                                for (col, cell) in table_cells(line).enumerate() {
                                    out.cell = cell_at(col);
                                    let r = paragraph_with(ui, cell.trim(), Block::Plain, style, &mut out, true);
                                    if let Some(w) = widths.get_mut(col) {
                                        *w = w.max(out.cell.natural);
                                    }
                                    bottom = bottom.max(r.rect.bottom());
                                }
                                ui.end_row();
                                if let Some(rules) = &mut out.data.rules {
                                    rules.add(bottom);
                                }
                                if let Some((_, s)) = input.next() {
                                    offset += s.chars().count();
                                }
                                while let Some((_, row)) =
                                    input.next_if(|(_, s)| s.trim_start().starts_with('|'))
                                {
                                    offset += row.chars().count();
                                    let mut bottom = f32::NEG_INFINITY;
                                    for (col, cell) in table_cells(row).take(cols).enumerate() {
                                        out.cell = cell_at(col);
                                        let r = paragraph(ui, cell.trim(), Block::Plain, style, &mut out);
                                        if let Some(w) = widths.get_mut(col) {
                                            *w = w.max(out.cell.natural);
                                        }
                                        bottom = bottom.max(r.rect.bottom());
                                    }
                                    ui.end_row();
                                    if let Some(rules) = &mut out.data.rules {
                                        rules.add(bottom);
                                    }
                                }
                            });
                        out.table = false;
                        out.cell = Cell::default();
                        if widths != known {
                            ui.data_mut(|d| d.insert_temp(widths_id, widths));
                            ui.ctx().request_discard("table column widths");
                            ui.ctx().request_repaint();
                        }
                    }
                    Block::Plain if line.trim().is_empty() => {
                        make_room(ui, 0.0, &out);
                        ui.add_space(if ruled { pitch } else { style.size * 0.4 });
                    }
                    Block::Plain if dollars::alone(line).is_some() => {
                        clear(ui, &out);
                        displayed(ui, dollars::alone(line).unwrap_or_default().trim(), style);
                    }
                    Block::Plain => {
                        paragraph(ui, line, Block::Plain, style, &mut out);
                    }
                }
            })
            .response;
        // A line of nothing but pictures at the sides takes no room.
        let bare = area.rect.height() == 0.0;
        if bare {
            ui.add_space(-ui.spacing().item_spacing.y);
        }
        if let Some(rules) = out.data.rules.as_mut().filter(|_| (!code || equation) && !bare) {
            rules.add(area.rect.bottom());
        }
        out.data.tops.push(area.rect.top());
        if jump.is_some_and(|at| at >= start && (at < offset || input.peek().is_none())) {
            area.scroll_to_me(Some(Align::Center));
        }
    }
    clear(ui, &out);
    for (embed, rect) in std::mem::take(&mut out.beside) {
        if let Some(pics) = out.pics.as_deref_mut() {
            view::draw(ui, rect, &embed, text, pics);
        }
    }
    if let (Some(slot), Some(rules)) = (slot, out.data.rules.take()) {
        rules.paint(ui, slot, ui.min_rect().bottom(), pitch);
    }
    out.data.tops.push(ui.min_rect().bottom());
    out.data
}

#[cfg(test)]
mod tests {
    use super::{decode_pipes, separator_row, table_cells};
    use crate::notes::markdown::{inline, Ink};

    /// A cell with an escaped pipe is still a slice of the note: its image
    /// is found there, so it stays a picture link in the reading view.
    #[test]
    fn images_in_cells_with_escaped_pipes_are_found_in_the_note() {
        let note = "| ![p](p.png) \\| caption | `a\\|b` |\n| --- | --- |\n";
        let line = note.lines().next().unwrap();
        let cells: Vec<&str> = table_cells(line).map(str::trim).collect();
        let mut found = Vec::new();
        inline(cells[0], |span| {
            if let Ink::Image(dest) = span.ink {
                found.push(crate::notes::images::view::embed_in(note, span.text, dest, std::path::Path::new("/notes"), "N.md").is_some());
            }
        });
        assert_eq!(found, [true]);
        // Its escaped pipe reads as a pipe: the backslash is a marker.
        let mut text = String::new();
        inline(cells[0], |span| {
            if span.ink != Ink::Marker && !matches!(span.ink, Ink::Image(_)) {
                text.push_str(span.text);
            }
        });
        assert_eq!(text.trim(), "| caption");
        assert_eq!(decode_pipes(cells[1]), "`a|b`");
    }

    #[test]
    fn link_labels_show_their_escaped_characters() {
        assert_eq!(super::unescape(r"Array \[index"), "Array [index");
        assert_eq!(super::unescape(r"a\b"), r"a\b");
        assert!(separator_row("--- | ---") && table_cells("--- | ---").count() == 2);
    }

    #[test]
    fn only_one_border_pipe_is_removed_at_each_edge() {
        assert_eq!(table_cells("|| Name |").map(str::trim).collect::<Vec<_>>(), ["", "Name"]);
        assert_eq!(table_cells("| Name ||").map(str::trim).collect::<Vec<_>>(), ["Name", ""]);
        assert_eq!(table_cells("| --- |").count(), 1);
        assert!(separator_row("| --- | --- |"));
        // One dash is enough, as in GitHub's Markdown.
        assert!(separator_row("|:-:|-|") && !separator_row("| | - |") && !separator_row("|:|-|"));
    }

    #[test]
    fn escaped_pipes_are_decoded_in_cells_including_code() {
        assert_eq!(decode_pipes(r"`a\|b`"), "`a|b`");
        assert_eq!(decode_pipes(r"Head \| text"), "Head | text");
        assert_eq!(decode_pipes(r"plain"), "plain");
    }

    #[test]
    fn table_cells_respect_escaped_pipes_and_borders() {
        assert_eq!(
            table_cells(r"| Head \| text | Even \\| End \||").map(str::trim).collect::<Vec<_>>(),
            [r"Head \| text", r"Even \\", r"End \|"]
        );
    }
}
