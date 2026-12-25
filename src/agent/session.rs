//! # AI ↔ terminal-session bridge (wire types)
//!
//! Request channel between agent runner threads (producers) and the GUI
//! (consumer, drained every frame). The agent asks; the GUI executes inside
//! the window that hosts the requesting drawer and replies over the
//! per-request oneshot. The static channel mirrors `crate::ipc`'s
//! `OnceLock`+`drain` pattern: runners live on plain threads and cannot touch
//! GUI state, so all access is marshalled through here.
//!
//! The module is UI-agnostic in the sense that it references no UI types —
//! the one pragmatic leak is `egui::ViewportId` as the window token, which
//! the GUI already stamps on every window. Requests that name a window which
//! no longer exists are answered with an error, never executed.
//!
//! Credentials never travel through this channel: roster rows and replies
//! carry labels (`user@host`) and states only.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedReceiver;

/// Reply payload of every session request: human/model-readable outcome or a
/// recoverable error message.
pub type SessionReply = tokio::sync::oneshot::Sender<Result<String, String>>;

/// Pane split direction, named here so the wire stays independent of UI
/// types (the GUI maps it to its own `SplitDirection`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitArg {
    Horizontal,
    Vertical,
}

/// One roster row: a tab together with one of its sessions. The system prompt
/// renders these so the model can address the right tab/session by id; ids
/// are the ONLY addressing mechanism (never guesses).
#[derive(Debug, Clone, PartialEq)]
pub struct SessionInfo {
    pub tab_id: u64,
    pub tab_title: String,
    /// Whether this tab is the requesting window's active tab.
    pub tab_active: bool,
    pub session_id: u64,
    /// Whether this session is the tab's focused pane.
    pub session_focused: bool,
    /// `"local"` or `"ssh"`.
    pub kind: &'static str,
    /// `user@host` for SSH sessions; `None` for local shells.
    pub host: Option<String>,
    /// `running` / `exited` / `connecting` / `authenticating` / `connected` /
    /// `disconnected` / `error`.
    pub state: String,
    /// Live working directory when known.
    pub cwd: Option<String>,
}

/// A command armed in a terminal session: the capture to poll and the tap
/// slot to detach when finished. Produced by the GUI when it types an
/// approved `run_command` into the session (via
/// `TerminalSession::run_ai_command`); consumed by the runner, which polls
/// `capture` for completion and builds the tool result itself.
pub struct ArmedCommand {
    /// Output capture tapped into the session; `done` flips once the
    /// completion marker arrives.
    pub capture: std::sync::Arc<std::sync::Mutex<crate::terminal::ai_capture::AiCapture>>,
    /// The session's capture slot — the runner detaches its own capture from
    /// it when finished (guarded by `Arc::ptr_eq` so a newer Run's capture is
    /// never removed).
    pub slot: crate::terminal::ai_capture::AiCaptureSlot,
    /// Where the command was typed, composed by the bridge
    /// (`tab N · session M (host)`); shown in the tool result.
    pub session_label: String,
}

/// Manual Debug: `SessionRequest` derives Debug (used by test diagnostics),
/// but `AiCapture` has no Debug impl, so only the label + whether a capture
/// is attached are reported.
impl std::fmt::Debug for ArmedCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArmedCommand")
            .field("session_label", &self.session_label)
            .field("captured", &true)
            .finish()
    }
}

