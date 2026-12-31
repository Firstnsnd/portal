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
//! Clicking a skill pre-fills the composer's ask prompt and closes the
//! library; the model then loads it through the normal load_skill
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
            if skills_view {
                // Library header: what this surface is, how much is in it,
                // and how to leave it. The back button reuses the drawer
                // header's X (same icon style, same 16px target) so the two
                // stacked closes read as one system.
                ui.horizontal(|ui| {
                    let _ = icons::show(ui, Icon::FileText, IconStyle::INLINE, theme.accent);
                    ui.label(
                        egui::RichText::new(lang.t("skills"))
                            .color(theme.fg_primary)
                            .size(tokens::FONT_BASE)
                            .strong(),
                    );
                    ui.add_space(tokens::SPACE_XS);
                    ui.label(
                        egui::RichText::new(skills_count.to_string())
                            .color(theme.fg_dim)
                            .size(tokens::FONT_SM),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if strip_icon_button(ui, theme, Icon::X, id_salt.with("back")).clicked() {
                            clicked = Some(false);
                        }
                    });
                });
            } else {
                // Entry point: a quiet right-aligned accessory to the
                // conversation, with a real hover affordance. The horizontal
                // wrapper pins the row to the ui's top (a bare right-to-left
                // layout on the full-height panel ui would center the row
                // vertically — the scatter trap).
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if paint_entry_button(ui, theme, lang, id_salt.with("entry")) {
                            clicked = Some(true);
                        }
                    });
                });
            }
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

/// The conversation view's library entry: a small icon+label button with a
/// hover wash and recolor — the `icon_text_button` face this replaces had
/// neither. Painted by hand so the hover treatment stays local to this one
/// button and the other callers keep their behavior.
fn paint_entry_button(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    lang: crate::ui::Language,
    id: egui::Id,
) -> bool {
    let font = egui::FontId::proportional(tokens::FONT_MD);
    // Measure with the idle color first; a hover recolor means a second
    // layout (one short word — negligible).
    let base =
        ui.painter()
            .layout_no_wrap(lang.t("skills").to_string(), font.clone(), theme.fg_dim);
    let icon_side = IconStyle::INLINE.size;
    let gap = tokens::SPACE_XS;
    let w = icon_side + gap + base.size().x;
    let h = icon_side.max(base.size().y);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
    let resp = ui
        .interact(rect, id, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let hovered = resp.hovered();
    if hovered {
        ui.painter()
            .rect_filled(rect, tokens::RADIUS_CONTROL, theme.hover_bg);
    }
    let color = if hovered {
        theme.fg_primary
    } else {
        theme.fg_dim
    };
    let galley = if hovered {
        ui.painter()
            .layout_no_wrap(lang.t("skills").to_string(), font, color)
    } else {
        base
    };
    icons::paint_centered(
        ui.painter(),
        egui::pos2(rect.min.x + icon_side * 0.5, rect.center().y),
        Icon::FileText,
        IconStyle::INLINE,
        color,
    );
    ui.painter().galley(
        egui::pos2(
            rect.min.x + icon_side + gap,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        color,
    );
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

/// The row's hover text: the path, the usage line, and — when the stat
/// carries attribution — the triggering query and the memory entries that
/// were injected that turn. Each id resolves to its entry's text; a deleted
/// entry degrades to a "(deleted)" placeholder rather than hiding the line
/// (the id proves there WAS an entry). Pure so tests pin the composition.
fn skill_row_hover(
    skill: &SkillFile,
    stat: Option<&SkillStat>,
    memories: &[KnowledgeEntry],
    now: u64,
    language: &crate::ui::Language,
) -> String {
    let mut lines = vec![skill.path.clone()];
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

/// The AI drawer's Skills view: list the local library with per-skill usage
/// stats and attribution hovers, and the footer below. A skill-row click
/// applies its effects directly to the run state (pre-fill + view flip back
/// to Chat); the caller draws the Chat view next frame.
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

    egui::ScrollArea::vertical()
        .id_salt(id_salt.with("skills_list"))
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
                        resp
                    }
                    None => resp,
                };
                let resp = resp.on_hover_text(skill_row_hover(
                    skill,
                    stat.as_ref(),
                    &memories,
                    unix_now,
                    language,
                ));
                if resp.clicked() {
                    // Switch back to the Chat view with the ask prompt
                    // pre-filled; the drawer stays open. The composer draws
                    // next frame and seeds from this text.
                    if let Ok(mut st) = tab.ai_chat.lock() {
                        st.input = language.tf("skills_ask_prefill", &skill.name);
                        st.open = true;
                        st.skills_view = false;
                    }
                }
            }
        });

    skills_dir_footer(ui, theme, language);
}

/// The Skills view footer, below the list: where the global library lives
/// and one click to open it. Always visible (the empty state repeats the
/// path in its centered hint, but "where do skills go" must be answerable
/// while the list has content too). The project layer is named in the hover
/// text, not opened — it depends on the focused session's cwd and is created
/// only when the user puts files there.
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
                    egui::RichText::new(language.tf("skills_dir_hint", &shorten_path(&full, 44)))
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

    /// The hover composes path + usage + trigger + memory texts, resolving
    /// each injected id to its entry's text; a deleted id degrades to the
    /// "(deleted)" placeholder instead of vanishing.
    #[test]
    fn skill_row_hover_lists_trigger_and_memory_texts_with_deleted_placeholder() {
        let lang = crate::ui::Language::English;
        let skill = skill_named("deploy");
        let stat = stat_with("deploy the app", &[1, 2]);
        let memories = vec![entry(1, "use pnpm not npm")];
        let hover = skill_row_hover(&skill, Some(&stat), &memories, 100 * 86_400, &lang);
        let lines: Vec<&str> = hover.split('\n').collect();
        assert_eq!(lines.len(), 4, "{hover}");
        assert_eq!(lines[0], "/tmp/deploy.md");
        assert_eq!(lines[1], "2 uses · unused 0d");
        assert_eq!(lines[2], "Trigger: deploy the app");
        assert_eq!(lines[3], "Memories injected: use pnpm not npm, (deleted)");
    }

    /// A pre-attribution stat (empty trigger, no ids) keeps the short
    /// two-line hover — no empty label lines.
    #[test]
    fn skill_row_hover_omits_blank_trigger_and_ids() {
        let lang = crate::ui::Language::English;
        let skill = skill_named("deploy");
        let stat = stat_with("", &[]);
        let hover = skill_row_hover(&skill, Some(&stat), &[], 100 * 86_400, &lang);
        let lines: Vec<&str> = hover.split('\n').collect();
        assert_eq!(lines.len(), 2, "{hover}");
        assert_eq!(lines[0], "/tmp/deploy.md");
        assert_eq!(lines[1], "2 uses · unused 0d");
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

    /// The strip's click semantics: the entry button opens the library
    /// (`Some(true)`), the back button closes it (`Some(false)`).
    #[test]
    fn skills_strip_click_semantics() {
        assert_eq!(
            super::super::test_support::click_skills_strip(false),
            Some(true),
            "the entry button opens the library"
        );
        assert_eq!(
            super::super::test_support::click_skills_strip(true),
            Some(false),
            "the back button closes the library"
        );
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

        // Conversation face: entry button at the right inset, no back.
        let r = render_skills_strip(false, 3);
        let entry = r.entry.expect("entry button registered");
        assert!(r.back.is_none(), "the chat face has no back button");
        assert!(
            (entry.max.x - (panel_right - 12.0)).abs() <= eps,
            "entry right edge must sit at the 12 px inset, got {:?}",
            entry
        );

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
}
