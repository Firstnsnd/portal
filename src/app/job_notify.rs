//! Job-completion routing: any long-running activity → the right surface.
//!
//! Sources — today terminal OSC 133 jobs; SFTP transfers, ZMODEM transfers,
//! and agent tasks are meant to share the same sink — pre-format their
//! localized message and hand one notice to
//! [`PortalApp::route_job_completion`]. Split in two along the only seam
//! that pays for itself:
//!
//! - **Engine** ([`classify`] + [`job_level`] + [`OsBurst`]): the pure
//!   routing decision and the outbound burst coalescer. Knows nothing
//!   about [`PortalApp`], egui, or what kind of activity finished —
//!   identity enters as an opaque key, content as a ready-made message,
//!   and the verdict comes back. Unit-tested headlessly here.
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

use crate::notify::{Activation, NotifyRequest};
use crate::ssh::{AppNotification, NotificationLevel};
use crate::terminal::jobs::FinishedJob;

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
}

impl OsBurst {
    /// Hand over one OS-bound completion.
    pub(crate) fn push(&mut self, now: Instant, item: PendingSend) {
        self.pending.push((now, item));
    }

    /// The feature was switched off: everything pending is stale by the
    /// time it comes back.
    pub(crate) fn clear(&mut self) {
        self.pending.clear();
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
            return std::mem::take(&mut self.pending)
                .into_iter()
                .map(|(_, i)| i)
                .collect();
        }
        let (ready, keep): (Vec<_>, Vec<_>) = self
            .pending
            .drain(..)
            .partition(|(t, _)| now.duration_since(*t) >= BURST_WINDOW);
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
        fn clear_drops_pending_items() {
            let mut b = OsBurst::default();
            let t0 = Instant::now();
            b.push(t0, item("a"));
            b.clear();
            assert!(b.due(t0 + BURST_WINDOW).is_empty());
        }
    }
}
