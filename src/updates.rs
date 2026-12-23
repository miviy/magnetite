//! One-click updates from the project's GitHub Releases.
//!
//! Settings > Updates (or the command palette) asks GitHub for the newest
//! release and, when the user chooses, downloads it, checks its signature,
//! puts it in place of the running copy and restarts. Nothing runs on its
//! own unless "Check automatically" is on, and then at most once a local
//! day, as often and from the hour it says (`schedule`), while the window is
//! open. There is no server of our own.
//!
//! Releases come from `.github/workflows/release.yml`: one file per platform
//! (see [`asset`]) with a minisign signature beside it (`<file>.minisig`).
//! The signature's trusted comment is `magnetite <version> <file> <bytes>`.
//!
//! Security:
//! * Files come from github.com over HTTPS only, fetched by the system
//!   `curl` as linked calendars are (`feeds`), with limits on size and time.
//!   Nothing about the user is sent.
//! * The app carries the release public key (`packaging/update-key.pub`).
//!   The signature is checked as the file arrives, and its trusted comment
//!   must name this platform's file, the exact size and a newer version, so
//!   an older release or another platform's file can't pass as an update.
//! * Nothing is unpacked, run or moved before the whole file has passed. It
//!   is staged in a private folder beside the app, the new program has to
//!   answer `--version` with the signed version, and one rename then puts
//!   it in place (an atomic swap on macOS). If any step fails, the app on
//!   disk stays as it was (`install`).
//!
//! Just before that rename a backup is made, when the user wants one
//! (`backup`): the Magnetite folder and the version being replaced. Going
//! back to that version is the same swap with the kept copy.

use std::fmt;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;
use minisign_verify::{PublicKey, Signature};

use crate::folder::transfer::{Failure, Progress};

mod schedule;
pub use schedule::{check_due, Frequency};

mod install;
pub mod backup;

pub use install::{finish as finish_update, just_updated};

/// Where releases are published.
const RELEASES: &str = "https://github.com/miviy/magnetite/releases";
/// The release signing key's public half (a minisign `.pub` file).
const KEY: &str = include_str!("../packaging/update-key.pub");
/// Largest release file accepted.
const MAX_DOWNLOAD: u64 = 256 * 1024 * 1024;
/// Largest signature file accepted (SLH-DSA signatures are about 10 KB).
const MAX_SIGNATURE: u64 = 32 * 1024;
/// Command-line flag the new version is started with after an update: it
/// names the staging folder the old version leaves behind.
pub const FINISH_FLAG: &str = "--finish-update";

/// The release file for this computer, if releases are built for it.
pub fn asset() -> Option<&'static str> {
    asset_for(std::env::consts::OS, std::env::consts::ARCH)
}

fn asset_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => Some("magnetite-macos-arm64.tar.gz"),
        ("macos", "x86_64") => Some("magnetite-macos-x86_64.tar.gz"),
        ("windows", "x86_64") => Some("magnetite-windows-x86_64.exe"),
        ("linux", "x86_64") => Some("magnetite-linux-x86_64"),
        _ => None,
    }
}

/// The page listing every release.
pub fn releases_page() -> String {
    format!("{RELEASES}/latest")
}

fn release_page(v: Version) -> String {
    format!("{RELEASES}/tag/v{v}")
}

/// A release version: three numbers, as in `Cargo.toml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 3]);

impl Version {
    pub fn parse(s: &str) -> Option<Self> {
        let mut parts = s.split('.');
        let mut v = [0u32; 3];
        for slot in &mut v {
            let p = parts.next()?;
            // Plain digits only: no signs, spaces or leading zeros.
            if p.is_empty() || p.len() > 9 || !p.bytes().all(|b| b.is_ascii_digit()) || (p.len() > 1 && p.starts_with('0')) {
                return None;
            }
            *slot = p.parse().ok()?;
        }
        parts.next().is_none().then_some(Self(v))
    }

    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Self([0, 0, 0]))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c] = self.0;
        write!(f, "{a}.{b}.{c}")
    }
}

/// A release of this platform's file, as its signature describes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// Size of the file in bytes.
    pub size: u64,
}

