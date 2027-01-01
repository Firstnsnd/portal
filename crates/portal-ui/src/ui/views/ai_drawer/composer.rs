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
/// Park the caret at the end of the composer text. History recall and the
/// `/` picker both rewrite the draft wholesale; egui's TextEdit would
/// otherwise keep its stale cursor range across the rewrite.
fn park_caret(ui: &egui::Ui, composer_id: egui::Id, text: &str) {
    if let Some(mut edit) = egui::widgets::text_edit::TextEditState::load(ui.ctx(), composer_id) {
        let end = egui::text::CCursor::new(text.chars().count());
        edit.cursor
            .set_char_range(Some(egui::text::CCursorRange::one(end)));
        edit.store(ui.ctx(), composer_id);
    }
}

/// Everything [`draw_composer`] needs beyond `ui`/`theme`/`lang`, bundled to
/// keep the argument list short.
pub(super) struct ComposerArgs<'a> {
    pub(super) chat: &'a std::sync::Arc<std::sync::Mutex<AiChatState>>,
    pub(super) composer_text: &'a mut String,
    /// Outbox: set to `Some(text)` when the user submits the draft.
    pub(super) do_send: &'a mut Option<String>,
    pub(super) composer_id: egui::Id,
    /// The `/` skill picker's library (empty unless a slash draft is live).
    pub(super) skills: &'a [portal::agent::skill_files::SkillFile],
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
        skills,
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
                    // The `/` skill picker derives from the draft as egui has
                    // already edited it this frame — its Enter may have become
                    // a `\n` in the text by now, which is fine: the picker only
                    // reads the leading token, and its completion rewrites the
                    // draft wholesale.
                    let slash = super::slash::derive(ui.ctx(), composer_id, composer_text, skills);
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
                    // While the `/` picker is open, Up/Down move its
                    // highlight — the history engine must stand down or a
                    // browse through the skill list would recall sent
                    // messages into the draft.
                    if resp.has_focus() && slash.is_none() {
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
                            park_caret(ui, composer_id, composer_text);
                        }
                    }

                    // ── `/` skill picker ────────────────────────────────
                    // Reconcile the Memory popup slot with the derived
                    // state: the slot never heals itself, so a drawer closed
                    // mid-popup must be closed here too (selection capture
                    // freezes while any popup is open). Memory's popup slot
                    // is a single global slot shared with e.g. the SFTP
                    // breadcrumb popup: we open only into an empty slot, act
                    // and draw only while we own it, and the close direction
                    // stays guarded by OUR id — a bare `close_popup` would
                    // also kill the breadcrumb popup.
                    let mut slash_completed = false;
                    let slash_popup = super::slash::popup_id(composer_id);
                    if let Some(state) = &slash {
                        // Open only into an EMPTY slot: opening into an
                        // occupied one would silently displace the other
                        // popup.
                        if !ui.memory(|m| m.any_popup_open()) {
                            ui.memory_mut(|m| m.open_popup(slash_popup));
                        }
                        // Act and draw only while WE own the slot. A picker
                        // displaced by another popup sits out that popup's
                        // turn — not rendered, not interactive, not latched
                        // — and reopens once the slot frees.
                        if ui.memory(|m| m.is_popup_open(slash_popup)) {
                            // ↑/↓ move the highlight (the history engine
                            // above stood down); re-park the caret so the
                            // TextEdit's consumed arrow stays invisible.
                            // Like the history engine and Enter below, the
                            // arrows need composer focus — an unfocused
                            // composer must not scroll the picker.
                            if resp.has_focus() {
                                if let Some(up) = arrow {
                                    let sel = if up {
                                        state.selected.saturating_sub(1)
                                    } else {
                                        (state.selected + 1).min(state.rows.len() - 1)
                                    };
                                    ui.ctx().data_mut(|d| {
                                        d.insert_temp(
                                            super::slash::sel_id(composer_id),
                                            (state.filter.clone(), sel),
                                        );
                                    });
                                    park_caret(ui, composer_id, composer_text);
                                }
                            }
                            // Enter picks the highlighted row instead of sending.
                            let mut picked = if enter_pressed {
                                state
                                    .rows
                                    .get(state.selected)
                                    .map(|s| super::slash::complete(&s.name, &state.rest))
                            } else {
                                None
                            };
                            // The popup anchors on the input box's outer rect
                            // (the TextEdit rect plus the frame margin).
                            let anchor = ui.interact(
                                resp.rect.expand2(egui::vec2(10.0, 8.0)),
                                composer_id.with("slash_anchor"),
                                egui::Sense::hover(),
                            );
                            if let Some(click_pick) = super::slash::draw_popup(
                                ui,
                                theme,
                                lang,
                                state,
                                slash_popup,
                                &anchor,
                                composer_id,
                            ) {
                                picked = Some(click_pick);
                            }
                            if let Some(new_text) = picked {
                                *composer_text = new_text;
                                slash_completed = true;
                                if ui.memory(|m| m.is_popup_open(slash_popup)) {
                                    ui.memory_mut(|m| m.close_popup());
                                }
                                ui.ctx().data_mut(|d| {
                                    d.insert_temp(
                                        super::slash::sel_id(composer_id),
                                        (state.filter.clone(), 0usize),
                                    );
                                });
                                // A completion rewrote the draft wholesale; the
                                // TextEdit's stored char index belongs to the old
                                // one (it only clamps, never remaps), so the
                                // caret would land mid-skill-name and the next
                                // keystroke would puncture it. Park it at the
                                // end — same contract as recall above.
                                park_caret(ui, composer_id, composer_text);
                                // A row click blurred the composer (Sense::click
                                // is focusable); hand focus back so typing
                                // continues and the terminal panes never grab
                                // the keystrokes.
                                ui.ctx().memory_mut(|m| m.request_focus(composer_id));
                            } else if !ui.memory(|m| m.is_popup_open(slash_popup))
                                && !ui.memory(|m| m.any_popup_open())
                            {
                                // egui closed the popup for us — Escape, or a
                                // click outside both the composer and the
                                // picker. Latch the draft so the reconcile
                                // above does not instantly reopen it; any edit
                                // clears the latch. A DISPLACED picker (another
                                // popup owns the slot) is not a dismissal and
                                // must not latch.
                                let draft = composer_text.clone();
                                ui.ctx().data_mut(|d| {
                                    d.insert_temp(super::slash::latch_id(composer_id), draft);
                                });
                            }
                        }
                    } else if ui.memory(|m| m.is_popup_open(slash_popup)) {
                        ui.memory_mut(|m| m.close_popup());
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

                    // Enter completes the `/` pick instead of sending; the
                    // Send button still sends the raw draft (an explicit
                    // click is an explicit intent — the runner expands
                    // resolvable `/name` tokens client-side anyway).
                    if can_send && ((enter_pressed && !slash_completed) || send_clicked) {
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
                                skills: &[],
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
                                skills: &[],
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

    // ── `/` skill picker wiring ─────────────────────────────────────────
    //
    // These pin the composer-side contract with the picker: Enter completes
    // instead of sending, Up/Down never recall history while the popup is
    // open, Esc dismisses without sending, the Send button still sends the
    // raw draft, and the popup-slot reconcile is id-guarded.

    /// A two-skill library: "deploy" and "debug" (both match "/de", in
    /// scan order).
    fn skill_library() -> Vec<portal::agent::skill_files::SkillFile> {
        vec![
            portal::agent::skill_files::SkillFile {
                name: "deploy".into(),
                description: "Ship the app".into(),
                source: portal::agent::skill_files::SkillSource::Global,
                path: "/tmp/skills/deploy.md".into(),
                scope: portal::agent::types::Scope::Local,
            },
            portal::agent::skill_files::SkillFile {
                name: "debug".into(),
                description: "Hunt a failure".into(),
                source: portal::agent::skill_files::SkillSource::Global,
                path: "/tmp/skills/debug.md".into(),
                scope: portal::agent::types::Scope::Local,
            },
        ]
    }

    /// One composer frame; returns the outbox, the input box rect, and the
    /// frame's shapes (for locating the Send button by its accent fill).
    fn frame(
        ctx: &egui::Context,
        chat: &AiChatHandle,
        skills: &[portal::agent::skill_files::SkillFile],
        composer: &mut String,
        composer_id: egui::Id,
        input: egui::RawInput,
    ) -> (Option<String>, egui::Rect, Vec<egui::epaint::ClippedShape>) {
        let theme = theme();
        let mut do_send = None;
        let mut input_rect = egui::Rect::NOTHING;
        let mut text = std::mem::take(composer);
        let out = ctx.clone().run(input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    // Room above the composer: the real drawer always has
                    // the transcript there, and the picker anchors above the
                    // input box — without it egui clamps the popup to the
                    // screen top.
                    ui.add_space(220.0);
                    input_rect = draw_composer(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        ComposerArgs {
                            chat,
                            composer_text: &mut text,
                            do_send: &mut do_send,
                            composer_id,
                            skills,
                        },
                    );
                });
        });
        *composer = text;
        (do_send, input_rect, out.shapes)
    }

    fn key_input(key: egui::Key) -> egui::RawInput {
        let mut input = raw_input();
        input.events.push(egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        });
        input
    }

    fn click_input(pos: egui::Pos2, pressed: bool) -> egui::RawInput {
        let mut input = raw_input();
        input.events.push(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        });
        input
    }

    /// Focus the composer TextEdit (request_focus in a bare frame keeps via
    /// the recently-gained grace, then the rendered TextEdit re-anchors it).
    fn focus_composer(ctx: &egui::Context, composer_id: egui::Id) {
        let _ = ctx.run(raw_input(), |ctx| {
            ctx.memory_mut(|m| m.request_focus(composer_id));
        });
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState::default()));
        let mut composer = String::new();
        let _ = frame(ctx, &chat, &[], &mut composer, composer_id, raw_input());
    }

    /// Seed a draft and park the caret at its end — what typing produces. A
    /// wholesale draft edit leaves the TextEdit cursor wherever it was
    /// (position 0), so Enter would prepend the newline instead of
    /// appending it.
    fn seed_draft(
        ctx: &egui::Context,
        chat: &AiChatHandle,
        skills: &[portal::agent::skill_files::SkillFile],
        composer: &mut String,
        composer_id: egui::Id,
        text: &str,
    ) {
        *composer = text.to_string();
        let _ = frame(ctx, chat, skills, composer, composer_id, raw_input());
        if let Some(mut edit) = egui::widgets::text_edit::TextEditState::load(ctx, composer_id) {
            let end = egui::text::CCursor::new(composer.chars().count());
            edit.cursor
                .set_char_range(Some(egui::text::CCursorRange::one(end)));
            edit.store(ctx, composer_id);
        }
    }

    /// The popup opens above the input box, nothing is sent, and the
    /// composer keeps focus.
    #[test]
    fn slash_popup_opens_above_the_composer_without_sending() {
        let ctx = egui::Context::default();
        let composer_id = egui::Id::new("slash_composer");
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState::default()));
        let skills = skill_library();
        focus_composer(&ctx, composer_id);

        let mut composer = String::new();
        seed_draft(&ctx, &chat, &skills, &mut composer, composer_id, "/de");
        // One more frame so the popup Area is past its sizing pass.
        let (do_send, input_rect, _) = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            raw_input(),
        );
        assert!(do_send.is_none(), "a live picker must not send");
        let popup_rect = ctx
            .read_response(super::super::slash::popup_id(composer_id))
            .map(|r| r.rect)
            .expect("the picker popup should be readable by id");
        assert!(
            popup_rect.bottom() <= input_rect.top() + 1.0,
            "the picker must sit above the input box (popup bottom {:?} vs input top {:?})",
            popup_rect.bottom(),
            input_rect.top()
        );
        assert!(
            ctx.memory(|m| m.has_focus(composer_id)),
            "the composer must keep focus while the picker is open"
        );
    }

    /// Enter with the popup open completes the highlighted skill, cancels
    /// the send, and the persisted draft is the completed text (pins the
    /// persist ordering: the rewrite happens before `st.input` is stored).
    #[test]
    fn slash_enter_completes_cancels_send_and_persists_the_draft() {
        let ctx = egui::Context::default();
        let composer_id = egui::Id::new("slash_composer");
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState::default()));
        let skills = skill_library();
        focus_composer(&ctx, composer_id);

        let mut composer = String::new();
        seed_draft(&ctx, &chat, &skills, &mut composer, composer_id, "/de");
        let (do_send, _, _) = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            key_input(egui::Key::Enter),
        );
        assert!(do_send.is_none(), "Enter must complete, not send");
        assert_eq!(
            composer, "/deploy ",
            "the token must complete with a trailing space"
        );
        assert_eq!(
            chat.lock().unwrap().input,
            "/deploy ",
            "the persisted draft must be the completed text"
        );
        // Second Enter: the completed token is a single ci-exact skill, so
        // the picker is closed and Enter sends the raw draft.
        let (do_send, _, _) = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            key_input(egui::Key::Enter),
        );
        assert_eq!(
            do_send.as_deref(),
            Some("/deploy"),
            "after completion the next Enter sends the draft"
        );
    }

    /// A completion rewrites the draft wholesale; the caret must be parked
    /// at the end of the NEW text. The TextEdit only clamps its stored char
    /// index — Enter first becomes a "\n" appended to "/de" (index 4), and
    /// without the composer's park that index rides straight into
    /// "/deploy ", leaving the caret mid-name where the next keystroke
    /// punctures it ("/dexploy "). The SEED's caret-at-end park belongs to
    /// `seed_draft` (it simulates typing); everything after the Enter
    /// completion frame is the production path's doing.
    #[test]
    fn slash_completion_parks_the_caret_at_the_end() {
        let ctx = egui::Context::default();
        let composer_id = egui::Id::new("slash_composer");
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState::default()));
        let skills = skill_library();
        focus_composer(&ctx, composer_id);

        let mut composer = String::new();
        seed_draft(&ctx, &chat, &skills, &mut composer, composer_id, "/de");
        {
            let parked = egui::widgets::text_edit::TextEditState::load(&ctx, composer_id)
                .and_then(|st| st.cursor.char_range())
                .map(|r| r.primary.index);
            assert_eq!(
                parked,
                Some(3),
                "the seed simulates typing: caret at the end of \"/de\""
            );
        }

        // Enter completes; the composer must park the caret at the end.
        let (do_send, _, _) = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            key_input(egui::Key::Enter),
        );
        assert!(do_send.is_none(), "Enter must complete, not send");
        assert_eq!(composer, "/deploy ");
        {
            let parked = egui::widgets::text_edit::TextEditState::load(&ctx, composer_id)
                .and_then(|st| st.cursor.char_range())
                .map(|r| r.primary.index);
            assert_eq!(
                parked,
                Some("/deploy ".chars().count()),
                "the caret must sit after the completed name (the newline edit's index would leave it mid-name)"
            );
        }

        // And the end-to-end consequence: the next keystroke appends after
        // the name instead of puncturing it.
        let mut input = raw_input();
        input.events.push(egui::Event::Text("x".into()));
        let _ = frame(&ctx, &chat, &skills, &mut composer, composer_id, input);
        assert_eq!(
            composer, "/deploy x",
            "the next keystroke must append, not puncture the skill name"
        );
    }

    /// A single ci-exact token never opens the picker: Enter sends directly.
    #[test]
    fn slash_exact_name_enter_sends_directly() {
        let ctx = egui::Context::default();
        let composer_id = egui::Id::new("slash_composer");
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState::default()));
        let skills = skill_library();
        focus_composer(&ctx, composer_id);

        let mut composer = "/deploy".to_string();
        let _ = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            raw_input(),
        );
        assert!(
            ctx.read_response(super::super::slash::popup_id(composer_id))
                .is_none(),
            "an exact token must not open the picker"
        );
        let (do_send, _, _) = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            key_input(egui::Key::Enter),
        );
        assert_eq!(do_send.as_deref(), Some("/deploy"));
    }

    /// ArrowDown with two matches moves the highlight to the second row;
    /// Enter then completes that skill.
    #[test]
    fn slash_arrows_select_the_second_match() {
        let ctx = egui::Context::default();
        let composer_id = egui::Id::new("slash_composer");
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState::default()));
        let skills = skill_library();
        focus_composer(&ctx, composer_id);

        let mut composer = String::new();
        seed_draft(&ctx, &chat, &skills, &mut composer, composer_id, "/de");
        let _ = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            key_input(egui::Key::ArrowDown),
        );
        let (do_send, _, _) = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            key_input(egui::Key::Enter),
        );
        assert!(do_send.is_none(), "Enter must complete, not send");
        assert_eq!(composer, "/debug ", "the second row (debug) must complete");
    }

    /// While the popup is open, Up/Down move the highlight and must never
    /// recall the composer's sent history.
    #[test]
    fn slash_popup_blocks_history_recall() {
        let ctx = egui::Context::default();
        let composer_id = egui::Id::new("slash_composer");
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            input_history: vec!["old message".into()],
            ..Default::default()
        }));
        let skills = skill_library();
        focus_composer(&ctx, composer_id);

        let mut composer = String::new();
        seed_draft(&ctx, &chat, &skills, &mut composer, composer_id, "/de");
        let _ = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            key_input(egui::Key::ArrowUp),
        );
        assert_eq!(
            composer, "/de",
            "Up with the picker open must not recall history"
        );
        assert_eq!(
            chat.lock().unwrap().history_pos,
            None,
            "history navigation must stay disengaged"
        );
        let _ = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            key_input(egui::Key::ArrowDown),
        );
        assert_eq!(composer, "/de", "Down with the picker open must not recall");
    }

    /// Esc dismisses the picker without sending; with the latch active the
    /// next Enter sends the raw draft (the user dismissed the assist).
    #[test]
    fn slash_esc_dismisses_and_the_next_enter_sends_raw() {
        let ctx = egui::Context::default();
        let composer_id = egui::Id::new("slash_composer");
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState::default()));
        let skills = skill_library();
        focus_composer(&ctx, composer_id);

        let mut composer = String::new();
        seed_draft(&ctx, &chat, &skills, &mut composer, composer_id, "/de");
        let (do_send, _, _) = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            key_input(egui::Key::Escape),
        );
        assert!(do_send.is_none(), "Esc must not send");
        assert!(
            !ctx.memory(|m| m.is_popup_open(super::super::slash::popup_id(composer_id))),
            "Esc must close the popup slot"
        );
        assert_eq!(composer, "/de", "Esc must not touch the draft");
        // egui's TextEdit surrenders focus on Escape; back in the composer,
        // the unchanged draft is still latched — the next Enter sends the
        // raw draft (the user dismissed the assist).
        focus_composer(&ctx, composer_id);
        let (do_send, _, _) = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            key_input(egui::Key::Enter),
        );
        assert_eq!(
            do_send.as_deref(),
            Some("/de"),
            "after dismissal Enter sends the raw draft"
        );
    }

    /// The Send button sends the raw draft even while the picker is open
    /// (an explicit click is an explicit intent).
    #[test]
    fn slash_send_button_sends_the_raw_draft() {
        let ctx = egui::Context::default();
        let theme = theme();
        let composer_id = egui::Id::new("slash_composer");
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState::default()));
        let skills = skill_library();
        focus_composer(&ctx, composer_id);

        let mut composer = "/de".to_string();
        let (_, _, shapes) = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            raw_input(),
        );
        // The Send button is the accent-filled rect in the composer.
        let btn_center = shapes
            .iter()
            .find_map(|cs| match &cs.shape {
                egui::Shape::Rect(r) if r.fill == theme.accent => Some(r.rect.center()),
                _ => None,
            })
            .expect("the Send button must be the accent-filled rect");
        let (do_send, _, _) = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            click_input(btn_center, true),
        );
        assert!(do_send.is_none());
        let (do_send, _, _) = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            click_input(btn_center, false),
        );
        assert_eq!(
            do_send.as_deref(),
            Some("/de"),
            "the Send button must send the raw draft verbatim"
        );
    }

    /// The picker's popup-slot reconcile is id-guarded: with the picker
    /// closed it must not close a foreign popup occupying the slot (a bare
    /// `close_popup` would also kill the SFTP breadcrumb popup).
    #[test]
    fn slash_reconcile_leaves_foreign_popups_open() {
        let ctx = egui::Context::default();
        let composer_id = egui::Id::new("slash_composer");
        let other = egui::Id::new("other_popup");
        ctx.memory_mut(|m| m.open_popup(other));
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState::default()));
        let skills = skill_library();

        let mut composer = "plain draft".to_string();
        let _ = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            raw_input(),
        );
        let _ = frame(
            &ctx,
            &chat,
            &skills,
            &mut composer,
            composer_id,
            raw_input(),
        );
        assert!(
            ctx.memory(|m| m.is_popup_open(other)),
            "the reconcile must not close popups it does not own"
        );
    }
}
