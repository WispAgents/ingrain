//! Dependency names declared by package manifests, so "adds dependency X" compares the
//! parsed set before and after a change instead of guessing from lines.

use serde_json::Value as Json;
use std::collections::BTreeSet;

/// Whether `path` is a manifest this module understands.
pub fn is_manifest(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(
        name,
        "package.json"
            | "pyproject.toml"
            | "Cargo.toml"
            | "go.mod"
            | "Pipfile"
            | "Gemfile"
            | "composer.json"
    ) || ((name.ends_with(".txt") || name.ends_with(".in"))
        && (name.contains("requirements") || path.contains("requirements/")))
}

/// Normalized dependency names in a manifest. `None` if it doesn't parse.
pub fn deps(path: &str, text: &str) -> Option<BTreeSet<String>> {
    // Editors on Windows may start the file with a byte order mark.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    Some(declared(path, text)?.into_iter().collect())
}

/// The first line that declares `dep` (a name from [`deps`]), 1-based. The name can be elsewhere
/// too (`name = "redis-app"`), so this asks the parser: with every later mention changed, the
/// manifest still has the dependency, and with this one changed too, it doesn't.
pub fn line_of(path: &str, text: &str, dep: &str) -> Option<u32> {
    // Same length as the text, so positions carry over.
    let comparable = |s: &str| {
        let s = s.to_ascii_lowercase();
        if ignores_separators(path) {
            s.replace(['_', '.'], "-")
        } else {
            s
        }
    };
    let dep = comparable(dep);
    let mentions: Vec<usize> = comparable(text)
        .match_indices(&dep)
        .map(|(at, _)| at)
        .collect();
    let has_with = |kept: usize| {
        let mut changed = String::with_capacity(text.len());
        let mut from = 0;
        for (i, at) in mentions.iter().enumerate().skip(kept) {
            changed.push_str(&text[from..*at]);
            changed.push_str(&format!("zz{i}zz")); // unique, so no key is there twice
            from = at + dep.len();
        }
        changed.push_str(&text[from..]);
        deps(path, &changed).is_some_and(|names| names.iter().any(|n| comparable(n) == dep))
    };
    if !has_with(mentions.len()) {
        return None;
    }
    // More mentions kept never lose the dependency, so the first that is enough can be searched.
    let (mut without, mut with) = (0, mentions.len());
    while without < with {
        let mid = (without + with) / 2;
        if has_with(mid) {
            with = mid;
        } else {
            without = mid + 1;
        }
    }
    let at = *mentions.get(with.checked_sub(1)?)?;
    Some(text[..at].matches('\n').count() as u32 + 1)
}

