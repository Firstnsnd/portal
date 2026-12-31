//! Job-completion routing: any long-running activity → the right surface.
//!
//! Sources — terminal OSC 133 jobs, agent run completions, agent
//! waiting-for-approval parks, SFTP transfer completions, and ZMODEM
//! transfers — pre-format their localized message and hand one notice to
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

use crate::ui::i18n::Language;
use portal::agent::types::{AgentPhase, PendingApproval, RunStatus};
use portal::notify::{Activation, NotifyRequest};
use portal::sftp::{TransferNotice, TransferOutcome};
use portal::ssh::{AppNotification, NotificationLevel};
use portal::terminal::jobs::{FinishedJob, MIN_JOB_DURATION};
use portal::terminal::zmodem::{Direction, ZmodemState, ZmodemTransfer};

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
/// [`AgentPhase`] comparison matters — the scan needs the prev → cur edge,
/// and comparing full statuses would clone `Failed`'s error string every
/// frame.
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

/// Approval summaries are hard-capped at this many characters — a one-line
/// notification carrying a 200-char command is unreadable, and the OS
/// truncates it anyway, badly.
const APPROVAL_SUMMARY_MAX_CHARS: usize = 64;

/// First line of `s`, trimmed, hard-capped at `max` characters (`…` marks
/// the cut). Char-boundary safe for multi-byte text — `chars().take` never
/// splits one.
fn first_line_bounded(s: &str, max: usize) -> String {
    let line = s.lines().next().unwrap_or("").trim();
    if line.chars().count() <= max {
        return line.to_string();
    }
    format!("{}…", line.chars().take(max).collect::<String>())
}

/// Short one-line summary of what the user is being asked to approve: the
/// command itself, the file path, or the action description.
fn approval_summary(pending: &PendingApproval) -> String {
    match pending {
        PendingApproval::Command { command, .. } => {
            first_line_bounded(command, APPROVAL_SUMMARY_MAX_CHARS)
        }
        PendingApproval::File { path, .. } => first_line_bounded(path, APPROVAL_SUMMARY_MAX_CHARS),
        PendingApproval::Action { description, .. } => {
            first_line_bounded(description, APPROVAL_SUMMARY_MAX_CHARS)
        }
    }
}

/// Approval-arrival edge: a park the last scan did not see. A call-id
/// comparison, NOT a phase edge — within one turn the status stays
/// `WaitingApproval` across consecutive approvals (the runner clears
/// `pending`, the model runs on, and re-parks with a fresh call id, with no
/// guaranteed frame in between), so the completion edge can never see the
/// second ask; comparing call ids covers both the first park and re-parks.
/// A cleared park (`None`) never fires, and a user stop does not suppress
/// the ping — stopping the run and being asked for approval are unrelated
/// events.
fn agent_approval_edge(prev: Option<&str>, cur: Option<&str>) -> bool {
    cur.is_some() && prev != cur
}

/// Localized one-line text for an approval ask.
fn agent_approval_message(lang: &Language, tab_title: &str, summary: &str) -> String {
    lang.tf2("job.notify.agent_approval", tab_title, summary)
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

/// One finished ZMODEM transfer, ready for the shared sink. Files/secs are
/// snapshotted at the edge so the wording needs no live session.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ZmodemNotice {
    is_upload: bool,
    files: Vec<String>,
    secs: u64,
    level: NotificationLevel,
    error: Option<String>,
}

/// ZMODEM completion edge: the slot as the last scan saw it vs. now. Fires
/// exactly once per terminal occurrence — the chip lingers until the user
/// dismisses it, so an unchanged terminal state must not re-fire — and a
/// new occurrence (a fresh `Handshaking`) re-arms it. `Cancelled` and the
/// active states never fire: a user-cancelled transfer is not news, and
/// the dismiss race (chip cleared, then the transfer thread writes its
/// final `Cancelled` into the now-unobserved slot) must not resurrect a
/// notice.
pub(crate) fn zmodem_completion_edge(
    prev: Option<&ZmodemTransfer>,
    cur: Option<&ZmodemTransfer>,
) -> Option<ZmodemNotice> {
    use ZmodemState as S;
    let cur = cur?;
    // Only the genuinely terminal, newsworthy states fire.
    let (level, files, error) = match &cur.state {
        S::Done { files, .. } => (NotificationLevel::Info, files.clone(), None),
        S::Failed(err) => (NotificationLevel::Error, Vec::new(), Some(err.clone())),
        _ => return None,
    };
    // Same terminal state as the last scan → the chip is just sitting
    // there; one notice per occurrence.
    if prev.map(|p| &p.state) == Some(&cur.state) {
        return None;
    }
    Some(ZmodemNotice {
        is_upload: cur.direction == Direction::Upload,
        files,
        secs: cur.elapsed_secs(),
        level,
        error,
    })
}

