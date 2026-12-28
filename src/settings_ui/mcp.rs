//! Settings > MCP: whether AI assistants may connect, what each may do, and
//! how to add Magnetite to an assistant or take it out again.
//!
//! The permissions are enforced in `mcp::access`, on every call; this page
//! only edits them. The setup text is worked out once per visit (it reads
//! the program's path and the saved data folder) and kept in temp memory.

use std::path::Path;
use std::sync::Arc;

use eframe::egui::{self, RichText, Ui};

use super::controls::{action_row, button, choice, group, group_title, notice, row, switch_row, switch_row_if};
use crate::mcp::access::{Area, Perm};
use crate::mcp::activity::{self, Entry};
use crate::model::{McpSettings, PictureSize, PictureSource};
use crate::theme::Palette;

pub(super) const SETUP_ID: &str = "tempo.settings.mcp_setup";
pub(super) const CALLS_ID: &str = "tempo.settings.mcp_calls";
pub(super) const COPIED_ID: &str = "tempo.settings.mcp_copied";

/// How an assistant starts Magnetite's server, as each client writes it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Setup {
    /// The program's full path, if it could be found.
    exe: Option<String>,
    /// The path changes with every launch (macOS App Translocation).
    translocated: bool,
    /// The full data folder path, or None when the snippets use a placeholder.
    folder: Option<String>,
    claude_json: String,
    codex_toml: String,
    claude_code: String,
}

/// `magnetite mcp` for the data folder this window uses, named in full:
/// the assistant starts the server from its own working folder and with its
/// own environment, where a relative folder or `MAGNETITE_DIR` would mean
/// somewhere else.
fn server_args(root: &Path) -> Option<Vec<String>> {
    let root = std::path::absolute(root).ok().filter(|p| p.is_absolute())?;
    Some(vec!["mcp".to_owned(), "--data-dir".to_owned(), root.to_str()?.to_owned()])
}

const FOLDER_PLACEHOLDER: &str = "/full/path/to/data-folder";

impl Setup {
    pub(super) fn new(root: &Path) -> Self {
        let exe = std::env::current_exe().ok().and_then(|p| p.into_os_string().into_string().ok());
        match server_args(root) {
            Some(args) => Self::with(exe, &args, cfg!(windows)),
            None => {
                let args = ["mcp", "--data-dir", FOLDER_PLACEHOLDER].map(str::to_owned);
                Self { folder: None, ..Self::with(exe, &args, cfg!(windows)) }
            }
        }
    }

    /// `windows`: the command line is for PowerShell, not a Unix shell.
    fn with(exe: Option<String>, args: &[String], windows: bool) -> Self {
        let program = exe.clone().unwrap_or_else(|| "/full/path/to/magnetite".into());
        let json = |s: &str| serde_json::Value::from(s).to_string();
        let json_args: Vec<String> = args.iter().map(|a| json(a)).collect();
        let claude_json = format!(
            "{{\n  \"mcpServers\": {{\n    \"magnetite\": {{\n      \"command\": {},\n      \"args\": [{}]\n    }}\n  }}\n}}",
            json(&program),
            json_args.join(", ")
        );
        let toml_args: Vec<String> = args.iter().map(|a| toml(a)).collect();
        let codex_toml = format!("[mcp_servers.magnetite]\ncommand = {}\nargs = [{}]", toml(&program), toml_args.join(", "));
        let shell_args: Vec<String> = args.iter().map(|a| shell(a, windows)).collect();
        let claude_code = format!("claude mcp add --scope user magnetite -- {} {}", shell(&program, windows), shell_args.join(" "));
        let translocated = exe.as_deref().is_some_and(|p| p.contains("/AppTranslocation/"));
        Self { exe, translocated, folder: args.get(2).cloned(), claude_json, codex_toml, claude_code }
    }
}

/// A TOML basic string.
fn toml(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// One word for a Unix shell, or for PowerShell when `windows`, quoted
/// only when it needs it. Both quote literally: nothing inside expands.
fn shell(s: &str, windows: bool) -> String {
    // A backslash separates folders on Windows but escapes in a Unix shell.
    let safe = if windows { "\\/._-:" } else { "/._-+:@," };
    let plain = !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || safe.contains(c));
    if plain {
        s.to_owned()
    } else if windows {
        // PowerShell takes the typographic single quotes as quotes too.
        let mut out = String::from("'");
        for c in s.chars() {
            if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
                out.push(c);
            }
            out.push(c);
        }
        out.push('\'');
        out
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// The permissions taken together.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Level {
    LookOnly,
    Recommended,
    Everything,
    /// A mix of the user's own.
    Custom,
}

