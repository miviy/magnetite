//! The Magnetite folder: where it is saved, what a folder holds, bringing
//! folders from before into the layout, and copying or moving it without
//! losing anything.

use std::fs;
use std::path::{Path, PathBuf};

use super::transfer::{self, Failure, Mode, Plan, Progress, Source};
use super::*;

/// A scratch folder in the system's temporary folder.
fn tmp(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("magnetite-folder-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

/// A scratch folder outside the temporary folders, for what refuses them
/// (saving the location, checking a place). `None` where the build folder
/// itself is in one.
fn lasting(tag: &str) -> Option<PathBuf> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("folder-tests").join(format!("{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    let p = fs::canonicalize(&p).unwrap();
    if is_temporary(&p) {
        eprintln!("skipped: the build folder is in a temporary folder");
        let _ = fs::remove_dir_all(&p);
        return None;
    }
    Some(p)
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// The top of a calendar Magnetite exported.
const CALENDAR_EXPORT: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Magnetite//Calendar//EN\r\n";

/// A folder as Magnetite 0.2 left it, beside someone else's files.
fn older_folder(root: &Path) {
    write(&root.join("notes/School/Essay.md"), "# Essay\n");
    write(&root.join("notes/.history/x"), "an earlier version");
    write(&root.join("tasks.json"), r#"{"tasks": [{"id": 1}, {"id": 2}]}"#);
    write(&root.join("tasks.json.corrupt-20261201"), "broken");
    write(&root.join("task-history.jsonl"), "{}\n");
    write(&root.join("archive.jsonl"), "{}\n");
    write(&root.join("calendar.json"), "{}");
    write(&root.join("settings.json"), r#"{"theme": "Light"}"#);
    write(&root.join("export-2026-12-01.md"), "# Tasks\n");
    write(&root.join("exports/Magnetite 2026-12-01.ics"), CALENDAR_EXPORT);
    write(&root.join(LOCK_FILE), "");
    // Someone else's, in a shared folder like the Desktop.
    write(&root.join("holiday.jpg"), "jpeg");
    write(&root.join("Taxes/2026.pdf"), "pdf");
}

/// The older folder's files, where the layout puts them.
fn assert_laid_out(root: &Path) {
    assert_eq!(read(&root.join("Notes database/School/Essay.md")), "# Essay\n");
    assert_eq!(read(&root.join("Notes database/.history/x")), "an earlier version");
    assert!(read(&root.join("Tasks/tasks.json")).contains("\"id\": 2"));
    assert_eq!(read(&root.join("Tasks/tasks.json.corrupt-20261201")), "broken");
    assert_eq!(read(&root.join("Tasks/task-history.jsonl")), "{}\n");
    assert_eq!(read(&root.join("Tasks/archive.jsonl")), "{}\n");
    assert_eq!(read(&root.join("Calendar/calendar.json")), "{}");
    assert_eq!(read(&root.join("Settings/settings.json")), r#"{"theme": "Light"}"#);
    assert_eq!(read(&root.join("Exports/export-2026-12-01.md")), "# Tasks\n");
    assert_eq!(read(&root.join("Exports/Magnetite 2026-12-01.ics")), CALENDAR_EXPORT);
    assert!(root.join(MARKER).is_file());
    assert_eq!(kind(root).unwrap(), Kind::Magnetite);
}

// ---------------------------------------------------------------------------
// Where it is
// ---------------------------------------------------------------------------

#[test]
fn the_saved_folder_round_trips_and_refuses_temporary_or_partial_paths() {
    let dir = tmp("config");
    let config = Config::at(dir.join("config"));
    assert_eq!(config.saved().unwrap(), None);
    let folder = if cfg!(windows) { PathBuf::from(r"C:\Data\My notes\Magnetite") } else { PathBuf::from("/srv/data/My notes/Magnetite") };
    config.save(&folder).unwrap();
    assert_eq!(config.saved().unwrap(), Some(folder.clone()));
    // A temporary folder (emptied by the system) is never saved.
    assert!(config.save(&std::env::temp_dir().join("Magnetite")).is_err());
    assert!(config.save(Path::new("relative/Magnetite")).is_err());
    assert!(config.save(&folder.join("two\nlines")).is_err());
    assert_eq!(config.saved().unwrap(), Some(folder), "a refused folder leaves the saved one");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn startup_opens_the_flag_then_the_saved_folder_and_never_makes_a_missing_one() {
    let dir = tmp("startup");
    let config = Config::at(dir.join("config"));
    let flag = dir.join("flagged");
    assert_eq!(startup(Some(flag.clone()), Some(&config)), Startup::Open(flag.clone(), Chosen::Flag));
    assert!(!flag.exists(), "deciding makes nothing");
    if std::env::var_os("MAGNETITE_DIR").is_none() && std::env::var_os("TEMPO_DIR").is_none() {
        assert_eq!(startup(None, Some(&config)), Startup::FirstRun);
        assert!(matches!(startup(None, None), Startup::Unreadable(_)));
        if let Some(place) = lasting("startup") {
            let folder = place.join("Magnetite");
            config.save(&folder).unwrap();
            assert_eq!(startup(None, Some(&config)), Startup::Missing(folder.clone()));
            assert!(!folder.exists(), "a saved folder that went missing isn't made again");
            fs::create_dir(&folder).unwrap();
            assert_eq!(startup(None, Some(&config)), Startup::Open(folder, Chosen::Saved));
            fs::remove_dir_all(place).unwrap();
        }
    }
    assert!(Chosen::Saved.locked_reason().is_none());
    assert!(Chosen::Flag.locked_reason().unwrap().contains("--data-dir"));
    assert!(Chosen::Env("MAGNETITE_DIR").locked_reason().unwrap().contains("MAGNETITE_DIR"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_move_that_stopped_part_way_saves_wherever_the_data_is() {
    let Some(place) = lasting("recover") else { return };
    let config = Config::at(place.join("config"));
    let (from, to) = (place.join("Old"), place.join("New"));
    fs::create_dir(&from).unwrap();
    config.save(&from).unwrap();

    // Stopped before the copy was in place: the old folder is still there.
    config.begin_move(&from, &to).unwrap();
    config.recover_move();
    assert_eq!(config.saved().unwrap(), Some(from.clone()));
    assert!(!place.join("config").join("data-folder-moving.txt").exists(), "the note is gone once used");

    // Stopped before its folder appeared; another Magnetite folder was put
    // there since, with the old one away (a drive unplugged): it isn't
    // where the data went.
    let mark = config.begin_move(&from, &to).unwrap();
    fs::rename(&from, place.join("Unplugged")).unwrap();
    init(&to).unwrap();
    config.recover_move();
    assert_eq!(config.saved().unwrap(), Some(from.clone()), "another folder isn't taken for the moved one");
    assert!(place.join("config").join("data-folder-moving.txt").exists(), "the note stays");
    // Once it is there with this move's mark, it is.
    fs::write(to.join(MOVED_FILE), &mark).unwrap();
    config.recover_move();
    assert_eq!(config.saved().unwrap(), Some(to.clone()));
    config.end_move(&from, &to);
    fs::remove_dir_all(&to).unwrap();
    fs::rename(place.join("Unplugged"), &from).unwrap();
    config.save(&from).unwrap();

    // Stopped after the folder was renamed, before the location was saved.
    let mark = config.begin_move(&from, &to).unwrap();
    fs::write(from.join(MOVED_FILE), &mark).unwrap();
    fs::rename(&from, &to).unwrap();
    init(&to).unwrap();
    config.recover_move();
    assert_eq!(config.saved().unwrap(), Some(to.clone()));
    // Over: the note goes, and the mark with it.
    config.end_move(&from, &to);
    assert!(!to.join(MOVED_FILE).exists());

    // A note naming a folder that isn't Magnetite's changes nothing.
    let elsewhere = place.join("Elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    config.begin_move(&to, &elsewhere).unwrap();
    fs::rename(&to, place.join("Gone")).unwrap();
    config.recover_move();
    assert_eq!(config.saved().unwrap(), Some(to), "the saved folder stays, to be found again");
    fs::remove_dir_all(place).unwrap();
}

// ---------------------------------------------------------------------------
// What a folder holds
// ---------------------------------------------------------------------------

#[test]
fn folders_are_told_apart_by_what_is_in_them() {
    let root = tmp("kind");
    assert_eq!(kind(&root.join("nothing")).unwrap(), Kind::Missing);
    write(&root.join("file"), "x");
    assert_eq!(kind(&root.join("file")).unwrap(), Kind::NotAFolder);

    let empty = root.join("empty");
    write(&empty.join(".DS_Store"), "");
    write(&empty.join(LOCK_FILE), "");
    assert_eq!(kind(&empty).unwrap(), Kind::Empty, "clutter and a lock aren't content");

    let ours = root.join("ours");
    init(&ours).unwrap();
    assert_eq!(kind(&ours).unwrap(), Kind::Magnetite);
    assert_eq!(names(&ours), [MARKER, "Archive", "Calendar", "Exports", "Notes", "Settings", "Tasks"]);
    fs::write(ours.join(MARKER), "{ damaged").unwrap();
    assert_eq!(kind(&ours).unwrap(), Kind::Magnetite, "a damaged marker still marks it");
    fs::write(ours.join(MARKER), r#"{"layout": 2}"#).unwrap();
    assert_eq!(kind(&ours).unwrap(), Kind::Newer);
    fs::remove_file(ours.join(MARKER)).unwrap();
    assert_eq!(kind(&ours).unwrap(), Kind::Magnetite, "the layout's folders without the marker");

    let older = root.join("older");
    write(&older.join("tasks.json"), "{}");
    assert_eq!(kind(&older).unwrap(), Kind::Older);
    let notes_only = root.join("notes-only");
    write(&notes_only.join("notes/a.md"), "a");
    assert_eq!(kind(&notes_only).unwrap(), Kind::Other, "a notes folder alone could be anyone's");
    write(&notes_only.join(LOCK_FILE), "");
    assert_eq!(kind(&notes_only).unwrap(), Kind::Older, "with Magnetite's lock it was Magnetite's");

    let others = root.join("others");
    write(&others.join("report.docx"), "x");
    assert_eq!(kind(&others).unwrap(), Kind::Other);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn prepare_sets_up_new_folders_and_refuses_others_unless_named_on_purpose() {
    let root = tmp("prepare");
    let empty = root.join("empty");
    fs::create_dir(&empty).unwrap();
    assert_eq!(prepare(&empty, false), Ok(Prepared::Ready));
    assert_eq!(kind(&empty).unwrap(), Kind::Magnetite);
    assert_eq!(prepare(&empty, false), Ok(Prepared::Ready), "again changes nothing");

    let others = root.join("others");
    write(&others.join("report.docx"), "x");
    assert!(prepare(&others, false).is_err());
    assert!(!others.join(MARKER).exists());
    assert_eq!(prepare(&others, true), Ok(Prepared::Ready), "--data-dir names it on purpose");
    assert_eq!(read(&others.join("report.docx")), "x");

    let older = root.join("older");
    older_folder(&older);
    assert_eq!(prepare(&older, false), Ok(Prepared::Converted));
    assert_laid_out(&older);

    assert!(prepare(&root.join("missing"), true).is_err());
    let newer = root.join("newer");
    write(&newer.join(MARKER), r#"{"layout": 9}"#);
    assert!(prepare(&newer, true).unwrap_err().contains("newer version"));
    fs::remove_dir_all(root).unwrap();
}

// ---------------------------------------------------------------------------
// Folders from before
// ---------------------------------------------------------------------------

#[test]
fn an_older_folder_is_reorganized_in_place_leaving_other_files_alone() {
    let root = tmp("convert");
    older_folder(&root);
    convert_in_place(&root).unwrap();
    assert_laid_out(&root);
    // Someone else's files stay where they were.
    assert_eq!(read(&root.join("holiday.jpg")), "jpeg");
    assert_eq!(read(&root.join("Taxes/2026.pdf")), "pdf");
    // Spelled as on the drive: `exports` and `Exports` can be one name.
    let left = names(&root);
    assert!(!left.iter().any(|n| n == "notes"), "{left:?}");
    assert_eq!(left.iter().filter(|n| n.eq_ignore_ascii_case("exports")).count(), 1, "{left:?}");
    assert!(!root.join("tasks.json").exists());
    // Again changes nothing: everything is in its place.
    convert_in_place(&root).unwrap();
    assert_laid_out(&root);
    assert_eq!(read(&root.join("holiday.jpg")), "jpeg");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_reorganization_that_stopped_part_way_carries_on() {
    let root = tmp("resume");
    older_folder(&root);
    // As if it stopped after the notes and tasks were moved.
    fs::create_dir_all(root.join("Tasks")).unwrap();
    fs::rename(root.join("notes"), root.join("Notes database")).unwrap();
    fs::rename(root.join("tasks.json"), root.join("Tasks/tasks.json")).unwrap();
    assert_eq!(kind(&root).unwrap(), Kind::Older, "the older files left still say so");
    assert_eq!(prepare(&root, false), Ok(Prepared::Converted));
    assert_laid_out(&root);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn two_copies_of_one_file_stop_the_reorganization_without_losing_either() {
    let root = tmp("both");
    older_folder(&root);
    write(&root.join("Tasks/tasks.json"), "the newer one");
    let e = convert_in_place(&root).unwrap_err();
    assert!(e.to_string().contains("both"), "{e}");
    assert_eq!(read(&root.join("Tasks/tasks.json")), "the newer one");
    assert!(read(&root.join("tasks.json")).contains("\"id\": 2"));
    assert!(!root.join(MARKER).exists(), "not marked until it is done");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn older_data_is_found_counted_and_the_fullest_comes_first() {
    let root = tmp("find");
    let (chosen, docs, home) = (root.join("Desktop"), root.join("Documents/Tempo"), root.join("Tempo"));
    // What the Desktop got when 0.2 opened there: an empty start.
    write(&chosen.join("tasks.json"), r#"{"tasks": []}"#);
    write(&chosen.join("notes/Untitled.md"), "");
    write(&chosen.join("holiday.jpg"), "jpeg");
    older_folder(&docs);
    write(&docs.join("notes/Week 1.txt"), "plain");
    write(&docs.join("notes/photo.png"), "not a note");
    fs::create_dir_all(&home).unwrap();
    let found = find_older_in(Some(chosen.clone()), [docs.clone(), home, docs.clone()].into_iter());
    let folders: Vec<&Path> = found.iter().map(|f| f.folder.as_path()).collect();
    assert_eq!(folders, [docs.as_path(), chosen.as_path()], "an empty folder isn't data; each folder once");
    assert_eq!((found[0].notes, found[0].tasks), (2, 2));
    assert_eq!(found[0].summary(), "2 notes and 2 tasks");
    assert!(found[1].chosen && !found[0].chosen);
    assert_eq!(found[1].summary(), "1 note");
    assert!(found.iter().all(|f| f.temporary), "these are in the temporary folder");
    assert!(find_older_in(Some(PathBuf::from("relative")), std::iter::empty()).is_empty());
    fs::remove_dir_all(root).unwrap();
}

// ---------------------------------------------------------------------------
// Choosing a folder
// ---------------------------------------------------------------------------

#[test]
fn a_chosen_place_is_checked_before_anything_is_made() {
    let temp = tmp("check-temp");
    assert!(check(&temp, "Magnetite", None).unwrap_err().contains("temporary"));
    assert!(check(Path::new("relative"), "Magnetite", None).unwrap_err().contains("full path"));
    for bad in ["", "  ", "a/b", ".hidden", "trailing.", "x:y"] {
        assert!(check(&temp, bad, None).is_err(), "{bad:?}");
    }
    fs::remove_dir_all(temp).unwrap();

    let Some(place) = lasting("check") else { return };
    assert!(check(&place.join("missing"), "Magnetite", None).unwrap_err().contains("doesn't exist"));
    assert_eq!(check(&place, "Magnetite", None), Ok(Target::New(place.join("Magnetite"))));
    fs::create_dir(place.join("Magnetite")).unwrap();
    assert_eq!(check(&place, " Magnetite ", None), Ok(Target::New(place.join("Magnetite"))), "empty is new");
    init(&place.join("Magnetite")).unwrap();
    assert_eq!(check(&place, "Magnetite", None), Ok(Target::Existing(place.join("Magnetite"))));
    write(&place.join("Tempo/tasks.json"), "{}");
    assert_eq!(check(&place, "Tempo", None), Ok(Target::Older(place.join("Tempo"))));
    write(&place.join("Work/report.docx"), "x");
    assert!(check(&place, "Work", None).unwrap_err().contains("other things"));
    write(&place.join("file"), "x");
    assert!(check(&place, "file", None).unwrap_err().contains("file called"));

    // Changing from the folder in use: not itself, not inside it, not around it.
    let current = place.join("Magnetite");
    assert!(check(&place, "Magnetite", Some(&current)).unwrap_err().contains("uses now"));
    assert!(check(&current, "Inside", Some(&current)).unwrap_err().contains("inside"));
    let deep = place.join("Deep/Magnetite");
    fs::create_dir_all(&deep).unwrap();
    assert!(check(&place, "Deep", Some(&deep)).unwrap_err().contains("hold"));
    assert_eq!(check(&place, "Moved", Some(&current)), Ok(Target::New(place.join("Moved"))));
    fs::remove_dir_all(place).unwrap();
}

#[test]
fn the_computer_s_own_folders_are_never_the_magnetite_folder() {
    // As the folder is checked: by its real path (the home folder can be a link).
    if let Some(home) = home_dir().map(|h| fs::canonicalize(&h).unwrap_or(h)) {
        assert!(is_protected(&home));
        assert!(is_protected(&home.join("Desktop")));
        assert!(is_protected(&home.join("documents")), "letter case doesn't matter");
        assert!(!is_protected(&home.join("Documents").join("Magnetite")));
    }
    #[cfg(unix)]
    {
        assert!(is_protected(Path::new("/")));
        assert!(is_protected(Path::new("/usr/local/Magnetite")));
        assert!(is_temporary(Path::new("/tmp/Magnetite")));
        assert!(is_temporary(Path::new("/private/var/folders/xy/T/AppTranslocation/Magnetite")));
    }
    assert!(is_temporary(&std::env::temp_dir().join("not-there-yet").join("Magnetite")));
}

#[test]
fn an_emptied_folder_goes_but_one_with_other_files_stays() {
    let root = tmp("emptied");
    let ours = root.join("Old");
    write(&ours.join(".DS_Store"), "");
    let lock = storage::lock_data_dir(&ours).unwrap();
    remove_if_emptied(&ours, Some(lock));
    assert!(!ours.exists());

    let shared = root.join("Desktop-like");
    write(&shared.join("holiday.jpg"), "jpeg");
    let lock = storage::lock_data_dir(&shared).unwrap();
    remove_if_emptied(&shared, Some(lock));
    assert_eq!(names(&shared), ["holiday.jpg"], "only Magnetite's lock goes");

    // A lock file not held here may be another window's: it stays.
    let unheld = root.join("Unheld");
    write(&unheld.join(LOCK_FILE), "");
    remove_if_emptied(&unheld, None);
    assert_eq!(names(&unheld), [LOCK_FILE]);
    fs::remove_dir_all(root).unwrap();
}

// ---------------------------------------------------------------------------
// Copying and moving
// ---------------------------------------------------------------------------

/// A Magnetite folder in use: data, a lock, an assistant endpoint and an
/// unfinished save.
fn magnetite_folder(root: &Path) {
    init(root).unwrap();
    write(&root.join("Notes/School/Essay.md"), "# Essay\n");
    write(&root.join("Notes/Empty folder/.keep"), "");
    write(&root.join("Tasks/tasks.json"), r#"{"tasks": []}"#);
    write(&root.join("Settings/settings.json"), "{}");
    fs::write(root.join("Notes/big.bin"), vec![7u8; 300_000]).unwrap();
    write(&root.join(LOCK_FILE), "");
    write(&root.join(crate::mcp::bridge::ENDPOINT_FILE), "port");
    write(&root.join("Tasks/.magnetite-123-0.tmp"), "half a save");
    #[cfg(unix)]
    std::os::unix::fs::symlink("School/Essay.md", root.join("Notes/Link.md")).unwrap();
}

fn same_tree(a: &Path, b: &Path) {
    for entry in fs::read_dir(a).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let (x, y) = (entry.path(), b.join(&name));
        let kind = fs::symlink_metadata(&x).unwrap().file_type();
        if kind.is_symlink() {
            assert_eq!(fs::read_link(&x).unwrap(), fs::read_link(&y).unwrap(), "{}", y.display());
        } else if kind.is_dir() {
            same_tree(&x, &y);
        } else {
            assert_eq!(fs::read(&x).unwrap(), fs::read(&y).unwrap(), "{}", y.display());
            let times = |p: &Path| fs::metadata(p).unwrap().modified().unwrap();
            assert_eq!(times(&x), times(&y), "{} keeps its date", y.display());
        }
    }
}

#[test]
fn a_copy_is_whole_checked_and_leaves_the_original_as_it_was() {
    let root = tmp("copy");
    let (from, to) = (root.join("Magnetite"), root.join("Elsewhere/Magnetite"));
    magnetite_folder(&from);
    fs::create_dir_all(root.join("Elsewhere")).unwrap();
    let progress = Progress::default();
    let plan = Plan { source: Source::Folder(from.clone()), to: to.clone(), mode: Mode::Copy, moving: None };
    let copied = transfer::copy(&plan, &progress).unwrap();
    assert!(!copied.renamed && copied.skipped.is_empty());
    // The running window's files stay behind.
    for left in [LOCK_FILE, crate::mcp::bridge::ENDPOINT_FILE] {
        assert!(!to.join(left).exists(), "{left}");
    }
    assert!(!to.join("Tasks/.magnetite-123-0.tmp").exists());
    // ...and stay as they were in the original.
    assert_eq!(read(&from.join(crate::mcp::bridge::ENDPOINT_FILE)), "port");
    assert_eq!(read(&from.join("Tasks/.magnetite-123-0.tmp")), "half a save");
    assert!(from.join(LOCK_FILE).is_file());
    for gone in [LOCK_FILE, crate::mcp::bridge::ENDPOINT_FILE, "Tasks/.magnetite-123-0.tmp"] {
        fs::remove_file(from.join(gone)).unwrap();
    }
    same_tree(&from, &to);
    same_tree(&to, &from);
    assert_eq!(kind(&to).unwrap(), Kind::Magnetite);
    let (files, total, bytes, total_bytes) = progress.counts();
    assert_eq!((files, bytes), (total, total_bytes));
    assert!(total_bytes >= 300_000);
    assert_eq!(names(&root.join("Elsewhere")), ["Magnetite"], "no unfinished copy is left beside it");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_move_on_one_drive_renames_the_folder_in_one_step() {
    let root = tmp("rename");
    let (from, to) = (root.join("Magnetite"), root.join("Moved"));
    magnetite_folder(&from);
    let plan = Plan { source: Source::Folder(from.clone()), to: to.clone(), mode: Mode::Move, moving: None };
    let copied = transfer::copy(&plan, &Progress::default()).unwrap();
    assert!(copied.renamed);
    assert!(!from.exists());
    assert_eq!(read(&to.join("Notes/School/Essay.md")), "# Essay\n");
    assert!(transfer::remove_originals(&copied, &Progress::default()).unwrap().is_empty(), "nothing is left to remove");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_copy_never_lands_in_itself_or_on_something_there() {
    let root = tmp("refuse");
    let from = root.join("Magnetite");
    magnetite_folder(&from);
    for to in [from.clone(), from.join("Inside"), root.clone()] {
        for mode in [Mode::Copy, Mode::Move] {
            let plan = Plan { source: Source::Folder(from.clone()), to: to.clone(), mode, moving: None };
            assert!(matches!(transfer::copy(&plan, &Progress::default()), Err(Failure::Failed(_))), "{} {mode:?}", to.display());
        }
    }
    let taken = root.join("Taken");
    write(&taken.join("report.docx"), "x");
    let plan = Plan { source: Source::Folder(from.clone()), to: taken.clone(), mode: Mode::Move, moving: None };
    assert!(transfer::copy(&plan, &Progress::default()).unwrap_err().message().contains("already"));
    assert_eq!(names(&taken), ["report.docx"]);
    assert_eq!(read(&from.join("Notes/School/Essay.md")), "# Essay\n", "the original is untouched");
    // An empty folder made for it is fine.
    let empty = root.join("Empty");
    fs::create_dir(&empty).unwrap();
    let plan = Plan { source: Source::Folder(from.clone()), to: empty.clone(), mode: Mode::Copy, moving: None };
    transfer::copy(&plan, &Progress::default()).unwrap();
    assert_eq!(kind(&empty).unwrap(), Kind::Magnetite);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_stopped_copy_leaves_nothing_behind() {
    let root = tmp("stop");
    let (from, to) = (root.join("Magnetite"), root.join("Copy"));
    magnetite_folder(&from);
    let progress = Progress::default();
    progress.stop();
    let plan = Plan { source: Source::Folder(from.clone()), to: to.clone(), mode: Mode::Copy, moving: None };
    assert_eq!(transfer::copy(&plan, &progress).unwrap_err(), Failure::Stopped);
    assert!(!to.exists());
    assert_eq!(names(&root), ["Magnetite"], "no unfinished copy is left");
    assert_eq!(read(&from.join("Notes/School/Essay.md")), "# Essay\n");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_older_folder_moves_into_the_layout_and_only_what_was_copied_goes() {
    let root = tmp("bring");
    let (old, new) = (root.join("Desktop"), root.join("Desktop/Magnetite"));
    older_folder(&old);
    // The new folder can be inside the old one: only Magnetite's items move.
    let plan = Plan { source: Source::Older(old.clone()), to: new.clone(), mode: Mode::Move, moving: None };
    let copied = transfer::copy(&plan, &Progress::default()).unwrap();
    assert!(!copied.renamed);
    assert_laid_out(&new);
    // Written after the copy, before the originals go: it stays.
    std::thread::sleep(std::time::Duration::from_millis(20));
    write(&old.join("notes/School/Essay.md"), "# Essay\nchanged meanwhile\n");
    write(&old.join("notes/School/New.md"), "new meanwhile");
    let kept = transfer::remove_originals(&copied, &Progress::default()).unwrap();
    assert_eq!(kept, [old.join("notes/School/Essay.md")], "the one that changed");
    assert_eq!(read(&old.join("notes/School/Essay.md")), "# Essay\nchanged meanwhile\n");
    assert_eq!(read(&old.join("notes/School/New.md")), "new meanwhile");
    assert!(!old.join("tasks.json").exists() && !old.join("settings.json").exists());
    assert!(!old.join("exports/Magnetite 2026-12-01.ics").exists());
    // Someone else's files were never touched.
    assert_eq!(read(&old.join("holiday.jpg")), "jpeg");
    assert_eq!(read(&old.join("Taxes/2026.pdf")), "pdf");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_older_folder_copied_stays_as_it_was() {
    let root = tmp("bring-copy");
    let (old, new) = (root.join("Tempo"), root.join("Magnetite"));
    older_folder(&old);
    let before = names(&old);
    let plan = Plan { source: Source::Older(old.clone()), to: new.clone(), mode: Mode::Copy, moving: None };
    transfer::copy(&plan, &Progress::default()).unwrap();
    assert_laid_out(&new);
    assert_eq!(names(&old), before);
    assert_eq!(kind(&old).unwrap(), Kind::Older);
    assert!(!new.join("holiday.jpg").exists(), "only Magnetite's own files come");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn sizes_read_as_people_say_them() {
    assert_eq!(transfer::size_label(0), "0 bytes");
    assert_eq!(transfer::size_label(1), "1 byte");
    assert_eq!(transfer::size_label(1536), "1.5 KB");
    assert_eq!(transfer::size_label(50 * 1024 * 1024), "50 MB");
}

// ---------------------------------------------------------------------------
// Found in review: each case that could lose or misplace something
// ---------------------------------------------------------------------------

#[test]
fn the_move_note_stays_while_it_may_still_be_needed() {
    let Some(place) = lasting("recover-keep") else { return };
    let config = Config::at(place.join("config"));
    let note = place.join("config").join("data-folder-moving.txt");
    let (from, to) = (place.join("Old"), place.join("Drive/New"));
    fs::create_dir(&from).unwrap();
    config.save(&from).unwrap();

    // Another window is moving the folder: it holds the folder's lock.
    config.begin_move(&from, &to).unwrap();
    let held = storage::lock_data_dir(&from).unwrap();
    config.recover_move();
    assert!(note.exists(), "a move under way keeps its note");
    drop(held);

    // Renamed away, to a drive that isn't connected now.
    let mark = fs::read_to_string(&note).unwrap().lines().nth(2).unwrap().to_owned();
    fs::write(from.join(MOVED_FILE), &mark).unwrap();
    fs::create_dir_all(place.join("Drive")).unwrap();
    fs::rename(&from, &to).unwrap();
    init(&to).unwrap();
    fs::rename(place.join("Drive"), place.join("Unplugged")).unwrap();
    config.recover_move();
    assert!(note.exists(), "kept until the drive is back");
    assert_eq!(config.saved().unwrap(), Some(from.clone()));
    fs::rename(place.join("Unplugged"), place.join("Drive")).unwrap();
    config.recover_move();
    assert_eq!(config.saved().unwrap(), Some(to.clone()));
    assert!(!note.exists());

    // A saved link to the folder that was renamed away leads nowhere.
    #[cfg(unix)]
    {
        let link = place.join("Link");
        std::os::unix::fs::symlink(&to, &link).unwrap();
        config.save(&link).unwrap();
        let moved = place.join("Moved");
        let mark = config.begin_move(&link, &moved).unwrap();
        fs::write(to.join(MOVED_FILE), &mark).unwrap();
        fs::rename(&to, &moved).unwrap();
        config.recover_move();
        assert_eq!(config.saved().unwrap(), Some(moved));
    }
    fs::remove_dir_all(place).unwrap();
}

#[test]
fn a_look_at_the_move_note_and_a_move_never_cross() {
    let Some(dir) = lasting("note-lock") else { return };
    let config_dir = dir.join("config");
    let config = Config::at(config_dir.clone());
    let note = config_dir.join("data-folder-moving.txt");
    // No note: nothing to look at, and nothing is made.
    config.recover_move();
    assert!(!config_dir.exists());

    // A move ends only its own note.
    let (a, b, c) = (dir.join("A"), dir.join("B"), dir.join("C"));
    config.begin_move(&a, &b).unwrap();
    config.end_move(&a, &c);
    assert!(note.exists(), "another move's note stays");
    config.end_move(&a, &b);
    assert!(!note.exists());

    // While another window uses the note, a look at it waits: an out of
    // date note is removed only once that window is done.
    fs::create_dir(&c).unwrap();
    config.save(&c).unwrap();
    config.begin_move(&a, &b).unwrap();
    let held = fs::OpenOptions::new().read(true).write(true).open(config_dir.join("data-folder-moving.lock")).unwrap();
    held.lock().unwrap();
    let looking = {
        let config_dir = config_dir.clone();
        std::thread::spawn(move || Config::at(config_dir).recover_move())
    };
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(note.exists(), "waits for the window using the note");
    drop(held);
    looking.join().unwrap();
    assert!(!note.exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_note_of_where_the_folder_is_never_goes_inside_it() {
    let dir = tmp("overlap");
    let config = Config::at(dir.join("Settings place/magnetite"));
    assert!(config.overlaps(&dir.join("Settings place/magnetite")));
    assert!(config.overlaps(&dir.join("Settings place")), "holding it");
    assert!(config.overlaps(&dir.join("Settings place/magnetite/Inside")));
    assert!(!config.overlaps(&dir.join("Elsewhere/Magnetite")));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn only_magnetite_s_own_files_make_a_folder_from_before() {
    let root = tmp("kind-review");
    let odd = root.join("odd");
    fs::create_dir_all(odd.join("tasks.json")).unwrap();
    assert_eq!(kind(&odd).unwrap(), Kind::Other, "a folder called tasks.json isn't a tasks file");

    // Stopped after the notes moved, with only a set-aside settings file left.
    let resumed = root.join("resumed");
    write(&resumed.join("Notes database/a.md"), "a");
    write(&resumed.join("settings.json.corrupt-20261201"), "broken");
    assert_eq!(kind(&resumed).unwrap(), Kind::Older);
    assert_eq!(prepare(&resumed, false), Ok(Prepared::Converted));
    assert_eq!(read(&resumed.join("Settings/settings.json.corrupt-20261201")), "broken");

    // Someone's own folders aren't Magnetite's, whatever they are called.
    let theirs = root.join("theirs");
    for file in ["notes/a.md", "tasks/b.md", "settings/c.md", "Notes/a.md"] {
        write(&theirs.join(file), "x");
    }
    assert_eq!(kind(&theirs).unwrap(), Kind::Other);

    // A folder with the new names that lost its marker keeps them, also
    // when an older version left a file at its top.
    for (names, layout) in [(["Notes", "Tasks", "Settings"], Layout::Capitals), (["notes", "tasks", "settings"], Layout::Lowercase)] {
        let lost = root.join(format!("{layout:?}"));
        write(&lost.join(names[0]).join("a.md"), "a");
        write(&lost.join(names[1]).join("tasks.json"), "{}");
        assert_eq!(kind(&lost).unwrap(), Kind::Magnetite);
        write(&lost.join("settings.json"), "{}");
        assert_eq!(kind(&lost).unwrap(), Kind::Older);
        assert_eq!(prepare(&lost, false), Ok(Prepared::Converted));
        assert_eq!(Layout::of(&lost), layout);
        assert_eq!(read(&lost.join(names[0]).join("a.md")), "a");
        assert!(lost.join(names[2]).join("settings.json").is_file() && !lost.join("Notes database").exists());
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_exports_folder_gives_up_only_the_exports_magnetite_wrote() {
    let root = tmp("exports-shared");
    older_folder(&root);
    write(&root.join("exports/Invoices/2025.pdf"), "pdf");
    write(&root.join("exports/notes.txt"), "mine");
    // Named like an export, but another app made it.
    let theirs = "BEGIN:VCALENDAR\r\nPRODID:-//Google Inc//Google Calendar 70.9054//EN\r\n";
    write(&root.join("exports/Travel 2026-12-01.ics"), theirs);
    write(&root.join("export-plan.md"), "someone else's");
    // A link with an export's name is someone's own, not an export.
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("export-plan.md"), root.join("export-2026-11-30.md")).unwrap();
    convert_in_place(&root).unwrap();
    assert_laid_out(&root);
    assert_eq!(read(&root.join("exports/Invoices/2025.pdf")), "pdf");
    assert_eq!(read(&root.join("exports/notes.txt")), "mine");
    assert_eq!(read(&root.join("exports/Travel 2026-12-01.ics")), theirs);
    // On a drive that ignores letter case, `exports` is `Exports`.
    let one_folder = same_entry(&root.join("exports"), &root.join(EXPORTS_DIR));
    assert!(one_folder || !root.join("Exports/Travel 2026-12-01.ics").exists());
    assert_eq!(read(&root.join("export-plan.md")), "someone else's");
    #[cfg(unix)]
    assert!(fs::symlink_metadata(root.join("export-2026-11-30.md")).is_ok() && !root.join("Exports/export-2026-11-30.md").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn two_files_for_one_place_are_refused_before_anything_is_copied() {
    let root = tmp("collide");
    let (old, new) = (root.join("Tempo"), root.join("Magnetite"));
    older_folder(&old);
    write(&old.join("exports/export-2026-12-01.md"), "the other one");
    for mode in [Mode::Copy, Mode::Move] {
        let plan = Plan { source: Source::Older(old.clone()), to: new.clone(), mode, moving: None };
        let e = transfer::copy(&plan, &Progress::default()).unwrap_err().message();
        assert!(e.contains("both"), "{e}");
        assert!(!new.exists());
    }
    assert_eq!(read(&old.join("export-2026-12-01.md")), "# Tasks\n");
    assert_eq!(read(&old.join("exports/export-2026-12-01.md")), "the other one");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_folder_brought_in_part_way_through_reorganizing_comes_whole() {
    let root = tmp("bring-partial");
    let (old, new) = (root.join("Tempo"), root.join("Magnetite"));
    older_folder(&old);
    fs::create_dir_all(old.join("Tasks")).unwrap();
    fs::rename(old.join("tasks.json"), old.join("Tasks/tasks.json")).unwrap();
    fs::rename(old.join("notes"), old.join("Notes database")).unwrap();
    assert_eq!(kind(&old).unwrap(), Kind::Older);
    let found = find_older_in(None, [old.clone()].into_iter());
    assert_eq!((found[0].notes, found[0].tasks), (1, 2), "counted where they are now");
    let plan = Plan { source: Source::Older(old.clone()), to: new.clone(), mode: Mode::Move, moving: None };
    let copied = transfer::copy(&plan, &Progress::default()).unwrap();
    assert_laid_out(&new);
    assert!(transfer::remove_originals(&copied, &Progress::default()).unwrap().is_empty());
    assert!(!old.join("Tasks/tasks.json").exists() && !old.join("Notes database").exists());
    assert_eq!(read(&old.join("holiday.jpg")), "jpeg");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_original_goes_only_while_it_holds_exactly_what_was_copied() {
    let root = tmp("remove-check");
    let (from, to) = (root.join("Magnetite"), root.join("Elsewhere/Magnetite"));
    magnetite_folder(&from);
    fs::create_dir_all(root.join("Elsewhere")).unwrap();
    let plan = Plan { source: Source::Folder(from.clone()), to: to.clone(), mode: Mode::Move, moving: None };
    // Another drive in effect: copied, not renamed.
    let copied = transfer::copy(&Plan { mode: Mode::Copy, ..plan.clone() }, &Progress::default()).unwrap();

    // Same size and date, other bytes (a sync tool that keeps dates).
    let essay = from.join("Notes/School/Essay.md");
    let when = fs::metadata(&essay).unwrap().modified().unwrap();
    fs::write(&essay, "# Eszay\n").unwrap();
    fs::File::options().write(true).open(&essay).unwrap().set_modified(when).unwrap();
    // Something new in a folder that was copied.
    write(&from.join("Tasks/notes-for-later.txt"), "new");
    #[cfg(unix)]
    {
        let link = from.join("Notes/Link.md");
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("Empty folder/.keep", &link).unwrap();
    }
    let kept = transfer::remove_originals(&copied, &Progress::default()).unwrap();
    assert!(kept.contains(&essay), "{kept:?}");
    assert!(kept.contains(&from.join("Tasks")), "the folder with something new says so: {kept:?}");
    #[cfg(unix)]
    assert!(kept.contains(&from.join("Notes/Link.md")), "a link that leads elsewhere now stays: {kept:?}");
    assert_eq!(read(&essay), "# Eszay\n");
    assert_eq!(read(&from.join("Tasks/notes-for-later.txt")), "new");
    assert!(!from.join("Settings/settings.json").exists(), "what was copied as it is goes");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_destination_another_window_holds_is_left_alone() {
    let root = tmp("held-destination");
    let from = root.join("Magnetite");
    magnetite_folder(&from);
    let held = root.join("Held");
    fs::create_dir(&held).unwrap();
    let lock = storage::lock_data_dir(&held).unwrap();
    let plan = Plan { source: Source::Folder(from.clone()), to: held.clone(), mode: Mode::Copy, moving: None };
    assert!(transfer::copy(&plan, &Progress::default()).unwrap_err().message().contains("another Magnetite window"));
    assert!(transfer::make_new(&held).unwrap_err().message().contains("another Magnetite window"));
    assert_eq!(names(&held), [LOCK_FILE], "its lock is still there");
    drop(lock);
    transfer::make_new(&held).unwrap();
    assert_eq!(kind(&held).unwrap(), Kind::Magnetite);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_new_folder_appears_whole_or_not_at_all() {
    let root = tmp("make-new");
    let new = root.join("Magnetite");
    transfer::make_new(&new).unwrap();
    assert_eq!(names(&new), [MARKER, "Archive", "Calendar", "Exports", "Notes", "Settings", "Tasks"]);
    assert!(transfer::make_new(&new).unwrap_err().message().contains("already"));
    assert!(transfer::make_new(&root.join("missing/Magnetite")).is_err());
    assert_eq!(names(&root), ["Magnetite"], "nothing unfinished is left beside it");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_stop_asked_for_before_a_rename_is_honoured() {
    let root = tmp("stop-rename");
    let (from, to) = (root.join("Magnetite"), root.join("Moved"));
    magnetite_folder(&from);
    let progress = Progress::default();
    progress.stop();
    let plan = Plan { source: Source::Folder(from.clone()), to: to.clone(), mode: Mode::Move, moving: None };
    assert_eq!(transfer::copy(&plan, &progress).unwrap_err(), Failure::Stopped);
    assert!(from.join(MARKER).exists() && !to.exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_count_that_couldn_t_finish_says_so() {
    let found = |notes, tasks, counted| Found { folder: PathBuf::new(), notes, tasks, changed: None, temporary: false, chosen: false, counted };
    assert_eq!(found(3, 1, true).summary(), "3 notes and 1 task");
    assert_eq!(found(3, 1, false).summary(), "At least 3 notes and 1 task");
    assert_eq!(found(0, 0, false).summary(), "Couldn't count what's in it");
    assert_eq!(found(0, 0, true).summary(), "No notes or tasks");
}

#[cfg(unix)]
#[test]
fn a_link_chosen_as_the_folder_stands_for_the_folder_it_leads_to() {
    let Some(place) = lasting("check-link") else { return };
    let real = place.join("Real");
    init(&real).unwrap();
    std::os::unix::fs::symlink(&real, place.join("Shortcut")).unwrap();
    assert_eq!(check(&place, "Shortcut", None), Ok(Target::Existing(real.clone())));
    std::os::unix::fs::symlink(place.join("Nowhere"), place.join("Broken")).unwrap();
    assert!(check(&place, "Broken", None).unwrap_err().contains("isn't there"));
    fs::remove_dir_all(place).unwrap();
}

// ---------------------------------------------------------------------------
// Found in the second review
// ---------------------------------------------------------------------------

#[test]
fn a_move_never_replaces_the_note_of_another_window_s_move() {
    let Some(place) = lasting("note-other") else { return };
    let config = Config::at(place.join("config"));
    let note = place.join("config").join("data-folder-moving.txt");
    let (a, b) = (place.join("A"), place.join("B"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    config.save(&b).unwrap();
    // The window on B is moving it, and holds it.
    let held = storage::lock_data_dir(&b).unwrap();
    config.begin_move(&b, &place.join("B2")).unwrap();
    // The window on A may not replace that note.
    assert_eq!(config.begin_move(&a, &place.join("A2")).unwrap_err().kind(), io::ErrorKind::WouldBlock);
    assert_eq!(read_paths(&note).unwrap()[..2], [b.clone(), place.join("B2")]);
    // B's window let go without moving: that note is out of date now.
    drop(held);
    config.begin_move(&a, &place.join("A2")).unwrap();
    assert_eq!(read_paths(&note).unwrap()[..2], [a.clone(), place.join("A2")]);

    // The saved folder can't be read for now: the note may be all that
    // says where the folder went, so it stays.
    config.save(&a).unwrap();
    let location = place.join("config").join("data-folder.txt");
    fs::remove_file(&location).unwrap();
    fs::create_dir(&location).unwrap();
    config.recover_move();
    assert!(note.exists());
    fs::remove_dir(&location).unwrap();
    config.save(&a).unwrap();
    config.recover_move();
    assert!(!note.exists(), "readable again, and A was never moved");

    // The other way round: B is saved, and a window on A (opened with Find
    // it, say) is moving A. A move of B waits, before A's rename and after.
    config.save(&b).unwrap();
    let held = storage::lock_data_dir(&a).unwrap();
    let a2 = place.join("A2");
    config.begin_move(&a, &a2).unwrap();
    assert_eq!(config.begin_move(&b, &place.join("B2")).unwrap_err().kind(), io::ErrorKind::WouldBlock);
    if cfg!(windows) {
        // A folder with an open file in it isn't renamed there: the move
        // copies it instead.
        assert!(fs::rename(&a, &a2).is_err());
        drop(held);
        fs::remove_dir_all(place).unwrap();
        return;
    }
    fs::rename(&a, &a2).unwrap();
    assert_eq!(config.begin_move(&b, &place.join("B2")).unwrap_err().kind(), io::ErrorKind::WouldBlock);
    config.recover_move();
    assert_eq!(read_paths(&note).unwrap()[..2], [a.clone(), a2.clone()], "kept while A's window moves it");
    // The window opens A2 on the lock it already holds, never letting go
    // on the way.
    let held = storage::keep_lock(held, &a2).expect("the renamed folder's lock is the lock there");
    assert!(storage::is_held(&a2));
    assert_eq!(config.begin_move(&b, &place.join("B2")).unwrap_err().kind(), io::ErrorKind::WouldBlock);
    // That window is gone: the note is out of date, and B's move goes ahead.
    drop(held);
    config.begin_move(&b, &place.join("B2")).unwrap();
    assert_eq!(read_paths(&note).unwrap()[..2], [b.clone(), place.join("B2")]);
    fs::remove_dir_all(place).unwrap();
}

#[test]
fn a_reorganization_goes_only_into_real_folders_and_finishes_what_it_began() {
    // A layout folder that is a link would take files out of the folder.
    #[cfg(unix)]
    {
        let root = tmp("convert-link");
        let elsewhere = tmp("convert-link-elsewhere");
        older_folder(&root);
        std::os::unix::fs::symlink(&elsewhere, root.join("Settings")).unwrap();
        let e = convert_in_place(&root).unwrap_err();
        assert!(e.to_string().contains("link"), "{e}");
        assert_eq!(read(&root.join("settings.json")), r#"{"theme": "Light"}"#);
        assert!(names(&elsewhere).is_empty());
        assert!(root.join("notes").is_dir(), "nothing moved");
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(elsewhere).unwrap();
    }

    // Stopped after the notes went, with only an export left to move.
    let root = tmp("convert-mark");
    write(&root.join("notes/A.md"), "a");
    write(&root.join("export-2026-12-01.md"), "# Tasks\n");
    write(&root.join(CONVERTING), "");
    fs::rename(root.join("notes"), root.join(NOTES_DIR)).unwrap();
    assert_eq!(kind(&root).unwrap(), Kind::Older, "still a folder from before");
    convert_in_place(&root).unwrap();
    assert_eq!(read(&root.join("Exports/export-2026-12-01.md")), "# Tasks\n");
    assert!(!root.join(CONVERTING).exists());
    assert_eq!(kind(&root).unwrap(), Kind::Magnetite);
    fs::remove_dir_all(root).unwrap();

    // Calendars were only ever exported into the exports folder: one at the
    // top is someone else's.
    let root = tmp("convert-ics");
    older_folder(&root);
    write(&root.join("Travel 2026-12-01.ics"), "BEGIN:VCALENDAR\n");
    convert_in_place(&root).unwrap();
    assert_laid_out(&root);
    assert_eq!(read(&root.join("Travel 2026-12-01.ics")), "BEGIN:VCALENDAR\n");
    assert!(!root.join("Exports/Travel 2026-12-01.ics").exists());
    fs::remove_dir_all(root).unwrap();

    // Stopped after only a calendar went: still a reorganization to finish.
    let root = tmp("convert-calendar");
    write(&root.join("Calendar/calendar.json"), "{}");
    write(&root.join("export-2026-12-01.md"), "# Tasks\n");
    assert_eq!(kind(&root).unwrap(), Kind::Other, "without the mark, that is no folder from before");
    write(&root.join(CONVERTING), "");
    assert_eq!(kind(&root).unwrap(), Kind::Older);
    convert_in_place(&root).unwrap();
    assert_eq!(read(&root.join("Exports/export-2026-12-01.md")), "# Tasks\n");
    assert_eq!(read(&root.join("Calendar/calendar.json")), "{}");
    assert_eq!(kind(&root).unwrap(), Kind::Magnetite);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn stop_and_putting_the_copy_in_place_never_both_win() {
    let progress = Progress::default();
    assert!(progress.stop());
    assert!(!progress.commit(), "a stop asked for first wins");
    let progress = Progress::default();
    assert!(progress.commit());
    assert!(!progress.stop(), "too late once the copy is going in");
    assert!(!progress.stopping() && !progress.can_stop());

    // An empty folder chosen for the copy stays if the copy stops.
    let root = tmp("stop-empty");
    let (from, to) = (root.join("Magnetite"), root.join("Chosen"));
    magnetite_folder(&from);
    fs::create_dir(&to).unwrap();
    let progress = Progress::default();
    progress.stop();
    let plan = Plan { source: Source::Folder(from.clone()), to: to.clone(), mode: Mode::Copy, moving: None };
    assert_eq!(transfer::copy(&plan, &progress).unwrap_err(), Failure::Stopped);
    assert!(to.is_dir());
    assert_eq!(fs::read_dir(&to).unwrap().count(), 0, "nothing is left in it, not even a lock file");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn what_changes_or_arrives_in_the_old_folder_during_a_move_stays_and_is_named() {
    let root = tmp("arrive");
    let (from, to) = (root.join("Magnetite"), root.join("Elsewhere/Magnetite"));
    magnetite_folder(&from);
    fs::create_dir_all(root.join("Elsewhere")).unwrap();
    let copied = transfer::copy(&Plan { source: Source::Folder(from.clone()), to, mode: Mode::Copy, moving: None }, &Progress::default()).unwrap();
    // New, right in the old folder (a sync app, say), and a file changed.
    write(&from.join("Draft.md"), "new");
    let settings = from.join("Settings/settings.json");
    write(&settings, r#"{"changed": true}"#);
    let kept = transfer::remove_originals(&copied, &Progress::default()).unwrap();
    assert!(kept.contains(&from.join("Draft.md")), "{kept:?}");
    assert!(kept.contains(&settings), "{kept:?}");
    // The changed file is back at its own name; nothing is left set aside.
    assert_eq!(read(&settings), r#"{"changed": true}"#);
    let mut stack = vec![from.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            assert!(!entry.file_name().to_string_lossy().contains(".magnetite-removing-"), "{}", entry.path().display());
            if entry.file_type().unwrap().is_dir() {
                stack.push(entry.path());
            }
        }
    }
    // The running window's own files aren't news.
    assert!(!kept.iter().any(|k| k.ends_with(LOCK_FILE) || k.ends_with(crate::mcp::bridge::ENDPOINT_FILE)), "{kept:?}");
    fs::remove_dir_all(root).unwrap();
}

// ---------------------------------------------------------------------------
// Found in the third review
// ---------------------------------------------------------------------------

#[test]
fn a_lock_file_this_launch_made_is_no_sign_of_a_folder_from_before() {
    let root = tmp("own-lock");
    // Named with --data-dir: someone's folder with a notes folder in it.
    write(&root.join("notes/mine.md"), "mine");
    let (lock, made) = storage::lock_data_dir_made(&root).unwrap();
    assert!(made);
    assert_eq!(prepare_locked(&root, true, made), Ok(Prepared::Ready), "taken as it is");
    assert_eq!(read(&root.join("notes/mine.md")), "mine", "its notes folder isn't moved");
    drop(lock);
    // A lock file that was there before (Magnetite 0.2 left it) is one.
    let old = tmp("old-lock");
    write(&old.join("notes/Essay.md"), "# Essay\n");
    write(&old.join(LOCK_FILE), "");
    let (lock, made) = storage::lock_data_dir_made(&old).unwrap();
    assert!(!made);
    assert_eq!(prepare_locked(&old, false, made), Ok(Prepared::Converted));
    assert_eq!(read(&old.join("Notes database/Essay.md")), "# Essay\n");
    drop(lock);
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(old).unwrap();
}

#[test]
fn a_document_named_like_unfinished_work_is_still_copied() {
    let root = tmp("unfinished-names");
    let (from, to) = (root.join("Magnetite"), root.join("Copy"));
    magnetite_folder(&from);
    write(&from.join("Notes/draft.magnetite-copy-ideas.md"), "a note");
    write(&from.join("Notes/.magnetite-plan.tmp"), "an attachment");
    // What a crash leaves: a copy's hidden folder and a save's temp file.
    write(&from.join("Notes/.Old.magnetite-copy-12-0/x.md"), "half a copy");
    write(&from.join(MOVED_FILE), "a move's mark");
    let plan = Plan { source: Source::Folder(from.clone()), to: to.clone(), mode: Mode::Copy, moving: None };
    transfer::copy(&plan, &Progress::default()).unwrap();
    assert_eq!(read(&to.join("Notes/draft.magnetite-copy-ideas.md")), "a note");
    assert_eq!(read(&to.join("Notes/.magnetite-plan.tmp")), "an attachment");
    assert!(!to.join("Notes/.Old.magnetite-copy-12-0").exists());
    assert!(!to.join("Tasks/.magnetite-123-0.tmp").exists());
    assert!(!to.join(MOVED_FILE).exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_move_marks_the_folder_it_makes() {
    let root = tmp("mark");
    let (from, to) = (root.join("Magnetite"), root.join("Moved"));
    magnetite_folder(&from);
    // One rename.
    let plan = Plan { source: Source::Folder(from.clone()), to: to.clone(), mode: Mode::Move, moving: Some("m1".into()) };
    assert!(transfer::copy(&plan, &Progress::default()).unwrap().renamed);
    assert_eq!(read(&to.join(MOVED_FILE)), "m1");
    // Copied: the mark goes in before the folder appears, and the copy's
    // own mark is gone once it is in place.
    let copy = root.join("Copy");
    let plan = Plan { source: Source::Folder(to.clone()), to: copy.clone(), mode: Mode::Copy, moving: Some("m2".into()) };
    let copied = transfer::copy(&plan, &Progress::default()).unwrap();
    assert!(!copied.unconfirmed);
    assert_eq!(read(&copy.join(MOVED_FILE)), "m2");
    assert!(!copy.join(STAGING_MARK).exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn originals_go_only_while_the_new_folder_is_the_copy() {
    let root = tmp("made");
    let (from, to) = (root.join("Magnetite"), root.join("Elsewhere/Magnetite"));
    magnetite_folder(&from);
    fs::create_dir_all(root.join("Elsewhere")).unwrap();
    let plan = Plan { source: Source::Folder(from.clone()), to: to.clone(), mode: Mode::Copy, moving: None };
    let copied = transfer::copy(&plan, &Progress::default()).unwrap();
    assert!(copied.made.as_ref().is_some_and(|made| made.is_at(&to)));
    // A sync app moved the copy aside and put an empty folder there.
    fs::rename(&to, root.join("Elsewhere/Aside")).unwrap();
    init(&to).unwrap();
    assert!(!copied.made.as_ref().is_some_and(|made| made.is_at(&to)));
    assert!(transfer::remove_originals(&copied, &Progress::default()).is_err());
    assert_eq!(read(&from.join("Notes/School/Essay.md")), "# Essay\n", "nothing was removed");
    // Back: an original whose copy was deleted meanwhile stays.
    fs::remove_dir_all(&to).unwrap();
    fs::rename(root.join("Elsewhere/Aside"), &to).unwrap();
    fs::remove_file(to.join("Notes/School/Essay.md")).unwrap();
    let kept = transfer::remove_originals(&copied, &Progress::default()).unwrap();
    assert!(kept.contains(&from.join("Notes/School/Essay.md")), "{kept:?}");
    assert_eq!(read(&from.join("Notes/School/Essay.md")), "# Essay\n");
    assert!(!from.join("Tasks/tasks.json").exists(), "the rest went");
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn a_copied_link_leads_where_its_original_did() {
    let top = tmp("links");
    copies_links(&top.join("Direct"));
    // Named through a link, as macOS names its temporary folder.
    fs::create_dir(top.join("Real")).unwrap();
    std::os::unix::fs::symlink("Real", top.join("Alias")).unwrap();
    copies_links(&top.join("Alias/Place"));
    fs::remove_dir_all(top).unwrap();
}

#[cfg(unix)]
fn copies_links(root: &Path) {
    let (old, new) = (root.join("Tempo"), root.join("Magnetite"));
    // Magnetite 0.2's tasks, kept elsewhere in the folder through a link.
    write(&old.join("data/tasks.json"), r#"{"tasks": []}"#);
    std::os::unix::fs::symlink("data/tasks.json", old.join("tasks.json")).unwrap();
    write(&old.join("notes/School/Essay.md"), "# Essay\n");
    std::os::unix::fs::symlink("School/Essay.md", old.join("notes/Link.md")).unwrap();
    std::os::unix::fs::symlink("../tasks.json", old.join("notes/Tasks link.json")).unwrap();
    write(&root.join("Shared/x.md"), "shared");
    std::os::unix::fs::symlink("../../../Shared/x.md", old.join("notes/School/Shared.md")).unwrap();
    let plan = Plan { source: Source::Older(old.clone()), to: new.clone(), mode: Mode::Copy, moving: None };
    transfer::copy(&plan, &Progress::default()).unwrap();
    // Not copied itself: led to where it is, by its full path.
    assert_eq!(fs::read_link(new.join("Tasks/tasks.json")).unwrap(), old.join("data/tasks.json"));
    assert_eq!(read(&new.join("Tasks/tasks.json")), r#"{"tasks": []}"#);
    // Within what is copied: the same words where they still fit...
    assert_eq!(fs::read_link(new.join("Notes database/Link.md")).unwrap(), Path::new("School/Essay.md"));
    // ...else the way to the copy from where the link is now.
    assert_eq!(fs::read_link(new.join("Notes database/Tasks link.json")).unwrap(), Path::new("../Tasks/tasks.json"));
    // A way up is looked up on the drive, so this path has no links in it.
    let shared = fs::canonicalize(root).unwrap().join("Shared/x.md");
    assert_eq!(fs::read_link(new.join("Notes database/School/Shared.md")).unwrap(), shared);
    assert_eq!(read(&new.join("Notes database/School/Shared.md")), "shared");
}

#[test]
fn a_file_in_the_way_of_the_layout_stops_reorganizing_before_anything_moves() {
    let root = tmp("in-the-way");
    older_folder(&root);
    // A layout folder the folder from before doesn't have (`exports` would
    // be `Exports` on a drive that ignores letter case).
    write(&root.join(TASKS_DIR), "a file, not a folder");
    let e = convert_in_place(&root).unwrap_err();
    assert!(e.to_string().contains("isn't a folder"), "{e}");
    assert!(root.join("tasks.json").is_file(), "nothing moved");
    assert!(!root.join(CONVERTING).exists());
    fs::remove_dir_all(root).unwrap();
}

// ---------------------------------------------------------------------------
// Found in the fourth review
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn a_link_that_would_lead_nowhere_in_its_new_folder_stops_reorganizing_first() {
    let root = tmp("relative-link");
    older_folder(&root);
    fs::remove_file(root.join("tasks.json")).unwrap();
    write(&root.join("data/tasks.json"), r#"{"tasks": []}"#);
    std::os::unix::fs::symlink("data/tasks.json", root.join("tasks.json")).unwrap();
    let e = convert_in_place(&root).unwrap_err();
    assert!(e.to_string().contains("would lead nowhere"), "{e}");
    assert!(root.join("notes/School/Essay.md").is_file(), "nothing moved");
    assert!(!root.join(CONVERTING).exists());
    // By its full path, it leads to the same file from anywhere.
    fs::remove_file(root.join("tasks.json")).unwrap();
    std::os::unix::fs::symlink(root.join("data/tasks.json"), root.join("tasks.json")).unwrap();
    convert_in_place(&root).unwrap();
    assert_eq!(read(&root.join("Tasks/tasks.json")), r#"{"tasks": []}"#);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_original_stays_when_its_copy_isn_t_what_was_copied_anymore() {
    let root = tmp("copy-changed");
    let (from, to) = (root.join("Magnetite"), root.join("Elsewhere/Magnetite"));
    magnetite_folder(&from);
    write(&from.join(SETTINGS_DIR).join(crate::storage::SETTINGS_FILE), r#"{"theme": "Light"}"#);
    fs::create_dir_all(root.join("Elsewhere")).unwrap();
    // Copied, as a move to another drive is (one on this drive is renamed).
    let plan = Plan { source: Source::Folder(from.clone()), to: to.clone(), mode: Mode::Copy, moving: None };
    let copied = transfer::copy(&plan, &Progress::default()).unwrap();
    // A sync app put another file at the copy's name; the new folder was
    // given its look, as it is before the originals go.
    write(&to.join("Notes/School/Essay.md"), "# Someone else's\n");
    write(&to.join(SETTINGS_DIR).join(crate::storage::SETTINGS_FILE), r#"{"theme": "Dark"}"#);
    let kept = transfer::remove_originals(&copied, &Progress::default()).unwrap();
    assert!(kept.contains(&from.join("Notes/School/Essay.md")), "{kept:?}");
    assert_eq!(read(&from.join("Notes/School/Essay.md")), "# Essay\n");
    assert!(!from.join(SETTINGS_DIR).join(crate::storage::SETTINGS_FILE).exists(), "the settings went");
    assert!(!from.join("Tasks/tasks.json").exists(), "the rest went");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_new_folder_opens_only_while_it_is_the_one_made() {
    let root = tmp("fresh");
    let to = root.join("Magnetite");
    let made = transfer::make_new(&to).unwrap();
    assert!(made.is_at(&to));
    assert!(!to.join(STAGING_MARK).exists());
    // A sync app put another Magnetite folder at its name.
    fs::rename(&to, root.join("Aside")).unwrap();
    init(&to).unwrap();
    assert!(!made.is_at(&to));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_copied_workspace_resumes_without_the_original_folder() {
    use crate::model::{At, StartSection};
    use crate::state::{AppState, Section, Selection};
    use crate::storage::Storage;
    let base = tmp("portable");
    let (from, to) = (base.join("Original"), base.join("Copy"));
    init(&from).unwrap();
    let mut app = AppState::new(Storage::new(from.clone()));
    app.settings.startup_section = StartSection::Last.id().into();
    app.settings.zoom = 1.25;
    let list = app.store.add_list("Study", None);
    let id = app.store.add_task(list, "Prepare");
    app.selection = Selection::List(list);
    app.select_task(id);
    app.cal.selected_day = Some(app.today);
    let calendar = app.events.add_calendar("Lectures", [80, 120, 130]);
    let event = app.events.insert(crate::events::Event::new(calendar, "Review", app.now, app.now + chrono::Duration::hours(1)));
    let note = app.notes.create_file("Study", "Lab", "TXT", "First\r\n").unwrap();
    app.notes.create_file("Study", "Chart", "md", "![plot](Chart.assets/plot.png)\n").unwrap();
    let image = crate::notes::images::test_png(1);
    let assets = app.notes.root.join("Study/Chart.assets");
    fs::create_dir(&assets).unwrap();
    fs::write(assets.join("plot.png"), &image).unwrap();
    app.notes.create_file("Study", "Discard", "txt", "kept in trash").unwrap();
    app.notes.trash("Study/Discard.txt").unwrap();
    app.notes.order.place("Study", &["Chart.md", "Lab.TXT"], "Lab.TXT", At::Start);
    app.store.task_mut(id).unwrap().note = Some(note.clone());
    app.plan.plan(app.store.task(id).unwrap(), app.today, None);
    assert!(app.open_note(&note));
    assert!(app.save_all());
    app.notes.rewrite(&note, |_| Some("First\r\nSecond\r\n".into())).unwrap();
    let day = app.today;
    drop(app);

    transfer::copy(&Plan { source: Source::Folder(from.clone()), to: to.clone(), mode: Mode::Copy, moving: None }, &Progress::default()).unwrap();
    fs::rename(&from, base.join("Offline")).unwrap();
    let mut copy = AppState::new(Storage::new(to.clone()));
    assert_eq!(copy.section, Section::Notes);
    assert_eq!(copy.open_note.as_ref().unwrap().text, "First\r\nSecond\r\n");
    assert_eq!(copy.open_note.as_ref().unwrap().rel, note);
    assert_eq!(copy.settings.zoom, 1.25);
    assert_eq!(copy.selection, Selection::List(list));
    assert_eq!(copy.selected_task, Some(id));
    assert_eq!(copy.store.task(id).unwrap().note.as_ref(), Some(&note));
    assert_eq!(copy.plan.day(day)[0].task, id);
    assert_eq!(copy.events.event(event).unwrap().title, "Review");
    assert_eq!(copy.cal.selected_day, Some(day));
    assert_eq!(copy.notes.order.rank("Study", "Lab.TXT"), Some(0));
    let versions = copy.notes.versions(&note).unwrap();
    assert_eq!(copy.notes.read_version(&note, &versions[0]).unwrap(), b"First\r\n");
    assert_eq!(fs::read(copy.notes.root.join("Study/Chart.assets/plot.png")).unwrap(), image);
    assert_eq!(copy.notes.restore(&copy.notes.trash_items()[0].0).unwrap(), "Study/Discard.txt");
    drop(copy);
    fs::remove_file(to.join("Notes").join(&note)).unwrap();
    assert!(AppState::new(Storage::new(to)).open_note.is_none());
    fs::remove_dir_all(base).unwrap();
}
