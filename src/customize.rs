//! What the sidebars and the notes toolbar show, and in which order.
//!
//! Choices are saved as short string ids rather than enum names, so an id
//! this version doesn't know (from a newer version, or a typo in a hand-edited
//! file) is skipped instead of making `settings.json` unreadable. Items a
//! saved layout doesn't mention (added in a later version) appear at the end
//! with their default visibility.

use serde::{Deserialize, Serialize};

use crate::icons::Icon;
use crate::model::{Settings, Smart};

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
    /// It goes first in a layout saved without it.
    fn goes_first(self) -> bool {
        false
    }
    /// The item it goes just before in a layout saved without it (else it
    /// goes last).
    fn goes_before(self) -> Option<Self> {
        None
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
                let next = item.goes_before().and_then(|next| out.iter().position(|(i, _)| *i == next));
                let at = if item.goes_first() { 0 } else { next.unwrap_or(out.len()) };
                out.insert(at, (item, item.shown_by_default()));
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

    /// The same layout with `item` moved just before (or, with `after`,
    /// just after) `target`; unchanged when either is unknown or they are
    /// the same item.
    pub fn with_moved<T: LayoutItem>(&self, item: T, target: T, after: bool) -> Self {
        let mut items = self.items::<T>();
        let Some(from) = items.iter().position(|(i, _)| *i == item) else { return self.clone() };
        if item == target {
            return self.clone();
        }
        let entry = items.remove(from);
        let Some(at) = items.iter().position(|(i, _)| *i == target) else { return self.clone() };
        items.insert(if after { at + 1 } else { at }, entry);
        Self::from_items(&items)
    }
}

/// An item of the Tasks sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TaskNav {
    /// The Tasks home page.
    Home,
    Smart(Smart),
    /// Lists and folders, with the "new list" button.
    Lists,
    Tags,
    Trash,
}

impl LayoutItem for TaskNav {
    const ALL: &'static [Self] = &[
        TaskNav::Home,
        TaskNav::Smart(Smart::Today),
        TaskNav::Smart(Smart::Upcoming),
        TaskNav::Smart(Smart::All),
        TaskNav::Smart(Smart::Important),
        TaskNav::Smart(Smart::Someday),
        TaskNav::Smart(Smart::Completed),
        TaskNav::Lists,
        TaskNav::Tags,
        TaskNav::Trash,
    ];

    fn id(self) -> &'static str {
        match self {
            TaskNav::Home => "tasks_home",
            TaskNav::Smart(Smart::Today) => "today",
            TaskNav::Smart(Smart::Upcoming) => "upcoming",
            TaskNav::Smart(Smart::All) => "all",
            TaskNav::Smart(Smart::Important) => "important",
            TaskNav::Smart(Smart::Someday) => "someday",
            TaskNav::Smart(Smart::Completed) => "completed",
            TaskNav::Lists => "lists",
            TaskNav::Tags => "tags",
            TaskNav::Trash => "tasks_trash",
        }
    }

    fn label(self) -> &'static str {
        match self {
            TaskNav::Home => "Home",
            TaskNav::Smart(s) => s.label(),
            TaskNav::Lists => "Lists and folders",
            TaskNav::Tags => "Tags",
            TaskNav::Trash => "Trash",
        }
    }

    fn goes_first(self) -> bool {
        self == TaskNav::Home
    }
}

impl TaskNav {
    pub fn icon(self) -> Icon {
        match self {
            TaskNav::Home => Icon::Home,
            TaskNav::Smart(Smart::Today) => Icon::Sun,
            TaskNav::Smart(Smart::Upcoming) => Icon::Calendar,
            TaskNav::Smart(Smart::All) => Icon::Stack,
            TaskNav::Smart(Smart::Important) => Icon::Star,
            TaskNav::Smart(Smart::Someday) => Icon::Archive,
            TaskNav::Smart(Smart::Completed) => Icon::Check,
            TaskNav::Lists => Icon::Folder,
            TaskNav::Tags => Icon::Hash,
            TaskNav::Trash => Icon::Trash,
        }
    }
}

