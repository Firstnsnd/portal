//! # Tab Bar View Component
//!
//! This module contains the tab bar rendering logic for the terminal view.

use crate::ssh::SshConnectionState;
use crate::ui::i18n::Language;
use crate::ui::icons::{self, Icon, IconStyle};
use crate::ui::pane::{Tab, TabDragState};
use crate::ui::theme::ThemeColors;
use crate::ui::types::session::SessionKind;
use crate::ui::widgets;
use eframe::egui;

/// Bar title for the tab's focused session. SSH shows `user@host` — the
/// connection identity — so same-machine multi-account tabs stay
/// distinguishable; local keeps the cwd's directory name, falling back to
/// the tab title.
fn focused_session_title(tab: &Tab) -> String {
    if let Some(SessionKind::Ssh(_, host, _)) =
        tab.sessions.get(tab.focused_session).map(|s| &s.kind)
    {
        return crate::ui::types::session::TerminalSession::ssh_tab_title(
            &host.username,
            &host.name,
        );
    }
    tab.sessions
        .get(tab.focused_session)
        .and_then(|s| s.cwd.as_ref())
        .and_then(|cwd| {
            std::path::Path::new(cwd)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
        })
        .unwrap_or_else(|| tab.title.clone())
}

/// Tab bar action result
#[derive(PartialEq, Debug, Clone)]
pub enum TabBarAction {
    ActivateTab(usize),
    CloseTab(usize),
    ReconnectTab(usize),
    DetachTab(usize),
    MergeTabs {
        src: usize,
        dst: usize,
    },
    ReorderTab {
        src: usize,
        dst: usize,
        insert_before: bool,
    },
    NewTab,
    ToggleToolsDrawer,
    None,
}

/// The tab bar's panel shell: `bg_secondary` fill, 8px margins, no stroke.
/// Shared with surfaces that must visually match the tab bar (the AI diff
/// viewer's action strip rides on this exact frame, so their heights agree by
/// construction instead of by a measured constant).
pub fn tab_bar_frame(theme: &ThemeColors) -> egui::Frame {
    egui::Frame {
        fill: theme.bg_secondary,
        inner_margin: egui::Margin::symmetric(8.0, 8.0),
        stroke: egui::Stroke::NONE,
        ..Default::default()
    }
}

/// Render tab bar (unified for all windows)
///
/// # Arguments
/// * `window_index` - Window index for unique ID generation (0 = main window)
/// * `show_more_menu` - State for the more menu popup
#[allow(clippy::too_many_arguments)]
pub fn render_tab_bar(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    tabs: &[Tab],
    active_tab: usize,
    tab_drag: &mut TabDragState,
    theme: &ThemeColors,
    language: &Language,
    show_more_menu: &mut bool,
    window_index: usize,
) -> TabBarAction {
    ui.horizontal(|ui| {
        ui.add_space(4.0);
        let full_tab_bar_rect = ui.max_rect();

        let scroll_id = egui::Id::new("tab_scroll").with(window_index);
        let more_menu_id = egui::Id::new("tab_bar_more_menu").with(window_index);

        let scroll_response = egui::ScrollArea::horizontal()
            .id_salt(scroll_id)
            .auto_shrink([false, false])
            .scroll_bar_visibility(egui::containers::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                render_tabs_inner(
                    ui,
                    ctx,
                    tabs,
                    active_tab,
                    tab_drag,
                    theme,
                    language,
                    full_tab_bar_rect,
                    window_index,
                )
            });

        let scroll_result = scroll_response.inner;
        if scroll_result != TabBarAction::None {
            return scroll_result;
        }

        // ⋯ button → toggle the tools drawer (no popup menu)
        let _ = (show_more_menu, more_menu_id); // kept for signature stability
        let mut action = TabBarAction::None;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let tools_open = active_tab < tabs.len() && tabs[active_tab].tools_drawer_open;
            let btn_color = if tools_open {
                theme.accent
            } else {
                theme.fg_dim
            };
            ui.add_space(8.0);
            if widgets::icon_button(
                ui,
                theme,
                Icon::Ellipsis,
                IconStyle::TOOLBAR,
                btn_color,
                None,
            )
            .clicked()
            {
                action = TabBarAction::ToggleToolsDrawer;
            }
        });
        action
    })
    .inner
}

