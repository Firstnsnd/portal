//! # SFTP Async Task
//!
//! Async SFTP task running on tokio, handling all remote operations.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::config::{DeferredAuth, DeferredProxy};
use crate::sftp::types::{
    is_transfer_artifact, safe_download_name, SftpCommand, SftpEntry, SftpEntryKind, SftpResponse,
    TransferJob, TransferPhase, TransferProgress, TransferSummary,
};
use crate::ssh::AuthPromptBridge;

/// Download-side remote READ chunk. A larger read means fewer stop-and-wait
/// round trips per byte on high-RTT links; a server that caps the response
/// simply short-reads, which the transfer loops already handle. Upload-side
/// buffers intentionally stay at 64 KiB — the pipelining/upload-chunking
/// decision (2026-10-30 rollback) is untouched.
const DOWNLOAD_READ_CHUNK: usize = 256 * 1024;

/// Check if an error string indicates the transport is gone (connection
/// reset, EOF, broken pipe, timeout, ...). Module-level so transfer retry
/// logic and the command loop classify identically. russh-sftp surfaces its
/// per-request timeout as the literal `"Timeout"`, which counts too: once a
/// request times out the link is effectively dead for transfer purposes.
pub(crate) fn is_disconnect_error(e: &str) -> bool {
    let err_lower = e.to_lowercase();
    err_lower.contains("connection")
        || err_lower.contains("closed")
        || err_lower.contains("eof")
        || err_lower.contains("broken pipe")
        || err_lower.contains("reset by peer")
        || err_lower.contains("timed out")
        || err_lower.contains("timeout")
        || err_lower.contains("no route")
}

/// Open an SFTP subsystem channel on an EXISTING, already-authenticated SSH
/// connection (a terminal pane's own session) — no second connection, no
/// re-auth, and a 2FA session stays untouched. The AI agent's remote file
/// store rides this so it targets exactly the host the focused pane is on.
pub(crate) async fn open_agent_sftp(
    handle: &std::sync::Arc<russh::client::Handle<crate::ssh::SshClient>>,
) -> Result<russh_sftp::client::SftpSession, String> {
    let channel = handle
        .channel_open_session()
        .await
        .map_err(|e| format!("Channel open failed: {e}"))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| format!("SFTP subsystem request failed: {e}"))?;
    russh_sftp::client::SftpSession::new(channel.into_stream())
        .await
        .map_err(|e| format!("SFTP session failed: {e}"))
}

/// Serve the AI agent runner's three sync file commands over the channel
/// opened by [`open_agent_sftp`]. Runs until every sender is dropped (the
/// session's slot is cleared when the connection ends), at which point the
/// SFTP channel closes with the connection; a dying connection surfaces as
/// per-command errors, which the runner reports to the model.
pub(crate) async fn agent_sftp_dispatcher(
    sftp: russh_sftp::client::SftpSession,
    mut rx: mpsc::UnboundedReceiver<SftpCommand>,
) {
    while let Some(cmd) = rx.recv().await {
        match cmd {
            SftpCommand::ListDirSync { path, done } => {
                let _ = done.send(list_dir_entries(&sftp, &path).await);
            }
            SftpCommand::ReadFileSync { path, done } => {
                let _ = done.send(read_file_content(&sftp, &path).await);
            }
            SftpCommand::WriteFileSync { path, data, done } => {
                let _ = done.send(write_file_content(&sftp, &path, &data).await.map(|_| ()));
            }
            SftpCommand::Disconnect => {
                let _ = sftp.close().await;
                break;
            }
            _ => {}
        }
    }
}

/// How many times a transfer job may re-establish the transport and re-run
/// after a disconnect, before it gives up and reports `TransferFailed`.
const MAX_RETRY_ATTEMPTS: u32 = 5;

/// Exponential backoff bases (seconds) for reconnect retries, indexed by
/// retry number (1-based). The 5th retry's 30s is the cap.
const BACKOFF_BASE_SECS: [u64; MAX_RETRY_ATTEMPTS as usize] = [2, 4, 8, 16, 30];

/// Upper bound for authentication during recovery reconnects. There is no UI
/// surface for 2FA prompts while a transfer bar is up, so a prompt that
/// would otherwise wait forever must instead exhaust the attempt (the user
/// reconnects from the panel and presses Resume).
const RECOVERY_AUTH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Exponential backoff for retry `attempt` (1-based), ±20% jitter. Pure so
/// the bounds are testable; the caller draws `jitter` from nanosecond clock
/// entropy in [0, 1).
fn backoff_delay(attempt: u32, jitter: f64) -> std::time::Duration {
    let idx = attempt
        .saturating_sub(1) // 1-based retries → 0-based table
        .min(BACKOFF_BASE_SECS.len() as u32 - 1) as usize;
    let base = BACKOFF_BASE_SECS[idx] as f64;
    let factor = 1.0 + (jitter.clamp(0.0, 1.0) * 2.0 - 1.0) * 0.2;
    std::time::Duration::from_secs_f64(base * factor)
}

/// Nanosecond-clock entropy as a jitter source in [0, 1). Good enough to
/// spread reconnect storms; no rand dependency needed.
fn jitter_fraction() -> f64 {
    (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0)
        % 1000) as f64
        / 1000.0
}

/// Whether an error means retrying the reconnect can never succeed: the
/// server rejected the credentials, the user declined a prompt, or the
/// server has no SFTP subsystem (mirrors `agent_sftp_error_is_final`).
fn recovery_error_is_final(err: &str) -> bool {
    let e = err.to_lowercase();
    e.contains("authentication failed")
        || e.contains("authentication cancelled")
        || e.contains("two-factor")
        || e.contains("too many authentication rounds")
        || e.contains("subsystem request failed")
}

/// A live SFTP transport: the SSH connection handle plus the SFTP session
/// riding one of its channels. The handle must stay owned — dropping it
/// tears down the connection the session is using.
struct LiveConnection {
    #[allow(dead_code)]
    handle: russh::client::Handle<crate::ssh::SshClient>,
    sftp: russh_sftp::client::SftpSession,
}

/// Everything needed to (re)establish an SFTP transport, gathered once per
/// task so the recovery loop reconnects with identical parameters.
struct TransportSpec<'a> {
    host: &'a str,
    port: u16,
    username: &'a str,
    auth: &'a crate::config::ResolvedAuth,
    auth_prompt: &'a std::sync::Arc<AuthPromptBridge>,
    host_key_policy: crate::ssh::HostKeyPolicy,
    proxy: Option<&'a crate::config::ResolvedProxy>,
    keepalive_interval: u32,
}

/// Open TCP + authenticate + open the SFTP subsystem channel. Shared by the
/// initial connect and every recovery reconnect. `auth_timeout` is `None`
/// for the initial connect (a 2FA user may take minutes to type an OTP; the
/// bridge cancel and pane close still abort) and bounded during recovery,
/// where no UI surface exists for prompts.
async fn establish_transport(
    spec: &TransportSpec<'_>,
    auth_timeout: Option<std::time::Duration>,
) -> Result<LiveConnection, String> {
    const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

    let keepalive = if spec.keepalive_interval > 0 {
        Some((
            std::time::Duration::from_secs(spec.keepalive_interval as u64),
            3,
        ))
    } else {
        None
    };

    let mut handle = match tokio::time::timeout(
        CONNECT_TIMEOUT,
        crate::ssh::open_ssh_connection(
            spec.host,
            spec.port,
            spec.host_key_policy,
            keepalive,
            // SFTP connections never forward ports.
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            spec.proxy,
        ),
    )
    .await
    {
        Ok(Ok(h)) => h,
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err("Connection timed out".to_string()),
    };

    let authed = match auth_timeout {
        Some(t) => tokio::time::timeout(
            t,
            crate::ssh::authenticate(&mut handle, spec.username, spec.auth, spec.auth_prompt),
        )
        .await
        .map_err(|_| "Authentication timed out during recovery".to_string()),
        None => {
            Ok(
                crate::ssh::authenticate(&mut handle, spec.username, spec.auth, spec.auth_prompt)
                    .await,
            )
        }
    };
    authed??;

    let channel = handle
        .channel_open_session()
        .await
        .map_err(|e| format!("Channel open failed: {}", e))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| format!("SFTP subsystem request failed: {}", e))?;
    let sftp = russh_sftp::client::SftpSession::new(channel.into_stream())
        .await
        .map_err(|e| format!("SFTP session init failed: {}", e))?;

    Ok(LiveConnection { handle, sftp })
}

