//! Job-completion routing: any long-running activity → the right surface.
//!
//! Sources — today: terminal OSC 133 jobs, agent run completions, and SFTP
//! transfer completions; ZMODEM transfers are meant to share the same sink —
//! pre-format their localized message and hand one notice to
//! [`PortalApp::route_job_completion`]. Split in two along the only seam
//! that pays for itself:
//!
//! - **Engine** ([`classify`] + [`job_level`] + [`passes_duration_gate`] +
//!   [`OsBurst`]): the pure routing decision and the outbound burst
//!   coalescer. Knows nothing about [`PortalApp`], egui, or what kind of
//!   activity finished — identity enters as an opaque key, content as a
//!   ready-made message, and the verdict comes back. Unit-tested
//!   headlessly here.
//! - **Glue** (the `impl PortalApp` below): executes the verdict (in-app
//!   toast / OS ping). Deliberately logic-free; message wording lives with
//!   each source.
//!
//! One finished long-running activity is delivered immediately to exactly
//! one surface, chosen by window focus alone at completion time:
//!
//! | window focused     | job's tab active | surface
//! |--------------------|------------------|------------------
//! | yes                | yes              | silent — watching it
//! | yes                | no               | in-app toast
//! | no / not yet known | either           | OS notification
//!
//! No holding queue on purpose: a completion fired while Portal is
//! unfocused goes straight to the system, whose notification center keeps
//! it until the user returns — parking notices and replaying them (stale)
//! on return was the worse trade. OS-bound completions do coalesce for a
//! couple of seconds ([`OsBurst`]), so a batch of jobs finishing together
//! is one summary ping instead of an alarm cascade — a rate limiter, not
//! a queue: nothing waits for the user to come back. Every OS notification
//! carries the click-through [`Activation`], so tapping it focuses Portal
//! on the job's window and tab.

use std::time::{Duration, Instant};

use crate::agent::types::{AgentPhase, RunStatus};
use crate::notify::{Activation, NotifyRequest};
use crate::sftp::{TransferNotice, TransferOutcome};
use crate::ssh::{AppNotification, NotificationLevel};
use crate::terminal::jobs::{FinishedJob, MIN_JOB_DURATION};
use crate::ui::i18n::Language;

use super::PortalApp;

// ── Engine ─────────────────────────────────────────────────────────────────
// Pure routing decisions. No `PortalApp`, no egui, no source semantics:
// UI identity enters as an opaque key, content as a ready-made message.

/// Where one finished job should go, given the current focus state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JobRoute {
    /// Fire an OS notification now.
    OsNow,
    /// In-app toast (window focused, but another tab is showing).
    Toast,
    /// The user is watching this very tab — nothing to announce.
    Silent,
}

/// Pure routing decision: window focus is the whole matrix. An unfocused
/// window — or focus not yet reported (first frames) — routes to the OS,
/// whose notification center persists the notice until it is seen.
fn classify(window_focused: Option<bool>, tab_active: bool) -> JobRoute {
    if window_focused == Some(true) {
        if tab_active {
            JobRoute::Silent
        } else {
            JobRoute::Toast
        }
    } else {
        JobRoute::OsNow
    }
}

/// Toast level follows the exit code: success is informational, a real
/// failure an error, an interrupted job (no status) a warning.
pub(crate) fn job_level(exit_code: Option<i64>) -> NotificationLevel {
    match exit_code {
        Some(0) => NotificationLevel::Info,
        Some(_) => NotificationLevel::Error,
        None => NotificationLevel::Warning,
    }
}

/// Duration gate for the agent and SFTP sources — the terminal tracker
/// applies [`MIN_JOB_DURATION`] itself at capture time. The bar exists
/// for successes only: "that long thing I started is done". Bad news —
/// errors, and partial results that left files behind — is worth hearing
/// about at any duration; a transfer failure's notice even carries no
/// duration at all (`secs` is 0 by design — an echoed failed job has no
/// start time), so a duration rule there would mute every failure
/// notice.
pub(crate) fn passes_duration_gate(secs: u64, level: &NotificationLevel) -> bool {
    *level != NotificationLevel::Info || secs >= MIN_JOB_DURATION.as_secs()
}

