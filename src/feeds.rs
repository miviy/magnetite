//! Getting calendars in and out: subscribed links, the file picker, reading
//! `.ics` files and opening links.
//!
//! Everything that waits on the network or on a system dialog runs on a
//! short-lived helper thread and reports back through a channel, so the
//! window never blocks. The helper wakes the UI once with
//! `request_repaint`; nothing polls.
//!
//! Security:
//! * Links are fetched with the system `curl`, started directly (no shell)
//!   with `-q` so no `.curlrc` can change its behaviour, HTTPS only (also
//!   after redirects), and hard limits on time, redirects and size.
//! * A subscription address usually contains a secret token. It is kept in
//!   `calendar.json` (created readable only by you) and the window only ever
//!   shows its host.
//! * Only `http(s)` links are opened, by the system's opener, on a click.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use eframe::egui;

use crate::ics;

/// Longest subscription address accepted.
pub const MAX_URL_LEN: usize = 2048;

/// Clean up a pasted calendar address: `webcal://` becomes `https://`.
/// Plain `http://`, embedded passwords, spaces and other schemes are refused.
pub fn normalize_url(input: &str) -> Result<String, String> {
    calendar_address(input).map(|rest| format!("https://{rest}"))
}

/// The validated address after the scheme, borrowed for display or download.
fn calendar_address(input: &str) -> Result<&str, String> {
    let s = input.trim();
    let s = [('"', '"'), ('\'', '\''), ('<', '>')].into_iter()
        .find_map(|(open, close)| s.strip_prefix(open)?.strip_suffix(close)).unwrap_or(s);
    if s.is_empty() {
        return Err("Paste the calendar's address.".into());
    }
    if s.len() > MAX_URL_LEN {
        return Err("That address is too long.".into());
    }
    if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("An address can't contain spaces.".into());
    }
    let scheme_end = s.find("://").ok_or("Paste a link that starts with https:// or webcal://.")?;
    let rest = &s[scheme_end + 3..];
    match s[..scheme_end].to_ascii_lowercase().as_str() {
        "https" | "webcal" | "webcals" => {}
        "http" => {
            return Err("Use the https:// address. Plain http would send the calendar's private link unencrypted.".into())
        }
        _ => return Err("Paste a link that starts with https:// or webcal://.".into()),
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return Err("Addresses with a user name or password aren't supported.".into());
    }
    let (host, port) = authority.rsplit_once(':')
        .filter(|_| !authority.ends_with(']'))
        .map_or((authority, None), |(h, p)| (h, Some(p)));
    let host_ok = if let Some(ip) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        ip.parse::<std::net::Ipv6Addr>().is_ok()
    } else {
        !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    };
    if !host_ok || port.is_some_and(|p| !p.bytes().all(|b| b.is_ascii_digit()) || p.parse::<u16>().is_err()) {
        return Err("That address has no valid server name.".into());
    }
    Ok(rest)
}

/// What the window shows of an address: its host, never the secret path.
pub fn display_url(url: &str) -> String {
    let Ok(rest) = calendar_address(url) else { return "Invalid calendar address".into() };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if rest.len() > host.len() { format!("{host}/\u{2026}") } else { host.to_string() }
}

/// Result of fetching and reading a linked calendar.
pub type Fetched = Result<ics::Imported, String>;

/// Fetch and parse a calendar on a helper thread.
pub fn start_fetch(url: String, ctx: egui::Context) -> Receiver<Fetched> {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("magnetite-feed".into()).spawn(move || {
        let result = fetch_calendar(&url).and_then(|bytes| ics::parse(&String::from_utf8_lossy(&bytes)));
        let _ = tx.send(result);
        ctx.request_repaint();
    });
    if let Err(e) = spawned {
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(Err(format!("Could not start the download: {e}")));
        return rx;
    }
    rx
}

/// A finished background job, or `None` while it is still running.
pub fn poll<T>(rx: &Receiver<T>) -> Option<Option<T>> {
    match rx.try_recv() {
        Ok(v) => Some(Some(v)),
        Err(TryRecvError::Empty) => None,
        // The helper died without answering.
        Err(TryRecvError::Disconnected) => Some(None),
    }
}

