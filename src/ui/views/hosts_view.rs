//! # Hosts View
//!
//! Rendering for the hosts management page.

use eframe::egui;
use std::sync::{Arc, Mutex};

// These types are defined in pane_view.rs
use crate::config::HostEntry;
use crate::ssh::test_connection;
use crate::ui::icons::{self, Icon, IconStyle};
use crate::ui::pane::AppWindow;
use crate::ui::pane_view::{ViewActions, WindowContext};
use crate::ui::tokens::*;
use crate::ui::types::dialogs::{AuthMethodChoice, CredentialMode, KeySourceChoice, TestConnState};
use crate::ui::widgets;

/// Render hosts view for this window
pub fn render_hosts_view(
    window: &mut AppWindow,
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    cx: &mut WindowContext,
) -> ViewActions {
    let mut actions = ViewActions::default();
    let mut connect_ssh_host_idx: Option<usize> = None;
    let mut edit_host_index: Option<usize> = None;

    ui.add_space(0.0);

    // Collect all unique groups and tags — borrowed views, so the filter
    // dropdowns don't clone every group/tag string per frame.
    let mut all_groups: Vec<&str> = Vec::new();
    let mut all_tags: Vec<&str> = Vec::new();
    for host in cx.hosts.iter() {
        if !host.is_local {
            if !host.group.is_empty() && !all_groups.contains(&host.group.as_str()) {
                all_groups.push(host.group.as_str());
            }
            for tag in &host.tags {
                if !all_tags.contains(&tag.as_str()) {
                    all_tags.push(tag);
                }
            }
        }
    }
    all_groups.sort();
    all_tags.sort();

    // Top navigation bar
    egui::TopBottomPanel::top("hosts_nav_bar")
        .frame(egui::Frame {
            fill: cx.theme.bg_secondary,
            inner_margin: egui::Margin::symmetric(8.0, 8.0),
            stroke: egui::Stroke::NONE,
            ..Default::default()
        })
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(cx.language.t("hosts"))
                        .color(cx.theme.fg_dim)
                        .size(FONT_BASE)
                        .strong(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::icon_text_button(
                        ui,
                        Icon::Plus,
                        IconStyle::PRIMARY,
                        cx.language.t("new_host"),
                        cx.theme.accent,
                    )
                    .clicked()
                    {
                        window.add_host_dialog.open_new();
                    }
                });
            });
            ui.add_space(4.0);
        });

    egui::CentralPanel::default()
        .frame(egui::Frame {
            fill: cx.theme.bg_primary,
            ..Default::default()
        })
        .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("hosts_page_scroll")
                .show(ui, |ui| {
                    ui.add_space(SPACE_SM);

                    // Filter bar
                    ui.horizontal(|ui| {
                        widgets::style_combo_button(ui, cx.theme);

                        ui.add_space(ui.available_width() - 210.0);

                        // Group filter
                        let group_label = if window.host_filter.group.is_empty() {
                            cx.language.t("group").to_string()
                        } else {
                            window.host_filter.group.clone()
                        };
                        egui::ComboBox::from_id_salt("group_filter")
                            .selected_text(
                                egui::RichText::new(group_label)
                                    .color(cx.theme.accent)
                                    .size(FONT_MD),
                            )
                            .width(90.0)
                            .show_ui(ui, |ui| {
                                widgets::style_dropdown(ui, cx.theme);
                                if widgets::dropdown_item(
                                    ui,
                                    cx.theme,
                                    cx.language.t("snippet_default_group"),
                                    window.host_filter.group.is_empty(),
                                )
                                .clicked()
                                {
                                    window.host_filter.group.clear();
                                    ui.close_menu();
                                }
                                for group in &all_groups {
                                    if widgets::dropdown_item(
                                        ui,
                                        cx.theme,
                                        (*group).to_owned(),
                                        window.host_filter.group == *group,
                                    )
                                    .clicked()
                                    {
                                        window.host_filter.group = (*group).to_owned();
                                        ui.close_menu();
                                    }
                                }
                            });

                        ui.add_space(SPACE_SM - 2.0);

                        // Tag filter
                        let tag_label = if window.host_filter.tag.is_empty() {
                            cx.language.t("tag").to_string()
                        } else {
                            window.host_filter.tag.clone()
                        };
                        egui::ComboBox::from_id_salt("tag_filter")
                            .selected_text(
                                egui::RichText::new(tag_label)
                                    .color(cx.theme.accent)
                                    .size(FONT_MD),
                            )
                            .width(90.0)
                            .show_ui(ui, |ui| {
                                widgets::style_dropdown(ui, cx.theme);
                                if widgets::dropdown_item(
                                    ui,
                                    cx.theme,
                                    cx.language.t("snippet_default_group"),
                                    window.host_filter.tag.is_empty(),
                                )
                                .clicked()
                                {
                                    window.host_filter.tag.clear();
                                    ui.close_menu();
                                }
                                for tag in &all_tags {
                                    if widgets::dropdown_item(
                                        ui,
                                        cx.theme,
                                        (*tag).to_owned(),
                                        window.host_filter.tag == *tag,
                                    )
                                    .clicked()
                                    {
                                        window.host_filter.tag = (*tag).to_owned();
                                        ui.close_menu();
                                    }
                                }
                            });

                        ui.add_space(SPACE_SM);

                        if window.host_filter.is_active()
                            && ui
                                .add(widgets::text_button(
                                    cx.language.t("clear_history"),
                                    cx.theme.accent,
                                ))
                                .clicked()
                        {
                            window.host_filter.clear();
                        }
                    });

                    ui.add_space(SPACE_SM);

                    // LOCAL section
                    ui.horizontal(|ui| {
                        ui.add_space(SPACE_XL);
                        ui.label(
                            egui::RichText::new(cx.language.t("local"))
                                .color(cx.theme.fg_dim)
                                .size(FONT_XS)
                                .strong(),
                        );
                    });
                    ui.add_space(SPACE_XS);

                    for host in cx.hosts.iter() {
                        if !host.is_local {
                            continue;
                        }
                        let width = ui.available_width();
                        let (rect, resp) =
                            ui.allocate_exact_size(egui::vec2(width, 36.0), egui::Sense::click());
                        widgets::row_hover(ui, rect, resp.hovered(), cx.theme);
                        // Local machine row — HardDrive (this is the machine
                        // itself, distinct from the nav's Terminal glyph).
                        icons::paint_left_centered(
                            ui.painter(),
                            egui::pos2(rect.min.x + 24.0, rect.center().y),
                            Icon::HardDrive,
                            IconStyle::INLINE,
                            cx.theme.green,
                        );
                        ui.painter().text(
                            egui::pos2(rect.min.x + 48.0, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            &host.name,
                            egui::FontId::proportional(13.0),
                            cx.theme.fg_primary,
                        );
                        if resp.clicked() {
                            actions.add_local_tab = true;
                        }
                    }

                    ui.add_space(SPACE_XL);

                    // SSH HOSTS section
                    ui.horizontal(|ui| {
                        ui.add_space(SPACE_XL);
                        ui.label(
                            egui::RichText::new(cx.language.t("ssh_hosts"))
                                .color(cx.theme.fg_dim)
                                .size(FONT_XS)
                                .strong(),
                        );
                    });
                    ui.add_space(SPACE_XS);

                    // Collect groups
                    let mut groups: Vec<String> = Vec::new();
                    for host in cx.hosts.iter() {
                        if !host.is_local
                            && !host.group.is_empty()
                            && !groups.contains(&host.group)
                            && window.host_filter.matches(host)
                        {
                            groups.push(host.group.clone());
                        }
                    }

                    // Ungrouped SSH hosts
                    for (i, host) in cx.hosts.iter().enumerate() {
                        if host.is_local || !host.group.is_empty() {
                            continue;
                        }
                        if !window.host_filter.matches(host) {
                            continue;
                        }

                        let row_h = 58.0;
                        let width = ui.available_width();
                        let (rect, resp) =
                            ui.allocate_exact_size(egui::vec2(width, row_h), egui::Sense::click());
                        let hovered = resp.hovered();
                        widgets::row_hover(ui, rect, hovered, cx.theme);
                        ui.painter().text(
                            egui::pos2(rect.min.x + 24.0, rect.min.y + 18.0),
                            egui::Align2::LEFT_CENTER,
                            "@",
                            egui::FontId::proportional(12.0),
                            cx.theme.accent,
                        );
                        ui.painter().text(
                            egui::pos2(rect.min.x + 46.0, rect.min.y + 18.0),
                            egui::Align2::LEFT_CENTER,
                            &host.name,
                            egui::FontId::proportional(13.0),
                            cx.theme.fg_primary,
                        );
                        let name_w = ui.fonts(|f| {
                            f.layout_no_wrap(
                                host.name.clone(),
                                egui::FontId::proportional(13.0),
                                egui::Color32::WHITE,
                            )
                            .rect
                            .width()
                        });
                        let mut badge_x = rect.min.x + 46.0 + name_w + 8.0;
                        badge_x +=
                            forward_badge(ui, window, host, badge_x, rect.min.y + 18.0, cx.theme);
                        badge_x += sftp_badge(ui, cx, host, badge_x, rect.min.y + 18.0);
                        protected_badge(ui, host, badge_x, rect.min.y + 18.0, cx.theme);
                        record_badge(ui, host, rect, cx.theme);
                        let detail = if host.username.is_empty() {
                            format!("{}:{}", host.host, host.port)
                        } else {
                            format!("{}@{}:{}", host.username, host.host, host.port)
                        };
                        ui.painter().text(
                            egui::pos2(rect.min.x + 46.0, rect.min.y + 34.0),
                            egui::Align2::LEFT_CENTER,
                            detail,
                            egui::FontId::proportional(10.0),
                            cx.theme.fg_dim,
                        );

                        if !host.tags.is_empty() {
                            let tag_text = format!("tag: {}", host.tags.join(", "));
                            let tag_clip_rect = egui::Rect::from_min_max(
                                egui::pos2(rect.min.x + 46.0, rect.min.y + 44.0),
                                egui::pos2(rect.max.x - 80.0, rect.min.y + row_h - 4.0),
                            );
                            ui.painter().with_clip_rect(tag_clip_rect).text(
                                egui::pos2(tag_clip_rect.min.x, tag_clip_rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                tag_text,
                                egui::FontId::proportional(9.0),
                                cx.theme.fg_dim,
                            );
                        }

                        let visible_right = ui.clip_rect().max.x;
                        let btn_rect = egui::Rect::from_center_size(
                            egui::pos2(visible_right - 40.0, rect.min.y + 26.0),
                            egui::vec2(56.0, 22.0),
                        );
                        if hovered {
                            let pointer_pos = ui.ctx().input(|i| i.pointer.hover_pos());
                            let over_btn = pointer_pos.is_some_and(|p| btn_rect.contains(p));

                            let btn_bg = if over_btn {
                                cx.theme.accent
                            } else {
                                cx.theme.bg_elevated
                            };
                            let btn_text = if over_btn {
                                cx.theme.bg_primary
                            } else {
                                cx.theme.accent
                            };
                            ui.painter().rect(
                                btn_rect,
                                crate::ui::tokens::RADIUS_CONTROL,
                                btn_bg,
                                egui::Stroke::new(1.0, cx.theme.accent),
                            );
                            ui.painter().text(
                                btn_rect.center(),
                                egui::Align2::CENTER_CENTER,
                                cx.language.t("connect"),
                                egui::FontId::proportional(11.0),
                                btn_text,
                            );
                        }
                        if resp.clicked() {
                            let click_pos = ui.ctx().input(|i| i.pointer.interact_pos());
                            if click_pos.is_some_and(|p| btn_rect.contains(p)) {
                                connect_ssh_host_idx = Some(i);
                            } else {
                                edit_host_index = Some(i);
                            }
                        }
                    }

                    // Grouped SSH hosts
                    for group in &groups {
                        ui.add_space(SPACE_MD);
                        ui.horizontal(|ui| {
                            ui.add_space(SPACE_XL);
                            ui.label(widgets::section_header(group, cx.theme));
                        });
                        ui.add_space(SPACE_XS);
                        for (i, host) in cx.hosts.iter().enumerate() {
                            if host.is_local || host.group != *group {
                                continue;
                            }
                            if !window.host_filter.matches(host) {
                                continue;
                            }

                            let row_h = 58.0;
                            let width = ui.available_width();
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(width, row_h),
                                egui::Sense::click(),
                            );
                            let hovered = resp.hovered();
                            widgets::row_hover(ui, rect, hovered, cx.theme);
                            ui.painter().text(
                                egui::pos2(rect.min.x + 24.0, rect.min.y + 18.0),
                                egui::Align2::LEFT_CENTER,
                                "@",
                                egui::FontId::proportional(12.0),
                                cx.theme.accent,
                            );
                            ui.painter().text(
                                egui::pos2(rect.min.x + 46.0, rect.min.y + 18.0),
                                egui::Align2::LEFT_CENTER,
                                &host.name,
                                egui::FontId::proportional(13.0),
                                cx.theme.fg_primary,
                            );
                            let name_w = ui.fonts(|f| {
                                f.layout_no_wrap(
                                    host.name.clone(),
                                    egui::FontId::proportional(13.0),
                                    egui::Color32::WHITE,
                                )
                                .rect
                                .width()
                            });
                            let mut badge_x = rect.min.x + 46.0 + name_w + 8.0;
                            badge_x += forward_badge(
                                ui,
                                window,
                                host,
                                badge_x,
                                rect.min.y + 18.0,
                                cx.theme,
                            );
                            badge_x += sftp_badge(ui, cx, host, badge_x, rect.min.y + 18.0);
                            protected_badge(ui, host, badge_x, rect.min.y + 18.0, cx.theme);
                            record_badge(ui, host, rect, cx.theme);
                            let detail = if host.username.is_empty() {
                                format!("{}:{}", host.host, host.port)
                            } else {
                                format!("{}@{}:{}", host.username, host.host, host.port)
                            };
                            ui.painter().text(
                                egui::pos2(rect.min.x + 46.0, rect.min.y + 34.0),
                                egui::Align2::LEFT_CENTER,
                                detail,
                                egui::FontId::proportional(10.0),
                                cx.theme.fg_dim,
                            );

                            if !host.tags.is_empty() {
                                let tag_text = format!("tag: {}", host.tags.join(", "));
                                let tag_clip_rect = egui::Rect::from_min_max(
                                    egui::pos2(rect.min.x + 46.0, rect.min.y + 44.0),
                                    egui::pos2(rect.max.x - 80.0, rect.min.y + row_h - 4.0),
                                );
                                ui.painter().with_clip_rect(tag_clip_rect).text(
                                    egui::pos2(tag_clip_rect.min.x, tag_clip_rect.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    tag_text,
                                    egui::FontId::proportional(9.0),
                                    cx.theme.fg_dim,
                                );
                            }

                            let visible_right = ui.clip_rect().max.x;
                            let btn_rect = egui::Rect::from_center_size(
                                egui::pos2(visible_right - 40.0, rect.min.y + 26.0),
                                egui::vec2(56.0, 22.0),
                            );
                            if hovered {
                                let pointer_pos = ui.ctx().input(|i| i.pointer.hover_pos());
                                let over_btn = pointer_pos.is_some_and(|p| btn_rect.contains(p));

                                let btn_bg = if over_btn {
                                    cx.theme.accent
                                } else {
                                    cx.theme.bg_elevated
                                };
                                let btn_text = if over_btn {
                                    cx.theme.bg_primary
                                } else {
                                    cx.theme.accent
                                };
                                ui.painter().rect(
                                    btn_rect,
                                    crate::ui::tokens::RADIUS_CONTROL,
                                    btn_bg,
                                    egui::Stroke::new(1.0, cx.theme.accent),
                                );
                                ui.painter().text(
                                    btn_rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    cx.language.t("connect"),
                                    egui::FontId::proportional(11.0),
                                    btn_text,
                                );
                            }
                            if resp.clicked() {
                                let click_pos = ui.ctx().input(|i| i.pointer.interact_pos());
                                if click_pos.is_some_and(|p| btn_rect.contains(p)) {
                                    connect_ssh_host_idx = Some(i);
                                } else {
                                    edit_host_index = Some(i);
                                }
                            }
                        }
                    }

                    ui.add_space(SPACE_XL);
                });
        });

    // Delete confirmation dialog
    if let Some(idx) = window.confirm_delete_host {
        let host_name = cx
            .hosts
            .get(idx)
            .map(|h| h.name.clone())
            .unwrap_or_default();
        let mut open = true;
        widgets::modal_overlay(
            ctx,
            egui::Id::new("modal_overlay").with("delete_host"),
            cx.theme,
        );
        egui::Window::new(cx.language.t("delete_host"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .fixed_size([340.0, 0.0])
            .title_bar(false)
            .frame(widgets::dialog_frame(cx.theme))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let _ = icons::show(ui, Icon::TriangleAlert, IconStyle::DIALOG, cx.theme.red);
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(cx.language.t("delete_host"))
                            .size(15.0)
                            .color(cx.theme.fg_primary)
                            .strong(),
                    );
                });
                ui.add_space(10.0);

                ui.label(
                    egui::RichText::new(cx.language.tf("delete_confirm", &host_name))
                        .color(cx.theme.fg_primary)
                        .size(13.0),
                );
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(cx.language.t("confirm_delete"))
                        .color(cx.theme.fg_dim)
                        .size(11.0),
                );
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(widgets::danger_button(cx.language.t("delete"), cx.theme))
                            .clicked()
                        {
                            actions.delete_host = Some(idx);
                            window.confirm_delete_host = None;
                        }
                        if ui
                            .add(widgets::secondary_button(cx.language.t("cancel"), cx.theme))
                            .clicked()
                        {
                            window.confirm_delete_host = None;
                        }
                    });
                });
            });
        if !open {
            window.confirm_delete_host = None;
        }
    }

    // Handle deferred actions
    if let Some(idx) = connect_ssh_host_idx {
        if idx < cx.hosts.len() {
            actions.connect_ssh = Some(cx.hosts[idx].clone());
        }
    }
    if let Some(idx) = edit_host_index {
        // Route through the app layer: protected hosts must clear the owner
        // gate before the drawer (which shows credentials) opens.
        if idx < cx.hosts.len() {
            actions.request_edit_host = Some(idx);
        }
    }

    actions
}

