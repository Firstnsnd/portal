//! The full-window diff viewer: covers the nav sidebar AND the tab area while
//! open, maps its file list / header / footer onto those slots, and routes
//! composer-wanted selections back to the drawer.

use eframe::egui;

use crate::ui::icons::{Icon, IconStyle};
use crate::ui::state::ai_chat::AiChatHandle;
use crate::ui::tokens as tk;
use crate::ui::widgets;
use portal::agent::diff::{DiffKind, DiffView};
use portal::agent::types::{AgentRunHandle, ApprovalDecision};

use super::modals::send_agent_decision;
use super::shared::{message_menu, shorten_path, PAD};

/// Tool cards only show diff statistics (+N −M); the full diff lives in the
/// docked viewer panel, capped so a pathological model payload cannot stall
/// the UI (a tail note reports the rest). Shared with the skill viewer,
/// whose source face caps its lines the same way.
pub(super) const VIEWER_LINE_CAP: usize = 4_000;
/// Content width above which the viewer shows its two-column layout. Below it
/// the file list collapses into a `‹ k/n ›` switcher strip and the diff takes
/// the full panel width.
const DIFF_PANEL_TWO_COL_MIN_W: f32 = 640.0;
/// Whether the viewer may offer Apply/Reject: only when it was opened from
/// a file-write approval that is STILL pending (same call id). A browsed
/// (already-applied or historical) diff never shows decision buttons.
fn viewer_linked(agent: Option<&AgentRunHandle>, pending_call_id: &Option<String>) -> bool {
    let Some(id) = pending_call_id else {
        return false;
    };
    let Some(agent) = agent else {
        return false;
    };
    let Ok(st) = agent.lock() else {
        return false;
    };
    matches!(&st.pending, Some(p) if p.call_id() == id)
}

