//! macOS system idle: CoreGraphics HID event source.
//!
//! `CGEventSourceSecondsSinceLastEventType` with the combined HID system
//! state answers how long since the *machine* (not just our window) last
//! saw input. Declared here directly — the `cocoa` crate covers AppKit,
//! not this CoreGraphics symbol — and the CoreGraphics framework is
//! already on the link line through winit/wgpu.

use std::time::Duration;

use super::IdleProbe;

/// `kCGEventSourceStateHIDSystemState` — combined hardware input state.
const HID_SYSTEM_STATE: u32 = 0;
/// `kCGAnyInputEventType` (`~0`) — matches every input event type.
const ANY_INPUT_EVENT_TYPE: u32 = u32::MAX;

extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state: u32, event_type: u32) -> f64;
}

/// Stateless probe: the source is the machine-wide HID state, so every
/// call is an independent query with nothing to retain.
pub struct MacIdleProbe;

impl IdleProbe for MacIdleProbe {
    fn system_idle(&mut self) -> Option<Duration> {
        // SAFETY: pure query against the process-wide CoreGraphics state;
        // no pointers in, a float out.
        let secs = unsafe {
            CGEventSourceSecondsSinceLastEventType(HID_SYSTEM_STATE, ANY_INPUT_EVENT_TYPE)
        };
        if secs.is_finite() && secs >= 0.0 {
            Some(Duration::from_secs_f64(secs))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs on any macOS host (dev machines, not CI): the probe must
    /// answer, and answer with a sane duration.
    #[test]
    fn mac_probe_answers_with_a_sane_duration() {
        let idle = MacIdleProbe.system_idle().expect("HID source available");
        assert!(idle < Duration::from_secs(24 * 3600));
    }
}
