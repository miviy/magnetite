//! Backups made before an update: everything in the Magnetite folder and
//! the version of Magnetite that was running, so both can be gone back to.
//!
//! A backup is a folder of its own in the backups folder, which is never
//! inside the Magnetite folder:
//!
//! ```text
//! Magnetite 0.12.0 2026-12-22 20.04.05/
//!   App/                 the program (on macOS, Magnetite.app)
//!   Data/                a copy of the Magnetite folder, which opens as one
//!   backup.json          what this is (`Note`)
//!   How to restore.txt   the same by hand, should Magnetite not start
//! ```
//!
//! It is made in a hidden folder and appears in one rename, whole or not at
//! all (`transfer::make_whole`); every file is read back and compared.
//! Nothing here changes or deletes a finished backup.
//!
//! Going back never deletes anything either: the kept program is swapped in
//! like an update (`install`), and data comes back as a new folder beside
//! the one in use (`restore_request`), which stays as it is.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use chrono::NaiveDateTime;
use eframe::egui;
use serde::{Deserialize, Serialize};

use super::{Release, Version};
use crate::folder::transfer::{self, Failure, Mode, Progress, Source};
use crate::folder::{self, Action, Request, Target};
use crate::storage;

/// The backups folder's name, unless another folder is chosen.
const FOLDER: &str = "Magnetite Backups";
const APP: &str = "App";
const DATA: &str = "Data";
const NOTE: &str = "backup.json";
const HELP: &str = "How to restore.txt";
/// Largest `backup.json` read.
const MAX_NOTE: u64 = 16 * 1024;

/// `backup.json`.
#[derive(Serialize, Deserialize)]
struct Note {
    /// 1. A backup laid out another way gets another number.
    format: u32,
    version: String,
    made: NaiveDateTime,
    /// The system the program is for (`std::env::consts::OS`).
    os: String,
    /// The program's name in `App`.
    app: String,
    /// Links out of the folder and special files, which weren't copied.
    #[serde(default)]
    left_out: usize,
}

/// A finished backup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub folder: PathBuf,
    pub version: Version,
    pub made: NaiveDateTime,
    pub left_out: usize,
    /// The kept program, if it runs on this system.
    pub app: Option<PathBuf>,
}

impl Saved {
    fn data(&self) -> PathBuf {
        self.folder.join(DATA)
    }

    /// The backup in `folder`, if there is one this version can read.
    fn read(folder: PathBuf) -> Option<Self> {
        use std::io::Read;
        let is_dir = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
        if !is_dir(&folder) || !is_dir(&folder.join(DATA)) {
            return None;
        }
        let path = folder.join(NOTE);
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            return None;
        }
        let mut text = Vec::new();
        fs::File::open(&path).ok()?.take(MAX_NOTE).read_to_end(&mut text).ok()?;
        let note: Note = serde_json::from_slice(&text).ok().filter(|n: &Note| n.format == 1)?;
        // A plain name: the program is in `App`, wherever the file says.
        let plain = Path::new(&note.app).file_name().is_some_and(|n| n == note.app.as_str());
        let app = folder.join(APP).join(&note.app);
        let there = plain && note.os == std::env::consts::OS && is_dir(&folder.join(APP)) && fs::symlink_metadata(&app).is_ok_and(|m| !m.is_symlink());
        Some(Self { version: Version::parse(&note.version)?, made: note.made, left_out: note.left_out, app: there.then_some(app), folder })
    }
}

/// What to back up, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The Magnetite folder.
    pub data: PathBuf,
    /// `Settings::backup_folder`.
    pub chosen: String,
}

/// The backups folder for the Magnetite folder `data`: the one `chosen`, or
/// "Magnetite Backups" beside it.
pub fn location(chosen: &str, data: &Path) -> PathBuf {
    if chosen.is_empty() {
        data.parent().unwrap_or(data).join(FOLDER)
    } else {
        PathBuf::from(chosen)
    }
}

