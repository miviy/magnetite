//! Where a tool call runs, so that every change has one writer.
//!
//! The data folder has one writer at a time (`storage::lock_data_dir`). The
//! window holds that lock while it runs and keeps tasks and events in memory,
//! saving them whole, so a second process writing `tasks.json` would be
//! overwritten by the window's next save (or overwrite an edit it hasn't
//! saved yet). So:
//!
//! * **Magnetite is open**: the call goes to the window over a local socket.
//!   The window runs it on its own thread, between frames, against the data
//!   on screen, and saves it like any other edit. Nothing races.
//! * **Magnetite is closed**: the server takes the lock for the length of one
//!   call, reads the files, runs the call, saves, and lets go. A window
//!   opening meanwhile waits for it (see `main.rs`).
//!
//! The socket listens on 127.0.0.1 only and answers only requests carrying
//! the token in `<data>/.magnetite-mcp`, a file only the user can read.

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::sections::Target;
use super::access::{self, Refused};
use super::handover;
use super::manage;
use super::pictures::{Picture, Pictures};
use super::{redraw, web};
use super::tools::{self, Cx, Outcome};
use crate::plan::Plan;
use crate::events::EventStore;
use crate::history::events::EventHistory;
use crate::history::log::{History, Versioned};
use crate::history::tasks::TaskHistory;
use crate::model::{PictureSource, Settings, TaskStore};
use crate::notes::store::NoteStore;
use crate::state::{AppState, NotePlaces};
use crate::storage::{self, Storage};

/// Where the window says how to reach it, in the data folder.
pub const ENDPOINT_FILE: &str = ".magnetite-mcp";
/// Longest request or answer on the socket (a note is at most 2 MB).
const MAX_MESSAGE: u64 = 32 * 1024 * 1024;
/// How long the listener waits for the window to pick a call up. Past
/// this the call is withdrawn, so a call that timed out never happens later.
const PICK_UP: Duration = Duration::from_secs(20);
/// How long a caller keeps trying to reach the window or take the lock.
const REACH: Duration = Duration::from_secs(5);
const CLOSING: &str = "Magnetite is closing; try again in a moment.";
const STOPPED: &str = "Magnetite stopped taking assistant calls. Nothing was changed.";
const BUSY: &str = "Magnetite is open but busy (a dialog may be waiting). Nothing was changed; try again.";
const SLOW: &str = "Magnetite took too long to answer; check whether the change was made.";
const UPDATED: &str = "Magnetite was just updated. Nothing was changed; try again.";
/// In an error about a change that was made all the same.
const DONE: &str = "This is done, so don't repeat it";
/// Bump when a window or a server could take something the other sends in a
/// different sense. A server never sends to a window older than itself.
/// Older endpoints and requests without this field deserialize as zero.
const BRIDGE_VERSION: u32 = 7;
/// The oldest server this window still carries out calls for. Raise it to
/// `BRIDGE_VERSION` when an operation that server knows means something else
/// now, or it couldn't read the answer; what is merely new doesn't matter.
const OLDEST_SERVER: u32 = 7;
const APP: &str = env!("CARGO_PKG_VERSION");
/// Begins every refusal because of versions.
const DIFFERENT: &str = "Magnetite and its MCP server are different versions";

#[derive(Serialize, Deserialize)]
struct Endpoint {
    #[serde(default)]
    version: u32,
    /// The window's `OLDEST_SERVER`; without it, only its own version.
    #[serde(default)]
    oldest: Option<u32>,
    /// Which Magnetite the window is.
    #[serde(default)]
    app: String,
    port: u16,
    token: String,
}

#[derive(Serialize, Deserialize)]
struct Request {
    #[serde(default)]
    version: u32,
    token: String,
    tool: String,
    args: Value,
}

#[derive(Serialize, Deserialize)]
struct Reply {
    ok: bool,
    text: String,
    #[serde(default)]
    pictures: Pictures,
}

/// What a call answers, and the pictures to send along. The server reads
/// those once the call is done.
pub type Answer = (Outcome, Pictures);

// ---------------------------------------------------------------------------
// In the window
// ---------------------------------------------------------------------------

const PENDING: u8 = 0;
const TAKEN: u8 = 1;
const WITHDRAWN: u8 = 2;

/// A tool call waiting for the window.
pub struct Job {
    pub tool: String,
    pub args: Value,
    state: Arc<AtomicU8>,
    reply: mpsc::Sender<Answer>,
}

impl Job {
    /// Take the call. False when its caller already gave up: then it must
    /// not run, since the caller was told nothing changed.
    pub fn claim(&self) -> bool {
        self.state.compare_exchange(PENDING, TAKEN, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    pub fn answer(self, answer: Answer) {
        let _ = self.reply.send(answer);
    }
}

/// The window's end: calls arrive on `jobs`. Dropping it withdraws the
/// endpoint file and closes the port.
pub struct Listener {
    pub jobs: mpsc::Receiver<Job>,
    path: PathBuf,
    port: u16,
    stop: Arc<AtomicBool>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        // Also cuts off a caller still sending its request (see `Incoming`).
        self.stop.store(true, Ordering::Release);
        // Wake the thread waiting for a connection, so it sees `stop` and
        // the port closes now rather than when the next caller knocks.
        let _ = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)), Duration::from_millis(200));
    }
}

/// Start listening for the data folder at `root`. `wake` is called when a
/// call arrives, so the window runs a frame even while it is hidden.
pub fn listen(root: &Path, wake: impl Fn() + Send + 'static) -> io::Result<Listener> {
    let socket = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
    let token = new_token();
    let path = root.join(ENDPOINT_FILE);
    let port = socket.local_addr()?.port();
    let endpoint = Endpoint {
        version: BRIDGE_VERSION,
        oldest: Some(OLDEST_SERVER),
        app: APP.to_owned(),
        port,
        token: token.clone(),
    };
    // A file left behind may be readable by others; atomic_write would copy
    // its permissions. Without one, the new file stays readable only by the user.
    match fs::remove_file(&path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    storage::atomic_write(&path, &serde_json::to_vec(&endpoint).map_err(io::Error::other)?)?;
    let (tx, jobs) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    std::thread::Builder::new().name("mcp-listener".into()).stack_size(256 * 1024).spawn(move || {
        for stream in socket.incoming() {
            // A connection that fails is that caller's problem; a window
            // that stopped taking calls ends the thread.
            let Ok(stream) = stream else { continue };
            if stopped.load(Ordering::Acquire) {
                break;
            }
            let request = read_request(&stream, &stopped);
            if request.is_none() && stopped.load(Ordering::Acquire) {
                break;
            }
            // Read: from here a stop withdraws the call and the caller is
            // told so, rather than losing the connection.
            if let Err(Closed) = serve_one(stream, request, &token, &tx, &wake) {
                break;
            }
        }
    })?;
    Ok(Listener { jobs, path, port, stop })
}

/// The window no longer takes calls.
struct Closed;

/// One connection: read a request, hand it to the window, write the answer.
/// `request` is what the caller sent, read already.
fn serve_one(stream: TcpStream, request: Option<Request>, token: &str, tx: &mpsc::Sender<Job>, wake: &dyn Fn()) -> Result<(), Closed> {
    let mut closed = false;
    let refused = |why: String| (Err(why), Pictures::default());
    let (outcome, pictures) = match request {
        Some(r) if !(OLDEST_SERVER..=BRIDGE_VERSION).contains(&r.version) => refused(format!(
            "{DIFFERENT}: the open window is {APP}, and the server is another. Ask the user to quit the assistant's app completely and open it again. Nothing was changed."
        )),
        Some(r) if same(&r.token, token) => {
            let state = Arc::new(AtomicU8::new(PENDING));
            let (reply, answer) = mpsc::channel();
            if tx.send(Job { tool: r.tool, args: r.args, state: state.clone(), reply }).is_err() {
                closed = true;
                refused(CLOSING.into())
            } else {
                wake();
                match answer.recv_timeout(PICK_UP) {
                    Ok(answer) => answer,
                    Err(e) if state.compare_exchange(PENDING, WITHDRAWN, Ordering::AcqRel, Ordering::Acquire).is_ok() => {
                        if e == mpsc::RecvTimeoutError::Disconnected {
                            // The window let go of the call: it is closing,
                            // or assistant access was just turned off.
                            closed = true;
                            refused(STOPPED.into())
                        } else {
                            refused(BUSY.into())
                        }
                    }
                    // Taken just now: it is running, so wait for it.
                    Err(_) => answer
                        .recv_timeout(Duration::from_secs(60))
                        .unwrap_or_else(|_| refused(SLOW.into())),
                }
            }
        }
        Some(_) => refused("Wrong token: restart the MCP server".into()),
        None => refused("Unreadable request".into()),
    };
    let (ok, text) = match outcome {
        Ok(text) => (true, text),
        Err(text) => (false, text),
    };
    if let Ok(mut bytes) = serde_json::to_vec(&Reply { ok, text, pictures }) {
        bytes.push(b'\n');
        let _ = (&stream).write_all(&bytes).and_then(|()| (&stream).flush());
    }
    if closed { Err(Closed) } else { Ok(()) }
}

fn read_request(stream: &TcpStream, stopped: &AtomicBool) -> Option<Request> {
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok()?;
    stream.set_nonblocking(true).ok()?;
    let line = read_line(&mut BufReader::new(Incoming { stream, stopped, deadline: Instant::now() + Duration::from_secs(5) }));
    // The answer is written the ordinary way.
    stream.set_nonblocking(false).ok()?;
    serde_json::from_slice(&line.ok()??).ok()
}

/// What a caller sends, until `deadline` (for the whole request, so that no
/// caller keeps the others waiting) or the listener stops. It looks again and again rather than waiting in one read: on
/// Windows, shutting a connection down doesn't end a read already waiting.
struct Incoming<'a> {
    stream: &'a TcpStream,
    stopped: &'a AtomicBool,
    deadline: Instant,
}

impl Read for Incoming<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.stopped.load(Ordering::Acquire) {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            if Instant::now() >= self.deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match self.stream.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(2)),
                result => return result,
            }
        }
    }
}