/// Inner function to render tabs (shared between all windows)
#[allow(clippy::too_many_arguments)]
fn render_tabs_inner(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    tabs: &[Tab],
    active_tab: usize,
    tab_drag: &mut TabDragState,
    theme: &ThemeColors,
    language: &Language,
    full_tab_bar_rect: egui::Rect,
    window_index: usize,
) -> TabBarAction {
    let mut result = TabBarAction::None;

    ui.horizontal(|ui| {
        ui.add_space(4.0);

        let mut tab_to_activate: Option<usize> = None;
        let mut tab_to_close: Option<usize> = None;
        let mut tab_to_reconnect: Option<usize> = None;
        let mut tab_rects: Vec<egui::Rect> = Vec::with_capacity(tabs.len());

        tab_drag.ensure_size(tabs.len());
        let current_time = ctx.input(|i| i.time);
        let tab_width = tab_drag.ghost_size.x.max(100.0);

        // Calculate target offsets for drag animation
        if let (Some(source), Some(target)) = (tab_drag.source_index, tab_drag.target_index) {
            if !tab_drag.is_merge && source != target {
                for ti in 0..tabs.len() {
                    if ti == source {
                        tab_drag.set_target_offset(ti, 0.0, current_time);
                    } else if tab_drag.insert_before {
                        if ti >= target && ti < source {
                            tab_drag.set_target_offset(ti, tab_width + 8.0, current_time);
                        } else if ti > source && ti < target {
                            tab_drag.set_target_offset(ti, -(tab_width + 8.0), current_time);
                        } else {
                            tab_drag.set_target_offset(ti, 0.0, current_time);
                        }
                    } else if ti > target && ti < source {
                        tab_drag.set_target_offset(ti, tab_width + 8.0, current_time);
                    } else if ti > source && ti <= target {
                        tab_drag.set_target_offset(ti, -(tab_width + 8.0), current_time);
                    } else {
                        tab_drag.set_target_offset(ti, 0.0, current_time);
                    }
                }
            }
        } else {
            for ti in 0..tabs.len() {
                tab_drag.set_target_offset(ti, 0.0, current_time);
            }
        }

        // Render each tab
        for (i, tab) in tabs.iter().enumerate() {
            let is_active = i == active_tab;
            let is_drag_target =
                tab_drag.source_index.is_some() && tab_drag.target_index == Some(i);
            let is_broadcasting = tab.broadcast_enabled;

            let offset = tab_drag.get_offset(i, current_time);
            ui.add_space(offset);

            let tab_fill = if is_active {
                theme.bg_elevated
            } else if is_broadcasting {
                // Accent wash — the old opaque purple was off-palette.
                theme.accent_alpha(20)
            } else {
                egui::Color32::TRANSPARENT
            };

            let mut close_btn_rect: Option<egui::Rect> = None;
            let tab_resp = egui::Frame {
                fill: tab_fill,
                rounding: egui::Rounding::same(8.0),
                inner_margin: egui::Margin::symmetric(12.0, 4.0),
                ..Default::default()
            }
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;

                    // Status dot
                    let dot_color = tab
                        .sessions
                        .get(tab.focused_session)
                        .map(|s| match &s.kind {
                            // Local: green while running, red only after the
                            // process has actually exited. Never "disconnected".
                            SessionKind::Local(pty, _) if !pty.has_exited() => theme.green,
                            SessionKind::Local(_, _) => theme.red,
                            SessionKind::Ssh(ssh, _, _) => match ssh.connection_state() {
                                SshConnectionState::Connected => theme.green,
                                SshConnectionState::Connecting
                                | SshConnectionState::Authenticating => theme.accent,
                                _ => theme.red,
                            },
                        })
                        .unwrap_or(theme.fg_dim);
                    // Status stays a small solid dot per the icon spec —
                    // state indicators never become stroke icons.
                    let (dot_rect, _) =
                        ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                    icons::status_dot(ui.painter(), dot_rect.center(), 4.0, dot_color);

                    // Broadcast indicator
                    if is_broadcasting {
                        let _ = icons::show(ui, Icon::Radio, IconStyle::TAB, theme.accent);
                    }

                    // Tab title
                    let title_color = if is_active {
                        theme.fg_primary
                    } else {
                        theme.fg_dim
                    };
                    let display_title = focused_session_title(tab);
                    ui.label(
                        egui::RichText::new(display_title)
                            .color(title_color)
                            .size(13.0),
                    );

                    // Close button
                    if tabs.len() > 1 {
                        let close_resp = widgets::icon_button(
                            ui,
                            theme,
                            Icon::X,
                            IconStyle::TAB,
                            theme.fg_dim,
                            Some(theme.fg_primary),
                        );
                        close_btn_rect = Some(close_resp.rect);
                    }
                });
            });

            let tab_rect = tab_resp.response.rect;
            tab_rects.push(tab_rect);

            // Draw merge indicator
            if is_drag_target {
                ui.painter()
                    .rect_stroke(tab_rect, 8.0, egui::Stroke::new(2.0, theme.accent));
            }

            // Handle interaction
            let drag_id = egui::Id::new(("tab_drag", window_index, i));
            let sense_resp = ui.interact(tab_rect, drag_id, egui::Sense::click_and_drag());

            if sense_resp.clicked() {
                let click_pos = ui.ctx().input(|inp| inp.pointer.interact_pos());
                let on_close =
                    close_btn_rect.is_some_and(|r| click_pos.is_some_and(|p| r.contains(p)));
                if on_close {
                    tab_to_close = Some(i);
                } else {
                    tab_to_activate = Some(i);
                    // Auto-reconnect only for main window (window_index == 0)
                    if window_index == 0
                        && tab
                            .sessions
                            .get(tab.focused_session)
                            .map(|s| s.needs_reconnect())
                            .unwrap_or(false)
                    {
                        tab_to_reconnect = Some(i);
                    }
                }
            }

            if sense_resp.drag_started() {
                tab_drag.source_index = Some(i);
                tab_drag.ghost_size = tab_rect.size();
                tab_drag.ghost_title = focused_session_title(tab);
                tab_drag.target_index = None;
                tab_drag.is_merge = false;
            }

            // Context menu
            let tab_count = tabs.len();
            sense_resp.context_menu(|ui| {
                if ui
                    .add_enabled(tab_count > 1, egui::Button::new(language.t("close_tab")))
                    .clicked()
                {
                    tab_to_close = Some(i);
                    ui.close_menu();
                }
            });
        }

        // Handle drag state
        if let Some(src) = tab_drag.source_index {
            if let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) {
                tab_drag.target_index = None;
                tab_drag.insert_before = true;
                tab_drag.is_merge = false;

                for (i, rect) in tab_rects.iter().enumerate() {
                    if Some(i) == tab_drag.source_index {
                        continue;
                    }
                    if rect.contains(pos) {
                        tab_drag.target_index = Some(i);
                        let center_x = rect.center().x;
                        let edge_threshold = rect.width() * 0.25;
                        if pos.x >= rect.min.x + edge_threshold
                            && pos.x <= rect.max.x - edge_threshold
                        {
                            tab_drag.is_merge = true;
                        } else {
                            tab_drag.insert_before = pos.x < center_x;
                        }
                        break;
                    }
                }

                // Find closest tab if not hovering over any
                if tab_drag.target_index.is_none() && full_tab_bar_rect.contains(pos) {
                    let mut closest_idx = None;
                    let mut closest_dist = f32::MAX;
                    for (i, rect) in tab_rects.iter().enumerate() {
                        if Some(i) == tab_drag.source_index {
                            continue;
                        }
                        let center_x = rect.center().x;
                        let dist = (pos.x - center_x).abs();
                        if dist < closest_dist {
                            closest_dist = dist;
                            closest_idx = Some(i);
                        }
                    }
                    if let Some(i) = closest_idx {
                        tab_drag.target_index = Some(i);
                        let center_x = tab_rects[i].center().x;
                        tab_drag.insert_before = pos.x < center_x;
                    }
                }

                // Draw ghost tab
                let ghost_rect = egui::Rect::from_center_size(pos, tab_drag.ghost_size);
                let painter = ctx.layer_painter(egui::LayerId::new(
                    egui::Order::Middle,
                    egui::Id::new("tab_ghost"),
                ));
                painter.rect_filled(
                    ghost_rect,
                    egui::Rounding::same(8.0),
                    egui::Color32::from_rgba_unmultiplied(
                        theme.bg_elevated.r(),
                        theme.bg_elevated.g(),
                        theme.bg_elevated.b(),
                        200,
                    ),
                );
                painter.rect_stroke(
                    ghost_rect,
                    egui::Rounding::same(8.0),
                    egui::Stroke::new(
                        1.0,
                        egui::Color32::from_rgba_unmultiplied(
                            theme.border.r(),
                            theme.border.g(),
                            theme.border.b(),
                            150,
                        ),
                    ),
                );

                // Draw ghost text
                let text_pos = egui::pos2(ghost_rect.min.x + 12.0, ghost_rect.center().y - 7.0);
                painter.text(
                    text_pos,
                    egui::Align2::LEFT_CENTER,
                    &tab_drag.ghost_title,
                    egui::FontId::new(13.0, egui::FontFamily::Monospace),
                    egui::Color32::from_rgba_unmultiplied(
                        theme.fg_primary.r(),
                        theme.fg_primary.g(),
                        theme.fg_primary.b(),
                        180,
                    ),
                );

                // Draw insertion indicator
                if let Some(dst_idx) = tab_drag.target_index {
                    if !tab_drag.is_merge && dst_idx < tab_rects.len() {
                        draw_insertion_indicator(
                            ui,
                            tab_rects[dst_idx],
                            tab_drag.insert_before,
                            current_time,
                            theme,
                        );
                    }
                }
            }

            // Handle drop
            if ctx.input(|i| i.pointer.any_released()) {
                if let Some(dst) = tab_drag.target_index {
                    if src != dst && src < tabs.len() && dst < tabs.len() {
                        if tab_drag.is_merge {
                            result = TabBarAction::MergeTabs { src, dst };
                        } else {
                            result = TabBarAction::ReorderTab {
                                src,
                                dst,
                                insert_before: tab_drag.insert_before,
                            };
                        }
                    }
                } else {
                    // No target tab - check if dropped outside tab bar
                    let hover_pos = ctx.input(|i| i.pointer.hover_pos());
                    let dropped_outside = match hover_pos {
                        None => true, // Mouse left the window → detach
                        Some(pos) => !full_tab_bar_rect.contains(pos),
                    };
                    if dropped_outside && src < tabs.len() {
                        result = TabBarAction::DetachTab(src);
                    }
                }
                tab_drag.reset();
            }
        }

        // New tab button
        ui.add_space(4.0);
        if widgets::icon_button(
            ui,
            theme,
            Icon::Plus,
            IconStyle::TOOLBAR,
            theme.fg_dim,
            Some(theme.fg_primary),
        )
        .clicked()
        {
            result = TabBarAction::NewTab;
        }

        // Apply immediate actions
        if let TabBarAction::None = result {
            if let Some(i) = tab_to_activate {
                result = TabBarAction::ActivateTab(i);
            } else if let Some(i) = tab_to_reconnect {
                result = TabBarAction::ReconnectTab(i);
            } else if let Some(i) = tab_to_close {
                result = TabBarAction::CloseTab(i);
            }
        }
    });

    result
}

