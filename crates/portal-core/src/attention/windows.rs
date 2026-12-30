//! Windows system idle: `GetLastInputInfo`.
//!
//! The API hands back a u32 millisecond tick stamp of the last user input;
//! subtracting it from the current tick count (with wraparound) gives the
//! machine-wide idle duration. Stateless — nothing to retain between polls.

use std::time::Duration;

use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

use super::{wrapped_tick_delta_ms, IdleProbe};

pub struct WindowsIdleProbe;

impl IdleProbe for WindowsIdleProbe {
    fn system_idle(&mut self) -> Option<Duration> {
        let mut info = LASTINPUTINFO {
            cbSize: u32::try_from(std::mem::size_of::<LASTINPUTINFO>())
                .expect("struct size fits u32"),
            dwTime: 0,
        };
        // SAFETY: `info` is a correctly sized out-parameter for the call.
        let ok = unsafe { GetLastInputInfo(&mut info) };
        if !ok.as_bool() {
            return None;
        }
        // SAFETY: pure tick-count query.
        let now_ticks = unsafe { GetTickCount() };
        Some(Duration::from_millis(wrapped_tick_delta_ms(
            now_ticks,
            info.dwTime,
        )))
    }
}
