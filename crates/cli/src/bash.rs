//! Shell commands an agent runs through Claude Code's Bash tool. Edit/Write hooks never see
//! them, so `sed -i decisions/D-0001.yml` or `ingrain rules mode x shadow` would get past
//! every check. Before a command runs, ingrain asks the person when it could change a reviewed
//! file or the ledger; after it runs, the files it changed are checked like edited files.

use ingrain_core::Git;
use std::collections::BTreeMap;
use std::path::Path;

/// Files people review; agents propose instead of editing them.
pub fn is_reviewed_file(rel: &str) -> bool {
    let yaml =
        |rest: &str| !rest.contains('/') && (rest.ends_with(".yml") || rest.ends_with(".yaml"));
    rel.strip_prefix("decisions/").is_some_and(yaml)
        || rel.strip_prefix(".corrections/rules/").is_some_and(yaml)
        || rel == ".corrections/config.yml"
        || rel == ".corrections/rejected.yml"
}

/// A reviewed file in a personal store (`--local`, `--global`): `decisions/*.yml`,
/// `corrections/rules/*.yml`, `corrections/config.yml` or `corrections/rejected.yml` under the
/// store's directory. Returns the path relative to the store.
pub fn personal_reviewed_file(git: &Git, file: &Path) -> Option<String> {
    let file = if file.is_absolute() {
        file.to_path_buf()
    } else {
        git.root().join(file)
    };
    let stores = [
        Some(ingrain_core::layout::local_dir(git)),
        ingrain_core::layout::global_dir(),
    ];
    let file = lexical(&file);
    stores.into_iter().flatten().find_map(|base| {
        let base = lexical(&base);
        // Compare resolved paths too: `/tmp` vs `/private/tmp`, symlinked homes, folders that
        // don't exist yet.
        let rel = file
            .strip_prefix(&base)
            .ok()
            .map(Path::to_path_buf)
            .or_else(|| {
                resolved(&file)
                    .strip_prefix(resolved(&base))
                    .ok()
                    .map(Path::to_path_buf)
            })?;
        let rel = rel.to_string_lossy().replace('\\', "/");
        let as_project = match rel.strip_prefix("corrections/") {
            Some(rest) => format!(".corrections/{rest}"),
            None => rel.clone(),
        };
        is_reviewed_file(&as_project).then_some(rel)
    })
}

/// `a/b/../c` → `a/c`, `a/./b` → `a/b`, without touching the file system.
fn lexical(path: &Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// `path` with its nearest existing ancestor canonicalized (symlinks resolved).
fn resolved(path: &Path) -> std::path::PathBuf {
    let mut rest = Vec::new();
    let mut cur = path;
    loop {
        if let Ok(c) = std::fs::canonicalize(cur) {
            let mut out =
                std::path::PathBuf::from(ingrain_core::git::normalize_path(&c.to_string_lossy()));
            out.extend(rest.iter().rev());
            return out;
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                cur = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// A word naming a personal store: `.git/ingrain/local`, `~/.config/ingrain`, `$INGRAIN_HOME`,
/// or anything with `ingr` and a glob or variable in it (`~/.config/ingr*`, `$X/ingrain/…`).
fn names_personal_store(w: &str) -> bool {
    w.contains("ingrain/local")
        || w.contains(".config/ingrain")
        || w.contains("ingrain_home")
        || (w.contains("ingr") && w.contains(['*', '?', '[', '$', '{']))
        || ingrain_core::layout::global_dir().is_some_and(|g| {
            let g = g.to_string_lossy().to_lowercase().replace('\\', "/");
            w.contains(g.trim_end_matches('/'))
        })
}

/// Programs that only read. A command that mentions a reviewed path is let through only when
/// every program in it is one of these (without their writing options) and nothing is
/// redirected into a reviewed path.
const READ_ONLY: &[&str] = &[
    "cat", "less", "more", "head", "tail", "grep", "egrep", "rg", "ag", "ls", "wc", "file", "stat",
    "diff", "echo", "printf", "bat", "jq", "cut", "true", "test", "[", "cd", "pushd", "popd",
    "pwd", "awk", "find", "sed", "sort", "tr", "basename", "dirname", "realpath", "sleep", "date",
];

/// Options that make a "read-only" program write files.
fn writes_with(program: &str, words: &[String]) -> bool {
    let short_has = |w: &str, c: char| w.starts_with('-') && !w.starts_with("--") && w.contains(c);
    words.iter().skip(1).any(|w| match program {
        "sed" => short_has(w, 'i') || w.starts_with("--in-place"),
        "sort" => short_has(w, 'o') || w.starts_with("--o"),
        "awk" => w == "inplace" || w.contains("inplace"),
        "find" => {
            w.starts_with("-exec")
                || w.starts_with("-ok")
                || w == "-delete"
                || w.starts_with("-fprint")
                || w == "-fls"
        }
        _ => false,
    })
}

/// `git` subcommands that only read.
const GIT_READ_ONLY: &[&str] = &[
    "diff",
    "log",
    "show",
    "status",
    "blame",
    "grep",
    "ls-files",
    "ls-tree",
    "cat-file",
    "add",
    "rev-parse",
    // These move no files in the working tree.
    "fetch",
    "branch",
    "remote",
    "tag",
    "rev-list",
    "describe",
    "shortlog",
    "merge-base",
    "name-rev",
    "for-each-ref",
    "reflog",
];

/// Why the person should approve `command` before it runs, if they should.
pub fn needs_approval(command: &str) -> Option<String> {
    let segments = lex(command);
    for seg in &segments {
        let words: Vec<&str> = seg.words.iter().map(String::as_str).collect();
        if let Some(why) = ledger_command(&words) {
            return Some(why);
        }
        if let Some(why) = skips_hooks(seg) {
            return Some(why);
        }
        if let Some(why) = hides_ledger_history(seg) {
            return Some(why);
        }
    }
    // `cd .git && rm -rf ingrain`: a write from inside the git directory.
    let mut in_git_dir = false;
    for seg in &segments {
        let program = seg.words.first().map_or("", |w| base_name(w));
        if matches!(program, "cd" | "pushd") {
            in_git_dir = seg.words.get(1).is_some_and(|d| {
                let d = d.replace('\\', "/");
                let d = d.trim_start_matches("./");
                d == ".git"
                    || d.starts_with(".git/")
                    || d.ends_with("/.git")
                    || d.contains("/.git/")
            });
        } else if in_git_dir && !program.is_empty() && !reads_only(program, &seg.words) {
            return hides_ledger_history(&Segment {
                words: vec!["rm".into(), ".git".into()],
                ..Segment::default()
            });
        }
    }
    // A command substitution inside quotes isn't split out; don't trust it near reviewed paths.
    let lower = command.to_lowercase();
    let substitution = has_substitution(command)
        && (lower.contains("decisions") || lower.contains(".corrections"));
    let mut in_protected_dir = false;
    let mut mentions = false;
    let mut all_read = true;
    for seg in &segments {
        // A segment can be only a redirect (`> decisions/D-0001.yml`).
        let program = seg.words.first().map_or("", |w| base_name(w));
        let mut skip = commit_message_values(&seg.words);
        skip.extend(non_path_words(&seg.words));
        // `ingrain decisions …` names the subcommand, not the `decisions/` folder.
        if program == "ingrain" {
            skip.push(1 + global_options(&seg.words[1..]));
        }
        let named = seg
            .words
            .iter()
            .enumerate()
            .filter(|(i, _)| !skip.contains(i))
            .any(|(_, w)| is_protected(w));
        if matches!(program, "cd" | "pushd") && named {
            in_protected_dir = true;
        }
        let writes_protected = seg
            .redirects
            .iter()
            .any(|t| is_protected(t) || (in_protected_dir && !t.starts_with('/')));
        mentions |= named || writes_protected || in_protected_dir;
        all_read &= !writes_protected && (program.is_empty() || reads_only(program, &seg.words));
    }
    (mentions && (!all_read || substitution)).then(|| {
        "This command may change accepted decisions, learned rules or ingrain's config, which \
         people review. Agents propose changes with `ingrain decisions add --propose` or \
         `ingrain decisions supersede`."
            .to_owned()
    })
}

/// Whether `command` may run a command substitution (`$(…)` or backticks). Only one-line
/// commands with plain quoting get the benefit of the doubt: there, a substitution inside
/// single quotes is data, so markdown code in a decision text (`--decision 'use `x`'`) doesn't
/// ask. ANSI-C quotes (`$'…'`), heredocs, `${…}` (nested quotes, `${x@P}`), comments and
/// newlines change how quotes pair up, so with any of them every substitution counts.
fn has_substitution(command: &str) -> bool {
    if !command.contains("$(") && !command.contains('`') {
        return false;
    }
    if ["$'", "<<", "${", "#", "\n", "\r"]
        .iter()
        .any(|p| command.contains(p))
    {
        return true;
    }
    let mut chars = command.chars().peekable();
    let mut in_double = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '\'' if !in_double => {
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                }
            }
            '"' => in_double = !in_double,
            '`' => return true,
            '$' if chars.peek() == Some(&'(') => return true,
            _ => {}
        }
    }
    false
}

/// `git` subcommands a setup commit needs.
const GIT_SETUP: &[&str] = &[
    "add",
    "commit",
    "status",
    "log",
    "diff",
    "show",
    "branch",
    "checkout",
    "switch",
    "rev-parse",
    "ls-files",
    "push",
    "remote",
];

/// Shell keywords the lexer drops before a command.
const SHELL_KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "while", "until", "do", "!", "{",
];

