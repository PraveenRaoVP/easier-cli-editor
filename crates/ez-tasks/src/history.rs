//! Bounded in-memory history of task runs.

use std::collections::VecDeque;
use std::time::SystemTime;

/// Maximum number of runs kept.
pub const HISTORY_CAP: usize = 100;

#[derive(Debug, Clone)]
pub struct TaskRun {
    pub name: String,
    pub command: String,
    pub started: SystemTime,
    pub finished: Option<SystemTime>,
    pub exit_code: Option<i32>,
}

/// Bounded history of task runs, kept in memory by the UI. Run indices
/// returned by [`TaskHistory::start`] stay valid even after older runs are
/// evicted (finishing an evicted run is a no-op).
#[derive(Debug, Default)]
pub struct TaskHistory {
    runs: VecDeque<TaskRun>,
    /// Number of runs evicted from the front; index = evicted + position.
    evicted: usize,
}

impl TaskHistory {
    /// Record the start of a run and return its index.
    pub fn start(&mut self, name: &str, command: &str) -> usize {
        if self.runs.len() >= HISTORY_CAP {
            self.runs.pop_front();
            self.evicted += 1;
        }
        self.runs.push_back(TaskRun {
            name: name.to_string(),
            command: command.to_string(),
            started: SystemTime::now(),
            finished: None,
            exit_code: None,
        });
        self.evicted + self.runs.len() - 1
    }

    /// Mark a run as finished.
    pub fn finish(&mut self, run: usize, exit_code: Option<i32>) {
        if let Some(r) = run.checked_sub(self.evicted).and_then(|i| self.runs.get_mut(i)) {
            r.finished = Some(SystemTime::now());
            r.exit_code = exit_code;
        }
    }

    /// All runs, newest first.
    pub fn runs(&self) -> Vec<&TaskRun> {
        self.runs.iter().rev().collect()
    }

    /// The most recently started run.
    pub fn last(&self) -> Option<&TaskRun> {
        self.runs.back()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_finish_and_cap() {
        let mut h = TaskHistory::default();
        assert!(h.last().is_none());
        let a = h.start("build", "make");
        let b = h.start("test", "make test");
        h.finish(a, Some(0));
        assert_eq!(h.runs().iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), vec!["test", "build"]);
        assert_eq!(h.runs()[1].exit_code, Some(0));
        assert!(h.runs()[1].finished.is_some());
        assert!(h.last().unwrap().finished.is_none());
        for i in 0..HISTORY_CAP {
            h.start(&format!("r{i}"), "x");
        }
        assert_eq!(h.runs().len(), HISTORY_CAP);
        h.finish(b, Some(1)); // evicted: no-op
        let last = h.start("final", "y");
        h.finish(last, Some(2));
        assert_eq!(h.last().unwrap().exit_code, Some(2));
        assert_eq!(h.last().unwrap().name, "final");
    }
}
