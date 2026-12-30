//! # SFTP Transfer Progress Bar
//!
//! This module contains the transfer progress bar rendering logic for the SFTP view,
//! plus the failed-transfer strip (Resume / Dismiss) shown after retries exhaust.

use crate::ui::i18n::Language;
use crate::ui::theme::ThemeColors;
use crate::ui::views::sftp::format::{format_file_size, format_transfer_speed};
use eframe::egui;
use portal::sftp::{FailedTransfer, TransferPhase, TransferProgress};

/// Render the transfer progress bar.
///
/// Returns `true` if the user clicked the stop button (cancel request).
pub fn render_transfer_progress(
    ui: &mut egui::Ui,
    progress: &TransferProgress,
    available: egui::Rect,
    theme: &ThemeColors,
    language: &Language,
) -> bool {
    // During a reconnect the bar freezes (bytes merged from the last-known
    // snapshot); the label swaps to the attempt counter and speed/ETA become
    // meaningless, so they read "--".
    let reconnecting = matches!(progress.phase, TransferPhase::Reconnecting { .. });
    let label = if reconnecting {
        match progress.phase {
            TransferPhase::Reconnecting {
                attempt,
                max_attempts,
            } => language.tf("reconnecting", &format!("{}/{}", attempt, max_attempts)),
            _ => unreachable!(),
        }
    } else if progress.is_upload {
        language.tf("uploading", &progress.filename)
    } else {
        language.tf("downloading", &progress.filename)
    };
    let pct = if progress.total_bytes > 0 {
        progress.bytes_transferred as f32 / progress.total_bytes as f32
    } else {
        0.0
    };

    // Format speed ("--" while the link is down — nothing is moving)
    let speed_str = if reconnecting {
        "--".to_string()
    } else {
        format_transfer_speed(progress.speed_bps())
    };
    // Format transferred / total
    let size_str = format!(
        "{} / {}",
        format_file_size(progress.bytes_transferred),
        format_file_size(progress.total_bytes),
    );

    let bar_h = 40.0;
    let bar_area = egui::Rect::from_min_size(
        egui::pos2(available.min.x, available.max.y - bar_h),
        egui::vec2(available.width(), bar_h),
    );
    ui.painter().rect_filled(bar_area, 0.0, theme.bg_elevated);

    let pad_x = 12.0;
    let stop_size = 20.0;
    let stop_right_pad = 10.0;
    let content_right = bar_area.max.x - stop_size - stop_right_pad * 2.0;

    // ── Row 1: label + info text + stop button ──
    let row1_cy = bar_area.min.y + bar_h * 0.30;

    // Label: "Uploading filename" / "Reconnecting attempt n/5"
    let label_galley = ui.painter().layout_no_wrap(
        label.clone(),
        egui::FontId::proportional(12.0),
        if reconnecting {
            theme.warning
        } else {
            theme.fg_primary
        },
    );
    let label_w = label_galley.size().x;
    ui.painter().galley(
        egui::pos2(
            bar_area.min.x + pad_x,
            row1_cy - label_galley.size().y / 2.0,
        ),
        label_galley,
        theme.fg_primary,
    );

    // Info text (right-aligned, left of stop button): %  speed  size  ETA
    let eta_str = if reconnecting {
        "--".to_string()
    } else {
        progress.eta_string().unwrap_or_else(|| "--:--".to_string())
    };
    let info_text = format!(
        "{:.0}%   {}   {}   {}",
        pct * 100.0,
        speed_str,
        size_str,
        eta_str
    );
    let info_galley =
        ui.painter()
            .layout_no_wrap(info_text, egui::FontId::proportional(11.0), theme.fg_dim);
    let info_x =
        (content_right - info_galley.size().x).max(bar_area.min.x + pad_x + label_w + 12.0);
    ui.painter().galley(
        egui::pos2(info_x, row1_cy - info_galley.size().y / 2.0),
        info_galley,
        theme.fg_dim,
    );

    // Stop button (vertically centered in bar)
    let stop_rect = egui::Rect::from_min_size(
        egui::pos2(
            bar_area.max.x - stop_size - stop_right_pad,
            bar_area.center().y - stop_size / 2.0,
        ),
        egui::vec2(stop_size, stop_size),
    );
    let stop_resp = ui.allocate_rect(stop_rect, egui::Sense::click());
    let stop_color = if stop_resp.hovered() {
        theme.red
    } else {
        theme.fg_dim
    };
    // Stop stays a solid filled square — it's a fill semantic (like a media
    // stop button), not a stroke icon.
    ui.painter().rect_filled(
        stop_rect.shrink(3.0),
        crate::ui::tokens::RADIUS_SM,
        stop_color,
    );
    let should_cancel = stop_resp
        .on_hover_text(language.t("stop_transfer"))
        .clicked();

    // ── Row 2: full-width progress bar ──
    let row2_cy = bar_area.min.y + bar_h * 0.75;
    let pb_h = 6.0;
    let pb_rect = egui::Rect::from_min_size(
        egui::pos2(bar_area.min.x + pad_x, row2_cy - pb_h / 2.0),
        egui::vec2(content_right - bar_area.min.x - pad_x, pb_h),
    );
    ui.painter().rect_filled(pb_rect, 3.0, theme.border);
    let filled = egui::Rect::from_min_size(
        pb_rect.min,
        egui::vec2(pb_rect.width() * pct, pb_rect.height()),
    );
    // Warning color while reconnecting — the bar is frozen, not healthy.
    ui.painter().rect_filled(
        filled,
        3.0,
        if reconnecting {
            theme.warning
        } else {
            theme.accent
        },
    );

    should_cancel
}