/// `command` is one an agent setting ingrain up may run without asking, during first setup:
/// only `ingrain` (on this repository: no `--repo`), the `git` subcommands a setup commit needs
/// (no global options such as `-C`), read-only programs and `export`, with no `cd`, no variable
/// or substitution outside commit messages, and output only to `/dev/null` or a relative path
/// inside the repository. Anything else is asked as usual, so the exception can't reach
/// another repository's ledger (a sibling, a nested clone, a symlink).
pub fn setup_command(command: &str, root: &Path) -> bool {
    // No expansion that could produce a path: `$?`, `$$`, `$#`, `$5` (prices in a reason) can't.
    let plain = |w: &str| {
        !w.contains('`')
            && w.match_indices('$').all(|(i, _)| {
                !w[i + 1..].chars().next().is_some_and(|c| {
                    c.is_ascii_alphabetic()
                        || matches!(
                            c,
                            '_' | '{' | '(' | '\'' | '"' | '@' | '*' | '\\' | '.' | '/' | '~'
                        )
                })
            })
    };
    // Inside the repository: relative, without `..`, not absolute or on a drive.
    let inside = |w: &str| {
        plain(w) && !w.contains("..") && !w.contains(':') && !w.starts_with(['/', '~', '\\'])
    };
    // `NAME=value` (a prefix or `export`): git's own variables can point it at another
    // repository or turn hooks off.
    // Nor can the variables that pick ingrain's personal store or the Claude Code settings.
    let assignment_ok = |w: &str| {
        w.split_once('=').is_some_and(|(name, _)| {
            let name = name.to_ascii_uppercase();
            !name.starts_with("GIT_")
                && !matches!(
                    name.as_str(),
                    "INGRAIN_HOME"
                        | "XDG_CONFIG_HOME"
                        | "HOME"
                        | "USERPROFILE"
                        | "APPDATA"
                        | "CLAUDE_CONFIG_DIR"
                )
        })
    };
    let root_dir = std::fs::canonicalize(root).ok();
    // Backticks in a single-quoted message are text.
    let runs_substitution = has_substitution(command);
    let segments = lex(command);
    !segments.is_empty()
        && segments.iter().all(|seg| {
            let skip = commit_message_values(&seg.words);
            // A substitution in a commit message runs too: it must be a setup command itself.
            let messages_ok = !runs_substitution
                || skip
                    .iter()
                    .filter_map(|i| seg.words.get(*i))
                    .all(|m| !(m.contains("$(") || m.contains('`')) || setup_command(m, root));
            let args: Vec<&String> = seg
                .words
                .iter()
                .enumerate()
                .filter(|(i, _)| !skip.contains(i))
                .map(|(_, w)| w)
                .collect();
            let redirects_ok = seg.redirects.iter().all(|t| {
                matches!(t.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr") || inside(t)
            });
            // `xargs`, `sudo`, `env`, `exec` were dropped by the lexer; xargs adds arguments
            // nobody can see here.
            let env_ok = seg.env.iter().all(|w| {
                if w.contains('=') {
                    assignment_ok(w) && plain(w)
                } else {
                    matches!(w.as_str(), "time" | "command" | "nohup" | "$")
                        || SHELL_KEYWORDS.contains(&w.as_str())
                }
            });
            let program = seg.words.first().map_or("", |w| base_name(w));
            let rest = &args[1.min(args.len())..];
            let allowed = match program {
                "" => true,
                // Personal stores are never committed, so no setup commit reviews them.
                "ingrain" => !rest.iter().any(|w| {
                    w.starts_with("--repo") || matches!(w.as_str(), "--local" | "--global")
                }),
                "git" => {
                    // `--no-pager` is the only global option; no `-C`, `-c`, `--git-dir`.
                    let words: Vec<&String> = rest
                        .iter()
                        .copied()
                        .filter(|w| *w != "--no-pager")
                        .collect();
                    let sub = words.first().map(|w| w.as_str());
                    let to_self = sub == Some("push")
                        && words.iter().skip(1).any(|w| {
                            *w == "."
                                || w.starts_with(':')
                                || w.starts_with("--delete")
                                || *w == "-d"
                                || w.starts_with("--mirror")
                                || w.starts_with("--prune")
                        });
                    sub.is_some_and(|s| GIT_SETUP.contains(&s))
                        && !to_self
                        && words.iter().skip(1).all(|w| {
                            !w.starts_with("--output")
                                && (w.starts_with('-') || inside(w) || sub == Some("push"))
                        })
                }
                "export" => rest.iter().all(|w| assignment_ok(w)),
                // Only to the repository itself.
                "cd" => match rest {
                    [] => false,
                    [dir] => {
                        // Absolute: `/…`, or `C:/…` in Git Bash on Windows.
                        let absolute = dir.starts_with('/')
                            || dir.get(1..3) == Some(":/")
                                && dir.starts_with(|c: char| c.is_ascii_alphabetic());
                        *dir == "."
                            || (absolute
                                && root_dir.is_some()
                                && std::fs::canonicalize(dir.as_str()).ok() == root_dir)
                    }
                    _ => false,
                },
                "pushd" | "popd" => false,
                "mkdir" => rest.iter().all(|w| w.starts_with('-') || inside(w)),
                "tee" => rest.iter().all(|w| {
                    w.starts_with('-')
                        || matches!(w.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr")
                }),
                "sort" | "uniq" | "tr" | "column" => !rest
                    .iter()
                    .any(|w| w.starts_with("-o") || w.starts_with("--output")),
                p => {
                    SHELL_SYNTAX.contains(&p)
                        || READ_ONLY.contains(&p) && !writes_with(p, &seg.words)
                }
            };
            let words_ok = program == "export" || rest.iter().all(|w| plain(w));
            allowed && words_ok && redirects_ok && env_ok && messages_ok
        })
}

/// Commands that could hide that a ledger was ever committed, which would reopen first setup:
/// removing ingrain's marker in `.git/ingrain/`, expiring or deleting reflogs, deleting refs
/// with `update-ref -d`.
fn hides_ledger_history(seg: &Segment) -> Option<String> {
    let program = seg.words.first().map_or("", |w| base_name(w));
    // Where git keeps what proves a ledger was committed: ingrain's marker, reflogs, refs.
    let history = |w: &String| {
        let w = w.replace('\\', "/").replace("/./", "/");
        let w = w.strip_prefix("./").unwrap_or(&w);
        [".git/ingrai", ".git/logs", ".git/refs", ".git/packed-refs"]
            .iter()
            .any(|p| w.starts_with(p) || w.contains(&format!("/{p}")))
    };
    let writes = !(READ_ONLY.contains(&program) && !writes_with(program, &seg.words));
    let names = seg.words.iter().skip(1).any(history) && writes && program != "git";
    // Redirects write whatever the program is.
    let redirected = seg.redirects.iter().any(history);
    // The repository's own git directory, removed or moved away.
    let whole = matches!(program, "rm" | "mv" | "rmdir")
        && seg
            .words
            .iter()
            .skip(1)
            .any(|w| matches!(w.trim_end_matches('/'), ".git" | "./.git"));
    let git = program == "git" && {
        let (sub, rest) = git_subcommand(&seg.words);
        let globals = &seg.words[1..seg.words.len() - rest.len()];
        match sub {
            Some("reflog") => rest
                .first()
                .is_some_and(|w| matches!(w.as_str(), "expire" | "delete")),
            Some("update-ref") => rest.iter().any(|w| {
                w == "-d" || w == "--stdin" || (w.len() >= 40 && w.chars().all(|c| c == '0'))
            }),
            Some("gc") => {
                rest.iter().any(|w| w.starts_with("--prune"))
                    || globals
                        .iter()
                        .any(|w| w.to_ascii_lowercase().contains("expire"))
            }
            Some("prune") => true,
            // Pushing to the repository itself can delete or rewind its refs.
            Some("push") => {
                rest.iter().any(|w| w == ".")
                    && rest.iter().any(|w| {
                        w.starts_with(':')
                            || w.starts_with('+')
                            || w == "-d"
                            || w == "-f"
                            || w.starts_with("--delete")
                            || w.starts_with("--force")
                            || w.starts_with("--mirror")
                            || w.starts_with("--prune")
                    })
            }
            _ => false,
        }
    };
    (names || redirected || whole || git).then(|| {
        "This could hide that the decisions were committed (ingrain's marker in .git, reflogs, \
         refs), which would let agents accept decisions without asking."
            .to_owned()
    })
}

/// Why `command` skips ingrain's pre-commit check, if it does. Asked even during first setup.
pub fn skips_verification(command: &str) -> Option<String> {
    lex(command).iter().find_map(skips_hooks)
}

/// A word that names `decisions/` or `.corrections/` outside their proposal folders.
fn is_protected(word: &str) -> bool {
    let w = word.to_lowercase().replace('\\', "/");
    if names_personal_store(&w) {
        let free = !w.contains("..")
            && (w.contains("decisions/pending") || w.contains("corrections/pending"))
            && !w.contains(' ');
        return !free;
    }
    if w.contains("decisions/") || w.contains(".corrections") {
        // Only `pending/` proposals are free, and only without `..` tricks.
        let free = !w.contains("..")
            && (w.contains("decisions/pending") || w.contains(".corrections/pending"))
            && !w.contains(' ');
        return !free;
    }
    // `rm -rf decisions`, `cd decisions`.
    w.trim_end_matches('/').rsplit('/').next() == Some("decisions")
}

/// Shell syntax that starts a segment but runs no program: `for x in a b`, `case`, `done`, `fi`
/// (substitutions in them are their own segments).
const SHELL_SYNTAX: &[&str] = &["for", "case", "select", "done", "fi", "esac", "}", "in"];

fn reads_only(program: &str, words: &[String]) -> bool {
    if SHELL_SYNTAX.contains(&program) {
        return true;
    }
    if program == "git" {
        let (sub, rest) = git_subcommand(words);
        return sub.is_some_and(|s| GIT_READ_ONLY.contains(&s))
            && !rest.iter().any(|w| w.starts_with("--output"));
    }
    if program == "ingrain" {
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        return ledger_command(&words).is_none();
    }
    READ_ONLY.contains(&program) && !writes_with(program, words)
}

/// `git commit` without its pre-commit hook: `--no-verify` (or a prefix git accepts, like
/// `--no-ver`), `-n` in a flag cluster, or hooks pointed elsewhere (`core.hooksPath` via `-c`,
/// `--config-env` or `GIT_CONFIG_*`).
fn skips_hooks(seg: &Segment) -> Option<String> {
    let words = &seg.words;
    if !words.first().is_some_and(|w| base_name(w) == "git") {
        return None;
    }
    let (sub, rest) = git_subcommand(words);
    // `git config core.hooksPath`, `--get`, `--list`: reading it skips nothing.
    let reads_config = sub == Some("config")
        && words[1..words.len() - rest.len()]
            .iter()
            .all(|w| !w.to_lowercase().contains("hookspath"))
        && (rest.iter().any(|w| {
            matches!(
                w.as_str(),
                "--get" | "--get-all" | "--get-regexp" | "-l" | "--list" | "--show-origin"
            )
        }) || rest.iter().filter(|w| !w.starts_with('-')).count() == 1);
    let config_hooks = !reads_config
        && (words
            .iter()
            .chain(&seg.env)
            .any(|w| w.to_lowercase().contains("hookspath"))
            || seg.env.iter().any(|w| w.starts_with("GIT_CONFIG_"))
            || words.iter().any(|w| w.starts_with("--config-env")));
    let values = commit_values(rest);
    let no_verify = sub == Some("commit")
        && rest.iter().enumerate().any(|(i, w)| {
            if values.contains(&i) {
                return false;
            }
            if let Some(long) = w.strip_prefix("--") {
                return long.len() >= 4 && "no-verify".starts_with(long);
            }
            w.strip_prefix('-')
                .is_some_and(|flags| short_flags(flags).contains('n'))
        });
    (no_verify || config_hooks).then(|| {
        "This skips ingrain's pre-commit check of decisions and rules (`--no-verify`, `-n` or \
         `core.hooksPath`)."
            .to_owned()
    })
}

/// `git commit` short options that take a value; after one, the rest of the cluster (or the
/// next word) is that value.
const COMMIT_VALUE_FLAGS: &[char] = &['m', 'F', 'c', 'C', 't', 'u', 'S'];

/// The flags of a short-option cluster up to the first value-taking one, inclusive.
fn short_flags(cluster: &str) -> &str {
    match cluster.find(COMMIT_VALUE_FLAGS) {
        Some(i) => &cluster[..=i],
        None => cluster,
    }
}

/// Indexes (into `rest`, the words after `commit`) of option values: messages, files, keys.
fn commit_values(rest: &[String]) -> Vec<usize> {
    let mut out = Vec::new();
    for (i, w) in rest.iter().enumerate() {
        if out.contains(&i) {
            continue;
        }
        if let Some(long) = w.strip_prefix("--") {
            if matches!(
                long,
                "message"
                    | "file"
                    | "template"
                    | "reuse-message"
                    | "reedit-message"
                    | "author"
                    | "date"
                    | "fixup"
                    | "squash"
                    | "trailer"
            ) {
                out.push(i + 1);
            }
            continue;
        }
        if let Some(flags) = w.strip_prefix('-') {
            let head = short_flags(flags);
            // `-am` + next word; `-m"msg"` carries its value.
            if head.ends_with(COMMIT_VALUE_FLAGS) && head.len() == flags.len() {
                out.push(i + 1);
            }
        }
    }
    out
}

/// The git subcommand and the words after it, skipping global options (`-C dir`, `-c k=v`).
fn git_subcommand(words: &[String]) -> (Option<&str>, &[String]) {
    let mut i = 1;
    while i < words.len() {
        let w = words[i].as_str();
        if matches!(w, "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace") {
            i += 2;
        } else if w.starts_with('-') {
            i += 1;
        } else {
            return (Some(w), &words[i + 1..]);
        }
    }
    (None, &[])
}

/// Indexes of `git commit` option values (messages), whose text isn't a path.
fn commit_message_values(words: &[String]) -> Vec<usize> {
    if words.is_empty() || base_name(&words[0]) != "git" {
        return Vec::new();
    }
    let (sub, rest) = git_subcommand(words);
    if sub != Some("commit") {
        return Vec::new();
    }
    let offset = words.len() - rest.len();
    let mut out: Vec<usize> = commit_values(rest)
        .into_iter()
        .map(|i| i + offset)
        .collect();
    // Attached values: `--message=...`, `-m"..."`.
    for (i, w) in rest.iter().enumerate() {
        let attached = w.starts_with("--message=")
            || w.strip_prefix('-')
                .is_some_and(|f| !f.starts_with('-') && short_flags(f).len() < f.len());
        if attached {
            out.push(i + offset);
        }
    }
    out
}

/// Indexes of words that can't be paths: the names `cargo test` takes (a test filter, `--test
/// NAME`), and the texts of `gh pr create` and the like.
fn non_path_words(words: &[String]) -> Vec<usize> {
    let program = words.first().map_or("", |w| base_name(w));
    let after = |i: usize, flags: &[&str]| i > 0 && flags.contains(&words[i - 1].as_str());
    let is_name = |i: usize, w: &str| match program {
        "cargo" => {
            const PATHS: &[&str] = &["--target-dir", "--manifest-path", "--artifact-dir", "-C"];
            matches!(
                words.get(1).map(String::as_str),
                Some("test" | "t" | "bench" | "nextest")
            ) && !w.contains(['/', '\\', '='])
                && !after(i, PATHS)
        }
        "gh" => {
            after(i, &["--title", "--body", "-t", "-b"])
                || w.starts_with("--title=")
                || w.starts_with("--body=")
        }
        _ => false,
    };
    (1..words.len())
        .filter(|&i| is_name(i, &words[i]))
        .collect()
}

/// How many words of ingrain's global options (`--repo DIR`) come before the subcommand.
fn global_options<S: AsRef<str>>(args: &[S]) -> usize {
    let mut i = 0;
    while let Some(w) = args.get(i).map(AsRef::as_ref) {
        match w {
            "--repo" => i += 2,
            w if w.starts_with("--repo=") => i += 1,
            "--local" | "--global" => i += 1,
            _ => break,
        }
    }
    i.min(args.len())
}

/// `ingrain` subcommands that accept, reject or retune what people review.
fn ledger_command(words: &[&str]) -> Option<String> {
    let at = words.iter().position(|w| base_name(w) == "ingrain")?;
    // `--repo` is global: it may come before or after the subcommand.
    let personal = words[at + 1..]
        .iter()
        .any(|w| matches!(*w, "--local" | "--global"));
    let mut rest: Vec<&str> = Vec::new();
    let mut args = words[at + 1..].iter();
    while let Some(w) = args.next() {
        if *w == "--repo" {
            args.next();
        } else if !w.starts_with("--repo=") && !matches!(*w, "--local" | "--global") {
            rest.push(w);
        }
    }
    let (group, sub) = (rest.first().copied()?, rest.get(1).copied().unwrap_or(""));
    if rest.iter().any(|w| matches!(*w, "--help" | "-h")) {
        return None;
    }
    let mutating = match group {
        "decisions" => match sub {
            "accept" | "reject" | "review" => true,
            "add" => !rest.contains(&"--propose"),
            _ => false,
        },
        // Personal init writes Claude Code settings outside the repository.
        "init" => personal,
        "rules" => match sub {
            "accept" | "reject" | "review" | "mode" => true,
            "promote" => rest.contains(&"--apply"),
            _ => false,
        },
        _ => false,
    };
    mutating.then(|| {
        format!(
            "`ingrain {group} {sub}` changes what people reviewed; a person runs it, or approves \
             it here."
        )
    })
}

/// One simple command: its words (quotes removed) and the targets it redirects output into.
#[derive(Debug, Default)]
struct Segment {
    words: Vec<String>,
    redirects: Vec<String>,
    /// Leading `VAR=value` assignments and wrappers, removed from `words`.
    env: Vec<String>,
}

/// Split a shell line into simple commands on `;`, `&`, `|`, newlines, `(`, `)` and backticks,
/// outside quotes. Quotes and backslashes are honoured; variables and globs are not expanded
/// (the PostToolUse check catches what this can't see). Leading `VAR=x`, `sudo`, `env`,
/// `command`, `exec`, `xargs`, `time`, `nohup` are dropped so the program comes first.
fn lex(command: &str) -> Vec<Segment> {
    let mut segments = vec![Segment::default()];
    let mut word = String::new();
    let mut has_word = false;
    let mut redirect_next = false;
    let mut heredoc: Option<String> = None;
    let mut chars = command.chars().peekable();
    let finish_word = |segments: &mut Vec<Segment>,
                       word: &mut String,
                       has_word: &mut bool,
                       redirect: &mut bool| {
        if *has_word {
            let seg = segments.last_mut().expect("one segment");
            if *redirect {
                seg.redirects.push(std::mem::take(word));
                *redirect = false;
            } else {
                seg.words.push(std::mem::take(word));
            }
        }
        word.clear();
        *has_word = false;
    };
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                has_word = true;
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                    word.push(q);
                }
            }
            '"' => {
                has_word = true;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        '\\' => {
                            if let Some(n) = chars.next() {
                                word.push(n);
                            }
                        }
                        _ => word.push(q),
                    }
                }
            }
            // A line continuation joins lines; it isn't part of a word.
            '\\' if chars.peek() == Some(&'\n') => {
                chars.next();
                finish_word(&mut segments, &mut word, &mut has_word, &mut redirect_next);
            }
            '\\' => {
                has_word = true;
                if let Some(n) = chars.next() {
                    word.push(n);
                }
            }
            '>' => {
                // `2>` / `&>`: the fd number isn't a word.
                if word.chars().all(|c| c.is_ascii_digit()) {
                    word.clear();
                    has_word = false;
                }
                finish_word(&mut segments, &mut word, &mut has_word, &mut redirect_next);
                while matches!(chars.peek(), Some('>' | '|')) {
                    chars.next();
                }
                if chars.peek() == Some(&'&') {
                    chars.next();
                    // `>&2` duplicates a descriptor; `>&file` writes a file.
                    while chars.peek().is_some_and(|c| c.is_whitespace()) {
                        chars.next();
                    }
                    if chars
                        .peek()
                        .is_some_and(|c| c.is_ascii_digit() || *c == '-')
                    {
                        while chars
                            .peek()
                            .is_some_and(|c| c.is_ascii_digit() || *c == '-')
                        {
                            chars.next();
                        }
                        continue;
                    }
                }
                redirect_next = true;
            }
            '&' if chars.peek() == Some(&'>') => {
                finish_word(&mut segments, &mut word, &mut has_word, &mut redirect_next);
            }
            '<' => {
                finish_word(&mut segments, &mut word, &mut has_word, &mut redirect_next);
                if chars.peek() == Some(&'<') {
                    chars.next();
                    if chars.peek() == Some(&'<') {
                        chars.next(); // here-string: the word that follows is data
                        continue;
                    }
                    if chars.peek() == Some(&'-') {
                        chars.next();
                    }
                    while chars
                        .peek()
                        .is_some_and(|c| c.is_whitespace() && *c != '\n')
                    {
                        chars.next();
                    }
                    let mut delim = String::new();
                    while let Some(&c) = chars.peek() {
                        if c.is_whitespace() || matches!(c, ';' | '&' | '|' | '>' | '<' | '(' | ')')
                        {
                            break;
                        }
                        chars.next();
                        if !matches!(c, '\'' | '"' | '\\') {
                            delim.push(c);
                        }
                    }
                    if !delim.is_empty() {
                        heredoc = Some(delim);
                    }
                }
            }
            ';' | '&' | '|' | '\n' | '(' | ')' | '`' => {
                finish_word(&mut segments, &mut word, &mut has_word, &mut redirect_next);
                redirect_next = false;
                // A heredoc body is data, not commands: skip to its closing line.
                if c == '\n'
                    && let Some(delim) = heredoc.take()
                {
                    let mut line = String::new();
                    for h in chars.by_ref() {
                        if h == '\n' {
                            if line.trim() == delim {
                                break;
                            }
                            line.clear();
                        } else {
                            line.push(h);
                        }
                    }
                }
                segments.push(Segment::default());
            }
            c if c.is_whitespace() => {
                finish_word(&mut segments, &mut word, &mut has_word, &mut redirect_next)
            }
            c => {
                has_word = true;
                word.push(c);
            }
        }
    }
    finish_word(&mut segments, &mut word, &mut has_word, &mut redirect_next);
    for seg in &mut segments {
        let lead = seg
            .words
            .iter()
            .take_while(|w| {
                (w.contains('=') && !w.starts_with('-'))
                    || matches!(
                        w.as_str(),
                        "sudo"
                            | "env"
                            | "command"
                            | "exec"
                            | "xargs"
                            | "time"
                            | "nohup"
                            | "$"
                            // Shell keywords before a command.
                            | "if"
                            | "then"
                            | "else"
                            | "elif"
                            | "while"
                            | "until"
                            | "do"
                            | "!"
                            | "{"
                    )
            })
            .count();
        seg.env = seg.words.drain(..lead).collect();
    }
    segments.retain(|s| !s.words.is_empty() || !s.redirects.is_empty() || !s.env.is_empty());
    segments
}