/// An item of the Notes sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NoteNav {
    /// The notes home page.
    Home,
    /// Today's daily note.
    Daily,
    /// The note graph.
    Graph,
    /// The starred notes (nothing while there are none).
    Starred,
    Notebooks,
    Trash,
}

impl LayoutItem for NoteNav {
    const ALL: &'static [Self] =
        &[NoteNav::Home, NoteNav::Daily, NoteNav::Graph, NoteNav::Starred, NoteNav::Notebooks, NoteNav::Trash];

    fn id(self) -> &'static str {
        match self {
            // Not "home": while the item was hidden by default, saving any
            // change to the sidebar saved it as hidden.
            NoteNav::Home => "notes_home",
            NoteNav::Daily => "daily",
            NoteNav::Graph => "graph",
            NoteNav::Starred => "starred",
            NoteNav::Notebooks => "notebooks",
            NoteNav::Trash => "trash",
        }
    }

    fn label(self) -> &'static str {
        match self {
            NoteNav::Home => "Home",
            NoteNav::Daily => "Today's note",
            NoteNav::Graph => "Graph",
            NoteNav::Starred => "Starred",
            NoteNav::Notebooks => "Notebooks",
            NoteNav::Trash => "Trash",
        }
    }

    fn shown_by_default(self) -> bool {
        matches!(self, NoteNav::Home | NoteNav::Graph | NoteNav::Starred | NoteNav::Notebooks | NoteNav::Trash)
    }

    fn goes_first(self) -> bool {
        self == NoteNav::Home
    }

    fn goes_before(self) -> Option<Self> {
        (self == NoteNav::Starred).then_some(NoteNav::Notebooks)
    }
}

impl NoteNav {
    pub fn icon(self) -> Icon {
        match self {
            NoteNav::Home => Icon::Home,
            NoteNav::Daily => Icon::Calendar,
            NoteNav::Graph => Icon::Graph,
            NoteNav::Starred => Icon::Star,
            NoteNav::Notebooks => Icon::Notebook,
            NoteNav::Trash => Icon::Trash,
        }
    }
}

/// A section of a home page. A page lists those of its main column first in
/// `ALL`, then those beside them.
pub trait HomeSection: LayoutItem {
    /// It goes in the narrower column beside the main one.
    fn beside(self) -> bool;
    fn icon(self) -> Icon;
    /// What it shows belongs to a part of the app that is turned on.
    fn available(self, _settings: &Settings) -> bool {
        true
    }
    /// This page's sections, as the user arranged them.
    fn layout(settings: &Settings) -> &SidebarLayout;
    fn layout_mut(settings: &mut Settings) -> &mut SidebarLayout;
}

/// A section of the Tasks home page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TaskHome {
    /// Due today or overdue.
    Today,
    /// Planned for today in the Plan view.
    Plan,
    /// Due in the 7 days after today.
    Week,
    /// Without a due date.
    Someday,
    /// Today's events.
    Events,
    Important,
    Lists,
    Tags,
    /// Tasks completed in the last 7 days.
    Done,
}

impl LayoutItem for TaskHome {
    const ALL: &'static [Self] = &[
        TaskHome::Today,
        TaskHome::Plan,
        TaskHome::Week,
        TaskHome::Someday,
        TaskHome::Events,
        TaskHome::Important,
        TaskHome::Lists,
        TaskHome::Tags,
        TaskHome::Done,
    ];

    fn id(self) -> &'static str {
        match self {
            TaskHome::Today => "today",
            TaskHome::Plan => "plan",
            TaskHome::Week => "week",
            TaskHome::Someday => "someday",
            TaskHome::Events => "events",
            TaskHome::Important => "important",
            TaskHome::Lists => "lists",
            TaskHome::Tags => "tags",
            TaskHome::Done => "done",
        }
    }

    fn label(self) -> &'static str {
        match self {
            TaskHome::Today => "Today",
            TaskHome::Plan => "Today's plan",
            TaskHome::Week => "Next 7 days",
            TaskHome::Someday => "Someday",
            TaskHome::Events => "Today's events",
            TaskHome::Important => "Important",
            TaskHome::Lists => "Lists",
            TaskHome::Tags => "Tags",
            TaskHome::Done => "Recently completed",
        }
    }

    fn shown_by_default(self) -> bool {
        // The sidebar has the lists and tags; here they are for those who hide it.
        !matches!(self, TaskHome::Someday | TaskHome::Lists | TaskHome::Tags | TaskHome::Done)
    }
}

