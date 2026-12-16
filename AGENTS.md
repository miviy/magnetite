# Magnetite

Keep Magnetite fast, lightweight, secure and private by default. Avoid unnecessary
dependencies, background work and network requests. Keep user data local unless
the user explicitly opts into sharing it.

## Public repository

- Keep names, locations, IP addresses, personal paths and other identifying
  metadata out of files, commits, logs, screenshots and GitHub posts. Use fictional
  examples. If personal information is necessary, get the user's permission privately first.
- Commit as a GitHub login with its noreply email (never a real name or personal
  email) and in UTC. Commit locally. Before pushing, run
  `scripts/check-commit-privacy.sh origin/main..HEAD`. Follow the
  [Git privacy guide](docs/DEV_NOTES.md#keeping-commit-metadata-anonymous).

## Verify changes

- Run `cargo test --locked` after Rust changes.
- Test UI changes in the app when possible. Use sample data in a fresh folder
  with `--data-dir`. See the [headless Linux guide](.claude/skills/verify/SKILL.md).
- For changes to note saving, verify existing files open and retain their format
  and line endings. Report what passed and what you couldn't verify.

## Checks

clippy, cargo-deny, CodeQL, Codecov, Dependabot alerts, secret scanning.

## Pull requests

1. Open a PR for each completed feature. Request `@coderabbitai review` unless already running.
   Codex review is also available if requested or needed.
2. Address findings and request another review after fixes. Never merge an unreviewed PR.
3. Once the requested reviews are clean and required checks pass for the same commit,
   merge without asking again using `scripts/merge-pr.sh <number> <reviewed-sha>`.
   Use the full commit SHA from the review. If the branch changes, repeat review and checks.
