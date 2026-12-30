//! OS-native notifications, behind one facade with a per-OS backend.
//!
//! Same interface-first layout as `attention/`: this module holds the
//! [`Notifier`] trait plus the fire-and-forget [`send`] facade; each OS
//! sibling implements the trait with that platform's native mechanism:
//!
//! - [`macos`]:   `UNUserNotificationCenter` (the modern framework — the
//!                legacy `NSUserNotification` it replaces is deprecated)
//! - [`windows`]: WinRT toast (`windows` crate already in the tree — no new
//!                WinRT stack)
//! - [`linux`]:   freedesktop `org.freedesktop.Notifications` (notify-rust)
//!
//! [`send`] never blocks the caller: each notification runs on a one-shot
//! worker thread, because D-Bus round-trips and WinRT activation can take
//! tens of milliseconds and this is called from the UI loop. Failures are
//! logged, never fatal — an unbundled dev build on macOS or a headless
//! Linux box simply loses the notification, exactly like every other app.
//!
//! Click-through: notifications that carry an [`Activation`] also ask the
//! platform to navigate on click (macOS delegate response, Windows
//! `Activated` event, freedesktop `default` action). The click callback
//! fires on whatever thread the OS chose, so it only pushes into the
//! [`ACTIVATION_SENDER`] channel; the app installs the receiving half at
//! startup and drains it per frame on the UI thread, where focusing a
//! window and switching tabs actually lives.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use std::sync::mpsc;
use std::sync::OnceLock;

/// One platform's notification mechanism.
pub trait Notifier: Send {
    /// Deliver a notification. Called on a worker thread; must not require
    /// the UI thread.
    fn notify(&self, req: &NotifyRequest) -> Result<(), String>;

    /// Ask the OS for notification permission, where the platform has such
    /// a concept. Runs on the caller's thread — call from the UI thread.
    fn request_permission(&self);

    /// Whether [`Notifier::request_permission`] can actually do something
    /// here — i.e. the platform would show its grant prompt at all. macOS
    /// answers `false` for an unbundled binary (no center, no prompt, and
    /// the app doesn't appear in the system settings list either), so the
    /// UI can explain that instead of pointing the user at a settings page
    /// we're absent from. Defaults to `true`.
    fn can_request_permission(&self) -> bool {
        true
    }

    /// Probe the platform's recorded notification permission and push the
    /// answer onto the status channel (see [`push_status`]). Asynchronous
    /// where the OS API is (macOS answers on a callback thread); a silent
    /// no-op where no per-app state exists to read.
    fn query_permission_status(&self);

    /// Whether this platform has a known system settings entry for
    /// notifications; the UI hides the "open settings" affordance when
    /// this is `false`.
    fn can_open_system_settings(&self) -> bool;

    /// Open the OS's notification settings. Returns a message for the log
    /// when the launch failed.
    fn open_system_settings(&self) -> Result<(), String>;

    /// Backend name for logs.
    fn name(&self) -> &'static str;
}

/// What the platform reports about notification permission, read back for
/// the settings page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PermissionStatus {
    /// Delivery will work.
    Granted,
    /// The user (or platform default) has notifications off for this app.
    Denied,
    /// The OS has never asked on our behalf (macOS notDetermined).
    NotDetermined,
    /// No API or unreadable state — the UI shows nothing.
    Unknown,
}

/// UI-thread half of the permission read-back, mirroring
/// [`ACTIVATION_SENDER`]: platform callbacks push from arbitrary threads,
/// the app drains per frame.
static STATUS_SENDER: OnceLock<mpsc::Sender<PermissionStatus>> = OnceLock::new();

/// Hand the status channel's sender to the platform probes. Called once at
/// startup; later calls are ignored (first installer wins).
pub fn install_status_sender(tx: mpsc::Sender<PermissionStatus>) {
    let _ = STATUS_SENDER.set(tx);
}

/// Push a permission read-back from a platform callback. Never blocks and
/// never fails visibly — a closed channel just means the app is exiting.
pub(crate) fn push_status(status: PermissionStatus) {
    if let Some(tx) = STATUS_SENDER.get() {
        let _ = tx.send(status);
    }
}

