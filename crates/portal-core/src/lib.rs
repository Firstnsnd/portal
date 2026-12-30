//! # Portal core — the domain library behind the Portal terminal
//!
//! Terminal emulation, SSH/SFTP, configuration, keychains, notifications —
//! the GUI-toolkit-free half of the Portal app (the egui adapter and the
//! views live in the separate `portal-ui` crate; the seam between the two
//! is [`ui_port`] plus [`repaint`]).
//!
//! ## Modules
//!
//! - `terminal`: Terminal emulation, PTY handling, VTE parsing
//! - `ssh`: SSH client with key-based and password authentication
//! - `sftp`: SFTP file browser and transfer
//! - `config`: Configuration management and keychain integration
//! - `model`: Domain state shared across windows (tabs, panes, dialogs)
//! - `ui_port`: The toolkit-neutral seam the GUI adapter implements
//!
//! ## Dependencies
//!
//! - **tokio**: Async runtime
//! - **russh / russh-sftp**: SSH and SFTP protocols
//! - **vte**: Terminal escape sequence parsing
//! - **keyring**: System keychain credential storage (Linux backend)

// Suppress warnings from objc crate's macros.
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
    /// Drift guard for the lib/UI boundary. The workspace split made the
    /// compiler the primary enforcement: `portal-core` declares no GUI
    /// toolkit dependency, so a toolkit type in any source file fails
    /// resolution outright. This test guards the other direction — nobody
    /// adds egui/eframe to the core manifest — which is now the only way
    /// the boundary can regress.
    #[test]
    fn core_manifest_stays_toolkit_free() {
        let manifest = include_str!("../Cargo.toml");
        let offenders: Vec<&str> = manifest
            .lines()
            .filter(|line| {
                !line.trim_start().starts_with('#')
                    && (line.contains("egui") || line.contains("eframe"))
            })
            .collect();
        assert!(
            offenders.is_empty(),
            "portal-core manifest must not depend on a GUI toolkit:\n{}",
            offenders.join("\n")
        );
    }
}