/// Agent-run completion edge: the previous scan's phase → this scan's phase.
/// Fires only when a run crossed from running to terminal — never on a
/// never-run `Idle` (the default), never on `Failed` staying `Failed` (a
/// stuck-failed handle must not re-ping every frame). `stopped_by_user`
/// suppresses: a run the user ended themselves is not news. The payload-free
/// [`AgentPhase`] comparison matters — `is_running()` counts `Failed` as
/// running, which would swallow the failure edge entirely.
fn agent_completion_edge(
    prev: AgentPhase,
    cur: AgentPhase,
    stopped_by_user: bool,
) -> Option<NotificationLevel> {
    if stopped_by_user {
        return None;
    }
    let was_running = matches!(
        prev,
        AgentPhase::Streaming | AgentPhase::ExecutingTools | AgentPhase::WaitingApproval
    );
    if !was_running {
        return None;
    }
    match cur {
        AgentPhase::Idle => Some(NotificationLevel::Info),
        AgentPhase::Failed => Some(NotificationLevel::Error),
        _ => None,
    }
}

/// Localized one-line completion text for an agent run. Success reports the
/// duration; failure reports the error's first line — a long transport
/// message is unreadable past that in a one-line notification.
fn agent_message(lang: &Language, tab_title: &str, secs: u64, error: Option<&str>) -> String {
    match error {
        Some(err) => {
            let detail = err
                .lines()
                .next()
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format_duration(secs));
            lang.tf2("job.notify.agent_failed", tab_title, &detail)
        }
        None => lang.tf2(
            "job.notify.agent_success",
            tab_title,
            &format_duration(secs),
        ),
    }
}

/// Toast level for a finished transfer: clean success informational, a
/// directory with some failed files a warning, a dead transfer an error.
fn transfer_level(outcome: TransferOutcome) -> NotificationLevel {
    match outcome {
        TransferOutcome::Done => NotificationLevel::Info,
        TransferOutcome::Partial => NotificationLevel::Warning,
        TransferOutcome::Failed => NotificationLevel::Error,
    }
}

/// Localized one-line completion text for a transfer. Directory successes
/// speak in file counts (the progress slot's filename at completion time is
/// the last file walked, not the directory); failures name the transfer and
/// the error's first line.
fn transfer_message(lang: &Language, n: &TransferNotice) -> String {
    match n.outcome {
        TransferOutcome::Failed => {
            let detail = n
                .error
                .as_deref()
                .and_then(|e| e.lines().next())
                .filter(|l| !l.is_empty())
                .unwrap_or("error");
            if n.is_upload {
                lang.tf2("job.notify.sftp_upload_failed", &n.name, detail)
            } else {
                lang.tf2("job.notify.sftp_download_failed", &n.name, detail)
            }
        }
        _ => {
            let time = format_duration(n.secs);
            match (n.is_upload, n.dir_files) {
                (true, Some(count)) => {
                    lang.tf2("job.notify.sftp_dir_upload", &count.to_string(), &time)
                }
                (false, Some(count)) => {
                    lang.tf2("job.notify.sftp_dir_download", &count.to_string(), &time)
                }
                (true, None) => lang.tf2("job.notify.sftp_upload", &n.name, &time),
                (false, None) => lang.tf2("job.notify.sftp_download", &n.name, &time),
            }
        }
    }
}

/// "12m 34s" style — unit letters stay literal across the supported
/// languages.
fn format_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

/// OS-bound completions coalesce within this window before sending —
/// enough for the burst to assemble, short enough that a lone job is only
/// slightly delayed. A couple of seconds of blur is invisible against a
/// job that just ran ≥ 10 s.
const BURST_WINDOW: Duration = Duration::from_secs(2);

/// More individual pings than this inside the window earn one summary
/// instead of an alarm cascade.
const BURST_SUMMARY_MIN: usize = 4;

/// Slack added when scheduling the burst-flush repaint: waking at exactly
/// the deadline can land ~1 ms early (timer granularity), find nothing
/// due, and leave the rest of the burst unscheduled — stuck until some
/// unrelated event repaints.
const WAKE_MARGIN: Duration = Duration::from_millis(100);

/// One OS-bound completion waiting out the coalescing window. The message
/// is final (source-formatted, localized); delivery only adds a title.
#[derive(Debug, Clone)]
pub(crate) struct PendingSend {
    pub(crate) message: String,
    /// A real failure → timeSensitive / critical urgency upstream.
    pub(crate) urgent: bool,
    /// Click-through target; `None` only for sources that cannot name one.
    pub(crate) activation: Option<Activation>,
}