impl Release {
    /// Read a trusted comment: `magnetite <version> <file> <bytes>`, exactly.
    fn from_comment(comment: &str, asset: &str) -> Option<Self> {
        let mut words = comment.split(' ');
        if words.next()? != "magnetite" {
            return None;
        }
        let version = Version::parse(words.next()?)?;
        if words.next()? != asset {
            return None;
        }
        let size = words.next()?;
        if size.is_empty() || size.len() > 12 || !size.bytes().all(|b| b.is_ascii_digit()) || words.next().is_some() {
            return None;
        }
        let size: u64 = size.parse().ok()?;
        (1..=MAX_DOWNLOAD).contains(&size).then_some(Self { version, size })
    }
}

/// Why updates can't be used in this copy, if they can't.
pub fn unavailable() -> Option<&'static str> {
    if asset().is_none() {
        Some("Updates aren't built for this kind of computer. Build Magnetite from source to get a newer version.")
    } else if !has_release_key() {
        Some("This copy of Magnetite was built without the release key, so it can't check updates.")
    } else {
        None
    }
}

fn release_key() -> Option<PublicKey> {
    PublicKey::decode(KEY.trim()).ok()
}

fn has_release_key() -> bool {
    static READ: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *READ.get_or_init(|| release_key().is_some())
}

// ---------------------------------------------------------------------------
// State the window shows
// ---------------------------------------------------------------------------

/// Where an update stands.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Downloading(Release),
    /// Making the backup before this version goes in.
    BackingUp(Version),
    /// Putting back the version kept in a backup.
    GoingBack(Version),
    /// Installed; Magnetite restarts into it once everything is saved.
    Installed(Version),
    Failed(String),
}

/// Something the window should act on.
#[derive(Debug, PartialEq)]
pub enum Event {
    /// A daily check found a new version.
    Found(Release),
    /// The backup is about to be made: save everything, then say whether it
    /// was saved (`Updater::saved`).
    Save,
    /// Another version is in place: save and restart.
    Installed(Version),
}

/// Runs checks and installs on a helper thread, one at a time.
#[derive(Default)]
pub struct Updater {
    state: State,
    job: Option<Job>,
    /// Asked for since the last `tick`.
    wanted: Option<Want>,
    /// The helper waits to hear that everything is saved.
    saving: Option<Sender<bool>>,
    /// The release being installed: offered again if that is cancelled.
    offer: Option<Release>,
    /// What the current check is for.
    quiet: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Want {
    Check { quiet: bool },
    Install { release: Release, backup: Option<backup::Plan> },
    /// The program kept in a backup, and its version.
    GoBack { app: PathBuf, version: Version, backup: Option<backup::Plan> },
}

struct Job {
    rx: Receiver<Outcome>,
    /// Bytes downloaded so far.
    got: Arc<AtomicU64>,
    stop: Stop,
}

enum Outcome {
    Checked(Result<Option<Release>, String>),
    /// The backup before this version waits for everything to be saved. The
    /// job goes on after the answer.
    Save(Version, Sender<bool>),
    Installed(Result<Version, String>),
}

/// Lets the window stop a download or a backup: the running `curl` is
/// killed, and the copy stops at the next file.
#[derive(Clone, Default)]
struct Stop {
    asked: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    /// The backup under way.
    copy: Arc<Progress>,
}

impl Stop {
    fn stop(&self) {
        self.asked.store(true, Ordering::SeqCst);
        if let Ok(mut child) = self.child.lock() {
            if let Some(child) = child.as_mut() {
                let _ = child.kill();
            }
        }
        self.copy.stop();
    }

    fn asked(&self) -> bool {
        self.asked.load(Ordering::SeqCst)
    }
}

impl Updater {
    pub fn state(&self) -> &State {
        &self.state
    }

    /// Bytes downloaded and expected, while downloading.
    pub fn progress(&self) -> Option<(u64, u64)> {
        match (&self.state, &self.job) {
            (State::Downloading(r), Some(job)) => Some((job.got.load(Ordering::Relaxed).min(r.size), r.size)),
            _ => None,
        }
    }

