//! Windows backend: WinRT toast notification, straight through the
//! `windows` crate the tree already pins (0.62) — no second WinRT wrapper.
//!
//! Toasts need an AppUserModelID that Windows recognizes. Unpackaged apps
//! normally have none of their own (registering one requires a shortcut
//! with the AUMID property); the long-standing fallback is PowerShell's
//! AUMID, present on every Windows install — toasts then show under a
//! "Windows PowerShell" banner. When Portal ships with its own installed
//! shortcut this can be switched to the real AUMID; the PowerShell
//! fallback keeps dev/unpackaged builds working today.
//!
//! Click-through: the `Activated` event fires on a COM thread when the
//! user taps the toast — the handler closure captures the activation
//! payload directly and pushes it into the process-wide channel.

use windows::core::HSTRING;
use windows::Data::Xml::Dom::{IXmlNode, XmlDocument};
use windows::Foundation::TypedEventHandler;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::UI::Notifications::{
    NotificationSetting, ToastNotification, ToastNotificationManager, ToastTemplateType,
};

const APP_USER_MODEL_ID: &str = "Microsoft.Windows.PowerShell";

pub struct WindowsNotifier;

impl super::Notifier for WindowsNotifier {
    fn name(&self) -> &'static str {
        "Windows Toast"
    }

    /// No programmatic grant exists for WinRT toasts: apps may post by
    /// default and the user governs them per-AUMID under Settings → System
    /// → Notifications. Nothing to request — delivery just tries, and a
    /// disabled-AUMID toast silently no-ops at the system level.
    fn request_permission(&self) {
        log::debug!("notify: Windows has no notification permission to request");
    }

    /// Windows has no grant callback, but the per-AUMID enablement state
    /// is readable: `ToastNotifier.Setting()` answers Enabled / Disabled /
    /// Unlocked for the AUMID we post under. Since delivery borrows
    /// PowerShell's AUMID, this reflects exactly what the system will do
    /// with our toasts.
    fn query_permission_status(&self) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let notifier = match ToastNotificationManager::CreateToastNotifierWithId(
                &HSTRING::from(APP_USER_MODEL_ID),
            ) {
                Ok(n) => n,
                Err(e) => {
                    log::debug!("notify: toast notifier unavailable for status: {e}");
                    return;
                }
            };
            match notifier.Setting() {
                // The windows-rs 0.62 binding has no Default variant:
                // `Enabled` (0) is what an untouched install reports, and
                // toasts deliver in that state. Only the Disabled* variants
                // (DisabledForApplication/User, group policy, manifest)
                // are a real no.
                Ok(NotificationSetting::Enabled) => {
                    super::push_status(super::PermissionStatus::Granted)
                }
                Ok(other) => {
                    log::debug!("notify: toasts not enabled ({other:?})");
                    super::push_status(super::PermissionStatus::Denied);
                }
                Err(e) => log::debug!("notify: toast setting query failed: {e}"),
            }
        }
    }

    fn can_open_system_settings(&self) -> bool {
        true
    }

    fn open_system_settings(&self) -> Result<(), String> {
        // explorer.exe handles ms-settings URIs console-free; `cmd /C
        // start` would flash a console window in a GUI app.
        std::process::Command::new("explorer")
            .arg("ms-settings:notifications")
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("explorer: {e}"))
    }

    fn notify(&self, req: &super::NotifyRequest) -> Result<(), String> {
        unsafe {
            // WinRT activation needs an initialized apartment. MTA on this
            // dedicated thread; S_FALSE (already initialized) and
            // RPC_E_CHANGED_MODE (STA) both proceed fine for a fire-and-
            // forget toast, so the result is ignored.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);

            // ToastText02: bold first line, wrapped second line.
            let xml: XmlDocument =
                ToastNotificationManager::GetTemplateContent(ToastTemplateType::ToastText02)
                    .map_err(|e| format!("toast template: {e}"))?;
            // Urgent failures use the "urgent" toast scenario (Windows 10
            // 21H1+ presents it with emphasis; older systems just ignore
            // the attribute).
            if req.urgent {
                if let Ok(root) = xml.DocumentElement() {
                    let _: Result<(), windows::core::Error> =
                        root.SetAttribute(&HSTRING::from("scenario"), &HSTRING::from("urgent"));
                }
            }
            let texts = xml
                .GetElementsByTagName(&HSTRING::from("text"))
                .map_err(|e| format!("toast text elements: {e}"))?;
            let title_node: IXmlNode = texts
                .Item(0)
                .map_err(|e| format!("toast title node: {e}"))?;
            let body_node: IXmlNode = texts.Item(1).map_err(|e| format!("toast body node: {e}"))?;
            let title_text = xml
                .CreateTextNode(&HSTRING::from(&req.title))
                .map_err(|e| format!("toast title text: {e}"))?;
            let body_text = xml
                .CreateTextNode(&HSTRING::from(&req.body))
                .map_err(|e| format!("toast body text: {e}"))?;
            title_node
                .AppendChild(&title_text)
                .map_err(|e| format!("toast title append: {e}"))?;
            body_node
                .AppendChild(&body_text)
                .map_err(|e| format!("toast body append: {e}"))?;

            let toast = ToastNotification::CreateToastNotification(&xml)
                .map_err(|e| format!("toast create: {e}"))?;
            if let Some(activation) = req.activation {
                // Runs on a COM thread when the user clicks the toast.
                toast
                    .Activated(&TypedEventHandler::new(move |_, _| {
                        super::push_activation(activation);
                        Ok(())
                    }))
                    .map_err(|e| format!("toast activated handler: {e}"))?;
            }
            let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(
                APP_USER_MODEL_ID,
            ))
            .map_err(|e| format!("toast notifier: {e}"))?;
            notifier
                .Show(&toast)
                .map_err(|e| format!("toast show: {e}"))
        }
    }
}
