//! How the command bar works: Settings > Command bar.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::customize::{LayoutItem, SidebarLayout};
use crate::icons::Icon;

/// Characters in an alias, and in what it types.
pub const MAX_ALIAS: usize = 24;
pub const MAX_ALIAS_TEXT: usize = 200;
pub const MAX_ALIASES: usize = 60;
pub const MAX_FAVOURITES: usize = 24;

/// Choices are saved as ids: one this version doesn't know is the default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandBar {
    /// What a search looks in ([`Source`] ids), in the order results come
    /// with `fixed_order`.
    pub sources: SidebarLayout,
    /// Results keep the order of `sources` instead of the best match first.
    pub fixed_order: bool,
    /// What shows before anything is typed ([`HomePart`] ids).
    pub home: SidebarLayout,
    /// Things used often and lately come up sooner.
    pub learn: bool,
    /// Words a letter or two off still match.
    pub typos: bool,
    /// Sums, conversions and dates are answered.
    pub answers: bool,
    /// Requests in plain words are understood.
    pub plain: bool,
    /// What text that nothing matches can become (a [`Fallback`] id).
    pub fallback: String,
    /// A new task or event opens when it is made.
    pub open_created: bool,
    /// Where new notes go; empty is where the app puts them.
    pub notebook: String,
    /// A [`Size`] id.
    pub size: String,
    /// The bar opens with the last search still in it, selected.
    pub keep_query: bool,
    /// What shows first, as `Target::key` names it.
    pub favourites: Vec<String>,
    /// Short words that type something longer. `{}` is where the rest of
    /// the line goes.
    pub aliases: BTreeMap<String, String>,
}

impl Default for CommandBar {
    fn default() -> Self {
        Self {
            sources: SidebarLayout::default(),
            fixed_order: false,
            home: SidebarLayout::default(),
            learn: true,
            typos: true,
            answers: true,
            plain: true,
            fallback: Fallback::Any.id().into(),
            open_created: false,
            notebook: String::new(),
            size: Size::Normal.id().into(),
            keep_query: false,
            favourites: Vec::new(),
            aliases: BTreeMap::new(),
        }
    }
}

impl CommandBar {
    /// `query` with an alias it starts with written out.
    pub fn expand<'a>(&self, query: &'a str) -> std::borrow::Cow<'a, str> {
        let t = query.trim_start();
        let (word, rest) = t.split_once(char::is_whitespace).unwrap_or((t, ""));
        if word.is_empty() {
            return query.into();
        }
        let Some(text) = self.aliases.get(&word.to_lowercase()) else { return query.into() };
        let rest = rest.trim();
        if text.contains("{}") {
            text.replace("{}", rest).into()
        } else if rest.is_empty() {
            text.clone().into()
        } else {
            format!("{text} {rest}").into()
        }
    }

    /// Notes and folders are elsewhere now: each path becomes what `to` says.
    /// Whether that changed anything here.
    pub fn notes_moved(&mut self, to: impl Fn(&str) -> String) -> bool {
        let mut changed = false;
        let mut set = |path: &mut String, new: String| {
            changed |= *path != new;
            *path = new;
        };
        if !self.notebook.is_empty() {
            let new = to(&self.notebook);
            set(&mut self.notebook, new);
        }
        for key in &mut self.favourites {
            if let Some((kind @ ("note" | "dir"), rel)) = key.split_once(':') {
                let new = format!("{kind}:{}", to(rel));
                set(key, new);
            }
        }
        changed
    }

    /// Settings files can be edited by hand: keep what the page could make.
    pub fn sanitize(&mut self) {
        self.aliases.retain(|word, text| clean_alias(word).is_ok_and(|w| w == *word) && !text.trim().is_empty() && text.chars().count() <= MAX_ALIAS_TEXT);
        while self.aliases.len() > MAX_ALIASES {
            self.aliases.pop_last();
        }
        self.favourites.truncate(MAX_FAVOURITES);
    }
}

/// An alias as it is saved, or why it can't be one.
pub fn clean_alias(word: &str) -> Result<String, &'static str> {
    let word = word.trim().to_lowercase();
    if word.is_empty() {
        Err("Type a short word first")
    } else if word.contains(char::is_whitespace) {
        Err("An alias is one word")
    } else if word.chars().count() > MAX_ALIAS {
        Err("Pick a shorter word")
    } else if word.starts_with(['>', '#', '@', '/', '=', '?']) {
        Err("An alias can\u{2019}t start with > # @ / = or ?")
    } else {
        Ok(word)
    }
}

/// Where results come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Commands,
    Settings,
    Places,
    Tasks,
    Events,
    Notes,
    NoteText,
}

impl LayoutItem for Source {
    const ALL: &'static [Self] = &[Source::Commands, Source::Settings, Source::Places, Source::Tasks, Source::Events, Source::Notes, Source::NoteText];

    fn id(self) -> &'static str {
        match self {
            Source::Commands => "commands",
            Source::Settings => "settings",
            Source::Places => "places",
            Source::Tasks => "tasks",
            Source::Events => "events",
            Source::Notes => "notes",
            Source::NoteText => "note_text",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Source::Commands => "Commands",
            Source::Settings => "Settings",
            Source::Places => "Lists, folders and tags",
            Source::Tasks => "Tasks",
            Source::Events => "Events",
            Source::Notes => "Notes and notebooks",
            Source::NoteText => "Text inside notes",
        }
    }
}

