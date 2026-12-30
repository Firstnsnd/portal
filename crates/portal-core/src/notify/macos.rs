//! macOS backend: `UNUserNotificationCenter`, hand-rolled on the `objc`
//! 0.2 + `block` pair the app already uses (LAContext, drag-out) instead
//! of pulling `mac-notification-sys`, which would drag in the entire
//! parallel `objc2` stack plus a second date-time crate.
//!
//! Delivery goes through the modern UserNotifications framework — the
//! legacy `NSUserNotification` it replaces was deprecated in macOS 11 and
//! is being removed by Apple. Two consequences we lean on:
//!
//! - The center is thread-safe, so the worker thread can add the request
//!   directly (no main-queue hop, unlike the old AppKit center).
//! - Click-through arrives on the [`UNUserNotificationCenterDelegate`]
//!   (`didReceiveNotificationResponse`); our delegate reads the payload we
//!   stashed in `content.userInfo` and pushes it into the process-wide
//!   activation channel. The delegate object is registered once and leaked
//!   deliberately — the center holds it `assign`, so it must outlive
//!   everything.
//!
//! Unbundled binaries have no center: `currentNotificationCenter` raises
//! `NSInternalInconsistencyException` (`bundleProxyForCurrentProcess is
//! nil`) rather than answering nil, and an Objective-C exception escaping
//! into Rust aborts the process — so the bundle shape is checked before
//! that getter is ever messaged. Delivery then degrades to an `osascript`
//! fallback so a plain `cargo run` still pings (banner only: macOS
//! attributes it to Script Editor and there is no click-through — the
//! full feature set needs the binary inside a bundle, see
//! `scripts/dev-app.sh`); the permission entry points stay logged no-ops,
//! since there is no center to ask and nothing for System Settings to
//! list.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use objc::class;
use objc::declare::ClassDecl;
use objc::msg_send;
use objc::runtime::{Class, Object, Sel, BOOL, YES};
use objc::sel;
use objc::sel_impl;

use super::{push_activation, push_status, Activation, NotifyRequest, PermissionStatus};

type Id = *mut Object;

// The UserNotifications framework is not on the link line through any
// dependency (cocoa covers AppKit only) — without this, `Class::get`
// answers None at runtime and every delivery fails. The explicit
// `#[link]` adds the LC_LOAD_DYLIB entry (the mac-notification-sys
// practice).
#[link(name = "UserNotifications", kind = "framework")]
extern "C" {}

/// Bit values of `UNAuthorizationOptions` (UserNotifications framework):
/// badge 1<<0, sound 1<<1, alert 1<<2, timeSensitive 1<<9.
const AUTH_ALERT: u64 = 1 << 2;
const AUTH_SOUND: u64 = 1 << 1;
const AUTH_TIME_SENSITIVE: u64 = 1 << 9;

/// `UNNotificationDefaultActionIdentifier` — the tap on the banner itself.
const DEFAULT_ACTION: &str = "com.apple.UNNotificationDefaultActionIdentifier";

static DELEGATE: OnceLock<usize> = OnceLock::new();
static CLASS_REGISTERED: OnceLock<()> = OnceLock::new();
static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(0);

pub struct MacNotifier;

