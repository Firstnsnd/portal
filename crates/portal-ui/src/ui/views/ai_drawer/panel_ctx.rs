//! The AI agent's window-local execution context: what machine the next
//! message will act on, and how ready that side is. Gathered on the GUI
//! thread before the tab borrow (the stores outlive the frame); the drawer's
//! environment row renders the readiness, and `app::window_content`'s
//! run-feedback watcher shares the same gather path.

use crate::ui::icons::{self, Icon, IconStyle};
use crate::ui::pane::AppWindow;
use crate::ui::widgets;
use eframe::egui;

use super::shared::PAD;

/// Window-local AI file context the agent spawn needs. Gathered on the GUI
/// thread before the tab borrow, since the stores outlive this frame.
pub(crate) struct AgentPanelContext {
    pub local_root: String,
    pub remote_root: Option<String>,
    pub remote_host: Option<String>,
    /// Roster of this window's tabs/sessions (AI addressing grounding).
    pub roster: Vec<portal::agent::session::SessionInfo>,
    /// This window's opaque token — session-control requests are bound to
    /// it (`portal::ui_port::WindowToken`).
    pub window: portal::ui_port::WindowToken,
    /// Call-time resolution of the focused SSH pane's SFTP endpoint — the
    /// agent's remote file store waits out a still-connecting session
    /// through it. `None` for local panes.
    pub remote_watch: Option<portal::agent::store::RemoteEndpointWatch>,
    /// Short snapshot of the focused remote session's connection state at
    /// gather time (prompt grounding / drawer hint only).
    pub remote_state: Option<String>,
    /// Where the agent runs and whether the remote side is ready for file
    /// tools — drives the drawer's always-visible environment row.
    pub exec_status: ExecEnvStatus,
    /// What an omitted `scope` on a file-tool call means: the focused
    /// pane's host. Remote for an SSH pane even while its channel is still
    /// opening (calls then wait cleanly rather than writing locally),
    /// local otherwise.
    pub default_scope: portal::agent::types::Scope,
}

impl AgentPanelContext {
    /// Whether the focused SSH pane's SFTP channel is live right now. Pure
    /// (enum compare, no watch poll, no I/O): the file-skills fold uses it to
    /// decide whether the session's remote project layer may be scanned —
    /// a not-yet-ready host just means no project layer this turn.
    pub(crate) fn remote_ready(&self) -> bool {
        self.exec_status == ExecEnvStatus::Ready
    }
}

/// Drawer-facing readiness of the focused pane's execution environment.
/// Derived live each frame from the session's connection state, the SFTP
/// support probe, and the endpoint watch, so the environment row tracks the
/// connection instead of a send-time snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExecEnvStatus {
    /// A local pane: file tools and commands run on this machine.
    Local,
    /// SSH dial/auth in progress — file tools wait for it.
    Connecting,
    /// SSH up but the server does not offer the SFTP subsystem — no file
    /// channel can ever open on this host.
    NoSftp,
    /// SSH up, the agent's SFTP channel is still opening (transient
    /// retries) — file tools wait for it.
    Opening,
    /// SSH up and the agent's SFTP channel is live — file tools work.
    Ready,
    /// Disconnected or errored — reconnectable through the guarded path.
    Down,
}

