# Magnetite

Magnetite is a fast, lightweight, private, local-first, all-in-one productivity
application built in Rust. It brings together the tools, information and
workflows people use to manage their lives in a cohesive, organized and
personal workspace.

Magnetite should be equally capable as a standalone application and as a
central hub for existing tools and services.

## Core principles

- **Speed and efficiency.** Strive for exceptional responsiveness, minimal
  memory usage and low resource consumption as functionality and data grow.
  Pursue solutions that maximize both capability and efficiency. Avoid
  disproportionate costs for marginal gains.

- **Privacy and security.** Protect users and their information by default.
  Prioritize local operation, transparency and user control over data and
  external connections.

- **Simplicity and depth.** Deliver powerful, feature-rich functionality
  through a clean, intuitive and uncluttered experience. Every feature
  should serve a meaningful purpose.

- **Consistency and cohesion.** Design and implement features within the
  context of the existing application. Maintain consistency across
  architecture, data storage, behavior, interactions, visual design and
  the smallest interface details.

- **Integration.** Notes, tasks, calendars and other productivity tools
  should be excellent independently and even more valuable together.

- **Personalization.** Combine thoughtful defaults with extensive
  customization. Magnetite should adapt to individual needs and workflows.

- **Reliability and interoperability.** Preserve data integrity, long-term
  accessibility and compatibility. Users should retain ownership of their
  information and the freedom to use it elsewhere.

## Engineering philosophy

Favor elegant, efficient and maintainable solutions. Consider the broader
application and the long-term consequences of decisions. Every addition
should justify its complexity.

Exercise independent judgment, challenge assumptions and remain open to
better approaches. Respect established conventions while recognizing
opportunities to improve them.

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

## Documentation

- `README.md` is a short front page. Describe features in the matching page under
  `docs/` (see `docs/README.md`), and add to the README only what a newcomer needs.
- README screenshots are in `.github/readme/`, light and dark, with made-up data.

## Checks

clippy, cargo-deny, CodeQL, Codecov, Dependabot alerts, secret scanning.

## Pull requests

1. Open a PR for each completed feature. Request `@coderabbitai review` unless already running.
   @Codex review and @Claude review is also available if requested or needed.
2. Address findings and request another review after fixes. Never merge an unreviewed PR.
3. Once the requested reviews are clean and required checks pass for the same commit,
   merge without asking again using `scripts/merge-pr.sh <number> <reviewed-sha>`.
   Use the full commit SHA from the review. If the branch changes, repeat review and checks.
4. Merging a pull request titled `Release X.Y.Z` publishes that version at once. Open one only
   when the user asks for a release. See [Releasing](docs/releasing.md).
