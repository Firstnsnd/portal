//! Headless-render support shared by the drawer module test suites: the
//! offscreen egui harness (`raw_input`/`theme`/`draw_bubbles_in_drawer`),
//! tessellation-based measurement helpers, click simulators, and session/
//! host fixtures. Not compiled outside `cfg(test)`.

use crate::ui::state::ai_chat::DiffViewerState;
use crate::ui::types::session::SessionKind;
use portal::agent::types::ToolCard;
use portal::config::{AuthMethod, HostEntry};
use portal::llm::types::{ChatMessage, ChatRole};
use portal::terminal::RealPtySession;
use std::time::Instant;

use eframe::egui;

use super::header::mode_switch;
use super::skills::{draw_skills_body, draw_skills_strip};
use super::tool_cards::draw_file_change_group;
use super::transcript::draw_bubble;

pub(crate) const SCREEN_W: f32 = 1000.0;
pub(crate) const SCREEN_H: f32 = 800.0;
/// Tolerance for comparisons against layout rects.
pub(crate) const EPS: f32 = 0.5;
/// The composer id handed to the viewer in tests; only the menu's
/// send-to-AI focus request uses it.
pub(crate) fn composer_id() -> egui::Id {
    egui::Id::new("test_composer")
}

pub(crate) fn raw_input() -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(SCREEN_W, SCREEN_H),
        )),
        ..Default::default()
    }
}

pub(crate) fn theme() -> crate::ui::ThemeColors {
    crate::ui::theme::ThemePreset::all()[0].colors()
}

/// Draw `messages` through the real `draw_bubble` inside a chat drawer of
/// `drawer_width` px, returning `(list_min_rect, visible_bounds)`:
/// - `list_min_rect` — the content Ui's `min_rect` (spans the viewport
///   width by design, `auto_shrink` false),
/// - `visible_bounds` — union of every mesh's vertex bbox intersected with
///   its clip rect (what can actually show up on screen; scissored-away
///   geometry excluded).
pub(crate) fn draw_bubbles_in_drawer(
    drawer_width: f32,
    messages: &[ChatMessage],
) -> (egui::Rect, egui::Rect) {
    let ctx = egui::Context::default();
    let mut list_min_rect = egui::Rect::NOTHING;
    let out = ctx.run(raw_input(), |ctx| {
        let theme = theme();
        egui::SidePanel::right("drawer")
            .exact_width(drawer_width)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for msg in messages {
                            let mut run_wanted: Option<String> = None;
                            let mut composer_wanted: Option<String> = None;
                            draw_bubble(
                                ui,
                                &msg.content,
                                msg.role == ChatRole::User,
                                &theme,
                                crate::ui::Language::English,
                                egui::Id::new("test_composer"),
                                &mut run_wanted,
                                &mut composer_wanted,
                            );
                        }
                        list_min_rect = ui.min_rect();
                    });
            });
    });
    let mut visible = egui::Rect::NOTHING;
    for prim in ctx.tessellate(out.shapes, 1.0) {
        let mut mesh_x = (f32::INFINITY, f32::NEG_INFINITY);
        if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
            for v in &mesh.vertices {
                mesh_x.0 = mesh_x.0.min(v.pos.x);
                mesh_x.1 = mesh_x.1.max(v.pos.x);
            }
        }
        // Vertices outside the clip rect are scissored away on the GPU, so
        // the visible extent of a mesh never leaves its clip rect.
        let r =
            egui::Rect::from_x_y_ranges(mesh_x.0..=mesh_x.1, 0.0..=0.0).intersect(prim.clip_rect);
        if !r.is_negative() {
            visible = if visible == egui::Rect::NOTHING {
                r
            } else {
                visible.union(r)
            };
        }
    }
    (list_min_rect, visible)
}