/// Render the add/edit host drawer
pub fn render_add_host_drawer(window: &mut AppWindow, ctx: &egui::Context, cx: &mut WindowContext) {
    // Poll the async test result
    let polled_result: Option<Result<String, String>> = window
        .add_host_dialog
        .test_conn_result
        .as_ref()
        .and_then(|arc| arc.lock().ok()?.take());
    if let Some(result) = polled_result {
        window.add_host_dialog.test_conn_state = match result {
            Ok(msg) => {
                window.add_host_dialog.show_remove_key_button = false;
                TestConnState::Success(msg)
            }
            Err(msg) => {
                let is_key_error =
                    msg.contains("Host key verification failed") || msg.contains("MITM attack");
                window.add_host_dialog.show_remove_key_button = is_key_error;
                TestConnState::Failed(msg)
            }
        };
        window.add_host_dialog.test_conn_result = None;
    }

    let drawer_title = if window.add_host_dialog.edit_index.is_some() {
        cx.language.t("edit_host")
    } else {
        cx.language.t("new_host_title")
    };

    let mut save_clicked = false;
    let mut test_clicked = false;

    egui::SidePanel::right("add_host_drawer")
        .default_width(widgets::DRAWER_WIDTH)
        .frame(widgets::flat_drawer_frame(cx.theme.bg_secondary))
        .show(ctx, |ui| {
            widgets::drawer_seam(ui, cx.theme);
            // Header
            egui::Frame::none()
                .inner_margin(egui::Margin::symmetric(widgets::FORM_LEFT_MARGIN, 16.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(drawer_title)
                                .size(widgets::FONT_SIZE_TITLE)
                                .strong()
                                .color(cx.theme.fg_primary),
                        );

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            // Close button
                            if widgets::icon_button(
                                ui,
                                cx.theme,
                                Icon::X,
                                IconStyle::DIALOG,
                                cx.theme.fg_dim,
                                Some(cx.theme.fg_primary),
                            )
                            .clicked()
                            {
                                window.add_host_dialog.reset();
                            }
                            // Delete button (edit mode only)
                            if window.add_host_dialog.edit_index.is_some()
                                && widgets::icon_button(
                                    ui,
                                    cx.theme,
                                    Icon::Trash2,
                                    IconStyle::INLINE,
                                    cx.theme.fg_dim,
                                    Some(cx.theme.red),
                                )
                                .on_hover_text(cx.language.t("delete"))
                                .clicked()
                            {
                                window.confirm_delete_host = window.add_host_dialog.edit_index;
                                window.add_host_dialog.open = false;
                            }
                            // Duplicate button (edit mode only): switch the
                            // drawer into add mode prefilled with this host's
                            // values, so only user/credential need changing.
                            // A protected host routes through the app layer's
                            // owner gate (the drawer has no ViewActions
                            // channel — it stashes a request instead).
                            if let Some(idx) = window.add_host_dialog.edit_index {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new(cx.language.t("duplicate"))
                                                .size(FONT_BASE),
                                        )
                                        .frame(false),
                                    )
                                    .on_hover_text(cx.language.t("duplicate"))
                                    .clicked()
                                {
                                    if let Some(host) = cx.hosts.get(idx) {
                                        if host.protected {
                                            window.add_host_dialog.duplicate_gate_request =
                                                Some(idx);
                                        } else if let Some(host) = cx.hosts.get(idx).cloned() {
                                            window.add_host_dialog.open_duplicate(
                                                &host,
                                                cx.language.t("duplicate_suffix"),
                                            );
                                        }
                                    }
                                }
                            }
                        });
                    });
                });

            widgets::form_separator(ui);

            // Content with left margin. The height is capped so the fixed
            // footer (Test/Save/Cancel) always stays visible — an unbounded
            // ScrollArea would take all remaining height and push the buttons
            // below the panel edge.
            egui::ScrollArea::vertical()
                .id_salt("add_host_drawer_scroll")
                .auto_shrink([false, false])
                .max_height((ui.available_height() - widgets::DRAWER_FOOTER_H).max(80.0))
                .show(ui, |ui| {
                    egui::Frame::none()
                        .inner_margin(egui::Margin::symmetric(widgets::FORM_LEFT_MARGIN, 0.0))
                        .show(ui, |ui| {
                            // Name field - full width
                            widgets::form_field(
                                ui,
                                cx.language.t("label"),
                                true,
                                &mut window.add_host_dialog.name,
                                cx.language.t("host_label_hint"),
                                cx.theme,
                            );
                            ui.add_space(widgets::SPACING_FIELD);

                            // Host + Port in same row
                            widgets::form_field_2col(
                                ui,
                                cx.language.t("host_ip"),
                                true,
                                &mut window.add_host_dialog.host,
                                cx.language.t("host_ip_hint"),
                                170.0,
                                cx.language.t("port"),
                                true,
                                &mut window.add_host_dialog.port,
                                cx.language.t("port_hint"),
                                80.0,
                                cx.theme,
                            );
                            ui.add_space(widgets::SPACING_FIELD);

                            // Username + Group in same row
                            widgets::form_field_2col(
                                ui,
                                cx.language.t("username"),
                                true,
                                &mut window.add_host_dialog.username,
                                cx.language.t("username_hint"),
                                125.0,
                                cx.language.t("group"),
                                false,
                                &mut window.add_host_dialog.group,
                                cx.language.t("group_hint"),
                                125.0,
                                cx.theme,
                            );
                            ui.add_space(widgets::SPACING_FIELD);

                            // Tags - full width
                            widgets::form_field(
                                ui,
                                cx.language.t("tag"),
                                false,
                                &mut window.add_host_dialog.tags,
                                cx.language.t("tag_hint"),
                                cx.theme,
                            );

                            widgets::form_separator(ui);

                            // Authentication section
                            ui.label(
                                egui::RichText::new(cx.language.t("authentication"))
                                    .color(cx.theme.fg_primary)
                                    .size(widgets::FONT_SIZE_TITLE)
                                    .strong(),
                            );
                            ui.add_space(widgets::SPACING_FIELD);

                            // Credential mode tabs
                            let has_credentials = !cx.credentials.is_empty();
                            ui.horizontal(|ui| {
                                let modes: [(CredentialMode, &str); 3] = [
                                    (CredentialMode::None, cx.language.t("credential_none")),
                                    (
                                        CredentialMode::Existing,
                                        cx.language.t("credential_existing"),
                                    ),
                                    (CredentialMode::Inline, cx.language.t("credential_inline")),
                                ];
                                for (mode, text) in &modes {
                                    if *mode == CredentialMode::Existing && !has_credentials {
                                        continue;
                                    }
                                    let is_selected =
                                        window.add_host_dialog.credential_mode == *mode;
                                    let text_color = if is_selected {
                                        cx.theme.accent
                                    } else {
                                        cx.theme.fg_dim
                                    };
                                    let bg_color = if is_selected {
                                        cx.theme.accent_alpha(15)
                                    } else {
                                        egui::Color32::TRANSPARENT
                                    };
                                    let btn = egui::Button::new(
                                        egui::RichText::new(*text).size(12.0).color(text_color),
                                    )
                                    .fill(bg_color)
                                    .rounding(crate::ui::tokens::RADIUS_CONTROL)
                                    .stroke(egui::Stroke::new(
                                        1.0,
                                        if is_selected {
                                            cx.theme.accent
                                        } else {
                                            egui::Color32::TRANSPARENT
                                        },
                                    ));
                                    if ui.add(btn).clicked() {
                                        window.add_host_dialog.credential_mode = *mode;
                                    }
                                    ui.add_space(4.0);
                                }
                            });

                            ui.add_space(widgets::SPACING_FIELD);

                            // Existing credential selector
                            if window.add_host_dialog.credential_mode == CredentialMode::Existing {
                                ui.vertical(|ui| {
                                    widgets::form_label(
                                        ui,
                                        cx.language.t("select_credential"),
                                        true,
                                        cx.theme,
                                    );
                                    ui.add_space(widgets::SPACING_LABEL);
                                    let selected_id =
                                        window.add_host_dialog.selected_credential_id.as_ref();
                                    let selected_text = selected_id
                                        .and_then(|id| cx.credentials.iter().find(|c| &c.id == id))
                                        .map(|c| c.name.clone())
                                        .unwrap_or_else(|| {
                                            cx.language.t("select_credential").to_string()
                                        });
                                    widgets::style_combo_button(ui, cx.theme);
                                    egui::ComboBox::from_id_salt("existing_credential")
                                        .selected_text(
                                            egui::RichText::new(selected_text)
                                                .size(widgets::FONT_SIZE_INPUT)
                                                .color(cx.theme.accent),
                                        )
                                        .width(ui.available_width())
                                        .show_ui(ui, |ui| {
                                            widgets::style_dropdown(ui, cx.theme);
                                            for cred in cx.credentials.iter() {
                                                let is_selected = window
                                                    .add_host_dialog
                                                    .selected_credential_id
                                                    .as_ref()
                                                    == Some(&cred.id);
                                                let type_label = match &cred.credential_type {
                                                    crate::config::CredentialType::Password {
                                                        ..
                                                    } => cx.language.t("credential_password"),
                                                    crate::config::CredentialType::SshKey {
                                                        ..
                                                    } => cx.language.t("credential_private_key"),
                                                    crate::config::CredentialType::Agent {
                                                        ..
                                                    } => cx.language.t("credential_agent"),
                                                };
                                                let label =
                                                    format!("{} ({})", cred.name, type_label);
                                                if widgets::dropdown_item(
                                                    ui,
                                                    cx.theme,
                                                    label,
                                                    is_selected,
                                                )
                                                .clicked()
                                                {
                                                    window.add_host_dialog.selected_credential_id =
                                                        Some(cred.id.clone());
                                                    ui.close_menu();
                                                }
                                            }
                                        });
                                });
                            }

                            // Inline credential fields
                            if window.add_host_dialog.credential_mode == CredentialMode::Inline {
                                ui.horizontal(|ui| {
                                    ui.selectable_value(
                                        &mut window.add_host_dialog.auth_method,
                                        AuthMethodChoice::Password,
                                        egui::RichText::new(cx.language.t("password")).size(12.0),
                                    );
                                    ui.selectable_value(
                                        &mut window.add_host_dialog.auth_method,
                                        AuthMethodChoice::Key,
                                        egui::RichText::new(cx.language.t("ssh_key")).size(12.0),
                                    );
                                    ui.selectable_value(
                                        &mut window.add_host_dialog.auth_method,
                                        AuthMethodChoice::Agent,
                                        egui::RichText::new(cx.language.t("auth_agent")).size(12.0),
                                    );
                                });
                                ui.add_space(widgets::SPACING_FIELD);

                                match window.add_host_dialog.auth_method {
                                    AuthMethodChoice::Password => {
                                        widgets::form_field_password(
                                            ui,
                                            cx.language.t("password"),
                                            true,
                                            &mut window.add_host_dialog.password,
                                            cx.language.t("password_hint"),
                                            cx.theme,
                                        );
                                    }
                                    AuthMethodChoice::Key => {
                                        // Key source selector
                                        ui.horizontal(|ui| {
                                            let local_color = if window.add_host_dialog.key_source
                                                == KeySourceChoice::LocalFile
                                            {
                                                cx.theme.accent
                                            } else {
                                                cx.theme.fg_dim
                                            };
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        egui::RichText::new(
                                                            cx.language.t("key_source_path"),
                                                        )
                                                        .color(local_color)
                                                        .size(12.0),
                                                    )
                                                    .stroke(egui::Stroke::NONE)
                                                    .fill(egui::Color32::TRANSPARENT),
                                                )
                                                .clicked()
                                            {
                                                window.add_host_dialog.key_source =
                                                    KeySourceChoice::LocalFile;
                                            }
                                            ui.add_space(SPACE_SM);
                                            let import_color = if window.add_host_dialog.key_source
                                                == KeySourceChoice::ImportContent
                                            {
                                                cx.theme.accent
                                            } else {
                                                cx.theme.fg_dim
                                            };
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        egui::RichText::new(
                                                            cx.language.t("import_key"),
                                                        )
                                                        .color(import_color)
                                                        .size(12.0),
                                                    )
                                                    .stroke(egui::Stroke::NONE)
                                                    .fill(egui::Color32::TRANSPARENT),
                                                )
                                                .clicked()
                                            {
                                                window.add_host_dialog.key_source =
                                                    KeySourceChoice::ImportContent;
                                            }
                                        });
                                        ui.add_space(widgets::SPACING_FIELD);

                                        if window.add_host_dialog.key_source
                                            == KeySourceChoice::LocalFile
                                        {
                                            widgets::form_field(
                                                ui,
                                                cx.language.t("key_path"),
                                                true,
                                                &mut window.add_host_dialog.key_path,
                                                cx.language.t("key_path_hint"),
                                                cx.theme,
                                            );
                                        } else {
                                            widgets::form_field_textarea(
                                                ui,
                                                cx.language.t("key_content"),
                                                true,
                                                &mut window.add_host_dialog.key_content,
                                                cx.language.t("key_content_hint"),
                                                80.0,
                                                cx.theme,
                                            );
                                        }

                                        if window.add_host_dialog.key_in_keychain {
                                            ui.horizontal(|ui| {
                                                let _ = icons::show(
                                                    ui,
                                                    Icon::KeyRound,
                                                    IconStyle::INLINE,
                                                    cx.theme.green,
                                                );
                                                ui.add_space(crate::ui::tokens::SPACE_XS);
                                                ui.label(
                                                    egui::RichText::new(
                                                        cx.language.t("key_stored_in_keychain"),
                                                    )
                                                    .color(cx.theme.green)
                                                    .size(11.0),
                                                );
                                            });
                                        }
                                        ui.add_space(widgets::SPACING_FIELD);
                                        widgets::form_field_password(
                                            ui,
                                            cx.language.t("key_passphrase"),
                                            false,
                                            &mut window.add_host_dialog.key_passphrase,
                                            cx.language.t("key_passphrase_hint"),
                                            cx.theme,
                                        );
                                    }
                                    AuthMethodChoice::Agent => {
                                        ui.label(
                                            egui::RichText::new(cx.language.t("auth_agent_hint"))
                                                .color(cx.theme.fg_dim)
                                                .size(11.0),
                                        );
                                    }
                                }
                            }

                            // Session recording
                            ui.add_space(widgets::SPACING_FIELD);
                            ui.checkbox(
                                &mut window.add_host_dialog.auto_record,
                                cx.language.t("record_this_host"),
                            );
                            ui.label(
                                egui::RichText::new(cx.language.t("record_this_host_desc"))
                                    .color(cx.theme.fg_dim)
                                    .size(11.0),
                            );
                            ui.add_space(widgets::SPACING_FIELD);

                            // Owner verification gate
                            ui.add_space(widgets::SPACING_FIELD);
                            ui.checkbox(
                                &mut window.add_host_dialog.protected,
                                cx.language.t("protect_this_host"),
                            );
                            ui.label(
                                egui::RichText::new(cx.language.t("protect_this_host_desc"))
                                    .color(cx.theme.fg_dim)
                                    .size(11.0),
                            );
                            ui.add_space(widgets::SPACING_FIELD);

                            widgets::form_separator(ui);

                            // Port Forwards section
                            ui.label(
                                egui::RichText::new(cx.language.t("port_forwards"))
                                    .color(cx.theme.fg_primary)
                                    .size(widgets::FONT_SIZE_TITLE)
                                    .strong(),
                            );
                            ui.add_space(widgets::SPACING_FIELD);

                            // Existing port forwards list
                            let mut remove_forward_idx = None;
                            for (fi, fwd) in window.add_host_dialog.port_forwards.iter().enumerate()
                            {
                                let kind_label = match fwd.kind {
                                    crate::config::ForwardKind::Local => "-L",
                                    crate::config::ForwardKind::Remote => "-R",
                                    crate::config::ForwardKind::Dynamic => "-D",
                                };
                                let detail = match fwd.kind {
                                    crate::config::ForwardKind::Dynamic => {
                                        format!("{}:{} (SOCKS5)", fwd.local_host, fwd.local_port)
                                    }
                                    _ => format!(
                                        "{}:{} → {}:{}",
                                        fwd.local_host,
                                        fwd.local_port,
                                        fwd.remote_host,
                                        fwd.remote_port
                                    ),
                                };
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(kind_label)
                                            .size(widgets::FONT_SIZE_INPUT)
                                            .color(cx.theme.accent),
                                    );
                                    ui.add_space(SPACE_SM);
                                    ui.label(
                                        egui::RichText::new(detail)
                                            .size(widgets::FONT_SIZE_INPUT)
                                            .color(cx.theme.fg_primary),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if widgets::icon_button(
                                                ui,
                                                cx.theme,
                                                Icon::X,
                                                IconStyle::INLINE,
                                                cx.theme.fg_dim,
                                                Some(cx.theme.fg_primary),
                                            )
                                            .clicked()
                                            {
                                                remove_forward_idx = Some(fi);
                                            }
                                        },
                                    );
                                });
                                ui.add_space(4.0);
                            }
                            if let Some(idx) = remove_forward_idx {
                                window.add_host_dialog.port_forwards.remove(idx);
                            }

                            // Add forward inline form
                            {
                                let dlg = &mut window.add_host_dialog;
                                // Forward type selector (three-way pill row)
                                let mut selected_kind = dlg.new_forward_kind.clone();
                                ui.horizontal(|ui| {
                                    let kinds = [
                                        (
                                            crate::config::ForwardKind::Local,
                                            cx.language.t("local_forward"),
                                        ),
                                        (
                                            crate::config::ForwardKind::Remote,
                                            cx.language.t("remote_forward"),
                                        ),
                                        (
                                            crate::config::ForwardKind::Dynamic,
                                            cx.language.t("forward_dynamic_label"),
                                        ),
                                    ];
                                    for (kind, label) in kinds {
                                        let is_sel = selected_kind == kind;
                                        let color = if is_sel {
                                            cx.theme.accent
                                        } else {
                                            cx.theme.fg_dim
                                        };
                                        let bg = if is_sel {
                                            cx.theme.accent_alpha(15)
                                        } else {
                                            egui::Color32::TRANSPARENT
                                        };
                                        let btn = egui::Button::new(
                                            egui::RichText::new(label).size(12.0).color(color),
                                        )
                                        .fill(bg)
                                        .rounding(crate::ui::tokens::RADIUS_CONTROL)
                                        .stroke(
                                            egui::Stroke::new(
                                                1.0,
                                                if is_sel {
                                                    cx.theme.accent
                                                } else {
                                                    egui::Color32::TRANSPARENT
                                                },
                                            ),
                                        );
                                        if ui.add(btn).clicked() {
                                            selected_kind = kind;
                                        }
                                        ui.add_space(4.0);
                                    }
                                });
                                dlg.new_forward_kind = selected_kind;
                                ui.add_space(widgets::SPACING_FIELD);

                                // Local host + port
                                widgets::form_field_2col(
                                    ui,
                                    cx.language.t("forward_local_host"),
                                    true,
                                    &mut dlg.new_forward_local_host,
                                    cx.language.t("tunnel_local_host_placeholder"),
                                    170.0,
                                    cx.language.t("forward_local_port"),
                                    true,
                                    &mut dlg.new_forward_local_port,
                                    "8080",
                                    80.0,
                                    cx.theme,
                                );
                                ui.add_space(widgets::SPACING_FIELD);

                                // Remote host + port (unused by -D; hidden instead)
                                let is_dynamic =
                                    dlg.new_forward_kind == crate::config::ForwardKind::Dynamic;
                                if !is_dynamic {
                                    widgets::form_field_2col(
                                        ui,
                                        cx.language.t("forward_remote_host"),
                                        true,
                                        &mut dlg.new_forward_remote_host,
                                        cx.language.t("tunnel_remote_host_placeholder"),
                                        170.0,
                                        cx.language.t("forward_remote_port"),
                                        true,
                                        &mut dlg.new_forward_remote_port,
                                        "3306",
                                        80.0,
                                        cx.theme,
                                    );
                                    ui.add_space(widgets::SPACING_FIELD);
                                }

                                // Add button
                                let can_add = !dlg.new_forward_local_port.trim().is_empty()
                                    && (is_dynamic
                                        || !dlg.new_forward_remote_port.trim().is_empty());
                                ui.horizontal(|ui| {
                                    if ui
                                        .add_enabled(
                                            can_add,
                                            widgets::primary_button(
                                                cx.language.t("add_forward"),
                                                cx.theme,
                                            ),
                                        )
                                        .clicked()
                                    {
                                        let lp = dlg.new_forward_local_port.trim().parse::<u16>();
                                        if let Ok(local_port) = lp {
                                            let rp = dlg
                                                .new_forward_remote_port
                                                .trim()
                                                .parse::<u16>()
                                                .unwrap_or(0);
                                            dlg.port_forwards.push(
                                                crate::config::PortForwardConfig {
                                                    kind: dlg.new_forward_kind.clone(),
                                                    local_host: dlg
                                                        .new_forward_local_host
                                                        .trim()
                                                        .to_string(),
                                                    local_port,
                                                    remote_host: if is_dynamic {
                                                        String::new()
                                                    } else {
                                                        dlg.new_forward_remote_host
                                                            .trim()
                                                            .to_string()
                                                    },
                                                    remote_port: if is_dynamic { 0 } else { rp },
                                                },
                                            );
                                            dlg.new_forward_local_port.clear();
                                            dlg.new_forward_remote_port.clear();
                                        }
                                    }
                                });
                            }

                            widgets::form_separator(ui);

                            // Proxy section
                            ui.label(
                                egui::RichText::new(cx.language.t("proxy"))
                                    .color(cx.theme.fg_primary)
                                    .size(widgets::FONT_SIZE_TITLE)
                                    .strong(),
                            );
                            ui.add_space(widgets::SPACING_FIELD);

                            {
                                let dlg = &mut window.add_host_dialog;
                                // Connection path selector (three-way pill row)
                                let mut selected_kind = dlg.proxy_kind;
                                ui.horizontal(|ui| {
                                    let kinds = [
                                        (None, cx.language.t("proxy_none")),
                                        (
                                            Some(crate::config::ProxyKind::Http),
                                            cx.language.t("proxy_http"),
                                        ),
                                        (
                                            Some(crate::config::ProxyKind::Socks5),
                                            cx.language.t("proxy_socks5"),
                                        ),
                                    ];
                                    for (kind, label) in kinds {
                                        let is_sel = selected_kind == kind;
                                        let color = if is_sel {
                                            cx.theme.accent
                                        } else {
                                            cx.theme.fg_dim
                                        };
                                        let bg = if is_sel {
                                            cx.theme.accent_alpha(15)
                                        } else {
                                            egui::Color32::TRANSPARENT
                                        };
                                        let btn = egui::Button::new(
                                            egui::RichText::new(label).size(12.0).color(color),
                                        )
                                        .fill(bg)
                                        .rounding(crate::ui::tokens::RADIUS_CONTROL)
                                        .stroke(
                                            egui::Stroke::new(
                                                1.0,
                                                if is_sel {
                                                    cx.theme.accent
                                                } else {
                                                    egui::Color32::TRANSPARENT
                                                },
                                            ),
                                        );
                                        if ui.add(btn).clicked() {
                                            selected_kind = kind;
                                        }
                                        ui.add_space(4.0);
                                    }
                                });
                                dlg.proxy_kind = selected_kind;
                                ui.add_space(widgets::SPACING_FIELD);

                                if dlg.proxy_kind.is_some() {
                                    widgets::form_field_2col(
                                        ui,
                                        cx.language.t("proxy_host"),
                                        true,
                                        &mut dlg.proxy_host,
                                        "proxy.corp.example",
                                        170.0,
                                        cx.language.t("proxy_port"),
                                        true,
                                        &mut dlg.proxy_port,
                                        "8080",
                                        80.0,
                                        cx.theme,
                                    );
                                    ui.add_space(widgets::SPACING_FIELD);

                                    widgets::form_field_2col_mixed(
                                        ui,
                                        cx.language.t("proxy_username"),
                                        false,
                                        &mut dlg.proxy_username,
                                        "user",
                                        170.0,
                                        cx.language.t("proxy_password"),
                                        false,
                                        &mut dlg.proxy_password,
                                        "••••••••",
                                        80.0,
                                        cx.theme,
                                    );
                                    ui.add_space(4.0);
                                    ui.label(
                                        egui::RichText::new(cx.language.t("proxy_password_hint"))
                                            .color(cx.theme.fg_dim)
                                            .size(11.0),
                                    );
                                }
                            }

                            // Error message
                            if !window.add_host_dialog.error.is_empty() {
                                ui.add_space(widgets::SPACING_FIELD);
                                ui.label(
                                    egui::RichText::new(&window.add_host_dialog.error)
                                        .color(cx.theme.red)
                                        .size(widgets::FONT_SIZE_INPUT),
                                );
                            }

                            // Test connection state
                            match &window.add_host_dialog.test_conn_state {
                                TestConnState::Idle => {}
                                TestConnState::Testing => {
                                    ui.add_space(widgets::SPACING_FIELD);
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        ui.label(
                                            egui::RichText::new(cx.language.t("testing"))
                                                .color(cx.theme.fg_dim)
                                                .size(12.0),
                                        );
                                    });
                                }
                                TestConnState::Success(msg) => {
                                    ui.add_space(widgets::SPACING_FIELD);
                                    ui.horizontal(|ui| {
                                        let _ = icons::show(
                                            ui,
                                            Icon::CircleCheck,
                                            IconStyle::INLINE,
                                            cx.theme.green,
                                        );
                                        ui.label(
                                            egui::RichText::new(msg.clone())
                                                .color(cx.theme.green)
                                                .size(12.0),
                                        );
                                    });
                                }
                                TestConnState::Failed(msg) => {
                                    ui.add_space(widgets::SPACING_FIELD);
                                    ui.horizontal(|ui| {
                                        let _ = icons::show(
                                            ui,
                                            Icon::CircleX,
                                            IconStyle::INLINE,
                                            cx.theme.red,
                                        );
                                        ui.label(
                                            egui::RichText::new(msg.clone())
                                                .color(cx.theme.red)
                                                .size(12.0),
                                        );
                                    });
                                }
                            }
                        });
                });

            // Footer (fixed at bottom)
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.add_space(widgets::FORM_LEFT_MARGIN);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(16.0);
                    let is_testing = matches!(
                        window.add_host_dialog.test_conn_state,
                        TestConnState::Testing
                    );
                    if ui
                        .add_enabled(
                            !is_testing,
                            widgets::primary_button(cx.language.t("test"), cx.theme),
                        )
                        .clicked()
                    {
                        test_clicked = true;
                    }
                    ui.add_space(8.0);
                    // Always route a Save click into the save handler, so that
                    // missing required fields can be surfaced as a toast (a
                    // disabled/guarded click would swallow the feedback).
                    if ui
                        .add(widgets::primary_button(cx.language.t("save"), cx.theme))
                        .clicked()
                    {
                        save_clicked = true;
                    }
                    ui.add_space(8.0);
                    if ui
                        .add(widgets::secondary_button(cx.language.t("cancel"), cx.theme))
                        .clicked()
                    {
                        window.add_host_dialog.reset();
                    }
                });
            });
            // Minimum distance between the footer buttons and the panel edge.
            ui.add_space(12.0);
        });

    // Handle test connection
    if test_clicked {
        let host = window.add_host_dialog.host.trim().to_owned();
        let port: u16 = window.add_host_dialog.port.trim().parse().unwrap_or(22);
        let username = window.add_host_dialog.username.trim().to_owned();

        if host.is_empty() {
            window.add_host_dialog.error = cx.language.t("host_required").to_string();
        } else {
            let resolved = match window.add_host_dialog.credential_mode {
                CredentialMode::None => crate::config::ResolvedAuth::None,
                CredentialMode::Existing => {
                    if let Some(ref cid) = window.add_host_dialog.selected_credential_id {
                        if let Some(cred) = cx.credentials.iter().find(|c| c.id == *cid) {
                            crate::config::resolve_credential(cred)
                        } else {
                            crate::config::ResolvedAuth::None
                        }
                    } else {
                        crate::config::ResolvedAuth::None
                    }
                }
                CredentialMode::Inline => match window.add_host_dialog.auth_method {
                    AuthMethodChoice::Password => {
                        let pw = window.add_host_dialog.password.clone();
                        if pw.is_empty() {
                            crate::config::ResolvedAuth::None
                        } else {
                            crate::config::ResolvedAuth::Password { password: pw }
                        }
                    }
                    AuthMethodChoice::Key => {
                        let key_content = match window.add_host_dialog.key_source {
                            KeySourceChoice::LocalFile => {
                                let key_path = window.add_host_dialog.key_path.trim().to_owned();
                                if key_path.is_empty() {
                                    String::new()
                                } else {
                                    std::fs::read_to_string(crate::config::expand_key_path(
                                        &key_path,
                                    ))
                                    .unwrap_or_default()
                                }
                            }
                            KeySourceChoice::ImportContent => {
                                window.add_host_dialog.key_content.trim().to_owned()
                            }
                        };
                        let passphrase = if window.add_host_dialog.key_passphrase.is_empty() {
                            None
                        } else {
                            Some(window.add_host_dialog.key_passphrase.clone())
                        };
                        crate::config::ResolvedAuth::Key {
                            key_content,
                            passphrase,
                        }
                    }
                    AuthMethodChoice::Agent => crate::config::ResolvedAuth::Agent,
                },
            };

            let result_arc: Arc<Mutex<Option<Result<String, String>>>> = Arc::new(Mutex::new(None));
            window.add_host_dialog.test_conn_result = Some(Arc::clone(&result_arc));
            window.add_host_dialog.test_conn_state = TestConnState::Testing;
            window.add_host_dialog.error.clear();

            let agent_fwd = window.add_host_dialog.agent_forwarding;
            let proxy = window.add_host_dialog.resolved_proxy();
            let rt = cx.runtime;
            rt.spawn(async move {
                let settings = crate::config::load_settings();
                let result = test_connection(
                    host,
                    port,
                    username,
                    resolved,
                    settings.ssh_keepalive_interval,
                    agent_fwd,
                    proxy,
                )
                .await;
                if let Ok(mut guard) = result_arc.lock() {
                    *guard = Some(result);
                }
            });
        }
    }

    // A parked save whose owner verification passed re-runs itself — the
    // user's Save click already happened; don't make them click again.
    let gate_granted = window.add_host_dialog.save_gate_granted;
    if gate_granted {
        window.add_host_dialog.save_gate_granted = false;
        save_clicked = true;
    }

    // Handle save
    if save_clicked {
        let name = window.add_host_dialog.name.trim().to_owned();
        let host = window.add_host_dialog.host.trim().to_owned();
        let port: u16 = window.add_host_dialog.port.trim().parse().unwrap_or(22);

        // Required-field validation: surface any missing field as a toast so a
        // submitted-but-incomplete form is never silently ignored.
        let mut missing: Vec<&'static str> = Vec::new();
        if name.is_empty() {
            missing.push(cx.language.t("label"));
        }
        if host.is_empty() {
            missing.push(cx.language.t("host_ip"));
        }
        if window.add_host_dialog.port.trim().is_empty() {
            missing.push(cx.language.t("port"));
        }
        if window.add_host_dialog.username.trim().is_empty() {
            missing.push(cx.language.t("username"));
        }
        if !missing.is_empty() {
            window.add_host_dialog.error =
                cx.language.tf("required_fields_error", &missing.join(", "));
            window
                .notifications
                .push(crate::ssh::AppNotification::warning(
                    window.add_host_dialog.error.clone(),
                ));
            return;
        }

        // A selected proxy kind must come with usable endpoint fields.
        let proxy_port: u16 = window
            .add_host_dialog
            .proxy_port
            .trim()
            .parse()
            .unwrap_or(0);
        if window.add_host_dialog.proxy_kind.is_some()
            && (window.add_host_dialog.proxy_host.trim().is_empty() || proxy_port == 0)
        {
            window.add_host_dialog.error = cx.language.t("proxy_endpoint_required").to_string();
            return;
        }

        // Writing an inline credential or a typed proxy password touches the
        // system keychain — every keychain operation clears the owner gate
        // (same 5-minute grace window as protected-host actions). The save is
        // parked; the app layer re-runs it via gate_granted once verified.
        let touches_keychain = matches!(
            window.add_host_dialog.credential_mode,
            CredentialMode::Inline
        ) || (window.add_host_dialog.proxy_kind.is_some()
            && !window.add_host_dialog.proxy_password.is_empty());
        if touches_keychain && !gate_granted {
            window.add_host_dialog.save_gate_request = true;
            return;
        }

        // Isolation: the credential currently bound to THIS host and shared
        // with nobody. If the save stops using it (mode switch to None or
        // Existing, empty inline password) it is deleted rather than
        // stranded; if the save replaces its content, it is updated in place
        // instead of accumulating a new orphan entry per edit.
        let own_cid = window
            .add_host_dialog
            .edit_index
            .and_then(|idx| cx.hosts.get(idx))
            .and_then(|h| h.credential_id.clone())
            .filter(|cid| {
                cx.hosts
                    .iter()
                    .filter(|h| h.credential_id.as_deref() == Some(cid.as_str()))
                    .count()
                    <= 1
            });

        let credential_id = match window.add_host_dialog.credential_mode {
            CredentialMode::None => None,
            CredentialMode::Existing => window.add_host_dialog.selected_credential_id.clone(),
            CredentialMode::Inline => {
                // Reuse: clear the old entry's secrets first — the new save
                // may use a different name ("(password)" → "(key)") or
                // secret kinds under the same credential id.
                if let Some(cid) = &own_cid {
                    if let Some(old) = cx.credentials.iter().find(|c| &c.id == cid) {
                        crate::config::delete_credential_secrets(&old.id, &old.name);
                    }
                }
                let cred = match window.add_host_dialog.auth_method {
                    AuthMethodChoice::Password => {
                        let pw = window.add_host_dialog.password.clone();
                        if pw.is_empty() {
                            None
                        } else {
                            let mut cred = crate::config::Credential::new_password(
                                format!("{} (password)", name),
                                window.add_host_dialog.username.trim().to_owned(),
                            );
                            // Keep this host's own credential id stable.
                            if let Some(cid) = &own_cid {
                                cred.id = cid.clone();
                            }
                            crate::config::store_credential_secret(
                                &cred.id, &cred.name, "password", &pw,
                            );
                            Some(cred)
                        }
                    }
                    AuthMethodChoice::Key => {
                        let key_content = match window.add_host_dialog.key_source {
                            KeySourceChoice::LocalFile => {
                                let key_path = window.add_host_dialog.key_path.trim();
                                if key_path.is_empty() {
                                    window.add_host_dialog.error =
                                        cx.language.t("key_required").to_string();
                                    return;
                                }
                                std::fs::read_to_string(crate::config::expand_key_path(key_path))
                                    .unwrap_or_default()
                            }
                            KeySourceChoice::ImportContent => {
                                let kc = window.add_host_dialog.key_content.trim().to_owned();
                                if kc.is_empty() {
                                    window.add_host_dialog.error =
                                        "Private key content is required.".to_string();
                                    return;
                                }
                                kc
                            }
                        };
                        let has_passphrase = !window.add_host_dialog.key_passphrase.is_empty();
                        let mut cred = crate::config::Credential::new_ssh_key(
                            format!("{} (key)", name),
                            window.add_host_dialog.key_path.trim().to_owned(),
                            false,
                            has_passphrase,
                        );
                        if let Some(cid) = &own_cid {
                            cred.id = cid.clone();
                        }
                        if !key_content.is_empty() {
                            crate::config::store_credential_secret(
                                &cred.id,
                                &cred.name,
                                "privatekey",
                                &key_content,
                            );
                            if let crate::config::CredentialType::SshKey {
                                ref mut key_in_keychain,
                                ..
                            } = cred.credential_type
                            {
                                *key_in_keychain = true;
                            }
                        }
                        if has_passphrase {
                            crate::config::store_credential_secret(
                                &cred.id,
                                &cred.name,
                                "passphrase",
                                &window.add_host_dialog.key_passphrase,
                            );
                        }
                        Some(cred)
                    }
                    AuthMethodChoice::Agent => {
                        let mut cred = crate::config::Credential::new_agent(
                            format!("{} (agent)", name),
                            window.add_host_dialog.username.trim().to_owned(),
                        );
                        if let Some(cid) = &own_cid {
                            cred.id = cid.clone();
                        }
                        Some(cred)
                    }
                };

                if let Some(cred) = cred {
                    let id = cred.id.clone();
                    match own_cid {
                        // In-place replace keeps the binding id stable — a
                        // fresh credential per edit would orphan the old one.
                        Some(_) => {
                            let mut cred = cred;
                            if let Some(slot) = cx.credentials.iter_mut().find(|c| c.id == id) {
                                cred.created_at = slot.created_at;
                                *slot = cred;
                            } else {
                                cx.credentials.push(cred);
                            }
                        }
                        None => cx.credentials.push(cred),
                    }
                    Some(id)
                } else {
                    None
                }
            }
        };

        // The previously-owned credential is no longer bound (mode switch to
        // None/Existing, or an empty inline password) — delete it instead of
        // stranding it on the Keychain page. The reuse path above keeps the
        // same id, so it never reaches this.
        if let Some(old) = &own_cid {
            if credential_id.as_deref() != Some(old.as_str()) {
                if let Some(cred) = cx.credentials.iter().find(|c| &c.id == old) {
                    crate::config::delete_credential_secrets(&cred.id, &cred.name);
                }
                cx.credentials.retain(|c| &c.id != old);
            }
        }

        let mut entry = HostEntry::new_ssh(
            name,
            host,
            port,
            window.add_host_dialog.username.trim().to_owned(),
            window.add_host_dialog.group.trim().to_owned(),
            credential_id,
            window
                .add_host_dialog
                .startup_commands
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect(),
        );

        entry.agent_forwarding = window.add_host_dialog.agent_forwarding;
        entry.auto_record = window.add_host_dialog.auto_record;
        entry.protected = window.add_host_dialog.protected;
        entry.jump_host = window.add_host_dialog.jump_host.clone();
        entry.port_forwards = window.add_host_dialog.port_forwards.clone();
        entry.proxy = window
            .add_host_dialog
            .proxy_kind
            .map(|kind| crate::config::ProxyConfig {
                kind,
                host: window.add_host_dialog.proxy_host.trim().to_string(),
                port: proxy_port,
                username: window.add_host_dialog.proxy_username.trim().to_string(),
                password_in_keychain: false,
            });

        // Proxy password: keychain only, never hosts.json. Typed password
        // wins; an empty field keeps an existing entry (edit path). Turning
        // the proxy off removes the secret.
        let typed_password = window.add_host_dialog.proxy_password.clone();
        let had_stored_password = window.add_host_dialog.proxy_password_in_keychain;
        let mut stored = false;
        if entry.proxy.is_some()
            && !typed_password.is_empty()
            && crate::config::store_proxy_password(&entry, &typed_password)
        {
            stored = true;
        } else if entry.proxy.is_some() && had_stored_password {
            // Nothing retyped — keep the existing keychain entry.
            stored = true;
        }
        if let Some(proxy) = &mut entry.proxy {
            proxy.password_in_keychain = stored;
        }
        if !stored {
            crate::config::delete_proxy_password(&entry);
        }

        let tags: Vec<String> = window
            .add_host_dialog
            .tags
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        entry.tags = tags;

        if let Some(idx) = window.add_host_dialog.edit_index {
            if idx < cx.hosts.len() {
                cx.hosts[idx] = entry;
            }
        } else {
            cx.hosts.push(entry);
        }

        // Persist immediately (the caller path through ViewActions is
        // unreliable here because the drawer renders alongside the page,
        // not inside the view-routing switch that collects ViewActions).
        // Credentials are saved too — the inline branch creates/updates
        // credential entries, and a missed save would leave hosts'
        // credential_ids dangling after a restart.
        crate::config::save_hosts(cx.hosts_file, cx.hosts);
        crate::config::save_credentials(cx.credentials_file, cx.credentials);
        window.add_host_dialog.reset();
    }
}

