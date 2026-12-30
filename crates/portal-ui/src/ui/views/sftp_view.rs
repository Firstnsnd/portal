//! # SFTP View
//!
//! Rendering for the SFTP (file transfer) page with dual-panel file browser.

use eframe::egui;

// Import SFTP view components from subdirectory
use crate::ui::icons;
use crate::ui::icons::{entry_icon, Icon, IconStyle};
use crate::ui::pane::AppWindow;
use crate::ui::pane_view::{ViewActions, WindowContext};
use crate::ui::tokens::{self, DIALOG_WIDTH_SM};
use crate::ui::types::sftp_types::{
    SftpConfirmDelete, SftpContextMenu, SftpErrorDialog, SftpNewFileDialog, SftpNewFolderDialog,
    SftpPanel, SftpRenameDialog,
};
use crate::ui::views::sftp::drop_logic::{
    execute_transfer_plan, os_drop_target_for, panel_dirs_for, plan_in_app_drop,
    resolve_os_drop_target, should_start_os_drag, OsDropResolution,
};
use crate::ui::views::sftp::editor::{
    execute_editor_save, open_editor_in_side, render_embedded_editor, EditorOutput,
};
use crate::ui::views::sftp::paste::{
    capture_clipboard, execute_paste, handle_clipboard_request, paste_target_ready,
};
use crate::ui::views::sftp::progress::{render_transfer_failed, FailedStripAction};
use crate::ui::views::sftp::render_transfer_progress;
use crate::ui::views::sftp::{apply_selection_action, render_breadcrumbs, render_file_panel};
use crate::ui::views::sftp::{ClipboardRequest, DragPayload, MoveToDirRequest, SelectionAction};
use crate::ui::widgets;
use portal::sftp::drag_out::{begin_file_promise_drag, PromiseSpec};
use portal::sftp::drop_planner::{plan_os_drop, DropSide};
use portal::sftp::{SftpConnectionState, SftpEntryKind};

/// Map a visible-listing index to its entry. Selection indices across the
/// SFTP view index the *visible* listing (what the panel rendered), so every
/// consumer resolves entries through [`portal::sftp::visible_indices`] output.
fn visible_entry<'a>(
    entries: &'a [portal::sftp::SftpEntry],
    visible: &[u32],
    i: usize,
) -> Option<&'a portal::sftp::SftpEntry> {
    visible.get(i).and_then(|&vi| entries.get(vi as usize))
}

/// Build the message body for the directory-transfer completion dialog:
/// the skipped tally plus the capped per-file failure list.
fn summary_dialog_message(
    summary: &portal::sftp::TransferSummary,
    language: &crate::ui::i18n::Language,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    if summary.files_skipped > 0 {
        lines.push(language.tf("skipped_existing", &summary.files_skipped.to_string()));
    }
    if !summary.failed.is_empty() {
        lines.push(language.t("failed_files").to_string());
        for f in &summary.failed {
            lines.push(format!("• {} — {}", f.path, f.error));
        }
    }
    if summary.failed_beyond_cap > 0 {
        lines.push(language.tf("and_more_files", &summary.failed_beyond_cap.to_string()));
    }
    lines.join("\n")
}