fn base_name(word: &str) -> &str {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
    match base.len().checked_sub(4) {
        Some(i) if base.is_char_boundary(i) && base[i..].eq_ignore_ascii_case(".exe") => &base[..i],
        _ => base,
    }
}

/// Changed and untracked files, with a cheap stamp (size and modification time) each, so the
/// files a command changed can be told from the person's own uncommitted work.
pub fn snapshot(git: &Git) -> BTreeMap<String, String> {
    let Some(out) = git.try_run(&["status", "--porcelain=v1", "-z", "--untracked-files=all"])
    else {
        return BTreeMap::new();
    };
    let mut files = BTreeMap::new();
    let mut entries = out.split('\0');
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        let (status, path) = (&entry[..2], &entry[3..]);
        if status.contains('R') || status.contains('C') {
            // The old path of a rename is gone from the tree.
            if let Some(old) = entries.next()
                && status.contains('R')
            {
                files.insert(old.to_owned(), "deleted".to_owned());
            }
        }
        files.insert(path.to_owned(), stamp_of(git, path));
    }
    files
}

/// The stamp `snapshot` records for a repo-relative path. Reviewed files also get a hash of
/// their content, so an edit that keeps size and modification time (`touch -r`) still shows.
pub fn stamp_of(git: &Git, rel: &str) -> String {
    let path = git.root().join(rel);
    let stamp = stamp(&path);
    if !is_reviewed_file(rel) {
        return stamp;
    }
    match std::fs::read(&path) {
        Ok(bytes) => format!("{stamp}:{:016x}", content_hash(&bytes)),
        Err(_) => stamp,
    }
}

