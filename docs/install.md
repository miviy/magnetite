# Install Magnetite

Every file is on the [latest release](https://github.com/miviy/magnetite/releases/latest) page.

| System | File |
| --- | --- |
| macOS 11 or later, Apple silicon (M1 and newer) | [magnetite-macos-arm64.tar.gz](https://github.com/miviy/magnetite/releases/latest/download/magnetite-macos-arm64.tar.gz) |
| macOS 11 or later, Intel | [magnetite-macos-x86_64.tar.gz](https://github.com/miviy/magnetite/releases/latest/download/magnetite-macos-x86_64.tar.gz) |
| Windows, 64-bit | [magnetite-windows-x86_64.exe](https://github.com/miviy/magnetite/releases/latest/download/magnetite-windows-x86_64.exe) |
| Linux, 64-bit | [magnetite-linux-x86_64](https://github.com/miviy/magnetite/releases/latest/download/magnetite-linux-x86_64) |

The downloads aren't registered with Apple or Microsoft, so your system may warn you the first time you open one. The steps below get past that once.

## macOS

1. Open the downloaded file to unpack it, then move **Magnetite** to your Applications folder.
2. Open Magnetite. macOS says it can't check the app; close that message.
3. Open **System Settings > Privacy & Security**, scroll down to the message about Magnetite, choose **Open Anyway** and confirm.
   On macOS 11 and 12, that page is **System Preferences > Security & Privacy > General**.

Not sure which Mac you have? Choose **Apple menu > About This Mac**. A chip named Apple M1 or later is Apple silicon.

## Windows

The download is the app itself, with no installer. Put it in a folder of your own, such as one named Magnetite in your user folder, and open it. If Windows shows "Windows protected your PC", choose **More info**, then **Run anyway**.

## Linux

The download is a single program. Make it executable and run it:

```sh
chmod +x magnetite-linux-x86_64
./magnetite-linux-x86_64
```

It needs glibc 2.35 or later, which Ubuntu 22.04 has.

## Check a download

`SHA256SUMS` on the release page lists the checksum of each file. On Linux, with both files in one folder:

```sh
sha256sum --check --ignore-missing SHA256SUMS
```

Each file also has a [minisign](https://jedisct1.github.io/minisign/) signature (`.minisig`), made with the key whose public half is [`packaging/update-key.pub`](../packaging/update-key.pub):

```sh
minisign -Vm magnetite-linux-x86_64 -p update-key.pub
```

## Updates

Settings > Updates shows your version and has **Check for updates**.

When a newer release is out, **Install and restart** downloads it from this repository's GitHub Releases, checks its signature, saves your work and reopens Magnetite in the new version. If anything goes wrong, the version you have stays as it was.

Magnetite never checks on its own unless you turn on **Check automatically**. Then it checks each time it opens, or once a day, week or month from the time of day you choose; a check missed while Magnetite was closed runs the next time it opens. A check sends nothing about you or your data. **Check for updates** is in the command palette too.

Magnetite can update itself when it can write to the folder it is installed in. On a Mac, keep Magnetite.app in Applications (or another folder of yours) and open it from there. Updates installed from inside Magnetite don't bring back the first-open warning, but macOS may ask again for access to your Documents folder.

## Backups

Before an update, Magnetite asks once whether to back up. **Back up and install** saves everything, then copies your whole Magnetite folder and the version you have now into a new folder, such as `Magnetite 0.11.0 2026-12-22 18.30.05`, and checks each copy against its original.

Only then does the update go in. If the backup can't be made, because the drive is full, say, nothing is installed. To stop being asked, turn off **Back up before updating** in Settings > Updates.

Backups go into **Magnetite Backups**, beside your Magnetite folder. Choose another place with **Backups folder**, such as an external drive; it can't be inside the Magnetite folder. Magnetite never deletes or changes a backup, so delete old ones yourself when you no longer need them.

To go back, use **Saved backups** on the same page:

- **Switch to 0.11.0…** puts that version of Magnetite back and restarts it. Your data stays as it is now.
- **Restore data…** copies the data in the backup into a new folder beside the one you use, such as `Magnetite from 2026-12-22`, and opens it. The folder you were using stays as it was.

If Magnetite doesn't open, `How to restore.txt` in each backup has the same steps by hand. Items in your Magnetite folder that are links to somewhere else are saved as links, without what they lead to; the backup says so. Backups aren't encrypted.

## Build from source

You need [Rust](https://rustup.rs) 1.94. From the project folder:

```sh
cargo run --release --locked
```

On Ubuntu and Debian, install these first:

```sh
sudo apt-get install -y libwayland-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev
```

On macOS, `./scripts/bundle-macos.sh` builds a standalone **Magnetite.app** in `target/`. `cargo test --locked` runs the tests.
