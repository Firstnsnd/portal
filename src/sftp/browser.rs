//! # SFTP Browser
//!
//! SFTP file browser state management, driven from the GUI.

use tokio::sync::mpsc;

use crate::config::{DeferredAuth, DeferredProxy};
use crate::sftp::selection::FileSelection;
use crate::sftp::types::{
    FailedTransfer, SftpCommand, SftpConnectionState, SftpEntry, SftpResponse, TransferNotice,
    TransferPhase, TransferProgress, TransferSummary,
};

/// SFTP file browser state, driven from the GUI
pub struct SftpBrowser {
    cmd_tx: mpsc::UnboundedSender<SftpCommand>,
    resp_rx: mpsc::UnboundedReceiver<SftpResponse>,
    pub state: SftpConnectionState,
    pub current_path: String,
    pub entries: Vec<SftpEntry>,
    pub transfer: Option<TransferProgress>,
    /// A transfer that failed for good; shown as a failed-strip with Resume
    /// until resumed or dismissed. Cleared on success and on navigation.
    pub failed_transfer: Option<FailedTransfer>,
    /// Summary of a directory transfer that just completed, for the
    /// completion dialog (only surfaced when files failed).
    pub completed_summary: Option<TransferSummary>,
    /// One finished-transfer notice for the job-notification sink, captured
    /// in [`Self::poll`] and drained by the app's per-frame loop. A single
    /// slot, overwritten — a queued batch of transfers notifies on the last
    /// one observed, same as the progress bar already shows.
    pub pending_notice: Option<TransferNotice>,
    pub host_name: String,
    pub selection: FileSelection,
    pub path_input: String,
    pub show_hidden_files: bool,
    cancel_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub pending_file_content: Option<(String, Vec<u8>)>,
    pub pending_file_too_large: Option<(String, u64)>,
    // Connection params stored for auto-reconnect
    runtime: tokio::runtime::Handle,
    conn_host: String,
    conn_port: u16,
    conn_keepalive_interval: u32,
    conn_username: String,
    conn_auth: DeferredAuth,
    conn_proxy: DeferredProxy,
    /// Keyboard-interactive (2FA) prompt mailbox for the live task; the
    /// SFTP view renders it while the panel is connecting.
    pub auth_prompt: std::sync::Arc<crate::ssh::AuthPromptBridge>,
}

impl SftpBrowser {
    /// Spawn a new SFTP connection task and return the browser handle.
    #[allow(clippy::too_many_arguments)]
    pub fn connect(
        runtime: &tokio::runtime::Runtime,
        host: String,
        port: u16,
        keepalive_interval: u32,
        username: String,
        auth: DeferredAuth,
        host_name: String,
        proxy: DeferredProxy,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (resp_tx, resp_rx) = mpsc::unbounded_channel();
        let cancel_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let auth_prompt = std::sync::Arc::new(crate::ssh::AuthPromptBridge::new());

        let cancel_clone = cancel_flag.clone();
        let prompt_clone = std::sync::Arc::clone(&auth_prompt);
        runtime.spawn(crate::sftp::task::sftp_task(
            host.clone(),
            port,
            keepalive_interval,
            username.clone(),
            auth.clone(),
            cmd_rx,
            resp_tx,
            cancel_clone,
            prompt_clone,
            crate::ssh::HostKeyPolicy::Learn,
            proxy.clone(),
        ));

        Self {
            cmd_tx,
            resp_rx,
            state: SftpConnectionState::Connecting,
            current_path: String::new(),
            entries: Vec::new(),
            transfer: None,
            failed_transfer: None,
            completed_summary: None,
            pending_notice: None,
            host_name: host_name.clone(),
            selection: FileSelection::default(),
            path_input: String::new(),
            show_hidden_files: false,
            cancel_flag,
            pending_file_content: None,
            pending_file_too_large: None,
            runtime: runtime.handle().clone(),
            conn_host: host,
            conn_port: port,
            conn_keepalive_interval: keepalive_interval,
            conn_username: username,
            conn_auth: auth,
            conn_proxy: proxy,
            auth_prompt,
        }
    }