/// Paint a small Waypoints-icon + count badge after the host name showing how
/// many of the host's configured port forwards are currently active (green) vs
/// configured but inactive (dim). No-op when the host has no forwards
/// configured.
fn forward_badge(
    ui: &egui::Ui,
    window: &AppWindow,
    host: &HostEntry,
    x: f32,
    y: f32,
    theme: &crate::ui::theme::ThemeColors,
) -> f32 {
    if host.port_forwards.is_empty() {
        return 0.0;
    }
    let active = host
        .port_forwards
        .iter()
        .filter(|f| {
            matches!(
                crate::ui::types::session::forward_state(
                    window.tabs.iter().flat_map(|t| t.sessions.iter()),
                    host,
                    f,
                ),
                Some(crate::ssh::port_forward::ForwardState::Active)
            )
        })
        .count();
    let color = if active > 0 {
        theme.green
    } else {
        theme.fg_dim
    };
    let icon_side = IconStyle::INLINE.size;
    let gap = 4.0;
    icons::paint_left_centered(
        ui.painter(),
        egui::pos2(x, y),
        Icon::Waypoints,
        IconStyle::INLINE,
        color,
    );
    let text = format!("{}", active);
    let text_x = x + icon_side + gap;
    ui.painter().text(
        egui::pos2(text_x, y),
        egui::Align2::LEFT_CENTER,
        &text,
        egui::FontId::proportional(10.0),
        color,
    );
    ui.fonts(|f| {
        f.layout_no_wrap(text, egui::FontId::proportional(10.0), egui::Color32::WHITE)
            .rect
            .width()
    }) + icon_side
        + gap
        + 8.0
}

