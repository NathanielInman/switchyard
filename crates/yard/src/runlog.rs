//! The run history on disk: one JSON line per finished run, plus a copy of
//! each run's log so any entry can still open its own output.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use yard_core::history::RunRecord;
use yard_core::paths;

const MAX_BYTES: u64 = 8 * 1024 * 1024;
const LOGS_PER_TASK: usize = 20;
const LOG_COPY_BYTES: u64 = 2 * 1024 * 1024;

pub fn dir() -> PathBuf {
    paths::state_dir().join("history")
}

fn file() -> PathBuf {
    dir().join("runs.jsonl")
}

pub fn append(rec: &RunRecord) {
    let _ = std::fs::create_dir_all(dir());
    let path = file();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        if let Ok(line) = serde_json::to_string(rec) {
            let _ = writeln!(f, "{line}");
        }
    }
    // Keep the file bounded: past the limit, drop the older half.
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > MAX_BYTES {
        if let Ok(text) = std::fs::read_to_string(&path) {
            let lines: Vec<&str> = text.lines().collect();
            let keep = &lines[lines.len() / 2..];
            let tmp = path.with_extension("jsonl.tmp");
            if std::fs::write(&tmp, keep.join("\n") + "\n").is_ok() {
                let _ = std::fs::rename(tmp, &path);
            }
        }
    }
}

/// The newest `limit` records, oldest first, optionally for one task.
pub fn read(task: Option<&str>, limit: usize) -> Vec<RunRecord> {
    let Ok(text) = std::fs::read_to_string(file()) else { return vec![] };
    let mut out: Vec<RunRecord> = text
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<RunRecord>(l).ok())
        .filter(|r| task.is_none_or(|t| r.task == t))
        .take(limit)
        .collect();
    out.reverse();
    out
}

/// The record of one run, wherever it is in the file.
pub fn find(run: u64) -> Option<RunRecord> {
    let text = std::fs::read_to_string(file()).ok()?;
    let key = format!("\"run\":{run},");
    text.lines().rev().filter(|l| l.contains(&key)).find_map(|l| serde_json::from_str::<RunRecord>(l).ok().filter(|r| r.run == run))
}

/// Copies the end of a task's log next to the history and returns its path.
/// Keeps the newest few per task.
pub fn archive_log(log: &Path, task: &str, run: u64) -> Option<String> {
    let src = std::fs::File::open(log).ok()?;
    let dir = dir().join("logs").join(yard_core::manifest::unit_safe(task));
    std::fs::create_dir_all(&dir).ok()?;
    let dst = dir.join(format!("{run}.log"));
    let len = src.metadata().ok()?.len();
    let mut src = src;
    if len > LOG_COPY_BYTES {
        use std::io::{Seek, SeekFrom};
        src.seek(SeekFrom::Start(len - LOG_COPY_BYTES)).ok()?;
    }
    let mut out = std::fs::File::create(&dst).ok()?;
    std::io::copy(&mut src, &mut out).ok()?;
    drop(out);
    prune_logs(&dir, &dst, LOGS_PER_TASK);
    Some(dst.to_string_lossy().to_string())
}

/// Keeps the newest `keep` logs in `dir`, `latest` always among them. Newest
/// by when each was written, then by run id: an id from another scheme (or a
/// clock that went back) never makes a new log look old.
fn prune_logs(dir: &Path, latest: &Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut logs: Vec<(SystemTime, u64, PathBuf)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p != latest)
        .map(|p| {
            let at = std::fs::metadata(&p).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
            let id = p.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse().ok()).unwrap_or(0);
            (at, id, p)
        })
        .collect();
    logs.sort();
    let extra = (logs.len() + 1).saturating_sub(keep.max(1));
    for (_, _, p) in logs.into_iter().take(extra) {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pruning_keeps_the_newest_written_whatever_their_ids() {
        let d = std::env::temp_dir().join(format!("yard-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let t0 = SystemTime::now() - std::time::Duration::from_secs(1000);
        let write = |id: u64, secs: u64| {
            let p = d.join(format!("{id}.log"));
            let f = std::fs::File::create(&p).unwrap();
            f.set_modified(t0 + std::time::Duration::from_secs(secs)).unwrap();
            p
        };
        // Old runs with large ids, then a run whose id wrapped round to small.
        for i in 0..5u64 {
            write(99_999_000 + i, i);
        }
        let new = write(7, 100);
        prune_logs(&d, &new, 3);
        let mut left: Vec<String> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        left.sort();
        assert_eq!(left, ["7.log", "99999003.log", "99999004.log"]);
        // The same moment: ids decide, and the one just written stays.
        let same: Vec<PathBuf> = (1..5).map(|i| write(i, 500)).collect();
        prune_logs(&d, &same[0], 2);
        let mut left: Vec<String> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        left.sort();
        assert_eq!(left, ["1.log", "4.log"]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