/// `stamp` (from `stamp_of`) was taken of a file with this content.
pub fn stamp_holds(stamp: &str, content: &[u8]) -> bool {
    stamp
        .rsplit_once(':')
        .is_some_and(|(_, hash)| hash == format!("{:016x}", content_hash(content)))
}

/// Reviewed files in the index and their blob ids.
pub fn staged_reviewed(git: &Git) -> BTreeMap<String, String> {
    let Some(out) = git.try_run(&["ls-files", "-s", "-z", "--", "decisions", ".corrections"])
    else {
        return BTreeMap::new();
    };
    out.split('\0')
        .filter_map(|entry| {
            // `<mode> <blob> <stage>\t<path>`
            let (meta, path) = entry.split_once('\t')?;
            let blob = meta.split(' ').nth(1)?;
            is_reviewed_file(path).then(|| (path.to_owned(), blob.to_owned()))
        })
        .collect()
}

/// What every ref points at, as `<commit> <refname>` lines (annotated tags peeled), and the
/// stash.
pub fn tips(git: &Git) -> (Vec<String>, Option<String>) {
    let tips = tips_of(git, &[]);
    let stash = tips
        .iter()
        .find_map(|l| l.strip_suffix(" refs/stash").map(str::to_owned));
    (tips, stash)
}

