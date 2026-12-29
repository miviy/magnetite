//! What a server does once Magnetite was updated under it. An assistant's app
//! starts `magnetite mcp` once and keeps it for days, so after an update the
//! old program would go on running, and an open window of the new version
//! refuses it. Instead, it hands each request to the program that is now
//! where it was started from: that one runs for the one request, checks
//! permissions and picks the writer like any other server, and ends.
//!
//! Only that place is ever started, which is what the assistant's own setup
//! names. Nothing in the data folder says what to start: it can be synced or
//! shared.

use std::cell::RefCell;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Map, Value};

/// How long the new program may take to say it is there.
const START: Duration = Duration::from_secs(15);
/// How long one that didn't is left alone, unless it is replaced again.
const REST: Duration = Duration::from_secs(60);
/// How long to wait for its answer. It isn't stopped then: a change is never
/// left halfway.
const ANSWER: Duration = Duration::from_secs(600);
const READY: &str = "magnetite-ready";
const TOOLS: &str = "magnetite-tools";

/// The program this server was started as.
pub struct Program {
    pub path: PathBuf,
    stamp: Option<Stamp>,
}

/// Tells the file at a path from another put there since.
#[derive(PartialEq)]
pub struct Stamp(u64, Option<SystemTime>, u64);

impl Stamp {
    /// Of the file itself, also when the path is a link to it.
    pub fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        #[cfg(unix)]
        let id = std::os::unix::fs::MetadataExt::ino(&meta);
        #[cfg(not(unix))]
        let id = 0;
        Some(Self(meta.len(), meta.modified().ok(), id))
    }
}

/// What the new program answered.
#[derive(Debug)]
pub struct Handed {
    /// `None`: it took the request and ended without an answer.
    pub reply: Option<Value>,
    /// The tools it offers, if asked for.
    pub tools: Option<Value>,
}

/// Why a program never got the request.
#[derive(Debug, PartialEq)]
pub enum NotReady {
    /// It can't be run, or ended first: perhaps it may not serve the folder.
    Ended,
    /// It runs, but said nothing for as long as `START`.
    Silent,
}

/// Noted when the server starts: later the path may lead to another file.
pub fn started() -> &'static Program {
    static STARTED: OnceLock<Program> = OnceLock::new();
    STARTED.get_or_init(|| {
        let exe = std::env::current_exe().unwrap_or_default();
        let path = std::env::args_os().next().and_then(|name| as_named(Path::new(&name), &exe, std::env::var_os("PATH"))).unwrap_or(exe);
        Program { stamp: Stamp::of(&path), path }
    })
}

/// Where `exe` was started from as `name`. That can be a link, which an
/// update points at another file while `exe` stays as it is.
fn as_named(name: &Path, exe: &Path, search: Option<OsString>) -> Option<PathBuf> {
    let exe = std::fs::canonicalize(exe).ok()?;
    let leads_there = |path: &PathBuf| path.is_absolute() && std::fs::canonicalize(path).is_ok_and(|p| p == exe);
    if name.components().count() > 1 {
        return std::path::absolute(name).ok().filter(leads_there);
    }
    std::env::split_paths(&search?).map(|dir| dir.join(name)).find(leads_there)
}

impl Program {
    /// Whether another file is there now, or none: a new version can also be
    /// put elsewhere and the old one deleted.
    pub fn replaced(&self) -> bool {
        self.stamp.is_some() && Stamp::of(&self.path) != self.stamp
    }

    /// The tools the program that is there now offers for the data folder at
    /// `root`, for a client that isn't asking. It is started again only once
    /// it or the settings changed.
    pub fn tools(&self, root: &Path) -> Value {
        thread_local!(static KNOWN: RefCell<Option<([Option<Stamp>; 2], Value)>> = const { RefCell::new(None) });
        let now = [Stamp::of(&self.path), Stamp::of(&crate::storage::Storage::new(root.to_owned()).settings_path())];
        if let Some(tools) = KNOWN.with_borrow(|k| k.as_ref().filter(|(of, _)| *of == now).map(|(_, tools)| tools.clone())) {
            return tools;
        }
        let ask = Map::from_iter([("jsonrpc".into(), "2.0".into()), ("id".into(), TOOLS.into()), ("method".into(), "tools/list".into())]);
        let tools = match self.hand(root, None, &ask) {
            Ok(Handed { tools: Some(tools), .. }) => tools,
            // Off, until the settings change.
            Err(NotReady::Ended) if super::bridge::may_serve(root).is_err() => json!([]),
            // It may be half installed or slow: ask again.
            _ => return json!([]),
        };
        KNOWN.set(Some((now, tools.clone())));
        tools
    }