/// Run one job attempt against the given session. Pure dispatch; the
/// recovery loop decides whether a failure is retried. Single-file jobs
/// yield `None`; directory jobs yield a summary (WP5).
async fn dispatch_job(
    job: &TransferJob,
    sftp: &russh_sftp::client::SftpSession,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<Option<TransferSummary>, String> {
    match job {
        TransferJob::Download { remote, local } => {
            download_file(sftp, remote, local, resp_tx, cancel)
                .await
                .map(|_| None)
        }
        TransferJob::Upload { local, remote } => upload_file(sftp, local, remote, resp_tx, cancel)
            .await
            .map(|_| None),
        TransferJob::UploadDir {
            local_dir,
            remote_dir,
        } => upload_dir(sftp, local_dir, remote_dir, resp_tx, cancel)
            .await
            .map(Some),
        TransferJob::DownloadDir {
            remote_dir,
            local_dir,
        } => download_dir(sftp, remote_dir, local_dir, resp_tx, cancel)
            .await
            .map(Some),
        TransferJob::CopyRemoteFile { from, to } => {
            copy_remote_file(sftp, from, to, resp_tx, cancel)
                .await
                .map(|_| None)
        }
        TransferJob::CopyRemoteDir { from, to } => copy_remote_dir(sftp, from, to, resp_tx, cancel)
            .await
            .map(Some),
    }
}

/// Tell the UI the job is reconnecting: retry `attempt` of `MAX_RETRY_ATTEMPTS`
/// is upcoming. Byte counters are zeroed — the browser merges this phase into
/// its last-known progress snapshot, keeping the frozen bar in place.
fn emit_reconnecting(
    job: &TransferJob,
    attempt: u32,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
) {
    let now = std::time::Instant::now();
    let _ = resp_tx.send(SftpResponse::Progress(TransferProgress {
        filename: job.display_name().to_string(),
        bytes_transferred: 0,
        total_bytes: 0,
        is_upload: job.is_upload(),
        started_at: now,
        phase: TransferPhase::Reconnecting {
            attempt,
            max_attempts: MAX_RETRY_ATTEMPTS,
        },
        attempt_base_bytes: 0,
        attempt_started_at: now,
    }));
}

/// Sleep the backoff window, polling the cancel flag in ≤200ms slices so an
/// impatient user isn't stuck waiting out the full duration. Returns false
/// if cancelled.
async fn sleep_backoff_cancellable(
    delay: std::time::Duration,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> bool {
    let deadline = std::time::Instant::now() + delay;
    loop {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return true;
        }
        tokio::time::sleep((deadline - now).min(std::time::Duration::from_millis(200))).await;
    }
}

/// Run a transfer job, surviving transport drops: on a disconnect-type
/// failure, back off, reconnect (same parameters), and re-run the job — up
/// to `MAX_RETRY_ATTEMPTS` retries, each counted whether the dial or the
/// subsequent dispatch consumed it. Final errors (auth rejected, no SFTP
/// subsystem, plain per-transfer failures) return immediately. A cancel at
/// any point returns `Ok` — the caller emits the usual completion response,
/// and the on-disk artifacts let a later re-issue resume.
async fn run_job_with_recovery(
    job: &TransferJob,
    spec: &TransportSpec<'_>,
    live: &mut LiveConnection,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<Option<TransferSummary>, String> {
    let mut connected = true; // the caller hands us a working transport
    let mut retries_used = 0u32;
    let mut last_err = String::new();

    loop {
        if !connected {
            if retries_used >= MAX_RETRY_ATTEMPTS {
                return Err(last_err);
            }
            retries_used += 1;
            emit_reconnecting(job, retries_used, resp_tx);
            let delay = backoff_delay(retries_used, jitter_fraction());
            if !sleep_backoff_cancellable(delay, cancel).await {
                return Ok(None); // cancelled while waiting out the backoff
            }
            match establish_transport(spec, Some(RECOVERY_AUTH_TIMEOUT)).await {
                Ok(new_live) => {
                    *live = new_live;
                    connected = true;
                }
                Err(e) => {
                    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        return Ok(None);
                    }
                    if recovery_error_is_final(&e) {
                        return Err(e);
                    }
                    last_err = format!("Reconnect failed: {}", e);
                }
            }
        } else {
            let result = dispatch_job(job, &live.sftp, resp_tx, cancel).await;
            if result.is_ok() {
                return result;
            }
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Ok(None); // cancel raced with the failure
            }
            let err = result
                .err()
                .unwrap_or_else(|| "transfer failed".to_string());
            if !is_disconnect_error(&err) || recovery_error_is_final(&err) {
                return Err(err);
            }
            last_err = err;
            connected = false;
        }
    }
}

/// Shared body of the ten transfer command arms: run the job with recovery,
/// ack the sync `done` channel exactly once at the true end (success, cancel,
/// or exhaustion — before anything else), then emit the completion message.
/// Sync callers (file promises, cross-connection relays) block for the whole
/// recovery window; that is disclosed behavior.
async fn run_transfer_arm(
    job: TransferJob,
    spec: &TransportSpec<'_>,
    live: &mut LiveConnection,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    done: Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
) {
    let result = run_job_with_recovery(&job, spec, live, resp_tx, cancel).await;
    if let Some(done) = done {
        // Sync dir jobs report partial success as an error so blocking
        // callers (paste relay) know the queue did not finish clean.
        let ack = match &result {
            Ok(Some(s)) if s.files_failed > 0 => Err(format!(
                "{} of {} file(s) failed",
                s.files_failed, s.files_total
            )),
            _ => result.clone().map(|_| ()),
        };
        let _ = done.send(ack);
    }
    match result {
        Ok(summary) => {
            let _ = resp_tx.send(SftpResponse::TransferComplete { summary });
        }
        Err(error) => {
            let _ = resp_tx.send(SftpResponse::TransferFailed { error, job });
        }
    }
}

/// Variant of sftp_task that navigates to a specific path after connecting (used for auto-reconnect).
#[allow(clippy::too_many_arguments)]
pub async fn sftp_task_with_initial_path(
    host: String,
    port: u16,
    keepalive_interval: u32,
    username: String,
    auth: DeferredAuth,
    cmd_rx: mpsc::UnboundedReceiver<SftpCommand>,
    resp_tx: mpsc::UnboundedSender<SftpResponse>,
    cancel_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    auth_prompt: std::sync::Arc<AuthPromptBridge>,
    host_key_policy: crate::ssh::HostKeyPolicy,
    initial_path: Option<String>,
    proxy: DeferredProxy,
) {
    sftp_task_inner(
        host,
        port,
        keepalive_interval,
        username,
        auth,
        cmd_rx,
        resp_tx,
        cancel_flag,
        auth_prompt,
        host_key_policy,
        initial_path,
        proxy,
    )
    .await
}

/// The async SFTP task running on tokio.
#[allow(clippy::too_many_arguments)]
pub async fn sftp_task(
    host: String,
    port: u16,
    keepalive_interval: u32,
    username: String,
    auth: DeferredAuth,
    cmd_rx: mpsc::UnboundedReceiver<SftpCommand>,
    resp_tx: mpsc::UnboundedSender<SftpResponse>,
    cancel_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    auth_prompt: std::sync::Arc<AuthPromptBridge>,
    host_key_policy: crate::ssh::HostKeyPolicy,
    proxy: DeferredProxy,
) {
    sftp_task_inner(
        host,
        port,
        keepalive_interval,
        username,
        auth,
        cmd_rx,
        resp_tx,
        cancel_flag,
        auth_prompt,
        host_key_policy,
        None,
        proxy,
    )
    .await
}

