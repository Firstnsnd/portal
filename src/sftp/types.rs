//! # SFTP Types
//!
//! Common data types for SFTP operations.

/// Format seconds as "HH:MM:SS" (or "MM:SS" under an hour), for transfer ETA.
/// Inlined from `ui::formatting` to keep the crate UI-agnostic.
fn format_duration_hms_from_secs(secs: u64) -> String {
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let s = secs % 60;
    if hours > 0 {
        format!("{}:{:02}:{:02}", hours, mins, s)
    } else {
        format!("{:02}:{:02}", mins, s)
    }
}

/// File entry returned from a directory listing
#[derive(Clone, Debug)]
pub struct SftpEntry {
    pub name: String,
    pub kind: SftpEntryKind,
    pub size: Option<u64>,
    pub permissions: Option<u32>,
    /// Last-modified time. Local gets it from `std::fs::Metadata::modified()`;
    /// remote from SFTP `mtime`. `None` when unavailable.
    pub modified: Option<std::time::SystemTime>,
}

/// Kind of a remote filesystem entry
#[derive(Clone, Debug, PartialEq)]
pub enum SftpEntryKind {
    File,
    Directory,
    Symlink,
    Other,
}

/// SFTP connection state
#[derive(Debug, Clone)]
pub enum SftpConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Error(String),
}

/// File transfer progress
#[derive(Clone, Debug)]
pub struct TransferProgress {
    pub filename: String,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    pub is_upload: bool,
    pub started_at: std::time::Instant,
}

impl TransferProgress {
    /// An immediate "transfer is starting" placeholder, seeded the moment a
    /// transfer is kicked off so the progress bar renders at once (0% with a
    /// fresh clock) instead of remaining blank until the first real
    /// `Progress` message arrives from the SFTP task.
    pub fn preparing(filename: impl Into<String>, is_upload: bool) -> Self {
        TransferProgress {
            filename: filename.into(),
            bytes_transferred: 0,
            total_bytes: 0,
            is_upload,
            started_at: std::time::Instant::now(),
        }
    }

    /// Bytes per second based on elapsed time.
    pub fn speed_bps(&self) -> f64 {
        let elapsed = self.started_at.elapsed().as_secs_f64();
        if elapsed > 0.0 {
            (self.bytes_transferred as f64) / elapsed
        } else {
            0.0
        }
    }

    /// Estimated time remaining as "HH:MM:SS" or "MM:SS", or None if unknown.
    pub fn eta_string(&self) -> Option<String> {
        let elapsed = self.started_at.elapsed().as_secs_f64();
        if elapsed > 0.0 && self.bytes_transferred > 0 {
            let bps = (self.bytes_transferred as f64) / elapsed;
            if bps > 0.0 {
                let remaining_bytes = self.total_bytes.saturating_sub(self.bytes_transferred);
                let remaining_secs = (remaining_bytes as f64) / bps;
                return Some(format_duration_hms_from_secs(remaining_secs as u64));
            }
        }
        None
    }
}

/// Validate a server-supplied entry name before it is joined onto a local
/// destination path. Returns `None` for anything that could escape the
/// destination directory: empty, `.`/`..`, or containing a path separator
/// (`/`, `\`) or NUL.
///
/// A hostile (or compromised) SFTP server fully controls these names.
/// `Path::join` replaces the base entirely when handed an absolute path, so
/// an unsanitized name turns a download into an arbitrary-file overwrite.
/// Every download path — drag-drop planning and recursive directory
/// traversal alike — must pass names through this before touching disk.
pub fn safe_download_name(name: &str) -> Option<&str> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0']) {
        None
    } else {
        Some(name)
    }
}

/// Commands sent from the GUI thread to the async SFTP task
pub enum SftpCommand {
    ListDir(String),
    Download {
        remote: String,
        local: String,
    },
    Upload {
        local: String,
        remote: String,
    },
    UploadDir {
        local_dir: String,
        remote_dir: String,
    },
    DownloadDir {
        remote_dir: String,
        local_dir: String,
    },
    /// Like `Download`, but the task acks the result through `done`. Used by
    /// the macOS file-promise drag-out, whose delegate must block until the
    /// file exists locally.
    DownloadSync {
        remote: String,
        local: String,
        done: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    /// Like `DownloadDir`, with a completion ack through `done`.
    DownloadDirSync {
        remote_dir: String,
        local_dir: String,
        done: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    /// Like `Upload`, but the task acks the result through `done`. Used by
    /// the cross-connection copy relay, which must stage→upload strictly in
    /// sequence.
    UploadSync {
        local: String,
        remote: String,
        done: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    /// Like `UploadDir`, with a completion ack through `done`.
    UploadDirSync {
        local_dir: String,
        remote_dir: String,
        done: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    /// Server-to-server copy streamed through the client on THIS connection
    /// (SFTPv3 has no server-side copy primitive). Used for paste onto the
    /// same remote browser.
    CopyRemoteFile {
        from: String,
        to: String,
    },
    /// Recursive `CopyRemoteFile` over a directory tree.
    CopyRemoteDir {
        from: String,
        to: String,
    },
    Rename {
        from: String,
        to: String,
    },
    Delete(String),
    CreateDir(String),
    ReadFile {
        path: String,
    },
    WriteFile {
        path: String,
        data: Vec<u8>,
    },
    /// Like `ListDir`, but acked through `done`. Used by the AI agent runner,
    /// which runs on its own thread and must not consume the GUI-polled
    /// response queue (nor emit editor-bound `DirListing` side effects).
    ListDirSync {
        path: String,
        done: tokio::sync::oneshot::Sender<Result<Vec<SftpEntry>, String>>,
    },
    /// Like `ReadFile`, acked through `done` (AI agent runner).
    ReadFileSync {
        path: String,
        done: tokio::sync::oneshot::Sender<Result<Vec<u8>, String>>,
    },
    /// Like `WriteFile`, acked through `done` (AI agent runner).
    WriteFileSync {
        path: String,
        data: Vec<u8>,
        done: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    Disconnect,
}

/// Responses from the async SFTP task to the GUI thread
pub enum SftpResponse {
    DirListing {
        path: String,
        entries: Vec<SftpEntry>,
    },
    Progress(TransferProgress),
    TransferComplete,
    OperationComplete,
    FileContent {
        path: String,
        data: Vec<u8>,
    },
    FileTooLarge {
        path: String,
        size: u64,
    },
    Error(String),
    Disconnected,
}

#[cfg(test)]
mod tests {
    use super::safe_download_name;

    #[test]
    fn plain_names_pass_through() {
        assert_eq!(safe_download_name("notes.txt"), Some("notes.txt"));
        assert_eq!(safe_download_name(".zshenv"), Some(".zshenv"));
        assert_eq!(safe_download_name("archive.tar.gz"), Some("archive.tar.gz"));
        // Unicode and spaces are fine; only traversal shapes are rejected.
        assert_eq!(safe_download_name("报告 最终.pdf"), Some("报告 最终.pdf"));
    }

    #[test]
    fn traversal_and_separator_names_rejected() {
        assert_eq!(safe_download_name(".."), None);
        assert_eq!(safe_download_name("."), None);
        assert_eq!(safe_download_name(""), None);
        assert_eq!(safe_download_name("../../.zshenv"), None);
        assert_eq!(safe_download_name("a/b"), None);
        // Absolute paths would make Path::join discard the destination dir.
        assert_eq!(safe_download_name("/etc/passwd"), None);
        // Backslash is a separator on Windows; NUL truncates C strings.
        assert_eq!(safe_download_name("a\\b"), None);
        assert_eq!(safe_download_name("a\0b"), None);
    }
}
