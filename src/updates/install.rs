//! Putting a checked release in place of the running copy, and restarting.
//!
//! Everything happens in a staging folder created beside the app (same
//! folder, so the final step is a rename on one drive), private to the
//! user. Per platform, the part that is replaced:
//! * macOS: the whole `.app` folder, swapped with the new one in one
//!   `renamex_np(RENAME_SWAP)`. The old one ends up in the staging folder,
//!   which is removed after the restart.
//! * Linux: the program file, replaced by one `rename`; the running
//!   program keeps its open copy until it exits.
//! * Windows: a running program can be renamed but not replaced, so the
//!   old one moves into the staging folder and the new one takes its name.
//!   If that second rename fails, the old one is moved back. The new
//!   version removes the staging folder once the old one has exited
//!   (`finish`).
//!
//! Unpacking and the `--version` check happen first; only the renames run
//! under the `COMMIT` lock, which `close` takes before the process exits:
//! a swap under way finishes, and none starts after.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use super::{Version, FINISH_FLAG};
use crate::folder::transfer;

/// Staging folders are named `.magnetite-update-<pid>-<n>`.
pub(super) const STAGE_PREFIX: &str = ".magnetite-update-";
/// A file in every staging folder this updater made, naming the program
/// (or app) beside it that the folder updates. Cleanup removes only folders
/// that have it, and only while what it names is in place: a folder whose
/// swap failed halfway may hold the only copy. The marker is also taken
/// out of such a folder.
const MARKER: &str = ".magnetite-stage";
/// Staging folders older than this, left by a crash, are removed by the next update.
const STALE: Duration = Duration::from_secs(60 * 60);
/// How long the new program may take to answer `--version`.
const VERSION_TIMEOUT: Duration = Duration::from_secs(20);

static JUST_UPDATED: AtomicBool = AtomicBool::new(false);

/// Held while files are renamed, so the process never exits halfway
/// through a swap.
static COMMIT: Mutex<Commit> = Mutex::new(Commit { closing: false, restart: None });

struct Commit {
    /// The process is exiting: no swap may start.
    closing: bool,
    /// The installed update, to start once the window has closed.
    restart: Option<Restart>,
}

/// The process is about to exit: wait for a swap under way, let none start
/// after, and hand over the installed update, if there is one.
pub(super) fn close() -> Option<Restart> {
    let mut commit = COMMIT.lock().unwrap_or_else(PoisonError::into_inner);
    commit.closing = true;
    commit.restart.take()
}

/// This process was started by an update (see `finish`). Answers yes once,
/// so a window opened again on another folder doesn't say it again.
pub fn just_updated() -> bool {
    JUST_UPDATED.swap(false, Ordering::Relaxed)
}

/// What the update replaces.
pub(super) struct Target {
    /// The program, or on macOS the `.app` folder.
    pub(super) path: PathBuf,
    /// What was at `path` when the update began.
    stamp: Option<Stamp>,
}

/// Tells one file or folder at a path from another put there since (by
/// another window's update, say): the file's identity on Unix, its size
/// and time on Windows.
#[derive(Debug, PartialEq)]
struct Stamp(u64, u64, Option<SystemTime>);

impl Stamp {
    fn of(path: &Path) -> Option<Self> {
        let meta = fs::symlink_metadata(path).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Self(meta.dev(), meta.ino(), None))
        }
        #[cfg(not(unix))]
        Some(Self(meta.len(), 0, meta.modified().ok()))
    }
}

