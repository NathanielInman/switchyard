//! What Switchyard remembers between runs: results, durations, parameter
//! history and your Shelf choices. Stored as JSON in the state directory.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use yard_core::errors::ErrorHit;
use yard_core::model::{LastRun, ParamUse};

const KEEP_RUNS: usize = 50;
const KEEP_DURATIONS: usize = 10;
/// Execs are any command anyone ran: what is kept of them ends.
const KEEP_EXECS: usize = 300;
const KEEP_EXEC_SECS: f64 = 30.0 * 86400.0;
const HALF_LIFE_DAYS: f64 = 7.0;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TaskHist {
    #[serde(default)]
    pub runs: Vec<f64>,
    #[serde(default)]
    pub durations: Vec<f64>,
    /// Cores each good build used at its busiest (a short average), newest
    /// last: what the main line expects of the task before it shares.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cpus: Vec<f32>,
    /// Memory each good build used at its most, newest last: how much more
    /// the main line expects of one that runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mems: Vec<u64>,
    #[serde(default)]
    pub last: Option<LastRun>,
    #[serde(default)]
    pub params: BTreeMap<String, Vec<ParamUse>>,
    /// The failure its lamp is red for, until someone acknowledges it or a
    /// later run passes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<Failure>,
    /// Scheduled runs that did not happen, until one finishes or someone
    /// acknowledges it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missed: Option<Missed>,
    /// Its schedule's next run as last planned, so the next daemon knows
    /// whether it passed meanwhile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<Due>,
    /// For a task with a `target`: the commit its last good run (or `yard
    /// mark`) put there.
    #[serde(default)]
    pub delivered: Option<Delivered>,
    /// For a task with a `target`: the latest try, when it failed. A stopped
    /// one after it is no news; the next good one ends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undelivered: Option<Failure>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct Missed {
    /// Unix seconds of the first slot missed.
    pub at: f64,
    pub runs: u32,
    pub why: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct Due {
    /// The schedule as written.
    pub schedule: String,
    /// Unix seconds.
    pub at: f64,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// A failure, and when it was.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct Failure {
    /// Unix seconds.
    pub at: f64,
    pub message: Option<String>,
    pub error: Option<ErrorHit>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Delivered {
    pub sha: String,
    /// Uncommitted changes in the tree it was built from.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dirty: u32,
    /// Unix seconds.
    pub at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct History {
    #[serde(default)]
    pub tasks: BTreeMap<String, TaskHist>,
    /// Explicit Shelf placement chosen on the board; overrides the manifest.
    #[serde(default)]
    pub shelved: BTreeMap<String, bool>,
    /// One-off runs waiting for their time, by task. Kept here so they
    /// survive a daemon restart.
    #[serde(default)]
    pub later: BTreeMap<String, Later>,
}

/// A run asked for at a time (`yard run <id> --at 18:00`).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Later {
    /// Unix seconds.
    pub at: f64,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub clean: bool,
}

/// Writes `text` so that a crash or a power cut leaves the old file or the new
/// one, never half of either.
pub fn write_whole(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

/// Where a file that does not parse is kept: `state.json.bad`, then
/// `state.json.bad.2` and so on.
fn bad_copy(path: &Path) -> PathBuf {
    let name = |n: u32| {
        let mut p = path.as_os_str().to_owned();
        p.push(if n == 1 { ".bad".to_string() } else { format!(".bad.{n}") });
        PathBuf::from(p)
    };
    (1..).map(name).find(|p| !p.exists()).unwrap_or_else(|| name(1))
}

/// A state file that could not be read, kept beside the new one.
#[derive(Debug, Clone, PartialEq)]
pub struct BadState {
    pub kept: PathBuf,
    pub why: String,
}

/// One an earlier start kept, which nobody has dealt with yet.
fn earlier(path: &Path) -> Option<BadState> {
    let mut kept = path.as_os_str().to_owned();
    kept.push(".bad");
    let kept = PathBuf::from(kept);
    kept.exists().then(|| BadState { kept, why: "at an earlier start".into() })
}

/// Writes `state.json` on a thread of its own: syncing it to disk can take a
/// while. The newest text wins, and one like the last is not written again.
pub struct Saver {
    tx: Option<Sender<String>>,
    last: String,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Saver {
    pub fn new(path: PathBuf) -> Saver {
        let (tx, rx) = channel::<String>();
        let thread = std::thread::spawn(move || {
            while let Ok(mut text) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    text = newer;
                }
                if let Err(e) = write_whole(&path, &text) {
                    eprintln!("switchyard: could not write {}: {e}", path.display());
                }
            }
        });
        Saver { tx: Some(tx), last: String::new(), thread: Some(thread) }
    }

    pub fn save(&mut self, h: &History) {
        let Ok(text) = serde_json::to_string_pretty(h) else { return };
        if text == self.last {
            return;
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(text.clone());
        }
        self.last = text;
    }

    /// Waits until everything is on disk.
    pub fn finish(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl History {
    /// What was remembered, and the file it could not be read from, if it
    /// could not: that one is kept, since the next save takes its place.
    pub fn load(path: &Path) -> (History, Option<BadState>) {
        let why = match std::fs::read_to_string(path) {
            Ok(t) => match serde_json::from_str(&t) {
                Ok(h) => return (h, earlier(path)),
                Err(e) => e.to_string(),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (History::default(), earlier(path)),
            Err(e) => e.to_string(),
        };
        let kept = bad_copy(path);
        if let Err(e) = std::fs::rename(path, &kept) {
            eprintln!("switchyard: could not keep {} as {}: {e}", path.display(), kept.display());
        }
        (History::default(), Some(BadState { kept, why }))
    }

    pub fn task(&mut self, id: &str) -> &mut TaskHist {
        self.tasks.entry(id.to_string()).or_default()
    }

    pub fn record_start(&mut self, id: &str, at: f64) {
        let t = self.task(id);
        t.runs.push(at);
        if t.runs.len() > KEEP_RUNS {
            let drop = t.runs.len() - KEEP_RUNS;
            t.runs.drain(..drop);
        }
    }

    pub fn record_duration(&mut self, id: &str, secs: f64) {
        let t = self.task(id);
        t.durations.push(secs);
        if t.durations.len() > KEEP_DURATIONS {
            let drop = t.durations.len() - KEEP_DURATIONS;
            t.durations.drain(..drop);
        }
    }

    pub fn record_cpu(&mut self, id: &str, cores: f32) {
        let t = self.task(id);
        t.cpus.push(cores);
        if t.cpus.len() > KEEP_DURATIONS {
            let drop = t.cpus.len() - KEEP_DURATIONS;
            t.cpus.drain(..drop);
        }
    }

    pub fn record_mem(&mut self, id: &str, peak: u64) {
        let t = self.task(id);
        t.mems.push(peak);
        if t.mems.len() > KEEP_DURATIONS {
            let drop = t.mems.len() - KEEP_DURATIONS;
            t.mems.drain(..drop);
        }
    }

    /// The most memory the task's recent good builds used, if any were seen.
    pub fn largest(&self, id: &str) -> Option<u64> {
        self.tasks.get(id)?.mems.iter().copied().max()
    }

    /// The most cores the task's recent good builds used, if any were seen.
    pub fn busiest(&self, id: &str) -> Option<f32> {
        self.tasks.get(id)?.cpus.iter().copied().reduce(f32::max)
    }

    /// Drops exec entries unused for a month, and all but the newest few
    /// hundred. True when any went.
    pub fn expire_execs(&mut self, now: f64) -> bool {
        let before = self.tasks.len();
        let mut execs: Vec<(f64, String)> = self
            .tasks
            .iter()
            .filter(|(id, _)| id.starts_with("exec."))
            .map(|(id, t)| (t.runs.last().copied().or(t.last.as_ref().map(|l| l.at)).unwrap_or(0.0), id.clone()))
            .collect();
        execs.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (i, (used, id)) in execs.iter().enumerate() {
            if i >= KEEP_EXECS || now - used > KEEP_EXEC_SECS {
                self.tasks.remove(id);
            }
        }
        before != self.tasks.len()
    }

    /// Adds a value to a parameter's history, newest first, keeping starred
    /// values no matter how old they are.
    pub fn record_param(&mut self, id: &str, param: &str, value: &str, at: f64, keep: usize) {
        let list = self.task(id).params.entry(param.to_string()).or_default();
        let starred = list.iter().any(|u| u.value == value && u.starred);
        list.retain(|u| u.value != value);
        list.insert(0, ParamUse { value: value.to_string(), at, starred });
        let mut unstarred_seen = 0;
        list.retain(|u| {
            if u.starred {
                true
            } else {
                unstarred_seen += 1;
                unstarred_seen <= keep.max(1)
            }
        });
    }

    pub fn star(&mut self, id: &str, param: &str, value: &str, starred: bool, at: f64) {
        let list = self.task(id).params.entry(param.to_string()).or_default();
        match list.iter_mut().find(|u| u.value == value) {
            Some(u) => u.starred = starred,
            None => list.insert(0, ParamUse { value: value.to_string(), at, starred }),
        }
    }

    pub fn frecency(&self, id: &str, now: f64) -> f64 {
        self.tasks.get(id).map(|t| t.runs.iter().map(|r| 0.5f64.powf(((now - r) / 86400.0).max(0.0) / HALF_LIFE_DAYS)).sum()).unwrap_or(0.0)
    }

    pub fn last_used(&self, id: &str) -> Option<f64> {
        self.tasks.get(id).and_then(|t| t.runs.last().copied())
    }

    pub fn typical(&self, id: &str) -> Option<f64> {
        let t = self.tasks.get(id)?;
        if t.durations.is_empty() {
            return None;
        }
        let mut d = t.durations.clone();
        d.sort_by(|a, b| a.partial_cmp(b).unwrap());
        Some(d[d.len() / 2])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_file_that_does_not_parse_is_kept() {
        let d = std::env::temp_dir().join(format!("yard-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("state.json");
        assert_eq!(History::load(&f).1, None);
        for (n, text) in [("state.json.bad", "{\"tasks\":{\"a\""), ("state.json.bad.2", "")] {
            std::fs::write(&f, text).unwrap();
            let (h, bad) = History::load(&f);
            assert!(h.tasks.is_empty());
            assert_eq!(bad.unwrap().kept, d.join(n));
            assert_eq!(std::fs::read_to_string(d.join(n)).unwrap(), text);
        }
        let mut h = History::default();
        h.record_start("a", 1.0);
        let mut s = Saver::new(f.clone());
        s.save(&h);
        s.finish();
        let before = std::fs::metadata(&f).unwrap().modified().unwrap();
        assert_eq!(History::load(&f).0.last_used("a"), Some(1.0));
        assert!(!d.join("state.json.tmp").exists());
        // The same again is not written again.
        let mut s = Saver::new(f.clone());
        s.save(&h);
        s.save(&h);
        assert!(s.last.contains("\"a\""));
        s.finish();
        assert!(std::fs::metadata(&f).unwrap().modified().unwrap() >= before);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn params_keep_stars() {
        let mut h = History::default();
        for i in 0..5 {
            h.record_param("t", "seed", &i.to_string(), i as f64, 3);
        }
        h.star("t", "seed", "3", true, 9.0);
        h.record_param("t", "seed", "9", 10.0, 2);
        let vals: Vec<_> = h.tasks["t"].params["seed"].iter().map(|u| u.value.clone()).collect();
        assert_eq!(vals, vec!["9", "4", "3"]);
        h.record_param("t", "seed", "3", 11.0, 2);
        assert!(h.tasks["t"].params["seed"][0].starred);
    }

    #[test]
    fn busiest_is_the_most_of_recent_builds() {
        let mut h = History::default();
        assert_eq!(h.busiest("t"), None);
        h.record_cpu("t", 1.0);
        h.record_cpu("t", 6.5);
        h.record_cpu("t", 2.0);
        assert_eq!(h.busiest("t"), Some(6.5));
        for _ in 0..KEEP_DURATIONS {
            h.record_cpu("t", 1.0);
        }
        assert_eq!(h.busiest("t"), Some(1.0));
    }

    #[test]
    fn largest_is_the_most_of_recent_builds() {
        let mut h = History::default();
        assert_eq!(h.largest("t"), None);
        h.record_mem("t", 5);
        h.record_mem("t", 9);
        assert_eq!(h.largest("t"), Some(9));
        for _ in 0..KEEP_DURATIONS {
            h.record_mem("t", 4);
        }
        assert_eq!(h.largest("t"), Some(4));
    }

    #[test]
    fn exec_entries_expire_and_tasks_do_not() {
        let mut h = History::default();
        let now = 100.0 * 86400.0;
        h.record_start("storefront", 0.0);
        h.record_start("exec.old.make", now - 31.0 * 86400.0);
        for i in 0..(KEEP_EXECS + 5) {
            h.record_start(&format!("exec.r.c{i}"), now - 1000.0 + i as f64);
        }
        assert!(h.expire_execs(now));
        assert!(h.tasks.contains_key("storefront") && !h.tasks.contains_key("exec.old.make"));
        assert!(!h.tasks.contains_key("exec.r.c4") && h.tasks.contains_key("exec.r.c5"));
        assert_eq!(h.tasks.len(), KEEP_EXECS + 1);
        assert!(!h.expire_execs(now));
    }

    #[test]
    fn frecency_decays() {
        let mut h = History::default();
        let now = 100.0 * 86400.0;
        h.record_start("a", now);
        h.record_start("b", now - 7.0 * 86400.0);
        assert!((h.frecency("a", now) - 1.0).abs() < 1e-9);
        assert!((h.frecency("b", now) - 0.5).abs() < 1e-9);
        assert_eq!(h.frecency("none", now), 0.0);
    }

    #[test]
    fn typical_is_median() {
        let mut h = History::default();
        for d in [10.0, 50.0, 20.0] {
            h.record_duration("a", d);
        }
        assert_eq!(h.typical("a"), Some(20.0));
    }
}
