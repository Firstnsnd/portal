//! Confirmation surfaces: the two-step Run confirm (an AI-extracted command
//! never reaches the terminal without it) and the agent's Apply/Reject
//! approval modal, plus the capped inline diff preview both use.

use eframe::egui;

use crate::ui::state::ai_chat::{AiChatState, DiffViewerState};
use crate::ui::tokens as tk;
use portal::agent::diff::{DiffKind, DiffView};
use portal::agent::types::{AgentRunHandle, ApprovalDecision, PendingApproval, Scope};

use super::shared::thin_floating_scroll;

/// Max diff lines rendered in the approval modal before a "N more lines not
/// shown" note. The box scrolls, but a 20k-line diff would stall the UI.
pub(super) const APPROVAL_DIFF_MAX: usize = 400;
/// Send the user's Apply/Reject decision to the parked runner thread.
pub(super) fn send_agent_decision(agent: &AgentRunHandle, decision: ApprovalDecision) {
    if let Ok(st) = agent.lock() {
        if let Some(tx) = &st.decisions {
            let _ = tx.send(decision);
        }
    }
    portal::repaint::notify_repaint();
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
pub(super) fn render_run_confirm(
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

/// Render diff lines with +/− coloring; beyond `max_lines` a "… N more"
/// note replaces the tail. The box spans the available width (a narrow box
/// floating in a full-width bubble reads as blank dead space), its height
/// shrink-wraps and is capped at `max_height` with scrolling beyond. Returns
/// the box rect for layout assertions.
pub(super) fn render_diff_lines(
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
pub(super) fn render_agent_approval(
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::views::ai_drawer::test_support::*;
    use eframe::egui;
    use portal::agent::types::AgentRunState;
    use std::sync::{Arc, Mutex};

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

    /// A pending approval whose diff is bigger than the box: the modal must
    /// stay on screen (diff scrolls inside a height cap) and carry the full
    /// extent (byte sizes) so a truncated diff still informs the decision.
    #[test]
    fn agent_approval_modal_stays_on_screen_for_long_diffs() {
        let before: String = (0..600).map(|i| format!("line {i}\n")).collect();
        let after: String = (0..600).map(|i| format!("line {i} changed\n")).collect();
        let diff = portal::agent::diff::diff_lines(&before, &after);
        let agent: AgentRunHandle = Arc::new(Mutex::new(portal::agent::types::AgentRunState {
            pending: Some(portal::agent::types::PendingApproval::File {
                call_id: "c1".into(),
                name: "edit_file".into(),
                scope: portal::agent::types::Scope::Local,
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
        let cases: Vec<portal::agent::types::PendingApproval> = vec![
            portal::agent::types::PendingApproval::Command {
                call_id: "c2".into(),
                name: "run_command".into(),
                target_label: "tab 1 · session 2 (local)".into(),
                command: "df -h && du -sh /var/* | sort -h | tail -20".into(),
            },
            portal::agent::types::PendingApproval::Action {
                call_id: "c3".into(),
                name: "close_tab".into(),
                description: "Close tab 7 and its sessions.".into(),
            },
        ];
        for pending in cases {
            let agent: AgentRunHandle = Arc::new(Mutex::new(portal::agent::types::AgentRunState {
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

    /// A load_skill approval carries the skill's source path as the target
    /// and a body preview that can be as long as the approval cap (2000
    /// chars + truncation note). The Command modal's height-capped
    /// ScrollArea must absorb it: the modal stays on screen.
    #[test]
    fn load_skill_command_modal_renders_long_preview_on_screen() {
        let mut preview = "Step one: build the image.\n\n".repeat(80);
        preview.push_str("[… preview truncated — the full text loads on approval …]");
        assert!(
            preview.chars().count() > 2000,
            "preview must exceed the cap"
        );
        let agent: AgentRunHandle = Arc::new(Mutex::new(portal::agent::types::AgentRunState {
            pending: Some(portal::agent::types::PendingApproval::Command {
                call_id: "c9".into(),
                name: "load_skill".into(),
                target_label: "/Users/me/Library/Application Support/portal/skills/deploy.md"
                    .into(),
                command: preview,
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
        let rect = ctx
            .memory(|m| m.area_rect(egui::Id::new("ai_agent_approval").with("c9")))
            .expect("approval modal should be rendered");
        assert!(
            rect.height() <= SCREEN_H + EPS && rect.bottom() <= SCREEN_H + EPS,
            "load_skill approval modal overflows the screen: {rect:?}"
        );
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
}