impl Target {
    /// The running copy.
    pub(super) fn current() -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|e| format!("Could not find where Magnetite is installed: {e}"))?;
        // Resolve links so the real file is replaced, not a link to it. A
        // program that no longer resolves was moved or replaced since it
        // started (Linux then names it "... (deleted)"): updating it would
        // put a file at a path nothing opens.
        let exe = if cfg!(windows) {
            exe
        } else {
            fs::canonicalize(&exe).map_err(|_| {
                "Magnetite was moved or replaced since it started. Quit Magnetite, open it again, then update.".to_string()
            })?
        };
        Self::for_program(&exe)
    }

    fn for_program(exe: &Path) -> Result<Self, String> {
        if !cfg!(target_os = "macos") {
            return Ok(Self::at(exe.to_path_buf()));
        }
        let text = exe.to_string_lossy();
        if text.contains("/AppTranslocation/") {
            return Err("macOS is running Magnetite from a temporary copy. Move Magnetite to your Applications folder, open it from there, then update.".into());
        }
        bundle_of(exe).map(Self::at).ok_or_else(|| {
            "This copy of Magnetite isn't an app bundle, so it can't update itself. Download Magnetite.app from GitHub instead.".into()
        })
    }

    fn at(path: PathBuf) -> Self {
        let stamp = Stamp::of(&path);
        Self { path, stamp }
    }

    fn folder(&self) -> Result<&Path, String> {
        self.path.parent().ok_or_else(|| "Could not find the folder Magnetite is installed in.".to_string())
    }

    /// A new, private staging folder beside the target.
    pub(super) fn stage(&self) -> Result<Stage, String> {
        let folder = self.folder()?;
        remove_stale_stages(folder);
        let unwritable = |e: std::io::Error| {
            if matches!(e.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem) {
                format!(
                    "Magnetite can't update itself because it can't write to {}. Download the new version from GitHub instead, or move Magnetite to a folder you own.",
                    folder.display()
                )
            } else {
                format!("Could not prepare the update in {}: {e}", folder.display())
            }
        };
        let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        for n in 0..16u32 {
            let dir = folder.join(format!("{STAGE_PREFIX}{}-{}", std::process::id(), stamp.wrapping_add(n)));
            match crate::notes::print::new_private_dir(&dir) {
                Ok(()) => {
                    let stage = Stage { dir, keep: false };
                    let name = self.path.file_name().unwrap_or_default().to_string_lossy();
                    File::create_new(stage.dir.join(MARKER)).and_then(|mut f| f.write_all(name.as_bytes())).map_err(unwritable)?;
                    return Ok(stage);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(unwritable(e)),
            }
        }
        Err("Could not prepare the update: too many unfinished updates beside Magnetite.".into())
    }

    /// Put the checked download in `stage` in place of the target, unless
    /// `cancelled` says otherwise before the first rename. `ready` runs once
    /// the new version is known to start here, with nothing changed yet (the
    /// backup); if it fails, nothing changes. The restart then waits for
    /// `close`.
    pub(super) fn put_in_place(
        &self,
        stage: Stage,
        version: Version,
        ready: impl FnOnce() -> Result<(), String>,
        cancelled: impl Fn() -> bool,
    ) -> Result<(), String> {
        let new = self.prepare(&stage, version)?;
        ready()?;
        self.commit(stage, &new, cancelled)
    }

    /// The same for the copy of version `version` at `kept` (in a backup).
    pub(super) fn put_back(
        &self,
        kept: &Path,
        version: Version,
        ready: impl FnOnce() -> Result<(), String>,
        cancelled: impl Fn() -> bool,
    ) -> Result<(), String> {
        let stage = self.stage()?;
        let new = stage.dir.join(if cfg!(target_os = "macos") { "Magnetite.app" } else { "kept.exe" });
        transfer::copy_item(kept, &new).map_err(|e| e.message())?;
        let program = program_in(&new);
        if !fs::symlink_metadata(&program).is_ok_and(|m| m.is_file()) {
            return Err(format!("{} doesn't hold Magnetite. Nothing was changed.", kept.display()));
        }
        // A backup on a drive that keeps no permissions (exFAT, say).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).map_err(|e| format!("Could not prepare that version: {e}"))?;
        }
        answers_version(&program, version)?;
        ready()?;
        self.commit(stage, &new, cancelled)
    }

    /// What is replaced: the program, or on macOS the `.app` folder.
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// Whether what is installed is still `version`: a copy of it is only
    /// worth keeping under that name if so.
    pub(super) fn is_version(&self, version: Version) -> Result<(), String> {
        answers_version(&program_in(&self.path), version)
            .map_err(|_| format!("The installed Magnetite isn't version {version} anymore. Quit Magnetite and open it again. Nothing was changed."))
    }

    fn commit(&self, mut stage: Stage, new: &Path, cancelled: impl Fn() -> bool) -> Result<(), String> {
        let mut commit = COMMIT.lock().unwrap_or_else(PoisonError::into_inner);
        if commit.closing {
            return Err("Magnetite closed before the update was put in place. Nothing was changed.".into());
        }
        if cancelled() {
            return Err("Cancelled.".into());
        }
        if Stamp::of(&self.path) != self.stamp {
            return Err("Magnetite was replaced, maybe by another window's update, while this one downloaded. Quit Magnetite and open it again. Nothing was changed.".into());
        }
        let program = self.swap(&mut stage, new)?;
        // The old copy may still be running from the staging folder.
        stage.keep = true;
        commit.restart = Some(Restart { program, stage: stage.dir.clone() });
        Ok(())
    }

    /// Unpack and try the download: the new app or program, ready to swap in.
    #[cfg(target_os = "macos")]
    fn prepare(&self, stage: &Stage, version: Version) -> Result<PathBuf, String> {
        let unpacked = stage.dir.join("new");
        fs::create_dir(&unpacked).map_err(|e| format!("Could not unpack the update: {e}"))?;
        let mut tar = Command::new("/usr/bin/tar");
        tar.arg("-xzf").arg(stage.download()).arg("-C").arg(&unpacked);
        run_quietly(&mut tar, Duration::from_secs(120)).map_err(|e| format!("Could not unpack the update: {e}"))?;
        let _ = fs::remove_file(stage.download());
        let app = unpacked.join("Magnetite.app");
        let program = app.join("Contents").join("MacOS").join("magnetite");
        let real_dir = fs::symlink_metadata(&app).is_ok_and(|m| m.is_dir());
        let real_file = fs::symlink_metadata(&program).is_ok_and(|m| m.is_file());
        if !real_dir || !real_file {
            return Err("The update doesn't contain Magnetite.app. Nothing was changed.".into());
        }
        sync_tree(&app);
        answers_version(&program, version)?;
        Ok(app)
    }

    #[cfg(target_os = "macos")]
    fn swap(&self, stage: &mut Stage, app: &Path) -> Result<PathBuf, String> {
        swap_paths(app, &self.path).map_err(|e| self.not_swapped(stage, e))?;
        Ok(self.path.clone())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn prepare(&self, stage: &Stage, version: Version) -> Result<PathBuf, String> {
        use std::os::unix::fs::PermissionsExt;
        let new = stage.download();
        fs::set_permissions(&new, fs::Permissions::from_mode(0o755)).map_err(|e| format!("Could not prepare the update: {e}"))?;
        answers_version(&new, version)?;
        Ok(new)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn swap(&self, _stage: &mut Stage, new: &Path) -> Result<PathBuf, String> {
        // One rename replaces the program; the running one keeps its copy.
        fs::rename(new, &self.path).map_err(|e| self.cant_replace(e))?;
        sync_dir(self.folder()?);
        Ok(self.path.clone())
    }

    #[cfg(windows)]
    fn prepare(&self, stage: &Stage, version: Version) -> Result<PathBuf, String> {
        let new = stage.download();
        answers_version(&new, version)?;
        Ok(new)
    }

    #[cfg(windows)]
    fn swap(&self, stage: &mut Stage, new: &Path) -> Result<PathBuf, String> {
        // Read here, before it is moved aside (see `Access`).
        let access = crate::notes::print::Access::of(&self.path);
        let old = stage.dir.join("previous.exe");
        fs::rename(&self.path, &old).map_err(|e| self.cant_replace(e))?;
        if let Err(e) = fs::rename(new, &self.path) {
            // Put the old program back where it was.
            let failed = match fs::rename(&old, &self.path) {
                Ok(()) => NotSwapped::Untouched(e),
                Err(back) => NotSwapped::Stranded { error: e, back, old },
            };
            return Err(self.not_swapped(stage, failed));
        }
        // The new program was made in the private staging folder, open to
        // this user alone. Give it the access the old one had, so whoever
        // could run Magnetite from here still can. If that fails, it stays
        // private: it still runs for this user.
        if let Err(e) = access.and_then(|access| access.give_to(&self.path)) {
            eprintln!("Magnetite: the updated program keeps access for this user only: {e}");
        }
        Ok(self.path.clone())
    }

    /// Why a swap didn't happen. When the previous version couldn't be put
    /// back, its copy in the staging folder is the user's only one: no
    /// cleanup may remove it, and the message says where it is.
    #[cfg(any(target_os = "macos", windows))]
    fn not_swapped(&self, stage: &mut Stage, failed: NotSwapped) -> String {
        match failed {
            NotSwapped::Untouched(e) => self.cant_replace(e),
            NotSwapped::Stranded { error, back, old } => {
                stage.keep_for_recovery();
                format!(
                    "The update failed ({error}) and the previous version couldn't be put back ({back}). It is at {}; move it to {}.",
                    old.display(),
                    self.path.display()
                )
            }
        }
    }

    fn cant_replace(&self, e: std::io::Error) -> String {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            format!("Magnetite isn't allowed to replace {}. Download the new version from GitHub instead.", self.path.display())
        } else {
            format!("Could not put the update in place: {e}. Nothing was changed.")
        }
    }
}

