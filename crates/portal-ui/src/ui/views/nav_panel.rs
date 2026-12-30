//! # Navigation Panel
//!
//! Left navigation strip for switching between application views.

use eframe::egui;

use crate::ui::i18n::Language;
use crate::ui::icons::{Icon, IconStyle};
use crate::ui::theme::ThemeColors;
use crate::ui::types::dialogs::AppView;

/// Render the left navigation panel.
///
/// Returns the view that was clicked (if any).
///
/// # Arguments
///
/// * `ctx` - The egui context
/// * `current_view` - The currently active view
/// * `theme` - The theme colors
/// * `language` - The language settings
/// * `id` - Optional unique ID (for detached windows)
pub fn show_nav_panel(
    ctx: &egui::Context,
    current_view: AppView,
    theme: &ThemeColors,
    language: &Language,
    id: Option<egui::Id>,
) -> Option<AppView> {
    let nav_width = (ctx.screen_rect().width() * 0.14).clamp(150.0, 200.0);
    let mut clicked_view = None;

    let panel_id = id.unwrap_or_else(|| egui::Id::new("nav"));
    egui::SidePanel::left(panel_id)
        .exact_width(nav_width)
        .resizable(false)
        .frame(egui::Frame {
            fill: theme.bg_secondary,
            inner_margin: egui::Margin::same(0.0),
            stroke: egui::Stroke::NONE,
            ..Default::default()
        })
        .show(ctx, |ui| {
            ui.add_space(32.0);

            if nav_button(
                ui,
                Icon::Server,
                language.t("hosts"),
                current_view == AppView::Hosts,
                theme,
            ) {
                clicked_view = Some(AppView::Hosts);
            }
            if nav_button(
                ui,
                Icon::Terminal,
                language.t("terminal"),
                current_view == AppView::Terminal,
                theme,
            ) {
                clicked_view = Some(AppView::Terminal);
            }
            if nav_button(
                ui,
                Icon::FolderTree,
                language.t("sftp"),
                current_view == AppView::Sftp,
                theme,
            ) {
                clicked_view = Some(AppView::Sftp);
            }
            if nav_button(
                ui,
                Icon::KeyRound,
                language.t("keychain"),
                current_view == AppView::Keychain,
                theme,
            ) {
                clicked_view = Some(AppView::Keychain);
            }
            if nav_button(
                ui,
                Icon::History,
                language.t("connection_history"),
                current_view == AppView::History,
                theme,
            ) {
                clicked_view = Some(AppView::History);
            }
            if nav_button(
                ui,
                Icon::Zap,
                language.t("snippets"),
                current_view == AppView::Snippets,
                theme,
            ) {
                clicked_view = Some(AppView::Snippets);
            }
            if nav_button(
                ui,
                Icon::Play,
                language.t("replay"),
                current_view == AppView::Replay,
                theme,
            ) {
                clicked_view = Some(AppView::Replay);
            }

            // Settings button at bottom - fill remaining space to reach window bottom
            let available_size = ui.available_size();
            egui::Frame::none().fill(theme.bg_secondary).show(ui, |ui| {
                ui.allocate_ui_with_layout(
                    available_size,
                    egui::Layout::bottom_up(egui::Align::LEFT),
                    |ui| {
                        // Settings row: icon+label on left, version on right.
                        // Row height matches the content area's status bar
                        // ([crate::ui::tokens::STATUS_BAR_HEIGHT]) so the
                        // window's bottom edge reads as one continuous line
                        // across sidebar and content.
                        let footer_h = crate::ui::tokens::STATUS_BAR_HEIGHT;
                        let (rect, response) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), footer_h),
                            egui::Sense::click(),
                        );
                        let is_active = current_view == AppView::Settings;

                        if is_active {
                            ui.painter().rect_filled(
                                egui::Rect::from_min_size(rect.min, egui::vec2(4.0, footer_h)),
                                0.0,
                                theme.accent,
                            );
                        }
                        if response.hovered() {
                            ui.painter().rect_filled(
                                egui::Rect::from_min_size(
                                    rect.min,
                                    egui::vec2(ui.available_width(), footer_h),
                                ),
                                0.0,
                                theme.hover_bg,
                            );
                        }

                        let icon_color = if is_active {
                            theme.accent
                        } else {
                            theme.fg_dim
                        };
                        let label_color = if is_active {
                            theme.fg_primary
                        } else {
                            theme.fg_dim
                        };

                        crate::ui::icons::paint_left_centered(
                            ui.painter(),
                            egui::pos2(rect.min.x + 16.0, rect.center().y),
                            Icon::Settings,
                            IconStyle::NAV,
                            icon_color,
                        );
                        ui.painter().text(
                            egui::pos2(rect.min.x + 40.0, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            language.t("settings"),
                            egui::FontId::proportional(12.0),
                            label_color,
                        );

                        // Version on the right — its own click target: opens
                        // the GitHub release page for the running version.
                        // The row is ONE widget, so the click is routed by
                        // hit-testing the pointer position against the
                        // version sub-rect (the same pattern as the tab
                        // bar's close button) rather than overlapping
                        // widgets.
                        let version = format!("v{}", env!("CARGO_PKG_VERSION"));
                        let version_w = ui
                            .fonts(|f| {
                                f.layout_no_wrap(
                                    version.clone(),
                                    egui::FontId::proportional(10.0),
                                    theme.fg_dim,
                                )
                            })
                            .rect
                            .width();
                        let version_text_x = rect.max.x - 10.0;
                        let version_rect = egui::Rect::from_min_max(
                            egui::pos2(version_text_x - version_w - 4.0, rect.min.y),
                            egui::pos2(version_text_x + 4.0, rect.max.y),
                        );
                        let over_version = ui
                            .input(|i| i.pointer.hover_pos())
                            .is_some_and(|p| version_rect.contains(p));
                        if over_version {
                            ui.painter().rect_filled(version_rect, 0.0, theme.hover_bg);
                        }
                        ui.painter().text(
                            egui::pos2(version_text_x, rect.center().y),
                            egui::Align2::RIGHT_CENTER,
                            version,
                            egui::FontId::proportional(10.0),
                            if over_version {
                                theme.fg_primary
                            } else {
                                theme.fg_dim
                            },
                        );
                        if over_version {
                            ui.output_mut(|o| o.cursor_icon = egui::CursorIcon::PointingHand);
                            egui::containers::popup::show_tooltip_at_pointer(
                                ui.ctx(),
                                ui.layer_id(),
                                egui::Id::new("nav_release_tooltip"),
                                |ui| {
                                    ui.label(language.t("open_release_page"));
                                },
                            );
                        }

                        if response.clicked() {
                            let on_version = ui
                                .input(|i| i.pointer.interact_pos())
                                .is_some_and(|p| version_rect.contains(p));
                            if on_version {
                                let _ = portal::opener::open_url(&release_download_url());
                            } else {
                                clicked_view = Some(AppView::Settings);
                            }
                        }
                    },
                );
            });
        });

    clicked_view
}