impl super::Notifier for MacNotifier {
    fn name(&self) -> &'static str {
        "macOS UNUserNotificationCenter"
    }

    /// Ask macOS for notification authorization. Requests alert + sound +
    /// time-sensitive (a failed long job may break through Focus), so the
    /// System Settings defaults grant what the delivery path actually
    /// uses. Idempotent: a decision the system already recorded (granted
    /// or denied) is reported back without a second prompt. Unbundled
    /// binaries have no center — the same degradation the delivery path
    /// documents — so dev builds just log and carry on.
    fn request_permission(&self) {
        unsafe {
            let Some(center) = center() else {
                // Pre-10.14 runtime or unbundled build: nothing to ask.
                log::debug!("notify: no UNUserNotificationCenter (unbundled build?)");
                return;
            };
            // alert | sound | timeSensitive
            let options: u64 = AUTH_ALERT | AUTH_SOUND | AUTH_TIME_SENSITIVE;
            let handler = block::ConcreteBlock::new(|granted: BOOL, error: *mut Object| {
                if granted == YES {
                    log::info!("notify: macOS notification authorization granted");
                    // Feedback for the settings row without waiting out the
                    // next throttled probe.
                    push_status(PermissionStatus::Granted);
                } else if error.is_null() {
                    log::info!("notify: macOS notification authorization denied by the user");
                    push_status(PermissionStatus::Denied);
                } else if let Some(msg) = ns_error_message(error) {
                    log::warn!("notify: macOS authorization error: {msg}");
                }
            })
            .copy();
            let (): () = msg_send![center,
                requestAuthorizationWithOptions: options completionHandler: &*handler];
        }
    }

    /// The prompt exists only for bundled apps — an unbundled binary has
    /// no center to ask through, and macOS won't list it in the settings
    /// pane either, so there is no grant path at all.
    fn can_request_permission(&self) -> bool {
        bundled_app()
    }

    /// Async read-back of the recorded authorization decision
    /// (`getNotificationSettingsWithCompletionHandler`); the answer is
    /// pushed onto the status channel for the settings page. Silent no-op
    /// on an unbundled build — there is no state to read.
    fn query_permission_status(&self) {
        unsafe {
            let Some(center) = center() else {
                return;
            };
            let handler = block::ConcreteBlock::new(|settings: *mut Object| {
                if settings.is_null() {
                    return;
                }
                // UNAuthorizationStatus: 0 notDetermined, 1 denied,
                // 2 authorized, 3 provisional, 4 ephemerally authorized.
                // Everything from authorized up delivers (provisional
                // does so quietly), so treat 2+ as granted.
                let raw: i64 = msg_send![settings, authorizationStatus];
                push_status(match raw {
                    0 => PermissionStatus::NotDetermined,
                    1 => PermissionStatus::Denied,
                    n if n >= 2 => PermissionStatus::Granted,
                    _ => PermissionStatus::Unknown,
                });
            })
            .copy();
            let (): () = msg_send![center, getNotificationSettingsWithCompletionHandler: &*handler];
        }
    }

    fn can_open_system_settings(&self) -> bool {
        true
    }

    fn open_system_settings(&self) -> Result<(), String> {
        // System Settings → Notifications. The extension identifier is the
        // Ventura-and-later pane; an older runtime that doesn't recognize
        // it just opens the settings root, a still-usable landing spot.
        match std::process::Command::new("open")
            .arg("x-apple.systempreferences:com.apple.Notifications-Settings.extension")
            .status()
        {
            Ok(st) if st.success() => Ok(()),
            Ok(st) => Err(format!("open exited with {st}")),
            Err(e) => Err(e.to_string()),
        }
    }

    fn notify(&self, req: &NotifyRequest) -> Result<(), String> {
        let Some(center) = (unsafe { center() }) else {
            // Unbundled dev build — the getter is guarded so this cannot
            // raise; deliver through osascript instead of dropping the
            // notification.
            return osascript_notify(req);
        };
        unsafe {
            // The delegate must be in place before the first delivery;
            // setting it repeatedly is idempotent and the object itself is
            // registered/allocated once.
            let delegate = ensure_delegate();
            let _: () = msg_send![center, setDelegate: delegate];

            let content_cls = Class::get("UNMutableNotificationContent")
                .ok_or("UNMutableNotificationContent class not found")?;
            let content: Id = msg_send![content_cls, new];
            let title = nsstring(&req.title)?;
            let body = nsstring(&req.body)?;
            let (): () = msg_send![content, setTitle: title];
            let (): () = msg_send![content, setBody: body];

            // Sound only for real failures; successes stay silent.
            if req.urgent {
                let sound: Id = msg_send![class!(UNNotificationSound), defaultSound];
                let (): () = msg_send![content, setSound: sound];
            }
            // interruptionLevel is an NSString property, macOS 12+. Guard
            // with respondsToSelector rather than risk an unrecognized
            // selector abort on older runtimes (defaults to "active").
            let responds: BOOL =
                msg_send![content, respondsToSelector: sel!(setInterruptionLevel:)];
            if req.urgent && responds == YES {
                let level = nsstring("timeSensitive")?;
                let (): () = msg_send![content, setInterruptionLevel: level];
                let (): () = msg_send![level, release];
            }

            // Click-through payload, read back by the delegate.
            if let Some(a) = req.activation {
                let dict: Id = msg_send![class!(NSMutableDictionary), dictionary];
                let win_key = nsnumber(a.viewport_key as i64);
                let k = nsstring("portal_window")?;
                let (): () = msg_send![dict, setObject: win_key forKey: k];
                let (): () = msg_send![k, release];
                if let Some(tab_id) = a.tab_id {
                    let tab = nsnumber(tab_id as i64);
                    let k = nsstring("portal_tab")?;
                    let (): () = msg_send![dict, setObject: tab forKey: k];
                    let (): () = msg_send![k, release];
                }
                let (): () = msg_send![content, setUserInfo: dict];
            }

            // Unique id per request; trigger nil = deliver now.
            let id = format!("portal-{}", REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed));
            let identifier = nsstring(&id)?;
            let req_cls = Class::get("UNNotificationRequest")
                .ok_or("UNNotificationRequest class not found")?;
            let request: Id = msg_send![req_cls,
                requestWithIdentifier: identifier content: content trigger: nil_ptr()];

            let done = block::ConcreteBlock::new(|error: *mut Object| {
                if !error.is_null() {
                    if let Some(msg) = ns_error_message(error) {
                        log::warn!("notify: macOS delivery error: {msg}");
                    }
                }
            })
            .copy();
            let (): () = msg_send![center,
                addNotificationRequest: request withCompletionHandler: &*done];

            // Ownership: only `new`/`alloc…init` results are ours — release
            // those once the center has taken its copies (`content`, and the
            // alloc/init strings). Everything else in this function comes
            // from a convenience class method — `dictionary`,
            // `numberWithLongLong:`, `requestWithIdentifier:content:trigger:`,
            // `defaultSound` — and is autoreleased on this worker thread.
            // Releasing an autoreleased object deallocates it while the
            // thread's implicit pool still holds the pointer, and the pool
            // pop at thread exit then releases freed memory: that was the
            // portal-notify SIGSEGV (pthread TSD cleanup →
            // objc_autoreleasePoolPop → objc_release on a dangling pointer).
            // The pool owns them; do not release.
            let _: () = msg_send![content, release];
            let _: () = msg_send![identifier, release];
            let (): () = msg_send![body, release];
            let (): () = msg_send![title, release];
            Ok(())
        }
    }
}

