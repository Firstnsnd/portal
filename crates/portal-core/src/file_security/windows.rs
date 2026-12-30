//! Owner-only permissions — Windows: tightened NTFS DACLs.
//!
//! The user profile's inherited ACLs are a decent default, but inherited
//! grants (Authenticated Users, Everyone on relocated/non-profile
//! directories) survive them, and config files and recordings can carry
//! secrets. `restrict_to_owner` rewrites the DACL down to just the current
//! user (`icacls /inheritance:r /grant:r`); the editor-save path copies the
//! destination's existing DACL so an atomic rewrite keeps custom grants.
//! Both are best-effort like the rest of the write path: failure degrades to
//! the inherited ACLs, it never blocks or fails the write. The helper spawn
//! runs only on explicit save paths (config writes, recording creation), so
//! its ~ms cost is invisible.

use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, ERROR_SUCCESS, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SetNamedSecurityInfoW, SE_FILE_OBJECT,
};
use windows::Win32::Security::{ACL, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
use windows::Win32::Storage::FileSystem::{
    GetFinalPathNameByHandleW, GETFINALPATHNAMEBYHANDLE_FLAGS,
};

/// GUI processes must never flash a console for helper spawns (same trick
/// as `opener::windows`).
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Rewrite the file's DACL to just the current user: `/inheritance:r`
/// removes every inherited ACE, `/grant:r` re-grants only them. Bare
/// username — icacls resolves it against the caller's logon context.
pub fn restrict_to_owner(file: &std::fs::File) {
    let Some(path) = final_path_of(file) else {
        return;
    };
    let Ok(user) = std::env::var("USERNAME") else {
        log::warn!("USERNAME unset — skipping DACL tightening for {path}");
        return;
    };
    run_icacls([&path, "/inheritance:r", "/grant:r", &format!("{user}:F")]);
}

/// Give the freshly created temp file the destination's explicit DACL, so an
/// atomic rewrite doesn't silently drop custom grants (the temp already
/// inherits the directory's ACEs — it is created in the same folder — so
/// only the destination's explicit DACL is worth copying). A missing
/// destination leaves the default (inherited) ACL, mirroring the unix
/// fresh-file behavior.
///
/// Not icacls: its `/save` + `/restore` pair is keyed by file NAME, and the
/// uuid temp name differs from the destination's — the security-info API is
/// the only way to copy a DACL across that rename.
pub fn preserve_existing_mode(file: &std::fs::File, dest: &std::path::Path) {
    let Some(path) = final_path_of(file) else {
        return;
    };
    if !dest.exists() {
        return;
    }
    unsafe {
        let dest_w = to_wide(&dest.to_string_lossy());
        let path_w = to_wide(&path);
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
        let rc = GetNamedSecurityInfoW(
            PCWSTR(dest_w.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            &mut sd,
        );
        if rc != ERROR_SUCCESS {
            log::warn!("GetNamedSecurityInfoW({}) failed: {}", dest.display(), rc.0);
            return;
        }
        if dacl.is_null() {
            // A NULL DACL means "unprotected — everyone full control".
            // Never propagate that; the temp keeps its safer inherited ACL.
            log::warn!("{} has a NULL DACL — not copying it", dest.display());
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            return;
        }
        let rc = SetNamedSecurityInfoW(
            PCWSTR(path_w.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(dacl),
            None,
        );
        if rc != ERROR_SUCCESS {
            log::warn!("SetNamedSecurityInfoW({path}) failed: {}", rc.0);
        }
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
}

/// The open file's real path, via `GetFinalPathNameByHandleW` — both
/// helpers act on a path (icacls, security-info API) while the write path
/// hands us a handle.
fn final_path_of(file: &std::fs::File) -> Option<String> {
    const DEFAULT: GETFINALPATHNAMEBYHANDLE_FLAGS = GETFINALPATHNAMEBYHANDLE_FLAGS(0);
    let handle = HANDLE(file.as_raw_handle());
    unsafe {
        // Size query first (0-length buffer → the required length incl.
        // NUL), then fetch into an exact-sized buffer.
        let len = GetFinalPathNameByHandleW(handle, &mut [], DEFAULT);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        let n = GetFinalPathNameByHandleW(handle, &mut buf, DEFAULT);
        if n == 0 || n as usize > buf.len() {
            return None;
        }
        Some(strip_extended_prefix(&String::from_utf16_lossy(
            &buf[..n as usize],
        )))
    }
}

/// `\\?\C:\...` → `C:\...`, `\\?\UNC\server\share` → `\\server\share`. The
/// APIs accept the extended form, but log lines should carry normal spelling.
fn strip_extended_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

fn run_icacls(args: [&str; 4]) -> bool {
    match std::process::Command::new("icacls")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        Ok(out) if out.status.success() => true,
        Ok(out) => {
            log::warn!("icacls {} exited with {}", args.join(" "), out.status);
            false
        }
        Err(e) => {
            log::warn!("icacls spawn failed: {e}");
            false
        }
    }
}

/// UTF-16 with trailing null, for `PCWSTR` construction.
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
