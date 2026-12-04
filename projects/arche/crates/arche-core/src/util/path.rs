//! The names this repository gives things: the ones a session makes for itself and the ones a
//! record's hash earns.
//!
//! Two kinds live here for the same reason - a name is built here and nowhere else, so "is this
//! name one of ours" ([`crate::util::sweep_temporary`]) and "which name does this content have"
//! ([`fanout_path`]) are answered by the same unit.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use crate::hash::Hash32;

static COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn unique_tmp_path(tmp_dir: &Path, prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    tmp_dir.join(format!(
        "{prefix}-{}-{nanos}-{counter}.tmp",
        std::process::id()
    ))
}

/// A name that one session in this process can use for itself.
///
/// The pid separates processes and the counter separates concurrent sessions
/// inside one process. The clock alone does not: `as_nanos()` only expands the
/// granularity of the clock it reads, so two calls in the same tick - common on
/// virtualised and container clocks, whose real granularity is microseconds -
/// return the same number, and two sessions would then be handed the same name.
pub fn unique_session_id(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}{}-{nanos}-{counter}", std::process::id())
}

/// Path of the lock that serialises writers of `path`.
pub fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".lock");
    PathBuf::from(name)
}

pub fn fanout_path(root: &Path, hash: Hash32) -> PathBuf {
    let hex = hash.to_hex();
    root.join(&hex[..2]).join(&hex[2..4]).join(hex)
}

pub fn list_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut file = Vec::new();
    if !root.exists() {
        return Ok(file);
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        for entry in
            fs::read_dir(&path).with_context(|| format!("read directory {}", path.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                stack.push(path);
            } else {
                file.push(path);
            }
        }
    }
    file.sort();
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two names of one process differ even when the clock does not move: the
    /// nanosecond part only expands the granularity of the clock it reads, so two
    /// calls in one tick return the same number.
    #[test]
    fn session_names_do_not_repeat_within_a_process() {
        let mut names = std::collections::HashSet::new();
        for _ in 0..1000 {
            let name = unique_session_id("fetch-");
            assert!(names.insert(name.clone()), "{name} was handed out twice");
        }
    }
}
