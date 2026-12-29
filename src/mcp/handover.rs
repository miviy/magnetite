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

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, SystemTime};

use serde_json::{json, Map, Value};

/// How long the new program may take to say it is there.
const START: Duration = Duration::from_secs(15);
const READY: &str = "magnetite-ready";
const TOOLS: &str = "magnetite-tools";

/// The program this server was started as.
pub struct Program {
    pub path: PathBuf,
    stamp: Option<Stamp>,
}

/// Tells the file at a path from another put there since.
#[derive(PartialEq)]
struct Stamp(u64, Option<SystemTime>, u64);

impl Stamp {
    /// Of the file itself, also when the path is a link to it.
    fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        #[cfg(unix)]
        let id = std::os::unix::fs::MetadataExt::ino(&meta);
        #[cfg(not(unix))]
        let id = 0;
        Some(Self(meta.len(), meta.modified().ok(), id))
    }
}

/// What the new program answered.
pub struct Handed {
    /// `None`: it took the request and ended without an answer.
    pub reply: Option<Value>,
    /// The tools it offers, if asked for.
    pub tools: Option<Value>,
}

/// Noted when the server starts: later the path may lead to another file.
pub fn started() -> &'static Program {
    static STARTED: OnceLock<Program> = OnceLock::new();
    STARTED.get_or_init(|| {
        let path = std::env::current_exe().unwrap_or_default();
        Program { stamp: Stamp::of(&path), path }
    })
}

impl Program {
    /// Whether another file is there now.
    pub fn replaced(&self) -> bool {
        self.stamp.is_some() && Stamp::of(&self.path).is_some_and(|now| Some(now) != self.stamp)
    }

    /// Let the program that is there now answer `msg` for the data folder at
    /// `root`. `hello` is how the client shook hands, if it did. `None`: it
    /// never got the request, so this server can still answer it.
    pub fn hand(&self, root: &Path, hello: Option<&Map<String, Value>>, msg: &Map<String, Value>) -> Option<Handed> {
        ask(&self.path, &["mcp".into(), "--data-dir".into(), root.into()], hello, msg)
    }
}

fn ask(program: &Path, args: &[OsString], hello: Option<&Map<String, Value>>, msg: &Map<String, Value>) -> Option<Handed> {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::piped()).stdout(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = Ended(command.spawn().ok()?);
    let (mut stdin, stdout) = (child.0.stdin.take()?, child.0.stdout.take()?);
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
        .ok()?;
    let mut send = |msg: &Value| {
        let mut line = msg.to_string();
        line.push('\n');
        stdin.write_all(line.as_bytes()).and_then(|()| stdin.flush())
    };
    if let Some(hello) = hello {
        send(&Value::Object(hello.clone())).ok()?;
    }
    send(&json!({"jsonrpc": "2.0", "id": READY, "method": "ping"})).ok()?;
    loop {
        let answer = answers.recv_timeout(START).ok()?;
        if answer["id"] == READY {
            answer.get("result")?;
            break;
        }
    }
    // From here the request may be carried out, so nobody else may do it.
    let sent = send(&Value::Object(msg.clone()));
    if sent.is_ok() && hello.is_some() {
        let _ = send(&json!({"jsonrpc": "2.0", "id": TOOLS, "method": "tools/list"}));
    }
    // It ends once it has answered what it was sent.
    drop(stdin);
    let mut handed = Handed { reply: None, tools: None };
    for mut answer in answers {
        if answer["id"] == TOOLS {
            handed.tools = answer.pointer_mut("/result/tools").map(Value::take);
        } else if answer.get("id").is_some() && answer.get("id") == msg.get("id") {
            handed.reply = Some(answer);
        }
    }
    let _ = child.0.wait();
    Some(handed)
}

/// Stops the program, if it still runs, when nobody waits for it anymore.
struct Ended(Child);

impl Drop for Ended {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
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
        // Nothing there: nothing to hand over to.
        std::fs::remove_file(&path).unwrap();
        assert!(!program.replaced());
        assert!(program.hand(&dir, None, &Map::new()).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_request_goes_to_the_new_program_once() {
        let request = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call"});
        let hello = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize"});
        let ask = |script: &str| ask(Path::new("/bin/sh"), &["-c".into(), script.into()], hello.as_object(), request.as_object().unwrap());
        let ready = r#"read a; echo '{"id":0,"result":{}}'; read b; echo '{"id":"magnetite-ready","result":{}}'; read c; "#;
        let said = ask(&format!(r#"{ready} read d; echo '{{"method":"note"}}'; echo '{{"id":7,"result":"done"}}'; echo '{{"id":"magnetite-tools","result":{{"tools":[1]}}}}'"#)).unwrap();
        assert_eq!((said.reply.unwrap()["result"].clone(), said.tools), (json!("done"), Some(json!([1]))));
        // It ended with the request: that isn't done again here.
        assert!(ask(ready).unwrap().reply.is_none());
        // It never took it.
        assert!(ask("exit 1").is_none());
    }
}
