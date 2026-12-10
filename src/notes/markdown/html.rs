//! A note's Markdown as HTML, for printing. It reads the text with the same
//! rules as the reading view (blocks, inline styles, tables, code fences), so
//! the printed page shows what the reading view shows. Every character of the
//! note is escaped: nothing in a note becomes markup or script.

use super::reading::{separator_row, table_cells, unescape};
use super::{classify, fenced_line, inline, Block, Ink, List, Span};

/// Text with `&`, `<`, `>` and quotes escaped for HTML text and attributes.
pub(crate) fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 8);
    escape_into(&mut out, s);
    out
}

fn escape_into(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            // A stray control character would make the page invalid.
            c if c.is_control() && !matches!(c, '\n' | '\t') => {}
            c => out.push(c),
        }
    }
}

/// Finds the picture of an image embed: given the alt text and destination
/// (slices of the Markdown passed to [`body`]), the `<img>` tag to show, or
/// `None` to show the alt text instead.
pub(crate) type Pictures<'a> = dyn FnMut(&str, &str) -> Option<String> + 'a;

/// The HTML of `text` (the inside of `<body>`).
pub(crate) fn body(text: &str, pictures: &mut Pictures<'_>) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut lines = text.split_inclusive('\n').peekable();
    let mut fence = None;
    // Consecutive plain lines form one paragraph, a line each.
    let mut paragraph = false;
    while let Some(line) = lines.next() {
        let line = line.trim_end_matches(['\r', '\n']);
        let code = fenced_line(line, &mut fence);
        let b = classify(line);
        let plain_text = !code
            && matches!(b.kind, Block::Plain | Block::Table)
            && !line.trim().is_empty()
            && !starts_table(line, lines.peek().copied());
        if paragraph && plain_text {
            out.push_str("<br>\n");
        } else if paragraph {
            out.push_str("</p>\n");
            paragraph = false;
        }
        if code {
            // The fence line itself isn't shown; a fence inside a quote ends with it.
            let depth = super::fence_depth(fence);
            out.push_str("<pre class=\"code\"><code>");
            let mut first = true;
            while let Some(next) = lines.peek().copied() {
                if depth > 0 && super::quote_prefix(next).0 < depth {
                    break;
                }
                let mut after = fence;
                fenced_line(next, &mut after);
                lines.next();
                fence = after;
                if fence.is_none() {
                    break;
                }
                let mut body = next.trim_end_matches(['\r', '\n']);
                for _ in 0..depth {
                    body = super::quote_prefix_once(body);
                }
                if !first {
                    out.push('\n');
                }
                first = false;
                escape_into(&mut out, body);
            }
            out.push_str("</code></pre>\n");
            continue;
        }
        let body = &line[b.indent + b.prefix..];
        match b.kind {
            Block::Rule => out.push_str("<hr>\n"),
            Block::Heading(n) => heading(&mut out, n, super::heading_title(body).unwrap_or(""), pictures),
            Block::Item(list, checked) => {
                let (class, mark) = match list {
                    List::Bullet => ("item", "\u{2022}".to_owned()),
                    List::Number => ("item", line[b.indent..b.indent + b.prefix].trim_end().to_owned()),
                    List::Task if checked => ("item done", "\u{2611}".to_owned()),
                    List::Task => ("item", "\u{2610}".to_owned()),
                    List::Quote => ("quote", String::new()),
                };
                // Nested items are indented as far as the reading view indents them.
                let indent = (b.indent as f32 * 0.45).min(12.0);
                let para = super::paragraph_style(line);
                if list == List::Quote {
                    out.push_str(&format!("<blockquote style=\"margin-left:{indent:.2}em\">"));
                } else {
                    out.push_str(&format!("<p class=\"{class}\" style=\"margin-left:{:.2}em\"><span class=\"mark\">", indent + 1.6));
                    escape_into(&mut out, &mark);
                    out.push_str("</span>\u{a0}");
                }
                match para.kind {
                    // A heading inside an item keeps its size.
                    Block::Heading(n) => {
                        let title = super::heading_title(&line[para.indent + para.prefix..]).unwrap_or("");
                        out.push_str(&format!("<span class=\"h{n}\">"));
                        inline_html(&mut out, title, pictures);
                        out.push_str("</span>");
                    }
                    _ => inline_html(&mut out, body, pictures),
                }
                out.push_str(if list == List::Quote { "</blockquote>\n" } else { "</p>\n" });
            }
            Block::Table if starts_table(line, lines.peek().copied()) => {
                let cols = table_cells(line).count();
                out.push_str("<table>\n<tr>");
                for cell in table_cells(line) {
                    out.push_str("<th>");
                    inline_html(&mut out, cell.trim(), pictures);
                    out.push_str("</th>");
                }
                out.push_str("</tr>\n");
                lines.next(); // the divider row
                while let Some(row) = lines.next_if(|s| s.trim_start().starts_with('|')) {
                    let row = row.trim_end_matches(['\r', '\n']);
                    out.push_str("<tr>");
                    let mut shown = 0;
                    for cell in table_cells(row).take(cols) {
                        out.push_str("<td>");
                        inline_html(&mut out, cell.trim(), pictures);
                        out.push_str("</td>");
                        shown += 1;
                    }
                    for _ in shown..cols {
                        out.push_str("<td></td>");
                    }
                    out.push_str("</tr>\n");
                }
                out.push_str("</table>\n");
            }
            // A blank line is a small gap, as in the reading view.
            Block::Plain | Block::Table if line.trim().is_empty() => out.push_str("<div class=\"gap\">\u{a0}</div>\n"),
            Block::Plain | Block::Table => {
                if !paragraph {
                    out.push_str("<p>");
                    paragraph = true;
                }
                inline_html(&mut out, line, pictures);
            }
        }
    }
    if paragraph {
        out.push_str("</p>\n");
    }
    out
}

