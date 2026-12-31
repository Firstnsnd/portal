//! # Metrics Drawer
//!
//! Right-side drawer showing live system metrics (CPU, memory, network,
//! load) for the focused terminal session's target.
//!
//! Sparkline rendering follows Grafana conventions: auto-scaling y-axis
//! (not pinned to zero), translucent area fill, thin line, and a dot
//! on the latest data point.

use std::sync::{Arc, Mutex};

use eframe::egui;
use eframe::egui::epaint::PathStroke;

use crate::ui::icons::{self, Icon, IconStyle};
use crate::ui::pane::AppWindow;
use crate::ui::pane_view::WindowContext;
use crate::ui::theme::ThemeColors;
use crate::ui::tokens;
use crate::ui::types::session::{SessionKind, TerminalSession};
use crate::ui::widgets;
use portal::ssh::port_forward::ForwardState;
use portal::terminal::metrics::MetricsSnapshot;

// ── Reusable bodies ───────────────────────────────────────────────

/// Draw the 4 metric blocks + sparklines (no panel shell). Used inside the
/// tools drawer's Metrics section.
pub fn render_metrics_body(
    ui: &mut egui::Ui,
    session: &TerminalSession,
    theme: &ThemeColors,
    language: &crate::ui::i18n::Language,
) {
    let snap_arc = match session_metrics_snapshot(session) {
        Some(a) => a,
        None => return,
    };
    let snap = snap_arc.lock().unwrap();
    if snap.latest.is_none() {
        ui.add_space(8.0);
        let text = if snap.unavailable {
            // Remote probe proved the host has no Linux /proc — an explicit
            // verdict instead of "waiting" for samples that never come.
            language.t("metrics_unavailable")
        } else {
            "Waiting for data\u{2026}"
        };
        ui.label(egui::RichText::new(text).color(theme.fg_dim).size(12.0));
        return;
    }
    let m = snap.latest.as_ref().unwrap();
    let gb = 1_073_741_824.0;
    row(
        ui,
        theme,
        "CPU",
        &format!("{:.0}%", m.cpu_percent),
        &snap.cpu_history,
    );
    row(
        ui,
        theme,
        "Memory",
        &format!(
            "{:.2} / {:.2} GB",
            m.mem_used_bytes as f64 / gb,
            m.mem_total_bytes as f64 / gb
        ),
        &snap.mem_history,
    );
    network_row(
        ui,
        theme,
        &snap.net_rx_history,
        &snap.net_tx_history,
        &rate(m.net_rx_bytes_per_sec),
        &rate(m.net_tx_bytes_per_sec),
    );
    // Load average is absent on platforms without the metric (Windows
    // locally; never on Linux remotes) — hide the row rather than fake a 0.
    if let Some(load) = m.load_1 {
        row(
            ui,
            theme,
            "Load 1 min",
            &format!("{:.2}", load),
            &snap.load_history,
        );
    }
}

// ── Tools drawer (broadcast + snippets + metrics in one panel) ────

