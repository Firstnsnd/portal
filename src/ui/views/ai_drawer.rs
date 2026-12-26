//! # AI chat drawer + draggable orb
//!
//! The orb sits in the bottom-right of a terminal tab; clicking it opens a
//! right-hand chat drawer that talks to the configured LLM (streaming) and can
//! run extracted shell commands in the tab's focused terminal.

use eframe::egui;
use std::sync::atomic::Ordering;

use super::ai_markdown::render_markdown;
use crate::agent::diff::{DiffKind, DiffView};
use crate::agent::types::{
    AgentRunHandle, ApprovalDecision, PendingApproval, RunStatus, Scope, ToolCard, ToolStatus,
    TranscriptEntry,
};
use crate::llm::types::ExecutionEnvironment;
use crate::ui::icons::{self, Icon, IconStyle};
use crate::ui::pane::AppWindow;
use crate::ui::pane_view::WindowContext;
use crate::ui::state::ai_chat::{
    begin_ai_turn, AgentContext, AiChatHandle, AiChatState, DiffViewerFile, DiffViewerState,
};
use crate::ui::tokens as tk;
use crate::ui::widgets;

/// Radius (px) of the draggable orb.
pub const ORB_RADIUS: f32 = 15.0;
/// Offset from the tab area's bottom-right corner.
pub const ORB_MARGIN: f32 = 20.0;

/// Horizontal inset used by the drawer content so text never touches the edge.
const PAD: f32 = 16.0;
/// Vertical space between consecutive chat entries so bubbles don't stick together.
const BUBBLE_GAP: f32 = 14.0;
/// Fraction of the drawer's content width a bubble is allowed to span before
/// wrapping. Both user-sent and assistant-reply bubbles share this so their
/// horizontal blank gaps stay consistent. Less than 1.0 gives the bubble a
/// little breathing room on the far side; short content still shrink-wraps.
const BUBBLE_WIDTH_FRAC: f32 = 0.82;
/// Horizontal padding the bubble frame adds on both sides (left + right).
const BUBBLE_PAD_X2: f32 = 28.0;
/// Visible composer rows; longer drafts scroll inside the composer box.
const COMPOSER_EDIT_ROWS: usize = 2;
/// egui's default multiline [`egui::TextEdit`] vertical margin is
/// `Margin::symmetric(4, 2)`, so the edit box is `rows × row_height + 4px`
/// tall. The surrounding ScrollArea cap must include it or the bottom of the
/// box gets clipped.
const TEXT_EDIT_V_MARGIN: f32 = 4.0;

/// Temp key for the composer's cached caret row (previous frame) — the
/// Up/Down history rule needs the pre-keypress caret position, because egui's
/// TextEdit consumes the arrow and moves the caret before the drawer can look.
fn composer_caret_row_id(composer_id: egui::Id) -> egui::Id {
    composer_id.with("composer_caret_row")
}

/// Outer height of the composer's edit box: `COMPOSER_EDIT_ROWS` rows of text
/// plus the TextEdit's default vertical margin.
fn composer_edit_height(ui: &egui::Ui) -> f32 {
    let row_h = ui.fonts(|f| f.row_height(&egui::FontId::proportional(tk::FONT_BASE)));
    COMPOSER_EDIT_ROWS as f32 * row_h + TEXT_EDIT_V_MARGIN
}

/// Tool cards only show diff statistics (+N −M); the full diff lives in the
/// docked viewer panel, capped so a pathological model payload cannot stall
/// the UI (a tail note reports the rest).
const VIEWER_DIFF_MAX: usize = 4_000;
/// Terminal panes never shrink below this width while the AI drawer is open
/// (the drawer's own width logic reserves it; the diff panel does not — it
/// covers the nav sidebar and terminal entirely while open).
const MIN_TERMINAL_PX: f32 = 260.0;
/// Content width above which the viewer shows its two-column layout. Below it
/// the file list collapses into a `‹ k/n ›` switcher strip and the diff takes
/// the full panel width.
const DIFF_PANEL_TWO_COL_MIN_W: f32 = 640.0;
/// Max diff lines rendered in the approval modal before a "N more lines not
/// shown" note. The box scrolls, but a 20k-line diff would stall the UI.
const APPROVAL_DIFF_MAX: usize = 400;

/// Window-local AI file context the agent spawn needs. Gathered on the GUI
/// thread before the tab borrow, since the stores outlive this frame.
pub(crate) struct AgentPanelContext {
    pub local_root: String,
    pub remote_root: Option<String>,
    pub remote_host: Option<String>,
    /// Roster of this window's tabs/sessions (AI addressing grounding).
    pub roster: Vec<crate::agent::session::SessionInfo>,
    /// This window's viewport id — the token session-control requests are
    /// bound to.
    pub window: egui::ViewportId,
    /// Call-time resolution of the focused SSH pane's SFTP endpoint — the
    /// agent's remote file store waits out a still-connecting session
    /// through it. `None` for local panes.
    pub remote_watch: Option<crate::agent::store::RemoteEndpointWatch>,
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
    pub default_scope: crate::agent::types::Scope,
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
        window: window.viewport_id,
        default_scope: crate::agent::types::Scope::Local,
    };
    match focused {
        Some(sess) if sess.kind.is_ssh() => {
            ctx.default_scope = crate::agent::types::Scope::Remote;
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
    state: &crate::ssh::SshConnectionState,
    probe: crate::ssh::capability::HostCapability,
    watch: &Option<crate::agent::store::RemoteEndpointWatch>,
) -> ExecEnvStatus {
    use crate::ssh::SshConnectionState as S;
    match state {
        S::Connecting | S::Authenticating => ExecEnvStatus::Connecting,
        S::Disconnected(_) | S::Error(_) => ExecEnvStatus::Down,
        S::Connected => {
            if probe == crate::ssh::capability::HostCapability::Missing {
                return ExecEnvStatus::NoSftp;
            }
            match watch.as_ref().map(|w| (w)()) {
                Some(crate::agent::store::RemoteEndpointPoll::Ready(_)) => ExecEnvStatus::Ready,
                Some(crate::agent::store::RemoteEndpointPoll::Failed(_)) => ExecEnvStatus::NoSftp,
                _ => ExecEnvStatus::Opening,
            }
        }
    }
}

/// One-line state of a focused SSH session for the prompt grounding and the
/// drawer's hint row ("connected", "connecting", "disconnected: …").
pub(crate) fn remote_state_label(state: &crate::ssh::SshConnectionState) -> String {
    use crate::ssh::SshConnectionState;
    match state {
        SshConnectionState::Connected => "connected".to_string(),
        SshConnectionState::Connecting => "connecting".to_string(),
        SshConnectionState::Authenticating => "authenticating".to_string(),
        SshConnectionState::Disconnected(e) => format!("disconnected: {e}"),
        SshConnectionState::Error(e) => format!("error: {e}"),
    }
}

/// Send the user's Apply/Reject decision to the parked runner thread.
fn send_agent_decision(agent: &AgentRunHandle, decision: ApprovalDecision) {
    if let Ok(st) = agent.lock() {
        if let Some(tx) = &st.decisions {
            let _ = tx.send(decision);
        }
    }
    crate::repaint::notify_repaint();
}

/// Ask the agent loop to stop at the next turn/tool boundary. The streaming
/// read loop polls the flag between chunks, so this also cancels an in-flight
/// model request; dropping the streaming bubble immediately gives feedback
/// while the runner thread winds down.
fn stop_agent(agent: &AgentRunHandle) {
    if let Ok(mut st) = agent.lock() {
        st.abort.store(true, Ordering::Relaxed);
        st.streaming_text = None;
    }
    crate::repaint::notify_repaint();
}

/// Max width a bubble may span, shared by user-sent and assistant-reply bubbles
/// so wrapped lines leave the same trailing blank on both. Short content still
/// shrink-wraps below this cap.
fn bubble_max_width(ui: &egui::Ui) -> f32 {
    ui.available_width() * BUBBLE_WIDTH_FRAC
}

/// Render the AI chat drawer on the right side of a window (if open), plus the
/// "run" confirmation window. Called from `AppWindow::render_drawers`.
pub fn render_ai_drawer(window: &mut AppWindow, ctx: &egui::Context, cx: &mut WindowContext) {
    let theme: &crate::ui::ThemeColors = cx.theme;
    let lang = cx.language;
    let llm_config = cx.llm_config.clone();

    let active = window.active_tab;
    // Stable id for the composer TextEdit — the terminal panes check who
    // holds keyboard focus via this id (see render_terminal_session).
    // Computed before `tab` borrows the window mutably.
    let composer_id = window.ai_composer_id();
    // Mode-switch ids are salted with the viewport so drawers in different
    // windows never share click/animation state. Computed before `tab`
    // borrows the window mutably (same reason as composer_id).
    let mode_switch_id = egui::Id::new("ai_mode_switch").with(window.viewport_id);
    // Agent filesystem context must also be gathered before the mutable tab
    // borrow (it reads the window's SFTP panels) — and only for an OPEN
    // drawer: the gather walks local/remote panel state every frame, so a
    // closed drawer must return before it.
    let handle = {
        let Some(tab) = window.tabs.get(active) else {
            return;
        };
        tab.ai_chat.clone()
    };
    let open = handle.lock().map(|s| s.open).unwrap_or(false);
    if !open {
        return;
    }
    let panel_ctx = agent_panel_context(window);
    let Some(tab) = window.tabs.get_mut(active) else {
        return;
    };

    // Move a confirmed-run command out to `pending_ai_command` (consumed next
    // frame by the terminal runner, mirroring `pending_snippet`). Only reached
    // with the drawer open: a Run confirmed on the same frame the drawer
    // closes stays queued and executes when the drawer is next drawn — the
    // user did confirm it.
    {
        let mut st = handle.lock().unwrap();
        if let Some(cmd) = st.pending_run.take() {
            tab.pending_ai_command = Some(cmd);
        }
    }

    let mut do_send: Option<String> = None;
    // Set by tool cards / the approval modal when the user opens a full diff:
    // consumed below into the floating viewer's state.
    let mut diff_open: Option<DiffViewerState> = None;
    // Button intents collected while drawing. Declared out here so the
    // full-diff viewer — which renders after this panel and feeds the same
    // composer intent — can hand its own into the shared handling below.
    let mut run_wanted: Option<String> = None;
    let mut composer_wanted: Option<String> = None;
    let agent_handle = handle.lock().ok().map(|s| std::sync::Arc::clone(&s.agent));
    let agent_mode = handle.lock().map(|s| s.agent_mode).unwrap_or(false);

    // Width: the shared drawer default (DRAWER_WIDTH), user-resizable like
    // an IDE assistant tool window. The bounds keep at least MIN_TERMINAL_PX
    // of terminal visible and the chat legible.
    let screen_w = ctx.screen_rect().width();
    let max_w = (screen_w - MIN_TERMINAL_PX).max(280.0);

    egui::SidePanel::right("ai_drawer")
        .default_width(crate::ui::widgets::DRAWER_WIDTH.min(max_w))
        .width_range(280.0..=max_w)
        .resizable(true)
        .frame(drawer_frame(theme))
        .show(ctx, |ui| {
            crate::ui::widgets::drawer_seam(ui, theme);
            draw_header(ui, theme, lang, &llm_config, &handle, mode_switch_id);
            ui.separator();

            let mut composer_text = handle.lock().unwrap().input.clone();

            // Composer docked at the bottom FIRST: the dock claims its natural
            // content height (measured by egui — no hand-computed height
            // budget), so it is always fully visible, and everything above it
            // belongs to the messages.
            egui::TopBottomPanel::bottom("ai_composer_dock")
                .resizable(false)
                .frame(egui::Frame::none())
                .show_inside(ui, |ui| {
                    // Context chip row directly above the input: what the
                    // NEXT message will act on (host + remote readiness).
                    render_exec_env_row(ui, theme, lang, &panel_ctx, tab);
                    draw_composer(
                        ui,
                        theme,
                        lang,
                        ComposerArgs {
                            chat: &handle,
                            composer_text: &mut composer_text,
                            do_send: &mut do_send,
                            composer_id,
                        },
                    );
                });

            // Messages take exactly the space left above the composer dock.
            // Drag-to-scroll is off: the message list is a text-selection
            // surface first (a drag on a bubble selects text), and trackpad
            // scrolling still works via wheel events.
            crate::ui::views::ai_markdown::SelectionCapture::begin_frame(ui.ctx());
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .drag_to_scroll(false)
                .show(ui, |ui| {
                    // ONE transcript for both drawer modes: Chat and Agent
                    // share the run state, so the same path renders bubbles,
                    // tool cards, streaming text, and errors regardless of
                    // the mode the turn was sent in.
                    if let Some(agent) = &agent_handle {
                        draw_transcript(
                            ui,
                            theme,
                            lang,
                            agent,
                            composer_id,
                            &mut run_wanted,
                            &mut composer_wanted,
                            &mut diff_open,
                        );
                    }
                    ui.add_space(8.0);
                });
        });

    // Send the message (outside the panel borrow). One entry point for both
    // modes: `begin_ai_turn` picks the tool set + system prompt and spawns the
    // shared runner, which pushes the user message itself.
    if let Some(text) = do_send {
        if let Ok(mut st) = handle.lock() {
            st.input.clear();
            // Keep the sent text reachable through the composer's Up/Down.
            st.record_input_history(&text);
        }

        // The turn targets this tab's focused session, so describe *that*
        // environment (live cwd via OSC 7; remote host + probed os/arch/shell
        // for SSH sessions).
        let env = tab
            .sessions
            .get(tab.focused_session)
            .map(|s| {
                let mut e = s.kind.environment_summary();
                if let Some(cwd) = s.live_cwd() {
                    e.cwd = cwd;
                }
                e
            })
            .unwrap_or_else(ExecutionEnvironment::local);

        let ctx = AgentContext {
            env,
            local_root: panel_ctx.local_root.clone(),
            remote_root: panel_ctx.remote_root.clone(),
            remote_host: panel_ctx.remote_host.clone(),
            remote_watch: panel_ctx.remote_watch.clone(),
            remote_state: panel_ctx.remote_state.clone(),
            roster: panel_ctx.roster.clone(),
            window: panel_ctx.window,
            default_scope: panel_ctx.default_scope,
        };
        begin_ai_turn(
            llm_config,
            agent_mode,
            ctx,
            panel_ctx.remote_watch.clone(),
            handle.clone(),
            text,
        );
    }

    // A tool card asked to open its full diff: hand the state to the viewer.
    if let Some(viewer) = diff_open {
        if let Ok(mut st) = handle.lock() {
            st.diff_viewer = Some(viewer);
        }
    }

    // Confirmation window for a pending "Run" command.
    render_run_confirm(ctx, theme, lang, &handle);
    // Agent approval window for a pending file write/edit (its diff-entry
    // button also feeds the viewer).
    if let Some(agent) = &agent_handle {
        let mut approval_open: Option<DiffViewerState> = None;
        render_agent_approval(ctx, theme, lang, agent, &mut approval_open);
        if let Some(viewer) = approval_open {
            if let Ok(mut st) = handle.lock() {
                st.diff_viewer = Some(viewer);
            }
        }
    }
    // Full-diff viewer (opened from tool cards / the approval modal). Its
    // selectable diff lines join the SAME span registry as the transcript, so
    // it must render before the frame's selection bookkeeping reads spans.
    let _ = render_diff_viewer(
        ctx,
        theme,
        lang,
        &handle,
        agent_handle.as_ref(),
        composer_id,
    );

    // Selection bookkeeping for this frame, after every span (transcript AND
    // viewer) and any context menu has rendered.
    crate::ui::views::ai_markdown::SelectionCapture::end_frame(ctx);

    // If a Run button was clicked, ask for confirmation.
    if let Some(cmd) = run_wanted {
        if let Ok(mut st) = handle.lock() {
            st.confirm_run = Some(cmd);
        }
    }
    // A bubble's or a diff line's right-click menu asked to drop text into
    // the composer draft (newline-joined onto any existing text). The
    // composer already persisted its draft this frame, so append into the
    // persisted state — visible on the next frame.
    if let Some(text) = composer_wanted {
        if let Ok(mut st) = handle.lock() {
            if !st.input.is_empty() {
                st.input.push('\n');
            }
            st.input.push_str(&text);
        }
    }
}

// ── Sub-renderers ────────────────────────────────────────────────────────────

fn drawer_frame(theme: &crate::ui::ThemeColors) -> egui::Frame {
    // Flat (no shadow) — the 1px seam painted at the panel's left edge does
    // the separating.
    crate::ui::widgets::flat_drawer_frame(theme.bg_elevated)
}

/// The composer's context chip row: which machine the NEXT message will act
/// on. The host identity is persistent — quiet, dim, one line directly above
/// the input — because it is context, not status. Unix-style silence for the
/// REST of it: the status suffix only appears while the remote side is not
/// ready (host coming up, SFTP missing or channel opening, disconnected),
/// never when everything is fine. A disconnected host offers the guarded
/// reconnect here: the button only queues the intent; `gate_reconnect` on
/// the app side is the actual human path (protected hosts verify the owner).
fn render_exec_env_row(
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

fn draw_header(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    llm_config: &crate::llm::types::LlmConfig,
    handle: &std::sync::Arc<std::sync::Mutex<AiChatState>>,
    switch_id: egui::Id,
) {
    egui::Frame::none()
        .inner_margin(egui::Margin {
            left: PAD,
            right: 12.0,
            top: 14.0,
            bottom: 12.0,
        })
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                // Accent dot + title
                ui.vertical(|ui| {
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                        ui.painter().circle_filled(rect.center(), 4.0, theme.accent);
                        ui.label(
                            egui::RichText::new(lang.t("ai_title"))
                                .color(theme.fg_primary)
                                .size(tk::FONT_BASE)
                                .strong(),
                        );
                        // The active model rides the title line, trailing the
                        // name (style unchanged — dim, small). An over-long
                        // model id wraps to a second line rather than
                        // squeezing the ✕ out.
                        if !llm_config.model.is_empty() {
                            ui.label(
                                egui::RichText::new(&llm_config.model)
                                    .color(theme.fg_dim)
                                    .size(tk::FONT_XS),
                            );
                        }
                    });
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::icon_button(
                        ui,
                        theme,
                        Icon::X,
                        IconStyle::TAB,
                        theme.fg_dim,
                        Some(theme.fg_primary),
                    )
                    .clicked()
                    {
                        if let Ok(mut st) = handle.lock() {
                            st.open = false;
                        }
                    }
                });
            });

            // Mode switch (Chat / Agent) + agent-only auto-apply toggle.
            // The switch is locked while a run is in flight: the shared
            // conversation must not change capabilities mid-turn.
            let (agent_mode, auto_apply, running) = match handle.lock() {
                Ok(st) => {
                    let agent = st.agent.lock().ok();
                    (
                        st.agent_mode,
                        agent.as_ref().map(|a| a.auto_apply).unwrap_or(false),
                        agent.map(|a| a.is_running()).unwrap_or(false),
                    )
                }
                Err(_) => (false, false, false),
            };
            let mut want_mode = agent_mode;
            let mut want_auto = auto_apply;

            ui.horizontal(|ui| {
                let (chat_clicked, agent_clicked) =
                    mode_switch(ui, theme, lang, agent_mode, !running, switch_id);
                if chat_clicked {
                    want_mode = false;
                }
                if agent_clicked {
                    want_mode = true;
                }
                if agent_mode {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .checkbox(
                                &mut want_auto,
                                egui::RichText::new(lang.t("ai_auto_apply")).size(tk::FONT_XS),
                            )
                            .changed()
                        {
                            // Written back below, outside the borrow.
                        }
                    });
                }
            });

            if want_mode != agent_mode {
                if let Ok(mut st) = handle.lock() {
                    st.agent_mode = want_mode;
                }
            }
            if want_auto != auto_apply {
                if let Ok(st) = handle.lock() {
                    if let Ok(mut a) = st.agent.lock() {
                        a.auto_apply = want_auto;
                    }
                }
            }
        });
}

/// The header's Chat/Agent switch: a segmented control with a single accent
/// thumb that GLIDES between the two segments instead of two chips
/// hard-swapping fill. The motion is egui's per-frame eased animation
/// (`animate_value_with_time`); while in transit the thumb stretches along
/// its path and squashes vertically — a droplet pulled to whichever side
/// wins — and the two labels crossfade their colors with the same progress.
/// Hovering the inactive segment leans the thumb a few pixels toward it, the
/// magnetic half of the feel. `enabled=false` (mode locked while a run is in
/// flight) fades both segments and swallows clicks; hovering then explains
/// the lock.
fn mode_switch(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    agent_mode: bool,
    enabled: bool,
    id_salt: egui::Id,
) -> (bool, bool) {
    egui::Frame::none()
        .fill(theme.input_bg)
        .rounding(egui::Rounding::same(tk::RADIUS_SURFACE))
        .inner_margin(egui::Margin::symmetric(2.0, 2.0))
        .show(ui, |ui| {
            // Natural (unwrapped) label sizes drive the geometry.
            let font = egui::FontId::proportional(tk::FONT_SM);
            let job_for = |text: &str| {
                egui::text::LayoutJob::simple(
                    text.to_owned(),
                    font.clone(),
                    egui::Color32::WHITE,
                    f32::INFINITY,
                )
            };
            let chat_size = ui
                .fonts(|f| f.layout_job(job_for(lang.t("ai_mode_chat"))))
                .size();
            let agent_size = ui
                .fonts(|f| f.layout_job(job_for(lang.t("ai_mode_agent"))))
                .size();
            let pad_x = 12.0;
            let pad_y = 4.0;
            let seg_h = chat_size.y.max(agent_size.y) + pad_y * 2.0;
            let chat_w = chat_size.x + pad_x * 2.0;
            let agent_w = agent_size.x + pad_x * 2.0;

            let (content, _) =
                ui.allocate_exact_size(egui::vec2(chat_w + agent_w, seg_h), egui::Sense::hover());
            let chat_r = egui::Rect::from_min_size(content.min, egui::vec2(chat_w, seg_h));
            let agent_r = egui::Rect::from_min_max(
                egui::pos2(chat_r.max.x, content.min.y),
                egui::pos2(content.max.x, content.max.y),
            );

            // Interaction first, so hover state is available to the paint
            // below (pointer state comes from the current frame's input).
            // (`on_hover_*` consumes and returns the response, so reassign —
            // see Known Patterns.)
            let mut chat_resp = ui.interact(chat_r, id_salt.with("chat"), egui::Sense::click());
            let mut agent_resp = ui.interact(agent_r, id_salt.with("agent"), egui::Sense::click());
            chat_resp = chat_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            agent_resp = agent_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            if !enabled {
                // Both segments are greyed out; explain why.
                let locked = lang.t("ai_mode_locked");
                chat_resp = chat_resp.on_hover_text(locked);
                agent_resp = agent_resp.on_hover_text(locked);
            }

            // Magnetic pull: hovering the inactive side leans the thumb
            // toward it (only when the switch is unlocked).
            let chat_cx = chat_r.center().x;
            let agent_cx = agent_r.center().x;
            let mut target = if agent_mode { agent_cx } else { chat_cx };
            if enabled {
                if agent_mode && chat_resp.hovered() {
                    target -= 4.0;
                }
                if !agent_mode && agent_resp.hovered() {
                    target += 4.0;
                }
            }
            let thumb_cx = ui
                .ctx()
                .animate_value_with_time(id_salt.with("thumb"), target, 0.16);

            // Droplet stretch: `bell` is 0 at rest and peaks mid-slide.
            let span = agent_cx - chat_cx;
            let p = if span > 0.0 {
                ((thumb_cx - chat_cx) / span).clamp(0.0, 1.0)
            } else if agent_mode {
                1.0
            } else {
                0.0
            };
            let bell = 4.0 * p * (1.0 - p);
            let base_w = if agent_mode { agent_w } else { chat_w };
            let thumb_w = base_w * (1.0 + 0.20 * bell);
            let thumb_h = seg_h * (1.0 - 0.10 * bell);
            let thumb_fill = if enabled {
                theme.accent
            } else {
                theme.accent.gamma_multiply(0.5)
            };
            ui.painter().rect_filled(
                egui::Rect::from_center_size(
                    egui::pos2(thumb_cx, content.center().y),
                    egui::vec2(thumb_w, thumb_h),
                ),
                tk::RADIUS_CONTROL.min(thumb_h * 0.5),
                thumb_fill,
            );

            // Labels crossfade with the same progress: the side the thumb
            // reaches turns bright, the side it leaves turns dim. Baked into
            // the layout job so no per-glyph override is needed.
            let sel = if enabled {
                theme.button_text
            } else {
                theme.button_text.gamma_multiply(0.5)
            };
            let dim = theme.fg_dim;
            let chat_col = lerp_color(sel, dim, p);
            let agent_col = lerp_color(dim, sel, p);
            for (seg_r, text_w, color, text) in [
                (&chat_r, chat_size.x, chat_col, lang.t("ai_mode_chat")),
                (&agent_r, agent_size.x, agent_col, lang.t("ai_mode_agent")),
            ] {
                let job = egui::text::LayoutJob::simple(
                    text.to_owned(),
                    font.clone(),
                    color,
                    f32::INFINITY,
                );
                let galley = ui.fonts(|f| f.layout_job(job));
                ui.painter().galley(
                    egui::pos2(
                        seg_r.center().x - text_w / 2.0,
                        seg_r.center().y - galley.size().y / 2.0,
                    ),
                    galley,
                    color,
                );
            }

            (
                enabled && chat_resp.clicked(),
                enabled && agent_resp.clicked(),
            )
        })
        .inner
}

/// Opaque-color lerp for the mode-switch label crossfade.
fn lerp_color(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    let mix = |(x, y): (u8, u8)| {
        (x as f32 + (y as f32 - x as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    egui::Color32::from_rgba_unmultiplied(
        mix((a.r(), b.r())),
        mix((a.g(), b.g())),
        mix((a.b(), b.b())),
        mix((a.a(), b.a())),
    )
}

/// Streamed (in-flight) assistant reply. Shares the bubble chrome with the
/// finished message; its right-click menu lets the user copy the partial text
/// (or send it to the composer) without waiting for the reply to finish.
fn draw_streaming_bubble(
    ui: &mut egui::Ui,
    text: &str,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    composer_id: egui::Id,
    composer_wanted: &mut Option<String>,
) {
    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
        egui::Frame::none()
            .inner_margin(egui::Margin {
                left: PAD,
                right: PAD,
                top: 0.0,
                bottom: 0.0,
            })
            .show(ui, |ui| {
                bubble_frame(theme.bg_secondary).show(ui, |ui| {
                    // Lay out a break-anywhere galley so the bubble
                    // shrink-wraps to its actual content width (soft-wrap) —
                    // a plain wrapping Label fills the whole available width
                    // even when the wrapped text's widest line is narrower,
                    // which left a wide blank gap on the right.
                    let max_w = bubble_max_width(ui);
                    let mut job = egui::text::LayoutJob::simple(
                        text.to_owned(),
                        egui::FontId::proportional(tk::FONT_BASE),
                        theme.fg_primary,
                        max_w,
                    );
                    job.wrap.break_anywhere = true;
                    job.wrap.max_width = max_w;
                    let galley = ui.fonts(|f| f.layout_job(job));
                    ui.set_max_width(max_w);
                    let resp = ui.add(
                        egui::Label::new(egui::WidgetText::Galley(galley.clone())).selectable(true),
                    );
                    // Selection capture: partial streaming replies participate
                    // like finished bubbles (their menu offers copy selection).
                    crate::ui::views::ai_markdown::SelectionCapture::register_span(
                        ui.ctx(),
                        galley,
                        resp.rect.left_top(),
                        text,
                        true,
                    );
                    resp.context_menu(|ui| {
                        message_menu(ui, lang, text, composer_id, composer_wanted);
                    });
                    if resp.context_menu_opened() {
                        crate::ui::views::ai_markdown::SelectionCapture::note_menu_open(ui.ctx());
                    }
                });
            });
        ui.add_space(BUBBLE_GAP);
    });
}

/// A subtle "assistant is typing…" bubble with three animated accent dots,
/// replacing the default spinner while a reply is awaited (before any token
/// arrives, at which point `draw_streaming_bubble` takes over).
fn draw_thinking_bubble(ui: &mut egui::Ui, theme: &crate::ui::theme::ThemeColors) {
    let now = ui.input(|i| i.time);
    // The app repaints on activity, not a fixed 60 FPS, so while waiting for the
    // first token we must keep asking for repaints or the dots freeze on frame one.
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(50));
    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
        egui::Frame::none()
            .inner_margin(egui::Margin {
                left: PAD,
                right: PAD,
                top: 0.0,
                bottom: 0.0,
            })
            .show(ui, |ui| {
                bubble_frame(theme.bg_secondary).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let _ = icons::show(ui, Icon::Sparkles, IconStyle::INLINE, theme.accent);
                        ui.add_space(4.0);
                        // Three accent dots bouncing vertically in a staggered
                        // wave — each shifts up/down on a sine, offset per index.
                        for i in 0..3u32 {
                            let bounce = (now * 5.0 + i as f64 * 0.9).sin();
                            let y_off = (bounce * 2.5) as f32;
                            ui.add_space(2.0);
                            let (rect, _) =
                                ui.allocate_exact_size(egui::vec2(6.0, 12.0), egui::Sense::hover());
                            let center = egui::pos2(rect.center().x, rect.center().y + y_off);
                            ui.painter().circle_filled(center, 3.0, theme.accent);
                        }
                        ui.add_space(8.0);
                    });
                });
            });
        ui.add_space(BUBBLE_GAP);
    });
}

