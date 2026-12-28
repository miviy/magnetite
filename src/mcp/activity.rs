//! What assistants did, for Settings > AI assistants: a line for each call,
//! kept in the data folder and shown to nobody but the user. The server
//! writes it, whether the window is open or not.
//!
//! It says which note was read, not what was in it. The oldest lines go once
//! there are more than enough.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const FILE: &str = ".magnetite-mcp-activity.jsonl";
/// The file is cut to its newest half once it is larger than this.
const MOST_BYTES: u64 = 256 * 1024;
const MOST_CHARS: usize = 200;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub at: NaiveDateTime,
    /// The name the assistant's app gives itself; empty when it gave none.
    pub who: String,
    pub what: String,
    /// It was refused, or failed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub failed: bool,
}

/// One line of text, cut short: names come from other programs.
pub(super) fn short(text: &str) -> String {
    let line: String = text.trim().chars().map(|c| if c.is_control() { ' ' } else { c }).take(MOST_CHARS + 1).collect();
    crate::widgets::ellipsize(line.trim(), MOST_CHARS)
}

/// What a call did, in words.
fn describe(tool: &str, args: &Value, outcome: &Result<String, String>) -> String {
    let field = |from: &Value, name: &str| match from.get(name) {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(Value::Number(n)) => Some(format!("#{n}")),
        _ => None,
    };
    let on = |from: &Value| ["path", "query", "trash", "id", "title", "list", "calendar"].into_iter().find_map(|name| field(from, name));
    let action = field(args, "action").unwrap_or_default();
    let first = |text: &str| short(text.lines().next().unwrap_or_default().trim_end_matches(':'));
    let items = args.get("items").and_then(Value::as_array).filter(|i| i.len() > 1);
    // The answer to a change starts with what was done, and for several tasks
    // or events has a line for each. A note's can go on with its text.
    match (outcome, items) {
        (Ok(said), None) if super::access::changes(tool, &action) => return first(said),
        (Ok(said), Some(_)) if super::access::changes(tool, &action) && tool != "notes" => {
            return short(&said.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("; ").replace(":;", ":"));
        }
        _ => {}
    }
    let on = match items {
        Some(items) => {
            let names: Vec<String> = items.iter().filter_map(|i| match i {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(format!("#{n}")),
                _ => on(i),
            }).collect();
            let names = if names.is_empty() { String::new() } else { format!(" ({})", names.join(", ")) };
            // Room for why it failed.
            format!(": {} items{}", items.len(), crate::widgets::ellipsize(&names, MOST_CHARS / 2))
        }
        None => on(args).map(|on| format!(": {}", crate::widgets::ellipsize(&on, MOST_CHARS / 2))).unwrap_or_default(),
    };
    let did = match tool {
        "agenda" => "Agenda".to_owned(),
        _ => format!("{}, {}{on}", capital(tool), action.replace('_', " ")),
    };
    match outcome {
        Ok(_) => short(&did),
        // After the items that went well comes the one that didn't.
        Err(why) => {
            let line = items.and_then(|_| why.lines().find(|l| l.starts_with("Item "))).unwrap_or(why);
            short(&format!("{did}. Failed: {}", first(line)))
        }
    }
}

