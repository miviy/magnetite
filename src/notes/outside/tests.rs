//! Documents from other folders: where a file belongs, and saving one that
//! writes that file and nothing else.

use std::fs;
use std::path::{Path, PathBuf};

use super::*;

/// A scratch folder in the system's temporary folder, links resolved.
fn tmp(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("magnetite-outside-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    fs::canonicalize(&p).unwrap()
}

/// The names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

fn open(path: &Path) -> OutsideDoc {
    OutsideDoc::open(path.to_path_buf()).unwrap()
}

/// Type `text` at the end, as the editor would.
fn edit(doc: &mut OutsideDoc, text: &str) {
    doc.note.text.push_str(text);
    doc.note.last_edit = Some(std::time::Instant::now());
}

/// Permission checks don't apply to the superuser (containers often run
/// tests as root): tests of read-only files skip there.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn superuser() -> bool {
    // SAFETY: geteuid has no preconditions and can't fail.
    unsafe { libc::geteuid() == 0 }
}

#[test]
fn files_in_the_notes_database_open_as_notes_and_magnetite_files_are_refused() {
    let base = tmp("place");
    let data = base.join("Magnetite");
    let notes = data.join("Notes database");
    fs::create_dir_all(notes.join("CS 101/.history/Intro")).unwrap();
    fs::create_dir_all(data.join("Tasks")).unwrap();
    fs::write(notes.join("CS 101/Intro.md"), "# Intro").unwrap();
    fs::write(notes.join("CS 101/.history/Intro/1.md"), "old").unwrap();
    fs::write(data.join("Tasks/tasks.json"), "{}").unwrap();
    fs::write(base.join("Report.md"), "report").unwrap();

    assert_eq!(place(&notes.join("CS 101/Intro.md"), &data, &notes), Ok(Place::Note("CS 101/Intro.md".into())));
    // A path spelled with `..` is resolved first.
    let roundabout = notes.join("CS 101/../CS 101/Intro.md");
    assert_eq!(place(&roundabout, &data, &notes), Ok(Place::Note("CS 101/Intro.md".into())));
    assert!(place(&notes.join("CS 101/.history/Intro/1.md"), &data, &notes).unwrap_err().contains("kept by Magnetite"));
    assert!(place(&data.join("Tasks/tasks.json"), &data, &notes).unwrap_err().contains("Magnetite\u{2019}s own files"));
    assert_eq!(place(&base.join("Report.md"), &data, &notes), Ok(Place::Outside(base.join("Report.md"))));
    assert!(place(&base.join("Gone.md"), &data, &notes).unwrap_err().contains("isn\u{2019}t there anymore"));
    fs::remove_dir_all(base).unwrap();
}

