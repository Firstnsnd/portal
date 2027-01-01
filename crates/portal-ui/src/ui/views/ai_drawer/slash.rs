//! The composer's `/` skill picker. When the draft starts with `/`, a popup
//! above the input box lists the skill library filtered by the text after the
//! slash; ↑/↓ move the highlight, Enter or a click completes the token to
//! `/full-name `, and Escape or a click outside dismisses until the draft
//! changes (the dismissal latch). The picker only builds the draft — sending
//! `/<name> args` is expanded client-side by the runner (see
//! `portal::agent::skill_files`), exactly like Claude Code's user-invoked
//! slash commands.

use eframe::egui;

use crate::ui::tokens as tk;
use portal::agent::skill_files::{slash_matches, slash_prefix_len, slash_token, SkillFile};

use super::diff_viewer::fit_middle;

/// Visible rows before the "… N more" footer. The popup never scrolls
/// internally: Esc-and-retype beats wheel-juggling in the docked drawer.
const MAX_SLASH_ROWS: usize = 8;
/// One popup row: a 32px strip in the skill browser's row language.
const ROW_H: f32 = 32.0;

pub(super) fn latch_id(composer_id: egui::Id) -> egui::Id {
    composer_id.with("slash_latch")
}

pub(super) fn sel_id(composer_id: egui::Id) -> egui::Id {
    composer_id.with("slash_sel")
}

/// The Memory popup slot for the picker. One popup slot exists per frame —
/// reconcile it by THIS id only (a bare `close_popup` would also kill the
/// SFTP breadcrumb popup).
pub(super) fn popup_id(composer_id: egui::Id) -> egui::Id {
    composer_id.with("slash_popup")
}

fn row_id(composer_id: egui::Id, idx: usize) -> egui::Id {
    composer_id.with("slash_row").with(idx)
}

/// The derived per-frame picker state; `None` = nothing to show.
pub(super) struct SlashState<'a> {
    /// ci-substring matches in library scan order, capped at
    /// [`MAX_SLASH_ROWS`].
    pub(super) rows: Vec<&'a SkillFile>,
    /// Match count before the cap (drives the "… N more" footer).
    pub(super) total: usize,
    /// Highlighted row (clamped; reset whenever the filter changes).
    pub(super) selected: usize,
    /// The filter text after the slash (no whitespace — [`slash_token`] stops
    /// at the first one).
    pub(super) filter: String,
    /// The draft after the leading token. Owned, not borrowed: egui's
    /// TextEdit may already have consumed this frame's Enter (turning it
    /// into a newline) before the picker looks, so completion carries over
    /// only the tail's content.
    pub(super) rest: String,
}

/// Derive the picker state for this frame.
///
/// Visible while the draft's leading token matches more than one skill
/// ambiguously: hidden on no matches and on a single ci-exact match (that
/// name resolves on its own — Enter sends directly). Dismissal rides the
/// latch: the composer sets it whenever the popup closes without a
/// completion (Escape or a click outside — both auto-close the egui popup
/// slot), and any edit clears it. Visibility deliberately does NOT track
/// composer focus — a click on a popup row steals focus mid-interaction,
/// which would close the popup before `clicked()` could ever fire. Temp
/// values are touched every frame so egui's temp pruning doesn't drop the
/// latch mid-dismissal.
pub(super) fn derive<'a>(
    ctx: &egui::Context,
    composer_id: egui::Id,
    text: &str,
    skills: &'a [SkillFile],
) -> Option<SlashState<'a>> {
    // The send path trims the draft before dispatch, so a
    // leading-whitespace draft still resolves — derive from the trimmed
    // text so the picker agrees instead of silently offering nothing.
    let trimmed = text.trim_start();
    let token = slash_token(trimmed)?;
    let filter = &token[slash_prefix_len(token)?..];
    let m = slash_matches(skills, filter, MAX_SLASH_ROWS);
    if m.rows.is_empty() || m.exact.is_some() {
        return None;
    }
    // Esc latch: while the draft is — up to surrounding whitespace — the
    // one dismissed, stay closed; any real edit clears the block. The
    // multiline TextEdit turns Enter into a newline wherever the caret
    // sits, so a dismissed draft can come back whitespace-padded without
    // the user editing anything; the send path trims, so those drafts are
    // semantically identical and the "Esc, then Enter sends raw" contract
    // holds. Re-insert to refresh the temp's timestamp — untouched temps
    // are pruned after two frames.
    let latched: Option<String> = ctx.data_mut(|d| {
        let prev: Option<String> = d.get_temp(latch_id(composer_id));
        if let Some(s) = &prev {
            d.insert_temp(latch_id(composer_id), s.clone());
        }
        prev
    });
    if latched.as_deref().map(str::trim) == Some(text.trim()) {
        return None;
    }
    // Highlight: reset when the filter changed since the stored selection,
    // clamp otherwise. Stored back so the arrow handler in the composer can
    // move it next frame.
    let selected = ctx.data_mut(|d| {
        let prev: Option<(String, usize)> = d.get_temp(sel_id(composer_id));
        let sel = match prev {
            Some((f, s)) if f == filter => s,
            _ => 0,
        };
        let sel = sel.min(m.rows.len() - 1);
        d.insert_temp(sel_id(composer_id), (filter.to_string(), sel));
        sel
    });
    Some(SlashState {
        rows: m.rows,
        total: m.total,
        selected,
        filter: filter.to_string(),
        rest: trimmed[token.len()..].to_string(),
    })
}