/// Compare tokens in time independent of where they differ.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// 128 random bits as hex: the OS's random source where there is one,
/// otherwise the randomly keyed hasher std seeds from it.
fn new_token() -> String {
    let mut bytes = [0u8; 16];
    #[cfg(unix)]
    let filled = fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).is_ok();
    #[cfg(not(unix))]
    let filled = false;
    if !filled {
        use std::hash::{BuildHasher, Hasher};
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        for (i, chunk) in bytes.chunks_mut(8).enumerate() {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_usize(i);
            h.write_u128(nanos);
            h.write_u32(std::process::id());
            chunk.copy_from_slice(&h.finish().to_le_bytes());
        }
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn read_line(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    reader.take(MAX_MESSAGE).read_until(b'\n', &mut line)?;
    Ok(line.ends_with(b"\n").then_some(line))
}

/// Run a call in the window, on the data it shows.
pub fn answer_in_app(st: &mut AppState, tool: &str, args: &Value) -> Answer {
    // Only warnings from this call belong in its response. The window
    // must still present those and all earlier warnings.
    let earlier = storage::take_warnings();
    let mut pictures = Pictures::default();
    let mut outcome = dispatch(st, tool, args, &mut pictures);
    let warnings = storage::take_warnings();
    add_warnings(&mut outcome, &warnings);
    for warning in earlier.into_iter().chain(warnings) { storage::warn(warning); }
    (outcome, pictures)
}

#[cfg(test)]
pub fn run_in_app(st: &mut AppState, tool: &str, args: &Value) -> Outcome {
    answer_in_app(st, tool, args).0
}

fn add_warnings(outcome: &mut Outcome, warnings: &[String]) {
    let text = match outcome { Ok(text) | Err(text) => text };
    for warning in warnings {
        text.push('\n');
        text.push_str(warning);
    }
}

fn dispatch(st: &mut AppState, tool: &str, args: &Value, pictures: &mut Pictures) -> Outcome {
    // Before anything else, saving the open note included. tools::call
    // checks again; this one also tells the user.
    if let Err(refused) = access::check(&st.settings.mcp, tool, args) {
        if let Refused::Denied(doing) = refused {
            tell_blocked(st, doing);
        }
        return Err(refused.message());
    }
    let writes = tools::check_write(tool, args)?;
    // Saving the canvas later would go to a drawing the note no longer shows.
    if tool == "notes" && action(args) == "draw" && args.get("file").is_some_and(|f| !f.is_null()) && !st.in_each(|st| st.notes_ui.drawing.is_none()) {
        return Err("The user has a drawing open in Magnetite. Nothing was changed. Try again once they have closed it".into());
    }
    let manage = manage::handles(tool, args);
    if manage && tool == "notes" {
        st.notes.scan();
    }
    let mut args = std::borrow::Cow::Borrowed(args);
    // The note the call changes, and its content hash before the change.
    let mut target: Option<(String, u64)> = None;
    let mut renames = Vec::new();
    if writes && tool == "notes" {
        // write, append and edit change a note that exists; create makes one.
        let existing = |args: &Value, st: &AppState| {
            let path = args.get("path").and_then(Value::as_str).filter(|_| action(args) != "create");
            path.and_then(|p| Target::find(&st.notes, p).ok())
        };
        let named = if manage && action(&args) == "restore" {
            None
        } else if manage {
            match manage::resolve_item(st, args.get("path").and_then(Value::as_str).ok_or("path is required")?) {
                Ok(rel) => Some(Target { rel, under: String::new() }),
                // A folder to make.
                Err(_) if action(&args) == "organize" => None,
                Err(e) => return Err(e),
            }
        } else {
            existing(&args, st)
        };
        // Typing that isn't on disk yet would otherwise end up beside the
        // assistant's change as a conflict copy.
        let mut renamed = Vec::new();
        let saved = st.in_each(|st| {
            let Some(before) = st.open_note.as_ref().filter(|n| n.is_dirty()).map(|n| n.rel.clone()) else { return true };
            let saved = st.save_open_note();
            // Saving can rename a note named after its first line: the call
            // still means that note.
            if let Some(after) = st.open_note.as_ref().map(|n| n.rel.clone()).filter(|after| *after != before) {
                renamed.push((before, after));
            }
            saved
        });
        // Such a rename can change links in the other pane's note.
        if !saved || !st.in_each(AppState::flush_note) {
            return Err("A note open in Magnetite has changes that couldn't be saved, so this change wasn't made".into());
        }
        if let Some((_, after)) = renamed.iter().find(|(before, _)| named.as_ref().is_some_and(|n| n.rel == *before)) {
            if let Some(obj) = args.to_mut().as_object_mut() {
                let under = named.map(|n| n.under).unwrap_or_default();
                obj.insert("path".into(), Value::String(Target { rel: after.clone(), under }.label()));
            }
        }
        renames = renamed;
        if !manage {
            target = existing(&args, st).and_then(|t| st.notes.open(&t.rel).ok().map(|n| (t.rel, n.saved_hash)));
        }
    }
    let args = args.as_ref();
    let before = crate::trash::marks(st);
    let (mut outcome, touched) = if manage {
        // Renaming, moving and trashing go the sidebar's way, on the live state.
        (manage::call(st, tool, args), Vec::new())
    } else {
        let mut cx = Cx {
            store: &mut st.store,
            events: &mut st.events,
            notes: &mut st.notes,
            plan: &mut st.plan,
            plan_problem: None,
            settings: &st.settings,
            storage: &st.storage,
            now: crate::model::now(),
            touched: Vec::new(),
            pictures: Pictures::default(),
        };
        let outcome = tools::call(&mut cx, tool, args);
        *pictures = std::mem::take(&mut cx.pictures);
        (outcome, cx.touched)
    };
    // For the next of several calls that go by the old name.
    pictures.renamed = renames;
    // A move can retitle the open note's heading, or change links in it
    // that couldn't change on disk: saved before the answer, so the next
    // read sees them. What saving said ends the answer.
    let mut unsaved = false;
    if manage && writes && outcome.is_ok() && st.open_note.iter().chain(st.note_beside()).any(|n| n.is_dirty()) {
        st.toast_log = Some(Vec::new());
        unsaved = !st.in_each(AppState::flush_note);
        let said = st.toast_log.take().unwrap_or_default();
        if let Ok(text) = outcome.as_mut() {
            for line in said {
                text.push('\n');
                text.push_str(&line);
            }
        }
    }
    if let Some((rel, before)) = target.filter(|(rel, _)| touched.contains(rel)) {
        keep_auto_name(st, &rel, before);
    }
    if writes && outcome.is_ok() && tool == "tasks" && action(args) == "update" {
        // The card of a reminder that was put off.
        let (store, now) = (&st.store, st.now);
        st.reminder_alerts.retain(|id| store.task(*id).is_none_or(|t| t.snoozed_until.is_none_or(|at| at <= now)));
    }
    if !touched.is_empty() {
        // Show the new text now, and new notes in the tree.
        crate::notes::ui::outside_change(st);
    }
    let organized = writes && outcome.is_ok() && action(args) == "organize";
    if organized && tool == "tasks" {
        for (from, to) in super::organize::tags_changed(args) {
            st.in_each(|st| {
                crate::views::tags::follow(st, &from, to.as_deref());
                true
            });
        }
    }
    // Refused for what is there already, which access::check can't know.
    if let (Err(e), "organize" | "restore") = (&outcome, action(args)) {
        if let Some(doing) = access::denied(e) {
            tell_blocked(st, doing);
        }
    }
    if organized && tool == "notes" && !st.save_note_places() {
        if let Ok(text) = outcome.as_mut() {
            text.push_str("\nChanged in Magnetite but not saved to disk yet; Magnetite keeps trying. Don't repeat the change.");
        }
    }
    st.validate_selection();
    // A note that moved takes task links and naming records along.
    // What a deletion took away, for its Undo.
    let deleted = if action(args) == "restore" { Vec::new() } else { crate::trash::deleted_since(st, before) };
    if outcome.is_ok() && writes && (matches!(tool, "tasks" | "calendar") || st.store.dirty) {
        // On disk before the assistant hears it worked. A failed save stays
        // queued, and the window keeps retrying it.
        // The plan after the tasks it points to.
        let saved = if tool == "calendar" { st.save_events() } else { st.save_tasks().and_then(|()| st.storage.save_plan(&mut st.plan)) };
        if let (Err(e), Ok(text)) = (saved, outcome.as_mut()) {
            text.push_str(&format!("\nChanged in Magnetite but not saved to disk yet ({e}); Magnetite keeps trying. Don't repeat the change.\n"));
        }
    }
    if let (Ok(text), true) = (&outcome, writes) {
        // Say what changed, with an undo when an event or task is gone.
        // Ids are for the assistant; the window never shows them.
        let first = text.lines().next().unwrap_or_default();
        let first = match first.split_once(" #").filter(|_| !organized) {
            Some((verb, rest)) if rest.starts_with(|c: char| c.is_ascii_digit()) => {
                format!("{verb} {}", rest.trim_start_matches(|c: char| c.is_ascii_digit()).trim_start())
            }
            _ => first.to_owned(),
        };
        let mut shown = crate::widgets::ellipsize(first.trim_end_matches(':'), 80);
        // One day of a repeating event isn't in the trash.
        let gone = if action(args) == "delete" { args.get("items").and_then(Value::as_array).map_or(0, Vec::len) } else { 0 };
        if (1..gone).contains(&deleted.len()) {
            shown.push_str(&format!(". Undo brings back {} of them, the History of their events the others", deleted.len()));
        }
        st.assistant_toast(format!("Assistant: {shown}"), deleted);
    }
    // The change is made, saved and shown above like any other, but the
    // open note's part of it isn't on disk. So the answer is an error, and
    // it says the change is made, so the assistant doesn't repeat it.
    match outcome {
        Ok(text) if unsaved => Err(format!(
            "{text}\n{DONE}, but the note open in Magnetite changed with it and isn't saved yet; Magnetite keeps trying."
        )),
        other => other,
    }
}

fn tell_blocked(st: &mut AppState, doing: &str) {
    st.toast(format!("Blocked an assistant from {doing} (Settings > AI assistants)"));
}

/// A note named after its first line keeps that naming after an assistant
/// edit, which Magnetite made itself and so is not another file at its path.
fn keep_auto_name(st: &mut AppState, rel: &str, before: u64) {
    let Ok(after) = st.notes.open(rel).map(|n| n.saved_hash) else { return };
    if let Some(record) = st.store.auto_note_names.get_mut(crate::notes::path_key(rel).as_ref()) {
        if record.hash == Some(before) && before != after {
            record.hash = Some(after);
            st.store.dirty = true;
        }
    }
}

fn action(args: &Value) -> &str {
    args.get("action").and_then(Value::as_str).unwrap_or("")
}

// ---------------------------------------------------------------------------
// In the server
// ---------------------------------------------------------------------------

/// Put a call on the list in Settings, while the user keeps one.
pub fn note_call(root: &Path, who: &str, tool: &str, args: &Value, outcome: &Outcome) {
    if read_settings(&Storage::new(root.to_path_buf())).is_ok_and(|s| s.mcp.enabled && s.mcp.activity) {
        // The rest of that refusal can name where this program is, and the
        // list is in the data folder.
        let short = outcome.as_ref().err().and_then(|e| Some(Err(e[..e.find(DIFFERENT)? + DIFFERENT.len()].to_owned())));
        super::activity::note(root, who, tool, args, short.as_ref().unwrap_or(outcome));
    }
}

/// Run a call for the data folder at `root`: through the window when it is
/// open, else directly on the files.
pub fn run_all(root: &Path, tool: &str, args: &Value) -> super::server::Answer {
    if tool == "notes" {
        match tools::items(tool, args) {
            Ok(None) => {}
            Ok(Some(items)) => return run_items(root, &items),
            Err(why) => return (Err(why), Vec::new()),
        }
    }
    let one = run_one(root, tool, args, 0);
    (one.outcome, one.content)
}

/// What one call came to.
struct One {
    outcome: Outcome,
    content: Vec<Value>,
    /// Nobody took the call, or answered: the next would wait as long.
    unanswered: bool,
    renamed: Vec<(String, String)>,
}

/// One call. `used` is how many bytes of the answer are taken already.
fn run_one(root: &Path, tool: &str, args: &Value, used: usize) -> One {
    let only = |outcome| One { outcome, content: Vec::new(), unanswered: false, renamed: Vec::new() };
    let answer = match ready(root, tool, args) {
        // A downloaded file stays until the call is done.
        Ok(Ready::As(args, _file)) => reach(root, tool, &args),
        Ok(Ready::Asked) => reach(root, tool, args),
        Ok(Ready::Answer(text, pictures)) => Ok((Ok(text), pictures)),
        Err(why) => return only(Err(why)),
    };
    let (outcome, mut pictures) = match answer {
        Ok(answer) => answer,
        Err(why) => return One { unanswered: true, ..only(Err(why)) },
    };
    let unanswered = outcome.as_ref().is_err_and(|e| [CLOSING, STOPPED, BUSY, SLOW, UPDATED].contains(&e.as_str()) || e.starts_with(DIFFERENT));
    if pictures.find.is_some() && outcome.is_ok() {
        // The list is the whole answer. It is made here, since looking
        // through folders can take a while.
        return only(pictures.content(root, 0).map(|content| content[0]["text"].as_str().unwrap_or_default().to_owned()));
    }
    let renamed = std::mem::take(&mut pictures.renamed);
    let text_len = used + outcome.as_ref().map_or(0, |text| json_len(text));
    match pictures.content(&Storage::new(root.to_path_buf()).notes_root(), text_len) {
        Ok(content) => One { outcome, content, unanswered, renamed },
        Err(why) => only(Err(why)),
    }
}

/// How long `text` is in the answer.
fn json_len(text: &str) -> usize {
    Value::from(text).to_string().len()
}

/// Several note calls, one after the other. A change stops at the first that
/// fails, and the answer says what is done; a look goes on.
fn run_items(root: &Path, items: &[Value]) -> super::server::Answer {
    // Mistakes that show before anything is done.
    let mut writes = false;
    for (i, item) in items.iter().enumerate() {
        let checked = match tools::check_write("notes", item) {
            // By itself this asks how to draw.
            Ok(_) if action(item) == "draw" && item.get("text").and_then(Value::as_str).is_none_or(|t| t.trim().is_empty()) => {
                Err("text is required; draw without text or items says how to write it".into())
            }
            checked => checked,
        };
        match checked {
            Ok(w) => writes = w,
            Err(e) => return (Err(format!("Item {}: {e}. Nothing was changed", i + 1)), Vec::new()),
        }
    }
    let (mut said, mut content) = (String::new(), Vec::<Value>::new());
    let (mut used, mut fine) = (0, 0);
    let mut renamed: Vec<(String, String)> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let mut one = run_one(root, "notes", item, used);
        // An item before it can have saved, and so renamed, the note.
        if one.outcome.as_ref().is_err_and(|e| e.starts_with("No note")) {
            if let Some(now) = item.get("path").and_then(Value::as_str).and_then(|path| new_name(&renamed, path)) {
                let mut item = item.clone();
                item["path"] = now.into();
                one = run_one(root, "notes", &item, used);
            }
        }
        renamed.append(&mut one.renamed);
        let text = match one.outcome {
            Ok(text) => {
                fine += 1;
                text.trim_end().to_owned()
            }
            Err(e) if writes => {
                // The error itself says when it was, or may have been, made.
                let unsure = e.contains(DONE) || e.contains("check whether the change was made");
                let done = match i {
                    0 if unsure => "",
                    0 => "Nothing was changed. ",
                    1 => "Item 1 is done, so don't repeat it. ",
                    _ => &format!("Items 1 to {i} are done, so don't repeat them. "),
                };
                let left = if i + 1 < items.len() { "The items after it weren't tried." } else { "" };
                return (Err(format!("{said}Item {}: {e}\n{done}{left}", i + 1).trim_end().to_owned()), content);
            }
            Err(e) => format!("Item {}: {e}", i + 1),
        };
        // The first is let through, however long.
        let full = !writes && i > 0 && said.len() + text.len() > tools::MOST_TEXT;
        if !full {
            used += json_len(&text) + one.content.iter().map(|part| part.to_string().len()).sum::<usize>();
            said.push_str(&text);
            said.push('\n');
            content.append(&mut one.content);
        }
        if full || (one.unanswered && i + 1 < items.len()) {
            let first = if full { i + 1 } else { i + 2 };
            let why = if full { "didn't fit" } else { "weren't tried" };
            said.push_str(&format!("(Items {first} to {} {why}: read them in another call)\n", items.len()));
            break;
        }
    }
    let said = said.trim_end().to_owned();
    (if fine > 0 { Ok(said) } else { Err(said) }, content)
}

/// What the note called `path` is called since saving renamed it.
fn new_name(renamed: &[(String, String)], path: &str) -> Option<String> {
    let plain = |p: &str| p.strip_suffix(".md").unwrap_or(p).to_lowercase();
    // A name may hold the sign that comes before a heading.
    std::iter::once(path.len()).chain(path.rmatch_indices('#').map(|(at, _)| at)).find_map(|end| {
        let (note, under) = path.split_at(end);
        let mut now = note.to_owned();
        for (before, after) in renamed {
            let (want, had) = (plain(&now), plain(before));
            if want == had || had.strip_suffix(&want).is_some_and(|folder| folder.ends_with('/')) {
                now.clone_from(after);
            }
        }
        (now != note).then(|| now + under)
    })
}

/// What a call became before it goes to whoever has the data.
enum Ready {
    /// As the assistant wrote it.
    Asked,
    /// With what the window needs, made or downloaded here so that it never
    /// waits for that.
    As(Value, Option<web::Fetched>),
    /// Nothing is left to do.
    Answer(String, Pictures),
}

