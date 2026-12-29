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

/// Which phase the current transfer is in. The UI renders `Reconnecting`
/// distinctly: frozen bar, warning color, attempt counter.
#[derive(Clone, Debug, PartialEq)]
pub enum TransferPhase {
    /// Stat / marker decision work before the first byte moves.
    Preparing,
    /// Bytes are moving.
    Transferring,
    /// The link dropped; the task is backing off and reconnecting.
    Reconnecting { attempt: u32, max_attempts: u32 },
}

/// File transfer progress
#[derive(Clone, Debug)]
pub struct TransferProgress {
    pub filename: String,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    pub is_upload: bool,
    /// Wall clock of the whole job (including reconnect downtime). ETA uses
    /// it so resumed jobs get a conservative (longer) estimate.
    pub started_at: std::time::Instant,
    pub phase: TransferPhase,
    /// Bytes already in place when the current attempt began (the resume
    /// offset). Speed counts only bytes moved during this attempt, so a
    /// resumed transfer does not report an inflated rate.
    pub attempt_base_bytes: u64,
    /// When the current attempt began.
    pub attempt_started_at: std::time::Instant,
}

impl TransferProgress {
    /// An immediate "transfer is starting" placeholder, seeded the moment a
    /// transfer is kicked off so the progress bar renders at once (0% with a
    /// fresh clock) instead of remaining blank until the first real
    /// `Progress` message arrives from the SFTP task.
    pub fn preparing(filename: impl Into<String>, is_upload: bool) -> Self {
        let now = std::time::Instant::now();
        TransferProgress {
            filename: filename.into(),
            bytes_transferred: 0,
            total_bytes: 0,
            is_upload,
            started_at: now,
            phase: TransferPhase::Preparing,
            attempt_base_bytes: 0,
            attempt_started_at: now,
        }
    }

    /// A live transfer snapshot with `bytes` already in place (for a resumed
    /// job this is the resume offset); the attempt clock starts here.
    pub fn transferring(
        filename: impl Into<String>,
        bytes: u64,
        total_bytes: u64,
        is_upload: bool,
    ) -> Self {
        let now = std::time::Instant::now();
        TransferProgress {
            filename: filename.into(),
            bytes_transferred: bytes,
            total_bytes,
            is_upload,
            started_at: now,
            phase: TransferPhase::Transferring,
            attempt_base_bytes: bytes,
            attempt_started_at: now,
        }
    }

    /// Bytes per second moved during the CURRENT attempt. Counting the
    /// already-present resume bytes would inflate the rate after a reconnect.
    pub fn speed_bps(&self) -> f64 {
        let elapsed = self.attempt_started_at.elapsed().as_secs_f64();
        let moved = self
            .bytes_transferred
            .saturating_sub(self.attempt_base_bytes);
        if elapsed > 0.0 {
            (moved as f64) / elapsed
        } else {
            0.0
        }
    }

    /// Estimated time remaining as "HH:MM:SS" or "MM:SS", or None if unknown.
    /// Deliberately uses the overall clock (including reconnect downtime), so
    /// the estimate errs long rather than optimistic after a resume.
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

/// One failed file within a directory transfer summary.
#[derive(Clone, Debug)]
pub struct FailedFile {
    pub path: String,
    pub error: String,
}

/// End-of-directory-transfer tally: what completed, what was skipped because
/// the target already matched, and what failed. `TransferComplete` carries
/// `Some` of these for multi-file jobs; single-file jobs pass `None`.
#[derive(Clone, Debug, Default)]
pub struct TransferSummary {
    pub files_total: usize,
    pub files_done: usize,
    pub files_skipped: usize,
    pub files_failed: usize,
    /// The first failures, capped at `FAILED_FILES_CAP` entries; the rest are
    /// only counted (in `failed_beyond_cap`).
    pub failed: Vec<FailedFile>,
    pub failed_beyond_cap: usize,
    pub cancelled: bool,
}

impl TransferSummary {
    const FAILED_FILES_CAP: usize = 5;

