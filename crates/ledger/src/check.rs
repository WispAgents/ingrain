//! Deterministic checks of changed code against live decisions.
//!
//! Only added lines count, so existing code never fails a check. A line (or the line above)
//! carrying `decisions-ignore D-0012: <reason>` overrides that decision there; a reason is required.

use crate::manifest;
use crate::record::Record;
use crate::scope::Scope;
use ingrain_core::LineRange;
use ingrain_engine::{CompiledRule, Parsed, code, imports};
use std::collections::HashMap;

/// One file as it will be after the change.
pub struct Target {
    pub path: String,
    pub content: String,
    /// Added lines (1-based). `None` means the whole file counts as added.
    pub added: Option<Vec<LineRange>>,
    /// The file before the change (`None` for a new file). Used to compare manifests and
    /// notebooks.
    pub before: Option<String>,
}

impl Target {
    fn is_added(&self, line: u32) -> bool {
        self.added
            .as_ref()
            .is_none_or(|r| r.iter().any(|r| r.contains(line)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub decision: String,
    pub path: String,
    pub line: u32,
    /// What broke the decision, e.g. "imports `axios`".
    pub what: String,
    pub code: String,
    /// Set when the line carries a `decisions-ignore` comment with a reason.
    pub overridden: Option<String>,
}

/// Compiled checks for a set of decisions, reusable across files.
pub struct Checker<'a> {
    records: Vec<&'a Record>,
    patterns: HashMap<String, Vec<CompiledRule>>,
}

impl<'a> Checker<'a> {
    /// Live decisions with checks. Patterns that don't compile are reported and skipped.
    pub fn new(records: &'a [Record]) -> Self {
        let records: Vec<&Record> = records
            .iter()
            .filter(|r| r.is_live() && !r.checks.is_empty())
            .collect();
        let mut patterns = HashMap::new();
        for r in &records {
            let compiled: Vec<CompiledRule> = r
                .checks
                .forbid_patterns
                .iter()
                .enumerate()
                .filter_map(|(i, p)| {
                    let yaml = format!(
                        "id: {}-{i}\nlanguage: {}\nrule:\n  pattern: {}\nmessage: x\n",
                        r.id,
                        serde_json::to_string(&p.language).expect("string serializes"),
                        serde_json::to_string(&p.pattern).expect("string serializes")
                    );
                    CompiledRule::compile(&yaml)
                        .map_err(|e| {
                            eprintln!("decisions: {} pattern `{}` skipped: {e:#}", r.id, p.pattern)
                        })
                        .ok()
                })
                .collect();
            patterns.insert(r.id.clone(), compiled);
        }
        Self { records, patterns }
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn check(&self, target: &Target) -> Vec<Violation> {
        let code = code::of(&target.path, &target.content);
        // A notebook is checked as the code of its cells, and reported on the file's lines.
        if let Some(code) = &code
            && let Some(added) =
                code.added_lines(target.before.as_deref(), |line| target.is_added(line))
        {
            let cells = Target {
                path: target.path.clone(),
                content: code.text.clone(),
                added: Some(added.iter().map(|n| LineRange::new(*n, *n)).collect()),
                before: None,
            };
            let mut found = self.check_code(&cells, Some(Parsed::new(code.lang, &code.text)));
            for v in &mut found {
                v.line = code.file_line(v.line);
            }
            return found;
        }
        self.check_code(target, code.map(|c| Parsed::new(c.lang, &c.text)))
    }

    fn check_code(&self, target: &Target, parsed: Option<Parsed>) -> Vec<Violation> {
        let lines: Vec<&str> = target.content.lines().collect();
        let imported = match &parsed {
            Some(p)
                if self
                    .records
                    .iter()
                    .any(|r| !r.checks.forbid_imports.is_empty()) =>
            {
                imports(p)
            }
            _ => Vec::new(),
        };
        let new_deps = added_deps(target);
        let mut out = Vec::new();
        for r in &self.records {
            // Dependency decisions are about the project, so they apply to every manifest.
            for dep in &new_deps {
                if let Some(forbidden) = r
                    .checks
                    .forbid_deps
                    .iter()
                    .find(|f| manifest::same(&target.path, dep, f))
                {
                    let line = manifest::line_of(&target.path, &target.content, dep).unwrap_or(1);
                    out.push(violation(
                        r,
                        target,
                        &lines,
                        line,
                        format!("adds dependency `{forbidden}`"),
                    ));
                }
            }
            if Scope::of(r)
                .matches(&target.path, Some(&target.content))
                .is_none()
            {
                continue;
            }
            for import in &imported {
                for forbidden in &r.checks.forbid_imports {
                    // The line that brings the forbidden module in. Taking one more name from a
                    // module that was already imported adds nothing new.
                    let Some((_, line)) = import
                        .path
                        .iter()
                        .find(|(name, _)| module_matches(name, forbidden))
                        .filter(|(_, line)| target.is_added(*line))
                    else {
                        continue;
                    };
                    let what = format!("imports `{}`", import.name());
                    let mut v = violation(r, target, &lines, *line, what);
                    if v.overridden.is_none() {
                        v.overridden = ignore_reason(&lines, import.statement, &r.id);
                    }
                    out.push(v);
                }
            }
            if let Some(parsed) = &parsed {
                for rule in self.patterns.get(&r.id).into_iter().flatten() {
                    for hit in rule.scan(parsed) {
                        let added = (hit.start_line..=hit.end_line).any(|l| target.is_added(l));
                        if added {
                            out.push(violation(
                                r,
                                target,
                                &lines,
                                hit.start_line,
                                format!("matches `{}`", hit.matched),
                            ));
                        }
                    }
                }
            }
        }
        out.sort_by(|a, b| {
            a.path
                .cmp(&b.path)
                .then(a.line.cmp(&b.line))
                .then(a.decision.cmp(&b.decision))
                // One of several on a line is reported: not one that is overridden.
                .then(a.overridden.is_some().cmp(&b.overridden.is_some()))
        });
        out.dedup_by(|a, b| a.decision == b.decision && a.path == b.path && a.line == b.line);
        out
    }
}

fn violation(r: &Record, t: &Target, lines: &[&str], line: u32, what: String) -> Violation {
    Violation {
        decision: r.id.clone(),
        path: t.path.clone(),
        line,
        what,
        code: lines
            .get(line as usize - 1)
            .map(|l| l.trim().chars().take(160).collect())
            .unwrap_or_default(),
        overridden: ignore_reason(lines, line, &r.id),
    }
}

/// `decisions-ignore <id>: <reason>` on the line, or on the line above when that line is only
/// the comment (a trailing comment on the line above covers that line, not this one).
fn ignore_reason(lines: &[&str], line: u32, id: &str) -> Option<String> {
    let idx = line as usize - 1;
    let above = idx
        .checked_sub(1)
        .filter(|&i| lines.get(i).is_some_and(|l| is_comment_only(l)));
    for i in [above, Some(idx)].into_iter().flatten() {
        let Some(text) = lines.get(i) else { continue };
        for (pos, _) in text.match_indices("decisions-ignore") {
            let rest = text[pos + "decisions-ignore".len()..].trim_start();
            let Some(after) = rest.strip_prefix(id) else {
                continue;
            };
            if after.starts_with(|c: char| c.is_alphanumeric()) {
                continue;
            }
            let reason = after.trim_start().strip_prefix(':').map(|r| {
                r.split("decisions-ignore")
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .trim_end_matches("*/")
                    .trim_end_matches("-->")
                    .trim()
                    .to_owned()
            });
            if let Some(r) = reason.filter(|r| !r.is_empty()) {
                return Some(r);
            }
        }
    }
    None
}

/// A line holding nothing but a comment.
/// A line holding only a comment (so an ignore on it covers the next line). Shared by decision
/// and rule overrides.
pub fn is_comment_only(line: &str) -> bool {
    let t = line.trim();
    // `#include`, `#[derive]`, `#!`: code that starts with `#`.
    const HASH_CODE: &[&str] = &[
        "#[",
        "#!",
        "#include",
        "#define",
        "#if",
        "#else",
        "#endif",
        "#import",
        "#pragma",
        "#undef",
        "#region",
        "#endregion",
    ];
    if t.starts_with('#') {
        return !HASH_CODE.iter().any(|c| t.starts_with(c));
    }
    // `-- note` (SQL, Lua, Haskell), not `--i;`.
    if let Some(rest) = t.strip_prefix("--") {
        return rest.is_empty() || rest.starts_with(' ') || rest.starts_with('-');
    }
    ["//", "/*", "<!--", "{/*", "*", ";"]
        .iter()
        .any(|m| t.starts_with(m))
}

/// Dependencies the change adds to a manifest (empty for other files or unparsable ones).
fn added_deps(t: &Target) -> Vec<String> {
    if !manifest::is_manifest(&t.path) {
        return Vec::new();
    }
    let Some(after) = manifest::deps(&t.path, &t.content) else {
        return Vec::new();
    };
    let before = t
        .before
        .as_deref()
        .and_then(|b| manifest::deps(&t.path, b))
        .unwrap_or_default();
    after.difference(&before).cloned().collect()
}

/// `requests` forbids `requests` and `requests.adapters`; `api/` forbids `../api/client`
/// but not `../rapi/client`. Matching is on whole segments.
fn module_matches(module: &str, forbidden: &str) -> bool {
    let forbidden = forbidden.trim();
    if module == forbidden
        || [".", "/", "::", "\\"]
            .iter()
            .any(|sep| module.starts_with(&format!("{forbidden}{sep}")))
    {
        return true;
    }
    let want: Vec<&str> = forbidden
        .trim_matches('/')
        .trim_start_matches("./")
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let have: Vec<&str> = module.split('/').collect();
    forbidden.contains('/')
        && !want.is_empty()
        && have.windows(want.len()).any(|w| w == want.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{Checks, PatternCheck, Status};

    fn rec(checks: Checks, scope: &[&str]) -> Record {
        Record {
            id: "D-0007".into(),
            decision: "x".into(),
            scope: scope.iter().map(|s| s.to_string()).collect(),
            status: Status::Accepted,
            checks,
            ..Default::default()
        }
    }

    fn target(path: &str, content: &str, added: Option<Vec<LineRange>>) -> Target {
        Target {
            path: path.into(),
            content: content.into(),
            added,
            before: None,
        }
    }

    #[test]
    fn module_names_match_on_whole_segments() {
        assert!(module_matches("requests.adapters", "requests"));
        assert!(!module_matches("requests_toolbelt", "requests"));
        assert!(module_matches("GuzzleHttp\\Client", "GuzzleHttp"));
        assert!(module_matches("../api/client", "api/"));
        assert!(!module_matches("../rapi/client", "api/"));
        assert!(!module_matches(
            "@aws-sdk/client-s3-extra",
            "@aws-sdk/client-s3"
        ));
    }

    #[test]
    fn imports_are_found_however_they_are_written() {
        let records = vec![rec(
            Checks {
                forbid_imports: ["axios", "requests", "reqwest", "tokio::fs", "google.genai"]
                    .map(String::from)
                    .into(),
                ..Default::default()
            },
            &[],
        )];
        let checker = Checker::new(&records);
        let lines = |path: &str, src: &str| -> Vec<u32> {
            let found = checker.check(&target(path, src, None));
            found.iter().map(|v| v.line).collect()
        };
        for (path, src, line) in [
            ("a.py", "import os, requests\n", 1),
            ("a.py", "import os; import requests\n", 1),
            ("a.py", "from google import genai\n", 1),
            ("a.py", "x = __import__('requests')\n", 1),
            (
                "n.ipynb",
                "{\"cells\":[\n{\"cell_type\":\"code\",\"source\":\"import os\\nimport requests\"}]}",
                2,
            ),
            ("a.rs", "use reqwest::Client; // http\n", 1),
            ("a.rs", "pub(crate) use reqwest::Client;\n", 1),
            ("a.rs", "use tokio::{\n    io,\n    fs,\n};\n", 3),
            ("a.rs", "async fn f() { reqwest::get(U).await; }\n", 1),
            ("a.ts", "import type { A } from\n  'axios';\n", 2),
            ("a.ts", "import b from 'b'; import a from 'axios';\n", 1),
            (
                "A.vue",
                "<template>\n  <p>é</p>\n</template>\n<script setup lang=\"ts\">\nimport a from 'axios'\n</script>\n",
                5,
            ),
        ] {
            assert_eq!(lines(path, src), [line], "{path}: {src}");
        }
        for (path, src) in [
            ("a.py", "\"\"\"\nfrom requests import x\n\"\"\"\n"),
            ("a.py", "from . import requests\n"),
            ("a.ts", "// const a = require('axios')\n"),
            ("a.rs", "use tokio::io;\nuse crate::reqwest::X;\n"),
            ("A.vue", "<template>\nimport a from 'axios'\n</template>\n"),
            (
                "n.ipynb",
                r#"{"cells":[{"cell_type":"markdown","source":"import requests"}]}"#,
            ),
        ] {
            assert!(lines(path, src).is_empty(), "{path}: {src}");
        }
    }

    #[test]
    fn extending_an_existing_import_is_not_a_new_import() {
        let records = vec![rec(
            Checks {
                forbid_imports: vec!["reqwest".into()],
                ..Default::default()
            },
            &[],
        )];
        let checker = Checker::new(&records);
        let src = "use reqwest::{\n    Client,\n    Response,\n};\n";
        let added = |line| Some(vec![LineRange::new(line, line)]);
        assert!(checker.check(&target("a.rs", src, added(3))).is_empty());
        assert_eq!(checker.check(&target("a.rs", src, added(1))).len(), 1);
        // The comment above a statement covers all of it.
        let src = "// decisions-ignore D-0007: streaming\nimport {\n  a,\n} from 'reqwest';\n";
        let found = checker.check(&target("a.ts", src, None));
        assert_eq!(found[0].overridden.as_deref(), Some("streaming"));
    }

    #[test]
    fn checks_only_added_lines_in_scope() {
        let records = vec![rec(
            Checks {
                forbid_imports: vec!["axios".into()],
                forbid_patterns: vec![PatternCheck {
                    language: "TypeScript".into(),
                    pattern: "fetch($$$A)".into(),
                }],
                ..Default::default()
            },
            &["src/**"],
        )];
        let checker = Checker::new(&records);
        let content = "import axios from 'axios';\nconst a = fetch(u);\nconst b = fetch(v);\n";
        let found = checker.check(&target(
            "src/a.ts",
            content,
            Some(vec![LineRange::new(3, 3)]),
        ));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line, 3);
        let all = checker.check(&target("src/a.ts", content, None));
        assert_eq!(all.len(), 3);
        assert!(
            checker
                .check(&target("test/a.ts", content, None))
                .is_empty()
        );
    }

    #[test]
    fn deps_apply_to_manifests_regardless_of_scope() {
        let records = vec![rec(
            Checks {
                forbid_deps: vec!["axios".into(), "redis".into()],
                ..Default::default()
            },
            &["src/**"],
        )];
        let checker = Checker::new(&records);
        let pkg =
            "{\n  \"name\": \"redis\",\n  \"dependencies\": {\n    \"axios\": \"^1.0.0\"\n  }\n}\n";
        assert_eq!(
            checker.check(&target("package.json", pkg, None)).len(),
            1,
            "the package name isn't a dependency"
        );
        let mut had = target("package.json", pkg, None);
        had.before = Some(pkg.into());
        assert!(
            checker.check(&had).is_empty(),
            "already a dependency before the change"
        );
        let req = "redis==5.0\nredis-om==1\n";
        assert_eq!(
            checker.check(&target("requirements.txt", req, None)).len(),
            1
        );
        let py = "[project]\ndependencies = [\"redis>=5\"]\n";
        assert_eq!(checker.check(&target("pyproject.toml", py, None)).len(), 1);
    }

    #[test]
    fn a_dependency_can_be_overridden_where_it_is_declared() {
        let records = vec![rec(
            Checks {
                forbid_deps: vec!["redis".into()],
                ..Default::default()
            },
            &[],
        )];
        let toml = "[package]\nname = \"redis-app\"\n[dependencies]\n# decisions-ignore D-0007: cache\nredis = \"1\"\n";
        let found = Checker::new(&records).check(&target("Cargo.toml", toml, None));
        assert_eq!(found[0].line, 5);
        assert_eq!(found[0].overridden.as_deref(), Some("cache"));
    }

    #[test]
    fn overrides_need_a_reason() {
        let records = vec![rec(
            Checks {
                forbid_imports: vec!["axios".into()],
                ..Default::default()
            },
            &[],
        )];
        let checker = Checker::new(&records);
        let with = "// decisions-ignore D-0007: legacy upload path\nimport axios from 'axios';\n";
        let without = "import axios from 'axios'; // decisions-ignore D-0007\n";
        assert_eq!(
            checker.check(&target("a.ts", with, None))[0]
                .overridden
                .as_deref(),
            Some("legacy upload path")
        );
        assert_eq!(
            checker.check(&target("a.ts", without, None))[0].overridden,
            None
        );
    }

    #[test]
    fn trailing_override_on_the_line_above_does_not_cover_a_new_line() {
        let records = vec![rec(
            Checks {
                forbid_imports: vec!["axios".into()],
                ..Default::default()
            },
            &[],
        )];
        let checker = Checker::new(&records);
        let after = "import a from 'axios'; // decisions-ignore D-0007: legacy upload\nimport b from 'axios';\n";
        let v = checker.check(&target("a.ts", after, Some(vec![LineRange::new(2, 2)])));
        assert_eq!(v.len(), 1, "{v:?}");
        assert_eq!(v[0].line, 2);
        assert_eq!(v[0].overridden, None);
        for comment in [
            "# decisions-ignore D-0007: ok",
            "  /* decisions-ignore D-0007: ok */",
        ] {
            let src = format!("{comment}\nimport b from 'axios';\n");
            assert_eq!(
                checker.check(&target("a.ts", &src, None))[0]
                    .overridden
                    .as_deref(),
                Some("ok")
            );
        }
    }
}