impl Level {
    const CHOICES: [Self; 3] = [Self::LookOnly, Self::Recommended, Self::Everything];

    fn label(self) -> &'static str {
        match self {
            Self::LookOnly => "Look only",
            Self::Recommended => "Recommended",
            Self::Everything => "Everything",
            Self::Custom => "Custom",
        }
    }

    fn allows(self, p: Perm, d: &McpSettings) -> bool {
        match self {
            Self::LookOnly => p == p.read() || p == Perm::NotesPictures,
            Self::Recommended | Self::Custom => p.allowed(d),
            Self::Everything => true,
        }
    }

    fn of(s: &McpSettings, d: &McpSettings) -> Self {
        Self::CHOICES.into_iter().find(|level| Perm::ALL.iter().all(|p| p.allowed(s) == level.allows(*p, d))).unwrap_or(Self::Custom)
    }

    fn set(self, s: &mut McpSettings, d: &McpSettings) {
        if self != Self::Custom {
            for p in Perm::ALL {
                *p.slot(s) = self.allows(p, d);
            }
        }
    }
}

/// The list of calls as last read, and when the file had changed.
#[derive(Default)]
pub(super) struct Calls {
    stamp: Option<(std::time::SystemTime, u64)>,
    entries: Vec<Entry>,
    /// Who called, with their last call: the latest first.
    who: Vec<(String, chrono::NaiveDateTime)>,
}

impl Calls {
    fn read(root: &Path) -> Self {
        // The stamp first: a call added in between is read again.
        let stamp = activity::stamp(root);
        let entries = activity::read(root);
        let mut who: Vec<(String, chrono::NaiveDateTime)> = Vec::new();
        for e in &entries {
            if !who.iter().any(|(name, _)| *name == e.who) {
                who.push((e.who.clone(), e.at));
            }
        }
        Self { stamp, entries, who }
    }
}

fn name(who: &str) -> &str {
    if who.is_empty() { "An assistant" } else { who }
}

/// What assistants did, and which ones there are. Returns why the list
/// couldn't be cleared.
fn activity(ui: &mut Ui, s: &mut McpSettings, d: &McpSettings, pal: &Palette, root: &Path) -> Option<String> {
    const SHOWN: usize = 200;
    let id = egui::Id::new(CALLS_ID);
    let kept = ui.data(|data| data.get_temp::<Arc<Calls>>(id)).filter(|c| c.stamp == activity::stamp(root));
    let calls = kept.unwrap_or_else(|| {
        let calls = Arc::new(Calls::read(root));
        ui.data_mut(|data| data.insert_temp(id, calls.clone()));
        calls
    });
    if s.enabled && s.activity {
        // Assistants add to it from outside the window.
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(2));
    }
    let mut failed = None;
    group(ui, "Activity", |ui| {
        let help = "What each assistant looked at or changed, and when. The list stays in your data folder, and assistants can't read it with Magnetite's tools.";
        switch_row(ui, "Keep a list of what assistants do", Some(help), &mut s.activity, d.activity);
        action_row(ui, "Clear the list", None, |ui| {
            let clear = ui.add_enabled_ui(!calls.entries.is_empty(), |ui| button(ui, "Clear")).inner;
            if clear.clicked() {
                failed = activity::clear(root).err().map(|e| format!("Couldn't clear the list: {e}"));
                // Drawn from the list just dropped: draw the page again.
                ui.ctx().request_repaint();
            }
            clear
        });
    });
    if calls.entries.is_empty() {
        notice(ui, if s.activity { "No assistant has used this folder yet." } else { "The list is off and empty." });
        return failed;
    }
    let today = crate::model::today();
    let when = |at| crate::history::when_label(at, today);
    let people: Vec<String> = calls.who.iter().take(8).map(|(who, at)| format!("{} ({})", name(who), when(*at))).collect();
    notice(ui, &format!("Last used by {}.", people.join(", ")));
    ui.add_space(4.0);
    let line = ui.text_style_height(&egui::TextStyle::Body);
    let rows = calls.entries.len().min(SHOWN);
    egui::ScrollArea::vertical().id_salt(CALLS_ID).max_height(240.0).min_scrolled_height(240.0).auto_shrink([false, true]).show_rows(ui, line, rows, |ui, range| {
        for e in &calls.entries[range] {
            let text = format!("{}  \u{b7}  {}  \u{b7}  {}", when(e.at), name(&e.who), e.what);
            let text = RichText::new(text).color(if e.failed { pal.warn } else { ui.visuals().text_color() });
            ui.add(egui::Label::new(text).truncate());
        }
    });
    failed
}