/// How a swap that didn't happen left things.
#[cfg(any(target_os = "macos", windows))]
enum NotSwapped {
    /// The installed copy is where it was.
    Untouched(std::io::Error),
    /// The installed copy was moved to `old` and couldn't be moved back.
    Stranded { error: std::io::Error, back: std::io::Error, old: PathBuf },
}

/// The program itself: on macOS, the one inside the `.app` folder `app`.
fn program_in(app: &Path) -> PathBuf {
    if cfg!(target_os = "macos") { app.join("Contents").join("MacOS").join("magnetite") } else { app.to_path_buf() }
}

/// The `.app` folder holding `exe` (`X.app/Contents/MacOS/<exe>`).
pub(super) fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    let named = |p: &Path, n: &str| p.file_name() == Some(OsStr::new(n));
    let is_app = app.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"));
    (named(macos, "MacOS") && named(contents, "Contents") && is_app).then(|| app.to_path_buf())
}

/// A staging folder; removed when dropped unless `keep` is set.
pub(super) struct Stage {
    dir: PathBuf,
    keep: bool,
}

impl Stage {
    fn download(&self) -> PathBuf {
        let name = if cfg!(target_os = "macos") {
            "release.tar.gz"
        } else if cfg!(windows) {
            "magnetite.exe"
        } else {
            "magnetite"
        };
        self.dir.join(name)
    }