    /// Files and bytes backed up so far, and in all, during a backup.
    pub fn backup_progress(&self) -> Option<(u64, u64, u64, u64)> {
        match (&self.state, &self.job) {
            (State::BackingUp(_), Some(job)) => Some(job.stop.copy.counts()),
            _ => None,
        }
    }

    /// As after a check that found `version`.
    #[cfg(test)]
    pub fn with_release(version: &str) -> Self {
        let mut updater = Self::default();
        updater.state = State::Available(Release { version: Version::parse(version).unwrap(), size: 1 });
        updater
    }

    /// Whether what was asked for starts with a backup.
    #[cfg(test)]
    pub fn backs_up(&self) -> bool {
        matches!(&self.wanted, Some(Want::Install { backup: Some(_), .. } | Want::GoBack { backup: Some(_), .. }))
    }

    pub fn busy(&self) -> bool {
        self.job.is_some() || self.wanted.is_some()
    }

    /// Ask GitHub for the newest release. A `quiet` check (the daily one)
    /// only speaks up when there is something new. Asked while the daily
    /// check runs, that check answers out loud instead of starting another.
    pub fn check(&mut self, quiet: bool) {
        if matches!(self.state, State::Downloading(_) | State::BackingUp(_) | State::GoingBack(_) | State::Installed(_)) {
            return;
        }
        if !self.busy() {
            self.wanted = Some(Want::Check { quiet });
        } else if quiet {
            return;
        } else if self.job.is_some() {
            // Not downloading, so the job under way is a check.
            self.quiet = false;
        } else {
            self.wanted = Some(Want::Check { quiet: false });
        }
        if !quiet {
            self.state = State::Checking;
        }
    }

    /// Download and install the release found by the last check, with a
    /// backup first if there is a plan for one.
    pub fn install(&mut self, backup: Option<backup::Plan>) {
        if let State::Available(release) = self.state {
            if !self.busy() {
                self.wanted = Some(Want::Install { release, backup });
                self.state = State::Downloading(release);
            }
        }
    }

    /// Put the version kept in `saved` in place of this one.
    pub fn go_back(&mut self, saved: &backup::Saved, backup: Option<backup::Plan>) {
        if self.busy() || matches!(self.state, State::Installed(_)) {
            return;
        }
        if let Some(app) = saved.app.clone() {
            self.wanted = Some(Want::GoBack { app, version: saved.version, backup });
            self.state = State::GoingBack(saved.version);
        }
    }

    /// The answer to `Event::Save`.
    pub fn saved(&mut self, saved: bool) {
        if let Some(waiting) = self.saving.take() {
            let _ = waiting.send(saved);
        }
    }

    /// Stop a download or a backup. A file already being put in place finishes.
    pub fn cancel(&mut self) {
        if let Some(job) = &self.job {
            job.stop.stop();
        }
    }