    /// Poll for responses from the async task. Call once per frame.
    pub fn poll(&mut self) {
        while let Ok(resp) = self.resp_rx.try_recv() {
            match resp {
                SftpResponse::DirListing { path, entries } => {
                    self.current_path = path.clone();
                    self.path_input = path;
                    self.entries = entries;
                    self.selection.clear();
                    self.state = SftpConnectionState::Connected;
                }
                SftpResponse::Progress(p) => {
                    // A Reconnecting snapshot zeroes the byte counters; merge
                    // its phase into the last-known progress so the frozen
                    // bar holds its position during recovery.
                    if let (Some(existing), TransferPhase::Reconnecting { .. }) =
                        (&self.transfer, &p.phase)
                    {
                        let mut merged = existing.clone();
                        merged.phase = p.phase;
                        self.transfer = Some(merged);
                    } else {
                        self.transfer = Some(p);
                    }
                }
                SftpResponse::TransferComplete { summary } => {
                    // Capture the notification while the progress snapshot
                    // is still alive — it is this arm's source of name,
                    // direction, and duration. `None` (user-cancelled
                    // single file, or a cancelled directory summary)
                    // deliberately clears any older notice too.
                    let snapshot = self.transfer.clone();
                    self.pending_notice =
                        TransferNotice::from_complete(snapshot.as_ref(), summary.as_ref())
                            .or(self.pending_notice.take());
                    self.transfer = None;
                    // Success clears any stale failed-strip for this panel.
                    self.failed_transfer = None;
                    // Completion dialog only when some files failed;
                    // skipped-only means routine (already-present targets).
                    self.completed_summary = summary.filter(|s| s.files_failed > 0);
                    // Refresh current directory after transfer
                    let _ = self
                        .cmd_tx
                        .send(SftpCommand::ListDir(self.current_path.clone()));
                }
                SftpResponse::TransferFailed { error, job } => {
                    // Retries exhausted (or a final error): park the job so
                    // the UI can offer one-click Resume; partial artifacts
                    // stay on disk either way.
                    log::error!("SFTP transfer failed: {}", error);
                    self.pending_notice = Some(TransferNotice::from_failed(&job, &error));
                    self.failed_transfer = Some(FailedTransfer { job, error });
                    self.transfer = None;
                }
                SftpResponse::OperationComplete => {
                    // Refresh current directory after rename/delete/mkdir
                    let _ = self
                        .cmd_tx
                        .send(SftpCommand::ListDir(self.current_path.clone()));
                }
                SftpResponse::FileContent { path, data } => {
                    self.pending_file_content = Some((path, data));
                }
                SftpResponse::FileTooLarge { path, size } => {
                    self.pending_file_too_large = Some((path, size));
                }
                SftpResponse::Error(e) => {
                    if matches!(self.state, SftpConnectionState::Connecting) {
                        self.state = SftpConnectionState::Error(e);
                    } else {
                        // Non-fatal error during operation: keep connected, clear transfer
                        self.transfer = None;
                        log::error!("SFTP error: {}", e);
                    }
                }
                SftpResponse::Disconnected => {
                    // Connection dropped (or the task's command channel closed).
                    // Do NOT silently auto-reconnect here: that would hide the
                    // "disconnected" state and leave the UI pretending we're still
                    // connected. Instead mark the browser disconnected; it reconnects
                    // lazily when the user next operates on this panel.
                    self.state = SftpConnectionState::Disconnected;
                    self.transfer = None;
                }
            }
        }
    }

    /// Re-establish the connection using stored params, then navigate back to the current path.
    fn auto_reconnect(&mut self) {
        // Close old connection first to prevent resource leak
        // This ensures the old async task exits and old channels are dropped
        let _ = self.cmd_tx.send(SftpCommand::Disconnect);

        // Create new channels for the reconnection
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (resp_tx, resp_rx) = mpsc::unbounded_channel();
        let cancel_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        // Fresh prompt mailbox per task — the old task's prompts (if any)
        // died with it.
        let auth_prompt = std::sync::Arc::new(crate::ssh::AuthPromptBridge::new());

        let reconnect_path = if self.current_path.is_empty() {
            None
        } else {
            Some(self.current_path.clone())
        };

        let cancel_clone = cancel_flag.clone();
        let prompt_clone = std::sync::Arc::clone(&auth_prompt);
        self.runtime
            .spawn(crate::sftp::task::sftp_task_with_initial_path(
                self.conn_host.clone(),
                self.conn_port,
                self.conn_keepalive_interval,
                self.conn_username.clone(),
                self.conn_auth.clone(),
                cmd_rx,
                resp_tx,
                cancel_clone,
                prompt_clone,
                crate::ssh::HostKeyPolicy::Learn,
                reconnect_path,
                self.conn_proxy.clone(),
            ));

        // Replace the old channels (old ones are dropped here)
        self.cmd_tx = cmd_tx;
        self.resp_rx = resp_rx;
        self.cancel_flag = cancel_flag;
        self.auth_prompt = auth_prompt;
        self.transfer = None;
        self.state = SftpConnectionState::Connecting;
    }

