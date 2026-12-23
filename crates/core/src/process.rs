//! Starting external programs (`git`, `gh`, `claude`, an editor) the same way on every OS.
//!
//! On Windows, `Command::new("claude")` only finds `claude.exe`. npm installs `claude.cmd`, so
//! programs are looked up on PATH with each `PATHEXT` extension and started by full path.

use anyhow::{Context, Result, bail};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// A command for `program`, found on PATH (with Windows extensions). Falls back to the bare name
/// so the spawn error names the program.
pub fn command(program: &str) -> Command {
    Command::new(find(program).map_or_else(|| program.into(), OsString::from))
}

/// The full path `program` resolves to on PATH, if any. A name with a path separator is a
/// path, not looked up.
pub fn find(program: &str) -> Option<PathBuf> {
    if program.contains('/') || program.contains('\\') {
        return None;
    }
    let paths = std::env::var_os("PATH")?;
    let exts = extensions();
    std::env::split_paths(&paths).find_map(|dir| {
        exts.iter()
            .map(|ext| dir.join(format!("{program}{ext}")))
            .find(|p| is_executable(p))
    })
}

/// Run a command with `input` on its stdin and collect what it prints. It is killed after `limit`,
/// and no longer waited for when something it started keeps its output open.
pub fn output_within(mut command: Command, input: &str, limit: Duration) -> Result<Output> {
    let name = Path::new(command.get_program())
        .file_stem()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to start `{name}`; is it installed?"))?;
    // Each pipe has its own thread: a program that fills one while we use another would hang.
    let mut stdin = child.stdin.take().context("no stdin")?;
    let input = input.to_owned();
    std::thread::spawn(move || {
        // A program that exits without reading it all says why itself.
        let _ = stdin.write_all(input.as_bytes());
    });
    let stdout = read_all(child.stdout.take().context("no stdout")?);
    let stderr = read_all(child.stderr.take().context("no stderr")?);
    let start = Instant::now();
    let late = || anyhow::anyhow!("`{name}` gave no answer in {} seconds", limit.as_secs());
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(late());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let left = || limit.saturating_sub(start.elapsed());
    Ok(Output {
        status,
        stdout: stdout.recv_timeout(left()).map_err(|_| late())?,
        stderr: stderr.recv_timeout(left()).map_err(|_| late())?,
    })
}

fn read_all(mut pipe: impl Read + Send + 'static) -> Receiver<Vec<u8>> {
    let (done, output) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = pipe.read_to_end(&mut out);
        let _ = done.send(out);
    });
    output
}

/// Open `path` in `$VISUAL` / `$EDITOR` (notepad on Windows, vi elsewhere) and wait for it.
/// The setting may carry arguments, like `code --wait`.
pub fn edit(path: &Path) -> Result<()> {
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .ok()
        .filter(|e| !e.trim().is_empty())
        .unwrap_or_else(|| if cfg!(windows) { "notepad" } else { "vi" }.into());
    let mut words = editor.split_whitespace();
    let program = words.next().unwrap_or_default();
    let status = command(program)
        .args(words)
        .arg(path)
        .status()
        .with_context(|| format!("starting {editor}"))?;
    if !status.success() {
        bail!("{editor} exited with {status}");
    }
    Ok(())
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

fn extensions() -> Vec<String> {
    if cfg!(windows) {
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        pathext
            .split(';')
            .filter(|e| !e.is_empty())
            .map(str::to_lowercase)
            .collect()
    } else {
        vec![String::new()]
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_programs_on_path() {
        let git = super::find("git").expect("git is on PATH");
        assert!(git.is_file());
        assert!(super::find("surely-not-a-real-program-xyz").is_none());
        assert!(super::find("bin/git").is_none(), "paths aren't looked up");
    }

    #[test]
    fn collects_output_and_gives_up_in_time() {
        use std::time::{Duration, Instant};
        let mut hash = super::command("git");
        hash.args(["hash-object", "--stdin"]);
        // More than a pipe holds.
        let input = "x".repeat(1 << 20);
        let out = super::output_within(hash, &input, Duration::from_secs(30)).unwrap();
        assert!(out.status.success() && out.stdout.len() >= 40);

        #[cfg(unix)]
        {
            let mut slow = super::command("sleep");
            slow.arg("30");
            let start = Instant::now();
            let e = super::output_within(slow, "", Duration::from_millis(200)).unwrap_err();
            assert!(e.to_string().contains("gave no answer"), "{e}");
            // It exits, but what it started holds its output.
            let mut parent = super::command("sh");
            parent.args(["-c", "sleep 30 & exit 0"]);
            let e = super::output_within(parent, "", Duration::from_millis(500)).unwrap_err();
            assert!(e.to_string().contains("gave no answer"), "{e}");
            assert!(start.elapsed() < Duration::from_secs(10));
        }
        #[cfg(not(unix))]
        let _ = Instant::now();
    }
}