    /// Start what was asked for and take in finished work. Returns when to
    /// look again while a download shows progress.
    pub fn tick(&mut self, ctx: &egui::Context) -> (Option<Event>, Option<Duration>) {
        if let Some(want) = self.wanted.take() {
            self.start(ctx, want);
        }
        let Some(job) = &self.job else { return (None, None) };
        let outcome = match job.rx.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Outcome::Checked(Err("The update stopped unexpectedly.".into()))),
        };
        let Some(outcome) = outcome else {
            let poll = matches!(self.state, State::Downloading(_) | State::BackingUp(_)).then_some(Duration::from_millis(200));
            return (None, poll);
        };
        if let Outcome::Save(version, answer) = outcome {
            self.state = State::BackingUp(version);
            self.saving = Some(answer);
            return (Some(Event::Save), Some(Duration::from_millis(200)));
        }
        let stopped = job.stop.asked();
        self.job = None;
        self.saving = None;
        let quiet = std::mem::take(&mut self.quiet);
        match outcome {
            Outcome::Checked(Ok(Some(release))) => {
                self.state = State::Available(release);
                return (quiet.then_some(Event::Found(release)), None);
            }
            Outcome::Checked(Ok(None)) => self.state = if quiet { State::Idle } else { State::UpToDate },
            // A daily check that failed (offline, say) says nothing and
            // leaves what the page shows, such as a release found earlier.
            Outcome::Checked(Err(_)) if quiet => {}
            Outcome::Checked(Err(e)) => self.state = State::Failed(e),
            // The restart itself was recorded with the swap (`install`).
            Outcome::Installed(Ok(version)) => {
                self.state = State::Installed(version);
                return (Some(Event::Installed(version)), None);
            }
            Outcome::Installed(Err(_)) if stopped => self.state = self.offer.take().map_or(State::Idle, State::Available),
            Outcome::Installed(Err(e)) => self.state = State::Failed(e),
            Outcome::Save(..) => {}
        }
        (None, None)
    }

    fn start(&mut self, ctx: &egui::Context, want: Want) {
        let (Some(asset), Some(key)) = (asset(), release_key()) else {
            if !matches!(want, Want::Check { quiet: true }) {
                self.state = State::Failed(unavailable().unwrap_or_default().to_owned());
            }
            return;
        };
        let (tx, rx) = mpsc::channel();
        let got = Arc::new(AtomicU64::new(0));
        let stop = Stop::default();
        let (job_got, job_stop, ctx) = (got.clone(), stop.clone(), ctx.clone());
        self.offer = match want {
            Want::Install { release, .. } => Some(release),
            _ => None,
        };
        self.quiet = matches!(want, Want::Check { quiet: true });
        let spawned = std::thread::Builder::new().name("magnetite-update".into()).spawn(move || {
            let source = Source { releases: RELEASES, asset, key };
            // Ask the window to save, wait for its answer, then back up.
            let back_up = |plan: Option<backup::Plan>, target: &install::Target, version| {
                let Some(plan) = plan else { return Ok(()) };
                target.is_version(Version::current())?;
                let (answer, saved) = mpsc::channel();
                let _ = tx.send(Outcome::Save(version, answer));
                ctx.request_repaint();
                match saved.recv() {
                    Ok(true) => {}
                    Ok(false) => return Err("Some changes couldn't be saved, so no backup was made and nothing was installed. Try again once they're saved.".into()),
                    Err(_) => return Err("Magnetite closed before the backup was made. Nothing was changed.".into()),
                }
                match backup::make(&plan, target.path(), &job_stop.copy) {
                    Ok(_) => Ok(()),
                    Err(Failure::Stopped) => Err("Cancelled.".to_owned()),
                    Err(Failure::Failed(why)) => Err(format!("The backup couldn't be made, so nothing was installed. {why}")),
                }
            };
            let outcome = match want {
                Want::Install { release, backup } => {
                    let ready = |target: &install::Target| back_up(backup, target, release.version);
                    Outcome::Installed(source.install(release, &job_got, &job_stop, ready).map(|r| r.version))
                }
                Want::GoBack { app, version, backup } => Outcome::Installed(install::Target::current().and_then(|target| {
                    target.put_back(&app, version, || back_up(backup, &target, version), || job_stop.asked())?;
                    Ok(version)
                })),
                Want::Check { .. } => Outcome::Checked(source.check(Version::current())),
            };
            let _ = tx.send(outcome);
            ctx.request_repaint();
        });
        match spawned {
            Ok(_) => self.job = Some(Job { rx, got, stop }),
            Err(e) => self.state = State::Failed(format!("Could not start the update: {e}")),
        }
    }
}

/// Closing during a backup stops it and gives it a moment to delete the
/// unfinished copy (a later backup sweeps up what is left).
impl Drop for Updater {
    fn drop(&mut self) {
        let Some(job) = &self.job else { return };
        job.stop.stop();
        if matches!(self.state, State::BackingUp(_)) {
            self.saving = None;
            let _ = job.rx.recv_timeout(Duration::from_secs(3));
        }
    }
}

/// After the window has closed: start the installed version, if an update
/// was installed. Call once the data folder's lock is released, just before
/// the process exits: a swap under way finishes first, and none starts after.
pub fn restart_if_installed() {
    if let Some(restart) = install::close() {
        if let Err(e) = restart.run() {
            eprintln!("Magnetite was updated but could not restart: {e}. Open it again to use the new version.");
        }
    }
}

// ---------------------------------------------------------------------------
// Download and check
// ---------------------------------------------------------------------------

