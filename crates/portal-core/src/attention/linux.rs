//! Linux system idle: pick the transport by session type.
//!
//! - **Wayland** (`WAYLAND_DISPLAY` set): `ext-idle-notify-v1`, the
//!   freedesktop standard — supported by GNOME 44+, KWin, and wlroots
//!   compositors. Event-driven, so this runs a small background thread.
//! - **X11** (`DISPLAY` set): XScreenSaver extension, the long-standing
//!   practice (xprintidle, Chromium) — loaded at runtime via `x11-dl`.
//! - **Neither**: a stub answering `None` ("unknown").
//!
//! Wayland wins when both environments are visible (Wayland-with-XWayland
//! setups): the X11 idle count doesn't see Wayland-native input.

use std::env;

use super::IdleProbe;

mod wayland;
mod x11;

/// Build this platform's idle probe, best transport first.
pub fn probe() -> Box<dyn IdleProbe> {
    if env::var_os("WAYLAND_DISPLAY").is_some() {
        if let Some(p) = wayland::IdleNotifyProbe::connect() {
            return Box::new(p);
        }
    }
    if env::var_os("DISPLAY").is_some() {
        return Box::new(x11::XScreenSaverProbe::new());
    }
    Box::new(super::UnsupportedProbe)
}