/// Whether `version` can open the Magnetite folder `data`: 0.17 and earlier
/// know only the names its own folders always had, and no marker of a
/// renaming that isn't done.
pub fn opens(version: Version, data: &Path) -> bool {
    Version::parse("0.18.0").is_some_and(|first| version >= first)
        || (storage::Layout::of(data) == storage::Layout::Old && !storage::layout::unsettled(data))
}

/// Why backups of `data` can't go in `dir`, if they can't.
pub fn refused(dir: &Path, data: &Path) -> Option<String> {
    if !dir.is_absolute() {
        return Some("The backups folder isn't a full path. Choose it again in Settings > Updates.".into());
    }
    if folder::real_path(dir).starts_with(folder::real_path(data)) {
        return Some("The backups folder can't be inside the Magnetite folder. Choose another one in Settings > Updates.".into());
    }
    if folder::is_temporary(dir) {
        return Some("The backups folder is in a temporary folder, which your computer empties. Choose another one in Settings > Updates.".into());
    }
    folder::in_app_bundle(dir).then(|| "Backups can't go inside an app. Choose another folder in Settings > Updates.".into())
}

/// Back up the Magnetite folder and `app` (this version, as installed).
/// Everything must be saved first.
pub(super) fn make(plan: &Plan, app: &Path, progress: &Progress) -> Result<PathBuf, Failure> {
    make_at(plan, app, progress, chrono::Local::now().naive_local())
}

/// [`make`] for something other than an update.
pub(crate) fn make_now(plan: &Plan, progress: &Progress) -> Result<PathBuf, Failure> {
    let app = match super::install::Target::current() {
        Ok(target) => target.path,
        // One that can't update itself can still be kept.
        Err(_) => {
            let exe = std::env::current_exe().map_err(|e| Failure::Failed(format!("Couldn't find Magnetite's own file: {e}")))?;
            // The whole app, which is what can be put back.
            super::install::bundle_of(&exe).filter(|_| cfg!(target_os = "macos")).unwrap_or(exe)
        }
    };
    make(plan, &app, progress)
}

fn make_at(plan: &Plan, app: &Path, progress: &Progress, now: NaiveDateTime) -> Result<PathBuf, Failure> {
    let failed = |text: String| Err(Failure::Failed(text));
    let dir = location(&plan.chosen, &plan.data);
    if let Some(why) = refused(&dir, &plan.data) {
        return failed(why);
    }
    // Its folders are looked for by the names the marker says.
    if storage::layout::unsettled(&plan.data) {
        return failed("Another computer or a sync app is renaming Magnetite's own folders. Close Magnetite, open it again, then try again.".into());
    }
    // A link is copied as a link: a backup without the notes must not pass
    // for one.
    let layout = storage::Layout::of(&plan.data);
    for name in [storage::NOTES_DIR, storage::TASKS_DIR, storage::CALENDAR_DIR, storage::SETTINGS_DIR].map(|dir| layout.name(dir)) {
        if fs::symlink_metadata(plan.data.join(name)).is_ok_and(|m| m.is_symlink()) {
            return failed(format!("{name} is a link to another folder, which a backup would leave out. Back that folder up yourself, then go on without a backup."));
        }
    }
    if !dir.is_dir() {
        // A chosen folder that is gone may be on a drive that isn't
        // connected: making it would back up to somewhere else.
        if !plan.chosen.is_empty() {
            return failed(format!("The backups folder {} isn't there. Connect its drive, or choose another one in Settings > Updates.", dir.display()));
        }
        if let Err(e) = folder::make_private_dir(&dir) {
            return failed(format!("Couldn't make the backups folder {}: {e}", dir.display()));
        }
    }
    let Some(app_name) = app.file_name().and_then(|n| n.to_str()) else {
        return failed("Magnetite's own file has a name that can't be saved.".into());
    };
    let version = Version::current();
    let base = format!("Magnetite {version} {}", now.format("%Y-%m-%d %H.%M.%S"));
    let to = free_name(&dir, &base);
    transfer::make_whole(&to, "backup", |stage| {
        let make = |e: std::io::Error| Failure::Failed(format!("Couldn't write in {}: {e}", dir.display()));
        fs::create_dir(stage.join(APP)).map_err(make)?;
        transfer::copy_item(app, &stage.join(APP).join(app_name))?;
        // Checks for room first, and stops when asked to.
        let copy = transfer::Plan { source: Source::Folder(plan.data.clone()), to: stage.join(DATA), mode: Mode::Copy, moving: None };
        let copied = transfer::copy(&copy, progress)?;
        let left_out = copied.left_out();
        let note = Note { format: 1, version: version.to_string(), made: now, os: std::env::consts::OS.into(), app: app_name.into(), left_out };
        let note = serde_json::to_vec_pretty(&note).map_err(|e| make(e.into()))?;
        storage::write_unconfirmed(&stage.join(HELP), help(version, now, app_name, left_out).as_bytes()).map_err(make)?;
        storage::write_unconfirmed(&stage.join(NOTE), &note).map_err(make)
    })?;
    Ok(to)
}