/// Inner implementation shared by sftp_task and sftp_task_with_initial_path.
#[allow(clippy::too_many_arguments)]
async fn sftp_task_inner(
    host: String,
    port: u16,
    keepalive_interval: u32,
    username: String,
    auth: DeferredAuth,
    mut cmd_rx: mpsc::UnboundedReceiver<SftpCommand>,
    resp_tx: mpsc::UnboundedSender<SftpResponse>,
    cancel_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    auth_prompt: std::sync::Arc<AuthPromptBridge>,
    host_key_policy: crate::ssh::HostKeyPolicy,
    initial_path: Option<String>,
    proxy: DeferredProxy,
) {
    // Secret loads (keychain spawns, key-file reads) run here in the connect
    // task, never on the UI thread.
    let auth = crate::config::resolve_deferred_auth(&auth);
    let proxy = crate::config::resolve_deferred_proxy(&proxy);

    // Helper: check if the user cancelled
    let cancelled = || cancel_flag.load(std::sync::atomic::Ordering::Relaxed);

    let spec = TransportSpec {
        host: &host,
        port,
        username: &username,
        auth: &auth,
        auth_prompt: &auth_prompt,
        host_key_policy,
        proxy: proxy.as_ref(),
        keepalive_interval,
    };

    // 1. Transport + auth + SFTP channel. Auth is deliberately NOT wrapped
    // in a timeout: a 2FA user may take minutes to type an OTP. The bridge's
    // cancel (pane closed / user cancel) and the cancel_flag still abort.
    let mut live = match establish_transport(&spec, None).await {
        Ok(l) => l,
        Err(e) => {
            if !cancelled() {
                let _ = resp_tx.send(SftpResponse::Error(e));
            }
            return;
        }
    };
    if cancelled() {
        return;
    }

    // 4. Resolve initial path (reconnect path or home directory)
    let start_path = if let Some(ref path) = initial_path {
        // Reconnecting: try the previous path, fall back to home
        match live.sftp.canonicalize(path).await {
            Ok(p) => p,
            Err(_) => live
                .sftp
                .canonicalize(".")
                .await
                .unwrap_or_else(|_| "/".into()),
        }
    } else {
        live.sftp
            .canonicalize(".")
            .await
            .unwrap_or_else(|_| "/".into())
    };

    // List the initial directory
    if let Err(e) = list_dir(&live.sftp, &start_path, &resp_tx).await {
        if !cancelled() {
            let _ = resp_tx.send(SftpResponse::Error(e));
        }
        return;
    }

    // 5. Command loop
    loop {
        match cmd_rx.recv().await {
            None => {
                // Command channel closed - connection dropped
                let _ = resp_tx.send(SftpResponse::Disconnected);
                break;
            }
            Some(SftpCommand::ListDir(path)) => {
                const OP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
                // Absolute paths skip the realpath round trip: every listing
                // used to pay one extra network RTT to canonicalize a path
                // the UI/agent already produced as absolute. Relative paths
                // (".", "~") still canonicalize. A broken symlink fails
                // realpath anyway, so the fallback path is unchanged.
                let canonical = if path.starts_with('/') {
                    path.clone()
                } else {
                    match tokio::time::timeout(OP_TIMEOUT, live.sftp.canonicalize(&path)).await {
                        Ok(Ok(p)) => p,
                        Ok(Err(_)) => path.clone(),
                        Err(_) => {
                            // Timeout — connection is likely dead
                            let _ = resp_tx.send(SftpResponse::Disconnected);
                            break;
                        }
                    }
                };
                match tokio::time::timeout(OP_TIMEOUT, list_dir(&live.sftp, &canonical, &resp_tx))
                    .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        if is_disconnect_error(&e) {
                            let _ = resp_tx.send(SftpResponse::Disconnected);
                            break;
                        }
                        let _ = resp_tx.send(SftpResponse::Error(e));
                    }
                    Err(_) => {
                        let _ = resp_tx.send(SftpResponse::Disconnected);
                        break;
                    }
                }
            }
            Some(SftpCommand::Download { remote, local }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                run_transfer_arm(
                    TransferJob::Download { remote, local },
                    &spec,
                    &mut live,
                    &resp_tx,
                    &cancel_flag,
                    None,
                )
                .await;
            }
            Some(SftpCommand::Upload { local, remote }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                run_transfer_arm(
                    TransferJob::Upload { local, remote },
                    &spec,
                    &mut live,
                    &resp_tx,
                    &cancel_flag,
                    None,
                )
                .await;
            }
            Some(SftpCommand::UploadDir {
                local_dir,
                remote_dir,
            }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                run_transfer_arm(
                    TransferJob::UploadDir {
                        local_dir,
                        remote_dir,
                    },
                    &spec,
                    &mut live,
                    &resp_tx,
                    &cancel_flag,
                    None,
                )
                .await;
            }
            Some(SftpCommand::DownloadDir {
                remote_dir,
                local_dir,
            }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                run_transfer_arm(
                    TransferJob::DownloadDir {
                        remote_dir,
                        local_dir,
                    },
                    &spec,
                    &mut live,
                    &resp_tx,
                    &cancel_flag,
                    None,
                )
                .await;
            }
            Some(SftpCommand::DownloadSync {
                remote,
                local,
                done,
            }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                run_transfer_arm(
                    TransferJob::Download { remote, local },
                    &spec,
                    &mut live,
                    &resp_tx,
                    &cancel_flag,
                    Some(done),
                )
                .await;
            }
            Some(SftpCommand::DownloadDirSync {
                remote_dir,
                local_dir,
                done,
            }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                run_transfer_arm(
                    TransferJob::DownloadDir {
                        remote_dir,
                        local_dir,
                    },
                    &spec,
                    &mut live,
                    &resp_tx,
                    &cancel_flag,
                    Some(done),
                )
                .await;
            }
            Some(SftpCommand::UploadSync {
                local,
                remote,
                done,
            }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                run_transfer_arm(
                    TransferJob::Upload { local, remote },
                    &spec,
                    &mut live,
                    &resp_tx,
                    &cancel_flag,
                    Some(done),
                )
                .await;
            }
            Some(SftpCommand::UploadDirSync {
                local_dir,
                remote_dir,
                done,
            }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                run_transfer_arm(
                    TransferJob::UploadDir {
                        local_dir,
                        remote_dir,
                    },
                    &spec,
                    &mut live,
                    &resp_tx,
                    &cancel_flag,
                    Some(done),
                )
                .await;
            }
            Some(SftpCommand::CopyRemoteFile { from, to }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                run_transfer_arm(
                    TransferJob::CopyRemoteFile { from, to },
                    &spec,
                    &mut live,
                    &resp_tx,
                    &cancel_flag,
                    None,
                )
                .await;
            }
            Some(SftpCommand::CopyRemoteDir { from, to }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                run_transfer_arm(
                    TransferJob::CopyRemoteDir { from, to },
                    &spec,
                    &mut live,
                    &resp_tx,
                    &cancel_flag,
                    None,
                )
                .await;
            }
            Some(SftpCommand::Rename { from, to }) => match live.sftp.rename(&from, &to).await {
                Ok(_) => {
                    let _ = resp_tx.send(SftpResponse::OperationComplete);
                }
                Err(e) => {
                    let err_msg = format!("Rename failed: {}", e);
                    if is_disconnect_error(&err_msg) {
                        let _ = resp_tx.send(SftpResponse::Disconnected);
                        break;
                    }
                    let _ = resp_tx.send(SftpResponse::Error(err_msg));
                }
            },
            Some(SftpCommand::Delete(path)) => match live.sftp.metadata(&path).await {
                Ok(meta) => {
                    let is_dir = meta.permissions.is_some_and(|p| (p & 0o170000) == 0o040000);
                    let result = if is_dir {
                        remove_dir_recursive(&live.sftp, &path).await
                    } else {
                        live.sftp
                            .remove_file(&path)
                            .await
                            .map_err(|e| format!("Delete failed: {}", e))
                    };
                    match result {
                        Ok(_) => {
                            let _ = resp_tx.send(SftpResponse::OperationComplete);
                        }
                        Err(e) => {
                            if is_disconnect_error(&e) {
                                let _ = resp_tx.send(SftpResponse::Disconnected);
                                break;
                            }
                            let _ = resp_tx.send(SftpResponse::Error(e));
                        }
                    }
                }
                Err(e) => {
                    let err_msg = format!("Cannot stat: {}", e);
                    if is_disconnect_error(&err_msg) {
                        let _ = resp_tx.send(SftpResponse::Disconnected);
                        break;
                    }
                    let _ = resp_tx.send(SftpResponse::Error(err_msg));
                }
            },
            Some(SftpCommand::CreateDir(path)) => match live.sftp.create_dir(&path).await {
                Ok(_) => {
                    let _ = resp_tx.send(SftpResponse::OperationComplete);
                }
                Err(e) => {
                    let err_msg = format!("Create dir failed: {}", e);
                    if is_disconnect_error(&err_msg) {
                        let _ = resp_tx.send(SftpResponse::Disconnected);
                        break;
                    }
                    let _ = resp_tx.send(SftpResponse::Error(err_msg));
                }
            },
            Some(SftpCommand::ReadFile { path }) => {
                match read_file_content(&live.sftp, &path).await {
                    Ok(data) => {
                        let _ = resp_tx.send(SftpResponse::FileContent { path, data });
                    }
                    Err(e) if e.starts_with("TOO_LARGE:") => {
                        let size: u64 = e.trim_start_matches("TOO_LARGE:").parse().unwrap_or(0);
                        let _ = resp_tx.send(SftpResponse::FileTooLarge { path, size });
                    }
                    Err(e) => {
                        if is_disconnect_error(&e) {
                            let _ = resp_tx.send(SftpResponse::Disconnected);
                            break;
                        }
                        let _ = resp_tx.send(SftpResponse::Error(e));
                    }
                }
            }
            Some(SftpCommand::WriteFile { path, data }) => {
                match write_file_content(&live.sftp, &path, &data).await {
                    Ok(_) => {
                        let _ = resp_tx.send(SftpResponse::OperationComplete);
                    }
                    Err(e) => {
                        if is_disconnect_error(&e) {
                            let _ = resp_tx.send(SftpResponse::Disconnected);
                            break;
                        }
                        let _ = resp_tx.send(SftpResponse::Error(e));
                    }
                }
            }
            // ── Sync (oneshot-acked) variants for the AI agent runner ────
            // These bypass the GUI-polled response queue entirely; results
            // go straight back to the waiting thread. Ack through `done`
            // BEFORE any loop break, like DownloadSync.
            Some(SftpCommand::ListDirSync { path, done }) => {
                let result = list_dir_entries(&live.sftp, &path).await;
                let fatal = matches!(&result, Err(e) if is_disconnect_error(e));
                let _ = done.send(result);
                if fatal {
                    let _ = resp_tx.send(SftpResponse::Disconnected);
                    break;
                }
            }
            Some(SftpCommand::ReadFileSync { path, done }) => {
                let result = read_file_content(&live.sftp, &path).await;
                let fatal = matches!(&result, Err(e) if is_disconnect_error(e));
                let _ = done.send(result);
                if fatal {
                    let _ = resp_tx.send(SftpResponse::Disconnected);
                    break;
                }
            }
            Some(SftpCommand::WriteFileSync { path, data, done }) => {
                let result = write_file_content(&live.sftp, &path, &data)
                    .await
                    .map(|_| ());
                let fatal = matches!(&result, Err(e) if is_disconnect_error(e));
                let _ = done.send(result);
                if fatal {
                    let _ = resp_tx.send(SftpResponse::Disconnected);
                    break;
                }
            }
            Some(SftpCommand::Disconnect) => {
                let _ = live.sftp.close().await;
                let _ = resp_tx.send(SftpResponse::Disconnected);
                break;
            }
        }
    }
}