/// Click a point on a headlessly rendered file-change run and return the
/// viewer state reported through the out-param.
pub(crate) fn click_group_at(
    cards: Vec<ToolCard>,
    at: impl Fn(egui::Rect) -> egui::Pos2,
) -> Option<DiffViewerState> {
    let lang = crate::ui::Language::English;
    let theme = theme();
    let draw = |ui: &mut egui::Ui, cards: &[ToolCard], open: &mut Option<DiffViewerState>| {
        let r: Vec<&ToolCard> = cards.iter().collect();
        draw_file_change_group(ui, &theme, lang, &r, open)
    };

    // Frame 1: locate the group rect.
    let ctx = egui::Context::default();
    let mut click_at = egui::pos2(0.0, 0.0);
    let _ = ctx.run(raw_input(), |ctx| {
        egui::SidePanel::right("drawer")
            .exact_width(460.0)
            .show(ctx, |ui| {
                let mut none = None;
                let r = draw(ui, &cards, &mut none);
                click_at = at(r);
            });
    });

    // Frame 2: press, frame 3: release — a clean click.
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
            .show(ctx, |ui| draw(ui, &cards, &mut out));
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
            .show(ctx, |ui| draw(ui, &cards, &mut out));
    });
    out
}

/// Centers of glyph clusters painted in `color` — used to click
/// specific rows (each row carries one such colored status chip). The
/// cluster's own x is used too: the transcript is a right-side panel,
/// so hardcoded x values would land outside it.
pub(crate) fn colored_row_centers(
    ctx: &egui::Context,
    shapes: Vec<egui::epaint::ClippedShape>,
    color: egui::Color32,
) -> Vec<egui::Pos2> {
    let mut pts: Vec<egui::Pos2> = Vec::new();
    for prim in ctx.tessellate(shapes, 1.0) {
        if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
            for v in &mesh.vertices {
                if v.color == color {
                    pts.push(v.pos);
                }
            }
        }
    }
    pts.sort_by(|a, b| a.y.partial_cmp(&b.y).unwrap());
    let mut centers: Vec<egui::Pos2> = Vec::new();
    let mut cluster: Vec<egui::Pos2> = Vec::new();
    for p in pts {
        if let Some(last) = cluster.last() {
            if p.y - last.y > 8.0 {
                centers.push(cluster_center(&cluster));
                cluster.clear();
            }
        }
        cluster.push(p);
    }
    if !cluster.is_empty() {
        centers.push(cluster_center(&cluster));
    }
    centers
}

pub(crate) fn cluster_center(cluster: &[egui::Pos2]) -> egui::Pos2 {
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
    );
    for p in cluster {
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
        min_y = min_y.min(p.y);
        max_y = max_y.max(p.y);
    }
    egui::pos2((min_x + max_x) / 2.0, (min_y + max_y) / 2.0)
}

/// Click the center of the headlessly rendered mode switch's Agent
/// segment and report the returned click flags (chat, agent).
pub(crate) fn click_mode_segment(agent_mode: bool, enabled: bool) -> (bool, bool) {
    let lang = crate::ui::Language::English;
    let theme = theme();
    let salt = egui::Id::new("test_mode_switch");
    let agent_seg_id = salt.with("agent");
    let draw = |ui: &mut egui::Ui| mode_switch(ui, &theme, lang, agent_mode, enabled, salt);

    // Frame 1: locate the agent segment's screen rect via its registered
    // interact id.
    let ctx = egui::Context::default();
    let mut center = egui::pos2(0.0, 0.0);
    let _ = ctx.run(raw_input(), |ctx| {
        egui::SidePanel::right("drawer")
            .exact_width(460.0)
            .show(ctx, |ui| {
                let _ = draw(ui);
                center = ctx
                    .read_response(agent_seg_id)
                    .expect("agent segment registered")
                    .rect
                    .center();
            });
    });

    // Frame 2: press, frame 3: release — a clean click.
    let mut pressed_input = raw_input();
    pressed_input.events.push(egui::Event::PointerButton {
        pos: center,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Default::default(),
    });
    let _ = ctx.run(pressed_input, |ctx| {
        egui::SidePanel::right("drawer")
            .exact_width(460.0)
            .show(ctx, |ui| {
                let _ = draw(ui);
            });
    });
    let mut released_input = raw_input();
    released_input.events.push(egui::Event::PointerButton {
        pos: center,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Default::default(),
    });
    let mut clicked = (false, false);
    let _ = ctx.run(released_input, |ctx| {
        egui::SidePanel::right("drawer")
            .exact_width(460.0)
            .show(ctx, |ui| {
                clicked = draw(ui);
            });
    });
    clicked
}

