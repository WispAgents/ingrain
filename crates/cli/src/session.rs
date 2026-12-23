//! Per-session hook state in `.git/ingrain/sessions/<id>.json`: which decisions the agent was
//! already shown (each is shown once), which files it edited (the Stop hook checks only those,
//! not the human's own uncommitted work), and how often the turn was sent back.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// How long the snapshot of a command that never finished is kept. Longer than real commands take
/// (a test suite, a deploy): without its snapshot, what a command changed isn't checked.
const SNAPSHOT_SECS: u64 = 24 * 3600;
/// Sessions untouched this long are deleted.
const SESSION_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
/// How long a hook waits for others to save, before it goes on without the lock.
const LOCK_WAIT: Duration = Duration::from_secs(2);

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Session {
    /// What the main agent was shown.
    #[serde(default)]
    pub shown: BTreeSet<String>,
    /// What each subagent was shown, by agent id: it shares the session's id but none of the
    /// main agent's context.
    #[serde(default)]
    pub shown_to: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    pub edited: BTreeSet<String>,
    #[serde(default)]
    pub stop_attempts: u32,
    /// Stashes agent commands filled with edits that weren't the person's: not history.
    #[serde(default)]
    pub tainted_stashes: BTreeSet<String>,
    /// Changed files before each running Bash command, by tool use id: the PostToolUse hook
    /// compares to find the files the command changed.
    #[serde(default)]
    pub bash: BTreeMap<String, BashSnapshot>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct BashSnapshot {
    /// Seconds since the epoch; snapshots of commands that never finished are dropped later.
    pub time: u64,
    pub files: BTreeMap<String, String>,
    /// The person was asked to approve this command (so it may change reviewed files).
    #[serde(default)]
    pub asked: bool,
    /// `HEAD` before the command, to see commits it made or undid.
    #[serde(default)]
    pub head: Option<String>,
    /// Staged blob of each reviewed file in the index before the command. `None` in a snapshot
    /// from an older ingrain, whose stamps can't be compared either.
    #[serde(default)]
    pub staged: Option<BTreeMap<String, String>>,
    /// Commits every ref pointed at before the command, and the branch `HEAD` was on: to tell
    /// a move through existing history (checkout, merge, rebase, pull) from new content.
    #[serde(default)]
    pub tips: Option<Vec<String>>,
    #[serde(default)]
    pub stash: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    /// MERGE_HEAD, CHERRY_PICK_HEAD, REBASE_HEAD and ORIG_HEAD before the command.
    #[serde(default)]
    pub pending: Vec<String>,
}

/// Held while a hook merges and saves, so hooks of parallel tool calls don't overwrite each
/// other's state. The OS releases it when the process ends, however it ends.
pub struct Lock {
    _file: std::fs::File,
}

/// `None` when it can't be had in time; the caller goes on without it.
pub fn lock(dir: &Path) -> Option<Lock> {
    std::fs::create_dir_all(dir).ok()?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".lock"))
        .ok()?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Some(Lock { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) if start.elapsed() < LOCK_WAIT => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => return None,
        }
    }
}

/// Delete the state of sessions nobody used for a month.
pub fn clean_up(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .ok()
            .filter(|m| m.is_file())
            .and_then(|m| m.modified().ok())
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age > SESSION_AGE);
        // `x.json`, or `x.json.<pid>` left by a hook that was killed while saving.
        if old && entry.file_name().to_string_lossy().contains(".json") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

impl Session {
    /// What this agent was shown; `None` is the main agent.
    pub fn shown_mut(&mut self, agent: Option<&str>) -> &mut BTreeSet<String> {
        match agent {
            Some(id) => self.shown_to.entry(id.to_owned()).or_default(),
            None => &mut self.shown,
        }
    }

    /// Fold in what parallel hooks recorded meanwhile. `call` is the tool call this hook is for: it
    /// decides about that call's snapshot, and the disk about all others, or a snapshot another
    /// hook used up since this one loaded would come back. `forgot` is the agent whose context was
    /// just dropped (`Some(None)`: the main one), so what it was shown must not come back either.
    pub fn merge(&mut self, on_disk: Session, call: Option<&str>, forgot: Option<Option<&str>>) {
        if forgot != Some(None) {
            self.shown.extend(on_disk.shown);
        }
        for (agent, shown) in on_disk.shown_to {
            if forgot != Some(Some(agent.as_str())) {
                self.shown_to.entry(agent).or_default().extend(shown);
            }
        }
        self.edited.extend(on_disk.edited);
        self.tainted_stashes.extend(on_disk.tainted_stashes);
        let own = call.and_then(|id| self.bash.remove_entry(id));
        self.bash = on_disk.bash;
        if let Some(id) = call {
            self.bash.remove(id);
        }
        self.bash.extend(own);
        // A command whose PostToolUse never came (denied, interrupted) leaves its snapshot.
        let oldest = now().saturating_sub(SNAPSHOT_SECS);
        self.bash.retain(|_, s| s.time >= oldest);
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl Session {
    pub fn load(dir: &Path, id: &str) -> Self {
        std::fs::read_to_string(file(dir, id))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Write then rename, so concurrent hooks never read half a file.
    pub fn save(&self, dir: &Path, id: &str) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let path = file(dir, id);
        let tmp = path.with_extension(format!("json.{}", std::process::id()));
        std::fs::write(&tmp, serde_json::to_string(self)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }
}

/// Session ids come from the hook payload; keep only safe filename characters.
fn file(dir: &Path, id: &str) -> PathBuf {
    let safe: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(128)
        .collect();
    let safe = if safe.is_empty() {
        "default".to_owned()
    } else {
        safe
    };
    dir.join(format!("{safe}.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_safe_names() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session::default();
        s.edited.insert("src/a.ts".into());
        s.shown.insert("D-0001".into());
        s.stop_attempts = 2;
        s.save(dir.path(), "../../etc/x").unwrap();
        assert!(dir.path().join("______etc_x.json").exists());
        let back = Session::load(dir.path(), "../../etc/x");
        assert_eq!(back.stop_attempts, 2);
        assert!(back.edited.contains("src/a.ts") && back.shown.contains("D-0001"));
    }

    #[test]
    fn old_sessions_are_deleted() {
        let dir = tempfile::tempdir().unwrap();
        for id in ["old", "new"] {
            Session::default().save(dir.path(), id).unwrap();
        }
        std::fs::write(dir.path().join("notes.txt"), "x").unwrap();
        let long_ago = SystemTime::now() - SESSION_AGE - Duration::from_secs(60);
        for name in ["old.json", "notes.txt"] {
            std::fs::File::options()
                .write(true)
                .open(dir.path().join(name))
                .unwrap()
                .set_modified(long_ago)
                .unwrap();
        }
        clean_up(dir.path());
        let left = |name: &str| dir.path().join(name).exists();
        assert!(!left("old.json"));
        assert!(left("new.json") && left("notes.txt"));
    }
}