#[cfg(unix)]
#[test]
fn a_link_is_followed_to_the_file_it_names() {
    let base = tmp("link");
    let data = base.join("Magnetite");
    let notes = data.join("Notes database");
    fs::create_dir_all(&notes).unwrap();
    fs::write(notes.join("Real.md"), "real").unwrap();
    fs::write(base.join("Elsewhere.md"), "elsewhere").unwrap();
    std::os::unix::fs::symlink(notes.join("Real.md"), base.join("To note.md")).unwrap();
    std::os::unix::fs::symlink(base.join("Elsewhere.md"), base.join("To elsewhere.md")).unwrap();
    std::os::unix::fs::symlink(data.join("Tasks"), base.join("Tasks link")).unwrap();

    // Through a link, a note is still a note, and a file outside is
    // written at its real place (the link stays a link).
    assert_eq!(place(&base.join("To note.md"), &data, &notes), Ok(Place::Note("Real.md".into())));
    let Ok(Place::Outside(real)) = place(&base.join("To elsewhere.md"), &data, &notes) else { panic!() };
    assert_eq!(real, base.join("Elsewhere.md"));
    let mut doc = open(&real);
    edit(&mut doc, " and more");
    assert_eq!(doc.save().unwrap(), Saved::Written);
    assert_eq!(fs::read_to_string(base.join("Elsewhere.md")).unwrap(), "elsewhere and more");
    assert!(fs::symlink_metadata(base.join("To elsewhere.md")).unwrap().file_type().is_symlink());
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn saving_writes_the_file_and_nothing_beside_it() {
    let dir = tmp("save");
    fs::write(dir.join("Report.md"), "# Report\n").unwrap();
    let mut doc = open(&dir.join("Report.md"));
    assert_eq!(doc.label(), "Report");
    assert_eq!(doc.format(), Format::Markdown);
    assert_eq!(doc.save().unwrap(), Saved::Nothing);
    edit(&mut doc, "More.\n");
    assert!(doc.is_dirty());
    assert_eq!(doc.save().unwrap(), Saved::Written);
    assert!(!doc.is_dirty());
    assert_eq!(doc.note.last_edit, None);
    assert_eq!(fs::read_to_string(dir.join("Report.md")).unwrap(), "# Report\nMore.\n");
    // No version, backup or temporary file.
    assert_eq!(names(&dir), ["Report.md"]);
    // Saving again with nothing new writes nothing.
    let before = fs::metadata(dir.join("Report.md")).unwrap().modified().unwrap();
    assert_eq!(doc.save().unwrap(), Saved::Nothing);
    assert_eq!(fs::metadata(dir.join("Report.md")).unwrap().modified().unwrap(), before);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_edit_from_another_app_is_never_overwritten_without_asking() {
    let dir = tmp("conflict");
    let file = dir.join("Plan.txt");
    fs::write(&file, "mine and theirs").unwrap();
    let mut doc = open(&file);
    edit(&mut doc, ", edited here");
    fs::write(&file, "edited elsewhere").unwrap();

    assert!(matches!(doc.save(), Err(SaveError::Changed)));
    assert!(doc.conflict.is_some());
    assert_eq!(fs::read_to_string(&file).unwrap(), "edited elsewhere");
    // The automatic save keeps waiting for the choice.
    assert!(matches!(doc.save(), Err(SaveError::Changed)));
    assert_eq!(names(&dir), ["Plan.txt"]);

    // Keep mine: this version replaces the other.
    assert_eq!(doc.keep_mine().unwrap(), Saved::Written);
    assert_eq!(doc.conflict, None);
    assert_eq!(fs::read_to_string(&file).unwrap(), "mine and theirs, edited here");

    // Use theirs: the file as it is now, edits dropped.
    edit(&mut doc, " again");
    fs::write(&file, "theirs again").unwrap();
    assert!(matches!(doc.save(), Err(SaveError::Changed)));
    doc.use_theirs().unwrap();
    assert_eq!(doc.note.text, "theirs again");
    assert!(!doc.is_dirty());
    assert_eq!(doc.conflict, None);
    assert_eq!(fs::read_to_string(&file).unwrap(), "theirs again");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn looking_at_the_disk_reloads_only_text_without_unsaved_edits() {
    let dir = tmp("check");
    let file = dir.join("todo.py");
    fs::write(&file, "print(1)\n").unwrap();
    let mut doc = open(&file);
    assert_eq!(doc.check_disk(true), Disk::Same);

    fs::write(&file, "print(2)\n").unwrap();
    assert_eq!(doc.check_disk(true), Disk::Reloaded);
    assert_eq!(doc.note.text, "print(2)\n");

    edit(&mut doc, "print(3)\n");
    fs::write(&file, "print(4)\n").unwrap();
    assert_eq!(doc.check_disk(true), Disk::Changed(true));
    assert_eq!(doc.check_disk(true), Disk::Changed(false));
    assert_eq!(doc.note.text, "print(2)\nprint(3)\n");
    assert!(matches!(doc.save(), Err(SaveError::Changed)));

    // Put back as it was saved here: the edits can be saved after all.
    fs::write(&file, "print(2)\n").unwrap();
    assert_eq!(doc.check_disk(true), Disk::Same);
    assert_eq!(doc.conflict, None);
    assert_eq!(doc.save().unwrap(), Saved::Written);
    assert_eq!(fs::read_to_string(&file).unwrap(), "print(2)\nprint(3)\n");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_deleted_file_is_saved_again_but_a_missing_folder_is_never_made() {
    let base = tmp("missing");
    let dir = base.join("USB stick");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("Essay.md");
    fs::write(&file, "draft").unwrap();
    let mut doc = open(&file);

    fs::remove_file(&file).unwrap();
    assert_eq!(doc.check_disk(false), Disk::Missing(true));
    assert_eq!(doc.check_disk(false), Disk::Missing(false));
    edit(&mut doc, " 2");
    assert_eq!(doc.save().unwrap(), Saved::Recreated);
    assert_eq!(fs::read_to_string(&file).unwrap(), "draft 2");
    assert!(!doc.missing);
    assert_eq!(names(&dir), ["Essay.md"]);

    // The whole folder is gone (a drive that was removed): nothing is made,
    // and the text stays unsaved.
    fs::remove_dir_all(&dir).unwrap();
    edit(&mut doc, " 3");
    let error = doc.save().unwrap_err();
    assert!(matches!(&error, SaveError::Io(e) if e.kind() == io::ErrorKind::NotFound), "{error:?}");
    assert_eq!(error.to_string(), "its folder isn\u{2019}t there anymore");
    assert!(doc.is_dirty());
    assert!(!dir.exists());
    assert!(matches!(doc.keep_mine(), Err(SaveError::Io(_))));
    assert!(!dir.exists());

    // Back again: the next save writes it.
    fs::create_dir_all(&dir).unwrap();
    assert_eq!(doc.save().unwrap(), Saved::Recreated);
    assert_eq!(fs::read_to_string(&file).unwrap(), "draft 2 3");
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn a_file_saved_again_does_not_replace_one_that_took_its_name() {
    let dir = tmp("taken");
    let file = dir.join("Notes.txt");
    fs::write(&file, "a").unwrap();
    let mut doc = open(&file);
    fs::remove_file(&file).unwrap();
    assert_eq!(doc.check_disk(false), Disk::Missing(true));
    // Another app puts a new file there before the save.
    fs::write(&file, "someone else's").unwrap();
    edit(&mut doc, "b");
    assert!(matches!(doc.save(), Err(SaveError::Changed)));
    assert_eq!(fs::read_to_string(&file).unwrap(), "someone else's");
    assert_eq!(names(&dir), ["Notes.txt"]);
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn saving_keeps_the_files_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tmp("mode");
    let file = dir.join("private.md");
    fs::write(&file, "secret").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let mut doc = open(&file);
    edit(&mut doc, "!");
    doc.save().unwrap();
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);

    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
    edit(&mut doc, "!");
    doc.save().unwrap();
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o640);

    // Deleted and saved again: as it was.
    fs::remove_file(&file).unwrap();
    assert_eq!(doc.check_disk(false), Disk::Missing(true));
    edit(&mut doc, "!");
    assert_eq!(doc.save().unwrap(), Saved::Recreated);
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o640);
    assert_eq!(fs::read_to_string(&file).unwrap(), "secret!!!");
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_file_with_another_hard_link_is_written_in_place() {
    let dir = tmp("hardlink");
    let file = dir.join("a.txt");
    fs::write(&file, "one").unwrap();
    fs::hard_link(&file, dir.join("b.txt")).unwrap();
    let mut doc = open(&file);
    edit(&mut doc, " two");
    doc.save().unwrap();
    // Both names still show the same file.
    assert_eq!(fs::read_to_string(dir.join("b.txt")).unwrap(), "one two");
    // Shorter text leaves nothing of the longer one behind.
    doc.note.text = "1".into();
    doc.note.last_edit = Some(std::time::Instant::now());
    doc.save().unwrap();
    assert_eq!(fs::read_to_string(dir.join("b.txt")).unwrap(), "1");
    assert_eq!(names(&dir), ["a.txt", "b.txt"]);
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn read_only_files_open_but_are_never_written() {
    use std::os::unix::fs::PermissionsExt;
    if superuser() {
        eprintln!("skipped: the superuser may write any file");
        return;
    }
    let dir = tmp("readonly");
    let file = dir.join("Syllabus.md");
    fs::write(&file, "fixed").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
    let mut doc = open(&file);
    assert_eq!(doc.locked, Some(Locked::ReadOnly));
    edit(&mut doc, " changed");
    assert!(matches!(doc.save(), Err(SaveError::Locked(Locked::ReadOnly))));
    assert!(matches!(doc.keep_mine(), Err(SaveError::Locked(Locked::ReadOnly))));
    assert_eq!(fs::read_to_string(&file).unwrap(), "fixed");
    assert_eq!(write_over(&file, b"x").unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(fs::read_to_string(&file).unwrap(), "fixed");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_file_in_a_folder_that_takes_no_new_files_is_written_in_place() {
    use std::os::unix::fs::PermissionsExt;
    if superuser() {
        eprintln!("skipped: the superuser may write any folder");
        return;
    }
    let dir = tmp("lockeddir");
    let file = dir.join("shared.txt");
    fs::write(&file, "before").unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    let mut doc = open(&file);
    assert_eq!(doc.locked, None);
    edit(&mut doc, " after");
    let saved = doc.save();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(saved.unwrap(), Saved::Written);
    assert_eq!(fs::read_to_string(&file).unwrap(), "before after");
    assert_eq!(names(&dir), ["shared.txt"]);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn text_that_isnt_utf8_opens_read_only() {
    let dir = tmp("latin1");
    let file = dir.join("old.txt");
    fs::write(&file, b"caf\xe9").unwrap();
    let mut doc = open(&file);
    assert_eq!(doc.locked, Some(Locked::Encoding));
    assert_eq!(doc.note.text, "caf\u{fffd}");
    edit(&mut doc, "!");
    assert!(matches!(doc.save(), Err(SaveError::Locked(Locked::Encoding))));
    assert_eq!(fs::read(&file).unwrap(), b"caf\xe9");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn files_that_cant_be_edited_are_refused_with_a_reason() {
    let dir = tmp("refuse");
    fs::write(dir.join("photo.md"), [0u8, 1, 2, 3]).unwrap();
    let big = vec![b'a'; MAX_EDIT_BYTES as usize + 1];
    fs::write(dir.join("huge.txt"), big).unwrap();
    fs::create_dir(dir.join("folder.md")).unwrap();
    assert!(OutsideDoc::open(dir.join("photo.md")).unwrap_err().contains("isn't a text file"));
    assert!(OutsideDoc::open(dir.join("huge.txt")).unwrap_err().contains("too large to edit here"));
    assert!(OutsideDoc::open(dir.join("folder.md")).is_err());
    assert!(OutsideDoc::open(dir.join("none.md")).unwrap_err().contains("isn\u{2019}t there anymore"));
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_fifo_is_refused_without_waiting_for_a_writer() {
    let dir = tmp("fifo");
    let fifo = dir.join("pipe.txt");
    let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    // SAFETY: a valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    assert!(OutsideDoc::open(fifo).is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_file_without_a_known_extension_is_edited_as_plain_text() {
    let dir = tmp("plain");
    fs::write(dir.join("README"), "# not a heading here").unwrap();
    fs::write(dir.join("notes.cfgx"), "a=b").unwrap();
    let doc = open(&dir.join("README"));
    assert_eq!(doc.format(), Format::Text);
    assert_eq!(doc.label(), "README");
    assert_eq!(doc.name, "README");
    let doc = open(&dir.join("notes.cfgx"));
    assert_eq!(doc.format(), Format::Text);
    assert_eq!(doc.label(), "notes.cfgx");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_recent_list_keeps_the_latest_once_each() {
    let dir = tmp("recent");
    let mut files = Vec::new();
    for i in 0..RECENT_MAX + 3 {
        remember(&mut files, &dir.join(format!("{i}.md")));
    }
    remember(&mut files, &dir.join("3.md"));
    assert_eq!(files.len(), RECENT_MAX);
    assert_eq!(files[0], dir.join("3.md"));
    assert_eq!(files.iter().filter(|p| **p == dir.join("3.md")).count(), 1);

    let list = dir.join("Settings/recent-files.json");
    save_recent(&list, &files).unwrap();
    assert_eq!(load_recent(&list), files);
    // Relative paths and a damaged list are dropped, never trusted.
    fs::write(&list, r#"{"files": ["relative.md", "/abs.md"]}"#).unwrap();
    let kept = load_recent(&list);
    assert!(kept.iter().all(|p| p.is_absolute()));
    fs::write(&list, "not json").unwrap();
    assert!(load_recent(&list).is_empty());
    assert!(load_recent(&dir.join("missing.json")).is_empty());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn folders_are_shown_from_the_home_folder() {
    let home = Path::new("/home/me");
    assert_eq!(shown_folder(Path::new("/home/me/Documents/a.md"), Some(home)), "~/Documents");
    assert_eq!(shown_folder(Path::new("/home/me/a.md"), Some(home)), "~");
    assert_eq!(shown_folder(Path::new("/home/meuel/a.md"), Some(home)), "/home/meuel");
    assert_eq!(shown_folder(Path::new("/srv/a.md"), None), "/srv");
    assert_eq!(shown(Path::new(r"\\?\C:\Users\a.md")), r"C:\Users\a.md");
    assert_eq!(shown(Path::new(r"\\?\UNC\server\share\a.md")), r"\\server\share\a.md");
}
