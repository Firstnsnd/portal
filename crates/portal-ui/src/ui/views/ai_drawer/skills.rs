//! The AI drawer's Skills view: the file-skill library that feeds
//! `load_skill`, moved here from the tools drawer — skills are agent
//! capabilities, so they live where the agent lives. It is deliberately
//! NOT a peer of the conversation: the library is a lookup surface that
//! opens from a small entry button and overlays the transcript area only —
//! the composer stays docked below it, so the conversation remains the
//! drawer's primary content. The drawer frame, header and approval modals
//! are shared.
//!
//! The listing covers the LOCAL library only (global + local project
//! layer). An SSH-focused tab never browses the remote filesystem here —
//! remote project skills stay model-visible only, noted by the hint row.
//! Clicking a skill opens the full-window skill preview (see
//! [`super::skill_viewer`]); the ask prompt moved there, onto the viewer's
//! Ask button. Either way the model runs through the normal load_skill
//! approval, so this surface adds no new injection path.

use eframe::egui;

use crate::ui::icons::{self, Icon, IconStyle};
use crate::ui::pane::Tab;
use crate::ui::pane_view::WindowContext;
use crate::ui::theme::ThemeColors;
use crate::ui::tokens;
use crate::ui::widgets;
use portal::agent::memory::KnowledgeEntry;
use portal::agent::skill_files::SkillFile;
use portal::agent::skill_stats::SkillStat;

use super::shared::shorten_path;

/// The Skills strip drawn between the drawer header and the content. In the
/// conversation view it is just a small entry button at the right edge
/// ("library, if you want it"); with the library open it becomes the
/// library's header — title, skill count, and a back button in the drawer
/// header's own close style. Both faces share one frame with the header's
/// insets (left [`super::shared::PAD`], right `SPACE_MD`), so the strip
/// never breaks the drawer's left/right rhythm. Returns `Some(want_skills)`
/// when a control was clicked this frame, `None` when not — the caller
/// folds the value into `AiChatState.skills_view`. Free to click mid-run:
/// the approval modal is a separate window, so nothing becomes unreachable.
///
/// `skills_count` is the cached library size and can lag one frame behind
/// on first open — the facade reads it from the TTL cache rather than
/// rescanning per frame, which is exactly what the cache exists to prevent.
pub(super) fn draw_skills_strip(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    lang: crate::ui::Language,
    skills_view: bool,
    skills_count: usize,
    id_salt: egui::Id,
) -> Option<bool> {
    let mut clicked = None;
    // The conversation face draws nothing: the library entry lives on the
    // composer's input box now ([`paint_corner_entry`]) — this strip only
    // exists while the library is open (title + count + back).
    if !skills_view {
        return None;
    }
    // One shared frame pins both faces to the header's insets — alignment
    // is structural, not per-branch hand-tuning.
    egui::Frame::none()
        .inner_margin(egui::Margin {
            left: super::shared::PAD,
            right: tokens::SPACE_MD,
            top: tokens::SPACE_SM,
            bottom: tokens::SPACE_XS,
        })
        .show(ui, |ui| {
            // Library header: what this surface is, how much is in it, and
            // how to leave it. The back button reuses the drawer header's X
            // (same icon style, same 16px target) so the two stacked closes
            // read as one system.
            ui.horizontal(|ui| {
                let _ = icons::show(ui, Icon::FileText, IconStyle::INLINE, theme.accent);
                ui.label(
                    egui::RichText::new(lang.t("skills"))
                        .color(theme.fg_primary)
                        .size(tokens::FONT_BASE)
                        .strong(),
                );
                // The count rides the title exactly like the drawer
                // header's model id: natural item spacing, one size
                // down — an explicit gap + FONT_SM glued it to the
                // strong title and out-sized the header's own meta.
                ui.label(
                    egui::RichText::new(skills_count.to_string())
                        .color(theme.fg_dim)
                        .size(tokens::FONT_XS),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if strip_icon_button(ui, theme, Icon::X, id_salt.with("back")).clicked() {
                        clicked = Some(false);
                    }
                });
            });
        });
    ui.add_space(tokens::SPACE_XS);
    clicked
}

/// The strip's icon control: a 16px click square holding the TAB 14 glyph —
/// the drawer header's exact X face — with the standard hover wash +
/// recolor. Uses an explicit interact id (the `mode_switch` idiom) so
/// headless tests can read the rect via `Context::read_response`; ids
/// around `widgets::icon_button` would not work (its own id hashes its
/// position).
fn strip_icon_button(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    icon: Icon,
    id: egui::Id,
) -> egui::Response {
    let side = IconStyle::TAB.size.max(16.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
    let resp = ui.interact(rect, id, egui::Sense::click());
    let color = if resp.hovered() {
        theme.fg_primary
    } else {
        theme.fg_dim
    };
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, tokens::RADIUS_CONTROL, theme.hover_bg);
    }
    icons::paint_in_rect(ui.painter(), rect, icon, IconStyle::TAB, color);
    resp
}