fn declared(path: &str, text: &str) -> Option<Vec<String>> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let mut out = Vec::new();
    match name {
        "package.json" => {
            let v: Json = serde_json::from_str(text).ok()?;
            for key in [
                "dependencies",
                "devDependencies",
                "peerDependencies",
                "optionalDependencies",
            ] {
                if let Some(map) = v[key].as_object() {
                    for (key, version) in map {
                        out.push(key.to_lowercase());
                        // `"http": "npm:axios@1"` installs axios.
                        if let Some(real) = version.as_str().and_then(|v| v.strip_prefix("npm:")) {
                            // The version's `@`, not the scope's in `@a/b@1`.
                            let version = real.rfind('@').filter(|i| *i > 0);
                            out.push(real[..version.unwrap_or(real.len())].to_lowercase());
                        }
                    }
                }
            }
        }
        "composer.json" => {
            let v: Json = serde_json::from_str(text).ok()?;
            for key in ["require", "require-dev"] {
                if let Some(map) = v[key].as_object() {
                    out.extend(map.keys().map(|k| k.to_lowercase()));
                }
            }
        }
        "Cargo.toml" => {
            let v: toml::Value = toml::from_str(text).ok()?;
            let mut tables = vec![&v];
            if let Some(targets) = v.get("target").and_then(|t| t.as_table()) {
                tables.extend(targets.values());
            }
            tables.extend(v.get("workspace"));
            for t in tables {
                for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
                    if let Some(map) = t.get(key).and_then(|d| d.as_table()) {
                        for (key, spec) in map {
                            out.push(normalize_crate(key));
                            // `http = { package = "reqwest" }` is reqwest.
                            if let Some(real) = spec.get("package").and_then(|p| p.as_str())
                                && real != key
                            {
                                out.push(normalize_crate(real));
                            }
                        }
                    }
                }
            }
        }
        "Pipfile" => {
            let v: toml::Value = toml::from_str(text).ok()?;
            for key in ["packages", "dev-packages"] {
                if let Some(map) = v.get(key).and_then(|d| d.as_table()) {
                    out.extend(map.keys().map(|k| normalize_python(k)));
                }
            }
        }
        "Gemfile" => {
            let mut comment = false;
            for line in text.lines() {
                comment = (comment || line.starts_with("=begin")) && !line.starts_with("=end");
                let Some(rest) = line.trim().strip_prefix("gem").filter(|_| !comment) else {
                    continue;
                };
                let rest = rest.trim_start_matches([' ', '\t', '(']);
                if let Some(q) = rest.chars().next().filter(|c| matches!(c, '\'' | '"')) {
                    out.extend(rest[1..].split(q).next().map(str::to_lowercase));
                }
            }
        }
        "pyproject.toml" => {
            let v: toml::Value = toml::from_str(text).ok()?;
            let mut specs: Vec<&str> = Vec::new();
            specs.extend(strings(
                v.get("project").and_then(|p| p.get("dependencies")),
            ));
            let tool = |name: &str| v.get("tool").and_then(|t| t.get(name));
            specs.extend(strings(
                v.get("build-system").and_then(|b| b.get("requires")),
            ));
            specs.extend(strings(tool("uv").and_then(|t| t.get("dev-dependencies"))));
            if let Some(envs) = tool("hatch")
                .and_then(|t| t.get("envs"))
                .and_then(|e| e.as_table())
            {
                for env in envs.values() {
                    specs.extend(strings(env.get("dependencies")));
                    specs.extend(strings(env.get("extra-dependencies")));
                }
            }
            for table in [
                v.get("project")
                    .and_then(|p| p.get("optional-dependencies")),
                v.get("dependency-groups"),
                tool("pdm").and_then(|t| t.get("dev-dependencies")),
            ] {
                if let Some(groups) = table.and_then(|g| g.as_table()) {
                    for g in groups.values() {
                        specs.extend(strings(Some(g)));
                    }
                }
            }
            out.extend(specs.iter().filter_map(|s| python_name(s)));
            if let Some(poetry) = tool("poetry") {
                let mut tables: Vec<&toml::Value> = ["dependencies", "dev-dependencies"]
                    .iter()
                    .filter_map(|k| poetry.get(*k))
                    .collect();
                if let Some(groups) = poetry.get("group").and_then(|g| g.as_table()) {
                    tables.extend(groups.values().filter_map(|g| g.get("dependencies")));
                }
                for t in tables.into_iter().filter_map(|t| t.as_table()) {
                    out.extend(
                        t.keys()
                            .filter(|k| *k != "python")
                            .map(|k| normalize_python(k)),
                    );
                }
            }
        }
        "go.mod" => {
            let mut block = "";
            for line in text.lines() {
                let t = line.split("//").next().unwrap_or("").trim();
                let (verb, rest) = match t.split_once([' ', '\t', '(']) {
                    _ if !block.is_empty() => (block, t),
                    Some((verb, rest)) => (verb, rest.trim()),
                    None => continue,
                };
                if t == ")" {
                    block = "";
                } else if block.is_empty() && t.ends_with('(') {
                    block = verb;
                } else if verb == "require" {
                    out.extend(rest.split_whitespace().next().map(str::to_lowercase));
                } else if verb == "replace"
                    // `replace a => b v1` builds with b; a path is this repository's own code.
                    && let Some(module) = rest
                        .split_once("=>")
                        .and_then(|(_, to)| to.split_whitespace().next())
                        .filter(|m| !m.starts_with(['.', '/']))
                {
                    out.push(module.to_lowercase());
                }
            }
        }
        _ => {
            for line in text.lines() {
                // A comment starts at the line's start or after a space: `…#egg=redis` isn't one.
                let comment = line
                    .match_indices('#')
                    .find(|(i, _)| *i == 0 || line[..*i].ends_with(char::is_whitespace));
                let t = line[..comment.map_or(line.len(), |(i, _)| i)].trim();
                // `-e git+https://…#egg=redis`
                let egg = || t.split_once("#egg=").or_else(|| t.split_once("&egg="));
                // Skips options, and prose in a file that only has the name of a requirements file.
                if is_requirement(t) {
                    out.extend(python_name(t));
                } else if let Some((_, egg)) = egg() {
                    out.extend(python_name(egg));
                }
            }
        }
    }
    Some(out)
}

