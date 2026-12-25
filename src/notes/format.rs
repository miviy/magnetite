//! Document formats. A notebook holds Markdown notes, plain text files,
//! LaTeX documents and code or data files side by side. A file's extension
//! says which format it is in, and the format decides how it is edited: its
//! markup, toolbar tools, Enter and Tab keys, outline and views.
//!
//! Formats never convert anything. The editor shows a file's text exactly as
//! it is on disk and saves it back the same way, a rename keeps the
//! extension, and changing a document's format renames only its extension.

use std::ops::Range;

use eframe::egui::text::LayoutJob;

use super::markdown::{self, Style};
use super::{latex, lines, math::dollars, syntax};
use crate::customize::{LayoutItem, Tool, ToolSet};

/// A family of formats, with its own toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Markdown,
    Text,
    Latex,
    Code,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Markdown, Kind::Text, Kind::Latex, Kind::Code];
    /// The kinds new notes can be written in.
    pub const NOTES: [Kind; 3] = [Kind::Markdown, Kind::Text, Kind::Latex];

    /// Saved in `settings.json`. Never change one.
    pub fn id(self) -> &'static str {
        match self {
            Kind::Markdown => "markdown",
            Kind::Text => "text",
            Kind::Latex => "latex",
            Kind::Code => "code",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.id() == id)
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Markdown => "Markdown",
            Kind::Text => "Plain text",
            Kind::Latex => "LaTeX",
            Kind::Code => "Code and data",
        }
    }

    /// The format a new note of this kind is written in.
    pub fn note_format(self) -> Format {
        match self {
            Kind::Markdown | Kind::Code => Format::Markdown,
            Kind::Text => Format::Text,
            Kind::Latex => Format::Latex,
        }
    }

    /// A format of this kind, to show its tools with.
    pub fn example(self) -> Format {
        match self {
            Kind::Code => Format::from_ext("js").unwrap_or_default(),
            other => other.note_format(),
        }
    }

    /// Every tool documents of this kind can use, in the order Settings lists them.
    pub fn tools(self) -> &'static [Tool] {
        use Tool::*;
        match self {
            Kind::Markdown => &[
                Style, Bold, Italic, Strikethrough, Code, Highlight, ClearFormatting, Painter, Bullets, Numbers, Checklist, Quote,
                Indent, Outdent, Link, Table, CodeBlock, Divider, Drawing, Math, Date, Time, Case, Sort,
            ],
            Kind::Text => &[Case, Sort, Indent, Outdent, Date, Time],
            Kind::Latex => &[
                Style, Bold, Italic, Code, Bullets, Numbers, Quote, Indent, Outdent, Comment, Link, Table,
                CodeBlock, Math, Date, Time, Case, Sort,
            ],
            Kind::Code => &[Comment, Indent, Outdent, Sort, Case, Date, Time],
        }
    }

    /// The toolbar until the user chooses other tools.
    pub fn default_tools(self) -> &'static [Tool] {
        let tools = self.tools();
        match self {
            // With a tool added or taken out, see `customize::update_toolbar`.
            Kind::Markdown => &tools[..21],
            Kind::Text => tools,
            Kind::Latex => &tools[..15],
            Kind::Code => &tools[..3],
        }
    }
}

/// A language of a code or data file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Lang(u8);

struct Language {
    name: &'static str,
    /// The first one is given to new files.
    exts: &'static [&'static str],
    /// Line comment, or the opening and closing marks of a block comment.
    comment: Option<(&'static str, &'static str)>,
    /// One level of indentation; `None` where indenting means nothing.
    indent: Option<&'static str>,
}

const fn lang(
    name: &'static str,
    exts: &'static [&'static str],
    comment: Option<(&'static str, &'static str)>,
    indent: Option<&'static str>,
) -> Language {
    Language { name, exts, comment, indent }
}

const SLASHES: Option<(&str, &str)> = Some(("//", ""));
const HASH: Option<(&str, &str)> = Some(("#", ""));
const TWO: Option<&str> = Some("  ");
const FOUR: Option<&str> = Some("    ");