fn help(version: Version, made: NaiveDateTime, app: &str, left_out: usize) -> String {
    let mut text = format!(
        "Magnetite {version}, backed up on {}.\n\n\
         In Magnetite: Settings > Updates > Saved backups.\n\n\
         By hand, if Magnetite doesn't open:\n\n\
         1. Quit Magnetite.\n\
         2. To go back to version {version}, copy \"{APP}/{app}\" over the Magnetite you have installed.\n\
         3. To bring back the data, copy the \"{DATA}\" folder to where you keep your documents and give the copy a name.\n\
         \u{20}  In Magnetite, open Settings > Data & storage > Move or change, and choose that copy.\n\n\
         Copy from this folder rather than using it in place, so the backup stays as it is.\n",
        made.format("%Y-%m-%d at %H:%M")
    );
    if left_out > 0 {
        text.push_str(&format!(
            "\nNot in this backup: {left_out} link(s) or special file(s) that lead out of the Magnetite folder. Links were copied, but not what they lead to.\n"
        ));
    }
    text
}

/// `base` in `dir`, or with a number when something has that name.
fn free_name(dir: &Path, base: &str) -> PathBuf {
    let mut path = dir.join(base);
    for n in 2..1000 {
        if fs::symlink_metadata(&path).is_err() {
            break;
        }
        path = dir.join(format!("{base} {n}"));
    }
    path
}

/// The finished backups in `dir`, newest first.
fn list(dir: &Path) -> Vec<Saved> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let named = entries.flatten().filter(|e| !e.file_name().to_string_lossy().starts_with('.'));
    let mut found: Vec<Saved> = named.filter_map(|e| Saved::read(e.path())).collect();
    found.sort_by(|a, b| b.made.cmp(&a.made).then_with(|| b.folder.cmp(&a.folder)));
    found
}

/// Whether `folder` is the data in a backup.
pub fn is_data(folder: &Path) -> bool {
    folder.file_name().is_some_and(|n| n == DATA) && folder.parent().is_some_and(|p| Saved::read(p.to_path_buf()).is_some())
}

/// Copy the data in `saved` into a new folder beside `current`, the
/// Magnetite folder in use, and open that one.
fn restore_request(saved: &Saved, current: &Path) -> Result<Request, String> {
    let place = current.parent().ok_or("Couldn't find the folder that holds the Magnetite folder.")?;
    let base = format!("Magnetite from {}", saved.made.format("%Y-%m-%d"));
    let path = free_name(place, &base);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or(&base);
    match folder::check(place, name, Some(current))? {
        target @ Target::New(_) => Ok(Request { target, action: Action::Bring(Source::Folder(saved.data()), Mode::Copy) }),
        other => Err(format!("There's something at {} already.", other.path().display())),
    }
}

// ---------------------------------------------------------------------------
// What the window shows
// ---------------------------------------------------------------------------

/// A question before something happens (`settings_ui::updates::ask`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Back up before installing this release?
    Install(Release),
    GoBack(Saved),
    Restore(Saved, Request),
}

