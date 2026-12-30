//! Job tracking from OSC 133 shell-integration marks (the FTCS convention
//! iTerm2 established, now supported by bash/zsh/fish integrations).
//!
//! A "job" is one command between the shell's `B` mark (command start) and
//! `D` mark (finished; integrations append the exit status). This is exact
//! detection — the shell tells us — unlike timing heuristics, so it also
//! yields the true exit code.
//!
//! Shells without the integration simply never emit marks and the tracker
//! stays silent; there is nothing to configure and no guessing.
//!
//! Only jobs that ran at least [`MIN_JOB_DURATION`] surface as completions:
//! the point is "that long thing I started is done", not every `ls`. Short
//! commands still update the state machine so a sequence of them doesn't
//! stall tracking.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// A shorter job than this is not worth a notification — the bar all
/// three job sources share: terminal commands gate here at capture time,
/// while the agent and SFTP sources gate through
/// `job_notify::passes_duration_gate`, which exempts errors.
pub const MIN_JOB_DURATION: Duration = Duration::from_secs(10);

/// Bounded queue of undelivered completions, so a session that produces
/// results faster than the UI drains them can't grow without limit
/// (dropping the oldest keeps the most recent — the ones still on screen).
const FINISHED_QUEUE_CAP: usize = 16;

/// Bounded log of recent long jobs for the AI terminal digest
/// ([`JobTracker::recent_finished`]). Never drained — the notification
/// poll drains [`JobTracker::finished`] every frame, so a digest peek at
/// send time would almost always see it empty; this second log survives
/// the poll so the AI still sees what finished minutes ago.
const RECENT_QUEUE_CAP: usize = 5;

/// One completed long-running command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FinishedJob {
    pub started_at: Instant,
    pub finished_at: Instant,
    /// Exit status from the `D;exit` mark. `None` when the shell never
    /// reported it — job killed before the mark, or an integration that
    /// omits the status.
    pub exit_code: Option<i64>,
}

impl FinishedJob {
    pub fn duration(&self) -> Duration {
        self.finished_at.duration_since(self.started_at)
    }
}

/// Per-session state machine fed by the VTE parser's OSC 133 dispatch.
/// Lives behind an `Arc<Mutex<..>>` shared between the reader thread
/// (writer) and the UI's per-frame poll (drainer), mirroring the recorder
/// and AI-capture taps.
#[derive(Debug, Default)]
pub struct JobTracker {
    running_since: Option<Instant>,
    finished: VecDeque<FinishedJob>,
    /// Never drained; peeked by the AI terminal digest. See
    /// [`RECENT_QUEUE_CAP`].
    recent: VecDeque<FinishedJob>,
}

