//! Language detection on top of ast-grep's registry.

use ast_grep_language::{Language, SupportLang};
use std::path::Path;

pub use ast_grep_language::SupportLang as Lang;

/// Language for a file path, from its extension.
pub fn detect(path: &str) -> Option<Lang> {
    SupportLang::from_path(Path::new(path))
}

/// A Vue or Svelte component.
pub fn is_component(path: &str) -> bool {
    path.ends_with(".vue") || path.ends_with(".svelte")
}

/// The `<script>` code of a Vue or Svelte component, on the lines it has in the file: everything
/// else is blank.
pub fn script(path: &str, source: &str) -> Option<(Lang, String)> {
    if !is_component(path) {
        return None;
    }
    let lower = source.to_ascii_lowercase();
    let mut code = String::with_capacity(source.len());
    let blank = |text: &str| -> String { text.chars().filter(|c| *c == '\n').collect() };
    let mut lang = SupportLang::JavaScript;
    // Everything before `done` is in `code`; `at` is how far the markup was read.
    let (mut done, mut at) = (0, 0);
    while let Some(open) = lower[at..].find('<').map(|i| at + i) {
        let rest = &lower[open..];
        // A script in a comment isn't one.
        if rest.starts_with("<!--") {
            at = rest.find("-->").map_or(source.len(), |i| open + i + 3);
            continue;
        }
        if !rest[1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
            at = open + 1;
            continue;
        }
        let Some(start) = tag_end(rest).map(|i| open + i) else {
            break;
        };
        at = start;
        let tag = &lower[open..start];
        let is_script = tag
            .strip_prefix("<script")
            .is_some_and(|t| t.starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/'));
        if !is_script {
            // Svelte code in a tag (`href={a + "?id=" + b}`) can look like a quote left open.
            if let Some(script) = tag.find("<script") {
                at = open + script;
            }
            continue;
        }
        if tag.ends_with("/>") {
            continue;
        }
        match attribute(tag, "lang") {
            Some("tsx" | "jsx") => lang = SupportLang::Tsx,
            Some("js" | "javascript") | None => {}
            Some(_) if lang == SupportLang::JavaScript => lang = SupportLang::TypeScript,
            Some(_) => {}
        }
        let end = lower[start..]
            .find("</script")
            .map_or(source.len(), |i| start + i);
        code.push_str(&blank(&source[done..start]));
        code.push_str(&source[start..end]);
        (done, at) = (end, end);
    }
    code.push_str(&blank(&source[done..]));
    Some((lang, code))
}

/// Where a tag ends, after its `>`: one in a quoted value (`generic="T extends A<B>"`) doesn't
/// end it. With a quote that never closes, the first `>` does.
fn tag_end(tag: &str) -> Option<usize> {
    let mut quote = None;
    let mut before = ' ';
    for (i, c) in tag.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '>' => return Some(i + 1),
            None if matches!(c, '"' | '\'') && before == '=' => quote = Some(c),
            None => {}
        }
        if !c.is_whitespace() {
            before = c;
        }
    }
    tag.find('>').map(|i| i + 1)
}

/// The value of `name="…"` in a tag.
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let value = tag.match_indices(name).find_map(|(i, _)| {
        let value = tag[i + name.len()..].trim_start().strip_prefix('=')?;
        tag[..i]
            .ends_with(char::is_whitespace)
            .then_some(value.trim_start())
    })?;
    match value.chars().next()? {
        q @ ('"' | '\'') => value[1..].split(q).next(),
        _ => value.split(|c: char| c.is_whitespace() || c == '>').next(),
    }
}

/// Parse a language name as written in rule files (`TypeScript`, `ts`, `python`, ...).
pub fn parse(name: &str) -> Option<Lang> {
    name.parse().ok()
}

/// Canonical name used in rule files and records.
pub fn name(lang: Lang) -> String {
    lang.to_string()
}

/// Languages whose grammars accept each other's patterns well enough that a rule
/// written for one should also run on the other.
pub fn siblings(lang: Lang) -> &'static [Lang] {
    match lang {
        SupportLang::TypeScript => &[SupportLang::Tsx],
        SupportLang::Tsx => &[SupportLang::TypeScript],
        _ => &[],
    }
}

/// Rule family: languages that share rules and clusters.
pub fn family(lang: Lang) -> Lang {
    match lang {
        SupportLang::Tsx => SupportLang::TypeScript,
        other => other,
    }
}

/// Programming languages worth mining. Data and markup formats are skipped:
/// corrections there are content edits, not code patterns.
pub fn is_code(lang: Lang) -> bool {
    !matches!(
        lang,
        SupportLang::Json
            | SupportLang::Yaml
            | SupportLang::Html
            | SupportLang::Css
            | SupportLang::Hcl
            | SupportLang::Nix
            | SupportLang::Markdown
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_common_languages() {
        assert_eq!(detect("src/a.ts"), Some(SupportLang::TypeScript));
        assert_eq!(detect("src/a.tsx"), Some(SupportLang::Tsx));
        assert_eq!(detect("x.py"), Some(SupportLang::Python));
        assert_eq!(detect("README"), None);
        assert_eq!(family(SupportLang::Tsx), SupportLang::TypeScript);
        assert!(!is_code(SupportLang::Json));
        assert!(is_code(SupportLang::Python));
        assert_eq!(
            parse(&name(SupportLang::TypeScript)),
            Some(SupportLang::TypeScript)
        );
    }

    #[test]
    fn scripts_of_components() {
        let code = |src: &str| script("a.vue", src).unwrap();
        let (ts, js) = (SupportLang::TypeScript, SupportLang::JavaScript);
        assert_eq!(
            code("<p>\n</p>\n<script lang=\"ts\" generic=\"T extends R<string>\">\na\n</script>\n"),
            (ts, "\n\n\na\n\n".to_owned())
        );
        let hidden = "<p title=\"<!--\"/>\n<script>a</script><!--<script>b</script>-->";
        assert_eq!(code(hidden), (js, "\na".to_owned()));
        assert_eq!(
            code("<script src=\"./x.jsx.ts\" lang='ts'>a</script>").0,
            ts
        );
        assert_eq!(code("<script lang=tsx>a</script>").0, SupportLang::Tsx);
        assert_eq!(code("<script setup lang = \"ts\">a</script>").0, ts);
        let open_quote = "<a href={b + \"?id=\" + id}>x</a>\n<script lang=\"ts\">a</script>";
        assert_eq!(code(open_quote), (ts, "\na".to_owned()));
        assert_eq!(code("{a <b}\n<script>a</script>").1, "\na");
        assert_eq!(code("<script src=\"x\"/>\n<p>b</p>"), (js, "\n".to_owned()));
        assert_eq!(code("<p>{{ a <b }} don't</p>\n<script>a</script>").1, "\na");
        assert_eq!(code("<p a=\">\n<script>a</script>").1, "\na");
    }
}
