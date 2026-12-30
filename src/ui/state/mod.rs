//! # UI state modules
//!
//! Re-export shim: the shared state modules now live in the lib
//! (`portal::model`); these paths keep working while callers migrate.

pub use portal::model::{ai_chat, owner_gate};