/// Read a remote directory's entries (no GUI side effects).
async fn list_dir_entries(
    sftp: &russh_sftp::client::SftpSession,
    path: &str,
) -> Result<Vec<SftpEntry>, String> {
    let read_dir = sftp
        .read_dir(path)
        .await
        .map_err(|e| format!("Failed to list directory: {}", e))?;

    let entries: Vec<SftpEntry> = read_dir
        .filter_map(|entry| {
            let name = entry.file_name();
            // In-flight upload parts (.filepart) are never user-visible.
            if is_transfer_artifact(&name) {
                return None;
            }
            let meta = entry.metadata();
            let ft = entry.file_type();
            let kind = match ft {
                russh_sftp::protocol::FileType::Dir => SftpEntryKind::Directory,
                russh_sftp::protocol::FileType::Symlink => SftpEntryKind::Symlink,
                russh_sftp::protocol::FileType::File => SftpEntryKind::File,
                russh_sftp::protocol::FileType::Other => SftpEntryKind::Other,
            };
            Some(SftpEntry {
                name,
                kind,
                size: meta.size,
                permissions: meta.permissions,
                modified: meta.mtime.map(|secs| {
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs as u64)
                }),
            })
        })
        .collect();

    // Sort: directories first (alphabetical), then files (alphabetical).
    // Decorate-sort-undecorate: the case-folded key is computed once per
    // entry instead of two heap Strings per comparison (O(n log n)
    // comparisons churned tens of MB of allocations on 10k-entry listings).
    let mut decorated: Vec<(SftpEntry, (u8, String))> = entries
        .into_iter()
        .map(|e| {
            let key = (
                u8::from(e.kind != SftpEntryKind::Directory),
                e.name.to_lowercase(),
            );
            (e, key)
        })
        .collect();
    decorated.sort_by(|a, b| a.1.cmp(&b.1));
    let entries: Vec<SftpEntry> = decorated.into_iter().map(|(e, _)| e).collect();
    Ok(entries)
}

/// List a remote directory and send the result.
async fn list_dir(
    sftp: &russh_sftp::client::SftpSession,
    path: &str,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
) -> Result<(), String> {
    let entries = list_dir_entries(sftp, path).await?;
    let _ = resp_tx.send(SftpResponse::DirListing {
        path: path.to_string(),
        entries,
    });
    Ok(())
}

/// Recursively remove a remote directory.
async fn remove_dir_recursive(
    sftp: &russh_sftp::client::SftpSession,
    path: &str,
) -> Result<(), String> {
    let entries = sftp
        .read_dir(path)
        .await
        .map_err(|e| format!("Cannot read dir for delete: {}", e))?;

    for entry in entries {
        let name = entry.file_name();
        if name == "." || name == ".." {
            continue;
        }
        let child = format!("{}/{}", path.trim_end_matches('/'), name);
        let ft = entry.file_type();
        if ft == russh_sftp::protocol::FileType::Dir {
            Box::pin(remove_dir_recursive(sftp, &child)).await?;
        } else {
            sftp.remove_file(&child)
                .await
                .map_err(|e| format!("Delete file failed: {}", e))?;
        }
    }

    sftp.remove_dir(path)
        .await
        .map_err(|e| format!("Remove dir failed: {}", e))?;
    Ok(())
}

// NOTE: The remaining helper functions (download_file, upload_file, upload_dir, download_dir,
// read_file_content, write_file_content, local_dir_total_size, remote_dir_total_size,
// upload_dir_inner, upload_file_for_dir, download_dir_inner, download_file_for_dir)
// are kept in the original session.rs file for now. They can be extracted in a future refactoring.

/// Identity of a partially downloaded file, persisted next to it as
/// `<local>.portal-partial`. Resume requires a matching marker: a leftover
/// local file whose source differs restarts from scratch instead of merging
/// mismatched bytes into a corrupt file.
#[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
struct PartialDownloadMarker {
    remote_path: String,
    remote_size: u64,
}

/// Decide where a download should start given the local partial and its
/// (optional) sidecar marker. Resume only when the partial is genuinely
/// shorter than the source AND the marker names the same source and size;
/// every other case restarts from scratch.
fn resume_start_offset(
    existing_len: u64,
    total_bytes: u64,
    marker: Option<&PartialDownloadMarker>,
    remote_path: &str,
) -> u64 {
    match marker {
        Some(m)
            if existing_len < total_bytes
                && m.remote_path == remote_path
                && m.remote_size == total_bytes =>
        {
            existing_len
        }
        _ => 0,
    }
}

/// Remote temp name for an in-flight upload (WinSCP-style identity shield):
/// the destination never sees a half-written file under its final name.
const UPLOAD_PART_SUFFIX: &str = ".filepart";

/// Local sidecar recording which remote part + local source a resumed upload
/// belongs to (mirror of the download-side `.portal-partial` marker).
const UPLOAD_MARKER_SUFFIX: &str = ".portal-upart";

/// Identity of an in-flight upload, persisted next to the local source as
/// `<local>.portal-upart`. Resume requires all three fields to match; any
/// mismatch (source edited, different destination) restarts from scratch
/// instead of mixing bytes from different versions into the part file.
#[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
struct UploadPartialMarker {
    remote_path: String,
    local_size: u64,
    local_mtime_ns: u64,
}

/// How to treat an existing remote `.filepart` before writing.
#[derive(Debug, PartialEq)]
enum UploadResumeAction {
    /// No usable part: open the part truncated and write from byte 0.
    StartFresh,
    /// The part is a verified prefix of this source: continue at the offset.
    ResumeFrom(u64),
    /// The part already holds the whole source (the previous run died between
    /// the final write and the rename): skip the copy, go straight to finalize.
    FinalizeOnly,
}

/// Decide how to treat an existing remote `<final>.filepart` given the
/// current local source identity. Identity = size + mtime (mtime identity is
/// a disclosed approximation, not a content hash); the marker's three fields
/// must all match, and `part_size == local_size` alone is not proof of
/// identity without it.
fn upload_resume_decision(
    part_size: Option<u64>,
    marker: Option<&UploadPartialMarker>,
    remote_path: &str,
    local_size: u64,
    local_mtime_ns: u64,
) -> UploadResumeAction {
    let matches_source = |m: &UploadPartialMarker| {
        m.remote_path == remote_path
            && m.local_size == local_size
            && m.local_mtime_ns == local_mtime_ns
    };
    match (part_size, marker) {
        (Some(part), Some(m)) if matches_source(m) && part == local_size => {
            UploadResumeAction::FinalizeOnly
        }
        (Some(part), Some(m)) if matches_source(m) && part > 0 && part < local_size => {
            UploadResumeAction::ResumeFrom(part)
        }
        // part > local_size, part == 0, missing marker, or any mismatch.
        _ => UploadResumeAction::StartFresh,
    }
}

