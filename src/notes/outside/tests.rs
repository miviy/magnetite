//! Documents from other folders: where a file belongs, and saving one that
//! writes that file and nothing else.

use std::fs;
use std::path::{Path, PathBuf};

use super::*;

/// A scratch folder in the system's temporary folder, links resolved. It is
/// removed when the test ends, also when the test fails part way.
fn tmp(tag: &str) -> Scratch {
    let p = std::env::temp_dir().join(format!("magnetite-outside-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    Scratch(fs::canonicalize(&p).unwrap())
}

struct Scratch(PathBuf);

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if fs::remove_dir_all(&self.0).is_ok() {
            return;
        }
        // A folder a test made read-only is opened up again first.
        #[cfg(unix)]
        open_up(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Lets the owner change `dir` and every folder in it (links aren't
/// followed).
#[cfg(unix)]
fn open_up(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            open_up(&entry.path());
        }
    }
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
fn new_documents_start_empty_and_save_only_in_the_chosen_folder() {
    let base = tmp("new");
    let data = base.join("Magnetite");
    let notes = data.join("Notes database");
    let dir = base.join("Other folder");
    fs::create_dir_all(&notes).unwrap();
    fs::create_dir(&dir).unwrap();
    for name in ["Draft.MD", "Text.txt", "Math.tex", "Code.py", "README"] {
        let path = dir.join(name);
        let mut doc = OutsideDoc::create(&path, &data, &notes).unwrap();
        assert_eq!(doc.path, path);
        assert_eq!(doc.note.format(), Format::of(name).unwrap_or(Format::Text));
        assert_eq!(doc.locked, None);
        assert_eq!(doc.save().unwrap(), Saved::Nothing);
        assert_eq!(fs::read(&path).unwrap(), b"");
        edit(&mut doc, "First line\r\nSecond line\r\n");
        assert_eq!(doc.save().unwrap(), Saved::Written);
        assert_eq!(open(&path).note.text, doc.note.text);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        }
    }
    assert_eq!(names(&dir), ["Code.py", "Draft.MD", "Math.tex", "README", "Text.txt"]);
    assert!(names(&notes).is_empty());
}

#[test]
fn new_files_never_replace_an_entry_or_create_folders_or_managed_files() {
    let base = tmp("new-refusals");
    let data = base.join("Magnetite");
    let notes = data.join("Notes database");
    fs::create_dir_all(notes.join(".history")).unwrap();
    let taken = base.join("Taken.md");
    fs::write(&taken, "original").unwrap();
    for path in [taken.clone(), base.join("Missing/New.md"), data.join("New.md"),
                 notes.join("New.md"), notes.join(".history/New.md"), PathBuf::from("relative.md")] {
        assert!(OutsideDoc::create(&path, &data, &notes).is_err());
    }
    assert_eq!(fs::read_to_string(taken).unwrap(), "original");
    assert_eq!(names(&base), ["Magnetite", "Taken.md"]);
    assert_eq!(names(&data), ["Notes database"]);
    assert_eq!(names(&notes), [".history"]);
    assert!(names(&notes.join(".history")).is_empty());
}

#[cfg(unix)]
#[test]
fn new_files_refuse_dangling_links_and_aliases_into_managed_folders() {
    use std::os::unix::fs::symlink;
    let base = tmp("new-links");
    let data = base.join("Magnetite");
    let notes = data.join("Notes database");
    let real = base.join("Notebook");
    fs::create_dir(&data).unwrap();
    fs::create_dir(&real).unwrap();
    symlink(&real, &notes).unwrap();
    symlink(&data, base.join("Alias")).unwrap();
    symlink(base.join("Missing.md"), base.join("Link.md")).unwrap();
    for name in ["Notebook/New.md", "Alias/New.md", "Link.md"] {
        assert!(OutsideDoc::create(&base.join(name), &data, &notes).is_err());
    }
    assert!(base.join("Link.md").is_symlink());
    assert!(!base.join("Missing.md").exists());
    assert!(names(&real).is_empty());
    assert_eq!(names(&data), ["Notes database"]);
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn creation_refuses_a_link_inserted_after_resolving_the_folder() {
    let base = tmp("new-swapped-folder");
    let folder = base.join("Chosen");
    let other = base.join("Other");
    fs::create_dir_all(folder.join("Sub")).unwrap();
    fs::create_dir_all(other.join("Sub")).unwrap();
    let path = fs::canonicalize(folder.join("Sub")).unwrap().join("Draft.md");
    fs::rename(&folder, base.join("Moved")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&other, &folder).unwrap();
    #[cfg(windows)]
    if let Err(e) = std::os::windows::fs::symlink_dir(&other, &folder) {
        // Windows can require a special privilege to create a symlink.
        assert_eq!(e.raw_os_error(), Some(1314));
        return;
    }
    assert!(create_empty(&path).is_err());
    assert!(names(&other.join("Sub")).is_empty());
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
    assert_eq!(write_over(&file, b"x", None).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(fs::read_to_string(&file).unwrap(), "fixed");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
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
    let abs = dir.join("abs.md");
    fs::write(&list, serde_json::json!({ "files": ["relative.md", abs] }).to_string()).unwrap();
    assert_eq!(load_recent(&list), [abs]);
    fs::write(&list, "not json").unwrap();
    assert!(load_recent(&list).is_empty());
    assert!(load_recent(&dir.join("missing.json")).is_empty());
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

#[cfg(unix)]
#[test]
fn a_file_made_writable_or_read_only_elsewhere_is_followed() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tmp("lock-follows");
    let file = dir.join("Notes.txt");
    fs::write(&file, "text").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
    let mut doc = open(&file);
    assert_eq!(doc.locked, Some(Locked::ReadOnly));
    // Made writable in another app: it can be edited, without reopening.
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(doc.check_disk(false), Disk::Same);
    assert_eq!(doc.locked, None);
    edit(&mut doc, " more");
    assert!(!doc.take_back());
    assert_eq!(doc.save().unwrap(), Saved::Written);
    assert_eq!(fs::read_to_string(&file).unwrap(), "text more");
    // Read-only again: edits are taken back from then on.
    fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
    doc.check_disk(false);
    assert_eq!(doc.locked, Some(Locked::ReadOnly));
    edit(&mut doc, "!");
    assert!(doc.take_back());
    assert_eq!(doc.note.text, "text more");
    // Unsaved edits are never taken back by a lock that came later.
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    doc.check_disk(false);
    edit(&mut doc, "?");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
    doc.check_disk(false);
    assert_eq!(doc.locked, None);
    assert_eq!(doc.note.text, "text more?");
    // Text that isn't UTF-8 stays locked whatever its permissions.
    let latin = dir.join("latin1.txt");
    fs::write(&latin, b"caf\xe9").unwrap();
    let mut old = open(&latin);
    old.check_disk(true);
    assert_eq!(old.locked, Some(Locked::Encoding));
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
}

/// The file, or a folder on its way, replaced with a link to another place
/// (here a Magnetite settings file): nothing there is read or written.
#[cfg(unix)]
#[test]
fn a_path_that_now_leads_elsewhere_is_neither_read_nor_written() {
    use std::os::unix::fs::symlink;
    let base = tmp("swapped");
    let (private, away) = (base.join("Magnetite/Settings"), base.join("Away"));
    fs::create_dir_all(&private).unwrap();
    fs::create_dir_all(base.join("Docs")).unwrap();
    let settings = private.join("settings.json");
    fs::write(&settings, "{\"private\":true}").unwrap();
    let file = base.join("Docs/Plan.md");
    fs::write(&file, "plan").unwrap();
    let mut doc = open(&file);

    // The file becomes a link to the settings file.
    fs::remove_file(&file).unwrap();
    symlink(&settings, &file).unwrap();
    assert_eq!(doc.check_disk(true), Disk::Elsewhere(true));
    assert_eq!(doc.check_disk(true), Disk::Elsewhere(false));
    assert_eq!(doc.note.text, "plan");
    edit(&mut doc, " edited");
    assert!(matches!(doc.save(), Err(SaveError::Elsewhere)));
    assert!(matches!(doc.keep_mine(), Err(SaveError::Elsewhere)));
    assert!(doc.theirs().is_err());
    assert_eq!(fs::read_to_string(&settings).unwrap(), "{\"private\":true}");

    // Its folder becomes a link to a folder that has a file by that name,
    // and, with the file gone, to the Magnetite folder: still nothing.
    fs::remove_file(&file).unwrap();
    fs::rename(base.join("Docs"), base.join("Docs before")).unwrap();
    fs::create_dir_all(&away).unwrap();
    fs::write(away.join("Plan.md"), "someone else's plan").unwrap();
    symlink(&away, base.join("Docs")).unwrap();
    assert!(matches!(doc.save(), Err(SaveError::Elsewhere)));
    assert_eq!(fs::read_to_string(away.join("Plan.md")).unwrap(), "someone else's plan");
    fs::remove_file(base.join("Docs")).unwrap();
    symlink(&private, base.join("Docs")).unwrap();
    assert!(matches!(doc.save(), Err(SaveError::Elsewhere)));
    assert_eq!(names(&private), ["settings.json"]);

    // Back as it was: saving works again, in the folder it was opened in.
    fs::remove_file(base.join("Docs")).unwrap();
    fs::rename(base.join("Docs before"), base.join("Docs")).unwrap();
    assert!(matches!(doc.check_disk(false), Disk::Missing(true)));
    assert!(!doc.elsewhere);
    assert_eq!(doc.save().unwrap(), Saved::Recreated);
    assert_eq!(fs::read_to_string(&file).unwrap(), "plan edited");
}

#[test]
fn the_other_version_is_read_before_anything_changes() {
    let dir = tmp("theirs");
    let file = dir.join("Plan.txt");
    fs::write(&file, "start").unwrap();
    let mut doc = open(&file);
    edit(&mut doc, " mine");
    fs::write(&file, "theirs").unwrap();
    assert!(matches!(doc.save(), Err(SaveError::Changed)));
    // Gone before the choice: reading it fails and nothing changes.
    fs::remove_file(&file).unwrap();
    assert!(doc.theirs().is_err());
    assert_eq!(doc.note.text, "start mine");
    assert!(doc.conflict.is_some() && doc.is_dirty());
    fs::write(&file, "theirs, back").unwrap();
    let theirs = doc.theirs().unwrap();
    doc.take_theirs(theirs);
    assert_eq!(doc.note.text, "theirs, back");
    assert!(doc.conflict.is_none() && !doc.is_dirty());
}

#[test]
fn a_file_changed_after_it_was_read_is_not_written_over() {
    let dir = tmp("meanwhile");
    let file = dir.join("Plan.txt");
    fs::write(&file, "first").unwrap();
    let seen = Version::of_path(&file).unwrap();
    fs::write(&file, "another app's longer text").unwrap();
    let e = write_over(&file, b"mine", Some(&seen)).unwrap_err();
    assert!(changed_meanwhile(&e));
    assert!(matches!(SaveError::from(e), SaveError::Changed));
    assert_eq!(fs::read_to_string(&file).unwrap(), "another app's longer text");
    assert_eq!(names(&dir), ["Plan.txt"]);
    // Unchanged since it was read: written.
    let seen = Version::of_path(&file).unwrap();
    write_over(&file, b"mine", Some(&seen)).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "mine");
}

/// Set the extended attribute `name` of `path`; false where the file
/// system has none.
#[cfg(target_os = "linux")]
fn set_xattr(path: &Path, name: &str, value: &[u8]) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let (p, n) = (std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap(), std::ffi::CString::new(name).unwrap());
    // SAFETY: both strings are NUL-terminated and outlive the call; `value`
    // is valid for its length.
    unsafe { libc::setxattr(p.as_ptr(), n.as_ptr(), value.as_ptr().cast(), value.len(), 0) == 0 }
}

#[cfg(target_os = "linux")]
fn get_xattr(path: &Path, name: &str) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    let (p, n) = (std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap(), std::ffi::CString::new(name).unwrap());
    let mut buf = vec![0u8; 256];
    // SAFETY: as above; `buf` is valid for its length.
    let len = unsafe { libc::getxattr(p.as_ptr(), n.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
    (len >= 0).then(|| {
        buf.truncate(len as usize);
        buf
    })
}

/// An access list (one more user may read) and an attribute of the user's
/// own stay with the file when it is saved.
#[cfg(target_os = "linux")]
#[test]
fn saving_keeps_the_files_access_list_and_attributes() {
    let dir = tmp("xattr");
    let file = dir.join("Shared.txt");
    fs::write(&file, "before").unwrap();
    // POSIX ACL in the kernel's format: owner rw, user 12345 r, group r,
    // mask r, others nothing.
    let mut acl = 2u32.to_le_bytes().to_vec();
    for (tag, perm, id) in [(0x01u16, 6u16, u32::MAX), (0x02, 4, 12345), (0x04, 4, u32::MAX), (0x10, 4, u32::MAX), (0x20, 0, u32::MAX)] {
        acl.extend(tag.to_le_bytes());
        acl.extend(perm.to_le_bytes());
        acl.extend(id.to_le_bytes());
    }
    let has_acl = set_xattr(&file, "system.posix_acl_access", &acl);
    let has_user = set_xattr(&file, "user.magnetite.test", b"tagged");
    if !has_acl && !has_user {
        eprintln!("skipped: this file system keeps no extended attributes");
        return;
    }
    let acl_before = get_xattr(&file, "system.posix_acl_access");
    let mut doc = open(&file);
    edit(&mut doc, ", after");
    assert_eq!(doc.save().unwrap(), Saved::Written);
    assert_eq!(fs::read_to_string(&file).unwrap(), "before, after");
    if has_acl {
        assert_eq!(get_xattr(&file, "system.posix_acl_access"), acl_before);
    }
    if has_user {
        assert_eq!(get_xattr(&file, "user.magnetite.test").as_deref(), Some(&b"tagged"[..]));
    }
    assert_eq!(names(&dir), ["Shared.txt"]);
}

/// A folder whose name isn't valid Unicode: its documents open, but the
/// recent list (JSON) leaves them out rather than fail to save the rest.
#[cfg(unix)]
#[test]
fn a_path_the_recent_list_cant_hold_never_stops_it_saving() {
    use std::os::unix::ffi::OsStrExt;
    let dir = tmp("recent-bytes");
    let odd = dir.join(std::ffi::OsStr::from_bytes(b"caf\xe9")).join("Plan.md");
    let plain = dir.join("Plan.md");
    let mut files = vec![plain.clone()];
    remember(&mut files, &odd);
    assert_eq!(files, std::slice::from_ref(&plain));
    let list = dir.join("recent-files.json");
    save_recent(&list, &[odd, plain.clone()]).unwrap();
    assert_eq!(load_recent(&list), [plain]);
}

#[test]
fn text_that_isnt_utf8_says_so_before_read_only() {
    let dir = tmp("both-locks");
    let file = dir.join("old.txt");
    fs::write(&file, b"caf\xe9").unwrap();
    let mut perms = fs::metadata(&file).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&file, perms.clone()).unwrap();
    let mut doc = open(&file);
    assert_eq!(doc.locked, Some(Locked::Encoding));
    // Made writable, it stays locked for its encoding.
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    fs::set_permissions(&file, perms).unwrap();
    doc.check_disk(true);
    assert_eq!(doc.locked, Some(Locked::Encoding));
}

/// Text that reads the same but whose bytes changed encoding is another
/// version: saved over, the bytes that weren't UTF-8 would be lost.
#[test]
fn text_that_reads_the_same_in_another_encoding_is_a_change() {
    let dir = tmp("same-text");
    let file = dir.join("Plan.txt");
    fs::write(&file, "caf\u{fffd}").unwrap();
    let mut doc = open(&file);
    assert_eq!(doc.locked, None);
    fs::write(&file, b"caf\xe9").unwrap();
    assert_eq!(doc.check_disk(true), Disk::Reloaded);
    assert_eq!(doc.locked, Some(Locked::Encoding));
    // And back: UTF-8 again, it can be edited.
    fs::write(&file, "caf\u{fffd}").unwrap();
    assert_eq!(doc.check_disk(true), Disk::Reloaded);
    assert_eq!(doc.locked, None);
    // With unsaved edits, it waits for a choice.
    edit(&mut doc, "!");
    fs::write(&file, b"caf\xe9").unwrap();
    assert_eq!(doc.check_disk(true), Disk::Changed(true));
    assert!(matches!(doc.save(), Err(SaveError::Changed)));
    assert_eq!(fs::read(&file).unwrap(), b"caf\xe9");
}

/// Saved larger than Magnetite edits, the file would no longer open here.
#[test]
fn text_too_large_to_edit_is_not_saved() {
    let dir = tmp("too-large");
    let file = dir.join("Big.txt");
    let near = "a".repeat(MAX_EDIT_BYTES as usize);
    fs::write(&file, &near).unwrap();
    let mut doc = open(&file);
    edit(&mut doc, "b");
    assert!(matches!(doc.save(), Err(SaveError::Refused(TOO_LARGE))));
    assert!(matches!(doc.keep_mine(), Err(SaveError::Refused(TOO_LARGE))));
    assert!(doc.refused == Some(TOO_LARGE) && doc.is_dirty() && doc.held().is_some());
    assert_eq!(fs::metadata(&file).unwrap().len(), MAX_EDIT_BYTES);
    // Shortened, it saves.
    doc.note.text.truncate(10);
    assert_eq!(doc.save().unwrap(), Saved::Written);
    assert!(doc.refused.is_none() && doc.held().is_none());
    assert_eq!(fs::read_to_string(&file).unwrap(), "a".repeat(10));
}

/// Writing into the file itself fails part way: what it held is written
/// back, or, if even that fails, the error says the file may be
/// incomplete.
#[test]
fn a_write_into_the_file_that_stops_part_way_is_undone_or_reported() {
    use std::cell::Cell;
    let dir = tmp("part-way");
    let path = dir.join("Shared.txt");
    fs::write(&path, "what it held").unwrap();
    let file = || OpenOptions::new().read(true).write(true).open(&path).unwrap();
    // A write that stops after half of its bytes.
    let half = |f: &File, bytes: &[u8]| -> io::Result<()> {
        put(f, &bytes[..bytes.len() / 2])?;
        Err(io::Error::new(io::ErrorKind::StorageFull, "disk full"))
    };
    let first = Cell::new(true);
    let e = write_into(&file(), b"a much longer new text", |f, b| if first.replace(false) { half(f, b) } else { put(f, b) }).unwrap_err();
    assert!(!partly_written(&e), "put back, so nothing changed");
    assert_eq!(fs::read_to_string(&path).unwrap(), "what it held");
    // Putting it back fails too.
    let e = write_into(&file(), b"a much longer new text", half).unwrap_err();
    assert!(partly_written(&e));
    assert!(matches!(SaveError::from(e), SaveError::Unfinished(_)));
}

/// After a save that stopped part way, what the file holds is this text
/// unfinished: not another app's version to offer, and the next save
/// finishes it.
#[test]
fn a_save_that_stopped_part_way_is_finished_not_offered_as_theirs() {
    let dir = tmp("unfinished");
    let file = dir.join("Shared.txt");
    fs::write(&file, "first").unwrap();
    let mut doc = open(&file);
    edit(&mut doc, " and more");
    // As a write that stopped part way leaves it.
    fs::write(&file, "first and").unwrap();
    doc.unfinished = true;
    doc.left = Version::of_path(&file).ok();
    assert_eq!(doc.check_disk(true), Disk::Same);
    assert!(doc.conflict.is_none() && doc.is_dirty());
    assert_eq!(doc.save().unwrap(), Saved::Written);
    assert!(!doc.unfinished);
    assert_eq!(fs::read_to_string(&file).unwrap(), "first and more");
}

/// A stopped write records the file as it left it through the handle it
/// wrote with, not by looking at the path again afterwards.
#[test]
fn a_write_that_stops_part_way_records_the_file_it_left() {
    let dir = tmp("part-way-left");
    let path = dir.join("Shared.txt");
    fs::write(&path, "what it held").unwrap();
    let file = OpenOptions::new().read(true).write(true).open(&path).unwrap();
    let half = |f: &File, bytes: &[u8]| -> io::Result<()> {
        put(f, &bytes[..bytes.len() / 2])?;
        Err(io::Error::new(io::ErrorKind::StorageFull, "disk full"))
    };
    let e = write_into(&file, b"a much longer new text", half).unwrap_err();
    let left = partly_left(&e).expect("seen through the handle");
    assert!(unchanged_since(&Version::of_path(&path).unwrap(), &left).is_ok());

    // Through the handle, not the path: moved aside and replaced by another
    // file as the write stops, the file it left is the one moved aside.
    #[cfg(unix)]
    {
        let path = dir.join("Moved.txt");
        let aside = dir.join("Aside.txt");
        fs::write(&path, "what it held").unwrap();
        let file = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let swapped = |f: &File, bytes: &[u8]| -> io::Result<()> {
            put(f, &bytes[..bytes.len() / 2])?;
            if !aside.exists() {
                fs::rename(&path, &aside)?;
                fs::write(&path, "another file")?;
            }
            Err(io::Error::new(io::ErrorKind::StorageFull, "disk full"))
        };
        let e = write_into(&file, b"a much longer new text", swapped).unwrap_err();
        let left = partly_left(&e).expect("seen through the handle");
        assert!(unchanged_since(&Version::of_path(&aside).unwrap(), &left).is_ok());
        assert!(unchanged_since(&Version::of_path(&path).unwrap(), &left).is_err());
    }
}

/// When what a stopped save left couldn't be told, nothing is written
/// over the file on its own: the user chooses, and the text stays unsaved
/// even if it is what was saved before. The file isn't called another
/// app's version.
#[test]
fn a_stopped_save_that_left_nothing_known_waits_for_a_choice() {
    let dir = tmp("unfinished-unknown");
    let file = dir.join("Shared.txt");
    fs::write(&file, "first").unwrap();
    let mut doc = open(&file);
    fs::write(&file, "fir").unwrap();
    doc.unfinished = true;
    assert!(matches!(doc.save(), Err(SaveError::Changed)));
    assert!(doc.unfinished && doc.conflict.is_some() && doc.is_dirty());
    assert!(doc.held().is_some_and(|h| h.contains("stopped part way") && h.contains("changed since")));
    assert!(matches!(doc.save(), Err(SaveError::Changed)), "still waiting for the choice");
    assert_eq!(fs::read_to_string(&file).unwrap(), "fir");
    // Seen by a look at the disk first, the same.
    let mut doc = open(&file);
    doc.unfinished = true;
    assert_eq!(doc.check_disk(false), Disk::Changed(true));
    assert!(doc.conflict.is_some() && doc.is_dirty());
    assert_eq!(doc.note.text, "fir");
    // Keep mine writes it.
    assert_eq!(doc.keep_mine().unwrap(), Saved::Written);
    assert!(!doc.unfinished && !doc.is_dirty());
}

/// The permissions a file had at the last look are the ones it is saved
/// again with after it is deleted.
#[cfg(unix)]
#[test]
fn a_deleted_file_is_saved_again_with_its_latest_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tmp("latest-mode");
    let file = dir.join("Plan.txt");
    fs::write(&file, "text").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let mut doc = open(&file);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(doc.check_disk(false), Disk::Same);
    fs::remove_file(&file).unwrap();
    edit(&mut doc, " again");
    assert_eq!(doc.save().unwrap(), Saved::Recreated);
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
}

/// A sync tool can write the same number of bytes and put the old
/// modification time back; the change time still says the file changed,
/// so it isn't written over.
#[cfg(unix)]
#[test]
fn a_file_rewritten_with_its_old_time_put_back_is_not_written_over() {
    let dir = tmp("ctime");
    let file = dir.join("Plan.txt");
    fs::write(&file, "abcd").unwrap();
    let seen = Version::of_path(&file).unwrap();
    // Change times are kept to a few milliseconds on some systems.
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(&file, "wxyz").unwrap();
    File::options().write(true).open(&file).unwrap().set_modified(seen.modified().unwrap()).unwrap();
    assert!(stamp(&fs::metadata(&file).unwrap()) == stamp(&seen), "size and time look unchanged");
    let e = write_over(&file, b"mine", Some(&seen)).unwrap_err();
    assert!(changed_meanwhile(&e));
    assert_eq!(fs::read_to_string(&file).unwrap(), "wxyz");
}

/// After a save that stopped part way, undoing back to the saved text
/// still leaves something to save: the file is incomplete until then.
#[test]
fn an_undo_after_a_save_that_stopped_part_way_still_finishes_it() {
    let dir = tmp("unfinished-undo");
    let file = dir.join("Shared.txt");
    fs::write(&file, "first").unwrap();
    let mut doc = open(&file);
    edit(&mut doc, " and more");
    fs::write(&file, "fir").unwrap();
    doc.unfinished = true;
    doc.left = Version::of_path(&file).ok();
    // Undone: the text is what was saved before.
    doc.note.text.truncate("first".len());
    assert!(doc.is_dirty() && doc.held().is_some_and(|h| h.contains("stopped part way")));
    assert_eq!(doc.save().unwrap(), Saved::Written);
    assert!(!doc.unfinished && !doc.is_dirty());
    assert_eq!(fs::read_to_string(&file).unwrap(), "first");
}

/// A save that stopped part way is finished only over what it left: a file
/// that changed since (another app's version, or only its permissions) is
/// chosen against, and the stopped save stays pending until then.
#[test]
fn a_save_that_stopped_part_way_is_not_finished_over_another_apps_version() {
    let dir = tmp("unfinished-theirs");
    let file = dir.join("Shared.txt");
    fs::write(&file, "first").unwrap();
    let mut doc = open(&file);
    edit(&mut doc, " and more");
    fs::write(&file, "first and").unwrap();
    doc.unfinished = true;
    doc.left = Version::of_path(&file).ok();
    fs::write(&file, "another app's text").unwrap();
    assert!(matches!(doc.save(), Err(SaveError::Changed)));
    assert!(doc.unfinished && doc.conflict.is_some() && doc.is_dirty());
    assert_eq!(fs::read_to_string(&file).unwrap(), "another app's text");
    // An undo doesn't make it saved: the file still isn't this text.
    doc.note.text.truncate("first".len());
    assert!(doc.is_dirty() && matches!(doc.save(), Err(SaveError::Changed)));
    // Seen by a look at the disk first, it is the same.
    let mut doc = open(&file);
    edit(&mut doc, "!");
    fs::write(&file, "another app's").unwrap();
    doc.unfinished = true;
    doc.left = Version::of_path(&file).ok();
    assert_eq!(doc.check_disk(false), Disk::Same);
    fs::write(&file, "a third version").unwrap();
    assert_eq!(doc.check_disk(false), Disk::Changed(true));
    assert!(doc.unfinished && doc.conflict.is_some());
    // Asked once: the next look, with the file as it was, says nothing new.
    assert_eq!(doc.check_disk(false), Disk::Same);

    // With nothing unsaved in the text (an undo), a look at the disk
    // still doesn't load the changed file over the stopped save.
    let mut doc = open(&file);
    fs::write(&file, "a thir").unwrap();
    doc.unfinished = true;
    doc.left = Version::of_path(&file).ok();
    fs::write(&file, "a fourth version").unwrap();
    assert!(!doc.note.is_dirty());
    assert_eq!(doc.check_disk(false), Disk::Changed(true));
    assert_eq!(doc.note.text, "a third version");
    assert!(doc.unfinished && doc.is_dirty());
    // Using the file as it is ends it.
    doc.use_theirs().unwrap();
    assert!(!doc.unfinished && !doc.is_dirty());
    assert_eq!(doc.note.text, "a fourth version");
}

/// Text with a NUL near its start would no longer open as text: it isn't
/// saved, and the reason is shown until it is removed.
#[test]
fn text_with_a_nul_character_is_not_saved() {
    let dir = tmp("nul");
    let file = dir.join("Plan.txt");
    fs::write(&file, "text").unwrap();
    let mut doc = open(&file);
    edit(&mut doc, "\0");
    assert!(matches!(doc.save(), Err(SaveError::Refused(HAS_NUL))));
    assert!(doc.refused == Some(HAS_NUL) && doc.held().is_some_and(|h| h.contains("NUL")));
    assert_eq!(fs::read_to_string(&file).unwrap(), "text");
    doc.note.text.pop();
    edit(&mut doc, " ok");
    assert_eq!(doc.save().unwrap(), Saved::Written);
    assert!(doc.refused.is_none());
    assert_eq!(fs::read_to_string(&file).unwrap(), "text ok");
}

/// A deleted file is saved again only into the folder it was in: an empty
/// folder left where a removed drive was mounted is another device, and
/// nothing is written there.
#[cfg(unix)]
#[test]
fn a_deleted_file_is_not_saved_into_a_folder_on_another_device() {
    let dir = tmp("other-device");
    let file = dir.join("Plan.txt");
    fs::write(&file, "text").unwrap();
    let mut doc = open(&file);
    assert!(doc.folder_there());
    fs::remove_file(&file).unwrap();
    edit(&mut doc, " again");
    // As if the folder now were the mount point the drive was on.
    doc.dir_dev = doc.dir_dev.map(|d| d ^ 1);
    assert!(!doc.folder_there());
    assert!(matches!(doc.save(), Err(SaveError::Io(_))));
    assert!(doc.held().is_some_and(|h| h.contains("folder")), "{:?}", doc.held());
    assert!(names(&dir).is_empty());
}

/// A folder that gives new files an access list: the saved file keeps the
/// access it had, not the folder's (the temporary file it is written to
/// starts with the folder's).
#[cfg(target_os = "linux")]
#[test]
fn saving_adds_no_access_list_the_file_did_not_have() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tmp("default-acl");
    let file = dir.join("Private.txt");
    fs::write(&file, "before").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    // Owner rwx, user 12345 rwx, group r-x, mask rwx, others r-x.
    let mut acl = 2u32.to_le_bytes().to_vec();
    for (tag, perm, id) in [(0x01u16, 7u16, u32::MAX), (0x02, 7, 12345), (0x04, 5, u32::MAX), (0x10, 7, u32::MAX), (0x20, 5, u32::MAX)] {
        acl.extend(tag.to_le_bytes());
        acl.extend(perm.to_le_bytes());
        acl.extend(id.to_le_bytes());
    }
    if !set_xattr(&dir, "system.posix_acl_default", &acl) {
        eprintln!("skipped: this file system keeps no access lists");
        return;
    }
    // A new file there does get one.
    fs::write(dir.join("probe"), "").unwrap();
    let inherits = get_xattr(&dir.join("probe"), "system.posix_acl_access").is_some();
    fs::remove_file(dir.join("probe")).unwrap();
    let mut doc = open(&file);
    edit(&mut doc, ", after");
    assert_eq!(doc.save().unwrap(), Saved::Written);
    assert_eq!(fs::read_to_string(&file).unwrap(), "before, after");
    assert!(inherits, "the folder's access list reaches new files");
    assert_eq!(get_xattr(&file, "system.posix_acl_access"), None);
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(names(&dir), ["Private.txt"]);
}

