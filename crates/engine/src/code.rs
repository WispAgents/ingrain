//! The code in a file: all of a source file, the `<script>` of a Vue or Svelte component, or the
//! code cells of a Jupyter notebook.

use crate::lang::{self, Lang};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::collections::HashMap;

pub struct Code {
    pub lang: Lang,
    pub text: String,
    /// The file's line for each line of `text`; `None` when they are the same.
    lines: Option<Vec<u32>>,
}

/// The code in the file at `path`, if it has any ingrain can read.
pub fn of(path: &str, source: &str) -> Option<Code> {
    if is_notebook(path) {
        return notebook(source);
    }
    let (lang, text) = match lang::detect(path) {
        Some(lang) => (lang, source.to_owned()),
        None => lang::script(path, source)?,
    };
    Some(Code {
        lang,
        text,
        lines: None,
    })
}

/// Whether [`of`] may find code in the file.
pub fn has_code(path: &str) -> bool {
    is_notebook(path) || lang::is_component(path) || lang::detect(path).is_some()
}

pub fn is_notebook(path: &str) -> bool {
    path.ends_with(".ipynb")
}

impl Code {
    /// The file's line for line `n` of the code (both 1-based).
    pub fn file_line(&self, n: u32) -> u32 {
        match &self.lines {
            Some(lines) => lines.get(n as usize - 1).copied().unwrap_or(1),
            None => n,
        }
    }

    /// The code's added lines, given the file's. A notebook can keep a whole cell on one line, or
    /// be written out again with other formatting, so there a line that was in the notebook
    /// `before` isn't new.
    pub fn added_lines(
        &self,
        before: Option<&str>,
        in_file: impl Fn(u32) -> bool,
    ) -> Option<Vec<u32>> {
        self.lines.as_ref()?;
        let before = before.and_then(notebook);
        let mut had: HashMap<&str, usize> = HashMap::new();
        for line in before.iter().flat_map(|c| c.text.lines()) {
            *had.entry(line.trim()).or_default() += 1;
        }
        let mut out = Vec::new();
        for (i, line) in self.text.lines().enumerate() {
            let n = i as u32 + 1;
            match had.get_mut(line.trim()) {
                Some(left) if *left > 0 => *left -= 1,
                _ if in_file(self.file_line(n)) => out.push(n),
                _ => {}
            }
        }
        Some(out)
    }
}

#[derive(Deserialize)]
struct Notebook<'a> {
    #[serde(borrow, default)]
    cells: Vec<Cell<'a>>,
    #[serde(default)]
    metadata: serde_json::Value,
}

#[derive(Deserialize)]
struct Cell<'a> {
    #[serde(default)]
    cell_type: String,
    #[serde(borrow)]
    source: Option<&'a RawValue>,
}

fn notebook(source: &str) -> Option<Code> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let nb: Notebook<'_> = serde_json::from_str(source).ok()?;
    let language = nb.metadata["kernelspec"]["language"]
        .as_str()
        .or_else(|| nb.metadata["language_info"]["name"].as_str())
        .unwrap_or("python");
    let lang = lang::parse(&language.to_lowercase().replace("c#", "csharp"))?;
    // The pieces borrow from `source`, so where they start tells their line.
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(source.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let line_of = |piece: &RawValue| {
        let at = piece.get().as_ptr() as usize - source.as_ptr() as usize;
        line_starts.partition_point(|start| *start <= at) as u32
    };
    let mut code: Vec<(String, u32)> = Vec::new();
    for cell in nb.cells.iter().filter(|c| c.cell_type == "code") {
        let Some(raw) = cell.source else { continue };
        // `source` is a list of lines, or one string.
        let pieces: Vec<&RawValue> =
            serde_json::from_str(raw.get()).unwrap_or_else(|_| Vec::from([raw]));
        let mut lines: Vec<(String, u32)> = Vec::new();
        let mut open = false; // the last piece didn't end its line
        for piece in pieces {
            let Ok(text) = serde_json::from_str::<String>(piece.get()) else {
                continue;
            };
            for part in text.split_inclusive('\n') {
                let line = part.trim_end_matches(['\n', '\r']);
                match lines.last_mut().filter(|_| open) {
                    Some((last, _)) => last.push_str(line),
                    None => lines.push((line.to_owned(), line_of(piece))),
                }
                open = part.len() == line.len();
            }
        }
        if !other_language(&lines) {
            code.extend(lines);
        }
    }
    let mut text = String::new();
    for (line, _) in &code {
        // `%matplotlib inline` and `!pip install x` aren't the kernel's language.
        if !line.trim_start().starts_with(['%', '!']) {
            text.push_str(line);
        }
        text.push('\n');
    }
    Some(Code {
        lang,
        text,
        lines: Some(code.into_iter().map(|(_, n)| n).collect()),
    })
}

