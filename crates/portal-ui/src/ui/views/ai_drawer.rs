//! # AI chat drawer + draggable orb
//!
//! The orb sits in the bottom-right of a terminal tab; clicking it opens a
//! right-hand chat drawer that talks to the configured LLM (streaming) and can
//! run extracted shell commands in the tab's focused terminal.
//!
//! This file is the facade: it owns `render_ai_drawer` (the frame layout) and
//! re-exports the three items with callers outside the drawer
//! ([`render_orb`], [`agent_panel_context`]). Rendering lives in the
//! submodules:
//!
//! | Module        | Contents                                                        |
//! |---------------|-----------------------------------------------------------------|
//! | `orb`         | the collapsed draggable orb                                     |
//! | `panel_ctx`   | `agent_panel_context` (focused-pane context) + exec-env row     |
//! | `shared`      | cross-cluster constants and bubble chrome helpers               |
//! | `header`      | drawer header (title, mode switch)                              |
//! | `skills`      | Skills entry/back strip + the Skills library view               |
//! | `composer`    | the prompt input box                                            |
//! | `transcript`  | the chat bubble list (streaming, thinking, errors, history)     |
//! | `tool_cards`  | tool-invocation cards and grouped file-change bubbles           |
//! | `modals`      | run-confirm + agent approval modals, decision channel           |
//! | `diff_viewer` | the floating diff viewer opened from cards/approvals            |
//! | `skill_viewer`| the full-window skill preview opened from a Skills library row |
//! | `test_support`| headless-render harness shared by the modules' tests (`cfg(test)`) |
//!
//! Each submodule keeps its own tests inline (`mod tests`).

use eframe::egui;

use crate::ui::pane::{AppWindow, Tab};
use crate::ui::pane_view::WindowContext;
use crate::ui::state::ai_chat::{begin_ai_turn, AgentContext, DiffViewerState};
use portal::llm::types::ExecutionEnvironment;

mod composer;
mod diff_viewer;
mod header;
mod modals;
mod orb;
mod panel_ctx;
mod shared;
mod skill_viewer;
mod skills;
#[cfg(test)]
mod test_support;
mod tool_cards;
mod transcript;

use composer::{draw_composer, ComposerArgs};
use diff_viewer::render_diff_viewer;
use header::draw_header;
use modals::{render_agent_approval, render_run_confirm};
// The orb constants had no callers outside the drawer even before the split;
// the re-export keeps the original `ai_drawer::ORB_*` paths nameable.
#[allow(unused_imports)]
pub use orb::{render_orb, ORB_MARGIN, ORB_RADIUS};
pub(crate) use panel_ctx::agent_panel_context;
use panel_ctx::render_exec_env_row;
use skill_viewer::render_skill_viewer;
use skills::{draw_skills_strip, paint_corner_entry, render_skills_view};
use transcript::draw_transcript;

/// Terminal panes never shrink below this width while the AI drawer is open
/// (the drawer's own width logic reserves it; the diff panel does not — it
/// covers the nav sidebar and terminal entirely while open).
const MIN_TERMINAL_PX: f32 = 260.0;