    /// Reconnect on-demand if we are currently disconnected. Called at the top
    /// of every user-initiated operation so a dead connection transparently
    /// re-establishes itself when the user next acts on the panel.
    fn ensure_reconnected(&mut self) {
        if matches!(self.state, SftpConnectionState::Disconnected) {
            log::info!("SFTP: reconnecting to {} on user action", self.host_name);
            self.auto_reconnect();
        }
    }

    /// Navigate to a directory path.
    pub fn navigate(&mut self, path: &str) {
        self.ensure_reconnected();
        self.failed_transfer = None;
        self.completed_summary = None;
        let _ = self.cmd_tx.send(SftpCommand::ListDir(path.to_string()));
    }

    /// Refresh the current directory.
    pub fn refresh(&mut self) {
        let path = self.current_path.clone();
        self.navigate(&path);
    }

    /// Navigate to the parent directory.
    pub fn navigate_up(&mut self) {
        let parent = if self.current_path == "/" {
            "/".to_string()
        } else {
            let trimmed = self.current_path.trim_end_matches('/');
            match trimmed.rfind('/') {
                Some(0) => "/".to_string(),
                Some(pos) => trimmed[..pos].to_string(),
                None => "/".to_string(),
            }
        };
        self.navigate(&parent);
    }

    /// Download a remote file to a local path.
    pub fn download(&mut self, remote_path: &str, local_path: &str) {
        self.ensure_reconnected();
        let _ = self.cmd_tx.send(SftpCommand::Download {
            remote: remote_path.to_string(),
            local: local_path.to_string(),
        });
    }

    /// Upload a local file to a remote path.
    pub fn upload(&mut self, local_path: &str, remote_path: &str) {
        self.ensure_reconnected();
        let _ = self.cmd_tx.send(SftpCommand::Upload {
            local: local_path.to_string(),
            remote: remote_path.to_string(),
        });
    }