pub fn render_tools_drawer(window: &mut AppWindow, ctx: &egui::Context, cx: &mut WindowContext) {
    let theme = cx.theme;
    let language = cx.language;
    egui::SidePanel::right("tools_drawer")
        .default_width(crate::ui::widgets::DRAWER_WIDTH)
        .frame(crate::ui::widgets::flat_drawer_frame(theme.bg_elevated))
        .show(ctx, |ui| {
            crate::ui::widgets::drawer_seam(ui, theme);
            let active = window.active_tab;

            // Header: title + close
            if widgets::drawer_header(
                ui,
                theme,
                "tools_drawer_header",
                language.t("tools"),
                |_ui, _theme| {},
            ) {
                if let Some(t) = window.tabs.get_mut(active) {
                    t.tools_drawer_open = false;
                }
            }

            egui::Frame::none()
                .inner_margin(egui::Margin::symmetric(14.0, 4.0))
                .show(ui, |ui| {
                    // Tab buttons — underline indicator style: a row of
                    // equal-width text labels over a full-width hairline
                    // divider. The active label is primary-colored with a 2px
                    // accent underline that sits on top of the divider;
                    // inactive labels are muted and brighten on hover.
                    let tab = window.tabs.get(active).map(|t| t.tools_tab).unwrap_or(0);
                    let tabs: [(u8, &str); 4] = [
                        (0, language.t("metrics")),
                        (1, language.t("snippets")),
                        (2, language.t("tunnels")),
                        (3, language.t("skills")),
                    ];

                    let row_h = 30.0;
                    let row_rect = ui
                        .allocate_exact_size(
                            egui::vec2(ui.available_width(), row_h),
                            egui::Sense::hover(),
                        )
                        .0;
                    let painter = ui.painter();
                    let seg_w = row_rect.width() / tabs.len() as f32;

                    // Hairline divider along the bottom of the row; the active
                    // underline is painted over it inside the loop below.
                    let div_y = row_rect.max.y - 0.5;
                    painter.line_segment(
                        [
                            egui::pos2(row_rect.min.x, div_y),
                            egui::pos2(row_rect.max.x, div_y),
                        ],
                        egui::Stroke::new(1.0, theme.divider),
                    );

                    for (i, (tid, label)) in tabs.iter().enumerate() {
                        let is_selected = tab == *tid;
                        let seg_rect = egui::Rect::from_min_size(
                            egui::pos2(row_rect.min.x + i as f32 * seg_w, row_rect.min.y),
                            egui::vec2(seg_w, row_h),
                        );
                        let resp = ui.interact(
                            seg_rect,
                            ui.id().with(("tools_tab_trigger", tid)),
                            egui::Sense::click(),
                        );

                        // Active = primary; inactive = dim, brightening on hover.
                        let text_color = if is_selected || resp.hovered() {
                            theme.fg_primary
                        } else {
                            theme.fg_dim
                        };
                        let galley = ui.fonts(|f| {
                            f.layout_no_wrap(
                                (*label).to_string(),
                                egui::FontId::proportional(tokens::FONT_BASE),
                                text_color,
                            )
                        });
                        let (text_w, text_h) = (galley.rect.width(), galley.rect.height());
                        // Center the text, nudged up 1px so the underline has
                        // breathing room beneath it.
                        let text_pos = egui::pos2(
                            seg_rect.center().x - text_w / 2.0,
                            seg_rect.center().y - text_h / 2.0 - 1.0,
                        );
                        painter.galley(text_pos, galley, egui::Color32::TRANSPARENT);

                        // Active underline: 2px accent bar centered under the
                        // text, painted over the divider.
                        if is_selected {
                            let uw =
                                (text_w + tokens::SPACE_MD).min(seg_w - 2.0 * tokens::SPACE_SM);
                            let ux = seg_rect.center().x - uw / 2.0;
                            painter.rect_filled(
                                egui::Rect::from_min_size(
                                    egui::pos2(ux, row_rect.max.y - 2.0),
                                    egui::vec2(uw, 2.0),
                                ),
                                0.0,
                                theme.accent,
                            );
                        }

                        if resp.clicked() {
                            if let Some(t) = window.tabs.get_mut(active) {
                                t.tools_tab = *tid;
                            }
                        }
                    }
                    ui.add_space(tokens::SPACE_SM);

                    // Content
                    match tab {
                        0 => {
                            let focused = window
                                .tabs
                                .get(active)
                                .map(|t| t.focused_session)
                                .unwrap_or(0);
                            if let Some(session) = window
                                .tabs
                                .get(active)
                                .and_then(|t| t.sessions.get(focused))
                            {
                                render_metrics_body(ui, session, theme, &language);
                            } else {
                                ui.label(
                                    egui::RichText::new("No active session")
                                        .color(theme.fg_dim)
                                        .size(12.0),
                                );
                            }
                        }
                        1 => {
                            let mut selected: Option<portal::config::Snippet> = None;
                            crate::ui::views::snippets_view::render_snippet_list(
                                ui,
                                cx.snippets,
                                theme,
                                &language,
                                |snippet| {
                                    selected = Some(snippet.clone());
                                },
                            );
                            if let Some(snippet) = selected {
                                if snippet.requires_params() {
                                    // Parameterized: open the fill-params
                                    // modal instead of firing immediately.
                                    window.snippet_view_state.pending_run =
                                        Some(portal::model::dialogs::SnippetRunState {
                                            snippet_id: snippet.id.clone(),
                                            name: snippet.name.clone(),
                                            command_template: snippet.command.clone(),
                                            param_values: snippet
                                                .param_names()
                                                .into_iter()
                                                .map(|p| (p, String::new()))
                                                .collect(),
                                            error: String::new(),
                                        });
                                } else if let Some(t) = window.tabs.get_mut(active) {
                                    t.pending_snippet = Some(snippet.command);
                                }
                            }
                        }
                        2 => {
                            render_tunnels_tab(ui, window, active, cx);
                        }
                        3 => {
                            render_skills_tab(ui, window, active, theme, &language, cx);
                        }
                        _ => {}
                    }
                });
        });
}

// ── Tunnels tab ───────────────────────────────────────────────────