impl Source {
    pub fn icon(self) -> Icon {
        match self {
            Source::Commands => Icon::Keyboard,
            Source::Settings => Icon::Gear,
            Source::Places => Icon::Folder,
            Source::Tasks => Icon::Check,
            Source::Events => Icon::Calendar,
            Source::Notes => Icon::Page,
            Source::NoteText => Icon::Find,
        }
    }
}

/// A part of the empty bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HomePart {
    Favourites,
    Suggested,
    UpNext,
    Places,
    Recent,
}

impl LayoutItem for HomePart {
    const ALL: &'static [Self] = &[HomePart::Favourites, HomePart::Suggested, HomePart::UpNext, HomePart::Recent, HomePart::Places];

    fn id(self) -> &'static str {
        match self {
            HomePart::Favourites => "favourites",
            HomePart::Suggested => "suggested",
            HomePart::UpNext => "up_next",
            HomePart::Places => "places",
            HomePart::Recent => "recent",
        }
    }

    fn label(self) -> &'static str {
        match self {
            HomePart::Favourites => "Favourites",
            HomePart::Suggested => "Suggested",
            HomePart::UpNext => "Up next",
            HomePart::Places => "Lists and folders",
            HomePart::Recent => "Recent notes",
        }
    }
}

impl HomePart {
    pub fn icon(self) -> Icon {
        match self {
            HomePart::Favourites => Icon::Star,
            HomePart::Suggested => Icon::Find,
            HomePart::UpNext => Icon::Clock,
            HomePart::Places => Icon::Folder,
            HomePart::Recent => Icon::Page,
        }
    }
}

/// What text that nothing matches can become.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    Any,
    Task,
    Note,
    Event,
    Nothing,
}

impl Fallback {
    pub const ALL: [Self; 5] = [Fallback::Any, Fallback::Task, Fallback::Note, Fallback::Event, Fallback::Nothing];

    pub fn id(self) -> &'static str {
        match self {
            Fallback::Any => "any",
            Fallback::Task => "task",
            Fallback::Note => "note",
            Fallback::Event => "event",
            Fallback::Nothing => "nothing",
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|v| v.id() == id).unwrap_or(Fallback::Any)
    }

    pub fn label(self) -> &'static str {
        match self {
            Fallback::Any => "Task, note or event",
            Fallback::Task => "Task",
            Fallback::Note => "Note",
            Fallback::Event => "Event",
            Fallback::Nothing => "Nothing",
        }
    }
}

/// How much room the bar takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    Compact,
    Normal,
    Large,
}

impl Size {
    pub const ALL: [Self; 3] = [Size::Compact, Size::Normal, Size::Large];

    pub fn id(self) -> &'static str {
        match self {
            Size::Compact => "compact",
            Size::Normal => "normal",
            Size::Large => "large",
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|v| v.id() == id).unwrap_or(Size::Normal)
    }

    pub fn label(self) -> &'static str {
        match self {
            Size::Compact => "Compact",
            Size::Normal => "Normal",
            Size::Large => "Large",
        }
    }

    /// Width, the height of the results, and of one of them.
    pub fn measures(self) -> (f32, f32, f32) {
        match self {
            Size::Compact => (560.0, 300.0, 28.0),
            Size::Normal => (660.0, 440.0, 32.0),
            Size::Large => (820.0, 620.0, 38.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_write_themselves_out() {
        let mut c = CommandBar::default();
        c.aliases.insert("t".into(), "new task {} #school".into());
        c.aliases.insert("gm".into(), "go to notes".into());
        c.aliases.insert("nt".into(), "new note".into());
        assert_eq!(c.expand("t read chapter 4"), "new task read chapter 4 #school");
        assert_eq!(c.expand("GM"), "go to notes");
        assert_eq!(c.expand("nt Plan"), "new note Plan");
        assert_eq!(c.expand("gmail t"), "gmail t", "only a whole first word");
        assert_eq!(c.expand("  "), "  ");
        assert_eq!(clean_alias(" Gm "), Ok("gm".into()));
        for bad in ["", "two words", ">x", &"a".repeat(MAX_ALIAS + 1)] {
            assert!(clean_alias(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn ids_come_back_and_unknown_ones_are_the_default() {
        for v in Fallback::ALL {
            assert_eq!(Fallback::from_id(v.id()), v);
        }
        for v in Size::ALL {
            assert_eq!(Size::from_id(v.id()), v);
        }
        assert_eq!(Fallback::from_id("poem"), Fallback::Any);
        assert_eq!(Size::from_id(""), Size::Normal);
        let c: CommandBar = serde_json::from_str(r#"{"typos":false}"#).unwrap();
        assert_eq!(c, CommandBar { typos: false, ..Default::default() });
    }

    #[test]
    fn favourites_and_the_notebook_follow_notes_that_move() {
        let mut c = CommandBar { notebook: "School".into(), favourites: vec!["note:School/Week 1.md".into(), "dir:Schoolwork".into(), "daily".into()], ..Default::default() };
        let to = |rel: &str| match rel.strip_prefix("School") {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("college{rest}"),
            _ => rel.to_owned(),
        };
        assert!(c.notes_moved(to));
        assert_eq!(c.notebook, "college");
        assert_eq!(c.favourites, ["note:college/Week 1.md", "dir:Schoolwork", "daily"]);
        assert!(!c.notes_moved(to), "nothing left to change");
    }
}
