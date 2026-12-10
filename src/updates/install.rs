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

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use super::{Release, Version, FINISH_FLAG};

/// Staging folders are named `.magnetite-update-<pid>-<n>`.
pub(super) const STAGE_PREFIX: &str = ".magnetite-update-";
/// Staging folders older than this, left by a crash, are removed by the next update.
const STALE: Duration = Duration::from_secs(60 * 60);
/// How long the new program may take to answer `--version`.
const VERSION_TIMEOUT: Duration = Duration::from_secs(20);

static JUST_UPDATED: AtomicBool = AtomicBool::new(false);
/// Held while a swap runs, so the process never exits halfway through one.
static SWAPPING: Mutex<()> = Mutex::new(());

/// Wait for a swap in progress to finish (before the process exits).
pub(super) fn wait_for_swap() {
    drop(SWAPPING.lock());
}

/// This process was started by an update (see `finish`).
pub fn just_updated() -> bool {
    JUST_UPDATED.load(Ordering::Relaxed)
}

/// What the update replaces.
pub(super) struct Target {
    /// The program, or on macOS the `.app` folder.
    path: PathBuf,
}

impl Target {
    /// The running copy.
    pub(super) fn current() -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|e| format!("Could not find where Magnetite is installed: {e}"))?;
        // Resolve links so the real file is replaced, not a link to it.
        let exe = if cfg!(windows) { exe } else { fs::canonicalize(&exe).unwrap_or(exe) };
        Self::for_program(&exe)
    }

    fn for_program(exe: &Path) -> Result<Self, String> {
        if !cfg!(target_os = "macos") {
            return Ok(Self { path: exe.to_path_buf() });
        }
        let text = exe.to_string_lossy();
        if text.contains("/AppTranslocation/") {
            return Err("macOS is running Magnetite from a temporary copy. Move Magnetite to your Applications folder, open it from there, then update.".into());
        }
        bundle_of(exe).map(|path| Self { path }).ok_or_else(|| {
            "This copy of Magnetite isn't an app bundle, so it can't update itself. Download Magnetite.app from GitHub instead.".into()
        })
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
            match private_dir(&dir) {
                Ok(()) => return Ok(Stage { dir, keep: false }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(unwritable(e)),
            }
        }
        Err("Could not prepare the update: too many unfinished updates beside Magnetite.".into())
    }

    /// Put the checked download in `stage` in place of the target.
    pub(super) fn put_in_place(&self, mut stage: Stage, release: Release) -> Result<Restart, String> {
        let program = {
            let _swapping = SWAPPING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            self.swap(&stage, release.version)?
        };
        // The old copy may still be running from the staging folder.
        stage.keep = true;
        Ok(Restart { release, program, stage: stage.dir.clone() })
    }

    #[cfg(target_os = "macos")]
    fn swap(&self, stage: &Stage, version: Version) -> Result<PathBuf, String> {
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
        swap_paths(&app, &self.path).map_err(|e| self.cant_replace(e))?;
        Ok(self.path.clone())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn swap(&self, stage: &Stage, version: Version) -> Result<PathBuf, String> {
        use std::os::unix::fs::PermissionsExt;
        let new = stage.download();
        fs::set_permissions(&new, fs::Permissions::from_mode(0o755)).map_err(|e| format!("Could not prepare the update: {e}"))?;
        answers_version(&new, version)?;
        // One rename replaces the program; the running one keeps its copy.
        fs::rename(&new, &self.path).map_err(|e| self.cant_replace(e))?;
        sync_dir(self.folder()?);
        Ok(self.path.clone())
    }

    #[cfg(windows)]
    fn swap(&self, stage: &Stage, version: Version) -> Result<PathBuf, String> {
        let new = stage.download();
        answers_version(&new, version)?;
        let old = stage.dir.join("previous.exe");
        fs::rename(&self.path, &old).map_err(|e| self.cant_replace(e))?;
        if let Err(e) = fs::rename(&new, &self.path) {
            // Put the old program back where it was.
            if let Err(back) = fs::rename(&old, &self.path) {
                return Err(format!(
                    "The update failed ({e}) and the previous version couldn't be put back ({back}). It is at {}; move it to {}.",
                    old.display(),
                    self.path.display()
                ));
            }
            return Err(self.cant_replace(e));
        }
        Ok(self.path.clone())
    }

    fn cant_replace(&self, e: std::io::Error) -> String {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            format!("Magnetite isn't allowed to replace {}. Download the new version from GitHub instead.", self.path.display())
        } else {
            format!("Could not put the update in place: {e}. Nothing was changed.")
        }
    }
}

/// The `.app` folder holding `exe` (`X.app/Contents/MacOS/<exe>`).
fn bundle_of(exe: &Path) -> Option<PathBuf> {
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
    pub(super) release: Release,
    /// The new program (on macOS, the `.app` folder).
    program: PathBuf,
    /// The staging folder, holding the old copy.
    stage: PathBuf,
}