/// A `%%bash` cell; `%%time` and the like still run the kernel's language.
fn other_language(cell: &[(String, u32)]) -> bool {
    cell.iter()
        .map(|(line, _)| line.trim())
        .find(|line| !line.is_empty())
        .and_then(|line| line.strip_prefix("%%"))
        .is_some_and(|magic| {
            let name = magic.split_whitespace().next().unwrap_or("");
            !matches!(
                name,
                "time" | "timeit" | "capture" | "prun" | "python" | "python3"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NB: &str = r##"{
 "cells": [
  {"cell_type": "markdown", "source": ["import requests\n"]},
  {
   "cell_type": "code",
   "source": [
    "%matplotlib inline\n",
    "import os\n",
    "x = 1"
   ]
  },
  {"cell_type": "code", "source": "import json\nimport requests"},
  {"cell_type": "code", "source": ["%%bash\n", "import y"]}
 ],
 "metadata": {"kernelspec": {"language": "python"}}
}
"##;

    #[test]
    fn notebook_cells_keep_their_lines() {
        let code = of("a/n.ipynb", NB).unwrap();
        assert_eq!(code.lang, Lang::Python);
        assert_eq!(
            code.text,
            "\nimport os\nx = 1\nimport json\nimport requests\n"
        );
        let lines: Vec<u32> = (1..=5).map(|n| code.file_line(n)).collect();
        assert_eq!(lines, [7, 8, 9, 12, 12]);
        // The last cell's line changed, but only one of its code lines is new.
        let before = NB.replace("\\nimport requests\"}", "\"}");
        assert_ne!(before, NB);
        assert_eq!(code.added_lines(Some(&before), |n| n == 12), Some(vec![5]));
        assert_eq!(code.added_lines(None, |n| n == 8), Some(vec![2]));
    }

    #[test]
    fn components_and_plain_files() {
        let vue = "<template>\n import x\n</template>\n<script>\nlet a = 1\n</script>\n";
        let code = of("A.vue", vue).unwrap();
        assert_eq!(code.text, "\n\n\n\nlet a = 1\n\n");
        assert_eq!(code.file_line(5), 5);
        assert!(code.added_lines(None, |_| true).is_none());
        assert_eq!(code.lang, Lang::JavaScript);
        let vue = "<!-- <script> -->\n<!--\n<script>import a</script>\n-->\n<script lang=\"tsx\">\nlet b\n</script>\n";
        let code = of("A.vue", vue).unwrap();
        assert_eq!((code.lang, code.text.trim()), (Lang::Tsx, "let b"));
        assert_eq!(code.text.lines().nth(5), Some("let b"));
        assert_eq!(of("a.py", "x = 1").unwrap().text, "x = 1");
        assert!(of("a.txt", "x").is_none() && of("n.ipynb", "{").is_none());
        assert!(has_code("n.ipynb") && has_code("A.svelte") && !has_code("a.txt"));
    }
}