    /// The file the download is written to, readable only by the user.
    pub(super) fn create_download(&self) -> Result<File, String> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o700);
        }
        options.open(self.download()).map_err(|e| format!("Could not save the update: {e}"))
    }

    /// Keep this folder from every cleanup: it holds the only copy of the
    /// previous version. If the marker can't be removed, the sweep still
    /// passes it by while what it names is missing (`remove_stale_stages`).
    #[cfg(any(target_os = "macos", windows))]
    fn keep_for_recovery(&mut self) {
        self.keep = true;
        let _ = fs::remove_file(self.dir.join(MARKER));
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// The installed update, started once the window has closed.
pub(super) struct Restart {
    /// The new program (on macOS, the `.app` folder).
    program: PathBuf,
    /// The staging folder, holding the old copy.
    stage: PathBuf,
}

impl Restart {
    /// Start the new version with this run's arguments, then remove the
    /// old copy where the system allows it while it runs (not on Windows).
    pub(super) fn run(self) -> std::io::Result<()> {
        let args = restart_args(std::env::args_os().skip(1), &self.stage);
        let mut cmd = if cfg!(target_os = "macos") {
            // LaunchServices starts it as an app; -n even while this one exits.
            let mut cmd = Command::new("/usr/bin/open");
            cmd.arg("-n").arg(&self.program).arg("--args");
            cmd
        } else {
            Command::new(&self.program)
        };
        cmd.args(&args).stdin(Stdio::null());
        cmd.spawn()?;
        if cfg!(unix) {
            let _ = fs::remove_dir_all(&self.stage);
        }
        Ok(())
    }
}

/// This run's arguments for the new version: the same, without an earlier
/// finish flag, then the flag naming `stage`.
fn restart_args(given: impl IntoIterator<Item = OsString>, stage: &Path) -> Vec<OsString> {
    let mut args = Vec::new();
    let mut given = given.into_iter();
    while let Some(a) = given.next() {
        if a == FINISH_FLAG {
            given.next();
            continue;
        }
        // An option's value stays as it is, even one spelled like the flag.
        let takes_value = a == "--data-dir";
        args.push(a);
        if takes_value {
            args.extend(given.next());
        }
    }
    args.push(FINISH_FLAG.into());
    args.push(stage.into());
    args
}

/// `--finish-update <folder>`: this process was started by an update.
/// Remove the staging folder it names, once the old copy has exited, if it
/// is one of ours beside this program.
pub fn finish(stage: &OsStr) {
    JUST_UPDATED.store(true, Ordering::Relaxed);
    let stage = PathBuf::from(stage);
    let beside_us = Target::current().ok().and_then(|t| t.path.parent().map(Path::to_path_buf)).as_deref() == stage.parent();
    if !beside_us || !is_stage(&stage) {
        return;
    }
    let _ = std::thread::Builder::new().name("magnetite-update-cleanup".into()).stack_size(64 * 1024).spawn(move || {
        // On Windows the old program is in there until it has exited.
        for _ in 0..40 {
            if fs::remove_dir_all(&stage).is_ok() || !stage.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    });
}

/// A staging folder this updater made: its name, a real folder (not a
/// link) and the marker inside.
fn is_stage(dir: &Path) -> bool {
    dir.file_name().is_some_and(super::is_stage_name)
        && fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir())
        && fs::symlink_metadata(dir.join(MARKER)).is_ok_and(|m| m.is_file())
}

/// What the staging folder `dir` updates, as its marker names it: a
/// program or app in the same folder.
fn stage_target(dir: &Path) -> Option<PathBuf> {
    use std::io::Read;
    let mut name = String::new();
    File::open(dir.join(MARKER)).ok()?.take(1024).read_to_string(&mut name).ok()?;
    let plain = Path::new(&name).file_name().is_some_and(|n| n == OsStr::new(&name));
    plain.then(|| dir.parent().map(|p| p.join(&name))).flatten()
}

/// Remove staging folders a crash or a failed cleanup left behind, for
/// whichever program beside them they belong to, while it is in place.
fn remove_stale_stages(folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if !is_stage(&path) {
            continue;
        }
        // Nothing where the update went: the previous copy may be in here.
        if stage_target(&path).is_none_or(|t| fs::symlink_metadata(t).is_err()) {
            continue;
        }
        let old = fs::symlink_metadata(&path).ok().and_then(|m| m.modified().ok()).and_then(|m| m.elapsed().ok()).is_some_and(|age| age > STALE);
        if old {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// Run `program --version` and require `magnetite <version>`: the new
/// program starts on this computer and is the version that was signed.
fn answers_version(program: &Path, version: Version) -> Result<(), String> {
    let mut cmd = Command::new(program);
    cmd.arg("--version");
    let out = run_quietly(&mut cmd, VERSION_TIMEOUT).map_err(|e| format!("That version of Magnetite didn't start on this computer ({e}). Nothing was changed."))?;
    let expected = format!("magnetite {version}");
    if String::from_utf8_lossy(&out).trim_end() == expected {
        Ok(())
    } else {
        Err("That copy of Magnetite didn't report the expected version. Nothing was changed.".into())
    }
}

/// Run `cmd` to the end with a time limit, returning what it printed.
fn run_quietly(cmd: &mut Command, limit: Duration) -> Result<Vec<u8>, String> {
    use std::io::Read;
    const LATE: &str = "it didn't finish in time";
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    crate::feeds::hide_console(cmd);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let deadline = Instant::now() + limit;
    // The output is read on the side, so something the program leaves
    // running with it open can't hold this past the deadline.
    let printed = match child.stdout.take() {
        Some(stdout) => {
            let (tx, rx) = std::sync::mpsc::channel();
            let reader = std::thread::Builder::new().name("magnetite-update-output".into()).stack_size(64 * 1024).spawn(move || {
                let mut out = Vec::new();
                let _ = stdout.take(4096).read_to_end(&mut out);
                let _ = tx.send(out);
            });
            if let Err(e) = reader {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.to_string());
            }
            Some(rx)
        }
        None => None,
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(LATE.into());
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    let out = match printed {
        Some(rx) => rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).map_err(|_| LATE.to_string())?,
        None => Vec::new(),
    };
    if status.success() { Ok(out) } else { Err(format!("it stopped with {status}")) }
}

/// Swap two folders in one step where the drive allows it, else in two
/// renames that undo the first if the second fails. Either way the old one
/// ends up in the staging folder, which is removed after the restart.
#[cfg(target_os = "macos")]
fn swap_paths(new: &Path, target: &Path) -> Result<(), NotSwapped> {
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput));
    let (from, to) = (c(new).map_err(NotSwapped::Untouched)?, c(target).map_err(NotSwapped::Untouched)?);
    // SAFETY: both are NUL-terminated paths that live through the call.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if !matches!(error.raw_os_error(), Some(libc::ENOTSUP | libc::EINVAL)) {
        return Err(NotSwapped::Untouched(error));
    }
    // The drive can't swap (not APFS): move the old one aside first.
    let old = new.with_file_name("previous.app");
    fs::rename(target, &old).map_err(NotSwapped::Untouched)?;
    if let Err(error) = fs::rename(new, target) {
        return Err(match fs::rename(&old, target) {
            Ok(()) => NotSwapped::Untouched(error),
            Err(back) => NotSwapped::Stranded { error, back, old },
        });
    }
    Ok(())
}

