//! The draggable AI orb in a terminal tab's bottom-right corner: clicking
//! it opens the chat drawer; dragging repositions it (the offset is
//! persisted by the caller).

use crate::ui::icons::{self, Icon, IconStyle};
use eframe::egui;

/// Radius (px) of the draggable orb.
pub const ORB_RADIUS: f32 = 15.0;
/// Offset from the tab area's bottom-right corner.
pub const ORB_MARGIN: f32 = 20.0;

/// Render the draggable orb in the bottom-right of a tab's terminal area.
///
/// The persisted offset is a toolkit-neutral `(f32, f32)` (it lives on
/// `AiChatState`, which the model crate owns) — this adapter converts at its
/// own boundary.
///
/// Returns `(clicked, new_offset)`:
/// - `clicked` — a clean click (no drag) that should open the drawer.
/// - `new_offset` — the absolute drag offset to persist.
pub fn render_orb(
    ctx: &egui::Context,
    tab_rect: egui::Rect,
    theme: &crate::ui::ThemeColors,
    prev_offset: (f32, f32),
) -> (bool, (f32, f32)) {
    let prev_offset = egui::vec2(prev_offset.0, prev_offset.1);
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

    (opened, (offset.x, offset.y))
}