/// Render an error line clearly, translated for the sentinel `no_api_key` case.
fn draw_error(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    err: &str,
) {
    ui.add_space(4.0);
    let text = if err == "no_api_key" {
        lang.t("ai_no_key_configured")
    } else {
        err
    };
    egui::Frame::none()
        .inner_margin(egui::Margin {
            left: PAD,
            right: PAD,
            top: 0.0,
            bottom: 0.0,
        })
        .show(ui, |ui| {
            egui::Frame::none()
                .fill(theme.error_dim)
                .rounding(egui::Rounding::same(tk::RADIUS_SM))
                .inner_margin(egui::Margin::symmetric(8.0, 6.0))
                .show(ui, |ui| {
                    // No explicit width cap: this Ui is already inset by both
                    // frames' margins, and labels wrap at the available width.
                    ui.label(egui::RichText::new(text).color(theme.red).size(tk::FONT_SM));
                });
        });
}

/// Render a completed message bubble. Assistant replies show "Run" buttons under
/// fenced code blocks (writing the chosen command into `run_wanted`); any
/// bubble's right-click menu offers copy / add-to-composer (`composer_wanted`)
/// and, over a live label selection, send-selection-to-AI (which also focuses
/// `composer_id`).
fn draw_bubble(
    ui: &mut egui::Ui,
    content: &str,
    is_user: bool,
    theme: &crate::ui::theme::ThemeColors,
    lang: crate::ui::Language,
    composer_id: egui::Id,
    run_wanted: &mut Option<String>,
    composer_wanted: &mut Option<String>,
) {
    let bg = if is_user {
        theme.accent_alpha(32)
    } else {
        theme.bg_secondary
    };
    // Assistant bubbles carry a small role icon; user bubbles stay minimal.
    let role_icon = if is_user { None } else { Some(Icon::Sparkles) };

    // Measure the content's natural (unwrapped) width so a short message
    // shrink-wraps its bubble instead of filling the row.
    let content_w = measure_bubble_content(ui, content, role_icon);

    // The bubble frame adds 14px padding on each side. Content wraps at the
    // bubble's *inner* width, not the measured unwrapped width: for a long
    // message the bubble is capped at a fraction of the drawer width (so a
    // user bubble on the right still keeps a gap from the left edge, and an
    // assistant bubble on the left keeps one from the right) and the text
    // soft-wraps inside it instead of clipping.
    let max_w = bubble_max_width(ui) - BUBBLE_PAD_X2;
    let wrap_w = content_w.min(max_w);
    let w = wrap_w + BUBBLE_PAD_X2;

    // User bubbles align RIGHT (like ChatGPT/WeChat); assistant bubbles align
    // LEFT. Shrink-wrapping is done by allocating the frame exactly `w` wide,
    // because a filling frame under `Align::Max`/`Min` otherwise stretches to
    // the full row regardless of content. A trailing `PAD` keeps the bubble off
    // the drawer edge on its aligned side.
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), 0.0),
        if is_user {
            egui::Layout::right_to_left(egui::Align::Min)
        } else {
            egui::Layout::left_to_right(egui::Align::Min)
        },
        |ui| {
            ui.add_space(PAD);
            ui.allocate_ui_with_layout(
                egui::vec2(w, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_min_width(w);
                    // Selection capture: the bubble's padding joins its spans'
                    // hit area, so a drag that starts on a short message's
                    // padding still selects text instead of falling through to
                    // the scroll area.
                    crate::ui::views::ai_markdown::SelectionCapture::open_bubble(ui.ctx());
                    let frame = bubble_frame(bg).show(ui, |ui| {
                        // Text always reads left-aligned, even inside the
                        // right-floating user bubble (else every wrapped line
                        // would right-align and leave a ragged left edge).
                        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                            ui.set_max_width(wrap_w);
                            if let Some(icon) = role_icon {
                                let _ = icons::show(ui, icon, IconStyle::INLINE, theme.accent);
                                ui.add_space(2.0);
                            }
                            if is_user {
                                draw_sent_message(
                                    ui,
                                    content,
                                    theme,
                                    wrap_w,
                                    lang,
                                    composer_id,
                                    composer_wanted,
                                );
                            } else {
                                render_markdown(
                                    ui,
                                    content,
                                    theme,
                                    tk::FONT_BASE,
                                    wrap_w,
                                    |ui, block| {
                                        code_block(ui, theme, lang, block, run_wanted);
                                    },
                                    |ui| {
                                        message_menu(
                                            ui,
                                            lang,
                                            content,
                                            composer_id,
                                            composer_wanted,
                                        )
                                    },
                                );
                            }
                        });
                    });
                    crate::ui::views::ai_markdown::SelectionCapture::close_bubble(
                        ui.ctx(),
                        frame.response.rect,
                    );
                },
            );
        },
    );
    ui.add_space(BUBBLE_GAP);
}

/// Font-change canary for the bubble caches: the width of a one-character
/// galley that egui itself caches and invalidates when the font definitions
/// change. Including it in a cache key makes our entries self-invalidate on
/// `set_fonts` (Settings font swap) without any egui internals — egui
/// rebuilds `Fonts`, the canary galley re-shapes, its width moves, the key
/// misses, and the entry re-measures.
fn font_epoch(ui: &egui::Ui) -> f32 {
    let font_id = egui::FontId::proportional(tk::FONT_BASE);
    ui.fonts(|f| {
        f.layout_no_wrap("m".to_owned(), font_id, egui::Color32::WHITE)
            .size()
            .x
    })
}

/// Measure the natural (unwrapped) width of a bubble's content: the widest
/// line a body renders at the given font, used to shrink-wrap the bubble frame
/// for short messages. The optional role icon contributes its fixed square
/// size. Returns the width in points, before any frame padding.
///
/// Cached per (content hash, icon presence): a transcript re-measures every
/// bubble every frame, and the unwrapped galley for a long message costs a
/// full layout plus a full-text clone — the cache makes the steady state a
/// single hash pass.
fn measure_bubble_content(ui: &mut egui::Ui, content: &str, role_icon: Option<Icon>) -> f32 {
    let icon_w = if role_icon.is_some() {
        IconStyle::INLINE.size
    } else {
        0.0
    };
    let id = egui::Id::new("ai_bubble_natural_w")
        .with(font_epoch(ui).to_bits())
        .with(crate::ui::views::ai_markdown::content_hash(content))
        .with(icon_w != 0.0);
    if let Some(w) = ui.ctx().data_mut(|d| d.get_temp::<f32>(id)) {
        return w;
    }
    let font_id = egui::FontId::proportional(tk::FONT_BASE);
    let galley = ui.fonts(|f| f.layout_no_wrap(content.to_owned(), font_id, egui::Color32::WHITE));
    let w = galley.size().x.max(icon_w);
    ui.ctx().data_mut(|d| d.insert_temp(id, w));
    w
}

/// Render a sent (user) message the way ChatGPT / Claude render their own
/// bubbles: soft-wrap at the bubble width, and break *anywhere* (even inside
/// a long URL / command / base64 run) so the bubble always shrink-wraps its
/// content. No horizontal scrolling — that is what left wide blank margins on
/// both sides when a line overruns.
fn draw_sent_message(
    ui: &mut egui::Ui,
    content: &str,
    theme: &crate::ui::theme::ThemeColors,
    max_w: f32,
    lang: crate::ui::Language,
    composer_id: egui::Id,
    composer_wanted: &mut Option<String>,
) {
    let font_id = egui::FontId::proportional(tk::FONT_BASE);

    // Build a wrap-anywhere layout job and lay it out into a galley ourselves,
    // because `WidgetText::LayoutJob` has its `max_width`/wrap fields overridden
    // by the surrounding layout — the galley form is the only way to guarantee
    // `break_anywhere` (the CSS `overflow-wrap: anywhere` equivalent) applies.
    //
    // Cached per (font epoch, content hash, rounded wrap width): a transcript
    // re-renders every user bubble every frame, and rebuilding the job clones
    // the full text each time. egui's own galley cache makes the shaping free
    // on repeat, but the job build + full-text hash still costs per frame —
    // this skips both. (egui rounds wrap widths itself, so the rounded key
    // matches exactly what the layout would use.)
    let galley_id = egui::Id::new("ai_sent_galley")
        .with(font_epoch(ui).to_bits())
        .with(crate::ui::views::ai_markdown::content_hash(content))
        .with(max_w.round() as i32);
    let galley: std::sync::Arc<egui::Galley> = match ui
        .ctx()
        .data_mut(|d| d.get_temp::<std::sync::Arc<egui::Galley>>(galley_id))
    {
        Some(g) => g,
        None => {
            let mut job =
                egui::text::LayoutJob::simple(content.to_owned(), font_id, theme.fg_primary, max_w);
            job.wrap.break_anywhere = true;
            job.wrap.max_width = max_w;
            let galley = ui.fonts(|f| f.layout_job(job));
            ui.ctx()
                .data_mut(|d| d.insert_temp(galley_id, std::sync::Arc::clone(&galley)));
            galley
        }
    };

    ui.set_max_width(max_w);
    let resp = ui.add(egui::Label::new(egui::WidgetText::Galley(galley.clone())).selectable(true));
    // Selection capture: this pre-built galley IS what the label renders, so
    // registering it directly needs no re-measurement.
    crate::ui::views::ai_markdown::SelectionCapture::register_span(
        ui.ctx(),
        galley,
        resp.rect.left_top(),
        content,
        true,
    );
    resp.context_menu(|ui| {
        message_menu(ui, lang, content, composer_id, composer_wanted);
    });
    if resp.context_menu_opened() {
        crate::ui::views::ai_markdown::SelectionCapture::note_menu_open(ui.ctx());
    }
}

/// Right-click menu shared by every chat bubble (and every selectable span in
/// it): with a captured selection, "send to AI" pushes just the selected
/// fragment into the composer (parity with the terminal's
/// send-selection-to-AI) and focuses it, and "copy selection" copies just the
/// selected fragment; the whole message stays reachable as "copy all".
/// Without a selection there is a single "copy" acting on the whole message.
///
/// The selected fragment comes from `SelectionCapture`'s sticky snapshot —
/// NOT the system clipboard (egui only copies a label selection on Cmd+C, and
/// it deselects one frame before a menu button's click lands, so neither the
/// clipboard nor egui's live state can be read at click time).
fn message_menu(
    ui: &mut egui::Ui,
    lang: crate::ui::Language,
    content: &str,
    composer_id: egui::Id,
    composer_wanted: &mut Option<String>,
) {
    let selection = crate::ui::views::ai_markdown::SelectionCapture::snapshot(ui.ctx());
    if let Some(sel) = &selection {
        if ui.button(lang.t("send_to_ai")).clicked() {
            *composer_wanted = Some(sel.clone());
            // Focus follows the send, like the terminal path: the composer
            // takes keyboard focus and the panes stand down for it.
            ui.ctx().memory_mut(|mem| mem.request_focus(composer_id));
            crate::ui::views::ai_markdown::SelectionCapture::consume(ui.ctx());
            ui.close_menu();
        }
        if ui.button(lang.t("copy_selection")).clicked() {
            ui.ctx().copy_text(sel.clone());
            crate::ui::views::ai_markdown::SelectionCapture::consume(ui.ctx());
            ui.close_menu();
        }
    }
    let whole_label = if selection.is_some() {
        lang.t("copy_all")
    } else {
        lang.t("copy")
    };
    if ui.button(whole_label).clicked() {
        ui.ctx().copy_text(content.to_owned());
        ui.close_menu();
    }
    if ui.button(lang.t("add_to_input")).clicked() {
        *composer_wanted = Some(content.to_owned());
        ui.close_menu();
    }
}

/// Floating, thin scroll bars that overlay their content instead of allocating
/// their own tall row beneath it. Shared by the code cards, the user-message
/// panes and the run-confirmation dialog.
fn thin_floating_scroll(ui: &mut egui::Ui) {
    ui.style_mut().spacing.scroll.floating = true;
    ui.style_mut().spacing.scroll.floating_width = 3.0;
    ui.style_mut().spacing.scroll.bar_width = 3.0;
    ui.style_mut().spacing.scroll.bar_inner_margin = 0.0;
    ui.style_mut().spacing.scroll.bar_outer_margin = 0.0;
}

/// A single fenced code block: a `input_bg` box with a monospace command and
/// accent "Run" / "Copy" actions on its right.
fn code_block(
    ui: &mut egui::Ui,
    theme: &crate::ui::theme::ThemeColors,
    lang: crate::ui::Language,
    block: &str,
    run_wanted: &mut Option<String>,
) {
    let cmd = block.trim().to_string();
    if cmd.is_empty() {
        return;
    }
    egui::Frame::none()
        .fill(theme.input_bg)
        .rounding(egui::Rounding::same(tk::RADIUS_SM))
        .inner_margin(egui::Margin {
            left: 10.0,
            right: 10.0,
            top: 7.0,
            bottom: 7.0,
        })
        .show(ui, |ui| {
            // Push a unique id scope per block using an auto-incrementing id
            // (NOT the command text — identical commands must still get distinct
            // ids). This isolates the horizontal ScrollArea and Run/Copy buttons
            // from siblings and the enclosing vertical scroll area.
            ui.push_id(ui.next_auto_id(), |ui| {
                // Floating, thin scroll bar so it overlays the command instead
                // of allocating its own tall row beneath it.
                ui.scope(|ui| {
                    thin_floating_scroll(ui);
                    egui::ScrollArea::horizontal()
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                        )
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let cmd_rt = egui::RichText::new(&cmd)
                                    .color(theme.fg_primary)
                                    .size(tk::FONT_SM)
                                    .monospace();
                                let cmd_resp =
                                    ui.add(egui::Label::new(cmd_rt.clone()).selectable(true));
                                // Selection capture: the command text joins the
                                // drawer-wide span registry.
                                {
                                    let mut job = egui::WidgetText::from(cmd_rt).into_layout_job(
                                        ui.style(),
                                        egui::FontSelection::Default,
                                        ui.text_valign(),
                                    );
                                    job.wrap.max_width = ui.available_width();
                                    job.halign = ui.layout().horizontal_placement();
                                    job.justify = ui.layout().horizontal_justify();
                                    let galley = ui.fonts(|f| f.layout_job(job));
                                    let frozen =
                                        crate::ui::views::ai_markdown::SelectionCapture::register_span(
                                            ui.ctx(),
                                            galley,
                                            cmd_resp.rect.left_top(),
                                            &cmd,
                                            true,
                                        );
                                    crate::ui::views::ai_markdown::paint_frozen_selection(
                                        ui,
                                        &frozen,
                                    );
                                }
                                // Fixed gap so the command's last characters never
                                // touch the Run/Copy actions when scrolled to the end.
                                ui.add_space(56.0);
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let small = |text: &str| {
                                            egui::RichText::new(text)
                                                .color(theme.accent)
                                                .size(tk::FONT_SM)
                                                .strong()
                                        };
                                        if ui
                                            .add(egui::Button::new(small("Run")).frame(false))
                                            .clicked()
                                        {
                                            *run_wanted = Some(cmd.clone());
                                        }
                                        if ui
                                            .add(
                                                egui::Button::new(small(lang.t("copy")))
                                                    .frame(false),
                                            )
                                            .clicked()
                                        {
                                            if let Ok(mut clipboard) = arboard::Clipboard::new() {
                                                let _ = clipboard.set_text(cmd.clone());
                                            }
                                        }
                                    },
                                );
                            });
                        });
                });
            });
        });
}

fn bubble_frame(fill: egui::Color32) -> egui::Frame {
    egui::Frame {
        fill,
        inner_margin: egui::Margin {
            left: 14.0,
            right: 14.0,
            top: 10.0,
            bottom: 10.0,
        },
        rounding: egui::Rounding {
            nw: tk::RADIUS_SURFACE,
            ne: tk::RADIUS_SURFACE,
            sw: tk::RADIUS_SURFACE,
            se: 2.0,
        },
        stroke: egui::Stroke::NONE,
        ..Default::default()
    }
}

/// Everything [`draw_composer`] needs beyond `ui`/`theme`/`lang`, bundled to
/// keep the argument list short.
struct ComposerArgs<'a> {
    chat: &'a std::sync::Arc<std::sync::Mutex<AiChatState>>,
    composer_text: &'a mut String,
    /// Outbox: set to `Some(text)` when the user submits the draft.
    do_send: &'a mut Option<String>,
    composer_id: egui::Id,
}

fn draw_composer(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    args: ComposerArgs<'_>,
) {
    let ComposerArgs {
        chat: handle,
        composer_text,
        do_send,
        composer_id,
    } = args;
    // One busy source for both modes: the shared run state. While a turn is
    // in flight Send is disabled (the runner's idle guard would reject a
    // second message anyway) and Stop is offered.
    let agent_running = handle
        .lock()
        .ok()
        .and_then(|s| s.agent.lock().map(|a| a.is_running()).ok())
        .unwrap_or(false);
    let busy = agent_running;

    ui.separator();
    egui::Frame::none()
        .inner_margin(egui::Margin::symmetric(PAD, 10.0))
        .show(ui, |ui| {
            // Input box on a rounded `input_bg` background.
            egui::Frame::none()
                .fill(theme.input_bg)
                .rounding(egui::Rounding::same(tk::RADIUS_CONTROL))
                .stroke(egui::Stroke::new(1.0, theme.input_border))
                .inner_margin(egui::Margin::symmetric(10.0, 8.0))
                .show(ui, |ui| {
                    let edit = egui::TextEdit::multiline(composer_text)
                        .id(composer_id)
                        .hint_text(lang.t("ai_input_placeholder"))
                        .desired_rows(COMPOSER_EDIT_ROWS)
                        .desired_width(f32::INFINITY)
                        .font(egui::FontId::proportional(tk::FONT_BASE))
                        .frame(false);
                    // egui multiline TextEdits grow unboundedly with content and
                    // never scroll on their own, so a long draft would push the
                    // Send button off the drawer. Cap the editor at the fixed
                    // two-row height and let overflow scroll inside the composer
                    // (egui scrolls the nearest enclosing ScrollArea only, so
                    // the message list above is unaffected). The cap must cover
                    // the TextEdit's own vertical margin, or the bottom of the
                    // box is clipped.
                    let edit_h = composer_edit_height(ui);
                    let mut te_out = None;
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .max_height(edit_h)
                        .id_salt(composer_id.with("composer_scroll"))
                        .show(ui, |ui| {
                            te_out = Some(edit.show(ui));
                        });
                    let te = te_out.expect("the composer TextEdit rendered");
                    let resp = te.response.clone();
                    // Cache the caret row for next frame's Up/Down history
                    // rule (the decision needs the pre-keypress position).
                    // Read last frame's value BEFORE overwriting it: by the
                    // time control reaches here egui has already consumed any
                    // arrow key and moved the caret, so the value about to be
                    // written is post-move and useless to this frame.
                    let caret_row_now = te.cursor_range.as_ref().map(|r| r.primary.rcursor.row);
                    let caret_row_prev: Option<usize> = ui.ctx().data_mut(|d| {
                        let prev: Option<usize> = d
                            .get_temp(composer_caret_row_id(composer_id))
                            .unwrap_or(None);
                        d.insert_temp(composer_caret_row_id(composer_id), caret_row_now);
                        prev
                    });
                    // Enter sends; Shift+Enter inserts a newline.
                    let enter_pressed = resp.has_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
                    let can_send = !composer_text.trim().is_empty() && !busy;

                    // Up/Down recall the composer's sent history, shell-style.
                    // Up engages while already navigating, or from the live
                    // draft — but only with the caret on the first logical
                    // line, so multiline caret motion keeps working — and it
                    // saves the draft on the first step. Down steps back and,
                    // past the newest entry, restores the draft. The recalled
                    // text replaces the composer wholesale, caret parked at
                    // its end. Plain arrows only: with Shift/Cmd they keep
                    // their selection/movement roles.
                    let arrow = ui.input(|i| {
                        let plain = !i.modifiers.shift
                            && !i.modifiers.alt
                            && !i.modifiers.ctrl
                            && !i.modifiers.command;
                        if !plain {
                            return None;
                        }
                        if i.key_pressed(egui::Key::ArrowUp) {
                            Some(true)
                        } else if i.key_pressed(egui::Key::ArrowDown) {
                            Some(false)
                        } else {
                            None
                        }
                    });
                    if resp.has_focus() {
                        if let Some(up) = arrow {
                            if let Ok(mut st) = handle.lock() {
                                // A manual edit while navigating leaves
                                // history mode; the next Up re-arms draft
                                // saving against the edited text.
                                if let Some(pos) = st.history_pos {
                                    if st.input_history.get(pos).map(String::as_str)
                                        != Some(composer_text.as_str())
                                    {
                                        st.history_pos = None;
                                        st.history_draft = None;
                                    }
                                }
                                // The caret row the composer had BEFORE this
                                // frame: egui's TextEdit has already consumed
                                // the ArrowUp and moved the caret by the time
                                // control returns here, so the engagement rule
                                // must look at the cached previous-frame row
                                // (Up from line 2 lands on line 1; another Up
                                // — now reading row 0 — recalls the history).
                                let on_first_row = caret_row_prev.is_none_or(|row| row == 0);
                                if up {
                                    match st.history_pos {
                                        None => {
                                            let engaged = composer_text.is_empty() || on_first_row;
                                            if engaged && !st.input_history.is_empty() {
                                                st.history_draft = Some(composer_text.clone());
                                                st.history_pos = Some(st.input_history.len() - 1);
                                            }
                                        }
                                        Some(pos) if pos > 0 => {
                                            st.history_pos = Some(pos - 1);
                                        }
                                        _ => {}
                                    }
                                } else if let Some(pos) = st.history_pos {
                                    if pos + 1 < st.input_history.len() {
                                        st.history_pos = Some(pos + 1);
                                    } else {
                                        // Past the newest entry: back to the
                                        // live draft.
                                        *composer_text =
                                            st.history_draft.take().unwrap_or_default();
                                        st.history_pos = None;
                                    }
                                }
                                if let Some(pos) = st.history_pos {
                                    *composer_text = st.input_history[pos].clone();
                                }
                            }
                            // Park the caret at the end of the recalled text.
                            if let Some(mut edit) =
                                egui::widgets::text_edit::TextEditState::load(ui.ctx(), composer_id)
                            {
                                let end = egui::text::CCursor::new(composer_text.chars().count());
                                edit.cursor
                                    .set_char_range(Some(egui::text::CCursorRange::one(end)));
                                edit.store(ui.ctx(), composer_id);
                            }
                        }
                    }

                    let mut send_clicked = false;
                    let mut stop_clicked = false;
                    ui.add_space(6.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn = ui.add_enabled(
                            can_send,
                            egui::Button::new(
                                egui::RichText::new(if busy {
                                    lang.t("loading")
                                } else {
                                    lang.t("ai_send")
                                })
                                .color(theme.button_text)
                                .size(tk::FONT_MD)
                                .strong(),
                            )
                            .fill(theme.accent)
                            .rounding(tk::RADIUS_CONTROL)
                            .min_size(egui::vec2(88.0, 30.0)),
                        );
                        send_clicked = btn.clicked();
                        // Stop sits left of Send and works even mid-approval
                        // (the runner treats an abort while parked as Reject).
                        if agent_running
                            && ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new(lang.t("ai_stop"))
                                            .color(theme.red)
                                            .size(tk::FONT_MD)
                                            .strong(),
                                    )
                                    .fill(theme.input_bg)
                                    .stroke(egui::Stroke::new(1.0, theme.input_border))
                                    .rounding(tk::RADIUS_CONTROL)
                                    .min_size(egui::vec2(72.0, 30.0)),
                                )
                                .clicked()
                        {
                            stop_clicked = true;
                        }
                    });

                    if stop_clicked {
                        if let Ok(s) = handle.lock() {
                            stop_agent(&s.agent);
                        }
                    }

                    // Persist the composer draft so it survives redraws.
                    if let Ok(mut st) = handle.lock() {
                        st.input = composer_text.clone();
                    }

                    if can_send && (enter_pressed || send_clicked) {
                        *do_send = Some(composer_text.trim().to_string());
                    }
                });
        });
}

/// Height cap of the command box in the run-confirmation window: long commands
/// scroll inside it instead of stretching the window past the screen (which
/// used to push the Run / Cancel buttons out of reach).
fn confirm_code_max_height(screen_h: f32) -> f32 {
    (screen_h * 0.35).clamp(120.0, 320.0)
}

/// Width cap of the run-confirmation window; wider commands pan horizontally
/// inside the command box, like the drawer's code cards.
fn confirm_max_width(screen_w: f32) -> f32 {
    (screen_w * 0.7).min(560.0)
}

