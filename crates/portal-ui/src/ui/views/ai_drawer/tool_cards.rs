//! Tool-invocation rendering: the single non-file tool card and the grouped
//! file-operation run (one bubble for a run of consecutive file tools, rows
//! clickable into the diff viewer).

use eframe::egui;

use crate::ui::state::ai_chat::{DiffViewerFile, DiffViewerState};
use crate::ui::tokens as tk;
use portal::agent::memory::SecretCategory;
use portal::agent::types::{Scope, ToolCard, ToolStatus};

use super::shared::{bubble_frame, shorten_path, BUBBLE_GAP, PAD};

/// The i18n key for a scanned secret category (the badge's hover text names
/// what tripped the scan, localized).
fn secret_category_key(warning: SecretCategory) -> &'static str {
    match warning {
        SecretCategory::PrivateKey => "ai_secret_private_key",
        SecretCategory::ApiToken => "ai_secret_api_token",
        SecretCategory::Password => "ai_secret_password",
        SecretCategory::UrlCredentials => "ai_secret_url_credentials",
        SecretCategory::Jwt => "ai_secret_jwt",
        SecretCategory::BearerToken => "ai_secret_bearer_token",
        SecretCategory::LongHex => "ai_secret_long_hex",
        SecretCategory::EnvVar => "ai_secret_env_var",
    }
}

/// The ⚠ badge for a tool card whose result tripped the warn-only secret
/// scan. Warning color on purpose (never red / Error styling): the result
/// still reached the model unredacted — this marks the risk, it does not
/// claim a failure.
pub(super) fn secret_warning_badge(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    warning: SecretCategory,
) {
    ui.label(
        egui::RichText::new("⚠")
            .color(theme.warning)
            .size(tk::FONT_XS),
    )
    .on_hover_text(lang.tf("ai_secret_warn", lang.t(secret_category_key(warning))));
}

/// One tool invocation card: tool name + scope badge + target path + status
/// chip. Only non-file tools route here (session tools, `run_command`);
/// file operations are grouped by [`draw_file_change_group`]. Returns the
/// card's rect (tests compare layouts through it).
pub(super) fn draw_tool_card(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    card: &ToolCard,
) -> egui::Rect {
    // Session tools carry no filesystem scope — no badge for them.
    let scope_label = card.scope.map(|s| match s {
        Scope::Local => lang.t("ai_scope_local"),
        Scope::Remote => lang.t("ai_scope_remote"),
    });
    let scope_color = card.scope.map(|s| match s {
        Scope::Local => theme.accent,
        Scope::Remote => theme.warning,
    });
    let (status_text, status_color) = match &card.status {
        ToolStatus::Ok => (lang.t("ai_status_ok"), theme.green),
        ToolStatus::Applied => (lang.t("ai_status_applied"), theme.green),
        ToolStatus::Rejected => (lang.t("ai_status_rejected"), theme.warning),
        ToolStatus::Error(_) => (lang.t("ai_status_error"), theme.red),
    };

    ui.add_space(2.0);
    // Tool cards are just another content kind in the transcript's single
    // bubble style: same chrome (`bubble_frame`), same left alignment and PAD
    // inset as assistant replies — only the content differs. The frame's
    // content Ui inherits the surrounding layout, so the bubble is wrapped in
    // a top-down child (like `draw_bubble` does) or its rows would flow
    // sideways; the card keeps its full-width footprint for the right-aligned
    // status chip.
    let card_resp = ui
        .allocate_ui_with_layout(
            egui::vec2(ui.available_width(), 0.0),
            egui::Layout::left_to_right(egui::Align::Min),
            |ui| {
                ui.add_space(PAD);
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width() - PAD, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_min_width(ui.available_width());
                        bubble_frame(theme.bg_secondary).show(ui, |ui| {
                            ui.set_max_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(&card.name)
                                        .color(theme.fg_primary)
                                        .size(tk::FONT_SM)
                                        .monospace()
                                        .strong(),
                                );
                                if let (Some(label), Some(color)) = (scope_label, scope_color) {
                                    ui.label(
                                        egui::RichText::new(label).color(color).size(tk::FONT_XS),
                                    );
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(format!("● {}", status_text))
                                                .color(status_color)
                                                .size(tk::FONT_XS),
                                        );
                                        if let Some(w) = card.warning {
                                            secret_warning_badge(ui, theme, lang, w);
                                        }
                                    },
                                );
                            });
                            if !card.path.is_empty() {
                                ui.label(
                                    egui::RichText::new(shorten_path(&card.path, 64))
                                        .color(theme.fg_dim)
                                        .size(tk::FONT_XS)
                                        .monospace(),
                                );
                            }
                            if let Some(err) = card.status.error_text() {
                                ui.label(
                                    egui::RichText::new(err.as_str())
                                        .color(theme.red)
                                        .size(tk::FONT_XS),
                                );
                            }
                        })
                    },
                )
                .inner
            },
        )
        .inner;
    ui.add_space(BUBBLE_GAP);
    card_resp.response.rect
}

