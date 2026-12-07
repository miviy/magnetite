//! Read-only rendering with live checkboxes and explicitly activated links.
use super::{classify, fenced_line, inline, Block, Ink, List, Style};
use crate::notes::paper;
use eframe::egui::{self, text::LayoutJob, Align, CursorIcon, Label, Layout, Response, Sense};

#[derive(Default)]
pub(crate) struct ResponseData {
    pub toggle_task: Option<usize>,
    pub link: Option<String>,
    /// Notebook paper rules, collected while the page is laid out.
    rules: Option<paper::Lines>,
}

/// What a render collects, and how it tells broken links apart.
struct Sink<'a> {
    out: ResponseData,
    broken: &'a dyn Fn(&str) -> bool,
}

fn paragraph(
    ui: &mut egui::Ui,
    text: &str,
    kind: Block,
    style: Style,
    result: &mut Sink<'_>,
) -> Response {
    paragraph_with(ui, text, kind, style, result, false)
}

/// `strong` sets the whole paragraph in bold (table headers), keeping code
/// spans monospace.
fn paragraph_with(
    ui: &mut egui::Ui,
    text: &str,
    kind: Block,
    style: Style,
    result: &mut Sink<'_>,
    strong: bool,
) -> Response {
    let mut job = LayoutJob::default();
    let mut links = Vec::new();
    let mut char_pos = 0;
    inline(text, |span| {
        if span.ink == Ink::Marker {
            return;
        }
        // A link label keeps its backslash escapes in the source ("\\["):
        // show the characters they stand for.
        let shown = match span.ink {
            Ink::Link(_) => unescape(span.text),
            _ => std::borrow::Cow::Borrowed(span.text),
        };
        let end = char_pos + shown.chars().count();
        let mut format = style.format(kind, span);
        if let Ink::Link(url) = span.ink {
            let broken = (result.broken)(url);
            if broken {
                format.color = style.broken;
                format.underline = egui::Stroke::new(1.0, style.broken);
            }
            links.push((char_pos..end, url, broken));
        }
        if strong && !span.face.code {
            format.font_id = crate::theme::bold(format.font_id.size);
        }
        job.append(&shown, 0.0, format);
        char_pos = end;
    });
    job.wrap.max_width = ui.available_width().max(1.0);
    // Laid out here so its rows can be ruled; the label keeps it as it is.
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    if links.is_empty() {
        let response = ui.add(Label::new(galley.clone()));
        if let Some(rules) = &mut result.out.rules {
            rules.wraps(response.rect.top(), &galley);
        }
        return response;
    }
    let (pos, galley, response) = Label::new(galley).sense(Sense::click()).layout_in_ui(ui);
    if let Some(rules) = &mut result.out.rules {
        rules.wraps(pos.y, &galley);
    }
    // Keyboard activation (Enter on the focused paragraph) has no pointer
    // position: open its only link, or list its links as focusable buttons.
    let chooser = response.id.with("links");
    if response.clicked() && response.interact_pointer_pos().is_none() {
        if let [(_, url, _)] = links.as_slice() {
            result.out.link = Some((*url).to_owned());
        } else {
            let open = !ui.data(|d| d.get_temp::<bool>(chooser).unwrap_or(false));
            ui.data_mut(|d| d.insert_temp(chooser, open));
        }
    }
    // A cursor snaps to the nearest caret, including blank space past a row.
    // Links only respond over one of their actual glyphs.
    let link_at = |p: egui::Pos2| {
        glyph_at(&galley, (p - pos).to_pos2()).and_then(|index| links.iter().find(|(r, _, _)| r.contains(&index)))
    };
    if let Some((_, url, broken)) = response.hover_pos().and_then(link_at) {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        if *broken {
            response.clone().on_hover_text(format!("{url}\nNothing here yet. Click to create it."));
        } else {
            response.clone().on_hover_text(*url);
        }
    }
    // Follow a link only for a pointer click on it, at the click's position.
    if response.clicked() {
        if let Some((_, url, _)) = response.interact_pointer_pos().and_then(link_at) {
            result.out.link = Some((*url).to_owned());
        }
    }
    ui.painter().galley(pos, galley.clone(), style.text);
    if links.len() > 1 && ui.data(|d| d.get_temp::<bool>(chooser).unwrap_or(false)) {
        ui.horizontal_wrapped(|ui| {
            for (range, url, _) in &links {
                let label: String = text_of(&galley, range.clone());
                let b = ui.small_button(if label.trim().is_empty() { (*url).to_owned() } else { label });
                if b.on_hover_text(*url).clicked() {
                    result.out.link = Some((*url).to_owned());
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

/// A cell's text with escaped pipes decoded. GFM requires `\|` for a literal
/// pipe in a cell, inside code spans too, and drops the backslash.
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
        s.len() >= 3 && s.bytes().all(|c| c == b'-')
    })
}

/// The reading view of `text`. Links for which `broken` returns true (given
/// the destination as written) are drawn in the warning colour.
///
/// `page`: the width of the page when it is ruled as notebook paper. Then
/// each line sits on a rule: blocks follow one another without gaps and a
/// blank line is one ruled line.
pub(crate) fn render(
    ui: &mut egui::Ui,
    text: &str,
    style: Style,
    jump: Option<usize>,
    page: Option<egui::Rangef>,
    broken: &dyn Fn(&str) -> bool,
) -> ResponseData {
    let mut result = Sink { out: ResponseData::default(), broken };
    let pitch = style.line_height(ui);
    let ruled = page.is_some();
    let slot = page.map(|page| {
        result.out.rules = Some(paper::Lines::new(ui, page));
        // List rows, table rows and checkboxes one line of text tall.
        let spacing = ui.spacing_mut();
        spacing.item_spacing.y = 0.0;
        spacing.interact_size.y = pitch;
        paper::reserve(ui)
    });
    let mut input = text.split_inclusive('\n').enumerate().peekable();
    let mut offset = 0;
    let mut fence = None;
    while let Some((index, line)) = input.next() {
        let start = offset;
        offset += line.chars().count();
        let line = line.trim_end_matches(['\r', '\n']);
        let code = fenced_line(line, &mut fence);
        let area = ui
            .vertical(|ui| {
                if code {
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
                    // A code block covers the rules behind it.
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
                    Block::Rule if ruled => {
                        // A line of its own, the break drawn over its rule.
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), pitch), Sense::hover());
                        let color = ui.visuals().widgets.noninteractive.bg_stroke.color;
                        ui.painter().add(paper::sharp_hline(ui, rect.x_range(), rect.bottom(), color));
                    }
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
                            &mut result,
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
                                        result.out.toggle_task = Some(index);
                                    }
                                }
                                List::Quote => {
                                    // Painted: "┃" is missing from some fonts.
                                    let h = style.line_height(ui);
                                    let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, h), Sense::hover());
                                    let bar = egui::Rect::from_center_size(rect.center(), egui::vec2(3.0, h * 0.9));
                                    ui.painter().rect_filled(bar, 1.5, style.accent);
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
                                        &mut result,
                                    );
                                } else {
                                    paragraph(ui, body, b.kind, style, &mut result);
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
                            paragraph(ui, line, Block::Plain, style, &mut result);
                            return;
                        }
                        let cols = table_cells(line).count();
                        let space = ui.available_width() / cols.max(1) as f32;
                        // On paper the rules mark the rows instead of stripes.
                        egui::Grid::new(("md-table", index))
                            .striped(!ruled)
                            .min_col_width(0.0)
                            .max_col_width(space.max(24.0))
                            .show(ui, |ui| {
                                let mut bottom = f32::NEG_INFINITY;
                                for cell in table_cells(line) {
                                    let cell = decode_pipes(cell.trim());
                                    let r = paragraph_with(ui, &cell, Block::Plain, style, &mut result, true);
                                    bottom = bottom.max(r.rect.bottom());
                                }
                                ui.end_row();
                                if let Some(rules) = &mut result.out.rules {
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
                                    for cell in table_cells(row).take(cols) {
                                        let r = paragraph(
                                            ui,
                                            &decode_pipes(cell.trim()),
                                            Block::Plain,
                                            style,
                                            &mut result,
                                        );
                                        bottom = bottom.max(r.rect.bottom());
                                    }
                                    ui.end_row();
                                    if let Some(rules) = &mut result.out.rules {
                                        rules.add(bottom);
                                    }
                                }
                            });
                    }
                    Block::Plain if line.trim().is_empty() => {
                        ui.add_space(if ruled { pitch } else { style.size * 0.4 });
                    }
                    Block::Plain => {
                        paragraph(ui, line, Block::Plain, style, &mut result);
                    }
                }
            })
            .response;
        if let Some(rules) = result.out.rules.as_mut().filter(|_| !code) {
            rules.add(area.rect.bottom());
        }
        if jump.is_some_and(|at| at >= start && (at < offset || input.peek().is_none())) {
            area.scroll_to_me(Some(Align::Center));
        }
    }
    if let (Some(slot), Some(rules)) = (slot, result.out.rules.take()) {
        rules.paint(ui, slot, ui.min_rect().bottom(), pitch);
    }
    result.out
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