/// Render SFTP view for this window
pub fn render_sftp_view(
    window: &mut AppWindow,
    ui: &mut egui::Ui,
    cx: &mut WindowContext,
) -> ViewActions {
    // Configure text cursor for smoother appearance
    ui.ctx().style_mut(|style| {
        style.visuals.text_cursor.stroke = egui::Stroke::new(2.0, cx.theme.fg_primary);
        style.visuals.text_cursor.blink = true;
        style.visuals.text_cursor.on_duration = 0.48;
        style.visuals.text_cursor.off_duration = 0.32;
    });

    // ── Split the full area into left / divider / right ──
    let available = ui.available_rect_before_wrap();
    let divider_x = available.min.x + available.width() / 2.0;
    let panel_w = (available.width() - 1.0) / 2.0;

    let left_panel_rect =
        egui::Rect::from_min_size(available.min, egui::vec2(panel_w, available.height()));
    let right_panel_rect = egui::Rect::from_min_size(
        egui::pos2(divider_x + 1.0, available.min.y),
        egui::vec2(panel_w, available.height()),
    );

    // Draw the vertical divider as a 1px hairline
    let divider_rect = egui::Rect::from_min_size(
        egui::pos2(divider_x, available.min.y),
        egui::vec2(1.0, available.height()),
    );
    ui.painter()
        .rect_filled(divider_rect, 0.0, cx.theme.divider);

    let mut local_left_navigate_to: Option<String> = None;
    let mut local_left_selection_action: Option<SelectionAction> = None;
    let mut local_right_navigate_to: Option<String> = None;
    let mut local_right_selection_action: Option<SelectionAction> = None;
    let mut remote_navigate_to: Option<String> = None;
    let mut remote_selection_action: Option<SelectionAction> = None;
    let mut left_remote_navigate_to: Option<String> = None;
    let mut left_remote_selection_action: Option<SelectionAction> = None;
    let mut local_left_toggle_hidden = false;
    let mut local_right_toggle_hidden = false;
    let mut local_left_ctx_menu_req: Option<(egui::Pos2, Option<usize>)> = None;
    let mut local_right_ctx_menu_req: Option<(egui::Pos2, Option<usize>)> = None;
    let mut remote_ctx_menu_req: Option<(egui::Pos2, Option<usize>)> = None;
    let mut left_remote_ctx_menu_req: Option<(egui::Pos2, Option<usize>)> = None;
    let mut local_left_open_file_req: Option<usize> = None;
    let mut local_right_open_file_req: Option<usize> = None;
    let mut remote_open_file_req: Option<usize> = None;
    let mut left_remote_open_file_req: Option<usize> = None;
    let mut local_left_delete_request = false;
    let mut local_right_delete_request = false;
    let mut remote_delete_request = false;
    let mut left_remote_delete_request = false;
    let mut local_left_move_to_dir: Option<MoveToDirRequest> = None;
    let mut local_right_move_to_dir: Option<MoveToDirRequest> = None;
    let mut remote_move_to_dir: Option<MoveToDirRequest> = None;
    let mut left_remote_move_to_dir: Option<MoveToDirRequest> = None;
    let mut local_left_clipboard_req: Option<ClipboardRequest> = None;
    let mut local_right_clipboard_req: Option<ClipboardRequest> = None;
    let mut remote_clipboard_req: Option<ClipboardRequest> = None;
    let mut left_remote_clipboard_req: Option<ClipboardRequest> = None;
    let mut remote_refresh_request = false;
    let mut left_cancel_connect_request = false;
    let mut right_cancel_connect_request = false;
    let mut open_terminal_at: Option<String> = None;

    // Detect panel focus from mouse clicks
    if ui.ctx().input(|i| i.pointer.any_pressed()) {
        if let Some(pos) = ui.ctx().input(|i| i.pointer.hover_pos()) {
            if left_panel_rect.contains(pos) {
                window.sftp_active_panel_is_local = true;
                window.sftp_active_side_left = true;
            } else if right_panel_rect.contains(pos) {
                window.sftp_active_panel_is_local = false;
                window.sftp_active_side_left = false;
            }
        }
    }

    // Halves currently occupied by an embedded editor (no drop target and no
    // file-panel keyboard shortcuts there).
    let left_editor_open = window.sftp_editor_left.is_some();
    let right_editor_open = window.sftp_editor_right.is_some();

    // ── OS-level drop intake (Finder → panel) ──
    // DroppedFile events are a one-frame pulse from egui-winit; take them
    // once here. A half occupied by an embedded editor is not a drop target.
    let dropped: Vec<std::path::PathBuf> = ui.ctx().input(|i| {
        i.raw
            .dropped_files
            .iter()
            .filter_map(|f| f.path.clone())
            .collect()
    });
    if !dropped.is_empty() {
        if let Some(pos) = ui.ctx().input(|i| i.pointer.hover_pos()) {
            let active_hint = if window.sftp_active_side_left {
                DropSide::Left
            } else {
                DropSide::Right
            };
            let side = resolve_os_drop_target(pos, left_panel_rect, right_panel_rect, active_hint);
            let editor_covers_target = match side {
                DropSide::Left => left_editor_open,
                DropSide::Right => right_editor_open,
            };
            if !editor_covers_target {
                match os_drop_target_for(window, side) {
                    OsDropResolution::Target(target) => {
                        let plan =
                            plan_os_drop(&dropped, &target, |p: &std::path::Path| p.is_dir());
                        if let Some(detail) = execute_transfer_plan(window, &plan) {
                            window.sftp_error_dialog = Some(SftpErrorDialog {
                                title: cx.language.t("drop_not_connected").to_string(),
                                message: detail,
                            });
                        }
                    }
                    OsDropResolution::DisconnectedRemote => {
                        let names: Vec<String> = dropped
                            .iter()
                            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                            .collect();
                        window.sftp_error_dialog = Some(SftpErrorDialog {
                            title: cx.language.t("drop_not_connected").to_string(),
                            message: names.join(", "),
                        });
                    }
                }
            }
        }
    }

    // ── LEFT PANEL: Local or Remote ──
    let mut left_connect_host: Option<usize> = None;
    let mut left_disconnect_request = false;
    let mut left_toggle_hidden_files = false;
    let mut left_remote_reconnect_request = false;
    let mut left_editor_output: Option<EditorOutput> = None;
    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(left_panel_rect), |ui| {
        // An embedded editor replaces the whole half while it's open.
        if let Some(editor) = window.sftp_editor_left.as_mut() {
            left_editor_output = Some(render_embedded_editor(editor, "left", ui, cx));
        } else if window.left_panel_is_local {
            // ── LEFT PANEL: Local ──
            // Path bar with breadcrumbs
            egui::Frame {
                fill: cx.theme.bg_secondary,
                inner_margin: egui::Margin::symmetric(8.0, 6.0),
                stroke: egui::Stroke::NONE,
                ..Default::default()
            }
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    // Back button
                    if widgets::icon_button(ui, cx.theme, Icon::ArrowLeft, IconStyle::TOOLBAR, cx.theme.accent, None)
                        .on_hover_text(cx.language.t("back"))
                        .clicked()
                    {
                        local_left_navigate_to = Some("..".to_string());
                    }
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(cx.language.t("local")).color(cx.theme.fg_dim).size(13.0).strong());
                    ui.add_space(4.0);
                    // Breadcrumb path
                    render_breadcrumbs(ui, &window.local_browser_left.current_path, &mut local_left_navigate_to, true, cx.theme);
                    // Refresh + switch to remote button (right-aligned)
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // Switch to remote button
                        if widgets::icon_button(ui, cx.theme, Icon::ArrowDownUp, IconStyle::TOOLBAR, cx.theme.accent, None)
                            .on_hover_text(cx.language.t("switch_to_remote"))
                            .clicked()
                        {
                            window.left_panel_is_local = false;
                        }
                        ui.add_space(8.0);
                        // Show/Hide hidden files toggle
                        let toggle_text = if window.local_browser_left.show_hidden_files {
                            cx.language.t("hide_hidden_files")
                        } else {
                            cx.language.t("show_hidden_files")
                        };
                        let (eye, eye_color) = if window.local_browser_left.show_hidden_files {
                            (Icon::Eye, cx.theme.accent)
                        } else {
                            (Icon::EyeOff, cx.theme.fg_dim)
                        };
                        if widgets::icon_button(ui, cx.theme, eye, IconStyle::TOOLBAR, eye_color, None)
                            .on_hover_text(toggle_text)
                            .clicked()
                        {
                            local_left_toggle_hidden = true;
                        }
                        ui.add_space(8.0);
                        let is_refreshing = window.sftp_local_left_refresh_start
                            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(300));
                        if is_refreshing {
                            ui.spinner();
                            ui.ctx().request_repaint();
                        } else {
                            window.sftp_local_left_refresh_start = None;
                            if widgets::icon_button(ui, cx.theme, Icon::RefreshCw, IconStyle::TOOLBAR, cx.theme.accent, None)
                                .clicked()
                            {
                                window.sftp_local_left_refresh_start = Some(std::time::Instant::now());
                                window.local_browser_left.refresh_background();
                            }
                        }
                    });
                });
            });

            let visible = portal::sftp::visible_indices(
                &window.local_browser_left.entries,
                window.local_browser_left.show_hidden_files,
            );
            render_file_panel(
                ui,
                &window.local_browser_left.entries,
                &visible,
                &window.local_browser_left.selection,
                &mut local_left_navigate_to,
                &mut local_left_selection_action,
                true,
                SftpPanel::LeftLocal,
                &window.local_browser_left.current_path,
                cx.theme,
                &mut local_left_ctx_menu_req,
                &mut local_left_open_file_req,
                &mut local_left_delete_request,
                window.sftp_active_panel_is_local,
                &cx.language,
                "local_left_scroll",
                left_editor_open,
                &mut local_left_move_to_dir,
                &mut local_left_clipboard_req,
            );
        } else {
            // ── LEFT PANEL: Remote (independent connection) ──
            let sftp_left_remote_refresh_start = window.sftp_left_remote_refresh_start;
            let sftp_active_panel_is_local = window.sftp_active_panel_is_local;

            match window.sftp_browser_left.as_mut() {
                None => {
                    // ── No connection: show host list ──
                    egui::Frame {
                        fill: cx.theme.bg_secondary,
                        inner_margin: egui::Margin::symmetric(8.0, 6.0),
                        stroke: egui::Stroke::NONE,
                        ..Default::default()
                    }
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(cx.language.t("remote_select")).color(cx.theme.fg_dim).size(13.0).strong());
                            ui.allocate_space(egui::vec2(ui.available_width(), 0.0));
                        });
                    });

                    egui::ScrollArea::vertical()
                        .id_salt("sftp_left_host_list")
                        .show(ui, |ui| {
                        ui.add_space(8.0);
                        let row_h = 44.0;

                        // ── Local entry (fixed at top) ──
                        let width = ui.available_width();
                        let (rect, resp) = ui.allocate_exact_size(
                            egui::vec2(width, row_h),
                            egui::Sense::click(),
                        );
                        if resp.hovered() {
                            ui.painter().rect_filled(rect, 0.0, cx.theme.hover_bg);
                        }
                        icons::paint_left_centered(
                            ui.painter(),
                            egui::pos2(rect.min.x + 16.0, rect.center().y),
                            Icon::FolderOpen,
                            IconStyle::NAV,
                            cx.theme.accent,
                        );
                        ui.painter().text(
                            egui::pos2(rect.min.x + 38.0, rect.center().y - 7.0),
                            egui::Align2::LEFT_CENTER,
                            cx.language.t("local"),
                            egui::FontId::proportional(13.0),
                            cx.theme.fg_primary,
                        );
                        ui.painter().text(
                            egui::pos2(rect.min.x + 38.0, rect.center().y + 8.0),
                            egui::Align2::LEFT_CENTER,
                            format!("/{}", window.local_browser_left.current_path.split('/').next_back().unwrap_or("")),
                            egui::FontId::proportional(10.0),
                            cx.theme.fg_dim,
                        );
                        if resp.clicked() {
                            window.left_panel_is_local = true;
                        }

                        ui.add_space(4.0);

                        // ── SSH hosts ──
                        for (i, host) in cx.hosts.iter().enumerate() {
                            if host.is_local { continue; }
                            let width = ui.available_width();
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(width, row_h),
                                egui::Sense::click(),
                            );
                            if resp.hovered() {
                                ui.painter().rect_filled(rect, 0.0, cx.theme.hover_bg);
                            }
                            icons::paint_left_centered(
                                ui.painter(),
                                egui::pos2(rect.min.x + 16.0, rect.center().y),
                                Icon::Server,
                                IconStyle::NAV,
                                cx.theme.accent,
                            );
                            ui.painter().text(
                                egui::pos2(rect.min.x + 38.0, rect.center().y - 7.0),
                                egui::Align2::LEFT_CENTER,
                                &host.name,
                                egui::FontId::proportional(13.0),
                                cx.theme.fg_primary,
                            );
                            let detail = if host.username.is_empty() {
                                format!("{}:{}", host.host, host.port)
                            } else {
                                format!("{}@{}:{}", host.username, host.host, host.port)
                            };
                            ui.painter().text(
                                egui::pos2(rect.min.x + 38.0, rect.center().y + 8.0),
                                egui::Align2::LEFT_CENTER,
                                detail,
                                egui::FontId::proportional(10.0),
                                cx.theme.fg_dim,
                            );
                            if resp.clicked() {
                                left_connect_host = Some(i);
                            }
                        }
                        if cx.hosts.iter().all(|h| h.is_local) {
                            ui.add_space(20.0);
                            let width = ui.available_width();
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(width, 40.0),
                                egui::Sense::hover(),
                            );
                            ui.painter().text(
                                egui::pos2(rect.min.x + 16.0, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                "No SSH hosts configured.\nAdd one from the Hosts page.",
                                egui::FontId::proportional(12.0),
                                cx.theme.fg_dim,
                            );
                        }
                    });
                }
                Some(browser) => {
                    match &browser.state {
                        SftpConnectionState::Connecting => {
                            egui::Frame {
                                fill: cx.theme.bg_secondary,
                                inner_margin: egui::Margin::symmetric(8.0, 6.0),
                                stroke: egui::Stroke::NONE,
                                ..Default::default()
                            }
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(cx.language.t("remote")).color(cx.theme.fg_dim).size(13.0).strong());
                                    ui.allocate_space(egui::vec2(ui.available_width(), 0.0));
                                });
                            });
                            ui.vertical_centered(|ui| {
                                ui.add_space(40.0);
                                ui.label(
                                    egui::RichText::new(cx.language.t("connecting"))
                                        .color(cx.theme.fg_dim)
                                        .size(14.0),
                                );
                                ui.add_space(12.0);
                                if ui.add(
                                    egui::Button::new(egui::RichText::new(cx.language.t("cancel")).color(cx.theme.red).size(13.0))
                                        .frame(false)
                                ).clicked() {
                                    left_cancel_connect_request = true;
                                }
                            });

                            // 2FA: render the keyboard-interactive challenge
                            // while the remote panel is still connecting.
                            if let Some(prompt) = browser.auth_prompt.pending() {
                                let ui_action = crate::ui::terminal::auth_prompt_ui::render_auth_prompt_window(
                                    ui.ctx(),
                                    "sftp_left_2fa",
                                    &browser.auth_prompt,
                                    &prompt,
                                    cx.theme,
                                    &cx.language,
                                );
                                if ui_action == crate::ui::terminal::auth_prompt_ui::AuthPromptUiAction::Cancelled {
                                    left_cancel_connect_request = true;
                                }
                            }
                        }
                        SftpConnectionState::Error(e) => {
                            let err = e.clone();
                            egui::Frame {
                                fill: cx.theme.bg_secondary,
                                inner_margin: egui::Margin::symmetric(8.0, 6.0),
                                stroke: egui::Stroke::NONE,
                                ..Default::default()
                            }
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(cx.language.t("remote")).color(cx.theme.fg_dim).size(13.0).strong());
                                    ui.allocate_space(egui::vec2(ui.available_width(), 0.0));
                                });
                            });
                            ui.vertical_centered(|ui| {
                                ui.add_space(40.0);
                                ui.label(egui::RichText::new(cx.language.t("connection_failed")).color(cx.theme.red).size(14.0).strong());
                                ui.add_space(6.0);
                                ui.label(egui::RichText::new(&err).color(cx.theme.fg_dim).size(12.0));
                                ui.add_space(12.0);
                                if ui.add(
                                    egui::Button::new(egui::RichText::new(cx.language.t("back")).color(cx.theme.accent).size(13.0))
                                        .frame(false)
                                ).clicked() {
                                    left_cancel_connect_request = true;
                                }
                            });
                        }
                        SftpConnectionState::Connected => {
                            let is_refreshing = sftp_left_remote_refresh_start
                                .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(300));
                            let mut left_remote_refresh_request = false;

                            egui::Frame {
                                fill: cx.theme.bg_secondary,
                                inner_margin: egui::Margin::symmetric(8.0, 6.0),
                                stroke: egui::Stroke::NONE,
                                ..Default::default()
                            }
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    if widgets::icon_button(ui, cx.theme, Icon::ArrowLeft, IconStyle::TOOLBAR, cx.theme.accent, None)
                                        .on_hover_text(cx.language.t("back"))
                                        .clicked()
                                    {
                                        left_remote_navigate_to = Some("..".to_string());
                                    }
                                    ui.add_space(4.0);
                                    ui.label(egui::RichText::new(cx.language.tf("remote_host", &browser.host_name)).color(cx.theme.fg_dim).size(13.0).strong());
                                    ui.add_space(4.0);
                                    let current_path_clone = browser.current_path.clone();
                                    render_breadcrumbs(ui, &current_path_clone, &mut left_remote_navigate_to, false, cx.theme);
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if widgets::icon_button(ui, cx.theme, Icon::Unplug, IconStyle::TOOLBAR, cx.theme.red, None)
                                            .on_hover_text(cx.language.t("disconnect"))
                                            .clicked()
                                        {
                                            left_disconnect_request = true;
                                        }
                                        ui.add_space(8.0);
                                        let toggle_text = if browser.show_hidden_files {
                                            cx.language.t("hide_hidden_files")
                                        } else {
                                            cx.language.t("show_hidden_files")
                                        };
                                        let (eye, eye_color) = if browser.show_hidden_files {
                                            (Icon::Eye, cx.theme.accent)
                                        } else {
                                            (Icon::EyeOff, cx.theme.fg_dim)
                                        };
                                        if widgets::icon_button(ui, cx.theme, eye, IconStyle::TOOLBAR, eye_color, None)
                                            .on_hover_text(toggle_text)
                                            .clicked()
                                        {
                                            left_toggle_hidden_files = true;
                                        }
                                        ui.add_space(8.0);
                                        if is_refreshing {
                                            ui.spinner();
                                        } else if widgets::icon_button(ui, cx.theme, Icon::RefreshCw, IconStyle::TOOLBAR, cx.theme.accent, None)
                                            .clicked()
                                        {
                                            left_remote_refresh_request = true;
                                        }
                                    });
                                });
                            });

                            let mut new_refresh_start: Option<std::time::Instant> = sftp_left_remote_refresh_start;
                            if left_remote_refresh_request {
                                new_refresh_start = Some(std::time::Instant::now());
                                browser.refresh();
                            } else if !is_refreshing {
                                new_refresh_start = None;
                            }
                            let _refresh_start_to_set = new_refresh_start;

                            let visible = portal::sftp::visible_indices(
                                &browser.entries,
                                browser.show_hidden_files,
                            );
                            render_file_panel(
                                ui,
                                &browser.entries,
                                &visible,
                                &browser.selection,
                                &mut left_remote_navigate_to,
                                &mut left_remote_selection_action,
                                false,
                                SftpPanel::LeftRemote,
                                &browser.current_path,
                                cx.theme,
                                &mut left_remote_ctx_menu_req,
                                &mut left_remote_open_file_req,
                                &mut left_remote_delete_request,
                                sftp_active_panel_is_local,
                                &cx.language,
                                "left_remote_scroll",
                                left_editor_open,
                                &mut left_remote_move_to_dir,
                                &mut left_remote_clipboard_req,
                            );
                        }
                        SftpConnectionState::Disconnected => {
                            egui::Frame {
                                fill: cx.theme.bg_secondary,
                                inner_margin: egui::Margin::symmetric(8.0, 6.0),
                                stroke: egui::Stroke::NONE,
                                ..Default::default()
                            }
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(cx.language.t("remote")).color(cx.theme.fg_dim).size(13.0).strong());
                                    ui.allocate_space(egui::vec2(ui.available_width(), 0.0));
                                });
                            });
                            ui.vertical_centered(|ui| {
                                ui.add_space(40.0);
                                ui.label(egui::RichText::new(cx.language.t("sf_disconnected")).color(cx.theme.fg_dim).size(14.0));
                                ui.add_space(12.0);
                                if ui.add(
                                    egui::Button::new(egui::RichText::new(cx.language.t("reconnect")).color(cx.theme.accent).size(13.0))
                                        .frame(false)
                                ).clicked() {
                                    left_remote_reconnect_request = true;
                                }
                            });
                        }
                    }
                }
            }
        }
    });

    // ── Handle left panel disconnect request ──
    if left_disconnect_request {
        window.sftp_browser_left = None;
    }
    // ── Handle left panel reconnect request (user clicked "reconnect") ──
    if left_remote_reconnect_request {
        if let Some(ref mut b) = window.sftp_browser_left {
            b.refresh();
        }
    }
    // ── Handle left panel cancel connect request ──
    if left_cancel_connect_request {
        if let Some(ref b) = window.sftp_browser_left {
            b.cancel_connect();
        }
        window.sftp_browser_left = None;
    }
    if left_toggle_hidden_files {
        if let Some(ref mut b) = window.sftp_browser_left.as_mut() {
            b.toggle_hidden_files();
        }
    }
    if local_left_toggle_hidden {
        window.local_browser_left.toggle_hidden_files();
    }

    // ── RIGHT PANEL: Local or Remote ──
    let is_connected = matches!(
        window.sftp_browser.as_ref().map(|b| &b.state),
        Some(SftpConnectionState::Connected)
    );
    let mut connect_host: Option<usize> = None;
    let mut right_disconnect_request = false;
    let mut right_toggle_hidden_files = false;
    let mut right_remote_reconnect_request = false;
    let mut right_editor_output: Option<EditorOutput> = None;

    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(right_panel_rect), |ui| {
        // An embedded editor replaces the whole half while it's open.
        if let Some(editor) = window.sftp_editor_right.as_mut() {
            right_editor_output = Some(render_embedded_editor(editor, "right", ui, cx));
        } else if window.right_panel_is_local {
            // ── RIGHT PANEL: Local ──
            egui::Frame {
                fill: cx.theme.bg_secondary,
                inner_margin: egui::Margin::symmetric(8.0, 6.0),
                stroke: egui::Stroke::NONE,
                ..Default::default()
            }
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if widgets::icon_button(ui, cx.theme, Icon::ArrowLeft, IconStyle::TOOLBAR, cx.theme.accent, None)
                        .on_hover_text(cx.language.t("back"))
                        .clicked()
                    {
                        local_right_navigate_to = Some("..".to_string());
                    }
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(cx.language.t("local")).color(cx.theme.fg_dim).size(13.0).strong());
                    ui.add_space(4.0);
                    render_breadcrumbs(ui, &window.local_browser_right.current_path, &mut local_right_navigate_to, true, cx.theme);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::icon_button(ui, cx.theme, Icon::ArrowDownUp, IconStyle::TOOLBAR, cx.theme.accent, None)
                            .on_hover_text(cx.language.t("switch_to_remote"))
                            .clicked()
                        {
                            window.right_panel_is_local = false;
                        }
                        ui.add_space(8.0);
                        let toggle_text = if window.local_browser_right.show_hidden_files {
                            cx.language.t("hide_hidden_files")
                        } else {
                            cx.language.t("show_hidden_files")
                        };
                        let (eye, eye_color) = if window.local_browser_right.show_hidden_files {
                            (Icon::Eye, cx.theme.accent)
                        } else {
                            (Icon::EyeOff, cx.theme.fg_dim)
                        };
                        if widgets::icon_button(ui, cx.theme, eye, IconStyle::TOOLBAR, eye_color, None)
                            .on_hover_text(toggle_text)
                            .clicked()
                        {
                            local_right_toggle_hidden = true;
                        }
                        ui.add_space(8.0);
                        let is_refreshing = window.sftp_local_right_refresh_start
                            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(300));
                        if is_refreshing {
                            ui.spinner();
                            ui.ctx().request_repaint();
                        } else {
                            window.sftp_local_right_refresh_start = None;
                            if widgets::icon_button(ui, cx.theme, Icon::RefreshCw, IconStyle::TOOLBAR, cx.theme.accent, None)
                                .clicked()
                            {
                                window.sftp_local_right_refresh_start = Some(std::time::Instant::now());
                                window.local_browser_right.refresh_background();
                            }
                        }
                    });
                });
            });

            let visible = portal::sftp::visible_indices(
                &window.local_browser_right.entries,
                window.local_browser_right.show_hidden_files,
            );
            render_file_panel(
                ui,
                &window.local_browser_right.entries,
                &visible,
                &window.local_browser_right.selection,
                &mut local_right_navigate_to,
                &mut local_right_selection_action,
                true,
                SftpPanel::RightLocal,
                &window.local_browser_right.current_path,
                cx.theme,
                &mut local_right_ctx_menu_req,
                &mut local_right_open_file_req,
                &mut local_right_delete_request,
                !window.sftp_active_panel_is_local,
                &cx.language,
                "local_right_scroll",
                right_editor_open,
                &mut local_right_move_to_dir,
                &mut local_right_clipboard_req,
            );
        } else {
            // ── RIGHT PANEL: Remote (host list or remote browser) ──
            let sftp_remote_refresh_start = window.sftp_remote_refresh_start;
            let sftp_active_panel_is_local = window.sftp_active_panel_is_local;

            match window.sftp_browser.as_mut() {
                None => {
                    egui::Frame {
                        fill: cx.theme.bg_secondary,
                        inner_margin: egui::Margin::symmetric(8.0, 6.0),
                        stroke: egui::Stroke::NONE,
                        ..Default::default()
                    }
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(cx.language.t("remote_select")).color(cx.theme.fg_dim).size(13.0).strong());
                            ui.allocate_space(egui::vec2(ui.available_width(), 0.0));
                        });
                    });

                    egui::ScrollArea::vertical()
                        .id_salt("sftp_host_list")
                        .show(ui, |ui| {
                        ui.add_space(8.0);
                        let row_h = 44.0;

                        let width = ui.available_width();
                        let (rect, resp) = ui.allocate_exact_size(
                            egui::vec2(width, row_h),
                            egui::Sense::click(),
                        );
                        if resp.hovered() {
                            ui.painter().rect_filled(rect, 0.0, cx.theme.hover_bg);
                        }
                        icons::paint_left_centered(
                            ui.painter(),
                            egui::pos2(rect.min.x + 16.0, rect.center().y),
                            Icon::FolderOpen,
                            IconStyle::NAV,
                            cx.theme.accent,
                        );
                        ui.painter().text(
                            egui::pos2(rect.min.x + 38.0, rect.center().y - 7.0),
                            egui::Align2::LEFT_CENTER,
                            cx.language.t("local"),
                            egui::FontId::proportional(13.0),
                            cx.theme.fg_primary,
                        );
                        ui.painter().text(
                            egui::pos2(rect.min.x + 38.0, rect.center().y + 8.0),
                            egui::Align2::LEFT_CENTER,
                            format!("/{}", window.local_browser_right.current_path.split('/').next_back().unwrap_or("")),
                            egui::FontId::proportional(10.0),
                            cx.theme.fg_dim,
                        );
                        if resp.clicked() {
                            window.right_panel_is_local = true;
                        }

                        ui.add_space(4.0);

                        for (i, host) in cx.hosts.iter().enumerate() {
                            if host.is_local { continue; }
                            let width = ui.available_width();
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(width, row_h),
                                egui::Sense::click(),
                            );
                            if resp.hovered() {
                                ui.painter().rect_filled(rect, 0.0, cx.theme.hover_bg);
                            }
                            icons::paint_left_centered(
                                ui.painter(),
                                egui::pos2(rect.min.x + 16.0, rect.center().y),
                                Icon::Server,
                                IconStyle::NAV,
                                cx.theme.accent,
                            );
                            ui.painter().text(
                                egui::pos2(rect.min.x + 38.0, rect.center().y - 7.0),
                                egui::Align2::LEFT_CENTER,
                                &host.name,
                                egui::FontId::proportional(13.0),
                                cx.theme.fg_primary,
                            );
                            let detail = if host.username.is_empty() {
                                format!("{}:{}", host.host, host.port)
                            } else {
                                format!("{}@{}:{}", host.username, host.host, host.port)
                            };
                            ui.painter().text(
                                egui::pos2(rect.min.x + 38.0, rect.center().y + 8.0),
                                egui::Align2::LEFT_CENTER,
                                detail,
                                egui::FontId::proportional(10.0),
                                cx.theme.fg_dim,
                            );
                            if resp.clicked() {
                                connect_host = Some(i);
                            }
                        }
                        if cx.hosts.iter().all(|h| h.is_local) {
                            ui.add_space(20.0);
                            let width = ui.available_width();
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(width, 40.0),
                                egui::Sense::hover(),
                            );
                            ui.painter().text(
                                egui::pos2(rect.min.x + 16.0, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                "No SSH hosts configured.\nAdd one from the Hosts page.",
                                egui::FontId::proportional(12.0),
                                cx.theme.fg_dim,
                            );
                        }
                    });
                }
                Some(browser) => {
                    match &browser.state {
                        SftpConnectionState::Connecting => {
                            egui::Frame {
                                fill: cx.theme.bg_secondary,
                                inner_margin: egui::Margin::symmetric(8.0, 6.0),
                                stroke: egui::Stroke::NONE,
                                ..Default::default()
                            }
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(cx.language.t("remote")).color(cx.theme.fg_dim).size(13.0).strong());
                                    ui.allocate_space(egui::vec2(ui.available_width(), 0.0));
                                });
                            });
                            ui.vertical_centered(|ui| {
                                ui.add_space(40.0);
                                ui.label(
                                    egui::RichText::new(cx.language.t("connecting"))
                                        .color(cx.theme.fg_dim)
                                        .size(14.0),
                                );
                                ui.add_space(12.0);
                                if ui.add(
                                    egui::Button::new(egui::RichText::new(cx.language.t("cancel")).color(cx.theme.red).size(13.0))
                                        .frame(false)
                                ).clicked() {
                                    right_cancel_connect_request = true;
                                }
                            });

                            // 2FA: render the keyboard-interactive challenge
                            // while the remote panel is still connecting.
                            if let Some(prompt) = browser.auth_prompt.pending() {
                                let ui_action = crate::ui::terminal::auth_prompt_ui::render_auth_prompt_window(
                                    ui.ctx(),
                                    "sftp_right_2fa",
                                    &browser.auth_prompt,
                                    &prompt,
                                    cx.theme,
                                    &cx.language,
                                );
                                if ui_action == crate::ui::terminal::auth_prompt_ui::AuthPromptUiAction::Cancelled {
                                    right_cancel_connect_request = true;
                                }
                            }
                        }
                        SftpConnectionState::Error(e) => {
                            let err = e.clone();
                            egui::Frame {
                                fill: cx.theme.bg_secondary,
                                inner_margin: egui::Margin::symmetric(8.0, 6.0),
                                stroke: egui::Stroke::NONE,
                                ..Default::default()
                            }
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(cx.language.t("remote")).color(cx.theme.fg_dim).size(13.0).strong());
                                    ui.allocate_space(egui::vec2(ui.available_width(), 0.0));
                                });
                            });
                            ui.vertical_centered(|ui| {
                                ui.add_space(40.0);
                                ui.label(egui::RichText::new(cx.language.t("connection_failed")).color(cx.theme.red).size(14.0).strong());
                                ui.add_space(6.0);
                                ui.label(egui::RichText::new(&err).color(cx.theme.fg_dim).size(12.0));
                                ui.add_space(12.0);
                                if ui.add(
                                    egui::Button::new(egui::RichText::new(cx.language.t("back")).color(cx.theme.accent).size(13.0))
                                        .frame(false)
                                ).clicked() {
                                    right_cancel_connect_request = true;
                                }
                            });
                        }
                        SftpConnectionState::Connected => {
                            egui::Frame {
                                fill: cx.theme.bg_secondary,
                                inner_margin: egui::Margin::symmetric(8.0, 6.0),
                                stroke: egui::Stroke::NONE,
                                ..Default::default()
                            }
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    if widgets::icon_button(ui, cx.theme, Icon::ArrowLeft, IconStyle::TOOLBAR, cx.theme.accent, None)
                                        .on_hover_text(cx.language.t("back"))
                                        .clicked()
                                    {
                                        remote_navigate_to = Some("..".to_string());
                                    }
                                    ui.add_space(4.0);
                                    ui.label(egui::RichText::new(format!("REMOTE  {}", browser.host_name)).color(cx.theme.fg_dim).size(13.0).strong());
                                    ui.add_space(4.0);
                                    let current_path_clone = browser.current_path.clone();
                                    render_breadcrumbs(ui, &current_path_clone, &mut remote_navigate_to, false, cx.theme);
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if widgets::icon_button(ui, cx.theme, Icon::Unplug, IconStyle::TOOLBAR, cx.theme.red, None)
                                            .on_hover_text(cx.language.t("disconnect"))
                                            .clicked()
                                        {
                                            right_disconnect_request = true;
                                        }
                                        ui.add_space(8.0);
                                        let toggle_text = if browser.show_hidden_files {
                                            cx.language.t("hide_hidden_files")
                                        } else {
                                            cx.language.t("show_hidden_files")
                                        };
                                        let (eye, eye_color) = if browser.show_hidden_files {
                                            (Icon::Eye, cx.theme.accent)
                                        } else {
                                            (Icon::EyeOff, cx.theme.fg_dim)
                                        };
                                        if widgets::icon_button(ui, cx.theme, eye, IconStyle::TOOLBAR, eye_color, None)
                                            .on_hover_text(toggle_text)
                                            .clicked()
                                        {
                                            right_toggle_hidden_files = true;
                                        }
                                        ui.add_space(8.0);
                                        let is_refreshing = sftp_remote_refresh_start
                                            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(300));
                                        if is_refreshing {
                                            ui.spinner();
                                            ui.ctx().request_repaint();
                                        } else if widgets::icon_button(ui, cx.theme, Icon::RefreshCw, IconStyle::TOOLBAR, cx.theme.accent, None)
                                            .clicked()
                                        {
                                            remote_refresh_request = true;
                                        }
                                    });
                                });
                            });

                            if remote_refresh_request {
                                let path = browser.current_path.clone();
                                browser.navigate(&path);
                            }

                            let visible = portal::sftp::visible_indices(
                                &browser.entries,
                                browser.show_hidden_files,
                            );
                            render_file_panel(
                                ui,
                                &browser.entries,
                                &visible,
                                &browser.selection,
                                &mut remote_navigate_to,
                                &mut remote_selection_action,
                                false,
                                SftpPanel::RightRemote,
                                &browser.current_path,
                                cx.theme,
                                &mut remote_ctx_menu_req,
                                &mut remote_open_file_req,
                                &mut remote_delete_request,
                                !sftp_active_panel_is_local,
                                &cx.language,
                                "right_remote_scroll",
                                right_editor_open,
                                &mut remote_move_to_dir,
                                &mut remote_clipboard_req,
                            );
                        }
                        SftpConnectionState::Disconnected => {
                            egui::Frame {
                                fill: cx.theme.bg_secondary,
                                inner_margin: egui::Margin::symmetric(8.0, 6.0),
                                stroke: egui::Stroke::NONE,
                                ..Default::default()
                            }
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(cx.language.t("remote")).color(cx.theme.fg_dim).size(13.0).strong());
                                    ui.allocate_space(egui::vec2(ui.available_width(), 0.0));
                                });
                            });
                            ui.vertical_centered(|ui| {
                                ui.add_space(40.0);
                                ui.label(egui::RichText::new(cx.language.t("sf_disconnected")).color(cx.theme.fg_dim).size(14.0));
                                ui.add_space(12.0);
                                if ui.add(
                                    egui::Button::new(egui::RichText::new(cx.language.t("reconnect")).color(cx.theme.accent).size(13.0))
                                        .frame(false)
                                ).clicked() {
                                    right_remote_reconnect_request = true;
                                }
                            });
                        }
                    }
                }
            }
        }
    });

    // ── Handle right panel disconnect request ──
    if right_disconnect_request {
        window.sftp_browser = None;
    }
    // ── Handle right panel reconnect request (user clicked "reconnect") ──
    if right_remote_reconnect_request {
        if let Some(ref mut b) = window.sftp_browser {
            b.refresh();
        }
    }
    // ── Handle right panel cancel connect request ──
    if right_cancel_connect_request {
        if let Some(ref b) = window.sftp_browser {
            b.cancel_connect();
        }
        window.sftp_browser = None;
    }
    if right_toggle_hidden_files {
        if let Some(ref mut b) = window.sftp_browser.as_mut() {
            b.toggle_hidden_files();
        }
    }
    if local_right_toggle_hidden {
        window.local_browser_right.toggle_hidden_files();
    }

    ui.allocate_rect(available, egui::Sense::hover());

    // ── Apply deferred local panel actions ──
    if let Some(name) = local_left_navigate_to {
        if name == ".." {
            window.local_browser_left.navigate_up();
        } else if name.starts_with('/') {
            window.local_browser_left.navigate(&name);
        } else {
            let path = format!(
                "{}/{}",
                window.local_browser_left.current_path.trim_end_matches('/'),
                name
            );
            window.local_browser_left.navigate(&path);
        }
    }
    if let Some(action) = local_left_selection_action {
        let count = portal::sftp::visible_indices(
            &window.local_browser_left.entries,
            window.local_browser_left.show_hidden_files,
        )
        .len();
        apply_selection_action(&mut window.local_browser_left.selection, action, count);
    }

    // ── Apply deferred right panel local actions ──
    if let Some(name) = local_right_navigate_to {
        if name == ".." {
            window.local_browser_right.navigate_up();
        } else if name.starts_with('/') {
            window.local_browser_right.navigate(&name);
        } else {
            let path = format!(
                "{}/{}",
                window
                    .local_browser_right
                    .current_path
                    .trim_end_matches('/'),
                name
            );
            window.local_browser_right.navigate(&path);
        }
    }
    if let Some(action) = local_right_selection_action {
        let count = portal::sftp::visible_indices(
            &window.local_browser_right.entries,
            window.local_browser_right.show_hidden_files,
        )
        .len();
        apply_selection_action(&mut window.local_browser_right.selection, action, count);
    }

    let left_is_connected = matches!(
        window.sftp_browser_left.as_ref().map(|b| &b.state),
        Some(SftpConnectionState::Connected)
    );
    if left_is_connected {
        if let Some(name) = left_remote_navigate_to {
            let browser = window.sftp_browser_left.as_mut().unwrap();
            if name == ".." {
                browser.navigate_up();
            } else if name.starts_with('/') {
                browser.navigate(&name);
            } else {
                let path = format!("{}/{}", browser.current_path.trim_end_matches('/'), name);
                browser.navigate(&path);
            }
        }
        if let Some(action) = left_remote_selection_action {
            let browser = window.sftp_browser_left.as_ref().unwrap();
            // The panel renders the *visible* listing; selection indices are
            // positions in it, so SelectAll must cover exactly those rows
            // (not the stored listing — hidden entries would be unreachable
            // phantom selections).
            let count =
                portal::sftp::visible_indices(&browser.entries, browser.show_hidden_files).len();
            apply_selection_action(
                &mut window.sftp_browser_left.as_mut().unwrap().selection,
                action,
                count,
            );
        }
    }

    // ── Apply deferred remote panel actions (only when connected) ──
    if is_connected {
        if let Some(name) = remote_navigate_to {
            let browser = window.sftp_browser.as_mut().unwrap();
            if name == ".." {
                browser.navigate_up();
            } else if name.starts_with('/') {
                browser.navigate(&name);
            } else {
                let path = format!("{}/{}", browser.current_path.trim_end_matches('/'), name);
                browser.navigate(&path);
            }
        }
        if let Some(action) = remote_selection_action {
            let browser = window.sftp_browser.as_ref().unwrap();
            // Visible count, not the stored listing: hidden entries must not
            // become unreachable phantom selections (see left remote above).
            let count =
                portal::sftp::visible_indices(&browser.entries, browser.show_hidden_files).len();
            apply_selection_action(
                &mut window.sftp_browser.as_mut().unwrap().selection,
                action,
                count,
            );
        }
    }

    // ── Native drag-out escalation (remote rows → Finder) ──
    // One gesture: dragging remote entries beyond any app window hands the
    // drag to macOS as file promises; the in-app payload is cleared so the
    // release can never trigger an in-app transfer.
    {
        let ctx = ui.ctx().clone();
        if window.sftp_os_drag_active {
            if ctx.input(|i| i.pointer.any_released()) {
                window.sftp_os_drag_active = false;
                egui::DragAndDrop::clear_payload(&ctx);
            }
        } else if let Some(payload) = egui::DragAndDrop::payload::<DragPayload>(&ctx) {
            if !payload.is_local {
                let primary_down = ctx.input(|i| i.pointer.primary_down());
                let outside = portal::sftp::drag_out::pointer_outside_app_windows();
                if should_start_os_drag(true, outside, primary_down, window.sftp_os_drag_active) {
                    let origin_browser = match payload.origin {
                        SftpPanel::LeftRemote => window.sftp_browser_left.as_ref(),
                        SftpPanel::RightRemote => window.sftp_browser.as_ref(),
                        _ => None,
                    };
                    if let Some(browser) = origin_browser {
                        let specs: Vec<PromiseSpec> = payload
                            .entries
                            .iter()
                            .map(|e| PromiseSpec {
                                file_name: e.entry_name.clone(),
                                remote_path: e.full_path.clone(),
                                is_dir: e.is_dir,
                            })
                            .collect();
                        if begin_file_promise_drag(&specs, browser.command_sender()) {
                            window.sftp_os_drag_active = true;
                            egui::DragAndDrop::clear_payload(&ctx);
                        }
                    }
                }
            }
        }
    }

    // ── Drag-and-drop (only when connected; suppressed while a native
    // drag-out session owns the gesture) ──
    if is_connected && !window.sftp_os_drag_active {
        let ctx = ui.ctx().clone();
        if let Some(payload) = egui::DragAndDrop::payload::<DragPayload>(&ctx) {
            if let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) {
                if left_panel_rect.contains(pos) && !payload.is_local {
                    ui.painter().rect_stroke(
                        left_panel_rect,
                        2.0,
                        egui::Stroke::new(2.0, cx.theme.accent),
                    );
                }
                if right_panel_rect.contains(pos) && payload.is_local {
                    ui.painter().rect_stroke(
                        right_panel_rect,
                        2.0,
                        egui::Stroke::new(2.0, cx.theme.accent),
                    );
                }
            }
            if let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) {
                let ghost_entry = payload.entries.first();
                let ghost_text = if let Some(e) = ghost_entry {
                    e.entry_name.clone()
                } else {
                    cx.language
                        .tf("n_items", &payload.entries.len().to_string())
                };
                egui::Area::new(egui::Id::new("sftp_drag_ghost"))
                    .fixed_pos(pos + egui::vec2(14.0, -8.0))
                    .order(egui::Order::Tooltip)
                    .show(&ctx, |ui| {
                        egui::Frame {
                            fill: cx.theme.bg_elevated,
                            inner_margin: egui::Margin::symmetric(8.0, 4.0),
                            rounding: egui::Rounding::same(crate::ui::widgets::INPUT_ROUNDING),
                            stroke: egui::Stroke::new(1.0, cx.theme.accent),
                            ..Default::default()
                        }
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                if let Some(e) = ghost_entry {
                                    let icon = entry_icon(&e.entry_name, e.is_dir, false);
                                    let _ = icons::show(
                                        ui,
                                        icon,
                                        IconStyle::INLINE,
                                        cx.theme.fg_primary,
                                    );
                                }
                                ui.label(
                                    egui::RichText::new(&ghost_text)
                                        .color(cx.theme.fg_primary)
                                        .size(12.0),
                                );
                            });
                        });
                    });
            }
        }

        // ── OS drag hover highlight (Finder → panel) ──
        if ui.ctx().input(|i| !i.raw.hovered_files.is_empty()) {
            if let Some(pos) = ui.ctx().input(|i| i.pointer.hover_pos()) {
                let active_hint = if window.sftp_active_side_left {
                    DropSide::Left
                } else {
                    DropSide::Right
                };
                let side =
                    resolve_os_drop_target(pos, left_panel_rect, right_panel_rect, active_hint);
                // A half showing an embedded editor is not a drop target —
                // no highlight, no badge.
                let editor_covers_target = match side {
                    DropSide::Left => left_editor_open,
                    DropSide::Right => right_editor_open,
                };
                if !editor_covers_target {
                    let panel_rect = match side {
                        DropSide::Left => left_panel_rect,
                        DropSide::Right => right_panel_rect,
                    };
                    let inner = panel_rect.shrink(2.0);
                    ui.painter()
                        .rect_filled(inner, tokens::RADIUS_SM, cx.theme.accent_alpha(24));
                    ui.painter().rect_stroke(
                        inner,
                        tokens::RADIUS_SM,
                        egui::Stroke::new(2.0, cx.theme.accent),
                    );

                    // "Drop to Upload" badge (Upload glyph + text) at the top
                    // of the target panel
                    let badge_text = cx.language.t("drop_to_upload").to_string();
                    let galley = ui.painter().layout_no_wrap(
                        badge_text,
                        egui::FontId::proportional(tokens::FONT_SM),
                        cx.theme.accent,
                    );
                    let icon_side = IconStyle::INLINE.size;
                    let content_w = icon_side + tokens::SPACE_XS + galley.size().x;
                    let padding = egui::vec2(tokens::SPACE_MD, tokens::SPACE_XS);
                    let badge_rect = egui::Rect::from_min_size(
                        egui::pos2(
                            panel_rect.center().x - (content_w + padding.x * 2.0) / 2.0,
                            panel_rect.top() + tokens::SPACE_LG,
                        ),
                        egui::vec2(content_w, galley.size().y) + padding * 2.0,
                    );
                    ui.painter().rect_filled(
                        badge_rect,
                        crate::ui::widgets::pill_rounding(badge_rect),
                        cx.theme.bg_elevated,
                    );
                    ui.painter().rect_stroke(
                        badge_rect,
                        crate::ui::widgets::pill_rounding(badge_rect),
                        egui::Stroke::new(1.0, cx.theme.accent),
                    );
                    icons::paint_centered(
                        ui.painter(),
                        egui::pos2(
                            badge_rect.min.x + padding.x + icon_side * 0.5,
                            badge_rect.center().y,
                        ),
                        Icon::Upload,
                        IconStyle::INLINE,
                        cx.theme.accent,
                    );
                    ui.painter().galley(
                        badge_rect.min
                            + egui::vec2(padding.x + icon_side + tokens::SPACE_XS, padding.y),
                        galley,
                        cx.theme.fg_primary,
                    );
                }
            }
        }

        // Handle in-app panel-to-panel drop. Dir-row drops were already
        // consumed by render_file_panel (move-to-folder); anything left here
        // is a cross-panel background drop, planned by origin → target.
        if ctx.input(|i| i.pointer.any_released()) {
            if let Some(payload) = egui::DragAndDrop::take_payload::<DragPayload>(&ctx) {
                if let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) {
                    let active_hint = if window.sftp_active_side_left {
                        DropSide::Left
                    } else {
                        DropSide::Right
                    };
                    let side =
                        resolve_os_drop_target(pos, left_panel_rect, right_panel_rect, active_hint);
                    // Releasing over an embedded editor is a no-op.
                    let editor_covers_target = match side {
                        DropSide::Left => left_editor_open,
                        DropSide::Right => right_editor_open,
                    };
                    if !editor_covers_target {
                        let target = match side {
                            DropSide::Left if window.left_panel_is_local => SftpPanel::LeftLocal,
                            DropSide::Left => SftpPanel::LeftRemote,
                            DropSide::Right if window.right_panel_is_local => SftpPanel::RightLocal,
                            DropSide::Right => SftpPanel::RightRemote,
                        };
                        let dirs = panel_dirs_for(window);
                        let plan = plan_in_app_drop(&payload, payload.origin, target, &dirs);
                        if let Some(detail) = execute_transfer_plan(window, &plan) {
                            window.sftp_error_dialog = Some(SftpErrorDialog {
                                title: cx.language.t("drop_not_connected").to_string(),
                                message: detail,
                            });
                        }
                    }
                }
            }
        }

        // Transfer progress bars + failed strips. Each remote panel gets its
        // own bar anchored to its own half (two transfers can run at once);
        // previously only the right panel showed one.
        let mut cancel_right = false;
        let mut cancel_left = false;
        let mut failed_action_right = FailedStripAction::None;
        let mut failed_action_left = FailedStripAction::None;
        if let Some(browser) = window.sftp_browser.as_ref() {
            if let Some(ref progress) = browser.transfer {
                cancel_right = render_transfer_progress(
                    ui,
                    progress,
                    right_panel_rect,
                    cx.theme,
                    &cx.language,
                );
            } else if let Some(ref failed) = browser.failed_transfer {
                failed_action_right =
                    render_transfer_failed(ui, failed, right_panel_rect, cx.theme, &cx.language);
            }
        }
        if let Some(browser) = window.sftp_browser_left.as_ref() {
            if let Some(ref progress) = browser.transfer {
                cancel_left =
                    render_transfer_progress(ui, progress, left_panel_rect, cx.theme, &cx.language);
            } else if let Some(ref failed) = browser.failed_transfer {
                failed_action_left =
                    render_transfer_failed(ui, failed, left_panel_rect, cx.theme, &cx.language);
            }
        }
        if cancel_right {
            if let Some(ref mut b) = window.sftp_browser.as_mut() {
                b.cancel_transfer();
            }
        }
        if cancel_left {
            if let Some(ref mut b) = window.sftp_browser_left.as_mut() {
                b.cancel_transfer();
            }
        }
        match failed_action_right {
            FailedStripAction::Resume => {
                if let Some(ref mut b) = window.sftp_browser.as_mut() {
                    b.resume_failed_transfer();
                }
            }
            FailedStripAction::Dismiss => {
                if let Some(ref mut b) = window.sftp_browser.as_mut() {
                    b.dismiss_failed_transfer();
                }
            }
            FailedStripAction::None => {}
        }
        match failed_action_left {
            FailedStripAction::Resume => {
                if let Some(ref mut b) = window.sftp_browser_left.as_mut() {
                    b.resume_failed_transfer();
                }
            }
            FailedStripAction::Dismiss => {
                if let Some(ref mut b) = window.sftp_browser_left.as_mut() {
                    b.dismiss_failed_transfer();
                }
            }
            FailedStripAction::None => {}
        }

        // Directory-transfer completion: surface the failure tally as the
        // shared error dialog (shown once; skipped-only completions are
        // routine and stay silent).
        let m = &mut window.m;
        let summary_dialog = m
            .sftp_browser
            .iter_mut()
            .chain(m.sftp_browser_left.iter_mut())
            .find_map(|b| b.take_completed_summary().map(|s| (s, b)));
        if let Some((summary, _)) = summary_dialog {
            window.sftp_error_dialog = Some(SftpErrorDialog {
                title: cx.language.t("transfer_incomplete").to_string(),
                message: summary_dialog_message(&summary, &cx.language),
            });
        }
    }

    // ── Handle delete key requests ──
    if local_left_delete_request {
        let browser = &window.local_browser_left;
        let visible = portal::sftp::visible_indices(&browser.entries, browser.show_hidden_files);
        let names: Vec<String> = browser
            .selection
            .selected
            .iter()
            .filter_map(|&i| {
                visible
                    .get(i)
                    .and_then(|&vi| browser.entries.get(vi as usize))
                    .map(|e| e.name.clone())
            })
            .collect();
        if !names.is_empty() {
            window.sftp_confirm_delete = Some(SftpConfirmDelete {
                panel: SftpPanel::LeftLocal,
                names,
            });
        }
    }
    if remote_delete_request {
        if let Some(ref mut browser) = window.sftp_browser {
            let visible =
                portal::sftp::visible_indices(&browser.entries, browser.show_hidden_files);
            let names: Vec<String> = browser
                .selection
                .selected
                .iter()
                .filter_map(|&i| {
                    visible
                        .get(i)
                        .and_then(|&vi| browser.entries.get(vi as usize))
                        .map(|e| e.name.clone())
                })
                .collect();
            if !names.is_empty() {
                window.sftp_confirm_delete = Some(SftpConfirmDelete {
                    panel: SftpPanel::RightRemote,
                    names,
                });
            }
        }
    }
    if left_remote_delete_request {
        if let Some(ref mut browser) = window.sftp_browser_left {
            let visible =
                portal::sftp::visible_indices(&browser.entries, browser.show_hidden_files);
            let names: Vec<String> = browser
                .selection
                .selected
                .iter()
                .filter_map(|&i| {
                    visible
                        .get(i)
                        .and_then(|&vi| browser.entries.get(vi as usize))
                        .map(|e| e.name.clone())
                })
                .collect();
            if !names.is_empty() {
                window.sftp_confirm_delete = Some(SftpConfirmDelete {
                    panel: SftpPanel::LeftRemote,
                    names,
                });
            }
        }
    }

    // ── Handle clipboard (copy/paste) requests raised by the active panel ──
    let clipboard_requests = [
        (SftpPanel::LeftLocal, local_left_clipboard_req),
        (SftpPanel::RightLocal, local_right_clipboard_req),
        (SftpPanel::RightRemote, remote_clipboard_req),
        (SftpPanel::LeftRemote, left_remote_clipboard_req),
    ];
    for (panel, request) in clipboard_requests
        .into_iter()
        .filter_map(|(p, r)| r.map(|r| (p, r)))
    {
        if let Some(detail) =
            handle_clipboard_request(window, cx.language.t("duplicate_suffix"), panel, request)
        {
            window.sftp_error_dialog = Some(SftpErrorDialog {
                title: cx.language.t("paste").to_string(),
                message: detail,
            });
        }
    }

    // ── Handle drag-to-folder move requests ──
    if let Some(req) = local_left_move_to_dir {
        let current_path = window.local_browser_left.current_path.clone();
        let target_path = format!("{}/{}", current_path.trim_end_matches('/'), req.target_dir);
        for entry in &req.source_entries {
            let src = &entry.full_path;
            let dst = format!("{}/{}", target_path.trim_end_matches('/'), entry.entry_name);
            if let Err(e) = std::fs::rename(src, &dst) {
                log::error!("Failed to move {} to {}: {}", src, dst, e);
            }
        }
        window.local_browser_left.refresh();
    }
    if let Some(req) = local_right_move_to_dir {
        let current_path = window.local_browser_right.current_path.clone();
        let target_path = format!("{}/{}", current_path.trim_end_matches('/'), req.target_dir);
        for entry in &req.source_entries {
            let src = &entry.full_path;
            let dst = format!("{}/{}", target_path.trim_end_matches('/'), entry.entry_name);
            if let Err(e) = std::fs::rename(src, &dst) {
                log::error!("Failed to move {} to {}: {}", src, dst, e);
            }
        }
        window.local_browser_right.refresh();
    }
    if let Some(req) = remote_move_to_dir {
        if let Some(ref mut browser) = window.sftp_browser {
            let current_path = browser.current_path.clone();
            let target_path = format!("{}/{}", current_path.trim_end_matches('/'), req.target_dir);
            for entry in &req.source_entries {
                let dst = format!("{}/{}", target_path.trim_end_matches('/'), entry.entry_name);
                browser.rename(&entry.full_path, &dst);
            }
        }
    }
    if let Some(req) = left_remote_move_to_dir {
        if let Some(ref mut browser) = window.sftp_browser_left {
            let current_path = browser.current_path.clone();
            let target_path = format!("{}/{}", current_path.trim_end_matches('/'), req.target_dir);
            for entry in &req.source_entries {
                let dst = format!("{}/{}", target_path.trim_end_matches('/'), entry.entry_name);
                browser.rename(&entry.full_path, &dst);
            }
        }
    }

    // ── Handle context menu requests ──
    let menu_just_opened = local_left_ctx_menu_req.is_some()
        || remote_ctx_menu_req.is_some()
        || left_remote_ctx_menu_req.is_some();
    if let Some((pos, entry_idx)) = local_left_ctx_menu_req {
        if let Some(idx) = entry_idx {
            if !window.local_browser_left.selection.is_selected(idx) {
                window.local_browser_left.selection.select_one(idx);
            }
        }
        let indices: Vec<usize> = if entry_idx.is_some() {
            window
                .local_browser_left
                .selection
                .selected
                .iter()
                .copied()
                .collect()
        } else {
            vec![]
        };
        let visible = portal::sftp::visible_indices(
            &window.local_browser_left.entries,
            window.local_browser_left.show_hidden_files,
        );
        let entries = &window.local_browser_left.entries;
        let names: Vec<String> = indices
            .iter()
            .filter_map(|&i| visible_entry(entries, &visible, i).map(|e| e.name.clone()))
            .collect();
        let all_dirs = !indices.is_empty()
            && indices.iter().all(|&i| {
                visible_entry(entries, &visible, i)
                    .is_some_and(|e| e.kind == SftpEntryKind::Directory)
            });
        let any_dirs = indices.iter().any(|&i| {
            visible_entry(entries, &visible, i).is_some_and(|e| e.kind == SftpEntryKind::Directory)
        });
        window.sftp_context_menu = Some(SftpContextMenu {
            pos: (pos.x, pos.y),
            panel: SftpPanel::LeftLocal,
            entry_indices: indices,
            entry_names: names,
            all_dirs,
            any_dirs,
        });
    }
    if let Some((pos, entry_idx)) = local_right_ctx_menu_req {
        if let Some(idx) = entry_idx {
            if !window.local_browser_right.selection.is_selected(idx) {
                window.local_browser_right.selection.select_one(idx);
            }
        }
        let indices: Vec<usize> = if entry_idx.is_some() {
            window
                .local_browser_right
                .selection
                .selected
                .iter()
                .copied()
                .collect()
        } else {
            vec![]
        };
        let visible = portal::sftp::visible_indices(
            &window.local_browser_right.entries,
            window.local_browser_right.show_hidden_files,
        );
        let entries = &window.local_browser_right.entries;
        let names: Vec<String> = indices
            .iter()
            .filter_map(|&i| visible_entry(entries, &visible, i).map(|e| e.name.clone()))
            .collect();
        let all_dirs = !indices.is_empty()
            && indices.iter().all(|&i| {
                visible_entry(entries, &visible, i)
                    .is_some_and(|e| e.kind == SftpEntryKind::Directory)
            });
        let any_dirs = indices.iter().any(|&i| {
            visible_entry(entries, &visible, i).is_some_and(|e| e.kind == SftpEntryKind::Directory)
        });
        window.sftp_context_menu = Some(SftpContextMenu {
            pos: (pos.x, pos.y),
            panel: SftpPanel::RightLocal,
            entry_indices: indices,
            entry_names: names,
            all_dirs,
            any_dirs,
        });
    }
    if let Some((pos, entry_idx)) = remote_ctx_menu_req {
        if let Some(ref mut browser) = window.sftp_browser {
            if let Some(idx) = entry_idx {
                if !browser.selection.is_selected(idx) {
                    browser.selection.select_one(idx);
                }
            }
            let indices: Vec<usize> = if entry_idx.is_some() {
                browser.selection.selected.iter().copied().collect()
            } else {
                vec![]
            };
            let visible =
                portal::sftp::visible_indices(&browser.entries, browser.show_hidden_files);
            let names: Vec<String> = indices
                .iter()
                .filter_map(|&i| {
                    visible_entry(&browser.entries, &visible, i).map(|e| e.name.clone())
                })
                .collect();
            let all_dirs = !indices.is_empty()
                && indices.iter().all(|&i| {
                    visible_entry(&browser.entries, &visible, i)
                        .is_some_and(|e| e.kind == SftpEntryKind::Directory)
                });
            let any_dirs = indices.iter().any(|&i| {
                visible_entry(&browser.entries, &visible, i)
                    .is_some_and(|e| e.kind == SftpEntryKind::Directory)
            });
            window.sftp_context_menu = Some(SftpContextMenu {
                pos: (pos.x, pos.y),
                panel: SftpPanel::RightRemote,
                entry_indices: indices,
                entry_names: names,
                all_dirs,
                any_dirs,
            });
        }
    }
    if let Some((pos, entry_idx)) = left_remote_ctx_menu_req {
        if let Some(ref mut browser) = window.sftp_browser_left {
            if let Some(idx) = entry_idx {
                if !browser.selection.is_selected(idx) {
                    browser.selection.select_one(idx);
                }
            }
            let indices: Vec<usize> = if entry_idx.is_some() {
                browser.selection.selected.iter().copied().collect()
            } else {
                vec![]
            };
            let visible =
                portal::sftp::visible_indices(&browser.entries, browser.show_hidden_files);
            let names: Vec<String> = indices
                .iter()
                .filter_map(|&i| {
                    visible_entry(&browser.entries, &visible, i).map(|e| e.name.clone())
                })
                .collect();
            let all_dirs = !indices.is_empty()
                && indices.iter().all(|&i| {
                    visible_entry(&browser.entries, &visible, i)
                        .is_some_and(|e| e.kind == SftpEntryKind::Directory)
                });
            let any_dirs = indices.iter().any(|&i| {
                visible_entry(&browser.entries, &visible, i)
                    .is_some_and(|e| e.kind == SftpEntryKind::Directory)
            });
            window.sftp_context_menu = Some(SftpContextMenu {
                pos: (pos.x, pos.y),
                panel: SftpPanel::LeftRemote,
                entry_indices: indices,
                entry_names: names,
                all_dirs,
                any_dirs,
            });
        }
    }

    // ── Render context menu ──
    if let Some(ref menu) = window.sftp_context_menu.as_ref().map(|m| {
        (
            m.pos,
            m.panel,
            m.entry_indices.clone(),
            m.entry_names.clone(),
            m.all_dirs,
            m.any_dirs,
        )
    }) {
        let (pos, panel, entry_indices, entry_names, _all_dirs, any_dirs) = menu.clone();
        let has_entries = !entry_indices.is_empty();
        let is_single = entry_indices.len() == 1;
        let mut close_menu = false;
        let area_resp = egui::Area::new(egui::Id::new("sftp_context_menu"))
            .fixed_pos(egui::pos2(pos.0, pos.1))
            .order(egui::Order::Foreground)
            .show(ui.ctx(), |ui| {
                egui::Frame {
                    fill: cx.theme.bg_elevated,
                    inner_margin: egui::Margin::symmetric(6.0, 4.0),
                    rounding: egui::Rounding::same(crate::ui::tokens::RADIUS_CONTROL),
                    stroke: egui::Stroke::new(1.0, cx.theme.border),
                    shadow: crate::ui::widgets::DIALOG_SHADOW,
                    ..Default::default()
                }
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.spacing_mut().button_padding = egui::vec2(8.0, 4.0);

                    if has_entries {
                        if is_single
                            && ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new(cx.language.t("rename"))
                                            .size(12.0)
                                            .color(cx.theme.fg_primary),
                                    )
                                    .frame(false),
                                )
                                .clicked()
                        {
                            window.sftp_rename_dialog = Some(SftpRenameDialog {
                                panel,
                                old_name: entry_names[0].clone(),
                                new_name: entry_names[0].clone(),
                                error: String::new(),
                            });
                            close_menu = true;
                        }

                        if is_single
                            && !any_dirs
                            && ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new(cx.language.t("edit_file"))
                                            .size(12.0)
                                            .color(cx.theme.fg_primary),
                                    )
                                    .frame(false),
                                )
                                .clicked()
                        {
                            open_editor_in_side(window, panel, &entry_names[0]);
                            close_menu = true;
                        }

                        // Copy the selection into the app clipboard (Finder-style snapshot)
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new(cx.language.t("copy"))
                                        .size(12.0)
                                        .color(cx.theme.fg_primary),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            window.sftp_clipboard = capture_clipboard(window, panel);
                            close_menu = true;
                        }

                        let delete_label = if entry_indices.len() > 1 {
                            format!("{} ({})", cx.language.t("delete_file"), entry_indices.len())
                        } else {
                            cx.language.t("delete_file").to_string()
                        };
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new(delete_label)
                                        .size(12.0)
                                        .color(cx.theme.red),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            window.sftp_confirm_delete = Some(SftpConfirmDelete {
                                panel,
                                names: entry_names.clone(),
                            });
                            close_menu = true;
                        }

                        ui.separator();
                    }

                    // Paste the clipboard into this panel (remote targets must be connected)
                    let paste_ready =
                        window.sftp_clipboard.is_some() && paste_target_ready(window, panel);
                    if ui
                        .add_enabled(
                            paste_ready,
                            egui::Button::new(
                                egui::RichText::new(cx.language.t("paste")).size(12.0),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        if let Some(detail) =
                            execute_paste(window, panel, cx.language.t("duplicate_suffix"))
                        {
                            window.sftp_error_dialog = Some(SftpErrorDialog {
                                title: cx.language.t("paste").to_string(),
                                message: detail,
                            });
                        }
                        close_menu = true;
                    }

                    // Local panel: open a terminal tab at this directory
                    let local_cwd = match panel {
                        SftpPanel::LeftLocal => {
                            Some(window.local_browser_left.current_path.clone())
                        }
                        SftpPanel::RightLocal => {
                            Some(window.local_browser_right.current_path.clone())
                        }
                        _ => None,
                    };
                    if let Some(cwd) = local_cwd {
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new(cx.language.t("open_terminal_here"))
                                        .size(12.0)
                                        .color(cx.theme.fg_primary),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            open_terminal_at = Some(cwd);
                            close_menu = true;
                        }
                    }

                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new(cx.language.t("new_folder"))
                                    .size(12.0)
                                    .color(cx.theme.fg_primary),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        window.sftp_new_folder_dialog = Some(SftpNewFolderDialog {
                            panel,
                            name: String::new(),
                            error: String::new(),
                        });
                        close_menu = true;
                    }

                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new(cx.language.t("new_file"))
                                    .size(12.0)
                                    .color(cx.theme.fg_primary),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        window.sftp_new_file_dialog = Some(SftpNewFileDialog {
                            panel,
                            name: String::new(),
                            error: String::new(),
                        });
                        close_menu = true;
                    }
                });
            });

        if close_menu {
            window.sftp_context_menu = None;
        } else if !menu_just_opened && ui.ctx().input(|i| i.pointer.any_click()) {
            let menu_rect = area_resp.response.rect;
            if let Some(click_pos) = ui.ctx().input(|i| i.pointer.hover_pos()) {
                if !menu_rect.contains(click_pos) {
                    window.sftp_context_menu = None;
                }
            }
        }
    }

    // ── Render all dialogs (rename, new folder, new file, delete confirm, error) ──
    render_sftp_dialogs(window, ui, cx);

    // ── Resolve embedded-editor outputs (close / save) ──
    resolve_editor_output(window, left_editor_output, true);
    resolve_editor_output(window, right_editor_output, false);

    // ── Handle double-click open file requests ──
    // Each panel routes through the editor occupying its own half — the old
    // path hardcoded the left/right browsers and opened the wrong file.
    if let Some(idx) = local_left_open_file_req {
        let visible = portal::sftp::visible_indices(
            &window.local_browser_left.entries,
            window.local_browser_left.show_hidden_files,
        );
        if let Some(entry) = visible_entry(&window.local_browser_left.entries, &visible, idx) {
            if entry.kind != SftpEntryKind::Directory {
                let name = entry.name.clone();
                open_editor_in_side(window, SftpPanel::LeftLocal, &name);
            }
        }
    }
    if let Some(idx) = local_right_open_file_req {
        let visible = portal::sftp::visible_indices(
            &window.local_browser_right.entries,
            window.local_browser_right.show_hidden_files,
        );
        if let Some(entry) = visible_entry(&window.local_browser_right.entries, &visible, idx) {
            if entry.kind != SftpEntryKind::Directory {
                let name = entry.name.clone();
                open_editor_in_side(window, SftpPanel::RightLocal, &name);
            }
        }
    }
    if let Some(idx) = remote_open_file_req {
        if let Some(ref mut browser) = window.sftp_browser {
            let visible =
                portal::sftp::visible_indices(&browser.entries, browser.show_hidden_files);
            if let Some(entry) = visible_entry(&browser.entries, &visible, idx) {
                if entry.kind != SftpEntryKind::Directory {
                    let name = entry.name.clone();
                    open_editor_in_side(window, SftpPanel::RightRemote, &name);
                }
            }
        }
    }
    if let Some(idx) = left_remote_open_file_req {
        if let Some(ref mut browser) = window.sftp_browser_left {
            let visible =
                portal::sftp::visible_indices(&browser.entries, browser.show_hidden_files);
            if let Some(entry) = visible_entry(&browser.entries, &visible, idx) {
                if entry.kind != SftpEntryKind::Directory {
                    let name = entry.name.clone();
                    open_editor_in_side(window, SftpPanel::LeftRemote, &name);
                }
            }
        }
    }

    // Panel connects are routed through the app layer: protected hosts must
    // clear the owner gate first, and the (unchanged) connect body now lives
    // in PortalApp::gate_connect_sftp.
    ViewActions {
        open_terminal_at,
        connect_sftp_left: left_connect_host.filter(|i| *i < cx.hosts.len()),
        connect_sftp_right: connect_host.filter(|i| *i < cx.hosts.len()),
        ..Default::default()
    }
}