/// "No SFTP" marker after the host name when the connect-time probe found
/// the server without an SFTP subsystem. Returns advance width (0 hidden).
fn sftp_badge(ui: &egui::Ui, cx: &WindowContext, host: &HostEntry, x: f32, y: f32) -> f32 {
    let key = format!("{}:{}", host.host, host.port);
    if cx.host_sftp_support.get(&key) != Some(&crate::ssh::capability::HostCapability::Missing) {
        return 0.0;
    }
    let text = cx.language.t("host_no_sftp");
    ui.painter().text(
        egui::pos2(x, y),
        egui::Align2::LEFT_CENTER,
        text,
        egui::FontId::proportional(9.0),
        cx.theme.red,
    );
    ui.fonts(|f| {
        f.layout_no_wrap(
            text.to_string(),
            egui::FontId::proportional(9.0),
            egui::Color32::WHITE,
        )
        .rect
        .width()
    }) + 8.0
}

/// Lock icon after the host name when the host is protected (connecting,
/// editing, or viewing it requires local owner verification).
fn protected_badge(
    ui: &egui::Ui,
    host: &HostEntry,
    x: f32,
    y: f32,
    theme: &crate::ui::theme::ThemeColors,
) {
    if !host.protected {
        return;
    }
    icons::paint_left_centered(
        ui.painter(),
        egui::pos2(x, y),
        Icon::Lock,
        IconStyle::INLINE,
        theme.warning,
    );
}

/// Paint a red status dot + "REC" badge at the row's right edge when the host
/// is configured to auto-record its sessions.
fn record_badge(
    ui: &egui::Ui,
    host: &HostEntry,
    rect: egui::Rect,
    theme: &crate::ui::theme::ThemeColors,
) {
    if !host.auto_record {
        return;
    }
    let cy = rect.min.y + 18.0;
    let text_right = rect.max.x - 76.0;
    ui.painter().text(
        egui::pos2(text_right, cy),
        egui::Align2::RIGHT_CENTER,
        "REC",
        egui::FontId::proportional(9.0),
        theme.red,
    );
    let rec_w = ui.fonts(|f| {
        f.layout_no_wrap(
            "REC".to_string(),
            egui::FontId::proportional(9.0),
            egui::Color32::WHITE,
        )
        .rect
        .width()
    });
    icons::status_dot(
        ui.painter(),
        egui::pos2(text_right - rec_w - 6.5, cy),
        2.5,
        theme.red,
    );
}