/// A session-control request from an agent runner to the GUI.
///
/// Every variant carries the originating window's viewport id: the bridge
/// only ever acts inside THAT window, so a drawer can't steer other windows.
///
/// Producers are the runner-side session tools
/// (`agent::tools::ToolRequest::…`); the bridge in `app::ai_session_bridge`
/// executes them. `RunCommand`'s reply carries an [`ArmedCommand`] instead of
/// text — the runner polls the armed capture itself.
#[derive(Debug)]
pub enum SessionRequest {
    /// Fresh roster of the requesting window's tabs/sessions (read-only).
    ListSessions {
        window: egui::ViewportId,
        reply: SessionReply,
    },
    /// Switch the window's active tab (a pure view change; no approval).
    SwitchTab {
        window: egui::ViewportId,
        tab: u64,
        reply: SessionReply,
    },
    /// Close a tab. The bridge refuses to close a window's last tab.
    CloseTab {
        window: egui::ViewportId,
        tab: u64,
        reply: SessionReply,
    },
    /// Type `command` into the named session's terminal (the focused session
    /// of the active tab when `session` is `None`) with its output tapped.
    /// The reply hands back the armed capture; it does NOT wait for the
    /// command to finish.
    RunCommand {
        window: egui::ViewportId,
        session: Option<u64>,
        command: String,
        reply: tokio::sync::oneshot::Sender<Result<ArmedCommand, String>>,
    },
    /// Open a new local tab in the requesting window, optionally in `cwd`.
    /// An inaccessible `cwd` is refused without raising permission dialogs.
    NewTab {
        window: egui::ViewportId,
        cwd: Option<String>,
        reply: SessionReply,
    },
    /// Open a tab connected to a configured host, matched by its exact saved
    /// name. Raw hostnames are not accepted here — the model can only ask
    /// for hosts the user already configured.
    ConnectHost {
        window: egui::ViewportId,
        name: String,
        reply: SessionReply,
    },
    /// Split the focused pane of a tab (the active tab when `tab` is `None`).
    SplitPane {
        window: egui::ViewportId,
        tab: Option<u64>,
        direction: Option<SplitArg>,
        reply: SessionReply,
    },
    /// Re-dial a disconnected SSH session with its saved host config (the
    /// focused session of the active tab when `session` is `None`).
    /// Credentials are never collected from the model. Protected hosts
    /// still pass through the owner gate on the GUI side.
    ReconnectPane {
        window: egui::ViewportId,
        session: Option<u64>,
        reply: SessionReply,
    },
}

impl SessionRequest {
    /// The window this request is bound to.
    pub fn window(&self) -> egui::ViewportId {
        match self {
            SessionRequest::ListSessions { window, .. }
            | SessionRequest::SwitchTab { window, .. }
            | SessionRequest::CloseTab { window, .. }
            | SessionRequest::RunCommand { window, .. }
            | SessionRequest::NewTab { window, .. }
            | SessionRequest::ConnectHost { window, .. }
            | SessionRequest::SplitPane { window, .. }
            | SessionRequest::ReconnectPane { window, .. } => *window,
        }
    }
}

static REQUEST_TX: OnceLock<Mutex<tokio::sync::mpsc::UnboundedSender<SessionRequest>>> =
    OnceLock::new();
static REQUEST_RX: OnceLock<Mutex<UnboundedReceiver<SessionRequest>>> = OnceLock::new();

#[allow(dead_code)] // only the GUI-side drain is exercised outside tests today
fn request_tx() -> &'static Mutex<tokio::sync::mpsc::UnboundedSender<SessionRequest>> {
    REQUEST_TX.get_or_init(|| {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let _ = REQUEST_RX.set(Mutex::new(rx));
        Mutex::new(tx)
    })
}

/// Queue one request for the GUI. The GUI must be running (it initializes
/// the channel on its side); errors are terminal for the request, not the
/// process.
pub fn send_session_request(req: SessionRequest) -> Result<(), String> {
    match request_tx().lock() {
        Ok(tx) => tx
            .send(req)
            .map_err(|_| "session bridge is gone".to_string()),
        Err(_) => Err("session bridge channel poisoned".to_string()),
    }
}

/// Drain all pending requests. Called by the GUI each frame (see
/// `PortalApp::drain_ai_session_requests`); returns an empty Vec when the
/// channel has not been initialized yet.
pub fn drain_session_requests() -> Vec<SessionRequest> {
    let Some(rx) = REQUEST_RX.get() else {
        return Vec::new();
    };
    let mut rx = rx.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut out = Vec::new();
    while let Ok(req) = rx.try_recv() {
        out.push(req);
    }
    out
}

