//! # Snippets View
//!
//! Rendering for the command snippets management page.

use eframe::egui;

// These types are defined in pane_view.rs
use crate::ui::i18n::Language;
use crate::ui::icons::{self, Icon, IconStyle};
use crate::ui::pane::AppWindow;
use crate::ui::pane_view::{ViewActions, WindowContext};
use crate::ui::theme::ThemeColors;
use crate::ui::tokens::*;
use crate::ui::widgets;
use portal::config::Snippet;

/// Render snippets view for this window
pub fn render_snippets_view(
    window: &mut AppWindow,
    ctx: &egui::Context,
    _ui: &mut egui::Ui,
    cx: &mut WindowContext,
) -> ViewActions {
    let mut snippet_to_delete: Option<String> = None;

    // Top navigation bar
    egui::TopBottomPanel::top("snippets_nav_bar")
        .frame(egui::Frame {
            fill: cx.theme.bg_secondary,
            inner_margin: egui::Margin::symmetric(8.0, 8.0),
            stroke: egui::Stroke::NONE,
            ..Default::default()
        })
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(cx.language.t("snippets"))
                        .color(cx.theme.fg_dim)
                        .size(FONT_BASE)
                        .strong(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(widgets::text_button(
                            cx.language.t("new_snippet"),
                            cx.theme.accent,
                        ))
                        .clicked()
                    {
                        window
                            .snippet_view_state
                            .open_new(cx.language.t("snippet_default_group"));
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
                .id_salt("snippets_page_scroll")
                .show(ui, |ui| {
                    ui.add_space(SPACE_MD);

                    // Filter bar
                    ui.horizontal(|ui| {
                        widgets::style_combo_button(ui, cx.theme);

                        ui.add_space(ui.available_width() - 110.0);

                        // Collect groups
                        let mut all_groups: std::collections::BTreeSet<String> =
                            std::collections::BTreeSet::new();
                        for snippet in cx.snippets.iter() {
                            if !snippet.group.is_empty() {
                                all_groups.insert(snippet.group.clone());
                            }
                        }
                        let all_groups: Vec<String> = all_groups.into_iter().collect();

                        let group_label = if window.snippet_view_state.group_filter.is_empty() {
                            cx.language.t("snippet_group").to_string()
                        } else {
                            window.snippet_view_state.group_filter.clone()
                        };

                        egui::ComboBox::from_id_salt("snippet_group_filter")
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
                                    window.snippet_view_state.group_filter.is_empty(),
                                )
                                .clicked()
                                {
                                    window.snippet_view_state.group_filter.clear();
                                    ui.close_menu();
                                }
                                for group in &all_groups {
                                    if widgets::dropdown_item(
                                        ui,
                                        cx.theme,
                                        group.clone(),
                                        window.snippet_view_state.group_filter == *group,
                                    )
                                    .clicked()
                                    {
                                        window.snippet_view_state.group_filter = group.clone();
                                        ui.close_menu();
                                    }
                                }
                            });

                        ui.add_space(SPACE_SM);

                        if !window.snippet_view_state.group_filter.is_empty()
                            && ui
                                .add(widgets::text_button(
                                    cx.language.t("clear_history"),
                                    cx.theme.accent,
                                ))
                                .clicked()
                        {
                            window.snippet_view_state.group_filter.clear();
                        }
                    });

                    ui.add_space(SPACE_MD);

                    // Filter snippets — borrow, don't clone: deep-cloning
                    // every snippet per frame was pure per-frame allocation
                    // cost, and the rows below only read fields.
                    let filtered_snippets: Vec<&Snippet> = cx
                        .snippets
                        .iter()
                        .filter(|s| {
                            if window.snippet_view_state.group_filter.is_empty() {
                                return true;
                            }
                            s.group == window.snippet_view_state.group_filter
                        })
                        .collect();

                    if filtered_snippets.is_empty() {
                        ui.add_space(SPACE_2XL);
                        ui.vertical_centered(|ui| {
                            let _ = icons::show(ui, Icon::Zap, IconStyle::EMPTY, cx.theme.fg_dim);
                            ui.add_space(SPACE_MD);
                            ui.label(
                                egui::RichText::new(cx.language.t("no_snippets"))
                                    .color(cx.theme.fg_dim)
                                    .size(FONT_BASE),
                            );
                        });
                    } else {
                        // Group snippets (borrowed keys — no per-frame group
                        // name clone per snippet)
                        let mut groups: std::collections::BTreeMap<&str, Vec<&Snippet>> =
                            std::collections::BTreeMap::new();
                        for snippet in filtered_snippets {
                            groups
                                .entry(snippet.group.as_str())
                                .or_default()
                                .push(snippet);
                        }

                        for (group_name, snippets_in_group) in &groups {
                            ui.horizontal(|ui| {
                                ui.add_space(24.0);
                                ui.label(
                                    egui::RichText::new(group_name.to_uppercase())
                                        .color(cx.theme.fg_dim)
                                        .size(10.0)
                                        .strong(),
                                );
                            });
                            ui.add_space(4.0);

                            for snippet in snippets_in_group {
                                let row_h = 58.0;
                                let width = ui.available_width();
                                let (rect, resp): (egui::Rect, egui::Response) = ui
                                    .allocate_exact_size(
                                        egui::vec2(width, row_h),
                                        egui::Sense::click(),
                                    );
                                let hovered = resp.hovered();

                                widgets::row_hover(ui, rect, hovered, cx.theme);

                                icons::paint_left_centered(
                                    ui.painter(),
                                    egui::pos2(rect.min.x + 24.0, rect.min.y + 18.0),
                                    Icon::Zap,
                                    IconStyle::ROW,
                                    cx.theme.accent,
                                );
                                ui.painter().text(
                                    egui::pos2(rect.min.x + 46.0, rect.min.y + 18.0),
                                    egui::Align2::LEFT_CENTER,
                                    &snippet.name,
                                    egui::FontId::proportional(13.0),
                                    cx.theme.fg_primary,
                                );

                                let preview = if snippet.command.len() > 60 {
                                    format!("{}...", &snippet.command[..60])
                                } else {
                                    snippet.command.clone()
                                };
                                let preview = preview.replace('\n', " \\ ");
                                ui.painter().text(
                                    egui::pos2(rect.min.x + 46.0, rect.min.y + 34.0),
                                    egui::Align2::LEFT_CENTER,
                                    &preview,
                                    egui::FontId::monospace(10.0),
                                    cx.theme.fg_dim,
                                );

                                let visible_right = ui.clip_rect().max.x;
                                let pointer_pos = ui.ctx().input(|i| i.pointer.hover_pos());

                                if hovered {
                                    let btn_rect = egui::Rect::from_center_size(
                                        egui::pos2(visible_right - 40.0, rect.min.y + 26.0),
                                        egui::vec2(56.0, 22.0),
                                    );
                                    let over_btn =
                                        pointer_pos.is_some_and(|p| btn_rect.contains(p));
                                    let btn_bg = if over_btn {
                                        cx.theme.accent
                                    } else {
                                        cx.theme.bg_elevated
                                    };
                                    let btn_text_color = if over_btn {
                                        cx.theme.bg_primary
                                    } else {
                                        cx.theme.accent
                                    };
                                    ui.painter().rect(
                                        btn_rect,
                                        4.0,
                                        btn_bg,
                                        egui::Stroke::new(1.0, cx.theme.accent),
                                    );
                                    ui.painter().text(
                                        btn_rect.center(),
                                        egui::Align2::CENTER_CENTER,
                                        cx.language.t("edit_file"),
                                        egui::FontId::proportional(11.0),
                                        btn_text_color,
                                    );

                                    if over_btn && resp.clicked() {
                                        window.snippet_view_state.open_edit(
                                            snippet.id.clone(),
                                            &snippet.name,
                                            &snippet.command,
                                            &snippet.group,
                                            &snippet.description,
                                        );
                                    }
                                }
                            }
                            ui.add_space(12.0);
                        }
                    }
                    ui.add_space(40.0);
                });
        });

    // Delete confirmation dialog
    if let Some(delete_id) = &window.snippet_view_state.confirm_delete.clone() {
        let snippet_name = cx
            .snippets
            .iter()
            .find(|s| s.id == *delete_id)
            .map(|s| s.name.clone())
            .unwrap_or_default();
        let mut open = true;
        widgets::modal_overlay(
            ctx,
            egui::Id::new("modal_overlay").with("delete_snippet"),
            cx.theme,
        );
        egui::Window::new(cx.language.t("delete"))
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
                    ui.add_space(SPACE_XS);
                    ui.label(
                        egui::RichText::new(cx.language.t("delete"))
                            .size(15.0)
                            .color(cx.theme.fg_primary)
                            .strong(),
                    );
                });
                ui.add_space(10.0);
                ui.label(
                    egui::RichText::new(cx.language.tf("delete_confirm", &snippet_name))
                        .color(cx.theme.fg_primary)
                        .size(FONT_BASE),
                );
                ui.add_space(SPACE_XS);
                ui.label(
                    egui::RichText::new(cx.language.t("confirm_delete"))
                        .color(cx.theme.fg_dim)
                        .size(FONT_SM),
                );
                ui.add_space(SPACE_LG);

                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(widgets::danger_button(cx.language.t("delete"), cx.theme))
                            .clicked()
                        {
                            snippet_to_delete = Some(delete_id.clone());
                        }
                        if ui
                            .add(widgets::secondary_button(cx.language.t("cancel"), cx.theme))
                            .clicked()
                        {
                            window.snippet_view_state.confirm_delete = None;
                        }
                    });
                });
            });

        if !open {
            window.snippet_view_state.confirm_delete = None;
        }
    }

    // Apply delete action
    if let Some(id) = snippet_to_delete {
        cx.snippets.retain(|s| s.id != id);
        window.snippet_view_state.confirm_delete = None;
        // Persist immediately, mirroring the drawer save path.
        portal::config::save_snippets(&portal::config::snippets_file_path(), cx.snippets);
    }

    ViewActions::default()
}

