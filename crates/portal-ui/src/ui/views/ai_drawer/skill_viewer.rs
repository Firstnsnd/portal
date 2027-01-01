//! The full-window skill browser: covers the nav sidebar AND the tab area
//! while open — at the diff viewer's position — with the library as its
//! left column and routes Ask back to the composer. The shell mirrors the
//! diff viewer deliberately (`diff_viewer.rs` is the structural template,
//! not a shared abstraction — that surface is polished and stays
//! untouched); the content is skill-specific: the library list, a
//! Source/Rendered body toggle, mono source lines or markdown rendering of
//! the selected skill file.
//!
//! Opened from the composer's corner entry (see [`super::skills`]) — this
//! takeover IS the browser, there is no drawer overlay underneath it, and
//! the header ✕ closes it back to the conversation. The Ask button folds
//! through [`super::skills::apply_skill_pick`]: prefill + viewer closed.
//! Like the diff viewer, every rendered line joins the drawer-wide
//! selection capture, so a drag selects source text and the right-click
//! menu offers send-to-AI / copy.

use eframe::egui;

use crate::ui::icons::{self, Icon, IconStyle};
use crate::ui::state::ai_chat::{AiChatHandle, SkillViewerItem};
use crate::ui::theme::ThemeColors;
use crate::ui::tokens as tk;
use crate::ui::widgets;
use portal::agent::skill_files::SkillFile;

use super::diff_viewer::{fit_middle, VIEWER_LINE_CAP};
use super::shared::{message_menu, shorten_path, thin_floating_scroll, PAD};
use super::skills::apply_skill_pick;

/// A snapshot of the viewer state: everything the draw pass needs, cloned
/// under one short lock so the lock never spans a draw. Bodies stay in the
/// state; only the selected one is cloned out (≤ the cap — cloning all
/// bodies every frame would memcpy the whole library per frame).
struct Snapshot {
    metas: Vec<SkillFile>,
    selected: usize,
    raw: bool,
    body: String,
    name: String,
    path: String,
}

/// Build the viewer state for a library snapshot, reading every body
/// eagerly: the library lists LOCAL skills only (≤40 small markdown files),
/// and this runs once per click — never per frame, never under the state
/// lock. A file that cannot be read (deleted between scan and click,
/// permission) yields an empty body; non-UTF-8 bytes decode lossily
/// (replacement chars) so a damaged file still shows what it has — the
/// viewer then shows the no-content note instead of lines only when
/// nothing was readable at all.
pub(super) fn open_state(
    skills: &[SkillFile],
    selected: usize,
) -> portal::model::ai_chat::SkillViewerState {
    let items = skills
        .iter()
        .map(|meta| SkillViewerItem {
            meta: meta.clone(),
            body: read_skill_body(&meta.path),
        })
        .collect();
    portal::model::ai_chat::SkillViewerState::open(items, selected)
}

/// Read a skill body from local disk, capped so a pathological file cannot
/// stall the UI. The read itself is bounded — `File::open` + `take` stops
/// at the chars→bytes upper bound (UTF-8: at most 4 bytes per char, plus 3
/// bytes of slack for a clipped multibyte tail) instead of slurping a
/// gigabyte-scale file before capping. Pure in behavior for tests: a
/// missing path degrades to an empty body, never a panic.
fn read_skill_body(path: &str) -> String {
    use std::io::Read as _;
    let max_bytes = portal::agent::tools::MAX_TOOL_RESULT_CHARS as u64 * 4 + 3;
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return String::new(),
    };
    let mut buf = Vec::new();
    if file.take(max_bytes).read_to_end(&mut buf).is_err() {
        return String::new();
    }
    cap_body(&String::from_utf8_lossy(&buf))
}

/// The ScrollArea salt for a viewer body face, carrying the selected file's
/// path: a fixed salt would keep the old scroll offset when the left column
/// switches selection — new content, stale position. The face string keeps
/// the raw and markdown layouts distinct sibling salts (they render in the
/// same child Ui slot and would otherwise collide).
fn body_salt(face: &str, path: &str) -> egui::Id {
    egui::Id::new("ai_skill_viewer_body").with(face).with(path)
}

/// Cap a body to its first [`portal::agent::tools::MAX_TOOL_RESULT_CHARS`]
/// chars — the same budget a load_skill result is held to, so the viewer
/// never renders more than the model would ever load. The line cap + tail
/// note at render time report the rest.
fn cap_body(s: &str) -> String {
    let max = portal::agent::tools::MAX_TOOL_RESULT_CHARS;
    if s.chars().count() <= max {
        return s.to_owned();
    }
    s.chars().take(max).collect()
}

/// The composer endpoints a selectable surface needs to offer send-to-AI:
/// where to focus and where to stash the text the menu collected. Same
/// shape as the diff viewer's sink (deliberately duplicated — sharing it
/// would couple the two takeovers' modules for two fields).
struct ComposerSink<'a> {
    id: egui::Id,
    wanted: &'a mut Option<String>,
}