/// A system program by its fixed path (so nothing earlier on PATH can stand
/// in for it), falling back to a PATH lookup of `name`.
pub(crate) fn system_tool(unix_path: &str, windows_system32: &str, name: &str) -> Command {
    if cfg!(windows) {
        let system = std::env::var_os("SystemRoot").map(|r| PathBuf::from(r).join("System32").join(windows_system32));
        return Command::new(system.filter(|p| p.is_file()).unwrap_or_else(|| PathBuf::from(name)));
    }
    if !unix_path.is_empty() && Path::new(unix_path).is_file() { Command::new(unix_path) } else { Command::new(name) }
}

pub(crate) fn hide_console(_cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        _cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Onward {
    Followed,
    Told,
}

/// Supply the private URL over stdin so process listings only show options.
/// Where a site sends on to is followed, or with `Onward::Told` only written
/// after what was downloaded.
fn curl(max: usize, accept: &str, onward: Onward) -> Command {
    let mut cmd = system_tool("/usr/bin/curl", "curl.exe", "curl");
    let max = max.to_string();
    let accept = format!("Accept: {accept}");
    let agent = format!("Magnetite/{}", env!("CARGO_PKG_VERSION"));
    cmd.args([
        "-q", // must come first: ignore ~/.curlrc
        "--silent",
        "--show-error",
        "--fail",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--connect-timeout",
        "15",
        "--max-time",
        "60",
        "--max-filesize",
        &max,
        "--globoff",
        "--user-agent",
        &agent,
        "--header",
        &accept,
    ]);
    match onward {
        Onward::Followed => cmd.args(["--location", "--max-redirs", "5"]),
        Onward::Told => cmd.args(["--write-out", "\\n%{redirect_url}"]),
    };
    cmd.args(["--config", "-"]);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    hide_console(&mut cmd);
    cmd
}

fn curl_url_config(url: &str) -> Result<String, String> {
    // Revalidate addresses loaded from disk, too. No newlines or controls
    // can reach curl's config parser. Escape its two quoting characters.
    let url = normalize_url(url)?.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("url = \"{url}\"\n"))
}

fn fetch_calendar(url: &str) -> Result<Vec<u8>, String> {
    let config = curl_url_config(url)?;
    fetch(&config, ics::MAX_BYTES, "text/calendar, text/plain;q=0.8, */*;q=0.5", Onward::Followed).map_err(|e| match e {
        Failed::NoCurl => "Refreshing linked calendars needs curl, which wasn't found on this computer.".into(),
        Failed::TooLarge => format!("The calendar is larger than {} MB.", ics::MAX_BYTES / (1024 * 1024)),
        Failed::Curl(code, said) => curl_error(code, &said),
        Failed::Other(why) => why,
    })
}

/// Why a download failed.
pub(crate) enum Failed {
    NoCurl,
    TooLarge,
    /// How curl ended, and what it said.
    Curl(Option<i32>, String),
    Other(String),
}

/// Download at most `max` bytes. `config` tells curl the address.
fn fetch(config: &str, max: usize, accept: &str, onward: Onward) -> Result<Vec<u8>, Failed> {
    // Room for an address after the largest body.
    let most = if onward == Onward::Told { max + 2 * MAX_URL_LEN } else { max };
    let mut child = curl(max, accept, onward).spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Failed::NoCurl,
        _ => Failed::Other(format!("Could not start curl: {e}")),
    })?;
    let sent = child.stdin.take().expect("curl stdin is piped").write_all(config.as_bytes());
    if let Err(e) = sent {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Failed::Other(format!("Could not send the address to curl: {e}")));
    }
    let mut body = Vec::new();
    if let Some(out) = child.stdout.take() {
        // Never hold more than the limit, whatever the server sends.
        let read = out.take(most as u64 + 1).read_to_end(&mut body);
        if read.is_err() || body.len() > most {
            let _ = child.kill();
        }
        if let Err(e) = read {
            // Reap it, so no finished curl lingers.
            let _ = child.wait();
            return Err(Failed::Other(format!("Download failed: {e}")));
        }
    }
    let mut err = String::new();
    if let Some(e) = child.stderr.take() {
        let _ = e.take(4096).read_to_string(&mut err);
    }
    let status = child.wait().map_err(|e| Failed::Other(format!("Download failed: {e}")))?;
    if body.len() > most || status.code() == Some(63) {
        return Err(Failed::TooLarge);
    }
    if status.success() { Ok(body) } else { Err(Failed::Curl(status.code(), err)) }
}

