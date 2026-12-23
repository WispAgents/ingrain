//! The modules a source file imports, read from its syntax tree: comments and strings that only
//! look like imports don't count, and several imports on one line, or one over several, do.

use crate::lang::Lang;
use crate::rules::Parsed;
use ast_grep_core::tree_sitter::StrDoc;
use ast_grep_language::SupportLang as L;

type Node<'a> = ast_grep_core::Node<'a, StrDoc<Lang>>;

/// One imported module or name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    /// The path and the 1-based line it is on, from the module to the name imported from it:
    /// `use tokio::{\n  fs,\n}` is `tokio` on line 1, then `tokio::fs` on line 2. So a name added
    /// to an existing import isn't taken for a new import of the module.
    pub path: Vec<(String, u32)>,
    /// First line of the whole statement.
    pub statement: u32,
}

impl Import {
    /// The full name, like `tokio::fs`.
    pub fn name(&self) -> &str {
        self.path.last().map_or("", |(name, _)| name)
    }
}

/// Every import in the file. For Rust also paths used without `use` (`reqwest::get(…)`), which
/// need no import. Empty for languages not covered.
pub fn imports(parsed: &Parsed) -> Vec<Import> {
    let mut out = read(parsed);
    let root = parsed.grep().root();
    let broken = root.dfs().any(|n| n.kind() == "ERROR");
    if !broken
        || !matches!(
            parsed.lang(),
            L::TypeScript | L::Tsx | L::JavaScript | L::Python | L::Rust
        )
    {
        return out;
    }
    // Half-written code or a merge conflict can hide the imports after it: read those lines alone.
    let mut text = std::collections::HashSet::new();
    for n in root.dfs() {
        if n.kind().contains("string") || n.kind().contains("comment") {
            text.extend(line(&n) + 1..=n.end_pos().line() as u32 + 1);
        }
    }
    let js = matches!(parsed.lang(), L::TypeScript | L::Tsx | L::JavaScript);
    // The root starts at the first token, not at the first line.
    for (at, source) in (line(&root)..).zip(root.text().lines()) {
        let source = source.trim();
        let starts = ["import ", "from ", "use ", "pub use ", "export "];
        // The last line of an import over several lines names the module.
        let source = if js && source.starts_with("} from ") {
            format!("import {{{source}")
        } else {
            source.to_owned()
        };
        if text.contains(&at) || !starts.iter().any(|s| source.starts_with(s)) {
            continue;
        }
        for mut import in read(&Parsed::new(parsed.lang(), &source)) {
            import.statement = at;
            import.path.iter_mut().for_each(|(_, l)| *l = at);
            if !out.iter().any(|o| o.path.last() == import.path.last()) {
                out.push(import);
            }
        }
    }
    out
}

fn read(parsed: &Parsed) -> Vec<Import> {
    let lang = parsed.lang();
    let mut out = Vec::new();
    // Rust: names the file gives to modules, and paths used without `use`.
    let mut local = Locals::new();
    let mut inline = Vec::new();
    for node in parsed.grep().root().dfs() {
        let kind = node.kind();
        let kind = kind.as_ref();
        let mut found = Vec::new();
        match lang {
            L::TypeScript | L::Tsx | L::JavaScript => javascript(&node, kind, &mut found),
            L::Python => python(&node, kind, &mut found),
            L::Rust => {
                let statement = line(&node);
                let mut used = Vec::new();
                rust(&node, kind, &mut found, &mut used, &mut local);
                let at = node.range().start;
                inline.extend(
                    used.into_iter()
                        .map(|(path, outside)| (Import { path, statement }, at, outside)),
                );
            }
            L::Php => php(&node, kind, &mut found),
            L::Scala if kind == "import_declaration" => scala(&node, &mut found),
            L::Go if kind == "import_spec" => {
                found.extend(node.children().find_map(|c| string(&c)));
            }
            L::Java if kind == "import_declaration" => {
                found.extend(child(&node, &["scoped_identifier", "identifier"]).map(whole));
            }
            L::Kotlin if kind == "import_header" => {
                found.extend(child(&node, &["identifier"]).map(whole));
            }
            L::Swift if kind == "import_declaration" => {
                found.extend(child(&node, &["identifier"]).map(whole));
            }
            // `using X = E.F;`: the last name is the namespace.
            L::CSharp if kind == "using_directive" => {
                let name = node.children().filter(|c| c.is_named()).last().map(whole);
                found.extend(name.map(|mut path| {
                    path[0].0 = path[0].0.trim_start_matches("global::").to_owned();
                    path
                }));
            }
            L::Ruby if kind == "call" => {
                match callee(&node).as_str() {
                    "require" => found.extend(argument(&node)),
                    // A file next to this one, whatever gem has the same name.
                    "require_relative" => found.extend(argument(&node).map(|mut path| {
                        if !path[0].0.starts_with('.') {
                            path[0].0.insert_str(0, "./");
                        }
                        path
                    })),
                    _ => {}
                }
            }
            L::C | L::Cpp if kind == "preproc_include" => {
                found.extend(node.children().find_map(|c| match c.kind().as_ref() {
                    "system_lib_string" => {
                        let text = c.text();
                        Some(vec![(text.trim_matches(['<', '>']).to_owned(), line(&c))])
                    }
                    _ => string(&c),
                }));
            }
            _ => {}
        }
        let statement = line(&node);
        out.extend(
            found
                .into_iter()
                .map(|path| Import { path, statement })
                .filter(|i| !i.name().is_empty()),
        );
    }
    // `use std::time; time::Instant::now()` is std's, not the crate `time`.
    let is_local = |import: &Import, at: usize| {
        let first = import.name().split("::").next().unwrap_or("");
        local
            .get(first)
            .is_some_and(|scopes| scopes.iter().any(|s| s.contains(&at)))
    };
    out.extend(
        inline
            .into_iter()
            .filter(|(import, at, outside)| *outside || !is_local(import, *at))
            .map(|(import, ..)| import),
    );
    out
}