/// Paint a `draw` and get the picture of an `add_picture` that isn't a file.
fn ready(root: &Path, tool: &str, args: &Value) -> Result<Ready, String> {
    let action = action(args);
    if tool != "notes" || !matches!(action, "draw" | "add_picture") {
        return Ok(Ready::Asked);
    }
    if args.get(tools::MADE).is_some() {
        return Err(format!("Unknown field \u{201c}{}\u{201d}", tools::MADE));
    }
    let storage = Storage::new(root.to_path_buf());
    let settings = read_settings(&storage)?;
    // Refused where the call runs, so that an open window tells the user.
    if access::check(&settings.mcp, tool, args).is_err() {
        return Ok(Ready::Asked);
    }
    tools::check_write(tool, args)?;
    let field = |name: &str| match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.as_str()).filter(|t| !t.trim().is_empty())),
        Some(_) => Err(format!("{name} must be a string")),
    };
    let (text, file) = (field("text")?, field("file")?);
    let mut args = args.clone();
    if action == "add_picture" {
        let named = field("path")?.is_some();
        let Some(file) = file.filter(|f| named && (web::is_address(f) || web::is_data(f))) else { return Ok(Ready::Asked) };
        let fetched = if web::is_data(file) {
            web::unpack(file).map_err(|why| format!("The picture can't be added: {why}"))?
        } else if settings.mcp.pictures_from == PictureSource::Anywhere {
            web::download(file).map_err(|why| format!("{file} can't be added: {why}"))?
        } else {
            return Err(format!("{file} can't be added: {}", super::pictures::NOT_THE_WEB));
        };
        args[tools::MADE] = fetched.path().to_str().ok_or("The picture can't be kept")?.into();
        if web::is_data(file) {
            args["file"] = "data:".into();
        }
        return Ok(Ready::As(args, Some(fetched)));
    }
    let drawn = match (file, text) {
        (None, None) => return Ok(Ready::Answer(super::draw::HELP.into(), Pictures::default())),
        (None, Some(text)) => {
            args["file"] = Value::Null;
            super::draw::draw(text, &settings)?
        }
        (Some(file), text) => {
            let file = file.trim().replace('\\', "/").trim_start_matches('/').to_owned();
            let old = redraw::open(&storage.notes_root(), &file)?;
            let Some(text) = text else {
                let mut pictures = Pictures::allowed(&settings.mcp, settings.mcp.picture_size.side());
                pictures.items.push(Picture { rel: file.clone(), line: None });
                return Ok(Ready::Answer(redraw::list(&file, &old, &settings), pictures));
            };
            if field("version")? != Some(redraw::version(&old.drawing).as_str()) {
                return Err(redraw::STALE.into());
            }
            args["file"] = file.into();
            redraw::change(old, text, &settings)?
        }
    };
    let mut hex = String::with_capacity(drawn.png.len() * 2);
    for b in &drawn.png {
        hex.extend([b >> 4, b & 15].map(|d| char::from_digit(d.into(), 16).unwrap_or('0')));
    }
    args["text"] = drawn.title.into();
    args[tools::MADE] = hex.into();
    Ok(Ready::As(args, None))
}

#[cfg(test)]
pub(super) fn run(root: &Path, tool: &str, args: &Value) -> Outcome {
    run_all(root, tool, args).0
}

/// The answer, from whichever of the two has the data. An error means that
/// neither could be asked.
fn reach(root: &Path, tool: &str, args: &Value) -> Result<Answer, String> {
    let deadline = Instant::now() + REACH;
    loop {
        match storage::lock_data_dir(root) {
            Ok(lock) => {
                // Updated while its window was closing: from now on the files
                // are the new version's, which the next call goes to.
                if handover::started().replaced() {
                    drop(lock);
                    may_serve(root)?;
                    return Err(UPDATED.into());
                }
                let mut pictures = Pictures::default();
                let mut outcome = on_files(root, tool, args, &mut pictures);
                add_warnings(&mut outcome, &storage::take_warnings());
                drop(lock);
                return Ok((outcome, pictures));
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if let Some(endpoint) = read_endpoint(root) {
                    match ask_window(&endpoint, tool, args) {
                        Ok(answer) => return Ok(answer),
                        Err(Reach::NotThere) => {}
                        Err(Reach::Lost(e)) => {
                            return Err(format!("Lost the connection to Magnetite ({e}); check whether the change was made"));
                        }
                    }
                } else {
                    // Open, but not listening: assistant access may be off.
                    may_serve(root)?;
                }
            }
            Err(e) => return Err(format!("Can't open the data folder {}: {e}", root.display())),
        }
        if Instant::now() >= deadline {
            return Err("Magnetite has the data folder open but doesn't answer. Update Magnetite, or quit it and try again.".into());
        }
        // Another call holds the lock for a moment, or the window is starting.
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn read_endpoint(root: &Path) -> Option<Endpoint> {
    serde_json::from_slice(&fs::read(root.join(ENDPOINT_FILE)).ok()?).ok()
}

/// Whether a window of this very version is open: then a program put in place
/// of both by an update waits until the window is restarted.
pub fn window_is_ours(root: &Path) -> bool {
    // A crash leaves the endpoint behind; only an open window holds the lock.
    read_endpoint(root).is_some_and(|window| window.version == BRIDGE_VERSION && window.app == APP)
        && matches!(storage::lock_data_dir(root), Err(e) if e.kind() == io::ErrorKind::WouldBlock)
}

/// Which side is old, and what to do about it. `here` is the program this
/// server was started as. An update there is followed by itself (see
/// `handover`), so next to a newer window it is another copy.
fn mismatch(window: &Endpoint, here: &Path) -> String {
    let newer = window.version > BRIDGE_VERSION;
    // The endpoint may come from someone the folder is shared with.
    let app = match window.app.as_str() {
        app if (1..20).contains(&app.len()) && app.bytes().all(|b| b.is_ascii_digit() || b == b'.') => app,
        _ if newer => "newer",
        _ => "older",
    };
    let here = without_home(here, crate::folder::home_dir());
    let here = here.display();
    let fix = if newer {
        format!(
            "The server is the old one, and there seem to be two copies of Magnetite: the assistant starts {here}, which is older than the open one. \
             Ask the user to update that copy, or to copy the setup from Settings > AI assistants in the open Magnetite into the assistant, \
             then quit the assistant's app completely and open it again."
        )
    } else {
        format!(
            "The open window is the old one. Ask the user to quit Magnetite and open it again. If that doesn't help, they open an old copy: \
             update it, or open the one the assistant starts, {here}."
        )
    };
    format!("{DIFFERENT}: the open window is {app}, and the server is {APP}. {fix} Nothing was changed.")
}

/// A path to show: what leads to the home folder names the user.
fn without_home(path: &Path, home: Option<std::path::PathBuf>) -> std::path::PathBuf {
    let Some(home) = home else { return path.to_owned() };
    // The path can have links resolved that the home folder's has not.
    let real = fs::canonicalize(&home).ok();
    let rest = path.strip_prefix(&home).ok().or_else(|| path.strip_prefix(real?).ok());
    rest.map_or_else(|| path.to_owned(), |rest| Path::new("~").join(rest))
}

enum Reach {
    /// Nobody listens there (yet, or anymore): safe to try again.
    NotThere,
    /// The request may have been delivered: never retried.
    Lost(io::Error),
}

fn ask_window(endpoint: &Endpoint, tool: &str, args: &Value) -> Result<Answer, Reach> {
    if !(endpoint.oldest.unwrap_or(endpoint.version)..=endpoint.version).contains(&BRIDGE_VERSION) {
        return Ok((Err(mismatch(endpoint, &handover::started().path)), Pictures::default()));
    }
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port));
    let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(1)).map_err(|_| Reach::NotThere)?;
    let lost = Reach::Lost;
    stream.set_write_timeout(Some(Duration::from_secs(5))).map_err(lost)?;
    // The window gets PICK_UP to start, then up to a minute to finish.
    stream.set_read_timeout(Some(PICK_UP + Duration::from_secs(70))).map_err(lost)?;
    let request = Request { version: BRIDGE_VERSION, token: endpoint.token.clone(), tool: tool.to_owned(), args: args.clone() };
    let mut bytes = serde_json::to_vec(&request).map_err(|e| lost(io::Error::other(e)))?;
    bytes.push(b'\n');
    (&stream).write_all(&bytes).map_err(lost)?;
    let mut reader = BufReader::new(&stream);
    let line = read_line(&mut reader).map_err(lost)?.ok_or_else(|| lost(io::ErrorKind::UnexpectedEof.into()))?;
    let reply: Reply = serde_json::from_slice(&line).map_err(|e| lost(io::Error::other(e)))?;
    Ok((if reply.ok { Ok(reply.text) } else { Err(reply.text) }, reply.pictures))
}

/// Run a call on the files, holding the data folder's lock. A file that
/// can't be read is reported and left exactly as it is (the window moves
/// such a file aside when it opens; a call shouldn't).
fn on_files(root: &Path, tool: &str, args: &Value, pictures: &mut Pictures) -> Outcome {
    // Free time also counts what is planned.
    let reads = if tool == "calendar" && action(args) == "free" { "agenda" } else { tool };
    if storage::recovery::pending(root, reads) || crate::notes::restyle::unfinished(root) || storage::layout::unsettled(root) {
        return Err("Open Magnetite to finish an interrupted save before using assistants.".into());
    }
    if let Some(says) = storage::layout::elsewhere_says(root) {
        return Err(format!("{says} Then assistants can be used."));
    }
    let storage = Storage::new(root.to_path_buf());
    let settings = read_settings(&storage)?;
    // Before any file is read for the call. tools::call checks again.
    access::check(&settings.mcp, tool, args).map_err(|r| r.message())?;
    let writes = tools::check_write(tool, args)?;
    if manage::handles(tool, args) {
        return if tool == "notes" { manage_on_files(storage, settings, args) } else { history_on_files(storage, settings, tool, args, writes) };
    }
    // A link is written by the name it is found by, old names included.
    let needs_tasks = tool == "tasks" || (tool == "agenda" && settings.mcp.tasks_read) || (tool == "notes" && action(args) == "link");
    let needs_events = tool == "calendar" || (tool == "agenda" && settings.mcp.calendar_read);
    let free = tool == "calendar" && action(args) == "free" && settings.mcp.tasks_read;
    let needs_tasks = needs_tasks || free;
    let needs_plan = needs_tasks && tool != "notes";
    let mut store = if needs_tasks { read_tasks(&storage)? } else { TaskStore::default() };
    let mut events = if needs_events { read_events(&storage)? } else { EventStore::default() };
    let mut notes = NoteStore::new(storage.notes_root());
    notes.image_folder = crate::notes::images::attach::clean_folder(&settings.image_folder)
        .unwrap_or_else(|| crate::model::DEFAULT_IMAGE_FOLDER.to_owned());
    notes.markdown_in_text = settings.markdown_in_text;
    notes.naming = settings.file_names;
    let (titles, titles_problem) = storage.peek_note_titles();
    notes.titles = titles;
    let mut task_log = (writes && tool == "tasks").then(|| TaskHistory::open(storage.task_history_path(), &store, &storage.tasks_path()));
    let mut event_log = (writes && tool == "calendar").then(|| EventHistory::open(storage.event_history_path(), &events, &storage.calendar_path()));
    let (mut plan, plan_problem) = if needs_plan { read_plan(&storage) } else { Default::default() };
    let mut cx = Cx {
        store: &mut store,
        events: &mut events,
        notes: &mut notes,
        plan: &mut plan,
        plan_problem,
        settings: &settings,
        storage: &storage,
        now: crate::model::now(),
        touched: Vec::new(),
        pictures: Pictures::default(),
    };
    let mut outcome = tools::call(&mut cx, tool, args);
    *pictures = std::mem::take(&mut cx.pictures);
    if outcome.is_err() || !writes {
        return outcome;
    }
    let mut warning = None;
    if let Some(log) = task_log.as_mut().filter(|_| store.dirty) {
        warning = keep_versions(log, &store);
        storage.save_tasks(&mut store).map_err(|e| format!("Couldn't save tasks: {e}"))?;
    }
    // After the tasks it points to.
    if let (Err(e), Ok(text)) = (storage.save_plan(&mut plan), outcome.as_mut()) {
        text.push_str(&format!("\nThe tasks are saved, but the plan couldn't be ({e}). Don't repeat the change; set plan again later."));
    }
    if let Some(log) = event_log.as_mut().filter(|_| events.dirty) {
        warning = keep_versions(log, &events);
        storage.save_events(&mut events).map_err(|e| format!("Couldn't save the calendar: {e}"))?;
    }
    let titles = storage.save_note_titles(&mut notes.titles).err().map(|e| {
        format!("The change is made, but Magnetite couldn't save the notes' titles ({e}): some may show the names of their files. Don't repeat it.")
    });
    if let Ok(text) = outcome.as_mut() {
        for w in [notes.history_warning.take().or(warning), titles_problem, titles].into_iter().flatten() {
            text.push('\n');
            text.push_str(&w);
        }
    }
    outcome
}

#[cfg(test)]
fn run_on_files(root: &Path, tool: &str, args: &Value) -> Outcome {
    on_files(root, tool, args, &mut Pictures::default())
}

/// Keep the versions a call replaces, before its store is saved. A problem is
/// worth telling, but never keeps the change from being saved.
fn keep_versions<T: Versioned>(log: &mut History<T>, store: &T::Store) -> Option<String> {
    log.record(store).err().map(|e| format!("(earlier versions of {}s couldn't be kept: {e})", T::NAME))
}

/// `history` and `restore` of tasks or events.
fn history_on_files(storage: Storage, settings: Settings, tool: &str, args: &Value, writes: bool) -> Outcome {
    let store = if tool == "tasks" { read_tasks(&storage)? } else { TaskStore::default() };
    let events = if tool == "calendar" { read_events(&storage)? } else { EventStore::default() };
    let log = TaskHistory::open(storage.task_history_path(), &store, &storage.tasks_path());
    let mut st = AppState::from_parts(storage, settings, store, events, log, Default::default());
    if tool == "tasks" && writes && super::archive::handles(args) {
        // An archived task takes its days in the plan along.
        let (plan, problem) = read_plan(&st.storage);
        if let Some(problem) = problem {
            return Err(problem);
        }
        st.plan = plan;
    }
    if action(args) == "focus" {
        if let Some(answer) = super::focus::without_window(&st, args)? {
            return Ok(answer);
        }
    }
    let outcome = manage::call(&mut st, tool, args);
    if !writes || outcome.is_err() {
        return outcome;
    }
    st.toast_log = Some(Vec::new());
    let saved = if tool == "tasks" { st.save_tasks() } else { st.save_events() };
    if super::archive::handles(args) {
        // Archiving saved its own; what is left only tidies up after it.
        return manage::with_said(&mut st, outcome);
    }
    saved.map_err(|e| format!("Couldn't save it: {e}. Nothing was changed."))?;
    manage::with_said(&mut st, outcome)
}

