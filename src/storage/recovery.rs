//! A single writer owns each workspace. Before publishing a user edit, leave
//! a small receipt in the corresponding top-level folder. Only the receipt
//! names a candidate for recovery. Never guess from timestamps or scan a
//! notebook tree for temporary files.
use super::*;
use crate::notes::{format::Format, store::NoteStore};
use serde::{Deserialize, Serialize};
use std::io::Read;

const RECEIPT: &str = ".magnetite-save.json";
// A stuck recent-file or sidebar save must not disable assistants or
// prevent the owner from changing their permissions.
const PREFERENCES: &str = ".magnetite-preferences-save.json";

fn receipt_for(dir: &Path, path: &Path) -> &'static str {
    if dir.file_name().is_some_and(|d| d == SETTINGS_DIR)
        && matches!(path.file_name().and_then(|n| n.to_str()), Some(NOTE_ORDER_FILE | RECENT_FILES_FILE)) {
        PREFERENCES
    } else {
        RECEIPT
    }
}

const FOLDERS: [&str; 4] = [TASKS_DIR, CALENDAR_DIR, SETTINGS_DIR, NOTES_DIR];

#[derive(Serialize, Deserialize)]
struct Save {
    target: String,
    staged: String,
    before: Option<u64>,
    after: u64,
    #[serde(default)]
    reserving: bool,
    #[serde(default)]
    displacing: bool,
}

fn read_receipt(path: &Path) -> io::Result<Save> {
    if !fs::symlink_metadata(path)?.is_file() { return Err(io::ErrorKind::InvalidData.into()); }
    Ok(serde_json::from_reader(BufReader::new(File::open(path)?.take(64 * 1024)))?)
}

pub(super) fn mark_reservation(receipt: &Path) -> io::Result<()> {
    let mut save = read_receipt(receipt)?;
    if save.reserving { return Ok(()); }
    save.reserving = true;
    atomic_write(receipt, &serde_json::to_vec_pretty(&save)?)
}

// Change detection only. Include every byte, including trailing CR and LF.
const INITIAL: u64 = 0xcbf2_9ce4_8422_2325;

fn extend(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

pub(super) fn fingerprint(bytes: &[u8]) -> u64 {
    extend(INITIAL, bytes)
}

pub(crate) fn existing(path: &Path) -> io::Result<Option<u64>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(io::Error::other("Expected an ordinary file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut file = BufReader::new(File::open(path)?);
    let mut hash = INITIAL;
    loop {
        let bytes = file.fill_buf()?;
        if bytes.is_empty() { return Ok(Some(hash)); }
        hash = extend(hash, bytes);
        let len = bytes.len();
        file.consume(len);
    }
}

/// Keep the file actually displaced by publication. A final read alone
/// cannot protect a revision another editor installs during the rename.
pub(super) fn publish_checked(tmp: &Path, path: &Path, before: u64, stage: &Path, receipt: Option<&Path>) -> io::Result<io::Result<()>> {
    if existing(path)? != Some(before) {
        return Err(io::Error::other("The file changed during the save. Try again."));
    }
    publish_revision(tmp, path, before, stage, receipt)
}

fn publish_revision(tmp: &Path, path: &Path, before: u64, stage: &Path, receipt: Option<&Path>) -> io::Result<io::Result<()>> {
    let displaced = exchange(tmp, path, stage, receipt)?;
    let confirmed = sync_dir(parent_dir(path));
    if matches!(existing(&displaced), Ok(Some(hash)) if hash == before) {
        let _ = fs::remove_file(&displaced);
    } else {
        warn(format!("Another edit arrived while saving {}. The displaced file is at {}.", path.display(), displaced.display()));
    }
    Ok(confirmed)
}

#[cfg(test)]
thread_local! {
    static STOP_BETWEEN_NAMES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn exchange(tmp: &Path, path: &Path, stage: &Path, receipt: Option<&Path>) -> io::Result<PathBuf> {
    let previous = stage.with_extension("previous");
    // Only claim a vacant backup name. A different revision found there
    // later may be the one another editor installed just before the move.
    let claim_backup = || -> io::Result<()> {
        if !matches!(fs::symlink_metadata(&previous), Err(e) if e.kind() == io::ErrorKind::NotFound) {
            return Err(io::Error::other("A previous backup needs attention"));
        }
        if let Some(receipt) = receipt.filter(|p| parent_dir(p).file_name().is_some_and(|n| n == NOTES_DIR)) {
            let mut save = read_receipt(receipt)?;
            if !save.displacing {
                save.displacing = true;
                atomic_write(receipt, &serde_json::to_vec_pretty(&save)?)?;
            }
        }
        Ok(())
    };
    #[cfg(test)]
    if STOP_BETWEEN_NAMES.replace(false) {
        claim_backup()?;
        rename_exclusive(path, &previous)?;
        return Err(io::Error::other("interrupted fallback"));
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let from = CString::new(tmp.as_os_str().as_bytes())?;
        let to = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: both NUL-terminated strings outlive the system call.
        #[cfg(target_os = "linux")]
        let rc = unsafe { libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::RENAME_EXCHANGE) };
        // SAFETY: same lifetime as above.
        #[cfg(target_os = "macos")]
        let rc = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) };
        if rc == 0 { return Ok(tmp.to_owned()); }
        let e = io::Error::last_os_error();
        if !matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOTSUP | libc::ENOSYS)) { return Err(e); }
    }
    claim_backup()?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{ERROR_FILENAME_EXCED_RANGE, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED};
        use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;
        let wide = |p: &Path| p.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<u16>>();
        let (from, to, backup) = (wide(tmp), wide(path), wide(&previous));
        // SAFETY: the three terminated buffers live through the call.
        if unsafe { ReplaceFileW(to.as_ptr(), from.as_ptr(), backup.as_ptr(), 0, std::ptr::null(), std::ptr::null()) } != 0 {
            return Ok(previous);
        }
        let error = io::Error::last_os_error();
        if !matches!(error.raw_os_error(), Some(n) if n == ERROR_FILENAME_EXCED_RANGE as i32
            || n == ERROR_INVALID_FUNCTION as i32 || n == ERROR_NOT_SUPPORTED as i32) {
            return Err(error);
        }
    }
    // A volume without atomic exchange: keep both complete files under
    // exclusive names. Never replace an intervening edit, even on rollback.
    rename_exclusive(path, &previous)?;
    if let Err(e) = rename_recording(tmp, path, receipt) {
        if rename_exclusive(&previous, path).is_err() {
            return Err(io::Error::other(format!("Save failed ({e}). The previous file is at {}", previous.display())));
        }
        return Err(e);
    }
    Ok(previous)
}