type Path = Vec<(String, u32)>;
/// Names a Rust file gives to modules, and the byte ranges they are known in.
type Locals = std::collections::HashMap<String, Vec<std::ops::Range<usize>>>;

/// The block or module body around a Rust item, where the names it brings in are known.
fn scope(node: &Node<'_>) -> std::ops::Range<usize> {
    node.ancestors()
        .find(|a| matches!(a.kind().as_ref(), "block" | "declaration_list"))
        .map_or(0..usize::MAX, |a| a.range())
}

fn line(node: &Node<'_>) -> u32 {
    node.start_pos().line() as u32 + 1
}

/// The node's text without whitespace, as a one-step path.
fn whole(node: Node<'_>) -> Path {
    let text: String = node.text().split_whitespace().collect();
    vec![(text, line(&node))]
}

fn child<'a>(node: &Node<'a>, kinds: &[&str]) -> Option<Node<'a>> {
    node.children().find(|c| kinds.contains(&c.kind().as_ref()))
}

/// The value of a plain string literal; `None` for other nodes and strings with substitutions.
fn string(node: &Node<'_>) -> Option<Path> {
    if !matches!(
        node.kind().as_ref(),
        "string"
            | "template_string"
            | "string_literal"
            | "interpreted_string_literal"
            | "raw_string_literal"
    ) || node
        .children()
        .any(|c| matches!(c.kind().as_ref(), "template_substitution" | "interpolation"))
    {
        return None;
    }
    let text = node.text();
    let text = text.trim_start_matches(|c: char| c.is_ascii_alphabetic()); // `r"…"`
    Some(vec![(
        text.trim_matches(['"', '\'', '`']).to_owned(),
        line(node),
    )])
}

/// What a call calls, as written.
fn callee(call: &Node<'_>) -> String {
    call.child(0)
        .map(|c| c.text().into_owned())
        .unwrap_or_default()
}

/// A call's first argument, when it is a plain string.
fn argument(call: &Node<'_>) -> Option<Path> {
    let args = child(call, &["arguments", "argument_list"])?;
    let first = args
        .children()
        .find(|c| c.is_named() && c.kind() != "comment")?;
    string(&first)
}

fn javascript(node: &Node<'_>, kind: &str, out: &mut Vec<Path>) {
    match kind {
        // `import … from 'm'`, `import 'm'`, `export … from 'm'`, `import x = require('m')`.
        // Not `export default 'text'`.
        "export_statement" => out.extend(node.field("source").and_then(|c| string(&c))),
        "import_statement" | "import_require_clause" => {
            out.extend(node.children().find_map(|c| string(&c)));
        }
        "call_expression"
            if matches!(
                callee(node).as_str(),
                "require" | "import" | "require.resolve" | "module.require"
            ) =>
        {
            out.extend(argument(node));
        }
        _ => {}
    }
}