/// Rename, move, trash or list the links of notes with the window closed:
/// on an app state loaded for the call (without the window's start-up
/// housekeeping), so links follow as they do in the window.
fn manage_on_files(storage: Storage, settings: Settings, args: &Value) -> Outcome {
    let store = read_tasks(&storage)?;
    // These actions update only paths, aliases and naming records. None
    // of those are versioned task content. Avoid cloning the entire store.
    let history = TaskHistory::new(storage.task_history_path(), &TaskStore::default(), crate::model::now());
    // Read as it is: an unreadable one is left for the window to set aside.
    let (note_order, order_err) = storage.peek_note_order();
    let (note_marks, marks_err) = storage.peek_note_marks();
    let (note_titles, titles_err) = storage.peek_note_titles();
    let mut st = AppState::from_parts(storage, settings, store, EventStore::default(), history, NotePlaces { order: note_order, marks: note_marks, titles: note_titles });
    let mut said: Vec<String> = order_err.into_iter().chain(marks_err).chain(titles_err).collect();
    if action(args) == "organize" && !said.is_empty() {
        // Saving would replace the file that can't be read.
        return Err(format!("{}\nNothing was changed.", said.join("\n")));
    }
    let mut outcome = manage::call(&mut st, "notes", args);
    // Task links to the notes, and naming records, moved with them.
    if st.store.dirty {
        if let Err(e) = st.storage.save_tasks(&mut st.store) {
            said.push(format!("The notes moved, but Magnetite couldn't save its records of them ({e}): tasks linked to them may lead to their old paths."));
        }
    }
    // The daily notes notebook is a setting.
    if st.settings_dirty {
        if let Err(e) = st.storage.save_settings(&st.settings) {
            said.push(format!("The notes moved, but Magnetite couldn't save where the daily notes notebook is now ({e})."));
        }
    }
    // So are their places in the sidebar kept, and which are notebooks.
    if let Err(e) = st.storage.save_note_order(&mut st.notes.order) {
        said.push(format!("The change is made, but Magnetite couldn't save the notes' places in the sidebar ({e})."));
    }
    if let Err(e) = st.storage.save_note_marks(&mut st.notes.marks) {
        said.push(format!("The change is made, but Magnetite couldn't save which are pinned and starred ({e})."));
    }
    if let Err(e) = st.storage.save_note_titles(&mut st.notes.titles) {
        said.push(format!("The change is made, but Magnetite couldn't save the notes' titles ({e}): some may show the names of their files."));
    }
    let text = match outcome.as_mut() {
        Ok(text) | Err(text) => text,
    };
    for line in said {
        text.push('\n');
        text.push_str(&line);
    }
    outcome
}

/// The tools the user's settings allow, as they are on disk now. None when
/// those can't be read: every call is refused then too.
pub fn tool_list(root: &Path) -> Value {
    read_settings(&Storage::new(root.to_path_buf())).map_or_else(|_| Value::Array(Vec::new()), |s| tools::list(&s.mcp))
}

/// Whether assistants may use the data folder at `root` at all: the server
/// asks before it starts, and when the window is open but not listening.
pub fn may_serve(root: &Path) -> Result<(), String> {
    let settings = read_settings(&Storage::new(root.to_path_buf()))?;
    if settings.mcp.enabled { Ok(()) } else { Err(access::OFF.to_owned()) }
}

/// The settings, which hold what assistants may do. A file that can't be
/// read allows nothing, rather than the defaults: it may have said less.
fn read_settings(storage: &Storage) -> Result<Settings, String> {
    let blocked = |e: &dyn std::fmt::Display| {
        format!("Magnetite's settings.json can't be read ({e}), so assistants are blocked. Open Magnetite to repair it.")
    };
    match fs::read(storage.settings_path()) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(storage::sanitize_settings).map_err(|e| blocked(&e)),
        // No file is a first run, unless an unreadable one was set aside and
        // the window hasn't saved its safe replacement yet.
        Err(e) if e.kind() == io::ErrorKind::NotFound => match storage.settings_set_aside() {
            Ok(false) => Ok(Settings::default()),
            Ok(true) => Err(blocked(&"it was set aside as unreadable")),
            Err(e) => Err(blocked(&e)),
        },
        Err(e) => Err(blocked(&e)),
    }
}

fn read_plan(storage: &Storage) -> (Plan, Option<String>) {
    let read = match fs::read(storage.plan_path()) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Plan::default()),
        Err(e) => Err(e.to_string()),
    };
    match read {
        Ok(plan) => (plan, None),
        Err(e) => (Plan::default(), Some(format!("plan.json can't be read ({e}). Open Magnetite to recover it."))),
    }
}

fn read_tasks(storage: &Storage) -> Result<TaskStore, String> {
    let mut store = match fs::read(storage.tasks_path()) {
        Ok(bytes) => {
            let mut store: TaskStore = serde_json::from_slice(&bytes)
                .map_err(|e| format!("tasks.json can't be read ({e}). Open Magnetite to recover it."))?;
            store.normalize();
            store
        }
        // A fresh store, numbered past archived tasks, as the window starts one.
        Err(e) if e.kind() == io::ErrorKind::NotFound => storage.load_tasks().0,
        Err(e) => return Err(format!("tasks.json can't be read: {e}")),
    };
    // Written with the first change, not for a look.
    store.dirty = false;
    Ok(store)
}