/// A link or another file put in the file's place after the last check
/// isn't written by an in-place write: the file a link leads to is left
/// alone.
#[cfg(unix)]
#[test]
fn an_in_place_write_never_reaches_a_file_put_in_its_place() {
    let dir = tmp("in-place-swap");
    let file = dir.join("a.txt");
    let other = dir.join("other.txt");
    fs::write(&file, "one").unwrap();
    fs::write(&other, "keep").unwrap();
    let meta = Version::of_path(&file).unwrap();
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(&other, &file).unwrap();
    assert!(write_in_place(&file, b"mine", &meta).is_err());
    assert_eq!(fs::read_to_string(&other).unwrap(), "keep");
    fs::remove_file(&file).unwrap();
    fs::write(&file, "a new file").unwrap();
    assert!(changed_meanwhile(&write_in_place(&file, b"mine", &meta).unwrap_err()));
    assert_eq!(fs::read_to_string(&file).unwrap(), "a new file");
    // The file that was checked is written.
    let meta = Version::of_path(&file).unwrap();
    write_in_place(&file, b"mine", &meta).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "mine");
}

/// A deleted file that had an access list of its own isn't made again
/// without it: nothing is written, and the reason is shown.
#[cfg(target_os = "linux")]
#[test]
fn a_deleted_file_with_its_own_access_list_is_not_saved_again() {
    let dir = tmp("own-acl");
    let file = dir.join("Shared.txt");
    fs::write(&file, "text").unwrap();
    // Owner rw, user 12345 r, group r, mask r, others nothing.
    let mut acl = 2u32.to_le_bytes().to_vec();
    for (tag, perm, id) in [(0x01u16, 6u16, u32::MAX), (0x02, 4, 12345), (0x04, 4, u32::MAX), (0x10, 4, u32::MAX), (0x20, 0, u32::MAX)] {
        acl.extend(tag.to_le_bytes());
        acl.extend(perm.to_le_bytes());
        acl.extend(id.to_le_bytes());
    }
    if !set_xattr(&file, "system.posix_acl_access", &acl) {
        eprintln!("skipped: this file system keeps no access lists");
        return;
    }
    let mut doc = open(&file);
    assert!(!doc.saves_again());
    fs::remove_file(&file).unwrap();
    edit(&mut doc, " again");
    assert!(matches!(doc.save(), Err(SaveError::Io(_))));
    assert!(doc.held().is_some_and(|h| h.contains("access list")), "{:?}", doc.held());
    assert!(names(&dir).is_empty());
    // A file without one is saved again.
    fs::write(&file, "plain").unwrap();
    let mut doc = open(&file);
    assert!(doc.saves_again());
    fs::remove_file(&file).unwrap();
    edit(&mut doc, " again");
    assert_eq!(doc.save().unwrap(), Saved::Recreated);
}

/// Setting the text aside and taking that back leaves the document as it
/// was: unsaved, with a stopped save still finished against what it left.
#[test]
fn text_set_aside_can_be_taken_back() {
    let dir = tmp("aside");
    let file = dir.join("Plan.txt");
    fs::write(&file, "first").unwrap();
    let mut doc = open(&file);
    edit(&mut doc, " and more");
    fs::write(&file, "first and").unwrap();
    doc.unfinished = true;
    doc.left = Version::of_path(&file).ok();
    doc.failed = Some("disk full".into());
    let aside = doc.set_aside();
    assert!(!doc.is_dirty() && doc.held().is_none());
    doc.restore(aside);
    assert!(doc.is_dirty() && doc.note.last_edit.is_some() && doc.held().is_some());
    assert_eq!(doc.check_disk(false), Disk::Same);
    assert_eq!(doc.save().unwrap(), Saved::Written);
    assert_eq!(fs::read_to_string(&file).unwrap(), "first and more");
}