/// A headlessly rendered skills strip plus the means to inspect it: the
/// interact rects of whichever control the drawn face shows (`entry` for
/// the conversation face, `back` for the library face), and the context /
/// shapes for tessellation-based assertions (title insets, count galley).
pub(crate) struct StripRender {
    pub entry: Option<egui::Rect>,
    pub back: Option<egui::Rect>,
    pub ctx: egui::Context,
    pub shapes: Vec<egui::epaint::ClippedShape>,
}

/// Render the skills strip once in a zero-margin right-docked 460 px panel
/// — the drawer's test geometry — and read both controls' rects via their
/// explicit interact ids. `skills_view_open` picks the face (false =
/// conversation entry button, true = library title + back). Panel x range
/// is [SCREEN_W − 460, SCREEN_W].
pub(crate) fn render_skills_strip(skills_view_open: bool, skills_count: usize) -> StripRender {
    let lang = crate::ui::Language::English;
    let theme = theme();
    let salt = egui::Id::new("test_skills_strip");
    let entry_id = salt.with("entry");
    let back_id = salt.with("back");

    let ctx = egui::Context::default();
    let mut entry = None;
    let mut back = None;
    let out = ctx.run(raw_input(), |ctx| {
        egui::SidePanel::right("drawer")
            .exact_width(460.0)
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                let _ = draw_skills_strip(ui, &theme, lang, skills_view_open, skills_count, salt);
                // Rects must be read inside the frame that registered the
                // responses — egui drops them at frame end.
                entry = ctx.read_response(entry_id).map(|r| r.rect);
                back = ctx.read_response(back_id).map(|r| r.rect);
            });
    });
    StripRender {
        entry,
        back,
        ctx,
        shapes: out.shapes,
    }
}

/// Click the skills strip's control (located by its explicit interact id,
/// not by position — the insets moved) and report the returned intent:
/// `Some(true)` = open the library, `Some(false)` = close it, `None` = no
/// click landed. `skills_view_open` picks which face is rendered — false
/// draws the conversation's entry button, true draws the library's back
/// button.
pub(crate) fn click_skills_strip(skills_view_open: bool) -> Option<bool> {
    let lang = crate::ui::Language::English;
    let theme = theme();
    let salt = egui::Id::new("test_skills_strip");
    let target_id = if skills_view_open {
        salt.with("back")
    } else {
        salt.with("entry")
    };

    // Frame 1: locate the control's screen rect via its registered
    // interact id.
    let ctx = egui::Context::default();
    let mut center = egui::pos2(0.0, 0.0);
    let _ = ctx.run(raw_input(), |ctx| {
        egui::SidePanel::right("drawer")
            .exact_width(460.0)
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                let _ = draw_skills_strip(ui, &theme, lang, skills_view_open, 3, salt);
                center = ctx
                    .read_response(target_id)
                    .expect("strip control registered")
                    .rect
                    .center();
            });
    });

    // Frame 2: press, frame 3: release — a clean click.
    let mut pressed_input = raw_input();
    pressed_input.events.push(egui::Event::PointerButton {
        pos: center,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Default::default(),
    });
    let _ = ctx.run(pressed_input, |ctx| {
        egui::SidePanel::right("drawer")
            .exact_width(460.0)
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                let _ = draw_skills_strip(ui, &theme, lang, skills_view_open, 3, salt);
            });
    });
    let mut released_input = raw_input();
    released_input.events.push(egui::Event::PointerButton {
        pos: center,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Default::default(),
    });
    let mut clicked = None;
    let _ = ctx.run(released_input, |ctx| {
        egui::SidePanel::right("drawer")
            .exact_width(460.0)
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                clicked = draw_skills_strip(ui, &theme, lang, skills_view_open, 3, salt);
            });
    });
    clicked
}