/// Burst coalescer for OS-bound completions: collect for
/// [`BURST_WINDOW`], then flush — individually when only a few piled up,
/// as one summary when [`BURST_SUMMARY_MIN`] or more did. Not a queue:
/// nothing waits for the user to return, every item leaves within
/// [`BURST_WINDOW`].
#[derive(Debug, Default)]
pub(crate) struct OsBurst {
    pending: Vec<(Instant, PendingSend)>,
    /// Earliest `t + BURST_WINDOW` among pending items — the deadline the
    /// glue schedules a repaint for. Without it, the last completion before
    /// the UI goes idle (transfers end, agent finishes, tray minimized)
    /// would sit in the burst forever: nothing else wakes the loop.
    /// `None` = nothing pending.
    earliest_due: Option<Instant>,
}

impl OsBurst {
    /// Hand over one OS-bound completion.
    pub(crate) fn push(&mut self, now: Instant, item: PendingSend) {
        let due = now + BURST_WINDOW;
        self.earliest_due = Some(match self.earliest_due {
            Some(e) => e.min(due),
            None => due,
        });
        self.pending.push((now, item));
    }

    /// The feature was switched off: everything pending is stale by the
    /// time it comes back.
    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.earliest_due = None;
    }

    /// How long until something in the burst is due, for repaint
    /// scheduling. `None` = empty burst (or already due), nothing to wake
    /// for.
    pub(crate) fn wake_hint(&self, now: Instant) -> Option<Duration> {
        self.earliest_due
            .and_then(|d| d.checked_duration_since(now))
    }

    /// Items ready to deliver at `now`: everything once
    /// [`BURST_SUMMARY_MIN`] piled up (the summary is already warranted —
    /// no reason to wait out the window), otherwise those whose
    /// [`BURST_WINDOW`] elapsed. Empty when still collecting.
    pub(crate) fn due(&mut self, now: Instant) -> Vec<PendingSend> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        if self.pending.len() >= BURST_SUMMARY_MIN {
            self.earliest_due = None;
            return std::mem::take(&mut self.pending)
                .into_iter()
                .map(|(_, i)| i)
                .collect();
        }
        let (ready, keep): (Vec<_>, Vec<_>) = self
            .pending
            .drain(..)
            .partition(|(t, _)| now.duration_since(*t) >= BURST_WINDOW);
        // Re-derive the deadline from whatever survived the partition —
        // the glue re-arms its repaint from this after every flush.
        self.earliest_due = keep.iter().map(|(t, _)| *t + BURST_WINDOW).min();
        self.pending = keep;
        ready.into_iter().map(|(_, i)| i).collect()
    }
}

// ── Glue ───────────────────────────────────────────────────────────────────
// Everything that needs the live app: the focus reading, delivery sinks.
// No routing decisions are made here; message wording lives with each
// source.

impl PortalApp {
    /// Shared sink for every job source: one finished activity, one
    /// surface, by the focus matrix. `tab_id: None` marks a window-scoped
    /// source (routed as never-tab-active).
    pub(crate) fn route_job_completion(
        &mut self,
        viewport_key: u64,
        tab_id: Option<u64>,
        window_focused: Option<bool>,
        message: String,
        level: NotificationLevel,
    ) {
        // Is the user looking at the very tab that produced this? (Always
        // no for window-scoped sources.) Read-only lookup, done before any
        // mutation below.
        let tab_active = match tab_id {
            None => false,
            Some(tab_id) => self
                .windows
                .iter()
                .find(|w| w.viewport_id.0.value() == viewport_key)
                .is_some_and(|w| w.tabs.get(w.active_tab).is_some_and(|t| t.id == tab_id)),
        };
        match classify(window_focused, tab_active) {
            JobRoute::Silent => {}
            JobRoute::Toast => {
                if let Some(window) = self
                    .windows
                    .iter_mut()
                    .find(|w| w.viewport_id.0.value() == viewport_key)
                {
                    window.notifications.push(AppNotification {
                        message,
                        level,
                        created_at: std::time::Instant::now(),
                    });
                }
            }
            JobRoute::OsNow => {
                let urgent = level == NotificationLevel::Error;
                let activation = Some(Activation {
                    viewport_key,
                    tab_id,
                });
                self.os_burst.push(
                    Instant::now(),
                    PendingSend {
                        message,
                        urgent,
                        activation,
                    },
                );
            }
        }
    }