    /// Let the program that is there now answer `msg` for the data folder at
    /// `root`. `hello` is how the client shook hands, if it did.
    pub fn hand(&self, root: &Path, hello: Option<&Map<String, Value>>, msg: &Map<String, Value>) -> Result<Handed, NotReady> {
        thread_local!(static SILENT: RefCell<Option<(Option<Stamp>, Instant)>> = const { RefCell::new(None) });
        let now = Stamp::of(&self.path);
        if SILENT.with_borrow(|s| s.as_ref().is_some_and(|(which, when)| *which == now && when.elapsed() < REST)) {
            return Err(NotReady::Silent);
        }
        let handed = ask(&self.path, &["mcp".into(), "--data-dir".into(), root.into()], (START, ANSWER), hello, msg);
        if matches!(handed, Err(NotReady::Silent)) {
            SILENT.set(Some((now, Instant::now())));
        }
        handed
    }
}

fn ask(program: &Path, args: &[OsString], (start, answer_within): (Duration, Duration), hello: Option<&Map<String, Value>>, msg: &Map<String, Value>) -> Result<Handed, NotReady> {
    use NotReady::{Ended, Silent};
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::piped()).stdout(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = Running(command.spawn().map_err(|_| Ended)?, true);
    let (stdin, stdout) = (child.0.stdin.take().ok_or(Ended)?, child.0.stdout.take().ok_or(Ended)?);
    let (tx, answers) = mpsc::channel();
    std::thread::Builder::new()
        .name("mcp-handover".into())
        .spawn(move || {
            for line in BufReader::new(stdout).split(b'\n') {
                let Ok(line) = line else { return };
                let Ok(answer) = serde_json::from_slice::<Value>(&line) else { continue };
                if tx.send(answer).is_err() {
                    return;
                }
            }
        })
        .map_err(|_| Ended)?;
    // Writing can wait for as long as the program doesn't read, so that has
    // a thread too. Its end closes the program's stdin.
    let (to_send, lines) = mpsc::channel::<String>();
    std::thread::Builder::new()
        .name("mcp-handover".into())
        .spawn(move || {
            let mut stdin = stdin;
            for line in lines {
                if stdin.write_all(line.as_bytes()).and_then(|()| stdin.flush()).is_err() {
                    return;
                }
            }
        })
        .map_err(|_| Ended)?;
    // An error means that it reads no more: then no answer comes either.
    let send = |msg: &Value| drop(to_send.send(format!("{msg}\n")));
    if let Some(hello) = hello {
        send(&Value::Object(hello.clone()));
    }
    send(&json!({"jsonrpc": "2.0", "id": READY, "method": "ping"}));
    let deadline = Instant::now() + start;
    loop {
        let answer = answers.recv_timeout(deadline.saturating_duration_since(Instant::now())).map_err(|e| if e == mpsc::RecvTimeoutError::Timeout { Silent } else { Ended })?;
        if answer["id"] == READY {
            answer.get("result").ok_or(Ended)?;
            break;
        }
    }
    // From here the request may be carried out, so nobody else may do it.
    send(&Value::Object(msg.clone()));
    if hello.is_some() {
        send(&json!({"jsonrpc": "2.0", "id": TOOLS, "method": "tools/list"}));
    }
    let mut handed = Handed { reply: None, tools: None };
    let mut deadline = Instant::now() + answer_within;
    let own = msg.get("id").is_some_and(|id| id == TOOLS);
    while (handed.reply.is_none() && !own) || ((own || hello.is_some()) && handed.tools.is_none()) {
        let Ok(mut answer) = answers.recv_timeout(deadline.saturating_duration_since(Instant::now())) else { break };
        if answer["id"] == TOOLS {
            handed.tools = Some(answer.pointer_mut("/result/tools").map_or(Value::Null, Value::take));
        } else if answer.get("id").is_some() && answer.get("id") == msg.get("id") {
            handed.reply = Some(answer);
            deadline = Instant::now() + start;
        }
    }
    handed.tools = handed.tools.filter(|tools| !tools.is_null());
    if handed.reply.is_none() && !own {
        child.1 = false;
    }
    Ok(handed)
}