/// Full-diff review surface that takes over the window while open: it
/// covers everything left of the AI drawer — the nav sidebar AND the tab
/// area — and maps its own surfaces onto those slots (file list = sidebar
/// slot with the sidebar tone, header/footer = tab bar/status bar slots,
/// diff = terminal slot with the terminal tone). Two columns: the changed
/// files on the left (path + change stats, one selectable row per file),
/// the selected file's complete before → after diff with a line-number
/// gutter on the right. Tool cards and the approval modal only carry
/// stats/preview; this surface shows everything. Being the last statement
/// of `render_ai_drawer` it only exists while the drawer is open, and it
/// closes via its ✕/Cancel (or Apply/Reject when linked to a pending
/// approval), handing the covered surfaces back. When the viewer was
/// opened from a still-pending file-write approval (`pending_call_id`
/// matches), Apply/Reject are available right here — the decision can be
/// made on the full view.
/// Returns the covered rect while it is drawn (`None` when there is
/// nothing to render — also a test hook).
pub(super) fn render_diff_viewer(
    ctx: &egui::Context,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    chat: &AiChatHandle,
    agent: Option<&AgentRunHandle>,
    composer_id: egui::Id,
) -> Option<egui::Rect> {
    // Snapshot the viewer contents and drop the chat lock before drawing:
    // the row clicks and footer buttons re-lock it, and the agent lock must
    // never be taken while the chat lock is held.
    let (files, selected, pending_call_id) = {
        let Ok(st) = chat.lock() else {
            return None;
        };
        let Some(v) = &st.diff_viewer else {
            return None;
        };
        (v.files.clone(), v.selected, v.pending_call_id.clone())
    };
    if files.is_empty() {
        // Defensive: nothing to show.
        if let Ok(mut st) = chat.lock() {
            st.diff_viewer = None;
        }
        return None;
    }
    let selected = selected.min(files.len() - 1);
    let current = &files[selected];
    let linked_pending = viewer_linked(agent, &pending_call_id);

    // Geometry: the viewer covers only the CONTENT DISPLAY AREA — everything
    // left of the AI drawer between the real tab bar and the status bar. The
    // tab bar and status bar stay visible in their own slots; the file list
    // takes the nav sidebar's slot (same width formula, same secondary tone)
    // and the diff takes the terminal's slot (primary tone). All three
    // covered surfaces come back untouched when the viewer closes.
    // `available_rect` already excludes every panel shown earlier this frame
    // (tab bar, status bar, nav sidebar — window_content renders drawers
    // last), so its top/bottom ARE the tab bar's bottom edge and the status
    // bar's top edge; only the nav sidebar is deliberately re-covered by
    // starting at the screen's left edge. The rect is recomputed every frame,
    // so window resizes are absorbed automatically.
    let screen = ctx.screen_rect();
    let avail = ctx.available_rect();
    let panel_rect = egui::Rect::from_min_max(
        egui::pos2(screen.left(), avail.top()),
        egui::pos2(avail.right(), avail.bottom()),
    );

    let mut close = false;
    let mut apply = false;
    let mut reject = false;
    // Row clicks report through a flag: the lock choreography forbids taking
    // the chat lock inside the panel closure while drawing.
    let mut picked = None;
    // A diff line's menu may ask to send text to the AI; collected while
    // drawing, consumed right after (same newline-join semantics as the
    // transcript's composer_wanted).
    let mut composer_wanted: Option<String> = None;
    let mut composer = ComposerSink {
        id: composer_id,
        wanted: &mut composer_wanted,
    };
    // The visible overlay rect — the content display area: everything left
    // of the AI drawer between the real tab bar and the status bar.
    let content_rect = panel_rect;

    // An Area, not a SidePanel: egui panels can never overlap another panel
    // (a right panel clamps against the left one), and covering the nav
    // sidebar is the point. Middle order — above the covered panels, below
    // the modals, tooltips and the orb.
    let _ = egui::Area::new(egui::Id::new("ai_diff_panel"))
        .order(egui::Order::Middle)
        .movable(false)
        .fixed_pos(panel_rect.min)
        .show(ctx, |ui| {
            ui.allocate_new_ui(egui::UiBuilder::new().max_rect(panel_rect), |ui| {
                // Sidebar-toned base: the list column, header and footer
                // inherit it; only the diff body paints over it (terminal
                // tone).
                ui.painter()
                    .rect_filled(panel_rect, 0.0, theme.bg_secondary);
                // Seams against the real bars: the list column, header and
                // footer share the tab bar's tone, so without a stroke the
                // takeover melts into the tab bar above and the status bar
                // below. The panels' own dim edge hairline is barely visible
                // over same-colored surfaces — draw ours clearly.
                let seam = egui::Stroke::new(1.0, theme.divider);
                ui.painter().line_segment(
                    [
                        egui::pos2(panel_rect.left(), panel_rect.top()),
                        egui::pos2(panel_rect.right(), panel_rect.top()),
                    ],
                    seam,
                );
                ui.painter().line_segment(
                    [
                        egui::pos2(panel_rect.left(), panel_rect.bottom()),
                        egui::pos2(panel_rect.right(), panel_rect.bottom()),
                    ],
                    seam,
                );
                // Sidebar slot: the exact width formula the nav sidebar
                // uses — measured against the SCREEN width, not the viewer
                // panel's, or the list would render narrower than the
                // sidebar it stands in for.
                let sidebar_w = (screen.width() * 0.14).clamp(150.0, 200.0);
                // Below the two-column threshold the list column goes away
                // and the diff takes the full panel (the switcher strip in
                // the body moves between files).
                let two_col = panel_rect.width() - sidebar_w >= DIFF_PANEL_TWO_COL_MIN_W;
                let list_rect = egui::Rect::from_min_max(
                    panel_rect.min,
                    egui::pos2(panel_rect.left() + sidebar_w, panel_rect.bottom()),
                );
                let right_rect = egui::Rect::from_min_max(
                    egui::pos2(list_rect.right(), panel_rect.top()),
                    panel_rect.max,
                );
                if two_col {
                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(list_rect), |ui| {
                        egui::Frame::none()
                            // Top inset matches the nav sidebar's 32px head
                            // margin, so the first row starts where the nav's
                            // first button would.
                            .inner_margin(egui::Margin {
                                left: 6.0,
                                right: 6.0,
                                top: 32.0,
                                bottom: 6.0,
                            })
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical()
                                    // Distinct salt from the diff body's
                                    // scroll area: the two live under sibling
                                    // child Uis whose default stable ids are
                                    // identical, so the default "scroll_area"
                                    // salt would collide.
                                    .id_salt("ai_diff_viewer_files")
                                    .auto_shrink([false, true])
                                    .max_height(list_rect.height())
                                    .show(ui, |ui| {
                                        for (idx, f) in files.iter().enumerate() {
                                            if diff_file_row(
                                                ui,
                                                theme,
                                                &f.path,
                                                f.diff.added,
                                                f.diff.removed,
                                                idx == selected,
                                                idx,
                                            ) {
                                                picked = Some(idx);
                                            }
                                        }
                                    });
                            });
                    });
                    // Hairline seam between the sidebar slot and the content
                    // slot, mirroring the window's own sidebar edge. Full
                    // height so it meets the bar seams as clean corners.
                    ui.painter().line_segment(
                        [
                            egui::pos2(right_rect.left(), panel_rect.top()),
                            egui::pos2(right_rect.left(), panel_rect.bottom()),
                        ],
                        seam,
                    );
                }
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(right_rect), |ui| {
                    // Header dock: panel title + ✕ on the first row, the selected
                    // file and its change stats on the second (drawer-header
                    // look) — occupying the tab bar's slot.
                    egui::TopBottomPanel::top("ai_diff_header")
                        .resizable(false)
                        .frame(egui::Frame::none().inner_margin(egui::Margin {
                            left: PAD,
                            right: 12.0,
                            top: 12.0,
                            bottom: 8.0,
                        }))
                        .show_inside(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(lang.t("ai_diff_title"))
                                        .color(theme.fg_primary)
                                        .size(tk::FONT_MD)
                                        .strong(),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if widgets::icon_button(
                                            ui,
                                            theme,
                                            Icon::X,
                                            IconStyle::TAB,
                                            theme.fg_dim,
                                            Some(theme.fg_primary),
                                        )
                                        .on_hover_text(lang.t("ai_diff_close"))
                                        .clicked()
                                        {
                                            close = true;
                                        }
                                    },
                                );
                            });
                            ui.add_space(2.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(shorten_path(&current.path, 64))
                                        .color(theme.fg_primary)
                                        .size(tk::FONT_SM)
                                        .strong()
                                        .monospace(),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "+{} −{}",
                                                current.diff.added, current.diff.removed
                                            ))
                                            .color(theme.fg_dim)
                                            .size(tk::FONT_XS)
                                            .monospace(),
                                        );
                                    },
                                );
                            });
                        });
                    ui.separator();

                    // Footer docked at the bottom FIRST: it claims its natural
                    // height, everything above it belongs to the body. It only
                    // exists while this viewer is linked to a still-pending
                    // approval — Apply/Reject ride along here (Apply not in
                    // the corner — it is the destructive one); without a
                    // pending approval the diff body runs all the way down to
                    // the status bar, closing stays with the header ✕. The
                    // shell is the tab bar's own frame, so the strip reads as
                    // a twin of the real tab bar above.
                    if linked_pending {
                        egui::TopBottomPanel::bottom("ai_diff_footer")
                            .resizable(false)
                            .frame(crate::ui::views::tab_view::tab_bar_frame(theme))
                            .show_inside(ui, |ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .add(crate::ui::widgets::danger_button(
                                                lang.t("ai_agent_apply"),
                                                theme,
                                            ))
                                            .clicked()
                                        {
                                            apply = true;
                                        }
                                        if ui
                                            .add(crate::ui::widgets::secondary_button(
                                                lang.t("ai_agent_reject"),
                                                theme,
                                            ))
                                            .clicked()
                                        {
                                            reject = true;
                                        }
                                    },
                                );
                            });
                    }

                    // Body: the exact remainder after both docks — the tab
                    // content area's slot, terminal-toned via render_diff_body.
                    // The child Ui claims the rect explicitly: the diff body's
                    // full-bleed background repaints its whole max_rect, which
                    // must not reach into the docks above and below.
                    let body_rect = ui.available_rect_before_wrap();
                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(body_rect), |ui| {
                        if two_col {
                            render_diff_body(
                                ui,
                                theme,
                                lang,
                                &current.diff,
                                body_rect.width(),
                                body_rect.height(),
                                &mut composer,
                            );
                        } else {
                            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                                // Switcher strip: ‹ k/n › moves through the files (the
                                // path and stats stay in the header above).
                                ui.horizontal(|ui| {
                                    if widgets::icon_button(
                                        ui,
                                        theme,
                                        Icon::ChevronLeft,
                                        IconStyle::INLINE,
                                        theme.fg_primary,
                                        None,
                                    )
                                    .clicked()
                                    {
                                        picked = Some((selected + files.len() - 1) % files.len());
                                    }
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{} / {}",
                                            selected + 1,
                                            files.len()
                                        ))
                                        .color(theme.fg_dim)
                                        .size(tk::FONT_XS),
                                    );
                                    if widgets::icon_button(
                                        ui,
                                        theme,
                                        Icon::ChevronRight,
                                        IconStyle::INLINE,
                                        theme.fg_primary,
                                        None,
                                    )
                                    .clicked()
                                    {
                                        picked = Some((selected + 1) % files.len());
                                    }
                                });
                                render_diff_body(
                                    ui,
                                    theme,
                                    lang,
                                    &current.diff,
                                    body_rect.width(),
                                    body_rect.height(),
                                    &mut composer,
                                );
                            });
                        }
                    });
                });
            });
        });

    // A diff line's right-click menu asked to send text to the AI: drop it
    // onto the composer draft (newline-joined onto any existing text) and
    // focus it — the same handling the transcript bubbles get, run here
    // because the composer dock already persisted its draft this frame.
    if let Some(text) = composer_wanted.take() {
        if let Ok(mut st) = chat.lock() {
            if !st.input.is_empty() {
                st.input.push('\n');
            }
            st.input.push_str(&text);
        }
        ctx.memory_mut(|mem| mem.request_focus(composer_id));
    }

    if let Some(idx) = picked {
        if let Ok(mut st) = chat.lock() {
            if let Some(v) = &mut st.diff_viewer {
                v.selected = idx.min(v.files.len().saturating_sub(1));
            }
        }
    }
    if apply || reject {
        if let Some(a) = agent {
            send_agent_decision(
                a,
                if apply {
                    ApprovalDecision::Apply
                } else {
                    ApprovalDecision::Reject
                },
            );
        }
    }
    if close || apply || reject {
        if let Ok(mut st) = chat.lock() {
            st.diff_viewer = None;
        }
    }
    Some(content_rect)
}

/// The diff reading surface of the viewer: a terminal-toned full-bleed pane
/// holding the scrolling diff gutter. `col_w`/`col_h` are the column's
/// explicit size (the caller's layout context would otherwise cap the
/// ScrollArea at `interact_size.y`).
/// The composer endpoints a selectable surface needs to offer send-to-AI:
/// where to focus and where to stash the text the menu collected.
struct ComposerSink<'a> {
    id: egui::Id,
    wanted: &'a mut Option<String>,
}