/// Localized one-line completion text for a ZMODEM transfer. Successes name
/// the file (uploads are single-file; a multi-file download leads with the
/// first name and reuses the existing "…and N more" key); failures carry no
/// file name — `ZmodemState::Failed(String)` only knows the error — so
/// those keys stay single-placeholder.
pub(crate) fn zmodem_message(lang: &Language, notice: &ZmodemNotice) -> String {
    if let Some(err) = &notice.error {
        let detail = err
            .lines()
            .next()
            .filter(|l| !l.is_empty())
            .unwrap_or("error");
        return lang.tf(
            if notice.is_upload {
                "job.notify.zmodem_upload_failed"
            } else {
                "job.notify.zmodem_download_failed"
            },
            detail,
        );
    }
    let time = format_duration(notice.secs);
    let key = if notice.is_upload {
        "job.notify.zmodem_upload"
    } else {
        "job.notify.zmodem_download"
    };
    match notice.files.as_slice() {
        [] => lang.tf2(key, "", &time),
        [only] => lang.tf2(key, only, &time),
        [first, rest @ ..] => lang.tf2(
            key,
            &format!(
                "{first} {}",
                lang.tf("and_more_files", &rest.len().to_string())
            ),
            &time,
        ),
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
            portal::notify::send(NotifyRequest {
                title: "Portal".into(),
                body: message,
                urgent,
                activation,
            });
        } else {
            for item in items {
                portal::notify::send(NotifyRequest {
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
    fn schedule_burst_wake(&self) {
        if let Some(delay) = self.os_burst.wake_hint(Instant::now()) {
            self.ui.request_repaint_after(delay + WAKE_MARGIN);
        }
    }

    /// Agent source: scan every tab of every window for run completions.
    /// Runs happen per tab (`tab.ai_chat`); the runner thread announces
    /// terminal transitions with a repaint, so a frame — and therefore this
    /// scan — always exists between the run starting and finishing. Called
    /// once per frame from `update`, after the render pass.
    pub fn poll_agent_notifications(&mut self) {
        struct Completion {
            viewport_key: u64,
            tab_id: u64,
            tab_title: String,
            secs: u64,
            error: Option<String>,
            level: NotificationLevel,
            focused: Option<bool>,
        }
        /// One waiting approval, collected under the locks.
        struct Approval {
            viewport_key: u64,
            tab_id: u64,
            tab_title: String,
            summary: String,
            drawer_open: bool,
            focused: Option<bool>,
        }

        // 1. Collect through the Arc locks. `last_seen_phase` and
        // `last_seen_pending_call_id` are updated unconditionally every
        // frame (not gated on the settings) so the edge detectors stay
        // armed across a toggle-off window — otherwise re-enabling would
        // fire on a long-stale transition. The runner holds the agent lock
        // only briefly (its decision wait polls with a timeout), so a
        // WaitingApproval park never stalls this loop.
        let root_hidden = self.windows.first().is_some_and(|w| w.close_requested);
        let mut completions: Vec<Completion> = Vec::new();
        let mut approvals: Vec<Approval> = Vec::new();
        for (wi, window) in self.windows.iter().enumerate() {
            let focused = if wi == 0 && root_hidden {
                None
            } else {
                window.focused
            };
            let viewport_key = window.viewport_id.0.value();
            for tab in &window.tabs {
                let observed = {
                    let Ok(mut chat) = tab.ai_chat.lock() else {
                        continue;
                    };
                    // Read the run state first and drop its guard: the
                    // `agent` lock borrows `chat` immutably, so the
                    // `last_seen_*` writes below can only happen after it
                    // is released. If the runner transitions in between,
                    // every interleaving is benign — the edge fires a frame
                    // late at worst, never falsely.
                    let (cur, stopped, secs, error, pending) = {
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
                            agent
                                .pending
                                .as_ref()
                                .map(|p| (p.call_id().to_string(), approval_summary(p))),
                        )
                    };
                    let drawer_open = chat.open;
                    // One frame, one observation: swap in what this scan
                    // sees and compare against the last scan. The approval
                    // edge compares call ids, not phases — consecutive
                    // approvals inside one turn both sit in
                    // `WaitingApproval` (see `agent_approval_edge`).
                    let prev_phase = std::mem::replace(&mut chat.last_seen_phase, cur);
                    let prev_call = std::mem::replace(
                        &mut chat.last_seen_pending_call_id,
                        pending.as_ref().map(|(id, _)| id.clone()),
                    );
                    let completion = agent_completion_edge(prev_phase, cur, stopped)
                        .map(|level| (level, secs, error));
                    let approval = agent_approval_edge(
                        prev_call.as_deref(),
                        pending.as_ref().map(|(id, _)| id.as_str()),
                    )
                    .then(|| Approval {
                        viewport_key,
                        tab_id: tab.id,
                        tab_title: tab.title.clone(),
                        summary: pending.as_ref().map(|(_, s)| s.clone()).unwrap_or_default(),
                        drawer_open,
                        focused,
                    });
                    (completion, approval)
                };
                if let Some((level, secs, error)) = observed.0 {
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
                if let Some(a) = observed.1 {
                    approvals.push(a);
                }
            }
        }
        if completions.is_empty() && approvals.is_empty() {
            return;
        }

        // 2. Format and route with copied data — no lock spans the sink,
        // which mutates `self.windows`. The settings gate delivery, not the
        // scan (see above): master switch + the agent source.
        let enabled = self.settings.job_notifications && self.settings.job_notifications_agent;
        if !enabled {
            return;
        }
        for c in completions {
            let message = agent_message(&self.language, &c.tab_title, c.secs, c.error.as_deref());
            self.route_job_completion(c.viewport_key, Some(c.tab_id), c.focused, message, c.level);
        }
        for a in approvals {
            let message = agent_approval_message(&self.language, &a.tab_title, &a.summary);
            // An approval is a Warning-class ask, not a completion: no
            // duration gate, and not urgent on the OS side (only errors
            // are). A closed drawer means the approval modal is not
            // rendered at all, so "the user is watching this tab" cannot
            // hold — route window-scoped (focused → toast, unfocused → OS
            // ping). With the drawer open the tab genuinely shows the ask
            // → silent.
            let tab_id = a.drawer_open.then_some(a.tab_id);
            self.route_job_completion(
                a.viewport_key,
                tab_id,
                a.focused,
                message,
                NotificationLevel::Warning,
            );
        }
        // The OsNow pushes above land in the burst; a frame must exist at
        // its deadline even if this scan is the last thing that ever runs.
        self.schedule_burst_wake();
    }

    /// SFTP-transfer source: one finished transfer, captured by the
    /// browser's `poll` and handed over by the app's per-frame browser loop
    /// (which supplies the owning window's identity — transfers are
    /// window-scoped, so the matrix treats them as never-tab-active).
    pub fn route_transfer_completion(
        &mut self,
        viewport_key: u64,
        window_focused: Option<bool>,
        notice: TransferNotice,
    ) {
        if !self.settings.job_notifications || !self.settings.job_notifications_transfers {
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
        self.schedule_burst_wake();
    }

    /// Click-through drain: OS notification taps arrive on platform
    /// callback threads and land in the channel — focus the target window
    /// and switch to the job's tab here, on the UI thread, one `Focus`
    /// viewport command per tap. Called per frame from the app update.
    pub fn handle_notification_activations(&mut self) {
        while let Ok(a) = self.activation_rx.try_recv() {
            let target = self
                .windows
                .iter()
                .position(|w| w.viewport_id.0.value() == a.viewport_key);
            if let Some(wi) = target {
                if let Some(tab_id) = a.tab_id {
                    if let Some(ti) = self.windows[wi].tabs.iter().position(|t| t.id == tab_id) {
                        self.windows[wi].active_tab = ti;
                    }
                }
                self.ui
                    .focus_window(portal::ui_port::WindowToken(a.viewport_key));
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
            portal::notify::request_permission();
        } else {
            self.os_burst.clear();
        }
    }

    /// Terminal + ZMODEM sources: drain finished OSC 133 jobs and finished
    /// ZMODEM transfers from every session of `window_idx` and route each
    /// through the shared sink. Called per frame from
    /// `render_window_content` (and for the hidden root from the app
    /// update); also drives the burst flush.
    pub fn poll_job_notifications(&mut self, window_idx: usize) {
        // 0. ZMODEM edge scan — unconditional, before any setting gate.
        // Like `last_seen_phase`, the per-session mirror advances every
        // frame so delivery toggles never replay a transfer that finished
        // while they were off.
        let zmodem = self.collect_zmodem_notices(window_idx);
        if !self.settings.job_notifications {
            // Master off: the OSC 133 drain stops too (its queue is capped
            // and holds only recent completions — the pre-toggle behavior).
            return;
        }
        self.flush_os_burst();
        // Anything still waiting out the burst window needs a frame at its
        // deadline — the last completion before the UI goes idle otherwise
        // never flushes.
        self.schedule_burst_wake();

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
        if finished.is_empty() && zmodem.is_empty() {
            return;
        }

        // 2. Format with copied data, then route — no borrow spans both.
        let viewport_key = self.windows[window_idx].viewport_id.0.value();
        // Both call paths run with this window's viewport in flight (the
        // render pass for children, the root update for the hidden root),
        // so the port's focus probe answers for exactly this window. The
        // routing matrix only distinguishes `Some(true)` (see `classify`).
        let focused =
            Some(self.ui.focused_window() == Some(portal::ui_port::WindowToken(viewport_key)));
        let tab_meta: Vec<(u64, String)> = self.windows[window_idx]
            .tabs
            .iter()
            .map(|t| (t.id, t.title.clone()))
            .collect();

        // 2a. ZMODEM first (the rarer source): the transfers switch gates
        // delivery — the scan in step 0 ran regardless — and successes also
        // pass the duration bar, while failures announce at any length.
        // `Some(tab_id)`: a transfer belongs to its session's tab, so the
        // click-through lands there.
        if self.settings.job_notifications_transfers {
            for (ti, notice) in zmodem {
                let Some((tab_id, _)) = tab_meta.get(ti) else {
                    continue;
                };
                if !passes_duration_gate(notice.secs, &notice.level) {
                    continue;
                }
                let message = zmodem_message(&self.language, &notice);
                self.route_job_completion(
                    viewport_key,
                    Some(*tab_id),
                    focused,
                    message,
                    notice.level,
                );
            }
        }

        // 2b. Terminal OSC 133 route. The per-source gate sits AFTER the
        // drain above: with the source off, completions are still drained
        // (and dropped), so re-enabling can never replay the tracker's
        // capped queue.
        if self.settings.job_notifications_terminal {
            for (ti, job) in finished {
                let Some((tab_id, tab_title)) = tab_meta.get(ti) else {
                    continue;
                };
                let message = self.job_message(tab_title, job.exit_code, job.duration().as_secs());
                let level = job_level(job.exit_code);
                self.route_job_completion(viewport_key, Some(*tab_id), focused, message, level);
            }
        }
    }

    /// ZMODEM source: advance every session's completion edge for
    /// `window_idx` and return what fired as owned notices (with the index
    /// into the window's tabs). Unconditional by contract — runs before any
    /// setting gate so the per-session `last_zmodem_transfer` mirror tracks
    /// the slot even while delivery is off.
    fn collect_zmodem_notices(&mut self, window_idx: usize) -> Vec<(usize, ZmodemNotice)> {
        let mut notices = Vec::new();
        let Some(window) = self.windows.get_mut(window_idx) else {
            return notices;
        };
        for (ti, tab) in window.tabs.iter_mut().enumerate() {
            for session in &mut tab.sessions {
                let cur = session.kind.zmodem_transfer();
                let prev = std::mem::replace(&mut session.last_zmodem_transfer, cur.clone());
                if let Some(notice) = zmodem_completion_edge(prev.as_ref(), cur.as_ref()) {
                    notices.push((ti, notice));
                }
            }
        }
        notices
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

    /// Approval-arrival edges: a park the last scan did not see fires; the
    /// same call id never re-fires; a cleared park is silence.
    mod agent_approval_edge {
        use super::*;

        #[test]
        fn a_first_park_fires() {
            assert!(agent_approval_edge(None, Some("call-1")));
        }

        #[test]
        fn a_new_call_id_refires_within_a_turn() {
            // Consecutive approvals inside one turn: the phase never left
            // WaitingApproval, so only the fresh call id can announce the
            // second ask.
            assert!(agent_approval_edge(Some("call-1"), Some("call-2")));
        }

        #[test]
        fn the_same_call_id_never_refires() {
            // The park sits across many frames while the user decides.
            assert!(!agent_approval_edge(Some("call-1"), Some("call-1")));
        }

        #[test]
        fn a_cleared_or_absent_park_is_silent() {
            assert!(!agent_approval_edge(Some("call-1"), None));
            assert!(!agent_approval_edge(None, None));
        }
    }

    #[test]
    fn approval_summaries_are_short_and_one_line() {
        use portal::agent::types::Scope;
        let cmd = PendingApproval::Command {
            call_id: "c1".into(),
            name: "run_command".into(),
            target_label: "tab 1 · session 2 (local)".into(),
            command: "df -h && du -sh /var/* | sort -h\ndropped line".into(),
        };
        let file = PendingApproval::File {
            call_id: "c2".into(),
            name: "edit_file".into(),
            scope: Scope::Local,
            path: "/etc/nginx/nginx.conf".into(),
            before: String::new(),
            after: String::new(),
            diff: portal::agent::diff::diff_lines("a\n", "b\n"),
        };
        let action = PendingApproval::Action {
            call_id: "c3".into(),
            name: "close_tab".into(),
            description: "Close tab 7 and its sessions.\nPlus a second line".into(),
        };
        // Command → the command itself; file → the path; action → the
        // description — each first line only.
        assert_eq!(approval_summary(&cmd), "df -h && du -sh /var/* | sort -h");
        assert_eq!(approval_summary(&file), "/etc/nginx/nginx.conf");
        assert_eq!(approval_summary(&action), "Close tab 7 and its sessions.");
    }

    #[test]
    fn long_summaries_are_cut_on_a_char_boundary() {
        let long = "x".repeat(APPROVAL_SUMMARY_MAX_CHARS + 10);
        let cut = first_line_bounded(&long, APPROVAL_SUMMARY_MAX_CHARS);
        assert_eq!(cut.chars().count(), APPROVAL_SUMMARY_MAX_CHARS + 1);
        assert!(cut.ends_with('…'));

        // Multi-byte text: same cap, never a panic, never a split char.
        let cjk = "你好世界".repeat(50);
        let cut = first_line_bounded(&cjk, APPROVAL_SUMMARY_MAX_CHARS);
        assert_eq!(cut.chars().count(), APPROVAL_SUMMARY_MAX_CHARS + 1);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn approval_messages_name_the_tab_and_the_ask() {
        let lang = Language::English;
        let msg = agent_approval_message(&lang, "zsh", "rm -rf /tmp/old");
        assert_eq!(msg, "Agent task in zsh needs approval — rm -rf /tmp/old");
    }

    #[test]
    fn transfer_levels_follow_the_outcome() {
        use portal::sftp::TransferOutcome;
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
        use portal::sftp::{TransferProgress, TransferSummary};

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

    /// ZMODEM completion edges: one notice per terminal occurrence, a new
    /// occurrence re-arms, failures pass, cancels and active states stay
    /// silent.
    mod zmodem_edge {
        use super::*;
        use std::time::Duration;

        fn transfer(direction: Direction, state: ZmodemState, age: Duration) -> ZmodemTransfer {
            ZmodemTransfer {
                direction,
                state,
                started_at: Instant::now() - age,
            }
        }

        #[test]
        fn done_fires_once_then_goes_quiet() {
            let done = transfer(
                Direction::Download,
                ZmodemState::Done {
                    files: vec!["a.tar".into()],
                    bytes: 12,
                },
                Duration::from_secs(30),
            );
            let first = zmodem_completion_edge(None, Some(&done)).unwrap();
            assert_eq!(first.level, NotificationLevel::Info);
            assert_eq!(first.files, vec!["a.tar".to_string()]);
            // secs come from the occurrence's start, not from the scan.
            assert_eq!(first.secs, 30);
            // The chip lingers until dismissed — the same terminal state
            // must not re-fire on later scans.
            assert!(zmodem_completion_edge(Some(&done), Some(&done)).is_none());
        }

        #[test]
        fn a_new_occurrence_rearms() {
            let done = transfer(
                Direction::Upload,
                ZmodemState::Done {
                    files: vec![],
                    bytes: 0,
                },
                Duration::from_secs(5),
            );
            let handshaking = transfer(Direction::Upload, ZmodemState::Handshaking, Duration::ZERO);
            // Active state: silent, but the mirror moved, so the next
            // terminal state is a fresh occurrence.
            assert!(zmodem_completion_edge(Some(&done), Some(&handshaking)).is_none());
            let done2 = transfer(
                Direction::Upload,
                ZmodemState::Done {
                    files: vec!["b.zip".into()],
                    bytes: 3,
                },
                Duration::from_secs(11),
            );
            let n = zmodem_completion_edge(Some(&handshaking), Some(&done2)).unwrap();
            assert_eq!(n.files, vec!["b.zip".to_string()]);
            assert_eq!(n.secs, 11);
        }

        #[test]
        fn failure_fires_as_an_error_carrying_the_message() {
            let failed = transfer(
                Direction::Upload,
                ZmodemState::Failed("engine died".into()),
                Duration::from_secs(2),
            );
            let n = zmodem_completion_edge(None, Some(&failed)).unwrap();
            assert_eq!(n.level, NotificationLevel::Error);
            assert_eq!(n.error.as_deref(), Some("engine died"));
            // The duration gate applies downstream — a 2 s failure still
            // passes it because errors are exempt.
            assert_eq!(n.secs, 2);
        }

        #[test]
        fn cancelled_and_active_states_stay_silent() {
            let cancelled = transfer(Direction::Upload, ZmodemState::Cancelled, Duration::ZERO);
            // A user cancel is not news — and the dismiss race (chip
            // cleared, then the thread writes its final Cancelled) lands
            // in the same arm: silent either way.
            assert!(zmodem_completion_edge(None, Some(&cancelled)).is_none());
            assert!(zmodem_completion_edge(Some(&cancelled), Some(&cancelled)).is_none());
            let handshaking = transfer(Direction::Upload, ZmodemState::Handshaking, Duration::ZERO);
            assert!(zmodem_completion_edge(None, Some(&handshaking)).is_none());
            let transferring = transfer(
                Direction::Upload,
                ZmodemState::Transferring { file: "x".into() },
                Duration::ZERO,
            );
            assert!(zmodem_completion_edge(Some(&handshaking), Some(&transferring)).is_none());
        }

        #[test]
        fn an_empty_slot_is_silent() {
            assert!(zmodem_completion_edge(None, None).is_none());
        }
    }

    /// ZMODEM wording: direction + name, first-file-and-count for
    /// multi-file downloads, first-line error for failures.
    mod zmodem_words {
        use super::*;

        fn notice(
            is_upload: bool,
            files: Vec<&str>,
            secs: u64,
            error: Option<&str>,
        ) -> ZmodemNotice {
            ZmodemNotice {
                is_upload,
                files: files.into_iter().map(str::to_string).collect(),
                secs,
                level: if error.is_some() {
                    NotificationLevel::Error
                } else {
                    NotificationLevel::Info
                },
                error: error.map(str::to_string),
            }
        }

        #[test]
        fn uploads_name_the_file() {
            let lang = Language::English;
            let n = notice(true, vec!["dump.tar"], 62, None);
            assert_eq!(zmodem_message(&lang, &n), "Uploaded dump.tar (1m 02s)");
        }

        #[test]
        fn single_downloads_name_the_file() {
            let lang = Language::English;
            let n = notice(false, vec!["dump.tar"], 7, None);
            assert_eq!(zmodem_message(&lang, &n), "Downloaded dump.tar (7s)");
        }

        #[test]
        fn multi_file_downloads_lead_and_count_the_rest() {
            let lang = Language::English;
            let n = notice(false, vec!["a.tar", "b.zip", "c.gz"], 30, None);
            assert_eq!(
                zmodem_message(&lang, &n),
                "Downloaded a.tar …and 2 more (30s)"
            );
        }

        #[test]
        fn failures_lead_with_the_first_error_line() {
            let lang = Language::English;
            let up = notice(true, vec![], 0, Some("link dropped\nat zmodem::pump"));
            assert_eq!(
                zmodem_message(&lang, &up),
                "ZMODEM upload failed — link dropped"
            );
            // An error with no usable first line falls back to "error".
            let down = notice(false, vec![], 0, Some(""));
            assert_eq!(
                zmodem_message(&lang, &down),
                "ZMODEM download failed — error"
            );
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