/// The takeover itself: returns the covered rect while it is drawn (`None`
/// when there is nothing to render — also a test hook). Yields to the diff
/// viewer: when that takeover is open the same frame, this one draws
/// nothing and leaves its state untouched.
pub(super) fn render_skill_viewer(
    ctx: &egui::Context,
    theme: &ThemeColors,
    lang: crate::ui::Language,
    chat: &AiChatHandle,
    composer_id: egui::Id,
    open_wanted: &mut bool,
) -> Option<egui::Rect> {
    // Snapshot under one short lock, then drop it before drawing: the row
    // clicks and footer buttons re-lock, and the lock must never span a
    // draw pass.
    let snap = {
        let Ok(st) = chat.lock() else {
            return None;
        };
        // Mutual exclusion with the diff viewer: two Middle-order takeovers
        // would stack into a mess. The guard is here (not just at the call
        // site) so it is headless-testable, and it deliberately does NOT
        // clear this viewer — the diff viewer closing must hand the takeover
        // back to an open skill viewer, not swallow it.
        if st.diff_viewer.is_some() {
            return None;
        }
        let v = st.skill_viewer.as_ref()?;
        // An empty library stays open: the takeover is the browser, so it
        // must render (empty column + the no-content note), not vanish —
        // the ✕ is the only exit.
        let selected = v.selected.min(v.items.len().saturating_sub(1));
        let item = v.items.get(selected);
        Snapshot {
            metas: v.items.iter().map(|i| i.meta.clone()).collect(),
            selected,
            raw: v.raw,
            body: item.map(|i| i.body.clone()).unwrap_or_default(),
            name: item.map(|i| i.meta.name.clone()).unwrap_or_default(),
            path: item.map(|i| i.meta.path.clone()).unwrap_or_default(),
        }
    };

    // Geometry: identical to the diff viewer's — the content display area,
    // everything left of the AI drawer between the tab bar and the status
    // bar, re-covering the nav sidebar from the screen's left edge. The
    // rect is recomputed every frame, so window resizes are absorbed.
    let screen = ctx.screen_rect();
    let avail = ctx.available_rect();
    let panel_rect = egui::Rect::from_min_max(
        egui::pos2(screen.left(), avail.top()),
        egui::pos2(avail.right(), avail.bottom()),
    );

    let mut close = false;
    let mut ask = false;
    // Row clicks and the toggle report through flags: the lock choreography
    // forbids taking the chat lock inside the Area closure while drawing.
    let mut picked = None;
    let mut want_raw: Option<bool> = None;
    // A source line's menu may ask to send text to the AI; collected while
    // drawing, consumed right after (same newline-join semantics as the
    // transcript and the diff viewer).
    let mut composer_wanted: Option<String> = None;
    let mut composer = ComposerSink {
        id: composer_id,
        wanted: &mut composer_wanted,
    };
    let content_rect = panel_rect;

    // An Area, not a SidePanel: egui panels can never overlap another panel,
    // and covering the nav sidebar is the point. Middle order — above the
    // covered panels, below the modals, tooltips and the orb.
    let _ = egui::Area::new(egui::Id::new("ai_skill_panel"))
        .order(egui::Order::Middle)
        .movable(false)
        .fixed_pos(panel_rect.min)
        .show(ctx, |ui| {
            ui.allocate_new_ui(egui::UiBuilder::new().max_rect(panel_rect), |ui| {
                // Sidebar-toned base: the list column, header and footer
                // inherit it; only the body paints over it (terminal tone).
                ui.painter()
                    .rect_filled(panel_rect, 0.0, theme.bg_secondary);
                // Seams against the real bars: same-tone surfaces would melt
                // into the tab bar above and the status bar below (egui's
                // `ui.separator` is invisible app-wide — hand-painted line).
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
                // Sidebar slot: the exact width formula the nav sidebar uses,
                // measured against the SCREEN width (diff viewer precedent —
                // a panel-relative measure renders narrower than the sidebar
                // it stands in for).
                let sidebar_w = (screen.width() * 0.14).clamp(150.0, 200.0);
                let list_rect = egui::Rect::from_min_max(
                    panel_rect.min,
                    egui::pos2(panel_rect.left() + sidebar_w, panel_rect.bottom()),
                );
                let right_rect = egui::Rect::from_min_max(
                    egui::pos2(list_rect.right(), panel_rect.top()),
                    panel_rect.max,
                );
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(list_rect), |ui| {
                    egui::Frame::none()
                        // Top inset matches the nav sidebar's 32px head margin,
                        // so the first row starts where the nav's first button
                        // would.
                        .inner_margin(egui::Margin {
                            left: 6.0,
                            right: 6.0,
                            top: 32.0,
                            bottom: 6.0,
                        })
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                // Distinct salt from the body's scroll areas:
                                // sibling child Uis share default stable ids,
                                // so the default "scroll_area" salt would
                                // collide.
                                .id_salt("ai_skill_viewer_list")
                                .auto_shrink([false, true])
                                .max_height(list_rect.height())
                                .show(ui, |ui| {
                                    for (idx, meta) in snap.metas.iter().enumerate() {
                                        if skill_row(ui, theme, meta, idx == snap.selected, idx) {
                                            picked = Some(idx);
                                        }
                                    }
                                });
                        });
                });
                // Hairline seam between the sidebar slot and the content
                // slot, mirroring the window's own sidebar edge. Full height
                // so it meets the bar seams as clean corners.
                ui.painter().line_segment(
                    [
                        egui::pos2(right_rect.left(), panel_rect.top()),
                        egui::pos2(right_rect.left(), panel_rect.bottom()),
                    ],
                    seam,
                );
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(right_rect), |ui| {
                    // Header dock: title + ✕ on the first row, the selected
                    // skill's path and the Source/Rendered toggle on the
                    // second (drawer-header look) — occupying the tab bar's
                    // slot.
                    egui::TopBottomPanel::top("ai_skill_header")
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
                                    egui::RichText::new(lang.t("skills"))
                                        .color(theme.fg_primary)
                                        .size(tk::FONT_MD)
                                        .strong(),
                                );
                                // Library size, right after the title — the
                                // count the old drawer strip's title row
                                // carried.
                                ui.label(
                                    egui::RichText::new(snap.metas.len().to_string())
                                        .color(theme.fg_dim)
                                        .size(tk::FONT_XS),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if close_icon_button(ui, theme)
                                            .on_hover_text(lang.t("skill_viewer_close"))
                                            .clicked()
                                        {
                                            close = true;
                                        }
                                    },
                                );
                            });
                            // Second line (selected skill's path + the
                            // Source/Rendered toggle) only makes sense with
                            // a selection — an empty library has no path to
                            // show.
                            if !snap.metas.is_empty() {
                                ui.add_space(2.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(shorten_path(&snap.path, 64))
                                            .color(theme.fg_primary)
                                            .size(tk::FONT_SM)
                                            .strong()
                                            .monospace(),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if let Some(raw_new) = view_toggle(
                                                ui,
                                                theme,
                                                lang,
                                                snap.raw,
                                                egui::Id::new("skill_view_toggle"),
                                            ) {
                                                want_raw = Some(raw_new);
                                            }
                                        },
                                    );
                                });
                            }
                        });
                    ui.separator();

                    // Footer docked at the bottom FIRST: it claims its natural
                    // height, everything above it belongs to the body. Always
                    // present — Ask is this footer's single affirmative action
                    // (nothing destructive is on offer, so primary, not the
                    // diff viewer's danger Apply), and the folder shortcut
                    // rides along. The shell is the tab bar's own frame.
                    egui::TopBottomPanel::bottom("ai_skill_footer")
                        .resizable(false)
                        .frame(crate::ui::views::tab_view::tab_bar_frame(theme))
                        .show_inside(ui, |ui| {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add(widgets::secondary_button(
                                            lang.t("skills_open_folder_btn"),
                                            theme,
                                        ))
                                        .clicked()
                                    {
                                        *open_wanted = true;
                                    }
                                    if ui
                                        .add(widgets::primary_button(
                                            lang.t("skill_viewer_ask"),
                                            theme,
                                        ))
                                        .clicked()
                                    {
                                        ask = true;
                                    }
                                },
                            );
                        });

                    // Body: the exact remainder after both docks — the tab
                    // content area's slot, terminal-toned. An empty library
                    // gets its own face: the "where skills live" hint, not
                    // the misleading no-content note.
                    let body_rect = ui.available_rect_before_wrap();
                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(body_rect), |ui| {
                        if snap.metas.is_empty() {
                            render_empty_library(ui, theme, lang, open_wanted);
                        } else {
                            render_skill_body(
                                ui,
                                theme,
                                lang,
                                &snap.body,
                                &snap.path,
                                snap.raw,
                                body_rect.width(),
                                body_rect.height(),
                                &mut composer,
                            );
                        }
                    });
                });
            });
        });

    // A source line's right-click menu asked to send text to the AI: drop it
    // onto the composer draft (newline-joined onto any existing text) and
    // focus it — the same handling the transcript bubbles and diff lines
    // get, run here because the composer dock already persisted its draft
    // this frame.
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
            if let Some(v) = &mut st.skill_viewer {
                v.selected = idx.min(v.items.len().saturating_sub(1));
            }
        }
    }
    if let Some(raw_new) = want_raw {
        if let Ok(mut st) = chat.lock() {
            if let Some(v) = &mut st.skill_viewer {
                v.raw = raw_new;
            }
        }
    }
    if ask {
        if let Ok(mut st) = chat.lock() {
            // apply_skill_pick does the fold: prefill + drawer open, then
            // the viewer closes on top of that.
            apply_skill_pick(&mut st, &lang, &snap.name);
            st.skill_viewer = None;
        }
    }
    if close {
        if let Ok(mut st) = chat.lock() {
            st.skill_viewer = None;
        }
    }
    Some(content_rect)
}

/// The header's ✕: the drawer header's exact X face (16px click square,
/// TAB glyph, hover wash + recolor) with an explicit interact id —
/// `widgets::icon_button` hashes its position, which would leave headless
/// tests unable to find the button (an explicit id is position-independent).
fn close_icon_button(ui: &mut egui::Ui, theme: &ThemeColors) -> egui::Response {
    let side = IconStyle::TAB.size.max(16.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
    let resp = ui.interact(
        rect,
        egui::Id::new("skill_viewer_close_btn"),
        egui::Sense::click(),
    );
    let color = if resp.hovered() {
        theme.fg_primary
    } else {
        theme.fg_dim
    };
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, tk::RADIUS_CONTROL, theme.hover_bg);
    }
    icons::paint_in_rect(ui.painter(), rect, Icon::X, IconStyle::TAB, color);
    resp
}

