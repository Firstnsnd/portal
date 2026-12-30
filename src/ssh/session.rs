//! SSH session management using russh

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

use tokio::sync::mpsc;

use crate::config::{DeferredAuth, DeferredProxy, ResolvedAuth, ResolvedProxy};
use crate::terminal::metrics::MetricsSnapshot;
use crate::terminal::{CellAttrs, TerminalGrid};

#[derive(Clone)]
pub struct JumpHostInfo {
    pub host: String,
    pub port: u16,
    pub username: String,
    /// Classified, not resolved: the jump's secrets load inside the connect
    /// task ([`connect_via_jump`]), never on the UI thread.
    pub auth: DeferredAuth,
    /// Proxy for reaching the jump host itself (target leg rides the
    /// jump's direct-tcpip tunnel, so it needs no proxy of its own).
    pub proxy: DeferredProxy,
}
use super::auth::connect_and_authenticate;
use super::port_forward::{
    start_dynamic_forward, start_local_forward, AppNotification, ForwardKind, ForwardState,
    PortForward, PortForwardConfig,
};

/// Commands sent from the synchronous GUI thread to the async SSH task
enum SshCommand {
    Write(Vec<u8>),
    Resize { cols: u32, rows: u32 },
    Disconnect,
    StartPortForward(PortForwardConfig),
    StopPortForward(PortForwardConfig),
}

/// SSH connection state
#[derive(Debug, Clone)]
pub enum SshConnectionState {
    Connecting,
    Authenticating,
    Connected,
    Disconnected(String),
    Error(String),
}

/// russh client handler with known_hosts verification
pub struct SshClient {
    host: String,
    port: u16,
    /// Host-key treatment: `Learn` = verify + auto-learn (production);
    /// `AcceptAll` = skip known_hosts entirely (tests only).
    host_key_policy: super::auth::HostKeyPolicy,
    /// Remote forward configs: maps (remote_host, remote_port) -> (local_host, local_port)
    /// Used by server_channel_open_forwarded_tcpip callback
    remote_forwards: Arc<Mutex<Vec<PortForwardConfig>>>,
}

impl SshClient {
    pub fn with_policy(
        host: &str,
        port: u16,
        policy: super::auth::HostKeyPolicy,
        remote_forwards: Arc<Mutex<Vec<PortForwardConfig>>>,
    ) -> Self {
        Self {
            host: host.to_string(),
            port,
            host_key_policy: policy,
            remote_forwards,
        }
    }
}

impl russh::client::Handler for SshClient {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::ssh_key::PublicKey,
    ) -> Result<bool, Self::Error> {
        // Tests connect to ephemeral-key mock servers; never touch the
        // user's real known_hosts from there.
        if self.host_key_policy == super::auth::HostKeyPolicy::AcceptAll {
            return Ok(true);
        }
        match russh::keys::check_known_hosts(&self.host, self.port, server_public_key) {
            Ok(true) => {
                // Host key matches known_hosts
                Ok(true)
            }
            Ok(false) => {
                // russh's checker raises KeyChanged only when a recorded entry
                // has the SAME algorithm with differing bytes; a key under a
                // different algorithm (possible MITM downgrade/rotation) comes
                // back as a plain `Ok(false)`. Only auto-learn (TOFU) when the
                // host has no recorded entries at all — otherwise refuse.
                match russh::keys::known_hosts::known_host_keys(&self.host, self.port) {
                    Ok(existing) if !existing.is_empty() => {
                        log::error!(
                            "HOST KEY MISMATCH for {}:{} — known_hosts has {} entry(ies) for this host (first at line {}) and none matches the offered key",
                            self.host,
                            self.port,
                            existing.len(),
                            existing[0].0
                        );
                        Err(russh::Error::Keys(russh::keys::Error::KeyChanged {
                            line: existing[0].0,
                        }))
                    }
                    Ok(_) => {
                        // Host not in known_hosts — auto-learn the key
                        log::info!(
                            "New host key for {}:{}, adding to known_hosts",
                            self.host,
                            self.port
                        );
                        if let Err(e) = russh::keys::known_hosts::learn_known_hosts(
                            &self.host,
                            self.port,
                            server_public_key,
                        ) {
                            log::warn!("Failed to save host key: {}", e);
                        }
                        Ok(true)
                    }
                    Err(e) => {
                        // Cannot enumerate recorded keys → cannot verify → refuse.
                        log::error!(
                            "Refusing {}:{} — known_hosts could not be read: {}",
                            self.host,
                            self.port,
                            e
                        );
                        Err(russh::Error::Keys(e))
                    }
                }
            }
            Err(e) => {
                // Key changed (possible MITM), or the known_hosts file is
                // unreadable/malformed. Fail closed either way: previously any
                // non-KeyChanged error was logged and the key accepted, which
                // let a tampered or corrupt known_hosts disable verification.
                if let russh::keys::Error::KeyChanged { line } = &e {
                    log::error!(
                        "HOST KEY CHANGED for {}:{} at known_hosts line {}!",
                        self.host,
                        self.port,
                        line
                    );
                } else {
                    log::error!(
                        "Refusing {}:{} — known_hosts verification failed: {}",
                        self.host,
                        self.port,
                        e
                    );
                }
                Err(russh::Error::Keys(e))
            }
        }
    }

    /// Called when a remote-forwarded connection arrives from the server.
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<russh::client::Msg>,
        connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        // Look up the remote forward config to find the local target
        let local_target = self.remote_forwards.lock().ok().and_then(|fwds| {
            fwds.iter()
                .find(|c| c.kind == ForwardKind::Remote && c.remote_port == connected_port as u16)
                .map(|c| (c.local_host.clone(), c.local_port))
        });

        if let Some((local_host, local_port)) = local_target {
            log::info!(
                "Remote forward connection: {}:{} -> {}:{}",
                connected_address,
                connected_port,
                local_host,
                local_port
            );
            tokio::spawn(async move {
                super::port_forward::handle_remote_forward_connection(
                    channel,
                    &local_host,
                    local_port,
                )
                .await;
            });
        } else {
            log::warn!(
                "Received forwarded-tcpip for {}:{} but no matching remote forward config",
                connected_address,
                connected_port
            );
        }
        Ok(())
    }
}

/// Connect to a target host via a jump host using direct-tcpip forwarding.
/// 1. Connects and authenticates to the jump host
/// 2. Opens a direct-tcpip channel to the target
/// 3. Runs a second SSH handshake through the forwarded channel
///
/// `host_key_policy` is `Learn` in production; tests pass `AcceptAll`
/// against ephemeral-key mocks. Both hops share `bridge` — either leg may
/// need keyboard-interactive 2FA.
#[allow(clippy::too_many_arguments)] // jump + target + auth + bridge + policy
pub async fn connect_via_jump(
    jump: &JumpHostInfo,
    target_host: &str,
    target_port: u16,
    target_username: &str,
    target_auth: &ResolvedAuth,
    keepalive_interval: u32,
    _agent_forwarding: bool,
    bridge: &super::auth_prompt::AuthPromptBridge,
    host_key_policy: super::auth::HostKeyPolicy,
    remote_forwards: Arc<Mutex<Vec<PortForwardConfig>>>,
) -> Result<russh::client::Handle<SshClient>, String> {
    // Runs inside the connect task — the right place for the blocking
    // keychain/key-file reads the deferred jump auth and proxy stand for.
    let jump_auth = crate::config::resolve_deferred_auth(&jump.auth);
    let jump_proxy = crate::config::resolve_deferred_proxy(&jump.proxy);
    let mut jump_handle = super::auth::open_ssh_connection(
        &jump.host,
        jump.port,
        host_key_policy,
        Some((std::time::Duration::from_secs(15), 30)),
        // The jump leg never carries remote forwards of the target session.
        Arc::new(Mutex::new(Vec::new())),
        jump_proxy.as_ref(),
    )
    .await
    .map_err(|e| format!("Jump host connection failed: {}", e))?;

    super::auth::authenticate(&mut jump_handle, &jump.username, &jump_auth, bridge)
        .await
        .map_err(|e| format!("Jump host connection failed: {}", e))?;

    let tunnel_channel = jump_handle
        .channel_open_direct_tcpip(target_host, target_port as u32, "127.0.0.1", 0)
        .await
        .map_err(|e| format!("Failed to open tunnel through jump host: {}", e))?;

    let stream = tunnel_channel.into_stream();

    let mut config = russh::client::Config::default();
    if keepalive_interval > 0 {
        config.keepalive_interval = Some(std::time::Duration::from_secs(keepalive_interval as u64));
        config.keepalive_max = 3;
    }
    let config = Arc::new(config);

    let mut handle = russh::client::connect_stream(
        config,
        stream,
        SshClient::with_policy(target_host, target_port, host_key_policy, remote_forwards),
    )
    .await
    .map_err(|e| format!("SSH handshake through jump host failed: {}", e))?;

    super::auth::authenticate(&mut handle, target_username, target_auth, bridge)
        .await
        .map_err(|e| format!("Target authentication failed: {}", e))?;

    Ok(handle)
}