/// Confirmation window shown when the user clicks "Run" on a code block.
fn render_run_confirm(
    ctx: &egui::Context,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    handle: &std::sync::Arc<std::sync::Mutex<AiChatState>>,
) {
    let Some(cmd) = handle.lock().ok().and_then(|s| s.confirm_run.clone()) else {
        return;
    };

    let screen = ctx.screen_rect();
    let max_w = confirm_max_width(screen.width());
    let code_h = confirm_code_max_height(screen.height());

    let mut confirmed = false;
    let mut cancelled = false;

    crate::ui::widgets::modal_overlay(
        ctx,
        egui::Id::new("modal_overlay").with("ai_run_confirm"),
        theme,
    );
    egui::Window::new("ai_run_confirm")
        // Above the full-diff viewer (a Middle-order Area created later in
        // the frame would otherwise paint over this modal).
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .title_bar(false)
        .resizable(false)
        .collapsible(false)
        .max_width(max_w)
        .frame(crate::ui::widgets::dialog_frame(theme))
        .show(ctx, |ui| {
            ui.set_max_width(max_w - 2.0 * 20.0); // minus the dialog frame's inner margin
            ui.label(
                egui::RichText::new(lang.t("ai_confirm_run"))
                    .color(theme.fg_primary)
                    .size(tk::FONT_BASE)
                    .strong(),
            );
            ui.add_space(tk::SPACE_SM);
            egui::Frame::none()
                .fill(theme.input_bg)
                .rounding(egui::Rounding::same(6.0))
                .inner_margin(egui::Margin::symmetric(10.0, 8.0))
                .show(ui, |ui| {
                    // Scroll in BOTH directions, capped in height: many lines
                    // scroll vertically, over-long lines pan horizontally —
                    // the buttons below always stay visible and clickable.
                    ui.push_id("ai_run_confirm_code", |ui| {
                        ui.scope(|ui| {
                            thin_floating_scroll(ui);
                            egui::ScrollArea::both()
                                .auto_shrink([true, true])
                                .max_height(code_h)
                                .scroll_bar_visibility(
                                    egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                                )
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(&cmd)
                                                .color(theme.fg_primary)
                                                .size(tk::FONT_MD)
                                                .monospace(),
                                        )
                                        .selectable(true)
                                        .extend(),
                                    );
                                });
                        });
                    });
                });
            ui.add_space(tk::SPACE_MD);
            ui.horizontal(|ui| {
                if ui
                    .add(crate::ui::widgets::danger_button(lang.t("ai_run"), theme))
                    .clicked()
                {
                    confirmed = true;
                }
                if ui
                    .add(crate::ui::widgets::secondary_button(
                        lang.t("ai_cancel"),
                        theme,
                    ))
                    .clicked()
                {
                    cancelled = true;
                }
            });
        });

    if confirmed || cancelled {
        let mut st = handle.lock().unwrap();
        st.confirm_run = None;
        if confirmed {
            st.pending_run = Some(cmd);
        }
    }
}

// ── Unified transcript ───────────────────────────────────────────────────────

/// Render the tab's one AI transcript (Chat and Agent turns alike): user and
/// assistant bubbles (same shapes as the classic chat), tool-invocation
/// cards, the streaming reply, and run errors.
#[allow(clippy::too_many_arguments)]
fn draw_transcript(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    agent: &AgentRunHandle,
    composer_id: egui::Id,
    run_wanted: &mut Option<String>,
    composer_wanted: &mut Option<String>,
    diff_open: &mut Option<DiffViewerState>,
) {
    let Ok(st) = agent.lock() else {
        return;
    };
    if st.entries.is_empty() && st.streaming_text.is_none() {
        draw_drawer_empty_state(ui, theme, lang);
    }
    let waiting = matches!(st.status, RunStatus::WaitingApproval);
    // A run of CONSECUTIVE file operations (reads, listings and writes
    // alike — [`crate::agent::tools::is_file_tool`]) shares one bubble with
    // a file list; any other entry breaks the run and every non-file tool
    // keeps its own card.
    let mut i = 0;
    while i < st.entries.len() {
        match &st.entries[i] {
            TranscriptEntry::User { text } => {
                draw_bubble(
                    ui,
                    text,
                    true,
                    theme,
                    lang,
                    composer_id,
                    &mut None,
                    composer_wanted,
                );
                i += 1;
            }
            TranscriptEntry::Assistant { text } => {
                draw_bubble(
                    ui,
                    text,
                    false,
                    theme,
                    lang,
                    composer_id,
                    run_wanted,
                    composer_wanted,
                );
                i += 1;
            }
            TranscriptEntry::Tool(card) => {
                if crate::agent::tools::is_file_tool(&card.name) {
                    let start = i;
                    while matches!(
                        st.entries.get(i),
                        Some(TranscriptEntry::Tool(c))
                            if crate::agent::tools::is_file_tool(&c.name)
                    ) {
                        i += 1;
                    }
                    let cards: Vec<&ToolCard> = st.entries[start..i]
                        .iter()
                        .map(|e| match e {
                            TranscriptEntry::Tool(c) => c,
                            _ => unreachable!("run only collects tool entries"),
                        })
                        .collect();
                    // Every sibling bubble Ui under the transcript shares the
                    // same stable id (`with("child")` — only the unique_id
                    // counter differs), so ids derived from `ui.id()` alone
                    // are IDENTICAL across bubbles: two write runs both minted
                    // `("file_change_row", 0)` and egui painted "Second use of
                    // widget ID" over the card. Namespace each run by its
                    // entry position (stable: entries are append-only).
                    ui.push_id(start, |ui| {
                        draw_file_change_group(ui, theme, lang, &cards, diff_open);
                    });
                } else {
                    draw_tool_card(ui, theme, lang, card);
                    i += 1;
                }
            }
        }
    }
    if let Some(buf) = &st.streaming_text {
        if buf.is_empty() {
            draw_thinking_bubble(ui, theme);
        } else {
            draw_streaming_bubble(ui, buf, theme, lang, composer_id, composer_wanted);
        }
    } else if waiting {
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(lang.t("ai_agent_waiting"))
                .color(theme.fg_dim)
                .size(tk::FONT_SM),
        );
    } else if st.is_running() {
        draw_thinking_bubble(ui, theme);
    }
    if let Some(err) = &st.error {
        draw_error(ui, theme, lang, err);
    }
}

fn draw_drawer_empty_state(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
) {
    ui.add_space(16.0);
    ui.vertical_centered(|ui| {
        let _ = icons::show(ui, Icon::Sparkles, IconStyle::EMPTY, theme.accent);
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(lang.t("ai_drawer_empty"))
                .color(theme.fg_dim)
                .size(tk::FONT_MD),
        );
    });
    ui.add_space(12.0);
}

/// One tool invocation card: tool name + scope badge + target path + status
/// chip. Only non-file tools route here (session tools, `run_command`);
/// file operations are grouped by [`draw_file_change_group`]. Returns the
/// card's rect (tests compare layouts through it).
fn draw_tool_card(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    card: &ToolCard,
) -> egui::Rect {
    // Session tools carry no filesystem scope — no badge for them.
    let scope_label = card.scope.map(|s| match s {
        Scope::Local => lang.t("ai_scope_local"),
        Scope::Remote => lang.t("ai_scope_remote"),
    });
    let scope_color = card.scope.map(|s| match s {
        Scope::Local => theme.accent,
        Scope::Remote => theme.warning,
    });
    let (status_text, status_color) = match &card.status {
        ToolStatus::Ok => (lang.t("ai_status_ok"), theme.green),
        ToolStatus::Applied => (lang.t("ai_status_applied"), theme.green),
        ToolStatus::Rejected => (lang.t("ai_status_rejected"), theme.warning),
        ToolStatus::Error(_) => (lang.t("ai_status_error"), theme.red),
    };

    ui.add_space(2.0);
    // Tool cards are just another content kind in the transcript's single
    // bubble style: same chrome (`bubble_frame`), same left alignment and PAD
    // inset as assistant replies — only the content differs. The frame's
    // content Ui inherits the surrounding layout, so the bubble is wrapped in
    // a top-down child (like `draw_bubble` does) or its rows would flow
    // sideways; the card keeps its full-width footprint for the right-aligned
    // status chip.
    let card_resp = ui
        .allocate_ui_with_layout(
            egui::vec2(ui.available_width(), 0.0),
            egui::Layout::left_to_right(egui::Align::Min),
            |ui| {
                ui.add_space(PAD);
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width() - PAD, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_min_width(ui.available_width());
                        bubble_frame(theme.bg_secondary).show(ui, |ui| {
                            ui.set_max_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(&card.name)
                                        .color(theme.fg_primary)
                                        .size(tk::FONT_SM)
                                        .monospace()
                                        .strong(),
                                );
                                if let (Some(label), Some(color)) = (scope_label, scope_color) {
                                    ui.label(
                                        egui::RichText::new(label).color(color).size(tk::FONT_XS),
                                    );
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(format!("● {}", status_text))
                                                .color(status_color)
                                                .size(tk::FONT_XS),
                                        );
                                    },
                                );
                            });
                            if !card.path.is_empty() {
                                ui.label(
                                    egui::RichText::new(shorten_path(&card.path, 64))
                                        .color(theme.fg_dim)
                                        .size(tk::FONT_XS)
                                        .monospace(),
                                );
                            }
                            if let Some(err) = card.status.error_text() {
                                ui.label(
                                    egui::RichText::new(err.as_str())
                                        .color(theme.red)
                                        .size(tk::FONT_XS),
                                );
                            }
                        })
                    },
                )
                .inner
            },
        )
        .inner;
    ui.add_space(BUBBLE_GAP);
    card_resp.response.rect
}

/// One bubble for a RUN of consecutive file operations (reads, listings and
/// writes alike): a header (the tool names + combined change stats, omitted
/// when nothing changed), one row per file op (path, per-file stats for
/// writes, status chip), and — when the run changed anything — an entry
/// button into the full-diff viewer. Rows with a diff open the viewer
/// preselected; read rows are inert. Returns the bubble rect for layout
/// tests.
fn draw_file_change_group(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    cards: &[&ToolCard],
    diff_open: &mut Option<DiffViewerState>,
) -> egui::Rect {
    // Reads and listings carry no diff and contribute neither stats nor a
    // viewer entry; the combined stats summarize the change set only.
    let mut total_added = 0u64;
    let mut total_removed = 0u64;
    let mut any_diff = false;
    let mut names: Vec<&str> = Vec::new();
    for c in cards {
        if let Some(d) = &c.diff {
            any_diff = true;
            total_added += d.added as u64;
            total_removed += d.removed as u64;
        }
        if !names.contains(&c.name.as_str()) {
            names.push(&c.name);
        }
    }
    let header = names.join(", ");

    ui.add_space(2.0);
    let group_resp = ui
        .allocate_ui_with_layout(
            egui::vec2(ui.available_width(), 0.0),
            egui::Layout::left_to_right(egui::Align::Min),
            |ui| {
                ui.add_space(PAD);
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width() - PAD, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_min_width(ui.available_width());
                        bubble_frame(theme.bg_secondary).show(ui, |ui| {
                            ui.set_max_width(ui.available_width());
                            // Header: the tools involved + the change-set size
                            // (no size line when the run only read).
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(header.as_str())
                                        .color(theme.fg_primary)
                                        .size(tk::FONT_SM)
                                        .monospace()
                                        .strong(),
                                );
                                if any_diff {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "+{} −{}",
                                                    total_added, total_removed
                                                ))
                                                .color(theme.fg_dim)
                                                .size(tk::FONT_XS)
                                                .monospace(),
                                            );
                                        },
                                    );
                                }
                            });
                            // One row per file op; rows with a diff are
                            // clickable into the viewer, read rows are inert.
                            for (idx, card) in cards.iter().enumerate() {
                                let (status_text, status_color) = match &card.status {
                                    ToolStatus::Ok => (lang.t("ai_status_ok"), theme.green),
                                    ToolStatus::Applied => {
                                        (lang.t("ai_status_applied"), theme.green)
                                    }
                                    ToolStatus::Rejected => {
                                        (lang.t("ai_status_rejected"), theme.warning)
                                    }
                                    ToolStatus::Error(_) => (lang.t("ai_status_error"), theme.red),
                                };
                                let row_rect = ui
                                    .horizontal(|ui| {
                                        if let Some(s) = card.scope {
                                            let (label, color) = match s {
                                                Scope::Local => {
                                                    (lang.t("ai_scope_local"), theme.accent)
                                                }
                                                Scope::Remote => {
                                                    (lang.t("ai_scope_remote"), theme.warning)
                                                }
                                            };
                                            ui.label(
                                                egui::RichText::new(label)
                                                    .color(color)
                                                    .size(tk::FONT_XS),
                                            );
                                        }
                                        ui.label(
                                            egui::RichText::new(shorten_path(&card.path, 44))
                                                .color(theme.fg_primary)
                                                .size(tk::FONT_XS)
                                                .monospace(),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    egui::RichText::new(format!(
                                                        "● {}",
                                                        status_text
                                                    ))
                                                    .color(status_color)
                                                    .size(tk::FONT_XS),
                                                );
                                                if let Some(d) = &card.diff {
                                                    ui.label(
                                                        egui::RichText::new(format!(
                                                            "+{} −{}",
                                                            d.added, d.removed
                                                        ))
                                                        .color(theme.fg_dim)
                                                        .size(tk::FONT_XS)
                                                        .monospace(),
                                                    );
                                                }
                                            },
                                        );
                                    })
                                    .response
                                    .rect;
                                // Rows without a diff (reads, listings) have
                                // nothing to open — no click sense at all.
                                if card.diff.is_some() {
                                    let row = ui.interact(
                                        row_rect,
                                        ui.id().with(("file_change_row", idx)),
                                        egui::Sense::click(),
                                    );
                                    if row.clicked() {
                                        if let Some(state) = file_change_group_state(cards, idx) {
                                            *diff_open = Some(state);
                                        }
                                    }
                                }
                            }
                            // Footer: entry into the floating viewer for the
                            // whole change set (stats already shown per row).
                            // A run that only read has no change set — no
                            // entry point at all.
                            if any_diff {
                                ui.horizontal(|ui| {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .add(crate::ui::widgets::text_button(
                                                    lang.t("ai_diff_open"),
                                                    theme.fg_dim,
                                                ))
                                                .clicked()
                                            {
                                                if let Some(state) =
                                                    file_change_group_state(cards, 0)
                                                {
                                                    *diff_open = Some(state);
                                                }
                                            }
                                        },
                                    );
                                });
                            }
                        })
                    },
                )
                .inner
            },
        )
        .inner;
    ui.add_space(BUBBLE_GAP);
    group_resp.response.rect
}

/// The viewer state for a file-operation run: every diff-carrying card's
/// diff (reads and listings contribute nothing), with `selected` — an index
/// into the RUN's cards — picking the file the viewer shows first. `None`
/// when `selected` (or the whole run) has no diff, i.e. there is nothing to
/// open. Historical (already decided) changes never link to an approval.
fn file_change_group_state(cards: &[&ToolCard], selected: usize) -> Option<DiffViewerState> {
    let mut files = Vec::new();
    let mut selected_in_viewer = None;
    for (i, c) in cards.iter().enumerate() {
        if let Some(d) = &c.diff {
            if i == selected {
                selected_in_viewer = Some(files.len());
            }
            files.push(DiffViewerFile {
                path: c.path.clone(),
                diff: std::sync::Arc::new(d.clone()),
            });
        }
    }
    selected_in_viewer.map(|selected| DiffViewerState {
        files,
        selected,
        pending_call_id: None,
    })
}

/// Render diff lines with +/− coloring; beyond `max_lines` a "… N more"
/// note replaces the tail. The box spans the available width (a narrow box
/// floating in a full-width bubble reads as blank dead space), its height
/// shrink-wraps and is capped at `max_height` with scrolling beyond. Returns
/// the box rect for layout assertions.
fn render_diff_lines(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    diff: &DiffView,
    max_lines: usize,
    max_height: f32,
) -> egui::Rect {
    let mut box_rect = egui::Rect::NOTHING;
    ui.push_id(ui.next_auto_id(), |ui| {
        ui.scope(|ui| {
            thin_floating_scroll(ui);
            let out = egui::ScrollArea::both()
                .auto_shrink([false, true])
                .max_height(max_height)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                .show(ui, |ui| {
                    let shown = diff.lines.len().min(max_lines);
                    for line in &diff.lines[..shown] {
                        let (color, prefix) = match line.kind {
                            DiffKind::Add => (theme.green, "+"),
                            DiffKind::Del => (theme.red, "−"),
                            DiffKind::Context => (theme.fg_dim, " "),
                        };
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!("{prefix}{}", line.text))
                                    .color(color)
                                    .size(tk::FONT_XS)
                                    .monospace(),
                            )
                            .selectable(true)
                            .extend(),
                        );
                    }
                    if diff.lines.len() > shown {
                        ui.add_space(2.0);
                        ui.label(
                            egui::RichText::new(format!(
                                "… {} {}",
                                diff.lines.len() - shown,
                                lang.t("ai_diff_more")
                            ))
                            .color(theme.fg_dim)
                            .size(tk::FONT_XS),
                        );
                    }
                });
            box_rect = out.inner_rect;
        });
    });
    box_rect
}

/// Height cap of the diff box in the approval modal (mirrors the run
/// confirm's command box sizing).
fn approval_diff_max_height(screen_h: f32) -> f32 {
    (screen_h * 0.45).clamp(160.0, 420.0)
}

/// Approval modal for a pending agent call: file changes show the real
/// on-disk diff (plus an entry into the floating full-diff viewer);
/// commands show the target session + the exact command line; structural
/// actions show a description. Apply/Reject answer the parked runner
/// thread. Clicking the diff-entry button reports the viewer state through
/// `open_full`.
fn render_agent_approval(
    ctx: &egui::Context,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    agent: &AgentRunHandle,
    open_full: &mut Option<DiffViewerState>,
) {
    // Hold the lock across the draw so the (possibly 2MB) before/after
    // strings are not cloned every frame; buttons only set flags.
    let Ok(st) = agent.lock() else {
        return;
    };
    let Some(pending) = &st.pending else {
        return;
    };

    let screen = ctx.screen_rect();
    let max_w = confirm_max_width(screen.width());
    let diff_h = approval_diff_max_height(screen.height());

    let mut apply = false;
    let mut reject = false;

    // File changes keep their dedicated title; command/action approvals get
    // the generic action title (the command itself is shown in full below).
    let title = match pending {
        PendingApproval::File { .. } => lang.t("ai_agent_approve_title"),
        _ => lang.t("ai_approval_action_title"),
    };

    // Unique id per pending call so successive approvals in one session
    // don't inherit each other's scroll/memory state.
    let window_id = egui::Id::new("ai_agent_approval").with(pending.call_id());
    crate::ui::widgets::modal_overlay(
        ctx,
        egui::Id::new("modal_overlay").with("ai_agent_approval"),
        theme,
    );
    egui::Window::new(egui::WidgetText::from(""))
        // Above the full-diff viewer: the approval stays reachable while the
        // viewer is open (a Middle-order Area created later in the frame
        // would otherwise paint over this modal).
        .order(egui::Order::Foreground)
        .id(window_id)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .title_bar(false)
        .resizable(false)
        .collapsible(false)
        .max_width(max_w)
        .frame(crate::ui::widgets::dialog_frame(theme))
        .show(ctx, |ui| {
            ui.set_max_width(max_w - 2.0 * 20.0);
            ui.label(
                egui::RichText::new(title)
                    .color(theme.fg_primary)
                    .size(tk::FONT_BASE)
                    .strong(),
            );
            ui.add_space(tk::SPACE_SM);
            match pending {
                PendingApproval::File {
                    name,
                    scope,
                    path,
                    before,
                    after,
                    diff,
                    ..
                } => {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(name.as_str())
                                .color(theme.fg_primary)
                                .size(tk::FONT_SM)
                                .monospace()
                                .strong(),
                        );
                        ui.label(
                            egui::RichText::new(match scope {
                                Scope::Local => lang.t("ai_scope_local"),
                                Scope::Remote => lang.t("ai_scope_remote"),
                            })
                            .color(match scope {
                                Scope::Local => theme.accent,
                                Scope::Remote => theme.warning,
                            })
                            .size(tk::FONT_XS),
                        );
                        ui.label(
                            egui::RichText::new(format!("(+{} −{})", diff.added, diff.removed))
                                .color(theme.fg_dim)
                                .size(tk::FONT_XS)
                                .monospace(),
                        );
                        // The inline preview is capped; the viewer shows the
                        // complete diff (still linked to this approval, so
                        // Apply/Reject are available there too).
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(crate::ui::widgets::text_button(
                                    lang.t("ai_diff_open"),
                                    theme.fg_dim,
                                ))
                                .clicked()
                            {
                                *open_full = Some(DiffViewerState::single(
                                    path.clone(),
                                    diff.clone(),
                                    Some(pending.call_id().to_string()),
                                ));
                            }
                        });
                    });
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new(path.as_str())
                            .color(theme.fg_dim)
                            .size(tk::FONT_XS)
                            .monospace(),
                    );
                    // Full extent of the change: when the diff below is
                    // truncated, this still tells the user how big the
                    // write really is.
                    ui.label(
                        egui::RichText::new(format!("{} → {} bytes", before.len(), after.len()))
                            .color(theme.fg_dim)
                            .size(tk::FONT_XS),
                    );
                    ui.add_space(tk::SPACE_SM);
                    // The diff is rendered inline (ScrollArea capped in
                    // height); for very large diffs a "N more lines not
                    // shown" note replaces the tail so a pathological model
                    // payload cannot stall the UI.
                    ui.push_id("agent_approval_diff", |ui| {
                        render_diff_lines(ui, theme, lang, diff, APPROVAL_DIFF_MAX, diff_h);
                    });
                }
                PendingApproval::Command {
                    name,
                    target_label,
                    command,
                    ..
                } => {
                    ui.label(
                        egui::RichText::new(name.as_str())
                            .color(theme.fg_primary)
                            .size(tk::FONT_SM)
                            .monospace()
                            .strong(),
                    );
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(lang.t("ai_approval_target"))
                                .color(theme.fg_dim)
                                .size(tk::FONT_XS),
                        );
                        ui.label(
                            egui::RichText::new(target_label.as_str())
                                .color(theme.warning)
                                .size(tk::FONT_XS),
                        );
                    });
                    ui.add_space(tk::SPACE_SM);
                    // The exact command line, labeled, scrollable and
                    // selectable so nothing about it is hidden (same sizing
                    // approach as the run-confirm box).
                    ui.label(
                        egui::RichText::new(lang.t("ai_approval_command_label"))
                            .color(theme.fg_dim)
                            .size(tk::FONT_XS),
                    );
                    let cmd_h = approval_diff_max_height(screen.height()).min(160.0);
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, true])
                        .max_height(cmd_h)
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(command.as_str())
                                        .color(theme.fg_primary)
                                        .size(tk::FONT_SM)
                                        .monospace(),
                                )
                                .selectable(true),
                            );
                        });
                }
                PendingApproval::Action {
                    name, description, ..
                } => {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(name.as_str())
                                .color(theme.fg_primary)
                                .size(tk::FONT_SM)
                                .monospace()
                                .strong(),
                        );
                    });
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new(description.as_str())
                            .color(theme.fg_dim)
                            .size(tk::FONT_SM),
                    );
                }
            }
            ui.add_space(tk::SPACE_MD);
            ui.horizontal(|ui| {
                if ui
                    .add(crate::ui::widgets::danger_button(
                        lang.t("ai_agent_apply"),
                        theme,
                    ))
                    .clicked()
                {
                    apply = true;
                }
                if ui
                    .add(crate::ui::widgets::secondary_button(
                        lang.t("ai_agent_reject"),
                        theme,
                    ))
                    .clicked()
                {
                    reject = true;
                }
            });
        });
    drop(st);

    if apply {
        send_agent_decision(agent, ApprovalDecision::Apply);
    } else if reject {
        send_agent_decision(agent, ApprovalDecision::Reject);
    }
}

/// Whether the viewer may offer Apply/Reject: only when it was opened from
/// a file-write approval that is STILL pending (same call id). A browsed
/// (already-applied or historical) diff never shows decision buttons.
fn viewer_linked(agent: Option<&AgentRunHandle>, pending_call_id: &Option<String>) -> bool {
    let Some(id) = pending_call_id else {
        return false;
    };
    let Some(agent) = agent else {
        return false;
    };
    let Ok(st) = agent.lock() else {
        return false;
    };
    matches!(&st.pending, Some(p) if p.call_id() == id)
}

