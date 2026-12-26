//! Cancel-during-connect regression tests.
//!
//! Bug: clicking Cancel on the connecting overlay used to close the pane,
//! which both panicked the whole app (stale tab index after the mid-frame
//! tab removal) and, on a single-tab layout, did nothing at all — leaving a
//! hanging dial with no way out. The overlay now calls
//! [`portal::ssh::SshSession::cancel_connect`]; these tests pin its contract:
//!
//! * mid-handshake: the ssh_task is aborted (it never reads the command
//!   channel while dialing) and the session lands in `Disconnected`.
//! * already connected: cancel falls back to the graceful Disconnect path.
//!
//! One owned runtime drives both the session task and the polling loop
//! (a nested runtime inside `#[tokio::test]` panics on drop).

mod mock_russh_server;

use std::time::Duration;

use mock_russh_server::{MockAuthMode, MockSshServer};
use portal::config::{DeferredProxy, ResolvedAuth};
use portal::ssh::{SshConnectionState, SshSession};

const HANDSHAKE_WAIT: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_millis(300);

fn spawn_session(rt: &tokio::runtime::Runtime, port: u16) -> SshSession {
    SshSession::connect(
        rt,
        "127.0.0.1".to_string(),
        port,
        "user".to_string(),
        ResolvedAuth::Password {
            password: "pw".to_string(),
        }
        .into(),
        80,
        24,
        Vec::new(),
        0,
        false,
        None,
        DeferredProxy::Ready(None),
        false,
    )
}

fn is_cancelled_state(session: &SshSession) -> bool {
    matches!(
        session.connection_state(),
        SshConnectionState::Disconnected(ref reason) if reason == "cancelled"
    )
}

/// A TCP listener that accepts and holds connections without ever writing a
/// byte: the russh version exchange blocks forever, parking the ssh_task
/// inside the handshake deterministically (no real network needed).
fn stall_server() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    // The accept loop keeps its own handle; the original stays with the
    // caller only to keep the port bound for the test's lifetime.
    let acceptor = listener.try_clone().expect("clone listener");
    std::thread::spawn(move || {
        while let Ok((sock, _)) = acceptor.accept() {
            // Hold the socket open, send nothing — the client's handshake
            // read never completes.
            std::mem::forget(sock);
        }
    });
    port
}

/// Cancel while the dial is parked mid-handshake: the task aborts, the
/// session reads Disconnected("cancelled") and stays there (a live task
/// against the stalling server would sit in Authenticating forever).
#[test]
fn cancel_mid_handshake_aborts_task_and_marks_disconnected() {
    let port = stall_server();
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    rt.block_on(async {
        let session = spawn_session(&rt, port);

        // The task sets Authenticating before dialing — wait until it is
        // parked inside connect_and_authenticate.
        let mut parked = false;
        let deadline = std::time::Instant::now() + HANDSHAKE_WAIT;
        while std::time::Instant::now() < deadline {
            if matches!(
                session.connection_state(),
                SshConnectionState::Authenticating | SshConnectionState::Connecting
            ) {
                parked = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            parked,
            "session must reach Authenticating against the stalling server, state={:?}",
            session.connection_state()
        );

        session.cancel_connect();
        assert!(
            is_cancelled_state(&session),
            "cancel must land the session in Disconnected(\"cancelled\"), state={:?}",
            session.connection_state()
        );

        // The task must be gone: against a server that never answers, an
        // un-aborted task would never touch the state again — but if the
        // abort silently failed, an Error/Authenticating state would leak
        // in. Give any such late write a moment to (wrongly) happen.
        tokio::time::sleep(SETTLE).await;
        assert!(
            is_cancelled_state(&session),
            "state must stay cancelled — no late writes from a half-dead task, state={:?}",
            session.connection_state()
        );
    });
}

/// Cancel after the session is fully connected: it must NOT abort the task
/// (that would skip port-forward teardown and the graceful channel close)
/// but send the ordinary Disconnect, landing in Disconnected.
#[test]
fn cancel_after_connected_disconnects_gracefully() {
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    rt.block_on(async {
        let server = MockSshServer::start_with_session_channels(MockAuthMode::PasswordAccept {
            password: "pw".into(),
        })
        .await
        .expect("mock server");

        let session = spawn_session(&rt, server.port);

        let mut connected = false;
        let deadline = std::time::Instant::now() + HANDSHAKE_WAIT;
        while std::time::Instant::now() < deadline {
            if matches!(session.connection_state(), SshConnectionState::Connected) {
                connected = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            connected,
            "session must reach Connected against the mock, state={:?}",
            session.connection_state()
        );

        session.cancel_connect();

        let mut disconnected = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if matches!(
                session.connection_state(),
                SshConnectionState::Disconnected(_)
            ) {
                disconnected = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            disconnected,
            "connected sessions take the graceful Disconnect path, state={:?}",
            session.connection_state()
        );

        server.shutdown().await;
    });
}