/// Cap on how long a probe exec may run before we give up and treat it as
/// failed. Some restricted servers accept the channel but never send EOF;
/// without this the session would stall in Connecting forever.
const EXEC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Whether an agent-SFTP open error is final, i.e. no retry can change the
/// outcome: the server rejected the `sftp` subsystem itself (`open_agent_sftp`
/// maps that to "SFTP subsystem request failed: …"). Everything else —
/// timeouts, channel-open refusals (MaxSessions), SFTP session setup errors —
/// is transient, and the connect-time task keeps retrying until the channel
/// opens or the connection dies.
fn agent_sftp_error_is_final(err: &str) -> bool {
    err.contains("subsystem request failed")
}

/// Live, call-time view of one session's agent SFTP endpoint (see
/// [`SshSession::endpoint_watch`]). Holds only the session's own `Arc` cells,
/// so it is `Send + Sync` and safe to hold past the session's teardown.
pub struct AgentEndpointWatch {
    state: Arc<Mutex<SshConnectionState>>,
    slot: Arc<Mutex<Option<tokio::sync::mpsc::UnboundedSender<crate::sftp::SftpCommand>>>>,
    /// Set when the server definitively rejected the `sftp` subsystem: no
    /// retry can open the channel on this connection, so a watch must report
    /// Failed instead of keeping file calls parked in `Pending` until their
    /// timeout.
    failed: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
}

impl AgentEndpointWatch {
    /// The endpoint's current usability. A live channel wins; otherwise the
    /// connection state decides between "may still come up" (Pending) and
    /// "definitively unusable right now" (Failed, with the reason).
    pub fn poll(&self) -> crate::agent::store::RemoteEndpointPoll {
        use crate::agent::store::RemoteEndpointPoll;
        use crate::ssh::SshConnectionState as S;
        if let Ok(slot) = self.slot.lock() {
            if let Some(tx) = slot.as_ref() {
                return RemoteEndpointPoll::Ready(tx.clone());
            }
        } else {
            return RemoteEndpointPoll::Failed("the session's endpoint state is unreadable".into());
        }
        if !self.alive.load(Ordering::Relaxed) {
            return RemoteEndpointPoll::Failed("the remote session is no longer active".into());
        }
        if self.failed.load(Ordering::Relaxed) {
            return RemoteEndpointPoll::Failed(
                "the server rejected the SFTP subsystem; no file channel can open on this \
                 connection"
                    .into(),
            );
        }
        let state = self
            .state
            .lock()
            .map(|s| s.clone())
            .unwrap_or(S::Error("state lock poisoned".into()));
        match state {
            S::Connected => RemoteEndpointPoll::Pending("the SFTP channel is still opening".into()),
            S::Connecting => RemoteEndpointPoll::Pending("the remote session is connecting".into()),
            S::Authenticating => {
                RemoteEndpointPoll::Pending("the remote session is authenticating".into())
            }
            S::Disconnected(e) => {
                RemoteEndpointPoll::Failed(format!("the remote session is disconnected: {e}"))
            }
            S::Error(e) => RemoteEndpointPoll::Failed(format!("the remote session errored: {e}")),
        }
    }
}

/// Execute a one-off command over an open SSH handle and return stdout.
async fn exec_command(
    handle: &Arc<russh::client::Handle<SshClient>>,
    cmd: &str,
) -> Result<String, String> {
    let mut channel = handle
        .channel_open_session()
        .await
        .map_err(|e| format!("open session: {}", e))?;
    channel
        .exec(false, cmd)
        .await
        .map_err(|e| format!("exec: {}", e))?;
    let output = tokio::time::timeout(EXEC_TIMEOUT, async {
        let mut output = Vec::new();
        loop {
            match channel.wait().await {
                Some(russh::ChannelMsg::Data { data }) => output.extend_from_slice(&data),
                Some(russh::ChannelMsg::Eof) | Some(russh::ChannelMsg::Close) | None => break,
                _ => {}
            }
        }
        output
    })
    .await
    .map_err(|_| "command timed out".to_string())?;
    Ok(String::from_utf8_lossy(&output).into_owned())
}

