//! Pictures on other computers. On Windows a path can name one
//! (`\\server\share\photo.png`), and just looking at such a file signs in
//! there, which tells that computer who asks. A note from someone else must
//! not do that by being opened, so only network folders the person already
//! uses are read. Clicking a picture still opens it wherever it is.

use std::path::Path;

pub const REFUSED: &str = "It is on another computer, so Magnetite doesn't load it";

/// Whether `file` is on another computer (or a device) that the person
/// doesn't use already: the network folder that holds the notes at `root`
/// or their own folder, or one connected to a drive letter. Only paths are
/// compared; nothing is contacted.
#[cfg(windows)]
pub fn elsewhere(file: &Path, root: &Path) -> bool {
    let share = match place(file) {
        Place::Here => return false,
        Place::Unknown => return true,
        Place::Share(share) => share,
    };
    let same = |folder: &Path| matches!(place(folder), Place::Share(s) if s == share);
    let used = same(root) || super::links::home_dir().is_some_and(|home| same(&home)) || (b'A'..=b'Z').any(|letter| connected(letter).is_some_and(|to| same(&to)));
    !used
}

/// Paths don't name other computers here.
#[cfg(not(windows))]
pub fn elsewhere(_file: &Path, _root: &Path) -> bool {
    false
}

#[cfg(windows)]
enum Place {
    Here,
    /// A server's shared folder, in lowercase.
    Share((String, String)),
    Unknown,
}

#[cfg(windows)]
fn place(path: &Path) -> Place {
    use std::path::{Component, Prefix};
    let lower = |s: &std::ffi::OsStr| s.to_string_lossy().to_lowercase();
    if let Some(Component::Prefix(prefix)) = path.components().next() {
        return match prefix.kind() {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => Place::Here,
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => match (lower(server), lower(share)) {
                // No name, or `..`, which Windows could read past.
                (server, share) if [&server, &share].iter().any(|s| s.trim_matches(['.', ' ']).is_empty()) => Place::Unknown,
                // This computer, and the Linux systems on it.
                (server, _) if ["localhost", "wsl.localhost", "wsl$"].contains(&server.as_str()) => Place::Here,
                share => Place::Share(share),
            },
            Prefix::Verbatim(volume) if lower(volume).starts_with("volume{") => Place::Here,
            _ => Place::Unknown,
        };
    }
    // `\\server\\share`: std sees no server there, but Windows does.
    match path.as_os_str().as_encoded_bytes() {
        [b'\\' | b'/', b'\\' | b'/', ..] => Place::Unknown,
        _ => Place::Here,
    }
}

/// The network folder connected to a drive letter, as Windows remembers it.
#[cfg(windows)]
fn connected(letter: u8) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::NetworkManagement::WNet::WNetGetConnectionW;
    let drive = [u16::from(letter), u16::from(b':'), 0];
    let mut remote = [0u16; 1024];
    let mut room = remote.len() as u32;
    // SAFETY: a NUL-terminated name, and a buffer of the length given.
    if unsafe { WNetGetConnectionW(drive.as_ptr(), remote.as_mut_ptr(), &mut room) } != 0 {
        return None;
    }
    let end = remote.iter().position(|&c| c == 0)?;
    Some(std::ffi::OsString::from_wide(&remote[..end]).into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::notes::images::{attach, links};

    #[test]
    fn only_network_folders_in_use_are_read() {
        let refused = |root: &str, dest: &str| {
            let dest = links::parse_destination(dest).unwrap();
            let file = attach::resolve_file(Path::new(root), "CS/n.md", &dest.target).unwrap();
            elsewhere(&file, Path::new(root))
        };
        for dest in [
            "//server.test/s/x.png",
            r"<\\\\server.test\\s\\x.png>",
            "file:////server.test/s/x.png",
            // Windows skips doubled separators; std doesn't.
            "//server.test//s/x.png",
            "///server.test/s/x.png",
            "//server.test/",
            "//localhost/../server.test/s/x.png",
            "//localhost@8080/s/x.png",
            "//?/UNC/server.test/s/x.png",
            "//?/UNC/server.test//s/x.png",
            "//./UNC/server.test/s/x.png",
            "//?/GLOBALROOT/x.png",
            "//./pipe/x.png",
            // One part of a relative link that is a full path itself.
            "a/%5C%5Cserver.test%5Cs%5Cx.png",
        ] {
            assert!(refused(r"C:\Notes", dest), "{dest}");
        }
        for dest in ["a.png", "../a.png", "D:/a.png", "/a.png", "//?/C:/a.png", "/??/UNC/server.test/s/x.png", "//localhost/c$/a.png", "//wsl.localhost/Ubuntu/a.png", "//wsl$/Ubuntu/a.png"] {
            assert!(!refused(r"C:\Notes", dest), "{dest}");
        }
        // Notes kept on a network folder: that one, under any spelling.
        for dest in ["a.png", "//nas/home/a.png", "file:////NAS/Home/a.png", "//?/UNC/nas/home/a.png"] {
            assert!(!refused(r"\\Nas\Home\Notes", dest), "{dest}");
        }
        assert!(refused(r"\\Nas\Home\Notes", "//nas/other/a.png"));
        assert!(refused(r"\\Nas\Home\Notes", "//server.test/home/a.png"));
        // The notes folder as `canonicalize` spells it.
        assert!(!refused(r"\\?\UNC\Nas\Home\Notes", "//nas/home/a.png"));
        // Asking about drives works, and a local one has no server.
        assert_eq!(connected(b'C'), None);
    }
}