/// The process's notification center, or `None` on an unbundled binary.
unsafe fn center() -> Option<Id> {
    // The singleton getter raises (not returns nil) without a bundle —
    // see `bundled_app`. Guard before messaging it.
    if !bundled_app() {
        return None;
    }
    let cls = Class::get("UNUserNotificationCenter")?;
    let center: Id = msg_send![cls, currentNotificationCenter];
    if center.is_null() {
        None
    } else {
        Some(center)
    }
}

/// Whether the running binary lives inside a `.app` bundle. This is the
/// exact condition the UN center enforces: `bundleProxyForCurrentProcess`
/// is only non-nil for bundled apps, and the getter asserts instead of
/// answering nil — an escaping Objective-C exception aborts the process
/// (observed as SIGABRT from `target/debug/portal`).
fn bundled_app() -> bool {
    unsafe {
        let Some(cls) = Class::get("NSBundle") else {
            return false;
        };
        let bundle: Id = msg_send![cls, mainBundle];
        if bundle.is_null() {
            return false;
        }
        matches!(ns_str(msg_send![bundle, bundlePath]), Some(p) if p.ends_with(".app"))
    }
}

/// Dev-build delivery: `osascript -e 'display notification …'`, which any
/// process may call, bundle or not. Trade-offs: macOS attributes the
/// banner to Script Editor (not Portal) and there is no click-through, so
/// the [`Activation`] payload is dropped — the full feature set needs the
/// binary inside a bundle (`scripts/dev-app.sh`). Runs on the one-shot
/// worker thread [`super::send`] spawns per request, so waiting on
/// osascript here blocks nothing the user is waiting on.
fn osascript_notify(req: &NotifyRequest) -> Result<(), String> {
    let script = osascript_script(&req.title, &req.body, req.urgent);
    log::debug!("notify: unbundled build, delivering via osascript");
    let st = std::process::Command::new("osascript")
        .arg("-e")
        .arg(&script)
        .status()
        .map_err(|e| format!("spawning osascript: {e}"))?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("osascript exited with {st}"))
    }
}

