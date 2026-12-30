//! # Portal - Modern Terminal Emulator
//!
//! Portal is a cross-platform terminal emulator built with Rust and egui, inspired by Termius.
//! It provides SSH, SFTP, and local terminal emulation with a modern GUI.
//!
//! ## Features
//!
//! - **Multiple Tabs & Panes**: Split panes horizontally/vertically with drag-to-resize
//! - **SSH Connections**: Password and SSH key authentication with secure credential storage
//! - **SFTP File Browser**: Dual-panel local/remote file browser with drag-and-drop transfers
//! - **System Keychain Integration**: Secure password and key storage (macOS Keychain,
//!   Windows Credential Manager, Linux Secret Service)
//! - **Multi-language Support**: English, Chinese, Japanese, Korean
//! - **Broadcast Mode**: Type into multiple terminals simultaneously
//! - **Detached Windows**: Open terminals in separate windows
//!
//! ## Architecture
//!
//! The application is structured into several modules:
//!
//! - `terminal`: Terminal emulation, PTY handling, VTE parsing
//! - `ssh`: SSH client with key-based and password authentication
//! - `sftp`: SFTP file browser and transfer
//! - `config`: Configuration management and keychain integration
//! - `ui`: egui-based user interface
//!
//! ## Dependencies
//!
//! - **egui / eframe**: Immediate mode GUI framework
//! - **tokio**: Async runtime
//! - **russh / russh-sftp**: SSH and SFTP protocols
//! - **vte**: Terminal escape sequence parsing
//! - **pty**: Unix PTY support
//! - **keyring**: System keychain credential storage

// Suppress warnings from objc crate macros (same as src/main.rs).
#![allow(unexpected_cfgs)]

pub mod agent;
pub mod attention;
pub mod config;
pub mod file_security;
pub mod i18n;
pub mod llm;
pub mod local_auth;
pub mod model;
pub mod notify;
pub mod opener;
pub mod repaint;
pub mod secret_store;
pub mod sftp;
pub mod ssh;
pub mod terminal;
pub mod ui_port;

#[cfg(test)]
mod tests {
    /// Drift guard for the lib/UI boundary: the lib modules must stay
    /// toolkit-free (no egui/eframe types or imports) so the UI framework
    /// stays replaceable and the future crate split stays trivial. Matches
    /// `egui::` / `eframe::` only — prose comments may still mention egui
    /// by name. Replace the hardcoded walk with a Cargo.toml assertion once
    /// the workspace split lands.
    #[test]
    fn lib_modules_are_toolkit_free() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        for module in [
            "agent",
            "attention",
            "config",
            "file_security",
            "i18n",
            "llm",
            "local_auth",
            "model",
            "notify",
            "opener",
            "secret_store",
            "sftp",
            "ssh",
            "terminal",
        ] {
            collect_rs(&src.join(module), &mut files);
        }
        for leaf in ["repaint.rs", "ui_port.rs"] {
            files.push(src.join(leaf));
        }
        assert!(
            files.len() > 50,
            "module walk found only {} files — the lib module list has drifted",
            files.len()
        );

        let mut offenders = Vec::new();
        for file in &files {
            let text = std::fs::read_to_string(file)
                .unwrap_or_else(|e| panic!("readable: {}: {e}", file.display()));
            for (idx, line) in text.lines().enumerate() {
                if line.contains("egui::") || line.contains("eframe::") {
                    offenders.push(format!("{}:{}: {}", file.display(), idx + 1, line.trim()));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "lib modules reference the UI toolkit:\n{}",
            offenders.join("\n")
        );
    }

    fn collect_rs(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            panic!("lib module dir readable: {}", dir.display());
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_rs(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
}