impl JobTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// OSC 133 `A` — the prompt reappeared. Any job still marked running
    /// was interrupted (Ctrl-C, crashed integration, mid-output resize):
    /// close it without a status so it can still be reported if it was
    /// long enough.
    pub fn on_prompt_start(&mut self, now: Instant) {
        if let Some(started) = self.running_since.take() {
            self.record(started, now, None);
        }
    }

    /// OSC 133 `B` — a command starts. Re-anchoring (rather than ignoring)
    /// on a nested `B` keeps a buggy integration from producing runaway
    /// durations.
    pub fn on_command_start(&mut self, now: Instant) {
        self.running_since = Some(now);
    }

    /// OSC 133 `C` — output begins. No state of interest; the duration we
    /// report includes the shell's own startup between `B` and `C`, which
    /// is what the user perceives as "the command".
    pub fn on_output_start(&mut self, _now: Instant) {}

    /// OSC 133 `D[;exit]` — the command finished.
    pub fn on_command_end(&mut self, now: Instant, exit_code: Option<i64>) {
        if let Some(started) = self.running_since.take() {
            self.record(started, now, exit_code);
        }
    }

    fn record(&mut self, started_at: Instant, finished_at: Instant, exit_code: Option<i64>) {
        if finished_at.duration_since(started_at) < MIN_JOB_DURATION {
            return;
        }
        if self.finished.len() >= FINISHED_QUEUE_CAP {
            self.finished.pop_front();
        }
        self.finished.push_back(FinishedJob {
            started_at,
            finished_at,
            exit_code,
        });
        if self.recent.len() >= RECENT_QUEUE_CAP {
            self.recent.pop_front();
        }
        self.recent.push_back(FinishedJob {
            started_at,
            finished_at,
            exit_code,
        });
    }

    /// Drain completions for the UI's per-frame poll.
    pub fn take_finished(&mut self) -> Vec<FinishedJob> {
        self.finished.drain(..).collect()
    }

    /// Peek the most recent long jobs, oldest first, without consuming
    /// anything (the notification poll owns `finished`'s drain). Takes
    /// `&self` on purpose: a `&mut self` here would invite a draining
    /// implementation later and silently starve the digest.
    pub fn recent_finished(&self, max: usize) -> Vec<FinishedJob> {
        self.recent.iter().rev().take(max).rev().copied().collect()
    }

    /// State-machine visibility for the parse-path tests (the byte-level
    /// tests can't inject timestamps, so they observe state transitions
    /// instead; threshold semantics are covered by this module's own units).
    #[cfg(test)]
    pub(crate) fn running(&self) -> bool {
        self.running_since.is_some()
    }

    #[cfg(test)]
    pub(crate) fn finished_len(&self) -> usize {
        self.finished.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn long_job_surfaces_with_exit_code() {
        let mut t = JobTracker::new();
        let t0 = Instant::now();
        t.on_command_start(t0);
        t.on_command_end(t0 + secs(90), Some(0));
        let done = t.take_finished();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].exit_code, Some(0));
        assert_eq!(done[0].duration(), secs(90));
        assert_eq!(done[0].exit_code, Some(0));
        // Drained: a second poll sees nothing.
        assert!(t.take_finished().is_empty());
    }

    #[test]
    fn short_job_is_state_only() {
        let mut t = JobTracker::new();
        let t0 = Instant::now();
        t.on_command_start(t0);
        t.on_command_end(t0 + secs(1), Some(0));
        assert!(t.take_finished().is_empty());
        // But the state machine moved on — a following long D closes as its
        // own job, not a 91 s merge with the short one.
        t.on_command_start(t0 + secs(2));
        t.on_command_end(t0 + secs(62), Some(1));
        let done = t.take_finished();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].duration(), secs(60));
        assert_eq!(done[0].exit_code, Some(1));
    }

    #[test]
    fn end_without_start_is_ignored() {
        let mut t = JobTracker::new();
        let t0 = Instant::now();
        t.on_command_end(t0 + secs(60), Some(0));
        assert!(t.take_finished().is_empty());
    }

    #[test]
    fn prompt_start_closes_interrupted_job_without_status() {
        let mut t = JobTracker::new();
        let t0 = Instant::now();
        t.on_command_start(t0);
        // Ctrl-C: the shell never sends D, just the next prompt's A.
        t.on_prompt_start(t0 + secs(30));
        let done = t.take_finished();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].exit_code, None);
        assert_eq!(done[0].duration(), secs(30));
    }

    #[test]
    fn nested_start_reanchors_instead_of_running_away() {
        let mut t = JobTracker::new();
        let t0 = Instant::now();
        t.on_command_start(t0);
        t.on_command_start(t0 + secs(5)); // buggy/duplicated mark
        t.on_command_end(t0 + secs(45), Some(2));
        let done = t.take_finished();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].duration(), secs(40));
        assert_eq!(done[0].exit_code, Some(2));
    }

    #[test]
    fn output_start_is_a_noop() {
        let mut t = JobTracker::new();
        let t0 = Instant::now();
        t.on_command_start(t0);
        t.on_output_start(t0 + secs(1));
        t.on_command_end(t0 + secs(30), Some(0));
        assert_eq!(t.take_finished().len(), 1);
    }

    #[test]
    fn queue_is_capped_dropping_the_oldest() {
        let mut t = JobTracker::new();
        let t0 = Instant::now();
        for i in 0..(FINISHED_QUEUE_CAP + 4) as u64 {
            let start = t0 + secs(i * 100);
            t.on_command_start(start);
            t.on_command_end(start + secs(20), Some(i as i64));
        }
        let done = t.take_finished();
        assert_eq!(done.len(), FINISHED_QUEUE_CAP);
        // Oldest dropped → first surviving exit code is 4.
        assert_eq!(done[0].exit_code, Some(4));
        assert_eq!(
            done.last().unwrap().exit_code,
            Some((FINISHED_QUEUE_CAP + 3) as i64)
        );
    }

    #[test]
    fn recent_finished_peeks_without_consuming() {
        let mut t = JobTracker::new();
        let t0 = Instant::now();
        t.on_command_start(t0);
        t.on_command_end(t0 + secs(30), Some(0));
        t.on_command_start(t0 + secs(60));
        t.on_command_end(t0 + secs(120), Some(1));
        // Peeking twice returns the same jobs (oldest first).
        let first = t.recent_finished(5);
        let second = t.recent_finished(5);
        assert_eq!(first, second);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].exit_code, Some(0));
        assert_eq!(first[1].exit_code, Some(1));
        // The notification poll drains `finished`, but `recent` survives it —
        // a digest peek at send time must still see what already drained.
        assert_eq!(t.take_finished().len(), 2);
        assert_eq!(t.recent_finished(5).len(), 2);
    }

    #[test]
    fn recent_finished_caps_dropping_the_oldest() {
        let mut t = JobTracker::new();
        let t0 = Instant::now();
        for i in 0..(RECENT_QUEUE_CAP + 3) as u64 {
            let start = t0 + secs(i * 100);
            t.on_command_start(start);
            t.on_command_end(start + secs(20), Some(i as i64));
        }
        let recent = t.recent_finished(usize::MAX);
        assert_eq!(recent.len(), RECENT_QUEUE_CAP);
        // Oldest dropped → first surviving exit code is 3.
        assert_eq!(recent[0].exit_code, Some(3));
        assert_eq!(
            recent.last().unwrap().exit_code,
            Some((RECENT_QUEUE_CAP + 2) as i64)
        );
    }

    #[test]
    fn recent_finished_honors_max() {
        let mut t = JobTracker::new();
        let t0 = Instant::now();
        for i in 0..3i64 {
            let start = t0 + secs(i as u64 * 100);
            t.on_command_start(start);
            t.on_command_end(start + secs(20), Some(i));
        }
        let recent = t.recent_finished(1);
        assert_eq!(recent.len(), 1);
        // max takes the NEWEST jobs, still oldest-first within the slice.
        assert_eq!(recent[0].exit_code, Some(2));
    }
}