/// Where releases come from and the key they are signed with.
struct Source {
    releases: &'static str,
    asset: &'static str,
    key: PublicKey,
}

impl Source {
    /// The newest release, if it is newer than `current`.
    fn check(&self, current: Version) -> Result<Option<Release>, String> {
        let url = format!("{}/latest/download/{}.minisig", self.releases, self.asset);
        let signature = fetch_signature(&url)?;
        // Read for display only: `install` checks it before using anything.
        let release = Release::from_comment(signature.trusted_comment(), self.asset)
            .ok_or("The newest release doesn't describe itself as expected. Download it from GitHub instead.")?;
        Ok((release.version > current).then_some(release))
    }

    /// Download `release`, check it and put it in place of this copy. `ready`
    /// runs just before that, with nothing changed yet.
    fn install(
        &self,
        release: Release,
        got: &AtomicU64,
        stop: &Stop,
        ready: impl FnOnce(&install::Target) -> Result<(), String>,
    ) -> Result<Release, String> {
        if release.version <= Version::current() {
            return Err("That version is already installed.".into());
        }
        let target = install::Target::current()?;
        let base = format!("{}/download/v{}/{}", self.releases, release.version, self.asset);
        let signature = fetch_signature(&format!("{base}.minisig"))?;
        if Release::from_comment(signature.trusted_comment(), self.asset) != Some(release) {
            return Err("The release changed on GitHub while it was being downloaded. Check for updates again.".into());
        }
        let stage = target.stage()?;
        let mut file = stage.create_download()?;
        let mut curl = curl(&base, release.size, 15 * 60)
            .spawn()
            .map_err(|e| format!("Could not start curl to download the update: {e}"))?;
        let body = curl.stdout.take();
        let stderr = curl.stderr.take();
        if let Ok(mut slot) = stop.child.lock() {
            *slot = Some(curl);
        }
        if stop.asked() {
            stop.stop();
        }
        let copied = match body {
            Some(body) => copy_verified(body, &self.key, &signature, release.size, &mut file, got, stop),
            None => Err("Could not read the download.".into()),
        };
        // When the copy failed first, stop curl; when curl failed first,
        // its reason explains the short download better.
        let mut killed = false;
        let status = stop.child.lock().ok().and_then(|mut c| c.take()).map(|mut child| {
            if copied.is_err() && !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
                killed = true;
            }
            child.wait()
        });
        if stop.asked() {
            return Err("Cancelled.".into());
        }
        if let Some(Ok(status)) = status.filter(|_| !killed) {
            if !status.success() {
                let mut err = String::new();
                if let Some(e) = stderr {
                    let _ = e.take(4096).read_to_string(&mut err);
                }
                return Err(curl_error(status.code(), &err));
            }
        }
        copied?;
        file.sync_all().map_err(|e| format!("Could not save the update: {e}"))?;
        drop(file);
        // Cancel still counts until the first rename.
        target.put_in_place(stage, release.version, || ready(&target), || stop.asked())?;
        Ok(release)
    }
}

/// Write `body` to `out`, checking the signature on the way. Accepts exactly
/// `size` bytes; anything else, or a bad signature, is an error.
fn copy_verified(
    mut body: impl Read,
    key: &PublicKey,
    signature: &Signature,
    size: u64,
    mut out: impl Write,
    got: &AtomicU64,
    stop: &Stop,
) -> Result<(), String> {
    let mut verifier = key.verify_stream(signature).map_err(|_| bad_signature())?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = match body.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("The download failed: {e}")),
        };
        if stop.asked() {
            return Err("Cancelled.".into());
        }
        total += n as u64;
        if total > size {
            return Err("The download is larger than its release says. Nothing was changed.".into());
        }
        verifier.update(&buf[..n]);
        out.write_all(&buf[..n]).map_err(|e| format!("Could not save the update: {e}"))?;
        got.store(total, Ordering::Relaxed);
    }
    if total != size {
        return Err("The download ended early. Check your connection and try again.".into());
    }
    verifier.finalize().map_err(|_| bad_signature())
}

fn bad_signature() -> String {
    "The update's signature didn't match Magnetite's release key, so it wasn't installed. Nothing was changed.".into()
}