fn render_diff_body(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    diff: &DiffView,
    col_w: f32,
    col_h: f32,
    composer: &mut ComposerSink<'_>,
) {
    // Terminal-consistent reading surface for the diff itself.
    ui.painter()
        .rect_filled(ui.max_rect(), 0.0, theme.bg_primary);
    egui::Frame::none()
        .inner_margin(egui::Margin {
            left: 10.0,
            right: 0.0,
            top: 4.0,
            bottom: 6.0,
        })
        .show(ui, |ui| {
            // Rows are laid out at a fixed height with zero vertical spacing
            // between them, so the background tint (painted before the text)
            // lines up exactly with the glyphs and forms continuous bands, not
            // stripes floating in the gaps between rows.
            ui.spacing_mut().item_spacing.y = 0.0;
            let row_h = ui.text_style_height(&egui::TextStyle::Monospace) + 4.0;
            let shown = diff.lines.len().min(VIEWER_LINE_CAP);
            // Virtualized: only rows inside the viewport are laid out, span-
            // registered, and painted each frame; the virtual list keeps the
            // scroll extent identical to laying everything out. The "… more"
            // tail is the one extra virtual row at the bottom.
            let tail_row = if diff.lines.len() > shown { 1 } else { 0 };
            egui::ScrollArea::both()
                .id_salt("ai_diff_viewer_body")
                .auto_shrink([false, false])
                .max_width(col_w)
                .max_height(col_h)
                .show_rows(ui, row_h, shown + tail_row, |ui, rows| {
                    render_diff_rows(ui, theme, lang, diff, rows.clone(), composer);
                    if rows.contains(&shown) {
                        ui.add_space(2.0);
                        ui.label(
                            egui::RichText::new(format!(
                                "… {} {}",
                                diff.lines.len() - shown,
                                lang.t("ai_diff_more")
                            ))
                            .color(theme.fg_dim)
                            .size(tk::FONT_XS),
                        );
                    }
                });
        });
}

/// One file row of the viewer's list column: a full-width strip with the
/// middle-truncated path on the left and its `+N −M` stats on the right.
/// The selected row gets an accent wash; hovering gets a fainter one.
/// Registered under the stable `ai_diff_viewer_file_row` id so headless
/// tests can query and click it. Returns whether the row was clicked.
fn diff_file_row(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    path: &str,
    added: usize,
    removed: usize,
    selected: bool,
    idx: usize,
) -> bool {
    // Two-line row: the file name takes the first line at full column
    // width (readable, not squeezed beside the stats), the change stats
    // ride a second line, right-aligned. The list shows the NAME only —
    // the selected file's full path is in the header above. Painter text
    // neither wraps nor clips, so a name too long for the column is
    // middle-truncated (head … tail); it must never push past the edge.
    let row_h = 40.0;
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, row_h), egui::Sense::hover());
    // Re-register the row under a stable id so headless tests can query its
    // rect (same idiom as the transcript's file rows).
    let row = ui.interact(
        rect,
        egui::Id::new("ai_diff_viewer_file_row").with(idx),
        egui::Sense::click(),
    );
    // Same washes as every other selectable list: flat accent tint when
    // selected, flat hover_bg otherwise (the old 70/30 pair was far stronger
    // than the rest of the app).
    let bg = if selected {
        theme.accent_alpha(30)
    } else if row.hovered() {
        theme.hover_bg
    } else {
        egui::Color32::TRANSPARENT
    };
    if bg != egui::Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, 4.0, bg);
    }
    let name_font = egui::FontId::monospace(tk::FONT_MD);
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    ui.painter().text(
        egui::pos2(rect.left() + 6.0, rect.top() + 6.0),
        egui::Align2::LEFT_TOP,
        fit_middle(ui, name, w - 12.0, &name_font),
        name_font,
        theme.fg_primary,
    );
    ui.painter().text(
        egui::pos2(rect.right() - 6.0, rect.bottom() - 5.0),
        egui::Align2::RIGHT_BOTTOM,
        format!("+{added} −{removed}"),
        egui::FontId::monospace(tk::FONT_XS),
        theme.fg_dim,
    );
    ui.add_space(2.0);
    row.clicked()
}

/// The whole file's diff in rendered form (prefix + text per line), joined by
/// newlines — the menu's whole-surface actions target this, not just the
/// rendered tail. Built only on menu-open frames, never on plain frames.
fn diff_whole_text(diff: &DiffView) -> String {
    diff.lines
        .iter()
        .map(|l| match l.kind {
            DiffKind::Add => format!("+{}", l.text),
            DiffKind::Del => format!("−{}", l.text),
            DiffKind::Context => format!(" {}", l.text),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Diff rows of the viewer: one fixed-height row per line with an old/new
/// line-number gutter (dim, right-aligned) and the line colored +/−/space;
/// added/removed lines additionally get a full-row background tint so hunks
/// scan at a glance. `rows` selects the rows to render — the scroll area in
/// [`render_diff_body`] virtualizes the listing and passes only the visible
/// window (a trailing row past the diff renders the "… more" note).
///
/// Every rendered line joins the drawer-wide selection capture (same registry
/// as the transcript bubbles), so a drag selects diff text and the right-click
/// menu offers send-to-AI / copy on the selected fragment; "copy all" acts on
/// the file's complete diff, not just the rendered tail.
fn render_diff_rows(
    ui: &mut egui::Ui,
    theme: &crate::ui::ThemeColors,
    lang: crate::ui::Language,
    diff: &DiffView,
    rows: std::ops::Range<usize>,
    composer: &mut ComposerSink<'_>,
) {
    let shown = diff.lines.len().min(VIEWER_LINE_CAP);
    let row_h = ui.text_style_height(&egui::TextStyle::Monospace) + 4.0;
    // The tint bands span the CONTENT width — not the clip rect, which
    // ScrollArea::both() pads with the visuals' clip_rect_margin (~3px) on
    // every side and would bleed past the body pane's edge.
    let left = ui.max_rect().left();
    let right = ui.max_rect().right();
    for i in rows {
        if i >= shown {
            continue; // the virtual tail row is rendered by the caller
        }
        let line = &diff.lines[i];
        let tint = match line.kind {
            DiffKind::Add => Some(egui::Color32::from_rgba_unmultiplied(
                theme.green.r(),
                theme.green.g(),
                theme.green.b(),
                26,
            )),
            DiffKind::Del => Some(egui::Color32::from_rgba_unmultiplied(
                theme.red.r(),
                theme.red.g(),
                theme.red.b(),
                26,
            )),
            DiffKind::Context => None,
        };
        if let Some(t) = tint {
            let y0 = ui.cursor().top();
            ui.painter().rect_filled(
                egui::Rect::from_min_max(egui::pos2(left, y0), egui::pos2(right, y0 + row_h)),
                0.0,
                t,
            );
        }
        // `Layout::left_to_right(Align::Center)` inside a tall Ui makes egui
        // stretch every row's frame to the FULL remaining height (horizontal
        // layout + vertical-center cross align fills the frame height in
        // `next_frame_ignore_wrap`), scattering rows down the panel. Each row
        // therefore claims its exact `row_h` up front; inside that bounded
        // child the same layout centers the glyphs harmlessly.
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), row_h),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                for no in [line.old_no, line.new_no] {
                    ui.set_min_width(30.0);
                    ui.label(
                        egui::RichText::new(match no {
                            Some(n) => format!("{n:>4}"),
                            None => "    ".to_string(),
                        })
                        .color(theme.fg_dim)
                        .size(tk::FONT_XS)
                        .monospace(),
                    );
                }
                let (color, prefix) = match line.kind {
                    DiffKind::Add => (theme.green, "+"),
                    DiffKind::Del => (theme.red, "−"),
                    DiffKind::Context => (theme.fg_dim, " "),
                };
                // The line's galley is laid out here so the registered span
                // renders EXACTLY what the label shows (the bubble idiom):
                // the selection capture maps pointer positions through this
                // galley, so a pre-built one needs no re-measurement.
                let line_text = format!("{prefix}{}", line.text);
                let font_id = egui::FontId::monospace(tk::FONT_XS);
                let mut job = egui::text::LayoutJob::simple(
                    line_text.clone(),
                    font_id,
                    color,
                    ui.available_width(),
                );
                job.wrap.max_width = ui.available_width();
                let galley = ui.fonts(|f| f.layout_job(job));
                let resp = ui.add(
                    egui::Label::new(egui::WidgetText::Galley(galley.clone()))
                        .selectable(true)
                        .extend(),
                );
                let frozen = crate::ui::views::ai_markdown::SelectionCapture::register_span(
                    ui.ctx(),
                    galley,
                    resp.rect.left_top(),
                    &line_text,
                    true,
                );
                crate::ui::views::ai_markdown::paint_frozen_selection(ui, &frozen);
                resp.context_menu(|ui| {
                    // Built only while the menu is open — never on plain frames.
                    let whole = diff_whole_text(diff);
                    message_menu(ui, lang, &whole, composer.id, composer.wanted);
                });
                if resp.context_menu_opened() {
                    crate::ui::views::ai_markdown::SelectionCapture::note_menu_open(ui.ctx());
                }
            },
        );
    }
}