/// The program, and whether to stop it if it still runs when nobody waits
/// for it anymore: not while it may be busy with a change. It has saved and
/// noted what it did before it answers.
struct Running(Child, bool);

impl Drop for Running {
    fn drop(&mut self) {
        if self.1 && !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_put_in_place_of_another_is_noticed() {
        let dir = std::env::temp_dir().join(format!("magnetite-handover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("magnetite");
        std::fs::write(&path, "old").unwrap();
        let program = Program { stamp: Stamp::of(&path), path: path.clone() };
        assert!(!program.replaced());
        std::fs::write(dir.join("new"), "newer").unwrap();
        std::fs::rename(dir.join("new"), &path).unwrap();
        assert!(program.replaced());
        // Deleted: this version is over, and nothing takes the request.
        std::fs::remove_file(&path).unwrap();
        assert!(program.replaced());
        assert_eq!(program.hand(&dir, None, &Map::new()).unwrap_err(), NotReady::Ended);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_pointed_at_another_program_is_noticed() {
        let dir = std::env::temp_dir().join(format!("magnetite-handover-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (old, new, link) = (dir.join("old"), dir.join("new"), dir.join("magnetite"));
        std::fs::write(&old, "old").unwrap();
        std::fs::write(&new, "newer").unwrap();
        std::os::unix::fs::symlink(&old, &link).unwrap();
        assert_eq!(as_named(&link, &old, None), Some(link.clone()));
        assert_eq!(as_named(Path::new("magnetite"), &old, Some(dir.clone().into())), Some(link.clone()));
        // Whatever else the name leads to isn't this program.
        assert_eq!(as_named(&link, &new, None), None);
        assert_eq!(as_named(Path::new("magnetite"), &new, Some(dir.clone().into())), None);
        let program = Program { stamp: Stamp::of(&link), path: link.clone() };
        assert!(!program.replaced());
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&new, &link).unwrap();
        assert!(program.replaced());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_request_goes_to_the_new_program_once() {
        let request = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call"});
        let hello = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize"});
        let ask = |script: &str| ask(Path::new("/bin/sh"), &["-c".into(), script.into()], (Duration::from_secs(2), Duration::from_secs(2)), hello.as_object(), request.as_object().unwrap());
        let ready = r#"read a; echo '{"id":0,"result":{}}'; read b; echo '{"id":"magnetite-ready","result":{}}'; read c; "#;
        let said = ask(&format!(r#"{ready} read d; echo '{{"method":"note"}}'; echo '{{"id":7,"result":"done"}}'; echo '{{"id":"magnetite-tools","result":{{"tools":[1]}}}}'"#)).unwrap();
        assert_eq!((said.reply.unwrap()["result"].clone(), said.tools), (json!("done"), Some(json!([1]))));
        // It ended with the request: that isn't done again here.
        assert!(ask(ready).unwrap().reply.is_none());
        // It answered, but doesn't end.
        let started = Instant::now();
        assert!(ask(&format!(r#"{ready} read d; echo '{{"id":7,"result":1}}'; echo '{{"id":"magnetite-tools","result":{{"tools":[]}}}}'; exec sleep 30"#)).unwrap().reply.is_some());
        // It took it and hangs.
        assert!(ask(&format!("{ready} exec sleep 30")).unwrap().reply.is_none());
        // It reads nothing, not even a handshake too large for the pipe.
        let large = json!({"id": 0, "params": "x".repeat(1 << 20)});
        let times = (Duration::from_secs(1), Duration::from_secs(1));
        let hangs = super::ask(Path::new("/bin/sh"), &["-c".into(), "exec sleep 30".into()], times, large.as_object(), request.as_object().unwrap());
        assert_eq!(hangs.unwrap_err(), NotReady::Silent);
        assert!(started.elapsed() < Duration::from_secs(20));
        // It never took it.
        assert_eq!(ask("exit 1").unwrap_err(), NotReady::Ended);
        assert_eq!(ask("exec sleep 30").unwrap_err(), NotReady::Silent);
    }
}
