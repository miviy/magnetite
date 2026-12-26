//! A note's Markdown as HTML, for printing. It reads the text with the same
//! rules as the reading view (blocks, inline styles, tables, code fences), so
//! the printed page shows what the reading view shows. Every character of the
//! note is escaped: nothing in a note becomes markup or script.

use std::borrow::Cow;
use std::collections::VecDeque;

use super::reading::{column_aligns, decode_pipes, separator_row, table_cells, unescape};
use super::{classify, fenced_line, inline, only_images, lists::Nesting, Block, Fences, Ink, List, Span, Structure};
use crate::notes::math::dollars;
use eframe::egui;

use crate::notes::{
    bullets::{Bullet, ListLook},
    syntax::{self, Language, Tok},
};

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

/// `code` with the parts of it that have a colour in `language` marked: the
/// class of a [`Tok`] is the first letter of its name, "k" for a keyword.
pub(crate) fn code(out: &mut String, code: &str, language: Option<&Language>) {
    let mut at = 0;
    for (range, tok) in language.map(|l| syntax::spans(l, code)).unwrap_or_default() {
        let class = match tok {
            Tok::Comment => 'c',
            Tok::String => 's',
            Tok::Number => 'n',
            Tok::Keyword => 'k',
            Tok::Type => 't',
            Tok::Function => 'f',
            Tok::Added => 'a',
            Tok::Removed => 'r',
        };
        escape_into(out, &code[at..range.start]);
        out.push_str("<span class=\"");
        out.push(class);
        out.push_str("\">");
        escape_into(out, &code[range.clone()]);
        out.push_str("</span>");
        at = range.end;
    }
    escape_into(out, &code[at..]);
}

/// How far a list item's text sits right of where its mark starts, in ems,
/// at the least: wrapped lines line up under the text, and a nested item's
/// mark under its parent's text. Items numbered 10 and up get more room
/// (see [`list_hangs`]). The macOS printer takes a paragraph indented at least
/// this far for a list item.
pub(crate) const ITEM_HANG_EM: f32 = 1.6;
/// Nesting deeper than this is shown at this depth.
const MAX_DEPTH: usize = 6;

/// Something of a note that is a picture on paper.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Wanted<'a> {
    /// An image embed: its alt text and destination (slices of the Markdown
    /// passed to [`body`]).
    Image(&'a str, &'a str),
    /// An equation, and the level of the heading it is in (0: none).
    Equation { tex: &'a str, display: bool, heading: u8 },
}

/// Gives the `<img>` tag to show, or `None` to show an image's alt text or an
/// equation's source instead.
pub(crate) type Pictures<'a> = dyn FnMut(Wanted<'_>) -> Option<String> + 'a;

/// How the `<img>` of a picture with text beside it starts.
pub(crate) const AT_SIDE: &str = "<img class=\"";