/// Render the more menu (⋯) button
fn draw_insertion_indicator(
    ui: &mut egui::Ui,
    target_rect: egui::Rect,
    insert_before: bool,
    time: f64,
    theme: &ThemeColors,
) {
    let painter = ui.painter();

    let x_pos = if insert_before {
        target_rect.min.x
    } else {
        target_rect.max.x
    };

    let pulse = ((time * 3.0).sin() * 0.5 + 0.5) as f32;
    let alpha = ((time * 2.0).sin() * 0.3 + 0.7) as u8;
    let line_width = 4.0 + pulse * 2.0;
    let expand = pulse * 3.0;

    let line_rect = egui::Rect::from_min_max(
        egui::pos2(
            x_pos - line_width / 2.0 - expand,
            target_rect.min.y - 4.0 - expand,
        ),
        egui::pos2(
            x_pos + line_width / 2.0 + expand,
            target_rect.max.y + 4.0 + expand,
        ),
    );

    let (r, g, b) = (theme.accent.r(), theme.accent.g(), theme.accent.b());

    painter.rect_filled(
        line_rect.expand(3.0),
        egui::Rounding::same(4.0),
        egui::Color32::from_rgba_unmultiplied(r, g, b, (alpha as f32 / 255.0 * 80.0) as u8),
    );
    painter.rect_filled(
        line_rect.expand(1.0),
        egui::Rounding::same(3.0),
        egui::Color32::from_rgba_unmultiplied(r, g, b, (alpha as f32 / 255.0 * 150.0) as u8),
    );
    painter.rect_filled(
        line_rect,
        egui::Rounding::same(2.0),
        egui::Color32::from_rgba_unmultiplied(r, g, b, alpha),
    );
}
