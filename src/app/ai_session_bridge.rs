//! # GUI-side executor for AI session-control requests
//!
//! Agent runner threads marshal asks over the static channel in
//! [`crate::agent::session`]; this module drains them on the GUI thread each
//! frame (`PortalApp::drain_ai_session_requests`), resolves tabs/sessions by
//! their stable ids, executes, and replies.
//!
//! Scope rules:
//! - A request is bound to the window that hosts the requesting drawer. A
//!   request whose window token matches no live window is answered with an
//!   error and never executed — cross-window steering is impossible.
//! - Roster rows carry labels and states only, never credentials.
//!
//! Approval gating (which asks need a user modal before this executor fires)
//! lives on the runner side and arrives with the session tools; this module
//! is the trusted execution end of that pipeline.

use crate::agent::session::{self, SessionInfo, SessionRequest, SplitArg};
use crate::ui::pane::{AppWindow, SplitDirection};
use crate::ui::types::session::{SessionKind, TerminalSession};

use super::PortalApp;

/// Human-readable target for a run_command result: `tab N · session M
/// (host)` / `(local)`. Labels only — never credentials beyond user@host.
fn session_label(tab: &crate::ui::pane::Tab, sess: &TerminalSession) -> String {
    let host = sess
        .host_label()
        .map(|h| format!(" ({h})"))
        .unwrap_or_else(|| " (local)".to_string());
    format!("tab {} · session {}{}", tab.id, sess.id, host)
}

/// Build the roster of one window's tabs and sessions — a read-only snapshot
/// for the AI system prompt. Tab order follows `window.tabs`; the active tab
/// and focused panes are marked so the model can tell where "here" is.
pub fn session_roster(window: &AppWindow) -> Vec<SessionInfo> {
    let mut out = Vec::new();
    for (tab_idx, tab) in window.tabs.iter().enumerate() {
        let tab_active = tab_idx == window.active_tab;
        for (sess_idx, sess) in tab.sessions.iter().enumerate() {
            out.push(SessionInfo {
                tab_id: tab.id,
                tab_title: tab.title.clone(),
                tab_active,
                session_id: sess.id,
                session_focused: sess_idx == tab.focused_session,
                kind: match &sess.kind {
                    SessionKind::Local(_, _) => "local",
                    SessionKind::Ssh(_, _, _) => "ssh",
                },
                host: sess.host_label(),
                state: sess.state_label(),
                cwd: sess.live_cwd(),
            });
        }
    }
    out
}

/// Find a tab by its stable id. Returns its index (for `active_tab`) and the
/// tab itself.
pub fn resolve_tab(window: &AppWindow, tab_id: u64) -> Option<(usize, &crate::ui::pane::Tab)> {
    window.tabs.iter().enumerate().find(|(_, t)| t.id == tab_id)
}

/// Find a session by its stable id within one tab. Returns the session's
/// index in `tab.sessions`.
pub fn resolve_session(tab: &crate::ui::pane::Tab, session_id: u64) -> Option<usize> {
    tab.sessions.iter().position(|s| s.id == session_id)
}

impl PortalApp {
    /// Service every pending AI session request. Called once per frame from
    /// the update loop, next to the "open here" IPC drain.
    pub(crate) fn drain_ai_session_requests(&mut self, ctx: &egui::Context) {
        for req in session::drain_session_requests() {
            self.handle_session_request(ctx, req);
        }
    }

