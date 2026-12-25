//! # Agent file stores
//!
//! [`FileStore`] abstracts the two filesystems the agent may touch: the local
//! machine (std::fs) and the remote host (SFTP round-trips). Pure logic — the
//! remote implementation is wired to the SFTP task's sync-command channel.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::sftp::{SftpCommand, SftpEntryKind};

/// Hard cap for `read_file`: the agent edits text files, not binaries or
/// archives (the embedded editor allows 10MB; the agent needs far less to
/// keep tool results inside a sane context budget).
pub const MAX_READ_BYTES: u64 = 2 * 1024 * 1024;

/// One directory-listing row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListingEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
}

/// Storage backend for one scope (local or remote). `Send + Sync` so an
/// [`super::runner::AgentEnv`] can be shared across the runner thread.
pub trait FileStore: Send + Sync {
    fn list(&self, path: &str) -> Result<Vec<ListingEntry>, String>;
    /// Read a file as UTF-8 text. Oversized or non-text files are an `Err`.
    fn read(&self, path: &str) -> Result<String, String>;
    /// Create or fully overwrite a file with `content`.
    fn write(&self, path: &str, content: &str) -> Result<(), String>;
}

/// Local filesystem store.
#[derive(Debug, Default)]
pub struct LocalStore;

impl FileStore for LocalStore {
    fn list(&self, path: &str) -> Result<Vec<ListingEntry>, String> {
        let dir = Path::new(path);
        if !dir.is_dir() {
            return Err(format!("not a directory: {path}"));
        }
        let mut out = Vec::new();
        let entries = std::fs::read_dir(dir).map_err(|e| format!("cannot list {path}: {e}"))?;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let size = entry.metadata().ok().map(|m| m.len());
            out.push(ListingEntry {
                name,
                is_dir: ft.is_dir(),
                size,
            });
        }
        // Directories first, then case-insensitive name order — same shape as
        // the SFTP browser listing, so the model sees a consistent layout.
        out.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(out)
    }

    fn read(&self, path: &str) -> Result<String, String> {
        let p = Path::new(path);
        let meta = std::fs::metadata(p).map_err(|e| format!("cannot stat {path}: {e}"))?;
        if meta.is_dir() {
            return Err(format!("is a directory: {path}"));
        }
        if meta.len() > MAX_READ_BYTES {
            return Err(format!(
                "TOO_LARGE:{path} is {} bytes (limit {MAX_READ_BYTES})",
                meta.len()
            ));
        }
        let bytes = std::fs::read(p).map_err(|e| format!("cannot read {path}: {e}"))?;
        String::from_utf8(bytes).map_err(|_| format!("binary or non-UTF-8 file: {path}"))
    }

    fn write(&self, path: &str, content: &str) -> Result<(), String> {
        let p = Path::new(path);
        if p.is_dir() {
            return Err(format!("is a directory: {path}"));
        }
        // Atomic replace that keeps an existing file's permissions (the same
        // primitive the SFTP local editor uses), so an AI edit never leaves a
        // half-written file behind.
        crate::config::atomic_write_file_preserving_mode(p, content.as_bytes())
            .map_err(|e| format!("cannot write {path}: {e}"))
    }
}

/// How one lookup of the agent's remote endpoint ended.
pub enum RemoteEndpointPoll {
    /// A live SFTP command channel for the pane's host.
    Ready(mpsc::UnboundedSender<SftpCommand>),
    /// Not usable yet, but it may still come up on its own: the session is
    /// dialing/authenticating, or the connect-time channel open is between
    /// its retries.
    Pending(String),
    /// Definitively unusable right now, with the reason (session
    /// disconnected or in an error state). A user reconnect changes this —
    /// the watch is consulted fresh on every call.
    Failed(String),
}