/// The `display notification` incantation: body, then `with title`, and a
/// default sound only for urgent pings — mirroring the center path, where
/// successes stay silent.
fn osascript_script(title: &str, body: &str, urgent: bool) -> String {
    let mut script = format!(
        "display notification {} with title {}",
        apple_script_string(body),
        apple_script_string(title),
    );
    if urgent {
        script.push_str(" sound name \"default\"");
    }
    script
}

/// Rust string → AppleScript double-quoted literal. Inside such a literal
/// only `\` and `"` carry meaning; everything else — newlines, CJK,
/// emoji — passes through verbatim.
fn apple_script_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

unsafe fn nil_ptr() -> Id {
    std::ptr::null_mut()
}

/// `NSNumber` for an i64 payload value (autoreleased — the worker thread
/// exits right after, and the delegate callback runs on the pooled main
/// thread).
unsafe fn nsnumber(v: i64) -> Id {
    msg_send![class!(NSNumber), numberWithLongLong: v]
}

/// `NSString` from UTF-8, caller-owned. Same `CString` construction as
/// `local_auth::macos` — `initWithUTF8String:` reads until NUL, so a Rust
/// `&str` must be NUL-terminated first or nil/garbage can come back.
unsafe fn nsstring(s: &str) -> Result<Id, String> {
    let c = std::ffi::CString::new(s).map_err(|_| "notification text contains an interior NUL")?;
    let cls = Class::get("NSString").ok_or("NSString class not found")?;
    let alloc: Id = msg_send![cls, alloc];
    let obj: Id = msg_send![alloc, initWithUTF8String: c.as_ptr()];
    if obj.is_null() {
        Err("initWithUTF8String returned nil".to_string())
    } else {
        Ok(obj)
    }
}

/// `NSError.localizedDescription`, or `None` when the shape is unexpected.
unsafe fn ns_error_message(error: Id) -> Option<String> {
    let desc: Id = msg_send![error, localizedDescription];
    if desc.is_null() {
        return None;
    }
    let utf8: *const std::os::raw::c_char = msg_send![desc, UTF8String];
    if utf8.is_null() {
        return None;
    }
    Some(
        std::ffi::CStr::from_ptr(utf8)
            .to_string_lossy()
            .into_owned(),
    )
}

/// Register the delegate class once and return a leaked instance. The
/// center holds its delegate `assign`, so the object must outlive it —
/// deliberately never released (one pointer, app lifetime).
fn ensure_delegate() -> Id {
    CLASS_REGISTERED.get_or_init(|| unsafe {
        let decl = ClassDecl::new("PortalNotifyDelegate", class!(NSObject))
            .expect("PortalNotifyDelegate class registration");
        let mut decl = decl;
        decl.add_method(
            sel!(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:),
            did_receive_response as extern "C" fn(&mut Object, Sel, Id, Id, Id),
        );
        decl.register();
    });
    unsafe {
        match DELEGATE.get() {
            Some(&ptr) => ptr as Id,
            None => {
                let obj: Id = msg_send![class!(PortalNotifyDelegate), new];
                DELEGATE.set(obj as usize).ok();
                obj
            }
        }
    }
}

