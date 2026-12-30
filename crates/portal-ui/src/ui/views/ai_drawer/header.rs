//! The drawer's title bar: close button, model name, and the animated
//! Chat/Agent mode switch (gliding droplet thumb, magnetic hover, crossfade).

use crate::ui::icons::{Icon, IconStyle};
use crate::ui::state::ai_chat::AiChatState;
use crate::ui::tokens as tk;
use eframe::egui;

use super::shared::PAD;
use crate::ui::widgets;

pub(super) fn draw_header(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    llm_config: &portal::llm::types::LlmConfig,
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
pub(super) fn mode_switch(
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::views::ai_drawer::test_support::*;
    use eframe::egui;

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
}