/// A folder being chosen in the system's dialog.
pub type Pick = Option<std::sync::mpsc::Receiver<crate::feeds::Picked>>;

/// Returns what went wrong in the folder chooser.
pub(super) fn page(ui: &mut Ui, s: &mut McpSettings, d: &McpSettings, pal: &Palette, root: &Path, pick: &mut Pick) -> Option<String> {
    let failed = take_pick(s, pick);
    let setup = ui.data(|data| data.get_temp::<Arc<Setup>>(egui::Id::new(SETUP_ID))).unwrap_or_else(|| {
        let setup = Arc::new(Setup::new(root));
        ui.data_mut(|data| data.insert_temp(egui::Id::new(SETUP_ID), setup.clone()));
        setup
    });
    group(ui, "AI assistants (MCP)", |ui| {
        let help = "All assistants connected to this folder share these permissions.";
        switch_row_if(ui, "Allow assistants", Some(help), &mut s.enabled, d.enabled, None);
    });
    if let Some(folder) = &setup.folder {
        code(ui, pal, "mcp.folder", folder);
    }
    let intro = if s.enabled {
        "Connected assistants can send what they read to their own services. Only enable access to data you want to share."
    } else {
        "Off: no assistant can connect to this folder. Other folders keep their own settings."
    };
    notice(ui, intro);

    ui.add_enabled_ui(s.enabled, |ui| {
        group(ui, "Permissions", |ui| {
            let help = "Look only: see tasks, events and notes, change nothing. Recommended: also add, change what keeps earlier versions, archive tasks and use the focus timer. \
                        Everything: also delete, change and archive events, and move notes. Below you can set each one yourself.";
            let mut level = Level::of(s, d);
            row(ui, "What assistants may do", Some(help), &mut level, Level::Recommended, |ui, v| choice(ui, v, &Level::CHOICES, Level::label));
            level.set(s, d);
        });
        for area in Area::ALL {
            group(ui, area.label(), |ui| {
                for p in Perm::ALL.into_iter().filter(|p| p.area() == area) {
                    let default = p.allowed(d);
                    // The rest of an area needs seeing it (access::check).
                    let read = p.read();
                    let blocked = (p != read && !read.allowed(s)).then(|| format!("Needs \u{201c}{}\u{201d}", read.label()));
                    switch_row_if(ui, p.label(), Some(p.help()), p.slot(s), default, blocked.as_deref());
                    if p == Perm::NotesPictures && s.notes_read && s.notes_pictures {
                        let help = "How large they are sent with a note. Larger ones show more detail and use more of the assistant's limits. \
                                    An assistant can also ask for one picture at full size.";
                        row(ui, "Picture size", Some(help), &mut s.picture_size, d.picture_size, |ui, v| choice(ui, v, &PictureSize::ALL, PictureSize::label));
                        let help = "Where assistants may look at pictures and copy them into your notes from. Anywhere: any folder on this computer, and \
                                    web addresses, which Magnetite then downloads from. This computer: any folder, nothing from the web. Picked folders: \
                                    only the folders below. Your notes folder always counts, and a web picture a note links to is never downloaded by itself.";
                        row(ui, "Pictures from", Some(help), &mut s.pictures_from, d.pictures_from, |ui, v| choice(ui, v, &PictureSource::ALL, PictureSource::label));
                        picture_folders(ui, s, pick);
                    }
                }
            });
        }
        notice(
            ui,
            "An assistant can only add, change or delete what it may see. \
             Recommended: assistants can see and add everything, and change what Magnetite keeps earlier versions of (tasks and notes), archive tasks and use the focus timer. \
             Deleting, changing and archiving events, and renaming or moving notes stay off. These limits cover Magnetite's own tools: an assistant that can also run commands \
             or edit files on this computer isn't held by them.",
        );
    });

    let failed = activity(ui, s, d, pal, root).or(failed);
    connect(ui, pal, &setup);
    failed
}

