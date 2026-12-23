# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed

- The GitHub Action retries its download, so a passing error of GitHub's servers doesn't fail the check.

## [0.5.0] - 2026-12-23

### Fixed

- Subagents are shown the decisions for a file they edit. They share the main agent's session id,
  so a decision the main agent had seen was never shown to them.
- Hooks of parallel tool calls no longer overwrite each other's state, which could leave what a
  shell command changed unchecked. Commands running longer than an hour are checked too.
- Hook state of sessions unused for 30 days is deleted.
- Commands that only name `decisions` no longer ask first: `cargo test --test decisions`, the title
  and body of `gh pr create`, and a read piped through `sort` or `tr`.
- `forbid_imports` reads the syntax tree instead of single lines. It now sees
  `import os, requests`, a `use` with a trailing comment, `use tokio::{fs, io}`, several imports on
  one line, one import over several lines, and Rust paths used without `use` (`reqwest::get(…)`).
  Commented-out imports and imports in docstrings no longer count.
- A forbidden dependency is reported on the line that declares it. It was the first line with the
  name in it, so a `decisions-ignore` next to the dependency could have no effect.
- `forbid_deps` sees `[workspace.dependencies]`, renamed crates (`package = "…"`), `npm:` aliases,
  Go `replace`, `build-system.requires`, and the uv, PDM and Hatch development dependencies.
- `rules propose` and `decisions extract` no longer wait forever for a `claude` that hangs: it gets
  10 minutes per answer, like the API.

### Added

- Codex: `ingrain init --codex` installs the same hooks in `.codex/hooks.json`. Every file in an
  `apply_patch` is checked before it lands, reviewed files are protected, and decisions are shown.
- `forbid_imports` also works in Java, Kotlin, C#, Ruby, PHP, Swift, Scala, C and C++, and with
  `forbid_patterns` in the `<script>` of Vue and Svelte components.
- Jupyter notebooks: decision checks and learned rules run on the code cells, and an edit that
  breaks a decision is denied before it lands. Learned rules also run on Vue and Svelte scripts.
- `forbid_deps` also reads `requirements*.in`, `Pipfile`, `Gemfile` and `composer.json`.

## [0.4.0] - 2026-11-17

### Added

- `ingrain viewer`: a desktop viewer for decisions and learned rules, built into the binary with
  Rune. An inbox to accept or reject proposals by keyboard; a page per decision
  with why, rejected options, scope, checks, sources, lineage and git history with diffs; rule
  modes, weekly hits and backtests; a timeline; and "applies to" for any path. Opens from any
  folder, a recent list, a folder dialog or a dropped folder, and updates when files change.
  Every change runs `ingrain`'s own commands. Project, local and global stores show together.
- The viewer is the default `viewer` Cargo feature. The macOS and Windows binaries include it
  (about 30 MB larger). The Linux binaries leave it out, so `ingrain` still runs in any container
  or CI image. Building with the viewer needs Rust 1.99 and, on Linux, `libxkbcommon-dev` and
  `libwayland-dev`; `--no-default-features` builds the CLI alone on Rust 1.90.

## [0.3.0] - 2026-11-17

### Added

- Personal stores, never written to the working tree. `--local` keeps decisions (`L-0001`) and
  learned rules in `.git/ingrain/local/` for one repository. `--global` keeps them (`G-0001`) in
  `~/.config/ingrain/` (`$INGRAIN_HOME`) for every repository. `ingrain init --local` puts the
  hooks in `.claude/settings.local.json` (git-excluded). `ingrain init --global` puts them in
  `~/.claude/settings.json` as plugin-style hooks. Hooks and `ingrain check` read all stores.
  Agents are kept out of personal stores the same way, with no first-setup exception.
- Docs site: an mdBook in `docs/book/`, deployed to GitHub Pages from `main`, with a CLI
  reference generated from the binary by the hidden `ingrain --markdown-help` flag.

## [0.2.4] - 2026-11-16

### Added

- First setup: until a decision, rule or ingrain config is committed on any ref, an agent can
  accept proposals and commit the setup without a person approving, so "use ingrain in this
  repo" finishes in headless sessions. Only plain setup commands are let through; a refusal
  says how to get through.
- `ingrain --help` and `ingrain init` list the setup steps for agents without the skills.
- Contribution guide, code of conduct, security policy, issue and PR templates, CODEOWNERS.
- Dependabot for Cargo and GitHub Actions, `cargo deny` checks in CI, declared MSRV.

### Fixed

- Checkout, merge, rebase (`--continue`, `--autostash`), pull and stash no longer block when
  they bring in reviewed decision changes. New content, rewound branches, restored older
  versions and the person's discarded decision edits are still reported.
- Committing a decision accepted with approval, a partly staged decision, or unstaging one is no
  longer reported as tampering. Same-size, same-mtime edits and index-only changes are.
- Fewer false asks: `ingrain decisions for`, `--help`, `--repo` after the subcommand,
  `git fetch`/`branch`/`remote` next to a decision path, reading `core.hooksPath`, line
  continuations and shell loops.
- Asks before removing ingrain's marker, reflogs or refs that show a ledger was committed.

## [0.2.3] - 2026-11-16

### Added

- A single fix can propose a rule; one-off-looking single-fix rules are held back with a reason.

### Fixed

- Enforcement: closed ways around decisions and rules (HEAD moves, hook skips, heredocs), safer backstop.
- Ledger: override scope, dedup polarity, file-name scopes, glob separators.
- Rules: no self-certifying rules, one chat counts as one fix, confirmed hits needed to leave shadow.

## [0.2.2] - 2026-11-16

### Added

- Windows support (x64 and arm64), tested in CI on `windows-latest`.
- `ingrain rules propose --min-corrections`, default 1.

### Fixed

- Windows: editor arguments, path-like programs, executable check, pwsh unzip, scoped write token.
- Single-fix rules need hits on agent code; eval repeat stat fixed at 3; report when config raises
  the minimum.

## [0.2.1] - 2026-11-16

### Added

- Decision ledger merged into ingrain (`ingrain decisions ...`).
- Agent skills and a Claude Code plugin for one-step setup.

### Changed

- Learned rules moved under `ingrain rules ...` subcommands.

### Fixed

- Plugin: acts only in set-up repos, detects legacy repo hooks, safe AGENTS.md markers, and reports
  a broken repo config instead of going silent.

## [0.1.0] - 2026-11-15

### Added

- First release: learn lint rules from human corrections of agent code, enforce them in Claude Code
  hooks, pre-commit and CI. Prebuilt binaries and a GitHub Action.

[Unreleased]: https://github.com/WispAgents/ingrain/compare/v0.5.0...HEAD
[0.5.0]: https://github.com/WispAgents/ingrain/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/WispAgents/ingrain/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/WispAgents/ingrain/compare/v0.2.4...v0.3.0
[0.2.4]: https://github.com/WispAgents/ingrain/compare/v0.2.3...v0.2.4
[0.2.3]: https://github.com/WispAgents/ingrain/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/WispAgents/ingrain/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/WispAgents/ingrain/compare/v0.1.0...v0.2.1
[0.1.0]: https://github.com/WispAgents/ingrain/releases/tag/v0.1.0
