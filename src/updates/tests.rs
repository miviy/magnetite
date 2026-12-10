use super::*;

// A key made for these tests with `minisign -G -W`, and signatures of
// PAYLOAD made with `minisign -S -t "magnetite 2.0.0 magnetite-linux-x86_64 23"`.
const TEST_KEY: &str = "untrusted comment: minisign public key C341F58C0A5DBECE
RWTOvl0KjPVBw1c6CjBXdW3Kjc19wVFS1IHOdTbh1TFQwhMpPWheKxXE";
const PAYLOAD: &[u8] = b"magnetite test release\n";
const ASSET: &str = "magnetite-linux-x86_64";
const GOOD: &str = "untrusted comment: signature from minisign secret key
RUTOvl0KjPVBw/l3DrSAaxCgKo38ywq3vz0EHFzXBKbEx5wLWct+3M9sMv4TxfAggeRxdHV510ofbXuMkv9uHuaX5GBOfft4igI=
trusted comment: magnetite 2.0.0 magnetite-linux-x86_64 23
l7g4G8DW2UBW3qMJcednrZzXIYYGttXp2xFvYya2HbK5F5IKf1tnHyXRNCNnWmuGGqTtDWjuHSRBz+mL7cPbDA==";
/// Signed by another key.
const OTHER_KEY: &str = "untrusted comment: signature from minisign secret key
RUQ5jG/ywX9stKl7B+abOcTE77Oh15vBL8TNlFNNXTTrPJZUWVJ96yb7xGeO6BiagLURN9kx6U+jY32/AqLq0tJYSV0nOR5AlAo=
trusted comment: magnetite 2.0.0 magnetite-linux-x86_64 23
lV7B0/UX3ZDEqlBgfwacaikYvlIBd/y2lrTAcUybwE+qLqiYmg6lVDF58kTyNb+ApsYhcf+NtdokSly1LDolDA==";
/// The same key in minisign's legacy (not prehashed) format (`-l`).
const LEGACY: &str = "untrusted comment: signature from minisign secret key
RWTOvl0KjPVBwzGXIGZXKGVvT9SWH8hS8li68+WygZGROYSnfDX82Oa8klOktKmHNci2viKPxT0jqb+wdqtqgaohLkspLRpOYww=
trusted comment: magnetite 2.0.0 magnetite-linux-x86_64 23
aH5TJ4abE404hlWz5YPfTktVLQrC37zjsHAwRy6jeUPyG3cfqc4DG7nz4mQ1XBL1UFwMTLgGHmMz7vcqsmstCw==";

fn key() -> PublicKey {
    PublicKey::decode(TEST_KEY).unwrap()
}

fn copy(body: &[u8], signature: &str, size: u64) -> (Result<(), String>, Vec<u8>) {
    let signature = Signature::decode(signature).unwrap();
    let mut out = Vec::new();
    let got = AtomicU64::new(0);
    let result = copy_verified(body, &key(), &signature, size, &mut out, &got, &Stop::default());
    if result.is_ok() {
        assert_eq!(got.load(Ordering::Relaxed), size);
    }
    (result, out)
}

#[test]
fn versions_are_three_plain_numbers() {
    let v = |s| Version::parse(s);
    assert_eq!(v("0.1.0"), Some(Version([0, 1, 0])));
    assert_eq!(v("12.0.345").map(|v| v.to_string()).as_deref(), Some("12.0.345"));
    for bad in ["", "1", "1.2", "1.2.3.4", "v1.2.3", "1.2.x", "01.2.3", "1.2.-3", "1.2.3-beta", " 1.2.3", "1..3", "9999999999.0.0"] {
        assert_eq!(v(bad), None, "{bad:?}");
    }
    assert!(v("0.10.0") > v("0.9.9"));
    assert!(v("1.0.0") > v("0.99.99"));
    assert_eq!(Version::current().to_string(), env!("CARGO_PKG_VERSION"));
}

#[test]
fn the_trusted_comment_must_name_this_file_and_its_size() {
    let r = Release::from_comment("magnetite 2.0.0 magnetite-linux-x86_64 23", ASSET).unwrap();
    assert_eq!(r, Release { version: Version([2, 0, 0]), size: 23 });
    for bad in [
        "magnetite 2.0.0 magnetite-macos-arm64.tar.gz 23",
        "magnetite 2.0.0 magnetite-linux-x86_64",
        "magnetite 2.0.0 magnetite-linux-x86_64 23 extra",
        "magnetite 2.0.0  magnetite-linux-x86_64 23",
        "other 2.0.0 magnetite-linux-x86_64 23",
        "magnetite 2.0 magnetite-linux-x86_64 23",
        "magnetite 2.0.0 magnetite-linux-x86_64 0",
        "magnetite 2.0.0 magnetite-linux-x86_64 -23",
        "magnetite 2.0.0 magnetite-linux-x86_64 999999999999",
        "timestamp:1633700835\tfile:magnetite-linux-x86_64",
    ] {
        assert_eq!(Release::from_comment(bad, ASSET), None, "{bad:?}");
    }
}