fn capital(name: &str) -> String {
    let mut chars = name.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// Add a call to the list. A list that can't be written never holds one up.
pub(super) fn note(root: &Path, who: &str, tool: &str, args: &Value, outcome: &Result<String, String>) {
    let entry = Entry { at: crate::model::now(), who: short(who), what: describe(tool, args, outcome), failed: outcome.is_err() };
    let _ = append(&root.join(FILE), &entry);
}

/// The file, alone with it: every assistant has a server of its own, and the
/// window clears it. It is changed in place, since a file put in its place
/// would lose what another server adds to this one.
fn open(path: &Path, create: bool) -> io::Result<File> {
    // Never through a link that something put there.
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_file()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut options = OpenOptions::new();
    options.create(create).read(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(path)?;
    // Some network drives have no locks: better a list that can lose a line.
    let _ = file.lock();
    Ok(file)
}

fn append(path: &Path, entry: &Entry) -> io::Result<()> {
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    let mut file = open(path, true)?;
    let len = file.seek(SeekFrom::End(0))?;
    if len + line.len() as u64 > MOST_BYTES {
        let mut kept = tail(&mut file, MOST_BYTES / 2)?;
        kept.append(&mut line);
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        line = kept;
    }
    file.write_all(&line)
}

/// The last whole lines of the file, at most `bytes` of them.
fn tail(file: &mut File, bytes: u64) -> io::Result<Vec<u8>> {
    let from = file.metadata()?.len().saturating_sub(bytes);
    file.seek(SeekFrom::Start(from))?;
    let mut out = Vec::new();
    file.take(bytes).read_to_end(&mut out)?;
    if from > 0 {
        let cut = out.iter().position(|b| *b == b'\n').map_or(out.len(), |i| i + 1);
        out.drain(..cut);
    }
    Ok(out)
}

/// The calls on the list, newest first. No file is an empty list.
pub fn read(root: &Path) -> Vec<Entry> {
    let bytes = open(&root.join(FILE), false).and_then(|mut file| tail(&mut file, MOST_BYTES)).unwrap_or_default();
    let mut all: Vec<Entry> = bytes.split(|b| *b == b'\n').filter_map(|line| serde_json::from_slice(line).ok()).collect();
    all.reverse();
    all
}

/// When the list last changed, to read it again only then.
pub fn stamp(root: &Path) -> Option<(std::time::SystemTime, u64)> {
    let meta = fs::metadata(root.join(FILE)).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

pub fn clear(root: &Path) -> io::Result<()> {
    match open(&root.join(FILE), false) {
        Ok(file) => file.set_len(0),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn folder(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("magnetite-activity-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn a_call_is_told_in_words_without_what_was_read() {
        let ok = |t: &str| Ok(t.to_owned());
        let say = |tool: &str, args: Value, outcome: Result<String, String>| describe(tool, &args, &outcome);
        assert_eq!(say("agenda", json!({"days": 1}), ok("Secret")), "Agenda");
        assert_eq!(say("agenda", json!({}), Err("Not allowed: see tasks".into())), "Agenda. Failed: Not allowed: see tasks");
        assert_eq!(say("notes", json!({"action": "read", "path": "Diary"}), ok("Diary.md\nSecret")), "Notes, read: Diary");
        assert_eq!(say("notes", json!({"action": "read", "items": ["a", {"path": "b"}]}), ok("x")), "Notes, read: 2 items (a, b)");
        assert_eq!(say("tasks", json!({"action": "add", "title": "Essay"}), ok("Added #4 Essay \u{b7} Inbox\n")), "Added #4 Essay \u{b7} Inbox");
        assert_eq!(say("tasks", json!({"action": "delete", "id": 4}), Err("No task #4\nx".into())), "Tasks, delete: #4. Failed: No task #4");
        assert_eq!(say("tasks", json!({"action": "add", "items": ["a", "b"]}), ok("Added 2 tasks:\n#1 a\n#2 b")), "Added 2 tasks: #1 a; #2 b");
        assert_eq!(say("tasks", json!({"action": "delete", "items": [1, 2]}), Err("Item 2: No task #2".into())), "Tasks, delete: 2 items (#1, #2). Failed: Item 2: No task #2");
        // Several notes: all of them, and the one that went wrong.
        let two = |action: &str| json!({"action": action, "items": [{"path": "A"}, {"path": "B"}]});
        assert_eq!(say("notes", two("delete"), ok("Moved A.md to the trash\nMoved B.md to the trash")), "Notes, delete: 2 items (A, B)");
        let failed = "Created A.md\nItem 2: B.md already exists\nItem 1 is done, so don't repeat it.";
        assert_eq!(say("notes", two("create"), Err(failed.into())), "Notes, create: 2 items (A, B). Failed: Item 2: B.md already exists");
        assert_eq!(say("nope", json!(null), Err("Unknown tool nope".into())), "Nope, . Failed: Unknown tool nope");
        assert!(say("notes", json!({"action": "search", "query": "x\ny".repeat(300)}), ok("")).chars().count() <= MOST_CHARS + 1);
    }

    #[test]
    fn the_newest_calls_are_kept() {
        let root = folder("trim");
        assert!(read(&root).is_empty());
        let long = "x".repeat(100);
        for i in 0..2_500 {
            note(&root, "Claude", "notes", &json!({"action": "read", "path": format!("{i} {long}")}), &Ok(String::new()));
        }
        let all = read(&root);
        assert!(all[0].what.starts_with("Notes, read: 2499 ") && all[1].what.starts_with("Notes, read: 2498 "));
        assert!(all.len() < 2_500 && all.len() > 500, "{}", all.len());
        assert!(fs::metadata(root.join(FILE)).unwrap().len() <= MOST_BYTES);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(root.join(FILE)).unwrap().permissions().mode() & 0o077, 0, "only the user reads it");
        }
        clear(&root).unwrap();
        clear(&root).unwrap();
        assert!(read(&root).is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn servers_that_write_at_once_lose_nothing() {
        let root = folder("many");
        std::thread::scope(|scope| {
            for who in 0..4 {
                let root = &root;
                scope.spawn(move || {
                    for i in 0..200 {
                        note(root, &format!("{who}"), "notes", &json!({"action": "read", "path": format!("{i}")}), &Ok(String::new()));
                    }
                });
            }
        });
        assert_eq!(read(&root).len(), 800);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_its_place_is_left_alone() {
        let root = folder("link");
        fs::write(root.join("other"), "mine").unwrap();
        std::os::unix::fs::symlink(root.join("other"), root.join(FILE)).unwrap();
        note(&root, "Claude", "agenda", &json!({}), &Ok(String::new()));
        assert_eq!(fs::read_to_string(root.join("other")).unwrap(), "mine");
        fs::remove_dir_all(root).unwrap();
    }
}