/// Directory-mode skip rule: the target already holds a file of the same
/// size → assume it is this file from a completed earlier pass and skip it.
/// Size equality only (SFTPv3 mtimes are second-granular; local mtimes shift
/// on copy). Unknown sizes never skip. Single-file commands never use this —
/// they resume or finalize instead.
fn dir_skip_decision(source_size: Option<u64>, target_size: Option<u64>) -> bool {
    matches!((source_size, target_size), (Some(src), Some(dst)) if src == dst)
}

/// Download a remote file to local disk with progress reporting.
/// Supports resume: a cancelled or failed attempt leaves the partial file
/// plus a matching `.portal-partial` marker; re-issuing the same download
/// continues from where it left off. A partial without a marker (or with one
/// that names a different source/size) is discarded and the transfer
/// restarts. Completion clears the marker.
pub async fn download_file(
    sftp: &russh_sftp::client::SftpSession,
    remote_path: &str,
    local_path: &str,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), String> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

    let filename = remote_path
        .rsplit('/')
        .next()
        .unwrap_or(remote_path)
        .to_string();

    let meta = sftp
        .metadata(remote_path)
        .await
        .map_err(|e| format!("Cannot stat file: {}", e))?;
    let total_bytes = meta.size.unwrap_or(0);

    let mut remote_file = sftp
        .open(remote_path)
        .await
        .map_err(|e| format!("Cannot open remote file: {}", e))?;

    // Resume is only safe for a partial that actually belongs to THIS source.
    // A leftover local file of the same name (older download, different
    // content) must not be treated as a partial — that would merge mismatched
    // bytes into a silently corrupt file. The `.portal-partial` sidecar
    // written when the transfer starts records the source identity; resume
    // requires it to match, anything else restarts from scratch.
    let marker_path = format!("{}.portal-partial", local_path);
    let existing_len = tokio::fs::metadata(&local_path)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    let marker: Option<PartialDownloadMarker> = tokio::fs::read_to_string(&marker_path)
        .await
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    let start_offset = resume_start_offset(existing_len, total_bytes, marker.as_ref(), remote_path);
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create(true).read(true);
    if start_offset == 0 {
        options.truncate(true);
    }
    let mut local_file = options
        .open(&local_path)
        .await
        .map_err(|e| format!("Cannot open local file: {}", e))?;

    if start_offset > 0 && start_offset < total_bytes {
        // Resume: seek both files to resume position
        local_file
            .seek(std::io::SeekFrom::Start(start_offset))
            .await
            .map_err(|e| format!("Cannot seek local file: {}", e))?;
        remote_file
            .seek(std::io::SeekFrom::Start(start_offset))
            .await
            .map_err(|e| format!("Cannot seek remote file: {}", e))?;
    }

    // Record the source identity so a later interrupted attempt can resume.
    // Cleared on completion; a cancel or error leaves it behind.
    let identity = PartialDownloadMarker {
        remote_path: remote_path.to_string(),
        remote_size: total_bytes,
    };
    if let Ok(json) = serde_json::to_string(&identity) {
        let _ = tokio::fs::write(&marker_path, json).await;
    }

    let mut progress =
        TransferProgress::transferring(filename.clone(), start_offset, total_bytes, false);

    // Emit an immediate zero-byte progress so the UI bar appears at once,
    // instead of waiting for the first 100ms-throttled update.
    let _ = resp_tx.send(SftpResponse::Progress(progress.clone()));

    let mut buffer = vec![0u8; DOWNLOAD_READ_CHUNK];
    let mut last_progress_time = std::time::Instant::now();

    loop {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
        }

        let n = remote_file
            .read(&mut buffer)
            .await
            .map_err(|e| format!("Read error: {}", e))?;

        if n == 0 {
            break;
        }

        local_file
            .write_all(&buffer[..n])
            .await
            .map_err(|e| format!("Write error: {}", e))?;

        progress.bytes_transferred += n as u64;

        let now = std::time::Instant::now();
        if now.duration_since(last_progress_time).as_millis() >= 100 {
            let _ = resp_tx.send(SftpResponse::Progress(progress.clone()));
            last_progress_time = now;
        }
    }

    // Natural completion: flush the data to disk before dropping the marker,
    // so the marker is never removed for bytes still in the page cache (a
    // crash right after would otherwise leave a corrupt "complete" file).
    if let Err(e) = local_file.sync_all().await {
        log::warn!("Could not fsync downloaded file {}: {}", local_path, e);
    }
    let _ = tokio::fs::remove_file(&marker_path).await;
    let _ = resp_tx.send(SftpResponse::Progress(progress));
    Ok(())
}

/// Upload a local file to a remote path with progress reporting.
///
/// Identity shielding: bytes go to `<final>.filepart` (never the final name),
/// and on completion the part is fsynced, closed, then renamed over the
/// destination. A cancelled or failed attempt leaves the part plus a matching
/// `.portal-upart` marker; re-issuing the same upload resumes from where it
/// left off (explicit seek — no reliance on server-side append semantics),
/// finalizes without recopying if the part already holds everything, or
/// restarts when identity no longer matches.
pub async fn upload_file(
    sftp: &russh_sftp::client::SftpSession,
    local_path: &str,
    remote_path: &str,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), String> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

    let filename = std::path::Path::new(local_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(local_path)
        .to_string();

    let local_meta = tokio::fs::metadata(local_path)
        .await
        .map_err(|e| format!("Cannot stat local file: {}", e))?;
    let total_bytes = local_meta.len();
    let local_mtime_ns = local_meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);

    let part_path = format!("{}{}", remote_path, UPLOAD_PART_SUFFIX);
    let marker_path = format!("{}{}", local_path, UPLOAD_MARKER_SUFFIX);

    // Existing part + marker decide how this attempt starts.
    let part_size = sftp.metadata(&part_path).await.ok().and_then(|m| m.size);
    let marker: Option<UploadPartialMarker> = tokio::fs::read_to_string(&marker_path)
        .await
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    let start_offset = match upload_resume_decision(
        part_size,
        marker.as_ref(),
        remote_path,
        total_bytes,
        local_mtime_ns,
    ) {
        UploadResumeAction::StartFresh => 0,
        UploadResumeAction::ResumeFrom(offset) => offset,
        UploadResumeAction::FinalizeOnly => {
            return finalize_upload(sftp, &part_path, remote_path, &marker_path).await;
        }
    };

    // Resume reopens WITHOUT TRUNC and seeks both sides past the existing
    // prefix. Deliberately NOT OpenFlags::APPEND — OpenSSH's sftp-server
    // ignores SSH_FXF_APPEND, so the writes would land at the client-side
    // offsets (0, 64K, …) and overwrite the prefix. An explicit seek sends
    // the right offset with every write, on every server.
    let open_flags = if start_offset > 0 {
        russh_sftp::protocol::OpenFlags::WRITE | russh_sftp::protocol::OpenFlags::CREATE
    } else {
        russh_sftp::protocol::OpenFlags::WRITE
            | russh_sftp::protocol::OpenFlags::CREATE
            | russh_sftp::protocol::OpenFlags::TRUNCATE
    };
    let mut remote_file = sftp
        .open_with_flags(&part_path, open_flags)
        .await
        .map_err(|e| format!("Cannot open remote part file: {}", e))?;

    let mut local_file = tokio::fs::File::open(local_path)
        .await
        .map_err(|e| format!("Cannot open local file: {}", e))?;

    if start_offset > 0 {
        remote_file
            .seek(std::io::SeekFrom::Start(start_offset))
            .await
            .map_err(|e| format!("Cannot seek remote file: {}", e))?;
        local_file
            .seek(std::io::SeekFrom::Start(start_offset))
            .await
            .map_err(|e| format!("Cannot seek local file: {}", e))?;
    }

    // Record the source identity so a later interrupted attempt can resume.
    // Cleared on finalize; a cancel or error leaves it behind.
    let identity = UploadPartialMarker {
        remote_path: remote_path.to_string(),
        local_size: total_bytes,
        local_mtime_ns,
    };
    if let Ok(json) = serde_json::to_string(&identity) {
        let _ = tokio::fs::write(&marker_path, json).await;
    }

    let mut progress =
        TransferProgress::transferring(filename.clone(), start_offset, total_bytes, true);

    // Emit an immediate zero-byte progress so the UI bar appears at once.
    let _ = resp_tx.send(SftpResponse::Progress(progress.clone()));

    // 64 KiB stop-and-wait — the pipelining decision (2026-10-30) stands.
    let mut buffer = vec![0u8; 65536];
    let mut last_progress_time = std::time::Instant::now();

    loop {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
        }

        let n = local_file
            .read(&mut buffer)
            .await
            .map_err(|e| format!("Read error: {}", e))?;

        if n == 0 {
            break;
        }

        remote_file
            .write_all(&buffer[..n])
            .await
            .map_err(|e| format!("Write error: {}", e))?;

        progress.bytes_transferred += n as u64;

        let now = std::time::Instant::now();
        if now.duration_since(last_progress_time).as_millis() >= 100 {
            let _ = resp_tx.send(SftpResponse::Progress(progress.clone()));
            last_progress_time = now;
        }
    }

    // All bytes written: flush to the server (fsync@openssh.com; safely Ok on
    // servers without it) and close deterministically BEFORE the destination
    // is touched, so the rename only ever promotes a complete part.
    remote_file
        .sync_all()
        .await
        .map_err(|e| format!("Flush failed: {}", e))?;
    remote_file
        .shutdown()
        .await
        .map_err(|e| format!("Close failed: {}", e))?;
    drop(remote_file);

    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Ok(());
    }

    finalize_upload(sftp, &part_path, remote_path, &marker_path).await?;
    let _ = resp_tx.send(SftpResponse::Progress(progress));
    Ok(())
}

