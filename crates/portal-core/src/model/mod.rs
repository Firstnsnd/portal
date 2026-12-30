//! # Domain Model
//!
//! Toolkit-neutral domain types shared by the engine and the UI layer:
//! sessions, dialogs, pane/tab identities, and SFTP interaction state.
//! These types live in the lib so orchestration code (`app/`) can consume
//! them without importing the UI crate.

// Stable process-local ids for tabs and sessions (AI addressing)
pub mod ids;

// Session and terminal types
pub mod session;

// Dialog types
pub mod dialogs;

// SFTP types
pub mod sftp_types;
pub use sftp_types::SftpPanel;

// Live interaction state that outlives a single frame (in-flight chat reply,
// owner-gate authorization flow)
pub mod ai_chat;
pub mod owner_gate;

// Pane tree, workspace tab, per-window domain state, replay playback engine
pub mod pane;
pub mod replay;
pub mod window;

// Keyboard-shortcut binding table + toolkit-neutral matching
pub mod shortcut;
