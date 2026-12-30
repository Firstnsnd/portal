//! Owner-gate dialog rendering — the egui adapter half of `app::owner_gate`
//! (the state machine, verification flow, and grace cache stay there).
//!
//! Inherent method on the bin-local [`PortalApp`]; the caller is unaffected
//! by which file hosts the impl.

use eframe::egui;

use crate::app::PortalApp;
use crate::ui::state::owner_gate::GatePrompt;

impl PortalApp {
    /// The gate dialog: password field (Linux/Windows) or a passive
    /// "waiting for the system sheet" modal (macOS / background check).
    /// Rendered per window after the central panel, like the other dialogs.
    pub(crate) fn render_owner_gate_dialog(&mut self, ctx: &egui::Context, window_idx: usize) {
        use crate::ui::widgets;

        let is_password = matches!(
            self.windows.get(window_idx).map(|w| &w.owner_gate.prompt),
            Some(GatePrompt::Password)
        );
        let is_in_flight = matches!(
            self.windows.get(window_idx).map(|w| &w.owner_gate.prompt),
            Some(GatePrompt::InFlight { .. })
        );
        if !is_password && !is_in_flight {
            return;
        }

        let t_title = self.language.t("owner_verify_title");
        let t_submit = self.language.t("owner_verify_submit");
        let t_cancel = self.language.t("cancel");
        let t_waiting = self.language.t("owner_verify_waiting");
        let t_password = self.language.t("password");

        let mut submitted = false;
        let mut cancelled = false;
        {
            let theme = &self.theme;
            let gate = &mut self.windows[window_idx].owner_gate;
            widgets::modal_overlay(
                ctx,
                egui::Id::new("modal_overlay").with("owner_gate"),
                theme,
            );
            egui::Window::new("owner_gate")
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .title_bar(false)
                .resizable(false)
                .collapsible(false)
                .frame(widgets::dialog_frame(theme))
                .show(ctx, |ui| {
                    ui.label(
                        egui::RichText::new(t_title)
                            .size(16.0)
                            .strong()
                            .color(theme.fg_primary),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(&gate.reason)
                            .size(13.0)
                            .color(theme.fg_dim),
                    );
                    if !gate.error.is_empty() {
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new(&gate.error).size(12.0).color(theme.red));
                    }
                    ui.add_space(12.0);
                    match &gate.prompt {
                        GatePrompt::Password => {
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut gate.password)
                                    .password(true)
                                    .font(egui::FontId::monospace(13.0))
                                    .desired_width(220.0)
                                    .hint_text(t_password),
                            );
                            // Auto-focus the field on open; Enter submits.
                            if !resp.has_focus() && !ctx.wants_keyboard_input() {
                                resp.request_focus();
                            }
                            ui.add_space(12.0);
                            ui.horizontal(|ui| {
                                if ui.add(widgets::primary_button(t_submit, theme)).clicked() {
                                    submitted = true;
                                }
                                if ui.add(widgets::secondary_button(t_cancel, theme)).clicked() {
                                    cancelled = true;
                                }
                            });
                        }
                        GatePrompt::InFlight { .. } => {
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    egui::RichText::new(t_waiting)
                                        .size(13.0)
                                        .color(theme.fg_dim),
                                );
                            });
                            ui.add_space(12.0);
                            if ui.add(widgets::secondary_button(t_cancel, theme)).clicked() {
                                cancelled = true;
                            }
                        }
                        GatePrompt::None => {}
                    }
                });
        }

        if cancelled {
            self.windows[window_idx].owner_gate.cancel();
        } else if submitted {
            // Password checks (PAM / LogonUserW) block for seconds — never on
            // the UI thread. Result lands in poll_owner_gate via repaint.
            let gate = &mut self.windows[window_idx].owner_gate;
            if gate.password.is_empty() {
                gate.error = self.language.t("owner_verify_failed").to_string();
                return;
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let password = std::mem::take(&mut gate.password);
            gate.prompt = GatePrompt::InFlight {
                system_prompt: false,
                result: rx,
            };
            match std::thread::Builder::new()
                .name("owner-verify".into())
                .spawn(move || {
                    let result = portal::local_auth::verify_owner_password(&password);
                    let _ = tx.send(result);
                    portal::repaint::notify_repaint();
                }) {
                Ok(_) => {}
                Err(e) => {
                    let gate = &mut self.windows[window_idx].owner_gate;
                    gate.prompt = GatePrompt::Password;
                    gate.error = format!("{}: {e}", self.language.t("owner_verify_failed"));
                }
            }
        }
    }
}