pub(crate) fn store(path: &Path, bytes: &[u8], before: Option<u64>) -> io::Result<bool> {
    let dir = parent_dir(path);
    let name = path.file_name().and_then(|s| s.to_str()).ok_or(io::ErrorKind::InvalidInput)?;
    stage(dir, name, path, bytes, before)?.publish()
}

pub(crate) fn note(root: &Path, path: &Path, bytes: &[u8], old: Option<&[u8]>) -> io::Result<()> {
    stage_note(root, path, bytes, old)?.commit()
}

pub(crate) fn stage_note<'a>(root: &Path, path: &'a Path, bytes: &[u8], old: Option<&[u8]>) -> io::Result<Pending<'a>> {
    let rel = path.strip_prefix(root).ok().and_then(Path::to_str).ok_or(io::ErrorKind::InvalidInput)?;
    let rel = rel.replace(std::path::MAIN_SEPARATOR, "/");
    stage(root, &rel, path, bytes, old.map(fingerprint))
}

/// An ordinary error abandons our own staging files. An abrupt exit or
/// a failed rollback leaves them for the next window.
pub(crate) struct Pending<'a> {
    path: &'a Path,
    tmp: PathBuf,
    receipt: Option<PathBuf>,
    before: Option<u64>,
    remove_tmp: bool,
}

impl Pending<'_> {
    pub(crate) fn commit(self) -> io::Result<()> {
        self.publish().map(|_| ())
    }

    // A failed replacement can strand the original under its backup
    // name. An occupied backup alone is harmless if the original is intact.
    fn rollback_incomplete(&self) -> bool {
        self.before.is_some()
            && !matches!(fs::symlink_metadata(self.tmp.with_extension("previous")), Err(e) if e.kind() == io::ErrorKind::NotFound)
            && !matches!(existing(self.path), Ok(current) if current == self.before)
    }

    fn publish(mut self) -> io::Result<bool> {
        let commit = self.before.map_or(Commit::Create(self.receipt.as_deref()), |before| Commit::Checked(before, &self.tmp, self.receipt.as_deref()));
        let confirmation = match publish_file(&self.tmp, self.path, commit) {
            Ok(confirmation) => confirmation,
            Err(e) if self.rollback_incomplete() => {
                self.remove_tmp = false;
                // Linked notebooks have no receipt and need manual recovery.
                if self.receipt.take().is_none() {
                    return Err(io::Error::other(format!("Save failed ({e}). The pending edit is at {}.", self.tmp.display())));
                }
                return Err(io::Error::other(format!("Could not finish replacing {} ({e}). Reopen the workspace to recover the save.", self.path.display())));
            }
            Err(e) => return Err(e),
        };
        self.remove_tmp = false;
        let durable = confirmed(self.path, confirmation);
        if !durable {
            // Keep the mapping on disk for a retry here or on next launch.
            self.receipt = None;
        }
        Ok(durable)
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if self.remove_tmp { let _ = fs::remove_file(&self.tmp); }
        if let Some(receipt) = &self.receipt { let _ = fs::remove_file(receipt); }
    }
}