/// Put a folder that was just chosen on the list.
fn take_pick(s: &mut McpSettings, pick: &mut Pick) -> Option<String> {
    let picked = match pick.as_ref()?.try_recv() {
        Ok(picked) => picked,
        Err(std::sync::mpsc::TryRecvError::Empty) => return None,
        Err(_) => Err("The folder chooser closed unexpectedly".into()),
    };
    *pick = None;
    match picked.map(|folder| folder.map(|f| f.into_os_string().into_string())) {
        Ok(Some(Ok(folder))) => {
            if !s.picture_folders.contains(&folder) {
                s.picture_folders.push(folder);
            }
            None
        }
        Ok(Some(Err(_))) => Some("That folder's name can't be saved".into()),
        Ok(None) => None,
        Err(why) => Some(why),
    }
}

fn picture_folders(ui: &mut Ui, s: &mut McpSettings, pick: &mut Pick) {
    let help = if s.pictures_from == PictureSource::Folders {
        "Folders outside your notes, such as Downloads or Screenshots, where assistants can find pictures, look at them and add copies to your notes. \
         Folders inside them count too. Without any, assistants can't add pictures."
    } else {
        "Where assistants look first when you ask for a picture, besides your Pictures, Downloads and Desktop folders."
    };
    action_row(ui, "Picture folders", Some(help), |ui| {
        let choosing = pick.is_some();
        let add = ui.add_enabled_ui(!choosing, |ui| button(ui, if choosing { "Choosing\u{2026}" } else { "Add folder\u{2026}" })).inner;
        if add.clicked() {
            *pick = Some(crate::feeds::start_pick(ui.ctx().clone(), crate::feeds::PickKind::Folder));
        }
        add
    });
    let mut gone = None;
    for (i, folder) in s.picture_folders.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if button(ui, "Remove").on_hover_text("Assistants can no longer use this folder. The folder stays as it is.").clicked() {
                    gone = Some(i);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| ui.add(egui::Label::new(folder.as_str()).truncate()).on_hover_text(folder));
            });
        });
        ui.add_space(4.0);
    }
    if let Some(i) = gone {
        s.picture_folders.remove(i);
    }
}

fn connect(ui: &mut Ui, pal: &Palette, setup: &Setup) {
    group_title(ui, "Add or remove an assistant", None);
    notice(ui, "Turn on Allow assistants for this folder before connecting. The assistant needs access to the program and data folder on this computer.");
    match &setup.exe {
        Some(exe) => {
            ui.label("Program to run");
            code(ui, pal, "mcp.exe", exe);
        }
        None => {
            ui.colored_label(pal.warn, "Magnetite couldn't find its own program file. Use its full path in place of /full/path/to/magnetite.");
        }
    }
    if setup.folder.is_none() {
        ui.colored_label(
            pal.warn,
            format!("Magnetite couldn't find the full path of its data folder. Use it in place of {FOLDER_PLACEHOLDER}."),
        );
    }
    if cfg!(target_os = "macos") && setup.translocated {
        ui.colored_label(
            pal.warn,
            "macOS runs this copy from a temporary place that changes at every launch. Move Magnetite to Applications, open it from \
             there, and come back to this page.",
        );
    }
    let mac = cfg!(target_os = "macos");
    let windows = cfg!(windows);

    client(ui, "Claude Desktop", |ui| {
        ui.label("Open Settings > Developer > Edit Config. Use the full JSON only for an empty file. If it already has settings, merge the mcpServers field. Inside an existing mcpServers object, add or update only magnetite.");
        code(ui, pal, "mcp.claude", &setup.claude_json);
        let file = if mac {
            "~/Library/Application Support/Claude/claude_desktop_config.json"
        } else if windows {
            "%APPDATA%\\Claude\\claude_desktop_config.json"
        } else {
            "~/.config/Claude/claude_desktop_config.json"
        };
        notice(ui, &format!("Save, fully quit Claude and reopen it. The default file is {file}."));
        ui.label(RichText::new("To remove").strong());
        ui.label("Delete the \"magnetite\" entry from \"mcpServers\", save, and restart Claude.");
    });

    client(ui, "ChatGPT desktop and Codex", |ui| {
        let file = if windows { "%USERPROFILE%\\.codex\\config.toml" } else { "~/.codex/config.toml" };
        ui.label("In ChatGPT desktop, open Settings > MCP servers > Add server. Name it magnetite and choose STDIO. Use the program above and add these arguments separately, in order.");
        code(ui, pal, "mcp.arg.server", "mcp");
        code(ui, pal, "mcp.arg.flag", "--data-dir");
        code(ui, pal, "mcp.arg.folder", setup.folder.as_deref().unwrap_or(FOLDER_PLACEHOLDER));
        ui.label("Save and select Restart. ChatGPT on the web cannot launch this program.");
        ui.label(RichText::new("Or edit the shared configuration").strong());
        ui.label(format!("The default is {file}. If the client sets CODEX_HOME, use config.toml there. Add the section once or update the existing one. Restart the client."));
        code(ui, pal, "mcp.codex", &setup.codex_toml);
        ui.label("In Codex, check with codex mcp get magnetite. To pause, set enabled = false inside the section.");
        ui.label(RichText::new("To remove").strong());
        ui.label("Remove the server in the app or delete its [mcp_servers.magnetite] section. Keep other sections and restart affected clients. For a Codex user entry, you can also run this command.");
        code(ui, pal, "mcp.codex_remove", "codex mcp remove magnetite");
    });

    client(ui, "Claude Code", |ui| {
        ui.label("This adds Magnetite to all your projects. Remove an existing user entry before adding it again. For this project only, use --scope local for both add and remove.");
        ui.label(if windows { "Run in PowerShell" } else { "Run in a terminal" });
        code(ui, pal, "mcp.claude_code", &setup.claude_code);
        ui.label("Check with claude mcp get magnetite and /mcp in Claude Code.");
        ui.label(RichText::new("To remove").strong());
        code(ui, pal, "mcp.claude_code_remove", "claude mcp remove --scope user magnetite");
    });
    notice(
        ui,
        "Test with a task or note you recognize. If you move the program or switch folders, update the assistant’s entry. \
         To stop sharing the old folder, turn off Allow assistants there before switching. Removing an entry leaves your data intact.",
    );
}