/// Render the add/edit snippet drawer (shadcn/ui style)
pub fn render_snippet_drawer(window: &mut AppWindow, ctx: &egui::Context, cx: &mut WindowContext) {
    use uuid::Uuid;

    if !window.snippet_view_state.open {
        return;
    }

    let is_editing = window.snippet_view_state.editing.is_some();

    egui::SidePanel::right("snippet_drawer")
        .default_width(widgets::DRAWER_WIDTH)
        .frame(widgets::flat_drawer_frame(cx.theme.bg_elevated))
        .show(ctx, |ui| {
            widgets::drawer_seam(ui, cx.theme);
            // Header
            if widgets::drawer_header(
                ui,
                cx.theme,
                "snippet_drawer_header",
                if is_editing {
                    cx.language.t("edit_snippet")
                } else {
                    cx.language.t("new_snippet")
                },
                |ui, theme| {
                    // Delete button (edit mode only)
                    if is_editing
                        && widgets::icon_button(
                            ui,
                            theme,
                            Icon::Trash2,
                            IconStyle::INLINE,
                            theme.fg_dim,
                            Some(theme.red),
                        )
                        .on_hover_text(cx.language.t("delete"))
                        .clicked()
                    {
                        window.snippet_view_state.confirm_delete =
                            window.snippet_view_state.editing.clone();
                        window.snippet_view_state.open = false;
                    }
                },
            ) {
                window.snippet_view_state.open = false;
                window.snippet_view_state.editing = None;
            }

            // Divider
            ui.add_space(16.0);
            ui.add(egui::Separator::default().spacing(0.0));
            ui.add_space(24.0);

            // Content. The height is capped so the fixed footer (Save/Cancel)
            // always stays visible — an unbounded ScrollArea would take all
            // remaining height and push the buttons below the panel edge.
            egui::ScrollArea::vertical()
                .id_salt("snippet_drawer_scroll")
                .auto_shrink([false, false])
                .max_height((ui.available_height() - widgets::DRAWER_FOOTER_H).max(80.0))
                .show(ui, |ui| {
                    egui::Frame::none()
                        .inner_margin(egui::Margin::symmetric(widgets::FORM_LEFT_MARGIN, 0.0))
                        .show(ui, |ui| {
                            // Name + Group in same row
                            let state = &mut window.snippet_view_state;
                            widgets::form_field_2col(
                                ui,
                                cx.language.t("name"),
                                true,
                                &mut state.new_name,
                                cx.language.t("snippet_name_hint"),
                                170.0,
                                cx.language.t("group"),
                                false,
                                &mut state.new_group,
                                cx.language.t("snippet_default_group"),
                                120.0,
                                cx.theme,
                            );
                            ui.add_space(widgets::SPACING_FIELD);

                            // Command (required) - multiline
                            widgets::form_field_textarea(
                                ui,
                                cx.language.t("command"),
                                true,
                                &mut window.snippet_view_state.new_command,
                                cx.language.t("command_hint"),
                                80.0,
                                cx.theme,
                            );
                            ui.add_space(widgets::SPACING_FIELD);

                            // Description (optional) — also shown to the AI
                            // in the Skills prompt block.
                            widgets::form_field_textarea(
                                ui,
                                cx.language.t("snippet_description"),
                                false,
                                &mut window.snippet_view_state.new_description,
                                cx.language.t("snippet_description_hint"),
                                56.0,
                                cx.theme,
                            );

                            // Error message (missing required fields)
                            if !window.snippet_view_state.error.is_empty() {
                                ui.add_space(widgets::SPACING_FIELD);
                                ui.horizontal(|ui| {
                                    let _ = icons::show(
                                        ui,
                                        Icon::TriangleAlert,
                                        IconStyle::INLINE,
                                        cx.theme.red,
                                    );
                                    ui.add_space(4.0);
                                    ui.label(
                                        egui::RichText::new(&window.snippet_view_state.error)
                                            .color(cx.theme.red)
                                            .size(12.0),
                                    );
                                });
                            }
                        });
                });

            // Footer (fixed at bottom)
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.add_space(widgets::FORM_LEFT_MARGIN);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(16.0);
                    // Always route a Save click into the handler so a submit
                    // with missing required fields can be surfaced as a toast —
                    // a `can_save`-guarded click silently swallowed the feedback.
                    if ui
                        .add(widgets::primary_button(cx.language.t("save"), cx.theme))
                        .clicked()
                    {
                        // Required-field validation (name + command are both
                        // marked required in the form).
                        let mut missing: Vec<&'static str> = Vec::new();
                        if window.snippet_view_state.new_name.trim().is_empty() {
                            missing.push(cx.language.t("name"));
                        }
                        if window.snippet_view_state.new_command.trim().is_empty() {
                            missing.push(cx.language.t("command"));
                        }
                        if !missing.is_empty() {
                            let msg = cx.language.tf("required_fields_error", &missing.join(", "));
                            window.snippet_view_state.error = msg.clone();
                            window
                                .notifications
                                .push(portal::ssh::AppNotification::warning(msg));
                            // Skip the save below.
                        } else {
                            let group = if window.snippet_view_state.new_group.trim().is_empty() {
                                cx.language.t("snippet_default_group").to_string()
                            } else {
                                window.snippet_view_state.new_group.trim().to_string()
                            };

                            if let Some(edit_id) = &window.snippet_view_state.editing {
                                if let Some(snippet) =
                                    cx.snippets.iter_mut().find(|s| s.id == *edit_id)
                                {
                                    snippet.name =
                                        window.snippet_view_state.new_name.trim().to_string();
                                    snippet.command = window.snippet_view_state.new_command.clone();
                                    snippet.group = group;
                                    snippet.description = window
                                        .snippet_view_state
                                        .new_description
                                        .trim()
                                        .to_string();
                                }
                            } else {
                                let snippet = Snippet {
                                    id: Uuid::new_v4().to_string(),
                                    name: window.snippet_view_state.new_name.trim().to_string(),
                                    command: window.snippet_view_state.new_command.clone(),
                                    group,
                                    description: window
                                        .snippet_view_state
                                        .new_description
                                        .trim()
                                        .to_string(),
                                };
                                cx.snippets.push(snippet);
                            }
                            // Persist immediately: the drawer did not previously
                            // signal the top level to save, so edited/added snippets
                            // lived only in memory and were lost on the next process
                            // restart (e.g. after an in-place upgrade).
                            portal::config::save_snippets(
                                &portal::config::snippets_file_path(),
                                cx.snippets,
                            );
                            window.snippet_view_state.open = false;
                            window.snippet_view_state.editing = None;
                        }
                    }
                    ui.add_space(8.0);
                    if ui
                        .add(widgets::secondary_button(cx.language.t("cancel"), cx.theme))
                        .clicked()
                    {
                        window.snippet_view_state.open = false;
                        window.snippet_view_state.editing = None;
                    }
                });
            });
            // Minimum distance between the footer buttons and the panel edge.
            ui.add_space(12.0);
        });
}