/// Wait (100 ms poll) for the GUI's reply, aborting promptly when `abort`
/// flips true (→ "stopped by the user") and failing recoverably on timeout.
/// The runner thread must never block forever on a GUI that stopped
/// servicing requests (window closing, app quitting). Generic over the
/// reply payload: `RunCommand` replies with an [`ArmedCommand`], everything
/// else with a `String`.
pub fn await_reply<T>(
    mut rx: tokio::sync::oneshot::Receiver<Result<T, String>>,
    abort: &AtomicBool,
    timeout: Duration,
) -> Result<T, String> {
    let deadline = Instant::now() + timeout;
    loop {
        if abort.load(Ordering::Relaxed) {
            return Err("stopped by the user".to_string());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "the UI did not answer within {} ms; try again or ask the user",
                timeout.as_millis()
            ));
        }
        match rx.try_recv() {
            Ok(reply) => return reply,
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                return Err("session bridge dropped the request".to_string());
            }
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Render the roster as compact text for the system prompt and the
/// `list_sessions` tool result. One line per session, grouped under its tab
/// line, so both prompt grounding and tool output use the same addressing
/// vocabulary.
pub fn render_roster(roster: &[SessionInfo]) -> String {
    let mut out = String::new();
    let mut last_tab: Option<u64> = None;
    for s in roster {
        if last_tab != Some(s.tab_id) {
            let marker = if s.tab_active { " [active]" } else { "" };
            out.push_str(&format!(
                "- tab {} \"{}\"{}\n",
                s.tab_id, s.tab_title, marker
            ));
            last_tab = Some(s.tab_id);
        }
        let focus = if s.session_focused { " [focused]" } else { "" };
        let host = s
            .host
            .as_deref()
            .map(|h| format!(", host {h}"))
            .unwrap_or_default();
        let cwd = s
            .cwd
            .as_deref()
            .map(|c| format!(", cwd {c}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "  - session {} ({}, {}{}{}){}\n",
            s.session_id, s.kind, s.state, host, cwd, focus
        ));
    }
    out
}