fn stage<'a>(dir: &Path, rel: &str, path: &'a Path, bytes: &[u8], before: Option<u64>) -> io::Result<Pending<'a>> {
    let parent = parent_dir(path);
    ensure_dir(dir)?;
    // Older workspaces may link the entire Notes database. Allow the
    // explicit edit but never replay instructions from the linked tree.
    let meta = fs::symlink_metadata(dir)?;
    let linked = meta.is_symlink() && dir.file_name().is_some_and(|n| n == NOTES_DIR);
    if !meta.is_dir() && !linked {
        return Err(io::Error::other("Expected an ordinary workspace folder"));
    }
    if parent != dir { ensure_dir(parent)?; }
    let slot = receipt_for(dir, path);
    let receipt = dir.join(slot);
    if !linked { retry_confirmation(dir, path)?; }
    let (tmp, mut file) = new_temp(parent, "pending")?;
    let mut pending = Pending { path, tmp, receipt: None, before, remove_tmp: true };
    if !linked {
        let save = Save {
            target: rel.into(),
            staged: pending.tmp.file_name().unwrap().to_string_lossy().into_owned(),
            before,
            after: fingerprint(bytes),
            reserving: false,
            displacing: false,
        };
        // Record the intended bytes first. An interrupted write may leave
        // a prefix, never a trusted replacement.
        let confirmed = stage_and_publish(&receipt, Commit::Create(None), |out| {
            serde_json::to_writer_pretty(out, &save).map_err(io::Error::other)
        }).map_err(|e| io::Error::other(format!("Could not record the pending save. Check {slot}: {e}")))?;
        pending.receipt = Some(receipt);
        confirmed?;
        if parent != dir { sync_dir(parent)?; }
    }
    file.write_all(bytes)?;
    if before.is_some() {
        file.set_permissions(fs::symlink_metadata(path)?.permissions())?;
    }
    file.sync_all()?;
    Ok(pending)
}