    fn handle_session_request(&mut self, _ctx: &egui::Context, req: SessionRequest) {
        let window_token = req.window();
        let Some(win_idx) = self
            .windows
            .iter()
            .position(|w| w.viewport_id == window_token)
        else {
            let err = "the window that hosts this AI drawer is closed; start a new request from an open window".to_string();
            answer(req, err);
            return;
        };

        match req {
            SessionRequest::ListSessions { reply, .. } => {
                let roster = session_roster(&self.windows[win_idx]);
                let _ = reply.send(Ok(session::render_roster(&roster)));
            }
            SessionRequest::SwitchTab { tab, reply, .. } => {
                let window = &self.windows[win_idx];
                match resolve_tab(window, tab) {
                    Some((idx, found)) => {
                        let title = found.title.clone();
                        self.windows[win_idx].active_tab = idx;
                        let _ = reply.send(Ok(format!("switched to tab {tab} ({title})")));
                    }
                    None => {
                        let _ = reply.send(Err(unknown_tab(&self.windows[win_idx], tab)));
                    }
                }
            }
            SessionRequest::CloseTab { tab, reply, .. } => {
                let window = &self.windows[win_idx];
                match resolve_tab(window, tab) {
                    Some((idx, found)) => {
                        if window.tabs.len() <= 1 {
                            let _ = reply.send(Err(
                                "refusing to close the last tab of this window".to_string(),
                            ));
                            return;
                        }
                        let title = found.title.clone();
                        let window = &mut self.windows[win_idx];
                        window.tabs.remove(idx);
                        if window.active_tab >= window.tabs.len() {
                            window.active_tab = window.tabs.len().saturating_sub(1);
                        }
                        self.mark_sessions_dirty();
                        let _ = reply.send(Ok(format!("closed tab {tab} ({title})")));
                    }
                    None => {
                        let _ = reply.send(Err(unknown_tab(&self.windows[win_idx], tab)));
                    }
                }
            }
            SessionRequest::RunCommand {
                session,
                command,
                reply,
                ..
            } => {
                // Resolve the target: an explicit session id anywhere in the
                // window, else the focused session of the ACTIVE tab. The
                // tool deliberately ignores broadcast typing — it targets
                // exactly one session.
                let window = &self.windows[win_idx];
                let target: Option<(usize, usize)> = match session {
                    Some(sid) => window
                        .tabs
                        .iter()
                        .enumerate()
                        .find_map(|(ti, t)| resolve_session(t, sid).map(|si| (ti, si))),
                    None => window.tabs.get(window.active_tab).and_then(|t| {
                        if t.sessions.is_empty() {
                            None
                        } else {
                            let si = t.focused_session.min(t.sessions.len() - 1);
                            Some((window.active_tab, si))
                        }
                    }),
                };
                let Some((tab_idx, sess_idx)) = target else {
                    let known = window
                        .tabs
                        .iter()
                        .flat_map(|t| t.sessions.iter().map(|s| s.id.to_string()))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let _ = reply.send(Err(format!(
                        "unknown session {}; open sessions are: {}. \
                         Request a fresh session list if this looks stale",
                        session
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| "(none)".to_string()),
                        if known.is_empty() { "(none)" } else { &known }
                    )));
                    return;
                };
                let label = {
                    let tab = &self.windows[win_idx].tabs[tab_idx];
                    let sess = &tab.sessions[sess_idx];
                    session_label(tab, sess)
                };
                let mut armed =
                    self.windows[win_idx].tabs[tab_idx].sessions[sess_idx].run_ai_command(&command);
                armed.session_label = label;
                let _ = reply.send(Ok(armed));
            }
            SessionRequest::NewTab { cwd, reply, .. } => {
                // An inaccessible cwd is refused outright — the AI path must
                // not raise the macOS authorization dialog on its own.
                if let Some(cwd) = cwd.as_deref() {
                    if let Some(err) = super::tab_management::cwd_access_error(cwd) {
                        let _ = reply.send(Err(format!("cannot open a tab there: {err}")));
                        return;
                    }
                }
                self.add_local_tab_to_window_in(win_idx, cwd.as_deref());
                let title = self.windows[win_idx]
                    .tabs
                    .last()
                    .map(|t| format!("tab {} ({})", t.id, t.title))
                    .unwrap_or_default();
                let _ = reply.send(Ok(format!("opened new {title}")));
            }
            SessionRequest::ConnectHost { name, reply, .. } => {
                match self.hosts.iter().find(|h| h.name == name).cloned() {
                    Some(host) => {
                        self.add_tab_ssh_to_window(win_idx, &host);
                        let label = TerminalSession::ssh_tab_title(&host.username, &host.name);
                        let _ = reply.send(Ok(format!(
                            "connection to {label} requested; the tab is open — use a \
                             fresh session list to see it"
                        )));
                    }
                    None => {
                        let available = self
                            .hosts
                            .iter()
                            .map(|h| h.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ");
                        let _ = reply.send(Err(format!(
                            "no configured host named \"{name}\"; pick one of: {}",
                            if available.is_empty() {
                                "(none configured)"
                            } else {
                                &available
                            }
                        )));
                    }
                }
            }
            SessionRequest::SplitPane {
                tab,
                direction,
                reply,
                ..
            } => {
                let window = &self.windows[win_idx];
                let target_idx = match tab {
                    Some(tab_id) => match resolve_tab(window, tab_id) {
                        Some((idx, _)) => idx,
                        None => {
                            let _ = reply.send(Err(unknown_tab(window, tab_id)));
                            return;
                        }
                    },
                    None => window.active_tab,
                };
                self.windows[win_idx].active_tab = target_idx;
                let direction = match direction.unwrap_or(SplitArg::Horizontal) {
                    SplitArg::Horizontal => SplitDirection::Horizontal,
                    SplitArg::Vertical => SplitDirection::Vertical,
                };
                self.split_focused_pane_in_window(win_idx, direction);
                let _ = reply.send(Ok(format!(
                    "split the focused pane of tab {} ({})",
                    self.windows[win_idx].tabs[target_idx].id,
                    self.windows[win_idx].tabs[target_idx].title
                )));
            }
            SessionRequest::ReconnectPane { session, reply, .. } => {
                // Resolve the target exactly like RunCommand: an explicit
                // session id anywhere in the window, else the focused
                // session of the ACTIVE tab.
                let window = &self.windows[win_idx];
                let target: Option<(usize, usize)> = match session {
                    Some(sid) => window
                        .tabs
                        .iter()
                        .enumerate()
                        .find_map(|(ti, t)| resolve_session(t, sid).map(|si| (ti, si))),
                    None => window.tabs.get(window.active_tab).and_then(|t| {
                        if t.sessions.is_empty() {
                            None
                        } else {
                            let si = t.focused_session.min(t.sessions.len() - 1);
                            Some((window.active_tab, si))
                        }
                    }),
                };
                let Some((tab_idx, sess_idx)) = target else {
                    let known = window
                        .tabs
                        .iter()
                        .flat_map(|t| t.sessions.iter().map(|s| s.id.to_string()))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let _ = reply.send(Err(format!(
                        "unknown session {}; open sessions are: {}. \
                         Request a fresh session list if this looks stale",
                        session
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| "(none)".to_string()),
                        if known.is_empty() { "(none)" } else { &known }
                    )));
                    return;
                };
                // Only a DISCONNECTED SSH session can reconnect: Local has
                // no connection concept, and a live/connecting session must
                // not be re-dialed on the model's say-so.
                let state = {
                    let sess = &self.windows[win_idx].tabs[tab_idx].sessions[sess_idx];
                    match &sess.kind {
                        crate::ui::types::session::SessionKind::Local(_, _) => {
                            let _ = reply.send(Err(format!(
                                "session {} is a local shell — it has no connection to \
                                 reconnect",
                                sess.id
                            )));
                            return;
                        }
                        crate::ui::types::session::SessionKind::Ssh(ssh, _, _) => {
                            ssh.connection_state()
                        }
                    }
                };
                use crate::ssh::SshConnectionState;
                match state {
                    SshConnectionState::Connected => {
                        let _ = reply.send(Err(
                            "that session is already connected — nothing to reconnect".into(),
                        ));
                    }
                    SshConnectionState::Connecting | SshConnectionState::Authenticating => {
                        let _ = reply.send(Err(
                            "that session is still connecting; wait for it instead of \
                             re-dialing"
                                .into(),
                        ));
                    }
                    SshConnectionState::Disconnected(_) | SshConnectionState::Error(_) => {
                        let label = {
                            let tab = &self.windows[win_idx].tabs[tab_idx];
                            session_label(tab, &tab.sessions[sess_idx])
                        };
                        // The guarded path: a protected host asks the owner
                        // to verify first — same choreography as the
                        // reconnect banner.
                        self.gate_reconnect(win_idx, tab_idx, sess_idx, false);
                        let _ = reply.send(Ok(format!(
                            "reconnect of {label} requested; request a fresh session \
                             list to see the new state"
                        )));
                    }
                }
            }
        }
    }
}