/// URL of the GitHub release page (with the download assets) for the
/// running version — the target of the sidebar footer's version click.
pub fn release_download_url() -> String {
    format!(
        "https://github.com/Firstnsnd/portal/releases/tag/v{}",
        env!("CARGO_PKG_VERSION")
    )
}

/// Navigation button for the left panel.
fn nav_button(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    is_active: bool,
    theme: &ThemeColors,
) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 36.0), egui::Sense::click());

    // Background for active state
    if is_active {
        ui.painter().rect_filled(
            egui::Rect::from_min_size(rect.min, egui::vec2(4.0, 36.0)),
            0.0,
            theme.accent,
        );
    }

    // Hover effect
    if response.hovered() {
        ui.painter().rect_filled(
            egui::Rect::from_min_size(rect.min, egui::vec2(ui.available_width(), 36.0)),
            0.0,
            theme.hover_bg,
        );
    }

    // Icon and label
    let icon_color = if is_active {
        theme.accent
    } else {
        theme.fg_dim
    };
    let label_color = if is_active {
        theme.fg_primary
    } else {
        theme.fg_dim
    };

    crate::ui::icons::paint_left_centered(
        ui.painter(),
        egui::pos2(rect.min.x + 16.0, rect.center().y),
        icon,
        IconStyle::NAV,
        icon_color,
    );

    ui.painter().text(
        egui::pos2(rect.min.x + 40.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(12.0),
        label_color,
    );

    response.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_download_url_points_at_the_running_version_tag() {
        let url = release_download_url();
        assert_eq!(
            url,
            format!(
                "https://github.com/Firstnsnd/portal/releases/tag/v{}",
                env!("CARGO_PKG_VERSION")
            )
        );
        assert!(url.contains(env!("CARGO_PKG_VERSION")));
        assert!(url.starts_with("https://github.com/Firstnsnd/portal/releases/"));
    }
}