/// Full-diff review surface that takes over the window while open: it
/// covers everything left of the AI drawer — the nav sidebar AND the tab
/// area — and maps its own surfaces onto those slots (file list = sidebar
/// slot with the sidebar tone, header/footer = tab bar/status bar slots,
/// diff = terminal slot with the terminal tone). Two columns: the changed
/// files on the left (path + change stats, one selectable row per file),
/// the selected file's complete before → after diff with a line-number
/// gutter on the right. Tool cards and the approval modal only carry
/// stats/preview; this surface shows everything. Being the last statement
/// of `render_ai_drawer` it only exists while the drawer is open, and it
/// closes via its ✕/Cancel (or Apply/Reject when linked to a pending
/// approval), handing the covered surfaces back. When the viewer was
/// opened from a still-pending file-write approval (`pending_call_id`
/// matches), Apply/Reject are available right here — the decision can be
/// made on the full view.
/// Returns the covered rect while it is drawn (`None` when there is
/// nothing to render — also a test hook).
fn render_diff_viewer(
    ctx: &egui::Context,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    chat: &AiChatHandle,
    agent: Option<&AgentRunHandle>,
    composer_id: egui::Id,
) -> Option<egui::Rect> {
    // Snapshot the viewer contents and drop the chat lock before drawing:
    // the row clicks and footer buttons re-lock it, and the agent lock must
    // never be taken while the chat lock is held.
    let (files, selected, pending_call_id) = {
        let Ok(st) = chat.lock() else {
            return None;
        };
        let Some(v) = &st.diff_viewer else {
            return None;
        };
        (v.files.clone(), v.selected, v.pending_call_id.clone())
    };
    if files.is_empty() {
        // Defensive: nothing to show.
        if let Ok(mut st) = chat.lock() {
            st.diff_viewer = None;
        }
        return None;
    }
    let selected = selected.min(files.len() - 1);
    let current = &files[selected];
    let linked_pending = viewer_linked(agent, &pending_call_id);

    // Geometry: the viewer covers only the CONTENT DISPLAY AREA — everything
    // left of the AI drawer between the real tab bar and the status bar. The
    // tab bar and status bar stay visible in their own slots; the file list
    // takes the nav sidebar's slot (same width formula, same secondary tone)
    // and the diff takes the terminal's slot (primary tone). All three
    // covered surfaces come back untouched when the viewer closes.
    // `available_rect` already excludes every panel shown earlier this frame
    // (tab bar, status bar, nav sidebar — window_content renders drawers
    // last), so its top/bottom ARE the tab bar's bottom edge and the status
    // bar's top edge; only the nav sidebar is deliberately re-covered by
    // starting at the screen's left edge. The rect is recomputed every frame,
    // so window resizes are absorbed automatically.
    let screen = ctx.screen_rect();
    let avail = ctx.available_rect();
    let panel_rect = egui::Rect::from_min_max(
        egui::pos2(screen.left(), avail.top()),
        egui::pos2(avail.right(), avail.bottom()),
    );

    let mut close = false;
    let mut apply = false;
    let mut reject = false;
    // Row clicks report through a flag: the lock choreography forbids taking
    // the chat lock inside the panel closure while drawing.
    let mut picked = None;
    // A diff line's menu may ask to send text to the AI; collected while
    // drawing, consumed right after (same newline-join semantics as the
    // transcript's composer_wanted).
    let mut composer_wanted: Option<String> = None;
    let mut composer = ComposerSink {
        id: composer_id,
        wanted: &mut composer_wanted,
    };
    // The visible overlay rect — the content display area: everything left
    // of the AI drawer between the real tab bar and the status bar.
    let content_rect = panel_rect;

    // An Area, not a SidePanel: egui panels can never overlap another panel
    // (a right panel clamps against the left one), and covering the nav
    // sidebar is the point. Middle order — above the covered panels, below
    // the modals, tooltips and the orb.
    let _ = egui::Area::new(egui::Id::new("ai_diff_panel"))
        .order(egui::Order::Middle)
        .movable(false)
        .fixed_pos(panel_rect.min)
        .show(ctx, |ui| {
            ui.allocate_new_ui(egui::UiBuilder::new().max_rect(panel_rect), |ui| {
                // Sidebar-toned base: the list column, header and footer
                // inherit it; only the diff body paints over it (terminal
                // tone).
                ui.painter()
                    .rect_filled(panel_rect, 0.0, theme.bg_secondary);
                // Seams against the real bars: the list column, header and
                // footer share the tab bar's tone, so without a stroke the
                // takeover melts into the tab bar above and the status bar
                // below. The panels' own dim edge hairline is barely visible
                // over same-colored surfaces — draw ours clearly.
                let seam = egui::Stroke::new(1.0, theme.divider);
                ui.painter().line_segment(
                    [
                        egui::pos2(panel_rect.left(), panel_rect.top()),
                        egui::pos2(panel_rect.right(), panel_rect.top()),
                    ],
                    seam,
                );
                ui.painter().line_segment(
                    [
                        egui::pos2(panel_rect.left(), panel_rect.bottom()),
                        egui::pos2(panel_rect.right(), panel_rect.bottom()),
                    ],
                    seam,
                );
                // Sidebar slot: the exact width formula the nav sidebar
                // uses — measured against the SCREEN width, not the viewer
                // panel's, or the list would render narrower than the
                // sidebar it stands in for.
                let sidebar_w = (screen.width() * 0.14).clamp(150.0, 200.0);
                // Below the two-column threshold the list column goes away
                // and the diff takes the full panel (the switcher strip in
                // the body moves between files).
                let two_col = panel_rect.width() - sidebar_w >= DIFF_PANEL_TWO_COL_MIN_W;
                let list_rect = egui::Rect::from_min_max(
                    panel_rect.min,
                    egui::pos2(panel_rect.left() + sidebar_w, panel_rect.bottom()),
                );
                let right_rect = egui::Rect::from_min_max(
                    egui::pos2(list_rect.right(), panel_rect.top()),
                    panel_rect.max,
                );
                if two_col {
                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(list_rect), |ui| {
                        egui::Frame::none()
                            // Top inset matches the nav sidebar's 32px head
                            // margin, so the first row starts where the nav's
                            // first button would.
                            .inner_margin(egui::Margin {
                                left: 6.0,
                                right: 6.0,
                                top: 32.0,
                                bottom: 6.0,
                            })
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical()
                                    // Distinct salt from the diff body's
                                    // scroll area: the two live under sibling
                                    // child Uis whose default stable ids are
                                    // identical, so the default "scroll_area"
                                    // salt would collide.
                                    .id_salt("ai_diff_viewer_files")
                                    .auto_shrink([false, true])
                                    .max_height(list_rect.height())
                                    .show(ui, |ui| {
                                        for (idx, f) in files.iter().enumerate() {
                                            if diff_file_row(
                                                ui,
                                                theme,
                                                &f.path,
                                                f.diff.added,
                                                f.diff.removed,
                                                idx == selected,
                                                idx,
                                            ) {
                                                picked = Some(idx);
                                            }
                                        }
                                    });
                            });
                    });
                    // Hairline seam between the sidebar slot and the content
                    // slot, mirroring the window's own sidebar edge. Full
                    // height so it meets the bar seams as clean corners.
                    ui.painter().line_segment(
                        [
                            egui::pos2(right_rect.left(), panel_rect.top()),
                            egui::pos2(right_rect.left(), panel_rect.bottom()),
                        ],
                        seam,
                    );
                }
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(right_rect), |ui| {
                    // Header dock: panel title + ✕ on the first row, the selected
                    // file and its change stats on the second (drawer-header
                    // look) — occupying the tab bar's slot.
                    egui::TopBottomPanel::top("ai_diff_header")
                        .resizable(false)
                        .frame(egui::Frame::none().inner_margin(egui::Margin {
                            left: PAD,
                            right: 12.0,
                            top: 12.0,
                            bottom: 8.0,
                        }))
                        .show_inside(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(lang.t("ai_diff_title"))
                                        .color(theme.fg_primary)
                                        .size(tk::FONT_MD)
                                        .strong(),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if widgets::icon_button(
                                            ui,
                                            theme,
                                            Icon::X,
                                            IconStyle::TAB,
                                            theme.fg_dim,
                                            Some(theme.fg_primary),
                                        )
                                        .on_hover_text(lang.t("ai_diff_close"))
                                        .clicked()
                                        {
                                            close = true;
                                        }
                                    },
                                );
                            });
                            ui.add_space(2.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(shorten_path(&current.path, 64))
                                        .color(theme.fg_primary)
                                        .size(tk::FONT_SM)
                                        .strong()
                                        .monospace(),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "+{} −{}",
                                                current.diff.added, current.diff.removed
                                            ))
                                            .color(theme.fg_dim)
                                            .size(tk::FONT_XS)
                                            .monospace(),
                                        );
                                    },
                                );
                            });
                        });
                    ui.separator();

                    // Footer docked at the bottom FIRST: it claims its natural
                    // height, everything above it belongs to the body. It only
                    // exists while this viewer is linked to a still-pending
                    // approval — Apply/Reject ride along here (Apply not in
                    // the corner — it is the destructive one); without a
                    // pending approval the diff body runs all the way down to
                    // the status bar, closing stays with the header ✕. The
                    // shell is the tab bar's own frame, so the strip reads as
                    // a twin of the real tab bar above.
                    if linked_pending {
                        egui::TopBottomPanel::bottom("ai_diff_footer")
                            .resizable(false)
                            .frame(crate::ui::views::tab_view::tab_bar_frame(theme))
                            .show_inside(ui, |ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .add(crate::ui::widgets::danger_button(
                                                lang.t("ai_agent_apply"),
                                                theme,
                                            ))
                                            .clicked()
                                        {
                                            apply = true;
                                        }
                                        if ui
                                            .add(crate::ui::widgets::secondary_button(
                                                lang.t("ai_agent_reject"),
                                                theme,
                                            ))
                                            .clicked()
                                        {
                                            reject = true;
                                        }
                                    },
                                );
                            });
                    }

                    // Body: the exact remainder after both docks — the tab
                    // content area's slot, terminal-toned via render_diff_body.
                    // The child Ui claims the rect explicitly: the diff body's
                    // full-bleed background repaints its whole max_rect, which
                    // must not reach into the docks above and below.
                    let body_rect = ui.available_rect_before_wrap();
                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(body_rect), |ui| {
                        if two_col {
                            render_diff_body(
                                ui,
                                theme,
                                lang,
                                &current.diff,
                                body_rect.width(),
                                body_rect.height(),
                                &mut composer,
                            );
                        } else {
                            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                                // Switcher strip: ‹ k/n › moves through the files (the
                                // path and stats stay in the header above).
                                ui.horizontal(|ui| {
                                    if widgets::icon_button(
                                        ui,
                                        theme,
                                        Icon::ChevronLeft,
                                        IconStyle::INLINE,
                                        theme.fg_primary,
                                        None,
                                    )
                                    .clicked()
                                    {
                                        picked = Some((selected + files.len() - 1) % files.len());
                                    }
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{} / {}",
                                            selected + 1,
                                            files.len()
                                        ))
                                        .color(theme.fg_dim)
                                        .size(tk::FONT_XS),
                                    );
                                    if widgets::icon_button(
                                        ui,
                                        theme,
                                        Icon::ChevronRight,
                                        IconStyle::INLINE,
                                        theme.fg_primary,
                                        None,
                                    )
                                    .clicked()
                                    {
                                        picked = Some((selected + 1) % files.len());
                                    }
                                });
                                render_diff_body(
                                    ui,
                                    theme,
                                    lang,
                                    &current.diff,
                                    body_rect.width(),
                                    body_rect.height(),
                                    &mut composer,
                                );
                            });
                        }
                    });
                });
            });
        });

    // A diff line's right-click menu asked to send text to the AI: drop it
    // onto the composer draft (newline-joined onto any existing text) and
    // focus it — the same handling the transcript bubbles get, run here
    // because the composer dock already persisted its draft this frame.
    if let Some(text) = composer_wanted.take() {
        if let Ok(mut st) = chat.lock() {
            if !st.input.is_empty() {
                st.input.push('\n');
            }
            st.input.push_str(&text);
        }
        ctx.memory_mut(|mem| mem.request_focus(composer_id));
    }

    if let Some(idx) = picked {
        if let Ok(mut st) = chat.lock() {
            if let Some(v) = &mut st.diff_viewer {
                v.selected = idx.min(v.files.len().saturating_sub(1));
            }
        }
    }
    if apply || reject {
        if let Some(a) = agent {
            send_agent_decision(
                a,
                if apply {
                    ApprovalDecision::Apply
                } else {
                    ApprovalDecision::Reject
                },
            );
        }
    }
    if close || apply || reject {
        if let Ok(mut st) = chat.lock() {
            st.diff_viewer = None;
        }
    }
    Some(content_rect)
}

/// The diff reading surface of the viewer: a terminal-toned full-bleed pane
/// holding the scrolling diff gutter. `col_w`/`col_h` are the column's
/// explicit size (the caller's layout context would otherwise cap the
/// ScrollArea at `interact_size.y`).
/// The composer endpoints a selectable surface needs to offer send-to-AI:
/// where to focus and where to stash the text the menu collected.
struct ComposerSink<'a> {
    id: egui::Id,
    wanted: &'a mut Option<String>,
}

fn render_diff_body(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    diff: &DiffView,
    col_w: f32,
    col_h: f32,
    composer: &mut ComposerSink<'_>,
) {
    // Terminal-consistent reading surface for the diff itself.
    ui.painter()
        .rect_filled(ui.max_rect(), 0.0, theme.bg_primary);
    egui::Frame::none()
        .inner_margin(egui::Margin {
            left: 10.0,
            right: 0.0,
            top: 4.0,
            bottom: 6.0,
        })
        .show(ui, |ui| {
            // Rows are laid out at a fixed height with zero vertical spacing
            // between them, so the background tint (painted before the text)
            // lines up exactly with the glyphs and forms continuous bands, not
            // stripes floating in the gaps between rows.
            ui.spacing_mut().item_spacing.y = 0.0;
            let row_h = ui.text_style_height(&egui::TextStyle::Monospace) + 4.0;
            let shown = diff.lines.len().min(VIEWER_DIFF_MAX);
            // Virtualized: only rows inside the viewport are laid out, span-
            // registered, and painted each frame; the virtual list keeps the
            // scroll extent identical to laying everything out. The "… more"
            // tail is the one extra virtual row at the bottom.
            let tail_row = if diff.lines.len() > shown { 1 } else { 0 };
            egui::ScrollArea::both()
                .id_salt("ai_diff_viewer_body")
                .auto_shrink([false, false])
                .max_width(col_w)
                .max_height(col_h)
                .show_rows(ui, row_h, shown + tail_row, |ui, rows| {
                    render_diff_rows(ui, theme, lang, diff, rows.clone(), composer);
                    if rows.contains(&shown) {
                        ui.add_space(2.0);
                        ui.label(
                            egui::RichText::new(format!(
                                "… {} {}",
                                diff.lines.len() - shown,
                                lang.t("ai_diff_more")
                            ))
                            .color(theme.fg_dim)
                            .size(tk::FONT_XS),
                        );
                    }
                });
        });
}

/// One file row of the viewer's list column: a full-width strip with the
/// middle-truncated path on the left and its `+N −M` stats on the right.
/// The selected row gets an accent wash; hovering gets a fainter one.
/// Registered under the stable `ai_diff_viewer_file_row` id so headless
/// tests can query and click it. Returns whether the row was clicked.
fn diff_file_row(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    path: &str,
    added: usize,
    removed: usize,
    selected: bool,
    idx: usize,
) -> bool {
    // Two-line row: the file name takes the first line at full column
    // width (readable, not squeezed beside the stats), the change stats
    // ride a second line, right-aligned. The list shows the NAME only —
    // the selected file's full path is in the header above. Painter text
    // neither wraps nor clips, so a name too long for the column is
    // middle-truncated (head … tail); it must never push past the edge.
    let row_h = 40.0;
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, row_h), egui::Sense::hover());
    // Re-register the row under a stable id so headless tests can query its
    // rect (same idiom as the transcript's file rows).
    let row = ui.interact(
        rect,
        egui::Id::new("ai_diff_viewer_file_row").with(idx),
        egui::Sense::click(),
    );
    // Same washes as every other selectable list: flat accent tint when
    // selected, flat hover_bg otherwise (the old 70/30 pair was far stronger
    // than the rest of the app).
    let bg = if selected {
        theme.accent_alpha(30)
    } else if row.hovered() {
        theme.hover_bg
    } else {
        egui::Color32::TRANSPARENT
    };
    if bg != egui::Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, 4.0, bg);
    }
    let name_font = egui::FontId::monospace(tk::FONT_MD);
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    ui.painter().text(
        egui::pos2(rect.left() + 6.0, rect.top() + 6.0),
        egui::Align2::LEFT_TOP,
        fit_middle(ui, name, w - 12.0, &name_font),
        name_font,
        theme.fg_primary,
    );
    ui.painter().text(
        egui::pos2(rect.right() - 6.0, rect.bottom() - 5.0),
        egui::Align2::RIGHT_BOTTOM,
        format!("+{added} −{removed}"),
        egui::FontId::monospace(tk::FONT_XS),
        theme.fg_dim,
    );
    ui.add_space(2.0);
    row.clicked()
}

/// The whole file's diff in rendered form (prefix + text per line), joined by
/// newlines — the menu's whole-surface actions target this, not just the
/// rendered tail. Built only on menu-open frames, never on plain frames.
fn diff_whole_text(diff: &DiffView) -> String {
    diff.lines
        .iter()
        .map(|l| match l.kind {
            DiffKind::Add => format!("+{}", l.text),
            DiffKind::Del => format!("−{}", l.text),
            DiffKind::Context => format!(" {}", l.text),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Diff rows of the viewer: one fixed-height row per line with an old/new
/// line-number gutter (dim, right-aligned) and the line colored +/−/space;
/// added/removed lines additionally get a full-row background tint so hunks
/// scan at a glance. `rows` selects the rows to render — the scroll area in
/// [`render_diff_body`] virtualizes the listing and passes only the visible
/// window (a trailing row past the diff renders the "… more" note).
///
/// Every rendered line joins the drawer-wide selection capture (same registry
/// as the transcript bubbles), so a drag selects diff text and the right-click
/// menu offers send-to-AI / copy on the selected fragment; "copy all" acts on
/// the file's complete diff, not just the rendered tail.
fn render_diff_rows(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    diff: &DiffView,
    rows: std::ops::Range<usize>,
    composer: &mut ComposerSink<'_>,
) {
    let shown = diff.lines.len().min(VIEWER_DIFF_MAX);
    let row_h = ui.text_style_height(&egui::TextStyle::Monospace) + 4.0;
    // The tint bands span the CONTENT width — not the clip rect, which
    // ScrollArea::both() pads with the visuals' clip_rect_margin (~3px) on
    // every side and would bleed past the body pane's edge.
    let left = ui.max_rect().left();
    let right = ui.max_rect().right();
    for i in rows {
        if i >= shown {
            continue; // the virtual tail row is rendered by the caller
        }
        let line = &diff.lines[i];
        let tint = match line.kind {
            DiffKind::Add => Some(egui::Color32::from_rgba_unmultiplied(
                theme.green.r(),
                theme.green.g(),
                theme.green.b(),
                26,
            )),
            DiffKind::Del => Some(egui::Color32::from_rgba_unmultiplied(
                theme.red.r(),
                theme.red.g(),
                theme.red.b(),
                26,
            )),
            DiffKind::Context => None,
        };
        if let Some(t) = tint {
            let y0 = ui.cursor().top();
            ui.painter().rect_filled(
                egui::Rect::from_min_max(egui::pos2(left, y0), egui::pos2(right, y0 + row_h)),
                0.0,
                t,
            );
        }
        // `Layout::left_to_right(Align::Center)` inside a tall Ui makes egui
        // stretch every row's frame to the FULL remaining height (horizontal
        // layout + vertical-center cross align fills the frame height in
        // `next_frame_ignore_wrap`), scattering rows down the panel. Each row
        // therefore claims its exact `row_h` up front; inside that bounded
        // child the same layout centers the glyphs harmlessly.
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), row_h),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                for no in [line.old_no, line.new_no] {
                    ui.set_min_width(30.0);
                    ui.label(
                        egui::RichText::new(match no {
                            Some(n) => format!("{n:>4}"),
                            None => "    ".to_string(),
                        })
                        .color(theme.fg_dim)
                        .size(tk::FONT_XS)
                        .monospace(),
                    );
                }
                let (color, prefix) = match line.kind {
                    DiffKind::Add => (theme.green, "+"),
                    DiffKind::Del => (theme.red, "−"),
                    DiffKind::Context => (theme.fg_dim, " "),
                };
                // The line's galley is laid out here so the registered span
                // renders EXACTLY what the label shows (the bubble idiom):
                // the selection capture maps pointer positions through this
                // galley, so a pre-built one needs no re-measurement.
                let line_text = format!("{prefix}{}", line.text);
                let font_id = egui::FontId::monospace(tk::FONT_XS);
                let mut job = egui::text::LayoutJob::simple(
                    line_text.clone(),
                    font_id,
                    color,
                    ui.available_width(),
                );
                job.wrap.max_width = ui.available_width();
                let galley = ui.fonts(|f| f.layout_job(job));
                let resp = ui.add(
                    egui::Label::new(egui::WidgetText::Galley(galley.clone()))
                        .selectable(true)
                        .extend(),
                );
                let frozen = crate::ui::views::ai_markdown::SelectionCapture::register_span(
                    ui.ctx(),
                    galley,
                    resp.rect.left_top(),
                    &line_text,
                    true,
                );
                crate::ui::views::ai_markdown::paint_frozen_selection(ui, &frozen);
                resp.context_menu(|ui| {
                    // Built only while the menu is open — never on plain frames.
                    let whole = diff_whole_text(diff);
                    message_menu(ui, lang, &whole, composer.id, composer.wanted);
                });
                if resp.context_menu_opened() {
                    crate::ui::views::ai_markdown::SelectionCapture::note_menu_open(ui.ctx());
                }
            },
        );
    }
}

/// Middle-truncate a path to roughly `max` characters so long targets don't
/// blow out the tool card layout.
fn shorten_path(path: &str, max: usize) -> String {
    let count = path.chars().count();
    if count <= max {
        return path.to_string();
    }
    let keep = max / 2;
    let head: String = path.chars().take(keep).collect();
    let tail: String = path.chars().skip(count - keep).collect();
    format!("{head}…{tail}")
}

/// Middle-truncate `text` so its rendered galley fits `max_w` pixels in
/// `font` (keep both ends around the ellipsis). The character budget is
/// seeded from the monospace glyph advance (`shorten_path`), then the
/// actual galley is measured and the budget shrinks until it fits — the
/// ellipsis may come from a proportional fallback font and be wider than a
/// monospace advance, so the estimate alone is not safe.
fn fit_middle(ui: &egui::Ui, text: &str, max_w: f32, font: &egui::FontId) -> String {
    let measure = |s: &str| -> f32 {
        ui.ctx().fonts(|f| {
            f.layout_no_wrap(s.to_owned(), font.clone(), egui::Color32::WHITE)
                .size()
                .x
        })
    };
    if measure(text) <= max_w {
        return text.to_owned();
    }
    let char_w = measure("M").max(1.0);
    // The clamp's upper bound must never drop below the floor of 5, even for
    // absurdly narrow budgets with short inputs (shorten_path then returns
    // the input unchanged and the loop exits on its floor).
    let mut n = ((max_w / char_w) as usize).clamp(5, text.chars().count().max(5));
    let mut s = shorten_path(text, n);
    while measure(&s) > max_w && n > 5 {
        n -= 2;
        s = shorten_path(text, n);
    }
    s
}

/// Render the draggable orb in the bottom-right of a tab's terminal area.
///
/// Returns `(clicked, new_offset)`:
/// - `clicked` — a clean click (no drag) that should open the drawer.
/// - `new_offset` — the absolute drag offset to persist.
pub fn render_orb(
    ctx: &egui::Context,
    tab_rect: egui::Rect,
    theme: &crate::ui::ThemeColors,
    prev_offset: egui::Vec2,
) -> (bool, egui::Vec2) {
    let anchor = egui::pos2(
        tab_rect.right() - ORB_MARGIN,
        tab_rect.bottom() - ORB_MARGIN,
    );
    let center = anchor - prev_offset;

    let mut opened = false;
    let mut offset = prev_offset;

    let orb_id = egui::Id::new("llm_orb");
    egui::Area::new(orb_id)
        .fixed_pos(egui::pos2(center.x - ORB_RADIUS, center.y - ORB_RADIUS))
        .order(egui::Order::Foreground)
        .interactable(true)
        .show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(
                egui::vec2(ORB_RADIUS * 2.0, ORB_RADIUS * 2.0),
                egui::Sense::click_and_drag(),
            );
            let c = rect.center();
            let hovered = resp.hovered() || resp.dragged();
            let base = if hovered {
                theme.accent
            } else {
                theme.accent_alpha(200)
            };
            ui.painter().circle_filled(c, ORB_RADIUS, base);
            ui.painter().circle(
                c,
                ORB_RADIUS,
                egui::Color32::TRANSPARENT,
                egui::Stroke::new(2.0, theme.button_text),
            );
            icons::paint_centered(
                ui.painter(),
                c,
                Icon::Sparkles,
                IconStyle::INLINE,
                theme.button_text,
            );

            if resp.dragged() {
                offset = prev_offset - resp.drag_delta();
            } else if resp.clicked() {
                opened = true;
            }
        });

    (opened, offset)
}

/// Layout regression tests for the chat drawer, rendered headlessly with
/// egui's built-in fonts. The real renderers (`draw_bubble`,
/// `draw_streaming_bubble`, `render_run_confirm`) are called directly so the
/// tests cannot drift from the production layout code.
#[cfg(test)]
mod layout_tests {
    use super::*;
    use crate::llm::types::{ChatMessage, ChatRole};
    use eframe::egui;

    const SCREEN_W: f32 = 1000.0;
    const SCREEN_H: f32 = 800.0;
    /// Tolerance for comparisons against layout rects.
    const EPS: f32 = 0.5;
    /// The composer id handed to the viewer in tests; only the menu's
    /// send-to-AI focus request uses it.
    fn composer_id() -> egui::Id {
        egui::Id::new("test_composer")
    }

