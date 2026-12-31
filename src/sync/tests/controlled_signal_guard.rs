//! Drop guard that tears down a helper and its fixture groups.
//!
//! Tests that freeze or kill a helper part-way through use this guard so an
//! assertion failure cannot skip cleanup. The guard kills the helper's group
//! and every recorded fixture group and reaps the helper. When a helper has no
//! recorded fixture yet, drop freezes every helper thread before scanning
//! `/proc` for its children, so a runner that has not published `leader.pid`
//! is still found and no thread can start a fixture after the scan.

#![cfg(target_os = "linux")]

use std::process::Child;

use super::{
    controlled_helpers::child_pids,
    controlled_signals_support::{freeze_helper, kill_group},
};

/// Terminates a helper and its fixture groups when the guard is dropped.
pub(super) struct TerminationGuard {
    /// The helper process; it is reaped exactly once.
    child: Child,
    /// Recorded fixture group leaders, published or discovered.
    fixtures: Vec<u32>,
    /// Whether explicit cleanup finished, so drop does no further work.
    done: bool,
}

impl TerminationGuard {
    /// Wraps a running helper with no recorded fixture yet.
    pub(super) const fn new(child: Child) -> Self {
        Self {
            child,
            fixtures: Vec::new(),
            done: false,
        }
    }

    /// Returns a shared view of the helper process.
    pub(super) fn child(&self) -> &Child { &self.child }

    /// Returns a mutable view of the helper process.
    pub(super) fn child_mut(&mut self) -> &mut Child { &mut self.child }

    /// Records a fixture group leader for the drop teardown.
    pub(super) fn record_fixture(&mut self, fixture: u32) {
        if !self.fixtures.contains(&fixture) {
            self.fixtures.push(fixture);
        }
    }

    /// Records every discovered fixture group leader.
    pub(super) fn record_discovered(&mut self, leaders: &[u32]) {
        for leader in leaders {
            self.record_fixture(*leader);
        }
    }

    /// Marks cleanup complete, so drop does no further work.
    pub(super) fn disarm(&mut self) {
        self.done = true;
        self.fixtures.clear();
    }

    /// Kills the helper's group and every recorded fixture group, then reaps.
    pub(super) fn kill_and_reap(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _helper_killed = kill_group(self.child.id());
            let _killed = self.child.kill();
            let _reaped = self.child.wait();
        }
        self.kill_fixtures();
        self.done = true;
    }

    /// Kills every recorded fixture group and clears the list.
    fn kill_fixtures(&mut self) {
        for leader in self.fixtures.drain(..) {
            let _group_killed = kill_group(leader);
        }
    }

    /// Freezes the helper completely and records the fixture children seen
    /// in `/proc`.
    ///
    /// `freeze_helper` waits until every helper thread is stopped, so no
    /// thread can start a new fixture after the scan. If the freeze itself
    /// fails, the scan still runs so the guard kills whatever it can find.
    fn discover_running_fixtures(&mut self) {
        let _frozen = freeze_helper(&self.child);
        if let Ok(leaders) = child_pids(self.child.id()) {
            self.record_discovered(&leaders);
        }
    }
}

impl Drop for TerminationGuard {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        if matches!(self.child.try_wait(), Ok(None)) {
            self.discover_running_fixtures();
            let _helper_killed = kill_group(self.child.id());
            let _killed = self.child.kill();
            let _reaped = self.child.wait();
        }
        self.kill_fixtures();
        self.done = true;
    }
}
