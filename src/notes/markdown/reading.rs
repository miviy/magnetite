//! Read-only rendering with live checkboxes and explicitly activated links.
use std::ops::Range;

use super::{classify, fenced_line, inline, Block, Face, Ink, List, Span, Style};
use crate::model::ImageDisplay;
use crate::notes::images::{
    links,
    view::{self, Embed, Pictures, Request},
};
use eframe::egui::{self, text::LayoutJob, Align, CursorIcon, Label, Layout, Sense};

#[derive(Default)]
pub(crate) struct ResponseData {
    pub toggle_task: Option<usize>,
    pub link: Option<String>,
}

fn paragraph(ui: &mut egui::Ui, text: &str, kind: Block, style: Style, out: &mut Out<'_, '_>) {
    paragraph_with(ui, text, kind, style, out, false);
}

/// Where a link in the reading view goes.
#[derive(Clone, Copy)]
enum Target<'a> {
    Url(&'a str),
    /// The image at this index of the paragraph's images.
    Image(usize),
}

/// What rendering collects, and what drawing images needs.
pub(crate) struct Out<'r, 'p> {
    data: ResponseData,
    pics: Option<&'r mut Pictures<'p>>,
    /// The whole note: an image is found by where its text is in it.
    note: &'r str,
    /// In a table, images are links, so each cell stays one line.
    table: bool,
}

/// An image link's text: its alt text without a width, or its file name.
fn image_label(alt: &str, embed: &Embed) -> String {
    let (alt, _) = links::split_alt(alt);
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
fn paragraph_with(ui: &mut egui::Ui, text: &str, kind: Block, style: Style, out: &mut Out<'_, '_>, strong: bool) {
    let display = out.pics.as_ref().map(|p| p.look.display);
    let inline_images = display == Some(ImageDisplay::Inline) && !out.table && !matches!(kind, Block::Heading(_));
    let mut job = LayoutJob::default();
    let mut links = Vec::new();
    let mut images: Vec<Embed> = Vec::new();
    let mut shown_inline: Vec<Embed> = Vec::new();
    let mut char_pos = 0;
    let note = out.note;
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
        // A link label keeps its backslash escapes in the source ("\\["):
        // show the characters they stand for.
        let shown = match span.ink {
            Ink::Link(_) => unescape(span.text),
            _ => std::borrow::Cow::Borrowed(span.text),
        };
        let end = char_pos + shown.chars().count();
        if let Ink::Link(url) = span.ink {
            links.push((char_pos..end, Target::Url(url)));
        }
        if let Ink::Image(_) = span.ink {
            span.face.code = true;
        }
        let mut format = style.format(kind, span);
        if strong && !span.face.code {
            format.font_id = crate::theme::bold(format.font_id.size);
        }
        job.append(&shown, 0.0, format);
        char_pos = end;
    });
    // A line of only images shows no empty line of text above them.
    let only_images = job.text.trim().is_empty() && !shown_inline.is_empty();
    if !only_images {
        linked_label(ui, job, &links, &images, style, out);
    }
    if let (false, Some(pics)) = (shown_inline.is_empty(), out.pics.as_deref_mut()) {
        view::row(ui, &shown_inline, note, pics);
    }
}

/// Follow a link: open an image's file, or hand the address on.
fn follow(target: Target<'_>, images: &[Embed], out: &mut Out<'_, '_>) {
    match target {
        Target::Url(url) => out.data.link = Some(url.to_owned()),
        Target::Image(i) => {
            let Some(e) = images.get(i) else { return };
            match (&e.file, out.pics.as_deref_mut()) {
                (Some(file), Some(pics)) => pics.out.push(Request::Open(file.clone())),
                _ => out.data.link = view::link_text(e, out.note),
            }
        }
    }
}