/// Alphabetical, as menus list them.
const LANGUAGES: &[Language] = &[
    lang("C", &["c", "h"], SLASHES, FOUR),
    lang("C#", &["cs"], SLASHES, FOUR),
    lang("C++", &["cpp", "cc", "cxx", "hpp", "hh"], SLASHES, FOUR),
    lang("CSS", &["css"], Some(("/*", "*/")), TWO),
    lang("CSV", &["csv"], None, None),
    lang("Go", &["go"], SLASHES, Some("\t")),
    lang("Java", &["java"], SLASHES, FOUR),
    lang("JavaScript", &["js", "mjs", "cjs", "jsx"], SLASHES, TWO),
    lang("JSON", &["json"], None, TWO),
    lang("Kotlin", &["kt", "kts"], SLASHES, FOUR),
    lang("Python", &["py"], HASH, FOUR),
    lang("Ruby", &["rb"], HASH, TWO),
    lang("Rust", &["rs"], SLASHES, FOUR),
    lang("Shell script", &["sh", "bash", "zsh"], HASH, TWO),
    lang("SQL", &["sql"], Some(("--", "")), TWO),
    lang("Swift", &["swift"], SLASHES, FOUR),
    lang("TOML", &["toml"], HASH, TWO),
    lang("TypeScript", &["ts", "tsx"], SLASHES, TWO),
    lang("YAML", &["yaml", "yml"], HASH, TWO),
];

impl Lang {
    pub fn all() -> impl Iterator<Item = Lang> {
        (0..LANGUAGES.len() as u8).map(Lang)
    }

    fn spec(self) -> &'static Language {
        // Only made from indices into LANGUAGES.
        &LANGUAGES[usize::from(self.0).min(LANGUAGES.len() - 1)]
    }
}

/// The format of one document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Format {
    #[default]
    Markdown,
    Text,
    Latex,
    Code(Lang),
}

const MARKDOWN_EXTS: &[&str] = &["md", "markdown"];
const TEXT_EXTS: &[&str] = &["txt", "text"];
const LATEX_EXTS: &[&str] = &["tex"];

/// Paragraph styles by level, and how many of them the style menu offers.
pub(crate) struct Styles {
    pub labels: &'static [&'static str],
    pub menu: usize,
}

impl Format {
    /// Every format, in menu order.
    #[cfg(test)]
    pub fn all() -> impl Iterator<Item = Format> {
        [Format::Markdown, Format::Text, Format::Latex].into_iter().chain(Lang::all().map(Format::Code))
    }

    /// The format of a file, from the extension of its name or path (in any
    /// letter case). `None` for files that are not documents.
    pub fn of(path: &str) -> Option<Format> {
        Self::from_ext(split_ext(path)?.1)
    }

    pub fn from_ext(ext: &str) -> Option<Format> {
        let is = |list: &[&str]| list.iter().any(|e| e.eq_ignore_ascii_case(ext));
        if is(MARKDOWN_EXTS) {
            Some(Format::Markdown)
        } else if is(TEXT_EXTS) {
            Some(Format::Text)
        } else if is(LATEX_EXTS) {
            Some(Format::Latex)
        } else {
            Lang::all().find(|l| is(l.spec().exts)).map(Format::Code)
        }
    }

    pub fn kind(self) -> Kind {
        match self {
            Format::Markdown => Kind::Markdown,
            Format::Text => Kind::Text,
            Format::Latex => Kind::Latex,
            Format::Code(_) => Kind::Code,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Format::Code(lang) => lang.spec().name,
            other => other.kind().label(),
        }
    }