/// Answer a request that can't be executed (e.g. its window is gone) by
/// sending the error into its reply channel. Consumes the request so the
/// oneshot sender can be moved out. `RunCommand`'s reply carries an
/// [`crate::agent::session::ArmedCommand`] on success, so its arm sends the
/// error separately.
fn answer(req: SessionRequest, err: String) {
    match req {
        SessionRequest::ListSessions { reply, .. }
        | SessionRequest::SwitchTab { reply, .. }
        | SessionRequest::CloseTab { reply, .. }
        | SessionRequest::NewTab { reply, .. }
        | SessionRequest::ConnectHost { reply, .. }
        | SessionRequest::SplitPane { reply, .. }
        | SessionRequest::ReconnectPane { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        SessionRequest::RunCommand { reply, .. } => {
            let _ = reply.send(Err(err));
        }
    }
}

/// Recoverable "unknown tab" error listing the ids that DO exist.
fn unknown_tab(window: &AppWindow, tab_id: u64) -> String {
    let known = window
        .tabs
        .iter()
        .map(|t| t.id.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "unknown tab {tab_id} in this window; open tabs are: {}. \
         Request a fresh session list if this looks stale",
        if known.is_empty() { "(none)" } else { &known }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::RealPtySession;
    use std::time::Instant;

    /// Hand-build a session over a dead placeholder PTY (no process spawn).
    /// Every field is `pub`, so tests can pin exact ids instead of racing
    /// the global counter. The cwd is written into the grid (the OSC 7 slot
    /// `live_cwd` reads first) so the roster sees the same value a live
    /// session would report.
    fn dead_session(id: u64, cwd: &str) -> TerminalSession {
        let pty = RealPtySession::dead_placeholder(80, 24);
        let grid = pty.get_grid();
        if let Ok(mut g) = grid.lock() {
            g.cwd = Some(cwd.to_string());
        }
        TerminalSession {
            id,
            kind: SessionKind::Local(pty, "/bin/zsh".to_string()),
            grid,
            last_cols: 80,
            last_rows: 24,
            scroll_offset: 0,
            selection: Default::default(),
            created_at: Instant::now(),
            pending_pty_size: None,
            pty_resize_deadline: Instant::now(),
            last_non_ascii_input: false,
            cwd: Some(cwd.to_string()),
            search_state: None,
            last_zmodem_transfer: None,
        }
    }

    fn tab_with(id: u64, sessions: Vec<TerminalSession>) -> crate::ui::pane::Tab {
        crate::ui::pane::Tab {
            id,
            title: format!("T{id}"),
            sessions,
            layout: crate::ui::pane::PaneNode::Terminal(0),
            focused_session: 0,
            broadcast_enabled: false,
            tools_drawer_open: false,
            tools_tab: 0,
            pending_snippet: None,
            ai_chat: std::sync::Arc::new(std::sync::Mutex::new(
                crate::ui::state::ai_chat::AiChatState::default(),
            )),
            pending_ai_command: None,
            pending_ai_reconnect: false,
        }
    }

    #[test]
    fn resolve_tab_finds_by_id_and_index() {
        let mut window = crate::ui::pane::AppWindow::new_window(
            egui::ViewportId(egui::Id::new("resolve-win")),
            tab_with(11, vec![]),
            1,
        );
        window.tabs.push(tab_with(22, vec![]));
        window.active_tab = 1;

        let (idx, found) = resolve_tab(&window, 22).expect("tab 22 must resolve");
        assert_eq!(idx, 1);
        assert_eq!(found.id, 22);
        let (idx, _) = resolve_tab(&window, 11).expect("tab 11 must resolve");
        assert_eq!(idx, 0);
        assert!(
            resolve_tab(&window, 99).is_none(),
            "stale id must not resolve"
        );
    }

    #[test]
    fn resolve_session_finds_by_id_within_tab() {
        let tab = tab_with(1, vec![dead_session(10, "/tmp"), dead_session(20, "/var")]);
        assert_eq!(resolve_session(&tab, 20), Some(1));
        assert_eq!(resolve_session(&tab, 10), Some(0));
        assert_eq!(resolve_session(&tab, 30), None);
    }

    #[test]
    fn roster_marks_active_tab_and_focused_pane_with_labels_only() {
        let mut window = crate::ui::pane::AppWindow::new_window(
            egui::ViewportId(egui::Id::new("roster-win")),
            tab_with(11, vec![dead_session(10, "/tmp/work")]),
            1,
        );
        let mut second = tab_with(22, vec![dead_session(20, "/var")]);
        second.focused_session = 0;
        window.tabs.push(second);
        window.active_tab = 1;

        let roster = session_roster(&window);
        assert_eq!(roster.len(), 2);

        let first = &roster[0];
        assert_eq!((first.tab_id, first.session_id), (11, 10));
        assert!(!first.tab_active);
        assert!(first.session_focused);
        assert_eq!(first.kind, "local");
        assert_eq!(first.state, "exited", "placeholder PTY has no child");
        assert_eq!(first.cwd.as_deref(), Some("/tmp/work"));
        assert!(first.host.is_none());

        let second = &roster[1];
        assert_eq!((second.tab_id, second.session_id), (22, 20));
        assert!(second.tab_active);
        assert_eq!(second.tab_title, "T22");

        // The rendered roster must not carry shell paths (mild secret hygiene)
        // but must carry the ids and cwd.
        let text = session::render_roster(&roster);
        assert!(text.contains("tab 11 \"T11\""));
        assert!(text.contains("session 20"));
        assert!(text.contains("cwd /var"));
    }
}