/// Collect the AI's filesystem context from the ACTIVE TAB's focused pane:
/// the pane's directory (local) or host + connection state (SSH). Shared by
/// the drawer's send path and the run-feedback watcher in
/// `app::window_content`.
pub(crate) fn agent_panel_context(window: &AppWindow) -> AgentPanelContext {
    let home = dirs::home_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    // The agent's file tools act on the ACTIVE TAB's focused pane's host —
    // the pane the user is looking at. An SSH pane gets an SFTP store over
    // its OWN connection (no re-auth); a local pane acts on this machine.
    // The SFTP dual-panel is deliberately NOT consulted: browsing a remote
    // there does not redirect the agent, and a local panel's path does not
    // relocate its writes.
    let focused = window.tabs.get(window.active_tab).and_then(|t| {
        t.sessions
            .get(t.focused_session.min(t.sessions.len().saturating_sub(1)))
    });
    let mut ctx = AgentPanelContext {
        local_root: home.clone(),
        remote_root: None,
        remote_host: None,
        remote_watch: None,
        remote_state: None,
        exec_status: ExecEnvStatus::Local,
        roster: crate::app::ai_session_bridge::session_roster(window),
        window: window.token(),
        default_scope: portal::agent::types::Scope::Local,
    };
    match focused {
        Some(sess) if sess.kind.is_ssh() => {
            ctx.default_scope = portal::agent::types::Scope::Remote;
            if let crate::ui::types::session::SessionKind::Ssh(ssh, host, _) = &sess.kind {
                ctx.remote_host = Some(format!("{}@{}", host.username, host.host));
                // Short state snapshot for the prompt and drawer hints; the
                // watch below stays the source of truth at call time.
                let state = ssh.connection_state();
                ctx.remote_state = Some(remote_state_label(&state));
                // Call-time endpoint resolution: a turn issued while the
                // session is still connecting (or its channel open is still
                // retrying) waits for it instead of failing on a send-time
                // snapshot. A disconnected session fails immediately with
                // the reason — reconnecting is a human decision.
                let watch = ssh.endpoint_watch();
                ctx.remote_watch = Some(std::sync::Arc::new(move || watch.poll()));
                // The drawer's environment row: the server's own SFTP probe
                // answers "does this host support the subsystem at all",
                // the watch answers "is a file channel usable right now".
                ctx.exec_status = exec_env_status(&state, ssh.sftp_support(), &ctx.remote_watch);
            }
            ctx.remote_root = sess.cwd.clone();
        }
        Some(sess) => {
            // A local pane: agent writes land in that pane's cwd (OSC 7),
            // falling back to the home directory.
            if let Some(cwd) = &sess.cwd {
                if !cwd.is_empty() {
                    ctx.local_root = cwd.clone();
                }
            }
        }
        None => {}
    }
    ctx
}

/// Derive the drawer's [`ExecEnvStatus`] for an SSH pane. `probe` is the
/// host's SFTP subsystem capability probe; `watch` the endpoint watch built
/// above. On a live Connected session a `Failed` watch can only be the
/// definitive subsystem rejection, which is NoSftp either way.
fn exec_env_status(
    state: &portal::ssh::SshConnectionState,
    probe: portal::ssh::capability::HostCapability,
    watch: &Option<portal::agent::store::RemoteEndpointWatch>,
) -> ExecEnvStatus {
    use portal::ssh::SshConnectionState as S;
    match state {
        S::Connecting | S::Authenticating => ExecEnvStatus::Connecting,
        S::Disconnected(_) | S::Error(_) => ExecEnvStatus::Down,
        S::Connected => {
            if probe == portal::ssh::capability::HostCapability::Missing {
                return ExecEnvStatus::NoSftp;
            }
            match watch.as_ref().map(|w| (w)()) {
                Some(portal::agent::store::RemoteEndpointPoll::Ready(_)) => ExecEnvStatus::Ready,
                Some(portal::agent::store::RemoteEndpointPoll::Failed(_)) => ExecEnvStatus::NoSftp,
                _ => ExecEnvStatus::Opening,
            }
        }
    }
}