    /// Deliver coalesced OS-bound completions: one localized summary when
    /// a burst piled up, otherwise each message on its own ping.
    fn flush_os_burst(&mut self) {
        let items = self.os_burst.due(Instant::now());
        if items.is_empty() {
            return;
        }
        if items.len() >= BURST_SUMMARY_MIN {
            let urgent = items.iter().any(|i| i.urgent);
            let message = self
                .language
                .tf("job.notify.burst", &items.len().to_string());
            let activation = items.iter().find_map(|i| i.activation);
            crate::notify::send(NotifyRequest {
                title: "Portal".into(),
                body: message,
                urgent,
                activation,
            });
        } else {
            for item in items {
                crate::notify::send(NotifyRequest {
                    title: "Portal".into(),
                    body: item.message,
                    urgent: item.urgent,
                    activation: item.activation,
                });
            }
        }
    }

    /// Trustworthy focus for `window_idx`. The hidden root window never
    /// renders, so its `focused` flag still holds whatever was true before
    /// it was hidden — possibly `Some(true)`, which would misroute a
    /// completion into a toast on a window nobody is looking at. Treat the
    /// hidden root as unknown (→ routes to the OS, which persists the
    /// notice); every rendered window's flag is at most one frame stale.
    pub fn window_focus(&self, window_idx: usize) -> Option<bool> {
        if window_idx == 0 && self.windows.first().is_some_and(|w| w.close_requested) {
            return None;
        }
        self.windows.get(window_idx).and_then(|w| w.focused)
    }

    /// Re-arm the burst-flush repaint: if anything is still waiting out the
    /// coalescing window, a frame must exist when it comes due.
    fn schedule_burst_wake(&self, ctx: &egui::Context) {
        if let Some(delay) = self.os_burst.wake_hint(Instant::now()) {
            ctx.request_repaint_after(delay + WAKE_MARGIN);
        }
    }

    /// Agent source: scan every tab of every window for run completions.
    /// Runs happen per tab (`tab.ai_chat`); the runner thread announces
    /// terminal transitions with a repaint, so a frame — and therefore this
    /// scan — always exists between the run starting and finishing. Called
    /// once per frame from `update`, after the render pass.
    pub fn poll_agent_notifications(&mut self, ctx: &egui::Context) {
        struct Completion {
            viewport_key: u64,
            tab_id: u64,
            tab_title: String,
            secs: u64,
            error: Option<String>,
            level: NotificationLevel,
            focused: Option<bool>,
        }

        // 1. Collect through the Arc locks. `last_seen_phase` is updated
        // unconditionally every frame (not gated on the setting) so the
        // edge detector stays armed across a toggle-off window — otherwise
        // re-enabling would fire on a long-stale transition. The runner
        // holds the agent lock only briefly (its decision wait polls with a
        // timeout), so a WaitingApproval park never stalls this loop.
        let root_hidden = self.windows.first().is_some_and(|w| w.close_requested);
        let mut completions: Vec<Completion> = Vec::new();
        for (wi, window) in self.windows.iter().enumerate() {
            let focused = if wi == 0 && root_hidden {
                None
            } else {
                window.focused
            };
            let viewport_key = window.viewport_id.0.value();
            for tab in &window.tabs {
                let fired = {
                    let Ok(mut chat) = tab.ai_chat.lock() else {
                        continue;
                    };
                    // Read the run state first and drop its guard: the
                    // `agent` lock borrows `chat` immutably, so
                    // `last_seen_phase` can only be written after it is
                    // released. If the runner transitions in between, every
                    // interleaving is benign — the edge fires a frame late
                    // at worst, never falsely.
                    let (cur, stopped, secs, error) = {
                        let Ok(agent) = chat.agent.lock() else {
                            continue;
                        };
                        (
                            agent.status.phase(),
                            agent.stopped_by_user,
                            agent.started_at.map(|t| t.elapsed().as_secs()).unwrap_or(0),
                            match &agent.status {
                                RunStatus::Failed(e) => Some(e.clone()),
                                _ => None,
                            },
                        )
                    };
                    // One frame, one observation: swap in the current phase
                    // and compare against what the last scan saw.
                    let prev = std::mem::replace(&mut chat.last_seen_phase, cur);
                    agent_completion_edge(prev, cur, stopped).map(|level| (level, secs, error))
                };
                if let Some((level, secs, error)) = fired {
                    // Only successes are duration-gated (see
                    // `passes_duration_gate`): bad news announces at any
                    // length.
                    if passes_duration_gate(secs, &level) {
                        completions.push(Completion {
                            viewport_key,
                            tab_id: tab.id,
                            tab_title: tab.title.clone(),
                            secs,
                            error,
                            level,
                            focused,
                        });
                    }
                }
            }
        }
        if completions.is_empty() {
            return;
        }

        // 2. Format and route with copied data — no lock spans the sink,
        // which mutates `self.windows`. The setting gates delivery, not the
        // scan (see above).
        let enabled = self.settings.job_notifications;
        if !enabled {
            return;
        }
        for c in completions {
            let message = agent_message(&self.language, &c.tab_title, c.secs, c.error.as_deref());
            self.route_job_completion(c.viewport_key, Some(c.tab_id), c.focused, message, c.level);
        }
        // The OsNow pushes above land in the burst; a frame must exist at
        // its deadline even if this scan is the last thing that ever runs.
        self.schedule_burst_wake(ctx);
    }