/// One bubble for a RUN of consecutive file operations (reads, listings and
/// writes alike): a header (the tool names + combined change stats, omitted
/// when nothing changed), one row per file op (path, per-file stats for
/// writes, status chip), and — when the run changed anything — an entry
/// button into the full-diff viewer. Rows with a diff open the viewer
/// preselected; read rows are inert. Returns the bubble rect for layout
/// tests.
pub(super) fn draw_file_change_group(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    cards: &[&ToolCard],
    diff_open: &mut Option<DiffViewerState>,
) -> egui::Rect {
    // Reads and listings carry no diff and contribute neither stats nor a
    // viewer entry; the combined stats summarize the change set only.
    let mut total_added = 0u64;
    let mut total_removed = 0u64;
    let mut any_diff = false;
    let mut names: Vec<&str> = Vec::new();
    for c in cards {
        if let Some(d) = &c.diff {
            any_diff = true;
            total_added += d.added as u64;
            total_removed += d.removed as u64;
        }
        if !names.contains(&c.name.as_str()) {
            names.push(&c.name);
        }
    }
    let header = names.join(", ");

    ui.add_space(2.0);
    let group_resp = ui
        .allocate_ui_with_layout(
            egui::vec2(ui.available_width(), 0.0),
            egui::Layout::left_to_right(egui::Align::Min),
            |ui| {
                ui.add_space(PAD);
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width() - PAD, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_min_width(ui.available_width());
                        bubble_frame(theme.bg_secondary).show(ui, |ui| {
                            ui.set_max_width(ui.available_width());
                            // Header: the tools involved + the change-set size
                            // (no size line when the run only read).
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(header.as_str())
                                        .color(theme.fg_primary)
                                        .size(tk::FONT_SM)
                                        .monospace()
                                        .strong(),
                                );
                                if any_diff {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "+{} −{}",
                                                    total_added, total_removed
                                                ))
                                                .color(theme.fg_dim)
                                                .size(tk::FONT_XS)
                                                .monospace(),
                                            );
                                        },
                                    );
                                }
                            });
                            // One row per file op; rows with a diff are
                            // clickable into the viewer, read rows are inert.
                            for (idx, card) in cards.iter().enumerate() {
                                let (status_text, status_color) = match &card.status {
                                    ToolStatus::Ok => (lang.t("ai_status_ok"), theme.green),
                                    ToolStatus::Applied => {
                                        (lang.t("ai_status_applied"), theme.green)
                                    }
                                    ToolStatus::Rejected => {
                                        (lang.t("ai_status_rejected"), theme.warning)
                                    }
                                    ToolStatus::Error(_) => (lang.t("ai_status_error"), theme.red),
                                };
                                let row_rect = ui
                                    .horizontal(|ui| {
                                        if let Some(s) = card.scope {
                                            let (label, color) = match s {
                                                Scope::Local => {
                                                    (lang.t("ai_scope_local"), theme.accent)
                                                }
                                                Scope::Remote => {
                                                    (lang.t("ai_scope_remote"), theme.warning)
                                                }
                                            };
                                            ui.label(
                                                egui::RichText::new(label)
                                                    .color(color)
                                                    .size(tk::FONT_XS),
                                            );
                                        }
                                        ui.label(
                                            egui::RichText::new(shorten_path(&card.path, 44))
                                                .color(theme.fg_primary)
                                                .size(tk::FONT_XS)
                                                .monospace(),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    egui::RichText::new(format!(
                                                        "● {}",
                                                        status_text
                                                    ))
                                                    .color(status_color)
                                                    .size(tk::FONT_XS),
                                                );
                                                if let Some(w) = card.warning {
                                                    secret_warning_badge(ui, theme, lang, w);
                                                }
                                                if let Some(d) = &card.diff {
                                                    ui.label(
                                                        egui::RichText::new(format!(
                                                            "+{} −{}",
                                                            d.added, d.removed
                                                        ))
                                                        .color(theme.fg_dim)
                                                        .size(tk::FONT_XS)
                                                        .monospace(),
                                                    );
                                                }
                                            },
                                        );
                                    })
                                    .response
                                    .rect;
                                // Rows without a diff (reads, listings) have
                                // nothing to open — no click sense at all.
                                if card.diff.is_some() {
                                    let row = ui.interact(
                                        row_rect,
                                        ui.id().with(("file_change_row", idx)),
                                        egui::Sense::click(),
                                    );
                                    if row.clicked() {
                                        if let Some(state) = file_change_group_state(cards, idx) {
                                            *diff_open = Some(state);
                                        }
                                    }
                                }
                            }
                            // Footer: entry into the floating viewer for the
                            // whole change set (stats already shown per row).
                            // A run that only read has no change set — no
                            // entry point at all.
                            if any_diff {
                                ui.horizontal(|ui| {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .add(crate::ui::widgets::text_button(
                                                    lang.t("ai_diff_open"),
                                                    theme.fg_dim,
                                                ))
                                                .clicked()
                                            {
                                                if let Some(state) =
                                                    file_change_group_state(cards, 0)
                                                {
                                                    *diff_open = Some(state);
                                                }
                                            }
                                        },
                                    );
                                });
                            }
                        })
                    },
                )
                .inner
            },
        )
        .inner;
    ui.add_space(BUBBLE_GAP);
    group_resp.response.rect
}