    /// The extension new files of this format get.
    pub fn ext(self) -> &'static str {
        match self {
            Format::Markdown => MARKDOWN_EXTS[0],
            Format::Text => TEXT_EXTS[0],
            Format::Latex => LATEX_EXTS[0],
            Format::Code(lang) => lang.spec().exts[0],
        }
    }

    /// The rules a document of this format is edited by. Plain text follows
    /// the Markdown rules when the user turned that on.
    pub fn editing(self, markdown_in_text: bool) -> Format {
        match self {
            Format::Text if markdown_in_text => Format::Markdown,
            other => other,
        }
    }

    /// Whether `tool` works in this format.
    pub fn allows(self, tool: Tool) -> bool {
        self.kind().tools().contains(&tool)
            && match (self, tool) {
                (_, Tool::Comment) => self.comment().is_some(),
                (Format::Markdown, Tool::Math) => dollars::enabled(),
                (_, Tool::Highlight) => markdown::highlighting(),
                (Format::Code(lang), Tool::Indent | Tool::Outdent) => lang.spec().indent.is_some(),
                _ => true,
            }
    }

    /// The tools this format can use.
    pub fn tool_set(self) -> ToolSet {
        self.kind().tools().iter().filter(|t| self.allows(**t)).fold(ToolSet::default(), |set, t| set.with(*t))
    }

    /// What a tool is called in this format.
    pub fn tool_label(self, tool: Tool) -> &'static str {
        match (self.kind(), tool) {
            (Kind::Latex, Tool::Style) => "Section style",
            (Kind::Latex, Tool::Code) => "Typewriter text",
            (Kind::Latex, Tool::CodeBlock) => "Verbatim block",
            (Kind::Latex, Tool::Quote) => "Quotation",
            (Kind::Latex, Tool::Math) => "Inline math",
            (Kind::Markdown, Tool::Math) => "Equation",
            (Kind::Markdown, _) => tool.label(),
            (_, Tool::Indent) => "Indent lines",
            (_, Tool::Outdent) => "Outdent lines",
            _ => tool.label(),
        }
    }

    pub(crate) fn styles(self) -> Styles {
        match self {
            Format::Markdown => Styles { labels: &["Text", "Title", "Heading", "Subheading", "Heading 4", "Heading 5", "Heading 6"], menu: 7 },
            Format::Latex => Styles { labels: &["Text", "Section", "Subsection", "Subsubsection", "Paragraph", "Chapter", "Part"], menu: 5 },
            _ => Styles { labels: &["Text"], menu: 1 },
        }
    }

    /// The paragraph style of `line`, as an index into [`Self::styles`].
    pub(crate) fn style_of(self, line: &str) -> u8 {
        match self {
            Format::Markdown => match markdown::paragraph_style(line).kind {
                markdown::Block::Heading(n) => n,
                _ => 0,
            },
            Format::Latex => latex::section_level(line),
            _ => 0,
        }
    }

    /// Whether its words are prose to spell check (code and data aren't).
    pub fn spell_checked(self) -> bool {
        !matches!(self, Format::Code(_))
    }

    /// A reading view shows the document set like a page (LaTeX's is drawn
    /// by the Markdown reader from a sketch of the page).
    pub fn reading_view(self) -> bool {
        matches!(self, Format::Markdown | Format::Latex)
    }

    pub fn has_outline(self) -> bool {
        matches!(self, Format::Markdown | Format::Latex)
    }

    /// A new note of this format is named after its first line.
    pub fn names_from_first_line(self) -> bool {
        matches!(self, Format::Markdown | Format::Text)
    }

    pub fn monospace(self) -> bool {
        matches!(self, Format::Code(_))
    }

    /// The line comment, or a block comment's opening and closing marks.
    pub fn comment(self) -> Option<(&'static str, &'static str)> {
        match self {
            Format::Latex => Some(("%", "")),
            Format::Code(lang) => lang.spec().comment,
            Format::Markdown | Format::Text => None,
        }
    }

    /// One level of indentation, for Tab and the indent tools.
    pub fn indent(self) -> &'static str {
        match self {
            Format::Markdown | Format::Latex => "  ",
            Format::Text => "\t",
            Format::Code(lang) => lang.spec().indent.unwrap_or("\t"),
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Format::Markdown => "Write a note\u{2026}",
            Format::Latex => "Write LaTeX\u{2026}",
            _ => "Start typing\u{2026}",
        }
    }

    /// What a code file's colours come from. Some data has none.
    pub(crate) fn language(self) -> Option<&'static syntax::Language> {
        match self {
            Format::Code(lang) => syntax::find(lang.spec().exts[0]),
            _ => None,
        }
    }

    /// The source styled for editing, with find matches marked. In
    /// Markdown, links for which `broken` is true show as leading nowhere.
    pub(crate) fn highlight(
        self,
        text: &str,
        style: Style,
        found: &[Range<usize>],
        active: Option<usize>,
        broken: &dyn Fn(&str) -> bool,
    ) -> LayoutJob {
        match self {
            Format::Markdown => markdown::highlight_with(text, style, found, active, broken),
            Format::Latex => latex::highlight(text, style, found, active),
            Format::Text | Format::Code(_) => match self.language() {
                Some(language) => lines::code(text, language, style, found, active, 0..text.len()),
                None => lines::literal(text, style, self.monospace(), found, active),
            },
        }
    }

    /// Headings: (level, title, char index of the line).
    pub(crate) fn outline(self, text: &str) -> Vec<(u8, String, usize)> {
        match self {
            Format::Markdown => markdown::outline(text),
            Format::Latex => latex::outline(text),
            _ => Vec::new(),
        }
    }
}

/// The name and extension of a path's last component, when it has both.
pub fn split_ext(path: &str) -> Option<(&str, &str)> {
    let file = path.rsplit('/').next().unwrap_or(path);
    let dot = file.rfind('.')?;
    (dot > 0 && dot + 1 < file.len()).then(|| (&file[..dot], &file[dot + 1..]))
}

/// A document's file name without its extension (a folder's name as it is).
pub fn stem(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    match split_ext(file) {
        Some((stem, ext)) if Format::from_ext(ext).is_some() => stem,
        _ => file,
    }
}