impl HomeSection for TaskHome {
    fn beside(self) -> bool {
        !matches!(self, TaskHome::Today | TaskHome::Plan | TaskHome::Week | TaskHome::Someday)
    }

    fn icon(self) -> Icon {
        match self {
            TaskHome::Today => Icon::Sun,
            TaskHome::Plan => Icon::Checklist,
            TaskHome::Week => Icon::Calendar,
            TaskHome::Someday => Icon::Archive,
            TaskHome::Events => Icon::Clock,
            TaskHome::Important => Icon::Star,
            TaskHome::Lists => Icon::Folder,
            TaskHome::Tags => Icon::Hash,
            TaskHome::Done => Icon::Check,
        }
    }

    fn available(self, settings: &Settings) -> bool {
        self != TaskHome::Events || settings.calendar_section
    }

    fn layout(settings: &Settings) -> &SidebarLayout {
        &settings.task_home
    }

    fn layout_mut(settings: &mut Settings) -> &mut SidebarLayout {
        &mut settings.task_home
    }
}

/// A section of the Calendar home page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CalendarHome {
    Today,
    /// The 7 days after today.
    Week,
    /// The 3 weeks after those.
    Later,
    Overdue,
    /// Planned for today in the Plan view.
    Plan,
    /// Tasks without a due date.
    Undated,
}

impl LayoutItem for CalendarHome {
    const ALL: &'static [Self] =
        &[CalendarHome::Today, CalendarHome::Week, CalendarHome::Later, CalendarHome::Overdue, CalendarHome::Plan, CalendarHome::Undated];

    fn id(self) -> &'static str {
        match self {
            CalendarHome::Today => "today",
            CalendarHome::Week => "week",
            CalendarHome::Later => "later",
            CalendarHome::Overdue => "overdue",
            CalendarHome::Plan => "plan",
            CalendarHome::Undated => "undated",
        }
    }

    fn label(self) -> &'static str {
        match self {
            CalendarHome::Today => "Today",
            CalendarHome::Week => "Next 7 days",
            CalendarHome::Later => "In 8 to 30 days",
            CalendarHome::Overdue => "Overdue tasks",
            CalendarHome::Plan => "Today's plan",
            CalendarHome::Undated => "Tasks without a date",
        }
    }

    fn shown_by_default(self) -> bool {
        self != CalendarHome::Later
    }
}

impl HomeSection for CalendarHome {
    fn beside(self) -> bool {
        !matches!(self, CalendarHome::Today | CalendarHome::Week | CalendarHome::Later)
    }

    fn icon(self) -> Icon {
        match self {
            CalendarHome::Today => Icon::Sun,
            CalendarHome::Week => Icon::Calendar,
            CalendarHome::Later => Icon::Forward,
            CalendarHome::Overdue => Icon::Bell,
            CalendarHome::Plan => Icon::Checklist,
            CalendarHome::Undated => Icon::Archive,
        }
    }

    fn available(self, settings: &Settings) -> bool {
        !self.beside() || settings.tasks_section
    }

    fn layout(settings: &Settings) -> &SidebarLayout {
        &settings.calendar_home
    }

    fn layout_mut(settings: &mut Settings) -> &mut SidebarLayout {
        &mut settings.calendar_home
    }
}

/// A section of the Notes home page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NoteHome {
    Pinned,
    /// Every note, the last edited first.
    Notes,
    Starred,
    Notebooks,
    /// Documents opened from other folders.
    Outside,
}

impl LayoutItem for NoteHome {
    const ALL: &'static [Self] = &[NoteHome::Pinned, NoteHome::Notes, NoteHome::Starred, NoteHome::Notebooks, NoteHome::Outside];