/// The HTML of `text` (the inside of `<body>`). `colour`: whether the code
/// in it is in colour. `columns`: whether table columns
/// are where the note puts them.
pub(crate) fn body(text: &str, lists: ListLook, colour: bool, columns: bool, pictures: &mut Pictures<'_>) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut lines = text.split_inclusive('\n').peekable();
    let mut fence = Fences::of(text);
    // Consecutive plain lines form one paragraph, a line each.
    let mut paragraph = false;
    let mut nesting = Nesting::default();
    // Where the text of each item that a deeper one nests in starts, in ems
    // from the page edge.
    let mut edges: Vec<f32> = Vec::new();
    // The hangs of the current list's items still to come, in order.
    let mut hangs: VecDeque<f32> = VecDeque::new();
    while let Some(line) = lines.next() {
        let line = line.trim_end_matches(['\r', '\n']);
        let code = fenced_line(line, &mut fence);
        let b = classify(line);
        let list_item = !code && matches!(b.kind, Block::Item(list, _) if list != List::Quote);
        if !list_item && !line.trim().is_empty() {
            hangs.clear();
        }
        let level = match code {
            true => {
                nesting.other(line);
                0
            }
            false => nesting.line(line).unwrap_or(0),
        };
        // Such a row not at the sides goes in the paragraph as it is: each
        // picture is read once.
        let mut drawn = None;
        if !code && only_images(line) {
            let mut row = String::new();
            inline_html(&mut row, line, false, 0, pictures);
            if row.split_inclusive('>').all(|tag| tag.trim_start().starts_with(AT_SIDE)) {
                // Pictures at the sides are no line of the text beside them.
                out.push_str(&row);
                continue;
            }
            drawn = Some(row);
        }
        let plain_text = !code
            && matches!(b.kind, Block::Plain | Block::Table)
            && !line.trim().is_empty()
            && !starts_table(line, lines.peek().copied());
        let alone = dollars::alone(line).filter(|_| !code && b.kind == Block::Plain);
        let plain_text = plain_text && alone.is_none();
        if paragraph && plain_text {
            out.push_str("<br>\n");
        } else if paragraph {
            out.push_str("</p>\n");
            paragraph = false;
        }
        if let Some(tex) = alone {
            displayed(&mut out, tex.trim(), pictures);
            continue;
        }
        if code {
            let equation = fence.equation(line);
            // The fence line itself isn't shown; a fence inside a quote ends with it.
            let depth = super::fence_depth(fence);
            let column = fence.column();
            let mut block = String::new();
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
                let body = super::code_line(next.trim_end_matches(['\r', '\n']), depth, column);
                if !first {
                    block.push('\n');
                }
                first = false;
                block.push_str(body);
            }
            if equation {
                displayed(&mut out, &block, pictures);
                continue;
            }
            out.push_str("<pre class=\"code\"><code>");
            let language = syntax::of_block(super::fence_info(line)).filter(|_| colour);
            self::code(&mut out, &block, language);
            out.push_str("</code></pre>\n");
            continue;
        }
        let body = &line[b.indent + b.prefix..];
        match b.kind {
            Block::Rule => out.push_str("<hr>\n"),
            Block::Heading(n) => heading(&mut out, n, super::heading_title(body).unwrap_or(""), pictures),
            Block::Item(List::Quote, _) => {
                // A quote's bar is the left border of a one-cell table: AppKit
                // draws no border on a blockquote. Its lines share one bar.
                out.push_str("<table class=\"quote\"><tr><td>");
                item_text(&mut out, line, body, pictures);
                while let Some(next) = lines.next_if(|s| {
                    let s = s.trim_end_matches(['\r', '\n']);
                    classify(s).kind.list() == Some(List::Quote) && !super::is_fence_line(s)
                }) {
                    let next = next.trim_end_matches(['\r', '\n']);
                    let nb = classify(next);
                    nesting.line(next);
                    out.push_str("<br>\n");
                    item_text(&mut out, next, &next[nb.indent + nb.prefix..], pictures);
                }
                out.push_str("</td></tr></table>\n");
            }
            Block::Item(list, checked) => {
                let done = lists.cross_out && list == List::Task && checked;
                let mark = item_mark(line, &b, lists.bullets.at(level));
                edges.truncate(nesting.depth() - 1);
                if hangs.is_empty() {
                    hangs = list_hangs(line, lines.clone(), fence);
                }
                let hang = hangs.pop_front().unwrap_or(ITEM_HANG_EM);
                // The mark starts where the parent's text does.
                let start = match edges.len().min(MAX_DEPTH) {
                    // The first item of a list may be indented itself.
                    0 => level.min(MAX_DEPTH) as f32 * ITEM_HANG_EM,
                    d => edges[d - 1],
                };
                edges.push(start + hang);
                out.push_str(&format!(
                    "<p class=\"{}\" style=\"margin-left:{:.2}em;text-indent:-{hang:.2}em\"><span class=\"mark\" style=\"min-width:{hang:.2}em\">",
                    if done { "item done" } else { "item" },
                    start + hang,
                ));
                escape_into(&mut out, mark);
                // The space is part of the mark: a browser sizes the mark to
                // the hang, and the macOS printer turns it into a tab.
                out.push_str("\u{a0}</span>");
                // Only the text is struck through: AppKit would run the line
                // from the space after the box to the end of the line.
                out.push_str(if done { "<s>" } else { "" });
                item_text(&mut out, line, body, pictures);
                out.push_str(if done { "</s></p>\n" } else { "</p>\n" });
            }
            Block::Table if starts_table(line, lines.peek().copied()) => {
                let cols = table_cells(line).count();
                out.push_str("<table>\n<tr>");
                let aligns = lines.peek().filter(|_| columns).map(|divider| column_aligns(divider)).unwrap_or_default();
                let open = |tag: &str, col: usize| match aligns.get(col) {
                    Some(egui::Align::Center) => format!("<{tag} style=\"text-align:center\">"),
                    Some(egui::Align::Max) => format!("<{tag} style=\"text-align:right\">"),
                    _ => format!("<{tag}>"),
                };
                for (col, cell) in table_cells(line).enumerate() {
                    out.push_str(&open("th", col));
                    inline_html(&mut out, cell.trim(), true, 0, pictures);
                    out.push_str("</th>");
                }
                out.push_str("</tr>\n");
                lines.next(); // the divider row
                while let Some(row) = lines.next_if(|s| s.trim_start().starts_with('|')) {
                    let row = row.trim_end_matches(['\r', '\n']);
                    out.push_str("<tr>");
                    let mut shown = 0;
                    for cell in table_cells(row).take(cols) {
                        out.push_str(&open("td", shown));
                        inline_html(&mut out, cell.trim(), true, 0, pictures);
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
                match drawn {
                    Some(row) => out.push_str(&row),
                    None => inline_html(&mut out, line, false, 0, pictures),
                }
            }
        }
    }
    if paragraph {
        out.push_str("</p>\n");
    }
    out
}

/// Where the mark of each list item on `page` starts, in em, in order. For
/// AppKit, which drops the `text-indent` that [`body`] gives them.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn mark_edges(page: &str) -> impl Iterator<Item = f32> + '_ {
    page.split("<p class=\"item").skip(1).map(|item| {
        let em = |name: &str| item.split_once(name)?.1.split_once("em")?.0.parse::<f32>().ok();
        (em("margin-left:").unwrap_or(0.0) + em("text-indent:").unwrap_or(0.0)).max(0.0)
    })
}