/// Resolves the agent's remote SFTP endpoint at call time, on the runner
/// thread. The GUI side builds this from the focused pane's SSH session, so
/// a turn issued while the connection is still coming up waits for it (and
/// for the connect-time channel open) instead of failing against a stale
/// send-time snapshot.
pub type RemoteEndpointWatch = Arc<dyn Fn() -> RemoteEndpointPoll + Send + Sync>;

/// How long ONE file-tool call waits for a `Pending` endpoint to come up —
/// it must cover dial + auth + the channel open's own retries (10 s bound
/// each, 5 s apart). Beyond this the call fails with the last known state;
/// the model can simply retry.
const ENDPOINT_WAIT: Duration = Duration::from_secs(45);
/// How often the watch is re-consulted while waiting.
const ENDPOINT_POLL: Duration = Duration::from_millis(500);

/// Remote host store, speaking SFTP through the focused pane's command
/// channel, resolved per call through a [`RemoteEndpointWatch`].
///
/// Commands are the agent-only `*Sync` variants acked through a oneshot, so
/// results never touch the GUI-polled response queue. The runner thread is a
/// plain `std::thread` (no tokio runtime context), which makes
/// `blocking_recv` legal here.
pub struct RemoteStore {
    watch: RemoteEndpointWatch,
    /// The most recent `Ready` sender, so a working run does not re-poll on
    /// every call. Dropped when a round-trip loses the channel — the next
    /// call re-resolves (and then reports the real session state).
    resolved: Mutex<Option<mpsc::UnboundedSender<SftpCommand>>>,
    /// How long one call waits for a `Pending` endpoint, and how often the
    /// watch is re-consulted while waiting. Production values are
    /// [`ENDPOINT_WAIT`]/[`ENDPOINT_POLL`]; tests shorten both.
    wait: Duration,
    poll: Duration,
}

impl RemoteStore {
    pub fn new(watch: RemoteEndpointWatch) -> Self {
        Self {
            watch,
            resolved: Mutex::new(None),
            wait: ENDPOINT_WAIT,
            poll: ENDPOINT_POLL,
        }
    }

    /// Test-only constructor with shortened waits.
    #[cfg(test)]
    fn with_timings(watch: RemoteEndpointWatch, wait: Duration, poll: Duration) -> Self {
        Self {
            watch,
            resolved: Mutex::new(None),
            wait,
            poll,
        }
    }

    /// A live command channel: the cached one, or a fresh watch resolution
    /// (waiting out `Pending` states up to [`ENDPOINT_WAIT`]).
    fn endpoint(&self) -> Result<mpsc::UnboundedSender<SftpCommand>, String> {
        if let Ok(guard) = self.resolved.lock() {
            if let Some(tx) = guard.as_ref() {
                return Ok(tx.clone());
            }
        }
        let deadline = Instant::now() + self.wait;
        loop {
            match (self.watch)() {
                RemoteEndpointPoll::Ready(tx) => {
                    if let Ok(mut guard) = self.resolved.lock() {
                        *guard = Some(tx.clone());
                    }
                    return Ok(tx);
                }
                RemoteEndpointPoll::Failed(reason) => return Err(reason),
                RemoteEndpointPoll::Pending(reason) => {
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "the remote session is still unavailable after {}s ({reason}); \
                             try again shortly",
                            self.wait.as_secs()
                        ));
                    }
                    std::thread::sleep(self.poll);
                }
            }
        }
    }

    /// Drop the cached channel after a round-trip loses it, so the next call
    /// re-resolves and reports the session's real state.
    fn invalidate(&self) {
        if let Ok(mut guard) = self.resolved.lock() {
            *guard = None;
        }
    }

    /// Send a sync command over `tx` and wait for the task's ack. A dropped
    /// channel on either side means the SFTP task is gone — the cache is
    /// invalidated so the next call re-resolves the endpoint.
    fn roundtrip<T>(
        &self,
        tx: &mpsc::UnboundedSender<SftpCommand>,
        cmd: SftpCommand,
        done: tokio::sync::oneshot::Receiver<Result<T, String>>,
    ) -> Result<T, String> {
        if tx.send(cmd).is_err() {
            self.invalidate();
            return Err("the remote session's SFTP channel just went away; try again".into());
        }
        match done.blocking_recv() {
            Ok(result) => result,
            Err(_) => {
                self.invalidate();
                Err("the remote session closed while handling the request; try again".into())
            }
        }
    }
}

