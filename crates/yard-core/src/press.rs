//! Pressing and holding tiles and menu rows, the same on both boards.

use crate::manifest::Confirm;
use crate::model::{Phase, TaskView};
use crate::protocol::Request;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// How long a guarded run has to be held.
pub const HOLD: Duration = Duration::from_millis(1200);
/// How long a press waits before it opens the variants instead.
pub const LONG_PRESS: Duration = Duration::from_millis(450);

/// What a run adds to its task's id.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RunArgs {
    pub variant: Option<String>,
    pub params: BTreeMap<String, String>,
    pub clean: bool,
    /// Stops the run in flight instead.
    pub stop: bool,
}

impl RunArgs {
    /// What to ask the daemon for. `confirmed` only once the guard was passed:
    /// the daemon refuses a guarded task without it.
    pub fn request(self, id: &str, confirmed: bool) -> Request {
        let id = id.to_string();
        let confirm = confirmed.then(|| id.clone());
        if self.stop {
            return Request::Stop { id, confirm };
        }
        Request::Run { id, params: self.params, variant: self.variant, clean: self.clean, confirm }
    }
}

/// Whether pressing the tile starts a hold. A failed tile opens its log.
pub fn needs_hold(v: &TaskView) -> bool {
    v.confirm == Confirm::Hold && v.phase != Phase::Failed
}

/// A hold-to-confirm in progress. `K` is the toolkit's physical key.
#[derive(Debug, Clone, PartialEq)]
pub struct Hold<K> {
    pub id: String,
    pub run: RunArgs,
    /// The key being held; none for the mouse.
    pub key: Option<K>,
    /// The menu row being held; none for a tile.
    pub row: Option<usize>,
    started: Instant,
}

impl<K: PartialEq> Hold<K> {
    pub fn new(id: &str, run: RunArgs, key: Option<K>, row: Option<usize>, now: Instant) -> Hold<K> {
        Hold { id: id.to_string(), run, key, row, started: now }
    }

    /// 0 to 1.
    pub fn progress(&self, now: Instant) -> f64 {
        (now.duration_since(self.started).as_secs_f64() / HOLD.as_secs_f64()).min(1.0)
    }

    pub fn done(&self, now: Instant) -> bool {
        self.progress(now) >= 1.0
    }

    /// Whether letting this key go ends it.
    pub fn held_by(&self, key: &K) -> bool {
        self.key.as_ref() == Some(key)
    }
}

/// A mouse press on a tile, until its release.
#[derive(Debug, Clone, PartialEq)]
pub struct Press {
    pub id: String,
    started: Instant,
    spent: bool,
}

impl Press {
    pub fn new(id: &str, now: Instant) -> Press {
        Press { id: id.to_string(), started: now, spent: false }
    }

    /// The pointer moved. Off the tile, the press is over for good, whatever
    /// it comes back to.
    pub fn moved(&mut self, inside: bool) {
        self.spent |= !inside;
    }

    /// True once, when the press has lasted long enough to open the variants.
    pub fn long(&mut self, now: Instant) -> bool {
        let due = !self.spent && now.duration_since(self.started) >= LONG_PRESS;
        self.spent |= due;
        due
    }

    /// The button came up: the task to activate, if any.
    pub fn release(self) -> Option<String> {
        (!self.spent).then_some(self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_press_that_leaves_its_tile_runs_nothing() {
        let t = Instant::now();
        let mut p = Press::new("a", t);
        p.moved(true);
        assert_eq!(p.clone().release().as_deref(), Some("a"));
        p.moved(false);
        p.moved(true);
        assert!(!p.long(t + LONG_PRESS));
        assert_eq!(p.release(), None);
    }

    #[test]
    fn a_long_press_is_not_also_a_click() {
        let t = Instant::now();
        let mut p = Press::new("a", t);
        assert!(!p.long(t + LONG_PRESS - Duration::from_millis(1)));
        assert!(p.long(t + LONG_PRESS));
        assert!(!p.long(t + LONG_PRESS * 2));
        assert_eq!(p.release(), None);
    }

    #[test]
    fn a_hold_is_matched_by_key_not_letter() {
        let t = Instant::now();
        let h = Hold::new("a", RunArgs::default(), Some(38u32), None, t);
        assert!(h.held_by(&38) && !h.held_by(&39));
        assert!(!h.done(t + HOLD - Duration::from_millis(1)));
        assert!(h.done(t + HOLD));
        assert!(!Hold::new("a", RunArgs::default(), None, Some(1), t).held_by(&38u32));
    }

    #[test]
    fn a_failed_guarded_tile_opens_its_log() {
        let mut v = TaskView { confirm: Confirm::Hold, ..Default::default() };
        assert!(needs_hold(&v));
        v.phase = Phase::Failed;
        assert!(!needs_hold(&v));
    }
}