/// Roster + addressing contract block appended to both system prompts when
/// the window has tabs. The contract holds even though the session tools
/// only exist in agent mode: chat suggestions can reference sessions too.
pub fn roster_prompt_block(roster: &[SessionInfo]) -> String {
    if roster.is_empty() {
        return String::new();
    }
    format!(
        "\n\nTerminal sessions in this window (ids are stable while Portal runs):\n{}\
         Addressing contract:\n\
         - Refer to tabs and sessions ONLY by the ids above or ids returned by \
         tools; never guess or invent ids.\n\
         - If an id is rejected or the roster looks stale, ask for a fresh \
         session list before continuing.",
        render_roster(roster)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        tab_id: u64,
        tab_title: &str,
        tab_active: bool,
        session_id: u64,
        focused: bool,
    ) -> SessionInfo {
        SessionInfo {
            tab_id,
            tab_title: tab_title.to_string(),
            tab_active,
            session_id,
            session_focused: focused,
            kind: "local",
            host: None,
            state: "running".to_string(),
            cwd: Some("/tmp".to_string()),
        }
    }

    #[test]
    fn render_roster_groups_sessions_under_tabs() {
        let roster = vec![
            row(1, "Terminal 1", true, 2, true),
            row(1, "Terminal 1", true, 3, false),
            row(4, "alice@prod-01", false, 5, true),
        ];
        let text = render_roster(&roster);
        // Tab lines: active marker on the active tab only, no duplicates.
        assert_eq!(text.matches("- tab 1 \"Terminal 1\" [active]").count(), 1);
        assert_eq!(text.matches("- tab 4 \"alice@prod-01\"").count(), 1);
        // Session lines carry id, kind/state, cwd and the focused marker
        // only on the focused session of each tab.
        assert!(text.contains("  - session 2 (local, running, cwd /tmp) [focused]"));
        let line3 = text.lines().find(|l| l.contains("session 3")).unwrap();
        assert!(!line3.contains("[focused]"), "line: {line3}");
        let line5 = text.lines().find(|l| l.contains("session 5")).unwrap();
        assert!(line5.contains("[focused]"), "line: {line5}");
    }

    #[test]
    fn roster_prompt_block_is_empty_without_roster() {
        assert_eq!(roster_prompt_block(&[]), "");
    }

    #[test]
    fn roster_prompt_block_states_the_addressing_contract() {
        let roster = vec![row(1, "Terminal 1", true, 2, true)];
        let text = roster_prompt_block(&roster);
        assert!(text.contains("tab 1 \"Terminal 1\""));
        assert!(text.contains("session 2"));
        assert!(text.contains("never guess or invent ids"));
        assert!(text.contains("Addressing contract"));
    }

    /// Full channel round trip: a producer thread sends one request, the
    /// "GUI" drains it, answers, and the producer's `await_reply` sees the
    /// reply. This is the only test that touches the process-global channel
    /// (draining would steal sibling tests' requests), which keeps it
    /// deterministic even under parallel test execution.
    #[test]
    fn request_round_trips_through_the_channel() {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let producer = {
            let reply_tx = reply_tx;
            std::thread::spawn(move || {
                let sent = send_session_request(SessionRequest::ListSessions {
                    window: egui::ViewportId(egui::Id::new("bridge-test-window")),
                    reply: reply_tx,
                });
                sent.expect("send must succeed once the GUI initialized the channel");
                let abort = AtomicBool::new(false);
                await_reply(reply_rx, &abort, Duration::from_secs(5))
            })
        };

        // "GUI" side: drain, then answer. The producer thread may still be
        // scheduling its send, so poll (bounded) until the request shows up;
        // each drain takes everything, so nothing can be lost by retrying.
        let pending = {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let got = drain_session_requests();
                if !got.is_empty() {
                    break got;
                }
                assert!(
                    Instant::now() < deadline,
                    "the request never reached the channel"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        assert_eq!(pending.len(), 1, "exactly one queued request expected");
        match pending.into_iter().next().unwrap() {
            SessionRequest::ListSessions { window, reply } => {
                assert_eq!(
                    window,
                    egui::ViewportId(egui::Id::new("bridge-test-window"))
                );
                reply
                    .send(Ok("2 tabs, 3 sessions".to_string()))
                    .expect("reply must reach the runner");
            }
            other => panic!("expected ListSessions, got {other:?}"),
        }

        let answer = producer.join().unwrap();
        assert_eq!(answer.unwrap(), "2 tabs, 3 sessions");

        // Draining again is empty.
        assert!(drain_session_requests().is_empty());
    }

    #[test]
    fn await_reply_aborts_promptly_when_asked_to_stop() {
        let (_tx, rx) = tokio::sync::oneshot::channel();
        let abort = AtomicBool::new(true);
        let err = await_reply::<String>(rx, &abort, Duration::from_secs(30)).unwrap_err();
        assert!(err.contains("stopped by the user"), "got: {err}");
    }

    #[test]
    fn await_reply_times_out_recoverably() {
        let (_tx, rx) = tokio::sync::oneshot::channel();
        // Keep the sender alive in `_tx` so the failure is a timeout, not a
        // closed channel.
        let abort = AtomicBool::new(false);
        let err = await_reply::<String>(rx, &abort, Duration::from_millis(150)).unwrap_err();
        assert!(err.contains("did not answer"), "got: {err}");
    }

    #[test]
    fn await_reply_reports_a_dropped_reply_channel() {
        let (tx, rx) = tokio::sync::oneshot::channel::<Result<String, String>>();
        drop(tx);
        let abort = AtomicBool::new(false);
        let err = await_reply(rx, &abort, Duration::from_secs(5)).unwrap_err();
        assert!(err.contains("dropped the request"), "got: {err}");
    }
}