fn render_tunnels_tab(
    ui: &mut egui::Ui,
    window: &mut AppWindow,
    active: usize,
    cx: &WindowContext,
) {
    let sess_idx = match window.tabs.get(active).map(|t| t.focused_session) {
        Some(i) => i,
        None => return,
    };
    let session = match window
        .tabs
        .get(active)
        .and_then(|t| t.sessions.get(sess_idx))
    {
        Some(s) => s,
        None => return,
    };
    let session_host = match &session.kind {
        SessionKind::Ssh(_, host, _) => host.clone(),
        SessionKind::Local(_, _) => {
            ui.label(
                egui::RichText::new("No SSH session")
                    .color(cx.theme.fg_dim)
                    .size(12.0),
            );
            return;
        }
    };
    let ssh = match &session.kind {
        SessionKind::Ssh(s, _, _) => s,
        SessionKind::Local(_, _) => {
            ui.label(
                egui::RichText::new("Not an SSH session")
                    .color(cx.theme.fg_dim)
                    .size(12.0),
            );
            return;
        }
    };

    // Use the latest config from `cx.hosts` (not the session snapshot) so
    // rules added after the connection was established are visible.
    // Prefer the live config from cx.hosts, fall back to the session snapshot.
    let matched = cx
        .hosts
        .iter()
        .find(|h| h.host == session_host.host && h.port == session_host.port);
    let configured = matched
        .map(|h| &h.port_forwards)
        .unwrap_or(&session_host.port_forwards);
    if configured.is_empty() {
        ui.label(
            egui::RichText::new(
                format!("Host: {} ({}:{})\nFound in hosts: {}\nRules from config: {}\nRules from session: {}",
                    session_host.name, session_host.host, session_host.port,
                    matched.is_some(),
                    matched.map(|h| h.port_forwards.len()).unwrap_or(0),
                    session_host.port_forwards.len()))
            .color(cx.theme.fg_dim).size(11.0));
        return;
    }

    // Check whether the same local port is already active in another session
    // (same host). If so the current session can't claim it.
    let port_remote = |cfg: &portal::config::PortForwardConfig| {
        let runtime = ssh.port_forwards.lock().unwrap();
        runtime
            .iter()
            .find(|pf| &pf.config == cfg)
            .and_then(|pf| pf.state.lock().ok().map(|g| g.clone()))
    };
    let elsewhere_active = |cfg: &portal::config::PortForwardConfig| -> bool {
        for tab in window.tabs.iter() {
            for s in tab.sessions.iter() {
                if let SessionKind::Ssh(other, ssh_host, _) = &s.kind {
                    if ssh_host.host == session_host.host && ssh_host.port == session_host.port {
                        if let Ok(pfs) = other.port_forwards.lock() {
                            for pf in pfs.iter() {
                                if pf.config == *cfg
                                    && pf
                                        .state
                                        .lock()
                                        .ok()
                                        .map(|g| matches!(*g, ForwardState::Active))
                                        .unwrap_or(false)
                                {
                                    return true;
                                }
                            }
                        }
                    }
                }
            }
        }
        false
    };

    for cfg in configured {
        let state = port_remote(cfg).unwrap_or(ForwardState::Stopped);
        let in_use_elsewhere = state != ForwardState::Active && elsewhere_active(cfg);
        let kind = match cfg.kind {
            portal::config::ForwardKind::Local => "L",
            portal::config::ForwardKind::Remote => "R",
            portal::config::ForwardKind::Dynamic => "D",
        };
        let detail = match cfg.kind {
            portal::config::ForwardKind::Local => format!(
                "{}:{} → {}:{}",
                cfg.local_host, cfg.local_port, cfg.remote_host, cfg.remote_port
            ),
            portal::config::ForwardKind::Remote => format!(
                "{}:{} → {}:{}",
                cfg.remote_host, cfg.remote_port, cfg.local_host, cfg.local_port
            ),
            portal::config::ForwardKind::Dynamic => {
                format!("{}:{} → socks5", cfg.local_host, cfg.local_port)
            }
        };
        let (status, status_color) = if in_use_elsewhere {
            ("In use by another session", cx.theme.warning)
        } else {
            match &state {
                ForwardState::Active => ("Active", cx.theme.green),
                ForwardState::Starting => ("Starting…", cx.theme.accent),
                ForwardState::Stopped => ("Inactive", cx.theme.fg_dim),
                ForwardState::Error(_) => ("Error", cx.theme.red),
                ForwardState::Conflict(_) => ("Conflict", cx.theme.red),
            }
        };

        // Row 1: type + detail
        ui.label(
            egui::RichText::new(format!("{}  {}", kind, detail))
                .size(12.0)
                .monospace(),
        );
        // Row 2: status dot + button
        ui.horizontal(|ui| {
            let (dot_rect, _) = ui.allocate_exact_size(egui::vec2(6.0, 6.0), egui::Sense::hover());
            icons::status_dot(ui.painter(), dot_rect.center(), 2.5, status_color);
            ui.label(egui::RichText::new(status).size(11.0).color(status_color));
            ui.add_space(8.0);
            if in_use_elsewhere {
                // port taken by another session — no button
            } else {
                match &state {
                    ForwardState::Active => {
                        if ui
                            .add(egui::Button::new(egui::RichText::new("Stop").size(12.0)).small())
                            .clicked()
                        {
                            ssh.stop_port_forward(cfg.clone());
                        }
                    }
                    ForwardState::Stopped | ForwardState::Error(_) | ForwardState::Conflict(_) => {
                        if ui
                            .add(egui::Button::new(egui::RichText::new("Start").size(12.0)).small())
                            .clicked()
                        {
                            ssh.start_port_forward(cfg.clone());
                        }
                    }
                    ForwardState::Starting => {}
                }
            }
        });
        ui.add_space(4.0);
    }
}

// ── Metric row ─────────────────────────────────────────────────────

