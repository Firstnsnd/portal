//! # Tab Bar View Component
//!
//! This module contains the tab bar rendering logic for the terminal view.

use crate::ui::i18n::Language;
use crate::ui::icons::{self, Icon, IconStyle};
use crate::ui::pane::{Tab, TabDragState};
use crate::ui::theme::ThemeColors;
use crate::ui::types::session::SessionKind;
use crate::ui::widgets;
use eframe::egui;
use portal::ssh::SshConnectionState;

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
    // Bottom margin of the tab-bar shell (8, or 4 in detached windows).
    // The active tab's bridge runs down to content-bottom = measured
    // content rect + this margin.
    shell_margin_bottom: f32,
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
                    shell_margin_bottom,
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
    // Bottom margin of the tab-bar shell (8, or 4 in detached windows). The
    // active tab's bridge runs down to `tab bottom + this margin` — the
    // content line — instead of a panel-rect readout: egui panels size from
    // the previous frame, and a not-yet-converged readout would anchor the
    // bridge to the wrong y.
    shell_margin_bottom: f32,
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
        let tab_width = tab_drag.ghost_size.0.max(100.0);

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
                tab_drag.ghost_size = (tab_rect.size().x, tab_rect.size().y);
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

        // ── Active tab → content bridge ──
        // The active tab's Frame rounds its bottom corners, so the tab
        // floats above the shell with a hard seam before the content strip.
        // Painted after the tabs on an unclipped layer (the ScrollArea
        // clips its own ui, and the shell's bottom margin is outside it):
        // one mesh extends the fill square-cornered down to the panel's
        // bottom edge and flares the tab's sides into S-curves that flow
        // into the content top — the browser-tab junction, drawn from a
        // single outline (Chromium's one-path school) rather than assembled
        // from overlapping shapes, so there are no seams to go wrong.
        // Skipped while the active tab itself is dragged: it is "lifted"
        // (the ghost carries it), so it must not stay rooted to the content
        // edge.
        if tab_drag.source_index != Some(active_tab) {
            if let Some(&tab_rect) = tab_rects.get(active_tab) {
                const TAB_ROUNDING: f32 = 8.0; // matches the tab Frame's rounding
                                               // The content line: shell margin below the tab frame. In the
                                               // settled layout the tab fills the bar's content height, so
                                               // this coincides with the panel's bottom edge — but it is
                                               // derived from the tab itself, so it is exact even on the
                                               // first frames (egui panels size from the previous frame).
                let band_h = shell_margin_bottom.max(0.0);
                if band_h > 0.0 {
                    let content_line = tab_rect.bottom() + band_h;
                    // A neighbouring tab's gap caps each shoulder radius so
                    // the curve never paints over a neighbour's content.
                    let gap_side = |side: i32| -> f32 {
                        let neighbour =
                            tab_rects.get((active_tab as i32 + side) as usize).map(|r| {
                                if side < 0 {
                                    tab_rect.left() - r.right()
                                } else {
                                    r.left() - tab_rect.right()
                                }
                            });
                        neighbour.unwrap_or(TAB_ROUNDING)
                    };
                    let r_left = TAB_ROUNDING.min(band_h).max(0.0).min(gap_side(-1));
                    let r_right = TAB_ROUNDING.min(band_h).max(0.0).min(gap_side(1));

                    // One mesh draws the whole junction — fill and
                    // anti-aliasing together — from a single outline: the
                    // frame's bottom rounding squared off, the sides flaring
                    // out over the shell gap with tangent quarter arcs,
                    // landing on the content line (see `bridge_skirt_mesh`).
                    // pixels_per_point is read BEFORE tessellation_options:
                    // its closure runs under the context read lock, and
                    // querying the context inside it would self-deadlock.
                    let ppp = ctx.pixels_per_point();
                    let feather = ctx.tessellation_options(|o| {
                        if o.feathering {
                            o.feathering_size_in_pixels / ppp
                        } else {
                            0.0
                        }
                    });
                    let mesh = bridge_skirt_mesh(
                        tab_rect,
                        content_line,
                        r_left,
                        r_right,
                        TAB_ROUNDING,
                        theme.bg_elevated,
                        feather,
                    );

                    // Clip to the tab bar viewport horizontally so a
                    // half-scrolled-out active tab's bridge is clipped
                    // like the tab body itself.
                    let bridge_clip = egui::Rect::from_min_max(
                        egui::pos2(full_tab_bar_rect.left(), tab_rect.bottom() - TAB_ROUNDING),
                        egui::pos2(full_tab_bar_rect.right(), content_line),
                    );
                    ctx.layer_painter(egui::LayerId::new(
                        egui::Order::Middle,
                        egui::Id::new(("tab_bridge", window_index)),
                    ))
                    .with_clip_rect(bridge_clip)
                    .add(egui::Shape::Mesh(mesh));
                }
            }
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
                let ghost_size = egui::vec2(tab_drag.ghost_size.0, tab_drag.ghost_size.1);
                let ghost_rect = egui::Rect::from_center_size(pos, ghost_size);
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

/// Number of line segments used to flatten each flare's quarter arc. With
/// the full 8 px flare the chord sagitta is ≈0.04 px — tighter than egui's
/// own 0.1 px curve tolerance, so the arc reads as smooth.
const FLARE_ARC_SEGMENTS: usize = 8;

/// Outward normal of a polygon edge traversed clockwise: in egui's y-down
/// space, `(dy, -dx)` always points outside.
fn cw_normal(d: egui::Vec2) -> egui::Vec2 {
    let n = egui::vec2(d.y, -d.x);
    if n == egui::Vec2::ZERO {
        n
    } else {
        n.normalized()
    }
}

/// One filled triangle strip between two y-monotone chains (top→bottom,
/// same y range): walk them in lockstep, always advancing the chain whose
/// next vertex sits higher, and cull exact-degenerate slivers.
fn strip_triangles(l: &[egui::Pos2], r: &[egui::Pos2]) -> Vec<[egui::Pos2; 3]> {
    let (mut i, mut j) = (0usize, 0usize);
    let mut tris = Vec::with_capacity(l.len() + r.len());
    while i + 1 < l.len() || j + 1 < r.len() {
        let advance_left = if j + 1 == r.len() {
            true
        } else if i + 1 == l.len() {
            false
        } else {
            l[i + 1].y <= r[j + 1].y
        };
        let tri = if advance_left {
            let t = [l[i], r[j], l[i + 1]];
            i += 1;
            t
        } else {
            let t = [l[i], r[j], r[j + 1]];
            j += 1;
            t
        };
        let area = ((tri[1].x - tri[0].x) * (tri[2].y - tri[0].y)
            - (tri[1].y - tri[0].y) * (tri[2].x - tri[0].x))
            .abs();
        if area > 0.0 {
            tris.push(tri);
        }
    }
    tris
}

/// The active tab's skirt as ONE mesh — the browser-tab junction. The skirt
/// squares off the tab frame's bottom rounding, flares out over the shell
/// gap and lands on the content line. Fill and anti-aliasing are emitted
/// into a single `Shape::Mesh`, mirroring how epaint draws native filled
/// paths (`Tessellator::fill_closed_path`):
///
/// * every silhouette edge gets a feather strip — a quad whose inner edge
///   carries the fill colour and whose outer edge is transparent, straddling
///   the true edge by half a feather on each side — so the outline fades
///   exactly like a native fill;
/// * the fill is triangulated between the two boundary chains offset half a
///   feather inward along each vertex's averaged outward normal — where a
///   native fill starts being opaque;
/// * the top edge is flush against the tab frame (same colour), so it is
///   simply not feathered.
///
/// Both boundary chains are single-valued in y (a straight side, then a
/// quarter arc tangent to it and to the content line — C1 where they meet),
/// which makes the strip triangulation exact. Changing the junction's shape
/// means changing only this outline.
///
/// `feather` is the anti-aliasing band width in points, computed the same
/// way the tessellator does (`feathering_size_in_pixels / pixels_per_point`);
/// `0` disables feathering for hard edges.
fn bridge_skirt_mesh(
    tab_rect: egui::Rect,
    content_line: f32,
    r_left: f32,
    r_right: f32,
    rounding: f32,
    fill: egui::Color32,
    feather: f32,
) -> egui::Mesh {
    let y_top = tab_rect.bottom() - rounding;
    // Left chain, top→bottom: straight side, then the flare arc, centred on
    // the shoulder's outer corner so its radius is vertical at the tab's
    // side edge and horizontal at the content line. Right chain, mirrored.
    let mut left = vec![
        egui::pos2(tab_rect.left(), y_top),
        egui::pos2(tab_rect.left(), content_line - r_left),
    ];
    let mut right = vec![
        egui::pos2(tab_rect.right(), y_top),
        egui::pos2(tab_rect.right(), content_line - r_right),
    ];
    let arc = |chain: &mut Vec<egui::Pos2>, r: f32, x: f32, outward: f32| {
        if r <= 0.0 {
            return; // capped to zero by the neighbour gap: straight shoulder
        }
        let centre = egui::pos2(x + outward * r, content_line - r);
        for i in 1..=FLARE_ARC_SEGMENTS {
            let t = i as f32 / FLARE_ARC_SEGMENTS as f32 * std::f32::consts::FRAC_PI_2;
            chain.push(egui::pos2(
                centre.x - outward * r * t.cos(),
                centre.y + r * t.sin(),
            ));
        }
    };
    arc(&mut left, r_left, tab_rect.left(), -1.0);
    arc(&mut right, r_right, tab_rect.right(), 1.0);

    // Full clockwise outline: top edge → right chain → bottom edge → left
    // chain. From this single list, `right[i]` is `pts[i + 1]` and
    // `left[i]` is `pts[(n - i) % n]`, so one averaged normal per outline
    // vertex serves the fill offset and the feather strips alike.
    let mut pts = Vec::with_capacity(left.len() + right.len());
    pts.push(left[0]);
    pts.extend(right.iter().copied());
    pts.extend(left[1..].iter().rev().copied());
    let n = pts.len();
    let normals: Vec<egui::Vec2> = (0..n)
        .map(|i| {
            let prev = pts[(i + n - 1) % n];
            let cur = pts[i];
            let next = pts[(i + 1) % n];
            let sum = cw_normal(cur - prev) + cw_normal(next - cur);
            // At the flare tips the outline doubles back almost tangentially
            // (C1 with the content line), so the two segment normals nearly
            // cancel. Fall back to the incoming segment's normal — offsetting
            // along either boundary segment lands inside the polygon.
            if sum.length() < 0.5 {
                cw_normal(cur - prev)
            } else {
                sum.normalized()
            }
        })
        .collect();

    let mut mesh = egui::Mesh::with_texture(egui::TextureId::default());
    let push = |mesh: &mut egui::Mesh, pos: egui::Pos2, color: egui::Color32| -> u32 {
        let id = mesh.vertices.len() as u32;
        mesh.colored_vertex(pos, color);
        id
    };

    // The fill: strip-triangulated between the chains, offset half a
    // feather inward.
    let half = 0.5 * feather;
    let left_inner: Vec<egui::Pos2> = (0..left.len())
        .map(|i| {
            let idx = (n - i) % n;
            pts[idx] - half * normals[idx]
        })
        .collect();
    let right_inner: Vec<egui::Pos2> = (0..right.len())
        .map(|i| pts[i + 1] - half * normals[i + 1])
        .collect();
    for tri in strip_triangles(&left_inner, &right_inner) {
        let v0 = push(&mut mesh, tri[0], fill);
        let v1 = push(&mut mesh, tri[1], fill);
        let v2 = push(&mut mesh, tri[2], fill);
        mesh.add_triangle(v0, v1, v2);
    }

    // Feather strips along every silhouette edge (all but the top edge,
    // which sits against the tab frame's own fill). Each quad uses its own
    // segment's outward normal: at the flare tips the per-vertex average
    // would near-cancel (C1 tangency), while adjacent arc segments differ
    // by ~11° — far below what the eye can catch, and the vertex-averaged
    // fill edge above covers the sliver wedges between neighbouring quads.
    if feather > 0.0 {
        for i in 1..n {
            let j = (i + 1) % n;
            let n_seg = cw_normal(pts[j] - pts[i]);
            let i0 = push(&mut mesh, pts[i] - half * n_seg, fill);
            let i1 = push(&mut mesh, pts[j] - half * n_seg, fill);
            let o0 = push(&mut mesh, pts[i] + half * n_seg, egui::Color32::TRANSPARENT);
            let o1 = push(&mut mesh, pts[j] + half * n_seg, egui::Color32::TRANSPARENT);
            mesh.add_triangle(i0, i1, o0);
            mesh.add_triangle(i1, o1, o0);
        }
    }

    mesh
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::pane::test_tab;

    fn theme() -> ThemeColors {
        crate::ui::theme::ThemePreset::all()[0].colors()
    }

    /// The active tab must fuse into the content strip: ONE mesh (one path,
    /// Chromium-style — no assembled patchwork) squares off the frame's
    /// bottom rounding, flares the tab's sides out to the content line with
    /// quarter arcs, and lands tangentially on the content line —
    /// C1-continuous at every junction. Verified against the emitted mesh
    /// geometry.
    #[test]
    fn active_tab_bridges_to_the_content_edge() {
        let theme = theme();
        let language = Language::English;
        let tabs = vec![test_tab("one"), test_tab("two")];
        let mut tab_drag = TabDragState::default();

        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 800.0),
            )),
            ..Default::default()
        };
        let out = ctx.run(input, |ctx| {
            egui::TopBottomPanel::top("terminal_tab_bar")
                .frame(tab_bar_frame(&theme))
                .show_separator_line(false)
                .show(ctx, |ui| {
                    let mut show_more = false;
                    let _ = render_tab_bar(
                        ui,
                        ctx,
                        &tabs,
                        0, // active = first tab
                        &mut tab_drag,
                        &theme,
                        &language,
                        &mut show_more,
                        0,
                        8.0,
                    );
                });
        });

        // The tabs register their interact rects under the drag ids.
        let active_rect = ctx
            .read_response(egui::Id::new(("tab_drag", 0usize, 0usize)))
            .expect("active tab registered")
            .rect;
        // Tabs fill the bar's content height, so the bridge band is the
        // shell margin directly below the active tab's frame.
        let shell_bottom = active_rect.bottom() + 8.0;
        const ROUNDING: f32 = 8.0;

        // The junction is a single Shape::Mesh clipped to the bridge band
        // (below the frame's rounding zone, down to the content line).
        let bridges: Vec<&egui::Mesh> = out
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Mesh(m)
                    if (clipped.clip_rect.bottom() - shell_bottom).abs() < 0.5
                        && (clipped.clip_rect.top() - (active_rect.bottom() - ROUNDING)).abs()
                            < 0.5 =>
                {
                    Some(m)
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            bridges.len(),
            1,
            "the whole junction is ONE mesh — fill and feather in a single path"
        );
        let mesh = bridges[0];

        let mut bbox = egui::Rect::from_min_max(mesh.vertices[0].pos, mesh.vertices[0].pos);
        for v in mesh.vertices.iter().skip(1) {
            bbox.extend_with(v.pos);
        }

        // No active-tab neighbour on either side here, so each flare reaches
        // a full radius past the tab's sides, and the fill lands on the
        // content line (outer feather vertices reach half a feather past it;
        // headless pixels_per_point is 1, so the feather is 1 pt).
        let tip_y = shell_bottom + 0.5;
        assert!(
            (bbox.left() - (active_rect.left() - ROUNDING)).abs() < 0.1
                && (bbox.right() - (active_rect.right() + ROUNDING)).abs() < 0.1,
            "the flare tips reach a full radius past the tab's sides (bbox {bbox:?})"
        );
        assert!(
            (bbox.bottom() - tip_y).abs() < 0.1 && bbox.top() <= active_rect.bottom(),
            "the skirt spans the rounding zone down past the content line (bbox {bbox:?})"
        );

        // Tangency: a vertex sits on each flare tip, straddling the content
        // line by the feather band — the arc meets the content line
        // horizontally there (radius vertical at the side edge, horizontal
        // at the content line ⇒ C1 at both junctions).
        for tip_x in [
            active_rect.left() - ROUNDING,
            active_rect.right() + ROUNDING,
        ] {
            assert!(
                mesh.vertices
                    .iter()
                    .any(|v| (v.pos.x - tip_x).abs() < 0.01
                        && (v.pos.y - shell_bottom).abs() < 0.6),
                "a flare tip vertex straddles the content line at x = {tip_x}"
            );
        }

        // Squared-off rounding: fill-coloured vertices run along the tab's
        // side edges below the rounding zone (a plain rounded frame would
        // curve away there).
        assert!(
            mesh.vertices.iter().any(|v| v.color == theme.bg_elevated
                && (v.pos.x - active_rect.left()).abs() < 1.0
                && v.pos.y > active_rect.bottom() - 6.0
                && v.pos.y < active_rect.bottom() + 0.1),
            "the fill squares the frame's rounding along the left side edge"
        );

        // Only the fill colour and the transparent feather ends — the old
        // shell-coloured carving discs are gone.
        assert!(
            mesh.vertices
                .iter()
                .all(|v| v.color == theme.bg_elevated || v.color == egui::Color32::TRANSPARENT),
            "the mesh carries only fill and feather colours"
        );
    }

    /// While the active tab itself is dragged it is "lifted": no bridge may
    /// root it to the content edge (the ghost carries the moving tab).
    #[test]
    fn no_bridge_while_the_active_tab_is_dragged() {
        let theme = theme();
        let language = Language::English;
        let tabs = vec![test_tab("one"), test_tab("two")];
        let mut tab_drag = TabDragState::default();
        tab_drag.source_index = Some(0); // dragging the active tab

        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 800.0),
            )),
            ..Default::default()
        };
        let out = ctx.run(input, |ctx| {
            egui::TopBottomPanel::top("terminal_tab_bar")
                .frame(tab_bar_frame(&theme))
                .show_separator_line(false)
                .show(ctx, |ui| {
                    let mut show_more = false;
                    let _ = render_tab_bar(
                        ui,
                        ctx,
                        &tabs,
                        0,
                        &mut tab_drag,
                        &theme,
                        &language,
                        &mut show_more,
                        0,
                        8.0,
                    );
                });
        });

        let active_rect = ctx
            .read_response(egui::Id::new(("tab_drag", 0usize, 0usize)))
            .expect("active tab registered")
            .rect;
        let shell_bottom = active_rect.bottom() + 8.0;
        const ROUNDING: f32 = 8.0;
        let bridged = out.shapes.iter().any(|clipped| {
            matches!(&clipped.shape, egui::Shape::Mesh(_)
                if (clipped.clip_rect.bottom() - shell_bottom).abs() < 0.5
                    && (clipped.clip_rect.top() - (active_rect.bottom() - ROUNDING)).abs() < 0.5)
        });
        assert!(
            !bridged,
            "a dragged active tab must not stay rooted to the content edge"
        );
    }

    /// The flare reaches into the gap beside the active tab — but no further.
    /// A neighbour tab's visible fill (e.g. its broadcast wash) must survive
    /// untouched: the single-path skirt may kiss the neighbours' edges (the
    /// flare tips land exactly on them) yet never paint over their bodies.
    #[test]
    fn flare_carving_never_paints_over_a_neighbour_tab() {
        let theme = theme();
        let language = Language::English;
        let mut tabs = vec![test_tab("one"), test_tab("two"), test_tab("three")];
        tabs[0].broadcast_enabled = true; // visible wash on the left neighbour
        tabs[2].broadcast_enabled = true; // …and on the right one
        let mut tab_drag = TabDragState::default();

        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 800.0),
            )),
            ..Default::default()
        };
        let out = ctx.run(input, |ctx| {
            egui::TopBottomPanel::top("terminal_tab_bar")
                .frame(tab_bar_frame(&theme))
                .show_separator_line(false)
                .show(ctx, |ui| {
                    let mut show_more = false;
                    let _ = render_tab_bar(
                        ui,
                        ctx,
                        &tabs,
                        1, // active = middle tab
                        &mut tab_drag,
                        &theme,
                        &language,
                        &mut show_more,
                        0,
                        8.0,
                    );
                });
        });

        let active_rect = ctx
            .read_response(egui::Id::new(("tab_drag", 0usize, 1usize)))
            .expect("active tab registered")
            .rect;
        let left_neighbour = ctx
            .read_response(egui::Id::new(("tab_drag", 0usize, 0usize)))
            .expect("left neighbour registered")
            .rect;
        let right_neighbour = ctx
            .read_response(egui::Id::new(("tab_drag", 0usize, 2usize)))
            .expect("right neighbour registered")
            .rect;
        let shell_bottom = active_rect.bottom() + 8.0;

        // The bridge mesh's vertices — inner fill, feather ends and all —
        // must stay clear of both neighbour tabs' bodies. With an 8 px gap
        // the flare tips land exactly on the neighbours' edges, so the
        // assertion allows the half-pixel feather to graze but not cross.
        let bridges: Vec<&egui::Mesh> = out
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Mesh(m) if (clipped.clip_rect.bottom() - shell_bottom).abs() < 0.5 => {
                    Some(m)
                }
                _ => None,
            })
            .collect();
        assert_eq!(bridges.len(), 1, "one single-path bridge mesh");
        let mut bbox =
            egui::Rect::from_min_max(bridges[0].vertices[0].pos, bridges[0].vertices[0].pos);
        for v in bridges[0].vertices.iter().skip(1) {
            bbox.extend_with(v.pos);
        }
        assert!(
            bbox.left() >= left_neighbour.right() - 0.5
                && bbox.right() <= right_neighbour.left() + 0.5,
            "the flare may kiss but never cross the neighbours' edges (bbox {bbox:?})"
        );
    }

    // ── TEMPORARY visual-review helper (delete after use) ──────────────────
    // Renders the tab bar exactly as production shows it (shell panel + a
    // bg_primary content strip below), rasterizes the tessellation with a
    // minimal software rasterizer, and dumps PNGs for eyeballing the bridge.
    #[test]
    #[ignore = "manual: cargo test --bin portal dump_tab_bar -- --ignored"]
    fn dump_tab_bar_screenshot() {
        use std::collections::HashMap;

        const W: usize = 900;
        const BAR_H: usize = 60;
        const H: usize = BAR_H + 220;

        let theme = theme();
        let language = Language::English;

        // Two scenarios: active tab leftmost (full left shoulder radius) and
        // active tab in the middle (both shoulders capped by the 8px gaps).
        let scenarios: &[(&str, usize)] = &[("left", 0), ("mid", 1)];
        for (name, active) in scenarios {
            let tabs = vec![test_tab("rust"), test_tab("build"), test_tab("logs")];
            let mut tab_drag = TabDragState::default();

            let ctx = egui::Context::default();
            let mut textures: HashMap<egui::TextureId, (usize, usize, Vec<egui::Color32>)> =
                HashMap::new();
            let mut out = None;
            for frame in 0..3 {
                let mut input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(W as f32, H as f32),
                    )),
                    ..Default::default()
                };
                input.time = Some(frame as f64 * 0.1);
                let o = ctx.run(input, |ctx| {
                    egui::TopBottomPanel::top("terminal_tab_bar")
                        .frame({
                            let mut f = tab_bar_frame(&theme);
                            f.inner_margin.bottom = 8.0;
                            f
                        })
                        .show_separator_line(false)
                        .show(ctx, |ui| {
                            let mut show_more = false;
                            let _ = render_tab_bar(
                                ui,
                                ctx,
                                &tabs,
                                *active,
                                &mut tab_drag,
                                &theme,
                                &language,
                                &mut show_more,
                                0,
                                8.0,
                            );
                        });
                    // The terminal content strip below the bar.
                    let content = ctx.available_rect();
                    ctx.layer_painter(egui::LayerId::background()).rect_filled(
                        content,
                        0.0,
                        theme.bg_primary,
                    );
                });
                for (id, delta) in &o.textures_delta.set {
                    let (w, h, px) = match &delta.image {
                        egui::ImageData::Color(c) => (c.size[0], c.size[1], c.pixels.clone()),
                        egui::ImageData::Font(f) => (
                            f.size[0],
                            f.size[1],
                            f.pixels
                                .iter()
                                .map(
                                    |&a| egui::Color32::from_white_alpha((a * 255.0).round() as u8),
                                )
                                .collect(),
                        ),
                    };
                    if let Some([ox, oy]) = delta.pos {
                        if let Some((tw, _th, tex_px)) = textures.get_mut(id) {
                            for y in 0..h {
                                for x in 0..w {
                                    let dst = (oy + y) * *tw + ox + x;
                                    if dst < tex_px.len() {
                                        tex_px[dst] = px[y * w + x];
                                    }
                                }
                            }
                            continue;
                        }
                    }
                    textures.insert(*id, (w, h, px));
                }
                out = Some(o);
            }
            let out = out.expect("frames ran");
            let prims = ctx.tessellate(out.shapes, out.pixels_per_point);

            // Base = content color: the panel frame covers the top, and any
            // rasterizer sliver blends into the same content color instead of
            // flagging itself magenta.
            let mut buf = vec![theme.bg_primary; W * H];
            for prim in &prims {
                let egui::epaint::Primitive::Mesh(mesh) = &prim.primitive else {
                    continue;
                };
                let clip = &prim.clip_rect;
                let tex = textures.get(&mesh.texture_id);
                for tri in mesh.indices.chunks_exact(3) {
                    let va = mesh.vertices[tri[0] as usize];
                    let vb = mesh.vertices[tri[1] as usize];
                    let vc = mesh.vertices[tri[2] as usize];
                    let min_x = va.pos.x.min(vb.pos.x).min(vc.pos.x).floor().max(0.0) as usize;
                    let min_y = va.pos.y.min(vb.pos.y).min(vc.pos.y).floor().max(0.0) as usize;
                    let max_x = (va.pos.x.max(vb.pos.x).max(vc.pos.x).ceil() + 1.0) as usize;
                    let max_y = (va.pos.y.max(vb.pos.y).max(vc.pos.y).ceil() + 1.0) as usize;
                    let area = (vb.pos.y - vc.pos.y) * (va.pos.x - vc.pos.x)
                        + (vc.pos.x - vb.pos.x) * (va.pos.y - vc.pos.y);
                    if area.abs() < 1e-9 {
                        continue;
                    }
                    for y in min_y..max_y.min(H) {
                        for x in min_x..max_x.min(W) {
                            let px = (x as f32 + 0.5, y as f32 + 0.5);
                            if px.0 < clip.left() || px.0 > clip.right() {
                                continue;
                            }
                            if px.1 < clip.top() || px.1 > clip.bottom() {
                                continue;
                            }
                            let w0 = ((vb.pos.y - vc.pos.y) * (px.0 - vc.pos.x)
                                + (vc.pos.x - vb.pos.x) * (px.1 - vc.pos.y))
                                / area;
                            let w1 = ((vc.pos.y - va.pos.y) * (px.0 - va.pos.x)
                                + (va.pos.x - vc.pos.x) * (px.1 - va.pos.y))
                                / area;
                            let w2 = 1.0 - w0 - w1;
                            if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                                continue;
                            }
                            let (tr, tg, tb, ta) = if let Some((tw, th, tpx)) = tex {
                                let u = (va.uv.x * w0 + vb.uv.x * w1 + vc.uv.x * w2) as usize;
                                let v = (va.uv.y * w0 + vb.uv.y * w1 + vc.uv.y * w2) as usize;
                                let ti = (v.min(th - 1)) * tw + u.min(tw - 1);
                                let t = tpx[ti.min(tpx.len() - 1)];
                                (t.r(), t.g(), t.b(), t.a())
                            } else {
                                (255, 255, 255, 255)
                            };
                            let vc_r = va.color.r() as f32 * w0
                                + vb.color.r() as f32 * w1
                                + vc.color.r() as f32 * w2;
                            let vc_g = va.color.g() as f32 * w0
                                + vb.color.g() as f32 * w1
                                + vc.color.g() as f32 * w2;
                            let vc_b = va.color.b() as f32 * w0
                                + vb.color.b() as f32 * w1
                                + vc.color.b() as f32 * w2;
                            let vc_a = va.color.a() as f32 * w0
                                + vb.color.a() as f32 * w1
                                + vc.color.a() as f32 * w2;
                            let sr = tr as f32 * (vc_r / 255.0);
                            let sg = tg as f32 * (vc_g / 255.0);
                            let sb = tb as f32 * (vc_b / 255.0);
                            let sa = ta as f32 * (vc_a / 255.0);
                            let dst = y * W + x;
                            let d = buf[dst];
                            let inv = (255.0 - sa) / 255.0;
                            let mix = |dc: u8, sc: f32| -> u8 {
                                (sc + dc as f32 * inv).round().clamp(0.0, 255.0) as u8
                            };
                            buf[dst] = egui::Color32::from_rgb(
                                mix(d.r(), sr),
                                mix(d.g(), sg),
                                mix(d.b(), sb),
                            );
                        }
                    }
                }
            }

            let img = image::RgbaImage::from_fn(W as u32, H as u32, |x, y| {
                let c = buf[y as usize * W + x as usize];
                image::Rgba([c.r(), c.g(), c.b(), 255])
            });
            img.save(format!("/tmp/tab_bar_{name}.png"))
                .expect("save png");
        }
    }
}