    /// Record a per-file failure; keeps at most `FAILED_FILES_CAP` detail
    /// entries so a hostile-tree walk cannot balloon the message channel.
    pub fn push_failed(&mut self, path: impl Into<String>, error: impl Into<String>) {
        self.files_failed += 1;
        if self.failed.len() < Self::FAILED_FILES_CAP {
            self.failed.push(FailedFile {
                path: path.into(),
                error: error.into(),
            });
        } else {
            self.failed_beyond_cap += 1;
        }
    }
}

/// How a finished transfer ended — the notification-facing projection of the
/// terminal response. `Partial` is a directory job that completed with some
/// per-file failures; `Done` covers everything that finished cleanly
/// (already-present skips included).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferOutcome {
    Done,
    Partial,
    Failed,
}

/// One finished transfer, ready for the job-notification sink. Captured at
/// the instant the terminal response arrives — the live progress snapshot
/// its name/direction/duration come from is cleared right after.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferNotice {
    /// File name for single-file jobs (directory failures echo the job's
    /// own label; directory successes are count-based, see [`Self::dir_files`]).
    pub name: String,
    pub is_upload: bool,
    /// Wall-clock duration of the job. Always `0` for failures: the echoed
    /// job carries no start time, and the error text is the useful part.
    pub secs: u64,
    /// `Some(n)` for a directory job of n files — completion wording is
    /// count-based because the progress slot at completion time names the
    /// last file walked, not the directory.
    pub dir_files: Option<usize>,
    pub outcome: TransferOutcome,
    /// Failure detail (`None` on success); the message surfaces its first line.
    pub error: Option<String>,
}

impl TransferNotice {
    /// From a successful completion. Returns `None` — no notice — when:
    /// - `snapshot` is `None`: the UI's Cancel button cleared the progress
    ///   slot before the response arrived, the only signal separating a
    ///   user-cancelled single-file transfer from a real success;
    /// - the summary says the job was cancelled (directory jobs report it
    ///   there).
    pub fn from_complete(
        snapshot: Option<&TransferProgress>,
        summary: Option<&TransferSummary>,
    ) -> Option<Self> {
        let progress = snapshot?;
        if summary.is_some_and(|s| s.cancelled) {
            return None;
        }
        // `summary` is `Some` exactly for directory jobs (single-file jobs
        // pass `None`), so the count-based wording keys off its presence.
        let (dir_files, outcome) = match summary {
            Some(s) => (
                Some(s.files_total),
                if s.files_failed > 0 {
                    TransferOutcome::Partial
                } else {
                    TransferOutcome::Done
                },
            ),
            None => (None, TransferOutcome::Done),
        };
        Some(Self {
            name: progress.filename.clone(),
            is_upload: progress.is_upload,
            secs: progress.started_at.elapsed().as_secs(),
            dir_files,
            outcome,
            error: None,
        })
    }

    /// From a failed transfer — the terminal response echoes the full job,
    /// which knows its own name and direction.
    pub fn from_failed(job: &TransferJob, error: &str) -> Self {
        Self {
            name: job.display_name().to_string(),
            is_upload: job.is_upload(),
            secs: 0,
            dir_files: None,
            outcome: TransferOutcome::Failed,
            error: Some(error.to_string()),
        }
    }
}

/// A transfer job, self-describing so the task can re-issue it after a
/// reconnect and the UI can offer one-click Resume after retries exhaust.
#[derive(Clone, Debug)]
pub enum TransferJob {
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
    CopyRemoteFile {
        from: String,
        to: String,
    },
    CopyRemoteDir {
        from: String,
        to: String,
    },
}

impl TransferJob {
    /// The file or directory name this job moves (progress / failed-strip label).
    pub fn display_name(&self) -> &str {
        let path = match self {
            TransferJob::Download { remote, .. } => remote,
            TransferJob::Upload { local, .. } => local,
            TransferJob::UploadDir { local_dir, .. } => local_dir,
            TransferJob::DownloadDir { remote_dir, .. } => remote_dir,
            TransferJob::CopyRemoteFile { from, .. } => from,
            TransferJob::CopyRemoteDir { from, .. } => from,
        };
        path.rsplit('/').next().unwrap_or(path)
    }

