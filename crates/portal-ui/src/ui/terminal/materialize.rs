//! The egui half of the draw boundary: turn [`DrawCmd`]s into painter calls.
//!
//! This module is deliberately dumb — it holds no layout math and makes no
//! rendering decisions. Everything about *what* to paint (geometry, colors,
//! order) was decided by `portal::terminal::draw::build_draw_commands` in the
//! toolkit-free core; this loop only knows *how* each primitive maps onto
//! egui. The one non-trivial piece is the two-path text rendering, which is
//! transplanted verbatim from the original renderer:
//!
//! - Narrow runs use `Painter::text` anchored at the run box's vertical
//!   center (`LEFT_CENTER`).
//! - Wide (CJK) runs must build a galley and pin it at the run origin,
//!   vertically centered by the galley's own height: `Painter::text` places
//!   glyphs at `(x + left_bearing, …)`, and CJK fallback fonts have non-zero,
//!   font-dependent bearings that made the visual position drift off the
//!   grid column. See the original renderer's "FIX 2" comment — collapsing
//!   this path reintroduces the drift.
//!
//! Both paths clip to `painter clip ∩ run box` so a CJK glyph whose advance
//! differs from `2 × char_width` cannot bleed into neighboring cells.

use eframe::egui;

use super::super::theme::ThemeColors;
use portal::terminal::draw::{self, DrawCmd, DrawPalette, DrawRect, Rgba};

/// Materialize the command list onto `painter`, in list order (painters are
/// order-preserving, so the flat list reproduces the original layering).
pub(crate) fn materialize_commands(
    ui: &egui::Ui,
    painter: &egui::Painter,
    font_id: &egui::FontId,
    cmds: &[DrawCmd],
) {
    for cmd in cmds {
        match cmd {
            DrawCmd::Rect {
                rect,
                rounding,
                color,
            } => {
                painter.rect_filled(egui_rect(rect), *rounding, rgba(*color));
            }
            DrawCmd::Line {
                from,
                to,
                width,
                color,
            } => {
                painter.line_segment(
                    [egui::pos2(from.0, from.1), egui::pos2(to.0, to.1)],
                    egui::Stroke::new(*width, rgba(*color)),
                );
            }
            DrawCmd::Text {
                rect,
                text,
                color,
                wide,
                ..
            } => {
                let run_rect = egui_rect(rect);
                // Per-command clip (do NOT hoist: the painter's clip rect is
                // read per Text, exactly as the original did per run).
                let clip = painter.clip_rect().intersect(run_rect);
                let clipped = painter.with_clip_rect(clip);
                let color = rgba(*color);
                if *wide {
                    let galley =
                        ui.fonts(|f| f.layout_no_wrap(text.clone(), font_id.clone(), color));
                    // Vertically centre the galley within the run box.
                    let gy = rect.y + (rect.h - galley.size().y) * 0.5;
                    clipped.galley(egui::pos2(rect.x, gy), galley, color);
                } else {
                    clipped.text(
                        egui::pos2(rect.x, rect.y + rect.h * 0.5),
                        egui::Align2::LEFT_CENTER,
                        text,
                        font_id.clone(),
                        color,
                    );
                }
            }
        }
    }
}

/// The single `ThemeColors` → [`DrawPalette`] conversion site. Theme-derived
/// alphas are applied here using the core's constants so the numbers have one
/// home; the attribute-derived dim alpha is applied core-side (it depends on
/// the run, not the theme).
pub(crate) fn draw_palette(theme: &ThemeColors) -> DrawPalette {
    fn with(c: egui::Color32, a: u8) -> Rgba {
        (c.r(), c.g(), c.b(), a)
    }
    DrawPalette {
        selection: with(theme.accent, draw::SELECTION_ALPHA),
        search_match: with(theme.search_match, draw::SEARCH_MATCH_ALPHA),
        search_match_current: with(theme.search_match_current, draw::SEARCH_MATCH_CURRENT_ALPHA),
        cursor: with(theme.cursor_color, 255),
        cursor_unfocused: with(theme.cursor_color, draw::CURSOR_UNFOCUSED_ALPHA),
        url_underline: with(theme.accent, 255),
    }
}

fn egui_rect(rect: &DrawRect) -> egui::Rect {
    egui::Rect::from_min_size(egui::pos2(rect.x, rect.y), egui::vec2(rect.w, rect.h))
}

fn rgba(c: Rgba) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(c.0, c.1, c.2, c.3)
}
