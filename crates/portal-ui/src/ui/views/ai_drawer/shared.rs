//! Helpers shared by more than one drawer surface: the layout constants,
//! the bubble chrome, the floating scroll style, the right-click message
//! menu, and path truncation. Kept in one place so the render clusters can
//! stay independent of each other.

use crate::ui::tokens as tk;
use eframe::egui;

/// Horizontal inset used by the drawer content so text never touches the edge.
pub(super) const PAD: f32 = 16.0;
/// Vertical space between consecutive chat entries so bubbles don't stick together.
pub(super) const BUBBLE_GAP: f32 = 14.0;
/// Fraction of the drawer's content width a bubble is allowed to span before
/// wrapping. Both user-sent and assistant-reply bubbles share this so their
/// horizontal blank gaps stay consistent. Less than 1.0 gives the bubble a
/// little breathing room on the far side; short content still shrink-wraps.
pub(super) const BUBBLE_WIDTH_FRAC: f32 = 0.82;
/// Horizontal padding the bubble frame adds on both sides (left + right).
pub(super) const BUBBLE_PAD_X2: f32 = 28.0;

/// Max width a bubble may span, shared by user-sent and assistant-reply bubbles
/// so wrapped lines leave the same trailing blank on both. Short content still
/// shrink-wraps below this cap.
pub(super) fn bubble_max_width(ui: &egui::Ui) -> f32 {
    ui.available_width() * BUBBLE_WIDTH_FRAC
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
pub(super) fn message_menu(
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
pub(super) fn thin_floating_scroll(ui: &mut egui::Ui) {
    ui.style_mut().spacing.scroll.floating = true;
    ui.style_mut().spacing.scroll.floating_width = 3.0;
    ui.style_mut().spacing.scroll.bar_width = 3.0;
    ui.style_mut().spacing.scroll.bar_inner_margin = 0.0;
    ui.style_mut().spacing.scroll.bar_outer_margin = 0.0;
}

pub(super) fn bubble_frame(fill: egui::Color32) -> egui::Frame {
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

/// Middle-truncate a path to roughly `max` characters so long targets don't
/// blow out the tool card layout.
pub(crate) fn shorten_path(path: &str, max: usize) -> String {
    let count = path.chars().count();
    if count <= max {
        return path.to_string();
    }
    let keep = max / 2;
    let head: String = path.chars().take(keep).collect();
    let tail: String = path.chars().skip(count - keep).collect();
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui;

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
}
