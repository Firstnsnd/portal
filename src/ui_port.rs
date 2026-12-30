//! Opaque UI-identity tokens crossing the library boundary — the sibling
//! seam to [`crate::repaint`]. Worker threads and engine code name windows
//! by [`WindowToken`]; the GUI layer stamps the same u64 key on every
//! window and maps tokens back to its own window handles, so nothing on
//! this side of the seam names a UI-toolkit type.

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