/// One row of the viewer's list column: the diff viewer's list-row shape
/// (40px strip, standard washes, stable id for headless tests) with skill
/// content — the name on the first line (mono, middle-truncated), the
/// description on the second (proportional dim: prose follows the house
/// convention, not mono). Painter text neither wraps nor clips, so both
/// lines are middle-truncated and can never push past the column edge.
/// Returns whether the row was clicked.
fn skill_row(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    meta: &SkillFile,
    selected: bool,
    idx: usize,
) -> bool {
    let row_h = 40.0;
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, row_h), egui::Sense::hover());
    let row = ui.interact(
        rect,
        egui::Id::new("skill_viewer_row").with(idx),
        egui::Sense::click(),
    );
    // Same washes as every other selectable list: flat accent tint when
    // selected, flat hover_bg otherwise.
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
    ui.painter().text(
        egui::pos2(rect.left() + 6.0, rect.top() + 6.0),
        egui::Align2::LEFT_TOP,
        fit_middle(ui, &meta.name, w - 12.0, &name_font),
        name_font,
        theme.fg_primary,
    );
    let desc = meta.description.trim();
    if !desc.is_empty() {
        let desc_font = egui::FontId::proportional(tk::FONT_XS);
        ui.painter().text(
            egui::pos2(rect.left() + 6.0, rect.bottom() - 5.0),
            egui::Align2::LEFT_BOTTOM,
            fit_middle(ui, desc, w - 12.0, &desc_font),
            desc_font,
            theme.fg_dim,
        );
    }
    ui.add_space(2.0);
    row.clicked()
}

/// The header's Source/Rendered face toggle — the shell of the drawer
/// header's `mode_switch` (input_bg rounded strip, measured segment widths,
/// explicit interact ids) with a static accent thumb: no lock, no
/// animation, the active side just paints. Returns `Some(new_raw)` when the
/// inactive segment was clicked (`Some` only on a real switch — clicking
/// the active side is a no-op).
fn view_toggle(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    lang: crate::ui::Language,
    raw: bool,
    id_salt: egui::Id,
) -> Option<bool> {
    egui::Frame::none()
        .fill(theme.input_bg)
        .rounding(egui::Rounding::same(tk::RADIUS_SURFACE))
        .inner_margin(egui::Margin::symmetric(2.0, 2.0))
        .show(ui, |ui| {
            // Natural (unwrapped) label sizes drive the geometry.
            let font = egui::FontId::proportional(tk::FONT_SM);
            let job_for = |text: &str, color: egui::Color32| {
                egui::text::LayoutJob::simple(text.to_owned(), font.clone(), color, f32::INFINITY)
            };
            let source_text = lang.t("skill_view_source");
            let rendered_text = lang.t("skill_view_rendered");
            let source_size = ui
                .fonts(|f| f.layout_job(job_for(source_text, theme.fg_dim)))
                .size();
            let rendered_size = ui
                .fonts(|f| f.layout_job(job_for(rendered_text, theme.fg_dim)))
                .size();
            // Slightly tighter than the header's 12/4 pads — this toggle
            // rides the header's second row, not the drawer title line.
            let pad_x = 8.0;
            let pad_y = 3.0;
            let seg_h = source_size.y.max(rendered_size.y) + pad_y * 2.0;
            let source_w = source_size.x + pad_x * 2.0;
            let rendered_w = rendered_size.x + pad_x * 2.0;

            let (content, _) = ui.allocate_exact_size(
                egui::vec2(source_w + rendered_w, seg_h),
                egui::Sense::hover(),
            );
            let source_r = egui::Rect::from_min_size(content.min, egui::vec2(source_w, seg_h));
            let rendered_r = egui::Rect::from_min_max(
                egui::pos2(source_r.max.x, content.min.y),
                egui::pos2(content.max.x, content.max.y),
            );

            // Interaction first, so hover state is available to the paint
            // below. (`on_hover_*` consumes and returns the response.)
            let source_resp = ui
                .interact(source_r, id_salt.with("source"), egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            let rendered_resp = ui
                .interact(rendered_r, id_salt.with("rendered"), egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);

            // Static accent thumb under the active label, labels painted as
            // centered galleys (active on `button_text`, inactive dim).
            let (thumb_r, active_source) = if raw {
                (source_r, true)
            } else {
                (rendered_r, false)
            };
            ui.painter()
                .rect_filled(thumb_r, tk::RADIUS_CONTROL, theme.accent);
            for (rect, text, active) in [
                (source_r, source_text, active_source),
                (rendered_r, rendered_text, !active_source),
            ] {
                let color = if active {
                    theme.button_text
                } else {
                    theme.fg_dim
                };
                let galley = ui.fonts(|f| f.layout_job(job_for(text, color)));
                let pos = egui::pos2(
                    rect.center().x - galley.size().x * 0.5,
                    rect.center().y - galley.size().y * 0.5,
                );
                ui.painter().galley(pos, galley, color);
            }

            if source_resp.clicked() && !raw {
                Some(true)
            } else if rendered_resp.clicked() && raw {
                Some(false)
            } else {
                None
            }
        })
        .inner
}

/// The empty-library face: the takeover stays open (✕ is the only exit), so
/// an empty library must still teach — where skills live and how to open
/// the folder. The old drawer overlay's empty state, ported onto the body
/// slot: accent icon, dim headline, the hint sentence (with the shortened
/// folder path), and the one action an empty library can offer. The folder
/// open goes through `open_wanted` — the OS side effect stays with the
/// caller.
fn render_empty_library(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    lang: crate::ui::Language,
    open_wanted: &mut bool,
) {
    ui.painter()
        .rect_filled(ui.max_rect(), 0.0, theme.bg_primary);
    // Vertical offset measured on the OUTER ui: inside `vertical_centered`
    // the wrapping layout reports infinite height, so a fraction of
    // `available_height` there would be infinity (NaN widget rects).
    let head = ui.available_height() * 0.18;
    ui.add_space(head);
    ui.vertical_centered(|ui| {
        let _ = icons::show(ui, Icon::FileText, IconStyle::EMPTY, theme.accent);
        ui.add_space(tk::SPACE_MD);
        // Same headline tier as the transcript's empty state.
        ui.label(
            egui::RichText::new(lang.t("no_skills"))
                .color(theme.fg_dim)
                .size(tk::FONT_MD),
        );
        ui.add_space(tk::SPACE_MD);
        // The sentence carries the folder path (middle-truncated so a
        // narrow body cannot wrap mid-path); a bounded measure keeps the
        // line readable on wide bodies. The bound lives on a NESTED child:
        // resetting `set_max_width` back to infinity on this wrapping
        // layout makes the placer produce NaN widget rects.
        ui.allocate_ui_with_layout(
            egui::vec2(440.0, 0.0),
            egui::Layout::top_down(egui::Align::Center),
            |ui| {
                ui.set_max_width(440.0);
                ui.label(
                    egui::RichText::new(lang.tf(
                        "skills_empty_hint",
                        &shorten_path(&portal::config::skills_dir().to_string_lossy(), 44),
                    ))
                    .color(theme.fg_dim)
                    .size(tk::FONT_SM),
                );
            },
        );
        ui.add_space(tk::SPACE_MD);
        if ui
            .add(widgets::text_button(
                lang.t("skills_open_folder_btn"),
                theme.accent,
            ))
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            *open_wanted = true;
        }
    });
}

/// The reading surface: both faces paint the terminal tone first, then
/// dispatch. An empty body (unreadable file or genuinely empty) shows the
/// no-content note instead of lines — one face, both causes.
#[allow(clippy::too_many_arguments)]
fn render_skill_body(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    lang: crate::ui::Language,
    body: &str,
    path: &str,
    raw: bool,
    col_w: f32,
    col_h: f32,
    composer: &mut ComposerSink<'_>,
) {
    ui.painter()
        .rect_filled(ui.max_rect(), 0.0, theme.bg_primary);
    if body.trim().is_empty() {
        let rect = ui.max_rect();
        let galley = ui.painter().layout_no_wrap(
            lang.t("skill_viewer_no_content").to_string(),
            egui::FontId::proportional(tk::FONT_SM),
            theme.fg_dim,
        );
        let pos = egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(pos, galley, theme.fg_dim);
        return;
    }
    if raw {
        render_source_body(ui, theme, lang, body, path, col_w, col_h, composer);
    } else {
        render_markdown_body(ui, theme, lang, body, path, col_w, col_h, composer);
    }
}