/// How large a picture of a page is, in CSS pixels.
#[cfg(any(test, target_os = "macos"))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct PictureSize {
    pub width: f32,
    pub height: f32,
    /// How much of its room at each end the text beside it takes back.
    pub closer: f32,
}

/// The size of each picture of `page`, in order. For AppKit, which ignores
/// the one the page gives it.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn picture_sizes(page: &str) -> impl Iterator<Item = PictureSize> + '_ {
    page.split("<img ").skip(1).map(|img| {
        let tag = img.split('>').next().unwrap_or("");
        let after = |text: &str, name: &str, end: &str| text.split_once(name).and_then(|(_, rest)| rest.split_once(end)?.0.parse().ok()).unwrap_or(0.0);
        // The text that stands for it may say anything, but has no quotes.
        let style = tag.split_once(" style=\"").map_or("", |(_, style)| style);
        PictureSize { width: after(tag, " width=\"", "\""), height: after(tag, " height=\"", "\""), closer: after(style, "margin:0 -", "px") }
    })
}

/// The mark a list item shows: its number, a box or `bullet`.
fn item_mark<'a>(line: &'a str, b: &Structure, bullet: Bullet) -> &'a str {
    match b.kind {
        Block::Item(List::Number, _) => line[b.indent..b.indent + b.prefix].trim_end(),
        Block::Item(List::Task, true) => "\u{2611}",
        Block::Item(List::Task, false) => "\u{2610}",
        _ => bullet.glyph(),
    }
}

/// The hang that an item's mark needs: room for the mark and a space after it.
/// Digits are counted at 0.7 em, wider than common fonts draw them, so a
/// number never runs into its text.
fn hang_for(b: &Structure, line: &str) -> f32 {
    let Block::Item(List::Number, _) = b.kind else { return ITEM_HANG_EM };
    let mark = line[b.indent..b.indent + b.prefix].trim_end();
    let width: f32 = mark.chars().map(|c| if c.is_ascii_digit() { 0.7 } else { 0.35 }).sum();
    (width + 0.3).max(ITEM_HANG_EM)
}

