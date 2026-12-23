//! Codex edits files with `apply_patch`: one patch, any number of files. This reads the patch and
//! works out each file as it will be.

/// What the patch does to one file. Paths are as written: absolute, or relative to the session's
/// directory.
#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub move_to: Option<String>,
    action: Action,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Add(String),
    Delete,
    Update(Vec<Hunk>),
}

/// Lines of one `@@` section: the old text and the new, both with the context lines.
#[derive(Debug, Default, PartialEq, Eq)]
struct Hunk {
    /// `@@ fn name()`: the section comes after this line.
    after: Option<String>,
    old: Vec<String>,
    new: Vec<String>,
    added: Vec<String>,
}

pub fn parse(patch: &str) -> Vec<Change> {
    let mut out: Vec<Change> = Vec::new();
    for line in patch.lines() {
        let marker = line.trim();
        let header = |name: &str| marker.strip_prefix(name).map(|p| p.trim().to_owned());
        let start = |path, action| Change {
            path,
            move_to: None,
            action,
        };
        if let Some(path) = header("*** Add File:") {
            out.push(start(path, Action::Add(String::new())));
            continue;
        }
        if let Some(path) = header("*** Delete File:") {
            out.push(start(path, Action::Delete));
            continue;
        }
        if let Some(path) = header("*** Update File:") {
            out.push(start(path, Action::Update(Vec::new())));
            continue;
        }
        let Some(change) = out.last_mut() else {
            continue;
        };
        if let Some(to) = header("*** Move to:") {
            change.move_to = Some(to);
            continue;
        }
        if marker.starts_with("*** End") {
            continue;
        }
        match &mut change.action {
            Action::Add(text) => {
                text.push_str(line.strip_prefix('+').unwrap_or(line));
                text.push('\n');
            }
            Action::Delete => {}
            Action::Update(hunks) => {
                if let Some(rest) = line.strip_prefix("@@") {
                    let after = rest.trim().trim_end_matches("@@").trim();
                    hunks.push(Hunk {
                        after: (!after.is_empty()).then(|| after.to_owned()),
                        ..Hunk::default()
                    });
                    continue;
                }
                if hunks.is_empty() {
                    hunks.push(Hunk::default());
                }
                let hunk = hunks.last_mut().expect("just pushed");
                if let Some(new) = line.strip_prefix('+') {
                    hunk.new.push(new.to_owned());
                    hunk.added.push(new.to_owned());
                } else if let Some(old) = line.strip_prefix('-') {
                    hunk.old.push(old.to_owned());
                } else {
                    let same = line.strip_prefix(' ').unwrap_or(line);
                    hunk.old.push(same.to_owned());
                    hunk.new.push(same.to_owned());
                }
            }
        }
    }
    out
}

impl Change {
    /// Where the file is after the patch; `None` when it is deleted.
    pub fn target(&self) -> Option<&str> {
        match self.action {
            Action::Delete => None,
            _ => Some(self.move_to.as_deref().unwrap_or(&self.path)),
        }
    }

    /// The file after the patch. Where a section doesn't match the file, Codex may still find a
    /// place for it, so its new lines go at the end: they are checked either way.
    pub fn apply(&self, current: Option<&str>) -> Option<String> {
        let hunks = match &self.action {
            Action::Delete => return None,
            Action::Add(text) => return Some(text.clone()),
            Action::Update(hunks) => hunks,
        };
        let mut lines: Vec<String> = current
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        let mut from = 0;
        for hunk in hunks {
            if let Some(after) = &hunk.after
                && let Some(i) = find(&lines, std::slice::from_ref(after), from)
            {
                from = i + 1;
            }
            let at = if hunk.old.is_empty() {
                None
            } else {
                find(&lines, &hunk.old, from).or_else(|| find(&lines, &hunk.old, 0))
            };
            match at {
                Some(i) => {
                    lines.splice(i..i + hunk.old.len(), hunk.new.iter().cloned());
                    from = i + hunk.new.len();
                }
                None => lines.extend(hunk.added.iter().cloned()),
            }
        }
        Some(lines.iter().map(|l| format!("{l}\n")).collect())
    }
}

/// Where `want` is in `lines`, exactly or but for the whitespace around lines.
fn find(lines: &[String], want: &[String], from: usize) -> Option<usize> {
    let matches = |same: fn(&str, &str) -> bool| {
        (from..(lines.len() + 1).saturating_sub(want.len())).find(|&i| {
            want.iter()
                .zip(&lines[i..])
                .all(|(w, l)| same(w.as_str(), l.as_str()))
        })
    };
    matches(|a, b| a == b).or_else(|| matches(|a, b| a.trim() == b.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_applies_a_patch() {
        let patch = "*** Begin Patch\n*** Update File: a.rs\n@@ fn two()\n-    old();\n+    new();\n@@\n last\n+more\n*** Add File: /r/b.txt\n+one\n+\n+two\n*** Delete File: c.txt\n*** Update File: d.txt\n*** Move to: e.txt\n@@\n-x\n+y\n*** End Patch";
        let changes = parse(patch);
        let targets: Vec<_> = changes.iter().map(Change::target).collect();
        assert_eq!(
            targets,
            [Some("a.rs"), Some("/r/b.txt"), None, Some("e.txt")]
        );
        let a = "fn one()\n    old();\nfn two()\n    old();\nlast\n";
        assert_eq!(
            changes[0].apply(Some(a)).unwrap(),
            "fn one()\n    old();\nfn two()\n    new();\nlast\nmore\n"
        );
        assert_eq!(changes[1].apply(None).unwrap(), "one\n\ntwo\n");
        assert_eq!(changes[2].apply(Some("x")), None);
        assert_eq!(changes[3].apply(Some("w\nx\n")).unwrap(), "w\ny\n");
    }

    #[test]
    fn new_lines_count_even_where_the_patch_does_not_match() {
        let changes = parse("*** Update File: a\n@@\n-nope\n+import axios\n");
        assert_eq!(changes[0].apply(Some("x\n")).unwrap(), "x\nimport axios\n");
        let changes = parse("*** Update File: a\n  x  \n+y\n");
        assert_eq!(changes[0].apply(Some("x\nz")).unwrap(), " x  \ny\nz\n");
        assert!(parse("not a patch").is_empty());
    }
}