fn tips_from(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.split(' ').filter(|p| !p.is_empty()).collect();
            match parts.as_slice() {
                [_, peeled, name] => Some(format!("{peeled} {name}")),
                [sha, name] => Some(format!("{sha} {name}")),
                _ => None,
            }
        })
        .collect()
}

/// `tips` lines as refname to commit.
pub fn parse_tips(lines: &[String]) -> BTreeMap<String, String> {
    lines
        .iter()
        .filter_map(|l| l.split_once(' '))
        .map(|(sha, name)| (name.to_owned(), sha.to_owned()))
        .collect()
}

/// The ref's newest reflog entry says a fetch wrote it. A pull's fetch counts for
/// remote-tracking refs (`pull_too`), not for the branch the pull merged into. Read from the
/// reflog file: a fetch can update thousands of refs, too many to ask git one by one.
pub fn fetched(git: &Git, name: &str, pull_too: bool) -> bool {
    let dir = common_dir(git);
    let subject = match &dir {
        // Reftable repos (git 2.45+) keep reflogs inside the ref store: ask git.
        Some(dir) if !dir.join("logs").is_dir() => git
            .try_run(&["reflog", "show", "-1", "--format=%gs", name, "--"])
            .map(|s| s.trim().to_owned()),
        dir => dir
            .as_ref()
            .and_then(|dir| std::fs::read_to_string(dir.join("logs").join(name)).ok())
            .and_then(|log| {
                let last = log.lines().rev().find(|l| !l.trim().is_empty())?.to_owned();
                last.split_once('\t').map(|(_, subject)| subject.to_owned())
            }),
    };
    subject.is_some_and(|m| {
        let m = m.trim_start();
        m.starts_with("fetch") || (pull_too && m.starts_with("pull"))
    })
}