/// Flush every file of the new app to disk before it is put in place.
#[cfg(target_os = "macos")]
fn sync_tree(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            sync_tree(&entry.path());
        } else if kind.is_file() {
            let _ = File::open(entry.path()).and_then(|f| f.sync_all());
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn sync_dir(dir: &Path) {
    let _ = File::open(dir).and_then(|f| f.sync_all());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new folder of the test's own, removed when the test ends, even by
    /// a failed assertion.
    struct Temp(PathBuf);

    impl Temp {
        fn new(tag: &str) -> Self {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            loop {
                let n = N.fetch_add(1, Ordering::Relaxed);
                let dir = std::env::temp_dir().join(format!("magnetite-update-test-{tag}-{}-{n}", std::process::id()));
                match fs::create_dir(&dir) {
                    Ok(()) => return Self(dir),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("could not make {}: {e}", dir.display()),
                }
            }
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl std::ops::Deref for Temp {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    #[test]
    fn the_app_bundle_is_found_from_its_program() {
        let app = Path::new("/Applications/Magnetite.app");
        assert_eq!(bundle_of(&app.join("Contents/MacOS/magnetite")).as_deref(), Some(app));
        assert_eq!(bundle_of(Path::new("/Applications/My Notes.APP/Contents/MacOS/magnetite")).as_deref(), Some(Path::new("/Applications/My Notes.APP")));
        assert_eq!(bundle_of(Path::new("/Users/me/dev/target/release/magnetite")), None);
        assert_eq!(bundle_of(Path::new("/Applications/Magnetite/Contents/MacOS/magnetite")), None);
        assert_eq!(bundle_of(Path::new("magnetite")), None);
    }

    #[test]
    fn stages_are_private_and_removed_unless_kept() {
        let dir = Temp::new("stage");
        let target = Target::at(dir.join("magnetite"));
        let stage = target.stage().unwrap();
        let path = stage.dir.clone();
        assert!(is_stage(&path));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o700);
        }
        #[cfg(windows)]
        assert!(crate::notes::print::dir_is_private(&path));
        drop(stage.create_download().unwrap());
        assert!(stage.create_download().is_err(), "the download file is never reused");
        drop(stage);
        assert!(!path.exists());
        let mut kept = target.stage().unwrap();
        kept.keep = true;
        let kept_path = kept.dir.clone();
        drop(kept);
        assert!(kept_path.exists());
    }

    #[test]
    fn restarting_keeps_the_arguments_and_names_the_new_stage() {
        let given = ["--data-dir", "--finish-update", "--finish-update", "/old/stage"].map(OsString::from);
        let args = restart_args(given, Path::new("/new/stage"));
        assert_eq!(args, ["--data-dir", "--finish-update", "--finish-update", "/new/stage"].map(OsString::from));
        let given = ["--finish-update", "/old/stage", "--data-dir", "/notes"].map(OsString::from);
        assert_eq!(restart_args(given, Path::new("/s")), ["--data-dir", "/notes", "--finish-update", "/s"].map(OsString::from));
    }

    #[cfg(unix)]
    #[test]
    fn only_old_staging_folders_this_updater_made_are_swept() {
        let dir = Temp::new("sweep");
        fs::write(dir.join("magnetite"), "installed").unwrap();
        let made = |name: &str, marked: bool| {
            let path = dir.join(name);
            fs::create_dir(&path).unwrap();
            if marked {
                fs::write(path.join(MARKER), "magnetite").unwrap();
            }
            path
        };
        let fresh = made(&format!("{STAGE_PREFIX}1-1"), true);
        let mine = made("notes", false);
        let old = made(&format!("{STAGE_PREFIX}2-2"), true);
        let unmarked = made(&format!("{STAGE_PREFIX}3-3"), false);
        let other_name = made(&format!("{STAGE_PREFIX}backup"), true);
        // Age the folders (opening a folder to set its time works on Unix).
        for path in [&mine, &old, &unmarked, &other_name] {
            File::open(path).unwrap().set_modified(SystemTime::now() - 2 * STALE).unwrap();
        }
        remove_stale_stages(&dir);
        assert!(fresh.exists() && mine.exists() && unmarked.exists() && other_name.exists());
        assert!(!old.exists(), "an old staging folder is removed");
    }

    #[cfg(windows)]
    #[test]
    fn on_windows_the_new_program_gets_the_old_ones_access() {
        use crate::notes::print::access_text;
        let dir = Temp::new("access");
        let installed = dir.join("magnetite.exe");
        fs::write(&installed, "old").unwrap();
        let before = access_text(&installed).unwrap();
        let target = Target::at(installed.clone());
        let mut stage = target.stage().unwrap();
        fs::write(stage.download(), "new").unwrap();
        let staged = access_text(&stage.download()).unwrap();
        assert_ne!(staged, before, "the download is private in the staging folder");
        let new = stage.download();
        target.swap(&mut stage, &new).unwrap();
        assert_eq!(fs::read_to_string(&installed).unwrap(), "new");
        // Whether a list is marked as inheriting automatically ("AI")
        // depends on how it was set; the entries are what count.
        let entries = |text: String| text.replacen("D:AI(", "D:(", 1);
        assert_eq!(entries(access_text(&installed).unwrap()), entries(before), "the program keeps the access it had");
        assert_eq!(fs::read_to_string(stage.dir.join("previous.exe")).unwrap(), "old");
    }

    #[cfg(unix)]
    #[test]
    fn no_update_sweeps_a_folder_whose_program_is_missing() {
        let dir = Temp::new("stranded");
        let aged = |name: &str, marker: &str| {
            let path = dir.join(name);
            fs::create_dir(&path).unwrap();
            fs::write(path.join(MARKER), marker).unwrap();
            fs::write(path.join("previous"), "a copy").unwrap();
            File::open(&path).unwrap().set_modified(SystemTime::now() - 2 * STALE).unwrap();
            path
        };
        // A failed swap of "magnetite" whose marker couldn't be removed,
        // beside a second copy, "magnetite-beta", that updates too.
        let stranded = aged(&format!("{STAGE_PREFIX}5-5"), "magnetite");
        let leftover = aged(&format!("{STAGE_PREFIX}6-6"), "magnetite-beta");
        let odd = aged(&format!("{STAGE_PREFIX}7-7"), "../magnetite-beta");
        fs::write(dir.join("magnetite-beta"), "installed").unwrap();
        let beta = Target::at(dir.join("magnetite-beta"));
        drop(beta.stage().unwrap());
        assert!(stranded.join("previous").exists(), "the only copy of the other program stays");
        assert!(!leftover.exists(), "the second copy's own leftover goes");
        assert!(odd.exists(), "a marker naming anything but a file beside it is left alone");
        // Once a copy is back in place, its old folder goes too.
        fs::write(dir.join("magnetite"), "put back").unwrap();
        drop(beta.stage().unwrap());
        assert!(!stranded.exists());
    }

    #[cfg(unix)]
    fn script(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_new_program_must_answer_with_the_signed_version() {
        let dir = Temp::new("version");
        let v = Version::parse("2.3.4").unwrap();
        let good = dir.join("good");
        script(&good, "echo 'magnetite 2.3.4'");
        assert!(answers_version(&good, v).is_ok());
        let other = dir.join("other");
        script(&other, "echo 'magnetite 2.3.3'");
        assert!(answers_version(&other, v).is_err());
        let failing = dir.join("failing");
        script(&failing, "echo 'magnetite 2.3.4'; exit 3");
        assert!(answers_version(&failing, v).is_err());
        assert!(answers_version(&dir.join("missing"), v).is_err());
        let slow = dir.join("slow");
        script(&slow, "exec sleep 30");
        let started = Instant::now();
        assert!(run_quietly(&mut Command::new(&slow), Duration::from_millis(300)).is_err());
        assert!(started.elapsed() < Duration::from_secs(10));
        // Something left running with the output open doesn't hold the
        // check past its deadline.
        let lingering = dir.join("lingering");
        script(&lingering, "echo 'magnetite 2.3.4'; sleep 2 &");
        let started = Instant::now();
        assert!(run_quietly(&mut Command::new(&lingering), Duration::from_millis(300)).is_err());
        assert!(started.elapsed() < Duration::from_millis(1500));
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_checked_program_replaces_the_old_one_in_one_rename() {
        let dir = Temp::new("swap");
        let installed = dir.join("magnetite");
        script(&installed, "echo 'magnetite 0.0.1'");
        let old_program = "#!/bin/sh\necho 'magnetite 0.0.1'\n";
        let new_program = "#!/bin/sh\necho 'magnetite 9.9.9'\n";
        let target = Target::at(installed.clone());
        let v = Version::parse("9.9.9").unwrap();
        let staged = |program: &str| {
            let stage = target.stage().unwrap();
            fs::write(stage.download(), program).unwrap();
            let dir = stage.dir.clone();
            (stage, dir)
        };

        // A program that doesn't start leaves the old one alone.
        let (stage, stage_dir) = staged("not a program");
        assert!(target.put_in_place(stage, v, || Ok(()), || false).is_err());
        assert!(!stage_dir.exists(), "a failed update cleans up");
        assert_eq!(fs::read_to_string(&installed).unwrap(), old_program);

        // Cancelled before the rename: nothing changes.
        let (stage, stage_dir) = staged(new_program);
        assert_eq!(target.put_in_place(stage, v, || Ok(()), || true), Err("Cancelled.".into()));
        assert!(!stage_dir.exists());
        assert_eq!(fs::read_to_string(&installed).unwrap(), old_program);

        // The backup fails: nothing changes.
        let (stage, stage_dir) = staged(new_program);
        assert_eq!(target.put_in_place(stage, v, || Err("no room".into()), || false), Err("no room".into()));
        assert!(!stage_dir.exists());
        assert_eq!(fs::read_to_string(&installed).unwrap(), old_program);

        // Replaced by something else meanwhile: that one stays.
        let (stage, _) = staged(new_program);
        let elsewhere = dir.join("other-update");
        script(&elsewhere, "echo 'magnetite 9.9.8'");
        fs::rename(&elsewhere, &installed).unwrap();
        assert!(target.put_in_place(stage, v, || Ok(()), || false).unwrap_err().contains("replaced"));
        assert!(fs::read_to_string(&installed).unwrap().contains("9.9.8"));

        let target = Target::at(installed.clone());
        let stage = target.stage().unwrap();
        fs::write(stage.download(), new_program).unwrap();
        target.put_in_place(stage, v, || Ok(()), || false).unwrap();
        assert!(answers_version(&installed, v).is_ok());
        let restart = COMMIT.lock().unwrap().restart.take().unwrap();
        assert_eq!(restart.program, installed);

        // Back to the old program, kept in a backup. What isn't that version
        // (damaged, say) is refused; what is goes in, and the backup stays.
        let kept = dir.join("kept");
        script(&kept, "echo 'magnetite 0.0.1'");
        let old = Version::parse("0.0.1").unwrap();
        let target = Target::at(installed.clone());
        assert!(target.put_back(&kept, Version::parse("0.0.2").unwrap(), || Ok(()), || false).is_err());
        assert!(target.put_back(&dir.join("gone"), old, || Ok(()), || false).is_err());
        assert!(target.is_version(v).is_ok(), "still the new one");
        assert!(target.is_version(old).is_err(), "never kept under another version's name");
        // As on a drive that keeps no permissions.
        fs::set_permissions(&kept, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        target.put_back(&kept, old, || Ok(()), || false).unwrap();
        assert_eq!(fs::read_to_string(&installed).unwrap(), old_program);
        assert!(target.is_version(old).is_ok());
        assert_eq!(fs::read_to_string(&kept).unwrap(), old_program, "the backup stays");
        assert_eq!(COMMIT.lock().unwrap().restart.take().unwrap().program, installed);
    }
}