    /// Signal the async task to stop during connection setup.
    pub fn cancel_connect(&self) {
        self.cancel_flag
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Disconnect the SFTP session.
    pub fn disconnect(&self) {
        let _ = self.cmd_tx.send(SftpCommand::Disconnect);
    }

    /// Upload an entire local directory recursively.
    pub fn upload_dir(&mut self, local_dir: &str, remote_dir: &str) {
        self.ensure_reconnected();
        let _ = self.cmd_tx.send(SftpCommand::UploadDir {
            local_dir: local_dir.to_string(),
            remote_dir: remote_dir.to_string(),
        });
    }

    /// Download an entire remote directory recursively.
    pub fn download_dir(&mut self, remote_dir: &str, local_dir: &str) {
        self.ensure_reconnected();
        let _ = self.cmd_tx.send(SftpCommand::DownloadDir {
            remote_dir: remote_dir.to_string(),
            local_dir: local_dir.to_string(),
        });
    }

    /// Copy a remote file to another remote path on this same connection
    /// (streamed through the client; no server-side copy primitive).
    pub fn copy_remote(&mut self, from: &str, to: &str) {
        self.ensure_reconnected();
        let _ = self.cmd_tx.send(SftpCommand::CopyRemoteFile {
            from: from.to_string(),
            to: to.to_string(),
        });
    }

    /// Copy a remote directory tree on this same connection, recursively.
    pub fn copy_remote_dir(&mut self, from: &str, to: &str) {
        self.ensure_reconnected();
        let _ = self.cmd_tx.send(SftpCommand::CopyRemoteDir {
            from: from.to_string(),
            to: to.to_string(),
        });
    }

    /// Seed an immediate "preparing" transfer state so the progress bar shows
    /// at once, before the first `Progress` message arrives from the task.
    /// `filename` is the display name; `is_upload` picks the label direction.
    pub fn mark_transfer_preparing(&mut self, filename: &str, is_upload: bool) {
        self.transfer = Some(TransferProgress::preparing(filename, is_upload));
    }

    /// Clone of the command channel sender, for callers that need to issue
    /// commands directly (the native drag-out promise delegate sends
    /// `DownloadSync`/`DownloadDirSync` this way and blocks on the ack).
    pub fn command_sender(&self) -> mpsc::UnboundedSender<SftpCommand> {
        self.cmd_tx.clone()
    }

    /// Rename a remote file or directory.
    pub fn rename(&mut self, from: &str, to: &str) {
        self.ensure_reconnected();
        let _ = self.cmd_tx.send(SftpCommand::Rename {
            from: from.to_string(),
            to: to.to_string(),
        });
    }

    /// Delete a remote file or directory.
    pub fn delete(&mut self, path: &str) {
        self.ensure_reconnected();
        let _ = self.cmd_tx.send(SftpCommand::Delete(path.to_string()));
    }

    /// Create a remote directory.
    pub fn create_dir(&mut self, path: &str) {
        self.ensure_reconnected();
        let _ = self.cmd_tx.send(SftpCommand::CreateDir(path.to_string()));
    }

    /// Request to read a remote file for the editor.
    pub fn read_file(&mut self, path: &str) {
        self.ensure_reconnected();
        let _ = self.cmd_tx.send(SftpCommand::ReadFile {
            path: path.to_string(),
        });
    }

    /// Write content to a remote file from the editor.
    pub fn write_file(&mut self, path: &str, data: Vec<u8>) {
        self.ensure_reconnected();
        let _ = self.cmd_tx.send(SftpCommand::WriteFile {
            path: path.to_string(),
            data,
        });
    }

    /// Cancel the current transfer in progress.
    pub fn cancel_transfer(&mut self) {
        self.cancel_flag
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.transfer = None;
    }

    /// Re-issue a failed transfer. Works whether the task is still alive
    /// (it stays in its command loop after `TransferFailed`) or the
    /// connection died (lazy reconnect first).
    pub fn resume_failed_transfer(&mut self) {
        let Some(failed) = self.failed_transfer.take() else {
            return;
        };
        self.ensure_reconnected();
        let _ = self.cmd_tx.send(SftpCommand::from(failed.job));
    }

    /// Drop the failed-strip without resuming.
    pub fn dismiss_failed_transfer(&mut self) {
        self.failed_transfer = None;
    }

    /// Consume the completed-transfer summary (shown once as a dialog).
    pub fn take_completed_summary(&mut self) -> Option<TransferSummary> {
        self.completed_summary.take()
    }

    /// Toggle visibility of hidden files (files starting with .).
    pub fn toggle_hidden_files(&mut self) {
        self.show_hidden_files = !self.show_hidden_files;
        self.selection.clear();
    }
}

/// Indices of the entries the panel should render, in display order.
///
/// Selection indices across the whole SFTP view index this *visible* listing
/// (what the panel rendered), so every consumer maps its selection through
/// these indices instead of deep-cloning a filtered `Vec<SftpEntry>`.
///
/// The name-prefix rule matches the remote browser's dotfile filter. The
/// local browser applies its per-OS predicate at refresh time, so its stored
/// entries are already filtered — applying this rule to them is an identity
/// map in both toggle states, keeping one code path for both sides.
pub fn visible_indices(entries: &[SftpEntry], show_hidden: bool) -> Vec<u32> {
    if show_hidden {
        (0..entries.len()).map(|i| i as u32).collect()
    } else {
        entries
            .iter()
            .enumerate()
            .filter(|(_, e)| !e.name.starts_with('.'))
            .map(|(i, _)| i as u32)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sftp::types::SftpEntryKind;

    fn entry(name: &str, kind: SftpEntryKind) -> SftpEntry {
        SftpEntry {
            name: name.to_string(),
            kind,
            size: None,
            permissions: None,
            modified: None,
        }
    }

    #[test]
    fn visible_indices_skip_dotfiles_when_hidden_off() {
        let entries = [
            entry("a.txt", SftpEntryKind::File),
            entry(".git", SftpEntryKind::Directory),
            entry("b.txt", SftpEntryKind::File),
        ];
        assert_eq!(visible_indices(&entries, false), vec![0, 2]);
        assert_eq!(visible_indices(&entries, true), vec![0, 1, 2]);
    }

    #[test]
    fn visible_indices_preserve_display_order() {
        // Indices are ascending positions in the stored listing — the panel's
        // row order must not change versus the old filtered clone.
        let entries = [
            entry("z", SftpEntryKind::File),
            entry(".hidden", SftpEntryKind::File),
            entry("a", SftpEntryKind::File),
        ];
        assert_eq!(visible_indices(&entries, false), vec![0, 2]);
    }

    #[test]
    fn visible_indices_empty_listing_is_empty() {
        let entries: [SftpEntry; 0] = [];
        assert!(visible_indices(&entries, false).is_empty());
        assert!(visible_indices(&entries, true).is_empty());
    }
}

impl Drop for SftpBrowser {
    fn drop(&mut self) {
        self.disconnect();
    }
}