fn row(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    label: &str,
    value: &str,
    history: &std::collections::VecDeque<f32>,
) {
    // Label   ··········   value
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(label).color(theme.fg_dim).size(11.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(value)
                    .color(theme.fg_primary)
                    .size(14.0)
                    .strong()
                    .family(egui::FontFamily::Monospace),
            );
        });
    });
    ui.add_space(6.0);

    // Sparkline rect
    let rect = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), 46.0));
    let (_, resp) = ui.allocate_at_least(rect.size(), egui::Sense::hover());
    sparkline(ui, rect, history, theme.accent, &resp, theme);
    ui.add_space(10.0);
}

// ── Network row (dual series: rx ↓ + tx ↑) ────────────────────

fn network_row(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    rx: &std::collections::VecDeque<f32>,
    tx: &std::collections::VecDeque<f32>,
    rx_label: &str,
    tx_label: &str,
) {
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new("Network")
                .color(theme.fg_dim)
                .size(11.0),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Each arrow icon must land LEFT of its rate text in this
            // right-to-left row, so the label is added before the icon.
            ui.label(
                egui::RichText::new(rx_label)
                    .color(theme.accent)
                    .size(13.0)
                    .strong()
                    .family(egui::FontFamily::Monospace),
            );
            let _ = icons::show(ui, Icon::ArrowDown, IconStyle::INLINE, theme.accent);
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(tx_label)
                    .color(theme.green)
                    .size(13.0)
                    .strong()
                    .family(egui::FontFamily::Monospace),
            );
            let _ = icons::show(ui, Icon::ArrowUp, IconStyle::INLINE, theme.green);
        });
    });
    ui.add_space(6.0);
    let rect = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), 46.0));
    let (_, resp) = ui.allocate_at_least(rect.size(), egui::Sense::hover());
    dual_sparkline(ui, rect, rx, tx, theme.accent, theme.green, &resp, theme);
    ui.add_space(10.0);
}

#[allow(clippy::too_many_arguments)]
fn dual_sparkline(
    ui: &egui::Ui,
    rect: egui::Rect,
    rx: &std::collections::VecDeque<f32>,
    tx: &std::collections::VecDeque<f32>,
    rx_color: egui::Color32,
    tx_color: egui::Color32,
    resp: &egui::Response,
    theme: &ThemeColors,
) {
    let nr = rx.len();
    let nt = tx.len();
    if nr < 2 || nt < 2 {
        return;
    }

    let (y_min, y_max) = {
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for &v in rx.iter().chain(tx.iter()) {
            lo = lo.min(v);
            hi = hi.max(v);
        }
        (lo, hi)
    };
    let yr = y_max - y_min;
    let (y0, y1) = if yr < f32::EPSILON {
        (y_min - 1.0, y_max + 1.0)
    } else {
        let p = yr * 0.12;
        (y_min - p, y_max + p)
    };
    let dy = (y1 - y0).max(0.001);
    let w = rect.width();
    let h = rect.height();

    let pts = |d: &std::collections::VecDeque<f32>| -> Vec<egui::Pos2> {
        let n = d.len();
        let xs = if n > 1 { w / (n - 1) as f32 } else { 0.0 };
        d.iter()
            .enumerate()
            .map(|(i, &v)| egui::pos2(rect.min.x + i as f32 * xs, rect.max.y - h * (v - y0) / dy))
            .collect()
    };
    let rp = pts(rx);
    let tp = pts(tx);

    let rf = egui::Color32::from_rgba_premultiplied(rx_color.r(), rx_color.g(), rx_color.b(), 30);
    let tf = egui::Color32::from_rgba_premultiplied(tx_color.r(), tx_color.g(), tx_color.b(), 30);

    // fills (tx bottom layer, rx on top)
    for (p, c) in [(&tp, tf), (&rp, rf)] {
        for i in 0..p.len() - 1 {
            let (a, b) = (p[i], p[i + 1]);
            ui.painter().add(egui::Shape::convex_polygon(
                vec![
                    a,
                    b,
                    egui::pos2(b.x, rect.max.y),
                    egui::pos2(a.x, rect.max.y),
                ],
                c,
                egui::Stroke::NONE,
            ));
        }
    }
    // lines
    ui.painter().add(egui::Shape::line(
        tp.clone(),
        PathStroke::new(1.8, tx_color),
    ));
    ui.painter().add(egui::Shape::line(
        rp.clone(),
        PathStroke::new(1.8, rx_color),
    ));
    // latest dots
    ui.painter().circle_filled(tp[nt - 1], 3.5, tx_color);
    ui.painter().circle_filled(rp[nr - 1], 3.5, rx_color);

    // hover crosshair
    if let Some(hp) = resp.hover_pos() {
        let idx = ((hp.x - rect.min.x) / w)
            .clamp(0.0, 1.0)
            .mul_add(nr as f32 - 1.0, 0.0)
            .round() as usize;
        let idx = idx.min(nr - 1);
        let cx = rp[idx].x;
        let dim = theme.fg_primary.gamma_multiply(0.31);
        ui.painter().line_segment(
            [egui::pos2(cx, rect.min.y), egui::pos2(cx, rect.max.y)],
            PathStroke::new(1.0, dim),
        );
        let label = format!(
            "\u{2193}{}  \u{2191}{}",
            rate(rx[idx].round() as u64),
            rate(tx[idx].round() as u64)
        );
        let txt_color = theme.fg_primary;
        let g =
            ui.fonts(|f| f.layout_no_wrap(label.clone(), egui::FontId::monospace(11.0), txt_color));
        let pad = egui::vec2(6.0, 3.0);
        let mut lbl = egui::Rect::from_center_size(
            egui::pos2(cx, rect.min.y + g.rect.height() / 2.0 + 6.0),
            g.rect.size() + pad * 2.0,
        );
        if lbl.right() > rect.right() {
            lbl = lbl.translate(egui::vec2(rect.right() - lbl.right() - 2.0, 0.0));
        }
        if lbl.left() < rect.left() {
            lbl = lbl.translate(egui::vec2(rect.left() - lbl.left() + 2.0, 0.0));
        }
        ui.painter().rect_filled(lbl, 4.0, theme.overlay_bg);
        ui.painter().text(
            lbl.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::monospace(11.0),
            txt_color,
        );
    }
}

