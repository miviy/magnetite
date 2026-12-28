//! What assistants did, for Settings > AI assistants: a line for each call,
//! kept in the data folder and shown to nobody but the user. The server
//! writes it, whether the window is open or not.
//!
//! It says which note was read, not what was in it. The oldest lines go once
//! there are more than enough.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const FILE: &str = ".magnetite-mcp-activity.jsonl";
/// The file is cut to its newest half once it is larger than this.
const MOST_BYTES: u64 = 256 * 1024;
const MOST_CHARS: usize = 120;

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
    if tool == "agenda" {
        return "Looked at the agenda".into();
    }
    let field = |name: &str| match args.get(name) {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(Value::Number(n)) => Some(format!("#{n}")),
        _ => None,
    };
    let action = field("action").unwrap_or_default();
    let changes = super::access::changes(tool, &action);
    let first = |text: &String| short(text.lines().next().unwrap_or_default().trim_end_matches(':'));
    match outcome {
        // The answer to a change starts with what was done.
        Ok(said) if changes => first(said),
        _ => {
            let several = args.get("items").and_then(Value::as_array).map(|i| format!("{} items", i.len()));
            let on = ["path", "query", "trash", "id", "title", "list", "calendar"].into_iter().find_map(field).or(several);
            let on = on.map(|on| format!(": {on}")).unwrap_or_default();
            let why = match outcome {
                Err(why) => format!(" ({})", first(why)),
                Ok(_) => String::new(),
            };
            short(&format!("{}, {}{on}{why}", capital(tool), action.replace('_', " ")))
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

fn append(path: &Path, entry: &Entry) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // Never through a link that something put there.
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_file()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    let mut file = options.open(path)?;
    file.write_all(&line)?;
    if file.metadata()?.len() > MOST_BYTES {
        drop(file);
        let kept = tail(path, MOST_BYTES / 2)?;
        crate::storage::atomic_write(path, &kept)?;
    }
    Ok(())
}

/// The last whole lines of the file, at most `bytes` of them.
fn tail(path: &Path, bytes: u64) -> io::Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    let from = len.saturating_sub(bytes);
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
    let bytes = tail(&root.join(FILE), MOST_BYTES).unwrap_or_default();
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
    match fs::remove_file(root.join(FILE)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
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
        assert_eq!(say("agenda", json!({"days": 1}), ok("Secret")), "Looked at the agenda");
        assert_eq!(say("notes", json!({"action": "read", "path": "Diary"}), ok("Diary.md\nSecret")), "Notes, read: Diary");
        assert_eq!(say("notes", json!({"action": "read", "items": ["a", "b"]}), ok("x")), "Notes, read: 2 items");
        assert_eq!(say("tasks", json!({"action": "add", "title": "Essay"}), ok("Added #4 Essay \u{b7} Inbox\n")), "Added #4 Essay \u{b7} Inbox");
        assert_eq!(say("tasks", json!({"action": "delete", "id": 4}), Err("No task #4\nx".into())), "Tasks, delete: #4 (No task #4)");
        assert_eq!(say("tasks", json!({"action": "add", "items": ["a", "b"]}), ok("Added 2 tasks:\n#1 a")), "Added 2 tasks");
        assert_eq!(say("nope", json!(null), Err("Unknown tool nope".into())), "Nope,  (Unknown tool nope)");
        assert_eq!(say("", json!({}), Err("x".into())), ",  (x)");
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
        assert!(read(&root).is_empty() && stamp(&root).is_none());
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