impl FileStore for RemoteStore {
    fn list(&self, path: &str) -> Result<Vec<ListingEntry>, String> {
        let tx = self.endpoint()?;
        let (done, rx) =
            tokio::sync::oneshot::channel::<Result<Vec<crate::sftp::SftpEntry>, String>>();
        let entries = self.roundtrip(
            &tx,
            SftpCommand::ListDirSync {
                path: path.to_string(),
                done,
            },
            rx,
        )?;
        let out = entries
            .into_iter()
            .map(|e| ListingEntry {
                is_dir: matches!(e.kind, SftpEntryKind::Directory),
                name: e.name,
                size: e.size,
            })
            .collect();
        Ok(out)
    }

    fn read(&self, path: &str) -> Result<String, String> {
        let tx = self.endpoint()?;
        let (done, rx) = tokio::sync::oneshot::channel::<Result<Vec<u8>, String>>();
        let bytes = self.roundtrip(
            &tx,
            SftpCommand::ReadFileSync {
                path: path.to_string(),
                done,
            },
            rx,
        )?;
        if bytes.len() as u64 > MAX_READ_BYTES {
            return Err(format!(
                "TOO_LARGE:{path} is {} bytes (limit {MAX_READ_BYTES})",
                bytes.len()
            ));
        }
        String::from_utf8(bytes).map_err(|_| format!("binary or non-UTF-8 file: {path}"))
    }

    fn write(&self, path: &str, content: &str) -> Result<(), String> {
        let tx = self.endpoint()?;
        let (done, rx) = tokio::sync::oneshot::channel::<Result<(), String>>();
        self.roundtrip(
            &tx,
            SftpCommand::WriteFileSync {
                path: path.to_string(),
                data: content.as_bytes().to_vec(),
                done,
            },
            rx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sftp::SftpEntry;

    /// Fake sftp_task serving the sync commands from a plain thread (mirrors
    /// the real runner thread: no tokio runtime context around `blocking_recv`).
    fn fake_remote_task(
        mut cmd_rx: mpsc::UnboundedReceiver<SftpCommand>,
        read_reply: Vec<u8>,
        fail_read: bool,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            while let Some(cmd) = cmd_rx.blocking_recv() {
                match cmd {
                    SftpCommand::ListDirSync { done, .. } => {
                        let _ = done.send(Ok(vec![
                            SftpEntry {
                                name: "docs".into(),
                                kind: SftpEntryKind::Directory,
                                size: None,
                                permissions: None,
                                modified: None,
                            },
                            SftpEntry {
                                name: "a.txt".into(),
                                kind: SftpEntryKind::File,
                                size: Some(5),
                                permissions: None,
                                modified: None,
                            },
                        ]));
                    }
                    SftpCommand::ReadFileSync { done, .. } => {
                        let reply = if fail_read {
                            Err("no such file: gone".into())
                        } else {
                            Ok(read_reply.clone())
                        };
                        let _ = done.send(reply);
                    }
                    SftpCommand::WriteFileSync { data, done, .. } => {
                        assert_eq!(data, b"new content".to_vec());
                        let _ = done.send(Ok(()));
                    }
                    // Not a sync command; nothing to ack. Keep serving.
                    _ => {}
                }
            }
        })
    }

    /// A watch that is `Ready` immediately — the connected-session case.
    fn ready_watch(cmd_tx: mpsc::UnboundedSender<SftpCommand>) -> RemoteEndpointWatch {
        Arc::new(move || RemoteEndpointPoll::Ready(cmd_tx.clone()))
    }

