//! # Window Domain Model
//!
//! The toolkit-neutral domain state of one Portal window: its tabs, the
//! active view, SFTP connections/dialogs, replay playback, page dialogs,
//! notifications, and the owner gate. The UI shell (`ui::pane::AppWindow`)
//! keeps only rendering-side state and derefs to this model, so orchestration
//! code can consume window state without touching the UI toolkit.

use crate::model::dialogs::{
    AddHostDialog, AppView, CredentialDialog, HistoryViewState, HostFilter, SnippetViewState,
};
use crate::model::owner_gate::OwnerGate;
use crate::model::pane::{Tab, TabDragState};
use crate::model::replay::ReplayState;
use crate::model::sftp_types::{
    SftpClipboard, SftpConfirmDelete, SftpContextMenu, SftpEmbeddedEditor, SftpErrorDialog,
    SftpNewFileDialog, SftpNewFolderDialog, SftpRenameDialog,
};
use crate::sftp::{LocalBrowser, SftpBrowser};

/// Domain state of one window (see module docs). All windows are equal —
/// there's no distinction between "main" and "detached". The UI shell
/// (`ui::pane::AppWindow`) contributes only the viewport identity and
/// derefs to this model.
pub struct WindowModel {
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    pub current_view: AppView,
    pub close_requested: bool,
    pub next_id: usize,
    pub ime_composing: bool,
    pub ime_preedit: String,
    /// Printable chars already written by the Key-event fallback whose
    /// matching Text/Ime-Commit event may still arrive in a later frame
    /// (macOS IME in direct-commit mode splits the delivery). Each entry
    /// suppresses one echo of that char; entries expire after ~250 ms.
    pub key_char_suppress: Vec<(char, std::time::Instant)>,
    pub tab_drag: TabDragState,
    /// Last native title sent to the OS via `ViewportCommand::Title`, so the
    /// per-frame update can skip the winit roundtrip when nothing changed.
    pub last_title_sent: Option<String>,

    // Asciicast recording / replay state
    /// Replay page state; `None` until a recording is opened.
    pub replay: Option<ReplayState>,
    /// Failed-to-start recording message shown in the status bar for 5s.
    pub recording_error: Option<(String, std::time::Instant)>,
    /// Replay library row armed for deletion (two-step ✓/✕ confirm); `None`
    /// when no row is armed.
    pub replay_pending_delete: Option<std::path::PathBuf>,
    /// Replay library batch mode: rows show checkboxes for multi-delete.
    pub replay_select_mode: bool,
    /// Paths ticked in batch mode.
    pub replay_selection: std::collections::HashSet<std::path::PathBuf>,
    /// Batch delete button armed (first click of the two-step confirm).
    pub replay_batch_arm: bool,
    /// In-row rename state: (file path, edited title). `None` when idle.
    pub replay_rename: Option<(std::path::PathBuf, String)>,
    /// Replay library host filter (`portal_host`); `None` = show all.
    pub replay_host_filter: Option<String>,
    /// Recently stopped recording — the status bar shows a clickable
    /// "saved" notice that opens it in the player.
    pub recording_saved: Option<(std::path::PathBuf, std::time::Instant)>,
    /// ZMODEM download dialog state: `Some(remote_path_buffer)` while the
    /// small "path on the remote host" prompt is open.
    pub zmodem_download_dialog: Option<String>,