#[test]
fn a_signed_download_is_written_whole() {
    let (result, out) = copy(PAYLOAD, GOOD, 23);
    assert_eq!(result, Ok(()));
    assert_eq!(out, PAYLOAD);
    // In small pieces, as a slow connection delivers it.
    let signature = Signature::decode(GOOD).unwrap();
    let reader = std::io::Read::chain(&PAYLOAD[..5], &PAYLOAD[5..]);
    let (got, mut out) = (AtomicU64::new(0), Vec::new());
    assert_eq!(copy_verified(reader, &key(), &signature, 23, &mut out, &got, &Stop::default()), Ok(()));
}

#[test]
fn anything_but_the_signed_file_is_refused() {
    let mut changed = PAYLOAD.to_vec();
    changed[3] ^= 1;
    assert!(copy(&changed, GOOD, 23).0.unwrap_err().contains("signature"));
    assert!(copy(PAYLOAD, OTHER_KEY, 23).0.unwrap_err().contains("signature"));
    assert!(copy(PAYLOAD, LEGACY, 23).0.unwrap_err().contains("signature"));
    // A trusted comment that was changed after signing.
    let newer = GOOD.replace("magnetite 2.0.0", "magnetite 3.0.0");
    assert!(copy(PAYLOAD, &newer, 23).0.unwrap_err().contains("signature"));
    // Too short or too long.
    assert!(copy(&PAYLOAD[..20], GOOD, 23).0.unwrap_err().contains("ended early"));
    let mut longer = PAYLOAD.to_vec();
    longer.extend_from_slice(b"more");
    assert!(copy(&longer, GOOD, 23).0.unwrap_err().contains("larger"));
}

#[test]
fn a_cancelled_download_stops() {
    let signature = Signature::decode(GOOD).unwrap();
    let stop = Stop::default();
    stop.stop();
    let (got, mut out) = (AtomicU64::new(0), Vec::new());
    assert_eq!(copy_verified(PAYLOAD, &key(), &signature, 23, &mut out, &got, &stop), Err("Cancelled.".into()));
    assert!(out.is_empty());
}

#[test]
fn the_release_key_is_read_or_updates_say_why_not() {
    match release_key() {
        Some(_) => assert!(asset().is_none() || unavailable().is_none()),
        None => assert!(unavailable().is_some()),
    }
}

#[test]
fn curl_fetches_release_files_over_https_only_without_config() {
    let cmd = curl("https://github.com/miviy/magnetite/releases/latest/download/x.minisig", 100, 60);
    let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    assert_eq!(args[0], "-q", "-q must come first to skip ~/.curlrc");
    for pair in [["--proto", "=https"], ["--proto-redir", "=https"], ["--max-filesize", "100"], ["--max-time", "60"]] {
        assert!(args.windows(2).any(|w| w == pair), "{pair:?}");
    }
    assert!(args.contains(&"--tlsv1.2".to_owned()) && args.contains(&"--fail".to_owned()));
}

#[test]
fn download_errors_are_plain() {
    assert!(curl_error(Some(22), "curl: (22) The requested URL returned error: 404").contains("No release"));
    assert!(curl_error(Some(6), "").contains("connection"));
    assert!(curl_error(Some(60), "").contains("certificate"));
    assert!(curl_error(None, "").contains("interrupted"));
}

#[test]
fn staging_folder_names_are_recognised() {
    use std::ffi::OsStr;
    assert!(is_stage_name(OsStr::new(".magnetite-update-12-34")));
    assert!(!is_stage_name(OsStr::new(".magnetite-update-")));
    assert!(!is_stage_name(OsStr::new("Magnetite.app")));
}

#[test]
fn every_release_platform_has_a_file_name() {
    let names = ["magnetite-macos-arm64.tar.gz", "magnetite-macos-x86_64.tar.gz", "magnetite-windows-x86_64.exe", "magnetite-linux-x86_64"];
    if let Some(name) = asset() {
        assert!(names.contains(&name));
    }
    // The release workflow uses the same names.
    let workflow = include_str!("../../.github/workflows/release.yml");
    for name in names {
        assert!(workflow.contains(name), "{name} missing from release.yml");
    }
}

#[test]
fn an_updater_does_nothing_until_asked() {
    let mut u = Updater::default();
    assert_eq!(u.state(), &State::Idle);
    assert!(!u.busy());
    // Nothing to install before a check found something.
    u.install();
    assert!(!u.busy());
    u.check(true);
    assert!(u.busy());
    assert_eq!(u.state(), &State::Idle, "a quiet check shows nothing while it runs");
    let mut u = Updater::default();
    u.check(false);
    assert_eq!(u.state(), &State::Checking);
}