/// What one delivery should do: the message, its urgency, and — when the
/// source knows where the user should land — the click-through target.
pub struct NotifyRequest {
    pub title: String,
    pub body: String,
    /// A real failure: timeSensitive interruption on macOS, critical
    /// urgency on freedesktop, the urgent scenario on Windows.
    pub urgent: bool,
    /// Where a click should take the user. `None` for announcements with
    /// nothing meaningful to switch to.
    pub activation: Option<Activation>,
}

/// Click target: the window to activate and the tab to switch to.
#[derive(Debug, Clone, Copy)]
pub struct Activation {
    /// Opaque UI key of the owning window (`ViewportId`'s inner value).
    pub viewport_key: u64,
    /// The job's tab, `None` for window-scoped sources (activate the
    /// window, keep the current tab).
    pub tab_id: Option<u64>,
}

/// UI-thread half of click-through: `PortalApp` installs the sender at
/// startup, platform callbacks push from arbitrary threads, and the app
/// loop drains the receiver per frame.
static ACTIVATION_SENDER: OnceLock<mpsc::Sender<Activation>> = OnceLock::new();

/// Hand the channel's sender to the click callbacks. Called once at
/// startup; later calls are ignored (first installer wins).
pub fn install_activation_sender(tx: mpsc::Sender<Activation>) {
    let _ = ACTIVATION_SENDER.set(tx);
}

/// Push a click-through target from a platform callback. Never blocks and
/// never fails visibly — a closed channel just means the app is shutting
/// down and there is nothing left to focus.
pub(crate) fn push_activation(a: Activation) {
    if let Some(tx) = ACTIVATION_SENDER.get() {
        let _ = tx.send(a);
    }
}

/// The platform's real backend. Built per delivery — cheap everywhere, and
/// per-call construction sidesteps per-thread COM apartment state on
/// Windows.
pub fn platform_notifier() -> Box<dyn Notifier> {
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacNotifier)
    }
    #[cfg(windows)]
    {
        Box::new(windows::WindowsNotifier)
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxNotifier)
    }
}

/// Fire-and-forget OS notification. Rare by construction (job completions,
/// burst-coalesced upstream), so the one-shot thread is the cheapest
/// correct design — no channel, no dedicated worker to keep alive.
pub fn send(req: NotifyRequest) {
    let spawned = std::thread::Builder::new()
        .name("portal-notify".into())
        .spawn(move || {
            let notifier = platform_notifier();
            if let Err(e) = notifier.notify(&req) {
                log::warn!("notify ({}): {e}", notifier.name());
            }
        });
    if spawned.is_err() {
        log::warn!("notify: could not spawn delivery thread");
    }
}

/// Ask the OS for notification permission, dispatched to the platform
/// backend (see [`Notifier::request_permission`]). Call from the UI thread.
pub fn request_permission() {
    platform_notifier().request_permission();
}

/// Whether this platform can show a grant prompt at all (see
/// [`Notifier::can_request_permission`] — `false` for an unbundled macOS
/// build, where the UI should explain rather than route to Settings).
pub fn can_request_permission() -> bool {
    platform_notifier().can_request_permission()
}

/// Probe the platform's notification permission (see
/// [`Notifier::query_permission_status`]); the answer arrives on the
/// status channel, not as a return value. Runs on a one-shot worker
/// thread, like [`send`]: the Windows backend initializes COM for its
/// query, and the UI thread's apartment belongs to winit (STA — rfd
/// dialogs and OLE drag-drop depend on it), so it must never be flipped
/// to MTA from here.
pub fn query_permission_status() {
    let spawned = std::thread::Builder::new()
        .name("portal-notify-probe".into())
        .spawn(|| {
            platform_notifier().query_permission_status();
        });
    if spawned.is_err() {
        log::warn!("notify: could not spawn status probe thread");
    }
}

/// Whether this platform exposes a notifications settings entry (see
/// [`Notifier::can_open_system_settings`]).
pub fn can_open_system_settings() -> bool {
    platform_notifier().can_open_system_settings()
}

/// Open the OS's notification settings (see
/// [`Notifier::open_system_settings`]). Call from the UI thread.
pub fn open_system_settings() -> Result<(), String> {
    platform_notifier().open_system_settings()
}