// ── Grafana-style sparkline (hand-drawn) ───────────────────────────

#[allow(clippy::too_many_arguments)]
fn sparkline(
    ui: &egui::Ui,
    rect: egui::Rect,
    data: &std::collections::VecDeque<f32>,
    color: egui::Color32,
    resp: &egui::Response,
    theme: &ThemeColors,
) {
    let n = data.len();
    if n < 2 {
        return;
    }

    let (y_min, y_max) = data
        .iter()
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), &v| {
            (lo.min(v), hi.max(v))
        });

    let y_range = y_max - y_min;
    let (y0, y1) = if y_range < f32::EPSILON {
        (y_min - 1.0, y_max + 1.0)
    } else {
        let pad = y_range * 0.12;
        (y_min - pad, y_max + pad)
    };
    let dy = (y1 - y0).max(0.001);

    let w = rect.width();
    let h = rect.height();
    let x_step = w / (n - 1) as f32;

    // Map data → screen positions
    let pt = |i: usize, v: f32| -> egui::Pos2 {
        egui::pos2(
            rect.min.x + i as f32 * x_step,
            rect.max.y - h * (v - y0) / dy,
        )
    };
    let pts: Vec<egui::Pos2> = data.iter().enumerate().map(|(i, &v)| pt(i, v)).collect();

    // Fill: one trapezoid per adjacent pair (= always convex, no bug)
    let fill = egui::Color32::from_rgba_premultiplied(color.r(), color.g(), color.b(), 35);
    for i in 0..n - 1 {
        let a = pts[i];
        let b = pts[i + 1];
        let c = egui::pos2(b.x, rect.max.y);
        let d = egui::pos2(a.x, rect.max.y);
        ui.painter().add(egui::Shape::convex_polygon(
            vec![a, b, c, d],
            fill,
            egui::Stroke::NONE,
        ));
    }

    // Line
    ui.painter()
        .add(egui::Shape::line(pts.clone(), PathStroke::new(2.0, color)));

    // Latest-value dot
    ui.painter().circle_filled(pts[n - 1], 3.5, color);

    // ── Hover crosshair (Grafana-style) ──
    if let Some(hp) = resp.hover_pos() {
        let idx = ((hp.x - rect.min.x) / w)
            .clamp(0.0, 1.0)
            .mul_add(n as f32 - 1.0, 0.0)
            .round() as usize;
        let idx = idx.min(n - 1);
        let cx = pts[idx].x;
        let cy = pts[idx].y;
        let dim = egui::Color32::from_rgba_premultiplied(color.r(), color.g(), color.b(), 90);

        // vertical crosshair line
        ui.painter().line_segment(
            [egui::pos2(cx, rect.min.y), egui::pos2(cx, rect.max.y)],
            PathStroke::new(1.0, dim),
        );

        // highlight dot on the data point
        ui.painter().circle_filled(egui::pos2(cx, cy), 5.0, color);

        // tooltip label
        let txt = format!("{:.1}", data[idx]);
        let galley =
            ui.fonts(|f| f.layout_no_wrap(txt.clone(), egui::FontId::monospace(11.0), color));
        let pad = egui::vec2(6.0, 3.0);
        let mut lbl = egui::Rect::from_center_size(
            egui::pos2(cx, cy - galley.rect.height() / 2.0 - 10.0),
            galley.rect.size() + pad * 2.0,
        );
        if lbl.right() > rect.right() {
            lbl = lbl.translate(egui::vec2(rect.right() - lbl.right() - 2.0, 0.0));
        }
        if lbl.left() < rect.left() {
            lbl = lbl.translate(egui::vec2(rect.left() - lbl.left() + 2.0, 0.0));
        }
        if lbl.top() < 0.0 {
            lbl = lbl.translate(egui::vec2(0.0, -lbl.top() + 2.0));
        }
        ui.painter().rect_filled(lbl, 4.0, theme.overlay_bg);
        ui.painter().text(
            lbl.center(),
            egui::Align2::CENTER_CENTER,
            txt,
            egui::FontId::monospace(11.0),
            color,
        );
    }
}