/// Resolve the remote shell from the two probes: `shell_var` (`echo $SHELL`)
/// then `argv0` (`echo $0`). The first non-empty, whitespace-trimmed value
/// wins — `$SHELL` is the configured login shell, so it's preferred over
/// `$0`, which only reflects whatever shell the server ran the probe under.
/// `None` when both are empty.
fn resolve_remote_shell(shell_var: &str, argv0: &str) -> Option<String> {
    for candidate in [shell_var, argv0] {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// SSH session that mirrors RealPtySession's interface
pub struct SshSession {
    pub grid: Arc<Mutex<TerminalGrid>>,
    cmd_tx: mpsc::UnboundedSender<SshCommand>,
    pub state: Arc<Mutex<SshConnectionState>>,
    /// Remote shell path detected via exec channel (e.g. "/bin/zsh")
    pub shell_hint: Arc<Mutex<Option<String>>>,
    /// Remote OS detected via `uname -s` (e.g. "Linux", "Darwin"); `None` if
    /// the probe failed or hasn't completed yet.
    pub os_hint: Arc<Mutex<Option<String>>>,
    /// Remote architecture detected via `uname -m` (e.g. "x86_64", "aarch64").
    pub arch_hint: Arc<Mutex<Option<String>>>,
    /// Active port forwards managed by this session
    pub port_forwards: Arc<Mutex<Vec<PortForward>>>,
    /// Notifications queue (drained by UI layer)
    pub notifications: Arc<Mutex<Vec<AppNotification>>>,
    /// Live system metrics collected from the remote host
    pub metrics: Arc<Mutex<MetricsSnapshot>>,
    /// Gate for remote metrics polling — true only while the Metrics tab
    /// of the tools drawer is visible (synced by the UI every frame).
    metrics_enabled: Arc<AtomicBool>,
    /// Keyboard-interactive (2FA) prompt mailbox shared with the UI.
    pub auth_prompt: Arc<super::auth_prompt::AuthPromptBridge>,
    /// Asciicast recorder slot: `Some` while the session is being recorded.
    /// Cloned into ssh_task at spawn, so the data taps see it.
    pub recorder: Arc<Mutex<Option<crate::terminal::cast::CastRecorder>>>,
    /// AI run-feedback capture slot: `Some` while a confirmed AI command's
    /// output is being captured for the chat. Cloned into ssh_task at spawn,
    /// like the recorder slot.
    pub ai_capture: crate::terminal::ai_capture::AiCaptureSlot,
    /// Job tracker fed by OSC 133 shell-integration marks during parse.
    /// ssh_task writes; the UI polls completions each frame, like the
    /// recorder slot.
    pub jobs: Arc<Mutex<crate::terminal::jobs::JobTracker>>,
    /// ZMODEM tap: watches output for a remote `sz` ZRQINIT and, once armed
    /// or triggered, diverts all output into the transfer bridge. Cloned
    /// into ssh_task at spawn, like the recorder slot. (Windows carries the
    /// same inert slots — see `terminal::zmodem`.)
    pub zmodem_tap: Arc<Mutex<Option<crate::terminal::zmodem::ZmodemTap>>>,
    /// Active ZMODEM transfer bridge (engine thread + its input path).
    pub zmodem_bridge: Arc<Mutex<Option<crate::terminal::zmodem::ZmodemBridge>>>,
    /// Chip state for the UI: what is transferring and how far it got.
    pub zmodem_transfer: Arc<Mutex<Option<crate::terminal::zmodem::ZmodemTransfer>>>,
    /// ZMODEM support probe result for the remote host
    /// ([`ZmodemSupport::to_u8`]; 0 = unknown until the probe lands). Only
    /// probed on platforms with a ZMODEM engine (see `ssh_task`).
    pub zmodem_support: Arc<std::sync::atomic::AtomicU8>,
    /// SFTP subsystem support for the remote host
    /// ([`HostCapability::to_u8`]) — drives the hosts-list badge.
    pub sftp_support: Arc<std::sync::atomic::AtomicU8>,
    /// Agent file channel: command sender for an SFTP session opened ON THIS
    /// connection by `ssh_task` once connected (cleared when the task exits).
    /// The AI agent's remote file store targets exactly this pane's host —
    /// no second connection, no re-auth. `None` while it has not opened (or
    /// the server lacks the subsystem).
    agent_sftp: Arc<Mutex<Option<tokio::sync::mpsc::UnboundedSender<crate::sftp::SftpCommand>>>>,
    /// The server definitively rejected the `sftp` subsystem — the connect
    /// time channel task gave up for good. Surfaced through
    /// [`SshSession::endpoint_watch`] so the agent's file calls fail fast
    /// with the real reason instead of waiting out their timeout.
    agent_sftp_failed: Arc<AtomicBool>,
    /// Handle to the background ssh_task. `Some` while the task may still be
    /// mid-connection; `cancel_connect` aborts it — a task parked inside
    /// `connect_and_authenticate` never reads the Disconnect command, so
    /// without the handle an in-flight TCP dial couldn't be cancelled at all.
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Gate for the task's state writes: flipped false by cancel_connect /
    /// Drop so a task caught mid-poll (abort only takes effect at its next
    /// yield) cannot resurrect Connecting/Authenticating after the session
    /// was already marked Disconnected.
    alive: Arc<AtomicBool>,
}

impl SshSession {
    #[allow(clippy::too_many_arguments)]
    pub fn connect(
        runtime: &tokio::runtime::Runtime,
        host: String,
        port: u16,
        username: String,
        auth: DeferredAuth,
        cols: u16,
        rows: u16,
        startup_commands: Vec<String>,
        keepalive_interval: u32,
        agent_forwarding: bool,
        jump_host: Option<JumpHostInfo>,
        proxy: DeferredProxy,
        record: bool,
    ) -> Self {
        Self::with_scrollback_limit(
            runtime,
            host,
            port,
            username,
            auth,
            cols,
            rows,
            startup_commands,
            crate::terminal::TerminalGrid::DEFAULT_MAX_SCROLLBACK_BYTES,
            keepalive_interval,
            agent_forwarding,
            Vec::new(),
            jump_host,
            proxy,
            record,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_scrollback_limit(
        runtime: &tokio::runtime::Runtime,
        host: String,
        port: u16,
        username: String,
        auth: DeferredAuth,
        cols: u16,
        rows: u16,
        startup_commands: Vec<String>,
        scrollback_limit_bytes: usize,
        keepalive_interval: u32,
        agent_forwarding: bool,
        port_forward_configs: Vec<PortForwardConfig>,
        jump_host: Option<JumpHostInfo>,
        proxy: DeferredProxy,
        record: bool,
    ) -> Self {
        let grid = Arc::new(Mutex::new(TerminalGrid::with_scrollback_limit(
            cols as usize,
            rows as usize,
            scrollback_limit_bytes,
        )));
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let state = Arc::new(Mutex::new(SshConnectionState::Connecting));
        let alive = Arc::new(AtomicBool::new(true));
        let shell_hint = Arc::new(Mutex::new(None::<String>));
        let os_hint = Arc::new(Mutex::new(None::<String>));
        let arch_hint = Arc::new(Mutex::new(None::<String>));
        let port_forwards = Arc::new(Mutex::new(Vec::<PortForward>::new()));
        let notifications = Arc::new(Mutex::new(Vec::<AppNotification>::new()));
        let metrics = Arc::new(Mutex::new(MetricsSnapshot::new()));
        let metrics_enabled = Arc::new(AtomicBool::new(false));
        let zmodem_support = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let sftp_support = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let agent_sftp = Arc::new(Mutex::new(
            None::<tokio::sync::mpsc::UnboundedSender<crate::sftp::SftpCommand>>,
        ));
        let agent_sftp_failed = Arc::new(AtomicBool::new(false));

        let grid_clone = Arc::clone(&grid);
        let state_clone = Arc::clone(&state);
        let alive_clone = Arc::clone(&alive);
        let shell_hint_clone = Arc::clone(&shell_hint);
        let os_hint_clone = Arc::clone(&os_hint);
        let arch_hint_clone = Arc::clone(&arch_hint);
        let port_forwards_clone = Arc::clone(&port_forwards);
        let notifications_clone = Arc::clone(&notifications);
        let metrics_clone = Arc::clone(&metrics);
        let metrics_enabled_clone = Arc::clone(&metrics_enabled);
        let auth_prompt = Arc::new(super::auth_prompt::AuthPromptBridge::new());
        let auth_prompt_clone = Arc::clone(&auth_prompt);
        let recorder = Arc::new(Mutex::new(if record {
            // Zero-loss auto-record: create the recorder BEFORE ssh_task
            // spawns so capture starts at the very first byte of output.
            let title = format!("{username}@{host}");
            let portal_host = if username.is_empty() {
                format!("{host}:{port}")
            } else {
                format!("{username}@{host}:{port}")
            };
            match crate::terminal::cast::new_recording_path(&host).and_then(|path| {
                crate::terminal::cast::CastRecorder::create(
                    &path,
                    cols,
                    rows,
                    Some(title),
                    Some(portal_host),
                )
            }) {
                Ok(rec) => Some(rec),
                Err(e) => {
                    log::warn!("auto-record: failed to open recording file: {e}");
                    None
                }
            }
        } else {
            None
        }));
        let recorder_clone = Arc::clone(&recorder);
        let ai_capture = Arc::new(Mutex::new(None));
        let ai_capture_task = Arc::clone(&ai_capture);
        let jobs = Arc::new(Mutex::new(crate::terminal::jobs::JobTracker::new()));
        let jobs_task = Arc::clone(&jobs);

        // ZMODEM slots — cloned into ssh_task like the recorder.
        let zmodem_tap = Arc::new(Mutex::new(None));
        let zmodem_bridge = Arc::new(Mutex::new(None));
        let zmodem_transfer = Arc::new(Mutex::new(None));
        let zmodem_tap_task = Arc::clone(&zmodem_tap);
        let zmodem_bridge_task = Arc::clone(&zmodem_bridge);
        let zmodem_support_probe = Arc::clone(&zmodem_support);
        let sftp_support_probe = Arc::clone(&sftp_support);
        let agent_sftp_task = Arc::clone(&agent_sftp);
        let agent_sftp_failed_task = Arc::clone(&agent_sftp_failed);

        let task = runtime.spawn(async move {
            Self::ssh_task(
                host,
                port,
                username,
                auth,
                cols,
                rows,
                grid_clone,
                cmd_rx,
                state_clone,
                alive_clone,
                shell_hint_clone,
                os_hint_clone,
                arch_hint_clone,
                startup_commands,
                keepalive_interval,
                agent_forwarding,
                port_forward_configs,
                port_forwards_clone,
                notifications_clone,
                metrics_clone,
                metrics_enabled_clone,
                auth_prompt_clone,
                recorder_clone,
                ai_capture_task,
                jobs_task,
                zmodem_tap_task,
                zmodem_bridge_task,
                zmodem_support_probe,
                sftp_support_probe,
                agent_sftp_task,
                agent_sftp_failed_task,
                jump_host,
                proxy,
            )
            .await;
        });

        Self {
            grid,
            cmd_tx,
            state,
            shell_hint,
            os_hint,
            arch_hint,
            port_forwards,
            notifications,
            metrics,
            metrics_enabled,
            auth_prompt,
            recorder,
            ai_capture,
            jobs,
            zmodem_tap,
            zmodem_bridge,
            zmodem_transfer,
            zmodem_support,
            sftp_support,
            agent_sftp,
            agent_sftp_failed,
            task: Mutex::new(Some(task)),
            alive,
        }
    }

    /// An inert, never-connected session for pane-routing tests — no task is
    /// spawned and the state stays at whatever the test sets it to.
    ///
    /// Lives un-gated (not `#[cfg(test)]`) because the tests that call it
    /// compile in the bin, which links this module non-test — a cfg(test)
    /// item would be invisible there. `#[doc(hidden)]` + `#[allow(dead_code)]`:
    /// no production caller, and the lib's own test build doesn't exercise it.
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn detached_for_test() -> Self {
        Self {
            grid: Arc::new(Mutex::new(TerminalGrid::with_scrollback_limit(
                80,
                24,
                64 * 1024,
            ))),
            cmd_tx: {
                let (tx, _rx) = mpsc::unbounded_channel();
                tx
            },
            state: Arc::new(Mutex::new(SshConnectionState::Connected)),
            shell_hint: Arc::new(Mutex::new(None)),
            os_hint: Arc::new(Mutex::new(None)),
            arch_hint: Arc::new(Mutex::new(None)),
            port_forwards: Arc::new(Mutex::new(Vec::new())),
            notifications: Arc::new(Mutex::new(Vec::new())),
            metrics: Arc::new(Mutex::new(MetricsSnapshot::new())),
            metrics_enabled: Arc::new(AtomicBool::new(false)),
            auth_prompt: Arc::new(super::auth_prompt::AuthPromptBridge::new()),
            recorder: Arc::new(Mutex::new(None)),
            ai_capture: Arc::new(Mutex::new(None)),
            jobs: Arc::new(Mutex::new(crate::terminal::jobs::JobTracker::new())),
            zmodem_tap: Arc::new(Mutex::new(None)),
            zmodem_bridge: Arc::new(Mutex::new(None)),
            zmodem_transfer: Arc::new(Mutex::new(None)),
            zmodem_support: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            sftp_support: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            agent_sftp: Arc::new(Mutex::new(None)),
            agent_sftp_failed: Arc::new(AtomicBool::new(false)),
            task: Mutex::new(None),
            alive: Arc::new(AtomicBool::new(false)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn ssh_task(
        host: String,
        port: u16,
        username: String,
        auth: DeferredAuth,
        cols: u16,
        rows: u16,
        grid: Arc<Mutex<TerminalGrid>>,
        mut cmd_rx: mpsc::UnboundedReceiver<SshCommand>,
        state: Arc<Mutex<SshConnectionState>>,
        alive: Arc<AtomicBool>,
        shell_hint: Arc<Mutex<Option<String>>>,
        os_hint: Arc<Mutex<Option<String>>>,
        arch_hint: Arc<Mutex<Option<String>>>,
        startup_commands: Vec<String>,
        keepalive_interval: u32,
        agent_forwarding: bool,
        port_forward_configs: Vec<PortForwardConfig>,
        port_forwards: Arc<Mutex<Vec<PortForward>>>,
        notifications: Arc<Mutex<Vec<AppNotification>>>,
        metrics: Arc<Mutex<MetricsSnapshot>>,
        metrics_enabled: Arc<AtomicBool>,
        auth_bridge: Arc<super::auth_prompt::AuthPromptBridge>,
        recorder: Arc<Mutex<Option<crate::terminal::cast::CastRecorder>>>,
        ai_capture: crate::terminal::ai_capture::AiCaptureSlot,
        jobs: Arc<Mutex<crate::terminal::jobs::JobTracker>>,
        zmodem_tap: Arc<Mutex<Option<crate::terminal::zmodem::ZmodemTap>>>,
        zmodem_bridge: Arc<Mutex<Option<crate::terminal::zmodem::ZmodemBridge>>>,
        zmodem_support: Arc<std::sync::atomic::AtomicU8>,
        sftp_support: Arc<std::sync::atomic::AtomicU8>,
        agent_sftp: Arc<
            Mutex<Option<tokio::sync::mpsc::UnboundedSender<crate::sftp::SftpCommand>>>,
        >,
        agent_sftp_failed: Arc<AtomicBool>,
        jump_host: Option<JumpHostInfo>,
        proxy: DeferredProxy,
    ) {
        let set_state = |s: SshConnectionState| {
            // `alive=false` (cancel_connect / Drop) is the authoritative
            // "this task is being torn down" gate: abort() only takes effect
            // at the task's next yield, so a mid-poll task could otherwise
            // still overwrite the Disconnected("cancelled") we just wrote.
            if !alive.load(Ordering::Relaxed) {
                return;
            }
            if let Ok(mut st) = state.lock() {
                *st = s;
            }
            // Connection state changes (Connecting → Connected → Disconnected)
            // happen off the UI thread; wake it so the status/banner updates.
            crate::repaint::notify_repaint();
        };

        // 1. Resolve the auth/proxy secrets (keychain spawns, key-file reads)
        //    here in the connect task — never on the UI thread — then
        //    connect + authenticate using the shared helper. The session sits
        //    in Authenticating (its pending state) until this completes.
        set_state(SshConnectionState::Authenticating);
        let auth = crate::config::resolve_deferred_auth(&auth);
        let proxy = crate::config::resolve_deferred_proxy(&proxy);

        // Pre-populate remote forward configs so the Handler callback can route connections
        let remote_fwd_configs: Vec<PortForwardConfig> = port_forward_configs
            .iter()
            .filter(|c| c.kind == ForwardKind::Remote)
            .cloned()
            .collect();
        let remote_fwd_arc = Arc::new(Mutex::new(remote_fwd_configs));

        let mut handle = if let Some(ref jump) = jump_host {
            match connect_via_jump(
                jump,
                &host,
                port,
                &username,
                &auth,
                keepalive_interval,
                agent_forwarding,
                &auth_bridge,
                super::auth::HostKeyPolicy::Learn,
                Arc::clone(&remote_fwd_arc),
            )
            .await
            {
                Ok(h) => h,
                Err(e) => {
                    set_state(SshConnectionState::Error(e));
                    alive.store(false, Ordering::Relaxed);
                    return;
                }
            }
        } else {
            // Without a jump host the proxy applies to the target leg
            // directly; with one, the target rides the jump's tunnel and
            // only the jump's own proxy (jump.proxy) matters.
            match connect_and_authenticate(
                &host,
                port,
                &username,
                &auth,
                keepalive_interval,
                agent_forwarding,
                &auth_bridge,
                Arc::clone(&remote_fwd_arc),
                proxy.as_ref(),
            )
            .await
            {
                Ok(h) => h,
                Err(e) => {
                    set_state(SshConnectionState::Error(e));
                    alive.store(false, Ordering::Relaxed);
                    return;
                }
            }
        };

        // 3. Detect remote shell via a short-lived exec channel — one exec,
        //    not two. `$SHELL` carries the login shell path; when it's
        //    unset/empty (minimal environments), fall back to `$0` — the
        //    shell running the probe — so a usable name still lands instead
        //    of the "sh" guess. printf emits one line per value, so the two
        //    slots split on the first newline.
        let mut shell_var = String::new();
        let mut argv0 = String::new();
        if let Ok(mut exec_ch) = handle.channel_open_session().await {
            if exec_ch
                .exec(false, "printf '%s\\n' \"$SHELL\" \"$0\"")
                .await
                .is_ok()
            {
                // A restricted server may never send EOF; bound the wait
                // so the shell probe can't stall the connection.
                let probe_result = tokio::time::timeout(EXEC_TIMEOUT, async {
                    let mut output = Vec::new();
                    loop {
                        match exec_ch.wait().await {
                            Some(russh::ChannelMsg::Data { data }) => {
                                output.extend_from_slice(&data)
                            }
                            Some(russh::ChannelMsg::Eof)
                            | Some(russh::ChannelMsg::Close)
                            | None => break,
                            _ => {}
                        }
                    }
                    output
                })
                .await;
                if let Ok(output) = probe_result {
                    let text = String::from_utf8_lossy(&output).into_owned();
                    let mut lines = text.lines();
                    shell_var = lines.next().unwrap_or_default().to_string();
                    argv0 = lines.next().unwrap_or_default().to_string();
                }
            }
        }
        if let Some(shell_path) = resolve_remote_shell(&shell_var, &argv0) {
            if let Ok(mut h) = shell_hint.lock() {
                *h = Some(shell_path);
            }
        }

        // 4. Open channel + request PTY + shell
        let mut channel = match handle.channel_open_session().await {
            Ok(ch) => ch,
            Err(e) => {
                set_state(SshConnectionState::Error(format!(
                    "Channel open failed: {}",
                    e
                )));
                alive.store(false, Ordering::Relaxed);
                return;
            }
        };

        if let Err(e) = channel
            .request_pty(false, "xterm-256color", cols as u32, rows as u32, 0, 0, &[])
            .await
        {
            set_state(SshConnectionState::Error(format!(
                "PTY request failed: {}",
                e
            )));
            alive.store(false, Ordering::Relaxed);
            return;
        }

        if agent_forwarding {
            if let Err(e) = channel.agent_forward(false).await {
                log::warn!("Agent forwarding request failed: {}", e);
            }
        }

        if let Err(e) = channel.request_shell(false).await {
            set_state(SshConnectionState::Error(format!(
                "Shell request failed: {}",
                e
            )));
            alive.store(false, Ordering::Relaxed);
            return;
        }

        set_state(SshConnectionState::Connected);

        // Send startup commands
        for cmd in &startup_commands {
            let cmd_line = format!("{}\n", cmd.trim());
            if channel.data(cmd_line.as_bytes()).await.is_err() {
                break;
            }
        }

        // 5. Activate configured remote forwards (-R). tcpip_forward needs
        // &mut Handle, so this must run before the Arc wrap below. Incoming
        // forwarded-tcpip channels are routed via SshClient's remote_forwards
        // table (shared above). Local (-L) and dynamic (-D) forwards are
        // started on demand from the Tunnels tab.
        for cfg in port_forward_configs
            .iter()
            .filter(|c| c.kind == ForwardKind::Remote)
        {
            match handle
                .tcpip_forward(&cfg.remote_host, cfg.remote_port as u32)
                .await
            {
                Ok(allocated) => {
                    // RFC 4254: a reply to a specific-port request carries no
                    // port — russh surfaces that as 0, meaning "the port you
                    // asked for". A port-0 request gets the assigned port back.
                    let bound_port = if allocated == 0 {
                        cfg.remote_port as u32
                    } else {
                        allocated
                    };
                    log::info!(
                        "Remote forward active: {} (port {}) -> {}:{}",
                        cfg.remote_host,
                        bound_port,
                        cfg.local_host,
                        cfg.local_port
                    );
                    let (pf, _cancel_rx) = PortForward::new(cfg.clone());
                    if let Ok(mut ap) = pf.allocated_port.lock() {
                        *ap = Some(bound_port);
                    }
                    if let Ok(mut s) = pf.state.lock() {
                        *s = ForwardState::Active;
                    }
                    if let Ok(mut fwds) = port_forwards.lock() {
                        fwds.push(pf);
                    }
                }
                Err(e) => {
                    log::warn!(
                        "Remote forward request for {}:{} failed: {}",
                        cfg.remote_host,
                        cfg.remote_port,
                        e
                    );
                    let (pf, _cancel_rx) = PortForward::new(cfg.clone());
                    if let Ok(mut s) = pf.state.lock() {
                        *s = ForwardState::Error(format!("tcpip_forward failed: {}", e));
                    }
                    if let Ok(mut fwds) = port_forwards.lock() {
                        fwds.push(pf);
                    }
                }
            }
        }

        let handle = Arc::new(handle);

        // Probe remote OS and architecture (best-effort; failure only means the
        // AI system prompt degrades to "unknown", never that connection fails).
        // Done after Arc wrapping so we can reuse `exec_command(&handle, ..)`.
        // Spawned, not awaited: three serial probes would serialize their full
        // round-trips before the sftp/agent channels open below; concurrent
        // channels make the slowest probe the only latency that matters.
        let probe_handle = Arc::clone(&handle);
        let probe_os_hint = Arc::clone(&os_hint);
        tokio::spawn(async move {
            if let Ok(os) = exec_command(&probe_handle, "uname -s").await {
                let os = os.trim().to_string();
                if !os.is_empty() {
                    if let Ok(mut h) = probe_os_hint.lock() {
                        *h = Some(os);
                    }
                }
            }
        });
        let probe_handle = Arc::clone(&handle);
        let probe_arch_hint = Arc::clone(&arch_hint);
        tokio::spawn(async move {
            if let Ok(arch) = exec_command(&probe_handle, "uname -m").await {
                let arch = arch.trim().to_string();
                if !arch.is_empty() {
                    if let Ok(mut h) = probe_arch_hint.lock() {
                        *h = Some(arch);
                    }
                }
            }
        });

        // ZMODEM support: both sz and rz must be on the remote PATH.
        // `command -v` is POSIX; `echo yes` marks success because
        // exec_command only returns stdout. Exec failing (hardened servers
        // may disable it) leaves Unknown — the interactive shell may still
        // run sz, so a probe error must never claim Missing. Probed only
        // where a local engine exists to use the answer (see zmodem facade).
        if crate::terminal::zmodem::platform_supports_zmodem() {
            let probe_handle = Arc::clone(&handle);
            let probe_zmodem = Arc::clone(&zmodem_support);
            tokio::spawn(async move {
                if let Ok(out) = exec_command(
                    &probe_handle,
                    "command -v sz >/dev/null 2>&1 && command -v rz >/dev/null 2>&1 && echo yes",
                )
                .await
                {
                    let support = if out.trim() == "yes" {
                        crate::terminal::zmodem::ZmodemSupport::Available
                    } else {
                        crate::terminal::zmodem::ZmodemSupport::Missing
                    };
                    probe_zmodem.store(support.to_u8(), Ordering::Relaxed);
                    // The context menu greys out once this lands — wake the UI.
                    crate::repaint::notify_repaint();
                }
            });
        }

        // SFTP subsystem support: open a throwaway session channel and
        // ask for the subsystem — the server's Success/Failure reply is
        // the whole answer. Probe failure (channel never answered) leaves
        // Unknown: never claim Missing on our own transport trouble.
        // Spawned, not awaited: a server that never answers a subsystem
        // request (the 10 s timeout only bounds this task) must not delay
        // ssh_task's entry into its select loop.
        let probe_handle = Arc::clone(&handle);
        let probe_sftp_support = Arc::clone(&sftp_support);
        tokio::spawn(async move {
            let Ok(mut channel) = probe_handle.channel_open_session().await else {
                return;
            };
            let verdict = if channel.request_subsystem(true, "sftp").await.is_err() {
                Some(false)
            } else {
                match tokio::time::timeout(std::time::Duration::from_secs(10), channel.wait()).await
                {
                    Ok(Some(russh::ChannelMsg::Success)) => Some(true),
                    Ok(Some(russh::ChannelMsg::Failure)) => Some(false),
                    _ => None,
                }
            };
            let _ = channel.close().await;
            if let Some(ok) = verdict {
                let cap = if ok {
                    crate::ssh::capability::HostCapability::Available
                } else {
                    crate::ssh::capability::HostCapability::Missing
                };
                probe_sftp_support.store(cap.to_u8(), Ordering::Relaxed);
                // The hosts-list badge appears once this lands.
                crate::repaint::notify_repaint();
            }
        });

        // Local forwards are no longer auto-started on connect — use the
        // Tunnels tab (Start button → start_port_forward) instead.
        // The loop that used to spawn_local_forward here has been removed.

        // 5b. Metrics collection loop (spawned, non-blocking).
        // Gated by `metrics_enabled` — the UI only raises it while the
        // Metrics tab of the tools drawer is visible. A disabled session
        // costs zero remote execs: no channel opens, no traffic competing
        // with interactive I/O (a standing 5 s exec loop head-of-line
        // blocks a slow link and makes the terminal feel stuck). The 1 s
        // tick keeps enable→first-sample latency ~1 s at no network cost.
        let metrics_handle = Arc::clone(&handle);
        let metrics_arc = Arc::clone(&metrics);
        let metrics_gate = Arc::clone(&metrics_enabled);

        // 5b-bis. Agent file channel: open the SFTP subsystem on THIS
        // connection (no re-auth) so the AI agent's file tools target the
        // pane's own host. Best-effort with retries: a slow server or a
        // transient channel-open refusal (e.g. MaxSessions) must not leave
        // the agent without a file endpoint for the whole session, so
        // transient failures are retried every 5 s until the channel opens
        // or the connection dies (the `alive` check also kills the loop on
        // teardown). A definitive subsystem rejection stops the loop — the
        // server simply does not offer sftp-server and no retry can change
        // that; the slot stays empty and the agent's remote calls report
        // "no remote session connected" instead of silently falling back to
        // the local machine.
        let agent_slot = Arc::clone(&agent_sftp);
        let agent_handle = Arc::clone(&handle);
        let agent_alive = Arc::clone(&alive);
        let agent_failed = Arc::clone(&agent_sftp_failed);
        tokio::spawn(async move {
            let mut attempts = 0u32;
            loop {
                let opened = tokio::time::timeout(EXEC_TIMEOUT, async {
                    crate::sftp::open_agent_sftp(&agent_handle).await
                })
                .await;
                match opened {
                    Ok(Ok(sftp)) => {
                        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                        tokio::spawn(crate::sftp::agent_sftp_dispatcher(sftp, rx));
                        if let Ok(mut slot) = agent_slot.lock() {
                            *slot = Some(tx);
                        }
                        return;
                    }
                    Ok(Err(e)) if agent_sftp_error_is_final(&e) => {
                        log::info!("Agent SFTP channel unavailable: {e}");
                        // Record the definitive refusal so the agent's
                        // endpoint watch fails its calls immediately instead
                        // of treating the missing channel as still pending.
                        agent_failed.store(true, Ordering::Relaxed);
                        return;
                    }
                    // Transient: retry until it opens or the session ends.
                    // First failure logs at info, repeats at debug so a
                    // flapping server cannot spam the log.
                    Ok(Err(e)) => {
                        if attempts == 0 {
                            log::info!("Agent SFTP channel open failed ({e}); retrying every 5s");
                        } else {
                            log::debug!("Agent SFTP channel open failed ({e}); retrying");
                        }
                    }
                    Err(_) => {
                        if attempts == 0 {
                            log::info!("Agent SFTP channel open timed out; retrying every 5s");
                        } else {
                            log::debug!("Agent SFTP channel open timed out; retrying");
                        }
                    }
                }
                if !agent_alive.load(Ordering::Relaxed) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                if !agent_alive.load(Ordering::Relaxed) {
                    return;
                }
                attempts += 1;
            }
        });
        tokio::spawn(async move {
            let mut last_poll: Option<std::time::Instant> = None;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                if !metrics_gate.load(Ordering::Relaxed) {
                    continue;
                }
                if last_poll.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(5)) {
                    continue;
                }
                last_poll = Some(std::time::Instant::now());
                let cmd = "echo =M=; grep -E 'MemTotal|MemAvailable' /proc/meminfo; \
                           echo =N=; cat /proc/net/dev; echo =L=; cat /proc/loadavg; \
                           echo =C=; head -n1 /proc/stat";
                if let Ok(out) = exec_command(&metrics_handle, cmd).await {
                    if let Ok(mut snap) = metrics_arc.lock() {
                        match crate::terminal::metrics::parse_remote(&out, &mut snap) {
                            Some(_) => {}
                            None => {
                                // Exec succeeded but nothing parsed: the host
                                // has no Linux /proc (macOS/BSD). Flag the
                                // snapshot and stop polling — /proc will not
                                // appear mid-session, so re-running the probe
                                // every 5 s would only burn exec channels.
                                snap.unavailable = true;
                                crate::repaint::notify_repaint();
                                break;
                            }
                        }
                    }
                    // Metrics snapshots change independently of terminal
                    // output; wake the UI so the drawer keeps animating.
                    crate::repaint::notify_repaint();
                }
            }
        });

        // 6. Main I/O loop
        let mut parser = vte::Parser::new();
        let mut attrs = CellAttrs::default();

        loop {
            tokio::select! {
                // Periodic health check: if no activity for 30s, the keepalive
                // should have caught a dead connection. If we still haven't
                // received anything, the transport is likely stuck.
                _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {
                    // Keepalive handles transport liveness. This branch just
                    // ensures the select! doesn't block indefinitely if both
                    // channel.wait() and cmd_rx are idle.
                    if !alive.load(Ordering::Relaxed) {
                        break;
                    }
                }
                msg = channel.wait() => {
                    match msg {
                        // stdout and stderr share one render path: ZMODEM
                        // diversion first, then VTE/recorder/AI taps.
                        Some(russh::ChannelMsg::Data { data })
                        | Some(russh::ChannelMsg::ExtendedData { data, .. }) => {
                            // ZMODEM diversion must run BEFORE the VTE parse
                            // and the asciicast tap so binary protocol frames
                            // never reach scrollback or the recording. The
                            // emit closure is the ONLY render path for this
                            // chunk — on diversion it may receive just the
                            // non-protocol prefix, so `data` must never be
                            // parsed again after route_chunk returns.
                            // (Windows: route_chunk is a passthrough — the
                            // engine lives in zmodem/unix.rs.)
                            let diverted = crate::terminal::zmodem::route_chunk(
                                &zmodem_tap,
                                &zmodem_bridge,
                                &data,
                                |bytes| {
                                    // Display rewrite → VTE parse → version bump →
                                    // asciicast tap → AI capture tap live in one
                                    // shared choreography with the local PTY reader
                                    // (terminal::feed_chunk) so the two paths can't drift.
                                    crate::terminal::feed_chunk(
                                        &mut parser,
                                        &mut attrs,
                                        &grid,
                                        &recorder,
                                        &ai_capture,
                                        &jobs,
                                        bytes,
                                    );
                                },
                            );
                            // Wake the UI: new output painted, or the
                            // transfer progress counter moved.
                            crate::repaint::notify_repaint();
                            if diverted == crate::terminal::zmodem::ChunkRoute::Diverted {
                                continue;
                            }
                        }
                        Some(russh::ChannelMsg::Eof) | Some(russh::ChannelMsg::Close) | None => {
                            set_state(SshConnectionState::Disconnected("Session ended".into()));
                            alive.store(false, Ordering::Relaxed);
                            break;
                        }
                        _ => {}
                    }
                }
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(SshCommand::Write(data)) => {
                            if let Err(e) = channel.data(&data[..]).await {
                                log::warn!("SSH write failed, connection lost: {}", e);
                                set_state(SshConnectionState::Disconnected("Write failed".into()));
                                alive.store(false, Ordering::Relaxed);
                                break;
                            }
                        }
                        Some(SshCommand::Resize { cols, rows }) => {
                            if let Err(e) = channel.window_change(cols, rows, 0, 0).await {
                                log::warn!("SSH resize failed, connection lost: {}", e);
                                set_state(SshConnectionState::Disconnected("Resize failed".into()));
                                alive.store(false, Ordering::Relaxed);
                                break;
                            }
                            if let Ok(mut g) = grid.lock() {
                                g.resize(cols as usize, rows as usize);
                            }
                        }
                        Some(SshCommand::StartPortForward(cfg)) => {
                            match cfg.kind {
                                ForwardKind::Local | ForwardKind::Dynamic => {
                                    Self::spawn_forward(
                                        Arc::clone(&handle),
                                        cfg,
                                        &port_forwards,
                                        &notifications,
                                    );
                                }
                                ForwardKind::Remote => {
                                    // tcpip_forward needs &mut Handle, gone after Arc
                                    // wrapping — remote forwards activate at connect time.
                                    log::warn!("Remote forward cannot start after connection (requires &mut Handle)");
                                    let (pf, _cancel_rx) = PortForward::new(cfg);
                                    if let Ok(mut s) = pf.state.lock() {
                                        *s = ForwardState::Error(
                                            "Remote forwards are set up when connecting — reconnect to change them".into(),
                                        );
                                    }
                                    if let Ok(mut fwds) = port_forwards.lock() {
                                        fwds.push(pf);
                                    }
                                }
                            }
                        }
                        Some(SshCommand::StopPortForward(cfg)) => {
                            // Find matching port forward by full config (not just index)
                            let mut stopped_index = None;
                            let mut remote_cancel: Option<(String, u32)> = None;
                            if let Ok(mut fwds) = port_forwards.lock() {
                                for (idx, pf) in fwds.iter().enumerate() {
                                    if pf.config == cfg {
                                        pf.stop();
                                        stopped_index = Some(idx);
                                        if cfg.kind == ForwardKind::Remote {
                                            // cancel_tcpip_forward takes &self, so the
                                            // Arc<Handle> works — tell the server to stop
                                            // listening. Await happens after the lock drops.
                                            if let Ok(ap) = pf.allocated_port.lock() {
                                                if let Some(port) = *ap {
                                                    remote_cancel = Some((cfg.remote_host.clone(), port));
                                                }
                                            }
                                        }
                                        break;
                                    }
                                }

                                // Clean up: remove stopped forwards from the Vec
                                if let Some(idx) = stopped_index {
                                    fwds.remove(idx);
                                }
                            }
                            if let Some((host, port)) = remote_cancel {
                                match handle.cancel_tcpip_forward(&host, port).await {
                                    Ok(_) => log::info!(
                                        "Remote forward cancelled on server: {}:{}",
                                        host, port
                                    ),
                                    Err(e) => log::warn!(
                                        "cancel_tcpip_forward for {}:{} failed: {}",
                                        host, port, e
                                    ),
                                }
                            }
                        }
                        Some(SshCommand::Disconnect) | None => {
                            // Stop all port forwards and clean up the Vec
                            if let Ok(mut fwds) = port_forwards.lock() {
                                for pf in fwds.iter() {
                                    pf.stop();
                                }
                                fwds.clear();
                            }
                            let _ = channel.eof().await;
                            let _ = channel.close().await;
                            set_state(SshConnectionState::Disconnected("User disconnected".into()));
                            alive.store(false, Ordering::Relaxed);
                            break;
                        }
                    }
                }
            }
        }

        // ── Release bound ports on every exit path ──
        // The main loop `break`s on organic disconnects (remote Eof/Close,
        // write/resize failure, cmd channel closed) as well as the explicit
        // `Disconnect` command. Each local forward holds a bound TcpListener
        // in a spawned task until its cancel signal fires, so leaving this
        // cleanup only in the `Disconnect` arm leaked the bound ports after
        // an abrupt disconnect. Stop and clear them unconditionally here so
        // any session teardown frees the listener.
        if let Ok(mut fwds) = port_forwards.lock() {
            for pf in fwds.iter() {
                pf.stop();
            }
            fwds.clear();
        }

        // The agent file channel dies with the connection: drop the sender
        // so the dispatcher task drains out and the UI stops offering it.
        if let Ok(mut slot) = agent_sftp.lock() {
            *slot = None;
        }
    }

    /// Spawn a local port forward task and track it in port_forwards.
    fn spawn_forward(
        handle: Arc<russh::client::Handle<SshClient>>,
        cfg: PortForwardConfig,
        port_forwards: &Arc<Mutex<Vec<PortForward>>>,
        notifications: &Arc<Mutex<Vec<AppNotification>>>,
    ) {
        let (pf, cancel_rx) = PortForward::new(cfg.clone());
        let fwd_state = Arc::clone(&pf.state);

        if let Ok(mut fwds) = port_forwards.lock() {
            fwds.push(pf);
        }

        let notifications = Arc::clone(notifications);
        tokio::spawn(async move {
            match cfg.kind {
                ForwardKind::Dynamic => {
                    start_dynamic_forward(handle, cfg, fwd_state, cancel_rx, notifications).await;
                }
                _ => {
                    start_local_forward(handle, cfg, fwd_state, cancel_rx, notifications).await;
                }
            }
        });
    }

    pub fn write(&self, data: &[u8]) -> std::io::Result<()> {
        let _ = self.cmd_tx.send(SshCommand::Write(data.to_vec()));
        Ok(())
    }

    pub fn get_grid(&self) -> Arc<Mutex<TerminalGrid>> {
        Arc::clone(&self.grid)
    }

    pub fn resize(&self, cols: u16, rows: u16) -> std::io::Result<()> {
        let _ = self.cmd_tx.send(SshCommand::Resize {
            cols: cols as u32,
            rows: rows as u32,
        });
        Ok(())
    }

    pub fn get_shell_hint(&self) -> Option<String> {
        self.shell_hint.lock().ok().and_then(|h| h.clone())
    }

    /// ZMODEM support on the remote host (Unknown until the probe lands).
    pub fn zmodem_support(&self) -> crate::terminal::zmodem::ZmodemSupport {
        crate::terminal::zmodem::ZmodemSupport::from_u8(
            self.zmodem_support
                .load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// SFTP subsystem support on the remote host (Unknown until probed).
    pub fn sftp_support(&self) -> crate::ssh::capability::HostCapability {
        crate::ssh::capability::HostCapability::from_u8(
            self.sftp_support.load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// Enable/disable remote metrics polling. Called by the UI every
    /// frame — enabled only while the Metrics tab of the tools drawer is
    /// the visible view for this session.
    pub fn set_metrics_enabled(&self, enabled: bool) {
        self.metrics_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn connection_state(&self) -> SshConnectionState {
        self.state
            .lock()
            .map(|s| s.clone())
            .unwrap_or(SshConnectionState::Error("Lock poisoned".into()))
    }

    /// The agent file channel's command sender while one is open on this
    /// connection — `None` before it opens, after the session ends, or when
    /// the server lacks the SFTP subsystem.
    /// A thread-safe watcher for the AI agent's remote endpoint, derived
    /// from this session's own state cells. The agent store consults it at
    /// call time (see [`crate::agent::store::RemoteEndpointWatch`]), so a
    /// turn issued while the connection is still coming up waits for it
    /// instead of failing on a send-time snapshot. The watcher outlives the
    /// session harmlessly: the cells are `Arc`s, frozen at the last write
    /// after teardown.
    pub fn endpoint_watch(&self) -> AgentEndpointWatch {
        AgentEndpointWatch {
            state: Arc::clone(&self.state),
            slot: Arc::clone(&self.agent_sftp),
            failed: Arc::clone(&self.agent_sftp_failed),
            alive: Arc::clone(&self.alive),
        }
    }

    /// Pre-install an agent file channel without a live connection — tests
    /// only, so pane-routing tests can exercise the context builder. (Same
    /// un-gated `#[doc(hidden)]` rationale as [`Self::detached_for_test`].)
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn install_agent_sftp_for_test(
        &self,
        tx: tokio::sync::mpsc::UnboundedSender<crate::sftp::SftpCommand>,
    ) {
        if let Ok(mut slot) = self.agent_sftp.lock() {
            *slot = Some(tx);
        }
    }

    pub fn disconnect(&self) {
        let _ = self.cmd_tx.send(SshCommand::Disconnect);
    }

    /// Abort an in-flight connection attempt (Cancel on the connecting
    /// overlay). The session stays alive in the `Disconnected` state, so the
    /// pane switches to the reconnect banner and the tab is kept — unlike
    /// closing the pane, this can never take other tabs down with it.
    ///
    /// While Connecting/Authenticating the ssh_task is parked inside
    /// `connect_and_authenticate` (TCP dial / key exchange / auth) and does
    /// NOT read the command channel — a Disconnect command would only be
    /// seen after the dial eventually succeeded or timed out. Aborting the
    /// task is the only prompt way out; the socket simply drops with the
    /// future. Once connected, falls back to the ordinary Disconnect path.
    pub fn cancel_connect(&self) {
        if matches!(
            self.connection_state(),
            SshConnectionState::Connecting | SshConnectionState::Authenticating
        ) {
            // Gate the task's state writes FIRST: abort() takes effect at the
            // task's next yield, so a task mid-poll could otherwise overwrite
            // the Disconnected below after we've already cancelled it.
            self.alive.store(false, Ordering::Relaxed);
            if let Ok(mut slot) = self.task.lock() {
                if let Some(task) = slot.take() {
                    task.abort();
                }
            }
            // Also drop any pending 2FA round: with the task gone nothing
            // will consume it, and the prompt window must not linger.
            self.auth_prompt.cancel();
            if let Ok(mut st) = self.state.lock() {
                *st = SshConnectionState::Disconnected("cancelled".to_string());
            }
            crate::repaint::notify_repaint();
        } else {
            self.disconnect();
        }
    }

    /// Abort the background ssh_task when the session is still mid-connection
    /// (called from Drop). Otherwise a closed pane leaves the dial running to
    /// completion in the background.
    fn abort_task_if_parked(&self) {
        self.alive.store(false, Ordering::Relaxed);
        if let Ok(mut slot) = self.task.lock() {
            if let Some(task) = slot.take() {
                task.abort();
            }
        }
    }

    /// Start a port forward on this session (sent as a command to the async task)
    pub fn start_port_forward(&self, config: PortForwardConfig) {
        let _ = self.cmd_tx.send(SshCommand::StartPortForward(config));
    }

    /// Stop a port forward by index
    pub fn stop_port_forward(&self, config: PortForwardConfig) {
        let _ = self.cmd_tx.send(SshCommand::StopPortForward(config));
    }

    /// Get the current list of port forward states
    #[allow(dead_code)] // integration tests (tests/ssh_2fa_tests.rs); bin reads port_forwards directly
    pub fn get_port_forward_states(&self) -> Vec<(PortForwardConfig, ForwardState)> {
        self.port_forwards
            .lock()
            .ok()
            .map(|fwds| {
                fwds.iter()
                    .map(|pf| (pf.config.clone(), pf.current_state()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Drain pending notifications from the session
    pub fn drain_notifications(&self) -> Vec<AppNotification> {
        self.notifications
            .lock()
            .map(|mut ns| std::mem::take(&mut *ns))
            .unwrap_or_default()
    }

    /// Record a resize event into the active asciicast, if any.
    pub fn record_resize(&self, cols: u16, rows: u16) {
        if let Ok(mut slot) = self.recorder.lock() {
            if let Some(rec) = slot.as_mut() {
                rec.resize(cols, rows);
            }
        }
    }

    // ── ZMODEM ───────────────────────────────────────────────────────────
    //
    // Slot readers (support/cancel/bytes) are shared below with no platform
    // difference. On Windows the engine entry points exist but refuse (the
    // engine is unix-only — see terminal::zmodem), and the UI hides the
    // menu items via `zmodem::platform_supports_zmodem()`.

    /// Sink for the ZMODEM engine: protocol frames go through the command
    /// channel as writes, landing in THIS session's shell channel only
    /// (broadcast mode never sees them).
    fn make_zmodem_sink(&self) -> std::io::Result<crate::terminal::zmodem::SessionWriter> {
        let tx = self.cmd_tx.clone();
        Ok(crate::terminal::zmodem::SessionWriter::new(move |data| {
            tx.send(SshCommand::Write(data.to_vec())).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::BrokenPipe, "ssh command channel closed")
            })
        }))
    }

    /// Start a ZMODEM upload of `path` to the remote host. Arms the tap (all
    /// output diverts) and spawns the transfer engine, which types `rz\r`
    /// into the remote shell itself and runs the ZRQINIT → ZRINIT handshake.
    pub fn start_zmodem_upload(&self, path: std::path::PathBuf) -> std::io::Result<()> {
        use crate::terminal::zmodem::{TransferRequest, ZmodemBridge};
        if !crate::terminal::zmodem::platform_supports_zmodem() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "ZMODEM is not available on this platform",
            ));
        }
        self.cancel_zmodem();
        let sink = self.make_zmodem_sink()?;
        let mut tap = crate::terminal::zmodem::ZmodemTap::new();
        let held = tap.arm();
        *self
            .zmodem_tap
            .lock()
            .map_err(|_| std::io::Error::other("zmodem tap lock poisoned"))? = Some(tap);
        let mut bridge = ZmodemBridge::spawn(
            TransferRequest::Upload { path },
            sink,
            Arc::clone(&self.zmodem_transfer),
        );
        if !held.is_empty() {
            bridge.feed(&held);
        }
        *self
            .zmodem_bridge
            .lock()
            .map_err(|_| std::io::Error::other("zmodem bridge lock poisoned"))? = Some(bridge);
        Ok(())
    }

    /// Start a ZMODEM download of remote `remote_path` into `local_dir`:
    /// arm a passive tap, spawn a waiting bridge, then type `sz '<path>'`
    /// so the remote side announces itself and the tap triggers the engine
    /// on its first frame.
    pub fn start_zmodem_download(
        &self,
        remote_path: &str,
        local_dir: std::path::PathBuf,
    ) -> std::io::Result<()> {
        use crate::terminal::zmodem::{shell_quote_single, TransferRequest, ZmodemBridge};
        if !crate::terminal::zmodem::platform_supports_zmodem() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "ZMODEM is not available on this platform",
            ));
        }
        self.cancel_zmodem();
        let sink = self.make_zmodem_sink()?;
        *self
            .zmodem_tap
            .lock()
            .map_err(|_| std::io::Error::other("zmodem tap lock poisoned"))? =
            Some(crate::terminal::zmodem::ZmodemTap::new());
        let bridge = ZmodemBridge::spawn(
            TransferRequest::Download {
                output_dir: local_dir,
            },
            sink,
            Arc::clone(&self.zmodem_transfer),
        );
        *self
            .zmodem_bridge
            .lock()
            .map_err(|_| std::io::Error::other("zmodem bridge lock poisoned"))? = Some(bridge);
        self.write(format!("sz {}\r", shell_quote_single(remote_path)).as_bytes())
    }

    /// Abort any ZMODEM transfer on this session (no-op when idle).
    pub fn cancel_zmodem(&self) {
        if let Ok(mut b) = self.zmodem_bridge.lock() {
            if let Some(bridge) = b.as_mut() {
                bridge.cancel();
            }
            *b = None;
        }
        if let Ok(mut t) = self.zmodem_tap.lock() {
            if let Some(tap) = t.as_mut() {
                tap.reset();
            }
        }
        // The transfer slot keeps its final state for the status chip until
        // the next transfer replaces it.
    }

    /// Bytes transferred so far by the active bridge (0 when idle).
    pub fn zmodem_bytes(&self) -> u64 {
        self.zmodem_bridge
            .lock()
            .ok()
            .and_then(|b| b.as_ref().map(|bridge| bridge.bytes()))
            .unwrap_or(0)
    }
}

impl Drop for SshSession {
    fn drop(&mut self) {
        // Wake a task parked on a 2FA prompt before tearing down the
        // transport — auth-stage tasks don't read the Disconnect command.
        self.auth_prompt.cancel();
        // Same reason: a task still dialing can't consume the Disconnect
        // command either — abort it outright so closing the pane (or the
        // app) doesn't leave the dial running in the background. Connected
        // sessions keep the graceful Disconnect-command teardown.
        if matches!(
            self.connection_state(),
            SshConnectionState::Connecting | SshConnectionState::Authenticating
        ) {
            self.abort_task_if_parked();
        }
        self.disconnect();
    }
}

/// Test SSH connectivity: connect + authenticate without opening a shell.
/// Returns Ok(message) on success or Err(message) on failure.
pub async fn test_connection(
    host: String,
    port: u16,
    username: String,
    auth: ResolvedAuth,
    keepalive_interval: u32,
    agent_forwarding: bool,
    proxy: Option<ResolvedProxy>,
) -> Result<String, String> {
    // The test dialog has no UI for OTP entry: refuse prompts so 2FA
    // hosts report an actionable error instead of hanging.
    let _handle = connect_and_authenticate(
        &host,
        port,
        &username,
        &auth,
        keepalive_interval,
        agent_forwarding,
        &super::auth_prompt::AuthPromptBridge::decline(),
        // The test dialog never forwards ports.
        Arc::new(Mutex::new(Vec::new())),
        proxy.as_ref(),
    )
    .await?;
    Ok("Connection successful! Authentication passed.".to_string())
}

/// Remove a host key from the user's known_hosts file.
/// This is useful when a server's host key has changed.
/// Returns Ok(lines_removed) on success or Err(message) on failure.
pub fn remove_known_hosts_key(host: &str, port: u16) -> Result<usize, String> {
    use std::fs::File;
    use std::io::{BufRead, BufReader};

    // Resolve the known_hosts path via dirs::home_dir rather than $HOME —
    // HOME is normally unset on Windows (USERPROFILE is the equivalent),
    // and dirs handles both.
    let home = dirs::home_dir().ok_or_else(|| "Failed to get home directory".to_string())?;
    let known_hosts_path = home.join(".ssh").join("known_hosts");

    // Read the existing known_hosts file
    let file = File::open(&known_hosts_path);
    if file.is_err() {
        return Err("known_hosts file not found".to_string());
    }

    let reader = BufReader::new(file.unwrap());
    let mut lines = Vec::new();
    let mut removed_count = 0;

    // Parse each line and filter out matching entries
    for line in reader.lines() {
        let line = line.map_err(|e| format!("Failed to read known_hosts: {}", e))?;
        let trimmed = line.trim();

        // Skip empty lines and comments
        if trimmed.is_empty() || trimmed.starts_with('#') {
            lines.push(line);
            continue;
        }

        // Parse the host pattern from the line
        // Format: [host]:port keytype keydata OR host keytype keydata
        let host_pattern = if let Some(stripped_hash) = trimmed.strip_prefix("@") {
            // Hashed hostname entry - skip as we can't easily parse it
            // These entries start with "|1|..." or similar
            if stripped_hash.starts_with('|') {
                lines.push(line);
                continue;
            }
            stripped_hash.split_whitespace().next().unwrap_or("")
        } else {
            trimmed.split_whitespace().next().unwrap_or("")
        };

        // Check if this line matches our host:port
        let matches = if host_pattern.contains(':') {
            // Pattern already includes port like "[host]:port"
            let expected = format!("[{}]:{}", host, port);
            host_pattern == expected
        } else {
            // Pattern is just hostname or "[hostname]"
            let clean_pattern = host_pattern.trim_start_matches('[').trim_end_matches(']');
            let expected = if port == 22 {
                host.to_string()
            } else {
                format!("[{}]:{}", host, port)
            };
            clean_pattern == host || host_pattern == expected
        };

        if matches {
            removed_count += 1;
        } else {
            lines.push(line);
        }
    }

    if removed_count == 0 {
        return Err("No matching host key found in known_hosts".to_string());
    }

    // Write back the filtered lines atomically (temp + fsync + rename, 0600)
    // so a crash mid-write can't leave known_hosts truncated or world-readable.
    let mut contents = String::new();
    for line in lines {
        contents.push_str(&line);
        contents.push('\n');
    }
    crate::config::atomic_write_private_file(&known_hosts_path, contents.as_bytes())
        .map_err(|e| format!("Failed to write known_hosts: {}", e))?;

    Ok(removed_count)
}

#[cfg(test)]
mod tests {
    use super::{agent_sftp_error_is_final, resolve_remote_shell};

    #[test]
    fn prefers_shell_var_when_set() {
        assert_eq!(
            resolve_remote_shell("/bin/zsh", "/bin/zsh"),
            Some("/bin/zsh".to_string())
        );
        // Even when $0 disagrees, $SHELL is the configured login shell.
        assert_eq!(
            resolve_remote_shell("/usr/local/bin/bash", "sh"),
            Some("/usr/local/bin/bash".to_string())
        );
    }

    #[test]
    fn falls_back_to_argv0_when_shell_var_empty() {
        // The core robustness case: $SHELL unset → the probe running shell.
        assert_eq!(
            resolve_remote_shell("", "/bin/zsh"),
            Some("/bin/zsh".to_string())
        );
        assert_eq!(resolve_remote_shell("", "zsh"), Some("zsh".to_string()));
    }

    #[test]
    fn trims_whitespace_and_skips_blank() {
        // Leading/trailing whitespace is stripped; whitespace-only counts as
        // empty and falls through to the next candidate.
        assert_eq!(
            resolve_remote_shell("  /bin/zsh \n", "zsh"),
            Some("/bin/zsh".to_string())
        );
        assert_eq!(
            resolve_remote_shell("   ", "/bin/bash"),
            Some("/bin/bash".to_string())
        );
        assert_eq!(
            resolve_remote_shell(" \t ", "\n zsh "),
            Some("zsh".to_string())
        );
    }

    #[test]
    fn both_empty_resolves_none() {
        assert_eq!(resolve_remote_shell("", ""), None);
        assert_eq!(resolve_remote_shell("   ", "\n\t"), None);
    }

    #[test]
    fn agent_sftp_subsystem_rejection_is_final() {
        // open_agent_sftp maps the server's subsystem refusal to this string;
        // retrying a server without sftp-server cannot succeed.
        assert!(agent_sftp_error_is_final(
            "SFTP subsystem request failed: unknown subsystem"
        ));
    }

    #[test]
    fn agent_sftp_transient_errors_are_retryable() {
        // Channel-open refusals (MaxSessions), timeouts surfacing as session
        // setup failures — all worth retrying.
        assert!(!agent_sftp_error_is_final("Channel open failed: dismissed"));
        assert!(!agent_sftp_error_is_final(
            "SFTP session failed: disconnected"
        ));
    }

    #[test]
    fn endpoint_watch_tracks_pending_ready_and_failed() {
        use super::{SshConnectionState, SshSession};
        use crate::agent::store::RemoteEndpointPoll;

        let sess = SshSession::detached_for_test();
        let watch = sess.endpoint_watch();
        // A torn-down session (alive=false) fails immediately.
        match watch.poll() {
            RemoteEndpointPoll::Failed(e) => assert!(e.contains("no longer active"), "got: {e}"),
            _ => panic!("expected Failed for a dead session"),
        }

        sess.alive.store(true, std::sync::atomic::Ordering::Relaxed);
        // Connected but the channel not open yet → Pending: file calls wait.
        match watch.poll() {
            RemoteEndpointPoll::Pending(e) => assert!(e.contains("opening"), "got: {e}"),
            _ => panic!("expected Pending for a live session without a channel"),
        }

        // Connecting and authenticating states stay pending too.
        *sess.state.lock().unwrap() = SshConnectionState::Connecting;
        assert!(matches!(watch.poll(), RemoteEndpointPoll::Pending(_)));

        // Disconnected / errored sessions fail with their real reason.
        *sess.state.lock().unwrap() = SshConnectionState::Disconnected("conn reset".into());
        match watch.poll() {
            RemoteEndpointPoll::Failed(e) => assert!(e.contains("disconnected"), "got: {e}"),
            _ => panic!("expected Failed for a disconnected session"),
        }

        // A definitive subsystem rejection fails fast even though the
        // session itself is Connected — no waiting out the timeout.
        *sess.state.lock().unwrap() = SshConnectionState::Connected;
        sess.agent_sftp_failed
            .store(true, std::sync::atomic::Ordering::Relaxed);
        match watch.poll() {
            RemoteEndpointPoll::Failed(e) => assert!(e.contains("subsystem"), "got: {e}"),
            _ => panic!("expected Failed for a subsystem rejection"),
        }

        // A live channel wins over every other state.
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        sess.install_agent_sftp_for_test(tx);
        assert!(matches!(watch.poll(), RemoteEndpointPoll::Ready(_)));
    }
}