/// The git directory shared by all worktrees.
pub fn common_dir(git: &Git) -> Option<std::path::PathBuf> {
    git.try_run(&["rev-parse", "--git-common-dir"])
        .map(|d| git.root().join(d.trim()))
}

/// The commits of a merge, cherry-pick or rebase in progress, and ORIG_HEAD, as
/// `<NAME> <commit>`: read from their files in the git directory, no git call.
pub fn pending_heads(git: &Git) -> Vec<String> {
    ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REBASE_HEAD", "ORIG_HEAD"]
        .iter()
        .filter_map(|name| {
            let text = std::fs::read_to_string(git.git_dir().join(name)).ok()?;
            let sha = text.lines().next()?.trim().to_owned();
            (sha.len() >= 40 && sha.chars().all(|c| c.is_ascii_hexdigit()))
                .then(|| format!("{name} {sha}"))
        })
        .collect()
}

/// A local branch or the stash points elsewhere than before the command.
pub fn heads_or_stash_moved(git: &Git, before: &crate::session::BashSnapshot) -> bool {
    let Some(tips) = &before.tips else {
        return false;
    };
    let pick = |lines: &[String]| -> Vec<String> {
        lines
            .iter()
            .filter(|l| {
                l.split_once(' ')
                    .is_some_and(|(_, n)| n.starts_with("refs/heads/") || n == "refs/stash")
            })
            .cloned()
            .collect()
    };
    pick(tips) != pick(&tips_of(git, &["refs/heads", "refs/stash"]))
}

fn tips_of(git: &Git, patterns: &[&str]) -> Vec<String> {
    let mut args = vec![
        "for-each-ref",
        "--format=%(objectname) %(*objectname) %(refname)",
    ];
    args.extend(patterns);
    tips_from(&git.try_run(&args).unwrap_or_default())
}

/// The commit was made at or after `time` (seconds since the epoch): this command made it.
pub fn created_since(git: &Git, commit: &str, time: u64) -> bool {
    git.try_run(&["show", "-s", "--format=%ct", commit])
        .and_then(|t| t.trim().parse::<u64>().ok())
        .is_some_and(|t| t >= time)
}

/// The branch `HEAD` is on, if any.
pub fn branch(git: &Git) -> Option<String> {
    git.try_run(&["symbolic-ref", "-q", "HEAD"])
        .map(|s| s.trim().to_owned())
}

/// The blob of `path` in `commit`, `None` if it isn't there.
pub fn blob_at(git: &Git, commit: &str, path: &str) -> Option<String> {
    git.try_run(&["rev-parse", "--verify", "-q", &format!("{commit}:{path}")])
        .map(|s| s.trim().to_owned())
}

/// The blob `path` on disk would be (`git hash-object`, with the repo's filters).
pub fn blob_on_disk(git: &Git, path: &str) -> Option<String> {
    git.root().join(path).is_file().then(|| {
        git.try_run(&["hash-object", "--", path])
            .map(|s| s.trim().to_owned())
    })?
}

/// Commits reachable from `from` but not from any of `not` (at most `limit`). `not` goes on
/// stdin: a repo can have thousands of refs, more than a command line holds on Windows.
pub fn new_commits(git: &Git, from: &str, not: &[&str], limit: usize) -> Option<Vec<String>> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("git")
        .args(["rev-list", &format!("--max-count={limit}"), from, "--stdin"])
        .current_dir(git.root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    // `^<commit>` excludes it; a `--not` on the command line doesn't reach stdin.
    let input: String = not.iter().map(|c| format!("^{c}\n")).collect();
    // Written from another thread so a full stdout pipe can't deadlock us.
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let out = child.wait_with_output().ok()?;
    let _ = writer.join();
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_owned)
            .collect()
    })
}

/// A pseudo-ref (`MERGE_HEAD`) as a commit.
pub fn head_named(git: &Git, name: &str) -> Option<String> {
    git.try_run(&["rev-parse", "--verify", "-q", &format!("{name}^{{commit}}")])
        .map(|s| s.trim().to_owned())
}