// ── Helpers ────────────────────────────────────────────────────────

fn session_metrics_snapshot(s: &TerminalSession) -> Option<Arc<Mutex<MetricsSnapshot>>> {
    match &s.kind {
        SessionKind::Local(pty, _) => Some(Arc::clone(&pty.metrics)),
        SessionKind::Ssh(ssh, _, _) => Some(Arc::clone(&ssh.metrics)),
    }
}

fn rate(bps: u64) -> String {
    if bps >= 1_000_000 {
        format!("{:.1}MB/s", bps as f64 / 1e6)
    } else if bps >= 1_000 {
        format!("{:.0}KB/s", bps as f64 / 1e3)
    } else {
        format!("{}B/s", bps)
    }
}

// ── Skills tab ─────────────────────────────────────────────────────

/// Whether the Skills tab listing needs a rescan: never scanned, or the
/// 2 s TTL has run out. Pure (cache in, bool out) so tests pin the TTL.
fn skills_cache_stale(
    cache: &Option<(
        std::time::Instant,
        Vec<portal::agent::skill_files::SkillFile>,
    )>,
    now: std::time::Instant,
) -> bool {
    const SKILLS_TTL: std::time::Duration = std::time::Duration::from_secs(2);
    match cache {
        None => true,
        Some((at, _)) => now.duration_since(*at) >= SKILLS_TTL,
    }
}

/// One line of a skill description for the list row, clipped on a char
/// boundary (descriptions can be CJK — byte slicing would panic). Rows that
/// also carry a usage stat clip shorter so the two never collide.
fn skill_desc_line(description: &str, max_chars: usize) -> String {
    let trimmed = description.trim();
    let mut out: String = trimmed.chars().take(max_chars).collect();
    if out.chars().count() < trimmed.chars().count() {
        out.push('…');
    }
    out
}

/// The stat matching a skill name (both sides normalized like the loader
/// does), or `None` when the skill was never loaded/approved.
fn skill_stat_for(
    stats: &[portal::agent::skill_stats::SkillStat],
    name: &str,
) -> Option<portal::agent::skill_stats::SkillStat> {
    let key = portal::agent::skill_stats::normalize_key(name);
    stats.iter().find(|s| s.name == key).cloned()
}

/// The right-aligned usage line for a skill row: `N uses · unused Xd`.
/// `days` counts since the last approved load (0 for one loaded this
/// second — still shown, so the line's presence is honest).
fn skill_stat_line(
    stat: &portal::agent::skill_stats::SkillStat,
    now: u64,
    language: &crate::ui::Language,
) -> String {
    let days = now.saturating_sub(stat.last_used_at) / 86_400;
    format!(
        "{} · {}",
        language.tf("uses_count", &stat.uses.to_string()),
        language.tf("unused_days", &days.to_string()),
    )
}