fn client(ui: &mut Ui, name: &str, body: impl FnOnce(&mut Ui)) {
    egui::CollapsingHeader::new(name).id_salt(("mcp.client", name)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        body(ui);
        ui.add_space(4.0);
    });
}

/// Text to paste somewhere, selectable, with a Copy button in its corner.
fn code(ui: &mut Ui, pal: &Palette, id: &str, text: &str) {
    const COPY_W: f32 = 56.0;
    let frame = egui::Frame::new()
        .fill(pal.card)
        .stroke(egui::Stroke::new(1.0, pal.border))
        .corner_radius(6)
        .inner_margin(egui::Margin { left: 8, right: COPY_W as i8 + 8, top: 6, bottom: 6 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Long lines scroll rather than wrap, so code reads as it pastes.
            egui::ScrollArea::horizontal().id_salt(id).auto_shrink([false, true]).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(text).monospace()).selectable(true).extend())
            });
        });
    let r = frame.response.rect;
    let at = egui::Rect::from_min_size(egui::pos2(r.right() - COPY_W - 4.0, r.top() + 4.0), egui::vec2(COPY_W, 20.0));
    // "Copied" for a moment after a click; one entry for the whole page.
    let copied = egui::Id::new(COPIED_ID);
    let now = ui.input(|i| i.time);
    let just = ui.data(|d| d.get_temp::<(egui::Id, f64)>(copied)).is_some_and(|(which, t)| which == ui.id().with(id) && now - t < 1.5);
    let label = if just { "Copied" } else { "Copy" };
    // A child of its own: placing the button must not move what follows.
    let mut corner = ui.new_child(egui::UiBuilder::new().max_rect(at).layout(egui::Layout::right_to_left(egui::Align::Min)));
    if corner.add(egui::Button::new(RichText::new(label).small())).on_hover_text("Copy to the clipboard").clicked() {
        ui.ctx().copy_text(text.to_owned());
        ui.data_mut(|d| d.insert_temp(copied, (ui.id().with(id), now)));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(1600));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn snippets_name_the_program_and_stay_valid_for_any_path() {
        let s = Setup::with(Some("/Applications/Magnetite.app/Contents/MacOS/magnetite".into()), &args(&["mcp"]), false);
        let parsed: serde_json::Value = serde_json::from_str(&s.claude_json).unwrap();
        assert_eq!(parsed["mcpServers"]["magnetite"]["command"], "/Applications/Magnetite.app/Contents/MacOS/magnetite");
        assert_eq!(parsed["mcpServers"]["magnetite"]["args"], serde_json::json!(["mcp"]));
        assert_eq!(s.codex_toml, "[mcp_servers.magnetite]\ncommand = \"/Applications/Magnetite.app/Contents/MacOS/magnetite\"\nargs = [\"mcp\"]");
        assert_eq!(s.claude_code, "claude mcp add --scope user magnetite -- /Applications/Magnetite.app/Contents/MacOS/magnetite mcp");
        assert!(!s.translocated);

        // Quotes, backslashes and spaces survive in every form.
        let odd = r#"C:\Program Files\Mag "netite"\it's.exe"#;
        let s = Setup::with(Some(odd.into()), &args(&["mcp", "--data-dir", "/tmp/my data"]), false);
        let parsed: serde_json::Value = serde_json::from_str(&s.claude_json).unwrap();
        assert_eq!(parsed["mcpServers"]["magnetite"]["command"], odd);
        assert_eq!(parsed["mcpServers"]["magnetite"]["args"], serde_json::json!(["mcp", "--data-dir", "/tmp/my data"]));
        assert!(s.codex_toml.contains(r#"command = "C:\\Program Files\\Mag \"netite\"\\it's.exe""#), "{}", s.codex_toml);
        assert!(s.codex_toml.ends_with(r#"args = ["mcp", "--data-dir", "/tmp/my data"]"#));
        assert!(s.claude_code.ends_with(r#"-- 'C:\Program Files\Mag "netite"\it'\''s.exe' mcp --data-dir '/tmp/my data'"#), "{}", s.claude_code);
        // PowerShell expands $ and ` inside double quotes, never in single.
        let s = Setup::with(Some(r"C:\Apps\magnetite.exe".into()), &args(&["mcp", "--data-dir", r"C:\Data\$project's"]), true);
        assert!(s.claude_code.ends_with(r"-- C:\Apps\magnetite.exe mcp --data-dir 'C:\Data\$project''s'"), "{}", s.claude_code);
        assert_eq!(shell("a`b", true), "'a`b'");
        assert_eq!(shell("@list", true), "'@list'");
        assert_eq!(shell("it\u{2019}s", true), "'it\u{2019}\u{2019}s'");
        assert_eq!(toml("a\nb\u{7f}"), "\"a\\u000Ab\\u007F\"");
    }

    #[test]
    fn a_level_sets_every_permission_and_is_told_from_them() {
        let d = McpSettings::default();
        let mut s = d.clone();
        assert_eq!(Level::of(&s, &d), Level::Recommended);
        for level in Level::CHOICES {
            level.set(&mut s, &d);
            assert_eq!(Level::of(&s, &d), level);
        }
        assert!(Perm::ALL.iter().all(|p| p.allowed(&s)));
        Level::LookOnly.set(&mut s, &d);
        assert!(s.notes_read && s.notes_pictures && !s.notes_add && !s.tasks_add && !s.calendar_change);
        s.tasks_add = true;
        assert_eq!(Level::of(&s, &d), Level::Custom);
        Level::Custom.set(&mut s, &d);
        assert!(s.tasks_add && !s.notes_add, "a mix of one's own is left alone");
    }

    #[test]
    fn a_missing_or_moving_program_is_called_out() {
        let s = Setup::with(None, &args(&["mcp"]), false);
        assert!(s.claude_json.contains("/full/path/to/magnetite") && s.exe.is_none());
        let s = Setup::with(Some("/private/var/folders/x/AppTranslocation/1234/d/Magnetite.app/Contents/MacOS/magnetite".into()), &args(&["mcp"]), false);
        assert!(s.translocated);
    }

    #[test]
    fn the_window_s_folder_is_always_named_in_full() {
        // Even the saved folder: the assistant's environment may name another.
        let plain = std::env::temp_dir().join("Magnetite");
        let whole = std::path::absolute(&plain).unwrap().display().to_string();
        assert_eq!(super::server_args(&plain).unwrap(), ["mcp", "--data-dir", whole.as_str()]);
        // No full path, no guess: a placeholder and a warning.
        assert_eq!(super::server_args(Path::new("")), None);
        let unknown = Setup::new(Path::new(""));
        assert!(unknown.folder.is_none() && unknown.claude_json.contains(FOLDER_PLACEHOLDER), "{}", unknown.claude_json);
        // A folder given relative to where Magnetite started, in full.
        let relative = Setup::new(Path::new("some/data"));
        let whole = std::env::current_dir().unwrap().join("some").join("data").display().to_string();
        assert!(relative.claude_json.contains(&serde_json::Value::from(whole).to_string()), "{}", relative.claude_json);
    }
}
