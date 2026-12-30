//! What notes and folders are called, in the app and on disk.
//!
//! The app shows the title a person typed. The file gets a name made from
//! it: the same words, unless something in them can't be in a file name, or
//! the person chose a style for file names (Settings > Data & storage), such
//! as `week_1_intro.md` for "Week 1 Intro". Where the two differ, the title
//! is kept in `Settings/note-titles.json`, by path, never in the note: the
//! files stay plain, and any other app can use them.
//!
//! A title follows its note through renames, moves, the trash and the
//! archive, as marks do. A file renamed in another app has no title there,
//! so its new name is what shows.

use std::borrow::Cow;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::format::{self, Format};
use super::path_key;
use super::store::{display_name as nfc, sanitize_component, truncate_bytes};
use super::ui::{is_within, rewrite_rel};
use crate::model::read_or_default;
use crate::storage::Layout;

/// Most titles kept: far beyond real use, it only bounds a hand-edited file.
const MAX_TITLES: usize = 100_000;
/// Longest title, in characters.
const MAX_TITLE: usize = 200;
/// Longest file name made from a title, in bytes, without its extension.
const MAX_NAME: usize = 120;

/// The letters of a file name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Letters {
    #[default]
    AsTyped,
    Lowercase,
}

/// What stands between the words of a file name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Spaces {
    #[default]
    Space,
    Underscore,
    Hyphen,
}

impl Spaces {
    pub fn text(self) -> &'static str {
        match self {
            Spaces::Space => " ",
            Spaces::Underscore => "_",
            Spaces::Hyphen => "-",
        }
    }
}

/// How files are named (Settings > Data & storage > File names). The
/// default names them as typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct FileNames {
    #[serde(deserialize_with = "read_or_default")]
    pub letters: Letters,
    #[serde(deserialize_with = "read_or_default")]
    pub spaces: Spaces,
    /// Whether the style is for notes, for folders and notebooks, and for
    /// Magnetite's own folders (see `own_folders`).
    pub notes: bool,
    pub folders: bool,
    pub own: bool,
}

impl Default for FileNames {
    fn default() -> Self {
        Self { letters: Letters::AsTyped, spaces: Spaces::Space, notes: true, folders: true, own: true }
    }
}

impl FileNames {
    /// The styles offered by name.
    pub const STYLES: [(Letters, Spaces); 4] = [
        (Letters::AsTyped, Spaces::Space),
        (Letters::Lowercase, Spaces::Underscore),
        (Letters::Lowercase, Spaces::Hyphen),
        (Letters::AsTyped, Spaces::Underscore),
    ];

    /// Whether files are named as typed, with no style at all.
    pub fn as_typed(&self) -> bool {
        (self.letters, self.spaces) == Self::STYLES[0]
    }

    /// These for a document with extension `ext` (`None`: a folder). Code and
    /// data files keep their names as typed: other files refer to them.
    pub fn for_ext(self, ext: Option<&str>) -> Self {
        match ext.and_then(Format::from_ext).map(Format::kind) {
            Some(format::Kind::Code) => Self::default(),
            _ => self,
        }
    }

    /// Whether notes (or folders) get names in a style.
    pub fn formats(&self, folder: bool) -> bool {
        !self.as_typed() && if folder { self.folders } else { self.notes }
    }

    /// What Magnetite's own folders are to be called, being called `now`.
    /// Their names are single words, so only the letters matter. With no
    /// style for them they keep their names, or get the normal ones back.
    pub fn own_folders(&self, now: Layout) -> Layout {
        match (!self.as_typed() && self.own, self.letters) {
            (true, Letters::Lowercase) => Layout::Lowercase,
            (true, Letters::AsTyped) => Layout::Capitals,
            (false, _) if now == Layout::Lowercase => Layout::Capitals,
            (false, _) => now,
        }
    }

    /// The file name for `title`, without an extension, `None` when nothing
    /// usable is left of it.
    pub fn name(&self, title: &str, folder: bool) -> Option<String> {
        if !self.formats(folder) {
            return sanitize_component(title);
        }
        self.styled(title).or_else(|| sanitize_component(title))
    }