/// Snapshot the focused session's terminal for the AI system prompt, gated
/// by the settings privacy toggle. Off (or no focused session, or a blank
/// terminal) → `None` → no prompt block. The grid/jobs locks are held only
/// for the extraction; no egui, so headless tests can drive this directly.
pub(crate) fn focused_terminal_digest(
    tab: &Tab,
    enabled: bool,
) -> Option<portal::terminal::digest::TerminalDigest> {
    if !enabled {
        return None;
    }
    tab.sessions
        .get(tab.focused_session)
        .and_then(|s| s.kind.capture_terminal_digest(std::time::Instant::now()))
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
    // Same salting for the skills strip's controls and the list's scroll id.
    let skills_strip_id = egui::Id::new("ai_skills_strip").with(window.viewport_id);
    let skills_list_id = egui::Id::new("ai_skills_list").with(window.viewport_id);
    // Agent filesystem context must also be gathered before the mutable tab
    // borrow (it reads the window's SFTP panels) — and only for an OPEN
    // drawer: the gather walks local/remote panel state every frame, so a
    // closed drawer must return before it. The cached skill count feeds the
    // strip's title row; read here because `get_mut` below re-borrows the
    // window.
    let (handle, skills_count) = {
        let Some(tab) = window.tabs.get(active) else {
            return;
        };
        let count = tab
            .skills_cache
            .as_ref()
            .map(|(_, files)| files.len())
            .unwrap_or(0);
        (tab.ai_chat.clone(), count)
    };
    let open = handle.lock().map(|s| s.open).unwrap_or(false);
    if !open {
        return;
    }
    let skills_view = handle.lock().map(|s| s.skills_view).unwrap_or(false);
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
    // Set by the skill viewer's footer when the user asks for the skills
    // folder; the OS open happens out here, away from the state lock.
    let mut skill_open_wanted: bool = false;
    // Set by the composer corner entry when the user opens the Skills
    // library from the input box.
    let mut skills_entry_wanted: bool = false;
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

            // Skills strip: the library is subordinate to the conversation.
            // With the library open the strip is its title + count + back
            // row; in the chat view it draws nothing (the entry moved onto
            // the composer's input box corner, wired in the dock below).
            if let Some(want) =
                draw_skills_strip(ui, theme, lang, skills_view, skills_count, skills_strip_id)
            {
                if want != skills_view {
                    if let Ok(mut st) = handle.lock() {
                        st.skills_view = want;
                    }
                }
            }

            // Selection snapshotting spans the whole drawer content and
            // pairs with `end_frame` after the panel — regardless of which
            // view rendered below.
            crate::ui::views::ai_markdown::SelectionCapture::begin_frame(ui.ctx());

            let mut composer_text = handle.lock().unwrap().input.clone();

            // Composer docked at the bottom FIRST — in BOTH views: the
            // conversation is the drawer's primary content, so the dock
            // never moves even while the skills library overlays the area
            // above it (an ask pre-filled from a skill row shows up in
            // place). The dock claims its natural content height (measured
            // by egui — no hand-computed height budget), so it is always
            // fully visible, and everything above it belongs to the view
            // body.
            egui::TopBottomPanel::bottom("ai_composer_dock")
                .resizable(false)
                .frame(egui::Frame::none())
                .show_inside(ui, |ui| {
                    // Context chip row directly above the input: what the
                    // NEXT message will act on (host + remote readiness).
                    render_exec_env_row(ui, theme, lang, &panel_ctx, tab);
                    let input_rect = draw_composer(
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
                    // The library entry rides the input box's top-right
                    // corner (hidden while the library itself is open — its
                    // back row is the exit).
                    if !skills_view
                        && paint_corner_entry(
                            ui,
                            theme,
                            lang,
                            input_rect,
                            skills_strip_id.with("corner_entry"),
                        )
                    {
                        skills_entry_wanted = true;
                    }
                });
            if skills_entry_wanted {
                if let Ok(mut st) = handle.lock() {
                    st.skills_view = true;
                }
            }

            if skills_view {
                // The library replaces the transcript only — the dock above
                // stays. A click on a skill row flips the view back and
                // seeds the composer; next frame draws the Chat view with
                // the seeded text.
                render_skills_view(ui, tab, theme, &lang, cx, skills_list_id);
                return;
            }

            // Messages take exactly the space left above the composer dock.
            // Drag-to-scroll is off: the message list is a text-selection
            // surface first (a drag on a bubble selects text), and trackpad
            // scrolling still works via wheel events.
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
            // A send belongs to the conversation: sending from the skills
            // library view flips back to it, so the reply is visible.
            st.skills_view = false;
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

        // Frozen at send: the prompt block reflects the screen as the user
        // saw it when they hit send (the runner re-prepends the same system
        // prompt every agent turn).
        let terminal_digest = focused_terminal_digest(tab, cx.ai_terminal_context);
        // The memory fold: Some(handle) ⇔ enabled for this turn. The runner
        // injects the scope-matched entries into the prompt from it.
        let memory = cx
            .ai_memory_enabled
            .then(|| std::sync::Arc::clone(&cx.ai_memory));
        // The skills fold: the saved snippets (empty ⇔ disabled this turn).
        let skills = if cx.ai_skills_enabled {
            cx.snippets.clone()
        } else {
            Vec::new()
        };
        // The file-skills fold: which directories to scan for markdown
        // skills (None ⇔ disabled this turn). Zero I/O here — freezing
        // directories only; the scan itself runs on the runner thread. The
        // project layer follows the focused session's machine: local cwd for
        // a local pane, the remote cwd only while its SFTP channel is live.
        let file_skills = if cx.ai_skills_enabled {
            Some(portal::agent::skill_files::SkillDirs::for_session(
                panel_ctx.default_scope,
                &env.cwd,
                panel_ctx.remote_ready(),
            ))
        } else {
            None
        };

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
            terminal_digest,
            memory,
            skills,
            file_skills,
            skill_stats: Some(std::sync::Arc::clone(&cx.ai_skill_stats)),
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
    // Full-skill preview (opened from a Skills library row): the same
    // takeover shape as the diff viewer, drawn after it and before the
    // selection bookkeeping (its source lines join the same span registry).
    let _ = render_skill_viewer(
        ctx,
        theme,
        lang,
        &handle,
        composer_id,
        &mut skill_open_wanted,
    );
    if skill_open_wanted {
        let _ = portal::opener::open_folder(&portal::config::skills_dir());
    }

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

fn drawer_frame(theme: &crate::ui::ThemeColors) -> egui::Frame {
    // Flat (no shadow) — the 1px seam painted at the panel's left edge does
    // the separating.
    crate::ui::widgets::flat_drawer_frame(theme.bg_elevated)
}