/// Split what curl wrote with [`Onward::Told`]: the body, and where the site
/// sends on to.
fn sent_on(mut out: Vec<u8>) -> (Vec<u8>, String) {
    let at = out.iter().rposition(|b| *b == b'\n').unwrap_or(out.len());
    let to = String::from_utf8_lossy(out.get(at + 1..).unwrap_or_default()).trim().to_owned();
    out.truncate(at);
    (out, to)
}

/// Download a picture from an `https://` address, for an assistant the user
/// lets do that (`mcp::web`). `allowed` is asked about each address on the
/// way there.
pub(crate) fn fetch_picture(url: &str, max: usize, allowed: impl Fn(&str) -> Result<(), String>) -> Result<Vec<u8>, String> {
    let mut url = url.to_owned();
    for _ in 0..=5 {
        allowed(&url)?;
        let (body, to) = sent_on(fetch_one(&url, max)?);
        if to.is_empty() {
            return if body.len() > max { Err(format!("it is larger than {} MB", max / (1024 * 1024))) } else { Ok(body) };
        }
        url = to;
    }
    Err("it leads to too many other addresses".into())
}

fn fetch_one(url: &str, max: usize) -> Result<Vec<u8>, String> {
    let config = curl_url_config(url)?;
    fetch(&config, max, "image/png, image/jpeg, image/webp, image/gif, image/bmp, */*;q=0.1", Onward::Told).map_err(|e| match e {
        Failed::NoCurl => "downloading needs curl, which isn't on this computer".into(),
        Failed::TooLarge => format!("it is larger than {} MB", max / (1024 * 1024)),
        Failed::Curl(Some(22), said) => match said.split_whitespace().last().filter(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit())) {
            Some(code) => format!("the site answered with error {code}"),
            None => "the site refused the request".into(),
        },
        Failed::Curl(Some(6 | 7), _) => "the site can't be reached".into(),
        Failed::Curl(Some(28), _) => "the site took too long to answer".into(),
        Failed::Curl(Some(code), _) => format!("the download failed (curl error {code})"),
        Failed::Curl(None, _) => "the download was interrupted".into(),
        Failed::Other(why) => why,
    })
}

/// A short, friendly reason for a failed download (never the address).
fn curl_error(code: Option<i32>, stderr: &str) -> String {
    match code {
        Some(1) => "The link redirected to an address that isn't https.".into(),
        Some(6) => "Couldn't find the server. Check the address and your connection.".into(),
        Some(7) => "Couldn't connect to the server.".into(),
        Some(22) => {
            let status = stderr.split_whitespace().last().filter(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()));
            match status {
                Some("401" | "403") => "The server refused access. The link may have been reset.".into(),
                Some("404" | "410") => "The calendar wasn't found. The link may have changed.".into(),
                Some(code) => format!("The server answered with error {code}."),
                None => "The server refused the request.".into(),
            }
        }
        Some(28) => "The server took too long to answer.".into(),
        Some(35 | 51 | 53 | 54 | 58 | 59 | 60 | 77 | 80 | 82 | 83 | 90 | 91) => {
            "The secure connection failed (the server's certificate isn't trusted).".into()
        }
        Some(47) => "Too many redirects.".into(),
        Some(c) => format!("The download failed (curl error {c})."),
        None => "The download was interrupted.".into(),
    }
}