/// Action requested by the failed-transfer strip.
#[derive(Debug, PartialEq, Eq)]
pub enum FailedStripAction {
    None,
    Resume,
    Dismiss,
}

/// Render the failed-transfer strip: what died, why, and a one-click Resume.
///
/// Sits at the bottom of the panel (below the progress bar zone). Returns the
/// action the user requested.
pub fn render_transfer_failed(
    ui: &mut egui::Ui,
    failed: &FailedTransfer,
    available: egui::Rect,
    theme: &ThemeColors,
    language: &Language,
) -> FailedStripAction {
    let strip_h = 28.0;
    let strip_area = egui::Rect::from_min_size(
        egui::pos2(available.min.x, available.max.y - strip_h),
        egui::vec2(available.width(), strip_h),
    );
    ui.painter().rect_filled(strip_area, 0.0, theme.bg_elevated);

    let pad_x = 12.0;
    let btn_w = 64.0;
    let btn_h = 18.0;
    let btn_pad = 10.0;

    // Resume button (right edge), then the X dismiss button to its left.
    let resume_rect = egui::Rect::from_min_size(
        egui::pos2(
            strip_area.max.x - btn_w - btn_pad,
            strip_area.center().y - btn_h / 2.0,
        ),
        egui::vec2(btn_w, btn_h),
    );
    let resume_resp = ui.allocate_rect(resume_rect, egui::Sense::click());
    ui.painter().rect_filled(
        resume_rect,
        crate::ui::tokens::RADIUS_SM,
        if resume_resp.hovered() {
            theme.border
        } else {
            egui::Color32::TRANSPARENT
        },
    );
    paint_centered_text(
        ui,
        resume_rect,
        language.t("resume_transfer"),
        12.0,
        theme.accent,
    );
    let mut action = if resume_resp.clicked() {
        FailedStripAction::Resume
    } else {
        FailedStripAction::None
    };

    let x_size = 16.0;
    let x_rect = egui::Rect::from_min_size(
        egui::pos2(
            resume_rect.min.x - x_size - btn_pad,
            strip_area.center().y - x_size / 2.0,
        ),
        egui::vec2(x_size, x_size),
    );
    let x_resp = ui.allocate_rect(x_rect, egui::Sense::click());
    paint_centered_text(
        ui,
        x_rect,
        "✕",
        11.0,
        if x_resp.hovered() {
            theme.fg_primary
        } else {
            theme.fg_dim
        },
    );
    if x_resp.clicked() {
        action = FailedStripAction::Dismiss;
    }

    // Label: "Transfer failed: {name}" + the underlying error, truncated.
    let msg_right = x_rect.min.x - btn_pad;
    let msg = format!(
        "{}: {} — {}",
        language.t("transfer_failed"),
        failed.job.display_name(),
        failed.error
    );
    let max_w = (msg_right - strip_area.min.x - pad_x).max(0.0);
    let msg_galley = ui.painter().layout(
        msg.clone(),
        egui::FontId::proportional(11.0),
        theme.warning,
        max_w,
    );
    ui.painter().galley(
        egui::pos2(
            strip_area.min.x + pad_x,
            strip_area.center().y - msg_galley.size().y / 2.0,
        ),
        msg_galley,
        theme.warning,
    );

    action
}

/// Paint `text` centered in `rect` at the given size/color.
fn paint_centered_text(
    ui: &egui::Ui,
    rect: egui::Rect,
    text: &str,
    size: f32,
    color: egui::Color32,
) {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_string(), egui::FontId::proportional(size), color);
    ui.painter().galley(
        egui::pos2(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        color,
    );
}