/// Promote a finished `.filepart` to its final name and clear the local
/// marker. russh-sftp 2.1.1 exposes only plain SSH_FXP_RENAME (fails if the
/// target exists); its posix-rename extension is not reachable from the
/// high-level session, so remove-then-rename is deliberate — there is a
/// ~1-RTT window where the destination is absent (disclosed).
async fn finalize_upload(
    sftp: &russh_sftp::client::SftpSession,
    part_path: &str,
    remote_path: &str,
    marker_path: &str,
) -> Result<(), String> {
    // Drop an existing destination first. `.ok()` on the remove is only fine
    // when the target is genuinely gone afterwards; a permission problem must
    // stop the rename instead of leaving a confusing "target exists" error.
    if sftp.remove_file(remote_path).await.is_err() && sftp.metadata(remote_path).await.is_ok() {
        return Err(format!(
            "Cannot replace existing destination: {}",
            remote_path
        ));
    }
    sftp.rename(part_path, remote_path)
        .await
        .map_err(|e| format!("Cannot finalize upload: {}", e))?;
    let _ = tokio::fs::remove_file(marker_path).await;
    Ok(())
}

/// Upload an entire local directory recursively.
/// Create a remote directory, tolerating one that already exists (a resumed
/// directory upload re-walks the tree and the first pass's dirs are there).
async fn create_dir_ok_if_exists(
    sftp: &russh_sftp::client::SftpSession,
    path: &str,
) -> Result<(), String> {
    match sftp.create_dir(path).await {
        Ok(()) => Ok(()),
        Err(e) => match sftp.metadata(path).await {
            // Same is-dir bit test as the Delete command arm.
            Ok(meta) if meta.permissions.is_some_and(|p| (p & 0o170000) == 0o040000) => Ok(()),
            _ => Err(format!("Failed to create remote dir: {}", e)),
        },
    }
}

/// Walk helper shared by the directory transfer loops: how to finish the
/// summary before returning it.
fn finish_summary(mut summary: TransferSummary) -> TransferSummary {
    summary.files_total = summary.files_done + summary.files_skipped + summary.files_failed;
    summary
}