/// Read an `.ics` file the user chose or dropped.
pub fn read_calendar_file(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Could not open the file: {e}"))?;
    if !meta.is_file() {
        return Err("That isn't a file.".into());
    }
    if meta.len() > ics::MAX_BYTES as u64 {
        return Err(format!("The file is larger than {} MB.", ics::MAX_BYTES / (1024 * 1024)));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(ics::MAX_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("Could not read the file: {e}"))?;
    if bytes.len() > ics::MAX_BYTES {
        return Err(format!("The file is larger than {} MB.", ics::MAX_BYTES / (1024 * 1024)));
    }
    Ok(String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

/// Result of the file picker: `Ok(None)` when cancelled.
pub type Picked = Result<Option<PathBuf>, String>;

/// What the file chooser asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickKind {
    Calendar,
    Image,
    Font,
    /// A folder (where the Magnetite folder goes, or is now).
    Folder,
    /// A document to open from any folder.
    Document,
    /// A name and location only. Creation waits for the editor to finish.
    NewDocument(crate::notes::format::Kind),
}

/// Show the system's file dialog on a helper thread.
pub fn start_pick(ctx: egui::Context, kind: PickKind) -> Receiver<Picked> {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("magnetite-pick".into()).spawn(move || {
        let _ = tx.send(pick_file(kind));
        ctx.request_repaint();
    });
    if spawned.is_err() {
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(Err(no_picker(kind).into()));
        return rx;
    }
    rx
}

fn no_picker(kind: PickKind) -> &'static str {
    match kind {
        PickKind::Calendar => "No file chooser is available. Drop the .ics file onto the window instead.",
        PickKind::Image => "No file chooser is available. Drop the image onto the note instead.",
        PickKind::Font => "No file chooser is available on this computer.",
        PickKind::Folder => "No folder chooser is available here.",
        PickKind::Document => "No file chooser is available. Drop the document onto the window instead.",
        PickKind::NewDocument(_) => "No file chooser is available to choose a location for a new file.",
    }
}

pub(crate) fn pick_file(kind: PickKind) -> Picked {
    // Prompt, macOS types, Windows filter, Linux title and patterns.
    let (prompt, mac_types, win_filter, title, patterns) = match kind {
        PickKind::Calendar => (
            "Choose a calendar file (.ics) to import",
            r#"{"ics", "com.apple.ical.ics"}"#,
            "Calendar files (*.ics)|*.ics",
            "Import a calendar",
            "*.ics *.ICS",
        ),
        PickKind::Image => (
            "Choose an image",
            r#"{"public.image"}"#,
            "Images|*.png;*.jpg;*.jpeg;*.gif;*.webp;*.bmp;*.svg;*.heic;*.tif;*.tiff",
            "Choose an image",
            "*.png *.jpg *.jpeg *.gif *.webp *.bmp *.svg *.heic *.tif *.tiff *.PNG *.JPG *.JPEG *.GIF *.WEBP *.BMP",
        ),
        PickKind::Font => (
            "Choose a font file (.ttf, .otf or .ttc)",
            r#"{"public.font"}"#,
            "Fonts (*.ttf;*.otf;*.ttc)|*.ttf;*.otf;*.ttc;*.otc",
            "Choose a font",
            "*.ttf *.otf *.ttc *.otc *.TTF *.OTF *.TTC *.OTC",
        ),
        // Any file: Magnetite says which ones it can't edit, and why.
        PickKind::Document => (
            "Choose a document to open",
            "",
            "Documents (*.md;*.txt;*.tex)|*.md;*.markdown;*.txt;*.text;*.tex",
            "Open a document",
            "*.md *.markdown *.txt *.text *.tex *.MD *.TXT *.TEX",
        ),
        PickKind::Folder => return pick_folder(),
        PickKind::NewDocument(default) => return pick_new_document(default),
    };
    let candidates: Vec<Command> = if cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/osascript");
        let of_type = if mac_types.is_empty() { String::new() } else { format!(" of type {mac_types}") };
        c.args(["-e", &format!(r#"POSIX path of (choose file with prompt "{prompt}"{of_type})"#)]);
        vec![c]
    } else if cfg!(windows) {
        let mut c = system_tool("", "WindowsPowerShell\\v1.0\\powershell.exe", "powershell.exe");
        let script = format!(
            "[Console]::OutputEncoding = [Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; \
             $d = New-Object System.Windows.Forms.OpenFileDialog; \
             $d.Filter = '{win_filter}|All files (*.*)|*.*'; \
             if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ [Console]::Out.Write($d.FileName) }}"
        );
        c.args(["-NoProfile", "-NonInteractive", "-STA", "-Command", &script]);
        vec![c]
    } else {
        let label = match kind {
            PickKind::Calendar => "Calendar files (.ics)",
            PickKind::Image => "Images",
            PickKind::Font => "Fonts",
            PickKind::Folder => "Folders",
            PickKind::Document | PickKind::NewDocument(_) => "Documents",
        };
        let mut z = Command::new("zenity");
        z.args(["--file-selection", &format!("--title={title}"), &format!("--file-filter={label} | {patterns}")]);
        let mut k = Command::new("kdialog");
        k.args(["--getopenfilename", ".", &format!("{patterns}|{label}")]);
        if kind == PickKind::Document {
            // Code and data files too: everything can be picked.
            z.arg("--file-filter=All files | *");
            k = Command::new("kdialog");
            k.args(["--getopenfilename", ".", &format!("{patterns}|{label}\n*|All files")]);
        }
        vec![z, k]
    };
    run_chooser(candidates, kind)
}

/// Suggest the default note extension, leaving the whole name editable.
/// Only built-in extensions go into scripts. The chosen path is data only.
fn pick_new_document(default: crate::notes::format::Kind) -> Picked {
    let name = format!("Untitled.{}", default.note_format().ext());
    let candidates = if cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/osascript");
        c.args(["-e", &format!(r#"POSIX path of (choose file name with prompt "Create a new file" default name "{name}")"#)]);
        vec![c]
    } else if cfg!(windows) {
        let mut c = system_tool("", "WindowsPowerShell\\v1.0\\powershell.exe", "powershell.exe");
        let script = format!(
            "[Console]::OutputEncoding = [Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; \
             $d = New-Object System.Windows.Forms.SaveFileDialog; \
             $d.Title = 'Create a new file'; $d.FileName = '{name}'; $d.AddExtension = $false; $d.OverwritePrompt = $false; \
             if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ [Console]::Out.Write($d.FileName) }}"
        );
        c.args(["-NoProfile", "-NonInteractive", "-STA", "-Command", &script]);
        vec![c]
    } else {
        let mut z = Command::new("zenity");
        z.args(["--file-selection", "--save", "--title=Create a new file", &format!("--filename={name}")]);
        let mut k = Command::new("kdialog");
        k.args(["--getsavefilename", &name, "--title", "Create a new file"]);
        vec![z, k]
    };
    run_chooser(candidates, PickKind::NewDocument(default))
}

/// The folder chooser of the system.
fn pick_folder() -> Picked {
    const PROMPT: &str = "Choose a folder";
    let candidates: Vec<Command> = if cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/osascript");
        c.args(["-e", &format!(r#"POSIX path of (choose folder with prompt "{PROMPT}")"#)]);
        vec![c]
    } else if cfg!(windows) {
        let mut c = system_tool("", "WindowsPowerShell\\v1.0\\powershell.exe", "powershell.exe");
        let script = format!(
            "[Console]::OutputEncoding = [Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; \
             $d = New-Object System.Windows.Forms.FolderBrowserDialog; $d.Description = '{PROMPT}'; $d.ShowNewFolderButton = $true; \
             if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ [Console]::Out.Write($d.SelectedPath) }}"
        );
        c.args(["-NoProfile", "-NonInteractive", "-STA", "-Command", &script]);
        vec![c]
    } else {
        let mut z = Command::new("zenity");
        z.args(["--file-selection", "--directory", &format!("--title={PROMPT}")]);
        let mut k = Command::new("kdialog");
        k.args(["--getexistingdirectory", ".", "--title", PROMPT]);
        vec![z, k]
    };
    // macOS ends a folder's path with a slash.
    run_chooser(candidates, PickKind::Folder).map(|picked| picked.map(without_trailing_slash))
}

fn without_trailing_slash(path: PathBuf) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let mut bytes = path.into_os_string().into_vec();
        while bytes.len() > 1 && bytes.last() == Some(&b'/') {
            bytes.pop();
        }
        PathBuf::from(std::ffi::OsString::from_vec(bytes))
    }
    #[cfg(not(unix))]
    path
}

/// Run the first chooser that is there; `Ok(None)` when cancelled.
fn run_chooser(candidates: Vec<Command>, kind: PickKind) -> Picked {
    let mut failed = None;
    for mut cmd in candidates {
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        hide_console(&mut cmd);
        match cmd.output() {
            Ok(out) if out.status.success() => return Ok(path_from_output(out.stdout)),
            // A chooser that couldn't open its window (GTK exits with 1 then
            // too, and says why): try the next.
            Ok(out) if cant_open_display(&out.stderr) => failed = Some("The file chooser couldn't open its window".to_owned()),
            // A cancelled dialog exits with 1.
            Ok(out) if out.status.code() == Some(1) => return Ok(None),
            // Anything else is a chooser that couldn't run: try the next.
            Ok(out) => failed = Some(format!("The file chooser stopped unexpectedly ({})", out.status)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("Could not open the file chooser: {e}")),
        }
    }
    Err(failed.unwrap_or_else(|| no_picker(kind).into()))
}

/// Whether a chooser's error output says it couldn't reach the display:
/// GTK 3 prints "cannot open display", GTK 4 "Failed to open display".
fn cant_open_display(stderr: &[u8]) -> bool {
    String::from_utf8_lossy(stderr).to_lowercase().contains("open display")
}

/// The chosen path, without the line end the chooser prints. On macOS and
/// Linux the bytes are used as they are, so a file name that isn't valid
/// UTF-8 still opens; Windows' chooser script writes UTF-8. Only the one
/// line end goes: a name can itself end with a carriage return on Unix.
fn path_from_output(mut bytes: Vec<u8>) -> Option<PathBuf> {
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    if cfg!(windows) && bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    if bytes.is_empty() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        Some(PathBuf::from(String::from_utf8_lossy(&bytes).into_owned()))
    }
}

/// Open an `http(s)` link in the default browser.
pub fn open_link(url: &str) -> Result<(), String> {
    let url = ics::safe_link(url).ok_or("Only web links (https://) can be opened.")?;
    let mut cmd = if cfg!(target_os = "macos") {
        Command::new("/usr/bin/open")
    } else if cfg!(windows) {
        Command::new("explorer.exe")
    } else {
        Command::new("xdg-open")
    };
    cmd.arg(url);
    crate::reminders::spawn_reaped(&mut cmd).map_err(|e| format!("Could not open the link: {e}"))
}

/// Show a file selected in the file manager (its folder where that isn't possible).
pub fn reveal(path: &Path) -> std::io::Result<()> {
    let path = std::path::absolute(path)?;
    if cfg!(target_os = "macos") {
        crate::reminders::spawn_reaped(Command::new("/usr/bin/open").arg("-R").arg(&path))
    } else if cfg!(windows) {
        let mut arg = std::ffi::OsString::from("/select,");
        arg.push(path.as_os_str());
        crate::reminders::spawn_reaped(Command::new("explorer.exe").arg(arg))
    } else {
        crate::reminders::open_in_file_manager(path.parent().unwrap_or(&path))
    }
}

/// A file name for an exported calendar: "Classes 2026-12-01.ics".
pub fn export_file_name(calendar: &str, day: chrono::NaiveDate) -> String {
    let clean: String = calendar
        .chars()
        .map(|c| if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_') { c } else { '-' })
        .take(60)
        .collect();
    let clean = clean.trim().trim_matches('-');
    let base = if clean.is_empty() { "Calendar" } else { clean };
    format!("{base} {}.ics", day.format("%Y-%m-%d"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chosen_path_loses_only_the_line_end_the_chooser_adds() {
        assert_eq!(path_from_output(b"/home/me/Work\n".to_vec()), Some(PathBuf::from("/home/me/Work")));
        assert_eq!(path_from_output(b"\n".to_vec()), None);
        #[cfg(unix)]
        assert_eq!(path_from_output(b"/home/me/Work\r\n".to_vec()), Some(PathBuf::from("/home/me/Work\r")));
    }

    #[test]
    fn a_chooser_that_cant_open_its_window_isnt_a_cancel() {
        assert!(cant_open_display(b"(zenity:4242): Gtk-WARNING **: 10:00:00.000: cannot open display: :0\n"));
        assert!(cant_open_display(b"(zenity:4242): Gtk-WARNING **: Failed to open display\n"));
        assert!(!cant_open_display(b"Gtk-Message: 10:00:00.000: GtkDialog mapped without a transient parent. This is discouraged.\n"));
        assert!(!cant_open_display(b""));
    }

    #[test]
    fn addresses_are_normalised_and_unsafe_ones_refused() {
        let ok = |s: &str| normalize_url(s).unwrap();
        assert_eq!(
            ok(" webcal://calendar.google.com/calendar/ical/abc%40group/private-123/basic.ics "),
            "https://calendar.google.com/calendar/ical/abc%40group/private-123/basic.ics"
        );
        assert_eq!(ok("HTTPS://outlook.office365.com/owa/calendar/x/reachcalendar.ics"), "https://outlook.office365.com/owa/calendar/x/reachcalendar.ics");
        assert_eq!(ok("\"https://school.instructure.com:443/feeds/calendars/user_X.ics\""), "https://school.instructure.com:443/feeds/calendars/user_X.ics");
        assert_eq!(ok("webcal://[::1]:8443/feed"), "https://[::1]:8443/feed");
        assert_eq!(ok("webcal://[::1]/feed"), "https://[::1]/feed");
        for bad in [
            "",
            "http://example.com/a.ics",
            "ftp://example.com/a.ics",
            "file:///etc/passwd",
            "https://user:pass@example.com/a.ics",
            "https://exa mple.com/a.ics",
            "https:///nohost",
            "https://example.com:invalid/feed",
            "https://example.com:70000/feed",
            "https://[invalid]/feed",
            "https://-oProxyCommand=x/a",
            "javascript:alert(1)",
            "example.com/a.ics",
        ] {
            assert!(normalize_url(bad).is_err(), "{bad}");
        }
        assert!(normalize_url(&format!("https://a.example/{}", "x".repeat(MAX_URL_LEN))).is_err());
    }

    #[test]
    fn only_the_host_is_shown() {
        assert_eq!(display_url("https://calendar.google.com/calendar/ical/secret/basic.ics"), "calendar.google.com/\u{2026}");
        assert_eq!(display_url("https://example.com"), "example.com");
        assert_eq!(display_url("https://user:private@example.com/feed"), "Invalid calendar address");
        assert_eq!(display_url("private-token"), "Invalid calendar address");
    }

    #[test]
    fn curl_runs_https_only_without_a_shell_or_config() {
        let cmd = curl(1, "image/png", Onward::Told);
        assert!(!cmd.get_args().any(|a| a == "--location"), "each address on the way is looked at first");
        assert_eq!(sent_on(b"a\nb\nhttps://example.org/x".to_vec()), (b"a\nb".to_vec(), "https://example.org/x".into()));
        assert_eq!(sent_on(b"\x89PNG\n\n".to_vec()), (b"\x89PNG\n".to_vec(), String::new()));
        let cmd = curl(ics::MAX_BYTES, "text/calendar", Onward::Followed);
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[0], "-q");
        for pair in [["--proto", "=https"], ["--proto-redir", "=https"], ["--max-redirs", "5"]] {
            assert!(args.windows(2).any(|w| w == pair), "{pair:?}");
        }
        assert!(args.contains(&"--max-filesize".to_string()));
        assert!(args.ends_with(&["--config".to_string(), "-".to_string()]));
        assert!(!args.iter().any(|arg| arg.contains("://")));
        assert!(fetch_calendar("http://example.com/a.ics").is_err());
    }

    #[test]
    fn subscription_address_is_a_single_quoted_config_value() {
        assert_eq!(curl_url_config(r#"https://example.com/a\b?x="abc"&y=z"#).unwrap(),
            "url = \"https://example.com/a\\\\b?x=\\\"abc\\\"&y=z\"\n");
        assert_eq!(curl_url_config("https://example.com/a'").unwrap(), "url = \"https://example.com/a'\"\n");
        assert!(curl_url_config("https://example.com/a\nb").is_err());
    }

    #[test]
    fn friendly_errors_never_include_the_address() {
        assert!(curl_error(Some(22), "curl: (22) The requested URL returned error: 404").contains("wasn't found"));
        assert!(curl_error(Some(22), "curl: (22) The requested URL returned error: 403").contains("refused"));
        assert!(curl_error(Some(6), "curl: (6) Could not resolve host: x").contains("Couldn't find"));
        assert!(curl_error(Some(60), "").contains("certificate"));
        assert!(curl_error(None, "").contains("interrupted"));
    }

    #[test]
    fn export_names_are_safe_file_names() {
        let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        assert_eq!(export_file_name("Classes", day), "Classes 2026-12-01.ics");
        assert_eq!(export_file_name("../../etc/passwd", day), "etc-passwd 2026-12-01.ics");
        assert_eq!(export_file_name("///", day), "Calendar 2026-12-01.ics");
        assert_eq!(export_file_name("Física · Año 1", day), "Física - Año 1 2026-12-01.ics");
    }

    #[test]
    fn calendar_files_are_size_checked() {
        let dir = std::env::temp_dir().join(format!("magnetite-feeds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.ics");
        std::fs::write(&file, "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n").unwrap();
        assert!(read_calendar_file(&file).unwrap().starts_with("BEGIN:VCALENDAR"));
        assert!(read_calendar_file(&dir).is_err());
        assert!(read_calendar_file(&dir.join("missing.ics")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