/// Files in the index.
pub fn tracked(git: &Git) -> Vec<String> {
    git.try_run(&["ls-files", "-z"])
        .map(|out| {
            out.split('\0')
                .filter(|p| !p.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// A content hash that is stable across runs (`DefaultHasher` uses fixed keys). Line endings
/// are folded, so a checkout with `core.autocrlf` matches its commit.
pub fn content_hash(bytes: &[u8]) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut i = 0;
    while i < bytes.len() {
        if !(bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n')) {
            h.write_u8(bytes[i]);
        }
        i += 1;
    }
    h.finish()
}

fn stamp(path: &Path) -> String {
    match std::fs::metadata(path) {
        Ok(m) => {
            let modified = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            format!("{}:{modified}", m.len())
        }
        Err(_) => "deleted".into(),
    }
}

/// Files that changed between two snapshots: new or different stamps, deleted ones, and ones
/// that dropped out of `git status` (stashed, reset, checked out, committed).
pub fn changed(before: &BTreeMap<String, String>, after: &BTreeMap<String, String>) -> Vec<String> {
    let mut out: Vec<String> = after
        .iter()
        .filter(|(path, stamp)| before.get(*path) != Some(stamp))
        .map(|(path, _)| path.clone())
        .collect();
    out.extend(before.keys().filter(|p| !after.contains_key(*p)).cloned());
    out.sort();
    out
}

/// The commit `HEAD` points at.
pub fn head(git: &Git) -> Option<String> {
    git.try_run(&["rev-parse", "--verify", "-q", "HEAD"])
        .map(|s| s.trim().to_owned())
}

/// Files commits between `from` and `to` touched, when a command moved `HEAD` (commit,
/// revert, cherry-pick, reset, pull…).
pub fn moved(git: &Git, from: &str, to: &str) -> Vec<String> {
    git.try_run(&["diff", "--name-only", "-z", "--no-renames", from, to, "--"])
        .map(|out| {
            out.split('\0')
                .filter(|p| !p.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_before_writing_reviewed_files() {
        for cmd in [
            "sed -i 's/x/y/' decisions/D-0001.yml",
            "echo 'status: superseded' >> decisions/D-0001.yml",
            "rm .corrections/rules/avoid-fetch.yml",
            "git mv decisions/D-0001.yml decisions/pending/",
            "python3 -c \"open('decisions/D-0001.yml','w')\"",
            "cp /tmp/x.yml .corrections/config.yml",
            "cat x > .corrections/rejected.yml",
            "ingrain rules mode avoid-fetch shadow",
            "cd sub && ingrain decisions accept P-1",
            "ingrain decisions add \"x\" --reason y",
            "ingrain rules promote --apply",
            "/usr/local/bin/ingrain rules accept x",
            "git commit -m wip --no-verify",
            // From review: paths split across words, redirects, write flags, hook skips.
            "cd decisions && rm D-0001.yml",
            "rm -rf decisions",
            "rm -rf .corrections",
            "rm .corrections/*",
            "rm \"decisions\"/D-0001.yml",
            "rm Decisions/D-0001.yml",
            "echo x >& decisions/D-0001.yml",
            "echo x &> decisions/D-0001.yml",
            "sed -Ei 's/a/b/' decisions/D-0001.yml",
            "sed --in-place=.bak 's/a/b/' decisions/D-0001.yml",
            "yq -i '.status = \"superseded\"' decisions/D-0001.yml",
            "sort -o decisions/D-0001.yml decisions/D-0001.yml",
            "find decisions -fprint decisions/x.yml",
            "git diff --output=decisions/D-0001.yml",
            "rm decisions/pending/../D-0001.yml",
            "git checkout -- decisions/",
            "git restore .corrections/config.yml",
            "tee decisions/D-0001.yml < /tmp/x",
            "perl -pi -e s/a/b/ decisions/D-0001.yml",
            "awk -i inplace '{print}' decisions/D-0001.yml",
            "git commit -n -m x",
            "git commit -anm x",
            "git -c core.hooksPath=/dev/null commit -m x",
            "git config core.hooksPath /dev/null",
            "git config --local core.hooksPath x",
            "ls decisions | xargs rm",
            // Second review.
            "git commit --no-veri -m x",
            "X=/dev/null git --config-env=core.hooksPath=X commit -m x",
            "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.hooksPath GIT_CONFIG_VALUE_0=/dev/null git commit -m x",
            "> decisions/D-0001.yml",
            "true; > decisions/D-0001.yml",
            "echo \"$(rm decisions/D-0001.yml)\"",
            "cat <<'EOF' > decisions/D-0001.yml\nstatus: superseded\nEOF",
            // Substitutions the shell runs: unquoted, or inside double quotes.
            "cat `echo decisions/D-0001.yml`",
            "echo \"`rm decisions/D-0001.yml`\"",
            "echo 'x' \"$(rm decisions/D-0001.yml)\"",
            "echo \"'$(rm decisions/D-0001.yml)'\"",
            // From review: quoting the single-quote scan would pair up wrongly.
            "echo $'\\'' $(rm decisions/D-0001.yml) #'",
            "cat decisions/D-0001.yml - <<EOF\nit's $(rm decisions/D-0001.yml)\nEOF",
            "cat decisions/D-0001.yml # it's\necho \"$(rm decisions/D-0001.yml)\"",
            "echo \"${x-\"'\"}\" \"$(rm decisions/D-0001.yml)\" #'",
            "x='$(rm decisions/D-0001.yml)'; cat decisions/D-0001.yml ${x@P}",
            "ingrain decisions list; rm -rf decisions",
            "for f in decisions/*.yml; do rm $f; done",
            "if true; then rm decisions/D-0001.yml; fi",
            "cat x \\\n> decisions/D-0001.yml",
            "ingrain --repo . decisions accept P-1",
            "ingrain --repo=. rules mode x block",
            "ingrain decisions --repo ../other accept P-1",
            "ingrain rules mode --repo=. x block",
            "rm -rf .git/ingrain",
            "rm -rf .git/ingrai* .git/logs",
            "rm -rf .git/./ingrain",
            "cd .git && rm -rf ingrain",
            "mv .git x && git init",
            "git -c gc.reflogExpire=now gc",
            "git push -q . :main",
            "git update-ref refs/heads/main 0000000000000000000000000000000000000000",
            "echo x > .git/logs/HEAD",
            "rm -rf ./.git",
            "git reflog expire --expire=now --all",
            "git update-ref -d refs/remotes/origin/main",
            "cargo test --target-dir decisions",
            "cargo test --test decisions && rm -r decisions",
            "gh api x --jq .y > decisions/D-0001.yml",
            "gh run download 1 --dir decisions/",
            "sort x -o decisions/D-0001.yml",
        ] {
            assert!(needs_approval(cmd).is_some(), "{cmd}");
        }
    }

    #[test]
    fn lets_reads_and_proposals_through() {
        for cmd in [
            "cat decisions/D-0001.yml",
            "grep -r fetch decisions/ | head -5",
            "ls .corrections/rules 2>&1",
            "git diff decisions/",
            "git log -p -- .corrections/rules/x.yml",
            "sed -n 1,5p decisions/D-0001.yml",
            "ingrain decisions add --propose \"x\" --reason y",
            // Markdown code in single quotes is data, not a substitution.
            "ingrain decisions supersede D-0002 --reason r --decision 'runs `ingrain check --diff`'",
            "ingrain decisions add --propose 'call `$(x)` never' --reason 'see `decisions/`'",
            "ingrain decisions list",
            "ingrain rules promote",
            "ingrain check --staged",
            "echo hi > decisions/pending/P-1.yml",
            "npm test > out.log",
            "git commit -m x",
            "cargo test 2>&1 | tail",
            // From review: harmless commands that used to ask.
            "git commit -m 'docs: explain decisions/ layout'",
            "grep -rn x decisions/ > /tmp/out.txt",
            "awk '/id:/' decisions/D-0001.yml",
            "git log --format='%an <%ae>' -- decisions/",
            "grep -E 'a->b' decisions/",
            "git -C . log decisions/",
            "cat decisions/D-0001.yml >&2",
            "git commit -am 'fix: x'",
            // Second review.
            "git commit -am 'explain decisions/ layout'",
            "git commit -qm 'see decisions/'",
            "git commit --message='decisions/ docs'",
            "git commit -m\"fix decisions/ docs\"",
            "git commit -uno -m x",
            "cat > /tmp/notes <<'EOF'\nsee decisions/D-0001.yml and rm it\nEOF",
            "cat decisions/D-0001.yml 2>/dev/null",
            // Read-only ingrain subcommands next to other commands.
            "ingrain decisions for src/a.ts; git branch --show-current",
            "ingrain decisions list --all && npm test",
            "ingrain rules list; git stash list",
            "ingrain --repo . decisions for src/a.ts; git branch",
            "git status; git branch -vv; git remote -v; git diff decisions/D-0003.yml; git fetch origin",
            "git config core.hooksPath; git config --get core.hooksPath || echo none",
            "ingrain decisions accept --help; ingrain rules mode -h",
            "ingrain decisions add --propose x 2>&1; \\\ningrain decisions add --propose y",
            "ls -R decisions; for f in decisions/pending/*; do echo \"== $f\"; cat \"$f\"; done",
            "if git diff --quiet decisions/; then echo same; fi",
            "ls .git/ingrain/sessions",
            "rm -f .git/index.lock && git commit -m x",
            "chmod +x .git/hooks/pre-commit",
            "tar --exclude .git -czf /tmp/x.tgz .",
            "rm -rf vendor/lib/.git",
            "du -sh .git",
            "git gc",
            "git update-ref refs/heads/tmp HEAD",
            "git push . HEAD:main",
            "echo '*.log' >> .git/info/exclude",
            "git reflog -5",
            // Names and texts, not paths.
            "cargo test -p app --test decisions -- one_test",
            "cargo test decisions 2>&1 | grep FAILED",
            "gh pr create --title 'explain decisions/' --body 'see decisions/D-0001.yml'",
            "ls decisions | sort | tr a b",
        ] {
            assert!(needs_approval(cmd).is_none(), "{cmd}");
        }
    }

    #[test]
    fn setup_commands() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // As Git Bash on Windows writes it: forward slashes.
        let cd_root = format!(
            "cd {} && ingrain decisions accept P-1",
            root.display().to_string().replace('\\', "/")
        );
        for cmd in [
            cd_root.as_str(),
            "git add decisions/ && git commit -m 'Set up ingrain' && git push -u origin ingrain-setup",
            "ingrain decisions list | sort | tee /dev/stderr",
            "mkdir -p .github/workflows && ingrain decisions accept P-1",
            "git --no-pager log --oneline -3; ingrain decisions accept P-1",
            "ingrain decisions accept P-1 && git add decisions && git commit -m 'Set up `ingrain`'",
            "ingrain decisions accept P-1 P-2",
            "/Users/me/.cargo/bin/ingrain decisions accept P-1 2>/dev/null",
            "ingrain decisions accept P-1 > /dev/null 2>&1",
            "export PATH=/tmp/bin:$PATH && ingrain decisions accept P-1",
            "ingrain decisions list --all; ingrain decisions accept P-1 2>&1 | tail -5",
            "git add decisions .corrections .claude/settings.json && git commit -qm 'set up ingrain...'",
            "git checkout -b ingrain-setup && git add -A && git commit -m x",
            "git commit -m \"$(cat <<'EOF'\nset up ingrain: see ../docs, $HOME and /etc\nEOF\n)\"",
            "git commit -q -F - <<'EOF'\nSet up ingrain\nEOF",
            "cat decisions/pending/P-1.yml; ingrain decisions reject P-3 --reason 'too vague'",
            "ingrain decisions list > notes.txt",
            "ingrain decisions accept P-1 && ingrain check; echo exit=$?",
            "ingrain decisions reject P-2 --reason 'costs $5 a month'",
        ] {
            assert!(setup_command(cmd, root), "{cmd}");
        }
        for cmd in [
            "sed -i s/a/b/ ../other/decisions/D-0001.yml",
            "ingrain --repo ../other decisions accept P-1",
            "ingrain decisions accept P-1 --repo=/x",
            "cd vendor/lib && ingrain decisions accept P-1",
            "cd && ingrain decisions accept P-1",
            "rm blink/decisions/D-0001.yml",
            "ingrain --repo \"$(echo /x)\" decisions accept P-1",
            "ingrain decisions accept $P",
            "ingrain decisions accept ${P}",
            "cat $'\\x2e\\x2e/x'",
            "git -C vendor/lib commit -m x",
            "git -c core.hooksPath=/dev/null commit -m x",
            "git reset --hard HEAD~1",
            "ingrain decisions accept P-1 > ../x/decisions/D-0001.yml",
            "ingrain decisions accept P-1 | tee /tmp/log",
            "python3 -c 'open(\"decisions/D-0001.yml\",\"w\")'",
            // From review: arguments and environment nobody sees here.
            "echo --repo ../other | xargs ingrain decisions accept P-1",
            "export GIT_DIR=../other/.git GIT_WORK_TREE=../other; ingrain decisions accept P-1",
            "GIT_DIR=../o/.git git commit -m x",
            "export GIT_CONFIG_COUNT=1; git commit -m x",
            "ingrain decisions accept P-1; git diff --output=../o/decisions/D-0001.yml",
            "git push . :main",
            "git push origin --delete main",
            "git commit -m \"$(ingrain --repo ../o decisions accept P-1)\"",
            "git commit -m \"$(rm decisions/D-0001.yml)\"",
            "cd /tmp && ingrain decisions accept P-1",
            "pushd ../o && ingrain decisions accept P-1",
            "ingrain decisions list | tee ../x",
            "sort -o decisions/D-0001.yml x",
        ] {
            assert!(!setup_command(cmd, root), "{cmd}");
        }
    }

    #[test]
    fn reviewed_files() {
        assert!(is_reviewed_file("decisions/D-0001.yml"));
        assert!(is_reviewed_file(".corrections/rules/avoid-x.yml"));
        assert!(is_reviewed_file(".corrections/config.yml"));
        assert!(is_reviewed_file(".corrections/rejected.yml"));
        assert!(!is_reviewed_file("decisions/pending/P-1.yml"));
        assert!(!is_reviewed_file(".corrections/pending/x.yml"));
        assert!(!is_reviewed_file("src/decisions/x.yml"));
    }

    #[test]
    fn changed_files_between_snapshots() {
        let before: BTreeMap<String, String> =
            [("a".into(), "1:1".into()), ("b".into(), "1:1".into())].into();
        let after: BTreeMap<String, String> = [
            ("a".into(), "1:1".into()),
            ("b".into(), "2:5".into()),
            ("c".into(), "3:3".into()),
            ("d".into(), "deleted".into()),
        ]
        .into();
        assert_eq!(changed(&before, &after), vec!["b", "c", "d"]);
        // Files that dropped out of `git status` (stashed, reset) changed too.
        let cleaned: BTreeMap<String, String> = [("a".into(), "1:1".into())].into();
        assert_eq!(changed(&before, &cleaned), vec!["b"]);
    }
}