/// The hang of each item of the list that starts with the item `first`, in
/// order. Sibling items (nested in the same item) share the most that any of
/// them needs, so their text lines up whatever their numbers. `rest` is the
/// note after `first` and `fence` the code fence state there. The list goes
/// on over blank lines and ends at any other line that isn't an item, as in
/// [`body`]. One pass: each item joins its group as the list is read.
fn list_hangs<'a>(first: &'a str, rest: impl Iterator<Item = &'a str>, mut fence: Fences) -> VecDeque<f32> {
    let mut nesting = Nesting::default();
    // The groups of the open items.
    let mut open: Vec<usize> = Vec::new();
    // Each group's hang, and each item's group.
    let mut groups: Vec<f32> = Vec::new();
    let mut items: Vec<usize> = Vec::new();
    for (i, line) in std::iter::once(first).chain(rest).enumerate() {
        let line = line.trim_end_matches(['\r', '\n']);
        if i > 0 && fenced_line(line, &mut fence) {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let b = classify(line);
        if !matches!(b.kind, Block::Item(list, _) if list != List::Quote) {
            break;
        }
        nesting.line(line);
        // An item closed here at this one's depth is its sibling.
        let depth = nesting.depth() - 1;
        let group = match open.get(depth) {
            Some(&group) => group,
            None => {
                groups.push(ITEM_HANG_EM);
                groups.len() - 1
            }
        };
        groups[group] = groups[group].max(hang_for(&b, line));
        open.truncate(depth);
        open.push(group);
        items.push(group);
    }
    items.into_iter().map(|group| groups[group]).collect()
}

/// The text of a list item or quote line; a heading inside one keeps its size.
fn item_text(out: &mut String, line: &str, body: &str, pictures: &mut Pictures<'_>) {
    let para = super::paragraph_style(line);
    match para.kind {
        Block::Heading(n) => {
            let title = super::heading_title(&line[para.indent + para.prefix..]).unwrap_or("");
            out.push_str(&format!("<span class=\"h{n}\">"));
            inline_html(out, title, false, n, pictures);
            out.push_str("</span>");
        }
        _ => inline_html(out, body, false, 0, pictures),
    }
}

/// A pipe line is a table only when a divider row with as many cells follows.
fn starts_table(line: &str, next: Option<&str>) -> bool {
    line.trim_start().starts_with('|')
        && next.is_some_and(|s| s.contains('|') && separator_row(s) && table_cells(s).count() == table_cells(line).count())
}

fn heading(out: &mut String, level: u8, title: &str, pictures: &mut Pictures<'_>) {
    let n = level.clamp(1, 6);
    out.push_str(&format!("<h{n}>"));
    inline_html(out, title, false, n, pictures);
    out.push_str(&format!("</h{n}>\n"));
}

/// One line of inline Markdown, or a table cell's (`table`): emphasis, code,
/// links and images.
fn inline_html(out: &mut String, text: &str, table: bool, heading: u8, pictures: &mut Pictures<'_>) {
    inline(text, |span| span_html(out, span, table, heading, pictures));
}

/// An equation on lines of its own, in the middle of the page.
fn displayed(out: &mut String, tex: &str, pictures: &mut Pictures<'_>) {
    out.push_str("<p class=\"equation\">");
    match pictures(Wanted::Equation { tex, display: true, heading: 0 }) {
        Some(img) => out.push_str(&img),
        None => {
            out.push_str("<code>");
            escape_into(out, tex);
            out.push_str("</code>");
        }
    }
    out.push_str("</p>\n");
}