    fn id(self) -> &'static str {
        match self {
            NoteHome::Pinned => "pinned",
            NoteHome::Notes => "notes",
            NoteHome::Starred => "starred",
            NoteHome::Notebooks => "notebooks",
            NoteHome::Outside => "outside",
        }
    }

    fn label(self) -> &'static str {
        match self {
            NoteHome::Pinned => "Pinned",
            NoteHome::Notes => "All notes by date",
            NoteHome::Starred => "Starred",
            NoteHome::Notebooks => "Notebooks",
            NoteHome::Outside => "From other folders",
        }
    }
}

impl HomeSection for NoteHome {
    fn beside(self) -> bool {
        !matches!(self, NoteHome::Pinned | NoteHome::Notes)
    }

    fn icon(self) -> Icon {
        match self {
            NoteHome::Pinned => Icon::Pushpin,
            NoteHome::Notes => Icon::Page,
            NoteHome::Starred => Icon::Star,
            NoteHome::Notebooks => Icon::Notebook,
            NoteHome::Outside => Icon::Folder,
        }
    }

    fn layout(settings: &Settings) -> &SidebarLayout {
        &settings.note_home
    }

    fn layout_mut(settings: &mut Settings) -> &mut SidebarLayout {
        &mut settings.note_home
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
    ClearFormatting,
    /// Picks formatting up and gives it to the text selected next.
    Painter,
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
    /// Opens the drawing canvas.
    Drawing,
    Date,
    /// The current time at the caret.
    Time,
    /// UPPERCASE, lowercase or Title Case (a menu).
    Case,
    /// Sort the selected lines, or the paragraph at the caret.
    Sort,
    /// Comment lines in or out, in the document's own comment syntax.
    Comment,
    /// An equation, or inline math in a LaTeX document.
    Math,
}

impl LayoutItem for Tool {
    const ALL: &'static [Self] = &[
        Tool::Style,
        Tool::Bold,
        Tool::Italic,
        Tool::Strikethrough,
        Tool::Code,
        Tool::Highlight,
        Tool::ClearFormatting,
        Tool::Painter,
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
        Tool::Drawing,
        Tool::Date,
        Tool::Time,
        Tool::Case,
        Tool::Sort,
        Tool::Comment,
        Tool::Math,
    ];

    fn id(self) -> &'static str {
        match self {
            Tool::Style => "style",
            Tool::Bold => "bold",
            Tool::Italic => "italic",
            Tool::Strikethrough => "strikethrough",
            Tool::Code => "code",
            Tool::Highlight => "highlight",
            Tool::ClearFormatting => "clear_formatting",
            Tool::Painter => "format_painter",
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
            Tool::Drawing => "drawing",
            Tool::Date => "date",
            Tool::Time => "time",
            Tool::Case => "case",
            Tool::Sort => "sort",
            Tool::Comment => "comment",
            Tool::Math => "math",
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
            Tool::ClearFormatting => "Clear formatting",
            Tool::Painter => "Format painter",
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
            Tool::Drawing => "Drawing",
            Tool::Date => "Today's date",
            Tool::Time => "Current time",
            Tool::Case => "Change case",
            Tool::Sort => "Sort lines",
            Tool::Comment => "Comment lines",
            Tool::Math => "Equation",
        }
    }
}

impl Tool {
    /// Tools of one group sit together; a thin rule separates groups.
    pub fn group(self) -> u8 {
        match self {
            Tool::Style => 0,
            Tool::Bold | Tool::Italic | Tool::Strikethrough | Tool::Code | Tool::Highlight | Tool::ClearFormatting | Tool::Painter | Tool::Case => 1,
            Tool::Bullets
            | Tool::Numbers
            | Tool::Checklist
            | Tool::Quote
            | Tool::Indent
            | Tool::Outdent
            | Tool::Comment
            | Tool::Sort => 2,
            Tool::Link | Tool::Table | Tool::CodeBlock | Tool::Divider | Tool::Drawing | Tool::Math | Tool::Date | Tool::Time => 3,
        }
    }

    fn bit(self) -> u32 {
        let index = Tool::ALL.iter().position(|t| *t == self).unwrap_or(0);
        1 << index
    }
}

/// A set of toolbar tools, small enough to copy around every frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ToolSet(u32);

impl ToolSet {
    pub fn of(tools: &[Tool]) -> Self {
        Self(tools.iter().fold(0, |bits, t| bits | t.bit()))
    }

