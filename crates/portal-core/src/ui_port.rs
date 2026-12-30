//! # UI port — the seam between the app core and the GUI toolkit
//!
//! Everything the toolkit-free core needs from a GUI, expressed in
//! toolkit-neutral terms. The active egui adapter lives in the `portal-ui`
//! crate (`crates/portal-ui/src/ui/`); swapping toolkits means writing a
//! new adapter there, not touching the core.
//!
//! ## What crosses the seam
//!
//! - [`WindowToken`]: opaque per-window identity. The adapter derives it
//!   from its native window key and stamps it on every window, so engine
//!   code and worker threads can name windows without toolkit types
//!   (`agent` session-control requests, `notify::Activation` click-through).
//! - [`UiHost`]: window services consumed by app-layer code
//!   (job-notification click-through focus, burst repaint wakes).
//! - [`crate::repaint`]: the immediate-wake counterpart of
//!   [`UiHost::request_repaint_after`] — reader threads (PTY/SSH) call
//!   `set_global_repaint_notifier` with one toolkit closure at boot.
//! - Domain state: `portal::model::*` (windows, tabs, panes, dialogs,
//!   replay, shortcut bindings) — toolkit-free by construction: this crate
//!   declares no GUI-toolkit dependency (pinned by the
//!   `core_manifest_stays_toolkit_free` test).
//!
//! ## Obligations of a toolkit adapter (the contract)
//!
//! A future UI implementation must provide these five things; everything
//! else is rendering detail:
//!
//! 1. **Per-frame tick.** Sample OS state into the model each frame:
//!    window focus / close requests / key events into `WindowModel`, and
//!    run the frame-level services the egui frame loop drives today
//!    (`ui::frame`): polling gates, drains (IPC, AI session requests,
//!    notification activations), debounced saves, retention sweep.
//! 2. **Window lifecycle via `UiHost`.** Implement the port (focus, title,
//!    repaint scheduling, focus query) and keep its token registry in sync
//!    with created windows — egui's adapter (`ui::egui_host::EguiHost`)
//!    learns viewports at window creation because toolkit ids can rarely
//!    be rebuilt from the raw token.
//! 3. **Repaint scheduling.** Install `repaint::set_global_repaint_notifier`
//!    at boot (immediate wake for reader threads) and service
//!    `UiHost::request_repaint_after` (timed wakes: burst deadlines,
//!    SFTP progress, animation holds).
//! 4. **Immediate-mode rendering over the model.** Views read
//!    `WindowModel` directly and return intent through the existing
//!    channels — `ViewActions` (view-level intents),
//!    `WindowContentResult::pending_detach` (deferred tab moves),
//!    `PendingOwnerAction` (gated owner actions). No command bus; extend
//!    those per field as needed.
//! 5. **Render functions may keep egui shapes.** The view/render code
//!    (`crates/portal-ui/src/ui/views/`) is intentionally written against the active
//!    toolkit; a toolkit swap rewrites that layer on top of the same
//!    model and intent channels. Related trade-off, recorded: the theme
//!    palette (`ThemeColors`) also stays toolkit-typed — it is consumed
//!    only inside `crates/portal-ui/src/ui/`, and converting it to RGBA8 would force a
//!    conversion at hundreds of widget call sites for zero decoupling
//!    gain. A new adapter rewrites its ~300 lines of palette data.

use std::time::Duration;

/// A stable per-window identity, opaque on the library side. The GUI
/// derives it from its native window key (egui: `ViewportId.0.value()`),
/// so token equality has matched window equality for the app's whole life —
/// the same convention `notify::Activation.viewport_key` already uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowToken(pub u64);

/// Window/frame services the app layer consumes without naming a UI
/// toolkit. The GUI injects an adapter at boot (egui: `ui::egui_host::EguiHost`)
/// and app code goes through this object, so swapping toolkits means
/// writing one new adapter instead of touching the app layer.
pub trait UiHost: Send + Sync {
    /// Raise and focus the native window named by `token`. A no-op when
    /// the token names no live window.
    fn focus_window(&self, window: WindowToken);

    /// Set the native title of the window named by `token`. A no-op when
    /// the token names no live window.
    fn set_window_title(&self, window: WindowToken, title: String);

    /// Schedule a repaint after `delay` — the delayed counterpart of
    /// [`crate::repaint`]'s immediate wake for reader threads.
    fn request_repaint_after(&self, delay: Duration);

    /// The focused window, if any. egui only answers for the viewport whose
    /// frame is in flight (the root window during `update`); adapters on
    /// toolkits with global focus state can answer for any window.
    fn focused_window(&self) -> Option<WindowToken>;
}
