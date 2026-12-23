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
    assert!(is_stage_name(OsStr::new(".magnetite-update-4194304-4294967295")));
    assert!(!is_stage_name(OsStr::new(".magnetite-update-")));
    assert!(!is_stage_name(OsStr::new(".magnetite-update-backup")));
    assert!(!is_stage_name(OsStr::new(".magnetite-update-12")));
    assert!(!is_stage_name(OsStr::new(".magnetite-update-12-34-56")));
    assert!(!is_stage_name(OsStr::new(".magnetite-update-12-")));
    assert!(!is_stage_name(OsStr::new(".magnetite-update-12-x4")));
    assert!(!is_stage_name(OsStr::new("Magnetite.app")));
}

#[test]
fn every_release_platform_has_its_file_name() {
    let platforms = [
        ("macos", "aarch64", "magnetite-macos-arm64.tar.gz"),
        ("macos", "x86_64", "magnetite-macos-x86_64.tar.gz"),
        ("windows", "x86_64", "magnetite-windows-x86_64.exe"),
        ("linux", "x86_64", "magnetite-linux-x86_64"),
    ];
    // The release workflow uses the same names.
    let workflow = include_str!("../../.github/workflows/release.yml");
    for (os, arch, name) in platforms {
        assert_eq!(asset_for(os, arch), Some(name), "{os} {arch}");
        assert!(workflow.contains(name), "{name} missing from release.yml");
    }
    for (os, arch) in [("linux", "aarch64"), ("windows", "aarch64"), ("freebsd", "x86_64")] {
        assert_eq!(asset_for(os, arch), None, "{os} {arch} has no release");
    }
}

#[test]
fn an_updater_does_nothing_until_asked() {
    let mut u = Updater::default();
    assert_eq!(u.state(), &State::Idle);
    assert!(!u.busy());
    // Nothing to install before a check found something.
    u.install(None);
    assert!(!u.busy());
    u.check(true);
    assert!(u.busy());
    assert_eq!(u.state(), &State::Idle, "a quiet check shows nothing while it runs");
    let mut u = Updater::default();
    u.check(false);
    assert_eq!(u.state(), &State::Checking);
}

/// `updater` as a job finished with `outcome` leaves it.
fn finish(updater: &mut Updater, outcome: Outcome) -> Option<Event> {
    let (tx, rx) = mpsc::channel();
    tx.send(outcome).unwrap();
    updater.job = Some(Job { rx, got: Arc::default(), stop: Stop::default() });
    updater.tick(&egui::Context::default()).0
}

#[test]
fn a_daily_check_that_fails_keeps_what_was_found() {
    let release = Release { version: Version::parse("9.0.0").unwrap(), size: 1 };
    let mut u = Updater::with_release("9.0.0");
    u.check(true);
    u.wanted = None; // as if started
    u.quiet = true;
    assert_eq!(finish(&mut u, Outcome::Checked(Err("offline".into()))), None);
    assert_eq!(u.state(), &State::Available(release));
    // One that finds nothing newer clears it.
    u.quiet = true;
    assert_eq!(finish(&mut u, Outcome::Checked(Ok(None))), None);
    assert_eq!(u.state(), &State::Idle);
    // Asked for by hand, a failure shows.
    u.check(false);
    u.wanted = None;
    assert_eq!(finish(&mut u, Outcome::Checked(Err("offline".into()))), None);
    assert_eq!(u.state(), &State::Failed("offline".into()));
}

#[test]
fn checking_by_hand_during_the_daily_check_answers_out_loud() {
    // The daily check hasn't started yet: it becomes the one asked for.
    let mut u = Updater::default();
    u.check(true);
    u.check(false);
    assert_eq!(u.wanted, Some(Want::Check { quiet: false }));
    assert_eq!(u.state(), &State::Checking);

    // It is running: its answer shows, even "up to date".
    let (_tx, rx) = mpsc::channel();
    let mut u = Updater::default();
    u.quiet = true;
    u.job = Some(Job { rx, got: Arc::default(), stop: Stop::default() });
    u.check(false);
    assert_eq!(u.state(), &State::Checking);
    assert_eq!(u.wanted, None, "no second check");
    assert_eq!(finish(&mut u, Outcome::Checked(Ok(None))), None);
    assert_eq!(u.state(), &State::UpToDate);

    // A release found by a check answered out loud isn't announced twice.
    let release = Release { version: Version::parse("9.0.0").unwrap(), size: 1 };
    u.check(false);
    u.wanted = None;
    assert_eq!(finish(&mut u, Outcome::Checked(Ok(Some(release)))), None);
    assert_eq!(u.state(), &State::Available(release));
}

/// An updater whose helper waits for everything to be saved before a backup.
fn about_to_back_up() -> (Updater, mpsc::Sender<Outcome>, Receiver<bool>, Arc<Progress>) {
    let version = Version::parse("9.0.0").unwrap();
    let ((tx, rx), (answer, answered)) = (mpsc::channel(), mpsc::channel());
    let mut u = Updater::with_release("9.0.0");
    u.offer = Some(Release { version, size: 1 });
    let stop = Stop::default();
    let copy = stop.copy.clone();
    u.job = Some(Job { rx, got: Arc::default(), stop });
    tx.send(Outcome::Save(version, answer)).unwrap();
    assert_eq!(u.tick(&egui::Context::default()).0, Some(Event::Save));
    assert_eq!(u.state(), &State::BackingUp(version));
    (u, tx, answered, copy)
}

#[test]
fn a_backup_waits_until_everything_is_saved() {
    let ctx = egui::Context::default();
    let (mut u, tx, answered, copy) = about_to_back_up();
    assert!(answered.try_recv().is_err(), "not before the window has saved");
    u.saved(true);
    assert_eq!(answered.try_recv(), Ok(true));
    // Cancelled during the backup: the update is still there to install.
    u.cancel();
    assert!(copy.stopping());
    tx.send(Outcome::Installed(Err("Cancelled.".into()))).unwrap();
    assert_eq!(u.tick(&ctx).0, None);
    assert!(matches!(u.state(), State::Available(_)) && !u.busy());

    // What couldn't be saved isn't backed up.
    let (mut u, tx, answered, _) = about_to_back_up();
    u.saved(false);
    assert_eq!(answered.try_recv(), Ok(false));
    tx.send(Outcome::Installed(Err("not saved".into()))).unwrap();
    assert_eq!(u.tick(&ctx).0, None);
    assert_eq!(u.state(), &State::Failed("not saved".into()));
}

#[test]
fn closing_during_a_backup_stops_it_and_waits_for_it_to_clean_up() {
    let (u, tx, answered, copy) = about_to_back_up();
    let helper = std::thread::spawn(move || {
        // The window is closing instead of answering.
        assert!(answered.recv().is_err());
        std::thread::sleep(Duration::from_millis(50));
        tx.send(Outcome::Installed(Err("Cancelled.".into())))
    });
    drop(u);
    assert!(copy.stopping());
    helper.join().unwrap().expect("the updater waited");
}