    #[test]
    fn remote_store_roundtrips_through_sync_commands() {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<SftpCommand>();
        let server = fake_remote_task(cmd_rx, b"hola".to_vec(), false);
        let store = RemoteStore::new(ready_watch(cmd_tx));

        let list = store.list("/srv").unwrap();
        assert_eq!(list.len(), 2);
        assert!(list[0].is_dir && list[0].name == "docs");
        assert!(!list[1].is_dir && list[1].size == Some(5));

        assert_eq!(store.read("/srv/a.txt").unwrap(), "hola");
        store.write("/srv/a.txt", "new content").unwrap();

        // Dropping the store drops the watch (and its cached channel), so
        // the fake task's loop ends.
        drop(store);
        server.join().unwrap();
    }

    #[test]
    fn remote_store_passthrough_errors_and_size_cap() {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<SftpCommand>();
        let server = fake_remote_task(cmd_rx, vec![0xFF, 0xFE, 0x00], true);
        let store = RemoteStore::new(ready_watch(cmd_tx));

        // Task-side errors pass through unchanged (model-recoverable text).
        let err = store.read("/gone").unwrap_err();
        assert_eq!(err, "no such file: gone");

        // Non-UTF-8 payloads are rejected like the local store does.
        drop(store);
        server.join().unwrap();

        let (tx2, rx2) = mpsc::unbounded_channel::<SftpCommand>();
        let server2 = fake_remote_task(rx2, vec![0xFF, 0xFE, 0x00], false);
        let store2 = RemoteStore::new(ready_watch(tx2));
        let err = store2.read("/bin.dat").unwrap_err();
        assert!(err.contains("binary"), "got: {err}");

        // Oversized payloads are capped at MAX_READ_BYTES.
        drop(store2);
        server2.join().unwrap();
        let (tx3, rx3) = mpsc::unbounded_channel::<SftpCommand>();
        let server3 = fake_remote_task(rx3, vec![0u8; (MAX_READ_BYTES + 1) as usize], false);
        let store3 = RemoteStore::new(ready_watch(tx3));
        let err = store3.read("/big").unwrap_err();
        assert!(err.starts_with("TOO_LARGE"), "got: {err}");
        drop(store3);
        server3.join().unwrap();
    }

    #[test]
    fn remote_store_reports_closed_session() {
        // Task drops the oneshot without replying (died mid-request):
        // the blocked recv surfaces as a closed-session error, and the
        // cached channel is dropped so the next call re-resolves.
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<SftpCommand>();
        let server = std::thread::spawn(move || {
            if let Some(SftpCommand::ReadFileSync { done, .. }) = cmd_rx.blocking_recv() {
                drop(done); // never replies
            }
            // Drain until the store side hangs up.
            while cmd_rx.blocking_recv().is_some() {}
        });
        let store = RemoteStore::new(ready_watch(cmd_tx));
        let err = store.read("/x").unwrap_err();
        assert!(err.contains("closed"), "got: {err}");
        drop(store);
        server.join().unwrap();

        // Receiver side dead (task gone): the send itself fails.
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<SftpCommand>();
        drop(cmd_rx);
        let store = RemoteStore::new(ready_watch(cmd_tx));
        let err = store.read("/x").unwrap_err();
        assert!(err.contains("went away"), "got: {err}");
    }