/// Render the terminal snippet drawer — a quick-access snippet list bound to the active tab.
/// Clicking a snippet hands the whole snippet to the caller: the tools
/// drawer types non-parameterized commands directly and opens the
/// fill-params modal for `{{placeholder}}` ones.
pub fn render_snippet_list(
    ui: &mut egui::Ui,
    snippets: &[Snippet],
    theme: &ThemeColors,
    language: &Language,
    mut on_select: impl FnMut(&Snippet),
) {
    egui::ScrollArea::vertical()
        .id_salt("tools_snippet_list")
        .show(ui, |ui| {
            if snippets.is_empty() {
                ui.add_space(SPACE_2XL);
                ui.vertical_centered(|ui| {
                    let _ = icons::show(ui, Icon::Zap, IconStyle::EMPTY, theme.fg_dim);
                    ui.add_space(SPACE_MD);
                    ui.label(
                        egui::RichText::new(language.t("no_snippets"))
                            .color(theme.fg_dim)
                            .size(FONT_BASE),
                    );
                });
            } else {
                let mut groups: std::collections::BTreeMap<String, Vec<&Snippet>> =
                    std::collections::BTreeMap::new();
                for snippet in snippets.iter() {
                    groups
                        .entry(snippet.group.clone())
                        .or_default()
                        .push(snippet);
                }
                for (group_name, snippets_in_group) in &groups {
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new(group_name.to_uppercase())
                                .color(theme.fg_dim)
                                .size(10.0)
                                .strong(),
                        );
                    });
                    ui.add_space(4.0);
                    for snippet in snippets_in_group {
                        let row_h = 50.0;
                        let width = ui.available_width();
                        let (rect, resp) =
                            ui.allocate_exact_size(egui::vec2(width, row_h), egui::Sense::click());
                        widgets::row_hover(ui, rect, resp.hovered(), theme);
                        ui.painter().text(
                            egui::pos2(rect.min.x + 12.0, rect.min.y + 16.0),
                            egui::Align2::LEFT_CENTER,
                            &snippet.name,
                            egui::FontId::proportional(13.0),
                            theme.fg_primary,
                        );
                        let preview = if snippet.command.len() > 50 {
                            format!("{}...", &snippet.command[..50])
                        } else {
                            snippet.command.clone()
                        };
                        let preview = preview.replace('\n', " \\ ");
                        ui.painter().text(
                            egui::pos2(rect.min.x + 12.0, rect.min.y + 34.0),
                            egui::Align2::LEFT_CENTER,
                            &preview,
                            egui::FontId::monospace(10.0),
                            theme.fg_dim,
                        );
                        if resp.clicked() {
                            on_select(snippet);
                        }
                    }
                    ui.add_space(8.0);
                }
            }
            ui.add_space(40.0);
        });
}