/// Render the skills library body headlessly (no fs, no locks, no OS side
/// effects — `draw_skills_body` is pure), click a point of the drawer's
/// choosing, and report `(clicked_row, open_wanted)`. `at` receives the
/// panel content rect so tests can aim at a row or at the footer dock.
/// Stats/memories are empty and `unix_now` is a fixed value; tests that
/// need them draw through `draw_skills_body` directly.
pub(crate) fn click_skills_body(
    skills: &[portal::agent::skill_files::SkillFile],
    at: impl Fn(egui::Rect) -> egui::Pos2,
) -> (Option<usize>, bool) {
    let lang = &crate::ui::Language::English;
    let theme = theme();
    let salt = egui::Id::new("test_skills_body");
    let skills: Vec<portal::agent::skill_files::SkillFile> = skills.to_vec();
    let draw = |ui: &mut egui::Ui, out: &mut (Option<usize>, bool), content: &mut egui::Rect| {
        let mut open = false;
        let clicked = draw_skills_body(
            ui,
            &theme,
            lang,
            &skills,
            &[],
            &[],
            100 * 86_400,
            false,
            salt,
            &mut open,
        );
        *out = (clicked, open);
        *content = ui.min_rect();
    };

    // Frame 1: lay the body out and locate the click target.
    let ctx = egui::Context::default();
    let mut click_at = egui::pos2(0.0, 0.0);
    let _ = ctx.run(raw_input(), |ctx| {
        egui::SidePanel::right("drawer")
            .exact_width(460.0)
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                let mut none = (None, false);
                let mut rect = egui::Rect::NOTHING;
                draw(ui, &mut none, &mut rect);
                click_at = at(rect);
            });
    });

    // Frame 2: press (the pointer move registers hover too), frame 3:
    // release — a clean click.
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
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                let mut out = (None, false);
                let mut rect = egui::Rect::NOTHING;
                draw(ui, &mut out, &mut rect);
            });
    });
    let mut released_input = raw_input();
    released_input.events.push(egui::Event::PointerButton {
        pos: click_at,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Default::default(),
    });
    let mut out = (None, false);
    let _ = ctx.run(released_input, |ctx| {
        egui::SidePanel::right("drawer")
            .exact_width(460.0)
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                let mut rect = egui::Rect::NOTHING;
                draw(ui, &mut out, &mut rect);
            });
    });
    out
}

/// A headlessly rendered skills body: the raw shapes of the final frame
/// (shape level — `Shape::Rect` keeps fill/stroke, so painted fields and
/// pills are countable without tessellation) plus the context for
/// tessellation. Click/open outcomes go through [`click_skills_body`].
pub(crate) struct BodyRender {
    pub ctx: egui::Context,
    pub shapes: Vec<egui::epaint::ClippedShape>,
}

/// Render the skills body twice — a layout frame, then a frame carrying
/// `events` (pointer moves for hover tests) — and report the last frame.
/// The theme is a parameter so theme-specific traps (the OneDark
/// hover-on-elevated collision) can be reproduced exactly.
pub(crate) fn render_skills_body(
    skills: &[portal::agent::skill_files::SkillFile],
    events: &[egui::Event],
    theme: &crate::ui::ThemeColors,
) -> BodyRender {
    let lang = &crate::ui::Language::English;
    let salt = egui::Id::new("test_skills_body");
    let skills: Vec<portal::agent::skill_files::SkillFile> = skills.to_vec();
    let panel = |ctx: &egui::Context| {
        egui::SidePanel::right("drawer")
            .exact_width(460.0)
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                let mut open = false;
                let _ = draw_skills_body(
                    ui,
                    theme,
                    lang,
                    &skills,
                    &[],
                    &[],
                    100 * 86_400,
                    false,
                    salt,
                    &mut open,
                );
            });
    };

    let ctx = egui::Context::default();
    let _ = ctx.run(raw_input(), |ctx| panel(ctx));
    let mut input = raw_input();
    input.events = events.to_vec();
    let rendered = ctx.run(input, |ctx| panel(ctx));
    BodyRender {
        ctx,
        shapes: rendered.shapes,
    }
}