    #[test]
    fn pending_endpoint_waits_then_serves() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<SftpCommand>();
        let server = fake_remote_task(cmd_rx, b"hola".to_vec(), false);
        let polls = Arc::new(AtomicUsize::new(0));
        let watch_polls = Arc::clone(&polls);
        let watch_tx = cmd_tx.clone();
        // The watch holds the only sender clone the fake task waits on —
        // drop the original or `server.join()` never returns.
        drop(cmd_tx);
        // First two polls see a still-connecting session, then it comes up —
        // exactly the "turn issued while the pane is dialing" shape.
        let watch: RemoteEndpointWatch = Arc::new(move || {
            let n = watch_polls.fetch_add(1, Ordering::SeqCst);
            if n < 2 {
                RemoteEndpointPoll::Pending("remote session connecting".into())
            } else {
                RemoteEndpointPoll::Ready(watch_tx.clone())
            }
        });
        let store =
            RemoteStore::with_timings(watch, Duration::from_secs(10), Duration::from_millis(20));
        assert_eq!(store.read("/x").unwrap(), "hola");
        assert!(
            polls.load(Ordering::SeqCst) >= 3,
            "the call must have waited out the pending polls"
        );
        drop(store);
        server.join().unwrap();
    }

    #[test]
    fn failed_endpoint_fails_without_waiting() {
        let watch: RemoteEndpointWatch =
            Arc::new(|| RemoteEndpointPoll::Failed("remote session disconnected: boom".into()));
        let store =
            RemoteStore::with_timings(watch, Duration::from_secs(30), Duration::from_millis(20));
        let err = store.read("/x").unwrap_err();
        assert_eq!(err, "remote session disconnected: boom");
    }

    #[test]
    fn pending_endpoint_times_out_with_reason() {
        let watch: RemoteEndpointWatch =
            Arc::new(|| RemoteEndpointPoll::Pending("remote session connecting".into()));
        let store =
            RemoteStore::with_timings(watch, Duration::from_millis(200), Duration::from_millis(20));
        let err = store.read("/x").unwrap_err();
        assert!(err.contains("still unavailable"), "got: {err}");
        assert!(err.contains("remote session connecting"), "got: {err}");
    }

    fn temp_dir(tag: &str) -> String {
        let dir = std::env::temp_dir().join(format!("portal_agent_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.to_string_lossy().to_string()
    }

    #[test]
    fn local_roundtrip_write_read_list() {
        let dir = temp_dir("roundtrip");
        let store = LocalStore;
        let path = format!("{dir}/notes.txt");
        store.write(&path, "hello 世界").unwrap();
        assert_eq!(store.read(&path).unwrap(), "hello 世界");

        let list = store.list(&dir).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "notes.txt");
        assert!(!list[0].is_dir);
        assert_eq!(list[0].size, Some("hello 世界".len() as u64));
    }

    #[test]
    fn local_write_preserves_existing_mode() {
        let dir = temp_dir("mode");
        let path = format!("{dir}/script.sh");
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let store = LocalStore;
        store.write(&path, "#!/bin/sh\necho hi\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755, "+x must survive an AI overwrite");
        }
    }

    #[test]
    fn local_read_rejects_oversize_and_binary() {
        let dir = temp_dir("limits");
        let store = LocalStore;
        // > cap
        let big = format!("{dir}/big.bin");
        std::fs::write(&big, vec![0u8; (MAX_READ_BYTES + 1) as usize]).unwrap();
        let err = store.read(&big).unwrap_err();
        assert!(err.starts_with("TOO_LARGE"), "got: {err}");
        // non-UTF-8
        let bin = format!("{dir}/bin.dat");
        std::fs::write(&bin, [0xFF, 0xFE, 0x00, 0x81]).unwrap();
        let err = store.read(&bin).unwrap_err();
        assert!(err.contains("binary"), "got: {err}");
        // directory
        assert!(store.read(&dir).is_err());
    }

    #[test]
    fn local_list_errors_on_file_and_sorts_dirs_first() {
        let dir = temp_dir("sort");
        std::fs::write(format!("{dir}/z.txt"), "z").unwrap();
        std::fs::create_dir(format!("{dir}/a_dir")).unwrap();
        let store = LocalStore;
        let list = store.list(&dir).unwrap();
        assert_eq!(list[0].name, "a_dir");
        assert!(list[0].is_dir);
        assert_eq!(list[1].name, "z.txt");
        // listing a file path is an error
        assert!(store.list(&format!("{dir}/z.txt")).is_err());
    }
}