/// Pair the edited form values up for expansion: trimmed names, values as
/// typed (empty allowed — `expand` reports missing values itself).
fn collect_params(pairs: &[(String, String)]) -> std::collections::BTreeMap<String, String> {
    pairs.iter().cloned().collect()
}

/// Render the fill-params modal for a snippet with `{{placeholder}}`s.
/// Guarded ONLY by `pending_run` — deliberately not tied to the tools
/// drawer or any view, so closing the drawer mid-fill keeps the modal up.
/// On Run the command is resolved against the live snippet list and the
/// expanded result is typed into the active tab through `pending_snippet`
/// (the pre-existing consumption path).
pub fn render_snippet_run_modal(
    window: &mut AppWindow,
    ctx: &egui::Context,
    cx: &mut WindowContext,
) {
    let Some(run) = window.snippet_view_state.pending_run.clone() else {
        return;
    };
    let count = run.param_values.len();

    widgets::modal_overlay(
        ctx,
        egui::Id::new("modal_overlay").with("run_snippet"),
        cx.theme,
    );
    let mut cancelled = false;
    let mut open = true;
    egui::Window::new(cx.language.t("run_snippet"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .fixed_size([360.0, 0.0])
        .title_bar(false)
        .frame(widgets::dialog_frame(cx.theme))
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                let _ = icons::show(ui, Icon::Zap, IconStyle::DIALOG, cx.theme.accent);
                ui.add_space(SPACE_XS);
                ui.label(
                    egui::RichText::new(cx.language.t("run_snippet"))
                        .size(15.0)
                        .color(cx.theme.fg_primary)
                        .strong(),
                );
            });
            ui.add_space(10.0);
            ui.label(
                egui::RichText::new(&run.name)
                    .color(cx.theme.fg_primary)
                    .size(FONT_BASE),
            );
            ui.label(
                egui::RichText::new(cx.language.tf("snippet_params_needed", &count.to_string()))
                    .color(cx.theme.fg_dim)
                    .size(FONT_SM),
            );
            ui.add_space(SPACE_SM);

            for i in 0..count {
                if let Some(state) = window.snippet_view_state.pending_run.as_mut() {
                    if let Some((name, value)) = state.param_values.get_mut(i) {
                        ui.label(
                            egui::RichText::new(name.as_str())
                                .color(cx.theme.fg_primary)
                                .size(FONT_SM)
                                .strong(),
                        );
                        egui::TextEdit::singleline(value)
                            .id_salt(format!("snippet_run_param_{}_{}", state.snippet_id, i))
                            .desired_width(ui.available_width())
                            .font(egui::TextStyle::Monospace)
                            .show(ui);
                    }
                }
                ui.add_space(SPACE_SM);
            }

            // Inline error (failed resolution — stale/unknown skill name).
            let error = window
                .snippet_view_state
                .pending_run
                .as_ref()
                .map(|r| r.error.clone())
                .unwrap_or_default();
            if !error.is_empty() {
                ui.horizontal(|ui| {
                    let _ = icons::show(ui, Icon::TriangleAlert, IconStyle::INLINE, cx.theme.red);
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(error).color(cx.theme.red).size(12.0));
                });
                ui.add_space(SPACE_SM);
            }

            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(widgets::primary_button(cx.language.t("run"), cx.theme))
                        .clicked()
                    {
                        let pairs = window
                            .snippet_view_state
                            .pending_run
                            .as_ref()
                            .map(|r| r.param_values.clone())
                            .unwrap_or_default();
                        let params = collect_params(&pairs);
                        match portal::config::resolve_snippet_command(
                            cx.snippets,
                            &run.name,
                            &params,
                        ) {
                            Ok(expanded) => {
                                let active = window.active_tab;
                                if let Some(tab) = window.tabs.get_mut(active) {
                                    tab.pending_snippet = Some(expanded);
                                }
                                window.snippet_view_state.pending_run = None;
                            }
                            Err(e) => {
                                if let Some(state) = window.snippet_view_state.pending_run.as_mut()
                                {
                                    state.error = e;
                                }
                            }
                        }
                    }
                    if ui
                        .add(widgets::secondary_button(cx.language.t("cancel"), cx.theme))
                        .clicked()
                    {
                        cancelled = true;
                    }
                });
            });
        });

    if !open || cancelled {
        window.snippet_view_state.pending_run = None;
    }
}

#[cfg(test)]
mod run_modal_tests {
    use super::*;

    #[test]
    fn collect_params_pairs_into_map() {
        let pairs = vec![
            ("host".to_string(), "web-01".to_string()),
            ("tag".to_string(), "v2".to_string()),
        ];
        let params = collect_params(&pairs);
        assert_eq!(params.get("host").map(String::as_str), Some("web-01"));
        assert_eq!(params.get("tag").map(String::as_str), Some("v2"));
        assert_eq!(params.len(), 2);
    }

    #[test]
    fn collect_params_last_value_wins() {
        let pairs = vec![
            ("host".to_string(), "a".to_string()),
            ("host".to_string(), "b".to_string()),
        ];
        let params = collect_params(&pairs);
        assert_eq!(params.get("host").map(String::as_str), Some("b"));
    }
}