/// Rewrite the draft for a picked skill: the token is replaced by
/// `/{name} ` and whatever followed it is carried over (`"/de prod"` +
/// pick deploy → `"/deploy prod"`; a bare `"/de"` → `"/deploy "` so the
/// next keystroke edits the args, not the name). `rest` is trimmed on
/// *both* ends: the composer's TextEdit turns Enter into `\n`, so args
/// entered via the keyboard trail a newline that must not ride along.
pub(super) fn complete(name: &str, rest: &str) -> String {
    let tail = rest.trim();
    if tail.is_empty() {
        format!("/{name} ")
    } else {
        format!("/{name} {tail}")
    }
}

/// Draw the popup above the composer box. Returns the completed draft when a
/// row was clicked (keyboard picks are handled by the composer, which owns
/// the Enter key).
pub(super) fn draw_popup(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    state: &SlashState<'_>,
    popup: egui::Id,
    anchor: &egui::Response,
    composer_id: egui::Id,
) -> Option<String> {
    let mut completed = None;
    egui::popup::popup_above_or_below_widget(
        ui,
        popup,
        anchor,
        egui::AboveOrBelow::Above,
        egui::popup::PopupCloseBehavior::CloseOnClickOutside,
        |ui| {
            // §3.7: a list on the Elevated popup surface lays its own
            // `bg_primary` base field — OneDark's hover_bg equals
            // bg_elevated, so hover would be invisible without it.
            ui.painter()
                .rect_filled(ui.available_rect_before_wrap(), 0.0, theme.bg_primary);
            ui.spacing_mut().item_spacing.y = 0.0;
            for (idx, skill) in state.rows.iter().enumerate() {
                let w = ui.available_width();
                let (rect, _) = ui.allocate_exact_size(egui::vec2(w, ROW_H), egui::Sense::hover());
                let row = ui.interact(rect, row_id(composer_id, idx), egui::Sense::click());
                // Same washes as every other selectable list: flat accent
                // tint for the highlight, flat hover_bg otherwise.
                let bg = if idx == state.selected {
                    theme.accent_alpha(30)
                } else if row.hovered() {
                    theme.hover_bg
                } else {
                    egui::Color32::TRANSPARENT
                };
                if bg != egui::Color32::TRANSPARENT {
                    ui.painter().rect_filled(rect, 0.0, bg);
                }
                let name_font = egui::FontId::monospace(tk::FONT_MD);
                ui.painter().text(
                    egui::pos2(rect.left() + 6.0, rect.top() + 5.0),
                    egui::Align2::LEFT_TOP,
                    fit_middle(ui, &format!("/{}", skill.name), w - 12.0, &name_font),
                    name_font,
                    theme.fg_primary,
                );
                let desc = skill.description.trim();
                if !desc.is_empty() {
                    let desc_font = egui::FontId::proportional(tk::FONT_XS);
                    ui.painter().text(
                        egui::pos2(rect.left() + 6.0, rect.bottom() - 4.0),
                        egui::Align2::LEFT_BOTTOM,
                        fit_middle(ui, desc, w - 12.0, &desc_font),
                        desc_font,
                        theme.fg_dim,
                    );
                }
                if row.clicked() {
                    completed = Some(complete(&skill.name, &state.rest));
                }
            }
            let footer_font = egui::FontId::proportional(tk::FONT_XS);
            if state.total > state.rows.len() {
                let (frect, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 18.0),
                    egui::Sense::hover(),
                );
                ui.painter().text(
                    egui::pos2(frect.left() + 6.0, frect.center().y),
                    egui::Align2::LEFT_CENTER,
                    lang.tf("slash_more", &(state.total - state.rows.len()).to_string()),
                    footer_font.clone(),
                    theme.fg_dim,
                );
            }
            let (hrect, _) = ui
                .allocate_exact_size(egui::vec2(ui.available_width(), 18.0), egui::Sense::hover());
            ui.painter().text(
                egui::pos2(hrect.left() + 6.0, hrect.center().y),
                egui::Align2::LEFT_CENTER,
                lang.t("slash_hint"),
                footer_font,
                theme.fg_dim,
            );
        },
    );
    completed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::views::ai_drawer::test_support::*;

    fn composer_id() -> egui::Id {
        egui::Id::new("test_composer")
    }

    /// A two-skill library for the popup tests.
    fn library() -> Vec<SkillFile> {
        vec![
            SkillFile {
                name: "deploy".into(),
                description: "Ship the app".into(),
                source: portal::agent::skill_files::SkillSource::Global,
                path: "/tmp/skills/deploy.md".into(),
                scope: portal::agent::types::Scope::Local,
            },
            SkillFile {
                name: "debug".into(),
                description: "Hunt a failure".into(),
                source: portal::agent::skill_files::SkillSource::Global,
                path: "/tmp/skills/debug.md".into(),
                scope: portal::agent::types::Scope::Local,
            },
        ]
    }

    /// Render one drawer frame with the picker wired exactly like the
    /// composer wires it (derive → reconcile → anchor → draw → post-draw
    /// reconciliation incl. the dismissal latch), returning the derived
    /// state and the draft the popup offered to complete.
    fn frame_with<'a>(
        ctx: &egui::Context,
        skills: &'a [SkillFile],
        text: &mut String,
    ) -> (Option<SlashState<'a>>, Option<String>) {
        frame_with_input(ctx, skills, text, raw_input())
    }

    fn frame_with_input<'a>(
        ctx: &egui::Context,
        skills: &'a [SkillFile],
        text: &mut String,
        input: egui::RawInput,
    ) -> (Option<SlashState<'a>>, Option<String>) {
        let theme = theme();
        let mut derived = None;
        let mut offered = None;
        let _ = ctx.clone().run(input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    // A stand-in TextEdit carrying the composer id: the
                    // popup anchors on its real rect, and focus (if any) has
                    // to live on a widget that is actually rendered every
                    // frame — egui's dead-mans-switch drops focus on
                    // unrendered ids.
                    let mut scratch = String::new();
                    let te = egui::TextEdit::singleline(&mut scratch)
                        .id(composer_id())
                        .desired_width(f32::INFINITY)
                        .show(ui);
                    let resp_rect = te.response.rect;
                    let cid = composer_id();
                    derived = derive(ctx, cid, text, skills);
                    let popup = popup_id(cid);
                    // Mirror the composer's plain-modifier arrow read.
                    let plain_arrow = ctx.input(|i| {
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
                    if let Some(state) = &derived {
                        if !ctx.memory(|m| m.any_popup_open()) {
                            ctx.memory_mut(|m| m.open_popup(popup));
                        }
                        if ctx.memory(|m| m.is_popup_open(popup)) {
                            // Mirror the composer's focus-gated picker
                            // arrows: ↑/↓ move the highlight only when the
                            // stand-in composer has focus.
                            if te.response.has_focus() {
                                if let Some(up) = plain_arrow {
                                    let sel = if up {
                                        state.selected.saturating_sub(1)
                                    } else {
                                        (state.selected + 1).min(state.rows.len() - 1)
                                    };
                                    ctx.data_mut(|d| {
                                        d.insert_temp(sel_id(cid), (state.filter.clone(), sel));
                                    });
                                }
                            }
                            let anchor = ui.interact(
                                resp_rect.expand2(egui::vec2(10.0, 8.0)),
                                cid.with("slash_anchor"),
                                egui::Sense::hover(),
                            );
                            offered = draw_popup(
                                ui,
                                &theme,
                                crate::ui::Language::English,
                                state,
                                popup,
                                &anchor,
                                cid,
                            );
                            // Mirror the composer's post-draw reconciliation:
                            // a completion rewrites the draft wholesale and
                            // closes; otherwise an egui-closed slot (Escape /
                            // outside click) latches the draft — but a slot
                            // DISPLACED by another popup is not a dismissal.
                            if let Some(new_text) = offered.clone() {
                                *text = new_text;
                                ctx.memory_mut(|m| m.close_popup());
                                ctx.data_mut(|d| {
                                    d.insert_temp(sel_id(cid), (state.filter.clone(), 0usize));
                                });
                                ctx.memory_mut(|m| m.request_focus(cid));
                            } else if !ctx.memory(|m| m.is_popup_open(popup))
                                && !ctx.memory(|m| m.any_popup_open())
                            {
                                ctx.data_mut(|d| d.insert_temp(latch_id(cid), text.clone()));
                            }
                        }
                    } else if ctx.memory(|m| m.is_popup_open(popup)) {
                        ctx.memory_mut(|m| m.close_popup());
                    }
                });
        });
        (derived, offered)
    }

    /// The picker appears above the composer box for an ambiguous prefix and
    /// hides once the token resolves to a single ci-exact skill.
    #[test]
    fn slash_popup_appears_for_prefix_and_hides_on_exact() {
        let ctx = egui::Context::default();
        let skills = library();

        let mut text = String::new();
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert!(state.is_none(), "an empty draft must not open the picker");

        let mut text = "/de".to_string();
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        let state = state.expect("a matching prefix must open the picker");
        assert_eq!(state.rows.len(), 2);
        assert_eq!(state.total, 2);
        assert_eq!(state.filter, "de");
        assert_eq!(state.rest, "");

        let mut text = "/deploy".to_string();
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert!(
            state.is_none(),
            "a single ci-exact match must hide the picker (Enter sends directly)"
        );
    }

    /// No matches keep the picker closed, and a click outside composer and
    /// picker dismisses it with a latch (it must not reopen on the unchanged
    /// draft).
    #[test]
    fn slash_popup_hides_on_no_match_and_outside_click() {
        let ctx = egui::Context::default();
        let skills = library();

        let mut text = "/zzz".to_string();
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert!(
            state.is_none(),
            "no matching skill must not open the picker"
        );

        let mut text = "/de".to_string();
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert!(state.is_some());
        // Click far below the composer box and its popup: egui's
        // CloseOnClickOutside auto-closes the slot and the harness mirrors
        // the composer's latch.
        let click = |pressed: bool| -> egui::RawInput {
            let mut input = raw_input();
            input.events.push(egui::Event::PointerButton {
                pos: egui::pos2(230.0, 560.0),
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            });
            input
        };
        let _ = frame_with_input(&ctx, &skills, &mut text, click(true));
        let _ = frame_with_input(&ctx, &skills, &mut text, click(false));
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert!(
            state.is_none(),
            "an outside click must dismiss for the unchanged draft"
        );
        // Editing reopens.
        text.push('b');
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert!(state.is_some(), "an edit must clear the latch");
    }

    /// Esc dismisses the picker and latches the draft; the latch survives
    /// idle frames (temp pruning) and an edit reopens.
    #[test]
    fn slash_popup_esc_latch_holds_until_the_draft_changes() {
        let ctx = egui::Context::default();
        let skills = library();

        let mut text = "/de".to_string();
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert!(state.is_some());
        // Escape: egui's popup handler closes the slot; the harness mirrors
        // the composer's close-detection latch (derive still returns Some on
        // the closing frame — the close is detected after the draw).
        let esc = {
            let mut input = raw_input();
            input.events.push(egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            });
            input
        };
        let (state, _) = frame_with_input(&ctx, &skills, &mut text, esc);
        assert!(state.is_some(), "the closing frame still derives state");
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert!(state.is_none(), "Esc must dismiss for the unchanged draft");
        // A few idle frames later it must still hold — derive re-touches the
        // latch every blocked frame, so temp pruning may not drop it.
        for _ in 0..4 {
            let (state, _) = frame_with(&ctx, &skills, &mut text);
            assert!(state.is_none(), "the latch must survive idle frames");
        }
        // Editing reopens.
        text.push('b');
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert!(state.is_some(), "an edit must clear the latch");
    }

    /// The selection resets to the top when the filter changes and clamps
    /// when the row count shrinks.
    #[test]
    fn slash_popup_selection_resets_on_filter_and_clamps() {
        let ctx = egui::Context::default();
        let skills = library();

        // Simulate the composer's Down arrow: store selection 1 for "de".
        ctx.data_mut(|d| d.insert_temp(sel_id(composer_id()), ("de".to_string(), 1usize)));
        let mut text = "/de".to_string();
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert_eq!(state.expect("picker open").selected, 1);

        // Filter change: selection restarts at the top.
        let mut text = "/d".to_string();
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert_eq!(state.expect("picker open").selected, 0);

        // Fewer rows than the stored index: clamped to the last row.
        ctx.data_mut(|d| d.insert_temp(sel_id(composer_id()), ("de".to_string(), 9usize)));
        let mut text = "/de".to_string();
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert_eq!(
            state.expect("picker open").selected,
            1,
            "the selection must clamp to the rows"
        );
    }

    /// `complete` replaces the token and carries over the tail: a bare
    /// prefix gains a trailing space (so the next keystroke edits the args),
    /// an existing tail keeps its content after exactly one space.
    #[test]
    fn slash_complete_appends_space_and_keeps_the_tail() {
        assert_eq!(complete("deploy", ""), "/deploy ");
        assert_eq!(complete("deploy", " prod"), "/deploy prod");
        // egui's TextEdit may already have turned the Enter into a newline
        // before the picker saw the draft.
        assert_eq!(complete("deploy", "\n"), "/deploy ");
        assert_eq!(complete("deploy", "\nprod"), "/deploy prod");
        // A trailing newline (Enter after typed args) must not ride along.
        assert_eq!(complete("deploy", "\nprod\n"), "/deploy prod");
        // Skill names may contain spaces — completion must not mangle them.
        assert_eq!(complete("deploy prod", ""), "/deploy prod ");
    }

    /// A leading-whitespace draft dispatches on send (the send path trims),
    /// so the picker must derive on the trimmed text — no whitespace draft
    /// may silently get no picker — and the completion rewrites the draft
    /// without carrying the leading blank.
    #[test]
    fn slash_popup_derives_on_leading_whitespace() {
        let ctx = egui::Context::default();
        let skills = library();

        let mut text = " /de".to_string();
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        let state = state.expect("a whitespace-prefixed draft must still open the picker");
        assert_eq!(state.filter, "de");
        assert_eq!(state.rest, "");
        assert_eq!(
            complete(state.rows[state.selected].name.as_str(), &state.rest),
            "/deploy ",
            "the completion must not carry the leading blank"
        );
    }

    /// Memory's popup slot is a single global slot (the SFTP breadcrumb
    /// popup shares it): our picker must neither steal an occupied slot nor
    /// treat the displacement as a user dismissal (no latch), and it
    /// recovers the moment the slot frees.
    #[test]
    fn slash_popup_yields_the_slot_to_another_popup() {
        let ctx = egui::Context::default();
        let skills = library();
        let cid = composer_id();
        let popup = popup_id(cid);
        let other = egui::Id::new("test_breadcrumb_popup");

        ctx.memory_mut(|m| m.open_popup(other));
        let mut text = "/de".to_string();
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert!(state.is_some(), "derive is independent of slot ownership");
        assert!(
            ctx.memory(|m| m.is_popup_open(other)),
            "the other popup keeps the slot"
        );
        assert!(
            !ctx.memory(|m| m.is_popup_open(popup)),
            "our picker must not steal the slot"
        );
        assert!(
            ctx.data(|d| d.get_temp::<String>(latch_id(cid)).is_none()),
            "displacement is not a dismissal — no latch"
        );

        // Once the slot frees, the picker opens normally.
        ctx.memory_mut(|m| m.close_popup());
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert!(state.is_some());
        assert!(
            ctx.memory(|m| m.is_popup_open(popup)),
            "the picker opens once the slot frees"
        );
    }

    /// The picker's ↑/↓ need composer focus, like the history engine and
    /// Enter: an unfocused composer must not move the highlight.
    #[test]
    fn slash_popup_arrows_require_composer_focus() {
        let ctx = egui::Context::default();
        let skills = library();
        let cid = composer_id();
        let arrow_down = || -> egui::RawInput {
            let mut input = raw_input();
            input.events.push(egui::Event::Key {
                key: egui::Key::ArrowDown,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            });
            input
        };

        let mut text = "/de".to_string();
        let _ = frame_with(&ctx, &skills, &mut text);
        // No focus was granted to the stand-in composer: the arrow must be
        // inert. The arrow handler writes the selection temp AFTER derive
        // reads it, so the effect of a frame's arrow is visible on the NEXT
        // frame — hence the trailing plain frame after every arrow.
        let _ = frame_with_input(&ctx, &skills, &mut text, arrow_down());
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert_eq!(
            state.expect("picker open").selected,
            0,
            "unfocused composer: arrows must not move the highlight"
        );

        // Focused composer: the same arrow moves the highlight down.
        // request_focus lands at the frame's end_pass, so one settling
        // frame must run before the arrow is seen with focus on.
        ctx.memory_mut(|m| m.request_focus(cid));
        let _ = frame_with(&ctx, &skills, &mut text);
        let _ = frame_with_input(&ctx, &skills, &mut text, arrow_down());
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert_eq!(
            state.expect("picker open").selected,
            1,
            "focused composer: the arrow moves the highlight"
        );
    }

    /// A row click completes the draft: the popup renders, the row is
    /// pressed and released over its id-registered rect, `draw_popup` reports
    /// the completion, and the mirror rewrites the draft wholesale.
    #[test]
    fn slash_popup_row_click_completes_the_draft() {
        let ctx = egui::Context::default();
        let skills = library();

        let mut text = "/de".to_string();
        // Two frames so the popup layout settles, then locate row 0.
        let _ = frame_with(&ctx, &skills, &mut text);
        let _ = frame_with(&ctx, &skills, &mut text);
        let row_rect = ctx
            .read_response(row_id(composer_id(), 0))
            .map(|r| r.rect)
            .expect("popup row 0 should be interactable by id");
        let center = row_rect.center();

        let click = |pressed: bool| -> egui::RawInput {
            let mut input = raw_input();
            input.events.push(egui::Event::PointerButton {
                pos: center,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            });
            input
        };
        let (_, press_offer) = frame_with_input(&ctx, &skills, &mut text, click(true));
        assert!(press_offer.is_none(), "a press alone must not complete");
        let (_, offered) = frame_with_input(&ctx, &skills, &mut text, click(false));
        assert_eq!(
            offered.as_deref(),
            Some("/deploy "),
            "clicking row 0 (deploy) must complete the draft"
        );
        assert_eq!(
            text, "/deploy ",
            "the completion must rewrite the draft with the trailing space"
        );
        // The completed token resolves to a single ci-exact skill: the next
        // frame closes the picker for good.
        let (state, _) = frame_with(&ctx, &skills, &mut text);
        assert!(state.is_none(), "the completed draft must hide the picker");
    }
}