/// Hand-build a local session over a dead placeholder PTY (see the
/// bridge's fixture for the field-by-field rationale).
pub(crate) fn local_session(id: u64, cwd: &str) -> crate::ui::types::session::TerminalSession {
    let pty = RealPtySession::dead_placeholder(80, 24);
    let grid = pty.get_grid();
    use crate::ui::types::session::TerminalSession;
    TerminalSession {
        id,
        kind: SessionKind::Local(pty, "/bin/zsh".to_string()),
        grid,
        last_cols: 80,
        last_rows: 24,
        scroll_offset: 0,
        selection: Default::default(),
        created_at: Instant::now(),
        pending_pty_size: None,
        pty_resize_deadline: Instant::now(),
        last_non_ascii_input: false,
        cwd: Some(cwd.to_string()),
        search_state: None,
        last_zmodem_transfer: None,
    }
}

/// A connected SSH pane whose agent SFTP channel is pre-installed (no
/// dialing — `SshSession::detached_for_test` + the test installer).
pub(crate) fn ssh_session(id: u64, cwd: &str) -> crate::ui::types::session::TerminalSession {
    use crate::ui::types::session::TerminalSession;
    use portal::ssh::SshSession;
    let ssh = SshSession::detached_for_test();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    ssh.install_agent_sftp_for_test(tx);
    let host = HostEntry {
        name: "prod".into(),
        host: "prod-01".into(),
        username: "deploy".into(),
        auth: AuthMethod::None,
        ..minimal_host()
    };
    TerminalSession {
        id,
        kind: SessionKind::Ssh(
            ssh,
            host,
            portal::config::DeferredAuth::from(portal::config::ResolvedAuth::None),
        ),
        // The cwd lives on the session (OSC 7 slot); the grid stays bare.
        grid: std::sync::Arc::new(std::sync::Mutex::new(
            portal::terminal::TerminalGrid::with_scrollback_limit(80, 24, 64 * 1024),
        )),
        last_cols: 80,
        last_rows: 24,
        scroll_offset: 0,
        selection: Default::default(),
        created_at: Instant::now(),
        pending_pty_size: None,
        pty_resize_deadline: Instant::now(),
        last_non_ascii_input: false,
        cwd: Some(cwd.to_string()),
        search_state: None,
        last_zmodem_transfer: None,
    }
}

/// Fill the serde-defaulted remainder of a HostEntry.
pub(crate) fn minimal_host() -> HostEntry {
    HostEntry {
        name: String::new(),
        host: String::new(),
        port: 22,
        username: String::new(),
        group: String::new(),
        tags: Vec::new(),
        is_local: false,
        credential_id: None,
        auth: AuthMethod::None,
        startup_commands: Vec::new(),
        agent_forwarding: false,
        auto_record: false,
        jump_host: None,
        port_forwards: Vec::new(),
        proxy: None,
        protected: false,
    }
}

pub(crate) fn tab_with(
    id: u64,
    sessions: Vec<crate::ui::types::session::TerminalSession>,
) -> crate::ui::pane::Tab {
    crate::ui::pane::Tab {
        id,
        title: format!("T{id}"),
        sessions,
        layout: crate::ui::pane::PaneNode::Terminal(0),
        focused_session: 0,
        broadcast_enabled: false,
        tools_drawer_open: false,
        tools_tab: 0,
        pending_snippet: None,
        skills_cache: None,
        ai_chat: std::sync::Arc::new(std::sync::Mutex::new(
            crate::ui::state::ai_chat::AiChatState::default(),
        )),
        pending_ai_command: None,
        pending_ai_reconnect: false,
    }
}