/// Upload an entire local directory recursively. Resumable: completed files
/// (target size equals source size) are skipped, in-flight files continue
/// through the `.filepart` part protocol, and per-file failures are collected
/// into the summary instead of aborting the walk. Disconnect-type errors
/// propagate to the job layer, which reconnects and re-walks.
pub async fn upload_dir(
    sftp: &russh_sftp::client::SftpSession,
    local_dir: &str,
    remote_dir: &str,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<TransferSummary, String> {
    create_dir_ok_if_exists(sftp, remote_dir).await?;
    Box::pin(upload_dir_inner(
        sftp, local_dir, remote_dir, resp_tx, cancel,
    ))
    .await
}

async fn upload_dir_inner(
    sftp: &russh_sftp::client::SftpSession,
    local_dir: &str,
    remote_dir: &str,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<TransferSummary, String> {
    let mut summary = TransferSummary::default();
    let mut entries = tokio::fs::read_dir(local_dir)
        .await
        .map_err(|e| format!("Cannot read local dir: {}", e))?;

    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| format!("Cannot read dir entry: {}", e))?
    {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            summary.cancelled = true;
            return Ok(finish_summary(summary));
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let local_path = format!("{}/{}", local_dir.trim_end_matches('/'), &name);
        let remote_path = format!("{}/{}", remote_dir.trim_end_matches('/'), &name);

        let ft = entry
            .file_type()
            .await
            .map_err(|e| format!("Cannot get file type: {}", e))?;

        if ft.is_dir() {
            if let Err(e) = create_dir_ok_if_exists(sftp, &remote_path).await {
                // A failed mkdir poisons the whole subtree; record it once and
                // move on rather than failing every descendant file.
                summary.push_failed(format!("{remote_path}/"), e);
                continue;
            }
            let sub = Box::pin(upload_dir_inner(
                sftp,
                &local_path,
                &remote_path,
                resp_tx,
                cancel,
            ))
            .await?;
            summary.files_done += sub.files_done;
            summary.files_skipped += sub.files_skipped;
            summary.files_failed += sub.files_failed;
            summary.failed.extend(sub.failed);
            summary.failed_beyond_cap += sub.failed_beyond_cap;
            summary.cancelled |= sub.cancelled;
        } else {
            let source_size = entry.metadata().await.ok().map(|m| m.len());
            let target_size = sftp.metadata(&remote_path).await.ok().and_then(|m| m.size);
            if dir_skip_decision(source_size, target_size) {
                summary.files_skipped += 1;
                continue;
            }
            match upload_file(sftp, &local_path, &remote_path, resp_tx, cancel).await {
                Ok(()) => summary.files_done += 1,
                Err(e) => {
                    if is_disconnect_error(&e) {
                        return Err(e);
                    }
                    summary.push_failed(remote_path, e);
                }
            }
        }
    }

    Ok(finish_summary(summary))
}

/// Download an entire remote directory recursively. Resumable: completed
/// files (local target size equals source size) are skipped, in-flight files
/// continue through the `.portal-partial` marker, and per-file failures are
/// collected into the summary instead of aborting the walk. Disconnect-type
/// errors propagate to the job layer, which reconnects and re-walks.
pub async fn download_dir(
    sftp: &russh_sftp::client::SftpSession,
    remote_dir: &str,
    local_dir: &str,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<TransferSummary, String> {
    tokio::fs::create_dir_all(local_dir)
        .await
        .map_err(|e| format!("Failed to create local dir: {}", e))?;

    download_dir_inner(sftp, remote_dir, local_dir, resp_tx, cancel).await
}

async fn download_dir_inner(
    sftp: &russh_sftp::client::SftpSession,
    remote_dir: &str,
    local_dir: &str,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<TransferSummary, String> {
    let mut summary = TransferSummary::default();
    let entries = sftp
        .read_dir(remote_dir)
        .await
        .map_err(|e| format!("Cannot read remote dir: {}", e))?;

    for entry in entries {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            summary.cancelled = true;
            return Ok(finish_summary(summary));
        }
        let name = entry.file_name();
        // Server-controlled name: refuse anything that could escape the local
        // destination directory before it reaches the filesystem.
        let Some(name) = safe_download_name(&name) else {
            log::warn!("download_dir: skipping entry with unsafe name");
            continue;
        };

        let remote_path = format!("{}/{}", remote_dir.trim_end_matches('/'), name);
        let local_path = format!("{}/{}", local_dir.trim_end_matches('/'), name);

        let ft = entry.file_type();
        if ft == russh_sftp::protocol::FileType::Dir {
            if let Err(e) = tokio::fs::create_dir_all(&local_path).await {
                summary.push_failed(
                    format!("{local_path}/"),
                    format!("Failed to create local dir: {}", e),
                );
                continue;
            }
            let sub = Box::pin(download_dir_inner(
                sftp,
                &remote_path,
                &local_path,
                resp_tx,
                cancel,
            ))
            .await?;
            summary.files_done += sub.files_done;
            summary.files_skipped += sub.files_skipped;
            summary.files_failed += sub.files_failed;
            summary.failed.extend(sub.failed);
            summary.failed_beyond_cap += sub.failed_beyond_cap;
            summary.cancelled |= sub.cancelled;
        } else {
            let source_size = entry.metadata().size;
            let target_size = tokio::fs::metadata(&local_path).await.ok().map(|m| m.len());
            if dir_skip_decision(source_size, target_size) {
                summary.files_skipped += 1;
                continue;
            }
            match download_file(sftp, &remote_path, &local_path, resp_tx, cancel).await {
                Ok(()) => summary.files_done += 1,
                Err(e) => {
                    if is_disconnect_error(&e) {
                        return Err(e);
                    }
                    summary.push_failed(remote_path, e);
                }
            }
        }
    }

    Ok(finish_summary(summary))
}

/// Copy a remote file to another remote path on the SAME connection,
/// streamed through the client in chunks (SFTPv3 has no server-side copy
/// primitive). Progress is reported with `is_upload: true` — the destination
/// side is the one being written.
pub async fn copy_remote_file(
    sftp: &russh_sftp::client::SftpSession,
    from: &str,
    to: &str,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let meta = sftp
        .metadata(from)
        .await
        .map_err(|e| format!("Cannot stat source file: {}", e))?;
    let total_bytes = meta.size.unwrap_or(0);

    let mut src = sftp
        .open(from)
        .await
        .map_err(|e| format!("Cannot open source file: {}", e))?;

    // Overwrite semantics match upload: drop an existing destination first.
    sftp.remove_file(to).await.ok();
    let mut dst = sftp
        .create(to)
        .await
        .map_err(|e| format!("Cannot create destination file: {}", e))?;

    let mut progress =
        TransferProgress::transferring(to.rsplit('/').next().unwrap_or(to), 0, total_bytes, true);
    // Immediate zero-byte progress so the bar appears before the first read.
    let _ = resp_tx.send(SftpResponse::Progress(progress.clone()));

    let mut buffer = vec![0u8; 65536];
    let mut last_progress_time = std::time::Instant::now();

    loop {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
        }

        let n = src
            .read(&mut buffer)
            .await
            .map_err(|e| format!("Read error: {}", e))?;

        if n == 0 {
            break;
        }

        dst.write_all(&buffer[..n])
            .await
            .map_err(|e| format!("Write error: {}", e))?;

        progress.bytes_transferred += n as u64;

        let now = std::time::Instant::now();
        if now.duration_since(last_progress_time).as_millis() >= 100 {
            let _ = resp_tx.send(SftpResponse::Progress(progress.clone()));
            last_progress_time = now;
        }
    }

    let _ = resp_tx.send(SftpResponse::Progress(progress));
    Ok(())
}

/// Copy a remote directory tree to another remote path on the SAME
/// connection, recursively streaming every file through the client.
/// Same-connection copies keep truncate semantics (no upload-style identity
/// risk); completed files are skipped by size and per-file failures are
/// collected into the summary.
pub async fn copy_remote_dir(
    sftp: &russh_sftp::client::SftpSession,
    from_dir: &str,
    to_dir: &str,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<TransferSummary, String> {
    create_dir_ok_if_exists(sftp, to_dir).await?;

    Box::pin(copy_remote_dir_inner(
        sftp, from_dir, to_dir, resp_tx, cancel,
    ))
    .await
}

async fn copy_remote_dir_inner(
    sftp: &russh_sftp::client::SftpSession,
    from_dir: &str,
    to_dir: &str,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<TransferSummary, String> {
    let mut summary = TransferSummary::default();
    let entries = sftp
        .read_dir(from_dir)
        .await
        .map_err(|e| format!("Cannot read source dir: {}", e))?;

    for entry in entries {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            summary.cancelled = true;
            return Ok(finish_summary(summary));
        }
        // `.`/`..` and hostile names are rejected the same way downloads are.
        let name = entry.file_name();
        let Some(name) = safe_download_name(&name) else {
            log::warn!("copy_remote_dir: skipping entry with unsafe name");
            continue;
        };

        let from_path = format!("{}/{}", from_dir.trim_end_matches('/'), name);
        let to_path = format!("{}/{}", to_dir.trim_end_matches('/'), name);

        let ft = entry.file_type();
        if ft == russh_sftp::protocol::FileType::Dir {
            if let Err(e) = create_dir_ok_if_exists(sftp, &to_path).await {
                summary.push_failed(format!("{to_path}/"), e);
                continue;
            }
            let sub = Box::pin(copy_remote_dir_inner(
                sftp, &from_path, &to_path, resp_tx, cancel,
            ))
            .await?;
            summary.files_done += sub.files_done;
            summary.files_skipped += sub.files_skipped;
            summary.files_failed += sub.files_failed;
            summary.failed.extend(sub.failed);
            summary.failed_beyond_cap += sub.failed_beyond_cap;
            summary.cancelled |= sub.cancelled;
        } else {
            let source_size = entry.metadata().size;
            let target_size = sftp.metadata(&to_path).await.ok().and_then(|m| m.size);
            if dir_skip_decision(source_size, target_size) {
                summary.files_skipped += 1;
                continue;
            }
            match copy_remote_file(sftp, &from_path, &to_path, resp_tx, cancel).await {
                Ok(()) => summary.files_done += 1,
                Err(e) => {
                    if is_disconnect_error(&e) {
                        return Err(e);
                    }
                    summary.push_failed(to_path, e);
                }
            }
        }
    }

    Ok(finish_summary(summary))
}

/// Read a remote file's content for the editor (≤10MB).
async fn read_file_content(
    sftp: &russh_sftp::client::SftpSession,
    path: &str,
) -> Result<Vec<u8>, String> {
    let meta = sftp
        .metadata(path)
        .await
        .map_err(|e| format!("Cannot stat file: {}", e))?;
    let size = meta.size.unwrap_or(0);

    if size > 10 * 1024 * 1024 {
        return Err(format!("TOO_LARGE:{}", size));
    }

    let mut file = sftp
        .open(path)
        .await
        .map_err(|e| format!("Cannot open file: {}", e))?;

    let mut buffer = Vec::with_capacity(size as usize);
    file.read_to_end(&mut buffer)
        .await
        .map_err(|e| format!("Read error: {}", e))?;

    Ok(buffer)
}

/// Write content to a remote file from the editor.
async fn write_file_content(
    sftp: &russh_sftp::client::SftpSession,
    path: &str,
    data: &[u8],
) -> Result<(), String> {
    let mut file = sftp
        .create(path)
        .await
        .map_err(|e| format!("Cannot create file: {}", e))?;

    file.write_all(data)
        .await
        .map_err(|e| format!("Write error: {}", e))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker(path: &str, size: u64) -> PartialDownloadMarker {
        PartialDownloadMarker {
            remote_path: path.to_string(),
            remote_size: size,
        }
    }

    #[test]
    fn resume_continues_from_a_matching_partial() {
        assert_eq!(
            resume_start_offset(
                500,
                1000,
                Some(&marker("/srv/data.tar", 1000)),
                "/srv/data.tar",
            ),
            500
        );
    }

    #[test]
    fn restarts_without_a_marker() {
        // The pre-marker behaviour: any local file of the same name counted as
        // a partial. Without the sidecar there is no proof of identity, so a
        // restart is the only safe choice.
        assert_eq!(resume_start_offset(500, 1000, None, "/srv/data.tar"), 0);
    }

    #[test]
    fn restarts_when_the_marker_names_a_different_source() {
        // Same name, different remote file: resuming would merge mismatched
        // bytes into a corrupt file.
        assert_eq!(
            resume_start_offset(
                500,
                1000,
                Some(&marker("/srv/other.tar", 1000)),
                "/srv/data.tar",
            ),
            0
        );
    }

    #[test]
    fn restarts_when_the_source_size_changed() {
        // The remote file was replaced between attempts; the partial no
        // longer corresponds to it.
        assert_eq!(
            resume_start_offset(
                500,
                1200,
                Some(&marker("/srv/data.tar", 1000)),
                "/srv/data.tar",
            ),
            0
        );
    }

    #[test]
    fn complete_or_oversized_local_files_restart() {
        let m = marker("/srv/data.tar", 1000);
        // Already at full size: nothing to resume, rewrite cleanly.
        assert_eq!(
            resume_start_offset(1000, 1000, Some(&m), "/srv/data.tar"),
            0
        );
        // Stale longer file: truncate and start over.
        assert_eq!(
            resume_start_offset(1200, 1000, Some(&m), "/srv/data.tar"),
            0
        );
    }

    #[test]
    fn marker_roundtrips_through_json() {
        let m = marker("/srv/data.tar", 1000);
        let json = serde_json::to_string(&m).unwrap();
        let back: PartialDownloadMarker = serde_json::from_str(&json).unwrap();
        assert_eq!(back, m);
    }

    #[test]
    fn classifies_transport_losses_as_disconnects() {
        for msg in [
            "Connection reset by peer",
            "channel closed",
            "sendto: Broken pipe (os error 32)",
            "EOF while reading a packet",
            "disconnect (no route to host)",
            "read request timed out",
        ] {
            assert!(is_disconnect_error(msg), "should match: {msg}");
        }
    }

    #[test]
    fn classifies_russh_sftp_literal_timeout() {
        // russh-sftp's per-request timeout surfaces the bare string "Timeout";
        // the pre-WP1 classifier ("timed out" only) missed it, so a dead link
        // read as an ordinary operation error and no recovery could start.
        assert!(is_disconnect_error("Timeout"));
        assert!(is_disconnect_error("timeout waiting for response"));
    }

    #[test]
    fn ordinary_failures_are_not_disconnects() {
        for msg in [
            "No such file or directory",
            "Permission denied",
            "SFTP session init failed: bad subsystem",
        ] {
            assert!(!is_disconnect_error(msg), "should not match: {msg}");
        }
    }

    fn up_marker(path: &str, size: u64, mtime: u64) -> UploadPartialMarker {
        UploadPartialMarker {
            remote_path: path.to_string(),
            local_size: size,
            local_mtime_ns: mtime,
        }
    }

    const UP_PATH: &str = "/srv/data.tar";
    const UP_SIZE: u64 = 1000;
    const UP_MTIME: u64 = 1_700_000_000_000_000_000;

    #[test]
    fn upload_resumes_from_a_verified_prefix() {
        let m = up_marker(UP_PATH, UP_SIZE, UP_MTIME);
        assert_eq!(
            upload_resume_decision(Some(400), Some(&m), UP_PATH, UP_SIZE, UP_MTIME),
            UploadResumeAction::ResumeFrom(400)
        );
    }

    #[test]
    fn upload_finalizes_when_the_part_holds_everything() {
        // Crash window between the final write and the rename: the part is
        // complete, skip straight to finalize.
        let m = up_marker(UP_PATH, UP_SIZE, UP_MTIME);
        assert_eq!(
            upload_resume_decision(Some(1000), Some(&m), UP_PATH, UP_SIZE, UP_MTIME),
            UploadResumeAction::FinalizeOnly
        );
        // Empty source, empty part: same finalize path.
        let empty = up_marker(UP_PATH, 0, UP_MTIME);
        assert_eq!(
            upload_resume_decision(Some(0), Some(&empty), UP_PATH, 0, UP_MTIME),
            UploadResumeAction::FinalizeOnly
        );
    }

    #[test]
    fn upload_starts_fresh_without_a_part_or_marker() {
        let m = up_marker(UP_PATH, UP_SIZE, UP_MTIME);
        assert_eq!(
            upload_resume_decision(None, Some(&m), UP_PATH, UP_SIZE, UP_MTIME),
            UploadResumeAction::StartFresh
        );
        assert_eq!(
            upload_resume_decision(Some(400), None, UP_PATH, UP_SIZE, UP_MTIME),
            UploadResumeAction::StartFresh
        );
    }

    #[test]
    fn upload_zero_length_part_restarts() {
        // A truncated-to-zero part carries no verified bytes.
        let m = up_marker(UP_PATH, UP_SIZE, UP_MTIME);
        assert_eq!(
            upload_resume_decision(Some(0), Some(&m), UP_PATH, UP_SIZE, UP_MTIME),
            UploadResumeAction::StartFresh
        );
    }

    #[test]
    fn upload_oversized_part_restarts() {
        let m = up_marker(UP_PATH, UP_SIZE, UP_MTIME);
        assert_eq!(
            upload_resume_decision(Some(1200), Some(&m), UP_PATH, UP_SIZE, UP_MTIME),
            UploadResumeAction::StartFresh
        );
    }

    #[test]
    fn upload_marker_field_mismatches_restart() {
        let m = up_marker(UP_PATH, UP_SIZE, UP_MTIME);
        // Different destination.
        assert_eq!(
            upload_resume_decision(Some(400), Some(&m), "/srv/other.tar", UP_SIZE, UP_MTIME),
            UploadResumeAction::StartFresh
        );
        // Local source was edited (size changed).
        assert_eq!(
            upload_resume_decision(Some(400), Some(&m), UP_PATH, 2000, UP_MTIME),
            UploadResumeAction::StartFresh
        );
        // Local source was rewritten in place (mtime changed).
        assert_eq!(
            upload_resume_decision(Some(400), Some(&m), UP_PATH, UP_SIZE, UP_MTIME + 1),
            UploadResumeAction::StartFresh
        );
    }

    #[test]
    fn upload_marker_roundtrips_through_json() {
        let m = up_marker(UP_PATH, UP_SIZE, UP_MTIME);
        let json = serde_json::to_string(&m).unwrap();
        let back: UploadPartialMarker = serde_json::from_str(&json).unwrap();
        assert_eq!(back, m);
    }

    #[test]
    fn artifact_suffixes_are_filtered() {
        for name in [
            "data.tar.filepart",
            "data.tar.portal-partial",
            "data.tar.portal-upart",
        ] {
            assert!(is_transfer_artifact(name), "should filter: {name}");
        }
        for name in ["data.tar", "filepart", "partial.filepartx", "notes.txt"] {
            assert!(!is_transfer_artifact(name), "should keep: {name}");
        }
    }

    #[test]
    fn backoff_bases_are_exponential() {
        // Nominal (jitter = 0.5 → no offset): 2/4/8/16/30.
        for (attempt, expected) in [(1u32, 2u64), (2, 4), (3, 8), (4, 16), (5, 30)] {
            assert_eq!(
                backoff_delay(attempt, 0.5),
                std::time::Duration::from_secs(expected)
            );
        }
    }

    #[test]
    fn backoff_jitter_stays_within_twenty_percent() {
        for attempt in 1u32..=5 {
            for jitter in [0.0f64, 0.5, 1.0] {
                let d = backoff_delay(attempt, jitter);
                let base = BACKOFF_BASE_SECS[(attempt - 1) as usize] as f64;
                let secs = d.as_secs_f64();
                assert!(
                    secs >= base * 0.8 - f64::EPSILON && secs <= base * 1.2 + f64::EPSILON,
                    "attempt {attempt} jitter {jitter}: {secs}s out of ±20% of {base}s"
                );
            }
        }
    }

    #[test]
    fn backoff_caps_at_the_last_base() {
        // Attempts beyond the table reuse the 30s cap, never grow unbounded.
        let d = backoff_delay(99, 0.5);
        assert_eq!(d, std::time::Duration::from_secs(30));
    }

    #[test]
    fn jitter_fraction_is_bounded() {
        // Statistical smoke: the entropy source must stay in [0, 1).
        for _ in 0..100 {
            let j = jitter_fraction();
            assert!((0.0..1.0).contains(&j), "jitter {j} out of range");
        }
    }

    #[test]
    fn recovery_final_errors_are_recognized() {
        for msg in [
            "Authentication failed",
            "Authentication cancelled",
            "Server requires interactive two-factor authentication; open a terminal session to connect",
            "Too many authentication rounds",
            "SFTP subsystem request failed: SSH_FX_OP_UNSUPPORTED",
            "Reconnect failed: Authentication failed",
        ] {
            assert!(recovery_error_is_final(msg), "should be final: {msg}");
        }
    }

    #[test]
    fn transient_recovery_errors_are_not_final() {
        for msg in [
            "Connection timed out",
            "Channel open failed: MaxSessions reached",
            "SFTP session init failed: Timeout",
            "Reconnect failed: Connection timed out",
        ] {
            assert!(!recovery_error_is_final(msg), "should retry: {msg}");
        }
    }

    #[test]
    fn dir_mode_skips_only_on_matching_sizes() {
        assert!(dir_skip_decision(Some(500), Some(500)));
        // Size mismatch, missing source, missing target: transfer.
        assert!(!dir_skip_decision(Some(500), Some(400)));
        assert!(!dir_skip_decision(Some(500), None));
        assert!(!dir_skip_decision(None, Some(500)));
        // Both unknown: no proof of completion → transfer.
        assert!(!dir_skip_decision(None, None));
        // Zero-byte files match by the same rule.
        assert!(dir_skip_decision(Some(0), Some(0)));
    }
}