/// The conversation view's library entry: a small icon button painted ON
/// the composer input box's top-right corner (the anchor rect comes from
/// [`super::composer::draw_composer`]). Floats — it allocates no layout
/// space — with the standard hover wash + recolor and an explicit interact
/// id (`strip_icon_button`'s idiom) so headless tests can read and click
/// it. Returns whether it was clicked.
pub(super) fn paint_corner_entry(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    lang: crate::ui::Language,
    input_rect: egui::Rect,
    id: egui::Id,
) -> bool {
    let side = 16.0;
    let inset = 5.0;
    let rect = egui::Rect::from_min_size(
        egui::pos2(input_rect.right() - inset - side, input_rect.top() + inset),
        egui::vec2(side, side),
    );
    let resp = ui
        .interact(rect, id, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let hovered = resp.hovered();
    let color = if hovered {
        theme.fg_primary
    } else {
        theme.fg_dim
    };
    if hovered {
        ui.painter()
            .rect_filled(rect, tokens::RADIUS_CONTROL, theme.hover_bg);
    }
    icons::paint_in_rect(ui.painter(), rect, Icon::FileText, IconStyle::INLINE, color);
    let resp = resp.on_hover_text(lang.t("skills"));
    resp.clicked()
}

/// Whether the Skills listing needs a rescan: never scanned, or the 2 s TTL
/// has run out. Pure (cache in, bool out) so tests pin the TTL.
fn skills_cache_stale(
    cache: &Option<(std::time::Instant, Vec<SkillFile>)>,
    now: std::time::Instant,
) -> bool {
    const SKILLS_TTL: std::time::Duration = std::time::Duration::from_secs(2);
    match cache {
        None => true,
        Some((at, _)) => now.duration_since(*at) >= SKILLS_TTL,
    }
}

/// The stat matching a skill name (both sides normalized like the loader
/// does), or `None` when the skill was never loaded/approved.
fn skill_stat_for(stats: &[SkillStat], name: &str) -> Option<SkillStat> {
    let key = portal::agent::skill_stats::normalize_key(name);
    stats.iter().find(|s| s.name == key).cloned()
}

/// The right-aligned usage line for a skill row: `N uses · unused Xd`.
/// `days` counts since the last approved load (0 for one loaded this
/// second — still shown, so the line's presence is honest).
fn skill_stat_line(stat: &SkillStat, now: u64, language: &crate::ui::Language) -> String {
    let days = now.saturating_sub(stat.last_used_at) / 86_400;
    format!(
        "{} · {}",
        language.tf("uses_count", &stat.uses.to_string()),
        language.tf("unused_days", &days.to_string()),
    )
}

/// The empty-state hint: the sentence with the skills dir middle-truncated
/// like the footer's path. The full absolute path inline made the centered
/// paragraph wrap mid-path (macOS paths contain spaces, so egui's word
/// wrapping broke inside "Application Support"). Pure so tests pin the
/// truncation.
fn skills_empty_hint_text(full: &str, language: &crate::ui::Language) -> String {
    language.tf("skills_empty_hint", &shorten_path(full, 44))
}

/// The row's hover text: the usage line and — when the stat carries
/// attribution — the triggering query and the memory entries that were
/// injected that turn. Where the file lives is the footer's job (it opens
/// the folder); the hover says what the skill has DONE. Each id resolves
/// to its entry's text; a deleted entry degrades to a "(deleted)"
/// placeholder rather than hiding the line (the id proves there WAS an
/// entry). Pure so tests pin the composition.
fn skill_row_hover(
    stat: Option<&SkillStat>,
    memories: &[KnowledgeEntry],
    now: u64,
    language: &crate::ui::Language,
) -> String {
    let mut lines = Vec::new();
    if let Some(s) = stat {
        lines.push(skill_stat_line(s, now, language));
        if !s.last_trigger.is_empty() {
            lines.push(language.tf("skill_trigger", &s.last_trigger));
        }
        if !s.last_memory_ids.is_empty() {
            let joined = s
                .last_memory_ids
                .iter()
                .map(|id| {
                    memories
                        .iter()
                        .find(|e| e.id == *id)
                        .map(|e| e.text.as_str())
                        .unwrap_or_else(|| language.t("memory_deleted"))
                })
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(language.tf("skill_memories", &joined));
        }
    }
    lines.join("\n")
}

/// The AI drawer's Skills view: gather the library snapshot (the only
/// stateful part — TTL cache, stats/memory stores), hand the pure pieces
/// their data, then apply the two outcomes drawing can produce: a row
/// click (pre-fill + flip back to Chat) and an open-folder request (the
/// OS side effect lives HERE, not in the body — the body must stay pure
/// so headless tests can render it).
pub(super) fn render_skills_view(
    ui: &mut egui::Ui,
    tab: &mut Tab,
    theme: &ThemeColors,
    language: &crate::ui::Language,
    cx: &WindowContext,
    id_salt: egui::Id,
) {
    let sess_idx = tab.focused_session;
    let (remote_focused, cwd) = tab
        .sessions
        .get(sess_idx)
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
    let stale = skills_cache_stale(&tab.skills_cache, now);
    if stale {
        // Local fs only, and small libraries — this is the one place the
        // drawer touches skill files, throttled by the TTL cache.
        let files =
            portal::agent::skill_files::scan_dirs(&dirs, &portal::agent::store::LocalStore, None);
        tab.skills_cache = Some((now, files));
    }
    let skills = tab
        .skills_cache
        .as_ref()
        .map(|(_, files)| files.clone())
        .unwrap_or_default();
    // Usage stats snapshot under a short lock (the runner thread records);
    // drawing reads only the local copy. The memory entries are only read
    // when some stat actually carries attribution ids.
    let stats: Vec<SkillStat> =
        portal::agent::skill_stats::with_stats(&cx.ai_skill_stats, |s| s.stats().to_vec());
    let memories: Vec<KnowledgeEntry> = if stats.iter().any(|s| !s.last_memory_ids.is_empty()) {
        portal::agent::memory::with_store(&cx.ai_memory, |s| s.entries().to_vec())
    } else {
        Vec::new()
    };
    let unix_now = portal::agent::memory::unix_now();

    let mut open_wanted = false;
    let clicked = draw_skills_body(
        ui,
        theme,
        language,
        &skills,
        &stats,
        &memories,
        unix_now,
        remote_focused,
        id_salt,
        &mut open_wanted,
    );
    if open_wanted {
        let _ = portal::opener::open_folder(&portal::config::skills_dir());
    }
    if let Some(idx) = clicked {
        if skills.get(idx).is_some() {
            // A row click now opens the full-window skill viewer (the ask
            // prompt moved to the viewer's Ask button). Bodies are read —
            // and capped — HERE, once per click and never under the state
            // lock.
            let state = super::skill_viewer::open_state(&skills, idx);
            if let Ok(mut st) = tab.ai_chat.lock() {
                st.skill_viewer = Some(state);
            }
        }
    }
}

/// Switch back to the Chat view with the ask prompt pre-filled; the drawer
/// stays open and the composer draws next frame, seeding from this text.
/// Also the skill viewer's Ask button — same fold: prefill, drop back to
/// the conversation, close the viewer on top.
/// Pure so the row click path is testable without a real lock/fs.
pub(super) fn apply_skill_pick(
    st: &mut crate::ui::state::ai_chat::AiChatState,
    language: &crate::ui::Language,
    name: &str,
) {
    st.input = language.tf("skills_ask_prefill", name);
    st.open = true;
    st.skills_view = false;
}

/// Row geometry, shared with the hosts/snippets/keychain lists (the house
/// archetype): icon gutter at +24, text column at +46, line 1 centered at
/// +18, line 2 at +34, and the standard [`tokens::LIST_ROW_HEIGHT`].
const ROW_ICON_X: f32 = 24.0;
const ROW_TEXT_X: f32 = 46.0;
const ROW_LINE1_Y: f32 = 18.0;
const ROW_LINE2_Y: f32 = 34.0;
const PILL_H: f32 = 18.0;

/// Draw the library: the docked footer, a `bg_primary` backdrop field, and
/// the list (remote hint / empty state / rows). Pure — every OS side
/// effect is reported through `open_wanted` and row clicks come back as
/// `Some(index)` — so headless tests render the real thing. The order is
/// load-bearing:
///
/// 1. the footer is docked FIRST — as a sequential row after an
///    `auto_shrink([false, false])` ScrollArea it got pushed off the
///    panel and jumped around with list length;
/// 2. the backdrop field is painted over the remaining rect — rows sit on
///    `bg_primary` so `hover_bg` is visible even where `hover_bg ==
///    bg_elevated` (OneDark paints both `(50,55,65)`: a hover wash on the
///    panel surface was invisible);
/// 3. the ScrollArea comes last, drawing its rows on the field.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_skills_body(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    language: &crate::ui::Language,
    skills: &[SkillFile],
    stats: &[SkillStat],
    memories: &[KnowledgeEntry],
    unix_now: u64,
    remote_focused: bool,
    id_salt: egui::Id,
    open_wanted: &mut bool,
) -> Option<usize> {
    // 1. Footer dock first (see doc).
    egui::TopBottomPanel::bottom(id_salt.with("skills_footer"))
        .resizable(false)
        .frame(egui::Frame::none())
        .show_inside(ui, |ui| skills_dir_footer(ui, theme, language, open_wanted));

    // 2. The backdrop field: everything left after the dock, full height.
    let body = ui.available_rect_before_wrap();
    ui.painter().rect_filled(body, 0.0, theme.bg_primary);

    // 3. The list, on the field.
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .id_salt(id_salt.with("skills_list"))
        .show(ui, |ui| {
            if remote_focused {
                // A hint row, aligned to the list's text column (24 indent
                // + 14 icon + 8 gap = 46), so it reads as part of the list.
                ui.horizontal(|ui| {
                    ui.add_space(tokens::SPACE_XL);
                    let _ = icons::show(ui, Icon::Info, IconStyle::ROW, theme.fg_dim);
                    ui.add_space(tokens::SPACE_SM);
                    ui.label(
                        egui::RichText::new(language.t("skills_remote_only_hint"))
                            .color(theme.fg_dim)
                            .size(tokens::FONT_SM),
                    );
                });
                ui.add_space(tokens::SPACE_SM);
            }
            if skills.is_empty() {
                ui.add_space(tokens::SPACE_2XL);
                ui.vertical_centered(|ui| {
                    let _ = icons::show(ui, Icon::FileText, IconStyle::EMPTY, theme.accent);
                    ui.add_space(tokens::SPACE_MD);
                    // The headline matches the drawer's own empty state
                    // (transcript's `ai_drawer_empty`): FONT_MD, dim — the
                    // accent icon is the focal point, not the text.
                    ui.label(
                        egui::RichText::new(language.t("no_skills"))
                            .color(theme.fg_dim)
                            .size(tokens::FONT_MD),
                    );
                    ui.add_space(tokens::SPACE_MD);
                    ui.label(
                        egui::RichText::new(skills_empty_hint_text(
                            &portal::config::skills_dir().to_string_lossy(),
                            language,
                        ))
                        .color(theme.fg_dim)
                        .size(tokens::FONT_SM),
                    );
                    ui.add_space(tokens::SPACE_MD);
                    // The one action the empty state should offer — the OS
                    // side effect goes through `open_wanted` (the gatherer
                    // opens the folder), keeping this body side-effect free.
                    if ui
                        .add(widgets::text_button(
                            language.t("skills_open_folder_btn"),
                            theme.accent,
                        ))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        *open_wanted = true;
                    }
                });
                return None;
            }
            for (index, skill) in skills.iter().enumerate() {
                let width = ui.available_width();
                let (rect, resp) = ui.allocate_exact_size(
                    egui::vec2(width, tokens::LIST_ROW_HEIGHT),
                    egui::Sense::click(),
                );
                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                widgets::row_hover(ui, rect, resp.hovered(), theme);

                // Gutter icon, then the two-line text column.
                icons::paint_left_centered(
                    ui.painter(),
                    egui::pos2(rect.min.x + ROW_ICON_X, rect.min.y + ROW_LINE1_Y),
                    Icon::FileText,
                    IconStyle::ROW,
                    theme.accent,
                );

                // Right column, line 1: the source pill — painted first
                // because it defines where the name's clip budget ends.
                let badge = match skill.source {
                    portal::agent::skill_files::SkillSource::Global => {
                        language.t("skill_source_global")
                    }
                    portal::agent::skill_files::SkillSource::Project => {
                        language.t("skill_source_project")
                    }
                };
                let pill = paint_source_pill(
                    ui,
                    rect.max.x - tokens::SPACE_MD,
                    rect.min.y + ROW_LINE1_Y,
                    badge,
                    skill.source == portal::agent::skill_files::SkillSource::Project,
                    theme,
                );

                // Right column, line 2: the usage stat (when any). Stale
                // skills (SKILL_STALE_DAYS+) read in warning color — a hint
                // to prune, not an error.
                let stat = skill_stat_for(stats, &skill.name);
                let mut usage_w = 0.0;
                if let Some(s) = &stat {
                    let line = skill_stat_line(s, unix_now, language);
                    let color = if portal::agent::skill_stats::is_stale(s.last_used_at, unix_now) {
                        theme.warning
                    } else {
                        theme.fg_dim
                    };
                    let galley = ui.painter().layout_no_wrap(
                        line,
                        egui::FontId::proportional(tokens::FONT_XS),
                        color,
                    );
                    usage_w = galley.size().x;
                    ui.painter().galley(
                        egui::pos2(
                            rect.max.x - tokens::SPACE_MD - usage_w,
                            rect.min.y + ROW_LINE2_Y - galley.size().y * 0.5,
                        ),
                        galley,
                        color,
                    );
                }

                // Text column: the name (line 1) and description (line 2),
                // each clipped at a pixel budget so long names can never
                // run into the right column, CJK or not.
                let text_x = rect.min.x + ROW_TEXT_X;
                let name_budget = (pill.min.x - tokens::SPACE_SM - text_x).max(32.0);
                let name = widgets::truncate_galley(
                    ui,
                    &skill.name,
                    egui::FontId::proportional(tokens::FONT_BASE),
                    theme.fg_primary,
                    name_budget,
                );
                ui.painter().galley(
                    egui::pos2(text_x, rect.min.y + ROW_LINE1_Y - name.size().y * 0.5),
                    name,
                    theme.fg_primary,
                );
                if !skill.description.trim().is_empty() {
                    let desc_budget = (rect.max.x
                        - tokens::SPACE_MD
                        - if usage_w > 0.0 {
                            usage_w + tokens::SPACE_SM
                        } else {
                            0.0
                        }
                        - text_x)
                        .max(32.0);
                    let desc = widgets::truncate_galley(
                        ui,
                        skill.description.trim(),
                        egui::FontId::proportional(tokens::FONT_XS),
                        theme.fg_dim,
                        desc_budget,
                    );
                    ui.painter().galley(
                        egui::pos2(text_x, rect.min.y + ROW_LINE2_Y - desc.size().y * 0.5),
                        desc,
                        theme.fg_dim,
                    );
                }

                let resp = resp.on_hover_text(skill_row_hover(
                    stat.as_ref(),
                    memories,
                    unix_now,
                    language,
                ));
                if resp.clicked() {
                    return Some(index);
                }
            }
            None
        })
        .inner
}