fn span_html(out: &mut String, span: Span<'_>, table: bool, heading: u8, pictures: &mut Pictures<'_>) {
    let face = span.face;
    match span.ink {
        Ink::Marker => return,
        Ink::Image(dest) => {
            match pictures(Wanted::Image(span.text, dest)) {
                Some(img) => out.push_str(&img),
                None => {
                    // The alt text, as the reading view shows a picture it can't draw.
                    let (alt, _) = crate::notes::images::links::read_alt(span.text, table);
                    let alt = unescape(alt.trim());
                    out.push_str("<span class=\"image\">[");
                    escape_into(out, if alt.is_empty() { "image" } else { &alt });
                    out.push_str("]</span>");
                }
            }
            return;
        }
        Ink::Math(display) => {
            let tex = if table { decode_pipes(span.text) } else { Cow::Borrowed(span.text) };
            if face.highlight {
                out.push_str("<mark>");
            }
            match pictures(Wanted::Equation { tex: &tex, display, heading }) {
                Some(img) => out.push_str(&img),
                None => {
                    out.push_str("<code>");
                    escape_into(out, &tex);
                    out.push_str("</code>");
                }
            }
            if face.highlight {
                out.push_str("</mark>");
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
    // As the reading view shows it: a link label's backslash escapes ("\\[")
    // as the characters they stand for, and `\|` in a table cell as a pipe.
    let shown = match span.ink {
        Ink::Link(_) => unescape(span.text),
        _ if table => decode_pipes(span.text),
        _ => Cow::Borrowed(span.text),
    };
    escape_into(out, &shown);
    for end in close.iter().rev() {
        out.push_str(end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::bullets::Bullets;

    fn html(text: &str) -> String {
        body(text, ListLook::default(), true, true, &mut |_| None)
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
    fn a_pages_marks_start_where_their_parents_text_does() {
        let out = html("- a\n  - [x] b\n\n  more\n\n  - c\n\ntext <p class=\"item\n  - d\n\n10. e\n    - f\n");
        let edges: Vec<String> = mark_edges(&out).map(|e| format!("{e:.2}")).collect();
        assert_eq!(edges, ["0.00", "1.60", "1.60", "1.60", "0.00", "2.05"], "{out}");
    }

    #[test]
    fn lists_checklists_and_quotes_keep_their_markers() {
        let out = html("- one\n  - nested\n3. third\n- [ ] todo\n- [x] done\n> quoted\n> ## on\n> two lines\n\n> apart\n");
        assert!(out.contains("style=\"margin-left:1.60em;text-indent:-1.60em\"><span class=\"mark\" style=\"min-width:1.60em\">\u{2022}\u{a0}</span>one</p>"), "{out}");
        assert!(out.contains("margin-left:3.20em;text-indent:-1.60em\"><span class=\"mark\" style=\"min-width:1.60em\">\u{25e6}\u{a0}</span>nested"), "{out}");
        assert!(out.contains("margin-left:1.60em;text-indent:-1.60em\"><span class=\"mark\" style=\"min-width:1.60em\">3.\u{a0}</span>third"), "{out}");
        assert!(out.contains("\u{2610}\u{a0}</span>todo</p>"));
        // A ticked item: only its text is struck, not the space after the box.
        assert!(out.contains("<p class=\"item done\""));
        assert!(out.contains("\u{2611}\u{a0}</span><s>done</s></p>"), "{out}");
        // Quote lines in a row share one bar; a blank line starts another quote.
        assert!(out.contains("<table class=\"quote\"><tr><td>quoted<br>\n<span class=\"h2\">on</span><br>\ntwo lines</td></tr></table>"), "{out}");
        assert!(out.contains("<table class=\"quote\"><tr><td>apart</td></tr></table>"), "{out}");
    }

    #[test]
    fn lists_print_with_the_chosen_look() {
        let text = "- one\n  - two\n    - three\n      - four\n- [x] done\n";
        let lists = ListLook { bullets: Bullets([Bullet::Star, Bullet::Dash, Bullet::Arrow]), cross_out: false, ..Default::default() };
        let out = body(text, lists, true, true, &mut |_| None);
        for item in ["\u{2605}\u{a0}</span>one", "\u{2013}\u{a0}</span>two", "\u{2192}\u{a0}</span>three", "\u{2605}\u{a0}</span>four"] {
            assert!(out.contains(item), "{item} in {out}");
        }
        assert!(out.contains("<p class=\"item\" style=\"margin-left:1.60em;text-indent:-1.60em\"><span class=\"mark\" style=\"min-width:1.60em\">\u{2611}\u{a0}</span>done</p>"), "{out}");
    }

    #[test]
    fn items_nest_one_step_per_level_however_far_they_are_indented() {
        let depths = |text: &str| -> Vec<String> {
            html(text).match_indices("margin-left:").map(|(i, _)| html(text)[i + 12..i + 16].to_owned()).collect()
        };
        // Two, three or four spaces: each deeper item is one level in.
        assert_eq!(depths("- a\n  - b\n     - c\n  - d\n- e\n"), ["1.60", "3.20", "4.80", "3.20", "1.60"]);
        assert_eq!(depths("1. a\n    1. b\n"), ["1.60", "3.20"]);
        // A blank line keeps the nesting; a paragraph between lists ends it,
        // and an indented first item is shown indented.
        assert_eq!(depths("- a\n\n  - b\nText\n- c\n"), ["1.60", "3.20", "1.60"]);
        assert_eq!(depths("- a\n  - b\nText\n  - c\n"), ["1.60", "3.20", "3.20"]);
        // One space is no level, and a tab is one.
        assert_eq!(depths("- a\n - b\n\t- c\n"), ["1.60", "1.60", "3.20"]);
        // Nesting stops at the deepest level shown.
        let deep: String = (0..10).map(|i| format!("{}- x\n", " ".repeat(i * 2))).collect();
        assert_eq!(depths(&deep).last().map(String::as_str), Some("11.2"));
    }

    #[test]
    fn sibling_items_share_a_hang_wide_enough_for_their_widest_number() {
        let hangs = |text: &str| -> Vec<(String, String)> {
            let out = html(text);
            let num = |at: usize| out[at..].split('e').next().unwrap_or("").to_owned();
            out.match_indices("margin-left:")
                .zip(out.match_indices("text-indent:-"))
                .map(|((m, _), (t, _))| (num(m + 12), num(t + 13)))
                .collect()
        };
        let pair = |m: &str, t: &str| (m.to_owned(), t.to_owned());
        // One to nine: the usual hang.
        assert_eq!(hangs("1. a\n2. b\n"), [pair("1.60", "1.60"), pair("1.60", "1.60")]);
        // Ten or more: every sibling makes room for two digits, item 9 too.
        let ten: String = (1..=10).map(|n| format!("{n}. x\n")).collect();
        let got = hangs(&ten);
        assert_eq!(got.len(), 10);
        assert!(got.iter().all(|h| *h == pair("2.05", "2.05")), "{got:?}");
        // A blank line keeps the group; a nested list has its own hang, and
        // starts under its parent's text.
        assert_eq!(
            hangs("9. a\n\n   - b\n   - c\n10. d\n"),
            [pair("2.05", "2.05"), pair("3.65", "1.60"), pair("3.65", "1.60"), pair("2.05", "2.05")]
        );
        // Nested numbers widen only their own group.
        assert_eq!(
            hangs("- a\n  100. b\n- c\n"),
            [pair("1.60", "1.60"), pair("4.35", "2.75"), pair("1.60", "1.60")]
        );
        // A paragraph ends the list, and the next list starts afresh.
        assert_eq!(hangs("10. a\nText\n1. b\n"), [pair("2.05", "2.05"), pair("1.60", "1.60")]);
        // A code block ends it too.
        assert_eq!(hangs("1. a\n```\n10. code\n```\n"), [pair("1.60", "1.60")]);
        // The mark is at least as wide as the hang, for browsers.
        assert!(html(&ten).contains("<span class=\"mark\" style=\"min-width:2.05em\">10.\u{a0}</span>x"));
    }

    #[test]
    fn escapes_show_as_in_the_reading_view() {
        let link = html("See [a\\[b](https://example.com).\n");
        assert!(link.contains("\">a[b</a>"), "{link}");
        let table = html("| A |\n| --- |\n| `a\\|b` |\n");
        assert!(table.contains("<td><code>a|b</code></td>"), "{table}");
    }

    #[test]
    fn plain_lines_stay_lines_and_blank_lines_split_paragraphs() {
        let out = html("first\nsecond\n\nthird\n");
        assert_eq!(out, "<p>first<br>\nsecond</p>\n<div class=\"gap\">\u{a0}</div>\n<p>third</p>\n");
    }

    #[test]
    fn code_blocks_keep_their_text_exactly() {
        let out = html("before\n```rust\nlet a = 1 < 2;\n  **not bold**\n```\nafter\n");
        let code = "<span class=\"k\">let</span> a = <span class=\"n\">1</span> &lt; <span class=\"n\">2</span>;\n  **not bold**";
        assert!(out.contains(&format!("<pre class=\"code\"><code>{code}</code></pre>")), "{out}");
        // Without colours, or in no language there are colours for.
        let plain = "<pre class=\"code\"><code>let a = 1 &lt; 2;</code></pre>\n";
        let table = "| a | b | c |\n|:-:|--:|---|\n| 1 | 2 | 3 |\n| 4 |";
        let print = |columns| body(table, ListLook::default(), true, columns, &mut |_| None);
        let aligned = print(true);
        assert!(aligned.contains("<th style=\"text-align:center\">a</th><th style=\"text-align:right\">b</th><th>c</th>"), "{aligned}");
        assert_eq!(aligned.matches("<td style=\"text-align:right\">").count(), 1, "{aligned}");
        assert!(!print(false).contains("text-align"));
        assert_eq!(body("```rust\nlet a = 1 < 2;\n```\n", ListLook::default(), false, true, &mut |_| None), plain);
        assert_eq!(html("```\nlet a = 1 < 2;\n```\n"), plain);
        assert!(out.starts_with("<p>before</p>\n"));
        assert!(out.ends_with("<p>after</p>\n"));
        // An unclosed fence runs to the end of the note.
        assert!(html("```\nopen").contains("<code>open</code>"));
        // In a list, the item's indentation isn't part of the code.
        assert!(html("- a\n  ```\n  b\n    c\n  ```\n").contains("<code>b\n  c</code>"));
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
        let out = body(note, ListLook::default(), true, true, &mut |wanted| {
            let Wanted::Image(alt, dest) = wanted else { return None };
            asked.push((alt.to_owned(), dest.to_owned()));
            (dest == "cell.png").then(|| "<img src=\"data:image/png;base64,AA\">".to_owned())
        });
        assert_eq!(asked, [("Cell|300".to_owned(), "cell.png".to_owned()), (String::new(), "gone.png".to_owned())]);
        assert!(out.contains("Look: <img src=\"data:image/png;base64,AA\"> and <span class=\"image\">[image]</span>"), "{out}");
    }

    #[test]
    fn equations_come_from_the_printer_or_show_their_source() {
        let note = "# On $x$\nSo $a<b$ costs $5 or $6.\n$$\ny^2\n$$\n$$z$$\n";
        let mut asked = Vec::new();
        let out = body(note, ListLook::default(), true, true, &mut |wanted| {
            let Wanted::Equation { tex, display, heading } = wanted else { return None };
            asked.push((tex.to_owned(), display, heading));
            (tex == "z").then(|| "<img src=\"z\" width=\"9.5\" height=\"7\" style=\"margin:0 -2.50px\">".to_owned())
        });
        let expected = [("x", false, 1), ("a<b", false, 0), ("y^2", true, 0), ("z", true, 0)];
        assert_eq!(asked, expected.map(|(t, d, h)| (t.to_owned(), d, h)));
        assert!(out.contains("<p>So <code>a&lt;b</code> costs $5 or $6.</p>"), "{out}");
        assert!(out.contains("<p class=\"equation\"><code>y^2</code></p>"), "{out}");
        assert_eq!(picture_sizes(&format!("<img src=\"a\" alt=\"margin:0 -9px\">{out}")).collect::<Vec<_>>(), [PictureSize::default(), PictureSize { width: 9.5, height: 7.0, closer: 2.5 }]);
    }

    #[test]
    fn a_highlighted_equation_stays_highlighted() {
        let out = html("So ==$x^2$== is.\n");
        assert!(out.contains("<mark><code>x^2</code></mark>"), "{out}");
    }

    #[test]
    fn wiki_links_read_as_underlined_text() {
        assert!(html("See [[Other note|the other one]].\n").contains("See <u>the other one</u>."));
    }
}