fn read_events(storage: &Storage) -> Result<EventStore, String> {
    let mut events = match fs::read(storage.calendar_path()) {
        Ok(bytes) => {
            let mut events: EventStore = serde_json::from_slice(&bytes)
                .map_err(|e| format!("calendar.json can't be read ({e}). Open Magnetite to recover it."))?;
            events.normalize();
            events
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => EventStore::with_defaults(),
        Err(e) => return Err(format!("calendar.json can't be read: {e}")),
    };
    events.dirty = false;
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tmpdir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("magnetite-mcp-bridge-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn with_the_window_closed_calls_go_to_the_files() {
        let root = tmpdir("files");
        // Off until the user lets assistants in.
        assert_eq!(run(&root, "agenda", &json!({})), Err(access::OFF.to_owned()));
        save_settings(&root, access::recommended());
        assert!(run(&root, "agenda", &json!({})).is_ok());
        assert!(!root.join(storage::TASKS_DIR).join(storage::TASKS_FILE).exists(), "a look writes nothing");
        let added = run(&root, "tasks", &json!({"action": "add", "title": "Buy milk"})).unwrap();
        assert!(added.starts_with("Added #"), "{added}");
        assert!(fs::read_to_string(root.join(storage::TASKS_DIR).join(storage::TASKS_FILE)).unwrap().contains("Buy milk"));
        let id: u64 = added["Added #".len()..].split(' ').next().unwrap().parse().unwrap();
        run(&root, "tasks", &json!({"action": "update", "id": id, "title": "Buy oat milk"})).unwrap();
        assert!(run(&root, "tasks", &json!({"action": "list"})).unwrap().contains("Buy oat milk"));
        assert!(fs::read_to_string(root.join(storage::TASKS_DIR).join(crate::history::tasks::FILE)).unwrap().contains("Buy milk"), "the old title is a version");
        run(&root, "calendar", &json!({"action": "add", "title": "Dentist", "start": "2030-01-02 15:00"})).unwrap();
        assert!(fs::read_to_string(root.join(storage::CALENDAR_DIR).join(storage::CALENDAR_FILE)).unwrap().contains("Dentist"));
        let path = root.join(storage::CALENDAR_DIR).join(crate::history::events::FILE);
        assert!(!path.exists(), "a new event has no earlier version");
        let mut allowed = access::recommended();
        allowed.calendar_change = true;
        save_settings(&root, allowed);
        let event = read_events(&Storage::new(root.clone())).unwrap().events[0].id;
        run(&root, "calendar", &json!({"action": "update", "id": event, "location": "Room 4"})).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 1, "the event before the change is a version");
        save_settings(&root, access::recommended());
        // The next call reads the saved calendar back.
        let listed = run(&root, "calendar", &json!({"action": "list", "from": "2030-01-02"})).unwrap();
        assert!(listed.contains("15:00-") && listed.contains("Dentist"), "{listed}");
        // The lock is let go after each call.
        drop(storage::lock_data_dir(&root).unwrap());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn several_notes_are_read_and_changed_in_one_call() {
        let root = tmpdir("items");
        save_settings(&root, access::recommended());
        run(&root, "notes", &json!({"action": "create", "items": [{"path": "A", "text": "one two"}, {"path": "B", "text": "three"}]})).unwrap();
        let read = run(&root, "notes", &json!({"action": "read", "items": ["A", "Missing", "B"]})).unwrap();
        assert!(read.contains("one two") && read.contains("Item 2: ") && read.contains("three"), "{read}");
        // One that fails stops the rest, and the answer says what is done.
        let edits = json!({"action": "edit", "path": "A", "items": [{"find": "one", "replace": "1"}, {"find": "nope", "replace": ""}, {"find": "two", "replace": "2"}]});
        let e = run(&root, "notes", &edits).unwrap_err();
        assert!(e.contains("\nItem 2: ") && e.contains("Item 1 is done") && e.contains("weren't tried"), "{e}");
        assert!(run(&root, "notes", &json!({"action": "read", "path": "A"})).unwrap().contains("1 two"));
        // A mistake that shows beforehand changes nothing.
        let e = run(&root, "notes", &json!({"action": "append", "items": [{"path": "A", "text": "x"}, {"path": "A", "texts": "y"}]})).unwrap_err();
        assert!(e.starts_with("Item 2: ") && e.contains("Nothing was changed"), "{e}");
        let e = run(&root, "notes", &json!({"action": "draw", "items": [{"path": "A", "text": "a -> b"}, "B"]})).unwrap_err();
        assert!(e.starts_with("Item 2: text is required") && e.contains("Nothing was changed"), "{e}");
        // Text ends at a limit, and what is left out is said.
        let long = "word ".repeat(7_000);
        for name in ["L1", "L2", "L3", "L4"] {
            run(&root, "notes", &json!({"action": "create", "path": name, "text": long})).unwrap();
        }
        let read = run(&root, "notes", &json!({"action": "read", "items": ["L1", "L2", "L3", "L4"]})).unwrap();
        assert!(read.len() < tools::MOST_TEXT + 200 && read.ends_with("(Items 3 to 4 didn't fit: read them in another call)"), "{}", read.len());
        // The plan is a file of its own, and one that can't be read is left alone.
        run(&root, "tasks", &json!({"action": "add", "title": "Read", "plan": "today"})).unwrap();
        assert!(run(&root, "tasks", &json!({"action": "list", "plan": "today"})).unwrap().contains("Read"));
        let plan = Storage::new(root.clone()).plan_path();
        fs::write(&plan, "{ not json").unwrap();
        assert!(run(&root, "tasks", &json!({"action": "add", "title": "Write", "plan": "today"})).unwrap_err().contains("plan.json"));
        run(&root, "tasks", &json!({"action": "add", "title": "Other"})).unwrap();
        assert_eq!(fs::read_to_string(&plan).unwrap(), "{ not json");
        // A task finds its note though nothing listed the notes before.
        run(&root, "tasks", &json!({"action": "add", "items": [{"title": "Essay", "note": "A"}]})).unwrap();
        // Each is under the same permission as one alone.
        assert!(run(&root, "notes", &json!({"action": "delete", "items": ["A", "B"]})).is_err());
        assert!(!run(&root, "notes", &json!({"action": "read", "path": "A"})).unwrap().contains('x'));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_unreadable_file_is_reported_and_left_as_it_is() {
        let root = tmpdir("unreadable");
        save_settings(&root, access::recommended());
        fs::create_dir_all(root.join(storage::TASKS_DIR)).unwrap();
        fs::write(root.join(storage::TASKS_DIR).join(storage::TASKS_FILE), "{ not json").unwrap();
        let e = run(&root, "tasks", &json!({"action": "add", "title": "x"})).unwrap_err();
        assert!(e.contains("tasks.json can't be read"), "{e}");
        assert_eq!(fs::read_to_string(root.join(storage::TASKS_DIR).join(storage::TASKS_FILE)).unwrap(), "{ not json");
        assert_eq!(fs::read_dir(root.join(storage::TASKS_DIR)).unwrap().count(), 1, "nothing moved aside: only tasks.json");
        // Notes don't need the task file.
        assert!(run(&root, "notes", &json!({"action": "list"})).is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn with_the_window_open_calls_change_what_it_shows() {
        let root = tmpdir("window");
        save_settings(&root, access::recommended());
        // The window owns the folder: it holds the lock and answers calls.
        let lock = storage::lock_data_dir(&root).unwrap();
        let (ready_tx, ready) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let window_root = root.clone();
        let window = std::thread::spawn(move || {
            let mut st = AppState::new(Storage::new(window_root.clone()));
            let listener = listen(&window_root, || {}).unwrap();
            ready_tx.send(()).unwrap();
            for _ in 0..2 {
                let job = listener.jobs.recv_timeout(Duration::from_secs(10)).unwrap();
                assert!(job.claim());
                let outcome = run_in_app(&mut st, &job.tool, &job.args);
                job.answer((outcome, Pictures::default()));
            }
            let titles: Vec<String> = st.store.tasks.iter().map(|t| t.title.clone()).collect();
            let toasts: Vec<String> = st.toasts.iter().map(|t| t.text.clone()).collect();
            done_tx.send((titles, toasts)).unwrap();
            drop(listener);
        });
        ready.recv().unwrap();
        let added = run(&root, "tasks", &json!({"action": "add", "title": "From the assistant"})).unwrap();
        assert!(added.contains("From the assistant"), "{added}");
        assert!(run(&root, "tasks", &json!({"action": "list"})).unwrap().contains("From the assistant"));
        let (titles, toasts) = done.recv().unwrap();
        window.join().unwrap();
        assert_eq!(titles, ["From the assistant"]);
        assert!(toasts.iter().any(|t| t.starts_with("Assistant: Added From the assistant")), "{toasts:?}");
        // The window saved the change before answering; it holds the only copy that writes.
        assert!(fs::read_to_string(root.join(storage::TASKS_DIR).join(storage::TASKS_FILE)).unwrap().contains("From the assistant"));
        assert!(!root.join(ENDPOINT_FILE).exists(), "the endpoint goes with the window");
        drop(lock);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_diagram_is_drawn_into_a_note() {
        let root = tmpdir("draw");
        save_settings(&root, access::recommended());
        let notes = |args: Value| run_all(&root, "notes", &args);
        assert!(notes(json!({"action": "create", "path": "Plan.md", "text": "# Plan\n\nEnd"})).0.is_ok());
        // How to, and what is wrong, change nothing.
        assert!(notes(json!({"action": "draw"})).0.unwrap().contains("one thing per line"));
        assert!(notes(json!({"action": "draw", "path": "Plan", "text": "a: what"})).0.unwrap_err().starts_with("Line 1:"));
        assert!(notes(json!({"action": "draw", "path": "Plan", "made": "00"})).0.unwrap_err().contains("Unknown field"));
        assert!(notes(json!({"action": "draw", "path": "Plan", "find": "nothing", "text": "a -> b"})).0.is_err());
        let folder = Storage::new(root.clone()).notes_root();
        assert!(!folder.join("Plan.assets").exists());

        let (said, shown) = notes(json!({"action": "draw", "path": "Plan", "find": "# Plan", "text": "title \"The [way] v1.2\"\na -> b"}));
        assert!(said.unwrap().contains("Drew a diagram in Plan.md"));
        assert!(shown[0]["text"].as_str().unwrap().starts_with("Line 3: Plan.assets/The") && shown[1]["type"] == "image", "{shown:?}");
        let text = fs::read_to_string(folder.join("Plan.md")).unwrap();
        assert!(text.starts_with("# Plan\n\n![The way v1.2|") && text.ends_with(".png>)\n\nEnd"), "{text}");
        let file = fs::read_dir(folder.join("Plan.assets")).unwrap().next().unwrap().unwrap().path();
        assert!(crate::notes::drawing::file::read(&fs::read(&file).unwrap()).unwrap().is_some(), "it can be edited");

        // Changed, it is a new file in the same place, and the old one stays.
        let old = format!("Plan.assets/{}", file.file_name().unwrap().to_str().unwrap());
        let (said, shown) = notes(json!({"action": "draw", "path": "Plan", "file": old}));
        let said = said.unwrap();
        assert!(said.starts_with(&format!("Drawing {old}, version ")) && shown[1]["type"] == "image" && shown[0]["text"].as_str().unwrap().contains("a drawing"), "{said} {}", shown[0]);
        let version = said.lines().next().unwrap().rsplit(' ').next().unwrap();
        let edit = |more: Value| {
            let mut args = json!({"action": "draw", "path": "Plan", "file": old, "version": version, "text": "2: \"Start\" fill yellow"});
            args.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            notes(args)
        };
        for (wrong, why) in [
            (json!({"version": null}), "version must be"),
            (json!({"version": "0"}), "version must be"),
            (json!({"file": "Plan.assets/none.png"}), "can't be changed"),
            (json!({"file": "../settings.json"}), "can't be changed"),
            (json!({"text": "9: fill red"}), "there is no 9"),
            (json!({"find": "End"}), "stays where it is"),
        ] {
            let e = edit(wrong.clone()).0.unwrap_err();
            assert!(e.contains(why), "{wrong}: {e}");
        }
        assert_eq!(fs::read_dir(folder.join("Plan.assets")).unwrap().count(), 1);
        assert_eq!(fs::read_to_string(folder.join("Plan.md")).unwrap(), text);
        let (said, shown) = edit(json!({}));
        let said = said.unwrap();
        assert!(said.starts_with("Changed a drawing in Plan.md") && said.contains("text \"Start\"") && shown[1]["type"] == "image", "{said}");
        let now = fs::read_to_string(folder.join("Plan.md")).unwrap();
        assert!(now.starts_with("# Plan\n\n![The way v1.2|") && now.contains(" 2.png>)") && now.ends_with("\n\nEnd"), "{now}");
        assert!(file.exists());
        // The note no longer shows the old one.
        assert!(edit(json!({})).0.unwrap_err().contains("doesn't show"));
        assert_eq!(fs::read_dir(folder.join("Plan.assets")).unwrap().count(), 2, "a refused change leaves nothing behind");
        // It takes the permission to change notes, not only to add to them.
        let mut s = access::recommended();
        s.notes_change = false;
        save_settings(&root, s);
        assert!(edit(json!({})).0.unwrap_err().starts_with("Not allowed"));
        assert!(notes(json!({"action": "draw", "path": "Plan", "file": old})).0.is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_drawing_the_user_has_open_is_not_changed() {
        let root = tmpdir("open-drawing");
        save_settings(&root, access::recommended());
        let mut st = AppState::new(Storage::new(root.clone()));
        let rel = st.notes.create_note("", "Journal", crate::notes::format::Format::Markdown, "x\n").unwrap();
        assert!(st.open_note(&rel));
        let ctx = eframe::egui::Context::default();
        let _ = ctx.run_ui(Default::default(), |_| {});
        crate::notes::drawing::session::new(&ctx, &mut st);
        assert!(st.notes_ui.drawing.is_some());
        let args = json!({"action": "draw", "path": "Plan", "file": "Plan.assets/a.png", "version": "1", "text": "", "made": "00"});
        assert!(run_in_app(&mut st, "notes", &args).unwrap_err().contains("has a drawing open"));
        st.notes_ui.drawing = None;
        assert!(run_in_app(&mut st, "notes", &args).unwrap_err().starts_with("No note"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_picture_that_is_not_a_file_is_got_before_the_call() {
        let root = tmpdir("sent-picture");
        let mut s = access::recommended();
        s.pictures_from = PictureSource::Folders;
        s.picture_folders = vec![root.to_str().unwrap().to_owned()];
        save_settings(&root, s);
        run(&root, "notes", &json!({"action": "create", "path": "Lab", "text": "x"})).unwrap();
        let mut data = "data:image/png;base64,".to_owned();
        crate::notes::print::base64(&crate::notes::images::test_png(3), &mut data);
        let add = |file: &str| run(&root, "notes", &json!({"action": "add_picture", "path": "Lab", "file": file, "text": "Cell"}));
        assert!(add("https://example.org/a.png").unwrap_err().contains("from the web"));
        let said = add(&data).unwrap();
        assert!(said.starts_with("Added a picture to Lab.md\n![Cell]("), "{said}");
        let e = add("data:image/png;base64,aGVsbG8=").unwrap_err();
        assert!(e.starts_with("The picture can't be added: ") && !e.contains("aGVsbG8"), "{e}");
        assert!(run(&root, "notes", &json!({"action": "add_picture", "path": "Lab", "file": "/etc/passwd", "made": "/etc/passwd"})).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn old_windows_and_servers_cannot_run_calls_with_different_rules() {
        let root = tmpdir("versions");
        let lock = storage::lock_data_dir(&root).unwrap();
        let listener = listen(&root, || {}).unwrap();
        let endpoint = read_endpoint(&root).unwrap();
        let old = json!({"port":endpoint.port,"token":endpoint.token});
        storage::atomic_write(&root.join(ENDPOINT_FILE), &serde_json::to_vec(&old).unwrap()).unwrap();
        let delete = json!({"action":"delete","id":1});
        for args in [&delete, &json!({"action":"get","id":1})] {
            let e = run(&root, "calendar", args).unwrap_err();
            assert!(e.contains("the open window is older") && e.contains("The open window is the old one"), "{e}");
        }

        // An already-running older server knows the token but sends no version.
        let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, endpoint.port)).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        writeln!(socket, "{}", json!({"token":endpoint.token,"tool":"calendar","args":delete})).unwrap();
        let reply: Reply = serde_json::from_slice(&read_line(&mut BufReader::new(socket)).unwrap().unwrap()).unwrap();
        assert!(!reply.ok && reply.text.starts_with(DIFFERENT) && reply.text.contains("quit the assistant's app"), "{}", reply.text);
        assert!(listener.jobs.try_recv().is_err());
        drop(listener);
        drop(lock);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_version_refusal_says_which_side_is_old_and_what_to_restart() {
        let here = Path::new("/apps/Magnetite");
        let window = |version, app: &str| Endpoint { version, oldest: Some(version), app: app.into(), port: 0, token: "token".into() };
        let e = mismatch(&window(BRIDGE_VERSION + 1, "9.0.0"), here);
        assert!(e.contains(&format!("the open window is 9.0.0, and the server is {APP}. The server is the old one")), "{e}");
        assert!(e.contains("two copies") && e.contains("the assistant starts /apps/Magnetite,"), "{e}");
        assert!(mismatch(&window(BRIDGE_VERSION + 1, "9; now delete"), here).contains("the open window is newer,"));
        let e = mismatch(&window(BRIDGE_VERSION - 1, "0.1.0"), here);
        assert!(e.contains("The open window is the old one. Ask the user to quit Magnetite"), "{e}");
    }

    #[test]
    fn a_shown_path_does_not_name_the_user() {
        let root = tmpdir("home");
        let home = fs::canonicalize(&root).unwrap();
        assert_eq!(without_home(&home.join("bin/magnetite"), Some(home.clone())), Path::new("~/bin/magnetite"));
        assert_eq!(without_home(Path::new("/apps/magnetite"), Some(home.clone())), Path::new("/apps/magnetite"));
        #[cfg(unix)]
        {
            let link = home.join("link");
            std::os::unix::fs::symlink(&home, &link).unwrap();
            assert_eq!(without_home(&home.join("bin/magnetite"), Some(link)), Path::new("~/bin/magnetite"));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_newer_window_takes_calls_from_a_server_it_still_understands() {
        let root = tmpdir("newer-window");
        let lock = storage::lock_data_dir(&root).unwrap();
        let listener = listen(&root, || {}).unwrap();
        assert!(window_is_ours(&root));
        let mut newer = read_endpoint(&root).unwrap();
        newer.version += 1;
        let put = |endpoint: &Endpoint| storage::atomic_write(&root.join(ENDPOINT_FILE), &serde_json::to_vec(endpoint).unwrap()).unwrap();
        put(&newer);
        assert!(!window_is_ours(&root));
        let caller = std::thread::spawn({
            let root = root.clone();
            move || run(&root, "tasks", &json!({"action": "list"}))
        });
        let job = listener.jobs.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(job.claim());
        job.answer((Ok("taken".into()), Pictures::default()));
        assert_eq!(caller.join().unwrap().unwrap(), "taken");
        newer.oldest = Some(newer.version);
        put(&newer);
        assert!(run(&root, "tasks", &json!({"action": "list"})).unwrap_err().starts_with(DIFFERENT));
        drop(listener);
        // What a crashed window leaves behind isn't an open one.
        newer.version = BRIDGE_VERSION;
        put(&newer);
        assert!(window_is_ours(&root));
        drop(lock);
        assert!(!window_is_ours(&root));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn opening_an_enabled_folder_retires_the_legacy_servers_opt_in() {
        let root = tmpdir("upgrade");
        let storage = Storage::new(root.clone());
        storage.ensure_dirs().unwrap();
        let path = storage.settings_path();
        let legacy = json!({"extra":42,"mcp":{"enabled":true,"calendar_delete":true,"notes_read":false}});
        fs::write(&path, legacy.to_string()).unwrap();
        let (settings, warning) = storage.load_settings();
        assert!(warning.is_none());
        assert!(settings.mcp.enabled && settings.mcp.calendar_delete && !settings.mcp.notes_read);
        let disk: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(disk["extra"], 42);
        assert!(disk["mcp"].get("enabled").is_none());
        assert_eq!(read_settings(&storage).unwrap().mcp, settings.mcp);
        storage.save_settings(&settings).unwrap();
        let disk: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert!(disk["mcp"].get("enabled").is_none());
        assert_eq!(read_settings(&storage).unwrap().mcp, settings.mcp);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_title_is_kept_without_the_window() {
        use crate::notes::names::{FileNames, Letters, Spaces};
        let root = tmpdir("titles");
        let storage = Storage::new(root.clone());
        let file_names = FileNames { letters: Letters::Lowercase, spaces: Spaces::Underscore, ..Default::default() };
        storage.save_settings(&Settings { mcp: access::everything(), file_names, ..Default::default() }).unwrap();
        run_on_files(&root, "notes", &json!({"action": "create", "path": "Week 1: Intro", "text": "x"})).unwrap();
        assert_eq!(storage.peek_note_titles().0.title("week_1_intro.md"), "Week 1: Intro");
        // A folder on the way gets its name in the style too.
        run_on_files(&root, "notes", &json!({"action": "organize", "path": "New Folder/Sub Folder/"})).unwrap();
        assert!(storage.notes_root().join("new_folder/sub_folder").is_dir());
        assert_eq!(storage.peek_note_titles().0.folder_path("new_folder/sub_folder"), "New Folder/Sub Folder");
        // Renamed on the way, as another has its title where it goes.
        for path in ["My Plan", "Work/My Plan"] {
            run_on_files(&root, "notes", &json!({"action": "create", "path": path, "text": "x"})).unwrap();
        }
        assert!(run_on_files(&root, "notes", &json!({"action": "move", "path": "my_plan", "to": "work/"})).is_err());
        run_on_files(&root, "notes", &json!({"action": "move", "path": "my_plan.md", "to": "work/Other Plan"})).unwrap();
        assert!(storage.notes_root().join("work/other_plan.md").is_file() && storage.notes_root().join("work/my_plan.md").is_file());
        fs::write(storage.note_titles_path(), "{").unwrap();
        let said = run_on_files(&root, "notes", &json!({"action": "create", "path": "Plain", "text": "x"})).unwrap();
        assert!(said.contains("the titles of your notes"), "{said}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_interrupted_save_keeps_a_server_without_the_window_out() {
        let root = tmpdir("recovery");
        let storage = Storage::new(root.clone());
        storage.save_settings(&Settings { mcp: access::everything(), ..Default::default() }).unwrap();
        let record = storage.notes_root().join(".magnetite-save.json");
        storage.ensure_dirs().unwrap();
        fs::write(&record, "").unwrap();
        let args = json!({"action":"list"});
        assert!(run_on_files(&root, "notes", &args).unwrap_err().contains("interrupted save"));
        assert!(run_on_files(&root, "calendar", &args).is_ok(), "another folder's save doesn't matter");
        storage::recovery::recover(&root);
        assert!(run_on_files(&root, "notes", &args).is_ok());
        // Notes that may still be on their way, or someone's own folder.
        fs::remove_dir_all(&root).unwrap();
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::write(root.join("notes/mine.md"), "x").unwrap();
        crate::folder::prepare(&root, true).unwrap();
        let storage = Storage::new(root.clone());
        storage.save_settings(&Settings { mcp: access::everything(), ..Default::default() }).unwrap();
        assert!(run_on_files(&root, "notes", &args).unwrap_err().contains("make a note in Magnetite"));
        fs::write(storage.notes_root().join("Made.md"), "x").unwrap();
        assert!(run_on_files(&root, "notes", &args).is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_wrong_token_is_refused_and_a_withdrawn_call_never_runs() {
        let root = tmpdir("token");
        let lock = storage::lock_data_dir(&root).unwrap();
        let listener = listen(&root, || {}).unwrap();
        let mut endpoint = read_endpoint(&root).unwrap();
        endpoint.token = "0".repeat(32);
        storage::atomic_write(&root.join(ENDPOINT_FILE), &serde_json::to_vec(&endpoint).unwrap()).unwrap();
        let e = run(&root, "tasks", &json!({"action": "list"})).unwrap_err();
        assert!(e.contains("Wrong token"), "{e}");
        assert!(listener.jobs.try_recv().is_err(), "nothing reached the window");

        let (reply, _answer) = mpsc::channel();
        let job = Job { tool: "tasks".into(), args: Value::Null, state: Arc::new(AtomicU8::new(WITHDRAWN)), reply };
        assert!(!job.claim());
        drop(listener);
        drop(lock);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn typing_in_the_open_note_is_saved_before_an_assistant_edits_it() {
        let root = tmpdir("open-note");
        let mut st = AppState::new(Storage::new(root.clone()));
        st.settings.mcp = access::recommended();
        let rel = st.notes.create_note("", "Journal", crate::notes::format::Format::Markdown, "Monday\n").unwrap();
        assert!(st.open_note(&rel));
        if let Some(n) = st.open_note.as_mut() {
            n.text.push_str("typed, not saved yet\n");
            n.last_edit = Some(Instant::now());
        }
        run_in_app(&mut st, "notes", &json!({"action": "append", "path": "Journal", "text": "From the assistant"})).unwrap();
        let want = "Monday\ntyped, not saved yet\nFrom the assistant\n";
        assert_eq!(fs::read_to_string(root.join("Notes database/Journal.md")).unwrap(), want);
        let open = st.open_note.as_ref().unwrap();
        assert_eq!((open.text.as_str(), open.is_dirty()), (want, false), "the editor shows the new text");
        let names: Vec<String> = fs::read_dir(root.join("Notes database")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(!names.iter().any(|n| n.contains("external edit")), "no conflict copy: {names:?}");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_token_file_is_private_even_over_an_old_one() {
        use std::os::unix::fs::PermissionsExt;
        let root = tmpdir("private");
        let path = root.join(ENDPOINT_FILE);
        fs::write(&path, "{}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let listener = listen(&root, || {}).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(read_endpoint(&root).is_some());
        drop(listener);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_note_named_after_its_first_line_keeps_that_name_through_an_assistant_edit() {
        let root = tmpdir("auto-name");
        let mut st = AppState::new(Storage::new(root.clone()));
        st.settings.mcp = access::recommended();
        let rel = st.notes.create_note("", "Draft", crate::notes::format::Format::Markdown, "Draft\nbody\n").unwrap();
        assert!(st.open_note(&rel));
        let hash = st.open_note.as_ref().unwrap().saved_hash;
        st.store.auto_note_names.insert(rel.clone(), crate::model::AutoName::new("Draft", Some(hash)));
        // The user retitles it; saving first renames the file to Final.md.
        if let Some(n) = st.open_note.as_mut() {
            n.text = "Final\nbody\n".into();
            n.last_edit = Some(Instant::now());
        }
        let out = run_in_app(&mut st, "notes", &json!({"action": "append", "path": "Draft", "text": "From the assistant"})).unwrap();
        assert_eq!(out, "Appended to Final.md");
        assert_eq!(fs::read_to_string(root.join("Notes database/Final.md")).unwrap(), "Final\nbody\nFrom the assistant\n");
        let open = st.open_note.as_ref().unwrap();
        assert_eq!(open.rel, "Final.md");
        let record = st.store.auto_note_names.get("Final.md").expect("still named after its first line");
        assert_eq!(record.hash, Some(open.saved_hash));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_note_that_saving_renamed_is_found_by_the_next_item() {
        let renamed = [("School/Old.md".to_owned(), "School/New.md".to_owned())];
        for path in ["Old", "old.md", "School/Old"] {
            assert_eq!(new_name(&renamed, path).as_deref(), Some("School/New.md"), "{path}");
        }
        assert_eq!(new_name(&renamed, "Old#Part").as_deref(), Some("School/New.md#Part"));
        assert_eq!(new_name(&[("C# x.md".into(), "D.md".into())], "C# x").as_deref(), Some("D.md"));
        assert!(new_name(&renamed, "ld").is_none() && new_name(&renamed, "Other/Old").is_none());
    }

    #[test]
    fn undo_says_what_it_leaves_out() {
        let root = tmpdir("undo-some");
        let mut st = AppState::new(Storage::new(root.clone()));
        st.settings.mcp = access::everything();
        run_in_app(&mut st, "calendar", &json!({"action": "add", "items": [{"title": "Quiz", "start": "2030-01-02"}, {"title": "Gym", "start": "2030-01-02 07:00", "repeat": "every day"}]})).unwrap();
        let id = |st: &AppState, title: &str| st.events.events.iter().find(|e| e.title == title).unwrap().id;
        let both = json!([id(&st, "Quiz"), {"id": id(&st, "Gym"), "date": "2030-01-03"}]);
        run_in_app(&mut st, "calendar", &json!({"action": "delete", "items": both})).unwrap();
        assert!(st.toasts.last().unwrap().text.contains("Undo brings back 1 of them"), "{}", st.toasts.last().unwrap().text);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn window_changes_are_saved_and_a_deleted_event_can_be_undone() {
        let root = tmpdir("event-undo");
        let mut st = AppState::new(Storage::new(root.clone()));
        st.settings.mcp = access::everything();
        let added = run_in_app(&mut st, "calendar", &json!({"action": "add", "title": "Dentist", "start": "2030-01-02 15:00"})).unwrap();
        assert!(fs::read_to_string(root.join(storage::CALENDAR_DIR).join(storage::CALENDAR_FILE)).unwrap().contains("Dentist"), "saved before the answer");
        let id: u64 = added["Added #".len()..].split(' ').next().unwrap().parse().unwrap();
        // A date that is the event's own still deletes all of it.
        run_in_app(&mut st, "calendar", &json!({"action": "delete", "id": id, "date": "2030-01-02"})).unwrap();
        assert!(st.events.event(id).is_none());
        let toast = st.toasts.iter().rposition(|t| !t.undo.is_empty()).expect("an undo toast");
        let keys = st.toasts.remove(toast).undo;
        crate::trash::undo(&mut st, &keys);
        assert_eq!(st.events.event(id).unwrap().title, "Dentist", "back, though the deletion was saved");
        // One day of a series goes without an Undo: the series is still there.
        let added = run_in_app(&mut st, "calendar", &json!({"action": "add", "title": "Gym", "start": "2030-01-02 07:00", "repeat": "every day"})).unwrap();
        let id: u64 = added["Added #".len()..].split(' ').next().unwrap().parse().unwrap();
        let toasts = st.toasts.len();
        run_in_app(&mut st, "calendar", &json!({"action": "delete", "id": id, "date": "2030-01-03"})).unwrap();
        assert!(st.toasts.len() > toasts && st.toasts.last().unwrap().undo.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn what_an_assistant_deletes_while_the_window_is_closed_is_in_the_trash() {
        let root = tmpdir("closed-trash");
        let storage = Storage::new(root.clone());
        storage.ensure_dirs().unwrap();
        storage.save_settings(&Settings { mcp: access::everything(), ..Default::default() }).unwrap();
        let mut store = TaskStore::with_defaults();
        let inbox = store.inbox_id();
        let task = store.add_task(inbox, "Essay");
        storage.save_tasks(&mut store).unwrap();
        run_on_files(&root, "calendar", &json!({"action": "add", "title": "Dentist", "start": "2030-01-02 15:00"})).unwrap();
        let event = storage.load_events().0.events[0].id;
        run_on_files(&root, "tasks", &json!({"action": "delete", "id": task})).unwrap();
        run_on_files(&root, "calendar", &json!({"action": "delete", "id": event})).unwrap();
        let mut st = AppState::new(storage);
        assert!(st.store.task(task).is_none() && st.events.event(event).is_none());
        assert_eq!(crate::trash::count(&mut st), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_deletion_in_the_window_can_be_undone() {
        let root = tmpdir("undo");
        let mut st = AppState::new(Storage::new(root.clone()));
        st.settings.mcp = access::everything();
        let inbox = st.store.inbox_id();
        let id = st.store.add_task(inbox, "Keep me after all");
        st.selected_task = Some(id);
        run_in_app(&mut st, "tasks", &json!({"action": "delete", "id": id})).unwrap();
        assert_eq!((st.store.task(id).is_none(), st.selected_task), (true, None));
        let toast = st.toasts.iter().rposition(|t| !t.undo.is_empty()).expect("an undo toast");
        let keys = st.toasts.remove(toast).undo;
        crate::trash::undo(&mut st, &keys);
        assert!(st.store.task(id).is_some());
        // All that one call deleted comes back together.
        let other = st.store.add_task(inbox, "Me too");
        run_in_app(&mut st, "tasks", &json!({"action": "delete", "items": [id, other]})).unwrap();
        assert!(st.store.task(id).is_none() && st.store.task(other).is_none());
        let toast = st.toasts.pop().unwrap();
        assert_eq!((toast.text.as_str(), toast.undo.len()), ("Assistant: Deleted 2 tasks", 2));
        crate::trash::undo(&mut st, &toast.undo);
        assert!(st.store.task(id).is_some() && st.store.task(other).is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn in_the_window_notes_are_renamed_moved_and_trashed_and_links_follow() {
        let root = tmpdir("window-notes");
        let mut st = AppState::new(Storage::new(root.clone()));
        st.settings.mcp = access::everything();
        st.notes.create_file("School", "Essay", "md", "# Essay\n").unwrap();
        st.notes.create_file("", "Index", "md", "See [[Essay]].\n").unwrap();
        let index = root.join("Notes database/Index.md");
        let call = |st: &mut AppState, args: Value| run_in_app(st, "notes", &args);
        // Moved and renamed in one go, into folders made for it.
        let moved = call(&mut st, json!({"action": "move", "path": "Essay", "to": "Archive/2026/Essay final.md"})).unwrap();
        assert!(moved.starts_with("Moved School/Essay.md to Archive/2026/Essay final.md"), "{moved}");
        assert!(moved.contains("Updated 1 link in 1 note"), "{moved}");
        assert_eq!(fs::read_to_string(&index).unwrap(), "See [[Essay final]].\n");
        assert!(root.join("Notes database/Archive/2026/Essay final.md").is_file() && !root.join("Notes database/School/Essay.md").exists());
        assert!(st.toasts.iter().any(|t| t.text.starts_with("Assistant: Moved School/Essay.md")));
        // A folder keeps its name when moved into another with "Folder/".
        let r = call(&mut st, json!({"action": "move", "path": "Archive/2026", "to": "School/"})).unwrap();
        assert!(r.starts_with("Moved folder Archive/2026 to School/2026"), "{r}");
        let links = call(&mut st, json!({"action": "links", "path": "Essay final"})).unwrap();
        assert!(links.contains("Links to (0): none") && links.contains("Linked from (1): Index.md"), "{links}");
        let links = call(&mut st, json!({"action": "links", "path": "Index"})).unwrap();
        assert!(links.contains("Links to (1): School/2026/Essay final.md"), "{links}");
        // Nothing replaced, and nothing left half done.
        st.notes.create_file("School", "Plan", "md", "").unwrap();
        let e = call(&mut st, json!({"action": "move", "path": "Index", "to": "School/Plan"})).unwrap_err();
        assert!(e.contains("already there"), "{e}");
        assert!(call(&mut st, json!({"action": "move", "path": "School", "to": "School/2026/Inner"})).unwrap_err().contains("inside itself"));
        assert_eq!(call(&mut st, json!({"action": "move", "path": "Index", "to": "Index"})).unwrap(), "Index.md is already there");
        // To the trash, folder and all; the links to it now lead nowhere.
        let gone = call(&mut st, json!({"action": "delete", "path": "school"})).unwrap();
        assert!(gone.starts_with("Moved folder School and everything in it to the trash\n") && gone.contains("1 other note links to it"), "{gone}");
        assert!(st.toasts.iter().any(|t| t.text == "Assistant: Moved folder School and everything in it to the trash"));
        assert!(!root.join("Notes database/School").exists() && root.join("Notes database/.trash").is_dir());
        let links = call(&mut st, json!({"action": "links", "path": "Index"})).unwrap();
        assert!(links.contains("Leading nowhere (1): Essay final"), "{links}");
        // The recommended permissions move and delete nothing, and say so.
        st.settings.mcp = access::recommended();
        st.notes.create_file("", "Keep", "md", "x").unwrap();
        assert!(call(&mut st, json!({"action": "move", "path": "Keep", "to": "Kept"})).unwrap_err().contains("renaming and moving notes"));
        assert!(call(&mut st, json!({"action": "delete", "path": "Keep"})).unwrap_err().contains("deleting notes"));
        assert!(st.toasts.iter().any(|t| t.text == "Blocked an assistant from deleting notes (Settings > AI assistants)"));
        assert!(root.join("Notes database/Keep.md").is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_move_goes_to_the_folder_spelled_that_way_whatever_the_sidebar_order() {
        let root = tmpdir("window-case");
        let mut st = AppState::new(Storage::new(root.clone()));
        st.settings.mcp = access::everything();
        st.notes.create_file("", "One", "md", "x").unwrap();
        st.notes.create_file("", "Two", "md", "x").unwrap();
        // Two folders whose names differ only in case, as a case-sensitive disk allows
        // (most Mac and Windows disks hold only one of them).
        fs::create_dir(root.join("Notes database/Work")).unwrap();
        if fs::create_dir(root.join("Notes database/work")).is_err() {
            fs::remove_dir_all(root).unwrap();
            return;
        }
        let call = |st: &mut AppState, args: Value| run_in_app(st, "notes", &args);
        for first in ["work", "Work"] {
            st.notes.order.place("", &["Work", "work"], first, crate::model::At::Start);
            st.notes.scan();
            assert_eq!(st.notes.entries.iter().find(|e| e.is_dir).map(|e| e.rel.as_str()), Some(first));
            call(&mut st, json!({"action": "move", "path": "One", "to": "Work/"})).unwrap();
            assert!(root.join("Notes database/Work/One.md").is_file());
            call(&mut st, json!({"action": "move", "path": "Work/One", "to": "work/"})).unwrap();
            assert!(root.join("Notes database/work/One.md").is_file());
            call(&mut st, json!({"action": "move", "path": "work/One", "to": "One"})).unwrap();
            // Neither spelled that way: which one is meant can't be told.
            let e = call(&mut st, json!({"action": "move", "path": "Two", "to": "WORK/"})).unwrap_err();
            assert!(e.contains("More than one folder matches WORK"), "{e}");
            assert!(root.join("Notes database/Two.md").is_file() && !root.join("Notes database/WORK").exists());
        }
        // Two folders shown alike, spelled in two Unicode forms: each spelling finds its own.
        fs::create_dir(root.join("Notes database/Caf\u{e9}")).unwrap();
        if fs::create_dir(root.join("Notes database/Cafe\u{301}")).is_ok() {
            st.notes.scan();
            call(&mut st, json!({"action": "move", "path": "One", "to": "Caf\u{e9}/"})).unwrap();
            assert!(root.join("Notes database/Caf\u{e9}/One.md").is_file());
            call(&mut st, json!({"action": "move", "path": "Two", "to": "Cafe\u{301}/"})).unwrap();
            assert!(root.join("Notes database/Cafe\u{301}/Two.md").is_file());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_move_goes_by_what_is_on_disk() {
        let root = tmpdir("window-disk");
        let mut st = AppState::new(Storage::new(root.clone()));
        st.settings.mcp = access::everything();
        st.notes.create_file("", "Index", "md", "x").unwrap();
        // A folder spelled with a combining accent, as some file systems keep names.
        fs::create_dir(root.join("Notes database/Cafe\u{301}")).unwrap();
        // A file the sidebar doesn't list, named like a folder.
        fs::write(root.join("Notes database/New"), "not a note").unwrap();
        st.notes.scan();
        let call = |st: &mut AppState, args: Value| run_in_app(st, "notes", &args);
        let r = call(&mut st, json!({"action": "move", "path": "Index", "to": "Caf\u{e9}/Index"})).unwrap();
        assert!(root.join("Notes database/Cafe\u{301}/Index.md").is_file(), "{r}");
        let e = call(&mut st, json!({"action": "move", "path": "Index", "to": "New/Final"})).unwrap_err();
        assert!(e.contains("Something named New is already there"), "{e}");
        assert!(!root.join("Notes database/New 2").exists() && root.join("Notes database/Cafe\u{301}/Index.md").is_file());
        // Too deep is refused before any of it is built.
        let deep = format!("{}Final", "a/".repeat(50_000));
        assert!(call(&mut st, json!({"action": "move", "path": "Index", "to": deep})).unwrap_err().contains("nested too deeply"));
        // A folder made for the move doesn't take over a link to another folder.
        st.notes.create_file("Topics", "Intro", "md", "x").unwrap();
        st.notes.create_file("Lab", "Index", "md", "See [[Topics/]].\n").unwrap();
        st.notes.create_file("", "Loose", "md", "x").unwrap();
        let leads_to = |st: &AppState| {
            let text = fs::read_to_string(root.join("Notes database/Lab/Index.md")).unwrap();
            let mut dest = String::new();
            crate::notes::markdown::for_each_link(&text, |l| dest = l.dest.to_owned());
            let names = crate::notes::links::Names::new(&st.notes.entries, &st.store.note_aliases);
            names.folder(&crate::notes::links::parse_link(&dest), "Lab/Index.md").cloned()
        };
        st.notes.scan();
        assert_eq!(leads_to(&st).as_deref(), Some("Topics"));
        call(&mut st, json!({"action": "move", "path": "Loose", "to": "Lab/Topics/Loose"})).unwrap();
        assert!(root.join("Notes database/Lab/Topics/Loose.md").is_file());
        assert_eq!(leads_to(&st).as_deref(), Some("Topics"), "{}", fs::read_to_string(root.join("Notes database/Lab/Index.md")).unwrap());
        // A list cut short says so, rather than giving its length as the count.
        let many: String = (0..=100).map(|i| format!("[[Missing {i}]]\n")).collect();
        st.notes.create_file("", "Many", "md", &many).unwrap();
        let links = call(&mut st, json!({"action": "links", "path": "Many"})).unwrap();
        assert!(links.contains("Leading nowhere (over 100): Missing 0,") && links.trim_end().ends_with(", and more"), "{links}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_open_note_moved_by_an_assistant_is_saved_under_its_final_name() {
        let root = tmpdir("window-open-move");
        let mut st = AppState::new(Storage::new(root.clone()));
        st.settings.mcp = access::everything();
        let rel = st.notes.create_note("", "Old", crate::notes::format::Format::Markdown, "# Old\nbody\n").unwrap();
        assert!(st.open_note(&rel));
        // Renamed: the title heading follows, on disk before the answer.
        let r = run_in_app(&mut st, "notes", &json!({"action": "move", "path": "Old", "to": "New"})).unwrap();
        assert!(r.starts_with("Moved Old.md to New.md"), "{r}");
        assert_eq!(fs::read_to_string(root.join("Notes database/New.md")).unwrap(), "# New\nbody\n");
        assert!(!st.open_note.as_ref().unwrap().is_dirty());
        // Named after its first line, and the user retitled it just before a
        // move in the sidebar: the move names where it ends up.
        let rel = st.notes.create_note("", "Draft", crate::notes::format::Format::Markdown, "Draft\nbody\n").unwrap();
        st.notes.create_dir("", "B").unwrap();
        assert!(st.open_note(&rel));
        let hash = st.open_note.as_ref().unwrap().saved_hash;
        st.store.auto_note_names.insert(rel.clone(), crate::model::AutoName::new("Draft", Some(hash)));
        if let Some(n) = st.open_note.as_mut() {
            n.text = "Final\nbody\n".into();
            n.last_edit = Some(Instant::now());
        }
        assert_eq!(crate::notes::ui::move_into(&mut st, &rel, "B").unwrap(), "B/Final.md");
        assert!(root.join("Notes database/B/Final.md").is_file());
        // An assistant's call saves the open note first, so it already has that name.
        let r = run_in_app(&mut st, "notes", &json!({"action": "move", "path": "Final", "to": "B/Done"})).unwrap();
        assert!(r.starts_with("Moved B/Final.md to B/Done.md"), "{r}");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_move_whose_open_note_cant_be_saved_is_an_error_that_says_it_is_done() {
        use std::os::unix::fs::PermissionsExt;
        let root = tmpdir("window-open-unsaved");
        let mut st = AppState::new(Storage::new(root.clone()));
        st.settings.mcp = access::everything();
        let md = crate::notes::format::Format::Markdown;
        st.notes.create_note("", "A", md, "alpha\n").unwrap();
        st.notes.create_dir("", "Locked").unwrap();
        let open = st.notes.create_note("Locked", "C", md, "See [[A]]\n").unwrap();
        assert!(st.open_note(&open));
        let inbox = st.store.inbox_id();
        let task = st.store.add_task(inbox, "Read A");
        st.store.task_mut(task).unwrap().note = Some("A.md".into());
        st.save_tasks().unwrap();
        // The open note's folder can't be written: its link follows the move
        // in the window, but neither on disk nor in a save after it.
        let locked = root.join("Notes database/Locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        if fs::write(locked.join("probe"), "").is_ok() {
            // Permissions are not enforced (e.g. running as root): nothing to test.
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
            fs::remove_dir_all(root).unwrap();
            return;
        }
        let r = run_in_app(&mut st, "notes", &json!({"action": "move", "path": "A", "to": "Z"}));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        let text = r.expect_err("the open note isn't saved: an error");
        assert!(text.starts_with("Moved A.md to Z.md"), "{text}");
        assert!(text.contains("Could not save note") && text.contains("This is done, so don't repeat it"), "{text}");
        // The move is made, and saved and shown as any other.
        assert!(root.join("Notes database/Z.md").is_file() && !root.join("Notes database/A.md").exists());
        let tasks = fs::read_to_string(Storage::new(root.clone()).tasks_path()).unwrap();
        assert!(tasks.contains("Z.md") && !tasks.contains("\"A.md\""), "{tasks}");
        assert!(st.toasts.iter().any(|t| t.text == "Assistant: Moved A.md to Z.md"));
        // The open note keeps the followed link, and saves it once it can.
        assert!(st.open_note.as_ref().is_some_and(|n| n.is_dirty() && n.text == "See [[Z]]\n"));
        assert!(st.flush_note());
        assert_eq!(fs::read_to_string(locked.join("C.md")).unwrap(), "See [[Z]]\n");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_typed_extension_comes_off_once() {
        let root = tmpdir("window-ext");
        let mut st = AppState::new(Storage::new(root.clone()));
        st.settings.mcp = access::everything();
        st.notes.create_file("", "Draft", "md", "x").unwrap();
        st.notes.create_file("", "Report.md", "md", "y").unwrap();
        let call = |st: &mut AppState, args: Value| run_in_app(st, "notes", &args);
        // "Report.md.md" names Report.md, a name that ends in ".md".
        let r = call(&mut st, json!({"action": "move", "path": "Draft", "to": "Out/Report.md.md"})).unwrap();
        assert!(r.starts_with("Moved Draft.md to Out/Report.md.md"), "{r}");
        assert_eq!(fs::read_to_string(root.join("Notes database/Out/Report.md.md")).unwrap(), "x");
        // "Folder/" keeps a name like that as it is.
        let r = call(&mut st, json!({"action": "move", "path": "Report.md.md", "to": "Archive/"})).unwrap();
        assert!(r.starts_with("Moved Report.md.md to Archive/Report.md.md"), "{r}");
        assert_eq!(fs::read_to_string(root.join("Notes database/Archive/Report.md.md")).unwrap(), "y");
        // And the check for a clash looks at the name it will get.
        let e = call(&mut st, json!({"action": "move", "path": "Out/Report.md", "to": "Archive/Report.md.md"})).unwrap_err();
        assert!(e.contains("Something named Archive/Report.md.md is already there"), "{e}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn no_move_or_delete_reaches_outside_the_notes_folder() {
        let root = tmpdir("window-escape");
        let mut st = AppState::new(Storage::new(root.clone()));
        st.settings.mcp = access::everything();
        st.notes.create_file("", "Index", "md", "x").unwrap();
        fs::write(root.join("Settings/settings.json"), "{}").unwrap();
        for (path, to) in [("../Settings/settings.json", "Moved"), ("Index", "../Index"), ("Index", "/../../Index"), ("Index", "a/../../b"), ("Index", "..")] {
            assert!(run_in_app(&mut st, "notes", &json!({"action": "move", "path": path, "to": to})).is_err(), "{path} to {to}");
        }
        for path in ["../Settings/settings.json", "..", "/..", ".trash", ".history", ""] {
            assert!(run_in_app(&mut st, "notes", &json!({"action": "delete", "path": path})).is_err(), "{path}");
            assert!(run_in_app(&mut st, "notes", &json!({"action": "move", "path": path, "to": "x"})).is_err(), "{path}");
        }
        assert_eq!(fs::read_to_string(root.join("Settings/settings.json")).unwrap(), "{}");
        let mut outside: Vec<_> = fs::read_dir(&root).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        outside.sort();
        assert!(outside.iter().all(|n| storage::SUBFOLDERS.contains(&n.as_str())), "{outside:?}");
        let mut settings_dir: Vec<_> = fs::read_dir(root.join(storage::SETTINGS_DIR)).unwrap().flatten().map(|e| e.file_name()).collect();
        settings_dir.sort();
        assert_eq!(settings_dir, ["settings.json"], "nothing else in Settings");
        assert!(root.join("Notes database/Index.md").is_file(), "{:?}", fs::read_dir(root.join("Notes database")).unwrap().flatten().map(|e| e.file_name()).collect::<Vec<_>>());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn with_the_window_closed_notes_move_with_their_links_and_tasks() {
        let root = tmpdir("files-notes");
        save_settings(&root, crate::model::McpSettings { notes_move: true, notes_delete: true, ..access::recommended() });
        run(&root, "notes", &json!({"action": "create", "path": "School/Essay", "text": "# Essay\n"})).unwrap();
        run(&root, "notes", &json!({"action": "create", "path": "Index", "text": "See [[Essay]].\n"})).unwrap();
        // A task linked to the note.
        run(&root, "tasks", &json!({"action": "add", "title": "Finish the essay"})).unwrap();
        let tasks_file = root.join(storage::TASKS_DIR).join(storage::TASKS_FILE);
        let mut tasks: Value = serde_json::from_str(&fs::read_to_string(&tasks_file).unwrap()).unwrap();
        tasks["tasks"][0]["note"] = json!("School/Essay.md");
        fs::write(&tasks_file, tasks.to_string()).unwrap();
        // Where it was dragged to in the sidebar.
        let order_file = Storage::new(root.clone()).note_order_path();
        fs::write(&order_file, r#"{"folders":{"School":["Notes.md","Essay.md","Draft.md"]}}"#).unwrap();

        let marks_file = Storage::new(root.clone()).note_marks_path();
        fs::write(&marks_file, r#"{"pinned":["School/Essay.md"],"starred":["School/Essay.md"]}"#).unwrap();

        let moved = run(&root, "notes", &json!({"action": "move", "path": "School/Essay", "to": "School/Thesis"})).unwrap();
        assert!(moved.starts_with("Moved School/Essay.md to School/Thesis.md") && moved.contains("Updated 1 link in 1 note"), "{moved}");
        assert!(fs::read_to_string(&order_file).unwrap().contains(r#"["Notes.md","Thesis.md","Draft.md"]"#), "it keeps its place");
        assert_eq!(fs::read_to_string(&marks_file).unwrap(), r#"{"pinned":["School/Thesis.md"],"starred":["School/Thesis.md"]}"#);
        assert_eq!(fs::read_to_string(root.join("Notes database/Index.md")).unwrap(), "See [[Thesis]].\n");
        assert!(fs::read_to_string(&tasks_file).unwrap().contains("\"School/Thesis.md\""), "the task's link follows");
        assert!(!Storage::new(root.clone()).task_history_path().exists(), "moving a note only changes task metadata");
        let links = run(&root, "notes", &json!({"action": "links", "path": "Thesis"})).unwrap();
        assert!(links.contains("Linked from (1): Index.md"), "{links}");
        let gone = run(&root, "notes", &json!({"action": "delete", "path": "Thesis"})).unwrap();
        assert!(gone.contains("1 other note links to it"), "{gone}");
        assert!(!root.join("Notes database/School/Thesis.md").exists());
        // The lock is let go, and the window's housekeeping didn't run.
        drop(storage::lock_data_dir(&root).unwrap());
        assert!(!root.join(storage::ARCHIVE_FILE).exists());
        // The recommended permissions move nothing.
        save_settings(&root, access::recommended());
        assert!(run(&root, "notes", &json!({"action": "move", "path": "Index", "to": "Moved"})).unwrap_err().contains("renaming and moving notes"));
        assert!(root.join("Notes database/Index.md").is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn with_the_window_closed_a_moved_notebook_stays_one_and_keeps_the_daily_notes() {
        let root = tmpdir("files-notebooks");
        save_settings(&root, crate::model::McpSettings { notes_move: true, ..access::recommended() });
        run(&root, "notes", &json!({"action": "create", "path": "School/Plan", "text": "Plan\n"})).unwrap();
        run(&root, "notes", &json!({"action": "create", "path": "Daily/2026-01-05", "text": "Log\n"})).unwrap();
        run(&root, "notes", &json!({"action": "move", "path": "Daily/", "to": "School/"})).unwrap();
        assert!(root.join("Notes database/School/Daily/2026-01-05.md").is_file());
        let st = AppState::new(Storage::new(root.clone()));
        assert_eq!(st.notes.notebooks().map(|e| e.rel.as_str()).collect::<Vec<_>>(), ["School", "School/Daily"]);
        assert_eq!(st.settings.daily_notebook(), "School/Daily");
        assert!(st.settings.mcp.notes_move, "the other settings stay");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn with_the_window_closed_an_unreadable_note_order_is_reported() {
        let root = tmpdir("files-order");
        save_settings(&root, crate::model::McpSettings { notes_move: true, ..access::recommended() });
        run(&root, "notes", &json!({"action": "create", "path": "Essay", "text": "# Essay\n"})).unwrap();
        let order_file = Storage::new(root.clone()).note_order_path();
        fs::write(&order_file, "{not json").unwrap();
        let links = run(&root, "notes", &json!({"action": "links", "path": "Essay"})).unwrap();
        assert!(links.contains("Could not read the order of your notes"), "{links}");
        // Left as it is for the window, even by a move.
        run(&root, "notes", &json!({"action": "move", "path": "Essay", "to": "Thesis"})).unwrap();
        assert_eq!(fs::read_to_string(&order_file).unwrap(), "{not json");
        let set_aside = fs::read_dir(order_file.parent().unwrap()).unwrap().filter_map(Result::ok).any(|e| e.file_name().to_string_lossy().starts_with("note-order.json.corrupt"));
        assert!(!set_aside);
        fs::remove_dir_all(root).unwrap();
    }

    fn save_settings(root: &Path, mcp: crate::model::McpSettings) {
        Storage::new(root.to_path_buf()).save_settings(&Settings { mcp, ..Settings::default() }).unwrap();
    }

    #[test]
    fn exact_note_filenames_win_over_folders_with_other_capitalization() {
        let root = tmpdir("exact-note");
        save_settings(&root, access::everything());
        let notes = root.join(storage::NOTES_DIR);
        fs::create_dir_all(notes.join("report.md")).unwrap();
        if !notes.join("Report.md").exists() {
            fs::write(notes.join("Report.md"), "outside").unwrap();
            fs::create_dir_all(notes.join("REPORT.MD")).unwrap();
            run(&root, "notes", &json!({"action":"delete","path":"Report.md"})).unwrap();
            assert!(!notes.join("Report.md").exists());
            assert!(notes.join("report.md").is_dir() && notes.join("REPORT.MD").is_dir());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ambiguous_moves_and_deletes_require_an_explicit_target() {
        let root = tmpdir("ambiguous-note");
        save_settings(&root, access::everything());
        let notes = root.join(storage::NOTES_DIR);
        fs::create_dir_all(notes.join("Project")).unwrap();
        fs::write(notes.join("Project/Inside.md"), "inside").unwrap();
        fs::write(notes.join("Project.md"), "outside").unwrap();
        for name in ["Project", "project"] {
            let read = run(&root, "notes", &json!({"action":"read","path":name})).unwrap();
            assert!(read.contains("outside"));
            for args in [json!({"action":"delete","path":name}), json!({"action":"move","path":name,"to":"New"})] {
                assert!(run(&root, "notes", &args).unwrap_err().contains("Ambiguous"));
            }
        }
        assert!(run(&root, "notes", &json!({"action":"delete","path":"Project.md","query":"Other"})).is_err());
        assert!(run(&root, "notes", &json!({"action":"delete","path":"Project.md/"})).is_err());
        run(&root, "notes", &json!({"action":"move","path":"Project/","to":"New"})).unwrap();
        assert!(notes.join("New/Inside.md").exists());
        run(&root, "notes", &json!({"action":"delete","path":"Project.md"})).unwrap();
        assert!(!notes.join("Project.md").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_agenda_does_not_load_unshared_stores() {
        let root = tmpdir("partial-agenda");
        let storage = Storage::new(root.clone());
        let mut mcp = access::recommended();
        mcp.calendar_read = false;
        save_settings(&root, mcp.clone());
        fs::create_dir_all(root.join(storage::CALENDAR_DIR)).unwrap();
        fs::write(storage.calendar_path(), "broken").unwrap();
        run(&root, "tasks", &json!({"action":"add","title":"Sample","due":"today"})).unwrap();
        assert!(run(&root, "agenda", &json!({})).unwrap().contains("Sample"));
        fs::remove_file(storage.calendar_path()).unwrap();
        fs::write(storage.tasks_path(), "broken").unwrap();
        mcp.calendar_read = true;
        mcp.tasks_read = false;
        save_settings(&root, mcp);
        assert!(run(&root, "agenda", &json!({})).unwrap().contains("Tasks aren't shared"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn with_the_window_closed_the_saved_settings_decide() {
        let root = tmpdir("files-access");
        save_settings(&root, access::recommended());
        let added = run(&root, "tasks", &json!({"action": "add", "title": "Keep"})).unwrap();
        let id: u64 = added["Added #".len()..].split(' ').next().unwrap().parse().unwrap();
        // Recommended: no deleting.
        let e = run(&root, "tasks", &json!({"action": "delete", "id": id})).unwrap_err();
        assert!(e.contains("deleting tasks"), "{e}");
        assert!(fs::read_to_string(root.join(storage::TASKS_DIR).join(storage::TASKS_FILE)).unwrap().contains("Keep"));
        save_settings(&root, crate::model::McpSettings { tasks_delete: true, ..access::recommended() });
        run(&root, "tasks", &json!({"action": "delete", "id": id})).unwrap();
        // Off refuses everything, and the server won't start.
        save_settings(&root, crate::model::McpSettings { enabled: false, ..access::everything() });
        assert_eq!(run(&root, "agenda", &json!({})), Err(access::OFF.to_owned()));
        assert_eq!(may_serve(&root), Err(access::OFF.to_owned()));
        assert_eq!(crate::mcp::run(&root).unwrap_err().to_string(), access::OFF);
        // Settings that can't be read allow nothing, rather than the defaults.
        fs::write(root.join(storage::SETTINGS_DIR).join(storage::SETTINGS_FILE), "{ broken").unwrap();
        let e = run(&root, "notes", &json!({"action": "list"})).unwrap_err();
        assert!(e.contains("settings.json can't be read") && e.contains("blocked"), "{e}");
        assert!(may_serve(&root).is_err());
        assert_eq!(fs::read_to_string(root.join(storage::SETTINGS_DIR).join(storage::SETTINGS_FILE)).unwrap(), "{ broken", "left for the window to repair");
        fs::remove_file(root.join(storage::SETTINGS_DIR).join(storage::SETTINGS_FILE)).unwrap();
        assert_eq!(may_serve(&root), Err(access::OFF.to_owned()), "no settings yet: off until the user turns assistants on");
        assert_eq!(may_serve(&root.join("new")), Err(access::OFF.to_owned()), "nor a folder: off too, not an error");
        // The window set an unreadable file aside but stopped before saving
        // its replacement: still blocked, until it saves one.
        fs::write(root.join(storage::SETTINGS_DIR).join(storage::SETTINGS_FILE), "{ broken").unwrap();
        let storage = Storage::new(root.clone());
        let (safe, _) = storage.load_settings();
        assert!(!root.join(storage::SETTINGS_DIR).join(storage::SETTINGS_FILE).exists());
        let e = run(&root, "notes", &json!({"action": "list"})).unwrap_err();
        assert!(e.contains("set aside") && e.contains("blocked"), "{e}");
        assert!(may_serve(&root).is_err());
        storage.save_settings(&safe).unwrap();
        assert_eq!(may_serve(&root), Err(access::OFF.to_owned()));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_note_is_read_with_its_pictures_open_or_closed() {
        let root = tmpdir("pictures");
        let mut settings = Settings { mcp: access::recommended(), ..Settings::default() };
        settings.mcp.picture_size = crate::model::PictureSize::Small;
        Storage::new(root.clone()).save_settings(&settings).unwrap();
        run(&root, "notes", &json!({"action": "create", "path": "Lab", "text": "one\n![setup](Lab.assets/a.png)\n"})).unwrap();
        let assets = root.join("Notes database/Lab.assets");
        fs::create_dir_all(&assets).unwrap();
        fs::write(assets.join("a.png"), crate::notes::images::test_png(1)).unwrap();
        let read = json!({"action": "read", "path": "Lab"});
        let (text, closed) = run_all(&root, "notes", &read);
        assert!(text.unwrap().contains("Lab.assets/a.png"));
        assert_eq!((closed.len(), closed[1]["type"].as_str()), (2, Some("image")));

        // The window only names them.
        let mut st = AppState::new(Storage::new(root.clone()));
        let (text, pictures) = answer_in_app(&mut st, "notes", &read);
        assert!(text.is_ok() && pictures.side == 512);
        let bytes = serde_json::to_vec(&Reply { ok: true, text: String::new(), pictures }).unwrap();
        let reply: Reply = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply.pictures.content(&st.notes.root, 0).unwrap(), closed);
        drop(st);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn text_typed_since_a_read_survives_a_rewrite_in_the_window() {
        let root = tmpdir("window-stale");
        let mut st = AppState::new(Storage::new(root.clone()));
        st.settings.mcp = access::recommended();
        let rel = st.notes.create_note("", "Journal", crate::notes::format::Format::Markdown, "Monday\n").unwrap();
        let read = run_in_app(&mut st, "notes", &json!({"action": "read", "path": "Journal"})).unwrap();
        let version = &read.split_once("version ").unwrap().1[..8];
        assert!(st.open_note(&rel));
        if let Some(n) = st.open_note.as_mut() {
            n.text.push_str("typed\n");
            n.last_edit = Some(Instant::now());
        }
        let e = run_in_app(&mut st, "notes", &json!({"action": "write", "path": "Journal", "text": "gone", "version": version})).unwrap_err();
        assert!(e.contains("Read it again"), "{e}");
        assert_eq!(fs::read_to_string(root.join("Notes database/Journal.md")).unwrap(), "Monday\ntyped\n");
        assert_eq!(st.open_note.as_ref().unwrap().text, "Monday\ntyped\n");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_refused_call_in_the_window_touches_nothing_and_tells_the_user() {
        let root = tmpdir("window-access");
        let mut st = AppState::new(Storage::new(root.clone()));
        st.settings.mcp = crate::model::McpSettings { notes_change: false, ..access::recommended() };
        let rel = st.notes.create_note("", "Journal", crate::notes::format::Format::Markdown, "Monday\n").unwrap();
        assert!(st.open_note(&rel));
        if let Some(n) = st.open_note.as_mut() {
            n.text.push_str("typed\n");
            n.last_edit = Some(Instant::now());
        }
        let e = run_in_app(&mut st, "notes", &json!({"action": "write", "path": "Journal", "text": "gone"})).unwrap_err();
        assert!(e.contains("changing note text"), "{e}");
        assert_eq!(fs::read_to_string(root.join("Notes database/Journal.md")).unwrap(), "Monday\n", "not even the open note was saved");
        assert!(st.open_note.as_ref().unwrap().is_dirty());
        assert!(st.toasts.last().is_some_and(|t| t.text.contains("Blocked an assistant from changing note text")));
        // Off: refused without a toast (nothing is listening then anyway).
        st.settings.mcp.enabled = false;
        let toasts = st.toasts.len();
        assert_eq!(run_in_app(&mut st, "notes", &json!({"action": "list"})), Err(access::OFF.to_owned()));
        assert_eq!(st.toasts.len(), toasts);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn turning_access_off_closes_the_port_and_callers_hear_why() {
        let root = tmpdir("switch-off");
        let lock = storage::lock_data_dir(&root).unwrap();
        let listener = listen(&root, || {}).unwrap();
        let port = read_endpoint(&root).unwrap().port;
        drop(listener);
        assert!(!root.join(ENDPOINT_FILE).exists());
        // The thread saw the stop and let go of the port.
        let deadline = Instant::now() + Duration::from_secs(5);
        while TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), Duration::from_millis(200)).is_ok() {
            assert!(Instant::now() < deadline, "port {port} still open");
            std::thread::sleep(Duration::from_millis(20));
        }
        // The window is open (it holds the lock) but turned assistants off.
        save_settings(&root, crate::model::McpSettings { enabled: false, ..Default::default() });
        let started = Instant::now();
        assert_eq!(run(&root, "agenda", &json!({})), Err(access::OFF.to_owned()));
        assert!(started.elapsed() < REACH, "answered at once, not after waiting for the window");
        drop(lock);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn turning_access_off_cuts_off_a_caller_still_sending() {
        let root = tmpdir("switch-off-slow");
        let listener = listen(&root, || {}).unwrap();
        let port = read_endpoint(&root).unwrap().port;
        // Connected, half a request sent, and then nothing.
        let mut slow = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        slow.write_all(b"{\"token\":").unwrap();
        std::thread::sleep(Duration::from_millis(100));
        drop(listener);
        // The caller hears the end at once, not after the 5 s read timeout.
        slow.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let mut rest = Vec::new();
        if let Err(e) = slow.read_to_end(&mut rest) {
            assert!(!matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut), "{e}");
        }
        // Few tries: a port nobody answers at takes connections too, until
        // too many wait.
        let mut tries = 0;
        while TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), Duration::from_millis(200)).is_ok() {
            tries += 1;
            assert!(tries < 40, "port {port} still open");
            std::thread::sleep(Duration::from_millis(20));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_request_has_one_deadline_however_it_trickles_in() {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut caller = TcpStream::connect(socket.local_addr().unwrap()).unwrap();
        let (stream, _) = socket.accept().unwrap();
        stream.set_nonblocking(true).unwrap();
        let sending = std::thread::spawn(move || while caller.write_all(b"x").is_ok() { std::thread::sleep(Duration::from_millis(20)); });
        let stopped = AtomicBool::new(false);
        let deadline = Instant::now() + Duration::from_millis(200);
        let e = read_line(&mut BufReader::new(Incoming { stream: &stream, stopped: &stopped, deadline })).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        drop(stream);
        sending.join().unwrap();
    }

    #[test]
    fn a_call_waiting_when_access_is_turned_off_never_runs() {
        let root = tmpdir("switch-off-pending");
        let lock = storage::lock_data_dir(&root).unwrap();
        let listener = listen(&root, || {}).unwrap();
        let caller_root = root.clone();
        let caller = std::thread::spawn(move || run(&caller_root, "tasks", &json!({"action": "add", "title": "x"})));
        // The call reaches the window, which turns access off before running
        // it: the call goes with the listener, unanswered.
        let job = listener.jobs.recv_timeout(Duration::from_secs(10)).unwrap();
        drop(listener);
        drop(job);
        let e = caller.join().unwrap().unwrap_err();
        assert!(e.contains("stopped taking assistant calls") && e.contains("Nothing was changed"), "{e}");
        assert!(!root.join(storage::TASKS_DIR).join(storage::TASKS_FILE).exists());
        drop(lock);
        fs::remove_dir_all(root).unwrap();
    }
}