    // SFTP state (per-window, independent connections)
    pub sftp_browser_left: Option<SftpBrowser>, // Left panel SFTP connection
    pub sftp_browser: Option<SftpBrowser>,      // Right panel SFTP connection
    pub local_browser_left: LocalBrowser,       // Left panel local browser
    pub local_browser_right: LocalBrowser,      // Right panel local browser
    pub left_panel_is_local: bool,              // true = local, false = remote (left panel)
    pub right_panel_is_local: bool,             // true = local, false = remote (right panel)
    pub sftp_context_menu: Option<SftpContextMenu>,
    pub sftp_rename_dialog: Option<SftpRenameDialog>,
    pub sftp_new_folder_dialog: Option<SftpNewFolderDialog>,
    pub sftp_new_file_dialog: Option<SftpNewFileDialog>,
    pub sftp_confirm_delete: Option<SftpConfirmDelete>,
    pub sftp_editor_left: Option<SftpEmbeddedEditor>, // editor occupying the left half
    pub sftp_editor_right: Option<SftpEmbeddedEditor>, // editor occupying the right half
    pub sftp_error_dialog: Option<SftpErrorDialog>,
    pub sftp_local_left_refresh_start: Option<std::time::Instant>,
    pub sftp_local_right_refresh_start: Option<std::time::Instant>,
    pub sftp_remote_refresh_start: Option<std::time::Instant>,
    pub sftp_left_remote_refresh_start: Option<std::time::Instant>,
    pub sftp_active_panel_is_local: bool,
    pub sftp_active_side_left: bool, // last-clicked SFTP panel side (drop fallback hint)
    pub sftp_os_drag_active: bool,   // native file-promise drag session in flight
    pub sftp_clipboard: Option<SftpClipboard>, // app-internal copy/paste snapshot

    // Page-related dialog states (per-window)
    pub add_host_dialog: AddHostDialog,
    /// Connection-history page state (dedicated History view).
    pub history_view_state: HistoryViewState,
    pub credential_dialog: CredentialDialog,
    pub snippet_view_state: SnippetViewState,
    pub host_filter: HostFilter,
    pub confirm_delete_host: Option<usize>,
    pub notifications: Vec<crate::ssh::AppNotification>,
    /// This window's own last-rendered focus reading — set every frame from
    /// the viewport-local `ctx.input(...).focused` inside
    /// `render_window_content`. Used by job-notification routing to tell
    /// "focused here" from "some other window is in front". `None` until
    /// first render.
    pub focused: Option<bool>,
    /// Protected-host owner-verification prompt + parked action (one gated
    /// action at a time per window; the grace cache is global on `PortalApp`).
    pub owner_gate: OwnerGate,
}

impl WindowModel {
    /// Fresh domain state around a single tab (see
    /// `ui::pane::AppWindow::new_window` for the window constructor).
    pub fn new(tab: Tab, next_id: usize) -> Self {
        Self {
            tabs: vec![tab],
            active_tab: 0,
            current_view: AppView::Terminal,
            close_requested: false,
            next_id,
            ime_composing: false,
            ime_preedit: String::new(),
            key_char_suppress: Vec::new(),
            tab_drag: TabDragState::default(),
            last_title_sent: None,
            replay: None,
            recording_error: None,
            replay_pending_delete: None,
            replay_select_mode: false,
            replay_selection: std::collections::HashSet::new(),
            replay_batch_arm: false,
            replay_rename: None,
            replay_host_filter: None,
            recording_saved: None,
            zmodem_download_dialog: None,
            sftp_browser_left: None,
            sftp_browser: None,
            local_browser_left: LocalBrowser::new(),
            local_browser_right: LocalBrowser::new(),
            left_panel_is_local: true,
            right_panel_is_local: false,
            sftp_context_menu: None,
            sftp_rename_dialog: None,
            sftp_new_folder_dialog: None,
            sftp_new_file_dialog: None,
            sftp_confirm_delete: None,
            sftp_editor_left: None,
            sftp_editor_right: None,
            sftp_error_dialog: None,
            sftp_local_left_refresh_start: None,
            sftp_local_right_refresh_start: None,
            sftp_remote_refresh_start: None,
            sftp_left_remote_refresh_start: None,
            sftp_active_panel_is_local: true,
            sftp_active_side_left: true,
            sftp_clipboard: None,
            sftp_os_drag_active: false,
            add_host_dialog: AddHostDialog::default(),
            history_view_state: HistoryViewState::default(),
            credential_dialog: CredentialDialog::default(),
            snippet_view_state: SnippetViewState::default(),
            host_filter: HostFilter::default(),
            confirm_delete_host: None,
            notifications: Vec::new(),
            focused: None,
            owner_gate: OwnerGate::default(),
        }
    }
}