fn fetch_signature(url: &str) -> Result<Signature, String> {
    let mut child = curl(url, MAX_SIGNATURE, 60)
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "Checking for updates needs curl, which wasn't found on this computer.".to_string(),
            _ => format!("Could not start curl: {e}"),
        })?;
    let mut body = Vec::new();
    let read = child.stdout.take().map(|out| out.take(MAX_SIGNATURE + 1).read_to_end(&mut body));
    if body.len() as u64 > MAX_SIGNATURE {
        let _ = child.kill();
    }
    let mut err = String::new();
    if let Some(e) = child.stderr.take() {
        let _ = e.take(4096).read_to_string(&mut err);
    }
    let status = child.wait().map_err(|e| format!("The check failed: {e}"))?;
    if !status.success() {
        return Err(curl_error(status.code(), &err));
    }
    if let Some(Err(e)) = read {
        return Err(format!("The check failed: {e}"));
    }
    let text = std::str::from_utf8(&body).map_err(|_| bad_signature())?;
    if body.len() as u64 > MAX_SIGNATURE {
        return Err(bad_signature());
    }
    Signature::decode(text).map_err(|_| bad_signature())
}

/// `curl` for a release file: HTTPS only, no config files, and limits on
/// size and time. The address holds nothing private.
fn curl(url: &str, max_bytes: u64, max_secs: u32) -> Command {
    let mut cmd = crate::feeds::system_tool("/usr/bin/curl", "curl.exe", "curl");
    let (max, secs) = (max_bytes.to_string(), max_secs.to_string());
    cmd.args([
        "-q", // must come first: ignore ~/.curlrc
        "--silent",
        "--show-error",
        "--fail",
        "--location",
        "--max-redirs",
        "5",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--tlsv1.2",
        "--connect-timeout",
        "15",
        "--max-time",
        &secs,
        // Give up on a stalled connection instead of waiting out max-time.
        "--speed-limit",
        "1024",
        "--speed-time",
        "60",
        "--max-filesize",
        &max,
        "--globoff",
        "--user-agent",
        "Magnetite",
        "--url",
        url,
    ]);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    crate::feeds::hide_console(&mut cmd);
    cmd
}

/// A short reason for a failed download.
fn curl_error(code: Option<i32>, stderr: &str) -> String {
    match code {
        Some(6 | 7) => "Couldn't reach GitHub. Check your internet connection.".into(),
        Some(22) => {
            let status = stderr.split_whitespace().last().filter(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()));
            match status {
                Some("404") => "No release for this computer was found on GitHub yet.".into(),
                Some(code) => format!("GitHub answered with error {code}. Try again later."),
                None => "GitHub refused the request. Try again later.".into(),
            }
        }
        Some(28) => "GitHub took too long to answer. Try again later.".into(),
        Some(35 | 51 | 53 | 54 | 58 | 59 | 60 | 77 | 80 | 82 | 83 | 90 | 91) => {
            "The secure connection to GitHub failed (its certificate isn't trusted).".into()
        }
        Some(1) | Some(47) => "GitHub redirected the download somewhere unexpected.".into(),
        Some(63) => "The release file is larger than expected, so it wasn't downloaded.".into(),
        Some(c) => format!("The download failed (curl error {c})."),
        None => "The download was interrupted.".into(),
    }
}

/// Text for a size in bytes: `4.2 MB`.
pub fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.0)
}

/// Open the release notes of `release` in the browser.
pub fn open_release_notes(release: Release) -> Result<(), String> {
    crate::feeds::open_link(&release_page(release.version))
}

/// A staging folder's name, exactly as `install` makes them:
/// `.magnetite-update-<pid>-<n>`.
fn is_stage_name(name: &std::ffi::OsStr) -> bool {
    let Some(rest) = name.to_str().and_then(|n| n.strip_prefix(install::STAGE_PREFIX)) else { return false };
    let number = |p: Option<&str>| p.is_some_and(|p| (1..=10).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()));
    let mut parts = rest.split('-');
    number(parts.next()) && number(parts.next()) && parts.next().is_none()
}

#[cfg(test)]
mod tests;