    pub fn contains(self, tool: Tool) -> bool {
        self.0 & tool.bit() != 0
    }

    pub fn with(self, tool: Tool) -> Self {
        Self(self.0 | tool.bit())
    }

    /// Every tool that is not in this set.
    pub fn complement(self) -> Self {
        Self(!self.0 & ToolSet::of(Tool::ALL).0)
    }
}

/// The default Markdown toolbar.
pub fn default_tools() -> Vec<String> {
    crate::notes::format::Kind::Markdown.default_tools().iter().map(|t| t.id().to_owned()).collect()
}

/// The version of the default toolbar settings are saved with.
pub const TOOLBAR_VERSION: u8 = 3;

/// Settings save the whole toolbar, so a tool added to the default one
/// would never show: bring a toolbar nobody changed up to date. One with
/// tools chosen for it stays as it is.
pub fn update_toolbar(settings: &mut Settings) {
    if settings.toolbar_version >= TOOLBAR_VERSION {
        return;
    }
    // The tools each version added.
    let added: [&[Tool]; TOOLBAR_VERSION as usize] = [&[Tool::ClearFormatting, Tool::Painter], &[Tool::Drawing], &[Tool::Math]];
    let new: Vec<&str> = added[usize::from(settings.toolbar_version)..].iter().flat_map(|t| t.iter()).map(|t| t.id()).collect();
    settings.toolbar_version = TOOLBAR_VERSION;
    let earlier = default_tools().into_iter().filter(|id| !new.contains(&id.as_str()));
    if earlier.eq(settings.note_toolbar.iter().cloned()) {
        settings.note_toolbar = default_tools();
    }
}