    /// Whether this job pushes bytes to the server (progress arrow direction).
    pub fn is_upload(&self) -> bool {
        matches!(
            self,
            TransferJob::Upload { .. } | TransferJob::UploadDir { .. }
        )
    }
}

impl From<TransferJob> for SftpCommand {
    fn from(job: TransferJob) -> Self {
        match job {
            TransferJob::Download { remote, local } => SftpCommand::Download { remote, local },
            TransferJob::Upload { local, remote } => SftpCommand::Upload { local, remote },
            TransferJob::UploadDir {
                local_dir,
                remote_dir,
            } => SftpCommand::UploadDir {
                local_dir,
                remote_dir,
            },
            TransferJob::DownloadDir {
                remote_dir,
                local_dir,
            } => SftpCommand::DownloadDir {
                remote_dir,
                local_dir,
            },
            TransferJob::CopyRemoteFile { from, to } => SftpCommand::CopyRemoteFile { from, to },
            TransferJob::CopyRemoteDir { from, to } => SftpCommand::CopyRemoteDir { from, to },
        }
    }
}

/// A transfer that failed for good (retries exhausted or a final error).
/// Held by the browser so the UI can show a failed-strip with one-click
/// Resume; the partial artifacts stay on disk either way.
#[derive(Clone, Debug)]
pub struct FailedTransfer {
    pub job: TransferJob,
    pub error: String,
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

/// Whether a directory entry name is a Portal transfer artifact: the upload
/// part (`.filepart`, WinSCP-style temp name), the local download sidecar
/// (`.portal-partial`), or the local upload sidecar (`.portal-upart`). These
/// are never shown in either panel's listing, regardless of the hidden-files
/// toggle.
pub fn is_transfer_artifact(name: &str) -> bool {
    name.ends_with(".filepart")
        || name.ends_with(".portal-partial")
        || name.ends_with(".portal-upart")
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
    /// A transfer finished. `summary` is `Some` for multi-file (directory)
    /// jobs so the UI can report skipped/failed files; `None` for single-file
    /// transfers.
    TransferComplete {
        summary: Option<TransferSummary>,
    },
    /// A transfer failed for good (retries exhausted, or an unrecoverable
    /// error). The job is echoed back so the UI can offer one-click Resume;
    /// partial artifacts (`.portal-partial` / `.filepart`) stay on disk.
    TransferFailed {
        error: String,
        job: TransferJob,
    },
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
    use super::{TransferJob, TransferPhase, TransferProgress, TransferSummary};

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

    #[test]
    fn summary_push_failed_caps_details_but_counts_all() {
        let mut s = TransferSummary::default();
        for i in 0..8 {
            s.push_failed(format!("/srv/f{i}.bin"), "Permission denied");
        }
        assert_eq!(s.files_failed, 8);
        assert_eq!(s.failed.len(), TransferSummary::FAILED_FILES_CAP);
        assert_eq!(s.failed[0].path, "/srv/f0.bin");
        assert_eq!(s.failed_beyond_cap, 8 - TransferSummary::FAILED_FILES_CAP);
        assert_eq!(s.failed.last().unwrap().path, "/srv/f4.bin");
    }

    #[test]
    fn resume_speed_counts_only_attempt_bytes() {
        // A 1GB job resumed from 500MB: the 500MB already present must not
        // count toward the current attempt's rate.
        let mut p = TransferProgress::transferring("big.bin", 500_000_000, 1_000_000_000, false);
        assert_eq!(p.phase, TransferPhase::Transferring);
        p.bytes_transferred += 1_000_000;
        let elapsed = p.attempt_started_at.elapsed().as_secs_f64();
        // No assertion on the exact rate (wall clock); just that it is
        // bounded by the bytes actually moved this attempt.
        assert!(p.speed_bps() <= 1_000_000 as f64 / elapsed.max(f64::MIN_POSITIVE));
        assert_eq!(
            p.bytes_transferred.saturating_sub(p.attempt_base_bytes),
            1_000_000
        );
    }

    #[test]
    fn preparing_placeholder_uses_preparing_phase() {
        let p = TransferProgress::preparing("x.tar", true);
        assert_eq!(p.phase, TransferPhase::Preparing);
        assert_eq!(p.bytes_transferred, 0);
        assert_eq!(p.attempt_base_bytes, 0);
    }

    #[test]
    fn job_labels_and_direction() {
        let up = TransferJob::Upload {
            local: "/home/me/reports Q4.tar.gz".to_string(),
            remote: "/srv/inbox/reports Q4.tar.gz".to_string(),
        };
        assert_eq!(up.display_name(), "reports Q4.tar.gz");
        assert!(up.is_upload());

        let down = TransferJob::Download {
            remote: "/srv/dump".to_string(),
            local: "/tmp/dump".to_string(),
        };
        assert_eq!(down.display_name(), "dump");
        assert!(!down.is_upload());

        let dir = TransferJob::UploadDir {
            local_dir: "/home/me/photos".to_string(),
            remote_dir: "/srv/photos".to_string(),
        };
        assert_eq!(dir.display_name(), "photos");
        assert!(dir.is_upload());

        let copy = TransferJob::CopyRemoteFile {
            from: "/a/b.txt".to_string(),
            to: "/c/b.txt".to_string(),
        };
        assert_eq!(copy.display_name(), "b.txt");
        assert!(!copy.is_upload());
    }

    /// Transfer notices: what the notification sink learns about a finished
    /// transfer — and the two silence rules (user-cancelled single file,
    /// cancelled directory job).
    mod notice {
        // Two glob hops don't transmit (`notice` → `tests` → `types`),
        // so reach the production module directly.
        use super::super::*;

        #[test]
        fn single_file_completion_carries_name_direction_duration() {
            let p = TransferProgress::preparing("dump.tar", false);
            let n = TransferNotice::from_complete(Some(&p), None).expect("success is a notice");
            assert_eq!(n.name, "dump.tar");
            assert!(!n.is_upload);
            assert_eq!(n.dir_files, None);
            assert_eq!(n.outcome, TransferOutcome::Done);
            assert_eq!(n.error, None);
            assert!(n.secs <= 1, "fresh clock, near-zero duration");
        }

        #[test]
        fn directory_completion_is_count_based() {
            let p = TransferProgress::preparing("last-file-walked.txt", true);
            let mut s = TransferSummary::default();
            s.files_total = 12;
            s.files_done = 12;
            let n = TransferNotice::from_complete(Some(&p), Some(&s)).expect("success");
            // The snapshot's filename is the last file walked, not the dir —
            // the count is what the message must use.
            assert_eq!(n.dir_files, Some(12));
            assert_eq!(n.outcome, TransferOutcome::Done);
        }

        #[test]
        fn directory_with_failures_is_partial() {
            let p = TransferProgress::preparing("x.txt", true);
            let mut s = TransferSummary::default();
            s.files_total = 5;
            s.push_failed("/locked.bin", "permission denied");
            let n = TransferNotice::from_complete(Some(&p), Some(&s)).expect("partial is a notice");
            assert_eq!(n.outcome, TransferOutcome::Partial);
            assert_eq!(n.dir_files, Some(5));
        }

        #[test]
        fn missing_snapshot_suppresses_the_notice() {
            // UI cancel cleared the progress slot before the response
            // arrived: indistinguishable from a cancel, so no notice.
            assert_eq!(TransferNotice::from_complete(None, None), None);
        }

        #[test]
        fn cancelled_directory_suppresses_the_notice() {
            let p = TransferProgress::preparing("x.txt", true);
            let mut s = TransferSummary::default();
            s.files_total = 3;
            s.cancelled = true;
            assert_eq!(TransferNotice::from_complete(Some(&p), Some(&s)), None);
        }

        #[test]
        fn failure_echoes_the_job_label_and_error() {
            let job = TransferJob::Download {
                remote: "/srv/data/dump.tar".to_string(),
                local: "/tmp/dump.tar".to_string(),
            };
            let n = TransferNotice::from_failed(&job, "connection lost");
            assert_eq!(n.name, "dump.tar");
            assert!(!n.is_upload);
            assert_eq!(n.outcome, TransferOutcome::Failed);
            assert_eq!(n.error.as_deref(), Some("connection lost"));
            assert_eq!(n.secs, 0);
        }
    }
}
