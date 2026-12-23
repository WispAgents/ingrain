---
name: ingrain-setup
description: Set up ingrain in the current repository so coding agents follow the team's recorded decisions and the lint rules learned from past corrections. Use when the user asks to set up or install ingrain, add a decision ledger, or stop agents from breaking conventions the team already agreed on.
---

# Set up ingrain in this repository

ingrain keeps the rules agents must follow in the repo (`decisions/` and `.corrections/rules/`),
shows the relevant ones before each edit, and blocks edits, commits and PRs that break them.

There are two kinds of rules:

- **Decisions** (`decisions/`): what the team states up front, as a sentence with a reason, a scope
  and optional checks. They are seeded in step 3 from docs and then recorded with `ingrain-decide`.
  Without checks they are only shown. With checks they deny a breaking edit before it lands.
- **Learned rules** (`.corrections/rules/`): ast-grep lint rules mined from corrections people made
  to agent code, run after edits in shadow, warn or block mode. They come later, from history (the
  `ingrain-rules` skill).

Follow these steps in order. Ask the user before installing software, accepting decisions,
committing or pushing.

## 1. Make sure the `ingrain` binary is installed

Run `ingrain --version`. If it works and prints 0.3.0 or later, go to step 2.

Otherwise ask the user, then install it with the first option that applies:

- macOS or Linux with Homebrew (`brew --version`): `brew install wispagents/tap/ingrain`
- Rust available (`cargo --version`): `cargo install --locked --git https://github.com/WispAgents/ingrain --tag v0.5.0 ingrain`
- Otherwise download the archive for this platform from https://github.com/WispAgents/ingrain/releases/latest
  and put the binary on the PATH:
  - macOS / Linux: `ingrain-<version>-<target>.tar.gz` (`aarch64-apple-darwin`, `x86_64-apple-darwin`,
    `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`)
  - Windows: `ingrain-<version>-x86_64-pc-windows-msvc.zip` (or `aarch64-pc-windows-msvc`); unzip
    `ingrain.exe` into a folder on the PATH

## 2. Initialize the repo

From the repository root:

```sh
ingrain init --agents-md
```

This creates `decisions/` and `.corrections/`, adds ingrain's hooks to `.claude/settings.json`
(they do nothing for teammates who don't have ingrain), installs a git pre-commit hook, and adds an
ingrain section to `AGENTS.md` for agents that don't run hooks (Cursor, Copilot…). If you are
Codex or the team uses it, add `--codex` (it writes `.codex/hooks.json`; tell the user to run
`/hooks` in Codex once to trust them). Drop
`--agents-md` if the user doesn't want AGENTS.md touched.

### Just for the user: `--local` and `--global`

If the user wants ingrain for themselves without committing anything to the repo, run
`ingrain init --local` instead: decisions and rules go to `.git/ingrain/local/` (ids `L-0001`), the
hooks to `.claude/settings.local.json` (excluded from git), and nothing lands in the working tree.
Skip steps 4 and 5 (no CI, nothing to commit). In step 3, proposals land in
`.git/ingrain/local/decisions/pending/`, and there is no first-setup exception: Claude Code asks
the user to approve `ingrain decisions accept` (and `init --local` itself), or the user runs it. For rules the user wants in every repository, run
`ingrain init --global` (store in `~/.config/ingrain/`, ids `G-0001`, hooks in
`~/.claude/settings.json`) and record them with `ingrain --global decisions add …`. Hooks and
`ingrain check` read the project, local and global stores together. If the ingrain plugin is
enabled, add `--no-claude`: the plugin's hooks already cover every repository.

## 3. Seed decisions from what the team already wrote down

If the repo has rule docs (`AGENTS.md`, `CLAUDE.md`, `CONTRIBUTING.md`, an ADR folder), propose
decisions from them. Use only the docs first: it's fast and cheap.

```sh
ingrain decisions extract --doc AGENTS.md --doc CONTRIBUTING.md --no-git --no-github --no-sessions
ingrain decisions list --all
```

Show the user the proposals, grouped by area, in a short list. Point out duplicates and anything
vague. Then:

- **Add checks before accepting**, where a decision can be checked mechanically. Edit the proposal
  file in `decisions/pending/` and add a `checks:` block:
  ```yaml
  checks:
    forbid_deps: [axios]            # package.json, pyproject.toml, requirements*.txt/.in, Pipfile, Cargo.toml, go.mod, Gemfile, composer.json
    forbid_imports: [node-fetch]
    forbid_patterns:
    - language: TypeScript
      pattern: fetch($$$A)          # ast-grep pattern
  ```
  Decisions without checks are still shown to agents; only checks can block.
- **Accept only what the user approves:** `ingrain decisions accept <P-ids…>`.
- **Reject the rest with a reason:** `ingrain decisions reject <P-id> --reason "<why>"`, so it isn't proposed again.

Until the first commit that contains decisions, rules or ingrain config, ingrain's hooks let you
accept, reject, edit proposals and commit: nothing reviewed exists yet, and people review the setup
commit like any other. After that commit, accepted records can't be edited by agents (the hook
refuses), `accept` and `reject` need the person's approval, and changes go through
`ingrain decisions supersede`. So finish steps 3 to 5 in one go, and run `ingrain decisions accept …` and the `git add` /
`git commit` as their own shell commands, without `cd`, variables or other programs in the same
call: only those are let through without asking.

## 4. Add the CI check (GitHub)

If the repo is on GitHub, add `.github/workflows/ingrain.yml`:

```yaml
name: ingrain
on: pull_request
jobs:
  check:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with: { fetch-depth: 0 }
      - uses: WispAgents/ingrain/action@v0.5.0
```

## 5. Commit on a branch

Create a branch and commit, by file name: `decisions/`, `.corrections/`, `.claude/settings.json`,
`AGENTS.md` and the workflow. Don't use `--no-verify`: the pre-commit hook must run. Don't push or
open a PR unless the user asks.

## 6. Show it working

Pick a file a decision covers and run `ingrain decisions for <path>`. Then tell the user, briefly:
how many decisions are live, which ones block, and how to add more (the `ingrain-decide` skill, or
`ingrain decisions add --propose "..."`). Learned rules come later, from corrections: see the
`ingrain-rules` skill. If the user wants to browse or review them in a window, tell them about
`ingrain viewer` (the desktop viewer).
