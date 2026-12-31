//! The drawer's unified transcript: user and assistant bubbles, the
//! streaming reply, tool-invocation dispatch, and the empty state. One
//! transcript serves both drawer modes — Chat and Agent share the run state.

use eframe::egui;

use crate::ui::icons::{self, Icon, IconStyle};
use crate::ui::state::ai_chat::DiffViewerState;
use crate::ui::tokens as tk;
use crate::ui::views::ai_markdown::render_markdown;
use portal::agent::types::{AgentRunHandle, RunStatus, ToolCard, TranscriptEntry};

use super::shared::{
    bubble_frame, bubble_max_width, message_menu, thin_floating_scroll, BUBBLE_GAP, BUBBLE_PAD_X2,
    PAD,
};
use super::tool_cards::{draw_file_change_group, draw_tool_card};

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
pub(super) fn draw_bubble(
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

/// Render the tab's one AI transcript (Chat and Agent turns alike): user and
/// assistant bubbles (same shapes as the classic chat), tool-invocation
/// cards, the streaming reply, and run errors.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_transcript(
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
    // alike — [`portal::agent::tools::is_file_tool`]) shares one bubble with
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
                if portal::agent::tools::is_file_tool(&card.name) {
                    let start = i;
                    while matches!(
                        st.entries.get(i),
                        Some(TranscriptEntry::Tool(c))
                            if portal::agent::tools::is_file_tool(&c.name)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::views::ai_drawer::test_support::*;
    use eframe::egui;
    use portal::llm::types::ChatMessage;
    use std::sync::{Arc, Mutex};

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

    /// The agent transcript renders every entry kind (user, tool, assistant),
    /// the streaming buffer, a waiting-approval hint and an error — without
    /// panicking, and producing real content height.
    #[test]
    fn agent_transcript_renders_all_entry_kinds() {
        let agent: AgentRunHandle = Arc::new(Mutex::new(portal::agent::types::AgentRunState {
            entries: vec![
                TranscriptEntry::User {
                    text: "rename the config keys".into(),
                },
                TranscriptEntry::Tool(ToolCard {
                    name: "read_file".into(),
                    scope: Some(portal::agent::types::Scope::Remote),
                    path: "/srv/app.conf".into(),
                    status: portal::agent::types::ToolStatus::Ok,
                    diff: None,
                    warning: None,
                }),
                TranscriptEntry::Assistant {
                    text: "Done. Here is what changed.".into(),
                },
            ],
            streaming_text: Some("working…".into()),
            status: portal::agent::types::RunStatus::Streaming,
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
}