/// Middle-truncate `text` so its rendered galley fits `max_w` pixels in
/// `font` (keep both ends around the ellipsis). The character budget is
/// seeded from the monospace glyph advance (`shorten_path`), then the
/// actual galley is measured and the budget shrinks until it fits — the
/// ellipsis may come from a proportional fallback font and be wider than a
/// monospace advance, so the estimate alone is not safe. Shared with the
/// skill viewer's list rows.
pub(super) fn fit_middle(ui: &egui::Ui, text: &str, max_w: f32, font: &egui::FontId) -> String {
    let measure = |s: &str| -> f32 {
        ui.ctx().fonts(|f| {
            f.layout_no_wrap(s.to_owned(), font.clone(), egui::Color32::WHITE)
                .size()
                .x
        })
    };
    if measure(text) <= max_w {
        return text.to_owned();
    }
    let char_w = measure("M").max(1.0);
    // The clamp's upper bound must never drop below the floor of 5, even for
    // absurdly narrow budgets with short inputs (shorten_path then returns
    // the input unchanged and the loop exits on its floor).
    let mut n = ((max_w / char_w) as usize).clamp(5, text.chars().count().max(5));
    let mut s = shorten_path(text, n);
    while measure(&s) > max_w && n > 5 {
        n -= 2;
        s = shorten_path(text, n);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::state::ai_chat::{AiChatState, DiffViewerFile, DiffViewerState};
    use crate::ui::views::ai_drawer::test_support::*;
    use eframe::egui;
    use std::sync::{Arc, Mutex};

    /// Diff-viewer file rows use the app-wide washes: selected =
    /// accent_alpha(30), hovered = hover_bg (the old 70/30 accent washes
    /// were much stronger than every other list).
    #[test]
    fn diff_viewer_selected_row_uses_standard_accent_wash() {
        let ctx = egui::Context::default();
        let theme = theme();
        // Cell so the draw closure stays Fn and can drive both frames.
        let row1_rect = std::cell::Cell::new(None::<egui::Rect>);
        let draw = |ctx: &egui::Context| {
            egui::SidePanel::right("drawer")
                .exact_width(300.0)
                .show(ctx, |ui| {
                    let _ = diff_file_row(ui, &theme, "/tmp/a.conf", 1, 2, true, 0);
                    let _ = diff_file_row(ui, &theme, "/tmp/b.conf", 0, 0, false, 1);
                    if let Some(r) = ui
                        .ctx()
                        .read_response(egui::Id::new("ai_diff_viewer_file_row").with(1))
                    {
                        row1_rect.set(Some(r.rect));
                    }
                });
        };
        // Frame 1: render and locate the unselected row.
        let _ = ctx.run(raw_input(), |ctx| draw(ctx));
        let row1 = row1_rect.get().expect("the unselected row rendered");
        // Frame 2: hover the unselected row — it must wash with hover_bg,
        // and the only accent wash on screen is the selected row's.
        let mut raw = raw_input();
        raw.events.push(egui::Event::PointerMoved(row1.center()));
        let out = ctx.run(raw, |ctx| draw(ctx));
        let mut selected_washes = 0;
        let mut stale_strong = false;
        let mut hover_washes = 0;
        for cs in &out.shapes {
            if let egui::Shape::Rect(r) = &cs.shape {
                if r.fill == theme.accent_alpha(30) {
                    selected_washes += 1;
                }
                if r.fill == theme.accent_alpha(70) {
                    stale_strong = true;
                }
                if r.fill == theme.hover_bg {
                    hover_washes += 1;
                }
            }
        }
        assert_eq!(
            selected_washes, 1,
            "the selected row washes with accent_alpha(30)"
        );
        assert!(!stale_strong, "the old accent_alpha(70) wash is retired");
        assert!(
            hover_washes >= 1,
            "a hovered unselected row washes with hover_bg"
        );
    }

    /// The viewer renders as a large, on-screen window even for a big diff.
    #[test]
    fn diff_viewer_renders_large_diff_on_screen() {
        let before: String = (0..2000).map(|i| format!("old {i}\n")).collect();
        let after: String = (0..2000).map(|i| format!("new {i}\n")).collect();
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState::single(
                "/tmp/some/very/long/path/to/a.conf",
                portal::agent::diff::diff_lines(&before, &after),
                None,
            )),
            ..Default::default()
        }));
        let ctx = egui::Context::default();
        let mut rect = None;
        let _ = ctx.run(raw_input(), |ctx| {
            rect = render_diff_viewer(
                ctx,
                &theme(),
                crate::ui::Language::English,
                &chat,
                None,
                composer_id(),
            );
        });
        let _ = ctx.run(raw_input(), |ctx| {
            rect = render_diff_viewer(
                ctx,
                &theme(),
                crate::ui::Language::English,
                &chat,
                None,
                composer_id(),
            );
        });
        // The viewer is a SidePanel now (not an Area): the function returns
        // the panel's visible content rect.
        let rect = rect.expect("the docked diff panel should be rendered");
        assert!(
            rect.right() <= SCREEN_W + EPS && rect.bottom() <= SCREEN_H + EPS,
            "viewer overflows the screen: {rect:?}"
        );
        assert!(
            rect.width() > 400.0 && rect.height() > 300.0,
            "viewer should be a large panel, got {rect:?}"
        );
        // Width policy: the panel fills everything left of the AI drawer —
        // the nav sidebar and the terminal both, and both strips return when
        // the viewer closes (no MIN_TERMINAL_PX reservation). No other
        // panel is shown here, so that is the whole screen.
        assert!(
            rect.width() >= SCREEN_W - EPS,
            "panel must fill the available width, got {rect:?}"
        );
    }

    /// Manual frame-cost probe for the heavy AI surfaces (cargo test --bin
    /// portal probe_frame_times -- --ignored --nocapture). Renders the
    /// 4 000-line diff viewer for a warmup + measured frame count and prints
    /// mean/max per-frame wall time, so per-frame regressions from render-path
    /// changes are visible without a GUI.
    #[test]
    #[ignore]
    fn probe_frame_times_large_diff() {
        let before: String = (0..2000).map(|i| format!("old {i}\n")).collect();
        let after: String = (0..2000).map(|i| format!("new {i}\n")).collect();
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState::single(
                "/tmp/some/very/long/path/to/a.conf",
                portal::agent::diff::diff_lines(&before, &after),
                None,
            )),
            ..Default::default()
        }));
        let ctx = egui::Context::default();
        const WARMUP: usize = 5;
        const FRAMES: usize = 30;
        let mut samples = Vec::with_capacity(FRAMES);
        for frame in 0..(WARMUP + FRAMES) {
            let t = std::time::Instant::now();
            let _ = ctx.run(raw_input(), |ctx| {
                let _ = render_diff_viewer(
                    ctx,
                    &theme(),
                    crate::ui::Language::English,
                    &chat,
                    None,
                    composer_id(),
                );
            });
            let dt = t.elapsed();
            if frame >= WARMUP {
                samples.push(dt);
            }
        }
        let mean = samples.iter().sum::<std::time::Duration>() / samples.len() as u32;
        let max = samples.iter().max().unwrap();
        eprintln!(
            "probe: {FRAMES} frames of the 4000-line diff viewer — mean {mean:?}, max {max:?}"
        );
    }

    /// The viewer covers the whole area left of the AI drawer — the nav
    /// sidebar and the terminal both — and hands both strips back when it
    /// closes (the width is recomputed from the live panel rects every
    /// frame).
    #[test]
    fn diff_panel_covers_nav_and_docks_at_the_drawer() {
        let content = "one\ntwo\n";
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState::single(
                "/tmp/a.conf",
                portal::agent::diff::diff_lines(content, content),
                None,
            )),
            ..Default::default()
        }));
        let theme = theme();
        let ctx = egui::Context::default();

        let mut rect = None;
        for _ in 0..2 {
            let _ = ctx.run(raw_input(), |ctx| {
                // Panel builders are consumed by `show`, so they are
                // constructed per frame like production does.
                egui::SidePanel::left("nav")
                    .exact_width(180.0)
                    .show(ctx, |_| {});
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |_| {});
                rect = render_diff_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    None,
                    composer_id(),
                );
            });
        }
        let rect = rect.expect("the docked diff panel should be rendered");
        // From the screen's very left edge (over the nav strip) to the AI
        // drawer's left edge — no sliver of the covered surfaces stays
        // visible, and nothing pokes under the drawer.
        assert!(
            rect.left() <= EPS,
            "panel must start at the screen's left edge, got {rect:?}"
        );
        assert!(
            (rect.right() - (SCREEN_W - 460.0)).abs() <= EPS,
            "panel must end at the AI drawer's left edge, got {rect:?}"
        );
    }

    /// The takeover covers ONLY the content display area: the real tab bar
    /// and status bar stay visible in their own slots, so the viewer's rect
    /// starts at the tab bar's bottom edge and ends at the status bar's top
    /// edge (it still spans over the nav sidebar to the screen's left edge).
    /// The bottom action strip exists only while linked to a pending approval
    /// — Apply/Reject ride along, Cancel is gone (closing is the header ✕).
    #[test]
    fn diff_viewer_covers_only_the_content_area() {
        let mk_linked = |pending: Option<String>| -> AiChatHandle {
            Arc::new(Mutex::new(AiChatState {
                diff_viewer: Some(DiffViewerState::single(
                    "/tmp/a.conf",
                    portal::agent::diff::diff_lines("one\ntwo\n", "one\ntwo\n"),
                    pending,
                )),
                ..Default::default()
            }))
        };
        let linked_agent: AgentRunHandle =
            Arc::new(Mutex::new(portal::agent::types::AgentRunState {
                pending: Some(portal::agent::types::PendingApproval::File {
                    call_id: "c1".into(),
                    name: "write_file".into(),
                    scope: portal::agent::types::Scope::Local,
                    path: "/tmp/a.conf".into(),
                    before: "a".into(),
                    after: "b".into(),
                    diff: portal::agent::diff::diff_lines("a", "b"),
                }),
                ..Default::default()
            }));
        let theme = theme();
        let ctx = egui::Context::default();
        let tab_bar_h = 40.0;
        let status_bar_h = 24.0;

        // Renders the viewer under the production panel set (tab bar, status
        // bar, nav, drawer) and returns (viewer rect, painted galley texts
        // with their row heights, painted line segments). Two frames: the
        // Area's first pass is an invisible sizing pass with no painted
        // shapes, so the shapes are read from the second.
        let frame = |chat: &AiChatHandle,
                     agent: Option<&AgentRunHandle>|
         -> (egui::Rect, Vec<(String, f32)>, Vec<[egui::Pos2; 2]>) {
            let mut rect = None;
            let mut out = None;
            // Stroke-less, bar-toned frames — the real app's panels carry no
            // default edge strokes (tab_bar_frame sets Stroke::NONE), so the
            // fake panels must not sneak in stroke lines a real build doesn't
            // have: the seams asserted below can only come from the viewer.
            let bar_frame = || egui::Frame {
                fill: theme.bg_secondary,
                inner_margin: egui::Margin::same(0.0),
                stroke: egui::Stroke::NONE,
                ..Default::default()
            };
            for _ in 0..2 {
                out = Some(ctx.run(raw_input(), |ctx| {
                    egui::TopBottomPanel::top("tab_bar")
                        .exact_height(tab_bar_h)
                        .frame(bar_frame())
                        .show(ctx, |_| {});
                    egui::TopBottomPanel::bottom("status_bar")
                        .exact_height(status_bar_h)
                        .frame(bar_frame())
                        .show(ctx, |_| {});
                    egui::SidePanel::left("nav")
                        .exact_width(180.0)
                        .frame(bar_frame())
                        .show(ctx, |_| {});
                    egui::SidePanel::right("drawer")
                        .exact_width(460.0)
                        .frame(bar_frame())
                        .show(ctx, |_| {});
                    rect = render_diff_viewer(
                        ctx,
                        &theme,
                        crate::ui::Language::English,
                        chat,
                        agent,
                        composer_id(),
                    );
                }));
            }
            let mut texts = Vec::new();
            let mut segs = Vec::new();
            for clipped in out.expect("frames ran").shapes {
                match clipped.shape {
                    egui::epaint::Shape::Text(t) => {
                        if !t.galley.text().trim().is_empty() {
                            texts.push((t.galley.text().to_owned(), t.galley.size().y));
                        }
                    }
                    egui::epaint::Shape::LineSegment { points, .. } => segs.push(points),
                    _ => {}
                }
            }
            (
                rect.expect("the docked diff panel should be rendered"),
                texts,
                segs,
            )
        };

        // Linked: the rect hugs the content display area exactly — no sliver
        // of the tab bar or the status bar is covered — and the action strip
        // offers Apply/Reject, never Cancel.
        let chat = mk_linked(Some("c1".into()));
        let (rect, texts, segs) = frame(&chat, Some(&linked_agent));
        assert!(
            (rect.top() - tab_bar_h).abs() <= EPS,
            "viewer must start at the tab bar's bottom edge, got {rect:?}"
        );
        assert!(
            (rect.bottom() - (SCREEN_H - status_bar_h)).abs() <= EPS,
            "viewer must end at the status bar's top edge, got {rect:?}"
        );
        assert!(
            rect.left() <= EPS,
            "viewer still covers the nav strip: {rect:?}"
        );
        assert!(
            (rect.right() - (SCREEN_W - 460.0)).abs() <= EPS,
            "viewer must end at the AI drawer's left edge, got {rect:?}"
        );
        assert!(
            texts.iter().any(|(t, _)| t == "Apply") && texts.iter().any(|(t, _)| t == "Reject"),
            "linked viewer must offer Apply/Reject, got {texts:?}"
        );
        assert!(
            !texts.iter().any(|(t, _)| t == "Cancel"),
            "the bottom Cancel button must be gone — closing is the header ✕"
        );
        // The header is quiet chrome: the title renders below the old
        // FONT_BASE height (which measured 15 here) and the file info line
        // stays smaller than the title.
        let title_h = texts
            .iter()
            .find(|(t, _)| t == "Changes")
            .map(|(_, h)| *h)
            .unwrap_or_else(|| panic!("the viewer title is missing, texts: {texts:?}"));
        let path_h = texts
            .iter()
            .find(|(t, _)| t == "/tmp/a.conf")
            .map(|(_, h)| *h)
            .unwrap_or_else(|| panic!("the header path label is missing, texts: {texts:?}"));
        assert!(
            title_h < 15.0,
            "the viewer title must render below the old FONT_BASE height, got {title_h}"
        );
        assert!(
            path_h < title_h,
            "header file info must render smaller than the title, path {path_h} vs title {title_h}"
        );
        // The viewer's surfaces share the bars' tone (list column, header and
        // footer are all the secondary fill), so without seams the takeover
        // would melt into the tab bar above and the status bar below — the
        // list column needs its boundary against the nav too. egui's panels
        // themselves paint dim full-screen edge hairlines (show_separator_line
        // defaults on), so only accept a segment that spans exactly the
        // viewer's width — that can only be ours.
        let edge_seam = |y: f32| -> bool {
            segs.iter().any(|[a, b]| {
                (a.y - y).abs() <= EPS
                    && (b.y - y).abs() <= EPS
                    && (a.x - rect.left()).abs() <= EPS
                    && (b.x - rect.right()).abs() <= EPS
            })
        };
        assert!(
            edge_seam(rect.top()),
            "viewer needs a separating seam against the tab bar above, segs: {segs:?}"
        );
        assert!(
            edge_seam(rect.bottom()),
            "viewer needs a separating seam against the status bar below, segs: {segs:?}"
        );

        // Unlinked (browsing a historical diff): no action strip at all.
        let chat = mk_linked(None);
        let (_, texts, _) = frame(&chat, None);
        assert!(
            !texts
                .iter()
                .any(|(t, _)| t == "Apply" || t == "Reject" || t == "Cancel"),
            "unlinked viewer must not render an action strip, got {texts:?}"
        );
    }

    /// The viewer's diff lines join the drawer-wide selection capture: a drag
    /// across two lines snapshots the composed text (one span per line, joined
    /// with newlines, diff prefixes included) — the snapshot the right-click
    /// menu's send-to-AI / copy items act on. Mirrors render_ai_drawer's
    /// bracket: begin_frame → render (transcript + viewer) → end_frame.
    #[test]
    fn diff_lines_join_the_selection_capture() {
        let mk = |content: &str| portal::agent::diff::diff_lines(content, content);
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState::single(
                "/tmp/a.conf",
                mk("alpha\nbeta\n"),
                None,
            )),
            ..Default::default()
        }));
        let theme = theme();
        let ctx = egui::Context::default();

        // One frame of the viewer under the production capture bracket.
        // Returns the screen positions of the rendered diff-line galleys.
        let frame = |input: egui::RawInput| -> Vec<(String, egui::Pos2)> {
            let mut texts = Vec::new();
            let out = ctx.clone().run(input, |ctx| {
                crate::ui::views::ai_markdown::SelectionCapture::begin_frame(ctx);
                let _ = render_diff_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    None,
                    composer_id(),
                );
                crate::ui::views::ai_markdown::SelectionCapture::end_frame(ctx);
            });
            for clipped in out.shapes {
                if let egui::epaint::Shape::Text(t) = clipped.shape {
                    let txt = t.galley.text().to_owned();
                    if txt.trim() == "alpha" || txt.trim() == "beta" {
                        texts.push((txt, t.pos));
                    }
                }
            }
            texts
        };

        // Frame 1 is the invisible Area sizing pass; shapes arrive on frame 2.
        let _ = frame(raw_input());
        let texts = frame(raw_input());
        let alpha = texts
            .iter()
            .find(|(t, _)| t.trim() == "alpha")
            .map(|(_, p)| *p)
            .expect("the alpha line must render");
        let beta = texts
            .iter()
            .find(|(t, _)| t.trim() == "beta")
            .map(|(_, p)| *p)
            .expect("the beta line must render");

        // Press on the first glyph of "alpha", drag onto "beta", release.
        let mut input = raw_input();
        input.events.push(egui::Event::PointerButton {
            pos: alpha + egui::vec2(2.0, 2.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        });
        frame(input);
        let mut input = raw_input();
        input
            .events
            .push(egui::Event::PointerMoved(beta + egui::vec2(60.0, 2.0)));
        frame(input);
        let mut input = raw_input();
        input.events.push(egui::Event::PointerButton {
            pos: beta + egui::vec2(60.0, 2.0),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        });
        frame(input);

        let snap = crate::ui::views::ai_markdown::SelectionCapture::snapshot(&ctx)
            .expect("the drag across two diff lines must capture a selection");
        assert_eq!(
            snap, " alpha\n beta",
            "diff lines compose with newline joins, prefixes included"
        );
        crate::ui::views::ai_markdown::SelectionCapture::consume(&ctx);
    }

    /// The list column takes the nav sidebar's exact width: the sidebar
    /// formula measures the SCREEN (1600px → clamped 200), not the viewer
    /// panel — a panel-relative measure would render the list at ~159 on a
    /// 1140px viewer, visibly narrower than the sidebar it replaces.
    #[test]
    fn list_column_matches_the_nav_sidebar_width() {
        let mk = |content: &str| portal::agent::diff::diff_lines(content, content);
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState::single("/tmp/a.conf", mk("a\nb\n"), None)),
            ..Default::default()
        }));
        let theme = theme();
        let ctx = egui::Context::default();
        let mut input = raw_input();
        input.screen_rect = Some(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(1600.0, 800.0),
        ));
        // The nav sidebar at this width (the formula nav_panel.rs uses).
        let nav_w = (1600.0_f32 * 0.14).clamp(150.0, 200.0);

        let mut segs = Vec::new();
        // Stroke-less bar-toned frames (as the real app's panels render) AND
        // suppressed edge hairlines — otherwise the fake panels' default
        // frame strokes at the same x would impersonate the viewer's
        // list/body seam.
        let bar_frame = || egui::Frame {
            fill: theme.bg_secondary,
            inner_margin: egui::Margin::same(0.0),
            stroke: egui::Stroke::NONE,
            ..Default::default()
        };
        for _ in 0..2 {
            let out = ctx.run(input.clone(), |ctx| {
                egui::TopBottomPanel::top("tab_bar")
                    .exact_height(40.0)
                    .frame(bar_frame())
                    .show_separator_line(false)
                    .show(ctx, |_| {});
                egui::TopBottomPanel::bottom("status_bar")
                    .exact_height(24.0)
                    .frame(bar_frame())
                    .show_separator_line(false)
                    .show(ctx, |_| {});
                egui::SidePanel::left("nav")
                    .exact_width(nav_w)
                    .frame(bar_frame())
                    .show_separator_line(false)
                    .show(ctx, |_| {});
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .frame(bar_frame())
                    .show_separator_line(false)
                    .show(ctx, |_| {});
                let _ = render_diff_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    None,
                    composer_id(),
                );
            });
            for clipped in out.shapes {
                if let egui::epaint::Shape::LineSegment { points, .. } = clipped.shape {
                    segs.push(points);
                }
            }
        }
        // The list/body seam must sit exactly at the sidebar width. The fake
        // panels' own edge hairlines sit at half-pixel offsets (egui rounds
        // them −1.0px, e.g. 199.5 for a 200px nav), so a tight 0.25 tolerance
        // accepts only the viewer's seam, which lands exactly on nav_w.
        assert!(
            segs.iter()
                .any(|[a, b]| a.x == b.x && (a.x - nav_w).abs() < 0.25 && a.y < 800.0 && b.y > 0.0),
            "the list/body seam must sit at the nav sidebar's width {nav_w}, segs: {segs:?}"
        );
    }

    /// The diff row highlight bands must stay inside the body pane: the
    /// scroll content's clip rect is padded with the visuals'
    /// clip_rect_margin on every side, so measuring the bands against it
    /// bleeds them ~3px past the pane's right edge onto the drawer side.
    #[test]
    fn diff_row_tint_stays_inside_the_body() {
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState::single(
                "/tmp/a.conf",
                // Identical sides would diff to all-context lines; a real
                // addition is what paints the band this test pins.
                portal::agent::diff::diff_lines("one\n", "one\ntwo\n"),
                None,
            )),
            ..Default::default()
        }));
        let theme = theme();
        let ctx = egui::Context::default();
        // The band color render_diff_gutter paints for added lines.
        let band = egui::Color32::from_rgba_unmultiplied(
            theme.green.r(),
            theme.green.g(),
            theme.green.b(),
            26,
        );

        let mut out = None;
        // The viewer is an Area, and egui Areas fade in — with a time-less
        // RawInput the fade animation never advances and every shape's alpha
        // stays stuck at half, so step real time across the frames.
        for i in 0..10 {
            let mut input = raw_input();
            input.time = Some(i as f64 * 0.1);
            out = Some(ctx.run(input, |ctx| {
                egui::TopBottomPanel::top("tab_bar")
                    .exact_height(40.0)
                    .show(ctx, |_| {});
                egui::TopBottomPanel::bottom("status_bar")
                    .exact_height(24.0)
                    .show(ctx, |_| {});
                egui::SidePanel::left("nav")
                    .exact_width(180.0)
                    .show(ctx, |_| {});
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |_| {});
                let _ = render_diff_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    None,
                    composer_id(),
                );
            }));
        }
        let viewer_right = SCREEN_W - 460.0;
        let mut bands = 0;
        for clipped in out.expect("frames ran").shapes {
            if let egui::epaint::Shape::Rect(r) = clipped.shape {
                if r.fill == band {
                    bands += 1;
                    assert!(
                        r.rect.right() <= viewer_right + EPS,
                        "an added-line band sticks out of the body pane: right edge {} vs limit {viewer_right}",
                        r.rect.right()
                    );
                }
            }
        }
        assert!(
            bands > 0,
            "no added-line bands found — harness premise broken"
        );
    }

    /// The list column must behave like the surface it stands in for: rows
    /// start below the nav sidebar's 32px head inset, each row is two-line
    /// (file NAME on the first line, change stats right-aligned below it),
    /// and a name too long is middle-truncated to the column width instead
    /// of pushing past the edge (painter text neither wraps nor clips).
    #[test]
    fn diff_viewer_list_fits_the_sidebar_slot() {
        let long = format!(
            "/Users/demo/work/{}",
            "an-extremely-long-file-name-that-will-not-fit-the-list-column.rs"
        );
        let mk = |content: &str| portal::agent::diff::diff_lines(content, content);
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState {
                files: vec![
                    DiffViewerFile {
                        path: long,
                        diff: Arc::new(mk("a\nb\n")),
                    },
                    DiffViewerFile {
                        path: "/tmp/two.rs".into(),
                        diff: Arc::new(mk("c\n")),
                    },
                ],
                selected: 0,
                pending_call_id: None,
            }),
            ..Default::default()
        }));
        let theme = theme();
        let ctx = egui::Context::default();

        // No outboard panels: the viewer takes the whole 1000px screen, so
        // the list column is the sidebar slot (clamp(1000*0.14, 150, 200)).
        let list_right = (SCREEN_W * 0.14).clamp(150.0, 200.0);
        let mut shapes = Vec::new();
        let mut row0 = None;
        for _ in 0..2 {
            let out = ctx.run(raw_input(), |ctx| {
                let _ = render_diff_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    None,
                    composer_id(),
                );
            });
            shapes = out.shapes;
            row0 = ctx
                .read_response(egui::Id::new("ai_diff_viewer_file_row").with(0))
                .map(|r| r.rect);
        }
        // Top inset: the first row clears the nav sidebar's 32px head margin.
        let row0 = row0.expect("the file list must render");
        assert!(
            row0.top() >= 32.0 - EPS,
            "first row must start below the sidebar's 32px head inset, got {row0:?}"
        );
        // Width + name-only: every text galley that starts inside the list
        // column must be a bare file name (no separators) and must end
        // inside the column.
        for clipped in &shapes {
            if let egui::epaint::Shape::Text(t) = &clipped.shape {
                let r = egui::Rect::from_min_size(t.pos, t.galley.size());
                if !t.galley.text().is_empty() && r.left() < list_right {
                    assert!(
                        !t.galley.text().contains('/'),
                        "the list shows file names only, got {:?}",
                        t.galley.text()
                    );
                    assert!(
                        r.right() <= list_right + EPS,
                        "list text {:?} overflows the column: right edge {}, limit {list_right}",
                        t.galley.text(),
                        r.right()
                    );
                }
            }
        }
        // Two-line row: the name rides the first line, the stats a second
        // line below it — not squeezed onto one baseline.
        let in_row: Vec<(String, egui::Rect)> = shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::epaint::Shape::Text(t) if !t.galley.text().is_empty() => {
                    let r = egui::Rect::from_min_size(t.pos, t.galley.size());
                    (r.left() >= row0.left()
                        && r.top() >= row0.top()
                        && r.bottom() <= row0.bottom() + EPS)
                        .then(|| (t.galley.text().to_owned(), r))
                }
                _ => None,
            })
            .collect();
        let name_r = in_row
            .iter()
            .find(|(t, _)| !t.starts_with('+'))
            .map(|(_, r)| *r)
            .unwrap_or_else(|| panic!("row name text missing, texts in row: {in_row:?}"));
        let stats_r = in_row
            .iter()
            .find(|(t, _)| t.starts_with('+') && t.contains('−'))
            .map(|(_, r)| *r)
            .unwrap_or_else(|| panic!("row stats text missing, texts in row: {in_row:?}"));
        assert!(
            stats_r.top() >= name_r.bottom() - EPS,
            "stats must ride a second line below the name, name {name_r:?} stats {stats_r:?}"
        );
    }

    /// The viewer's left column lists every file; clicking a row switches
    /// the selection (the right column then renders that file's diff).
    #[test]
    fn viewer_lists_files_and_switches_on_click() {
        let mk = |content: &str| portal::agent::diff::diff_lines(content, content);
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState {
                files: vec![
                    DiffViewerFile {
                        path: "/tmp/one.rs".into(),
                        diff: Arc::new(mk("one\n")),
                    },
                    DiffViewerFile {
                        path: "/tmp/two.rs".into(),
                        diff: Arc::new(mk("two\n")),
                    },
                    DiffViewerFile {
                        path: "/tmp/three.rs".into(),
                        diff: Arc::new(mk("three\n")),
                    },
                ],
                selected: 0,
                pending_call_id: None,
            }),
            ..Default::default()
        }));
        let theme = theme();
        let ctx = egui::Context::default();

        // Each list row carries a stable id, so the test queries its rect
        // directly (`read_response`) instead of guessing layout geometry.
        // Frame 1 is the window's invisible sizing pass — rects may still
        // shift on the first real pass, so read them only after frame 2.
        let _ = ctx.run(raw_input(), |ctx| {
            let _ = render_diff_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                None,
                composer_id(),
            );
        });
        let _ = ctx.run(raw_input(), |ctx| {
            let _ = render_diff_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                None,
                composer_id(),
            );
        });
        for idx in 0..3 {
            assert!(
                ctx.read_response(egui::Id::new("ai_diff_viewer_file_row").with(idx))
                    .is_some(),
                "the file list must render one row per file (row {idx} missing)"
            );
        }
        let click_at = ctx
            .read_response(egui::Id::new("ai_diff_viewer_file_row").with(2))
            .expect("third file row must exist")
            .rect
            .center();

        // Frames 2-3: press and release the third row.
        let mut pressed_input = raw_input();
        pressed_input.events.push(egui::Event::PointerButton {
            pos: click_at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        let _ = ctx.run(pressed_input, |ctx| {
            let _ = render_diff_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                None,
                composer_id(),
            );
        });
        let mut released_input = raw_input();
        released_input.events.push(egui::Event::PointerButton {
            pos: click_at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let _ = ctx.run(released_input, |ctx| {
            let _ = render_diff_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                None,
                composer_id(),
            );
        });
        let sel = chat
            .lock()
            .unwrap()
            .diff_viewer
            .as_ref()
            .expect("viewer must stay open")
            .selected;
        assert_eq!(sel, 2, "clicking a list row must switch the selection");
        let state = chat.lock().unwrap().diff_viewer.clone().unwrap();
        assert_eq!(
            state.files[state.selected.min(state.files.len() - 1)].path,
            "/tmp/three.rs"
        );
    }

    /// Apply/Reject in the viewer appear ONLY while it is linked to the
    /// still-pending approval with the same call id — never for browsed
    /// historical diffs, mismatched ids, or no pending approval.
    #[test]
    fn viewer_links_only_to_the_matching_pending_approval() {
        let agent: AgentRunHandle = Arc::new(Mutex::new(portal::agent::types::AgentRunState {
            pending: Some(portal::agent::types::PendingApproval::File {
                call_id: "c1".into(),
                name: "write_file".into(),
                scope: portal::agent::types::Scope::Local,
                path: "/tmp/a.conf".into(),
                before: "a".into(),
                after: "b".into(),
                diff: portal::agent::diff::diff_lines("a", "b"),
            }),
            ..Default::default()
        }));
        assert!(viewer_linked(Some(&agent), &Some("c1".into())));
        assert!(!viewer_linked(Some(&agent), &Some("other".into())));
        assert!(!viewer_linked(Some(&agent), &None));
        assert!(!viewer_linked(None, &Some("c1".into())));
    }

    // ── TEMPORARY visual-review helper (delete after use) ──────────────────
    // Renders the docked diff panel exactly as production shows it (AI drawer
    // open beside it), rasterizes the tessellation with a minimal software
    // rasterizer, and dumps a PNG for eyeballing.
    #[test]
    #[ignore = "manual: cargo test --bins portal dump_diff_panel -- --ignored"]
    fn dump_diff_panel_screenshot() {
        use std::collections::HashMap;

        const W: usize = 1400;
        const H: usize = 900;

        let before = "fn main() {\n    let x = compute(1);\n    let y = compute(x);\n    println!(\"{y}\");\n}\n\nstruct Config {\n    name: String,\n    retries: u32,\n}\n\nimpl Config {\n    fn load() -> Self {\n        Self { name: String::new(), retries: 3 }\n    }\n}\n";
        let after = "fn main() {\n    let x = compute(1);\n    let y = compute(x)?;\n    println!(\"{y}\");\n    tracing::info!(\"done\");\n}\n\nstruct Config {\n    name: String,\n    retries: u32,\n    timeout_ms: u64,\n}\n\nimpl Config {\n    fn load(path: &str) -> Self {\n        Self { name: path.into(), retries: 3 }\n    }\n}\n";
        let d0 = portal::agent::diff::diff_lines(before, after);
        let d1 = portal::agent::diff::diff_lines(
            "services:\n  web:\n    image: nginx\n",
            "services:\n  web:\n    image: nginx:1.27\n    restart: unless-stopped\n",
        );
        let d2 = portal::agent::diff::diff_lines(
            "# readme\n\nhello\n",
            "# readme\n\nhello world\n\ngoodbye\n",
        );
        let chat: AiChatHandle = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(DiffViewerState {
                files: vec![
                    DiffViewerFile {
                        path: "/Users/demo/work/portal/src/main.rs".into(),
                        diff: Arc::new(d0),
                    },
                    DiffViewerFile {
                        path: "/Users/demo/work/portal/deploy/docker-compose.yml".into(),
                        diff: Arc::new(d1),
                    },
                    DiffViewerFile {
                        path: "/Users/demo/work/portal/README.md".into(),
                        diff: Arc::new(d2),
                    },
                ],
                selected: 0,
                pending_call_id: None,
            }),
            ..Default::default()
        }));

        let theme = theme();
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
                // Mimic production: the nav sidebar and the AI drawer claim
                // the outboard strips; the diff panel fills everything left
                // of the drawer, nav included.
                egui::SidePanel::left("nav")
                    .exact_width(180.0)
                    .show(ctx, |_| {});
                egui::SidePanel::right("ai_drawer")
                    .exact_width(460.0)
                    .resizable(false)
                    .show(ctx, |_| {});
                let _ = render_diff_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    None,
                    composer_id(),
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
                            .map(|&a| egui::Color32::from_white_alpha((a * 255.0).round() as u8))
                            .collect(),
                    ),
                };
                if let Some([ox, oy]) = delta.pos {
                    // Patch in place (partial update).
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

        // Minimal software rasterizer: barycentric, nearest texture sampling,
        // alpha-over onto an opaque background. No AA — good enough to judge
        // layout and colors.
        let mut buf = vec![egui::Color32::from_rgb(255, 0, 255); W * H];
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
                        // egui vertex colors are PREMULTIPLIED; image pixels
                        // are straight. Convert the texture sample to
                        // premultiplied, modulate by the vertex color, then
                        // premultiplied-over onto the (opaque) buffer.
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
                        // straight tex * premult vertex → premultiplied source.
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
                        buf[dst] =
                            egui::Color32::from_rgb(mix(d.r(), sr), mix(d.g(), sg), mix(d.b(), sb));
                    }
                }
            }
        }

        let img = image::RgbaImage::from_fn(W as u32, H as u32, |x, y| {
            let c = buf[y as usize * W + x as usize];
            image::Rgba([c.r(), c.g(), c.b(), 255])
        });
        img.save("/tmp/diff_panel.png").expect("save png");
    }
}