    fn styled(&self, title: &str) -> Option<String> {
        // What a file name can't hold separates words here, and so does a
        // dash between spaces ("Essay - why?" is `essay_why`).
        let apart = |c: char| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|');
        let words = title.split(apart).filter(|w| w.chars().any(|c| !matches!(c, '-' | '\u{2013}' | '\u{2014}')));
        let name = words.collect::<Vec<_>>().join(self.spaces.text());
        let name = match self.letters {
            Letters::AsTyped => name,
            Letters::Lowercase => nfc(&name.to_lowercase()).into_owned(),
        };
        sanitize_component(&name)
    }

    /// Whether a folder titled `title` is, or once was, named `name` in one
    /// of the styles.
    pub fn folder_was(title: &str, name: &str) -> bool {
        let styles = [Letters::AsTyped, Letters::Lowercase].into_iter().flat_map(|l| [Spaces::Space, Spaces::Underscore, Spaces::Hyphen].map(|s| (l, s)));
        let mut names = styles.filter_map(|(letters, spaces)| Self { letters, spaces, ..Default::default() }.name(title, true));
        names.any(|n| super::same_spelling(&n, name))
    }

    /// The `i`th name to try when others are taken: `name`, `name_2`, …
    pub fn numbered(&self, name: &str, i: usize, folder: bool) -> String {
        if i <= 1 {
            return name.to_owned();
        }
        let gap = if self.formats(folder) { self.spaces.text() } else { " " };
        let end = format!("{gap}{i}");
        format!("{}{end}", truncate_bytes(name, MAX_NAME - end.len()))
    }
}

/// A title as typed, made fit to show on one line. `None` when there is
/// nothing in it to name a file by.
pub fn clean_title(typed: &str) -> Option<String> {
    let line: String = typed.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let line: String = nfc(&line).chars().take(MAX_TITLE).collect();
    let line = line.trim_end();
    sanitize_component(line).map(|_| line.to_owned())
}

/// The name shown for the file or folder at `rel` when it has no title.
fn plain_name(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// Titles that aren't the same as the file's name. Paths are spelled the way
/// they are compared (see `path_key`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NoteTitles {
    #[serde(default)]
    titles: BTreeMap<String, String>,
    /// Changed since it was read or saved.
    #[serde(skip)]
    pub dirty: bool,
}

impl NoteTitles {
    /// Saved titles read back, without what can't be one.
    pub fn bounded(self) -> Self {
        let titles = self.titles.into_iter().filter(|(p, _)| !p.is_empty()).filter_map(|(p, t)| Some((path_key(&p).into_owned(), clean_title(&t)?)));
        Self { titles: titles.take(MAX_TITLES).collect(), dirty: self.dirty }
    }

    pub fn is_empty(&self) -> bool {
        self.titles.is_empty()
    }

    /// The title of the note or folder at `rel`, if its file is named
    /// differently.
    pub fn get(&self, rel: &str) -> Option<&str> {
        if self.titles.is_empty() {
            return None;
        }
        self.titles.get(path_key(rel).as_ref()).map(String::as_str)
    }

    /// The title of the note at `rel`: its file name without the extension,
    /// unless it has another.
    pub fn title<'a>(&'a self, rel: &'a str) -> &'a str {
        self.get(rel).unwrap_or_else(|| format::stem(rel))
    }

    /// What lists show for the note or folder at `rel`: its title, with the
    /// extension of a document that isn't a Markdown note.
    pub fn label<'a>(&'a self, rel: &'a str) -> Cow<'a, str> {
        let Some(title) = self.get(rel) else { return format::label(rel).into() };
        match format::ext_of(rel).filter(|_| Format::of(rel).is_some_and(|f| f != Format::Markdown)) {
            // (A folder's name can end like a file's.)
            Some(ext) if !title.to_lowercase().ends_with(&format!(".{}", ext.to_lowercase())) => format!("{title}.{ext}").into(),
            _ => title.into(),
        }
    }

    /// What lists show for the folder at `rel`, whose name can end like a file's.
    pub fn folder_label<'a>(&'a self, rel: &'a str) -> &'a str {
        self.get(rel).unwrap_or_else(|| plain_name(rel))
    }