fn linked_label(ui: &mut egui::Ui, mut job: LayoutJob, links: &[(Range<usize>, Target<'_>)], images: &[Embed], style: Style, out: &mut Out<'_, '_>) {
    job.wrap.max_width = ui.available_width().max(1.0);
    if links.is_empty() {
        ui.add(Label::new(job).wrap());
        return;
    }
    let (pos, galley, response) = Label::new(job)
        .wrap()
        .sense(Sense::click())
        .layout_in_ui(ui);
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
            Target::Url(url) => {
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
                    Target::Url(url) => url.to_owned(),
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
}

/// The characters of `range` in a laid-out paragraph.
fn text_of(galley: &egui::Galley, range: std::ops::Range<usize>) -> String {
    galley.text().chars().skip(range.start).take(range.len()).collect()
}

/// `s` with Markdown backslash escapes of ASCII punctuation removed.
fn unescape(s: &str) -> std::borrow::Cow<'_, str> {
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
fn escaped_at(s: &str, at: usize) -> bool {
    !s.as_bytes()[..at].iter().rev().take_while(|&&b| b == b'\\').count().is_multiple_of(2)
}

/// Cells of a table row. At most one unescaped border pipe is removed at each
/// edge, so `|| Name |` keeps its empty first cell.
fn table_cells(line: &str) -> impl Iterator<Item = &str> {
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

/// A cell's text with escaped pipes decoded. GFM requires `\|` for a literal
/// pipe in a cell, inside code spans too, and drops the backslash.
fn decode_pipes(cell: &str) -> std::borrow::Cow<'_, str> {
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

fn separator_row(line: &str) -> bool {
    table_cells(line).all(|c| {
        let s = c.trim().trim_matches(':');
        s.len() >= 3 && s.bytes().all(|c| c == b'-')
    })
}

/// `pics`: what showing the note's images needs; without it, images show
/// as their alt text.
pub(crate) fn render(
    ui: &mut egui::Ui,
    text: &str,
    style: Style,
    jump: Option<usize>,
    pics: Option<&mut Pictures<'_>>,
) -> ResponseData {
    let mut out = Out { data: ResponseData::default(), pics, note: text, table: false };
    let mut input = text.split_inclusive('\n').enumerate().peekable();
    let mut offset = 0;
    let mut fence = None;
    while let Some((index, line)) = input.next() {
        let start = offset;
        offset += line.chars().count();
        let line = line.trim_end_matches(['\r', '\n']);
        let area = ui
            .vertical(|ui| {
                if fenced_line(line, &mut fence) {
                    // Code inside a block quote is shown without its quote markers.
                    let depth = super::fence_depth(fence);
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
                        let mut body = next;
                        for _ in 0..depth {
                            body = super::quote_prefix_once(body);
                        }
                        code.push_str(body);
                    }
                    egui::Frame::new()
                        .fill(style.code_bg)
                        .inner_margin(8.0)
                        .corner_radius(5.0)
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.add(
                                Label::new(
                                    egui::RichText::new(code.trim_end_matches('\n'))
                                        .monospace()
                                        .size(style.size),
                                )
                                .wrap(),
                            );
                        });
                    return;
                }
                let b = classify(line);
                let body = &line[b.indent + b.prefix..];
                match b.kind {
                    Block::Rule => {
                        ui.separator();
                    }
                    Block::Heading(n) => {
                        ui.add_space(if n <= 2 { 5.0 } else { 2.0 });
                        paragraph(
                            ui,
                            super::heading_title(body).unwrap_or(""),
                            b.kind,
                            style,
                            &mut out,
                        );
                    }
                    Block::Item(list, checked) => {
                        ui.horizontal_top(|ui| {
                            ui.add_space(
                                (b.indent as f32 * style.size * 0.45)
                                    .min(ui.available_width() / 3.0),
                            );
                            match list {
                                List::Task => {
                                    let mut value = checked;
                                    if ui.checkbox(&mut value, "").changed() {
                                        out.data.toggle_task = Some(index);
                                    }
                                }
                                List::Quote => {
                                    ui.colored_label(style.accent, "┃");
                                }
                                List::Number => {
                                    ui.colored_label(
                                        style.accent,
                                        line[b.indent..b.indent + b.prefix].trim_end(),
                                    );
                                }
                                List::Bullet => {
                                    ui.colored_label(style.accent, "•");
                                }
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
                        let cols = table_cells(line).count();
                        let space = ui.available_width() / cols.max(1) as f32;
                        out.table = true;
                        egui::Grid::new(("md-table", index))
                            .striped(true)
                            .min_col_width(0.0)
                            .max_col_width(space.max(24.0))
                            .show(ui, |ui| {
                                for cell in table_cells(line) {
                                    let cell = decode_pipes(cell.trim());
                                    paragraph_with(ui, &cell, Block::Plain, style, &mut out, true);
                                }
                                ui.end_row();
                                if let Some((_, s)) = input.next() {
                                    offset += s.chars().count();
                                }
                                while let Some((_, row)) =
                                    input.next_if(|(_, s)| s.trim_start().starts_with('|'))
                                {
                                    offset += row.chars().count();
                                    for cell in table_cells(row).take(cols) {
                                        paragraph(
                                            ui,
                                            &decode_pipes(cell.trim()),
                                            Block::Plain,
                                            style,
                                            &mut out,
                                        );
                                    }
                                    ui.end_row();
                                }
                            });
                        out.table = false;
                    }
                    Block::Plain if line.trim().is_empty() => {
                        ui.add_space(style.size * 0.4);
                    }
                    Block::Plain => {
                        paragraph(ui, line, Block::Plain, style, &mut out);
                    }
                }
            })
            .response;
        if jump.is_some_and(|at| at >= start && (at < offset || input.peek().is_none())) {
            area.scroll_to_me(Some(Align::Center));
        }
    }
    out.data
}

#[cfg(test)]
mod tests {
    use super::{decode_pipes, separator_row, table_cells};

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