/// The tools drawer's Skills tab: the LOCAL library only (global + local
/// project layer). An SSH-focused tab never browses the remote filesystem
/// here — remote project skills stay model-visible only, noted by the hint
/// row. Clicking a skill closes the drawer and pre-fills the composer's
/// ask prompt; the model then loads it through the normal load_skill
/// approval, so this surface adds no new injection path.
fn render_skills_tab(
    ui: &mut egui::Ui,
    window: &mut AppWindow,
    active: usize,
    theme: &ThemeColors,
    language: &crate::ui::Language,
    cx: &WindowContext,
) {
    let sess_idx = window
        .tabs
        .get(active)
        .map(|t| t.focused_session)
        .unwrap_or(0);
    let (remote_focused, cwd) = window
        .tabs
        .get(active)
        .and_then(|t| t.sessions.get(sess_idx))
        .map(|s| (s.kind.is_ssh(), s.cwd.clone().unwrap_or_default()))
        .unwrap_or((false, String::new()));
    // Local layers only: an SSH-focused tab scans with an empty cwd, so
    // its (remote) project layer drops out.
    let dirs = portal::agent::skill_files::SkillDirs::for_session(
        portal::agent::types::Scope::Local,
        if remote_focused { "" } else { &cwd },
        false,
    );

    let now = std::time::Instant::now();
    let stale = window
        .tabs
        .get(active)
        .map(|t| skills_cache_stale(&t.skills_cache, now))
        .unwrap_or(true);
    if stale {
        // Local fs only, and small libraries — this is the one place the
        // drawer touches skill files, throttled by the TTL cache.
        let files =
            portal::agent::skill_files::scan_dirs(&dirs, &portal::agent::store::LocalStore, None);
        if let Some(t) = window.tabs.get_mut(active) {
            t.skills_cache = Some((now, files));
        }
    }
    let skills = window
        .tabs
        .get(active)
        .and_then(|t| t.skills_cache.as_ref().map(|(_, files)| files.clone()))
        .unwrap_or_default();
    // Usage stats snapshot under a short lock (the runner thread records);
    // drawing reads only the local copy.
    let stats: Vec<portal::agent::skill_stats::SkillStat> =
        portal::agent::skill_stats::with_stats(&cx.ai_skill_stats, |s| s.stats().to_vec());
    let unix_now = portal::agent::memory::unix_now();

    egui::ScrollArea::vertical()
        .id_salt("tools_skills_list")
        .show(ui, |ui| {
            if remote_focused {
                ui.label(
                    egui::RichText::new(language.t("skills_remote_only_hint"))
                        .color(theme.fg_dim)
                        .size(tokens::FONT_SM),
                );
                ui.add_space(tokens::SPACE_SM);
            }
            if skills.is_empty() {
                ui.add_space(tokens::SPACE_2XL);
                ui.vertical_centered(|ui| {
                    let _ = icons::show(ui, Icon::FileText, IconStyle::EMPTY, theme.fg_dim);
                    ui.add_space(tokens::SPACE_MD);
                    ui.label(
                        egui::RichText::new(language.t("no_skills"))
                            .color(theme.fg_dim)
                            .size(tokens::FONT_BASE),
                    );
                    ui.add_space(tokens::SPACE_MD);
                    ui.label(
                        egui::RichText::new(language.tf(
                            "skills_empty_hint",
                            &portal::config::skills_dir().to_string_lossy(),
                        ))
                        .color(theme.fg_dim)
                        .size(tokens::FONT_SM),
                    );
                });
                return;
            }
            for skill in &skills {
                let row_h = 50.0;
                let width = ui.available_width();
                let (rect, resp) =
                    ui.allocate_exact_size(egui::vec2(width, row_h), egui::Sense::click());
                widgets::row_hover(ui, rect, resp.hovered(), theme);
                ui.painter().text(
                    egui::pos2(rect.min.x + 12.0, rect.min.y + 16.0),
                    egui::Align2::LEFT_CENTER,
                    &skill.name,
                    egui::FontId::proportional(tokens::FONT_BASE),
                    theme.fg_primary,
                );
                let stat = skill_stat_for(&stats, &skill.name);
                let description =
                    skill_desc_line(&skill.description, if stat.is_some() { 40 } else { 60 });
                if !description.is_empty() {
                    ui.painter().text(
                        egui::pos2(rect.min.x + 12.0, rect.min.y + 34.0),
                        egui::Align2::LEFT_CENTER,
                        description,
                        egui::FontId::proportional(tokens::FONT_SM),
                        theme.fg_dim,
                    );
                }
                // Source layer badge, right-aligned.
                let badge = match skill.source {
                    portal::agent::skill_files::SkillSource::Global => {
                        language.t("skill_source_global")
                    }
                    portal::agent::skill_files::SkillSource::Project => {
                        language.t("skill_source_project")
                    }
                };
                ui.painter().text(
                    egui::pos2(rect.max.x - 12.0, rect.min.y + 16.0),
                    egui::Align2::RIGHT_CENTER,
                    badge,
                    egui::FontId::proportional(tokens::FONT_SM),
                    theme.fg_dim,
                );
                // Usage line under the badge (right-aligned, second row).
                // Stale skills (SKILL_STALE_DAYS+) read in warning color —
                // a hint to prune, not an error.
                let resp = match &stat {
                    Some(s) => {
                        let line = skill_stat_line(s, unix_now, language);
                        let color =
                            if portal::agent::skill_stats::is_stale(s.last_used_at, unix_now) {
                                theme.warning
                            } else {
                                theme.fg_dim
                            };
                        ui.painter().text(
                            egui::pos2(rect.max.x - 12.0, rect.min.y + 34.0),
                            egui::Align2::RIGHT_CENTER,
                            &line,
                            egui::FontId::proportional(tokens::FONT_SM),
                            color,
                        );
                        resp.on_hover_text(format!("{}\n{}", skill.path, line))
                    }
                    None => resp.on_hover_text(&skill.path),
                };
                if resp.clicked() {
                    if let Some(t) = window.tabs.get_mut(active) {
                        t.tools_drawer_open = false;
                        if let Ok(mut st) = t.ai_chat.lock() {
                            st.input = language.tf("skills_ask_prefill", &skill.name);
                            st.open = true;
                        }
                    }
                }
            }
        });

    skills_dir_footer(ui, theme, language);
}