/// The backups listed in Settings > Updates, and what is being asked there.
#[derive(Default)]
pub struct Backups {
    /// The folder `found` was read from.
    dir: Option<PathBuf>,
    found: Vec<Saved>,
    reading: Option<Receiver<Vec<Saved>>>,
    pub ask: Option<Ask>,
    /// The chooser for the backups folder, while it is open.
    pub pick: Option<Receiver<crate::feeds::Picked>>,
    /// Why the folder chosen last wasn't taken.
    pub pick_error: Option<String>,
    /// `refused`, for the folder it was last asked about.
    checked: Option<(PathBuf, Option<String>)>,
}

impl Backups {
    /// Look at the folder again the next time the list is shown.
    pub fn refresh(&mut self) {
        self.dir = None;
        self.pick_error = None;
        self.checked = None;
    }

    /// `refused`, looked up once until `refresh` or another folder.
    pub fn refused(&mut self, dir: &Path, data: &Path) -> Option<String> {
        if self.checked.as_ref().is_none_or(|(d, _)| d != dir) {
            self.checked = Some((dir.to_path_buf(), refused(dir, data)));
        }
        self.checked.as_ref().and_then(|(_, why)| why.clone())
    }

    pub fn found(&self) -> &[Saved] {
        &self.found
    }

