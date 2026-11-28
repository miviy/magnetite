//! Read-only rendering with live checkboxes and explicitly activated links.
use super::{classify, fenced_line, inline, Block, Ink, List, Style};
use eframe::egui::{self, text::LayoutJob, Align, CursorIcon, Label, Layout, Response, Sense};

#[derive(Default)]
pub(crate) struct ResponseData {
    pub toggle_task: Option<usize>,
    pub link: Option<String>,
}

fn paragraph(
    ui: &mut egui::Ui,
    text: &str,
    kind: Block,
    style: Style,
    result: &mut ResponseData,
) -> Response {
    let mut job = LayoutJob::default();
    let mut links = Vec::new();
    let mut char_pos = 0;
    inline(text, |span| {
        if span.ink == Ink::Marker {
            return;
        }
        let end = char_pos + span.text.chars().count();
        if let Ink::Link(url) = span.ink {
            links.push((char_pos..end, url));
        }
        job.append(span.text, 0.0, style.format(kind, span));
        char_pos = end;
    });
    job.wrap.max_width = ui.available_width().max(1.0);
    if links.is_empty() {
        return ui.add(Label::new(job).wrap());
    }
    let (pos, galley, response) = Label::new(job)
        .wrap()
        .sense(Sense::click())
        .layout_in_ui(ui);
    if let Some(p) = response.hover_pos() {
        // A cursor snaps to the nearest caret, including blank space past a
        // row. Links should only respond over one of their actual glyphs.
        let local = (p - pos).to_pos2();
        if let Some(index) = glyph_at(&galley, local) {
            if let Some((_, url)) = links.iter().find(|(r, _)| r.contains(&index)) {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                if response.clicked() {
                    result.link = Some((*url).to_owned());
                }
                response.clone().on_hover_text(*url);
            }
        }
    }
    ui.painter().galley(pos, galley, style.text);
    response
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

fn table_cells(line: &str) -> impl Iterator<Item = &str> {
    let line = line.trim().trim_start_matches('|');
    let inner = line.trim_end_matches('|');
    // Keep the first trailing pipe if it is escaped; any after it are borders.
    let escaped_last_cell = inner.len() < line.len()
        && !inner.bytes().rev().take_while(|&b| b == b'\\').count().is_multiple_of(2);
    let row = &line[..inner.len() + usize::from(escaped_last_cell)];
    let mut escaped = false;
    row.split(move |ch| {
        let delimiter = ch == '|' && !escaped;
        escaped = ch == '\\' && !escaped;
        delimiter
    })
}

fn separator_row(line: &str) -> bool {
    table_cells(line).all(|c| {
        let s = c.trim().trim_matches(':');
        s.len() >= 3 && s.bytes().all(|c| c == b'-')
    })
}

pub(crate) fn render(
    ui: &mut egui::Ui,
    text: &str,
    style: Style,
    jump: Option<usize>,
) -> ResponseData {
    let mut result = ResponseData::default();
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
                    let mut code = String::new();
                    for (_, next) in input.by_ref() {
                        offset += next.chars().count();
                        fenced_line(next, &mut fence);
                        if fence.is_none() {
                            break;
                        }
                        code.push_str(next);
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
                                        result.toggle_task = Some(index);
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
                                        &mut result,
                                    );
                                } else {
                                    paragraph(ui, body, b.kind, style, &mut result);
                                }
                            });
                        });
                    }
                    Block::Table => {
                        // Only treat a pipe block as a table when it has a Markdown divider row.
                        if !input.peek().is_some_and(|(_, s)| {
                            s.trim_start().starts_with('|') && separator_row(s)
                        }) {
                            paragraph(ui, line, Block::Plain, style, &mut result);
                            return;
                        }
                        let cols = table_cells(line).count();
                        let space = ui.available_width() / cols.max(1) as f32;
                        egui::Grid::new(("md-table", index))
                            .striped(true)
                            .min_col_width(0.0)
                            .max_col_width(space.max(24.0))
                            .show(ui, |ui| {
                                for cell in table_cells(line) {
                                    ui.strong(cell.trim());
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
                                            cell.trim(),
                                            Block::Plain,
                                            style,
                                            &mut result,
                                        );
                                    }
                                    ui.end_row();
                                }
                            });
                    }
                    Block::Plain if line.trim().is_empty() => {
                        ui.add_space(style.size * 0.4);
                    }
                    Block::Plain => {
                        paragraph(ui, line, Block::Plain, style, &mut result);
                    }
                }
            })
            .response;
        if jump.is_some_and(|at| at >= start && (at < offset || input.peek().is_none())) {
            area.scroll_to_me(Some(Align::Center));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::table_cells;

    #[test]
    fn table_cells_respect_escaped_pipes_and_borders() {
        assert_eq!(
            table_cells(r"| Head \| text | Even \\| End \||").map(str::trim).collect::<Vec<_>>(),
            [r"Head \| text", r"Even \\", r"End \|"]
        );
    }
}
