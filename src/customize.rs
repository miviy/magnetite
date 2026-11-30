//! What the sidebars and the notes toolbar show, and in which order.
//!
//! Choices are saved as short string ids rather than enum names, so an id
//! this version doesn't know (from a newer version, or a typo in a hand-edited
//! file) is skipped instead of making `settings.json` unreadable. Items a
//! saved layout doesn't mention (added in a later version) appear at the end
//! with their default visibility.

use serde::{Deserialize, Serialize};

use crate::icons::Icon;
use crate::model::Smart;

/// An item that a sidebar or toolbar layout can show.
pub trait LayoutItem: Copy + PartialEq + 'static {
    /// Every item, in the default order.
    const ALL: &'static [Self];
    fn id(self) -> &'static str;
    fn label(self) -> &'static str;
    /// Shown in a layout that doesn't mention it.
    fn shown_by_default(self) -> bool {
        true
    }
    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|item| item.id() == id)
    }
}

/// Order and visibility of a sidebar's items. Empty means the defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarLayout {
    pub order: Vec<String>,
    pub hidden: Vec<String>,
}

impl SidebarLayout {
    /// Every known item once, in display order, with whether it is shown.
    pub fn items<T: LayoutItem>(&self) -> Vec<(T, bool)> {
        let mut out: Vec<(T, bool)> = Vec::with_capacity(T::ALL.len());
        for id in &self.order {
            if let Some(item) = T::from_id(id) {
                if !out.iter().any(|(seen, _)| *seen == item) {
                    out.push((item, !self.hidden.iter().any(|h| h == id)));
                }
            }
        }
        for &item in T::ALL {
            if !out.iter().any(|(seen, _)| *seen == item) {
                out.push((item, item.shown_by_default()));
            }
        }
        out
    }

    /// The shown items, in order.
    pub fn shown<T: LayoutItem>(&self) -> Vec<T> {
        self.items::<T>().into_iter().filter_map(|(item, shown)| shown.then_some(item)).collect()
    }

    pub fn from_items<T: LayoutItem>(items: &[(T, bool)]) -> Self {
        let defaults = Self::default().items::<T>();
        if items == defaults.as_slice() {
            return Self::default();
        }
        Self {
            order: items.iter().map(|(item, _)| item.id().to_owned()).collect(),
            hidden: items.iter().filter(|(_, shown)| !shown).map(|(item, _)| item.id().to_owned()).collect(),
        }
    }

    /// The same layout with `item` shown or hidden.
    pub fn with_shown<T: LayoutItem>(&self, item: T, shown: bool) -> Self {
        let mut items = self.items::<T>();
        if let Some(entry) = items.iter_mut().find(|(i, _)| *i == item) {
            entry.1 = shown;
        }
        Self::from_items(&items)
    }
}

/// An item of the Tasks sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TaskNav {
    Smart(Smart),
    /// Lists and folders, with the "new list" button.
    Lists,
    Tags,
}

impl LayoutItem for TaskNav {
    const ALL: &'static [Self] = &[
        TaskNav::Smart(Smart::Today),
        TaskNav::Smart(Smart::Upcoming),
        TaskNav::Smart(Smart::All),
        TaskNav::Smart(Smart::Important),
        TaskNav::Smart(Smart::Someday),
        TaskNav::Smart(Smart::Completed),
        TaskNav::Lists,
        TaskNav::Tags,
    ];

    fn id(self) -> &'static str {
        match self {
            TaskNav::Smart(Smart::Today) => "today",
            TaskNav::Smart(Smart::Upcoming) => "upcoming",
            TaskNav::Smart(Smart::All) => "all",
            TaskNav::Smart(Smart::Important) => "important",
            TaskNav::Smart(Smart::Someday) => "someday",
            TaskNav::Smart(Smart::Completed) => "completed",
            TaskNav::Lists => "lists",
            TaskNav::Tags => "tags",
        }
    }

    fn label(self) -> &'static str {
        match self {
            TaskNav::Smart(s) => s.label(),
            TaskNav::Lists => "Lists and folders",
            TaskNav::Tags => "Tags",
        }
    }
}

impl TaskNav {
    pub fn icon(self) -> Icon {
        match self {
            TaskNav::Smart(Smart::Today) => Icon::Sun,
            TaskNav::Smart(Smart::Upcoming) => Icon::Calendar,
            TaskNav::Smart(Smart::All) => Icon::Stack,
            TaskNav::Smart(Smart::Important) => Icon::Star,
            TaskNav::Smart(Smart::Someday) => Icon::Archive,
            TaskNav::Smart(Smart::Completed) => Icon::Check,
            TaskNav::Lists => Icon::Folder,
            TaskNav::Tags => Icon::Hash,
        }
    }
}

/// An item of the Notes sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NoteNav {
    /// "All notes": the notes home page.
    Home,
    /// Today's daily note.
    Daily,
    Notebooks,
    Trash,
}

impl LayoutItem for NoteNav {
    const ALL: &'static [Self] = &[NoteNav::Home, NoteNav::Daily, NoteNav::Notebooks, NoteNav::Trash];

    fn id(self) -> &'static str {
        match self {
            NoteNav::Home => "home",
            NoteNav::Daily => "daily",
            NoteNav::Notebooks => "notebooks",
            NoteNav::Trash => "trash",
        }
    }

    fn label(self) -> &'static str {
        match self {
            NoteNav::Home => "All notes",
            NoteNav::Daily => "Today's note",
            NoteNav::Notebooks => "Notebooks",
            NoteNav::Trash => "Trash",
        }
    }

    fn shown_by_default(self) -> bool {
        matches!(self, NoteNav::Notebooks | NoteNav::Trash)
    }
}