    /// The path of the folder at `rel` as the app shows it.
    pub fn folder_path<'a>(&self, rel: &'a str) -> Cow<'a, str> {
        if self.titles.is_empty() || rel.is_empty() {
            return rel.into();
        }
        let ends = rel.match_indices('/').map(|(i, _)| i).chain([rel.len()]);
        ends.map(|end| self.folder_label(&rel[..end])).collect::<Vec<_>>().join("/").into()
    }

    /// Call the note or folder at `rel` `title`, which is kept only if it
    /// isn't already what its file is named.
    pub fn set(&mut self, rel: &str, title: &str, folder: bool) {
        let key = path_key(rel);
        let name = if folder { plain_name(rel) } else { format::stem(rel) };
        if nfc(name) == nfc(title) {
            self.dirty |= self.titles.remove(key.as_ref()).is_some();
        } else if self.titles.get(key.as_ref()).is_none_or(|t| t != title) && (self.titles.len() < MAX_TITLES || self.titles.contains_key(key.as_ref())) {
            self.titles.insert(key.into_owned(), title.to_owned());
            self.dirty = true;
        }
    }

    /// The note or folder at `old` is now at `new`, with the titles of
    /// everything in it. A title left at `new` by something gone from there
    /// doesn't pass to it.
    pub fn follow(&mut self, old: &str, new: &str) {
        let (old, new) = (path_key(old), path_key(new));
        if old == new || old.is_empty() || self.titles.is_empty() {
            return;
        }
        self.forget(&new);
        let moved: Vec<(String, String)> = self.titles.keys().filter_map(|p| Some((p.clone(), rewrite_rel(&old, &new, p)?))).collect();
        for (from, to) in moved {
            if let Some(title) = self.titles.remove(&from) {
                self.titles.insert(to, title);
                self.dirty = true;
            }
        }
    }

    /// Drop the titles of the item at `rel` and of everything in it.
    pub fn forget(&mut self, rel: &str) {
        let rel = path_key(rel);
        self.retain(|p| p != rel && !is_within(p, &rel));
    }

    /// Keep only the titles of paths that `keep` says to.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        let before = self.titles.len();
        self.titles.retain(|p, _| keep(p));
        self.dirty |= self.titles.len() != before;
    }

    /// Every path becomes what `to` says it is now.
    pub(crate) fn remap(&mut self, to: impl Fn(&str) -> String) {
        self.titles = std::mem::take(&mut self.titles).into_iter().map(|(p, t)| (path_key(&to(&p)).into_owned(), t)).collect();
        self.dirty = true;
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.titles.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(letters: Letters, spaces: Spaces) -> FileNames {
        FileNames { letters, spaces, ..Default::default() }
    }

    #[test]
    fn as_typed_changes_only_what_a_file_name_cant_hold() {
        let n = FileNames::default();
        assert!(n.as_typed() && !n.formats(false) && !n.formats(true));
        assert_eq!(n.name("Week 1 Intro", false).as_deref(), Some("Week 1 Intro"));
        assert_eq!(n.name("Essay: why?", false).as_deref(), Some("Essay- why-"));
        assert_eq!(n.name("..", false), None);
        assert_eq!(n.numbered("Untitled", 2, false), "Untitled 2");
    }

    #[test]
    fn each_style_names_files_its_way() {
        let name = |l, s, title: &str| style(l, s).name(title, false).unwrap();
        for (title, under, hyphen, kept) in [
            ("Week 1 Intro", "week_1_intro", "week-1-intro", "Week_1_Intro"),
            ("Essay: why?", "essay_why", "essay-why", "Essay_why"),
            ("Plan - part 2", "plan_part_2", "plan-part-2", "Plan_part_2"),
            ("2026-12-29 Recursion", "2026-12-29_recursion", "2026-12-29-recursion", "2026-12-29_Recursion"),
            ("AC/DC", "ac_dc", "ac-dc", "AC_DC"),
            ("  Émile \u{2014} ÉTÉ ", "émile_été", "émile-été", "Émile_ÉTÉ"),
            ("con", "_con", "_con", "_con"),
            ("v1.2 notes.", "v1.2_notes", "v1.2-notes", "v1.2_notes"),
        ] {
            assert_eq!(name(Letters::Lowercase, Spaces::Underscore, title), under);
            assert_eq!(name(Letters::Lowercase, Spaces::Hyphen, title), hyphen);
            assert_eq!(name(Letters::AsTyped, Spaces::Underscore, title), kept);
        }
        assert_eq!(name(Letters::Lowercase, Spaces::Space, "Week 1: Intro"), "week 1 intro");
        // Nothing but marks: named as it would be with no style.
        assert_eq!(name(Letters::Lowercase, Spaces::Underscore, "???"), "---");
    }

    #[test]
    fn a_style_is_for_what_it_is_turned_on_for() {
        let n = FileNames { folders: false, ..style(Letters::Lowercase, Spaces::Underscore) };
        assert_eq!(n.name("CS 101", true).as_deref(), Some("CS 101"));
        assert_eq!(n.name("CS 101", false).as_deref(), Some("cs_101"));
        assert_eq!((n.numbered("cs", 2, false), n.numbered("CS", 2, true)), ("cs_2".into(), "CS 2".into()));
        // Numbers fit however long the name is, cut between letters.
        let long = "é".repeat(60);
        let numbered = n.numbered(&long, 12, false);
        assert!(numbered.len() <= MAX_NAME && numbered.ends_with("é_12"), "{numbered}");
    }

    #[test]
    fn a_saved_choice_this_version_doesnt_know_is_as_typed() {
        let n: FileNames = serde_json::from_str(r#"{"letters":"zigzag","spaces":"underscore","folders":false}"#).unwrap();
        assert_eq!(n, FileNames { spaces: Spaces::Underscore, folders: false, ..Default::default() });
    }

    #[test]
    fn titles_are_kept_only_where_the_file_says_something_else() {
        let mut t = NoteTitles::default();
        t.set("CS/week_1.md", "Week 1", false);
        t.set("CS/Plan.md", "Plan", false);
        assert_eq!((t.len(), t.title("CS/week_1.md"), t.title("CS/Plan.md")), (1, "Week 1", "Plan"));
        t.set("CS/week_1.md", "week_1", false);
        assert!(t.is_empty() && t.dirty);
        // A folder's whole name counts, whatever it ends in.
        t.set("notes.md", "notes", true);
        assert_eq!(t.get("notes.md"), Some("notes"));
    }

    #[test]
    fn labels_show_the_title_and_the_extension_of_other_documents() {
        let mut t = NoteTitles::default();
        t.set("shopping_list.txt", "Shopping list", false);
        t.set("week_1.md", "Week 1", false);
        t.set("cs_101", "CS 101", true);
        t.set("cs_101/lab_notes", "Lab notes", true);
        assert_eq!(t.label("shopping_list.txt"), "Shopping list.txt");
        assert_eq!(t.label("week_1.md"), "Week 1");
        assert_eq!(t.label("Other.txt"), "Other.txt");
        assert_eq!(t.folder_path("cs_101/lab_notes/x"), "CS 101/Lab notes/x");
        assert_eq!(t.folder_path(""), "");
    }

    #[test]
    fn titles_follow_a_note_and_the_folder_it_is_in() {
        let mut t = NoteTitles::default();
        t.set("cs/week_1.md", "Week 1", false);
        t.set("cs", "CS", true);
        t.set("cs2/week_1.md", "Other", false);
        t.follow("cs", ".trash/20261223-101500 cs");
        assert_eq!(t.get(".trash/20261223-101500 cs/week_1.md"), Some("Week 1"));
        assert_eq!((t.get("cs"), t.get("cs2/week_1.md")), (None, Some("Other")));
        t.follow(".trash/20261223-101500 cs", "cs2");
        assert_eq!(t.get("cs2/week_1.md"), Some("Week 1"), "what was left there doesn't stay");
        t.forget("cs2");
        assert!(t.is_empty());
    }

    #[test]
    fn a_hand_edited_file_is_cleaned() {
        let t: NoteTitles = serde_json::from_str(r#"{"titles":{"a.md":" A\nnote ","":"x","b.md":"  "}}"#).unwrap();
        let t = t.bounded();
        assert_eq!((t.len(), t.get("a.md")), (1, Some("A note")));
    }

    #[test]
    fn titles_are_one_line_and_not_endless() {
        assert_eq!(clean_title("  Essay:\twhy? "), Some("Essay: why?".into()));
        assert_eq!(clean_title(" .. "), None);
        assert_eq!(clean_title(&"a".repeat(500)).unwrap().len(), MAX_TITLE);
    }

    #[test]
    fn a_folder_named_like_a_note_keeps_its_ending() {
        let titles = NoteTitles::default();
        assert_eq!((titles.label("A/Plan.md").as_ref(), titles.folder_label("A/Plan.md")), ("Plan", "Plan.md"));
    }
}
