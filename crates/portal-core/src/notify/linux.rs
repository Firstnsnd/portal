//! Linux backend: freedesktop `org.freedesktop.Notifications` over D-Bus
//! via notify-rust (zbus, pure Rust — no GTK linkage). Works on GNOME,
//! KDE, and every desktop that speaks the standard; on a headless box the
//! bus call fails and the facade logs it.
//!
//! Click-through uses the spec's `default` action: it renders as the
//! banner-tap (no extra button) on conforming desktops, and the
//! `ActionInvoked` signal reaches the `wait_for_action` closure below.
//! Waiting keeps this worker thread alive until the notification is
//! dismissed or clicked — fine for a one-shot thread that only exists
//! while a delivery is in flight.

use notify_rust::Urgency;

use super::{push_activation, NotifyRequest};

pub struct LinuxNotifier;

impl super::Notifier for LinuxNotifier {
    fn name(&self) -> &'static str {
        "Linux org.freedesktop.Notifications"
    }

    /// `org.freedesktop.Notifications` has no authorization model — any
    /// app may post, and desktops gate via their own per-app settings and
    /// urgency rules. Nothing to request.
    fn request_permission(&self) {
        log::debug!("notify: Linux/freedesktop has no notification permission to request");
    }

    /// No per-app enablement API exists on freedesktop — enablement lives
    /// in each desktop's private storage. Silent no-op; the UI treats no
    /// status as "don't show a row".
    fn query_permission_status(&self) {}

    fn can_open_system_settings(&self) -> bool {
        settings_panel().is_some()
    }

    fn open_system_settings(&self) -> Result<(), String> {
        let (program, args) = settings_panel()
            .ok_or_else(|| "no known notification settings panel for this desktop".to_string())?;
        std::process::Command::new(program)
            .args(args)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("{program}: {e}"))
    }

    fn notify(&self, req: &NotifyRequest) -> Result<(), String> {
        let handle = notify_rust::Notification::new()
            .summary(&req.title)
            .body(&req.body)
            .appname("Portal")
            // Real failures show as critical urgency (GNOME presents these
            // expanded and refuses to auto-dismiss); the rest stay normal.
            .urgency(if req.urgent {
                Urgency::Critical
            } else {
                Urgency::Normal
            })
            .action("default", "Portal")
            .show()
            .map_err(|e| format!("D-Bus notification failed: {e}"))?;
        // `default` fires on the banner tap; "closed" when it times out.
        handle.wait_for_action(|action| {
            if action == "default" {
                if let Some(activation) = req.activation {
                    push_activation(activation);
                }
            }
        });
        Ok(())
    }
}

/// Best-effort per-desktop notification panel via `XDG_CURRENT_DESKTOP`.
/// Unrecognized desktops yield `None`, which makes
/// `can_open_system_settings` hide the UI entry rather than launch a
/// wrong or missing program.
fn settings_panel() -> Option<(&'static str, &'static [&'static str])> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .ok()?
        .to_ascii_lowercase();
    if desktop.contains("gnome") || desktop.contains("cinnamon") {
        Some(("gnome-control-center", &["notifications"]))
    } else if desktop.contains("kde") {
        Some(("systemsettings", &["kcm_notifications"]))
    } else {
        None
    }
}
