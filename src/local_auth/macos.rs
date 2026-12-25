//! macOS backend: LocalAuthentication's `LAContext`.
//!
//! `evaluatePolicy:localizedReason:reply:` with
//! `kLAPolicyDeviceOwnerAuthentication` (= 2) shows the system sheet — Touch
//! ID first, account-password fallback built in — so no app-drawn password
//! path is needed on macOS. The API is asynchronous: the reply block fires on
//! an arbitrary queue, which is why
//! [`super::OwnerAuth::verify_system_prompt`] hands the result to a callback
//! instead of returning it. Raw values are verified against the SDK header
//! (`LAPublicDefines.h`), not invented: policy 2 = device-owner auth.
//!
//! Uses `objc` 0.2 (already a dependency for the terminal view) plus the
//! `block` crate it pairs with for reply-block construction.

use objc::msg_send;
use objc::runtime::{Class, Object};
use objc::sel;
use objc::sel_impl;

use super::OwnerReply;

pub struct LocalAuthentication;

/// `kLAPolicyDeviceOwnerAuthentication` (LAPublicDefines.h).
const POLICY_DEVICE_OWNER_AUTHENTICATION: usize = 2;

impl super::OwnerAuth for LocalAuthentication {
    fn name(&self) -> &'static str {
        "macOS LocalAuthentication"
    }

    fn verify_password(&self, _password: &str) -> Result<bool, String> {
        // macOS collects the secret itself (Touch ID / system password sheet);
        // there is no app-drawn password path to verify against.
        Err("macOS verifies via the system prompt, not a typed password".to_string())
    }

    fn verify_system_prompt(&self, reason: &str, reply: OwnerReply) -> Result<(), String> {
        unsafe {
            let ctx_cls = Class::get("LAContext").ok_or("LAContext class not found")?;
            let ctx: *mut Object = msg_send![ctx_cls, new];

            // The real selector is canEvaluatePolicy:error: — the two-part
            // form. Calling the one-part canEvaluatePolicy: is an
            // unrecognized selector → NSInvalidArgumentException → foreign
            // exception → abort (verified by probe, 2026-11-21). Null
            // NSError** out-param: we don't want the error object.
            let can: bool = msg_send![
                ctx,
                canEvaluatePolicy: POLICY_DEVICE_OWNER_AUTHENTICATION
                error: std::ptr::null_mut::<*mut Object>()
            ];
            if !can {
                // DeviceOwnerAuthentication always has the password fallback,
                // so this should never fire; log and let evaluatePolicy err.
                log::warn!("owner auth: canEvaluatePolicy(DeviceOwnerAuthentication) = false");
            }

            let ns_reason = nsstring(reason)?;

            // ConcreteBlock + copy() gives a heap (Rc) block; LAContext copies
            // it again, so it survives both this frame and our RcBlock's drop.
            // Blocks must be Fn, so the FnOnce reply rides in a RefCell<Option>
            // and is taken on the (single) invocation.
            let reply_cell = std::cell::RefCell::new(Some(reply));

            // The context must stay alive for the whole evaluation — Apple's
            // contract for evaluatePolicy is "keep a strong reference to the
            // context until the reply block executes" (releasing it early
            // makes the sheet occasionally fail to appear, with the reply
            // firing an availability error). Hand the block its own retained
            // reference; it releases the context when the reply fires.
            let ctx_for_reply = ctx;
            let (): () = msg_send![ctx, retain];
            let blk =
                block::ConcreteBlock::new(move |success: libc::c_schar, _error: *mut Object| {
                    // msg_send! carries its own unsafe semantics; the block
                    // body compiles outside the outer unsafe block, so no
                    // extra `unsafe` wrapper is needed here.
                    let (): () = msg_send![ctx_for_reply, release];
                    if let Some(reply) = reply_cell.borrow_mut().take() {
                        reply(success != 0);
                    }
                })
                .copy();

            // NOT the `options:` variant: that one demands the reason inside
            // the options dictionary (LAContextLocalizedReason) and raises
            // NSInvalidArgumentException when it is missing — which surfaces
            // in Rust as a foreign exception and aborts the process (crash
            // log: ___rust_foreign_exception). The classic localizedReason
            // variant takes the string directly and is not deprecated.
            let () = msg_send![
                ctx,
                evaluatePolicy: POLICY_DEVICE_OWNER_AUTHENTICATION
                localizedReason: ns_reason
                reply: &*blk
            ];

            let _: () = msg_send![ns_reason, release];
            Ok(())
        }
    }
}

/// `NSString` from UTF-8, caller-owned (released by the constructor above).
/// Built through a `CString` so the bytes are properly NUL-terminated: a
/// Rust `&str` is not, and `initWithUTF8String:` reads until NUL — reading
/// past the string into heap garbage sometimes yields invalid UTF-8, which
/// makes it return nil. That surfaced as the occasional "system
/// verification is unavailable" with no sheet at all (allocator-state
/// dependent, which is why connect could work while edit failed).
unsafe fn nsstring(s: &str) -> Result<*mut Object, String> {
    let c = std::ffi::CString::new(s)
        .map_err(|_| "verification reason contains an interior NUL".to_string())?;
    let cls = Class::get("NSString").ok_or("NSString class not found")?;
    let alloc: *mut Object = msg_send![cls, alloc];
    let obj: *mut Object = msg_send![alloc, initWithUTF8String: c.as_ptr()];
    if obj.is_null() {
        Err("initWithUTF8String returned nil".to_string())
    } else {
        Ok(obj)
    }
}