/// The toolbar of a kind of document: the tools chosen for it, in order, or
/// its default tools. Tools the kind can't use are left out.
pub fn toolbar(settings: &Settings, kind: crate::notes::format::Kind) -> Vec<Tool> {
    use crate::notes::format::Kind;
    let saved = match kind {
        Kind::Markdown => Some(&settings.note_toolbar),
        other => settings.format_toolbars.get(other.id()),
    };
    let chosen = saved.map_or_else(|| kind.default_tools().to_vec(), |ids| tools(ids));
    chosen.into_iter().filter(|t| kind.tools().contains(t)).collect()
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
            [
                (NoteNav::Home, true),
                (NoteNav::Trash, false),
                (NoteNav::Starred, true),
                (NoteNav::Notebooks, true),
                (NoteNav::Daily, false),
                (NoteNav::Graph, true)
            ]
        );
        // An item added later shows at the end of a saved layout, or beside
        // the one it belongs with.
        assert_eq!(saved.shown::<NoteNav>(), [NoteNav::Home, NoteNav::Starred, NoteNav::Notebooks, NoteNav::Graph]);
        // Hidden by default when this was saved, not by the user.
        let old = SidebarLayout { order: ["graph", "home"].map(String::from).to_vec(), hidden: vec!["home".into()] };
        assert_eq!(old.shown::<NoteNav>().first(), Some(&NoteNav::Home));
        assert!(!old.with_shown(NoteNav::Home, false).shown::<NoteNav>().contains(&NoteNav::Home));
        let defaults = SidebarLayout::default();
        assert_eq!(defaults.shown::<NoteNav>(), [NoteNav::Home, NoteNav::Graph, NoteNav::Starred, NoteNav::Notebooks, NoteNav::Trash]);
        assert_eq!(defaults.items::<TaskNav>().len(), TaskNav::ALL.len());
    }

    #[test]
    fn the_default_arrangement_is_saved_as_empty_and_changes_round_trip() {
        let defaults = SidebarLayout::default().items::<TaskNav>();
        assert_eq!(SidebarLayout::from_items(&defaults), SidebarLayout::default());

        let mut items = defaults.clone();
        items.swap(1, 8);
        items[2].1 = false;
        let layout = SidebarLayout::from_items(&items);
        assert_eq!(layout.items::<TaskNav>(), items);
        let json = serde_json::to_string(&layout).unwrap();
        assert_eq!(serde_json::from_str::<SidebarLayout>(&json).unwrap(), layout);

        let hidden = SidebarLayout::default().with_shown(TaskNav::Tags, false);
        assert!(!hidden.shown::<TaskNav>().contains(&TaskNav::Tags));
        assert_eq!(hidden.with_shown(TaskNav::Tags, true), SidebarLayout::default());
    }

    #[test]
    fn items_move_before_or_after_another_and_keep_their_visibility() {
        use crate::model::Smart;
        let today = TaskNav::Smart(Smart::Today);
        let all = TaskNav::Smart(Smart::All);
        let layout = SidebarLayout::default().with_shown(all, false);
        let moved = layout.with_moved(TaskNav::Tags, today, false);
        let items = moved.items::<TaskNav>();
        assert_eq!(items[1], (TaskNav::Tags, true));
        assert_eq!(items[2], (today, true));
        assert!(items.contains(&(all, false)), "still hidden");
        let back = moved.with_moved(TaskNav::Tags, TaskNav::Lists, true);
        assert_eq!(back, layout, "back where it was");
        // Onto itself: no change.
        assert_eq!(layout.with_moved(today, today, true), layout);
        let notes = SidebarLayout::default().with_moved(NoteNav::Trash, NoteNav::Graph, false);
        assert_eq!(notes.shown::<NoteNav>(), [NoteNav::Home, NoteNav::Trash, NoteNav::Graph, NoteNav::Starred, NoteNav::Notebooks]);
    }

    /// The home page row is new: a sidebar arranged before it gets it at
    /// the top and keeps its own order.
    #[test]
    fn a_sidebar_saved_before_the_home_page_keeps_its_order() {
        let old: SidebarLayout = serde_json::from_str(r#"{"order":["tags","today","lists"],"hidden":["today"]}"#).unwrap();
        let items = old.items::<TaskNav>();
        assert_eq!(items[..4], [(TaskNav::Home, true), (TaskNav::Tags, true), (TaskNav::Smart(Smart::Today), false), (TaskNav::Lists, true)]);
    }

    #[test]
    fn new_tools_join_a_toolbar_nobody_changed() {
        let earlier = "style bold italic strikethrough code highlight bullets numbers checklist quote indent outdent link table code_block divider date";
        let saved = |tools: &str, version: u8| {
            let mut s = Settings { note_toolbar: tools.split(' ').map(String::from).collect(), toolbar_version: version, ..Settings::default() };
            update_toolbar(&mut s);
            assert_eq!(s.toolbar_version, TOOLBAR_VERSION);
            s.note_toolbar
        };
        assert_eq!(saved(earlier, 0), default_tools());
        // From the version before equations.
        let second = default_tools().join(" ").replace(" math", "");
        assert_eq!(saved(&second, 2), default_tools());
        assert_eq!(saved(&second, 3), second.split(' ').collect::<Vec<_>>());
        assert_eq!(saved("bold link", 0), ["bold", "link"]);
        let first = "style bold italic strikethrough code highlight clear_formatting format_painter bullets numbers checklist quote indent outdent link table code_block divider date";
        assert_eq!(saved(first, 1), default_tools());
        assert_eq!(saved("bold link", 1), ["bold", "link"]);
        // Taken out since.
        assert_eq!(saved(earlier, TOOLBAR_VERSION), earlier.split(' ').collect::<Vec<_>>());
        let old: Settings = serde_json::from_str(r#"{"zoom": 1.0}"#).unwrap();
        assert_eq!(old.toolbar_version, 0);
    }

    #[test]
    fn tool_lists_keep_order_and_drop_unknown_or_repeated_ids() {
        let ids = ["link", "bold", "sparkles", "bold", "table"].map(String::from);
        assert_eq!(tools(&ids), [Tool::Link, Tool::Bold, Tool::Table]);
        assert_eq!(tools(&default_tools()), crate::notes::format::Kind::Markdown.default_tools());
        assert!(Tool::ALL.len() <= 32, "ToolSet holds one bit per tool");
        let set = ToolSet::of(&[Tool::Bold, Tool::Math]);
        assert!(set.contains(Tool::Math) && !set.contains(Tool::Italic));
        assert!(set.complement().contains(Tool::Italic) && !set.complement().contains(Tool::Bold));
    }
}
