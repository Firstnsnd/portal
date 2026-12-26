//! # SFTP Async Task
//!
//! Async SFTP task running on tokio, handling all remote operations.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::config::{DeferredAuth, DeferredProxy};
use crate::sftp::types::{
    safe_download_name, SftpCommand, SftpEntry, SftpEntryKind, SftpResponse, TransferProgress,
};
use crate::ssh::AuthPromptBridge;

/// Download-side remote READ chunk. A larger read means fewer stop-and-wait
/// round trips per byte on high-RTT links; a server that caps the response
/// simply short-reads, which the transfer loops already handle. Upload-side
/// buffers intentionally stay at 64 KiB — the pipelining/upload-chunking
/// decision (2026-10-30 rollback) is untouched.
const DOWNLOAD_READ_CHUNK: usize = 256 * 1024;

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

/// Variant of sftp_task that navigates to a specific path after connecting (used for auto-reconnect).
#[allow(clippy::too_many_arguments)]
pub async fn sftp_task_with_initial_path(
    host: String,
    port: u16,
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
    const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

    // Secret loads (keychain spawns, key-file reads) run here in the connect
    // task, never on the UI thread.
    let auth = crate::config::resolve_deferred_auth(&auth);
    let proxy = crate::config::resolve_deferred_proxy(&proxy);

    // Helper: check if the user cancelled
    let cancelled = || cancel_flag.load(std::sync::atomic::Ordering::Relaxed);

    // Helper: check if error indicates connection loss
    let is_disconnect_error = |e: &str| {
        let err_lower = e.to_lowercase();
        err_lower.contains("connection")
            || err_lower.contains("closed")
            || err_lower.contains("eof")
            || err_lower.contains("broken pipe")
            || err_lower.contains("reset by peer")
            || err_lower.contains("timed out")
            || err_lower.contains("no route")
    };

    // 1a. Transport only, with timeout.
    let mut handle = match tokio::time::timeout(
        CONNECT_TIMEOUT,
        crate::ssh::open_ssh_connection(
            &host,
            port,
            host_key_policy,
            Some((std::time::Duration::from_secs(15), 30)),
            // SFTP connections never forward ports.
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            proxy.as_ref(),
        ),
    )
    .await
    {
        Ok(Ok(h)) => h,
        Ok(Err(e)) => {
            if !cancelled() {
                let _ = resp_tx.send(SftpResponse::Error(e));
            }
            return;
        }
        Err(_) => {
            if !cancelled() {
                let _ = resp_tx.send(SftpResponse::Error("Connection timed out".to_string()));
            }
            return;
        }
    };

    // 1b. Authenticate — deliberately NOT wrapped in CONNECT_TIMEOUT:
    // a 2FA user may take minutes to type an OTP. The bridge's cancel
    // (pane closed / user cancel) and the cancel_flag still abort.
    if let Err(e) = crate::ssh::authenticate(&mut handle, &username, &auth, &auth_prompt).await {
        if !cancelled() {
            let _ = resp_tx.send(SftpResponse::Error(e));
        }
        return;
    }
    if cancelled() {
        return;
    }

    // 2. Open a session channel and request SFTP subsystem
    let channel = match handle.channel_open_session().await {
        Ok(ch) => ch,
        Err(e) => {
            if !cancelled() {
                let _ = resp_tx.send(SftpResponse::Error(format!("Channel open failed: {}", e)));
            }
            return;
        }
    };
    if cancelled() {
        return;
    }

    if let Err(e) = channel.request_subsystem(true, "sftp").await {
        if !cancelled() {
            let _ = resp_tx.send(SftpResponse::Error(format!(
                "SFTP subsystem request failed: {}",
                e
            )));
        }
        return;
    }
    if cancelled() {
        return;
    }

    // 3. Create SFTP session from channel stream
    let sftp = match russh_sftp::client::SftpSession::new(channel.into_stream()).await {
        Ok(s) => s,
        Err(e) => {
            if !cancelled() {
                let _ = resp_tx.send(SftpResponse::Error(format!(
                    "SFTP session init failed: {}",
                    e
                )));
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
        match sftp.canonicalize(path).await {
            Ok(p) => p,
            Err(_) => sftp.canonicalize(".").await.unwrap_or_else(|_| "/".into()),
        }
    } else {
        sftp.canonicalize(".").await.unwrap_or_else(|_| "/".into())
    };

    // List the initial directory
    if let Err(e) = list_dir(&sftp, &start_path, &resp_tx).await {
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
                    match tokio::time::timeout(OP_TIMEOUT, sftp.canonicalize(&path)).await {
                        Ok(Ok(p)) => p,
                        Ok(Err(_)) => path.clone(),
                        Err(_) => {
                            // Timeout — connection is likely dead
                            let _ = resp_tx.send(SftpResponse::Disconnected);
                            break;
                        }
                    }
                };
                match tokio::time::timeout(OP_TIMEOUT, list_dir(&sftp, &canonical, &resp_tx)).await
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
                if let Err(e) = download_file(&sftp, &remote, &local, &resp_tx, &cancel_flag).await
                {
                    if !cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                        if is_disconnect_error(&e) {
                            let _ = resp_tx.send(SftpResponse::Disconnected);
                            break;
                        }
                        let _ = resp_tx.send(SftpResponse::Error(e));
                    }
                }
                let _ = resp_tx.send(SftpResponse::TransferComplete);
            }
            Some(SftpCommand::Upload { local, remote }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                if let Err(e) = upload_file(&sftp, &local, &remote, &resp_tx, &cancel_flag).await {
                    if !cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                        if is_disconnect_error(&e) {
                            let _ = resp_tx.send(SftpResponse::Disconnected);
                            break;
                        }
                        let _ = resp_tx.send(SftpResponse::Error(e));
                    }
                }
                let _ = resp_tx.send(SftpResponse::TransferComplete);
            }
            Some(SftpCommand::UploadDir {
                local_dir,
                remote_dir,
            }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                if let Err(e) =
                    upload_dir(&sftp, &local_dir, &remote_dir, &resp_tx, &cancel_flag).await
                {
                    if !cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                        if is_disconnect_error(&e) {
                            let _ = resp_tx.send(SftpResponse::Disconnected);
                            break;
                        }
                        let _ = resp_tx.send(SftpResponse::Error(e));
                    }
                }
                let _ = resp_tx.send(SftpResponse::TransferComplete);
            }
            Some(SftpCommand::DownloadDir {
                remote_dir,
                local_dir,
            }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                if let Err(e) =
                    download_dir(&sftp, &remote_dir, &local_dir, &resp_tx, &cancel_flag).await
                {
                    if !cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                        if is_disconnect_error(&e) {
                            let _ = resp_tx.send(SftpResponse::Disconnected);
                            break;
                        }
                        let _ = resp_tx.send(SftpResponse::Error(e));
                    }
                }
                let _ = resp_tx.send(SftpResponse::TransferComplete);
            }
            Some(SftpCommand::DownloadSync {
                remote,
                local,
                done,
            }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                let mut fatal = false;
                let result =
                    match download_file(&sftp, &remote, &local, &resp_tx, &cancel_flag).await {
                        Ok(()) => Ok(()),
                        Err(e) => {
                            if !cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                                if is_disconnect_error(&e) {
                                    fatal = true;
                                } else {
                                    let _ = resp_tx.send(SftpResponse::Error(e.clone()));
                                }
                            }
                            Err(e)
                        }
                    };
                // Ack before any loop break so the blocked promise delegate wakes.
                let _ = done.send(result);
                if fatal {
                    let _ = resp_tx.send(SftpResponse::Disconnected);
                    break;
                }
                let _ = resp_tx.send(SftpResponse::TransferComplete);
            }
            Some(SftpCommand::DownloadDirSync {
                remote_dir,
                local_dir,
                done,
            }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                let mut fatal = false;
                let result = match download_dir(
                    &sftp,
                    &remote_dir,
                    &local_dir,
                    &resp_tx,
                    &cancel_flag,
                )
                .await
                {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        if !cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                            if is_disconnect_error(&e) {
                                fatal = true;
                            } else {
                                let _ = resp_tx.send(SftpResponse::Error(e.clone()));
                            }
                        }
                        Err(e)
                    }
                };
                let _ = done.send(result);
                if fatal {
                    let _ = resp_tx.send(SftpResponse::Disconnected);
                    break;
                }
                let _ = resp_tx.send(SftpResponse::TransferComplete);
            }
            Some(SftpCommand::UploadSync {
                local,
                remote,
                done,
            }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                let mut fatal = false;
                let result = match upload_file(&sftp, &local, &remote, &resp_tx, &cancel_flag).await
                {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        if !cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                            if is_disconnect_error(&e) {
                                fatal = true;
                            } else {
                                let _ = resp_tx.send(SftpResponse::Error(e.clone()));
                            }
                        }
                        Err(e)
                    }
                };
                // Ack before any loop break so the blocked relay thread wakes.
                let _ = done.send(result);
                if fatal {
                    let _ = resp_tx.send(SftpResponse::Disconnected);
                    break;
                }
                let _ = resp_tx.send(SftpResponse::TransferComplete);
            }
            Some(SftpCommand::UploadDirSync {
                local_dir,
                remote_dir,
                done,
            }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                let mut fatal = false;
                let result = match upload_dir(
                    &sftp,
                    &local_dir,
                    &remote_dir,
                    &resp_tx,
                    &cancel_flag,
                )
                .await
                {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        if !cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                            if is_disconnect_error(&e) {
                                fatal = true;
                            } else {
                                let _ = resp_tx.send(SftpResponse::Error(e.clone()));
                            }
                        }
                        Err(e)
                    }
                };
                let _ = done.send(result);
                if fatal {
                    let _ = resp_tx.send(SftpResponse::Disconnected);
                    break;
                }
                let _ = resp_tx.send(SftpResponse::TransferComplete);
            }
            Some(SftpCommand::CopyRemoteFile { from, to }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                if let Err(e) = copy_remote_file(&sftp, &from, &to, &resp_tx, &cancel_flag).await {
                    if !cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                        if is_disconnect_error(&e) {
                            let _ = resp_tx.send(SftpResponse::Disconnected);
                            break;
                        }
                        let _ = resp_tx.send(SftpResponse::Error(e));
                    }
                }
                let _ = resp_tx.send(SftpResponse::TransferComplete);
            }
            Some(SftpCommand::CopyRemoteDir { from, to }) => {
                cancel_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                if let Err(e) = copy_remote_dir(&sftp, &from, &to, &resp_tx, &cancel_flag).await {
                    if !cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                        if is_disconnect_error(&e) {
                            let _ = resp_tx.send(SftpResponse::Disconnected);
                            break;
                        }
                        let _ = resp_tx.send(SftpResponse::Error(e));
                    }
                }
                let _ = resp_tx.send(SftpResponse::TransferComplete);
            }
            Some(SftpCommand::Rename { from, to }) => match sftp.rename(&from, &to).await {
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
            Some(SftpCommand::Delete(path)) => match sftp.metadata(&path).await {
                Ok(meta) => {
                    let is_dir = meta.permissions.is_some_and(|p| (p & 0o170000) == 0o040000);
                    let result = if is_dir {
                        remove_dir_recursive(&sftp, &path).await
                    } else {
                        sftp.remove_file(&path)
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
            Some(SftpCommand::CreateDir(path)) => match sftp.create_dir(&path).await {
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
            Some(SftpCommand::ReadFile { path }) => match read_file_content(&sftp, &path).await {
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
            },
            Some(SftpCommand::WriteFile { path, data }) => {
                match write_file_content(&sftp, &path, &data).await {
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
                let result = list_dir_entries(&sftp, &path).await;
                let fatal = matches!(&result, Err(e) if is_disconnect_error(e));
                let _ = done.send(result);
                if fatal {
                    let _ = resp_tx.send(SftpResponse::Disconnected);
                    break;
                }
            }
            Some(SftpCommand::ReadFileSync { path, done }) => {
                let result = read_file_content(&sftp, &path).await;
                let fatal = matches!(&result, Err(e) if is_disconnect_error(e));
                let _ = done.send(result);
                if fatal {
                    let _ = resp_tx.send(SftpResponse::Disconnected);
                    break;
                }
            }
            Some(SftpCommand::WriteFileSync { path, data, done }) => {
                let result = write_file_content(&sftp, &path, &data).await.map(|_| ());
                let fatal = matches!(&result, Err(e) if is_disconnect_error(e));
                let _ = done.send(result);
                if fatal {
                    let _ = resp_tx.send(SftpResponse::Disconnected);
                    break;
                }
            }
            Some(SftpCommand::Disconnect) => {
                let _ = sftp.close().await;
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
        .map(|entry| {
            let meta = entry.metadata();
            let ft = entry.file_type();
            let kind = match ft {
                russh_sftp::protocol::FileType::Dir => SftpEntryKind::Directory,
                russh_sftp::protocol::FileType::Symlink => SftpEntryKind::Symlink,
                russh_sftp::protocol::FileType::File => SftpEntryKind::File,
                russh_sftp::protocol::FileType::Other => SftpEntryKind::Other,
            };
            SftpEntry {
                name: entry.file_name(),
                kind,
                size: meta.size,
                permissions: meta.permissions,
                modified: meta.mtime.map(|secs| {
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs as u64)
                }),
            }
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

    let mut progress = TransferProgress {
        filename: filename.clone(),
        bytes_transferred: start_offset,
        total_bytes,
        is_upload: false,
        started_at: std::time::Instant::now(),
    };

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

    // Natural completion: the partial marker has served its purpose.
    let _ = tokio::fs::remove_file(&marker_path).await;
    let _ = resp_tx.send(SftpResponse::Progress(progress));
    Ok(())
}

/// Upload a local file to a remote path with progress reporting.
/// Supports resume: if the remote file exists and is smaller than the local
/// file, the transfer continues past the remote prefix (explicit seek — no
/// reliance on server-side append semantics). Cancelled and failed uploads
/// therefore resume from where they left off when re-issued; matching sizes
/// restart from scratch.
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

    let mut local_file = tokio::fs::File::open(local_path)
        .await
        .map_err(|e| format!("Cannot open local file: {}", e))?;

    let (mut remote_file, start_offset) = match sftp.metadata(remote_path).await {
        Ok(remote_meta) => {
            let remote_size = remote_meta.size.unwrap_or(0);
            if remote_size > 0 && remote_size < total_bytes {
                // Resume: reopen without TRUNC and seek both sides past the
                // existing prefix. Deliberately NOT OpenFlags::APPEND —
                // OpenSSH's sftp-server ignores SSH_FXF_APPEND, so the writes
                // would land at the client-side offsets (0, 64K, …) and
                // overwrite the remote prefix. An explicit seek sends the
                // right offset with every write, on every server.
                let mut remote_file = sftp
                    .open_with_flags(
                        remote_path,
                        russh_sftp::protocol::OpenFlags::WRITE
                            | russh_sftp::protocol::OpenFlags::CREATE,
                    )
                    .await
                    .map_err(|e| format!("Cannot open remote file for resume: {}", e))?;
                remote_file
                    .seek(std::io::SeekFrom::Start(remote_size))
                    .await
                    .map_err(|e| format!("Cannot seek remote file: {}", e))?;

                local_file
                    .seek(std::io::SeekFrom::Start(remote_size))
                    .await
                    .map_err(|e| format!("Cannot seek local file: {}", e))?;

                (remote_file, remote_size)
            } else {
                sftp.remove_file(remote_path).await.ok();
                let new_file = sftp
                    .create(remote_path)
                    .await
                    .map_err(|e| format!("Cannot create remote file: {}", e))?;
                (new_file, 0)
            }
        }
        Err(_) => {
            let new_file = sftp
                .create(remote_path)
                .await
                .map_err(|e| format!("Cannot create remote file: {}", e))?;
            (new_file, 0)
        }
    };

    let mut progress = TransferProgress {
        filename: filename.clone(),
        bytes_transferred: start_offset,
        total_bytes,
        is_upload: true,
        started_at: std::time::Instant::now(),
    };

    // Emit an immediate zero-byte progress so the UI bar appears at once.
    let _ = resp_tx.send(SftpResponse::Progress(progress.clone()));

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

    let _ = resp_tx.send(SftpResponse::Progress(progress));
    Ok(())
}

/// Upload an entire local directory recursively.
pub async fn upload_dir(
    sftp: &russh_sftp::client::SftpSession,
    local_dir: &str,
    remote_dir: &str,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), String> {
    sftp.create_dir(remote_dir)
        .await
        .map_err(|e| format!("Failed to create remote dir: {}", e))?;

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
) -> Result<(), String> {
    let mut entries = tokio::fs::read_dir(local_dir)
        .await
        .map_err(|e| format!("Cannot read local dir: {}", e))?;

    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| format!("Cannot read dir entry: {}", e))?
    {
        let name = entry.file_name().to_string_lossy().to_string();
        let local_path = format!("{}/{}", local_dir.trim_end_matches('/'), &name);
        let remote_path = format!("{}/{}", remote_dir.trim_end_matches('/'), &name);

        let ft = entry
            .file_type()
            .await
            .map_err(|e| format!("Cannot get file type: {}", e))?;

        if ft.is_dir() {
            sftp.create_dir(&remote_path)
                .await
                .map_err(|e| format!("Failed to create remote dir: {}", e))?;
            Box::pin(upload_dir_inner(
                sftp,
                &local_path,
                &remote_path,
                resp_tx,
                cancel,
            ))
            .await?;
        } else {
            upload_file_for_dir(sftp, &local_path, &remote_path, resp_tx, cancel).await?;
        }
    }

    Ok(())
}

async fn upload_file_for_dir(
    sftp: &russh_sftp::client::SftpSession,
    local_path: &str,
    remote_path: &str,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), String> {
    let total = tokio::fs::metadata(local_path)
        .await
        .map_err(|e| format!("Cannot stat: {}", e))?
        .len();

    let mut local_file = tokio::fs::File::open(local_path)
        .await
        .map_err(|e| format!("Cannot open local file: {}", e))?;

    let mut remote_file = sftp
        .create(remote_path)
        .await
        .map_err(|e| format!("Cannot create remote file: {}", e))?;

    let mut buffer = vec![0u8; 65536];
    let mut transferred = 0u64;
    let mut last_progress_time = std::time::Instant::now();

    // Immediate zero-byte progress so the bar appears before the first read.
    let _ = resp_tx.send(SftpResponse::Progress(TransferProgress {
        filename: std::path::Path::new(local_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(local_path)
            .to_string(),
        bytes_transferred: 0,
        total_bytes: total,
        is_upload: true,
        started_at: std::time::Instant::now(),
    }));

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

        transferred += n as u64;

        let now = std::time::Instant::now();
        if now.duration_since(last_progress_time).as_millis() >= 100 {
            let progress = TransferProgress {
                filename: std::path::Path::new(local_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(local_path)
                    .to_string(),
                bytes_transferred: transferred,
                total_bytes: total,
                is_upload: true,
                started_at: std::time::Instant::now(),
            };
            let _ = resp_tx.send(SftpResponse::Progress(progress));
            last_progress_time = now;
        }
    }

    Ok(())
}

/// Download an entire remote directory recursively.
pub async fn download_dir(
    sftp: &russh_sftp::client::SftpSession,
    remote_dir: &str,
    local_dir: &str,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), String> {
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
) -> Result<(), String> {
    let entries = sftp
        .read_dir(remote_dir)
        .await
        .map_err(|e| format!("Cannot read remote dir: {}", e))?;

    for entry in entries {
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
            tokio::fs::create_dir_all(&local_path)
                .await
                .map_err(|e| format!("Failed to create local dir: {}", e))?;
            Box::pin(download_dir_inner(
                sftp,
                &remote_path,
                &local_path,
                resp_tx,
                cancel,
            ))
            .await?;
        } else {
            download_file_for_dir(sftp, &remote_path, &local_path, resp_tx, cancel).await?;
        }
    }

    Ok(())
}

async fn download_file_for_dir(
    sftp: &russh_sftp::client::SftpSession,
    remote_path: &str,
    local_path: &str,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), String> {
    let meta = sftp
        .metadata(remote_path)
        .await
        .map_err(|e| format!("Cannot stat remote file: {}", e))?;
    let total = meta.size.unwrap_or(0);

    let mut remote_file = sftp
        .open(remote_path)
        .await
        .map_err(|e| format!("Cannot open remote file: {}", e))?;

    let mut local_file = tokio::fs::File::create(local_path)
        .await
        .map_err(|e| format!("Cannot create local file: {}", e))?;

    let mut buffer = vec![0u8; DOWNLOAD_READ_CHUNK];
    let mut transferred = 0u64;
    let mut last_progress_time = std::time::Instant::now();

    // Immediate zero-byte progress so the bar appears before the first read.
    let _ = resp_tx.send(SftpResponse::Progress(TransferProgress {
        filename: remote_path
            .rsplit('/')
            .next()
            .unwrap_or(remote_path)
            .to_string(),
        bytes_transferred: 0,
        total_bytes: total,
        is_upload: false,
        started_at: std::time::Instant::now(),
    }));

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

        transferred += n as u64;

        let now = std::time::Instant::now();
        if now.duration_since(last_progress_time).as_millis() >= 100 {
            let progress = TransferProgress {
                filename: remote_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(remote_path)
                    .to_string(),
                bytes_transferred: transferred,
                total_bytes: total,
                is_upload: false,
                started_at: std::time::Instant::now(),
            };
            let _ = resp_tx.send(SftpResponse::Progress(progress));
            last_progress_time = now;
        }
    }

    Ok(())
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

    let mut progress = TransferProgress {
        filename: to.rsplit('/').next().unwrap_or(to).to_string(),
        bytes_transferred: 0,
        total_bytes,
        is_upload: true,
        started_at: std::time::Instant::now(),
    };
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
pub async fn copy_remote_dir(
    sftp: &russh_sftp::client::SftpSession,
    from_dir: &str,
    to_dir: &str,
    resp_tx: &mpsc::UnboundedSender<SftpResponse>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), String> {
    sftp.create_dir(to_dir)
        .await
        .map_err(|e| format!("Failed to create destination dir: {}", e))?;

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
) -> Result<(), String> {
    let entries = sftp
        .read_dir(from_dir)
        .await
        .map_err(|e| format!("Cannot read source dir: {}", e))?;

    for entry in entries {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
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
            sftp.create_dir(&to_path)
                .await
                .map_err(|e| format!("Failed to create destination dir: {}", e))?;
            Box::pin(copy_remote_dir_inner(
                sftp, &from_path, &to_path, resp_tx, cancel,
            ))
            .await?;
        } else {
            copy_remote_file(sftp, &from_path, &to_path, resp_tx, cancel).await?;
        }
    }

    Ok(())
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
}