impl NoteNav {
    pub fn icon(self) -> Icon {
        match self {
            NoteNav::Home => Icon::Home,
            NoteNav::Daily => Icon::Calendar,
            NoteNav::Notebooks => Icon::Notebook,
            NoteNav::Trash => Icon::Trash,
        }
    }
}

/// A tool of the notes formatting toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    Style,
    Bold,
    Italic,
    Strikethrough,
    Code,
    Highlight,
    Bullets,
    Numbers,
    Checklist,
    Quote,
    Indent,
    Outdent,
    Link,
    Table,
    CodeBlock,
    Divider,
    Date,
}

impl LayoutItem for Tool {
    const ALL: &'static [Self] = &[
        Tool::Style,
        Tool::Bold,
        Tool::Italic,
        Tool::Strikethrough,
        Tool::Code,
        Tool::Highlight,
        Tool::Bullets,
        Tool::Numbers,
        Tool::Checklist,
        Tool::Quote,
        Tool::Indent,
        Tool::Outdent,
        Tool::Link,
        Tool::Table,
        Tool::CodeBlock,
        Tool::Divider,
        Tool::Date,
    ];

    fn id(self) -> &'static str {
        match self {
            Tool::Style => "style",
            Tool::Bold => "bold",
            Tool::Italic => "italic",
            Tool::Strikethrough => "strikethrough",
            Tool::Code => "code",
            Tool::Highlight => "highlight",
            Tool::Bullets => "bullets",
            Tool::Numbers => "numbers",
            Tool::Checklist => "checklist",
            Tool::Quote => "quote",
            Tool::Indent => "indent",
            Tool::Outdent => "outdent",
            Tool::Link => "link",
            Tool::Table => "table",
            Tool::CodeBlock => "code_block",
            Tool::Divider => "divider",
            Tool::Date => "date",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Tool::Style => "Paragraph style",
            Tool::Bold => "Bold",
            Tool::Italic => "Italic",
            Tool::Strikethrough => "Strikethrough",
            Tool::Code => "Inline code",
            Tool::Highlight => "Highlight",
            Tool::Bullets => "Bulleted list",
            Tool::Numbers => "Numbered list",
            Tool::Checklist => "Checklist",
            Tool::Quote => "Quote",
            Tool::Indent => "Indent list item",
            Tool::Outdent => "Outdent list item",
            Tool::Link => "Link",
            Tool::Table => "Table",
            Tool::CodeBlock => "Code block",
            Tool::Divider => "Divider",
            Tool::Date => "Today's date",
        }
    }
}

impl Tool {
    /// Tools of one group sit together; a thin rule separates groups.
    pub fn group(self) -> u8 {
        match self {
            Tool::Style => 0,
            Tool::Bold | Tool::Italic | Tool::Strikethrough | Tool::Code | Tool::Highlight => 1,
            Tool::Bullets | Tool::Numbers | Tool::Checklist | Tool::Quote | Tool::Indent | Tool::Outdent => 2,
            Tool::Link | Tool::Table | Tool::CodeBlock | Tool::Divider | Tool::Date => 3,
        }
    }
}

/// The default toolbar: every tool, in the default order.
pub fn default_tools() -> Vec<String> {
    Tool::ALL.iter().map(|t| t.id().to_owned()).collect()
}

/// The chosen toolbar tools, in order, skipping unknown or repeated ids.
pub fn tools(ids: &[String]) -> Vec<Tool> {
    let mut out: Vec<Tool> = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(tool) = Tool::from_id(id) {
            if !out.contains(&tool) {
                out.push(tool);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_skip_unknown_ids_and_add_new_items_with_their_defaults() {
        let saved = SidebarLayout {
            order: ["trash", "from-a-newer-version", "notebooks", "trash"].map(String::from).to_vec(),
            hidden: vec!["trash".into()],
        };
        assert_eq!(
            saved.items::<NoteNav>(),
            [(NoteNav::Trash, false), (NoteNav::Notebooks, true), (NoteNav::Home, false), (NoteNav::Daily, false)]
        );
        assert_eq!(saved.shown::<NoteNav>(), [NoteNav::Notebooks]);
        let defaults = SidebarLayout::default();
        assert_eq!(defaults.shown::<NoteNav>(), [NoteNav::Notebooks, NoteNav::Trash]);
        assert_eq!(defaults.items::<TaskNav>().len(), TaskNav::ALL.len());
    }

    #[test]
    fn the_default_arrangement_is_saved_as_empty_and_changes_round_trip() {
        let defaults = SidebarLayout::default().items::<TaskNav>();
        assert_eq!(SidebarLayout::from_items(&defaults), SidebarLayout::default());

        let mut items = defaults.clone();
        items.swap(0, 7);
        items[1].1 = false;
        let layout = SidebarLayout::from_items(&items);
        assert_eq!(layout.items::<TaskNav>(), items);
        let json = serde_json::to_string(&layout).unwrap();
        assert_eq!(serde_json::from_str::<SidebarLayout>(&json).unwrap(), layout);

        let hidden = SidebarLayout::default().with_shown(TaskNav::Tags, false);
        assert!(!hidden.shown::<TaskNav>().contains(&TaskNav::Tags));
        assert_eq!(hidden.with_shown(TaskNav::Tags, true), SidebarLayout::default());
    }

    #[test]
    fn tool_lists_keep_order_and_drop_unknown_or_repeated_ids() {
        let ids = ["link", "bold", "sparkles", "bold", "table"].map(String::from);
        assert_eq!(tools(&ids), [Tool::Link, Tool::Bold, Tool::Table]);
        assert_eq!(tools(&default_tools()), Tool::ALL);
    }
}
