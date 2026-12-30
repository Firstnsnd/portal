//! X11 idle via the XScreenSaver extension — the long-standing practice
//! (xprintidle, Chromium) — loaded at runtime through `x11-dl` so neither
//! libXss nor libX11 are hard requirements: machines without them yield a
//! probe that simply answers "unknown".
//!
//! Each poll opens a fresh Display connection and closes it again. That is
//! deliberate: a retained `Display*` would pin the probe to one thread
//! (Xlib is not thread-safe per connection, and the probe must stay
//! `Send`), and at the 1 Hz poll rate the extra connect is sub-millisecond.

use std::time::Duration;

use x11_dl::xlib::{Drawable, Xlib};
use x11_dl::xss::Xss;

use crate::attention::IdleProbe;

pub struct XScreenSaverProbe {
    /// Runtime-loaded bindings. `None` when libX11/libXss can't be opened
    /// (or are missing) — the probe then has no answer, ever.
    libs: Option<(Xlib, Xss)>,
}

impl XScreenSaverProbe {
    /// Open the dynamic bindings once; failures are sticky.
    pub fn new() -> Self {
        let libs = Xlib::open().ok().zip(Xss::open().ok());
        Self { libs }
    }
}

impl IdleProbe for XScreenSaverProbe {
    fn system_idle(&mut self) -> Option<Duration> {
        let (xlib, xss) = self.libs.as_ref()?;
        // SAFETY: everything below is plain Xlib with a connection opened
        // and closed inside this call; the info record is allocated here
        // and handed back to XFree before returning.
        unsafe {
            let dpy = (xlib.XOpenDisplay)(std::ptr::null());
            if dpy.is_null() {
                return None;
            }
            let root = (xlib.XDefaultRootWindow)(dpy);
            let info = (xss.XScreenSaverAllocInfo)();
            let mut idle = None;
            if !info.is_null() && (xss.XScreenSaverQueryInfo)(dpy, root as Drawable, info) != 0 {
                // `idle` is milliseconds since the last user input.
                idle = Some(Duration::from_millis((*info).idle));
            }
            if !info.is_null() {
                (xlib.XFree)(info.cast());
            }
            (xlib.XCloseDisplay)(dpy);
            idle
        }
    }
}