fn python(node: &Node<'_>, kind: &str, out: &mut Vec<Path>) {
    let name = |c: Node<'_>| match c.kind().as_ref() {
        "dotted_name" => Some(whole(c)),
        "aliased_import" => child(&c, &["dotted_name"]).map(whole),
        _ => None,
    };
    match kind {
        "import_statement" => out.extend(node.children().filter_map(name)),
        // `from google import genai` imports `google`, and maybe the module `google.genai`.
        "import_from_statement" => {
            let mut parts = node
                .children()
                .filter(|c| c.is_named() && c.kind() != "comment");
            let Some(module) = parts.next().map(whole) else {
                return;
            };
            let names: Vec<Path> = parts.filter_map(name).collect();
            if names.is_empty() {
                out.push(module);
                return;
            }
            let from = &module[0].0;
            let dot = if from.ends_with('.') { "" } else { "." };
            for name in names {
                let mut path = module.clone();
                path.extend(name.iter().map(|(n, l)| (format!("{from}{dot}{n}"), *l)));
                out.push(path);
            }
        }
        "call"
            if matches!(
                callee(node).as_str(),
                "__import__" | "importlib.import_module" | "import_module"
            ) =>
        {
            out.extend(argument(node));
        }
        _ => {}
    }
}

/// `inline` gets the paths used without `use`, and whether they start with `::`: then the first
/// name is a crate, whatever the file calls its modules.
fn rust(
    node: &Node<'_>,
    kind: &str,
    out: &mut Vec<Path>,
    inline: &mut Vec<(Path, bool)>,
    local: &mut Locals,
) {
    match kind {
        "use_declaration" => {
            let mut names = std::collections::HashSet::new();
            for c in node.children().filter(|c| c.is_named()) {
                if c.kind() != "visibility_modifier" {
                    use_tree(&c, &Vec::new(), out, &mut names);
                }
            }
            for name in names {
                local.entry(name).or_default().push(scope(node));
            }
        }
        "mod_item" => {
            if let Some(name) = child(node, &["identifier"]) {
                let known = local.entry(name.text().into_owned()).or_default();
                known.push(scope(node));
            }
        }
        "extern_crate_declaration" => {
            out.extend(child(node, &["identifier"]).map(whole));
        }
        "scoped_identifier" | "scoped_type_identifier" => {
            // The outermost path only; `use` has its own.
            let inner = node
                .parent()
                .is_some_and(|p| p.kind().starts_with("scoped_"));
            let in_use = node
                .ancestors()
                .any(|a| matches!(a.kind().as_ref(), "use_declaration" | "visibility_modifier"));
            if !inner && !in_use {
                let outside = node.text().starts_with("::");
                inline.extend(plain_path(node).map(|p| (vec![(p, line(node))], outside)));
            }
        }
        // Macro arguments aren't parsed: `vec![reqwest::get(u)]` is a run of tokens.
        "token_tree" => {
            let tokens: Vec<Node<'_>> = node.children().collect();
            let is_name = |i: usize| {
                tokens
                    .get(i)
                    .is_some_and(|t: &Node<'_>| t.kind() == "identifier")
            };
            let is_sep = |i: usize| tokens.get(i).is_some_and(|t: &Node<'_>| t.text() == "::");
            // `cfg_if! { … use std::time; … }` brings names in too, for all the file.
            for (i, _) in tokens.iter().enumerate().filter(|(_, t)| t.text() == "use") {
                let end = (i..tokens.len()).find(|j| tokens[*j].text() == ";");
                let bound = |end: &usize| is_name(end - 1) && is_sep(end - 2);
                if let Some(name) = end
                    .filter(|end| *end > i + 2 && bound(end))
                    .map(|end| end - 1)
                {
                    let name = tokens[name].text().into_owned();
                    local.entry(name).or_default().push(0..usize::MAX);
                }
            }
            let mut i = 0;
            while i < tokens.len() {
                let start = i;
                let mut names = Vec::new();
                while is_name(i) {
                    names.push(tokens[i].text().into_owned());
                    i += 1;
                    if !(is_sep(i) && is_name(i + 1)) {
                        break;
                    }
                    i += 1;
                }
                // The rest of `crate::x::y`, `$crate::x::y` or `<T>::x::y` isn't an outside path.
                let continues = start > 1
                    && is_sep(start - 1)
                    && (tokens[start - 2].is_named() || tokens[start - 2].text() == ">");
                if names.len() > 1 && !continues {
                    let outside = start > 0 && is_sep(start - 1);
                    let path = vec![(names.join("::"), line(&tokens[start]))];
                    inline.push((path, outside));
                }
                i = i.max(start + 1);
            }
        }
        _ => {}
    }
}

/// `a::b::C` from names alone; `None` with type parameters or `<T as X>` in it.
fn plain_path(node: &Node<'_>) -> Option<String> {
    let mut names = Vec::new();
    for c in node.children().filter(|c| c.is_named()) {
        match c.kind().as_ref() {
            "scoped_identifier" | "scoped_type_identifier" => names.push(plain_path(&c)?),
            "identifier" | "type_identifier" | "crate" | "self" | "super" => {
                names.push(c.text().into_owned());
            }
            // The type is after everything that names the module.
            "type_arguments" | "generic_type" => break,
            _ => return None,
        }
    }
    (!names.is_empty()).then(|| names.join("::"))
}

/// Every name a `use` brings in: `a::{b, c::{self, D as E}, f::*}`.
/// `local` gets the names the file can then use for something inside another crate.
fn use_tree(
    node: &Node<'_>,
    prefix: &Path,
    out: &mut Vec<Path>,
    local: &mut std::collections::HashSet<String>,
) {
    let bind = |path: &Path, local: &mut std::collections::HashSet<String>| {
        if let Some((_, name)) = path.last().and_then(|(p, _)| p.rsplit_once("::")) {
            local.insert(name.to_owned());
        }
    };
    let join = |name: &str, line: u32| {
        let mut path = prefix.clone();
        let full = match prefix.last() {
            Some((p, _)) => format!("{p}::{name}"),
            None => name.to_owned(),
        };
        path.push((full, line));
        path
    };
    let named = || node.children().filter(|c| c.is_named());
    match node.kind().as_ref() {
        "scoped_use_list" => {
            let path = named()
                .find(|c| c.kind() != "use_list")
                .map(|c| {
                    let name = plain_path(&c).unwrap_or_else(|| c.text().into_owned());
                    join(&name, line(&c))
                })
                .unwrap_or_else(|| prefix.clone());
            if let Some(list) = child(node, &["use_list"]) {
                use_tree(&list, &path, out, local);
            }
        }
        "use_list" => named().for_each(|c| use_tree(&c, prefix, out, local)),
        "use_as_clause" | "use_wildcard" => {
            if let Some(c) = named().next() {
                // Neither `a::b as c` nor `a::b::*` brings in the name `b`.
                use_tree(&c, prefix, out, &mut std::collections::HashSet::new());
                if node.kind() == "use_as_clause" {
                    local.extend(named().nth(1).map(|c| c.text().into_owned()));
                }
            } else if !prefix.is_empty() {
                out.push(prefix.clone()); // `a::{*}`
            }
        }
        "self" if !prefix.is_empty() => {
            bind(prefix, local);
            out.push(prefix.clone());
        }
        "scoped_identifier" => {
            if let Some(p) = plain_path(node) {
                let path = join(&p, line(node));
                bind(&path, local);
                out.push(path);
            }
        }
        "identifier" | "crate" | "self" | "super" => {
            let path = join(&node.text(), line(node));
            bind(&path, local);
            out.push(path);
        }
        _ => {}
    }
}

fn php(node: &Node<'_>, kind: &str, out: &mut Vec<Path>) {
    if kind != "namespace_use_clause" {
        return;
    }
    let Some(name) = child(node, &["qualified_name", "name"]).map(whole) else {
        return;
    };
    let (name, at) = (name[0].0.trim_start_matches('\\').to_owned(), name[0].1);
    // `use D\{E, F}`: the group's prefix is next to it.
    let prefix = node
        .parent()
        .filter(|p| p.kind() == "namespace_use_group")
        .and_then(|group| group.parent())
        .and_then(|decl| child(&decl, &["namespace_name"]))
        .map(whole);
    out.push(match prefix {
        Some(p) => {
            let full = format!("{}\\{name}", p[0].0);
            vec![p[0].clone(), (full, at)]
        }
        None => vec![(name, at)],
    });
}

fn scala(node: &Node<'_>, out: &mut Vec<Path>) {
    // `import a.b, c.d` is two imports.
    let mut names = vec![String::new()];
    for c in node.children() {
        if c.text() == "," {
            names.push(String::new());
        } else if c.kind() == "identifier" {
            let name = names.last_mut().expect("never empty");
            if !name.is_empty() {
                name.push('.');
            }
            name.push_str(&c.text());
        }
    }
    let last = names.pop().unwrap_or_default();
    out.extend(names.into_iter().map(|n| vec![(n, line(node))]));
    let base = vec![(last, line(node))];
    let Some(selectors) = child(node, &["namespace_selectors"]) else {
        out.push(base);
        return;
    };
    for c in selectors.children().filter(|c| c.is_named()) {
        let name = match c.kind().as_ref() {
            "identifier" => Some(c.text().into_owned()),
            _ => child(&c, &["identifier"]).map(|c| c.text().into_owned()),
        };
        let mut path = base.clone();
        path.extend(name.map(|n| (format!("{}.{n}", base[0].0), line(&c))));
        out.push(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(lang: Lang, src: &str) -> Vec<String> {
        imports(&Parsed::new(lang, src))
            .iter()
            .map(|i| i.name().to_owned())
            .collect()
    }

    #[test]
    fn javascript_and_typescript() {
        let src = "import a, {b} from 'x'; import q from'y';\nexport * from \"z\";\nimport type { T } from\n  't';\nimport 's';\nimport r = require('r');\nconst m = require('m'), n = require( `n`);\nawait import('d');\nrequire(`./${lang}`);\n// require('c')\nconst text = \"import x from 'no'\";\nexport const v = 'no';\n";
        assert_eq!(
            names(L::TypeScript, src),
            ["x", "y", "z", "t", "s", "r", "m", "n", "d"]
        );
        assert_eq!(names(L::Tsx, "import a from 'x';"), ["x"]);
        assert_eq!(names(L::JavaScript, "import a from 'x';"), ["x"]);
    }

    #[test]
    fn python() {
        let src = "import os, a.b as c; import requests\nfrom g.h import (i, j as k)\nfrom .m import *\nfrom . import z\n__import__('q')\nimportlib.import_module(\"w\")\n\"\"\"\nfrom requests import x\n\"\"\"\n";
        assert_eq!(
            names(L::Python, src),
            [
                "os", "a.b", "requests", "g.h.i", "g.h.j", ".m", ".z", "q", "w"
            ]
        );
    }

    #[test]
    fn rust() {
        let src = "pub(crate) use a::{b, c::{self, D as E}, f::*}; // why\nuse ::x::y;\nuse {m::n, o as p};\nextern crate r as t;\nfn f() -> u::V<w::X> { g::h::i::<J>(); T::new(); assert_eq!(k::l(1), crate::n::o, N); }\n// use no::no;\n";
        assert_eq!(
            names(L::Rust, src),
            [
                "a::b", "a::c", "a::c::D", "a::f", "x::y", "m::n", "o", "r", "u::V", "w::X",
                "g::h::i", "T::new", "k::l"
            ]
        );
    }

    #[test]
    fn rust_names_from_elsewhere_are_not_crates() {
        for src in [
            "use std::time;\nfn f() { time::Instant::now(); }",
            "use tokio::{time, io::{self}};\nfn f() { time::sleep(io::x()); }",
            "mod log;\nfn f() { log::write(); }",
            "use crate::logger as log;\nfn f() { log::write(); }",
            "macro_rules! m { () => { $crate::log::info() } }",
            "fn f() { x!(crate::log::a, <T>::log::b); }",
            "cfg_if! { if #[cfg(x)] { use std::time; } }\nfn f() { time::Instant::now(); }",
        ] {
            let found = names(L::Rust, src);
            let bad = |n: &String| n.starts_with("log::") || n.starts_with("time::");
            assert!(!found.iter().any(bad), "{src}: {found:?}");
        }
        let found = names(
            L::Rust,
            "use reqwest;\nfn f() { reqwest::get(); x!(log::a); }",
        );
        assert_eq!(found, ["reqwest", "reqwest::get", "log::a"]);
        let found = names(L::Rust, "m! { use reqwest; }\nfn f() { reqwest::get(); }");
        assert_eq!(found, ["reqwest::get"]);
    }

    #[test]
    fn rust_names_are_local_to_their_module() {
        for src in [
            "fn a() { time::now(); }\nmod tests { use std::time; }",
            "fn a() { time::now(); }\nfn b() { use std::time; }",
            "fn a() { time::now(); }\nmod b { mod time {} }",
            "use std::time;\nfn a() { ::time::now(); }",
            "use std::time;\nfn a() { x!(::time::now()); }",
        ] {
            let found = names(L::Rust, src);
            assert!(found.contains(&"time::now".to_owned()), "{src}: {found:?}");
        }
        let found = names(L::Rust, "fn a() { use std::time; if x { time::now(); } }");
        assert_eq!(found, ["std::time"]);
    }

    #[test]
    fn typescript_types_and_text() {
        let src = "let c: import('a').X;\ntype T = typeof import('b');\nmodule.require('c');\nexport default 'no';\n";
        assert_eq!(names(L::TypeScript, src), ["a", "b", "c"]);
    }

    #[test]
    fn imports_next_to_broken_code() {
        assert_eq!(
            names(L::TypeScript, "function f( {\nimport a from 'axios'\n"),
            ["axios"]
        );
        let at = |lang, src: &str| -> Vec<(String, u32)> {
            let found = imports(&Parsed::new(lang, src));
            found.into_iter().flat_map(|i| i.path).collect()
        };
        let axios = |line| vec![("axios".to_owned(), line)];
        assert_eq!(
            at(L::TypeScript, "\n\nfunction f( {\nimport a from 'axios';\n"),
            axios(4)
        );
        assert_eq!(
            at(
                L::TypeScript,
                "function f( {\nimport {\n  a,\n} from 'axios';\n"
            ),
            axios(4)
        );
        assert_eq!(
            names(L::Python, "def f(:\nfrom requests import (\n  a,\n)\n")[0],
            "requests.a"
        );
        let conflict = "\"\"\"\nimport no\n\"\"\"\n<<<<<<< HEAD\nimport requests\n=======\nimport os\n>>>>>>> x\n";
        assert_eq!(names(L::Python, conflict), ["requests", "os"]);
    }

    #[test]
    fn a_name_is_on_its_own_line() {
        let found = imports(&Parsed::new(
            L::Rust,
            "\nuse tokio::{\n    io,\n    fs,\n};\n",
        ));
        assert_eq!(found[1].statement, 2);
        assert_eq!(
            found[1].path,
            [("tokio".to_owned(), 2), ("tokio::fs".to_owned(), 4)]
        );
        let found = imports(&Parsed::new(L::Python, "from a import (\n  b,\n)\n"));
        assert_eq!(found[0].path, [("a".to_owned(), 1), ("a.b".to_owned(), 2)]);
    }

    #[test]
    fn other_languages() {
        let go = "package a\nimport (\n x \"a/b\" // c\n _ \"q\"\n)\nimport (\"r\"; `s`)\nvar v = \"no\"\n";
        assert_eq!(names(L::Go, go), ["a/b", "q", "r", "s"]);
        let java = "import a.b.C;\nimport static d.F.g;\nimport h.i.*;\n";
        assert_eq!(names(L::Java, java), ["a.b.C", "d.F.g", "h.i"]);
        let kotlin = "import a.b.C\nimport d.e.*\nimport x.Y as Z\n";
        assert_eq!(names(L::Kotlin, kotlin), ["a.b.C", "d.e", "x.Y"]);
        let csharp =
            "using A.B;\nusing static C.D;\nusing X = E.F;\nglobal using G;\nusing global::H.I;\n";
        assert_eq!(names(L::CSharp, csharp), ["A.B", "C.D", "E.F", "G", "H.I"]);
        let ruby = "require 'a/b'\nrequire_relative '../c'\nrequire(\"d\")\nrequire_relative 'e'\nputs 'no'\n";
        assert_eq!(names(L::Ruby, ruby), ["a/b", "../c", "d", "./e"]);
        let php = "<?php\nuse A\\B\\C;\nuse \\I;\nuse D\\{E, F as G};\nuse function H\\i;\n";
        assert_eq!(names(L::Php, php), ["A\\B\\C", "I", "D\\E", "D\\F", "H\\i"]);
        assert_eq!(
            names(L::Swift, "import A\n@testable import B.C\n"),
            ["A", "B.C"]
        );
        assert_eq!(
            names(L::Scala, "import a.b.C\nimport x.y, d.{e, f => g}\n"),
            ["a.b.C", "x.y", "d.e", "d.f"]
        );
        assert_eq!(
            names(L::C, "#include <a/b.h>\n#include \"c.h\"\n"),
            ["a/b.h", "c.h"]
        );
    }
}
