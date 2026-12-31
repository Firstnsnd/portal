//! The message composer docked at the drawer's bottom: height-capped
//! scrolling TextEdit, Up/Down history recall, Enter/Shift+Enter submit, and
//! the Send/Stop controls.

use eframe::egui;
use std::sync::atomic::Ordering;

use crate::ui::state::ai_chat::AiChatState;
use crate::ui::tokens as tk;
use portal::agent::types::AgentRunHandle;

use super::shared::PAD;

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
/// Ask the agent loop to stop at the next turn/tool boundary. The streaming
/// read loop polls the flag between chunks, so this also cancels an in-flight
/// model request; dropping the streaming bubble immediately gives feedback
/// while the runner thread winds down.
fn stop_agent(agent: &AgentRunHandle) {
    if let Ok(mut st) = agent.lock() {
        st.abort.store(true, Ordering::Relaxed);
        st.streaming_text = None;
    }
    portal::repaint::notify_repaint();
}
/// Everything [`draw_composer`] needs beyond `ui`/`theme`/`lang`, bundled to
/// keep the argument list short.
pub(super) struct ComposerArgs<'a> {
    pub(super) chat: &'a std::sync::Arc<std::sync::Mutex<AiChatState>>,
    pub(super) composer_text: &'a mut String,
    /// Outbox: set to `Some(text)` when the user submits the draft.
    pub(super) do_send: &'a mut Option<String>,
    pub(super) composer_id: egui::Id,
}

/// Returns the input box's screen rect (the skills entry pins to its
/// top-right corner).
pub(super) fn draw_composer(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    args: ComposerArgs<'_>,
) -> egui::Rect {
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
            // Input box on a rounded `input_bg` background. Its bounds are
            // returned to the caller — the skills entry pins to the box's
            // top-right corner.
            let input = egui::Frame::none()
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
            input.response.rect
        })
        .inner
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::state::ai_chat::AiChatHandle;
    use crate::ui::views::ai_drawer::test_support::*;
    use eframe::egui;
    use std::sync::{Arc, Mutex};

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
}