/// How a document is named to the user: a Markdown note by its name alone,
/// any other document with its extension (`Shopping.txt`, `fib.py`).
pub fn label(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    match split_ext(file) {
        Some((stem, ext)) if Format::from_ext(ext) == Some(Format::Markdown) => stem,
        _ => file,
    }
}

/// The extension of a document as written in its name (`TXT` stays `TXT`).
pub fn ext_of(path: &str) -> Option<&str> {
    split_ext(path).map(|(_, ext)| ext).filter(|ext| Format::from_ext(ext).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_files_have_the_colours_of_their_language() {
        for f in Format::all() {
            assert_eq!(f.language().is_some(), matches!(f, Format::Code(_)) && f.name() != "CSV", "{}", f.name());
        }
        for (file, id) in [("a.py", "python"), ("a.h", "c"), ("a.JS", "javascript"), ("a.zsh", "bash"), ("a.yml", "yaml")] {
            assert_eq!(Format::of(file).and_then(Format::language).map(|l| l.id), Some(id), "{file}");
        }
    }

    #[test]
    fn extensions_decide_the_format_in_any_letter_case() {
        assert_eq!(Format::of("CS 101/Intro.md"), Some(Format::Markdown));
        assert_eq!(Format::of("Readme.MARKDOWN"), Some(Format::Markdown));
        assert_eq!(Format::of("Shopping.TXT"), Some(Format::Text));
        assert_eq!(Format::of("Essay.tex"), Some(Format::Latex));
        assert_eq!(Format::of("fib.py").map(Format::name), Some("Python"));
        assert_eq!(Format::of("a.b/data.yml").map(Format::name), Some("YAML"));
        for other in ["photo.png", "notes", ".txt", "x.", "folder.txt/notes", "archive.tar.gz"] {
            assert_eq!(Format::of(other), None, "{other}");
        }
        // Every extension belongs to one format, and new files get the first.
        let mut seen = std::collections::HashSet::new();
        for f in Format::all() {
            assert_eq!(Format::from_ext(f.ext()), Some(f));
            let exts = match f {
                Format::Code(l) => l.spec().exts,
                Format::Markdown => MARKDOWN_EXTS,
                Format::Text => TEXT_EXTS,
                Format::Latex => LATEX_EXTS,
            };
            for e in exts {
                assert!(seen.insert(*e), "{e} is claimed twice");
                assert_eq!(*e, e.to_ascii_lowercase());
            }
        }
    }

    #[test]
    fn names_keep_the_extension_of_documents_other_than_markdown() {
        assert_eq!(stem("CS 101/Intro.md"), "Intro");
        assert_eq!(stem("List.txt"), "List");
        assert_eq!(stem("photo.png"), "photo.png");
        assert_eq!(stem("CS 101"), "CS 101");
        assert_eq!(label("CS 101/Intro.md"), "Intro");
        assert_eq!(label("Shopping.txt"), "Shopping.txt");
        assert_eq!(label("v1.2 notes.md"), "v1.2 notes");
        assert_eq!(ext_of("A/B.Txt"), Some("Txt"));
        assert_eq!(ext_of("A/B.png"), None);
    }

    #[test]
    fn each_format_offers_only_the_tools_that_mean_something_in_it() {
        let text = Format::Text;
        assert!(!text.allows(Tool::Bold) && !text.allows(Tool::Link) && !text.allows(Tool::Style));
        assert!(text.allows(Tool::Date) && text.allows(Tool::Sort));
        assert_eq!(text.editing(true), Format::Markdown);
        assert_eq!(text.editing(false), Format::Text);
        let json = Format::of("a.json").unwrap();
        assert!(!json.allows(Tool::Comment) && json.allows(Tool::Indent));
        let csv = Format::of("a.csv").unwrap();
        assert!(!csv.allows(Tool::Indent) && csv.allows(Tool::Sort));
        assert!(Format::of("a.py").unwrap().allows(Tool::Comment));
        assert!(Format::Latex.allows(Tool::Math) && Format::Markdown.allows(Tool::Math) && !text.allows(Tool::Math));
        for kind in Kind::ALL {
            for tool in kind.default_tools() {
                assert!(kind.tools().contains(tool));
            }
            assert_eq!(Kind::from_id(kind.id()), Some(kind));
        }
        assert_eq!(Format::Latex.tool_label(Tool::Style), "Section style");
        assert_eq!(Format::Text.tool_label(Tool::Indent), "Indent lines");
        assert_eq!(Format::Markdown.tool_label(Tool::Indent), "Indent list item");
    }
}