/// An assistant must not see stale permissions or run housekeeping in
/// place of the window after an interrupted session.
pub(crate) fn blocked(root: &Path, folder: &str) -> bool {
    !matches!(fs::symlink_metadata(root.join(folder).join(RECEIPT)), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

pub(crate) fn pending(root: &Path, tool: &str) -> bool {
    for folder in FOLDERS {
        if matches!((tool, folder), ("tasks", CALENDAR_DIR) | ("calendar", TASKS_DIR | NOTES_DIR)
            | ("notes", CALENDAR_DIR) | ("agenda", NOTES_DIR)) { continue; }
        let dir = root.join(folder);
        if folder == NOTES_DIR && dir.is_symlink() { continue; }
        if blocked(root, folder) { return true; }
    }
    false
}

pub(crate) struct Notice {
    pub saved: bool,
    pub text: String,
}

/// Called with the folder lock, before reading even the title bar setting.
/// Never replay a stale receipt over a changed file, or follow a path out
/// of a copied workspace. A disputed copy stays beside its destination.
pub(crate) fn recover(root: &Path) -> Vec<Notice> {
    let mut messages = Vec::new();
    let slots = FOLDERS.into_iter().map(|folder| (folder, RECEIPT)).chain([(SETTINGS_DIR, PREFERENCES)]);
    for (folder, slot) in slots {
        let dir = root.join(folder);
        if folder == NOTES_DIR && dir.is_symlink() { continue; }
        let receipt = dir.join(slot);
        match recover_one(&dir, folder, &receipt, true) {
            Ok(Some(message)) => messages.push(message),
            Ok(None) => {}
            Err(e) => {
                let text = format!("Could not finish a save in {folder} ({e}). Check {slot} and the pending file before saving there.");
                messages.push(Notice { saved: false, text });
            }
        }
    }
    messages
}

/// A failed flush leaves a receipt but no active stage. Confirm its
/// destination before reusing the slot. Only startup may replay bytes.
pub(super) fn retry_confirmation(dir: &Path, path: &Path) -> io::Result<()> {
    let receipt = dir.join(receipt_for(dir, path));
    let folder = dir.file_name().and_then(|s| s.to_str()).unwrap_or_default();
    if let Some(notice) = recover_one(dir, folder, &receipt, false)? {
        warn(notice.text);
    }
    Ok(())
}

/// Retain a disputed file under an unused name. Even the new name may
/// have been left by an earlier crash, or a process ID may be reused.
fn set_aside(path: &Path, dir: &Path, stem: &str, suffix: &str) -> io::Result<String> {
    let mut name = format!("{stem}{suffix}");
    for i in 1u64.. {
        match rename_no_replace(path, &dir.join(&name)) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => name = format!("{stem}-{i}{suffix}"),
            result => { result?; break; }
        }
    }
    sync_dir(dir)?;
    Ok(name)
}

fn recover_one(dir: &Path, folder: &str, receipt: &Path, replay: bool) -> io::Result<Option<Notice>> {
    match fs::symlink_metadata(receipt) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(m) if !m.is_file() || !fs::symlink_metadata(dir)?.is_dir() => return Err(io::ErrorKind::InvalidData.into()),
        Ok(m) if m.len() == 0 => {
            // A reservation made by the exclusive-rename fallback. No
            // staged bytes have been written at this point.
            fs::remove_file(receipt)?;
            sync_dir(dir)?;
            return Ok(None);
        }
        _ => {}
    }
    let save = read_receipt(receipt)?;
    let name = save.target.as_str();
    let path = match (folder, name) {
        (TASKS_DIR, TASKS_FILE | PLAN_FILE) | (CALENDAR_DIR, CALENDAR_FILE)
        | (SETTINGS_DIR, SETTINGS_FILE | NOTE_ORDER_FILE | RECENT_FILES_FILE) => dir.join(name),
        (NOTES_DIR, _) if Format::of(name).is_some() && (!cfg!(windows) || !name.contains(['\\', ':']))
            && name.split('/').all(|p| !p.is_empty() && !p.starts_with('.')) => NoteStore::new(dir.to_owned()).abs(name)?,
        _ => return Err(io::ErrorKind::InvalidData.into()),
    };
    if receipt != dir.join(receipt_for(dir, &path)) { return Err(io::ErrorKind::InvalidData.into()); }
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !save.staged.strip_prefix(".magnetite-").and_then(|s| s.strip_suffix(".pending"))
        .and_then(|s| s.split_once('-')).is_some_and(|(a, b)| digits(a) && digits(b)) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let tmp = path.with_file_name(&save.staged);
    let mut message = None;
    if let Some(staged) = existing(&tmp)? {
        let mut current = existing(&path)?;
        let published = current == Some(save.after);
        if published {
            // The stage may be the actual revision displaced by an
            // exchange. Confirm the destination before retiring anything.
            sync_dir(parent_dir(&path))?;
        } else if !replay {
            return Err(io::Error::other("An interrupted save needs recovery. Reopen the workspace."));
        }
        let previous = tmp.with_extension("previous");
        // On volumes without either exclusive rename or hard links, a
        // crash can leave the empty reservation at the destination. Require
        // a complete edit plus evidence of the fallback, and retain even
        // the possible external empty file under a separate name.
        let mut reservation = None;
        if !published && current == Some(INITIAL) && staged == save.after && save.before != current
            && match save.before {
                Some(old) => existing(&previous)?.is_some_and(|hash| hash == old
                    || (folder == NOTES_DIR && save.displacing && save.reserving && hash != INITIAL)),
                None => save.reserving,
            } {
            let name = set_aside(&path, parent_dir(&path), &save.staged, ".reservation")?;
            reservation = Some(name);
            current = None;
        }
        let backup = if current.is_none() && save.before.is_some() { existing(&previous)? } else { None };
        let between_names = backup.is_some() && backup == save.before;
        if published && (staged == save.after || Some(staged) == save.before) {
            fs::remove_file(&tmp)?;
        } else if !published && staged == save.after && (current == save.before || between_names) {
            // With no exclusive rename, a crash after linking the
            // original but before unlinking it leaves both names. A copy
            // may have split that hard link into two ordinary files.
            if current.is_some() && existing(&previous)?.is_some_and(|old| Some(old) == current || old == INITIAL) {
                set_aside(&previous, parent_dir(&path), &save.staged, ".interrupted")?;
            }
            // Copy verified bytes into a fresh file. A copied workspace
            // may contain hard links or permissions from another machine.
            let bytes = fs::read(&tmp)?;
            if fingerprint(&bytes) != staged || existing(&path)? != current {
                return Err(io::Error::other("The files changed during recovery"));
            }
            let commit = current.map_or(Commit::Create(Some(receipt)), |before| Commit::Checked(before, &tmp, Some(receipt)));
            atomic_replace(&path, commit, |out| out.write_all(&bytes))?;
            fs::remove_file(&tmp)?;
            let mut text = format!("Finished saving {folder}/{name} after an interruption.");
            if let Some(kept) = reservation {
                text.push_str(&format!(" Kept the intervening file beside it as {kept}."));
            }
            message = Some(Notice { saved: true, text });
        } else {
            // The original was exchanged for an external revision just
            // before the fallback moved it. Return that revision to its
            // vacant name, and keep our own edit as a conflict. Never
            // promote an unclaimed backup or replace a successor.
            let mut action = format!("Kept {folder}/{name} unchanged.");
            if folder == NOTES_DIR && save.displacing && staged == save.after && backup.is_some() {
                let bytes = fs::read(&previous)?;
                if Some(fingerprint(&bytes)) != backup {
                    return Err(io::Error::other("The displaced note changed during recovery"));
                }
                atomic_replace(&path, Commit::Create(Some(receipt)), |out| out.write_all(&bytes))?;
                action = format!("Restored the other editor's version of {folder}/{name}.");
                if let Some(kept) = reservation {
                    action.push_str(&format!(" Kept the intervening file beside it as {kept}."));
                }
            }
            let mapping = set_aside(receipt, dir, &save.staged, ".json")?;
            return Ok(Some(Notice {
                saved: false,
                text: format!("{action} Check the interrupted copy beside it in {} and the record in {folder}/{mapping}.", save.staged),
            }));
        }
    } else {
        // Publication consumed the stage. A subsequent rename or edit
        // still wins. Never rewrite the destination during confirmation.
        let current = existing(&path)?;
        if current != Some(save.after) {
            message = Some(Notice { saved: false, text: format!("The interrupted save of {folder}/{name} no longer matches the file. Check it before editing.") });
        }
        if current.is_some() { sync_dir(parent_dir(&path))?; }
    }
    fs::remove_file(receipt)?;
    sync_dir(dir)?;
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;

    fn workspace(tag: &str) -> Storage {
        let root = std::env::temp_dir().join(format!("magnetite-recovery-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        crate::folder::init(&root).unwrap();
        Storage::new(root)
    }

    #[test]
    fn a_revision_arriving_during_publication_is_kept() {
        let st = workspace("displaced");
        let path = st.notes_root().join("One.md");
        fs::write(&path, "first").unwrap();
        let save = stage_note(&st.notes_root(), &path, b"mine", Some(b"first")).unwrap();
        let before = existing(&path).unwrap().unwrap();
        // Install another version after the check and before the exchange.
        atomic_write(&path, b"late edit").unwrap();
        publish_revision(&save.tmp, &path, before, &save.tmp, save.receipt.as_deref()).unwrap().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"mine");
        let displaced = if save.tmp.exists() { save.tmp.clone() } else { save.tmp.with_extension("previous") };
        assert_eq!(fs::read(&displaced).unwrap(), b"late edit");
        assert!(take_warnings().iter().any(|w| w.contains(&displaced.display().to_string())));
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn an_interrupted_fallback_restores_only_the_revision_it_displaced() {
        let st = workspace("displaced-interruption");
        let notes = st.notes_root();
        let path = notes.join("Draft.md");
        for successor in [None, Some("successor"), Some("")] {
            fs::write(&path, "first").unwrap();
            let save = stage_note(&notes, &path, b"mine", Some(b"first")).unwrap();
            fs::write(&path, "external").unwrap();
            STOP_BETWEEN_NAMES.set(true);
            assert!(publish_revision(&save.tmp, &path, fingerprint(b"first"), &save.tmp, save.receipt.as_deref()).is_err());
            if let Some(text) = successor { fs::write(&path, text).unwrap(); }
            let notices = recover(&st.root);
            assert_eq!(notices.len(), 1);
            assert!(!notices[0].saved);
            assert_eq!(fs::read_to_string(&path).unwrap(), successor.unwrap_or("external"));
            assert_eq!(fs::read(&save.tmp).unwrap(), b"mine");
            assert!(recover(&st.root).is_empty());
        }
        let save = stage_note(&notes, &path, b"mine", Some(b"")).unwrap();
        fs::write(save.tmp.with_extension("previous"), "unrelated").unwrap();
        fs::remove_file(&path).unwrap();
        assert!(recover(&st.root).iter().any(|notice| !notice.saved));
        assert!(!path.exists());
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn a_first_save_only_recovers_over_a_recorded_reservation() {
        let st = workspace("first-reservation");
        let notes = st.notes_root();
        let path = notes.join("First.md");
        for reserved in [false, true] {
            let save = stage_note(&notes, &path, b"draft", None).unwrap();
            if reserved { mark_reservation(&notes.join(RECEIPT)).unwrap(); }
            fs::write(&path, b"").unwrap();
            let notices = recover(&st.root);
            assert_eq!(notices.len(), 1);
            assert_eq!(notices[0].saved, reserved);
            if reserved {
                assert_eq!(fs::read(&path).unwrap(), b"draft");
                assert!(save.tmp.with_extension("pending.reservation").exists());
            } else {
                assert_eq!(fs::read(&path).unwrap(), b"");
                assert_eq!(fs::read(&save.tmp).unwrap(), b"draft");
            }
            fs::remove_file(&path).unwrap();
        }
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn empty_reservation_needs_a_verified_backup_and_a_complete_edit() {
        let st = workspace("reservation");
        let notes = st.notes_root();
        let path = notes.join("Draft.md");
        fs::write(&path, "first").unwrap();
        let save = stage_note(&notes, &path, b"second", Some(b"first")).unwrap();
        let previous = save.tmp.with_extension("previous");
        fs::rename(&path, &previous).unwrap();
        fs::write(&path, "").unwrap();
        assert!(recover(&st.root).iter().any(|n| n.saved && n.text.contains("reservation")));
        assert_eq!(fs::read(&path).unwrap(), b"second");
        assert_eq!(fs::read(previous).unwrap(), b"first");
        assert!(save.tmp.with_extension("pending.reservation").exists());
        drop(save);
        let _save = stage_note(&notes, &path, b"third", Some(b"second")).unwrap();
        fs::write(&path, "").unwrap();
        assert!(recover(&st.root).iter().any(|n| !n.saved));
        assert_eq!(fs::read(&path).unwrap(), b"");
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn broken_preference_receipt_is_independent_of_access_settings() {
        let st = workspace("preferences");
        let dir = st.root.join(SETTINGS_DIR);
        fs::write(dir.join(PREFERENCES), "{").unwrap();
        assert!(!pending(&st.root, "calendar"));
        st.save_settings(&Settings { mcp: crate::mcp::access::recommended(), ..Default::default() }).unwrap();
        assert!(st.load_settings().0.mcp.enabled);
        assert!(recover(&st.root).iter().any(|n| !n.saved));
        let invalid = Save { reserving: false, displacing: false, target: SETTINGS_FILE.into(), staged: ".magnetite-1-1.pending".into(), before: None, after: INITIAL };
        fs::write(dir.join(PREFERENCES), serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(recover(&st.root).iter().any(|n| !n.saved));
        assert!(st.load_settings().0.mcp.enabled);
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn replay_can_reuse_the_backup_name_after_an_interrupted_hard_link() {
        let st = workspace("linked-backup");
        let notes = st.notes_root();
        let path = notes.join("Draft.md");
        fs::write(&path, "first").unwrap();
        let save = stage_note(&notes, &path, b"second", Some(b"first")).unwrap();
        let previous = save.tmp.with_extension("previous");
        fs::hard_link(&path, &previous).unwrap();
        STOP_BETWEEN_NAMES.set(true);
        assert!(recover(&st.root).iter().any(|n| !n.saved));
        assert!(!path.exists());
        assert_eq!(fs::read(&previous).unwrap(), b"first");
        assert!(recover(&st.root).iter().any(|n| n.saved));
        assert_eq!(fs::read(&path).unwrap(), b"second");
        assert!(recover(&st.root).is_empty());
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn confirmation_alone_keeps_the_displaced_edit_and_mapping() {
        let st = workspace("late-confirmation");
        let notes = st.notes_root();
        let path = notes.join("One.md");
        fs::write(&path, "old").unwrap();
        let save = stage_note(&notes, &path, b"mine", Some(b"old")).unwrap();
        assert!(retry_confirmation(&notes, &path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        fs::write(&save.tmp, "late edit").unwrap();
        fs::write(&path, "mine").unwrap();
        retry_confirmation(&notes, &path).unwrap();
        assert!(!blocked(&st.root, NOTES_DIR));
        assert_eq!(fs::read(&save.tmp).unwrap(), b"late edit");
        assert!(save.tmp.with_extension("pending.json").exists());
        assert_eq!(fs::read(&path).unwrap(), b"mine");
        assert_eq!(take_warnings().len(), 1);
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn an_occupied_backup_does_not_schedule_a_failed_save_for_replay() {
        let st = workspace("occupied-backup");
        let notes = st.notes_root();
        let path = notes.join("Draft.md");
        fs::write(&path, "first").unwrap();
        let save = stage_note(&notes, &path, b"second", Some(b"first")).unwrap();
        let previous = save.tmp.with_extension("previous");
        fs::write(&previous, "unrelated").unwrap();
        STOP_BETWEEN_NAMES.set(true);
        assert!(save.commit().is_err());
        assert!(!blocked(&st.root, NOTES_DIR));
        assert!(recover(&st.root).is_empty());
        assert_eq!(fs::read(previous).unwrap(), b"unrelated");
        assert_eq!(fs::read(&path).unwrap(), b"first");
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn a_failed_rollback_during_a_live_save_is_recoverable() {
        let st = workspace("rollback");
        let notes = st.notes_root();
        let path = notes.join("Draft.md");
        fs::write(&path, "first").unwrap();
        let save = stage_note(&notes, &path, b"second", Some(b"first")).unwrap();
        let previous = save.tmp.with_extension("previous");
        STOP_BETWEEN_NAMES.set(true);
        assert!(save.commit().is_err());
        assert!(!path.exists());
        assert!(blocked(&st.root, NOTES_DIR));
        assert!(retry_confirmation(&notes, &path).is_err());
        assert_eq!(fs::read(&previous).unwrap(), b"first");
        assert!(recover(&st.root).iter().any(|n| n.saved));
        assert_eq!(fs::read(&path).unwrap(), b"second");
        assert!(recover(&st.root).is_empty());
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn interrupted_fallback_and_invalid_receipt_are_isolated() {
        let st = workspace("isolated");
        let notes = st.notes_root();
        let path = notes.join("Draft.md");
        fs::write(&path, "first").unwrap();
        let save = stage_note(&notes, &path, b"second", Some(b"first")).unwrap();
        STOP_BETWEEN_NAMES.set(true);
        assert!(recover(&st.root).iter().any(|n| !n.saved));
        assert!(!path.exists());
        assert_eq!(fs::read(save.tmp.with_extension("previous")).unwrap(), b"first");
        fs::write(st.root.join(TASKS_DIR).join(RECEIPT), b"{").unwrap();
        fs::write(st.root.join(CALENDAR_DIR).join(RECEIPT), b"").unwrap();
        let notices = recover(&st.root);
        assert_eq!(notices.len(), 2);
        assert!(notices.iter().any(|n| !n.saved));
        assert!(!pending(&st.root, "calendar"));
        assert!(pending(&st.root, "tasks"));
        assert_eq!(fs::read(&path).unwrap(), b"second");
        st.save_settings(&Settings { mcp: crate::mcp::access::everything(), ..Default::default() }).unwrap();
        fs::write(st.root.join(SETTINGS_DIR).join(RECEIPT), b"{").unwrap();
        assert_eq!(recover(&st.root).len(), 2);
        let (settings, warning) = st.load_settings();
        assert!(warning.is_some() && !settings.mcp.enabled);
        assert_eq!(settings.auto_archive_days, 0);
        fs::remove_dir_all(st.root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn legacy_linked_notes_allow_edits_but_never_replay() {
        let st = workspace("linked");
        let notes = st.notes_root();
        let linked = st.root.join("Earlier");
        fs::rename(&notes, &linked).unwrap();
        std::os::unix::fs::symlink(&linked, &notes).unwrap();
        let path = notes.join("One.md");
        fs::write(linked.join(RECEIPT), b"do not follow").unwrap();
        note(&notes, &path, b"one", None).unwrap();
        note(&notes, &path, b"two", Some(b"one")).unwrap();
        assert!(recover(&st.root).is_empty());
        assert_eq!(fs::read(linked.join(RECEIPT)).unwrap(), b"do not follow");
        assert_eq!(fs::read(linked.join("One.md")).unwrap(), b"two");
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn interrupted_saves_resume_in_a_copy_before_loading_the_stores() {
        use crate::folder::transfer::{self, Mode, Progress, Source};
        let st = workspace("copy");
        let path = st.settings_path();
        st.save_settings(&Settings::default()).unwrap();
        let bytes = serde_json::to_vec(&Settings { zoom: 1.25, ..Default::default() }).unwrap();
        let _settings = stage(parent_dir(&path), SETTINGS_FILE, &path, &bytes, existing(&path).unwrap()).unwrap();
        let mut tasks = TaskStore::with_defaults();
        let id = tasks.add_task(tasks.inbox_id(), "Outline");
        let file = st.tasks_path();
        let _tasks = stage(parent_dir(&file), TASKS_FILE, &file, &serde_json::to_vec(&tasks).unwrap(), None).unwrap();
        let notes = st.notes_root();
        let note = notes.join("Study/Draft.TXT");
        ensure_dir(parent_dir(&note)).unwrap();
        let old = b"first\r\n";
        fs::write(&note, old).unwrap();
        let edited = b"first\r\nsecond\r\n";
        let _note = stage_note(&notes, &note, edited, Some(old)).unwrap();
        assert!(pending(&st.root, "notes"));
        let to = st.root.with_extension("copy");
        let _ = fs::remove_dir_all(&to);
        let plan = transfer::Plan { source: Source::Folder(st.root.clone()), to: to.clone(), mode: Mode::Copy, moving: None };
        transfer::copy(&plan, &Progress::default()).unwrap();
        let lock = lock_data_dir(&to).unwrap();
        assert_eq!(recover(&to).len(), 3);
        assert!(recover(&to).is_empty());
        assert!(!pending(&to, "notes"));
        let app = AppState::new(Storage::new(to.clone()));
        assert_eq!(app.settings.zoom, 1.25);
        assert_eq!(app.store.task(id).unwrap().title, "Outline");
        assert_eq!(app.notes.open("Study/Draft.TXT").unwrap().text.as_bytes(), edited);
        assert_eq!(fs::read(note.as_path()).unwrap(), old);
        drop(lock);
        fs::remove_dir_all(to).unwrap();
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn partial_or_stale_stages_never_displace_a_good_file() {
        let st = workspace("conflict");
        let notes = st.notes_root();
        let path = notes.join("One.md");
        for (disk, bytes) in [("old", "par"), ("a newer edit", "complete")] {
            fs::write(&path, "old").unwrap();
            let pending = stage_note(&notes, &path, b"complete", Some(b"old")).unwrap();
            let mapping = notes.join(format!("{}.json", pending.tmp.file_name().unwrap().to_string_lossy()));
            fs::write(&mapping, "earlier conflict").unwrap();
            fs::write(&pending.tmp, bytes).unwrap();
            fs::write(&path, disk).unwrap();
            assert_eq!(recover(&st.root).len(), 1);
            assert_eq!(fs::read_to_string(&mapping).unwrap(), "earlier conflict");
            assert_eq!(fs::read_to_string(&path).unwrap(), disk);
            assert_eq!(fs::read_to_string(&pending.tmp).unwrap(), bytes);
            assert!(recover(&st.root).is_empty());
        }
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn recovery_after_publication_and_before_conflict_replacement_is_idempotent() {
        let st = workspace("publish");
        let notes = st.notes_root();
        let path = notes.join("One.md");
        fs::write(&path, "external edit").unwrap();
        let save = stage_note(&notes, &path, b"mine", None).unwrap();
        let backup = notes.join("One (external edit).md");
        rename_no_replace(&path, &backup).unwrap();
        recover(&st.root);
        assert_eq!(fs::read_to_string(&backup).unwrap(), "external edit");
        assert_eq!(fs::read_to_string(&path).unwrap(), "mine");
        drop(save);
        let save = stage_note(&notes, &path, b"new", Some(b"mine")).unwrap();
        fs::rename(&save.tmp, &path).unwrap();
        assert!(recover(&st.root).is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn recovery_refuses_untrusted_names_and_links() {
        let st = workspace("paths");
        let dir = st.notes_root();
        let outside = st.root.join("Outside.md");
        fs::write(&outside, b"original").unwrap();
        let staged = ".magnetite-1-1.pending";
        fs::write(st.root.join(staged), b"replacement").unwrap();
        let try_save = |target: &str, staged: &str| {
            let save = Save { reserving: false, displacing: false, target: target.into(), staged: staged.into(), before: Some(fingerprint(b"original")), after: fingerprint(b"replacement") };
            fs::write(dir.join(RECEIPT), serde_json::to_vec(&save).unwrap()).unwrap();
            assert!(recover(&st.root).iter().any(|notice| !notice.saved));
            assert_eq!(fs::read(&outside).unwrap(), b"original");
        };
        try_save("../Outside.md", staged);
        try_save("A.md", "../.magnetite-1-1.pending");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&st.root, dir.join("Link")).unwrap();
            try_save("Link/Outside.md", staged);
            std::os::unix::fs::symlink(&outside, dir.join(staged)).unwrap();
            try_save("A.md", staged);
        }
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn failed_task_load_preserves_history_and_plan_across_restarts() {
        let st = workspace("history");
        let mut app = AppState::new(st.clone());
        let id = app.store.add_task(app.store.inbox_id(), "First");
        app.plan.plan(app.store.task(id).unwrap(), app.today, None);
        assert!(app.save_all());
        let mut app = AppState::new(st.clone());
        fs::write(st.task_history_path(), b"{\"partial\":").unwrap();
        app.store.task_mut(id).unwrap().title = "Second".into();
        assert!(app.save_all());
        assert_eq!(app.task_history.versions(app.store.task(id).unwrap()).unwrap()[0].task.title, "First");
        let history = fs::read(st.task_history_path()).unwrap();
        let plan = fs::read(st.plan_path()).unwrap();
        fs::write(st.tasks_path(), b"{").unwrap();
        for _ in 0..2 {
            let mut app = AppState::new(st.clone());
            assert!(app.save_all());
            assert_eq!(fs::read(st.task_history_path()).unwrap(), history);
            assert_eq!(fs::read(st.plan_path()).unwrap(), plan);
            assert!(!st.tasks_path().exists());
        }
        fs::remove_dir_all(st.root).unwrap();
    }
}