/// The viewer state for a file-operation run: every diff-carrying card's
/// diff (reads and listings contribute nothing), with `selected` — an index
/// into the RUN's cards — picking the file the viewer shows first. `None`
/// when `selected` (or the whole run) has no diff, i.e. there is nothing to
/// open. Historical (already decided) changes never link to an approval.
fn file_change_group_state(cards: &[&ToolCard], selected: usize) -> Option<DiffViewerState> {
    let mut files = Vec::new();
    let mut selected_in_viewer = None;
    for (i, c) in cards.iter().enumerate() {
        if let Some(d) = &c.diff {
            if i == selected {
                selected_in_viewer = Some(files.len());
            }
            files.push(DiffViewerFile {
                path: c.path.clone(),
                diff: std::sync::Arc::new(d.clone()),
            });
        }
    }
    selected_in_viewer.map(|selected| DiffViewerState {
        files,
        selected,
        pending_call_id: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::views::ai_drawer::modals::{render_diff_lines, APPROVAL_DIFF_MAX};
    use crate::ui::views::ai_drawer::test_support::*;
    use crate::ui::views::ai_drawer::transcript::{draw_bubble, draw_transcript};
    use eframe::egui;
    use portal::agent::types::{AgentRunHandle, TranscriptEntry};
    use std::sync::{Arc, Mutex};

    /// A write run shows ONLY compact rows — the diff itself opens in the
    /// floating viewer. Even a 600-line diff must not change the bubble's
    /// height (the old inline box added a 220px scroll area); this pins the
    /// "stats only" contract by comparing equal-chrome groups.
    #[test]
    fn tool_card_with_huge_diff_stays_stats_only() {
        let card = |path: &str, diff: portal::agent::diff::DiffView| ToolCard {
            name: "edit_file".into(),
            scope: Some(portal::agent::types::Scope::Local),
            path: path.into(),
            status: portal::agent::types::ToolStatus::Applied,
            diff: Some(diff),
            warning: None,
        };
        let height_of = |cards: Vec<ToolCard>| {
            let ctx = egui::Context::default();
            let mut h = 0.0f32;
            let _ = ctx.run(raw_input(), |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        let refs: Vec<&ToolCard> = cards.iter().collect();
                        h = draw_file_change_group(
                            ui,
                            &theme(),
                            crate::ui::Language::English,
                            &refs,
                            &mut None,
                        )
                        .height();
                    });
            });
            h
        };
        let big_before: String = (0..600).map(|i| format!("line {i}\n")).collect();
        let big_after: String = (0..600).map(|i| format!("line {i} changed\n")).collect();
        let tiny_before = "a\n";
        let tiny_after = "b\n";
        let with_huge = height_of(vec![card(
            "/tmp/a.conf",
            portal::agent::diff::diff_lines(&big_before, &big_after),
        )]);
        let with_tiny = height_of(vec![card(
            "/tmp/a.conf",
            portal::agent::diff::diff_lines(tiny_before, tiny_after),
        )]);
        let delta = (with_huge - with_tiny).abs();
        assert!(
            delta < 1.0,
            "a 600-line diff changed the bubble height by {delta}px — an inline diff box leaked back in"
        );
    }

    /// The "Open full diff" footer button (bottom-right of the group bubble)
    /// feeds the viewer with the WHOLE run and NO approval link.
    #[test]
    fn tool_card_open_button_feeds_the_diff_viewer() {
        let before: String = (0..300).map(|i| format!("line {i}\n")).collect();
        let after: String = (0..300).map(|i| format!("line {i} changed\n")).collect();
        let mk = |path: &str| ToolCard {
            name: "write_file".into(),
            scope: Some(portal::agent::types::Scope::Local),
            path: path.into(),
            status: portal::agent::types::ToolStatus::Applied,
            diff: Some(portal::agent::diff::diff_lines(&before, &after)),
            warning: None,
        };
        let out = click_group_at(vec![mk("/tmp/a.conf"), mk("/tmp/b.conf")], |r| {
            egui::pos2(r.right() - 25.0, r.bottom() - 18.0)
        });
        let v = out.expect("clicking the open button must set the viewer state");
        assert_eq!(
            v.files.len(),
            2,
            "the viewer must carry every file of the run"
        );
        assert_eq!(v.files[0].path, "/tmp/a.conf");
        assert!(v.files[0].diff.lines.len() > 100);
        assert_eq!(v.selected, 0);
        assert!(
            v.pending_call_id.is_none(),
            "a browsed (historical) diff must not link to an approval"
        );
    }

    /// Two write-run bubbles in one transcript must not collide on widget
    /// ids. Every sibling bubble Ui shares the same stable id (egui hands
    /// unsalted children `parent.with("child")`; only the unique_id counter
    /// differs), so ids derived from `ui.id()` alone are identical across
    /// bubbles — the rows of both runs minted the same
    /// `("file_change_row", idx)` and egui painted "Second use of widget ID"
    /// over the card. draw_transcript now namespaces each run with its entry
    /// index; this pins that.
    #[test]
    fn two_file_change_bubbles_do_not_clash_on_widget_ids() {
        let before: String = (0..30).map(|i| format!("line {i}\n")).collect();
        let after: String = (0..30).map(|i| format!("line {i} changed\n")).collect();
        let mk = |path: &str| ToolCard {
            name: "write_file".into(),
            scope: Some(portal::agent::types::Scope::Local),
            path: path.into(),
            status: portal::agent::types::ToolStatus::Applied,
            diff: Some(portal::agent::diff::diff_lines(&before, &after)),
            warning: None,
        };
        let agent: AgentRunHandle = Arc::new(Mutex::new(portal::agent::types::AgentRunState {
            entries: vec![
                TranscriptEntry::User {
                    text: "fix the configs".into(),
                },
                TranscriptEntry::Tool(mk("/tmp/a.conf")),
                TranscriptEntry::Assistant {
                    text: "done with a".into(),
                },
                TranscriptEntry::Tool(mk("/tmp/b.conf")),
            ],
            ..Default::default()
        }));
        let ctx = egui::Context::default();
        let mut shapes = Vec::new();
        for _ in 0..3 {
            let out = ctx.run(raw_input(), |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        let mut run = None;
                        let mut composer = None;
                        draw_transcript(
                            ui,
                            &theme(),
                            crate::ui::Language::English,
                            &agent,
                            egui::Id::new("composer"),
                            &mut run,
                            &mut composer,
                            &mut None,
                        );
                    });
            });
            shapes = out.shapes;
        }
        // The clash warning is painted by egui's debug painter as plain text
        // ("🔥 First/Second use of widget ID CD59") — grep it in the galleys
        // before tessellation.
        let clash = shapes.iter().any(|cs| match &cs.shape {
            egui::Shape::Text(t) => t.galley.text().contains("use of widget ID"),
            _ => false,
        });
        assert!(
            !clash,
            "two write bubbles minted colliding widget ids — egui painted an id-clash error over the card"
        );
    }

    /// Clicking the SECOND file row opens the viewer with the whole run and
    /// that row selected.
    #[test]
    fn group_row_click_opens_the_viewer_at_that_file() {
        let before = "a\nb\n";
        let after = "a2\nb2\n";
        let mk = |path: &str| ToolCard {
            name: "write_file".into(),
            scope: Some(portal::agent::types::Scope::Local),
            path: path.into(),
            status: portal::agent::types::ToolStatus::Applied,
            diff: Some(portal::agent::diff::diff_lines(before, after)),
            warning: None,
        };
        let cards = [mk("/tmp/one.rs"), mk("/tmp/two.rs"), mk("/tmp/three.rs")];

        // Frame 1: render and locate the rows via their green status chips.
        let theme = theme();
        let ctx = egui::Context::default();
        // Frame 1 sizes the panel content; rows are located from frame 2.
        let _ = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let mut none = None;
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut none,
                    );
                });
        });
        let out = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let mut none = None;
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut none,
                    );
                });
        });
        let rows = colored_row_centers(&ctx, out.shapes, theme.green);
        assert_eq!(rows.len(), 3, "each file row must paint one status chip");
        let click_at = rows[1];

        // Frames 2-3: press and release on the second row.
        let mut out = None;
        let mut pressed_input = raw_input();
        pressed_input.events.push(egui::Event::PointerButton {
            pos: click_at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        let _ = ctx.run(pressed_input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut out,
                    );
                });
        });
        let mut released_input = raw_input();
        released_input.events.push(egui::Event::PointerButton {
            pos: click_at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let _ = ctx.run(released_input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut out,
                    );
                });
        });
        let v = out.expect("clicking a file row must set the viewer state");
        assert_eq!(v.files.len(), 3);
        assert_eq!(v.selected, 1, "the clicked row's file must be preselected");
        assert!(v.pending_call_id.is_none());
    }

    /// Consecutive file operations — reads, listings and writes alike —
    /// share ONE bubble; a non-file tool between them splits the run.
    #[test]
    fn file_ops_share_one_bubble_and_split_on_other_tools() {
        let diff = portal::agent::diff::diff_lines("a\n", "b\n");
        let write = |path: &str| {
            TranscriptEntry::Tool(ToolCard {
                name: "write_file".into(),
                scope: Some(portal::agent::types::Scope::Local),
                path: path.into(),
                status: portal::agent::types::ToolStatus::Applied,
                diff: Some(diff.clone()),
                warning: None,
            })
        };
        let read = TranscriptEntry::Tool(ToolCard {
            name: "read_file".into(),
            scope: Some(portal::agent::types::Scope::Local),
            path: "/tmp/x.txt".into(),
            status: portal::agent::types::ToolStatus::Ok,
            diff: None,
            warning: None,
        });
        let listing = TranscriptEntry::Tool(ToolCard {
            name: portal::agent::tools::TOOL_LIST_DIR.into(),
            scope: Some(portal::agent::types::Scope::Local),
            path: "/tmp".into(),
            status: portal::agent::types::ToolStatus::Ok,
            diff: None,
            warning: None,
        });
        let session_tool = TranscriptEntry::Tool(ToolCard {
            name: portal::agent::tools::TOOL_SWITCH_TAB.into(),
            scope: None,
            path: String::new(),
            status: portal::agent::types::ToolStatus::Ok,
            diff: None,
            warning: None,
        });
        let bubbles_of = |entries: Vec<TranscriptEntry>| {
            let agent: AgentRunHandle = Arc::new(Mutex::new(portal::agent::types::AgentRunState {
                entries,
                ..Default::default()
            }));
            let ctx = egui::Context::default();
            let theme = theme();
            let out = ctx.run(raw_input(), |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        draw_transcript(
                            ui,
                            &theme,
                            crate::ui::Language::English,
                            &agent,
                            egui::Id::new("test_composer"),
                            &mut None,
                            &mut None,
                            &mut None,
                        );
                    });
            });
            // Each bubble paints exactly one chrome Rect (its `bubble_frame`
            // fill); count those directly from the shape list — counting
            // tessellated vertices would split a tall quad into two y-bands.
            out.shapes
                .iter()
                .filter_map(|cs| match &cs.shape {
                    egui::Shape::Rect(rect) => Some(rect.fill == theme.bg_secondary),
                    _ => None,
                })
                .filter(|is_bubble| *is_bubble)
                .count()
        };
        assert_eq!(
            bubbles_of(vec![write("/a"), write("/b"), write("/c")]),
            1,
            "three consecutive writes must render as ONE bubble"
        );
        assert_eq!(
            bubbles_of(vec![write("/a"), read, listing, write("/c")]),
            1,
            "reads and listings join the run — all file ops of the turn share ONE bubble"
        );
        assert_eq!(
            bubbles_of(vec![write("/a"), session_tool, write("/c")]),
            3,
            "a non-file tool between file ops must split the run (group + card + group)"
        );
    }

    /// In a mixed run only diff-carrying rows open the viewer: clicking a
    /// read row does nothing, clicking a write row feeds the viewer with
    /// ONLY the diff files (reads contribute no entry), preselecting the
    /// clicked file among them.
    #[test]
    fn mixed_group_clicks_open_the_viewer_only_for_diff_rows() {
        let mk_write = |path: &str| ToolCard {
            name: "write_file".into(),
            scope: Some(portal::agent::types::Scope::Local),
            path: path.into(),
            status: portal::agent::types::ToolStatus::Applied,
            diff: Some(portal::agent::diff::diff_lines("a\n", "b\n")),
            warning: None,
        };
        let mk_read = |path: &str| ToolCard {
            name: "read_file".into(),
            scope: Some(portal::agent::types::Scope::Local),
            path: path.into(),
            status: portal::agent::types::ToolStatus::Ok,
            diff: None,
            warning: None,
        };
        let cards = [
            mk_read("/r/one.txt"),
            mk_write("/w/two.rs"),
            mk_read("/r/three.txt"),
        ];

        // Frame 1 sizes the panel content; rows are located from frame 2 via
        // their green status chips (Ok/Applied both render green).
        let theme = theme();
        let ctx = egui::Context::default();
        let _ = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let mut none = None;
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut none,
                    );
                });
        });
        let out = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let mut none = None;
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut none,
                    );
                });
        });
        let rows = colored_row_centers(&ctx, out.shapes, theme.green);
        assert_eq!(
            rows.len(),
            3,
            "read rows and write rows alike must paint one status chip"
        );

        // Click the FIRST row (a read) — no viewer may open.
        let click_read = rows[0];
        let mut out = None;
        let mut pressed_input = raw_input();
        pressed_input.events.push(egui::Event::PointerButton {
            pos: click_read,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        let _ = ctx.run(pressed_input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut out,
                    );
                });
        });
        let mut released_input = raw_input();
        released_input.events.push(egui::Event::PointerButton {
            pos: click_read,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let _ = ctx.run(released_input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut out,
                    );
                });
        });
        assert!(
            out.is_none(),
            "clicking a read row must not open the diff viewer"
        );

        // Click the SECOND row (the write) — the viewer opens with only the
        // diff files, the clicked one preselected.
        let click_write = rows[1];
        let mut out = None;
        let mut pressed_input = raw_input();
        pressed_input.events.push(egui::Event::PointerButton {
            pos: click_write,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        let _ = ctx.run(pressed_input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut out,
                    );
                });
        });
        let mut released_input = raw_input();
        released_input.events.push(egui::Event::PointerButton {
            pos: click_write,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let _ = ctx.run(released_input, |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let refs: Vec<&ToolCard> = cards.iter().collect();
                    draw_file_change_group(
                        ui,
                        &theme,
                        crate::ui::Language::English,
                        &refs,
                        &mut out,
                    );
                });
        });
        let v = out.expect("clicking the write row must open the viewer");
        assert_eq!(
            v.files.len(),
            1,
            "reads contribute no entry — the viewer carries only the diff files"
        );
        assert_eq!(v.files[0].path, "/w/two.rs");
        assert_eq!(v.selected, 0);
    }

    /// A reads-only run (no diff anywhere) has no viewer entry points: where
    /// a write run's "Open full diff" footer sits, a click must be inert,
    /// because reads contribute neither the footer nor clickable rows.
    #[test]
    fn reads_only_group_has_no_full_diff_entry() {
        let mk_read = |path: &str| ToolCard {
            name: "read_file".into(),
            scope: Some(portal::agent::types::Scope::Local),
            path: path.into(),
            status: portal::agent::types::ToolStatus::Ok,
            diff: None,
            warning: None,
        };
        let mk_listing = |path: &str| ToolCard {
            name: portal::agent::tools::TOOL_LIST_DIR.into(),
            scope: Some(portal::agent::types::Scope::Local),
            path: path.into(),
            status: portal::agent::types::ToolStatus::Ok,
            diff: None,
            warning: None,
        };
        let out = click_group_at(vec![mk_read("/r/one.txt"), mk_listing("/tmp")], |r| {
            egui::pos2(r.right() - 25.0, r.bottom() - 18.0)
        });
        assert!(
            out.is_none(),
            "no diff in the run → the footer position must not open the viewer"
        );
    }

    /// Session-tool cards carry no scope badge (scope = None) and show the
    /// compact target label instead of a path. They must render real content
    /// without panicking.
    #[test]
    fn session_tool_card_renders_without_scope_badge() {
        let card = ToolCard {
            name: "run_command".into(),
            scope: None,
            path: "tab 1 · session 2 (local)".into(),
            status: portal::agent::types::ToolStatus::Ok,
            diff: None,
            warning: None,
        };
        let ctx = egui::Context::default();
        let mut h = 0.0f32;
        let _ = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    h = draw_tool_card(ui, &theme(), crate::ui::Language::English, &card).height();
                });
        });
        assert!(h > 0.0, "session tool card should render content");
    }

    /// Tool cards must sit in the same bubble chrome as assistant replies:
    /// identical left inset (PAD + shared `bubble_frame`) so the transcript
    /// reads as one bubble style whose content merely differs.
    #[test]
    fn tool_card_shares_the_bubble_chrome_with_assistant_replies() {
        let leftmost_of = |render: &dyn Fn(&mut egui::Ui)| {
            let ctx = egui::Context::default();
            let mut xmin = f32::INFINITY;
            let out = ctx.run(raw_input(), |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| render(ui));
            });
            for prim in ctx.tessellate(out.shapes, 1.0) {
                if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                    for v in &mesh.vertices {
                        xmin = xmin.min(v.pos.x);
                    }
                }
            }
            xmin
        };
        let bubble_x = leftmost_of(&|ui| {
            draw_bubble(
                ui,
                "hello world",
                false,
                &theme(),
                crate::ui::Language::English,
                egui::Id::new("test_composer"),
                &mut None,
                &mut None,
            );
        });
        let card_x = leftmost_of(&|ui| {
            draw_tool_card(
                ui,
                &theme(),
                crate::ui::Language::English,
                &ToolCard {
                    name: "write_file".into(),
                    scope: Some(portal::agent::types::Scope::Local),
                    path: "/tmp/a.conf".into(),
                    status: portal::agent::types::ToolStatus::Applied,
                    diff: None,
                    warning: None,
                },
            );
        });
        assert!(
            (bubble_x - card_x).abs() <= EPS,
            "tool card left inset {card_x} must match the assistant bubble's {bubble_x}"
        );
        assert!(
            card_x >= PAD - EPS,
            "card must not sit flush at the drawer edge (was x=0 before the fix)"
        );
    }

    /// The diff box spans the container's full width even for short diff
    /// lines — a shrink-wrapped box floating inside the full-width bubble
    /// read as a strip of dead blank space on the right (the write_file
    /// complaint).
    #[test]
    fn diff_box_spans_the_available_width() {
        let ctx = egui::Context::default();
        let mut box_w = 0.0f32;
        let mut avail = 0.0f32;
        let diff = portal::agent::diff::diff_lines("a\n", "a\nB\n");
        let _ = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    egui::Frame::none()
                        .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                        .show(ui, |ui| {
                            avail = ui.available_width();
                            let r = render_diff_lines(
                                ui,
                                &theme(),
                                crate::ui::Language::English,
                                &diff,
                                APPROVAL_DIFF_MAX,
                                200.0,
                            );
                            box_w = r.width();
                        });
                });
        });
        assert!(
            (box_w - avail).abs() <= 2.0,
            "diff box ({box_w}px) should span the container width ({avail}px)"
        );
        assert!(
            box_w > 200.0,
            "box must not shrink-wrap to the short content width"
        );
    }

    /// A flagged session card (run_command) paints the ⚠ badge in the
    /// warning color; a clean card paints nothing in that color (status Ok
    /// is green, no scope label — so any warning-colored vertex is the
    /// badge). Warn-only: the badge marks the risk, it must not look like a
    /// failure (no red).
    #[test]
    fn secret_warning_badge_paints_on_session_card() {
        let theme = theme();
        let mk = |warning: Option<SecretCategory>| ToolCard {
            name: "run_command".into(),
            scope: None,
            path: "cat deploy.env".into(),
            status: portal::agent::types::ToolStatus::Ok,
            diff: None,
            warning,
        };
        let warning_vertices = |card: ToolCard| {
            let ctx = egui::Context::default();
            let out = ctx.run(raw_input(), |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        draw_tool_card(ui, &theme, crate::ui::Language::English, &card);
                    });
            });
            let mut n = 0;
            for prim in ctx.tessellate(out.shapes, 1.0) {
                if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                    for v in &mesh.vertices {
                        if v.color == theme.warning {
                            n += 1;
                        }
                    }
                }
            }
            n
        };
        assert!(
            warning_vertices(mk(Some(SecretCategory::ApiToken))) > 0,
            "a flagged card must paint the ⚠ badge in warning color"
        );
        assert_eq!(
            warning_vertices(mk(None)),
            0,
            "a clean card must not paint anything in warning color"
        );
    }

    /// The same badge on a grouped read row: read_file routes through
    /// draw_file_change_group (not draw_tool_card), so the badge must live
    /// in BOTH renderers or flagged reads would show nothing.
    #[test]
    fn file_group_row_paints_warning_badge_for_flagged_read() {
        let theme = theme();
        let mk = |warning: Option<SecretCategory>| ToolCard {
            name: "read_file".into(),
            scope: Some(portal::agent::types::Scope::Local),
            path: "/srv/app/.env".into(),
            status: portal::agent::types::ToolStatus::Ok,
            diff: None,
            warning,
        };
        let warning_vertices = |cards: Vec<ToolCard>| {
            let ctx = egui::Context::default();
            let out = ctx.run(raw_input(), |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        let refs: Vec<&ToolCard> = cards.iter().collect();
                        draw_file_change_group(
                            ui,
                            &theme,
                            crate::ui::Language::English,
                            &refs,
                            &mut None,
                        );
                    });
            });
            let mut n = 0;
            for prim in ctx.tessellate(out.shapes, 1.0) {
                if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                    for v in &mesh.vertices {
                        if v.color == theme.warning {
                            n += 1;
                        }
                    }
                }
            }
            n
        };
        assert!(
            warning_vertices(vec![mk(Some(SecretCategory::PrivateKey))]) > 0,
            "a flagged read row must paint the ⚠ badge"
        );
        assert_eq!(
            warning_vertices(vec![mk(None)]),
            0,
            "a clean read row must not paint anything in warning color"
        );
    }
}