/// A pipe line is a table only when a divider row with as many cells follows.
fn starts_table(line: &str, next: Option<&str>) -> bool {
    line.trim_start().starts_with('|')
        && next.is_some_and(|s| s.contains('|') && separator_row(s) && table_cells(s).count() == table_cells(line).count())
}

fn heading(out: &mut String, level: u8, title: &str, pictures: &mut Pictures<'_>) {
    let n = level.clamp(1, 6);
    out.push_str(&format!("<h{n}>"));
    inline_html(out, title, pictures);
    out.push_str(&format!("</h{n}>\n"));
}

/// One line of inline Markdown: emphasis, code, links and images.
fn inline_html(out: &mut String, text: &str, pictures: &mut Pictures<'_>) {
    inline(text, |span| span_html(out, span, pictures));
}

fn span_html(out: &mut String, span: Span<'_>, pictures: &mut Pictures<'_>) {
    let face = span.face;
    match span.ink {
        Ink::Marker => return,
        Ink::Image(dest) => {
            match pictures(span.text, dest) {
                Some(img) => out.push_str(&img),
                None => {
                    // The alt text, as the reading view shows a picture it can't draw.
                    let (alt, _) = crate::notes::images::links::split_alt(span.text);
                    let alt = unescape(alt.trim());
                    out.push_str("<span class=\"image\">[");
                    escape_into(out, if alt.is_empty() { "image" } else { &alt });
                    out.push_str("]</span>");
                }
            }
            return;
        }
        _ => {}
    }
    let link = match span.ink {
        Ink::Link(dest) if super::commands::is_web_url(dest) => Some(dest),
        _ => None,
    };
    let mut close = Vec::new();
    if let Some(url) = link {
        out.push_str("<a href=\"");
        escape_into(out, url);
        out.push_str("\">");
        close.push("</a>");
    } else if matches!(span.ink, Ink::Link(_)) {
        // A link to another note reads as a link but leads nowhere on paper.
        out.push_str("<u>");
        close.push("</u>");
    }
    for (on, open, end) in [
        (face.bold, "<b>", "</b>"),
        (face.italic, "<i>", "</i>"),
        (face.strike, "<s>", "</s>"),
        (face.highlight, "<mark>", "</mark>"),
        (face.code, "<code>", "</code>"),
    ] {
        if on {
            out.push_str(open);
            close.push(end);
        }
    }
    escape_into(out, span.text);
    for end in close.iter().rev() {
        out.push_str(end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn html(text: &str) -> String {
        body(text, &mut |_, _| None)
    }

    #[test]
    fn headings_emphasis_and_links_become_html() {
        let out = html("# Week 1\nSome **bold**, *italic*, ~~gone~~, ==marked== and `code`.\nSee <https://example.com/a?b=1&c=2>.\n");
        assert!(out.contains("<h1>Week 1</h1>"), "{out}");
        assert!(out.contains("<b>bold</b>"));
        assert!(out.contains("<i>italic</i>"));
        assert!(out.contains("<s>gone</s>"));
        assert!(out.contains("<mark>marked</mark>"));
        assert!(out.contains("<code>code</code>"));
        assert!(out.contains("<a href=\"https://example.com/a?b=1&amp;c=2\">https://example.com/a?b=1&amp;c=2</a>"));
    }

    #[test]
    fn nothing_in_a_note_becomes_markup() {
        let out = html("<script>alert('x')</script>\n[click](javascript:alert(1))\n![a\"b](x.png)\n");
        assert!(!out.contains("<script"), "{out}");
        assert!(out.contains("&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt;"));
        // Only web links get an address; anything else is just underlined text.
        assert!(!out.contains("javascript:"));
        assert!(out.contains("<u>click</u>"));
        assert!(out.contains("[a&quot;b]"));
    }

    #[test]
    fn lists_checklists_and_quotes_keep_their_markers() {
        let out = html("- one\n  - nested\n3. third\n- [ ] todo\n- [x] done\n> quoted\n");
        assert!(out.contains("<span class=\"mark\">\u{2022}</span>\u{a0}one</p>"), "{out}");
        assert!(out.contains("margin-left:2.50em"), "{out}");
        assert!(out.contains("<span class=\"mark\">3.</span>\u{a0}third"));
        assert!(out.contains("\u{2610}</span>\u{a0}todo"));
        assert!(out.contains("<p class=\"item done\""));
        assert!(out.contains("\u{2611}</span>\u{a0}done"));
        assert!(out.contains("<blockquote style=\"margin-left:0.00em\">quoted</blockquote>"));
    }

    #[test]
    fn plain_lines_stay_lines_and_blank_lines_split_paragraphs() {
        let out = html("first\nsecond\n\nthird\n");
        assert_eq!(out, "<p>first<br>\nsecond</p>\n<div class=\"gap\">\u{a0}</div>\n<p>third</p>\n");
    }

    #[test]
    fn code_blocks_keep_their_text_exactly() {
        let out = html("before\n```rust\nlet a = 1 < 2;\n  **not bold**\n```\nafter\n");
        assert!(out.contains("<pre class=\"code\"><code>let a = 1 &lt; 2;\n  **not bold**</code></pre>"), "{out}");
        assert!(out.starts_with("<p>before</p>\n"));
        assert!(out.ends_with("<p>after</p>\n"));
        // An unclosed fence runs to the end of the note.
        assert!(html("```\nopen").contains("<code>open</code>"));
    }

    #[test]
    fn tables_need_a_divider_row() {
        let out = html("| Name | Age |\n| --- | --- |\n| Ann \\| Bo | 3 |\n| Cy |\n");
        assert!(out.contains("<tr><th>Name</th><th>Age</th></tr>"), "{out}");
        assert!(out.contains("<tr><td>Ann | Bo</td><td>3</td></tr>"), "{out}");
        assert!(out.contains("<tr><td>Cy</td><td></td></tr>"), "{out}");
        let not_table = html("| just a pipe line\n");
        assert_eq!(not_table, "<p>| just a pipe line</p>\n");
    }

    #[test]
    fn images_come_from_the_finder_or_show_their_alt_text() {
        let note = "Look: ![Cell|300](cell.png) and ![](gone.png)\n";
        let mut asked = Vec::new();
        let out = body(note, &mut |alt, dest| {
            asked.push((alt.to_owned(), dest.to_owned()));
            (dest == "cell.png").then(|| "<img src=\"data:image/png;base64,AA\">".to_owned())
        });
        assert_eq!(asked, [("Cell|300".to_owned(), "cell.png".to_owned()), (String::new(), "gone.png".to_owned())]);
        assert!(out.contains("Look: <img src=\"data:image/png;base64,AA\"> and <span class=\"image\">[image]</span>"), "{out}");
    }

    #[test]
    fn wiki_links_read_as_underlined_text() {
        assert!(html("See [[Other note|the other one]].\n").contains("See <u>the other one</u>."));
    }
}
