//! # SFTP View Types
//!
//! This module contains types specific to the SFTP view,
//! including drag-and-drop payloads and selection actions.

use crate::ui::types::sftp_types::SftpPanel;

// Domain clipboard/drag-entry types moved to the lib (`portal::model::sftp_types`);
// these re-exports keep the old paths working.
pub use portal::model::sftp_types::{DragEntry, SftpClipboard};

/// Drag-and-drop payload for SFTP panel file transfers (supports multi-select).
#[derive(Clone)]
pub struct DragPayload {
    pub is_local: bool,
    /// Panel the drag started from; drops route transfers through the
    /// connection of the remote side involved (origin for downloads, target
    /// for uploads).
    pub origin: SftpPanel,
    pub entries: Vec<DragEntry>,
}

/// Actions produced by render_file_panel for the caller to apply to FileSelection.
pub enum SelectionAction {
    Single(usize),
    Toggle(usize),
    Range(usize),
    SelectAll,
    FocusMove(usize),
    FocusExtend(usize),
    DeselectAll,
}

/// Request to move entries to a target directory (produced by drag-to-folder).
pub struct MoveToDirRequest {
    pub source_entries: Vec<DragEntry>,
    pub target_dir: String,
}

/// Keyboard shortcut request raised by `render_file_panel` (⌘C/⌘V on the
/// active panel) for the caller to act on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ClipboardRequest {
    Copy,
    Paste,
}
