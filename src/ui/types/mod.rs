//! # UI Type Definitions
//!
//! This module re-exports all UI type definitions from submodules.

// Stable process-local ids for tabs and sessions (AI addressing)
pub mod ids;

// Session and terminal types
pub mod session;

// Dialog types
pub mod dialogs;

// SFTP types
pub mod sftp_types;
pub use sftp_types::SftpPanel;