    fn raw_input() -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(SCREEN_W, SCREEN_H),
            )),
            ..Default::default()
        }
    }

    fn theme() -> crate::ui::ThemeColors {
        crate::ui::theme::ThemePreset::all()[0].colors()
    }

    /// Draw `messages` through the real `draw_bubble` inside a chat drawer of
    /// `drawer_width` px, returning `(list_min_rect, visible_bounds)`:
    /// - `list_min_rect` — the content Ui's `min_rect` (spans the viewport
    ///   width by design, `auto_shrink` false),
    /// - `visible_bounds` — union of every mesh's vertex bbox intersected with
    ///   its clip rect (what can actually show up on screen; scissored-away
    ///   geometry excluded).
    fn draw_bubbles_in_drawer(
        drawer_width: f32,
        messages: &[ChatMessage],
    ) -> (egui::Rect, egui::Rect) {
        let ctx = egui::Context::default();
        let mut list_min_rect = egui::Rect::NOTHING;
        let out = ctx.run(raw_input(), |ctx| {
            let theme = theme();
            egui::SidePanel::right("drawer")
                .exact_width(drawer_width)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for msg in messages {
                                let mut run_wanted: Option<String> = None;
                                let mut composer_wanted: Option<String> = None;
                                draw_bubble(
                                    ui,
                                    &msg.content,
                                    msg.role == ChatRole::User,
                                    &theme,
                                    crate::ui::Language::English,
                                    egui::Id::new("test_composer"),
                                    &mut run_wanted,
                                    &mut composer_wanted,
                                );
                            }
                            list_min_rect = ui.min_rect();
                        });
                });
        });
        let mut visible = egui::Rect::NOTHING;
        for prim in ctx.tessellate(out.shapes, 1.0) {
            let mut mesh_x = (f32::INFINITY, f32::NEG_INFINITY);
            if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                for v in &mesh.vertices {
                    mesh_x.0 = mesh_x.0.min(v.pos.x);
                    mesh_x.1 = mesh_x.1.max(v.pos.x);
                }
            }
            // Vertices outside the clip rect are scissored away on the GPU, so
            // the visible extent of a mesh never leaves its clip rect.
            let r = egui::Rect::from_x_y_ranges(mesh_x.0..=mesh_x.1, 0.0..=0.0)
                .intersect(prim.clip_rect);
            if !r.is_negative() {
                visible = if visible == egui::Rect::NOTHING {
                    r
                } else {
                    visible.union(r)
                };
            }
        }
        (list_min_rect, visible)
    }

    /// A short user message ("是啥", two chars) must produce a bubble that
    /// shrink-wraps its content, NOT fill the whole drawer row. This guards the
    /// regression where the filling `bubble_frame` stretched to the full
    /// available width regardless of how little text there was.
    #[test]
    fn short_input_bubble_shrink_wraps_instead_of_filling_row() {
        let text = "是啥";
        let ctx = egui::Context::default();
        let theme = theme();
        let user_bg = theme.accent_alpha(32);
        let mut bg_xmin = f32::INFINITY;
        let mut bg_xmax = f32::NEG_INFINITY;
        let out = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let mut run_wanted = None;
                            let mut composer_wanted = None;
                            draw_bubble(
                                ui,
                                text,
                                true,
                                &theme,
                                crate::ui::Language::English,
                                egui::Id::new("test_composer"),
                                &mut run_wanted,
                                &mut composer_wanted,
                            );
                        });
                });
        });
        // Find the bubble background mesh (the accent-tinted fill) and measure
        // its horizontal extent at the top of the bubble.
        for prim in ctx.tessellate(out.shapes, 1.0) {
            if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                // Only look at the filled quads in the top ~50px (the bubble).
                for v in &mesh.vertices {
                    if v.pos.y < 50.0 && v.color == user_bg {
                        bg_xmin = bg_xmin.min(v.pos.x);
                        bg_xmax = bg_xmax.max(v.pos.x);
                    }
                }
            }
        }
        let bg_w = bg_xmax - bg_xmin;
        // Two CJK glyphs at FONT_BASE ≈ 28px + bubble padding (2×14) ≈ 56px.
        // A full-row fill would be ~412px. Allow generous headroom but well
        // under half the drawer content width.
        assert!(
            bg_w < 150.0,
            "short input bubble filled {bg_w}px wide — should shrink-wrap (~56px), \
             not stretch the whole row"
        );
        // The user bubble must be RIGHT-aligned within the right-side drawer,
        // with a trailing PAD gap (not flush against the edge). Drawer right
        // edge = SCREEN_W = 1000; the bubble's right edge should sit near it
        // minus PAD (~984), neither hugging the left edge nor bleeding past.
        assert!(
            bg_xmax > 1000.0 - 80.0,
            "short input bubble right edge at x={bg_xmax} — should sit near the \
             drawer's right edge (~984), not the left"
        );
        assert!(
            bg_xmax <= 1000.0 - PAD + EPS,
            "short input bubble right edge at x={bg_xmax} — should keep a {PAD}px \
             gap from the drawer's right edge, not be flush against it"
        );
    }

    /// The pre-fix bug: a cap computed from the OUTER Ui ignored the bubble's
    /// own inner margins, so on narrow drawers wide messages stretched the
    /// scroll content up to ~54px past the drawer edge and the text was
    /// clipped ("撑开占满，回复被遮挡").
    #[test]
    fn bubbles_stay_inside_drawer_on_narrow_drawers() {
        let long = "x".repeat(600);
        let messages = vec![
            ChatMessage::user("hi there"),
            ChatMessage::user(long.clone()),
            ChatMessage::assistant(format!("a very long reply {}", long)),
            ChatMessage::assistant(format!("```sh\n{}\n```", long)),
        ];
        for drawer_width in [460.0, 300.0] {
            let (_, visible) = draw_bubbles_in_drawer(drawer_width, &messages);
            assert!(
                visible.max.x <= SCREEN_W + EPS,
                "drawer {drawer_width}: painted bubble content overflows the drawer \
                 edge (max.x = {}, edge = {SCREEN_W})",
                visible.max.x
            );
        }
    }

    /// A long unbreakable run (no spaces — a URL, base64, or one big word) must
    /// still WRAP (break-anywhere), never pan horizontally. This is the
    /// ChatGPT/Claude convention: no horizontal scroll, so no wide blank
    /// margins. The bubble grows to many rows and stays inside the drawer.
    #[test]
    fn long_unbreakable_run_breaks_instead_of_panning() {
        let messages = vec![ChatMessage::user("x".repeat(600))];
        let (union, visible) = draw_bubbles_in_drawer(460.0, &messages);
        // A 600-char break-anywhere wrap yields many rows (247px at FONT_BASE),
        // whereas single-row panning would be one ~18px row + margins.
        assert!(
            union.height() > 2.0 * 18.0 + 20.0,
            "long run did not wrap: bubble only {} px tall",
            union.height()
        );
        // And it still never overflows the drawer edge.
        assert!(
            visible.max.x <= SCREEN_W + EPS,
            "long run overflowed the drawer: painted to {}",
            visible.max.x
        );
    }

    /// Ordinary wrap-able prose (spaces present) must WRAP and shrink-wrap the
    /// bubble, not render as a single panning row: the bubble's reported height
    /// grows to multiple rows. (A single panning row is what produced the
    /// "too much blank space on both sides" complaint — the unbreakable text
    /// ran off to the right, leaving a wide empty bubble.)
    #[test]
    fn user_prose_wraps_instead_of_panning() {
        let words: String = (0..40).map(|i| format!("word{i} ")).collect();
        let (union, _) = draw_bubbles_in_drawer(460.0, &[ChatMessage::user(words)]);
        // Wrapped prose spans many rows.
        assert!(
            union.height() > 2.0 * 18.0 + 20.0,
            "prose did not wrap: bubble is only {} px tall",
            union.height()
        );
    }

    /// A long run of CJK (space-less, e.g. the user pasting a wall of Chinese
    /// text) must soft-wrap into many rows. This guards the specific regression
    /// where the wrap width was taken from the *unwrapped* measured content
    /// width, so the bubble frame was clamped to the drawer but the galley laid
    /// out at the full unwrapped width and got clipped instead of wrapping.
    #[test]
    fn long_cjk_wall_wraps_into_multiple_rows() {
        let text = "大大叔大叔大叔大叔说是生生世世生生世世生生世世生生世世".repeat(8);
        let (union, _) = draw_bubbles_in_drawer(460.0, &[ChatMessage::user(text)]);
        assert!(
            union.height() > 2.0 * 18.0 + 20.0,
            "long CJK input did not wrap: bubble is only {} px tall",
            union.height()
        );
    }

    /// Dragging across a bubble's text must capture the selected FRAGMENT:
    /// the drawer's right-click menu copies/sends just the selected span of
    /// the message, not the whole bubble. This exercises the full
    /// `SelectionCapture` pipeline (span registry → press/drag resolution →
    /// sticky snapshot) through `draw_bubble` inside the real drawer chrome.
    ///
    /// Regression background: the menu used to read the *system clipboard*
    /// as "the selection" — but egui copies a label selection to the
    /// clipboard only on Cmd+C, and deselects one frame before a context-menu
    /// button's click lands, so neither source could ever yield the fragment.
    #[test]
    fn drag_selection_captures_fragment() {
        let ctx = egui::Context::default();
        let theme = theme();
        let msg = ChatMessage::assistant(
            "alpha **bold** beta `code` gamma and then plenty more plain text that wraps across several rows in the drawer".to_string(),
        );
        let screen =
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(SCREEN_W, SCREEN_H));
        // One rendered frame of the drawer (registry + capture bookkeeping
        // mirroring render_ai_drawer). Returns the capture snapshot.
        let frame = |input: egui::RawInput| -> Option<String> {
            let _ = ctx.clone().run(input, |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        crate::ui::views::ai_markdown::SelectionCapture::begin_frame(ui.ctx());
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .stick_to_bottom(true)
                            .drag_to_scroll(false)
                            .show(ui, |ui| {
                                let mut run_wanted = None;
                                let mut composer_wanted = None;
                                draw_bubble(
                                    ui,
                                    &msg.content,
                                    false,
                                    &theme,
                                    crate::ui::Language::English,
                                    egui::Id::new("test_composer"),
                                    &mut run_wanted,
                                    &mut composer_wanted,
                                );
                            });
                        crate::ui::views::ai_markdown::SelectionCapture::end_frame(ui.ctx());
                    });
            });
            crate::ui::views::ai_markdown::SelectionCapture::snapshot(&ctx)
        };
        let base = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        // Frame 1: layout only. Find where the bubble's TEXT actually is by
        // scanning fg_primary-colored mesh vertices (glyphs; the role icon is
        // accent-colored and excluded), so the simulated drag starts ON a
        // selectable label instead of on the bubble padding.
        let out = ctx.run(base.clone(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    crate::ui::views::ai_markdown::SelectionCapture::begin_frame(ui.ctx());
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .drag_to_scroll(false)
                        .show(ui, |ui| {
                            let mut run_wanted = None;
                            let mut composer_wanted = None;
                            draw_bubble(
                                ui,
                                &msg.content,
                                false,
                                &theme,
                                crate::ui::Language::English,
                                egui::Id::new("test_composer"),
                                &mut run_wanted,
                                &mut composer_wanted,
                            );
                        });
                    crate::ui::views::ai_markdown::SelectionCapture::end_frame(ui.ctx());
                });
        });
        let fg = theme.fg_primary;
        let mut text_rect = egui::Rect::NOTHING;
        for prim in ctx.tessellate(out.shapes, 1.0) {
            if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                for v in &mesh.vertices {
                    if v.color == fg {
                        text_rect.extend_with(v.pos);
                    }
                }
            }
        }
        assert!(
            !text_rect.is_negative(),
            "no fg_primary glyphs found — harness premise broken"
        );
        // Press at the first glyph of the message, drag down-right across the
        // wrapped rows, release mid-text.
        let press = egui::pos2(text_rect.left() + 4.0, text_rect.top() + 4.0);
        let release = egui::pos2(text_rect.center().x, text_rect.top() + 40.0);
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: press,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        frame(input);
        for i in 1..=4u32 {
            let t = i as f32 / 4.0;
            let mut input = base.clone();
            input.events.push(egui::Event::PointerMoved(egui::pos2(
                press.x + (release.x - press.x) * t,
                press.y + (release.y - press.y) * t,
            )));
            frame(input);
        }
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: release,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let snap = frame(input);
        let snap = snap.unwrap_or_default();
        eprintln!("captured fragment: {snap:?}");
        assert!(!snap.trim().is_empty(), "drag selection captured nothing");
        // The press landed on the first glyph (char 0 or 1 depending on font
        // metrics), the capture yields RENDERED text — markdown stripped —
        // and the drag reached the wrapped lower rows.
        assert!(
            snap.starts_with("lpha") || snap.starts_with("alpha"),
            "fragment does not start at the pressed position: {snap:?}"
        );
        assert!(
            snap.contains("gamma"),
            "drag did not extend across the wrapped rows: {snap:?}"
        );
        assert!(
            !snap.contains("**") && !snap.contains('`'),
            "captured raw markdown markup instead of rendered text: {snap:?}"
        );

        // A plain click over no bubble clears the snapshot (deselect rule).
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: egui::pos2(545.0, 300.0), // drawer padding, left of the bubble
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        frame(input);
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: egui::pos2(545.0, 300.0),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        frame(input);
        assert!(
            crate::ui::views::ai_markdown::SelectionCapture::snapshot(&ctx).is_none(),
            "snapshot survived a click outside every bubble"
        );

        // The menu consumed the snapshot — it must not resurface.
        crate::ui::views::ai_markdown::SelectionCapture::consume(&ctx);
        assert!(
            crate::ui::views::ai_markdown::SelectionCapture::snapshot(&ctx).is_none(),
            "consume() did not clear the snapshot"
        );
    }

    /// A RIGHT-click — the gesture that opens the message context menu — must
    /// not re-anchor or clear the just-dragged selection. On the frame of the
    /// secondary press the popup is not open yet (`any_popup_open` is still
    /// false), so the old any-button press handling treated the right-click as
    /// a fresh selection gesture: the snapshot was wiped one frame before
    /// `message_menu` read it, and the「发送到AI / 复制选中」items never
    /// appeared. Regression for the field report "拖拽选中后右键复制不可用".
    #[test]
    fn right_click_preserves_drag_selection() {
        let ctx = egui::Context::default();
        let theme = theme();
        let msg = ChatMessage::assistant(
            "alpha **bold** beta `code` gamma and then plenty more plain text that wraps across several rows in the drawer".to_string(),
        );
        let screen =
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(SCREEN_W, SCREEN_H));
        let frame = |input: egui::RawInput| -> Option<String> {
            let _ = ctx.clone().run(input, |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        crate::ui::views::ai_markdown::SelectionCapture::begin_frame(ui.ctx());
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .stick_to_bottom(true)
                            .drag_to_scroll(false)
                            .show(ui, |ui| {
                                let mut run_wanted = None;
                                let mut composer_wanted = None;
                                draw_bubble(
                                    ui,
                                    &msg.content,
                                    false,
                                    &theme,
                                    crate::ui::Language::English,
                                    egui::Id::new("test_composer"),
                                    &mut run_wanted,
                                    &mut composer_wanted,
                                );
                            });
                        crate::ui::views::ai_markdown::SelectionCapture::end_frame(ui.ctx());
                    });
            });
            crate::ui::views::ai_markdown::SelectionCapture::snapshot(&ctx)
        };
        let base = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        // Layout frame: locate the text glyphs exactly like the drag test.
        let out = ctx.run(base.clone(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    crate::ui::views::ai_markdown::SelectionCapture::begin_frame(ui.ctx());
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .drag_to_scroll(false)
                        .show(ui, |ui| {
                            let mut run_wanted = None;
                            let mut composer_wanted = None;
                            draw_bubble(
                                ui,
                                &msg.content,
                                false,
                                &theme,
                                crate::ui::Language::English,
                                egui::Id::new("test_composer"),
                                &mut run_wanted,
                                &mut composer_wanted,
                            );
                        });
                    crate::ui::views::ai_markdown::SelectionCapture::end_frame(ui.ctx());
                });
        });
        let fg = theme.fg_primary;
        let mut text_rect = egui::Rect::NOTHING;
        for prim in ctx.tessellate(out.shapes, 1.0) {
            if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                for v in &mesh.vertices {
                    if v.color == fg {
                        text_rect.extend_with(v.pos);
                    }
                }
            }
        }
        assert!(
            !text_rect.is_negative(),
            "no fg_primary glyphs found — harness premise broken"
        );
        // Drag-select the fragment and release (the state the user is in when
        // they right-click to copy).
        let press = egui::pos2(text_rect.left() + 4.0, text_rect.top() + 4.0);
        let release = egui::pos2(text_rect.center().x, text_rect.top() + 40.0);
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: press,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        frame(input);
        for i in 1..=4u32 {
            let t = i as f32 / 4.0;
            let mut input = base.clone();
            input.events.push(egui::Event::PointerMoved(egui::pos2(
                press.x + (release.x - press.x) * t,
                press.y + (release.y - press.y) * t,
            )));
            frame(input);
        }
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: release,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let before = frame(input).unwrap_or_default();
        assert!(!before.trim().is_empty(), "drag selection captured nothing");

        // Right-click ON the selection: the menu opens as a *result* of this
        // press, so nothing must touch the snapshot on either frame.
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: release,
            button: egui::PointerButton::Secondary,
            pressed: true,
            modifiers: Default::default(),
        });
        frame(input);
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: release,
            button: egui::PointerButton::Secondary,
            pressed: false,
            modifiers: Default::default(),
        });
        let after = frame(input).unwrap_or_default();
        assert!(
            !after.trim().is_empty(),
            "right-click wiped the drag selection: {before:?} -> {after:?}"
        );
        assert!(
            after.starts_with("lpha") || after.starts_with("alpha"),
            "right-click changed the captured fragment: {after:?}"
        );
        assert!(
            after.contains("gamma"),
            "right-click truncated the captured fragment: {after:?}"
        );
    }

    /// The frozen selection must stay VISIBLE while the menu gesture is in
    /// flight. egui's own highlight (`LabelSelectionState`) deselects on "a
    /// pointer press with no hovered selectable label" — and the right-click
    /// that opens the transcript menu, plus every menu-item press, is exactly
    /// that: the blue highlight vanishes the moment the user right-clicks the
    /// selection, leaving no way to tell the fragment is still selected (field
    /// report "右键选中的文字会失去背景色，无法区分选中还是失去选中"). The
    /// snapshot survives, so a self-painted wash over the frozen geometry must
    /// appear from the secondary press until Escape — and be absent while the
    /// selection merely rests (the native highlight owns that look).
    #[test]
    fn right_click_keeps_the_selection_visible() {
        let ctx = egui::Context::default();
        let theme = theme();
        let msg = ChatMessage::assistant(
            "alpha **bold** beta `code` gamma and then plenty more plain text that wraps across several rows in the drawer".to_string(),
        );
        let screen =
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(SCREEN_W, SCREEN_H));
        let base = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let render = |ctx: &egui::Context, input: egui::RawInput| -> egui::FullOutput {
            ctx.clone().run(input, |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        crate::ui::views::ai_markdown::SelectionCapture::begin_frame(ui.ctx());
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .stick_to_bottom(true)
                            .drag_to_scroll(false)
                            .show(ui, |ui| {
                                let mut run_wanted = None;
                                let mut composer_wanted = None;
                                draw_bubble(
                                    ui,
                                    &msg.content,
                                    false,
                                    &theme,
                                    crate::ui::Language::English,
                                    egui::Id::new("test_composer"),
                                    &mut run_wanted,
                                    &mut composer_wanted,
                                );
                            });
                        crate::ui::views::ai_markdown::SelectionCapture::end_frame(ui.ctx());
                    });
            })
        };
        // Renders one frame; returns the selection snapshot plus the Rect
        // shapes painted in the frozen-selection wash (matched by fill color —
        // that translucent wash has no other painter in the transcript).
        let frame = |input: egui::RawInput| -> (Option<String>, Vec<egui::Rect>) {
            let out = render(&ctx, input);
            let bg = ctx.style().visuals.selection.bg_fill;
            let wash = egui::Color32::from_rgba_unmultiplied(
                bg.r(),
                bg.g(),
                bg.b(),
                crate::ui::views::ai_markdown::FROZEN_SELECTION_ALPHA,
            );
            let mut rects = Vec::new();
            for clipped in out.shapes {
                if let egui::epaint::Shape::Rect(r) = clipped.shape {
                    if r.fill == wash {
                        rects.push(r.rect);
                    }
                }
            }
            (
                crate::ui::views::ai_markdown::SelectionCapture::snapshot(&ctx),
                rects,
            )
        };
        // Layout frame: locate the text glyphs exactly like the drag tests.
        let out = render(&ctx, base.clone());
        let fg = theme.fg_primary;
        let mut text_rect = egui::Rect::NOTHING;
        for prim in ctx.tessellate(out.shapes, 1.0) {
            if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                for v in &mesh.vertices {
                    if v.color == fg {
                        text_rect.extend_with(v.pos);
                    }
                }
            }
        }
        assert!(
            !text_rect.is_negative(),
            "no fg_primary glyphs found — harness premise broken"
        );
        // Drag-select the fragment and release (the state the user is in when
        // they right-click to copy).
        let press = egui::pos2(text_rect.left() + 4.0, text_rect.top() + 4.0);
        let release = egui::pos2(text_rect.center().x, text_rect.top() + 40.0);
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: press,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        frame(input);
        for i in 1..=4u32 {
            let t = i as f32 / 4.0;
            let mut input = base.clone();
            input.events.push(egui::Event::PointerMoved(egui::pos2(
                press.x + (release.x - press.x) * t,
                press.y + (release.y - press.y) * t,
            )));
            frame(input);
        }
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: release,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let (snapshot, washes) = frame(input);
        assert!(
            !snapshot.unwrap_or_default().trim().is_empty(),
            "drag selection captured nothing"
        );
        assert!(
            washes.is_empty(),
            "self-painted wash drew while the selection merely rests — \
             the native highlight owns that look: {washes:?}"
        );

        // Right-click ON the selection. From the press frame (no menu yet)
        // through every menu-open frame, the wash must keep the fragment
        // visibly highlighted — egui's native highlight is deselected there.
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: release,
            button: egui::PointerButton::Secondary,
            pressed: true,
            modifiers: Default::default(),
        });
        let (_, washes) = frame(input);
        assert!(
            !washes.is_empty() && washes.iter().any(|r| r.intersects(text_rect)),
            "selection lost its highlight on the secondary press: {washes:?}"
        );
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: release,
            button: egui::PointerButton::Secondary,
            pressed: false,
            modifiers: Default::default(),
        });
        let (snapshot, washes) = frame(input);
        assert!(
            !snapshot.unwrap_or_default().trim().is_empty(),
            "menu-open release wiped the snapshot"
        );
        assert!(
            !washes.is_empty() && washes.iter().any(|r| r.intersects(text_rect)),
            "selection lost its highlight while the context menu is open: {washes:?}"
        );
        // One more idle frame with the menu still open: the wash persists.
        let (_, washes) = frame(base.clone());
        assert!(
            !washes.is_empty() && washes.iter().any(|r| r.intersects(text_rect)),
            "wash did not survive into the idle menu-open frame: {washes:?}"
        );
        // Escape deselects: wash and snapshot both go.
        let mut input = base.clone();
        input.events.push(egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        });
        let (snapshot, _) = frame(input);
        assert!(snapshot.is_none(), "escape did not clear the snapshot");
        // The clear lands in end_frame (after rendering), so the wash fades
        // on the frame AFTER the escape — same cadence as the native one.
        let (_, washes) = frame(base.clone());
        assert!(washes.is_empty(), "escape did not clear the frozen wash");
    }

    /// The full user flow that used to break: drag-select, right-click (menu
    /// opens), then PRESS the menu item with the primary button. egui's
    /// context menus do not register in `Memory::popup`, so the press used to
    /// fall through to the selection-restart path and wipe the snapshot — the
    /// menu items then vanished on release and the copy never happened. The
    /// snapshot must survive the press frame, and the released click must
    /// actually fire the item ("send to AI" pushes the fragment to the
    /// composer).
    #[test]
    fn menu_item_press_keeps_the_selection_and_fires() {
        let ctx = egui::Context::default();
        let theme = theme();
        let msg = ChatMessage::assistant(
            "alpha **bold** beta `code` gamma and then plenty more plain text that wraps across several rows in the drawer".to_string(),
        );
        let screen =
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(SCREEN_W, SCREEN_H));
        let composer_wanted: std::rc::Rc<std::cell::RefCell<Option<String>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        // Renders one frame. Returns the selection snapshot plus the center
        // of the FIRST row of the open context menu, if one is painted near
        // `near`: the menu is its own layer, so its primitives' clip rect IS
        // the menu rect — the glyphs are identifiable without knowing the
        // menu's area id.
        let frame = |input: egui::RawInput,
                     wanted: &std::rc::Rc<std::cell::RefCell<Option<String>>>,
                     near: egui::Pos2|
         -> (Option<String>, Option<egui::Pos2>) {
            let wanted = std::rc::Rc::clone(wanted);
            let _ = ctx.clone().run(input, |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        crate::ui::views::ai_markdown::SelectionCapture::begin_frame(ui.ctx());
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .stick_to_bottom(true)
                            .drag_to_scroll(false)
                            .show(ui, |ui| {
                                let mut run_wanted = None;
                                let mut composer_wanted = None;
                                draw_bubble(
                                    ui,
                                    &msg.content,
                                    false,
                                    &theme,
                                    crate::ui::Language::English,
                                    egui::Id::new("test_composer"),
                                    &mut run_wanted,
                                    &mut composer_wanted,
                                );
                                *wanted.borrow_mut() = composer_wanted;
                            });
                        crate::ui::views::ai_markdown::SelectionCapture::end_frame(ui.ctx());
                    });
            });
            // An Area's clip rect is the whole screen, so the menu cannot be
            // picked out of the tessellation by clip rects. Read its rect
            // from the layer registry instead: `layer_id_at` returns the
            // menu's own Foreground layer, and that layer's id IS the menu
            // area's id. The first row ("send to AI") sits one frame margin
            // below the top; press its center — the buttons span the full
            // menu width.
            let first_row = ctx
                .memory(|m| m.layer_id_at(near))
                .filter(|l| l.order == egui::Order::Foreground)
                .and_then(|l| egui::containers::AreaState::load(&ctx, l.id))
                .map(|st| egui::pos2(st.rect().center().x, st.rect().top() + 15.0));
            (
                crate::ui::views::ai_markdown::SelectionCapture::snapshot(&ctx),
                first_row,
            )
        };
        let base = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };

        // Locate the text glyphs.
        let out = ctx.run(base.clone(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    crate::ui::views::ai_markdown::SelectionCapture::begin_frame(ui.ctx());
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .drag_to_scroll(false)
                        .show(ui, |ui| {
                            let mut run_wanted = None;
                            let mut composer_wanted = None;
                            draw_bubble(
                                ui,
                                &msg.content,
                                false,
                                &theme,
                                crate::ui::Language::English,
                                egui::Id::new("test_composer"),
                                &mut run_wanted,
                                &mut composer_wanted,
                            );
                        });
                    crate::ui::views::ai_markdown::SelectionCapture::end_frame(ui.ctx());
                });
        });
        let fg = theme.fg_primary;
        let mut text_rect = egui::Rect::NOTHING;
        for prim in ctx.tessellate(out.shapes, 1.0) {
            if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                for v in &mesh.vertices {
                    if v.color == fg {
                        text_rect.extend_with(v.pos);
                    }
                }
            }
        }
        // Drag-select the fragment and release.
        let press = egui::pos2(text_rect.left() + 4.0, text_rect.top() + 4.0);
        let release = egui::pos2(text_rect.center().x, text_rect.top() + 40.0);
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: press,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        frame(input, &composer_wanted, release);
        for i in 1..=4u32 {
            let t = i as f32 / 4.0;
            let mut input = base.clone();
            input.events.push(egui::Event::PointerMoved(egui::pos2(
                press.x + (release.x - press.x) * t,
                press.y + (release.y - press.y) * t,
            )));
            frame(input, &composer_wanted, release);
        }
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: release,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let (before, _) = frame(input, &composer_wanted, release);
        let before = before.unwrap_or_default();
        assert!(!before.trim().is_empty(), "drag selection captured nothing");

        // Right-click: the menu opens on the release.
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: release,
            button: egui::PointerButton::Secondary,
            pressed: true,
            modifiers: Default::default(),
        });
        frame(input, &composer_wanted, release);
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: release,
            button: egui::PointerButton::Secondary,
            pressed: false,
            modifiers: Default::default(),
        });
        frame(input, &composer_wanted, release);
        // The menu's opening frame is an invisible sizing pass; from the
        // next frame its Area state (with the final rect) is registered —
        // which is also when the user sees it.
        let (_, menu_item) = frame(base.clone(), &composer_wanted, release);

        // The menu paints on the frame the right-click is released. Read
        // where its first row ("send to AI") actually is from the
        // tessellation instead of guessing an offset. Pressing it is the
        // frame that used to wipe the snapshot: the menu floats over the
        // bubble and the press resolved against the spans underneath it.
        let item = menu_item.expect("context menu should be painted after the right-click");
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: item,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        let (on_press, _) = frame(input, &composer_wanted, release);
        assert!(
            on_press.unwrap_or_default() == before,
            "pressing a menu item wiped the selection snapshot"
        );
        // Release: the item fires and pushes the fragment into the composer.
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: item,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        frame(input, &composer_wanted, release);
        let pushed = composer_wanted.borrow().clone();
        let pushed = pushed.expect("send-to-AI menu item must fire on release");
        assert!(
            (pushed.starts_with("alpha") || pushed.starts_with("lpha")) && pushed.contains("gamma"),
            "the composer must receive the selected fragment, got {pushed:?}"
        );
    }

    /// A drag that starts on a bubble's PADDING (a short message offers little
    /// else to grab) must still capture text: the bubble rect joins its spans'
    /// hit area. This is the user-visible "I can't select anything" failure —
    /// the drag used to fall through to the scroll area and just scroll.
    #[test]
    fn drag_from_bubble_padding_captures_text() {
        let ctx = egui::Context::default();
        let theme = theme();
        let msg = ChatMessage::assistant(
            "short **bold** message with a few words of plain text to select".to_string(),
        );
        let screen =
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(SCREEN_W, SCREEN_H));
        let base = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let frame = |input: egui::RawInput| -> Option<String> {
            let _ = ctx.clone().run(input, |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        crate::ui::views::ai_markdown::SelectionCapture::begin_frame(ui.ctx());
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .stick_to_bottom(true)
                            .drag_to_scroll(false)
                            .show(ui, |ui| {
                                let mut run_wanted = None;
                                let mut composer_wanted = None;
                                draw_bubble(
                                    ui,
                                    &msg.content,
                                    false,
                                    &theme,
                                    crate::ui::Language::English,
                                    egui::Id::new("test_composer"),
                                    &mut run_wanted,
                                    &mut composer_wanted,
                                );
                            });
                        crate::ui::views::ai_markdown::SelectionCapture::end_frame(ui.ctx());
                    });
            });
            crate::ui::views::ai_markdown::SelectionCapture::snapshot(&ctx)
        };
        let out = frame(base.clone()); // layout frame; snapshot machinery armed
        let _ = out;
        // Measure the bubble rect by rendering once more and scanning the
        // bg_secondary fill vertices (the bubble background).
        let out2 = ctx.run(base.clone(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    crate::ui::views::ai_markdown::SelectionCapture::begin_frame(ui.ctx());
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .drag_to_scroll(false)
                        .show(ui, |ui| {
                            let mut run_wanted = None;
                            let mut composer_wanted = None;
                            draw_bubble(
                                ui,
                                &msg.content,
                                false,
                                &theme,
                                crate::ui::Language::English,
                                egui::Id::new("test_composer"),
                                &mut run_wanted,
                                &mut composer_wanted,
                            );
                        });
                    crate::ui::views::ai_markdown::SelectionCapture::end_frame(ui.ctx());
                });
        });
        let mut bubble_rect = egui::Rect::NOTHING;
        for prim in ctx.tessellate(out2.shapes, 1.0) {
            if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                for v in &mesh.vertices {
                    if v.color == theme.bg_secondary && v.pos.x > 540.0 {
                        bubble_rect.extend_with(v.pos);
                    }
                }
            }
        }
        assert!(
            !bubble_rect.is_negative(),
            "no bubble background found — harness premise broken"
        );
        // Press on the bubble's left padding (inside the bubble, on no glyph).
        let press = egui::pos2(bubble_rect.left() + 3.0, bubble_rect.top() + 22.0);
        let release = egui::pos2(bubble_rect.center().x, bubble_rect.bottom() - 4.0);
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: press,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        frame(input);
        for i in 1..=3u32 {
            let t = i as f32 / 3.0;
            let mut input = base.clone();
            input.events.push(egui::Event::PointerMoved(egui::pos2(
                press.x + (release.x - press.x) * t,
                press.y + (release.y - press.y) * t,
            )));
            frame(input);
        }
        let mut input = base.clone();
        input.events.push(egui::Event::PointerButton {
            pos: release,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let snap = frame(input).unwrap_or_default();
        eprintln!("padding drag captured: {snap:?}");
        assert!(!snap.trim().is_empty(), "padding drag captured nothing");
        // The anchor clamped from the padding to the message's first character,
        // and the drag extends across the rendered (markdown-stripped) text.
        assert!(
            snap.starts_with("short") || snap.starts_with("hort"),
            "padding anchor did not clamp to the message start: {snap:?}"
        );
        assert!(
            snap.contains("words of plain text"),
            "padding drag did not reach the lower rows: {snap:?}"
        );
        assert!(
            !snap.contains("**"),
            "captured raw markdown markup: {snap:?}"
        );
    }

    /// A LONG user message, when right-aligned, must not stretch so wide that
    /// its left edge presses against the drawer's left border. The cap must be a
    /// fraction of the drawer width (not `avail - PAD`), leaving skin on both
    /// sides regardless of message length. This guards the "超长内容左边框贴着"
    /// regression.
    #[test]
    fn long_user_bubble_keeps_left_gap_not_flush() {
        let long = "x".repeat(600);
        let ctx = egui::Context::default();
        let theme = theme();
        let user_bg = theme.accent_alpha(32);
        let mut bg_xmin = f32::INFINITY;
        let out = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let mut run_wanted = None;
                            let mut composer_wanted = None;
                            draw_bubble(
                                ui,
                                &long,
                                true,
                                &theme,
                                crate::ui::Language::English,
                                egui::Id::new("test_composer"),
                                &mut run_wanted,
                                &mut composer_wanted,
                            );
                        });
                });
        });
        // Drawer spans [540, 1000]. Measure the bubble background's left edge.
        for prim in ctx.tessellate(out.shapes, 1.0) {
            if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                for v in &mesh.vertices {
                    if v.pos.y < 200.0 && v.color == user_bg {
                        bg_xmin = bg_xmin.min(v.pos.x);
                    }
                }
            }
        }
        // The bubble is right-aligned (drawer left edge = 540), so a 0.82-width
        // cap leaves ~18% of 460 ≈ 83px of gap from the left edge. It must not
        // start at the drawer's left border.
        assert!(
            bg_xmin > 540.0 + 40.0,
            "long user bubble left edge at x={bg_xmin} — should keep a gap from \
             the drawer's left border (~{:?}), not be flush against it",
            540.0 + 40.0
        );
    }

    /// The pre-fix bug: the run-confirmation window grew with the command, so
    /// a long command pushed the Run / Cancel buttons off-screen. The command
    /// box now scrolls (vertically for many lines, horizontally for long
    /// lines) inside a height cap, keeping the window on screen.
    #[test]
    fn run_confirm_window_stays_on_screen_for_long_commands() {
        let cmd = "echo this-is-a-fairly-long-command-line --with-flags\n".repeat(120);
        let handle: crate::ui::state::ai_chat::AiChatHandle =
            std::sync::Arc::new(std::sync::Mutex::new(AiChatState {
                confirm_run: Some(cmd),
                ..Default::default()
            }));
        let ctx = egui::Context::default();
        let _ = ctx.run(raw_input(), |ctx| {
            render_run_confirm(ctx, &theme(), crate::ui::Language::English, &handle);
        });
        let rect = ctx
            .memory(|m| m.area_rect(egui::Id::new("ai_run_confirm")))
            .expect("confirm window should be rendered");
        assert!(
            rect.height() <= SCREEN_H + EPS,
            "confirm window is {} px tall — the buttons would be unreachable",
            rect.height()
        );
        assert!(
            rect.right() <= SCREEN_W + EPS && rect.bottom() <= SCREEN_H + EPS,
            "confirm window leaves the screen: {rect:?}"
        );
        assert!(
            rect.width() <= confirm_max_width(SCREEN_W) + EPS,
            "confirm window is {} px wide (cap {})",
            rect.width(),
            confirm_max_width(SCREEN_W)
        );
    }

    /// The run-confirmation modal dims the whole screen behind it (the
    /// modal-overlay backdrop), so background panes can't be clicked while
    /// the decision is pending.
    #[test]
    fn run_confirm_draws_modal_backdrop() {
        let handle: crate::ui::state::ai_chat::AiChatHandle =
            std::sync::Arc::new(std::sync::Mutex::new(AiChatState {
                confirm_run: Some("echo hi".into()),
                ..Default::default()
            }));
        let ctx = egui::Context::default();
        let theme = theme();
        // Frame 1 measures the fresh overlay Area; frame 2 paints it.
        let _ = ctx.run(raw_input(), |ctx| {
            render_run_confirm(ctx, &theme, crate::ui::Language::English, &handle);
        });
        let out = ctx.run(raw_input(), |ctx| {
            render_run_confirm(ctx, &theme, crate::ui::Language::English, &handle);
        });
        let painted = out.shapes.iter().any(|cs| {
            matches!(
                &cs.shape,
                egui::Shape::Rect(r) if r.fill == theme.overlay_bg
            )
        });
        assert!(
            painted,
            "the run-confirm modal must draw the overlay_bg backdrop"
        );
    }

    /// Diff-viewer file rows use the app-wide washes: selected =
    /// accent_alpha(30), hovered = hover_bg (the old 70/30 accent washes
    /// were much stronger than every other list).
    #[test]
    fn diff_viewer_selected_row_uses_standard_accent_wash() {
        let ctx = egui::Context::default();
        let theme = theme();
        // Cell so the draw closure stays Fn and can drive both frames.
        let row1_rect = std::cell::Cell::new(None::<egui::Rect>);
        let draw = |ctx: &egui::Context| {
            egui::SidePanel::right("drawer")
                .exact_width(300.0)
                .show(ctx, |ui| {
                    let _ = diff_file_row(ui, &theme, "/tmp/a.conf", 1, 2, true, 0);
                    let _ = diff_file_row(ui, &theme, "/tmp/b.conf", 0, 0, false, 1);
                    if let Some(r) = ui
                        .ctx()
                        .read_response(egui::Id::new("ai_diff_viewer_file_row").with(1))
                    {
                        row1_rect.set(Some(r.rect));
                    }
                });
        };
        // Frame 1: render and locate the unselected row.
        let _ = ctx.run(raw_input(), |ctx| draw(ctx));
        let row1 = row1_rect.get().expect("the unselected row rendered");
        // Frame 2: hover the unselected row — it must wash with hover_bg,
        // and the only accent wash on screen is the selected row's.
        let mut raw = raw_input();
        raw.events.push(egui::Event::PointerMoved(row1.center()));
        let out = ctx.run(raw, |ctx| draw(ctx));
        let mut selected_washes = 0;
        let mut stale_strong = false;
        let mut hover_washes = 0;
        for cs in &out.shapes {
            if let egui::Shape::Rect(r) = &cs.shape {
                if r.fill == theme.accent_alpha(30) {
                    selected_washes += 1;
                }
                if r.fill == theme.accent_alpha(70) {
                    stale_strong = true;
                }
                if r.fill == theme.hover_bg {
                    hover_washes += 1;
                }
            }
        }
        assert_eq!(
            selected_washes, 1,
            "the selected row washes with accent_alpha(30)"
        );
        assert!(!stale_strong, "the old accent_alpha(70) wash is retired");
        assert!(
            hover_washes >= 1,
            "a hovered unselected row washes with hover_bg"
        );
    }

    // ── Agent mode ───────────────────────────────────────────────────────

    use std::sync::{Arc, Mutex};

    use crate::agent::types::AgentRunState;

    /// A pending approval whose diff is bigger than the box: the modal must
    /// stay on screen (diff scrolls inside a height cap) and carry the full
    /// extent (byte sizes) so a truncated diff still informs the decision.
    #[test]
    fn agent_approval_modal_stays_on_screen_for_long_diffs() {
        let before: String = (0..600).map(|i| format!("line {i}\n")).collect();
        let after: String = (0..600).map(|i| format!("line {i} changed\n")).collect();
        let diff = crate::agent::diff::diff_lines(&before, &after);
        let agent: AgentRunHandle = Arc::new(Mutex::new(crate::agent::types::AgentRunState {
            pending: Some(crate::agent::types::PendingApproval::File {
                call_id: "c1".into(),
                name: "edit_file".into(),
                scope: crate::agent::types::Scope::Local,
                path: "/tmp/big.conf".into(),
                before: before.clone(),
                after: after.clone(),
                diff,
            }),
            ..Default::default()
        }));
        let ctx = egui::Context::default();
        let _ = ctx.run(raw_input(), |ctx| {
            let mut open_full = None;
            render_agent_approval(
                ctx,
                &theme(),
                crate::ui::Language::English,
                &agent,
                &mut open_full,
            );
        });
        let window_id = egui::Id::new("ai_agent_approval").with("c1");
        let rect = ctx
            .memory(|m| m.area_rect(window_id))
            .expect("approval modal should be rendered");
        assert!(
            rect.height() <= SCREEN_H + EPS && rect.bottom() <= SCREEN_H + EPS,
            "approval modal overflows the screen: {rect:?}"
        );
    }

    /// The Command and Action approval arms render on screen too: a command
    /// modal shows the target + the exact command line; an action modal shows
    /// its description. Neither may overflow the viewport.
    #[test]
    fn agent_command_and_action_modals_render_on_screen() {
        let cases: Vec<crate::agent::types::PendingApproval> = vec![
            crate::agent::types::PendingApproval::Command {
                call_id: "c2".into(),
                name: "run_command".into(),
                target_label: "tab 1 · session 2 (local)".into(),
                command: "df -h && du -sh /var/* | sort -h | tail -20".into(),
            },
            crate::agent::types::PendingApproval::Action {
                call_id: "c3".into(),
                name: "close_tab".into(),
                description: "Close tab 7 and its sessions.".into(),
            },
        ];
        for pending in cases {
            let agent: AgentRunHandle = Arc::new(Mutex::new(crate::agent::types::AgentRunState {
                pending: Some(pending),
                ..Default::default()
            }));
            let ctx = egui::Context::default();
            let _ = ctx.run(raw_input(), |ctx| {
                let mut open_full = None;
                render_agent_approval(
                    ctx,
                    &theme(),
                    crate::ui::Language::English,
                    &agent,
                    &mut open_full,
                );
            });
            let rect = ctx.memory(|m| {
                for cid in ["c2", "c3"] {
                    if let Some(r) = m.area_rect(egui::Id::new("ai_agent_approval").with(cid)) {
                        return Some(r);
                    }
                }
                None
            });
            let rect = rect.expect("approval modal should be rendered");
            assert!(
                rect.height() <= SCREEN_H + EPS && rect.bottom() <= SCREEN_H + EPS,
                "approval modal overflows the screen: {rect:?}"
            );
        }
    }

    /// No pending approval → no modal. (Regression guard: the modal must not
    /// linger after the runner clears the pending.)
    #[test]
    fn agent_approval_modal_absent_without_pending() {
        let agent: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let ctx = egui::Context::default();
        let _ = ctx.run(raw_input(), |ctx| {
            let mut open_full = None;
            render_agent_approval(
                ctx,
                &theme(),
                crate::ui::Language::English,
                &agent,
                &mut open_full,
            );
        });
        assert!(
            ctx.memory(|m| m.area_rect(egui::Id::new("ai_agent_approval")))
                .is_none(),
            "modal rendered without a pending approval"
        );
    }

    /// The Apply/Reject path the modal buttons take must deliver the decision
    /// to the parked runner's channel.
    #[test]
    fn agent_decision_reaches_the_runner_channel() {
        let agent: AgentRunHandle = Arc::new(Mutex::new(AgentRunState::default()));
        let (tx, rx) = std::sync::mpsc::channel();
        agent.lock().unwrap().decisions = Some(tx);
        send_agent_decision(&agent, ApprovalDecision::Apply);
        let got = rx
            .recv_timeout(std::time::Duration::from_millis(500))
            .expect("decision must arrive");
        assert_eq!(got, ApprovalDecision::Apply);
    }

    /// A write run shows ONLY compact rows — the diff itself opens in the
    /// floating viewer. Even a 600-line diff must not change the bubble's
    /// height (the old inline box added a 220px scroll area); this pins the
    /// "stats only" contract by comparing equal-chrome groups.
    #[test]
    fn tool_card_with_huge_diff_stays_stats_only() {
        let card = |path: &str, diff: crate::agent::diff::DiffView| ToolCard {
            name: "edit_file".into(),
            scope: Some(crate::agent::types::Scope::Local),
            path: path.into(),
            status: crate::agent::types::ToolStatus::Applied,
            diff: Some(diff),
        };
        let height_of = |cards: Vec<ToolCard>| {
            let ctx = egui::Context::default();
            let mut h = 0.0f32;
            let _ = ctx.run(raw_input(), |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        let refs: Vec<&ToolCard> = cards.iter().collect();
                        h = draw_file_change_group(
                            ui,
                            &theme(),
                            crate::ui::Language::English,
                            &refs,
                            &mut None,
                        )
                        .height();
                    });
            });
            h
        };
        let big_before: String = (0..600).map(|i| format!("line {i}\n")).collect();
        let big_after: String = (0..600).map(|i| format!("line {i} changed\n")).collect();
        let tiny_before = "a\n";
        let tiny_after = "b\n";
        let with_huge = height_of(vec![card(
            "/tmp/a.conf",
            crate::agent::diff::diff_lines(&big_before, &big_after),
        )]);
        let with_tiny = height_of(vec![card(
            "/tmp/a.conf",
            crate::agent::diff::diff_lines(tiny_before, tiny_after),
        )]);
        let delta = (with_huge - with_tiny).abs();
        assert!(
            delta < 1.0,
            "a 600-line diff changed the bubble height by {delta}px — an inline diff box leaked back in"
        );
    }

    /// Click a point on a headlessly rendered file-change run and return the
    /// viewer state reported through the out-param.
    fn click_group_at(
        cards: Vec<ToolCard>,
        at: impl Fn(egui::Rect) -> egui::Pos2,
    ) -> Option<DiffViewerState> {
        let lang = crate::ui::Language::English;
        let theme = theme();
        let draw = |ui: &mut egui::Ui, cards: &[ToolCard], open: &mut Option<DiffViewerState>| {
            let r: Vec<&ToolCard> = cards.iter().collect();
            draw_file_change_group(ui, &theme, lang, &r, open)
        };

        // Frame 1: locate the group rect.
        let ctx = egui::Context::default();
        let mut click_at = egui::pos2(0.0, 0.0);
        let _ = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let mut none = None;
                    let r = draw(ui, &cards, &mut none);
                    click_at = at(r);
                });
        });

        // Frame 2: press, frame 3: release — a clean click.
        let mut out = None;
        let mut pressed_input = raw_input();
        pressed_input.events.push(egui::Event::PointerButton {
            pos: click_at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        let _ = ctx.run(pressed_input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| draw(ui, &cards, &mut out));
        });
        let mut released_input = raw_input();
        released_input.events.push(egui::Event::PointerButton {
            pos: click_at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let _ = ctx.run(released_input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| draw(ui, &cards, &mut out));
        });
        out
    }

    /// The "Open full diff" footer button (bottom-right of the group bubble)
    /// feeds the viewer with the WHOLE run and NO approval link.
    #[test]
    fn tool_card_open_button_feeds_the_diff_viewer() {
        let before: String = (0..300).map(|i| format!("line {i}\n")).collect();
        let after: String = (0..300).map(|i| format!("line {i} changed\n")).collect();
        let mk = |path: &str| ToolCard {
            name: "write_file".into(),
            scope: Some(crate::agent::types::Scope::Local),
            path: path.into(),
            status: crate::agent::types::ToolStatus::Applied,
            diff: Some(crate::agent::diff::diff_lines(&before, &after)),
        };
        let out = click_group_at(vec![mk("/tmp/a.conf"), mk("/tmp/b.conf")], |r| {
            egui::pos2(r.right() - 25.0, r.bottom() - 18.0)
        });
        let v = out.expect("clicking the open button must set the viewer state");
        assert_eq!(
            v.files.len(),
            2,
            "the viewer must carry every file of the run"
        );
        assert_eq!(v.files[0].path, "/tmp/a.conf");
        assert!(v.files[0].diff.lines.len() > 100);
        assert_eq!(v.selected, 0);
        assert!(
            v.pending_call_id.is_none(),
            "a browsed (historical) diff must not link to an approval"
        );
    }

    /// Two write-run bubbles in one transcript must not collide on widget
    /// ids. Every sibling bubble Ui shares the same stable id (egui hands
    /// unsalted children `parent.with("child")`; only the unique_id counter
    /// differs), so ids derived from `ui.id()` alone are identical across
    /// bubbles — the rows of both runs minted the same
    /// `("file_change_row", idx)` and egui painted "Second use of widget ID"
    /// over the card. draw_transcript now namespaces each run with its entry
    /// index; this pins that.
    #[test]
    fn two_file_change_bubbles_do_not_clash_on_widget_ids() {
        let before: String = (0..30).map(|i| format!("line {i}\n")).collect();
        let after: String = (0..30).map(|i| format!("line {i} changed\n")).collect();
        let mk = |path: &str| ToolCard {
            name: "write_file".into(),
            scope: Some(crate::agent::types::Scope::Local),
            path: path.into(),
            status: crate::agent::types::ToolStatus::Applied,
            diff: Some(crate::agent::diff::diff_lines(&before, &after)),
        };
        let agent: AgentRunHandle = Arc::new(Mutex::new(crate::agent::types::AgentRunState {
            entries: vec![
                TranscriptEntry::User {
                    text: "fix the configs".into(),
                },
                TranscriptEntry::Tool(mk("/tmp/a.conf")),
                TranscriptEntry::Assistant {
                    text: "done with a".into(),
                },
                TranscriptEntry::Tool(mk("/tmp/b.conf")),
            ],
            ..Default::default()
        }));
        let ctx = egui::Context::default();
        let mut shapes = Vec::new();
        for _ in 0..3 {
            let out = ctx.run(raw_input(), |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        let mut run = None;
                        let mut composer = None;
                        draw_transcript(
                            ui,
                            &theme(),
                            crate::ui::Language::English,
                            &agent,
                            egui::Id::new("composer"),
                            &mut run,
                            &mut composer,
                            &mut None,
                        );
                    });
            });
            shapes = out.shapes;
        }
        // The clash warning is painted by egui's debug painter as plain text
        // ("🔥 First/Second use of widget ID CD59") — grep it in the galleys
        // before tessellation.
        let clash = shapes.iter().any(|cs| match &cs.shape {
            egui::Shape::Text(t) => t.galley.text().contains("use of widget ID"),
            _ => false,
        });
        assert!(
            !clash,
            "two write bubbles minted colliding widget ids — egui painted an id-clash error over the card"
        );
    }

    /// Centers of glyph clusters painted in `color` — used to click
    /// specific rows (each row carries one such colored status chip). The
    /// cluster's own x is used too: the transcript is a right-side panel,
    /// so hardcoded x values would land outside it.
    fn colored_row_centers(
        ctx: &egui::Context,
        shapes: Vec<egui::epaint::ClippedShape>,
        color: egui::Color32,
    ) -> Vec<egui::Pos2> {
        let mut pts: Vec<egui::Pos2> = Vec::new();
        for prim in ctx.tessellate(shapes, 1.0) {
            if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                for v in &mesh.vertices {
                    if v.color == color {
                        pts.push(v.pos);
                    }
                }
            }
        }
        pts.sort_by(|a, b| a.y.partial_cmp(&b.y).unwrap());
        let mut centers: Vec<egui::Pos2> = Vec::new();
        let mut cluster: Vec<egui::Pos2> = Vec::new();
        for p in pts {
            if let Some(last) = cluster.last() {
                if p.y - last.y > 8.0 {
                    centers.push(cluster_center(&cluster));
                    cluster.clear();
                }
            }
            cluster.push(p);
        }
        if !cluster.is_empty() {
            centers.push(cluster_center(&cluster));
        }
        centers
    }

    fn cluster_center(cluster: &[egui::Pos2]) -> egui::Pos2 {
        let (mut min_x, mut max_x, mut min_y, mut max_y) = (
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
        );
        for p in cluster {
            min_x = min_x.min(p.x);
            max_x = max_x.max(p.x);
            min_y = min_y.min(p.y);
            max_y = max_y.max(p.y);
        }
        egui::pos2((min_x + max_x) / 2.0, (min_y + max_y) / 2.0)
    }

    /// Clicking the SECOND file row opens the viewer with the whole run and
    /// that row selected.
    #[test]
    fn group_row_click_opens_the_viewer_at_that_file() {
        let before = "a\nb\n";
        let after = "a2\nb2\n";
        let mk = |path: &str| ToolCard {
            name: "write_file".into(),
            scope: Some(crate::agent::types::Scope::Local),
            path: path.into(),
            status: crate::agent::types::ToolStatus::Applied,
            diff: Some(crate::agent::diff::diff_lines(before, after)),
        };
        let cards = [mk("/tmp/one.rs"), mk("/tmp/two.rs"), mk("/tmp/three.rs")];

        // Frame 1: render and locate the rows via their green status chips.
        let theme = theme();
        let ctx = egui::Context::default();
        // Frame 1 sizes the panel content; rows are located from frame 2.
        let _ = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let mut none = None;
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut none,
                    );
                });
        });
        let out = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let mut none = None;
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut none,
                    );
                });
        });
        let rows = colored_row_centers(&ctx, out.shapes, theme.green);
        assert_eq!(rows.len(), 3, "each file row must paint one status chip");
        let click_at = rows[1];

        // Frames 2-3: press and release on the second row.
        let mut out = None;
        let mut pressed_input = raw_input();
        pressed_input.events.push(egui::Event::PointerButton {
            pos: click_at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        let _ = ctx.run(pressed_input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut out,
                    );
                });
        });
        let mut released_input = raw_input();
        released_input.events.push(egui::Event::PointerButton {
            pos: click_at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let _ = ctx.run(released_input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut out,
                    );
                });
        });
        let v = out.expect("clicking a file row must set the viewer state");
        assert_eq!(v.files.len(), 3);
        assert_eq!(v.selected, 1, "the clicked row's file must be preselected");
        assert!(v.pending_call_id.is_none());
    }

    /// Consecutive file operations — reads, listings and writes alike —
    /// share ONE bubble; a non-file tool between them splits the run.
    #[test]
    fn file_ops_share_one_bubble_and_split_on_other_tools() {
        let diff = crate::agent::diff::diff_lines("a\n", "b\n");
        let write = |path: &str| {
            TranscriptEntry::Tool(ToolCard {
                name: "write_file".into(),
                scope: Some(crate::agent::types::Scope::Local),
                path: path.into(),
                status: crate::agent::types::ToolStatus::Applied,
                diff: Some(diff.clone()),
            })
        };
        let read = TranscriptEntry::Tool(ToolCard {
            name: "read_file".into(),
            scope: Some(crate::agent::types::Scope::Local),
            path: "/tmp/x.txt".into(),
            status: crate::agent::types::ToolStatus::Ok,
            diff: None,
        });
        let listing = TranscriptEntry::Tool(ToolCard {
            name: crate::agent::tools::TOOL_LIST_DIR.into(),
            scope: Some(crate::agent::types::Scope::Local),
            path: "/tmp".into(),
            status: crate::agent::types::ToolStatus::Ok,
            diff: None,
        });
        let session_tool = TranscriptEntry::Tool(ToolCard {
            name: crate::agent::tools::TOOL_SWITCH_TAB.into(),
            scope: None,
            path: String::new(),
            status: crate::agent::types::ToolStatus::Ok,
            diff: None,
        });
        let bubbles_of = |entries: Vec<TranscriptEntry>| {
            let agent: AgentRunHandle = Arc::new(Mutex::new(crate::agent::types::AgentRunState {
                entries,
                ..Default::default()
            }));
            let ctx = egui::Context::default();
            let theme = theme();
            let out = ctx.run(raw_input(), |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        draw_transcript(
                            ui,
                            &theme,
                            crate::ui::Language::English,
                            &agent,
                            egui::Id::new("test_composer"),
                            &mut None,
                            &mut None,
                            &mut None,
                        );
                    });
            });
            // Each bubble paints exactly one chrome Rect (its `bubble_frame`
            // fill); count those directly from the shape list — counting
            // tessellated vertices would split a tall quad into two y-bands.
            out.shapes
                .iter()
                .filter_map(|cs| match &cs.shape {
                    egui::Shape::Rect(rect) => Some(rect.fill == theme.bg_secondary),
                    _ => None,
                })
                .filter(|is_bubble| *is_bubble)
                .count()
        };
        assert_eq!(
            bubbles_of(vec![write("/a"), write("/b"), write("/c")]),
            1,
            "three consecutive writes must render as ONE bubble"
        );
        assert_eq!(
            bubbles_of(vec![write("/a"), read, listing, write("/c")]),
            1,
            "reads and listings join the run — all file ops of the turn share ONE bubble"
        );
        assert_eq!(
            bubbles_of(vec![write("/a"), session_tool, write("/c")]),
            3,
            "a non-file tool between file ops must split the run (group + card + group)"
        );
    }

    /// In a mixed run only diff-carrying rows open the viewer: clicking a
    /// read row does nothing, clicking a write row feeds the viewer with
    /// ONLY the diff files (reads contribute no entry), preselecting the
    /// clicked file among them.
    #[test]
    fn mixed_group_clicks_open_the_viewer_only_for_diff_rows() {
        let mk_write = |path: &str| ToolCard {
            name: "write_file".into(),
            scope: Some(crate::agent::types::Scope::Local),
            path: path.into(),
            status: crate::agent::types::ToolStatus::Applied,
            diff: Some(crate::agent::diff::diff_lines("a\n", "b\n")),
        };
        let mk_read = |path: &str| ToolCard {
            name: "read_file".into(),
            scope: Some(crate::agent::types::Scope::Local),
            path: path.into(),
            status: crate::agent::types::ToolStatus::Ok,
            diff: None,
        };
        let cards = [
            mk_read("/r/one.txt"),
            mk_write("/w/two.rs"),
            mk_read("/r/three.txt"),
        ];

        // Frame 1 sizes the panel content; rows are located from frame 2 via
        // their green status chips (Ok/Applied both render green).
        let theme = theme();
        let ctx = egui::Context::default();
        let _ = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let mut none = None;
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut none,
                    );
                });
        });
        let out = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let mut none = None;
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut none,
                    );
                });
        });
        let rows = colored_row_centers(&ctx, out.shapes, theme.green);
        assert_eq!(
            rows.len(),
            3,
            "read rows and write rows alike must paint one status chip"
        );

        // Click the FIRST row (a read) — no viewer may open.
        let click_read = rows[0];
        let mut out = None;
        let mut pressed_input = raw_input();
        pressed_input.events.push(egui::Event::PointerButton {
            pos: click_read,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        let _ = ctx.run(pressed_input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut out,
                    );
                });
        });
        let mut released_input = raw_input();
        released_input.events.push(egui::Event::PointerButton {
            pos: click_read,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let _ = ctx.run(released_input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut out,
                    );
                });
        });
        assert!(
            out.is_none(),
            "clicking a read row must not open the diff viewer"
        );

        // Click the SECOND row (the write) — the viewer opens with only the
        // diff files, the clicked one preselected.
        let click_write = rows[1];
        let mut out = None;
        let mut pressed_input = raw_input();
        pressed_input.events.push(egui::Event::PointerButton {
            pos: click_write,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        let _ = ctx.run(pressed_input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut out,
                    );
                });
        });
        let mut released_input = raw_input();
        released_input.events.push(egui::Event::PointerButton {
            pos: click_write,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let _ = ctx.run(released_input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut out,
                    );
                });
        });
        let v = out.expect("clicking the write row must open the viewer");
        assert_eq!(
            v.files.len(),
            1,
            "reads contribute no entry — the viewer carries only the diff files"
        );
        assert_eq!(v.files[0].path, "/w/two.rs");
        assert_eq!(v.selected, 0);
    }

    /// A reads-only run (no diff anywhere) has no viewer entry points: where
    /// a write run's "Open full diff" footer sits, a click must be inert,
    /// because reads contribute neither the footer nor clickable rows.
    #[test]
    fn reads_only_group_has_no_full_diff_entry() {
        let mk_read = |path: &str| ToolCard {
            name: "read_file".into(),
            scope: Some(crate::agent::types::Scope::Local),
            path: path.into(),
            status: crate::agent::types::ToolStatus::Ok,
            diff: None,
        };
        let mk_listing = |path: &str| ToolCard {
            name: crate::agent::tools::TOOL_LIST_DIR.into(),
            scope: Some(crate::agent::types::Scope::Local),
            path: path.into(),
            status: crate::agent::types::ToolStatus::Ok,
            diff: None,
        };
        let out = click_group_at(vec![mk_read("/r/one.txt"), mk_listing("/tmp")], |r| {
            egui::pos2(r.right() - 25.0, r.bottom() - 18.0)
        });
        assert!(
            out.is_none(),
            "no diff in the run → the footer position must not open the viewer"
        );
    }

    /// The viewer renders as a large, on-screen window even for a big diff.
    #[test]
    fn diff_viewer_renders_large_diff_on_screen() {
        let before: String = (0..2000).map(|i| format!("old {i}\n")).collect();
        let after: String = (0..2000).map(|i| format!("new {i}\n")).collect();
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState::single(
                "/tmp/some/very/long/path/to/a.conf",
                crate::agent::diff::diff_lines(&before, &after),
                None,
            )),
            ..Default::default()
        }));
        let ctx = egui::Context::default();
        let mut rect = None;
        let _ = ctx.run(raw_input(), |ctx| {
            rect = render_diff_viewer(
                ctx,
                &theme(),
                crate::ui::Language::English,
                &chat,
                None,
                composer_id(),
            );
        });
        let _ = ctx.run(raw_input(), |ctx| {
            rect = render_diff_viewer(
                ctx,
                &theme(),
                crate::ui::Language::English,
                &chat,
                None,
                composer_id(),
            );
        });
        // The viewer is a SidePanel now (not an Area): the function returns
        // the panel's visible content rect.
        let rect = rect.expect("the docked diff panel should be rendered");
        assert!(
            rect.right() <= SCREEN_W + EPS && rect.bottom() <= SCREEN_H + EPS,
            "viewer overflows the screen: {rect:?}"
        );
        assert!(
            rect.width() > 400.0 && rect.height() > 300.0,
            "viewer should be a large panel, got {rect:?}"
        );
        // Width policy: the panel fills everything left of the AI drawer —
        // the nav sidebar and the terminal both, and both strips return when
        // the viewer closes (no MIN_TERMINAL_PX reservation). No other
        // panel is shown here, so that is the whole screen.
        assert!(
            rect.width() >= SCREEN_W - EPS,
            "panel must fill the available width, got {rect:?}"
        );
    }

    /// Manual frame-cost probe for the heavy AI surfaces (cargo test --bin
    /// portal probe_frame_times -- --ignored --nocapture). Renders the
    /// 4 000-line diff viewer for a warmup + measured frame count and prints
    /// mean/max per-frame wall time, so per-frame regressions from render-path
    /// changes are visible without a GUI.
    #[test]
    #[ignore]
    fn probe_frame_times_large_diff() {
        let before: String = (0..2000).map(|i| format!("old {i}\n")).collect();
        let after: String = (0..2000).map(|i| format!("new {i}\n")).collect();
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState::single(
                "/tmp/some/very/long/path/to/a.conf",
                crate::agent::diff::diff_lines(&before, &after),
                None,
            )),
            ..Default::default()
        }));
        let ctx = egui::Context::default();
        const WARMUP: usize = 5;
        const FRAMES: usize = 30;
        let mut samples = Vec::with_capacity(FRAMES);
        for frame in 0..(WARMUP + FRAMES) {
            let t = std::time::Instant::now();
            let _ = ctx.run(raw_input(), |ctx| {
                let _ = render_diff_viewer(
                    ctx,
                    &theme(),
                    crate::ui::Language::English,
                    &chat,
                    None,
                    composer_id(),
                );
            });
            let dt = t.elapsed();
            if frame >= WARMUP {
                samples.push(dt);
            }
        }
        let mean = samples.iter().sum::<std::time::Duration>() / samples.len() as u32;
        let max = samples.iter().max().unwrap();
        eprintln!(
            "probe: {FRAMES} frames of the 4000-line diff viewer — mean {mean:?}, max {max:?}"
        );
    }

    /// The viewer covers the whole area left of the AI drawer — the nav
    /// sidebar and the terminal both — and hands both strips back when it
    /// closes (the width is recomputed from the live panel rects every
    /// frame).
    #[test]
    fn diff_panel_covers_nav_and_docks_at_the_drawer() {
        let content = "one\ntwo\n";
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState::single(
                "/tmp/a.conf",
                crate::agent::diff::diff_lines(content, content),
                None,
            )),
            ..Default::default()
        }));
        let theme = theme();
        let ctx = egui::Context::default();

        let mut rect = None;
        for _ in 0..2 {
            let _ = ctx.run(raw_input(), |ctx| {
                // Panel builders are consumed by `show`, so they are
                // constructed per frame like production does.
                egui::SidePanel::left("nav")
                    .exact_width(180.0)
                    .show(ctx, |_| {});
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |_| {});
                rect = render_diff_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    None,
                    composer_id(),
                );
            });
        }
        let rect = rect.expect("the docked diff panel should be rendered");
        // From the screen's very left edge (over the nav strip) to the AI
        // drawer's left edge — no sliver of the covered surfaces stays
        // visible, and nothing pokes under the drawer.
        assert!(
            rect.left() <= EPS,
            "panel must start at the screen's left edge, got {rect:?}"
        );
        assert!(
            (rect.right() - (SCREEN_W - 460.0)).abs() <= EPS,
            "panel must end at the AI drawer's left edge, got {rect:?}"
        );
    }

    /// The chat bubble chrome uses the surface rounding token, keeping the
    /// small chat-tail corner on the bottom-right.
    #[test]
    fn bubble_frame_uses_surface_rounding_with_chat_tail() {
        let r = bubble_frame(egui::Color32::GRAY).rounding;
        assert_eq!(
            r,
            egui::Rounding {
                nw: crate::ui::tokens::RADIUS_SURFACE,
                ne: crate::ui::tokens::RADIUS_SURFACE,
                sw: crate::ui::tokens::RADIUS_SURFACE,
                se: 2.0,
            },
            "bubbles use the surface token; the chat tail stays bottom-right"
        );
    }

    /// The composer's input box is a control, not a surface: it uses the
    /// 6px control rounding token (the old 10px value drifted from every
    /// other input in the app).
    #[test]
    fn composer_input_uses_control_rounding() {
        let ctx = egui::Context::default();
        let theme = theme();
        let composer_id = egui::Id::new("test_composer");
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState::default()));
        let mut composer = String::new();
        let mut shapes = Vec::new();
        for _ in 0..2 {
            let mut do_send = None;
            let mut text = std::mem::take(&mut composer);
            let out = ctx.run(raw_input(), |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        draw_composer(
                            ui,
                            &theme,
                            crate::ui::Language::English,
                            ComposerArgs {
                                chat: &chat,
                                composer_text: &mut text,
                                do_send: &mut do_send,
                                composer_id,
                            },
                        );
                    });
            });
            composer = text;
            shapes = out.shapes;
        }
        let mut round6 = false;
        let mut round10 = false;
        for cs in &shapes {
            if let egui::Shape::Rect(r) = &cs.shape {
                if r.fill == theme.input_bg {
                    if r.rounding == egui::Rounding::same(crate::ui::tokens::RADIUS_CONTROL) {
                        round6 = true;
                    }
                    if r.rounding == egui::Rounding::same(10.0) {
                        round10 = true;
                    }
                }
            }
        }
        assert!(
            round6,
            "the composer input must use the control rounding token"
        );
        assert!(!round10, "the old 10px composer rounding is retired");
    }

    /// The composer's Up/Down recall the sent history, shell-style: Up from
    /// an empty composer steps to the newest sent message, further Ups walk
    /// to older ones (clamping at the oldest), Down walks back and past the
    /// newest restores the live draft. A manual edit while navigating leaves
    /// history mode. Multiline drafts with the caret below the first line do
    /// NOT recall — Up keeps its caret role there.
    #[test]
    fn composer_up_down_recalls_sent_history() {
        let ctx = egui::Context::default();
        let theme = theme();
        let composer_id = egui::Id::new("test_composer");
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            input_history: vec!["first message".into(), "second message".into()],
            ..Default::default()
        }));
        let frame = |ctx: &egui::Context, input: egui::RawInput, composer: &mut String| {
            let mut do_send = None;
            let mut text = std::mem::take(composer);
            let _ = ctx.clone().run(input, |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        draw_composer(
                            ui,
                            &theme,
                            crate::ui::Language::English,
                            ComposerArgs {
                                chat: &chat,
                                composer_text: &mut text,
                                do_send: &mut do_send,
                                composer_id,
                            },
                        );
                    });
            });
            *composer = text;
        };
        let key = |key: egui::Key| -> egui::RawInput {
            let mut input = raw_input();
            input.events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            });
            input
        };

        // Draft state the recall must save and later restore.
        let mut composer = "draft text".to_string();

        // Frame 1-2: locate the composer's edit box and focus it (press +
        // release over its center).
        frame(&ctx, raw_input(), &mut composer);
        let edit_rect = ctx
            .read_response(composer_id)
            .map(|r| r.rect)
            .expect("composer TextEdit should have a stable id");
        let center = edit_rect.center();
        let mut input = raw_input();
        input.events.push(egui::Event::PointerButton {
            pos: center,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        frame(&ctx, input, &mut composer);
        let mut input = raw_input();
        input.events.push(egui::Event::PointerButton {
            pos: center,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        frame(&ctx, input, &mut composer);

        // Up: draft saved, newest history entry recalled.
        frame(&ctx, key(egui::Key::ArrowUp), &mut composer);
        assert_eq!(
            composer, "second message",
            "Up must recall the newest entry"
        );
        {
            let st = chat.lock().unwrap();
            assert_eq!(st.history_draft.as_deref(), Some("draft text"));
            assert_eq!(st.history_pos, Some(1));
        }
        // Up again: one step older. Up at the oldest: clamped.
        frame(&ctx, key(egui::Key::ArrowUp), &mut composer);
        assert_eq!(composer, "first message");
        frame(&ctx, key(egui::Key::ArrowUp), &mut composer);
        assert_eq!(
            composer, "first message",
            "Up must clamp at the oldest entry"
        );
        // Down: back to the newest, then past it: the draft comes back.
        frame(&ctx, key(egui::Key::ArrowDown), &mut composer);
        assert_eq!(composer, "second message");
        frame(&ctx, key(egui::Key::ArrowDown), &mut composer);
        assert_eq!(
            composer, "draft text",
            "Down past the newest must restore the draft"
        );
        {
            let st = chat.lock().unwrap();
            assert_eq!(st.history_pos, None);
        }

        // Editing the recalled text leaves history mode: the next Up saves
        // the EDITED text as the new draft instead of resuming navigation.
        frame(&ctx, key(egui::Key::ArrowUp), &mut composer);
        assert_eq!(composer, "second message");
        composer.push_str(" (edited)");
        frame(&ctx, raw_input(), &mut composer);
        frame(&ctx, key(egui::Key::ArrowUp), &mut composer);
        assert_eq!(
            composer, "second message",
            "Up after an edit must restart recall at the newest"
        );
        {
            let st = chat.lock().unwrap();
            assert_eq!(st.history_draft.as_deref(), Some("second message (edited)"));
        }

        // A multiline draft does not recall when the caret sits below the
        // first line (Up keeps its caret role there).
        composer = "line one\nline two".to_string();
        frame(&ctx, raw_input(), &mut composer);
        // Caret at the end (start of the recall flow parks it there), i.e.
        // on the last line.
        frame(&ctx, key(egui::Key::ArrowUp), &mut composer);
        assert_eq!(
            composer, "line one\nline two",
            "Up on a later line of a multiline draft must move the caret, not recall"
        );
        {
            let st = chat.lock().unwrap();
            assert_eq!(
                st.history_pos, None,
                "no recall may be engaged from a later line"
            );
        }

        // Sending records into the history and closes navigation state.
        {
            let mut st = chat.lock().unwrap();
            st.record_input_history("third message");
            assert_eq!(st.input_history.len(), 3);
            assert_eq!(st.input_history[2], "third message");
            assert_eq!(st.history_pos, None);
            st.record_input_history("third message");
            assert_eq!(
                st.input_history.len(),
                3,
                "consecutive duplicates must collapse"
            );
            st.record_input_history("  ");
            assert_eq!(
                st.input_history.len(),
                3,
                "blank sends must not enter the history"
            );
        }
    }

    /// The takeover covers ONLY the content display area: the real tab bar
    /// and status bar stay visible in their own slots, so the viewer's rect
    /// starts at the tab bar's bottom edge and ends at the status bar's top
    /// edge (it still spans over the nav sidebar to the screen's left edge).
    /// The bottom action strip exists only while linked to a pending approval
    /// — Apply/Reject ride along, Cancel is gone (closing is the header ✕).
    #[test]
    fn diff_viewer_covers_only_the_content_area() {
        let mk_linked = |pending: Option<String>| -> AiChatHandle {
            Arc::new(Mutex::new(AiChatState {
                diff_viewer: Some(DiffViewerState::single(
                    "/tmp/a.conf",
                    crate::agent::diff::diff_lines("one\ntwo\n", "one\ntwo\n"),
                    pending,
                )),
                ..Default::default()
            }))
        };
        let linked_agent: AgentRunHandle =
            Arc::new(Mutex::new(crate::agent::types::AgentRunState {
                pending: Some(crate::agent::types::PendingApproval::File {
                    call_id: "c1".into(),
                    name: "write_file".into(),
                    scope: crate::agent::types::Scope::Local,
                    path: "/tmp/a.conf".into(),
                    before: "a".into(),
                    after: "b".into(),
                    diff: crate::agent::diff::diff_lines("a", "b"),
                }),
                ..Default::default()
            }));
        let theme = theme();
        let ctx = egui::Context::default();
        let tab_bar_h = 40.0;
        let status_bar_h = 24.0;

        // Renders the viewer under the production panel set (tab bar, status
        // bar, nav, drawer) and returns (viewer rect, painted galley texts
        // with their row heights, painted line segments). Two frames: the
        // Area's first pass is an invisible sizing pass with no painted
        // shapes, so the shapes are read from the second.
        let frame = |chat: &AiChatHandle,
                     agent: Option<&AgentRunHandle>|
         -> (egui::Rect, Vec<(String, f32)>, Vec<[egui::Pos2; 2]>) {
            let mut rect = None;
            let mut out = None;
            // Stroke-less, bar-toned frames — the real app's panels carry no
            // default edge strokes (tab_bar_frame sets Stroke::NONE), so the
            // fake panels must not sneak in stroke lines a real build doesn't
            // have: the seams asserted below can only come from the viewer.
            let bar_frame = || egui::Frame {
                fill: theme.bg_secondary,
                inner_margin: egui::Margin::same(0.0),
                stroke: egui::Stroke::NONE,
                ..Default::default()
            };
            for _ in 0..2 {
                out = Some(ctx.run(raw_input(), |ctx| {
                    egui::TopBottomPanel::top("tab_bar")
                        .exact_height(tab_bar_h)
                        .frame(bar_frame())
                        .show(ctx, |_| {});
                    egui::TopBottomPanel::bottom("status_bar")
                        .exact_height(status_bar_h)
                        .frame(bar_frame())
                        .show(ctx, |_| {});
                    egui::SidePanel::left("nav")
                        .exact_width(180.0)
                        .frame(bar_frame())
                        .show(ctx, |_| {});
                    egui::SidePanel::right("drawer")
                        .exact_width(460.0)
                        .frame(bar_frame())
                        .show(ctx, |_| {});
                    rect = render_diff_viewer(
                        ctx,
                        &theme,
                        crate::ui::Language::English,
                        chat,
                        agent,
                        composer_id(),
                    );
                }));
            }
            let mut texts = Vec::new();
            let mut segs = Vec::new();
            for clipped in out.expect("frames ran").shapes {
                match clipped.shape {
                    egui::epaint::Shape::Text(t) => {
                        if !t.galley.text().trim().is_empty() {
                            texts.push((t.galley.text().to_owned(), t.galley.size().y));
                        }
                    }
                    egui::epaint::Shape::LineSegment { points, .. } => segs.push(points),
                    _ => {}
                }
            }
            (
                rect.expect("the docked diff panel should be rendered"),
                texts,
                segs,
            )
        };

        // Linked: the rect hugs the content display area exactly — no sliver
        // of the tab bar or the status bar is covered — and the action strip
        // offers Apply/Reject, never Cancel.
        let chat = mk_linked(Some("c1".into()));
        let (rect, texts, segs) = frame(&chat, Some(&linked_agent));
        assert!(
            (rect.top() - tab_bar_h).abs() <= EPS,
            "viewer must start at the tab bar's bottom edge, got {rect:?}"
        );
        assert!(
            (rect.bottom() - (SCREEN_H - status_bar_h)).abs() <= EPS,
            "viewer must end at the status bar's top edge, got {rect:?}"
        );
        assert!(
            rect.left() <= EPS,
            "viewer still covers the nav strip: {rect:?}"
        );
        assert!(
            (rect.right() - (SCREEN_W - 460.0)).abs() <= EPS,
            "viewer must end at the AI drawer's left edge, got {rect:?}"
        );
        assert!(
            texts.iter().any(|(t, _)| t == "Apply") && texts.iter().any(|(t, _)| t == "Reject"),
            "linked viewer must offer Apply/Reject, got {texts:?}"
        );
        assert!(
            !texts.iter().any(|(t, _)| t == "Cancel"),
            "the bottom Cancel button must be gone — closing is the header ✕"
        );
        // The header is quiet chrome: the title renders below the old
        // FONT_BASE height (which measured 15 here) and the file info line
        // stays smaller than the title.
        let title_h = texts
            .iter()
            .find(|(t, _)| t == "Changes")
            .map(|(_, h)| *h)
            .unwrap_or_else(|| panic!("the viewer title is missing, texts: {texts:?}"));
        let path_h = texts
            .iter()
            .find(|(t, _)| t == "/tmp/a.conf")
            .map(|(_, h)| *h)
            .unwrap_or_else(|| panic!("the header path label is missing, texts: {texts:?}"));
        assert!(
            title_h < 15.0,
            "the viewer title must render below the old FONT_BASE height, got {title_h}"
        );
        assert!(
            path_h < title_h,
            "header file info must render smaller than the title, path {path_h} vs title {title_h}"
        );
        // The viewer's surfaces share the bars' tone (list column, header and
        // footer are all the secondary fill), so without seams the takeover
        // would melt into the tab bar above and the status bar below — the
        // list column needs its boundary against the nav too. egui's panels
        // themselves paint dim full-screen edge hairlines (show_separator_line
        // defaults on), so only accept a segment that spans exactly the
        // viewer's width — that can only be ours.
        let edge_seam = |y: f32| -> bool {
            segs.iter().any(|[a, b]| {
                (a.y - y).abs() <= EPS
                    && (b.y - y).abs() <= EPS
                    && (a.x - rect.left()).abs() <= EPS
                    && (b.x - rect.right()).abs() <= EPS
            })
        };
        assert!(
            edge_seam(rect.top()),
            "viewer needs a separating seam against the tab bar above, segs: {segs:?}"
        );
        assert!(
            edge_seam(rect.bottom()),
            "viewer needs a separating seam against the status bar below, segs: {segs:?}"
        );

        // Unlinked (browsing a historical diff): no action strip at all.
        let chat = mk_linked(None);
        let (_, texts, _) = frame(&chat, None);
        assert!(
            !texts
                .iter()
                .any(|(t, _)| t == "Apply" || t == "Reject" || t == "Cancel"),
            "unlinked viewer must not render an action strip, got {texts:?}"
        );
    }

    /// The viewer's diff lines join the drawer-wide selection capture: a drag
    /// across two lines snapshots the composed text (one span per line, joined
    /// with newlines, diff prefixes included) — the snapshot the right-click
    /// menu's send-to-AI / copy items act on. Mirrors render_ai_drawer's
    /// bracket: begin_frame → render (transcript + viewer) → end_frame.
    #[test]
    fn diff_lines_join_the_selection_capture() {
        let mk = |content: &str| crate::agent::diff::diff_lines(content, content);
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState::single(
                "/tmp/a.conf",
                mk("alpha\nbeta\n"),
                None,
            )),
            ..Default::default()
        }));
        let theme = theme();
        let ctx = egui::Context::default();

        // One frame of the viewer under the production capture bracket.
        // Returns the screen positions of the rendered diff-line galleys.
        let frame = |input: egui::RawInput| -> Vec<(String, egui::Pos2)> {
            let mut texts = Vec::new();
            let out = ctx.clone().run(input, |ctx| {
                crate::ui::views::ai_markdown::SelectionCapture::begin_frame(ctx);
                let _ = render_diff_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    None,
                    composer_id(),
                );
                crate::ui::views::ai_markdown::SelectionCapture::end_frame(ctx);
            });
            for clipped in out.shapes {
                if let egui::epaint::Shape::Text(t) = clipped.shape {
                    let txt = t.galley.text().to_owned();
                    if txt.trim() == "alpha" || txt.trim() == "beta" {
                        texts.push((txt, t.pos));
                    }
                }
            }
            texts
        };

        // Frame 1 is the invisible Area sizing pass; shapes arrive on frame 2.
        let _ = frame(raw_input());
        let texts = frame(raw_input());
        let alpha = texts
            .iter()
            .find(|(t, _)| t.trim() == "alpha")
            .map(|(_, p)| *p)
            .expect("the alpha line must render");
        let beta = texts
            .iter()
            .find(|(t, _)| t.trim() == "beta")
            .map(|(_, p)| *p)
            .expect("the beta line must render");

        // Press on the first glyph of "alpha", drag onto "beta", release.
        let mut input = raw_input();
        input.events.push(egui::Event::PointerButton {
            pos: alpha + egui::vec2(2.0, 2.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        });
        frame(input);
        let mut input = raw_input();
        input
            .events
            .push(egui::Event::PointerMoved(beta + egui::vec2(60.0, 2.0)));
        frame(input);
        let mut input = raw_input();
        input.events.push(egui::Event::PointerButton {
            pos: beta + egui::vec2(60.0, 2.0),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        });
        frame(input);

        let snap = crate::ui::views::ai_markdown::SelectionCapture::snapshot(&ctx)
            .expect("the drag across two diff lines must capture a selection");
        assert_eq!(
            snap, " alpha\n beta",
            "diff lines compose with newline joins, prefixes included"
        );
        crate::ui::views::ai_markdown::SelectionCapture::consume(&ctx);
    }

    /// The list column takes the nav sidebar's exact width: the sidebar
    /// formula measures the SCREEN (1600px → clamped 200), not the viewer
    /// panel — a panel-relative measure would render the list at ~159 on a
    /// 1140px viewer, visibly narrower than the sidebar it replaces.
    #[test]
    fn list_column_matches_the_nav_sidebar_width() {
        let mk = |content: &str| crate::agent::diff::diff_lines(content, content);
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState::single("/tmp/a.conf", mk("a\nb\n"), None)),
            ..Default::default()
        }));
        let theme = theme();
        let ctx = egui::Context::default();
        let mut input = raw_input();
        input.screen_rect = Some(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(1600.0, 800.0),
        ));
        // The nav sidebar at this width (the formula nav_panel.rs uses).
        let nav_w = (1600.0_f32 * 0.14).clamp(150.0, 200.0);

        let mut segs = Vec::new();
        // Stroke-less bar-toned frames (as the real app's panels render) AND
        // suppressed edge hairlines — otherwise the fake panels' default
        // frame strokes at the same x would impersonate the viewer's
        // list/body seam.
        let bar_frame = || egui::Frame {
            fill: theme.bg_secondary,
            inner_margin: egui::Margin::same(0.0),
            stroke: egui::Stroke::NONE,
            ..Default::default()
        };
        for _ in 0..2 {
            let out = ctx.run(input.clone(), |ctx| {
                egui::TopBottomPanel::top("tab_bar")
                    .exact_height(40.0)
                    .frame(bar_frame())
                    .show_separator_line(false)
                    .show(ctx, |_| {});
                egui::TopBottomPanel::bottom("status_bar")
                    .exact_height(24.0)
                    .frame(bar_frame())
                    .show_separator_line(false)
                    .show(ctx, |_| {});
                egui::SidePanel::left("nav")
                    .exact_width(nav_w)
                    .frame(bar_frame())
                    .show_separator_line(false)
                    .show(ctx, |_| {});
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .frame(bar_frame())
                    .show_separator_line(false)
                    .show(ctx, |_| {});
                let _ = render_diff_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    None,
                    composer_id(),
                );
            });
            for clipped in out.shapes {
                if let egui::epaint::Shape::LineSegment { points, .. } = clipped.shape {
                    segs.push(points);
                }
            }
        }
        // The list/body seam must sit exactly at the sidebar width. The fake
        // panels' own edge hairlines sit at half-pixel offsets (egui rounds
        // them −1.0px, e.g. 199.5 for a 200px nav), so a tight 0.25 tolerance
        // accepts only the viewer's seam, which lands exactly on nav_w.
        assert!(
            segs.iter()
                .any(|[a, b]| a.x == b.x && (a.x - nav_w).abs() < 0.25 && a.y < 800.0 && b.y > 0.0),
            "the list/body seam must sit at the nav sidebar's width {nav_w}, segs: {segs:?}"
        );
    }

    /// The diff row highlight bands must stay inside the body pane: the
    /// scroll content's clip rect is padded with the visuals'
    /// clip_rect_margin on every side, so measuring the bands against it
    /// bleeds them ~3px past the pane's right edge onto the drawer side.
    #[test]
    fn diff_row_tint_stays_inside_the_body() {
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState::single(
                "/tmp/a.conf",
                // Identical sides would diff to all-context lines; a real
                // addition is what paints the band this test pins.
                crate::agent::diff::diff_lines("one\n", "one\ntwo\n"),
                None,
            )),
            ..Default::default()
        }));
        let theme = theme();
        let ctx = egui::Context::default();
        // The band color render_diff_gutter paints for added lines.
        let band = egui::Color32::from_rgba_unmultiplied(
            theme.green.r(),
            theme.green.g(),
            theme.green.b(),
            26,
        );

        let mut out = None;
        // The viewer is an Area, and egui Areas fade in — with a time-less
        // RawInput the fade animation never advances and every shape's alpha
        // stays stuck at half, so step real time across the frames.
        for i in 0..10 {
            let mut input = raw_input();
            input.time = Some(i as f64 * 0.1);
            out = Some(ctx.run(input, |ctx| {
                egui::TopBottomPanel::top("tab_bar")
                    .exact_height(40.0)
                    .show(ctx, |_| {});
                egui::TopBottomPanel::bottom("status_bar")
                    .exact_height(24.0)
                    .show(ctx, |_| {});
                egui::SidePanel::left("nav")
                    .exact_width(180.0)
                    .show(ctx, |_| {});
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |_| {});
                let _ = render_diff_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    None,
                    composer_id(),
                );
            }));
        }
        let viewer_right = SCREEN_W - 460.0;
        let mut bands = 0;
        for clipped in out.expect("frames ran").shapes {
            if let egui::epaint::Shape::Rect(r) = clipped.shape {
                if r.fill == band {
                    bands += 1;
                    assert!(
                        r.rect.right() <= viewer_right + EPS,
                        "an added-line band sticks out of the body pane: right edge {} vs limit {viewer_right}",
                        r.rect.right()
                    );
                }
            }
        }
        assert!(
            bands > 0,
            "no added-line bands found — harness premise broken"
        );
    }

    /// The list column must behave like the surface it stands in for: rows
    /// start below the nav sidebar's 32px head inset, each row is two-line
    /// (file NAME on the first line, change stats right-aligned below it),
    /// and a name too long is middle-truncated to the column width instead
    /// of pushing past the edge (painter text neither wraps nor clips).
    #[test]
    fn diff_viewer_list_fits_the_sidebar_slot() {
        let long = format!(
            "/Users/demo/work/{}",
            "an-extremely-long-file-name-that-will-not-fit-the-list-column.rs"
        );
        let mk = |content: &str| crate::agent::diff::diff_lines(content, content);
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState {
                files: vec![
                    DiffViewerFile {
                        path: long,
                        diff: Arc::new(mk("a\nb\n")),
                    },
                    DiffViewerFile {
                        path: "/tmp/two.rs".into(),
                        diff: Arc::new(mk("c\n")),
                    },
                ],
                selected: 0,
                pending_call_id: None,
            }),
            ..Default::default()
        }));
        let theme = theme();
        let ctx = egui::Context::default();

        // No outboard panels: the viewer takes the whole 1000px screen, so
        // the list column is the sidebar slot (clamp(1000*0.14, 150, 200)).
        let list_right = (SCREEN_W * 0.14).clamp(150.0, 200.0);
        let mut shapes = Vec::new();
        let mut row0 = None;
        for _ in 0..2 {
            let out = ctx.run(raw_input(), |ctx| {
                let _ = render_diff_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    None,
                    composer_id(),
                );
            });
            shapes = out.shapes;
            row0 = ctx
                .read_response(egui::Id::new("ai_diff_viewer_file_row").with(0))
                .map(|r| r.rect);
        }
        // Top inset: the first row clears the nav sidebar's 32px head margin.
        let row0 = row0.expect("the file list must render");
        assert!(
            row0.top() >= 32.0 - EPS,
            "first row must start below the sidebar's 32px head inset, got {row0:?}"
        );
        // Width + name-only: every text galley that starts inside the list
        // column must be a bare file name (no separators) and must end
        // inside the column.
        for clipped in &shapes {
            if let egui::epaint::Shape::Text(t) = &clipped.shape {
                let r = egui::Rect::from_min_size(t.pos, t.galley.size());
                if !t.galley.text().is_empty() && r.left() < list_right {
                    assert!(
                        !t.galley.text().contains('/'),
                        "the list shows file names only, got {:?}",
                        t.galley.text()
                    );
                    assert!(
                        r.right() <= list_right + EPS,
                        "list text {:?} overflows the column: right edge {}, limit {list_right}",
                        t.galley.text(),
                        r.right()
                    );
                }
            }
        }
        // Two-line row: the name rides the first line, the stats a second
        // line below it — not squeezed onto one baseline.
        let in_row: Vec<(String, egui::Rect)> = shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::epaint::Shape::Text(t) if !t.galley.text().is_empty() => {
                    let r = egui::Rect::from_min_size(t.pos, t.galley.size());
                    (r.left() >= row0.left()
                        && r.top() >= row0.top()
                        && r.bottom() <= row0.bottom() + EPS)
                        .then(|| (t.galley.text().to_owned(), r))
                }
                _ => None,
            })
            .collect();
        let name_r = in_row
            .iter()
            .find(|(t, _)| !t.starts_with('+'))
            .map(|(_, r)| *r)
            .unwrap_or_else(|| panic!("row name text missing, texts in row: {in_row:?}"));
        let stats_r = in_row
            .iter()
            .find(|(t, _)| t.starts_with('+') && t.contains('−'))
            .map(|(_, r)| *r)
            .unwrap_or_else(|| panic!("row stats text missing, texts in row: {in_row:?}"));
        assert!(
            stats_r.top() >= name_r.bottom() - EPS,
            "stats must ride a second line below the name, name {name_r:?} stats {stats_r:?}"
        );
    }

    /// The viewer's left column lists every file; clicking a row switches
    /// the selection (the right column then renders that file's diff).
    #[test]
    fn viewer_lists_files_and_switches_on_click() {
        let mk = |content: &str| crate::agent::diff::diff_lines(content, content);
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState {
                files: vec![
                    DiffViewerFile {
                        path: "/tmp/one.rs".into(),
                        diff: Arc::new(mk("one\n")),
                    },
                    DiffViewerFile {
                        path: "/tmp/two.rs".into(),
                        diff: Arc::new(mk("two\n")),
                    },
                    DiffViewerFile {
                        path: "/tmp/three.rs".into(),
                        diff: Arc::new(mk("three\n")),
                    },
                ],
                selected: 0,
                pending_call_id: None,
            }),
            ..Default::default()
        }));
        let theme = theme();
        let ctx = egui::Context::default();

        // Each list row carries a stable id, so the test queries its rect
        // directly (`read_response`) instead of guessing layout geometry.
        // Frame 1 is the window's invisible sizing pass — rects may still
        // shift on the first real pass, so read them only after frame 2.
        let _ = ctx.run(raw_input(), |ctx| {
            let _ = render_diff_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                None,
                composer_id(),
            );
        });
        let _ = ctx.run(raw_input(), |ctx| {
            let _ = render_diff_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                None,
                composer_id(),
            );
        });
        for idx in 0..3 {
            assert!(
                ctx.read_response(egui::Id::new("ai_diff_viewer_file_row").with(idx))
                    .is_some(),
                "the file list must render one row per file (row {idx} missing)"
            );
        }
        let click_at = ctx
            .read_response(egui::Id::new("ai_diff_viewer_file_row").with(2))
            .expect("third file row must exist")
            .rect
            .center();

        // Frames 2-3: press and release the third row.
        let mut pressed_input = raw_input();
        pressed_input.events.push(egui::Event::PointerButton {
            pos: click_at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        let _ = ctx.run(pressed_input, |ctx| {
            let _ = render_diff_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                None,
                composer_id(),
            );
        });
        let mut released_input = raw_input();
        released_input.events.push(egui::Event::PointerButton {
            pos: click_at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let _ = ctx.run(released_input, |ctx| {
            let _ = render_diff_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                None,
                composer_id(),
            );
        });
        let sel = chat
            .lock()
            .unwrap()
            .diff_viewer
            .as_ref()
            .expect("viewer must stay open")
            .selected;
        assert_eq!(sel, 2, "clicking a list row must switch the selection");
        let state = chat.lock().unwrap().diff_viewer.clone().unwrap();
        assert_eq!(
            state.files[state.selected.min(state.files.len() - 1)].path,
            "/tmp/three.rs"
        );
    }

    /// Apply/Reject in the viewer appear ONLY while it is linked to the
    /// still-pending approval with the same call id — never for browsed
    /// historical diffs, mismatched ids, or no pending approval.
    #[test]
    fn viewer_links_only_to_the_matching_pending_approval() {
        let agent: AgentRunHandle = Arc::new(Mutex::new(crate::agent::types::AgentRunState {
            pending: Some(crate::agent::types::PendingApproval::File {
                call_id: "c1".into(),
                name: "write_file".into(),
                scope: crate::agent::types::Scope::Local,
                path: "/tmp/a.conf".into(),
                before: "a".into(),
                after: "b".into(),
                diff: crate::agent::diff::diff_lines("a", "b"),
            }),
            ..Default::default()
        }));
        assert!(viewer_linked(Some(&agent), &Some("c1".into())));
        assert!(!viewer_linked(Some(&agent), &Some("other".into())));
        assert!(!viewer_linked(Some(&agent), &None));
        assert!(!viewer_linked(None, &Some("c1".into())));
    }

    /// Click the center of the headlessly rendered mode switch's Agent
    /// segment and report the returned click flags (chat, agent).
    fn click_mode_segment(agent_mode: bool, enabled: bool) -> (bool, bool) {
        let lang = crate::ui::Language::English;
        let theme = theme();
        let salt = egui::Id::new("test_mode_switch");
        let agent_seg_id = salt.with("agent");
        let draw = |ui: &mut egui::Ui| mode_switch(ui, &theme, lang, agent_mode, enabled, salt);

        // Frame 1: locate the agent segment's screen rect via its registered
        // interact id.
        let ctx = egui::Context::default();
        let mut center = egui::pos2(0.0, 0.0);
        let _ = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let _ = draw(ui);
                    center = ctx
                        .read_response(agent_seg_id)
                        .expect("agent segment registered")
                        .rect
                        .center();
                });
        });

        // Frame 2: press, frame 3: release — a clean click.
        let mut pressed_input = raw_input();
        pressed_input.events.push(egui::Event::PointerButton {
            pos: center,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        let _ = ctx.run(pressed_input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let _ = draw(ui);
                });
        });
        let mut released_input = raw_input();
        released_input.events.push(egui::Event::PointerButton {
            pos: center,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let mut clicked = (false, false);
        let _ = ctx.run(released_input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    clicked = draw(ui);
                });
        });
        clicked
    }

    /// Mode-switch interlock at the widget level: the header passes
    /// `enabled = !running` to the switch. A click on the locked (run in
    /// flight) segment must not register — so a synthesized click cannot
    /// flip the mode mid-turn — while the identical click on the idle
    /// segment does.
    #[test]
    fn mode_seg_button_ignores_clicks_while_locked() {
        assert_eq!(
            click_mode_segment(false, false),
            (false, false),
            "locked (running) segment must swallow the click"
        );
        assert!(
            click_mode_segment(false, true).1,
            "idle segment must accept the click"
        );
    }

    /// On the first painted frame (no stored animation state) the thumb
    /// snaps to its target side: it must cover the SELECTED segment, never
    /// straddle the switch's midline toward the other one.
    #[test]
    fn mode_switch_thumb_starts_on_the_selected_side() {
        for (agent_mode, expect_right) in [(false, false), (true, true)] {
            let lang = crate::ui::Language::English;
            let theme = theme();
            let salt = egui::Id::new("test_mode_switch_geo");
            let ctx = egui::Context::default();
            let out = ctx.run(raw_input(), |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        let _ = mode_switch(ui, &theme, lang, agent_mode, true, salt);
                    });
            });

            // Segment rects registered by the widget's interact calls.
            let chat_c = ctx
                .read_response(salt.with("chat"))
                .expect("chat segment registered")
                .rect
                .center()
                .x;
            let agent_c = ctx
                .read_response(salt.with("agent"))
                .expect("agent segment registered")
                .rect
                .center()
                .x;

            // The thumb is the switch's accent-filled rect (nothing else in
            // this isolated surface paints that fill).
            let mut accent: Option<egui::Rect> = None;
            for clipped in &out.shapes {
                if let egui::Shape::Rect(r) = &clipped.shape {
                    if r.fill == theme.accent {
                        accent = Some(r.rect);
                    }
                }
            }
            let thumb = accent.expect("the thumb must be painted");
            let mid = (chat_c + agent_c) / 2.0;
            assert_eq!(
                thumb.center().x > mid,
                expect_right,
                "thumb must start on the selected side (agent_mode={agent_mode})",
            );
        }
    }

    /// Session-tool cards carry no scope badge (scope = None) and show the
    /// compact target label instead of a path. They must render real content
    /// without panicking.
    #[test]
    fn session_tool_card_renders_without_scope_badge() {
        let card = ToolCard {
            name: "run_command".into(),
            scope: None,
            path: "tab 1 · session 2 (local)".into(),
            status: crate::agent::types::ToolStatus::Ok,
            diff: None,
        };
        let ctx = egui::Context::default();
        let mut h = 0.0f32;
        let _ = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    h = draw_tool_card(ui, &theme(), crate::ui::Language::English, &card).height();
                });
        });
        assert!(h > 0.0, "session tool card should render content");
    }

    /// Tool cards must sit in the same bubble chrome as assistant replies:
    /// identical left inset (PAD + shared `bubble_frame`) so the transcript
    /// reads as one bubble style whose content merely differs.
    #[test]
    fn tool_card_shares_the_bubble_chrome_with_assistant_replies() {
        let leftmost_of = |render: &dyn Fn(&mut egui::Ui)| {
            let ctx = egui::Context::default();
            let mut xmin = f32::INFINITY;
            let out = ctx.run(raw_input(), |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| render(ui));
            });
            for prim in ctx.tessellate(out.shapes, 1.0) {
                if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                    for v in &mesh.vertices {
                        xmin = xmin.min(v.pos.x);
                    }
                }
            }
            xmin
        };
        let bubble_x = leftmost_of(&|ui| {
            draw_bubble(
                ui,
                "hello world",
                false,
                &theme(),
                crate::ui::Language::English,
                egui::Id::new("test_composer"),
                &mut None,
                &mut None,
            );
        });
        let card_x = leftmost_of(&|ui| {
            draw_tool_card(
                ui,
                &theme(),
                crate::ui::Language::English,
                &ToolCard {
                    name: "write_file".into(),
                    scope: Some(crate::agent::types::Scope::Local),
                    path: "/tmp/a.conf".into(),
                    status: crate::agent::types::ToolStatus::Applied,
                    diff: None,
                },
            );
        });
        assert!(
            (bubble_x - card_x).abs() <= EPS,
            "tool card left inset {card_x} must match the assistant bubble's {bubble_x}"
        );
        assert!(
            card_x >= PAD - EPS,
            "card must not sit flush at the drawer edge (was x=0 before the fix)"
        );
    }

    /// The diff box spans the container's full width even for short diff
    /// lines — a shrink-wrapped box floating inside the full-width bubble
    /// read as a strip of dead blank space on the right (the write_file
    /// complaint).
    #[test]
    fn diff_box_spans_the_available_width() {
        let ctx = egui::Context::default();
        let mut box_w = 0.0f32;
        let mut avail = 0.0f32;
        let diff = crate::agent::diff::diff_lines("a\n", "a\nB\n");
        let _ = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    egui::Frame::none()
                        .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                        .show(ui, |ui| {
                            avail = ui.available_width();
                            let r = render_diff_lines(
                                ui,
                                &theme(),
                                crate::ui::Language::English,
                                &diff,
                                APPROVAL_DIFF_MAX,
                                200.0,
                            );
                            box_w = r.width();
                        });
                });
        });
        assert!(
            (box_w - avail).abs() <= 2.0,
            "diff box ({box_w}px) should span the container width ({avail}px)"
        );
        assert!(
            box_w > 200.0,
            "box must not shrink-wrap to the short content width"
        );
    }

    /// The agent transcript renders every entry kind (user, tool, assistant),
    /// the streaming buffer, a waiting-approval hint and an error — without
    /// panicking, and producing real content height.
    #[test]
    fn agent_transcript_renders_all_entry_kinds() {
        let agent: AgentRunHandle = Arc::new(Mutex::new(crate::agent::types::AgentRunState {
            entries: vec![
                TranscriptEntry::User {
                    text: "rename the config keys".into(),
                },
                TranscriptEntry::Tool(ToolCard {
                    name: "read_file".into(),
                    scope: Some(crate::agent::types::Scope::Remote),
                    path: "/srv/app.conf".into(),
                    status: crate::agent::types::ToolStatus::Ok,
                    diff: None,
                }),
                TranscriptEntry::Assistant {
                    text: "Done. Here is what changed.".into(),
                },
            ],
            streaming_text: Some("working…".into()),
            status: crate::agent::types::RunStatus::Streaming,
            error: Some("no_api_key".into()),
            ..Default::default()
        }));
        let ctx = egui::Context::default();
        let mut h = 0.0f32;
        let _ = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let mut run_wanted = None;
                    let mut composer_wanted = None;
                    draw_transcript(
                        ui,
                        &theme(),
                        crate::ui::Language::English,
                        &agent,
                        egui::Id::new("test_composer"),
                        &mut run_wanted,
                        &mut composer_wanted,
                        &mut None,
                    );
                    h = ui.min_rect().height();
                });
        });
        assert!(h > 150.0, "transcript rendered too small ({h}px)");
    }

    // ── TEMPORARY visual-review helper (delete after use) ──────────────────
    // Renders the docked diff panel exactly as production shows it (AI drawer
    // open beside it), rasterizes the tessellation with a minimal software
    // rasterizer, and dumps a PNG for eyeballing.
    #[test]
    #[ignore = "manual: cargo test --bins portal dump_diff_panel -- --ignored"]
    fn dump_diff_panel_screenshot() {
        use std::collections::HashMap;

        const W: usize = 1400;
        const H: usize = 900;

        let before = "fn main() {\n    let x = compute(1);\n    let y = compute(x);\n    println!(\"{y}\");\n}\n\nstruct Config {\n    name: String,\n    retries: u32,\n}\n\nimpl Config {\n    fn load() -> Self {\n        Self { name: String::new(), retries: 3 }\n    }\n}\n";
        let after = "fn main() {\n    let x = compute(1);\n    let y = compute(x)?;\n    println!(\"{y}\");\n    tracing::info!(\"done\");\n}\n\nstruct Config {\n    name: String,\n    retries: u32,\n    timeout_ms: u64,\n}\n\nimpl Config {\n    fn load(path: &str) -> Self {\n        Self { name: path.into(), retries: 3 }\n    }\n}\n";
        let d0 = crate::agent::diff::diff_lines(before, after);
        let d1 = crate::agent::diff::diff_lines(
            "services:\n  web:\n    image: nginx\n",
            "services:\n  web:\n    image: nginx:1.27\n    restart: unless-stopped\n",
        );
        let d2 = crate::agent::diff::diff_lines(
            "# readme\n\nhello\n",
            "# readme\n\nhello world\n\ngoodbye\n",
        );
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState {
                files: vec![
                    DiffViewerFile {
                        path: "/Users/demo/work/portal/src/main.rs".into(),
                        diff: Arc::new(d0),
                    },
                    DiffViewerFile {
                        path: "/Users/demo/work/portal/deploy/docker-compose.yml".into(),
                        diff: Arc::new(d1),
                    },
                    DiffViewerFile {
                        path: "/Users/demo/work/portal/README.md".into(),
                        diff: Arc::new(d2),
                    },
                ],
                selected: 0,
                pending_call_id: None,
            }),
            ..Default::default()
        }));

        let theme = theme();
        let ctx = egui::Context::default();
        let mut textures: HashMap<egui::TextureId, (usize, usize, Vec<egui::Color32>)> =
            HashMap::new();
        let mut out = None;
        for frame in 0..3 {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(W as f32, H as f32),
                )),
                ..Default::default()
            };
            input.time = Some(frame as f64 * 0.1);
            let o = ctx.run(input, |ctx| {
                // Mimic production: the nav sidebar and the AI drawer claim
                // the outboard strips; the diff panel fills everything left
                // of the drawer, nav included.
                egui::SidePanel::left("nav")
                    .exact_width(180.0)
                    .show(ctx, |_| {});
                egui::SidePanel::right("ai_drawer")
                    .exact_width(460.0)
                    .resizable(false)
                    .show(ctx, |_| {});
                let _ = render_diff_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    None,
                    composer_id(),
                );
            });
            for (id, delta) in &o.textures_delta.set {
                let (w, h, px) = match &delta.image {
                    egui::ImageData::Color(c) => (c.size[0], c.size[1], c.pixels.clone()),
                    egui::ImageData::Font(f) => (
                        f.size[0],
                        f.size[1],
                        f.pixels
                            .iter()
                            .map(|&a| egui::Color32::from_white_alpha((a * 255.0).round() as u8))
                            .collect(),
                    ),
                };
                if let Some([ox, oy]) = delta.pos {
                    // Patch in place (partial update).
                    if let Some((tw, _th, tex_px)) = textures.get_mut(id) {
                        for y in 0..h {
                            for x in 0..w {
                                let dst = (oy + y) * *tw + ox + x;
                                if dst < tex_px.len() {
                                    tex_px[dst] = px[y * w + x];
                                }
                            }
                        }
                        continue;
                    }
                }
                textures.insert(*id, (w, h, px));
            }
            out = Some(o);
        }
        let out = out.expect("frames ran");
        let prims = ctx.tessellate(out.shapes, out.pixels_per_point);

        // Minimal software rasterizer: barycentric, nearest texture sampling,
        // alpha-over onto an opaque background. No AA — good enough to judge
        // layout and colors.
        let mut buf = vec![egui::Color32::from_rgb(255, 0, 255); W * H];
        for prim in &prims {
            let egui::epaint::Primitive::Mesh(mesh) = &prim.primitive else {
                continue;
            };
            let clip = &prim.clip_rect;
            let tex = textures.get(&mesh.texture_id);
            for tri in mesh.indices.chunks_exact(3) {
                let va = mesh.vertices[tri[0] as usize];
                let vb = mesh.vertices[tri[1] as usize];
                let vc = mesh.vertices[tri[2] as usize];
                let min_x = va.pos.x.min(vb.pos.x).min(vc.pos.x).floor().max(0.0) as usize;
                let min_y = va.pos.y.min(vb.pos.y).min(vc.pos.y).floor().max(0.0) as usize;
                let max_x = (va.pos.x.max(vb.pos.x).max(vc.pos.x).ceil() + 1.0) as usize;
                let max_y = (va.pos.y.max(vb.pos.y).max(vc.pos.y).ceil() + 1.0) as usize;
                let area = (vb.pos.y - vc.pos.y) * (va.pos.x - vc.pos.x)
                    + (vc.pos.x - vb.pos.x) * (va.pos.y - vc.pos.y);
                if area.abs() < 1e-9 {
                    continue;
                }
                for y in min_y..max_y.min(H) {
                    for x in min_x..max_x.min(W) {
                        let px = (x as f32 + 0.5, y as f32 + 0.5);
                        if px.0 < clip.left() || px.0 > clip.right() {
                            continue;
                        }
                        if px.1 < clip.top() || px.1 > clip.bottom() {
                            continue;
                        }
                        let w0 = ((vb.pos.y - vc.pos.y) * (px.0 - vc.pos.x)
                            + (vc.pos.x - vb.pos.x) * (px.1 - vc.pos.y))
                            / area;
                        let w1 = ((vc.pos.y - va.pos.y) * (px.0 - va.pos.x)
                            + (va.pos.x - vc.pos.x) * (px.1 - va.pos.y))
                            / area;
                        let w2 = 1.0 - w0 - w1;
                        if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                            continue;
                        }
                        // egui vertex colors are PREMULTIPLIED; image pixels
                        // are straight. Convert the texture sample to
                        // premultiplied, modulate by the vertex color, then
                        // premultiplied-over onto the (opaque) buffer.
                        let (tr, tg, tb, ta) = if let Some((tw, th, tpx)) = tex {
                            let u = (va.uv.x * w0 + vb.uv.x * w1 + vc.uv.x * w2) as usize;
                            let v = (va.uv.y * w0 + vb.uv.y * w1 + vc.uv.y * w2) as usize;
                            let ti = (v.min(th - 1)) * tw + u.min(tw - 1);
                            let t = tpx[ti.min(tpx.len() - 1)];
                            (t.r(), t.g(), t.b(), t.a())
                        } else {
                            (255, 255, 255, 255)
                        };
                        let vc_r = va.color.r() as f32 * w0
                            + vb.color.r() as f32 * w1
                            + vc.color.r() as f32 * w2;
                        let vc_g = va.color.g() as f32 * w0
                            + vb.color.g() as f32 * w1
                            + vc.color.g() as f32 * w2;
                        let vc_b = va.color.b() as f32 * w0
                            + vb.color.b() as f32 * w1
                            + vc.color.b() as f32 * w2;
                        let vc_a = va.color.a() as f32 * w0
                            + vb.color.a() as f32 * w1
                            + vc.color.a() as f32 * w2;
                        // straight tex * premult vertex → premultiplied source.
                        let sr = tr as f32 * (vc_r / 255.0);
                        let sg = tg as f32 * (vc_g / 255.0);
                        let sb = tb as f32 * (vc_b / 255.0);
                        let sa = ta as f32 * (vc_a / 255.0);
                        let dst = y * W + x;
                        let d = buf[dst];
                        let inv = (255.0 - sa) / 255.0;
                        let mix = |dc: u8, sc: f32| -> u8 {
                            (sc + dc as f32 * inv).round().clamp(0.0, 255.0) as u8
                        };
                        buf[dst] =
                            egui::Color32::from_rgb(mix(d.r(), sr), mix(d.g(), sg), mix(d.b(), sb));
                    }
                }
            }
        }

        let img = image::RgbaImage::from_fn(W as u32, H as u32, |x, y| {
            let c = buf[y as usize * W + x as usize];
            image::Rgba([c.r(), c.g(), c.b(), 255])
        });
        img.save("/tmp/diff_panel.png").expect("save png");
    }

    // ── Agent file scope follows the focused pane ────────────────────────

    use crate::config::{AuthMethod, HostEntry};
    use crate::terminal::RealPtySession;
    use crate::ui::types::session::SessionKind;
    use std::time::Instant;

    /// Hand-build a local session over a dead placeholder PTY (see the
    /// bridge's fixture for the field-by-field rationale).
    fn local_session(id: u64, cwd: &str) -> crate::ui::types::session::TerminalSession {
        let pty = RealPtySession::dead_placeholder(80, 24);
        let grid = pty.get_grid();
        use crate::ui::types::session::TerminalSession;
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
        }
    }

    /// A connected SSH pane whose agent SFTP channel is pre-installed (no
    /// dialing — `SshSession::detached_for_test` + the test installer).
    fn ssh_session(id: u64, cwd: &str) -> crate::ui::types::session::TerminalSession {
        use crate::ssh::SshSession;
        use crate::ui::types::session::TerminalSession;
        let ssh = SshSession::detached_for_test();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        ssh.install_agent_sftp_for_test(tx);
        let host = HostEntry {
            name: "prod".into(),
            host: "prod-01".into(),
            username: "deploy".into(),
            auth: AuthMethod::None,
            ..minimal_host()
        };
        TerminalSession {
            id,
            kind: SessionKind::Ssh(
                ssh,
                host,
                crate::config::DeferredAuth::from(crate::config::ResolvedAuth::None),
            ),
            // The cwd lives on the session (OSC 7 slot); the grid stays bare.
            grid: std::sync::Arc::new(std::sync::Mutex::new(
                crate::terminal::TerminalGrid::with_scrollback_limit(80, 24, 64 * 1024),
            )),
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
        }
    }

    /// Fill the serde-defaulted remainder of a HostEntry.
    fn minimal_host() -> HostEntry {
        HostEntry {
            name: String::new(),
            host: String::new(),
            port: 22,
            username: String::new(),
            group: String::new(),
            tags: Vec::new(),
            is_local: false,
            credential_id: None,
            auth: AuthMethod::None,
            startup_commands: Vec::new(),
            agent_forwarding: false,
            auto_record: false,
            jump_host: None,
            port_forwards: Vec::new(),
            proxy: None,
            protected: false,
        }
    }

    fn tab_with(
        id: u64,
        sessions: Vec<crate::ui::types::session::TerminalSession>,
    ) -> crate::ui::pane::Tab {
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
    fn agent_file_scope_follows_the_focused_pane() {
        // SSH pane focused → remote default, the pane's own host + cwd, and
        // the SFTP sender opened on that very session.
        let win = AppWindow::new_window(
            egui::ViewportId(egui::Id::new("agent-scope-win")),
            tab_with(1, vec![ssh_session(10, "/srv/app")]),
            1,
        );
        let ctx = agent_panel_context(&win);
        assert_eq!(ctx.default_scope, crate::agent::types::Scope::Remote);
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
        assert_eq!(ctx.default_scope, crate::agent::types::Scope::Local);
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
        assert_eq!(ctx.default_scope, crate::agent::types::Scope::Remote);
        assert_eq!(ctx.remote_host.as_deref(), Some("deploy@prod-01"));

        // Focus back on the local pane: local again, no remote.
        win.tabs[0].focused_session = 0;
        let ctx = agent_panel_context(&win);
        assert_eq!(ctx.default_scope, crate::agent::types::Scope::Local);
        assert!(ctx.remote_watch.is_none());
        assert_eq!(ctx.local_root, "/tmp/local");
    }
}