/// One-line state of a focused SSH session for the prompt grounding and the
/// drawer's hint row ("connected", "connecting", "disconnected: …").
pub(crate) fn remote_state_label(state: &portal::ssh::SshConnectionState) -> String {
    use portal::ssh::SshConnectionState;
    match state {
        SshConnectionState::Connected => "connected".to_string(),
        SshConnectionState::Connecting => "connecting".to_string(),
        SshConnectionState::Authenticating => "authenticating".to_string(),
        SshConnectionState::Disconnected(e) => format!("disconnected: {e}"),
        SshConnectionState::Error(e) => format!("error: {e}"),
    }
}
/// The composer's context chip row: which machine the NEXT message will act
/// on. The host identity is persistent — quiet, dim, one line directly above
/// the input — because it is context, not status. Unix-style silence for the
/// REST of it: the status suffix only appears while the remote side is not
/// ready (host coming up, SFTP missing or channel opening, disconnected),
/// never when everything is fine. A disconnected host offers the guarded
/// reconnect here: the button only queues the intent; `gate_reconnect` on
/// the app side is the actual human path (protected hosts verify the owner).
pub(super) fn render_exec_env_row(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    panel_ctx: &AgentPanelContext,
    tab: &mut crate::ui::pane::Tab,
) {
    let host = panel_ctx.remote_host.clone();
    let (icon, icon_color, status, text_color, reconnectable) = match panel_ctx.exec_status {
        // Steady states carry no suffix — the identity line alone.
        ExecEnvStatus::Local => (Icon::HardDrive, theme.fg_dim, None, theme.fg_dim, false),
        ExecEnvStatus::Ready => (Icon::Server, theme.green, None, theme.fg_dim, false),
        ExecEnvStatus::Connecting => (
            Icon::Server,
            theme.fg_dim,
            Some(lang.t("ai_remote_connecting")),
            theme.fg_dim,
            false,
        ),
        ExecEnvStatus::Opening => (
            Icon::Server,
            theme.fg_dim,
            Some(lang.t("ai_exec_sftp_opening")),
            theme.fg_dim,
            false,
        ),
        ExecEnvStatus::NoSftp => (
            Icon::Server,
            theme.warning,
            Some(lang.t("ai_exec_no_sftp")),
            theme.warning,
            false,
        ),
        ExecEnvStatus::Down => (
            Icon::TriangleAlert,
            theme.warning,
            Some(lang.t("ai_remote_not_connected")),
            theme.warning,
            true,
        ),
    };
    let identity = host
        .as_deref()
        .map(str::to_string)
        .unwrap_or_else(|| lang.t("ai_exec_local").to_string());
    let label = match status {
        Some(s) => format!("{identity} · {s}"),
        None => identity,
    };
    egui::Frame::none()
        .outer_margin(egui::Margin::symmetric(PAD, 2.0))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let _ = icons::show(ui, icon, IconStyle::INLINE, icon_color);
                let text = egui::RichText::new(label)
                    .size(crate::ui::tokens::FONT_SM)
                    .color(text_color);
                // Disconnected: the session's own reason as hover detail
                // (technical, untranslated).
                if let (ExecEnvStatus::Down, Some(reason)) =
                    (&panel_ctx.exec_status, &panel_ctx.remote_state)
                {
                    let resp = ui.label(text);
                    resp.on_hover_text(reason);
                } else {
                    ui.label(text);
                }
                if reconnectable {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(widgets::text_button(lang.t("reconnect"), theme.accent))
                            .clicked()
                        {
                            tab.pending_ai_reconnect = true;
                        }
                    });
                }
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::views::ai_drawer::test_support::*;
    use eframe::egui;

    #[test]
    fn agent_file_scope_follows_the_focused_pane() {
        // SSH pane focused → remote default, the pane's own host + cwd, and
        // the SFTP sender opened on that very session.
        let win = AppWindow::new_window(
            egui::ViewportId(egui::Id::new("agent-scope-win")),
            tab_with(1, vec![ssh_session(10, "/srv/app")]),
            1,
        );
        let ctx = agent_panel_context(&win);
        assert_eq!(ctx.default_scope, portal::agent::types::Scope::Remote);
        assert_eq!(ctx.remote_host.as_deref(), Some("deploy@prod-01"));
        assert_eq!(ctx.remote_root.as_deref(), Some("/srv/app"));
        assert!(
            ctx.remote_watch.is_some(),
            "the pane's session must publish a remote endpoint watch"
        );
        assert_eq!(ctx.remote_state.as_deref(), Some("connected"));

        // Local pane focused → local default, cwd as the local root, and no
        // remote at all (the SFTP dual-panel must NOT leak in).
        let win = AppWindow::new_window(
            egui::ViewportId(egui::Id::new("agent-scope-win-local")),
            tab_with(1, vec![local_session(10, "/home/user/work")]),
            1,
        );
        let ctx = agent_panel_context(&win);
        assert_eq!(ctx.default_scope, portal::agent::types::Scope::Local);
        assert_eq!(ctx.remote_host, None);
        assert!(ctx.remote_watch.is_none());
        assert_eq!(ctx.local_root, "/home/user/work");
    }

    #[test]
    fn agent_file_scope_tracks_the_selected_pane_in_a_split() {
        // Two panes in the active tab — a local first and an SSH second —
        // with the SSH one focused: the SSH host wins.
        let win = AppWindow::new_window(
            egui::ViewportId(egui::Id::new("agent-scope-split")),
            tab_with(
                1,
                vec![local_session(10, "/tmp/local"), ssh_session(11, "/srv")],
            ),
            1,
        );
        let mut win = win;
        win.tabs[0].focused_session = 1;
        let ctx = agent_panel_context(&win);
        assert_eq!(ctx.default_scope, portal::agent::types::Scope::Remote);
        assert_eq!(ctx.remote_host.as_deref(), Some("deploy@prod-01"));

        // Focus back on the local pane: local again, no remote.
        win.tabs[0].focused_session = 0;
        let ctx = agent_panel_context(&win);
        assert_eq!(ctx.default_scope, portal::agent::types::Scope::Local);
        assert!(ctx.remote_watch.is_none());
        assert_eq!(ctx.local_root, "/tmp/local");
    }

    #[test]
    fn focused_terminal_digest_follows_focus_and_gate() {
        use crate::ui::views::ai_drawer::focused_terminal_digest;

        // Content in the focused pane → Some, reading that pane's grid.
        let tab = tab_with(1, vec![local_session(10, "/tmp")]);
        {
            let mut g = tab.sessions[0].grid.lock().unwrap();
            g.cells[0][0].c = 'h';
            g.cells[0][1].c = 'i';
        }
        let d = focused_terminal_digest(&tab, true).expect("content present");
        assert!(d.viewport.contains("hi"));

        // The privacy gate wins even over content.
        assert!(focused_terminal_digest(&tab, false).is_none());

        // Blank terminal (and no finished jobs) → no block at all.
        let blank = tab_with(2, vec![local_session(20, "/tmp")]);
        assert!(focused_terminal_digest(&blank, true).is_none());

        // Split tab: the digest follows focused_session, not session 0.
        let mut split = tab_with(3, vec![local_session(30, "/a"), local_session(31, "/b")]);
        {
            let mut g = split.sessions[1].grid.lock().unwrap();
            g.cells[0][0].c = 'B';
        }
        split.focused_session = 1;
        let d = focused_terminal_digest(&split, true).expect("focused pane content");
        assert_eq!(d.viewport, "B");

        // Focus back on the still-blank pane 0: nothing to send.
        split.focused_session = 0;
        assert!(
            focused_terminal_digest(&split, true).is_none(),
            "pane 0 is blank — the unfocused pane's content must not leak in"
        );
    }

    #[test]
    fn focused_terminal_digest_suppresses_alt_screen_viewport() {
        use crate::ui::views::ai_drawer::focused_terminal_digest;

        // A TUI frame alone (no scrollback, no jobs) contributes no block —
        // same contract as a blank session.
        let tui = tab_with(4, vec![local_session(40, "/tmp")]);
        {
            let mut g = tui.sessions[0].grid.lock().unwrap();
            g.enter_alt_screen();
            for row in g.cells.iter_mut() {
                for c in row.iter_mut() {
                    c.c = '~';
                }
            }
        }
        assert!(
            focused_terminal_digest(&tui, true).is_none(),
            "a pure alt-screen frame is redraw noise, not digest material"
        );

        // Pre-TUI scrollback survives: suppressed viewport, live tail.
        let tab = tab_with(5, vec![local_session(50, "/tmp")]);
        {
            let mut g = tab.sessions[0].grid.lock().unwrap();
            let mut row = g.cells[0].clone();
            row[0].c = 'p';
            row[1].c = 's';
            g.scrollback.push_back(row);
            g.scrollback_wrapped.push_back(false);
            g.enter_alt_screen();
            for cells in g.cells.iter_mut() {
                cells[0].c = '~';
            }
        }
        let d = focused_terminal_digest(&tab, true).expect("scrollback survives");
        assert!(d.alt_screen);
        assert!(d.viewport.is_empty());
        assert_eq!(d.tail, "ps");

        // The privacy gate still wins over everything.
        assert!(focused_terminal_digest(&tab, false).is_none());
    }
}