/// A skill row's source-layer pill, at the line-1 baseline ending on
/// `right`: project skills get the filled badge (accent on `badge_bg` —
/// "this one shadows the global layer"), global ones the outline (fg_dim
/// on `border` — the quiet default). Mirrors the keychain list's two
/// badge recipes. Returns the pill rect (the name clips before it).
fn paint_source_pill(
    ui: &egui::Ui,
    right: f32,
    center_y: f32,
    badge: &str,
    project: bool,
    theme: &ThemeColors,
) -> egui::Rect {
    let (text, text_color) = if project {
        (badge, theme.accent)
    } else {
        (badge, theme.fg_dim)
    };
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        egui::FontId::proportional(tokens::FONT_XS),
        text_color,
    );
    let pad = if project {
        tokens::SPACE_MD
    } else {
        tokens::SPACE_LG
    };
    let w = galley.size().x + pad;
    let rect = egui::Rect::from_min_size(
        egui::pos2(right - w, center_y - PILL_H * 0.5),
        egui::vec2(w, PILL_H),
    );
    if project {
        ui.painter()
            .rect_filled(rect, widgets::pill_rounding(rect), theme.badge_bg);
    } else {
        ui.painter().rect(
            rect,
            widgets::pill_rounding(rect),
            egui::Color32::TRANSPARENT,
            egui::Stroke::new(1.0, theme.border),
        );
    }
    ui.painter().galley(
        egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        text_color,
    );
    rect
}

