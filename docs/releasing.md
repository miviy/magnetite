# Releasing

For maintainers: how a version is built, signed and published.

Pushing a version tag builds Magnetite for macOS (Apple silicon and Intel), Windows and Linux, signs each file and publishes a GitHub release (`.github/workflows/release.yml`). Copies of Magnetite find it from Settings > Updates.

To release a version, change `version` in `Cargo.toml`, run `cargo check` so `Cargo.lock` records the new version too (the release builds use `--locked` and stop on a stale lock file), and commit both files to `main`. Then tag that commit and push the tag:

```sh
git tag v0.2.0 && git push origin v0.2.0
```

The workflow stops if the tag doesn't match `Cargo.toml`.

Releases are signed with [minisign](https://jedisct1.github.io/minisign/). The release key is already set up: its public half is `packaging/update-key.pub`, and its secret half is the `MINISIGN_SECRET_KEY` repository secret. Copies of Magnetite built before the key existed can't check updates, so install the first signed release by hand; later ones update from Settings > Updates.

To set up a new key (only if the secret key is lost or leaked): copies that have the old public key reject releases signed with the new one, so the first release with the new key has to be installed by hand, and people need to be told to do that. Until they do, a leaked old key can still sign updates that their copies would install.

1. Install minisign (`brew install minisign` on a Mac) and make an Ed25519 key without a password, outside the repository:

   ```sh
   minisign -G -E -W -p magnetite-update.pub -s ~/.minisign/magnetite-update.key
   ```

   `-E` asks minisign 2 for an Ed25519 key instead of its default post-quantum one. Older versions make Ed25519 keys anyway and don't know `-E`: if minisign rejects it, run the command without it.
2. Copy `magnetite-update.pub` over `packaging/update-key.pub` and commit it. The public key is built into the app.
3. On GitHub, open the repository's Settings > Secrets and variables > Actions, choose **New repository secret**, name it `MINISIGN_SECRET_KEY`, and paste the whole content of `~/.minisign/magnetite-update.key`.
4. Keep a copy of the secret key somewhere safe, such as a password manager. Never commit it. Anyone with this key can publish updates that copies of Magnetite will install. Without it, no copy that has this public key can be updated again.

The workflow checks each signature against `packaging/update-key.pub` before it publishes, so a wrong key fails the release instead of shipping updates nobody can install.