/// The mono source face: the diff viewer's body minus the diff coloring —
/// a virtualized fixed-height line listing, capped with a tail note.
/// `col_w`/`col_h` are the column's explicit size (the caller's layout
/// context would otherwise cap the ScrollArea at `interact_size.y`).
#[allow(clippy::too_many_arguments)]
fn render_source_body(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    lang: crate::ui::Language,
    body: &str,
    path: &str,
    col_w: f32,
    col_h: f32,
    composer: &mut ComposerSink<'_>,
) {
    egui::Frame::none()
        .inner_margin(egui::Margin {
            left: 10.0,
            right: 0.0,
            top: 4.0,
            bottom: 6.0,
        })
        .show(ui, |ui| {
            // Rows are laid out at a fixed height with zero vertical spacing
            // between them, so the selection highlight and frozen-selection
            // paint line up exactly with the glyphs (diff viewer precedent).
            ui.spacing_mut().item_spacing.y = 0.0;
            let row_h = ui.text_style_height(&egui::TextStyle::Monospace) + 4.0;
            let lines: Vec<&str> = body.lines().collect();
            let shown = lines.len().min(VIEWER_LINE_CAP);
            // Virtualized: only rows inside the viewport are laid out,
            // span-registered, and painted each frame. The "… more" tail is
            // the one extra virtual row at the bottom.
            let tail_row = if lines.len() > shown { 1 } else { 0 };
            egui::ScrollArea::both()
                .id_salt(body_salt("raw", path))
                .auto_shrink([false, false])
                .max_width(col_w)
                .max_height(col_h)
                .show_rows(ui, row_h, shown + tail_row, |ui, rows| {
                    render_source_rows(ui, theme, lang, &lines, rows.clone(), composer);
                    if rows.contains(&shown) {
                        ui.add_space(2.0);
                        ui.label(
                            egui::RichText::new(format!(
                                "… {} {}",
                                lines.len() - shown,
                                lang.t("ai_diff_more")
                            ))
                            .color(theme.fg_dim)
                            .size(tk::FONT_XS),
                        );
                    }
                });
        });
}

/// Source rows of the viewer: one fixed-height row per line. Every line is
/// the content being read, so all lines are `fg_primary` (unlike the diff
/// viewer's dim context lines); no gutter, no tint, no prefix. Every
/// rendered line joins the drawer-wide selection capture (same registry as
/// the transcript bubbles and diff lines), so a drag selects source text
/// and the right-click menu offers send-to-AI / copy on the fragment;
/// "copy all" acts on the complete capped body.
fn render_source_rows(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    lang: crate::ui::Language,
    lines: &[&str],
    rows: std::ops::Range<usize>,
    composer: &mut ComposerSink<'_>,
) {
    let shown = lines.len().min(VIEWER_LINE_CAP);
    let row_h = ui.text_style_height(&egui::TextStyle::Monospace) + 4.0;
    for i in rows {
        if i >= shown {
            continue; // the virtual tail row is rendered by the caller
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
                // The line's galley is laid out here so the registered span
                // renders EXACTLY what the label shows (the bubble idiom):
                // the selection capture maps pointer positions through this
                // galley, so a pre-built one needs no re-measurement.
                let line_text = lines[i].to_string();
                let font_id = egui::FontId::monospace(tk::FONT_XS);
                let mut job = egui::text::LayoutJob::simple(
                    line_text.clone(),
                    font_id,
                    theme.fg_primary,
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
                    message_menu(ui, lang, &lines.join("\n"), composer.id, composer.wanted);
                });
                if resp.context_menu_opened() {
                    crate::ui::views::ai_markdown::SelectionCapture::note_menu_open(ui.ctx());
                }
            },
        );
    }
}

/// The rendered face: the same markdown renderer the transcript bubbles
/// use, over the same capped body. No bubble frame (this is the takeover's
/// body, not a chat bubble), so no `open_bubble`/`close_bubble` — the
/// drawer-wide `SelectionCapture::begin_frame`/`end_frame` bracket around
/// the whole drawer render is all the capture plumbing it needs (inline
/// spans self-register).
#[allow(clippy::too_many_arguments)]
fn render_markdown_body(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    lang: crate::ui::Language,
    body: &str,
    path: &str,
    col_w: f32,
    col_h: f32,
    composer: &mut ComposerSink<'_>,
) {
    // Bubble-chrome rhythm, so rendered prose reads like the transcript.
    egui::Frame::none()
        .inner_margin(egui::Margin {
            left: 14.0,
            right: 14.0,
            top: 10.0,
            bottom: 10.0,
        })
        .show(ui, |ui| {
            let inner_w = (col_w - 28.0).max(80.0);
            egui::ScrollArea::vertical()
                // Distinct salt from the raw face's (body_salt's face
                // segment): the two faces are sibling layouts in the same
                // child Ui slot and the default salt would collide.
                .id_salt(body_salt("md", path))
                .auto_shrink([false, false])
                .max_width(col_w)
                .max_height(col_h)
                .show(ui, |ui| {
                    ui.set_max_width(inner_w);
                    crate::ui::views::ai_markdown::render_markdown(
                        ui,
                        body,
                        theme,
                        tk::FONT_BASE,
                        inner_w,
                        |ui, block| skill_code_block(ui, theme, block),
                        |ui| message_menu(ui, lang, body, composer.id, composer.wanted),
                    );
                });
        });
}

