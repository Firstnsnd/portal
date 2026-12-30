//! Opaque UI-identity tokens crossing the library boundary — the sibling
//! seam to [`crate::repaint`]. Worker threads and engine code name windows
//! by [`WindowToken`]; the GUI layer stamps the same u64 key on every
//! window and maps tokens back to its own window handles, so nothing on
//! this side of the seam names a UI-toolkit type.

/// A stable per-window identity, opaque on the library side. The GUI
/// derives it from its native window key (egui: `ViewportId.0.value()`),
/// so token equality has matched window equality for the app's whole life —
/// the same convention `notify::Activation.viewport_key` already uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowToken(pub u64);