/// The Skills view footer, docked below the list: where the global library
/// lives and one click to open it. Always visible (the empty state offers
/// its own open button, but "where do skills go" must be answerable while
/// the list has content too). The project layer is named in the hover
/// text, not opened — it depends on the focused session's cwd and is
/// created only when the user puts files there. Hand-drawn like a row:
/// a real 1px divider (the app-wide separator stroke is invisible —
/// `apply_visuals` sets it to `Stroke::NONE`), a ROW-size icon instead of
/// the oversized EMPTY glyph, and the whole row clickable with hover
/// feedback. The OS side effect goes through `open_wanted`. The label
/// splits into a prose prefix and the path in monospace (paths are mono
/// app-wide — sftp breadcrumbs, the editor's directory label), middle-
/// truncated to the pixel budget so a single ellipsis survives narrow
/// panels; `SPACE_XS` above and below the text keeps it off the divider
/// and the panel edge.
fn skills_dir_footer(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    language: &crate::ui::Language,
    open_wanted: &mut bool,
) {
    let dir = portal::config::skills_dir();
    let full = dir.to_string_lossy().to_string();
    // The divider: painted by hand — `ui.separator()` is invisible app-wide.
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 1.0), egui::Sense::hover());
    let y = rect.center().y;
    ui.painter().line_segment(
        [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
        egui::Stroke::new(1.0, theme.border),
    );
    ui.add_space(tokens::SPACE_XS);

    let icon_side = IconStyle::ROW.size;
    // Prose prefix + the path itself in monospace (the app's path
    // convention). Every locale's `skills_dir_hint` is suffix-form
    // ("…: {arg}"), so the empty arg yields exactly the prefix — the
    // path then lays out as its own galley in the mono family.
    let prefix = language.tf("skills_dir_hint", "");
    let prefix_font = egui::FontId::proportional(tokens::FONT_SM);
    let path_font = egui::FontId::monospace(tokens::FONT_SM);
    let prefix_galley =
        ui.painter()
            .layout_no_wrap(prefix.clone(), prefix_font.clone(), theme.fg_dim);
    let text_x = super::shared::PAD + icon_side + tokens::SPACE_SM;
    let path_budget =
        (w - text_x - prefix_galley.size().x - tokens::SPACE_SM - tokens::SPACE_MD).max(32.0);
    // Middle-truncate to the pixel budget so only ONE ellipsis ever shows
    // (a fixed char cap plus pixel truncation could stack two). Digits are
    // monospace, so one glyph's advance measures the budget in characters.
    let char_w = {
        let probe = ui
            .painter()
            .layout_no_wrap("0".repeat(20), path_font.clone(), theme.fg_dim);
        probe.size().x / 20.0
    };
    let path = shorten_path(&full, ((path_budget / char_w) as usize).max(8));
    let path_galley =
        widgets::truncate_galley(ui, &path, path_font.clone(), theme.fg_dim, path_budget);
    let row_h = icon_side.max(prefix_galley.size().y.max(path_galley.size().y));
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, row_h), egui::Sense::click());
    let resp = resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(skills_dir_hover(&full, language));
    widgets::row_hover(ui, rect, resp.hovered(), theme);
    let color = if resp.hovered() {
        theme.fg_primary
    } else {
        theme.fg_dim
    };
    icons::paint_left_centered(
        ui.painter(),
        egui::pos2(rect.min.x + super::shared::PAD, rect.center().y),
        Icon::FolderOpen,
        IconStyle::ROW,
        color,
    );
    // Both galleys were laid out in the idle color; a hover recolor means
    // a second (short) layout of each.
    let (prefix_galley, path_galley) = if resp.hovered() {
        (
            ui.painter().layout_no_wrap(prefix, prefix_font, color),
            widgets::truncate_galley(ui, &path, path_font, color, path_budget),
        )
    } else {
        (prefix_galley, path_galley)
    };
    let mut tx = rect.min.x + text_x;
    let cy = rect.center().y;
    for galley in [prefix_galley, path_galley] {
        let (w, h) = (galley.size().x, galley.size().y);
        ui.painter()
            .galley(egui::pos2(tx, cy - h * 0.5), galley, color);
        tx += w + tokens::SPACE_SM;
    }
    if resp.clicked() {
        *open_wanted = true;
    }
    // Air below: the docked panel grows by this, lifting the text off the
    // composer dock's top edge.
    ui.add_space(tokens::SPACE_XS);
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

    fn skill_named(name: &str) -> SkillFile {
        SkillFile {
            name: name.to_string(),
            description: String::new(),
            source: portal::agent::skill_files::SkillSource::Global,
            path: format!("/tmp/{name}.md"),
            scope: portal::agent::types::Scope::Local,
        }
    }

    fn entry(id: u64, text: &str) -> KnowledgeEntry {
        KnowledgeEntry {
            id,
            text: text.to_string(),
            scope: portal::agent::memory::MemoryScope::Global,
            created_at: 0,
            last_used_at: 0,
            use_count: 0,
        }
    }

    fn stat_with(trigger: &str, ids: &[u64]) -> SkillStat {
        SkillStat {
            name: "deploy".into(),
            uses: 2,
            last_used_at: 100 * 86_400,
            last_path: "/g/deploy.md".into(),
            last_trigger: trigger.to_string(),
            last_memory_ids: ids.to_vec(),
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

    /// `skill_stat_for` matches by the same normalized key the loader uses
    /// (case/trim-insensitive), and `skill_stat_line` renders
    /// "N uses · unused Xd" with the day count floor-divided.
    #[test]
    fn skill_stat_helpers_match_key_and_format_line() {
        let stats = vec![stat_with("", &[])];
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

    /// The hover composes usage + trigger + memory texts, resolving each
    /// injected id to its entry's text; a deleted id degrades to the
    /// "(deleted)" placeholder instead of vanishing. The file path is NOT
    /// in the hover — where the skill lives is the footer's job.
    #[test]
    fn skill_row_hover_lists_trigger_and_memory_texts_with_deleted_placeholder() {
        let lang = crate::ui::Language::English;
        let stat = stat_with("deploy the app", &[1, 2]);
        let memories = vec![entry(1, "use pnpm not npm")];
        let hover = skill_row_hover(Some(&stat), &memories, 100 * 86_400, &lang);
        let lines: Vec<&str> = hover.split('\n').collect();
        assert_eq!(lines.len(), 3, "{hover}");
        assert_eq!(lines[0], "2 uses · unused 0d");
        assert_eq!(lines[1], "Trigger: deploy the app");
        assert_eq!(lines[2], "Memories injected: use pnpm not npm, (deleted)");
        assert!(
            !hover.contains("/tmp/"),
            "the path must not leak into the hover: {hover}"
        );
    }

    /// A pre-attribution stat (empty trigger, no ids) keeps the single
    /// usage line — no empty label lines, no path.
    #[test]
    fn skill_row_hover_omits_blank_trigger_and_ids() {
        let lang = crate::ui::Language::English;
        let stat = stat_with("", &[]);
        let hover = skill_row_hover(Some(&stat), &[], 100 * 86_400, &lang);
        let lines: Vec<&str> = hover.split('\n').collect();
        assert_eq!(lines.len(), 1, "{hover}");
        assert_eq!(lines[0], "2 uses · unused 0d");
        assert!(!hover.contains("/tmp/"));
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

    /// The strip's click semantics: the back button closes the library
    /// (`Some(false)`). The conversation face renders nothing — the entry
    /// moved onto the composer's input box corner (the corner entry test
    /// below covers the open side).
    #[test]
    fn skills_strip_click_semantics() {
        assert_eq!(
            super::super::test_support::click_skills_strip(true),
            Some(false),
            "the back button closes the library"
        );
    }

    /// The corner entry pins to the anchor rect's top-right corner (a 16px
    /// square, 5px inside) and clicking it reports `true`.
    #[test]
    fn skills_corner_entry_pins_and_clicks() {
        use super::super::test_support::{raw_input, theme, EPS};
        let lang = crate::ui::Language::English;
        let theme = theme();
        let id = egui::Id::new("test_corner_entry");
        let anchor = egui::Rect::from_min_size(egui::pos2(560.0, 300.0), egui::vec2(420.0, 60.0));
        let ctx = egui::Context::default();
        let mut rect = None;
        let out = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let _ = paint_corner_entry(ui, &theme, lang, anchor, id);
                });
            rect = ctx.read_response(id).map(|r| r.rect);
        });
        let _ = out;
        let rect = rect.expect("corner entry registered");
        assert!(
            (rect.width() - 16.0).abs() <= EPS,
            "entry must be the 16px square, got {rect:?}"
        );
        assert!(
            (rect.right() - (anchor.right() - 5.0)).abs() <= EPS
                && (rect.top() - (anchor.top() + 5.0)).abs() <= EPS,
            "entry must sit 5px inside the anchor's top-right, got {rect:?}"
        );
        // Click: press, then release.
        let at = rect.center();
        for pressed in [true, false] {
            let mut input = raw_input();
            input.events.push(egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            });
            let mut clicked = false;
            let _ = ctx.run(input, |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        if paint_corner_entry(ui, &theme, lang, anchor, id) {
                            clicked = true;
                        }
                    });
            });
            if !pressed {
                assert!(clicked, "clicking the corner entry must report true");
            }
        }
    }

    /// The strip shares the drawer header's rhythm: each face's control
    /// ends at the shared 12 px right inset, the back button is the
    /// header's 16 px square, and the library title block starts at the
    /// header's 16 px left inset with the fg_dim count beside it. Only the
    /// face's own control is registered (one close path per face).
    #[test]
    fn skills_strip_layout_aligns_header_insets() {
        use super::super::test_support::{render_skills_strip, SCREEN_W};
        let panel_left = SCREEN_W - 460.0;
        let panel_right = SCREEN_W;
        let eps = super::super::test_support::EPS;

        // Conversation face: the strip draws nothing — the entry moved onto
        // the composer's input box corner (pinned by the corner entry test).
        let r = render_skills_strip(false, 3);
        assert!(r.entry.is_none(), "the chat face has no entry button");
        assert!(r.back.is_none(), "the chat face has no back button");

        // Library face: back at the right inset as a 16 px square; title
        // block at the 16 px left inset; a fg_dim count between them.
        let theme = super::super::test_support::theme();
        let r = render_skills_strip(true, 3);
        let back = r.back.expect("back button registered");
        assert!(r.entry.is_none(), "the library face has no entry button");
        assert!(
            (back.max.x - (panel_right - 12.0)).abs() <= eps,
            "back right edge must sit at the 12 px inset, got {:?}",
            back
        );
        assert!(
            (back.width() - 16.0).abs() <= eps,
            "back must be the header's 16 px square, got {:?}",
            back
        );

        // Tessellate and inspect the strip band: the leftmost painted
        // vertex is the title block (icon + title) at the left inset;
        // glyph outlines start within a couple px of their layout origin,
        // hence the 3 px slack. Vertices within 4 px of the panel edge are
        // skipped — the SidePanel paints a full-height hairline seam there
        // that is not strip content. fg_dim vertices between title and
        // back button are the count digits.
        let mut min_x = f32::INFINITY;
        let mut count_painted = false;
        for prim in r.ctx.tessellate(r.shapes, 1.0) {
            if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                for v in &mesh.vertices {
                    if v.pos.y > 40.0 || v.pos.x < panel_left + 4.0 {
                        continue; // strip band only, seam hairline excluded
                    }
                    min_x = min_x.min(v.pos.x);
                    if v.color == theme.fg_dim && v.pos.x > 580.0 && v.pos.x < 930.0 {
                        count_painted = true;
                    }
                }
            }
        }
        let title_x = panel_left + 16.0;
        assert!(
            min_x >= title_x - eps && min_x <= title_x + 3.0,
            "title block must start at the header's 16 px inset ({title_x}), got {min_x}"
        );
        assert!(
            count_painted,
            "the skill count must be painted beside the title"
        );
    }

    /// A row click flips back to the conversation with the ask prompt
    /// pre-filled and the drawer still open.
    #[test]
    fn apply_skill_pick_prefills_and_flips_back() {
        use crate::ui::state::ai_chat::AiChatState;
        let lang = crate::ui::Language::English;
        let mut st = AiChatState {
            open: true,
            skills_view: true,
            ..AiChatState::default()
        };
        apply_skill_pick(&mut st, &lang, "deploy");
        assert_eq!(st.input, lang.tf("skills_ask_prefill", "deploy"));
        assert!(st.open, "the drawer stays open");
        assert!(!st.skills_view, "the library flips back to the chat view");
    }

    fn skill_with_source(
        name: &str,
        source: portal::agent::skill_files::SkillSource,
        description: &str,
    ) -> SkillFile {
        SkillFile {
            name: name.to_string(),
            description: description.to_string(),
            source,
            path: format!("/tmp/{name}.md"),
            scope: portal::agent::types::Scope::Local,
        }
    }

    /// The body paints the real list language: one full-height `bg_primary`
    /// backdrop field behind rows taller than the rows themselves, exactly
    /// one filled badge (project pill) and one outlined badge (global
    /// pill), accent gutter glyphs at the icon column, and nothing painted
    /// past the right inset — the pixel budgets hold.
    #[test]
    fn skills_body_paints_field_rows_and_pills() {
        use super::super::test_support::{render_skills_body, theme, EPS, SCREEN_W};
        use portal::agent::skill_files::SkillSource;
        let skills = vec![
            skill_named("deploy"),
            skill_with_source(
                "audit",
                SkillSource::Project,
                "Review the security posture before releases",
            ),
        ];
        let th = theme();
        let r = render_skills_body(&skills, &[], &th);
        let panel_left = SCREEN_W - 460.0;
        let panel_right = SCREEN_W;

        // Count the rect shapes by their paint.
        let mut field = Vec::new();
        let mut filled_pills = Vec::new();
        let mut outlined_pills = Vec::new();
        for cs in &r.shapes {
            if let egui::Shape::Rect(rect) = &cs.shape {
                if rect.fill == th.bg_primary {
                    field.push(rect.rect);
                } else if rect.fill == th.badge_bg {
                    filled_pills.push(rect.rect);
                } else if rect.fill == egui::Color32::TRANSPARENT && rect.stroke.color == th.border
                {
                    outlined_pills.push(rect.rect);
                }
            }
        }
        // One backdrop field, taller than both rows (52 × 2): the field is
        // the remaining full-height rect, not a per-row wash.
        assert_eq!(field.len(), 1, "exactly one bg_primary field");
        assert!(
            field[0].height() > 2.0 * tokens::LIST_ROW_HEIGHT,
            "field must span beyond the rows, got {:?}",
            field[0]
        );
        assert!((field[0].min.x - panel_left).abs() <= EPS);
        // Project pill = filled, ending at the right inset.
        assert_eq!(filled_pills.len(), 1, "exactly one filled (project) pill");
        assert!(
            (filled_pills[0].max.x - (panel_right - tokens::SPACE_MD)).abs() <= 1.5,
            "pill ends at the 12px inset, got {:?}",
            filled_pills[0]
        );
        // Global pill = outline.
        assert_eq!(
            outlined_pills.len(),
            1,
            "exactly one outlined (global) pill"
        );
        assert!(
            (outlined_pills[0].max.x - (panel_right - tokens::SPACE_MD)).abs() <= 1.5,
            "outline pill ends at the 12px inset, got {:?}",
            outlined_pills[0]
        );

        // Accent gutter glyphs at the icon column (x = left + 24), row 1.
        let mut icon_glyphs = 0;
        for prim in r.ctx.tessellate(r.shapes.clone(), 1.0) {
            if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                for v in &mesh.vertices {
                    if v.color == th.accent
                        && v.pos.y < tokens::LIST_ROW_HEIGHT
                        && v.pos.x > panel_left + ROW_ICON_X - 2.0
                        && v.pos.x < panel_left + ROW_ICON_X + IconStyle::ROW.size + 2.0
                    {
                        icon_glyphs += 1;
                    }
                }
            }
        }
        assert!(
            icon_glyphs > 0,
            "accent gutter icon missing at the icon column"
        );

        // No TEXT paints past the right inset in the row band (2px slack
        // for anti-aliased edges): the full-width field legitimately
        // reaches the panel edge, so the check is scoped to the text
        // colors (name/description/hover-eligible colors only).
        let text_colors = [th.fg_primary, th.fg_dim, th.warning];
        for prim in r.ctx.tessellate(r.shapes, 1.0) {
            if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                for v in &mesh.vertices {
                    if v.pos.y < 2.0 * tokens::LIST_ROW_HEIGHT && text_colors.contains(&v.color) {
                        assert!(
                            v.pos.x <= panel_right - tokens::SPACE_MD + 2.0,
                            "text vertex at {} pokes past the right inset",
                            v.pos.x
                        );
                    }
                }
            }
        }
    }

    /// The reason the backdrop field exists: on OneDark, `hover_bg ==
    /// bg_elevated` exactly, so a row hover washed onto the panel surface
    /// was invisible. With the field, the hover wash lands on `bg_primary`
    /// and is a real highlight. Deleting the field turns this red.
    #[test]
    fn skills_row_hover_contrasts_on_one_dark() {
        use super::super::test_support::{render_skills_body, EPS, SCREEN_W};
        let th = crate::ui::theme::ThemePreset::OneDark.colors();
        // The trap is real in this theme: identical colors on the panel.
        assert_eq!(th.hover_bg, th.bg_elevated);
        assert_ne!(
            th.hover_bg, th.bg_primary,
            "the field must differ from the wash"
        );

        let skills = vec![skill_named("deploy")];
        let move_pointer = egui::Event::PointerMoved(egui::pos2(SCREEN_W - 230.0, 26.0));
        let r = render_skills_body(&skills, &[move_pointer], &th);

        let mut field_h: f32 = 0.0;
        let mut wash = None;
        for cs in &r.shapes {
            if let egui::Shape::Rect(rect) = &cs.shape {
                if rect.fill == th.bg_primary {
                    field_h = field_h.max(rect.rect.height());
                } else if rect.fill == th.hover_bg
                    && rect.rect.height() > tokens::LIST_ROW_HEIGHT / 2.0
                {
                    wash = Some(rect.rect);
                }
            }
        }
        assert!(field_h > tokens::LIST_ROW_HEIGHT, "backdrop field missing");
        let wash = wash.expect("row hover must paint a hover_bg wash taller than half a row");
        assert!(
            (wash.height() - tokens::LIST_ROW_HEIGHT).abs() <= EPS,
            "the wash covers the whole row, got {:?}",
            wash
        );
    }

    /// A row click reports the row index through the body's return value
    /// and does NOT request opening the folder; clicking the footer dock
    /// does the opposite (folder open, no row).
    #[test]
    fn skills_row_click_reports_row_index_and_footer_stays_separate() {
        use super::super::test_support::click_skills_body;
        let skills = vec![skill_named("deploy"), skill_named("audit")];
        // Row 1 center (rows start at the panel top; half a row in).
        let (clicked, open) =
            click_skills_body(&skills, |r| egui::pos2(r.center().x, r.top() + 26.0));
        assert_eq!(clicked, Some(0), "the first row reports index 0");
        assert!(!open, "a row click never opens the folder");

        // The footer dock sits at the very bottom of the panel.
        let (clicked, open) =
            click_skills_body(&skills, |r| egui::pos2(r.center().x, r.bottom() - 12.0));
        assert_eq!(clicked, None, "a footer click is not a row click");
        assert!(open, "the footer click requests the folder open");
    }

    /// The empty state: accent-colored icon AND accent button text — the
    /// one action (opening the skills folder) is offered right where the
    /// "no skills" notice is. No pills (no rows).
    #[test]
    fn skills_empty_state_paints_accent_icon_and_open_button() {
        use super::super::test_support::{render_skills_body, theme};
        let th = theme();
        let r = render_skills_body(&[], &[], &th);

        // Accent vertices in two bands: the 32px icon near the top of the
        // centered block, and the button text further down.
        let shapes = r.shapes.clone();
        let mut icon_band = 0;
        let mut button_min_x = f32::INFINITY;
        let mut button_max_x = f32::NEG_INFINITY;
        for prim in r.ctx.tessellate(shapes, 1.0) {
            if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                for v in &mesh.vertices {
                    if v.color != th.accent {
                        continue;
                    }
                    if v.pos.y < 80.0 {
                        icon_band += 1;
                    } else if v.pos.y > 90.0 {
                        button_min_x = button_min_x.min(v.pos.x);
                        button_max_x = button_max_x.max(v.pos.x);
                    }
                }
            }
        }
        assert!(icon_band > 0, "the empty-state icon must be accent-colored");
        assert!(
            button_max_x - button_min_x > 80.0,
            "the open-folder button text must be painted in accent ({button_min_x}..{button_max_x})"
        );

        // And no row furniture in an empty library.
        for cs in &r.shapes {
            if let egui::Shape::Rect(rect) = &cs.shape {
                assert_ne!(rect.fill, th.badge_bg, "no source pills in the empty state");
            }
        }
    }

    /// The empty-state hint middle-truncates the embedded path (like the
    /// footer) so the centered sentence cannot wrap mid-path; short paths
    /// pass through verbatim.
    #[test]
    fn skills_empty_hint_shortens_embedded_path() {
        let lang = crate::ui::Language::English;
        let long = "/Users/x/Library/Application Support/portal/skills";
        let hint = skills_empty_hint_text(long, &lang);
        assert!(
            hint.contains('…'),
            "a long path must be middle-truncated: {hint}"
        );
        assert!(
            !hint.contains("Application Support"),
            "the path's middle must not survive: {hint}"
        );
        let short = skills_empty_hint_text("/tmp/skills", &lang);
        assert!(short.contains("/tmp/skills"), "{short}");
        assert!(
            !short.contains('…'),
            "a short path must not be truncated: {short}"
        );
    }

    /// The footer label splits into the prose prefix and the path rendered
    /// in monospace — the app's path convention — with the folder tail
    /// preserved by the middle truncation.
    #[test]
    fn skills_footer_renders_prefix_and_mono_path() {
        use super::super::test_support::{render_skills_body, theme, SCREEN_H};
        let th = theme();
        let skills = vec![skill_named("deploy")];
        let r = render_skills_body(&skills, &[], &th);
        let band = SCREEN_H - 60.0;
        let mut prefix_seen = false;
        let mut mono_path = false;
        for cs in &r.shapes {
            if let egui::Shape::Text(t) = &cs.shape {
                if t.pos.y < band {
                    continue;
                }
                let text = t.galley.text();
                if text.contains("Global skills folder:") {
                    prefix_seen = true;
                }
                if t.galley
                    .job
                    .sections
                    .first()
                    .map(|s| &s.format.font_id.family)
                    == Some(&egui::FontFamily::Monospace)
                {
                    mono_path = text.contains("skills");
                }
            }
        }
        assert!(prefix_seen, "the prose prefix galley is missing");
        assert!(
            mono_path,
            "no monospace path galley in the footer band (or it lost its tail)"
        );
    }

    /// The footer text keeps `SPACE_XS` of air: below the hand-drawn
    /// divider and above the panel edge (the composer dock follows it).
    #[test]
    fn skills_footer_text_has_vertical_breathing_room() {
        use super::super::test_support::{render_skills_body, theme, SCREEN_H};
        let th = theme();
        let skills = vec![skill_named("deploy")];
        let r = render_skills_body(&skills, &[], &th);
        let band = SCREEN_H - 60.0;
        let mut divider_y = 0.0_f32;
        let mut text_top = f32::INFINITY;
        let mut text_bottom = f32::NEG_INFINITY;
        for cs in &r.shapes {
            match &cs.shape {
                egui::Shape::LineSegment { points, .. } => {
                    if points[0].y > band {
                        divider_y = divider_y.max(points[0].y);
                    }
                }
                egui::Shape::Text(t) => {
                    if t.pos.y > band {
                        text_top = text_top.min(t.pos.y);
                        text_bottom = text_bottom.max(t.pos.y + t.galley.size().y);
                    }
                }
                _ => {}
            }
        }
        assert!(
            divider_y > band,
            "footer divider missing from the bottom band"
        );
        assert!(
            text_top - divider_y >= tokens::SPACE_XS - 1.0,
            "text must clear the divider by SPACE_XS ({text_top} vs {divider_y})"
        );
        assert!(
            SCREEN_H - text_bottom >= tokens::SPACE_XS - 1.0,
            "text must keep SPACE_XS off the panel bottom ({text_bottom})"
        );
    }
}