/// The Skills tab footer, below the list: where the global library lives and
/// one click to open it. Always visible (the empty state repeats the path in
/// its centered hint, but "where do skills go" must be answerable while the
/// list has content too). The project layer is named in the hover text, not
/// opened — it depends on the focused session's cwd and is created only when
/// the user puts files there.
fn skills_dir_footer(ui: &mut egui::Ui, theme: &ThemeColors, language: &crate::ui::Language) {
    let dir = portal::config::skills_dir();
    let full = dir.to_string_lossy().to_string();
    ui.add_space(tokens::SPACE_SM);
    ui.separator();
    ui.add_space(tokens::SPACE_XS);
    let hover = skills_dir_hover(&full, language);
    ui.horizontal(|ui| {
        let _ = icons::show(ui, Icon::FolderOpen, IconStyle::EMPTY, theme.fg_dim);
        let resp = ui
            .add(
                egui::Label::new(
                    egui::RichText::new(language.tf(
                        "skills_dir_hint",
                        &crate::ui::views::ai_drawer::shorten_path(&full, 44),
                    ))
                    .color(theme.fg_dim)
                    .size(tokens::FONT_SM),
                )
                .sense(egui::Sense::click()),
            )
            .on_hover_text(hover);
        if resp.clicked() {
            let _ = portal::opener::open_folder(&dir);
        }
    });
}

/// The footer label's hover text: the action, the full (unclipped) path, and
/// where the project layer lives. Three lines on purpose.
fn skills_dir_hover(full: &str, language: &crate::ui::Language) -> String {
    format!(
        "{}\n{}\n{}",
        language.t("skills_open_folder"),
        full,
        language.tf("skills_project_hint", ".portal/skills/"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill_named(name: &str) -> portal::agent::skill_files::SkillFile {
        portal::agent::skill_files::SkillFile {
            name: name.to_string(),
            description: String::new(),
            source: portal::agent::skill_files::SkillSource::Global,
            path: format!("/tmp/{name}.md"),
            scope: portal::agent::types::Scope::Local,
        }
    }

    #[test]
    fn skills_cache_never_scanned_is_stale() {
        assert!(skills_cache_stale(&None, std::time::Instant::now()));
    }

    #[test]
    fn skills_cache_within_ttl_is_fresh_past_ttl_is_stale() {
        let cache = Some((std::time::Instant::now(), vec![skill_named("deploy")]));
        // Within the 2 s TTL (checked immediately after the scan).
        assert!(!skills_cache_stale(&cache, std::time::Instant::now()));
        // Past it: a timestamp one hour ago.
        let old = Some((
            std::time::Instant::now() - std::time::Duration::from_secs(3600),
            Vec::new(),
        ));
        assert!(skills_cache_stale(&old, std::time::Instant::now()));
    }

    #[test]
    fn skill_desc_line_clips_on_char_boundary() {
        assert_eq!(skill_desc_line("  Ship the app  ", 60), "Ship the app");
        let long = "x".repeat(100);
        let clipped = skill_desc_line(&long, 60);
        assert!(clipped.ends_with('…'));
        assert_eq!(clipped.chars().count(), 61); // 60 + the ellipsis
                                                 // CJK truncation must not panic (byte slicing would).
        let cjk = "部".repeat(80);
        let clipped_cjk = skill_desc_line(&cjk, 60);
        assert!(clipped_cjk.ends_with('…'));
        assert_eq!(clipped_cjk.chars().count(), 61);
        assert_eq!(skill_desc_line("", 60), "");
        // Rows that carry a usage stat clip shorter so the stat never
        // collides with the description.
        assert_eq!(skill_desc_line(&"x".repeat(100), 40).chars().count(), 41);
    }

    /// `skill_stat_for` matches by the same normalized key the loader uses
    /// (case/trim-insensitive), and `skill_stat_line` renders
    /// "N uses · unused Xd" with the day count floor-divided.
    #[test]
    fn skill_stat_helpers_match_key_and_format_line() {
        let stats = vec![portal::agent::skill_stats::SkillStat {
            name: "deploy".into(),
            uses: 2,
            last_used_at: 100 * 86_400,
            last_path: "/g/deploy.md".into(),
            last_trigger: String::new(),
            last_memory_ids: Vec::new(),
        }];
        assert!(skill_stat_for(&stats, "Deploy").is_some());
        assert!(skill_stat_for(&stats, " deploy ").is_some());
        assert!(skill_stat_for(&stats, "other").is_none());
        let s = skill_stat_for(&stats, "deploy").unwrap();
        let lang = crate::ui::Language::English;
        // 0 days since last use.
        assert_eq!(
            skill_stat_line(&s, 100 * 86_400, &lang),
            "2 uses · unused 0d"
        );
        // 5.5 days floor-divides to 5.
        assert_eq!(
            skill_stat_line(&s, 100 * 86_400 + 5 * 86_400 + 43_200, &lang),
            "2 uses · unused 5d"
        );
    }

    /// The footer's hover text carries the action, the full path and the
    /// project-layer note — one line each, path unclipped.
    #[test]
    fn skills_dir_hover_names_action_path_and_project_layer() {
        let lang = crate::ui::Language::English;
        let hover = skills_dir_hover("/Users/x/Library/Application Support/portal/skills", &lang);
        let lines: Vec<&str> = hover.split('\n').collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "Click to open the folder");
        assert_eq!(
            lines[1],
            "/Users/x/Library/Application Support/portal/skills"
        );
        assert!(lines[2].contains(".portal/skills/"));
    }
}
