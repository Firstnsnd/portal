//! User-attention sensing, behind one facade with a per-OS answer.
//!
//! "Is the user paying attention" decomposes into two independent facts,
//! probed at different layers:
//!
//! - **Window focus** — is Portal's window the focused one? egui already
//!   receives this from winit on every frame (`ViewportInfo::focused`);
//!   reading it costs nothing and works identically on all platforms.
//! - **System-wide user activity** — has the person touched the machine
//!   recently, even while another app is frontmost? That needs a per-OS
//!   probe: CoreGraphics HID event source (macOS), `GetLastInputInfo`
//!   (Windows), XScreenSaver on X11 / `ext-idle-notify-v1` on Wayland
//!   (Linux — the transport is picked by session type).
//!
//! Nothing here blocks meaningfully: the probe is polled at ~1 Hz from the
//! app loop. Unsupported combinations answer `None` ("unknown") instead of
//! pretending the user is or isn't there.

use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

/// How often the system-idle probe is polled. Window focus is free and is
/// refreshed every frame; the OS probe is throttled to this interval.
const IDLE_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// One attention reading, updated as the app loop runs.
#[derive(Debug, Clone, Copy, Default)]
pub struct AttentionSnapshot {
    /// Is our window the focused one? `None` until the first focus event
    /// reaches egui (i.e. only momentarily at startup).
    pub window_focused: Option<bool>,
    /// Time since the last input event on this machine (any app — mouse,
    /// keyboard, touch). `None` when the platform probe is unavailable,
    /// e.g. a bare Wayland session whose compositor lacks the
    /// `ext-idle-notify-v1` protocol.
    pub system_idle: Option<Duration>,
}

impl AttentionSnapshot {
    /// The combined verdict most consumers want: is someone actually
    /// looking at Portal right now — window focused, and the user has
    /// produced input on this machine within `recent`. An unknown idle
    /// reading does not fail the check; window focus alone is treated as
    /// the strong signal.
    // No consumer yet — notification suppression / reconnect surfacing are
    // the intended callers; kept compiled and tested meanwhile.
    #[allow(dead_code)]
    pub fn attended(&self, recent: Duration) -> bool {
        self.window_focused == Some(true) && self.system_idle.map_or(true, |idle| idle <= recent)
    }
}

/// System-wide idle probe. Implemented per OS; cheap enough to poll at
/// [`IDLE_POLL_INTERVAL`]. Must be `Send` so it can live inside app state
/// shared across the UI thread boundaries Portal already uses.
pub trait IdleProbe: Send {
    /// Seconds since the last input event on this machine, or `None` when
    /// the platform has no usable answer.
    fn system_idle(&mut self) -> Option<Duration>;
}

/// Every-probe fallback for platforms with no usable answer (only
/// constructed under cfg(linux); kept compiled everywhere for docs/tests).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) struct UnsupportedProbe;

impl IdleProbe for UnsupportedProbe {
    fn system_idle(&mut self) -> Option<Duration> {
        None
    }
}

/// Build the platform's idle probe. Called once; the object is then polled
/// from the app loop on a single thread.
pub fn platform_idle_probe() -> Box<dyn IdleProbe> {
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacIdleProbe)
    }
    #[cfg(windows)]
    {
        Box::new(windows::WindowsIdleProbe)
    }
    #[cfg(target_os = "linux")]
    {
        linux::probe()
    }
}

/// Per-app attention monitor: window focus straight from egui every frame,
/// system idle throttled to [`IDLE_POLL_INTERVAL`].
pub struct AttentionMonitor {
    snapshot: AttentionSnapshot,
    probe: Box<dyn IdleProbe>,
    last_idle_poll: Option<Instant>,
}

impl AttentionMonitor {
    /// A monitor using the platform's real probe.
    pub fn new() -> Self {
        Self::with_probe(platform_idle_probe())
    }

    /// Monitor with an injected probe — tests drive this with fakes.
    pub fn with_probe(probe: Box<dyn IdleProbe>) -> Self {
        Self {
            snapshot: AttentionSnapshot::default(),
            probe,
            last_idle_poll: None,
        }
    }

    /// Refresh once per frame. `window_focused` comes straight from
    /// `ctx.input(|i| i.viewport().focused)`; the OS idle probe only runs
    /// when its interval has elapsed, so a missed frame costs nothing.
    pub fn update(&mut self, window_focused: Option<bool>) {
        self.snapshot.window_focused = window_focused;
        let now = Instant::now();
        let due = self
            .last_idle_poll
            .map_or(true, |last| now.duration_since(last) >= IDLE_POLL_INTERVAL);
        if due {
            self.snapshot.system_idle = self.probe.system_idle();
            self.last_idle_poll = Some(now);
        }
    }

    /// The current reading.
    pub fn snapshot(&self) -> AttentionSnapshot {
        self.snapshot
    }
}

/// `GetLastInputInfo` (Windows) hands out u32 millisecond tick stamps that
/// wrap; the idle delta must wrap with them. Split out as a pure function
/// so the wraparound behavior is testable on any host (only consumed under
/// cfg(windows); kept compiled everywhere for the tests).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn wrapped_tick_delta_ms(now_ticks: u32, last_input_ticks: u32) -> u64 {
    u64::from(now_ticks.wrapping_sub(last_input_ticks))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_delta_is_plain_subtraction_without_wrap() {
        assert_eq!(wrapped_tick_delta_ms(10_000, 9_500), 500);
        assert_eq!(wrapped_tick_delta_ms(10_000, 10_000), 0);
    }

    #[test]
    fn tick_delta_wraps_across_the_u32_boundary() {
        // now wrapped past zero, last input just before the wrap.
        let now: u32 = 100;
        let last: u32 = u32::MAX - 400;
        assert_eq!(wrapped_tick_delta_ms(now, last), 501);
    }

    #[test]
    fn attended_requires_focus_and_recent_input() {
        let recent = Duration::from_secs(60);
        let mut s = AttentionSnapshot::default();
        assert!(!s.attended(recent), "no focus reading → not attended");
        s.window_focused = Some(true);
        assert!(s.attended(recent), "focused, idle unknown → attended");
        s.system_idle = Some(Duration::from_secs(3600));
        assert!(
            !s.attended(recent),
            "focused but user idle 1h → not attended"
        );
        s.system_idle = Some(Duration::from_secs(5));
        assert!(s.attended(recent), "focused and recently active → attended");
    }

    struct CountingProbe {
        answer: Option<Duration>,
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl IdleProbe for CountingProbe {
        fn system_idle(&mut self) -> Option<Duration> {
            use std::sync::atomic::Ordering;
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.answer
        }
    }

    #[test]
    fn monitor_throttles_the_probe_to_once_per_interval() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let mut monitor = AttentionMonitor::with_probe(Box::new(CountingProbe {
            answer: Some(Duration::from_secs(3)),
            calls: std::sync::Arc::clone(&calls),
        }));

        // 20 frames back-to-back land well inside the 1 s interval: the
        // probe must run exactly once, and every frame refreshes focus.
        for _ in 0..20 {
            monitor.update(Some(true));
        }
        assert_eq!(monitor.snapshot().window_focused, Some(true));
        assert_eq!(monitor.snapshot().system_idle, Some(Duration::from_secs(3)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