/// `UNUserNotificationCenterDelegate` click handler. Fires on the user's
/// tap: read the payload from `content.userInfo`, and on the default
/// action (the banner tap, not an app-button) push it to the UI thread.
extern "C" fn did_receive_response(
    _this: &mut Object,
    _sel: Sel,
    _center: Id,
    response: Id,
    completion: Id,
) {
    unsafe {
        let action: Id = msg_send![response, actionIdentifier];
        if let Some(action) = ns_str(action) {
            if action == DEFAULT_ACTION {
                let notif: Id = msg_send![response, notification];
                let request: Id = msg_send![notif, request];
                let content: Id = msg_send![request, content];
                let info: Id = msg_send![content, userInfo];
                if !info.is_null() {
                    let window = info_number(info, "portal_window");
                    let tab = info_number(info, "portal_tab");
                    if let Some(viewport_key) = window {
                        push_activation(Activation {
                            viewport_key,
                            tab_id: tab,
                        });
                    }
                }
            }
        }
        // The system requires the completion handler to be called. The block
        // arrives as a borrowed argument — call it, hold no reference.
        let blk: &block::Block<(), ()> = &*(completion as *const block::Block<(), ()>);
        blk.call(());
    }
}

/// Read an `NSString` property as a Rust `String`, `None` on any nil/odd
/// shape.
unsafe fn ns_str(obj: Id) -> Option<String> {
    if obj.is_null() {
        return None;
    }
    let utf8: *const std::os::raw::c_char = msg_send![obj, UTF8String];
    if utf8.is_null() {
        return None;
    }
    Some(
        std::ffi::CStr::from_ptr(utf8)
            .to_string_lossy()
            .into_owned(),
    )
}

/// `userInfo[key].longLongValue`, or `None` when absent.
unsafe fn info_number(info: Id, key: &str) -> Option<u64> {
    let k = nsstring(key).ok()?;
    let v: Id = msg_send![info, objectForKey: k];
    let (): () = msg_send![k, release];
    if v.is_null() {
        return None;
    }
    let n: i64 = msg_send![v, longLongValue];
    u64::try_from(n).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs on any macOS host (dev machines, not CI): the classes the
    /// backend relies on exist in the framework, and the interruption
    /// level setter is present on macOS 12+ runtimes (guarded, not
    /// assumed).
    #[test]
    fn framework_classes_are_present() {
        assert!(Class::get("UNUserNotificationCenter").is_some());
        assert!(Class::get("UNMutableNotificationContent").is_some());
        assert!(Class::get("UNNotificationRequest").is_some());
        assert!(Class::get("UNNotificationSound").is_some());
    }

    /// The crash guard: cargo test binaries always run unbundled (under
    /// target/debug/deps), so the center must answer None without ever
    /// messaging `currentNotificationCenter` — the unguarded getter raises
    /// NSInternalInconsistencyException here and aborts the test process.
    #[test]
    fn unbundled_process_center_answers_none() {
        assert!(!bundled_app());
        unsafe {
            assert!(center().is_none());
        }
    }

    /// The dev fallback composes the osascript one-liner: body, then
    /// title, with a sound only for urgent pings (mirroring the center
    /// path, where successes stay silent).
    #[test]
    fn osascript_script_shape() {
        assert_eq!(
            osascript_script("Portal", "job done", false),
            "display notification \"job done\" with title \"Portal\""
        );
        assert_eq!(
            osascript_script("Portal", "failed", true),
            "display notification \"failed\" with title \"Portal\" sound name \"default\""
        );
    }

    /// AppleScript string literals escape backslash and double quote;
    /// everything else passes through verbatim.
    #[test]
    fn apple_script_string_escapes_minimally() {
        assert_eq!(apple_script_string("plain"), "\"plain\"");
        assert_eq!(apple_script_string("a\"b"), "\"a\\\"b\"");
        assert_eq!(apple_script_string("a\\b"), "\"a\\\\b\"");
        assert_eq!(apple_script_string("行\n宽 🎉"), "\"行\n宽 🎉\"");
    }
}