    /// Read the backups in `dir` on a helper thread (it may be on a slow
    /// drive), once until `refresh` or another folder.
    pub fn tick(&mut self, ctx: &egui::Context, dir: &Path) {
        if self.dir.as_deref() != Some(dir) {
            self.dir = Some(dir.to_path_buf());
            self.found.clear();
            let (tx, rx) = mpsc::channel();
            let (dir, ctx) = (dir.to_path_buf(), ctx.clone());
            let spawned = std::thread::Builder::new().name("magnetite-backups".into()).spawn(move || {
                let _ = tx.send(list(&dir));
                ctx.request_repaint();
            });
            self.reading = spawned.is_ok().then_some(rx);
        }
        if let Some(found) = self.reading.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.found = found;
            self.reading = None;
        }
    }

    /// Ask before bringing back the data in `saved`.
    pub fn ask_restore(&mut self, saved: Saved, current: &Path) -> Result<(), String> {
        let request = restore_request(&saved, current)?;
        self.ask = Some(Ask::Restore(saved, request));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of the test's own, not in a temporary folder (backups are
    /// refused there): `None` where the build itself is in one.
    struct Place(PathBuf);

    impl Place {
        fn new(tag: &str) -> Option<Self> {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("backup-tests").join(format!("{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let place = Self(fs::canonicalize(&dir).unwrap());
            if folder::is_temporary(&place.0) {
                eprintln!("skipped: the build folder is in a temporary folder");
                return None;
            }
            Some(place)
        }
        /// A Magnetite folder with a note and a task file, and a program.
        fn with_data(tag: &str) -> Option<(Self, Plan, PathBuf)> {
            let place = Self::new(tag)?;
            let data = place.0.join("Magnetite");
            folder::init(&data).unwrap();
            fs::create_dir(data.join("Notes").join("School")).unwrap();
            fs::write(data.join("Notes").join("School/Essay.md"), "draft\r\n").unwrap();
            fs::write(data.join(storage::TASKS_DIR).join("tasks.json"), "{}").unwrap();
            fs::write(data.join("kept by hand.txt"), "mine").unwrap();
            let app = place.0.join("magnetite-app");
            fs::write(&app, "the program").unwrap();
            Some((place, Plan { data, chosen: String::new() }, app))
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn at(second: u32) -> NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, 1, 2).unwrap().and_hms_opt(3, 4, second).unwrap()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    #[test]
    fn a_backup_holds_everything_and_the_program_outside_the_folder() {
        let Some((place, plan, app)) = Place::with_data("whole") else { return };
        let made = make_at(&plan, &app, &Progress::default(), at(5)).unwrap();
        let dir = place.0.join(FOLDER);
        assert_eq!(made, dir.join(format!("Magnetite {} 2026-01-02 03.04.05", Version::current())));
        assert_eq!(names(&made), [APP, DATA, HELP, NOTE]);
        assert_eq!(fs::read_to_string(made.join(APP).join("magnetite-app")).unwrap(), "the program");
        let data = made.join(DATA);
        assert_eq!(fs::read_to_string(data.join("Notes").join("School/Essay.md")).unwrap(), "draft\r\n");
        assert_eq!(fs::read_to_string(data.join("kept by hand.txt")).unwrap(), "mine");
        assert_eq!(folder::kind(&data).unwrap(), folder::Kind::Magnetite, "the copy opens as a Magnetite folder");
        assert!(is_data(&data) && !is_data(&plan.data));
        // Another in the same second doesn't touch the first.
        let again = make_at(&plan, &app, &Progress::default(), at(5)).unwrap();
        assert_ne!(again, made);
        make_at(&plan, &app, &Progress::default(), at(9)).unwrap();
        let found = list(&dir);
        assert_eq!(found.len(), 3);
        assert_eq!((found[0].made, found[2].folder.clone()), (at(9), made.clone()), "newest first");
        assert_eq!(found[2].app, Some(made.join(APP).join("magnetite-app")));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&made).unwrap().permissions().mode() & 0o777, 0o700, "for this user only");
        }
    }

    #[test]
    fn a_backup_that_fails_or_is_stopped_leaves_nothing() {
        let Some((place, plan, app)) = Place::with_data("fails") else { return };
        let before = names(&plan.data);
        let stopped = Progress::default();
        assert!(stopped.stop());
        assert_eq!(make_at(&plan, &app, &stopped, at(1)), Err(Failure::Stopped));
        assert!(make_at(&plan, &place.0.join("no such program"), &Progress::default(), at(1)).is_err());
        assert_eq!(names(&place.0.join(FOLDER)), [""; 0]);
        assert_eq!(names(&plan.data), before);
    }

    #[test]
    fn backups_never_go_inside_the_folder_they_are_of() {
        let Some((place, plan, app)) = Place::with_data("inside") else { return };
        for inside in [plan.data.clone(), plan.data.join("Exports"), plan.data.join("not/there yet")] {
            let plan = Plan { chosen: inside.to_str().unwrap().into(), ..plan.clone() };
            let refused = make_at(&plan, &app, &Progress::default(), at(1)).unwrap_err().message();
            assert!(refused.contains("inside the Magnetite folder"), "{refused}");
        }
        #[cfg(unix)]
        {
            let link = place.0.join("elsewhere");
            std::os::unix::fs::symlink(plan.data.join("Exports"), &link).unwrap();
            assert!(refused(&link, &plan.data).is_some(), "nor through a link");
        }
        assert!(refused(Path::new("Backups"), &plan.data).is_some());
        assert!(refused(&std::env::temp_dir().join("b"), &plan.data).is_some());
        assert_eq!(refused(&place.0.join("Magnetite Backups"), &plan.data), None, "a name that only starts the same");
    }

    #[test]
    fn older_versions_open_only_the_names_they_know() {
        let data = std::env::temp_dir().join(format!("magnetite-opens-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data);
        fs::create_dir_all(data.join("Notes database")).unwrap();
        for (marker, older) in [
            (r#"{"layout":1}"#, true),
            (r#"{"layout":2,"names":"capitals"}"#, false),
            (r#"{"layout":2,"names":"old","renaming":"lowercase"}"#, false),
        ] {
            fs::write(data.join(".magnetite-folder"), marker).unwrap();
            assert_eq!(opens(Version::parse("0.17.0").unwrap(), &data), older, "{marker}");
            assert!(opens(Version::parse("0.18.0").unwrap(), &data));
        }
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_chosen_folder_that_is_gone_is_not_made_again() {
        let Some((place, plan, app)) = Place::with_data("gone") else { return };
        let away = place.0.join("Drive/Backups");
        let plan = Plan { chosen: away.to_str().unwrap().into(), ..plan };
        assert!(make_at(&plan, &app, &Progress::default(), at(1)).unwrap_err().message().contains("Connect its drive"));
        assert!(!away.exists());
        fs::create_dir_all(&away).unwrap();
        assert!(make_at(&plan, &app, &Progress::default(), at(1)).unwrap().starts_with(&away));
    }

    #[cfg(unix)]
    #[test]
    fn links_out_of_the_folder_are_counted_and_a_linked_notes_folder_is_refused() {
        let Some((place, plan, app)) = Place::with_data("links") else { return };
        let notes = plan.data.join("Notes");
        let outside = place.0.join("outside");
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, notes.join("Shared")).unwrap();
        std::os::unix::fs::symlink("School/Essay.md", notes.join("Same.md")).unwrap();
        let made = make_at(&plan, &app, &Progress::default(), at(1)).unwrap();
        assert_eq!(Saved::read(made.clone()).unwrap().left_out, 1);
        assert!(fs::read_to_string(made.join(HELP)).unwrap().contains("Not in this backup: 1"));
        fs::rename(&notes, place.0.join("notes elsewhere")).unwrap();
        std::os::unix::fs::symlink(place.0.join("notes elsewhere"), &notes).unwrap();
        assert!(make_at(&plan, &app, &Progress::default(), at(2)).unwrap_err().message().contains("is a link"));
    }

    #[test]
    fn only_backups_that_can_be_read_are_listed() {
        let Some((place, plan, app)) = Place::with_data("listed") else { return };
        let made = make_at(&plan, &app, &Progress::default(), at(1)).unwrap();
        let dir = place.0.join(FOLDER);
        fs::create_dir(dir.join("Holiday photos")).unwrap();
        fs::write(dir.join("a file"), "").unwrap();
        assert_eq!(list(&dir).len(), 1);
        let text = fs::read_to_string(made.join(NOTE)).unwrap();
        let with = |from: &str, to: &str| {
            assert!(text.contains(from));
            fs::write(made.join(NOTE), text.replace(from, to)).unwrap();
            Saved::read(made.clone())
        };
        // A program named outside the backup, or for another system, isn't
        // offered; the data still is.
        assert_eq!(with("\"magnetite-app\"", "\"../../magnetite-app\"").unwrap().app, None);
        assert_eq!(with(&format!("\"{}\"", std::env::consts::OS), "\"plan9\"").unwrap().app, None);
        assert_eq!(with("\"format\": 1", "\"format\": 2"), None, "from a later Magnetite");
        assert_eq!(with("{", ""), None);
        assert!(list(&dir.join("not there")).is_empty());
    }

    #[test]
    fn restoring_copies_into_a_new_folder_beside_the_one_in_use() {
        let Some((place, plan, app)) = Place::with_data("restore") else { return };
        let made = make_at(&plan, &app, &Progress::default(), at(1)).unwrap();
        let saved = Saved::read(made).unwrap();
        let essay = Path::new("Notes").join("School/Essay.md");
        fs::write(plan.data.join(&essay), "ruined").unwrap();
        let restore = |to: &str| {
            let request = restore_request(&saved, &plan.data).unwrap();
            assert_eq!(request.target, Target::New(place.0.join(to)));
            let Action::Bring(source, mode) = request.action else { panic!("a copy") };
            assert_eq!(mode, Mode::Copy);
            transfer::copy(&transfer::Plan { source, to: place.0.join(to), mode, moving: None }, &Progress::default()).unwrap();
            assert_eq!(fs::read_to_string(place.0.join(to).join(&essay)).unwrap(), "draft\r\n");
        };
        restore("Magnetite from 2026-01-02");
        restore("Magnetite from 2026-01-02 2");
        assert_eq!(fs::read_to_string(plan.data.join(&essay)).unwrap(), "ruined", "the folder in use stays");
        assert_eq!(Saved::read(saved.folder.clone()), Some(saved.clone()), "and so does the backup");
    }
}