    /// SFTP-transfer source: one finished transfer, captured by the
    /// browser's `poll` and handed over by the app's per-frame browser loop
    /// (which supplies the owning window's identity — transfers are
    /// window-scoped, so the matrix treats them as never-tab-active).
    pub fn route_transfer_completion(
        &mut self,
        ctx: &egui::Context,
        viewport_key: u64,
        window_focused: Option<bool>,
        notice: TransferNotice,
    ) {
        if !self.settings.job_notifications {
            return;
        }
        let level = transfer_level(notice.outcome);
        // Only successes are duration-gated (see `passes_duration_gate`):
        // `Done` needs the terminal's 10s bar, `Partial`/`Failed`
        // announce at any length.
        if !passes_duration_gate(notice.secs, &level) {
            return;
        }
        let message = transfer_message(&self.language, &notice);
        self.route_job_completion(viewport_key, None, window_focused, message, level);
        self.schedule_burst_wake(ctx);
    }

    /// Click-through drain: OS notification taps arrive on platform
    /// callback threads and land in the channel — focus the target window
    /// and switch to the job's tab here, on the UI thread, one `Focus`
    /// viewport command per tap. Called per frame from the app update.
    pub fn handle_notification_activations(&mut self, ctx: &egui::Context) {
        while let Ok(a) = self.activation_rx.try_recv() {
            let target = self
                .windows
                .iter()
                .enumerate()
                .find(|(_, w)| w.viewport_id.0.value() == a.viewport_key)
                .map(|(i, w)| (i, w.viewport_id));
            if let Some((wi, viewport)) = target {
                if let Some(tab_id) = a.tab_id {
                    if let Some(ti) = self.windows[wi].tabs.iter().position(|t| t.id == tab_id) {
                        self.windows[wi].active_tab = ti;
                    }
                }
                ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Focus);
            }
        }
    }

    /// Settings toggle for the whole job-notification path. Enabling asks
    /// the OS for authorization where such a grant exists (idempotent on
    /// macOS, a no-op elsewhere); disabling stops the routes and drops
    /// anything still waiting out the coalescing window — by the time the
    /// feature comes back it would be stale.
    pub fn set_job_notifications(&mut self, enabled: bool) {
        self.settings.job_notifications = enabled;
        if enabled {
            crate::notify::request_permission();
        } else {
            self.os_burst.clear();
        }
    }

    /// Terminal source: drain finished OSC 133 jobs from every session of
    /// `window_idx` and route each through the shared sink. Called per
    /// frame from `render_window_content`; also drives the burst flush.
    pub fn poll_job_notifications(&mut self, ctx: &egui::Context, window_idx: usize) {
        if !self.settings.job_notifications {
            return;
        }
        self.flush_os_burst();
        // Anything still waiting out the burst window needs a frame at its
        // deadline — the last completion before the UI goes idle otherwise
        // never flushes.
        self.schedule_burst_wake(ctx);

        // 1. Drain (through the Arc locks; `&self` borrows only).
        let mut finished: Vec<(usize, FinishedJob)> = Vec::new();
        if let Some(window) = self.windows.get(window_idx) {
            for (ti, tab) in window.tabs.iter().enumerate() {
                for session in &tab.sessions {
                    for job in session.kind.drain_finished_jobs() {
                        finished.push((ti, job));
                    }
                }
            }
        }
        if finished.is_empty() {
            return;
        }

        // 2. Format with copied data, then route — no borrow spans both.
        let focused = ctx.input(|i| i.viewport().focused);
        let viewport_key = self.windows[window_idx].viewport_id.0.value();
        let tab_meta: Vec<(u64, String)> = self.windows[window_idx]
            .tabs
            .iter()
            .map(|t| (t.id, t.title.clone()))
            .collect();
        for (ti, job) in finished {
            let Some((tab_id, tab_title)) = tab_meta.get(ti) else {
                continue;
            };
            let message = self.job_message(tab_title, job.exit_code, job.duration().as_secs());
            let level = job_level(job.exit_code);
            self.route_job_completion(viewport_key, Some(*tab_id), focused, message, level);
        }
    }

    /// Localized one-line completion text for terminal jobs. Exit code
    /// `None` (interrupted, no `D` mark) composes a detail clause, keeping
    /// every i18n key at two placeholders or fewer.
    fn job_message(&self, tab_title: &str, exit_code: Option<i64>, secs: u64) -> String {
        let time = format_duration(secs);
        match exit_code {
            Some(0) => self.language.tf2("job.notify.success", tab_title, &time),
            Some(code) => {
                let detail = self
                    .language
                    .tf2("job.notify.exit_after", &code.to_string(), &time);
                self.language.tf2("job.notify.failed", tab_title, &detail)
            }
            None => {
                let detail = self.language.tf("job.notify.interrupted_detail", &time);
                self.language.tf2("job.notify.failed", tab_title, &detail)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focused_on_the_jobs_tab_is_silent() {
        assert_eq!(classify(Some(true), true), JobRoute::Silent);
    }

    #[test]
    fn focused_elsewhere_is_a_toast() {
        assert_eq!(classify(Some(true), false), JobRoute::Toast);
    }

    #[test]
    fn unfocused_or_unknown_focus_fires_the_os_ping() {
        assert_eq!(classify(Some(false), false), JobRoute::OsNow);
        assert_eq!(classify(Some(false), true), JobRoute::OsNow);
        // Focus never yet reported (first frames) — same optimism: the OS
        // notification center keeps the notice until it is seen.
        assert_eq!(classify(None, false), JobRoute::OsNow);
    }

    #[test]
    fn durations_format_for_humans() {
        assert_eq!(format_duration(7), "7s");
        assert_eq!(format_duration(65), "1m 05s");
        assert_eq!(format_duration(754), "12m 34s");
        assert_eq!(format_duration(4500), "1h 15m");
    }

    #[test]
    fn levels_follow_the_exit_code() {
        assert_eq!(job_level(Some(0)), NotificationLevel::Info);
        assert_eq!(job_level(Some(1)), NotificationLevel::Error);
        assert_eq!(job_level(Some(130)), NotificationLevel::Error);
        assert_eq!(job_level(None), NotificationLevel::Warning);
    }

    /// Agent completion edges: only a running→terminal crossing fires, and
    /// a user-caused stop never does.
    mod agent_edge {
        use super::*;

        #[test]
        fn running_to_idle_is_info() {
            use AgentPhase::*;
            for prev in [Streaming, ExecutingTools, WaitingApproval] {
                assert_eq!(
                    agent_completion_edge(prev, Idle, false),
                    Some(NotificationLevel::Info)
                );
            }
        }

        #[test]
        fn running_to_failed_is_error() {
            use AgentPhase::*;
            for prev in [Streaming, ExecutingTools, WaitingApproval] {
                assert_eq!(
                    agent_completion_edge(prev, Failed, false),
                    Some(NotificationLevel::Error)
                );
            }
        }

        #[test]
        fn non_terminal_transitions_have_no_edge() {
            use AgentPhase::*;
            assert_eq!(agent_completion_edge(Idle, Streaming, false), None);
            assert_eq!(
                agent_completion_edge(Streaming, ExecutingTools, false),
                None
            );
            assert_eq!(
                agent_completion_edge(Streaming, WaitingApproval, false),
                None
            );
            assert_eq!(
                agent_completion_edge(WaitingApproval, Streaming, false),
                None
            );
        }

        #[test]
        fn terminal_then_terminal_never_refires() {
            use AgentPhase::*;
            // Never-run Idle→Idle must not fire, and a handle stuck in
            // Failed must not re-ping every frame.
            assert_eq!(agent_completion_edge(Idle, Idle, false), None);
            assert_eq!(agent_completion_edge(Failed, Idle, false), None);
            assert_eq!(agent_completion_edge(Failed, Failed, false), None);
            assert_eq!(agent_completion_edge(Idle, Failed, false), None);
        }

        #[test]
        fn waiting_approval_to_idle_fires() {
            // A park is running, not finished — the eventual outcome fires.
            use AgentPhase::*;
            assert_eq!(
                agent_completion_edge(WaitingApproval, Idle, false),
                Some(NotificationLevel::Info)
            );
        }

        #[test]
        fn a_user_stop_suppresses_the_notification() {
            use AgentPhase::*;
            for prev in [Streaming, ExecutingTools, WaitingApproval] {
                assert_eq!(agent_completion_edge(prev, Idle, true), None);
                assert_eq!(agent_completion_edge(prev, Failed, true), None);
            }
        }
    }

    #[test]
    fn agent_messages_name_the_tab_and_the_outcome() {
        let lang = Language::English;
        let ok = agent_message(&lang, "zsh", 754, None);
        assert_eq!(ok, "Agent task in zsh finished (12m 34s)");
        let fail = agent_message(
            &lang,
            "zsh",
            754,
            Some("connection reset by peer\n  at llm::stream"),
        );
        assert_eq!(fail, "Agent task in zsh failed — connection reset by peer");
        // An error with no usable first line falls back to the duration.
        let blank = agent_message(&lang, "zsh", 65, Some(""));
        assert_eq!(blank, "Agent task in zsh failed — 1m 05s");
    }

    #[test]
    fn transfer_levels_follow_the_outcome() {
        use crate::sftp::TransferOutcome;
        assert_eq!(
            transfer_level(TransferOutcome::Done),
            NotificationLevel::Info
        );
        assert_eq!(
            transfer_level(TransferOutcome::Partial),
            NotificationLevel::Warning
        );
        assert_eq!(
            transfer_level(TransferOutcome::Failed),
            NotificationLevel::Error
        );
    }

    /// The agent/SFTP duration gate: only successes need the terminal's
    /// 10s bar — errors and partial-failure warnings pass at any
    /// duration (a transfer failure carries `secs: 0` by design, so a
    /// strict duration rule would mute every failure notice).
    #[test]
    fn duration_gate_requires_length_for_successes_only() {
        assert!(passes_duration_gate(10, &NotificationLevel::Info));
        assert!(passes_duration_gate(3600, &NotificationLevel::Info));
        assert!(passes_duration_gate(0, &NotificationLevel::Warning));
        assert!(passes_duration_gate(0, &NotificationLevel::Error));
        assert!(!passes_duration_gate(9, &NotificationLevel::Info));
    }

    /// Transfer message wording: direction + name for single files, file
    /// counts for directories, first-line error for failures.
    mod transfer_words {
        use super::*;
        use crate::sftp::{TransferProgress, TransferSummary};

        fn notice(
            name: &str,
            is_upload: bool,
            secs: u64,
            dir_files: Option<usize>,
            outcome: TransferOutcome,
            error: Option<&str>,
        ) -> TransferNotice {
            TransferNotice {
                name: name.to_string(),
                is_upload,
                secs,
                dir_files,
                outcome,
                error: error.map(str::to_string),
            }
        }

        #[test]
        fn single_file_messages_name_the_file() {
            let lang = Language::English;
            let up = notice("dump.tar", true, 62, None, TransferOutcome::Done, None);
            assert_eq!(transfer_message(&lang, &up), "Uploaded dump.tar (1m 02s)");
            let down = notice("dump.tar", false, 7, None, TransferOutcome::Done, None);
            assert_eq!(transfer_message(&lang, &down), "Downloaded dump.tar (7s)");
        }

        #[test]
        fn directory_messages_speak_in_counts() {
            let lang = Language::English;
            let up = notice(
                "ignored.txt",
                true,
                125,
                Some(12),
                TransferOutcome::Done,
                None,
            );
            assert_eq!(transfer_message(&lang, &up), "Uploaded 12 files (2m 05s)");
            let down = notice(
                "ignored.txt",
                false,
                125,
                Some(12),
                TransferOutcome::Done,
                None,
            );
            assert_eq!(
                transfer_message(&lang, &down),
                "Downloaded 12 files (2m 05s)"
            );
        }

        #[test]
        fn failure_messages_lead_with_the_first_error_line() {
            let lang = Language::English;
            let up = notice(
                "dump.tar",
                true,
                0,
                None,
                TransferOutcome::Failed,
                Some("retries exhausted\nlast error: timeout"),
            );
            assert_eq!(
                transfer_message(&lang, &up),
                "Upload of dump.tar failed — retries exhausted"
            );
            let down = notice(
                "dump.tar",
                false,
                0,
                None,
                TransferOutcome::Failed,
                Some(""),
            );
            assert_eq!(
                transfer_message(&lang, &down),
                "Download of dump.tar failed — error"
            );
        }

        /// End-to-end through the capture constructor: a partial directory
        /// completion produces the count wording (progress filename ignored).
        #[test]
        fn capture_to_message_uses_counts_for_directories() {
            let lang = Language::English;
            let p = TransferProgress::preparing("last-walked.txt", false);
            let mut s = TransferSummary {
                files_total: 4,
                ..TransferSummary::default()
            };
            s.push_failed("/locked", "denied");
            let n = TransferNotice::from_complete(Some(&p), Some(&s)).unwrap();
            let msg = transfer_message(&lang, &n);
            assert!(msg.starts_with("Downloaded 4 files"), "got: {msg}");
        }
    }

    fn item(tag: &str) -> PendingSend {
        PendingSend {
            message: tag.into(),
            urgent: false,
            activation: None,
        }
    }

    /// Burst coalescer: the rate limiter keeps its promises — few items
    /// go out individually after the window, many go out immediately as
    /// the payload of one summary, and nothing waits for the user.
    mod burst {
        use super::*;

        #[test]
        fn a_lone_completion_waits_out_the_window() {
            let mut b = OsBurst::default();
            let t0 = Instant::now();
            b.push(t0, item("a"));
            assert!(b.due(t0).is_empty());
            assert!(b.due(t0 + BURST_WINDOW / 2).is_empty());
            let out = b.due(t0 + BURST_WINDOW);
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].message, "a");
            assert!(b.due(t0 + BURST_WINDOW + Duration::from_secs(1)).is_empty());
        }

        #[test]
        fn only_elapsed_items_drain_and_the_rest_stay() {
            let mut b = OsBurst::default();
            let t0 = Instant::now();
            b.push(t0, item("early"));
            b.push(t0 + BURST_WINDOW - Duration::from_millis(500), item("late"));
            // The early item's window is done, the late one isn't.
            let out = b.due(t0 + BURST_WINDOW + Duration::from_millis(1));
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].message, "early");
            let out = b.due(t0 + 2 * BURST_WINDOW);
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].message, "late");
        }

        #[test]
        fn a_full_burst_flushes_immediately_without_waiting() {
            let mut b = OsBurst::default();
            let t0 = Instant::now();
            for tag in ["a", "b", "c", "d"] {
                b.push(t0, item(tag));
            }
            let out = b.due(t0 + Duration::from_millis(1));
            assert_eq!(out.len(), BURST_SUMMARY_MIN);
            assert!(b.due(t0).is_empty());
        }

        #[test]
        fn wake_hint_tracks_the_earliest_deadline_then_goes_quiet() {
            let mut b = OsBurst::default();
            let t0 = Instant::now();
            assert_eq!(b.wake_hint(t0), None, "empty burst, nothing to wake for");
            b.push(t0 + Duration::from_secs(10), item("a"));
            // The hint points at push-time + window, shrinking as now moves.
            assert_eq!(
                b.wake_hint(t0),
                Some(BURST_WINDOW + Duration::from_secs(10))
            );
            assert_eq!(
                b.wake_hint(t0 + BURST_WINDOW + Duration::from_secs(10)),
                Some(Duration::ZERO)
            );
            // An earlier deadline wins the min.
            b.push(t0, item("b"));
            assert_eq!(b.wake_hint(t0), Some(BURST_WINDOW));
            // Partial flush of the elapsed item leaves a re-armed hint.
            let out = b.due(t0 + BURST_WINDOW + Duration::from_millis(1));
            assert_eq!(out.len(), 1);
            // The survivor ("a", pushed 10 s later) is due 10 s − 1 ms out.
            assert_eq!(
                b.wake_hint(t0 + BURST_WINDOW + Duration::from_millis(1)),
                Some(Duration::from_secs(10) - Duration::from_millis(1))
            );
            // Full drain silences the hint.
            let t_done = t0 + Duration::from_secs(10) + BURST_WINDOW;
            assert!(!b.due(t_done).is_empty());
            assert_eq!(b.wake_hint(t_done), None);
        }

        #[test]
        fn clear_drops_pending_items() {
            let mut b = OsBurst::default();
            let t0 = Instant::now();
            b.push(t0, item("a"));
            b.clear();
            assert!(b.due(t0 + BURST_WINDOW).is_empty());
        }
    }
}