/// Apply one embedded editor's output to its half: close on demand, or
/// persist the edited content (closing on success, surfacing errors inline).
fn resolve_editor_output(window: &mut AppWindow, out: Option<EditorOutput>, left: bool) {
    let Some(out) = out else { return };
    let slot = if left {
        &mut window.sftp_editor_left
    } else {
        &mut window.sftp_editor_right
    };
    if out.close {
        *slot = None;
        return;
    }
    if let Some(content) = out.save {
        let target = slot.as_ref().map(|e| (e.panel, e.file_path.clone()));
        if let Some((panel, path)) = target {
            match execute_editor_save(window, panel, &path, &content) {
                Ok(()) => {
                    if left {
                        window.sftp_editor_left = None;
                    } else {
                        window.sftp_editor_right = None;
                    }
                }
                Err(e) => {
                    let slot = if left {
                        window.sftp_editor_left.as_mut()
                    } else {
                        window.sftp_editor_right.as_mut()
                    };
                    if let Some(ed) = slot {
                        ed.error = e;
                    }
                }
            }
        }
    }
}

/// Render SFTP-related dialogs
pub fn render_sftp_dialogs(window: &mut AppWindow, ui: &mut egui::Ui, cx: &mut WindowContext) {
    // Rename dialog
    let mut rename_action: Option<(SftpPanel, String, String)> = None;
    let mut close_rename = false;
    if let Some(ref mut dialog) = window.sftp_rename_dialog {
        let mut open = true;
        widgets::modal_overlay(
            ui.ctx(),
            egui::Id::new("modal_overlay").with("sftp_rename"),
            cx.theme,
        );
        egui::Window::new(cx.language.t("rename"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .min_size(egui::vec2(280.0, 0.0))
            .default_size(egui::vec2(DIALOG_WIDTH_SM, 0.0))
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .title_bar(false)
            .frame(widgets::dialog_frame(cx.theme))
            .show(ui.ctx(), |ui| {
                ui.horizontal(|ui| {
                    let _ = icons::show(ui, Icon::Pencil, IconStyle::DIALOG, cx.theme.accent);
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(cx.language.t("rename"))
                            .size(15.0)
                            .color(cx.theme.fg_primary)
                            .strong(),
                    );
                });
                ui.add_space(10.0);

                ui.label(
                    egui::RichText::new(cx.language.t("new_name"))
                        .size(12.0)
                        .color(cx.theme.fg_dim),
                );
                ui.add_space(4.0);
                let te = ui.add(
                    egui::TextEdit::singleline(&mut dialog.new_name)
                        .desired_width(260.0)
                        .hint_text(
                            egui::RichText::new(cx.language.t("new_name"))
                                .color(cx.theme.hint_color())
                                .italics(),
                        )
                        .text_color(cx.theme.fg_primary)
                        .font(egui::FontId::proportional(13.0)),
                );
                if te.lost_focus()
                    && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter))
                    && !dialog.new_name.is_empty()
                    && dialog.new_name != dialog.old_name
                {
                    rename_action = Some((
                        dialog.panel,
                        dialog.old_name.clone(),
                        dialog.new_name.clone(),
                    ));
                    close_rename = true;
                }
                te.request_focus();

                if !dialog.error.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(&dialog.error)
                            .size(11.0)
                            .color(cx.theme.red),
                    );
                }

                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(widgets::primary_button(cx.language.t("save"), cx.theme))
                            .clicked()
                            && !dialog.new_name.is_empty()
                            && dialog.new_name != dialog.old_name
                        {
                            rename_action = Some((
                                dialog.panel,
                                dialog.old_name.clone(),
                                dialog.new_name.clone(),
                            ));
                            close_rename = true;
                        }
                        if ui
                            .add(widgets::secondary_button(cx.language.t("cancel"), cx.theme))
                            .clicked()
                        {
                            close_rename = true;
                        }
                    });
                });
            });
        if !open {
            close_rename = true;
        }
    }
    if close_rename {
        window.sftp_rename_dialog = None;
    }
    if let Some((panel, old_name, new_name)) = rename_action {
        match panel {
            SftpPanel::LeftLocal => {
                if let Err(e) = window.local_browser_left.rename(&old_name, &new_name) {
                    log::error!("Local rename error: {}", e);
                }
            }
            SftpPanel::LeftRemote => {
                if let Some(ref mut browser) = window.sftp_browser_left {
                    let from = format!(
                        "{}/{}",
                        browser.current_path.trim_end_matches('/'),
                        old_name
                    );
                    let to = format!(
                        "{}/{}",
                        browser.current_path.trim_end_matches('/'),
                        new_name
                    );
                    browser.rename(&from, &to);
                }
            }
            SftpPanel::RightRemote => {
                if let Some(ref mut browser) = window.sftp_browser {
                    let from = format!(
                        "{}/{}",
                        browser.current_path.trim_end_matches('/'),
                        old_name
                    );
                    let to = format!(
                        "{}/{}",
                        browser.current_path.trim_end_matches('/'),
                        new_name
                    );
                    browser.rename(&from, &to);
                }
            }
            SftpPanel::RightLocal => {
                if let Err(e) = window.local_browser_right.rename(&old_name, &new_name) {
                    log::error!("Local rename error: {}", e);
                }
            }
        }
    }

    // New Folder dialog
    let mut create_dir_action: Option<(SftpPanel, String)> = None;
    let mut close_new_folder = false;
    if let Some(ref mut dialog) = window.sftp_new_folder_dialog {
        let mut open = true;
        widgets::modal_overlay(
            ui.ctx(),
            egui::Id::new("modal_overlay").with("sftp_new_folder"),
            cx.theme,
        );
        egui::Window::new(cx.language.t("new_folder"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .min_size(egui::vec2(280.0, 0.0))
            .default_size(egui::vec2(DIALOG_WIDTH_SM, 0.0))
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .title_bar(false)
            .frame(widgets::dialog_frame(cx.theme))
            .show(ui.ctx(), |ui| {
                ui.horizontal(|ui| {
                    let _ = icons::show(ui, Icon::FolderPlus, IconStyle::DIALOG, cx.theme.accent);
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(cx.language.t("new_folder"))
                            .size(15.0)
                            .color(cx.theme.fg_primary)
                            .strong(),
                    );
                });
                ui.add_space(10.0);

                ui.label(
                    egui::RichText::new(cx.language.t("folder_name"))
                        .size(12.0)
                        .color(cx.theme.fg_dim),
                );
                ui.add_space(4.0);
                let te = ui.add(
                    egui::TextEdit::singleline(&mut dialog.name)
                        .desired_width(260.0)
                        .hint_text(
                            egui::RichText::new(cx.language.t("folder_name"))
                                .color(cx.theme.hint_color())
                                .italics(),
                        )
                        .text_color(cx.theme.fg_primary)
                        .font(egui::FontId::proportional(13.0)),
                );
                if te.lost_focus()
                    && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter))
                    && !dialog.name.is_empty()
                {
                    create_dir_action = Some((dialog.panel, dialog.name.clone()));
                    close_new_folder = true;
                }
                te.request_focus();

                if !dialog.error.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(&dialog.error)
                            .size(11.0)
                            .color(cx.theme.red),
                    );
                }

                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(widgets::primary_button(cx.language.t("save"), cx.theme))
                            .clicked()
                            && !dialog.name.is_empty()
                        {
                            create_dir_action = Some((dialog.panel, dialog.name.clone()));
                            close_new_folder = true;
                        }
                        if ui
                            .add(widgets::secondary_button(cx.language.t("cancel"), cx.theme))
                            .clicked()
                        {
                            close_new_folder = true;
                        }
                    });
                });
            });
        if !open {
            close_new_folder = true;
        }
    }
    if close_new_folder {
        window.sftp_new_folder_dialog = None;
    }
    if let Some((panel, name)) = create_dir_action {
        match panel {
            SftpPanel::LeftLocal => {
                if let Err(e) = window.local_browser_left.create_dir(&name) {
                    log::error!("Local create dir error: {}", e);
                }
            }
            SftpPanel::LeftRemote => {
                if let Some(ref mut browser) = window.sftp_browser_left {
                    let path = format!("{}/{}", browser.current_path.trim_end_matches('/'), name);
                    browser.create_dir(&path);
                }
            }
            SftpPanel::RightRemote => {
                if let Some(ref mut browser) = window.sftp_browser {
                    let path = format!("{}/{}", browser.current_path.trim_end_matches('/'), name);
                    browser.create_dir(&path);
                }
            }
            SftpPanel::RightLocal => {
                if let Err(e) = window.local_browser_right.create_dir(&name) {
                    log::error!("Local create dir error: {}", e);
                }
            }
        }
    }

    // New File dialog
    let mut create_file_action: Option<(SftpPanel, String)> = None;
    let mut close_new_file = false;
    if let Some(ref mut dialog) = window.sftp_new_file_dialog {
        let mut open = true;
        widgets::modal_overlay(
            ui.ctx(),
            egui::Id::new("modal_overlay").with("sftp_new_file"),
            cx.theme,
        );
        egui::Window::new(cx.language.t("new_file"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .min_size(egui::vec2(280.0, 0.0))
            .default_size(egui::vec2(DIALOG_WIDTH_SM, 0.0))
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .title_bar(false)
            .frame(widgets::dialog_frame(cx.theme))
            .show(ui.ctx(), |ui| {
                ui.horizontal(|ui| {
                    let _ = icons::show(ui, Icon::FilePlus, IconStyle::DIALOG, cx.theme.accent);
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(cx.language.t("new_file"))
                            .size(15.0)
                            .color(cx.theme.fg_primary)
                            .strong(),
                    );
                });
                ui.add_space(10.0);

                ui.label(
                    egui::RichText::new(cx.language.t("file_name"))
                        .size(12.0)
                        .color(cx.theme.fg_dim),
                );
                ui.add_space(4.0);
                let te = ui.add(
                    egui::TextEdit::singleline(&mut dialog.name)
                        .desired_width(260.0)
                        .hint_text(
                            egui::RichText::new(cx.language.t("file_name"))
                                .color(cx.theme.hint_color())
                                .italics(),
                        )
                        .text_color(cx.theme.fg_primary)
                        .font(egui::FontId::proportional(13.0)),
                );
                if te.lost_focus()
                    && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter))
                    && !dialog.name.is_empty()
                {
                    create_file_action = Some((dialog.panel, dialog.name.clone()));
                    close_new_file = true;
                }
                te.request_focus();

                if !dialog.error.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(&dialog.error)
                            .size(11.0)
                            .color(cx.theme.red),
                    );
                }

                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(widgets::primary_button(cx.language.t("save"), cx.theme))
                            .clicked()
                            && !dialog.name.is_empty()
                        {
                            create_file_action = Some((dialog.panel, dialog.name.clone()));
                            close_new_file = true;
                        }
                        if ui
                            .add(widgets::secondary_button(cx.language.t("cancel"), cx.theme))
                            .clicked()
                        {
                            close_new_file = true;
                        }
                    });
                });
            });
        if !open {
            close_new_file = true;
        }
    }
    if close_new_file {
        window.sftp_new_file_dialog = None;
    }
    if let Some((panel, name)) = create_file_action {
        match panel {
            SftpPanel::LeftLocal => {
                let path = format!(
                    "{}/{}",
                    window.local_browser_left.current_path.trim_end_matches('/'),
                    name
                );
                match std::fs::write(&path, b"") {
                    Ok(_) => window.local_browser_left.refresh(),
                    Err(e) => log::error!("Local create file error: {}", e),
                }
            }
            SftpPanel::LeftRemote => {
                if let Some(ref mut browser) = window.sftp_browser_left {
                    let path = format!("{}/{}", browser.current_path.trim_end_matches('/'), name);
                    browser.write_file(&path, Vec::new());
                }
            }
            SftpPanel::RightRemote => {
                if let Some(ref mut browser) = window.sftp_browser {
                    let path = format!("{}/{}", browser.current_path.trim_end_matches('/'), name);
                    browser.write_file(&path, Vec::new());
                }
            }
            SftpPanel::RightLocal => {
                let path = format!(
                    "{}/{}",
                    window
                        .local_browser_right
                        .current_path
                        .trim_end_matches('/'),
                    name
                );
                match std::fs::write(&path, b"") {
                    Ok(_) => window.local_browser_right.refresh(),
                    Err(e) => log::error!("Local create file error: {}", e),
                }
            }
        }
    }

    // Delete confirmation dialog
    let mut delete_action: Option<(SftpPanel, Vec<String>)> = None;
    let mut close_delete = false;
    if let Some(ref dialog) = window.sftp_confirm_delete {
        let names = dialog.names.clone();
        let panel = dialog.panel;
        let mut open = true;
        widgets::modal_overlay(
            ui.ctx(),
            egui::Id::new("modal_overlay").with("sftp_delete_file"),
            cx.theme,
        );
        egui::Window::new(cx.language.t("delete_file"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .min_size(egui::vec2(280.0, 0.0))
            .default_size(egui::vec2(DIALOG_WIDTH_SM, 0.0))
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .title_bar(false)
            .frame(widgets::dialog_frame(cx.theme))
            .show(ui.ctx(), |ui| {
                ui.horizontal(|ui| {
                    let _ = icons::show(ui, Icon::TriangleAlert, IconStyle::DIALOG, cx.theme.red);
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(cx.language.t("delete_file"))
                            .size(15.0)
                            .color(cx.theme.fg_primary)
                            .strong(),
                    );
                });
                ui.add_space(10.0);

                let confirm_msg = if names.len() == 1 {
                    cx.language.tf("delete_file_confirm", &names[0])
                } else {
                    cx.language
                        .tf("delete_items_confirm", &names.len().to_string())
                };
                ui.label(
                    egui::RichText::new(confirm_msg)
                        .size(13.0)
                        .color(cx.theme.fg_primary),
                );
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(cx.language.t("confirm_delete"))
                        .size(11.0)
                        .color(cx.theme.fg_dim),
                );

                ui.add_space(16.0);

                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(widgets::danger_button(
                                cx.language.t("delete_file"),
                                cx.theme,
                            ))
                            .clicked()
                        {
                            delete_action = Some((panel, names.clone()));
                            close_delete = true;
                        }
                        if ui
                            .add(widgets::secondary_button(cx.language.t("cancel"), cx.theme))
                            .clicked()
                        {
                            close_delete = true;
                        }
                    });
                });
            });
        if !open {
            close_delete = true;
        }
    }
    if close_delete {
        window.sftp_confirm_delete = None;
    }

    // Error dialog
    let mut close_error = false;
    if let Some(ref dialog) = window.sftp_error_dialog {
        let mut open = true;
        widgets::modal_overlay(
            ui.ctx(),
            egui::Id::new("modal_overlay").with("sftp_confirm"),
            cx.theme,
        );
        egui::Window::new(dialog.title.clone())
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .min_size(egui::vec2(280.0, 0.0))
            .default_size(egui::vec2(400.0, 0.0))
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .title_bar(false)
            .frame(widgets::dialog_frame(cx.theme))
            .show(ui.ctx(), |ui| {
                ui.vertical_centered(|ui| {
                    ui.horizontal(|ui| {
                        let _ = icons::show(ui, Icon::CircleX, IconStyle::DIALOG_LG, cx.theme.red);
                        ui.add_space(10.0);
                        ui.label(
                            egui::RichText::new(&dialog.title)
                                .size(16.0)
                                .strong()
                                .color(cx.theme.fg_primary),
                        );
                    });
                    ui.add_space(16.0);
                    ui.label(
                        egui::RichText::new(&dialog.message)
                            .size(13.0)
                            .color(cx.theme.fg_dim),
                    );
                    ui.add_space(20.0);
                    ui.vertical_centered(|ui| {
                        if ui.add(widgets::primary_button("确定", cx.theme)).clicked() {
                            close_error = true;
                        }
                    });
                });
            });
        if !open {
            close_error = true;
        }
    }
    if close_error {
        window.sftp_error_dialog = None;
    }

    if let Some((panel, names)) = delete_action {
        for name in &names {
            match panel {
                SftpPanel::LeftLocal => {
                    if let Err(e) = window.local_browser_left.delete(name) {
                        let error_msg = format!("删除失败：{}\n\n文件：{}", e, name);
                        window.sftp_error_dialog = Some(SftpErrorDialog {
                            title: "删除文件失败".to_string(),
                            message: error_msg,
                        });
                    }
                }
                SftpPanel::LeftRemote => {
                    if let Some(ref mut browser) = window.sftp_browser_left {
                        let path =
                            format!("{}/{}", browser.current_path.trim_end_matches('/'), name);
                        browser.delete(&path);
                    }
                }
                SftpPanel::RightRemote => {
                    if let Some(ref mut browser) = window.sftp_browser {
                        let path =
                            format!("{}/{}", browser.current_path.trim_end_matches('/'), name);
                        browser.delete(&path);
                    }
                }
                SftpPanel::RightLocal => {
                    if let Err(e) = window.local_browser_right.delete(name) {
                        let error_msg = format!("删除失败：{}\n\n文件：{}", e, name);
                        window.sftp_error_dialog = Some(SftpErrorDialog {
                            title: "删除文件失败".to_string(),
                            message: error_msg,
                        });
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod editor_resolve_tests {
    use super::*;
    use crate::ui::pane::test_tab;
    use crate::ui::types::sftp_types::SftpEmbeddedEditor;

    fn test_window(tag: &str) -> AppWindow {
        AppWindow::new_window(
            egui::ViewportId(egui::Id::new(format!("resolve-test-{}", tag))),
            test_tab("Tab 1"),
            1,
        )
    }

    fn make_editor(panel: SftpPanel, file_path: String) -> SftpEmbeddedEditor {
        SftpEmbeddedEditor {
            panel,
            file_path,
            file_name: "a.txt".to_string(),
            directory: String::new(),
            content: "buffer".to_string(),
            original_content: "buffer".to_string(),
            loading: false,
            error: String::new(),
            confirm_close: false,
        }
    }

    fn temp_dir_with(tag: &str, files: &[(&str, &str)]) -> String {
        let dir =
            std::env::temp_dir().join(format!("portal_resolve_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, content) in files {
            std::fs::write(dir.join(name), content).unwrap();
        }
        dir.to_string_lossy().to_string()
    }

    #[test]
    fn none_output_is_noop() {
        let mut window = test_window("noop");
        window.sftp_editor_left = Some(make_editor(SftpPanel::LeftLocal, "/tmp/a.txt".into()));
        resolve_editor_output(&mut window, None, true);
        assert!(window.sftp_editor_left.is_some());
    }

    #[test]
    fn close_clears_slot_and_never_touches_file() {
        let dir = temp_dir_with("close", &[("a.txt", "on disk")]);
        let mut window = test_window("close");
        window.local_browser_left.current_path = dir.clone();
        window.sftp_editor_left = Some(make_editor(SftpPanel::LeftLocal, format!("{}/a.txt", dir)));
        window.sftp_editor_right =
            Some(make_editor(SftpPanel::RightLocal, "/tmp/other.txt".into()));

        resolve_editor_output(
            &mut window,
            Some(EditorOutput {
                close: true,
                save: None,
            }),
            true,
        );
        assert!(window.sftp_editor_left.is_none());
        assert!(
            window.sftp_editor_right.is_some(),
            "the other half's editor must survive"
        );
        assert_eq!(
            std::fs::read_to_string(format!("{}/a.txt", dir)).unwrap(),
            "on disk"
        );
    }

    #[test]
    fn save_persists_then_closes() {
        let dir = temp_dir_with("save_ok", &[("a.txt", "old")]);
        let mut window = test_window("save_ok");
        window.local_browser_left.current_path = dir.clone();
        window.sftp_editor_left = Some(make_editor(SftpPanel::LeftLocal, format!("{}/a.txt", dir)));

        resolve_editor_output(
            &mut window,
            Some(EditorOutput {
                close: false,
                save: Some("saved!".into()),
            }),
            true,
        );
        assert!(
            window.sftp_editor_left.is_none(),
            "successful save closes the editor"
        );
        assert_eq!(
            std::fs::read_to_string(format!("{}/a.txt", dir)).unwrap(),
            "saved!"
        );
    }

    #[test]
    fn failed_save_keeps_editor_with_error() {
        let dir = temp_dir_with("save_err", &[]);
        std::fs::create_dir(format!("{}/subdir", dir)).unwrap();
        let mut window = test_window("save_err");
        window.local_browser_left.current_path = dir.clone();
        window.sftp_editor_left =
            Some(make_editor(SftpPanel::LeftLocal, format!("{}/subdir", dir)));

        resolve_editor_output(
            &mut window,
            Some(EditorOutput {
                close: false,
                save: Some("x".into()),
            }),
            true,
        );
        let ed = window
            .sftp_editor_left
            .as_ref()
            .expect("failed save keeps the editor open");
        assert!(!ed.error.is_empty());
    }

    #[test]
    fn right_side_save_routes_through_right_browser() {
        let dir = temp_dir_with("save_right", &[("b.txt", "right-old")]);
        let mut window = test_window("save_right");
        window.local_browser_right.current_path = dir.clone();
        window.sftp_editor_right =
            Some(make_editor(SftpPanel::RightLocal, format!("{}/b.txt", dir)));

        resolve_editor_output(
            &mut window,
            Some(EditorOutput {
                close: false,
                save: Some("right-new".into()),
            }),
            false,
        );
        assert!(window.sftp_editor_right.is_none());
        assert_eq!(
            std::fs::read_to_string(format!("{}/b.txt", dir)).unwrap(),
            "right-new"
        );
    }
}