fn strings(a: Option<&toml::Value>) -> Vec<&str> {
    a.and_then(|a| a.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
        .unwrap_or_default()
}

/// Whether a line is a requirement: a name, then nothing or a version, extras, marker, URL or
/// option. `requests need 2 GB` isn't one.
fn is_requirement(line: &str) -> bool {
    let after = line
        .trim_start_matches(|c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .trim_start();
    !line.starts_with('-')
        && (after.is_empty()
            || after.starts_with(['[', '<', '>', '=', '!', '~', ';', '@', '(', '\\'])
            || after.starts_with("--"))
}

/// The package name of a PEP 508 requirement (`redis[hiredis]>=5; python_version>'3.8'` → `redis`).
fn python_name(spec: &str) -> Option<String> {
    let end = spec
        .find(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_' || c == '.'))
        .unwrap_or(spec.len());
    let name = &spec[..end];
    (!name.is_empty()).then(|| normalize_python(name))
}

/// PEP 503: case-insensitive, runs of `-`, `_`, `.` are equivalent.
fn normalize_python(name: &str) -> String {
    let mut out = String::new();
    for c in name.to_lowercase().chars() {
        let c = if matches!(c, '-' | '_' | '.') { '-' } else { c };
        if !(c == '-' && out.ends_with('-')) {
            out.push(c);
        }
    }
    out
}

/// Whether a forbidden name matches a declared one (exact, after the manifest's normalization).
pub fn same(path: &str, declared: &str, forbidden: &str) -> bool {
    declared
        == if path.ends_with("Cargo.toml") {
            normalize_crate(forbidden)
        } else if ignores_separators(path) {
            normalize_python(forbidden)
        } else {
            forbidden.to_lowercase()
        }
}

/// Manifests of Python and Rust packages, whose names don't tell `-` from `_`.
fn ignores_separators(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(name, "Cargo.toml" | "pyproject.toml" | "Pipfile")
        || name.ends_with(".txt")
        || name.ends_with(".in")
}

/// crates.io takes `serde-json` and `serde_json` for the same crate.
fn normalize_crate(name: &str) -> String {
    name.to_lowercase().replace('_', "-")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(path: &str, text: &str) -> Vec<String> {
        deps(path, text).unwrap().into_iter().collect()
    }

    #[test]
    fn parses_manifests() {
        assert_eq!(
            set(
                "package.json",
                r#"{"name":"redis","dependencies":{"axios":"1"},"devDependencies":{"vitest":"1"}}"#
            ),
            vec!["axios", "vitest"]
        );
        assert_eq!(
            set(
                "pyproject.toml",
                "[project]\ndependencies = [\"Redis[hiredis]>=5\", \"typing_extensions\"]\n"
            ),
            vec!["redis", "typing-extensions"]
        );
        assert_eq!(
            set(
                "Cargo.toml",
                "[dependencies]\nserde = \"1\"\n[dependencies.redis]\nversion = \"0.25\"\n[target.'cfg(unix)'.dependencies]\nnix = \"0.29\"\n"
            ),
            vec!["nix", "redis", "serde"]
        );
        assert_eq!(
            set(
                "go.mod",
                "module x\n\nrequire (\n\tgithub.com/a/b v1.0.0\n\tgithub.com/a/bc v1.0.0 // indirect\n)\nrequire golang.org/x/net v0.1.0\n"
            ),
            vec!["github.com/a/b", "github.com/a/bc", "golang.org/x/net"]
        );
        assert_eq!(
            set(
                "requirements/dev.txt",
                "-r base.txt\nredis==5\n# comment\nrequests>=2\n"
            ),
            vec!["redis", "requests"]
        );
        assert!(
            is_manifest("requirements/dev.txt")
                && is_manifest("requirements.txt")
                && !is_manifest("notes.txt")
        );
        assert!(deps("package.json", "{ broken").is_none());
        for (path, text, want) in [
            (
                "Cargo.toml",
                "[workspace.dependencies]\nreqwest = \"1\"\n",
                "reqwest",
            ),
            (
                "Cargo.toml",
                "[dependencies]\nhttp = { package = \"reqwest\", version = \"1\" }\n",
                "reqwest",
            ),
            (
                "package.json",
                r#"{"dependencies":{"http":"npm:axios@1"}}"#,
                "axios",
            ),
            (
                "package.json",
                r#"{"dependencies":{"http":"npm:@a/b@1"}}"#,
                "@a/b",
            ),
            ("requirements.in", "redis\n", "redis"),
            (
                "requirements.txt",
                "-e git+https://x.y/z#egg=redis\n",
                "redis",
            ),
            (
                "pyproject.toml",
                "[tool.uv]\ndev-dependencies = [\"redis\"]\n",
                "redis",
            ),
            (
                "pyproject.toml",
                "[build-system]\nrequires = [\"redis\"]\n",
                "redis",
            ),
            (
                "pyproject.toml",
                "[tool.hatch.envs.test]\ndependencies = [\"redis\"]\n",
                "redis",
            ),
            ("Pipfile", "[packages]\nredis = \"*\"\n", "redis"),
            (
                "Gemfile",
                "group :x do\n  gem 'redis', '~> 5'\nend\n",
                "redis",
            ),
            (
                "composer.json",
                r#"{"require":{"guzzlehttp/guzzle":"^7"}}"#,
                "guzzlehttp/guzzle",
            ),
            (
                "go.mod",
                "module x\nrequire a/b v1\nreplace (\n\ta/b => c/d v1\n\te/f => ../f\n)\n",
                "c/d",
            ),
        ] {
            assert!(is_manifest(path), "{path}");
            assert!(set(path, text).iter().any(|d| d == want), "{path}: {text}");
        }
        assert!(same("Cargo.toml", "serde-json", "serde_json"));
        assert_eq!(
            set("package.json", r#"{"dependencies":{"x":"npm:é@1"}}"#),
            ["x", "é"]
        );
        assert_eq!(
            set("package.json", "\u{feff}{\"dependencies\":{\"x\":\"1\"}}"),
            ["x"]
        );
        assert!(set("requirements.txt", "# -e git+https://x/y#egg=redis\n").is_empty());
        assert_eq!(
            set(
                "system-requirements.txt",
                "a==1 # see #egg=foo\nb ; python_version > '3'\nc[d]>=1\ne @ https://x/e.zip\n\
                 f==1 --hash=sha256:0\n-e git+https://x/y#egg=g # why\nneeds 2 GB of memory\n- h\n\
                 i @ git+https://x/y#egg=j\n-e git+https://x/y#subdirectory=z&egg=k\n"
            ),
            ["a", "b", "c", "e", "f", "g", "i", "k"]
        );
        assert!(set("Gemfile", "=begin\ngem 'a'\n=end\n").is_empty());
        assert!(is_manifest("dev-requirements.txt"));
        assert!(same(
            "pyproject.toml",
            "typing-extensions",
            "Typing_Extensions"
        ));
        assert!(!same("go.mod", "github.com/a/bc", "github.com/a/b"));
    }

    #[test]
    fn finds_the_declaring_line() {
        let line = |path, text, dep| line_of(path, text, dep);
        let cargo = "[package]\nname = \"redis-app\"\n# redis\n[dependencies]\nredis-om = \"1\"\nredis = \"1\"\n";
        assert_eq!(line("Cargo.toml", cargo, "redis"), Some(6));
        let table = "[package]\nname = \"x\"\n[dependencies.serde_json]\nversion = \"1\"\n";
        assert_eq!(line("Cargo.toml", table, "serde-json"), Some(3));
        let py = "[project]\nname = \"redis\"\ndependencies = [\n  \"Redis>=5\",\n]\n";
        assert_eq!(line("pyproject.toml", py, "redis"), Some(4));
        let twice = "[dependencies]\na = \"1\"\n[dev-dependencies]\na = \"1\"\n";
        assert_eq!(line("Cargo.toml", twice, "a"), Some(2));
        let dotted = "[dependencies]\nreqwest.version = \"1\"\nreqwest.features = [\"json\"]\n";
        assert_eq!(line("Cargo.toml", dotted, "reqwest"), Some(2));
        let same = "[dependencies]\n\nreqwest = { package = \"reqwest\", version = \"1\" }\n";
        assert_eq!(line("Cargo.toml", same, "reqwest"), Some(3));
        // Thousands of similar names are still quick: a few parses, not one for each.
        let many: String = (0..3000).map(|i| format!("redis-{i} = \"1\"\n")).collect();
        let many = format!("[dependencies]\n{many}redis = \"1\"\n");
        assert_eq!(line("Cargo.toml", &many, "redis"), Some(3002));
        assert_eq!(line("Cargo.toml", twice, "b"), None);
    }
}
