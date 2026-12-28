//! Pictures an assistant names that aren't files yet: on the web, or in the
//! call itself (`data:image/png;base64,…`). The server process gets them, so
//! the window never waits for a site, and keeps each in a file of its own
//! until the call is done.
//!
//! Only when the user lets pictures come from anywhere, and only what the
//! assistant asks for by its address: a link in a note never downloads.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::notes::store::sanitize_component;

/// Most bytes of a picture that is downloaded or sent along.
const MAX_BYTES: usize = 40 * 1024 * 1024;

/// A picture in a folder of its own, which goes when this does.
#[derive(Debug)]
pub struct Fetched(PathBuf);

impl Fetched {
    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Keep `bytes`, if they are a picture, under a name like `name`.
    fn keep(bytes: &[u8], name: &str) -> Result<Self, String> {
        let format = image::guess_format(bytes).ok().filter(|f| f.reading_enabled());
        let ending = format.and_then(|f| f.extensions_str().first()).ok_or_else(|| format!("it isn't a {} picture", crate::notes::images::attach::SHOWN_FORMATS))?;
        let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        let stem: String = sanitize_component(stem).filter(|s| s.contains(char::is_alphanumeric)).unwrap_or_else(|| "Picture".into()).chars().take(80).collect();
        let failed = |e: io::Error| format!("it can't be kept ({e})");
        let folder = new_folder().map_err(failed)?;
        let kept = Self(folder.join(format!("{}.{ending}", stem.trim())));
        fs::write(&kept.0, bytes).map_err(failed)?;
        Ok(kept)
    }
}

impl Drop for Fetched {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        if let Some(folder) = self.0.parent() {
            let _ = fs::remove_dir(folder);
        }
    }
}

/// A new folder that only the user can look into.
fn new_folder() -> io::Result<PathBuf> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    use std::hash::{BuildHasher, Hasher};
    let odd = std::collections::hash_map::RandomState::new().build_hasher().finish();
    let path = std::env::temp_dir().join(format!("magnetite-picture-{}-{}-{odd:x}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)));
    #[allow(unused_mut)]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    // An error when it is there already, whoever made it.
    builder.create(&path)?;
    Ok(path)
}

/// Whether `file` is an address rather than a path.
pub fn is_address(file: &str) -> bool {
    file.trim().split_once("://").is_some_and(|(scheme, _)| scheme.len() > 1 && scheme.bytes().all(|b| b.is_ascii_alphanumeric()) && !scheme.eq_ignore_ascii_case("file"))
}

/// Whether `file` holds the picture itself.
pub fn is_data(file: &str) -> bool {
    file.trim_start().get(..5).is_some_and(|s| s.eq_ignore_ascii_case("data:"))
}

/// The site of an address, for what the user is told.
pub fn site(address: &str) -> &str {
    let rest = address.trim().split_once("://").map_or(address, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.rsplit_once(':').map_or(host, |(host, _)| host)
}

/// Whether `host` is a name on the public web, and not this computer or
/// one beside it: an assistant must not reach a router's or a printer's
/// pages through Magnetite.
fn public(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let last = host.rsplit('.').next().unwrap_or_default();
    // An address in numbers ends in one, in any way of writing it.
    let number = last.bytes().next().is_none_or(|b| b.is_ascii_digit());
    host.contains('.') && !host.starts_with('[') && !number && !["localhost", "local", "internal", "intranet", "lan", "home", "corp", "arpa", "test"].contains(&last)
}

/// Whether an address, given or one it leads to, may be downloaded.
fn allowed(address: &str) -> Result<(), String> {
    if !address.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) {
        return Err("only https:// addresses can be downloaded".into());
    }
    if !public(site(address)) {
        return Err("only sites on the public web can be used".into());
    }
    Ok(())
}

pub fn download(address: &str) -> Result<Fetched, String> {
    let address = address.trim();
    let bytes = crate::feeds::fetch_picture(address, MAX_BYTES, allowed)?;
    let path = address.split(['?', '#']).next().unwrap_or(address);
    let name = path.splitn(4, '/').nth(3).and_then(|p| p.rsplit('/').next()).unwrap_or_default();
    Fetched::keep(&bytes, &crate::notes::links::percent_decode(name))
}

/// The picture in a `data:` address.
pub fn unpack(data: &str) -> Result<Fetched, String> {
    let (kind, text) = data.trim().split_once(',').ok_or("the data isn't whole")?;
    if !kind.to_ascii_lowercase().ends_with(";base64") {
        return Err("the data must be in base64".into());
    }
    if text.len() / 4 * 3 > MAX_BYTES {
        return Err(format!("it is larger than {} MB", MAX_BYTES / (1024 * 1024)));
    }
    Fetched::keep(&unbase64(text).ok_or("the data isn't base64")?, "Picture.png")
}

fn unbase64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut held) = (0u32, 0);
    for b in text.trim_end().trim_end_matches('=').bytes().filter(|b| !b.is_ascii_whitespace()) {
        let six = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        bits = bits << 6 | u32::from(six);
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_public_web_is_reached() {
        for address in [
            "http://example.org/a.png", "ftp://example.org/a.png", "https://localhost/a.png", "https://127.0.0.1/a.png", "https://[::1]/a.png",
            "https://router/a.png", "https://nas.local/a.png", "https://NAS.Local./a.png", "https://192.168.1.1:8443/", "https://0x7f.1/", "https://127.0x1/",
            "https://user@example.org/a.png", "https://exa mple.org/a.png", "https:///a.png", "https://example.org\nurl=file:///etc/passwd",
        ] {
            assert!(download(address).is_err(), "{address}");
        }
        assert!(public("upload.wikimedia.org") && public("example.org."));
        assert!(is_address("https://example.org/x") && !is_address("C:/a.png") && !is_address("/a.png") && !is_address("file:///a.png"));
        assert_eq!(site("https://example.org:444/a?b"), "example.org");
    }

    #[test]
    fn a_picture_sent_along_is_kept_until_it_is_used() {
        let png = crate::notes::images::test_png(3);
        let mut text = String::new();
        crate::notes::print::base64(&png, &mut text);
        let kept = unpack(&format!("data:image/jpeg;base64,{text}")).unwrap();
        let path = kept.path().to_owned();
        assert!(path.ends_with("Picture.png"), "named for what it is: {path:?}");
        assert_eq!(fs::read(&path).unwrap(), png);
        drop(kept);
        assert!(!path.parent().unwrap().exists());
        for bad in ["data:image/png;base64", "data:image/png,abc", "data:image/png;base64,a$b=", "data:image/png;base64,aGVsbG8="] {
            assert!(unpack(bad).is_err(), "{bad}");
        }
        let name = |name: &str| Fetched::keep(&png, name).unwrap().path().file_name().unwrap().to_str().unwrap().to_owned();
        assert_eq!((name("cell diagram.php"), name(""), name("../..")), ("cell diagram.png".into(), "Picture.png".into(), "Picture.png".into()));
    }
}