/// A fenced code block in the rendered face: the transcript's code card
/// minus the Run/Copy actions — a skill's code is guidance, never something
/// this surface executes. The text still joins the selection capture so it
/// can be sent to the AI or copied via the menu.
fn skill_code_block(ui: &mut egui::Ui, theme: &ThemeColors, block: &str) {
    let cmd = block.trim().to_string();
    if cmd.is_empty() {
        return;
    }
    egui::Frame::none()
        .fill(theme.input_bg)
        .rounding(egui::Rounding::same(tk::RADIUS_SM))
        .inner_margin(egui::Margin {
            left: 10.0,
            right: 10.0,
            top: 7.0,
            bottom: 7.0,
        })
        .show(ui, |ui| {
            // Push a unique id scope per block (NOT the command text —
            // identical blocks must still get distinct ids). This isolates
            // the horizontal ScrollArea from siblings and the enclosing
            // vertical scroll area.
            ui.push_id(ui.next_auto_id(), |ui| {
                // Floating, thin scroll bar so it overlays the text instead
                // of allocating its own tall row beneath it.
                ui.scope(|ui| {
                    thin_floating_scroll(ui);
                    egui::ScrollArea::horizontal()
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                        )
                        .show(ui, |ui| {
                            let rt = egui::RichText::new(&cmd)
                                .color(theme.fg_primary)
                                .size(tk::FONT_SM)
                                .monospace();
                            let resp = ui.add(egui::Label::new(rt.clone()).selectable(true));
                            // Selection capture: the block's text joins the
                            // drawer-wide span registry.
                            let mut job = egui::WidgetText::from(rt).into_layout_job(
                                ui.style(),
                                egui::FontSelection::Default,
                                ui.text_valign(),
                            );
                            job.wrap.max_width = ui.available_width();
                            job.halign = ui.layout().horizontal_placement();
                            job.justify = ui.layout().horizontal_justify();
                            let galley = ui.fonts(|f| f.layout_job(job));
                            let frozen =
                                crate::ui::views::ai_markdown::SelectionCapture::register_span(
                                    ui.ctx(),
                                    galley,
                                    resp.rect.left_top(),
                                    &cmd,
                                    true,
                                );
                            crate::ui::views::ai_markdown::paint_frozen_selection(ui, &frozen);
                        });
                });
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::state::ai_chat::{AiChatState, SkillViewerState};
    use crate::ui::views::ai_drawer::test_support::*;
    use eframe::egui;
    use std::sync::{Arc, Mutex};

    /// A small fixture skill set: two named skills with distinct
    /// descriptions and distinct bodies.
    fn fixture_items() -> Vec<SkillViewerItem> {
        vec![
            SkillViewerItem {
                meta: SkillFile {
                    name: "deploy".into(),
                    description: "Ships the app".into(),
                    source: portal::agent::skill_files::SkillSource::Global,
                    path: "/skills/deploy.md".into(),
                    scope: portal::agent::types::Scope::Local,
                },
                body: "# Deploy Skill\n\nRun the pipeline.\n".into(),
            },
            SkillViewerItem {
                meta: SkillFile {
                    name: "review".into(),
                    description: "Reviews code".into(),
                    source: portal::agent::skill_files::SkillSource::Project,
                    path: "/work/.portal/skills/review.md".into(),
                    scope: portal::agent::types::Scope::Local,
                },
                body: "step one\nstep two\n".into(),
            },
        ]
    }

    fn viewer_chat(raw: bool) -> AiChatHandle {
        Arc::new(Mutex::new(AiChatState {
            skill_viewer: Some(SkillViewerState {
                items: fixture_items(),
                selected: 0,
                raw,
            }),
            ..Default::default()
        }))
    }

    fn body_texts(out: &egui::FullOutput) -> Vec<(String, egui::Rect, bool)> {
        let mut texts = Vec::new();
        for clipped in &out.shapes {
            if let egui::epaint::Shape::Text(t) = &clipped.shape {
                let txt = t.galley.text().to_owned();
                if txt.trim().is_empty() {
                    continue;
                }
                let mono = t
                    .galley
                    .job
                    .sections
                    .first()
                    .map(|s| s.format.font_id.family == egui::FontFamily::Monospace);
                texts.push((
                    txt,
                    egui::Rect::from_min_size(t.pos, t.galley.size()),
                    mono.unwrap_or(false),
                ));
            }
        }
        texts
    }

    /// The takeover renders as a large on-screen panel even for a long body,
    /// filling everything left of the AI drawer.
    #[test]
    fn skill_viewer_renders_large_body_on_screen() {
        let body: String = (0..4500).map(|i| format!("line {i}\n")).collect();
        let chat = Arc::new(Mutex::new(AiChatState {
            skill_viewer: Some(SkillViewerState {
                items: vec![SkillViewerItem {
                    meta: SkillFile {
                        name: "big".into(),
                        description: String::new(),
                        source: portal::agent::skill_files::SkillSource::Global,
                        path: "/skills/big.md".into(),
                        scope: portal::agent::types::Scope::Local,
                    },
                    body,
                }],
                selected: 0,
                raw: true,
            }),
            ..Default::default()
        }));
        let ctx = egui::Context::default();
        let mut rect = None;
        for _ in 0..2 {
            let _ = ctx.run(raw_input(), |ctx| {
                let mut open = false;
                rect = render_skill_viewer(
                    ctx,
                    &theme(),
                    crate::ui::Language::English,
                    &chat,
                    composer_id(),
                    &mut open,
                );
            });
        }
        let rect = rect.expect("the docked skill viewer should be rendered");
        assert!(
            rect.right() <= SCREEN_W + EPS && rect.bottom() <= SCREEN_H + EPS,
            "viewer overflows the screen: {rect:?}"
        );
        assert!(
            rect.width() >= SCREEN_W - EPS && rect.height() > 300.0,
            "viewer should fill the content area, got {rect:?}"
        );
    }

    /// With the production panel set around it, the takeover covers the nav
    /// sidebar and docks exactly at the AI drawer's left edge.
    #[test]
    fn skill_panel_covers_nav_and_docks_at_the_drawer() {
        let chat = viewer_chat(true);
        let theme = theme();
        let ctx = egui::Context::default();
        let mut rect = None;
        for _ in 0..2 {
            let _ = ctx.run(raw_input(), |ctx| {
                egui::SidePanel::left("nav")
                    .exact_width(180.0)
                    .show(ctx, |_| {});
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |_| {});
                let mut open = false;
                rect = render_skill_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    composer_id(),
                    &mut open,
                );
            });
        }
        let rect = rect.expect("the docked skill viewer should be rendered");
        assert!(
            rect.left() <= EPS,
            "viewer must start at the screen's left edge, got {rect:?}"
        );
        assert!(
            (rect.right() - (SCREEN_W - 460.0)).abs() <= EPS,
            "viewer must end at the AI drawer's left edge, got {rect:?}"
        );
    }

    /// The takeover covers ONLY the content display area (between the real
    /// tab bar and status bar) and separates from the same-toned bars with
    /// hand-painted full-width seams; the header's title renders smaller
    /// than the drawer title and the path line smaller than the title.
    #[test]
    fn skill_viewer_covers_only_the_content_area() {
        let chat = viewer_chat(true);
        let theme = theme();
        let ctx = egui::Context::default();
        let tab_bar_h = 40.0;
        let status_bar_h = 24.0;
        let bar_frame = || egui::Frame {
            fill: theme.bg_secondary,
            inner_margin: egui::Margin::same(0.0),
            stroke: egui::Stroke::NONE,
            ..Default::default()
        };
        let mut rect = None;
        let mut out = None;
        for _ in 0..2 {
            out = Some(ctx.run(raw_input(), |ctx| {
                egui::TopBottomPanel::top("tab_bar")
                    .exact_height(tab_bar_h)
                    .frame(bar_frame())
                    .show_separator_line(false)
                    .show(ctx, |_| {});
                egui::TopBottomPanel::bottom("status_bar")
                    .exact_height(status_bar_h)
                    .frame(bar_frame())
                    .show_separator_line(false)
                    .show(ctx, |_| {});
                egui::SidePanel::left("nav")
                    .exact_width(180.0)
                    .frame(bar_frame())
                    .show_separator_line(false)
                    .show(ctx, |_| {});
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .frame(bar_frame())
                    .show_separator_line(false)
                    .show(ctx, |_| {});
                let mut open = false;
                rect = render_skill_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    composer_id(),
                    &mut open,
                );
            }));
        }
        let rect = rect.expect("rendered");
        assert!(
            (rect.top() - tab_bar_h).abs() <= EPS,
            "must start below the tab bar, got {rect:?}"
        );
        assert!(
            (rect.bottom() - (SCREEN_H - status_bar_h)).abs() <= EPS,
            "must end above the status bar, got {rect:?}"
        );
        let out = out.expect("frames ran");
        let mut segs = Vec::new();
        let mut texts = Vec::new();
        for clipped in &out.shapes {
            match &clipped.shape {
                egui::epaint::Shape::LineSegment { points, .. } => segs.push(*points),
                egui::epaint::Shape::Text(t) => {
                    if !t.galley.text().trim().is_empty() {
                        texts.push((t.galley.text().to_owned(), t.galley.size().y));
                    }
                }
                _ => {}
            }
        }
        // Full-width seams exactly at the takeover's top and bottom edges.
        let edge_seam = |y: f32| {
            segs.iter().any(|[a, b]| {
                (a.y - y).abs() <= EPS
                    && (b.y - y).abs() <= EPS
                    && (a.x - rect.left()).abs() <= EPS
                    && (b.x - rect.right()).abs() <= EPS
            })
        };
        assert!(
            edge_seam(rect.top()),
            "needs a seam against the tab bar, segs: {segs:?}"
        );
        assert!(
            edge_seam(rect.bottom()),
            "needs a seam against the status bar, segs: {segs:?}"
        );
        // Quiet header chrome: title < the drawer title's 15px rendered
        // height, path line smaller than the title.
        let title_h = texts
            .iter()
            .find(|(t, _)| t == "Skills")
            .map(|(_, h)| *h)
            .expect("the viewer title must render");
        let path_h = texts
            .iter()
            .find(|(t, _)| t.contains("deploy.md"))
            .map(|(_, h)| *h)
            .expect("the header path must render");
        assert!(title_h < 15.0, "title must be quiet chrome, got {title_h}");
        assert!(path_h < title_h, "path must be smaller than the title");
    }

    /// The list renders one row per skill; clicking a row switches the
    /// selection (header path follows).
    #[test]
    fn skill_viewer_lists_rows_and_switches_on_click() {
        let chat = viewer_chat(true);
        let theme = theme();
        let ctx = egui::Context::default();
        let _ = ctx.run(raw_input(), |ctx| {
            let mut open = false;
            let _ = render_skill_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                composer_id(),
                &mut open,
            );
        });
        let _ = ctx.run(raw_input(), |ctx| {
            let mut open = false;
            let _ = render_skill_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                composer_id(),
                &mut open,
            );
        });
        for idx in 0..2 {
            assert!(
                ctx.read_response(egui::Id::new("skill_viewer_row").with(idx))
                    .is_some(),
                "row {idx} must render"
            );
        }
        let click_at = ctx
            .read_response(egui::Id::new("skill_viewer_row").with(1))
            .expect("second row must exist")
            .rect
            .center();
        let mut input = raw_input();
        input.events.push(egui::Event::PointerButton {
            pos: click_at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        let _ = ctx.run(input, |ctx| {
            let mut open = false;
            let _ = render_skill_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                composer_id(),
                &mut open,
            );
        });
        let mut input = raw_input();
        input.events.push(egui::Event::PointerButton {
            pos: click_at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let _ = ctx.run(input, |ctx| {
            let mut open = false;
            let _ = render_skill_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                composer_id(),
                &mut open,
            );
        });
        let v = chat
            .lock()
            .unwrap()
            .skill_viewer
            .clone()
            .expect("viewer stays open");
        assert_eq!(v.selected, 1, "clicking a row must switch the selection");
        assert_eq!(v.items[v.selected].meta.name, "review");
    }

    /// Standard list washes: exactly one accent_alpha(30) selected wash, a
    /// hovered row washes hover_bg, no stale strong accent; rows start below
    /// the 32px head inset, stay inside the column, and the description
    /// rides below the name.
    #[test]
    fn skill_rows_use_standard_washes_and_fit_the_column() {
        let chat = viewer_chat(true);
        let theme = theme();
        let ctx = egui::Context::default();
        let mut row0 = None;
        let mut out = None;
        // Stepped time so the Area fade-in completes and washes reach full
        // alpha (a time-less RawInput freezes them at half).
        for i in 0..4 {
            let mut input = raw_input();
            input.time = Some(i as f64 * 0.1);
            out = Some(ctx.run(input, |ctx| {
                egui::SidePanel::left("nav")
                    .exact_width(180.0)
                    .show(ctx, |_| {});
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |_| {});
                let mut open = false;
                let _ = render_skill_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    composer_id(),
                    &mut open,
                );
                row0 = ctx
                    .read_response(egui::Id::new("skill_viewer_row").with(0))
                    .map(|r| r.rect);
            }));
        }
        let row0 = row0.expect("the first row must render");
        assert!(
            row0.top() >= 32.0 - EPS,
            "first row must clear the 32px head inset, got {row0:?}"
        );
        let list_right = row0.right() + 6.0 + EPS; // frame's right pad
        let out = out.expect("frames ran");
        let mut selected_washes = 0;
        let mut stale_strong = false;
        for clipped in &out.shapes {
            if let egui::epaint::Shape::Rect(r) = &clipped.shape {
                if r.fill == theme.accent_alpha(30) {
                    selected_washes += 1;
                }
                if r.fill == theme.accent_alpha(70) {
                    stale_strong = true;
                }
            }
            if let egui::epaint::Shape::Text(t) = &clipped.shape {
                if t.galley.text().is_empty() {
                    continue;
                }
                let r = egui::Rect::from_min_size(t.pos, t.galley.size());
                if r.left() < 150.0 {
                    // Text in the list column must not overflow it.
                    assert!(
                        r.right() <= list_right,
                        "list text {:?} overflows the column",
                        t.galley.text()
                    );
                }
            }
        }
        assert_eq!(
            selected_washes, 1,
            "the selected row washes accent_alpha(30)"
        );
        assert!(!stale_strong, "the old accent_alpha(70) wash is retired");
    }

    /// The raw face renders the body as mono source lines — one galley per
    /// line, all Monospace, text verbatim.
    #[test]
    fn skill_source_body_renders_mono_lines() {
        let chat = viewer_chat(true);
        let theme = theme();
        let ctx = egui::Context::default();
        let mut out = None;
        for i in 0..3 {
            let mut input = raw_input();
            input.time = Some(i as f64 * 0.1);
            out = Some(ctx.run(input, |ctx| {
                let mut open = false;
                let _ = render_skill_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    composer_id(),
                    &mut open,
                );
            }));
        }
        let texts = body_texts(&out.expect("frames ran"));
        let body_lines = ["# Deploy Skill", "Run the pipeline."];
        for expected in body_lines {
            assert!(
                texts.iter().any(|(t, _, mono)| t == expected && *mono),
                "body line {expected:?} must render as a mono galley, texts: {:?}",
                texts.iter().map(|(t, _, _)| t).collect::<Vec<_>>()
            );
        }
    }

    /// Bodies beyond the line cap show the tail note; the cap helper is
    /// exact about its budget.
    #[test]
    fn skill_source_body_caps_lines_with_tail_note() {
        let body: String = (0..4500).map(|i| format!("line {i}\n")).collect();
        let chat = Arc::new(Mutex::new(AiChatState {
            skill_viewer: Some(SkillViewerState {
                items: vec![SkillViewerItem {
                    meta: SkillFile {
                        name: "big".into(),
                        description: String::new(),
                        source: portal::agent::skill_files::SkillSource::Global,
                        path: "/skills/big.md".into(),
                        scope: portal::agent::types::Scope::Local,
                    },
                    body,
                }],
                selected: 0,
                raw: true,
            }),
            ..Default::default()
        }));
        let theme = theme();
        let ctx = egui::Context::default();
        let mut top_line = None;
        // Warmup: the Area's first frame is an invisible sizing pass.
        let render = |ctx: &egui::Context| {
            let mut open = false;
            let _ = render_skill_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                composer_id(),
                &mut open,
            );
        };
        let mut out = ctx.run(raw_input(), |ctx| render(ctx));
        for i in 1..3 {
            let mut input = raw_input();
            input.time = Some(i as f64 * 0.1);
            out = ctx.run(input, |ctx| render(ctx));
        }
        // Grab a body line's screen position to aim the scroll at the body's
        // scroll area.
        for clipped in &out.shapes {
            if let egui::epaint::Shape::Text(t) = &clipped.shape {
                if t.galley.text() == "line 2" {
                    top_line = Some(t.pos);
                }
            }
        }
        // The tail note is the virtual row AFTER the capped 4000 lines, so
        // it only renders once the viewport reaches the bottom — park the
        // pointer over the body and scroll hard across several frames (the
        // smooth scroll advances a fraction each frame, and saturates).
        for i in 4..12 {
            let mut input = raw_input();
            input.time = Some(i as f64 * 0.1);
            input.events.push(egui::Event::PointerMoved(
                top_line.expect("a body line must render"),
            ));
            input.events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -20_000.0),
                modifiers: Default::default(),
            });
            out = ctx.run(input, |ctx| render(ctx));
        }
        let texts: Vec<String> = body_texts(&out).into_iter().map(|(t, _, _)| t).collect();
        assert!(
            texts.iter().any(|t| t.contains("500 more lines not shown")),
            "the tail note must report the hidden lines, texts: {texts:?}"
        );
        // A line past the cap never renders.
        assert!(
            !texts.iter().any(|t| t == "line 4499"),
            "lines past the cap must not render"
        );
        // cap_body: under → verbatim; over → exactly MAX chars.
        assert_eq!(cap_body("short"), "short");
        let big = "x".repeat(portal::agent::tools::MAX_TOOL_RESULT_CHARS + 10);
        assert_eq!(
            cap_body(&big).chars().count(),
            portal::agent::tools::MAX_TOOL_RESULT_CHARS
        );
    }

    /// The toggle flips the body face: the raw face shows the markdown
    /// source verbatim (a mono galley carrying the heading marker), the
    /// rendered face consumes the marker — and the accent thumb follows the
    /// active side.
    #[test]
    fn view_toggle_flips_raw_to_rendered() {
        let chat = viewer_chat(true);
        let theme = theme();
        let ctx = egui::Context::default();
        let mut toggle_rect = None;
        // Warmup + a raw frame to read shapes and the toggle rect from.
        for i in 0..3 {
            let mut input = raw_input();
            input.time = Some(i as f64 * 0.1);
            let out = ctx.run(input, |ctx| {
                let mut open = false;
                let _ = render_skill_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    composer_id(),
                    &mut open,
                );
                toggle_rect = ctx
                    .read_response(egui::Id::new("skill_view_toggle").with("rendered"))
                    .map(|r| r.rect);
            });
            if i == 2 {
                let texts = body_texts(&out);
                assert!(
                    texts
                        .iter()
                        .any(|(t, _, mono)| t.as_str() == "# Deploy Skill" && *mono),
                    "the raw face must show the markdown source verbatim, texts: {:?}",
                    texts.iter().map(|(t, _, _)| t).collect::<Vec<_>>()
                );
            }
        }
        let click_at = toggle_rect
            .expect("the Rendered segment must render")
            .center();
        let mut input = raw_input();
        input.events.push(egui::Event::PointerButton {
            pos: click_at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        let _ = ctx.run(input, |ctx| {
            let mut open = false;
            let _ = render_skill_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                composer_id(),
                &mut open,
            );
        });
        let mut input = raw_input();
        input.events.push(egui::Event::PointerButton {
            pos: click_at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let _ = ctx.run(input, |ctx| {
            let mut open = false;
            let _ = render_skill_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                composer_id(),
                &mut open,
            );
        });
        assert!(
            !chat
                .lock()
                .unwrap()
                .skill_viewer
                .as_ref()
                .expect("open")
                .raw,
            "clicking Rendered must flip raw to false"
        );
        // The intent lands after the draw that reported it, so scan a
        // follow-up frame for the flipped face.
        let out = ctx.run(raw_input(), |ctx| {
            let mut open = false;
            let _ = render_skill_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                composer_id(),
                &mut open,
            );
        });
        let texts = body_texts(&out);
        assert!(
            !texts.iter().any(|(t, _, _)| t.contains("# Deploy Skill")),
            "the rendered face must consume the heading marker, texts: {:?}",
            texts.iter().map(|(t, _, _)| t).collect::<Vec<_>>()
        );
    }

    /// Ask: prefills the composer, closes the viewer, and folds back to the
    /// conversation view.
    #[test]
    fn skill_ask_button_prefills_closes_and_flips_view() {
        let chat = viewer_chat(true);
        let theme = theme();
        let lang = crate::ui::Language::English;
        let ctx = egui::Context::default();
        let mut ask_rect = None;
        for _ in 0..2 {
            let out = ctx.run(raw_input(), |ctx| {
                let mut open = false;
                let _ = render_skill_viewer(ctx, &theme, lang, &chat, composer_id(), &mut open);
            });
            for clipped in &out.shapes {
                if let egui::epaint::Shape::Text(t) = &clipped.shape {
                    if t.galley.text() == "Ask about this skill" {
                        ask_rect = Some(egui::Rect::from_min_size(t.pos, t.galley.size()));
                    }
                }
            }
        }
        let click_at = ask_rect.expect("the Ask button must render").center();
        for pressed in [true, false] {
            let mut input = raw_input();
            input.events.push(egui::Event::PointerButton {
                pos: click_at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            });
            let _ = ctx.run(input, |ctx| {
                let mut open = false;
                let _ = render_skill_viewer(ctx, &theme, lang, &chat, composer_id(), &mut open);
            });
        }
        let st = chat.lock().unwrap();
        assert_eq!(st.input, lang.tf("skills_ask_prefill", "deploy"));
        assert!(st.skill_viewer.is_none(), "Ask must close the viewer");
        assert!(st.open, "the drawer must stay open with the prefill");
    }

    /// ✕: closes the browser back to the conversation — it is the only
    /// exit, and it must not touch the composer.
    #[test]
    fn skill_close_button_closes_the_browser() {
        let chat = viewer_chat(true);
        let theme = theme();
        let ctx = egui::Context::default();
        let mut x_rect = None;
        let _ = ctx.run(raw_input(), |ctx| {
            let mut open = false;
            let _ = render_skill_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                composer_id(),
                &mut open,
            );
            x_rect = ctx
                .read_response(egui::Id::new("skill_viewer_close_btn"))
                .map(|r| r.rect);
        });
        let _ = ctx.run(raw_input(), |ctx| {
            let mut open = false;
            let _ = render_skill_viewer(
                ctx,
                &theme,
                crate::ui::Language::English,
                &chat,
                composer_id(),
                &mut open,
            );
        });
        let click_at = x_rect
            .expect("the header ✕ must render with a stable id")
            .center();
        for pressed in [true, false] {
            let mut input = raw_input();
            input.events.push(egui::Event::PointerButton {
                pos: click_at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            });
            let _ = ctx.run(input, |ctx| {
                let mut open = false;
                let _ = render_skill_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    composer_id(),
                    &mut open,
                );
            });
        }
        let st = chat.lock().unwrap();
        assert!(st.skill_viewer.is_none(), "✕ must close the viewer");
        assert!(st.input.is_empty(), "✕ must not touch the composer");
    }

    /// The footer's open-folder button reports through the out-param; the
    /// viewer stays open.
    #[test]
    fn skill_footer_open_folder_reports_out_param() {
        let chat = viewer_chat(true);
        let theme = theme();
        let ctx = egui::Context::default();
        let mut btn_rect = None;
        for _ in 0..2 {
            let out = ctx.run(raw_input(), |ctx| {
                let mut open = false;
                let _ = render_skill_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    composer_id(),
                    &mut open,
                );
            });
            for clipped in &out.shapes {
                if let egui::epaint::Shape::Text(t) = &clipped.shape {
                    if t.galley.text() == "Open skills folder" {
                        btn_rect = Some(egui::Rect::from_min_size(t.pos, t.galley.size()));
                    }
                }
            }
        }
        let click_at = btn_rect
            .expect("the open-folder button must render")
            .center();
        let mut open_flag = false;
        for pressed in [true, false] {
            let mut input = raw_input();
            input.events.push(egui::Event::PointerButton {
                pos: click_at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            });
            let _ = ctx.run(input, |ctx| {
                let _ = render_skill_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    composer_id(),
                    &mut open_flag,
                );
            });
        }
        assert!(open_flag, "the open-folder button must set the out-param");
        assert!(
            chat.lock().unwrap().skill_viewer.is_some(),
            "opening the folder must not close the viewer"
        );
    }

    /// An unreadable body shows the no-content note instead of lines.
    #[test]
    fn skill_viewer_shows_note_for_unreadable_body() {
        let mut items = fixture_items();
        items[0].body = String::new();
        let chat = Arc::new(Mutex::new(AiChatState {
            skill_viewer: Some(SkillViewerState {
                items,
                selected: 0,
                raw: true,
            }),
            ..Default::default()
        }));
        let theme = theme();
        let ctx = egui::Context::default();
        let mut out = None;
        for i in 0..3 {
            let mut input = raw_input();
            input.time = Some(i as f64 * 0.1);
            out = Some(ctx.run(input, |ctx| {
                let mut open = false;
                let _ = render_skill_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    composer_id(),
                    &mut open,
                );
            }));
        }
        let texts = body_texts(&out.expect("frames ran"));
        assert!(
            texts
                .iter()
                .any(|(t, _, _)| t == "This skill has no readable content."),
            "the no-content note must render, texts: {:?}",
            texts.iter().map(|(t, _, _)| t).collect::<Vec<_>>()
        );
        assert!(
            !texts.iter().any(|(t, _, _)| t == "# Deploy Skill"),
            "no source lines may render for an empty body"
        );
        // read_skill_body degrades on a missing path.
        assert_eq!(read_skill_body("/nonexistent/portal_skill/nope.md"), "");
    }

    /// Source lines join the drawer-wide selection capture: a drag across
    /// two lines composes the snapshot with newline joins.
    #[test]
    fn skill_lines_join_the_selection_capture() {
        // The fixture's second skill carries the two plain lines this test
        // drags across; open the viewer directly on it.
        let chat = Arc::new(Mutex::new(AiChatState {
            skill_viewer: Some(SkillViewerState {
                items: fixture_items(),
                selected: 1,
                raw: true,
            }),
            ..Default::default()
        }));
        let theme = theme();
        let ctx = egui::Context::default();
        // One frame of the viewer under the production capture bracket.
        // Returns the screen positions of the two body lines.
        let frame = |input: egui::RawInput| -> Vec<(String, egui::Pos2)> {
            let mut texts = Vec::new();
            let out = ctx.run(input, |ctx| {
                crate::ui::views::ai_markdown::SelectionCapture::begin_frame(ctx);
                let mut open = false;
                let _ = render_skill_viewer(
                    ctx,
                    &theme,
                    crate::ui::Language::English,
                    &chat,
                    composer_id(),
                    &mut open,
                );
                crate::ui::views::ai_markdown::SelectionCapture::end_frame(ctx);
            });
            for clipped in out.shapes {
                if let egui::epaint::Shape::Text(t) = clipped.shape {
                    let txt = t.galley.text().to_owned();
                    if txt.trim() == "step one" || txt.trim() == "step two" {
                        texts.push((txt, t.pos));
                    }
                }
            }
            texts
        };
        let _ = frame(raw_input());
        let texts = frame(raw_input());
        let one = texts
            .iter()
            .find(|(t, _)| t.trim() == "step one")
            .map(|(_, p)| *p)
            .expect("the first line must render");
        let two = texts
            .iter()
            .find(|(t, _)| t.trim() == "step two")
            .map(|(_, p)| *p)
            .expect("the second line must render");
        let mut input = raw_input();
        input.events.push(egui::Event::PointerButton {
            pos: one + egui::vec2(2.0, 2.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        frame(input);
        let mut input = raw_input();
        // 60px lands past the end of the 8-char mono line, so the drag
        // captures the whole line rather than stopping inside a glyph.
        input
            .events
            .push(egui::Event::PointerMoved(two + egui::vec2(60.0, 2.0)));
        frame(input);
        let mut input = raw_input();
        input.events.push(egui::Event::PointerButton {
            pos: two + egui::vec2(60.0, 2.0),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        frame(input);
        let snap = crate::ui::views::ai_markdown::SelectionCapture::snapshot(&ctx)
            .expect("the drag across two lines must capture a selection");
        assert_eq!(snap, "step one\nstep two");
        crate::ui::views::ai_markdown::SelectionCapture::consume(&ctx);
    }

    /// The diff viewer owns the takeover when both states are set: this
    /// viewer draws nothing and does NOT clear its own state (closing the
    /// diff viewer must hand the takeover back, not swallow it).
    #[test]
    fn skill_viewer_yields_to_the_diff_viewer() {
        let mut items = fixture_items();
        items[0].meta.name = "yields".into();
        let chat = Arc::new(Mutex::new(AiChatState {
            diff_viewer: Some(crate::ui::state::ai_chat::DiffViewerState::single(
                "/tmp/a.conf",
                portal::agent::diff::diff_lines("a\n", "b\n"),
                None,
            )),
            skill_viewer: Some(SkillViewerState {
                items,
                selected: 0,
                raw: true,
            }),
            ..Default::default()
        }));
        let ctx = egui::Context::default();
        let mut rect = None;
        for _ in 0..2 {
            let _ = ctx.run(raw_input(), |ctx| {
                let mut open = false;
                rect = render_skill_viewer(
                    ctx,
                    &theme(),
                    crate::ui::Language::English,
                    &chat,
                    composer_id(),
                    &mut open,
                );
            });
        }
        assert!(rect.is_none(), "must yield to the diff viewer");
        let st = chat.lock().unwrap();
        assert!(
            st.skill_viewer.is_some(),
            "yielding must not clear this viewer's state"
        );
        assert_eq!(
            st.skill_viewer.as_ref().unwrap().items[0].meta.name,
            "yields"
        );
    }

    /// An empty library still renders the takeover (it IS the browser —
    /// the ✕ must stay reachable) with the empty face teaching where
    /// skills live; the misleading no-content note must not appear.
    #[test]
    fn skill_viewer_stays_open_on_an_empty_library() {
        let chat = Arc::new(Mutex::new(AiChatState {
            skill_viewer: Some(SkillViewerState {
                items: Vec::new(),
                selected: 0,
                raw: true,
            }),
            ..Default::default()
        }));
        let ctx = egui::Context::default();
        let mut rect = None;
        let mut title = false;
        let mut path_row = false;
        let mut headline = false;
        let mut hint = false;
        let mut no_content_note = false;
        for _ in 0..2 {
            let out = ctx.run(raw_input(), |ctx| {
                let mut open = false;
                rect = render_skill_viewer(
                    ctx,
                    &theme(),
                    crate::ui::Language::English,
                    &chat,
                    composer_id(),
                    &mut open,
                );
            });
            for clipped in &out.shapes {
                if let egui::epaint::Shape::Text(t) = &clipped.shape {
                    let txt = t.galley.text();
                    if txt == "Skills" {
                        title = true;
                    }
                    // The fixture-less state has no path to show.
                    if txt == "/skills/deploy.md" {
                        path_row = true;
                    }
                    if txt == "No skills found" {
                        headline = true;
                    }
                    if txt.starts_with("Put .md skill files in") {
                        hint = true;
                    }
                    if txt == "This skill has no readable content." {
                        no_content_note = true;
                    }
                }
            }
        }
        let rect = rect.expect("the browser must render even with no skills");
        assert!(rect.height() > 300.0, "full-height takeover, got {rect:?}");
        assert!(title, "the header title must render");
        assert!(!path_row, "no selection means no path row in the header");
        assert!(headline, "the empty-library headline must render");
        assert!(
            hint,
            "the empty library must teach where skills live (path hint)"
        );
        assert!(
            !no_content_note,
            "an empty library is not an unreadable skill — no no-content note"
        );
        assert!(
            chat.lock().unwrap().skill_viewer.is_some(),
            "an empty library must not clear the state (✕ is the only exit)"
        );
    }

    /// open_state reads every body from disk and clamps the selection.
    #[test]
    fn open_state_reads_bodies_and_clamps_selection() {
        let dir = std::env::temp_dir().join(format!("portal_skill_viewer_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("sample.md");
        std::fs::write(&path, "# Sample\n\nbody text\n").expect("write");
        let meta = SkillFile {
            name: "sample".into(),
            description: String::new(),
            source: portal::agent::skill_files::SkillSource::Global,
            path: path.to_string_lossy().into_owned(),
            scope: portal::agent::types::Scope::Local,
        };
        let missing = SkillFile {
            name: "ghost".into(),
            description: String::new(),
            source: portal::agent::skill_files::SkillSource::Global,
            path: dir.join("does_not_exist.md").to_string_lossy().into_owned(),
            scope: portal::agent::types::Scope::Local,
        };
        let skills = vec![meta, missing];
        let state = open_state(&skills, 5);
        assert_eq!(state.selected, 1, "selection clamps to the last item");
        assert_eq!(state.items[0].body, "# Sample\n\nbody text\n");
        assert_eq!(
            state.items[1].body, "",
            "a missing file degrades to an empty body"
        );
        assert!(state.raw, "the viewer opens on the raw face");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The body ScrollArea salt must change with the selection: a fixed
    /// salt keeps the old scroll offset when the left column switches
    /// selection (new content, stale position).
    #[test]
    fn body_salt_differs_per_selection() {
        let raw_a = body_salt("raw", "/skills/a.md");
        let raw_b = body_salt("raw", "/skills/b.md");
        let md_a = body_salt("md", "/skills/a.md");
        assert_ne!(raw_a, raw_b, "the path segment must vary per selection");
        assert_ne!(raw_a, md_a, "the faces must stay distinct sibling salts");
        assert_eq!(raw_a, body_salt("raw", "/skills/a.md"), "stable per pair");
    }

    /// read_skill_body never slurps an unbounded file: a write beyond the
    /// chars→bytes upper bound is read, decoded, and capped to exactly the
    /// char budget; a missing path still degrades to an empty body.
    #[test]
    fn read_skill_body_bounds_the_read() {
        let max = portal::agent::tools::MAX_TOOL_RESULT_CHARS;
        let dir =
            std::env::temp_dir().join(format!("portal_skill_viewer_bound_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("huge.md");
        std::fs::write(&path, "a".repeat(max * 2)).expect("write");

        let body = read_skill_body(path.to_str().unwrap());
        assert_eq!(body.chars().count(), max, "exactly the char budget");
        assert!(body.chars().all(|c| c == 'a'));

        assert_eq!(
            read_skill_body(dir.join("missing.md").to_str().unwrap()),
            "",
            "a missing path degrades to an empty body"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