impl Restart {
    /// Start the new version with this run's arguments, then remove the
    /// old copy where the system allows it while it runs (not on Windows).
    pub(super) fn run(self) -> std::io::Result<()> {
        let mut args: Vec<OsString> = Vec::new();
        let mut given = std::env::args_os().skip(1);
        while let Some(a) = given.next() {
            if a == FINISH_FLAG {
                given.next();
            } else {
                args.push(a);
            }
        }
        args.push(FINISH_FLAG.into());
        args.push(self.stage.clone().into());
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

/// `--finish-update <folder>`: this process was started by an update.
/// Remove the staging folder it names, once the old copy has exited, if it
/// is one of ours beside this program.
pub fn finish(stage: &OsStr) {
    JUST_UPDATED.store(true, Ordering::Relaxed);
    let stage = PathBuf::from(stage);
    let ours = stage.file_name().is_some_and(super::is_stage_name)
        && Target::current().ok().and_then(|t| t.path.parent().map(Path::to_path_buf)).as_deref() == stage.parent();
    if !ours || fs::symlink_metadata(&stage).map_or(true, |m| !m.is_dir()) {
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

/// Remove staging folders a crash or a failed cleanup left behind.
fn remove_stale_stages(folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        if !super::is_stage_name(&entry.file_name()) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else { continue };
        let old = meta.modified().ok().and_then(|m| m.elapsed().ok()).is_some_and(|age| age > STALE);
        if meta.is_dir() && old {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    fs::create_dir(dir)
}

/// Run `program --version` and require `magnetite <version>`: the new
/// program starts on this computer and is the version that was signed.
fn answers_version(program: &Path, version: Version) -> Result<(), String> {
    let mut cmd = Command::new(program);
    cmd.arg("--version");
    let out = run_quietly(&mut cmd, VERSION_TIMEOUT).map_err(|e| format!("The new version didn't start on this computer ({e}). Nothing was changed."))?;
    let expected = format!("magnetite {version}");
    if String::from_utf8_lossy(&out).trim_end() == expected {
        Ok(())
    } else {
        Err("The new version didn't report the expected version. Nothing was changed.".into())
    }
}

/// Run `cmd` to the end with a time limit, returning what it printed.
fn run_quietly(cmd: &mut Command, limit: Duration) -> Result<Vec<u8>, String> {
    use std::io::Read;
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    crate::feeds::hide_console(cmd);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("it didn't finish in time".into());
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    let mut out = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let _ = stdout.take(4096).read_to_end(&mut out);
    }
    if status.success() { Ok(out) } else { Err(format!("it stopped with {status}")) }
}

/// Swap two folders in one step where the drive allows it, else in two
/// renames that undo the first if the second fails.
#[cfg(target_os = "macos")]
fn swap_paths(new: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput));
    let (from, to) = (c(new)?, c(target)?);
    // SAFETY: both are NUL-terminated paths that live through the call.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if !matches!(error.raw_os_error(), Some(libc::ENOTSUP | libc::EINVAL)) {
        return Err(error);
    }
    // The drive can't swap (not APFS): move the old one aside first.
    let aside = new.with_file_name("previous.app");
    fs::rename(target, &aside)?;
    if let Err(e) = fs::rename(new, target) {
        fs::rename(&aside, target)?;
        return Err(e);
    }
    fs::rename(&aside, new)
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

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("magnetite-update-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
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
        let dir = temp("stage");
        let target = Target { path: dir.join("magnetite") };
        let stage = target.stage().unwrap();
        let path = stage.dir.clone();
        assert!(super::super::is_stage_name(path.file_name().unwrap()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o700);
        }
        drop(stage.create_download().unwrap());
        assert!(stage.create_download().is_err(), "the download file is never reused");
        drop(stage);
        assert!(!path.exists());
        let mut kept = target.stage().unwrap();
        kept.keep = true;
        let kept_path = kept.dir.clone();
        drop(kept);
        assert!(kept_path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_old_staging_folders_are_swept() {
        let dir = temp("sweep");
        let fresh = dir.join(format!("{STAGE_PREFIX}1-1"));
        fs::create_dir(&fresh).unwrap();
        let mine = dir.join("notes");
        fs::create_dir(&mine).unwrap();
        remove_stale_stages(&dir);
        assert!(fresh.exists() && mine.exists());
        let _ = fs::remove_dir_all(&dir);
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
        let dir = temp("version");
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
        script(&slow, "sleep 30");
        let started = Instant::now();
        assert!(run_quietly(&mut Command::new(&slow), Duration::from_millis(300)).is_err());
        assert!(started.elapsed() < Duration::from_secs(10));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_checked_program_replaces_the_old_one_in_one_rename() {
        let dir = temp("swap");
        let installed = dir.join("magnetite");
        script(&installed, "echo 'magnetite 0.0.1'");
        let target = Target { path: installed.clone() };
        let v = Version::parse("9.9.9").unwrap();
        let release = Release { version: v, size: 1 };

        // A program that doesn't start leaves the old one alone.
        let stage = target.stage().unwrap();
        fs::write(stage.download(), "not a program").unwrap();
        let stage_dir = stage.dir.clone();
        assert!(target.put_in_place(stage, release).is_err());
        assert!(!stage_dir.exists(), "a failed update cleans up");
        assert_eq!(fs::read_to_string(&installed).unwrap(), "#!/bin/sh\necho 'magnetite 0.0.1'\n");

        let stage = target.stage().unwrap();
        fs::write(stage.download(), "#!/bin/sh\necho 'magnetite 9.9.9'\n").unwrap();
        let restart = target.put_in_place(stage, release).unwrap();
        assert_eq!(restart.program, installed);
        assert!(answers_version(&installed, v).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }
}
