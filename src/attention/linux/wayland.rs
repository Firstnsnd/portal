//! Wayland idle via `ext-idle-notify-v1`, the freedesktop standard —
//! supported by GNOME 44+, KWin, and wlroots compositors.
//!
//! The protocol is event-driven, not pollable, so this module runs one
//! background thread: it connects to the compositor, binds the first seat
//! and the idle-notify manager, and arms a 1 s notification. `Idled` marks
//! activity stopping (retroactively, at the timeout — the event fires
//! `timeout` after the last input), `Resumed` marks it restarting; both
//! maintain a monotonic "last activity" stamp that the 1 Hz poll converts
//! into an idle duration.
//!
//! If the connection or the protocol is unavailable, [`IdleNotifyProbe::
//! connect`] returns `None` and the session falls back to X11 (see the
//! dispatch in [`super`]).

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1, ext_idle_notifier_v1,
};

/// Notification timeout = idle-tracking granularity. `Idled` arrives this
/// long after the user's last input; the stamp is backdated accordingly.
const NOTIFY_TIMEOUT_MS: u32 = 1000;

/// Monotonic "last user activity" milliseconds, shared between the event
/// thread (writer) and the probe (reader).
#[derive(Debug)]
struct IdleStamp {
    last_activity_ms: AtomicI64,
}

impl IdleStamp {
    /// Start assuming activity *now*: the wrong window is only the first
    /// second, until the first `Idled` backdates the truth.
    fn start(epoch: &Instant) -> Self {
        Self {
            last_activity_ms: AtomicI64::new(epoch.elapsed().as_millis() as i64),
        }
    }

    /// Record activity at `now - backdate_ms`. `fetch_max` keeps the stamp
    /// monotonic so a straggler `Idled` after a `Resumed` can't rewind it.
    fn note_activity(&self, epoch: &Instant, backdate_ms: i64) {
        let now = epoch.elapsed().as_millis() as i64 - backdate_ms;
        self.last_activity_ms.fetch_max(now, Ordering::SeqCst);
    }

    fn idle_since(&self, epoch: &Instant) -> Duration {
        let now = epoch.elapsed().as_millis() as i64;
        let last = self.last_activity_ms.load(Ordering::SeqCst);
        Duration::from_millis((now - last).max(0) as u64)
    }
}

/// Everything the event thread needs: the protocol objects it must keep
/// alive plus the shared stamp.
struct Session {
    stamp: Arc<IdleStamp>,
    epoch: Instant,
    seat: Option<wl_seat::WlSeat>,
    notifier: Option<ext_idle_notifier_v1::ExtIdleNotifierV1>,
    notification: Option<ext_idle_notification_v1::ExtIdleNotificationV1>,
}

/// The probe handed to the app loop: just the shared stamp and the epoch
/// to convert its milliseconds against.
pub struct IdleNotifyProbe {
    epoch: Instant,
    stamp: Arc<IdleStamp>,
}

impl IdleNotifyProbe {
    /// Connect to the compositor and arm a 1 s idle notification. Returns
    /// `None` when there is no usable Wayland session or the compositor
    /// lacks the protocol — the caller falls back to X11.
    pub fn connect() -> Option<Self> {
        let conn = Connection::connect_to_env().ok()?;
        let (globals, mut queue) = registry_queue_init::<Session>(&conn).ok()?;
        let qh = queue.handle();
        let epoch = Instant::now();
        let stamp = Arc::new(IdleStamp::start(&epoch));

        let mut session = Session {
            stamp: Arc::clone(&stamp),
            epoch,
            seat: None,
            notifier: None,
            notification: None,
        };
        session.seat = globals
            .bind::<wl_seat::WlSeat, Session, ()>(&qh, 1..=1, ())
            .ok();
        session.notifier = globals
            .bind::<ext_idle_notifier_v1::ExtIdleNotifierV1, Session, ()>(&qh, 1..=1, ())
            .ok();
        let (seat, notifier) = match (session.seat.as_ref(), session.notifier.as_ref()) {
            (Some(seat), Some(notifier)) => (seat, notifier),
            _ => return None,
        };
        session.notification =
            Some(notifier.get_idle_notification(NOTIFY_TIMEOUT_MS, seat, &qh, ()));

        // Prime the queue so the first `Idled` is armed from "now".
        queue.roundtrip(&mut session).ok()?;

        // Detached: it parks on the compositor's socket (zero CPU while
        // nothing happens) and dies with the process, exactly like the
        // connection it serves.
        std::thread::Builder::new()
            .name("wayland-idle".into())
            .spawn(move || {
                let mut session = session;
                let mut queue = queue;
                while queue.blocking_dispatch(&mut session).is_ok() {}
            })
            .ok()?;

        Some(Self { epoch, stamp })
    }
}

impl crate::attention::IdleProbe for IdleNotifyProbe {
    fn system_idle(&mut self) -> Option<Duration> {
        Some(self.stamp.idle_since(&self.epoch))
    }
}

// --- wayland-client dispatch plumbing --------------------------------------

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Session {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Globals were already collected by `registry_queue_init`.
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Session {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // v1 seat has no events we care about.
    }
}

impl Dispatch<ext_idle_notifier_v1::ExtIdleNotifierV1, ()> for Session {
    fn event(
        _: &mut Self,
        _: &ext_idle_notifier_v1::ExtIdleNotifierV1,
        _: <ext_idle_notifier_v1::ExtIdleNotifierV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // The notifier factory has no events.
    }
}

impl Dispatch<ext_idle_notification_v1::ExtIdleNotificationV1, ()> for Session {
    fn event(
        state: &mut Self,
        _: &ext_idle_notification_v1::ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_idle_notification_v1::Event::Idled => {
                state
                    .stamp
                    .note_activity(&state.epoch, i64::from(NOTIFY_TIMEOUT_MS));
            }
            ext_idle_notification_v1::Event::Resumed => {
                state.stamp.note_activity(&state.epoch, 0);
            }
            _ => {}
        }
    }
}
