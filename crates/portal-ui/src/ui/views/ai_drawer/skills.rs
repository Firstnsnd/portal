//! The AI drawer's Skills browser plumbing: the composer corner entry that
//! opens the full-window skill browser (see [`super::skill_viewer`]), the
//! TTL-cached library scan that feeds it, and the Ask fold that sends a
//! skill back to the composer. The browser itself is the diff-viewer-shaped
//! takeover — the library list is its left column — so the drawer keeps
//! only this entry. The listing covers the LOCAL library only (global +
//! local project layer; an SSH-focused tab scans with an empty cwd, so its
//! remote project layer drops out). Everything still routes through the
//! normal load_skill approval, so this surface adds no new injection path.

use eframe::egui;

use crate::ui::icons::{self, Icon, IconStyle};
use crate::ui::pane::Tab;
use crate::ui::theme::ThemeColors;
use crate::ui::tokens;
use portal::agent::skill_files::SkillFile;

/// The conversation view's library entry: a small icon button floating
/// just OUTSIDE the composer input box's top-right corner (the anchor rect
/// comes from [`super::composer::draw_composer`]) — flush with the box's
/// right edge, a couple of px above its top edge, in the empty margin band.
/// It allocates no layout space, with the standard hover wash + recolor and
/// an explicit interact id (hash-free, position-independent) so headless tests
/// can read and click it.
///
/// `used` = the browser has been opened at least once this session. While
/// it is false, hovering paints the `skills_entry_hint` label immediately
/// beside the icon — egui's own tooltip waits out a delay and is cancelled
/// by any pointer wobble, so a first-time user can hover-and-click and
/// never learn what the icon is; the hint must not be missable until they
/// have used the entry once. Afterwards the ordinary tooltip takes over.
/// Returns whether it was clicked.
pub(super) fn paint_corner_entry(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    lang: crate::ui::Language,
    input_rect: egui::Rect,
    id: egui::Id,
    used: bool,
) -> bool {
    let side = 16.0;
    let gap = 2.0;
    let rect = egui::Rect::from_min_size(
        egui::pos2(input_rect.right() - side, input_rect.top() - gap - side),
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
    if hovered && !used {
        // Immediate first-use hint, right-aligned against the icon (clamped
        // so it cannot walk out of the drawer's left edge).
        let galley = ui.painter().layout_no_wrap(
            lang.t("skills_entry_hint").to_string(),
            egui::FontId::proportional(tokens::FONT_SM),
            theme.fg_dim,
        );
        let x = (rect.left() - 6.0 - galley.size().x).max(ui.clip_rect().left() + 4.0);
        let pos = egui::pos2(x, rect.center().y - galley.size().y * 0.5);
        ui.painter().galley(pos, galley, theme.fg_dim);
    }
    // The delayed egui tooltip only joins after the first use — alongside
    // the immediate hint it would read as two labels.
    let resp = if used {
        resp.on_hover_text(lang.t("skills"))
    } else {
        resp
    };
    resp.clicked()
}

/// The composer's `/` picker library for this frame: empty unless skills
/// are enabled AND a slash draft is live (the TTL cache makes this at most
/// one scan per 2 s of typing). With the gate off the dispatch expands
/// nothing — offering completions would send `/name` to the model as bare
/// text — so the picker must not open at all. Pure gate (the scan itself
/// stays in [`ensure_library`]) so the gate is testable without a real
/// drawer frame.
pub(super) fn slash_library_for(
    skills_enabled: bool,
    composer_text: &str,
    tab: &mut Tab,
) -> Vec<SkillFile> {
    if skills_enabled && portal::agent::skill_files::slash_prefix_len(composer_text).is_some() {
        ensure_library(tab)
    } else {
        Vec::new()
    }
}

/// Whether the composer corner entry renders this frame. It IS the
/// takeover's open button, so while the full-window skill browser is up the
/// entry must be gone — clicking it there would re-run `open_state` and
/// reset the browser's position. (8e33c72 guarded this; the 5012cfc
/// refactor dropped the guard and the reset shipped with it.) Pure so the
/// hiding contract is testable headless.
pub(super) fn corner_entry_visible(skill_viewer_open: bool) -> bool {
    !skill_viewer_open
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

/// The TTL-cached library snapshot for the focused session, rescanning when
/// the cache is stale. Local fs only, and small libraries — this is the one
/// place the drawer touches skill files, throttled by the TTL cache. The
/// corner entry calls this once per click (never per frame), and the result
/// seeds the full-window browser's list.
pub(super) fn ensure_library(tab: &mut Tab) -> Vec<SkillFile> {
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
    if skills_cache_stale(&tab.skills_cache, now) {
        let files =
            portal::agent::skill_files::scan_dirs(&dirs, &portal::agent::store::LocalStore, None);
        tab.skills_cache = Some((now, files));
    }
    tab.skills_cache
        .as_ref()
        .map(|(_, files)| files.clone())
        .unwrap_or_default()
}

/// The skill viewer's Ask fold: prefill the composer's ask prompt and make
/// sure the drawer is open on the conversation view. The caller closes the
/// viewer on top of this. Pure so the ask path is testable without a real
/// lock/fs.
pub(super) fn apply_skill_pick(
    st: &mut crate::ui::state::ai_chat::AiChatState,
    language: &crate::ui::Language,
    name: &str,
) {
    st.input = language.tf("skills_ask_prefill", name);
    st.open = true;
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

    #[test]
    fn skills_cache_never_scanned_is_stale() {
        assert!(skills_cache_stale(&None, std::time::Instant::now()));
    }

    /// With the skills gate OFF, a live `/` draft must yield an empty
    /// library AND no scan at all — the dispatch would expand nothing, so
    /// the picker must not open, and the (possibly SFTP-speed) scan must
    /// not run per frame.
    #[test]
    fn slash_library_gate_off_yields_nothing_and_never_scans() {
        let mut tab = crate::ui::pane::test_tab("gate off");
        let lib = slash_library_for(false, "/deploy", &mut tab);
        assert!(lib.is_empty(), "the gate must suppress the picker library");
        assert!(
            tab.skills_cache.is_none(),
            "a gated frame must not pay for a scan (cache must stay cold)"
        );
    }

    /// With the gate ON, only a slash-prefixed draft opens the library — a
    /// plain draft neither shows rows nor pays for a scan.
    #[test]
    fn slash_library_requires_a_leading_slash() {
        let mut tab = crate::ui::pane::test_tab("no slash");
        let lib = slash_library_for(true, "why is vim slow over this hop?", &mut tab);
        assert!(lib.is_empty());
        assert!(tab.skills_cache.is_none(), "no draft, no scan");
    }

    /// Gate ON + live slash draft: the library is served (scan runs, cache
    /// warms). File CONTENTS stay unasserted — this machine's global layer
    /// is whatever it is.
    #[test]
    fn slash_library_scans_for_a_live_slash_draft() {
        let mut tab = crate::ui::pane::test_tab("slash draft");
        let lib = slash_library_for(true, "/de", &mut tab);
        assert!(
            tab.skills_cache.is_some(),
            "a live slash draft must have warmed the library cache"
        );
        // The returned rows ARE the cached snapshot.
        let cached = tab.skills_cache.as_ref().map(|(_, files)| files.clone());
        assert_eq!(lib, cached.unwrap_or_default());
    }

    /// The corner entry is the takeover's open button: while the full-window
    /// skill browser is up it must be gone (clicking it there would reset
    /// the browser's position); closed, it is back.
    #[test]
    fn corner_entry_hides_while_the_takeover_is_open() {
        assert!(
            corner_entry_visible(false),
            "closed takeover: the entry is the open button and must show"
        );
        assert!(
            !corner_entry_visible(true),
            "open takeover: the entry must be hidden, not a reset button"
        );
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

    /// The corner entry pins to the anchor rect's top-right corner (a 16px
    /// square, 2px above its top edge, flush with its right edge) and
    /// clicking it reports `true`.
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
                    let _ = paint_corner_entry(ui, &theme, lang, anchor, id, false);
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
            (rect.right() - anchor.right()).abs() <= EPS
                && (rect.bottom() - (anchor.top() - 2.0)).abs() <= EPS,
            "entry must float outside the anchor's top-right (flush right, 2px above), got {rect:?}"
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
                        if paint_corner_entry(ui, &theme, lang, anchor, id, false) {
                            clicked = true;
                        }
                    });
            });
            if !pressed {
                assert!(clicked, "clicking the corner entry must report true");
            }
        }
    }

    /// The first-use hint paints immediately beside the icon on hover and
    /// disappears once the entry has been used — it must not depend on
    /// egui's delayed (and easily cancelled) tooltip.
    #[test]
    fn skills_entry_hint_paints_until_first_use() {
        use super::super::test_support::{raw_input, theme};
        let lang = crate::ui::Language::English;
        let theme = theme();
        let id = egui::Id::new("test_corner_entry_hint");
        let anchor = egui::Rect::from_min_size(egui::pos2(560.0, 300.0), egui::vec2(420.0, 60.0));
        let hint = lang.t("skills_entry_hint");
        let hover_frame = |ctx: &egui::Context, used: bool| {
            let mut input = raw_input();
            input.events.push(egui::Event::PointerMoved(
                anchor.right_top() - egui::vec2(8.0, 10.0),
            ));
            let out = ctx.run(input, |ctx| {
                egui::SidePanel::right("drawer")
                    .exact_width(460.0)
                    .show(ctx, |ui| {
                        let _ = paint_corner_entry(ui, &theme, lang, anchor, id, used);
                    });
            });
            out.shapes
                .iter()
                .any(|clipped| matches!(&clipped.shape, egui::epaint::Shape::Text(t) if t.galley.text() == hint))
        };
        let ctx = egui::Context::default();
        // Warm-up frame so the pointer position from the hover event lands
        // (hover state registers on the frame after the move).
        let _ = ctx.run(raw_input(), |ctx| {
            egui::SidePanel::right("drawer")
                .exact_width(460.0)
                .show(ctx, |ui| {
                    let _ = paint_corner_entry(ui, &theme, lang, anchor, id, false);
                });
        });
        assert!(
            hover_frame(&ctx, false),
            "hover must paint the hint immediately before the first use"
        );
        assert!(
            !hover_frame(&ctx, true),
            "after the first use the hint must give way to the ordinary tooltip"
        );
    }

    /// Ask: prefills the composer and keeps the drawer open on the
    /// conversation; the viewer's close is the caller's job.
    #[test]
    fn apply_skill_pick_prefills_and_keeps_drawer_open() {
        use crate::ui::state::ai_chat::AiChatState;
        let lang = crate::ui::Language::English;
        let mut st = AiChatState {
            open: false,
            ..AiChatState::default()
        };
        apply_skill_pick(&mut st, &lang, "deploy");
        assert_eq!(st.input, lang.tf("skills_ask_prefill", "deploy"));
        assert!(st.open, "the drawer opens with the prefill");
    }
}
