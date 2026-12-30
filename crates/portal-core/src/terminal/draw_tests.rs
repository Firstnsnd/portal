// Pure tests for the toolkit-free draw command builder (no egui anywhere).
//
// The golden metric throughout: the emitted command stream must equal the
// painter calls of the original render loop, cell for cell. Fixed metrics
// (origin 100/50, char_width 8, line_height 16) make every expected pixel
// coordinate hand-computable.
//
// Included via `include!` (house style, like terminal/tests.rs), so no
// inner doc comments — `//!` cannot be parsed inside a macro expansion.

use super::*;
use crate::terminal::color::DEFAULT_FG;

fn metrics() -> DrawMetrics {
    DrawMetrics {
        origin_x: 100.0,
        origin_y: 50.0,
        char_width: 8.0,
        line_height: 16.0,
    }
}

fn vp() -> DrawViewport {
    DrawViewport {
        scrollback_len: 0,
        offset: 0,
        grid_cols: 10,
        grid_rows: 5,
        view_rows: 5,
    }
}

fn palette() -> DrawPalette {
    DrawPalette {
        selection: (1, 2, 3, SELECTION_ALPHA),
        search_match: (4, 5, 6, SEARCH_MATCH_ALPHA),
        search_match_current: (7, 8, 9, SEARCH_MATCH_CURRENT_ALPHA),
        cursor: (10, 11, 12, 255),
        cursor_unfocused: (10, 11, 12, CURSOR_UNFOCUSED_ALPHA),
        url_underline: (13, 14, 15, 255),
    }
}

fn scene(rows: &[Vec<TerminalCell>]) -> DrawScene<'_> {
    DrawScene {
        rows,
        cursor: DrawCursorState {
            col: 0,
            row: 0,
            visible: false,
            focused: false,
            blink_on: false,
        },
        selection: None,
        search: None,
        search_current: None,
        hovered_url: None,
        metrics: metrics(),
        viewport: vp(),
        palette: palette(),
    }
}

fn build(s: &DrawScene<'_>) -> Vec<DrawCmd> {
    let mut out = Vec::new();
    build_draw_commands(s, &mut out);
    out
}

/// A cell holding `c` with default styling.
fn ch(c: char) -> TerminalCell {
    TerminalCell {
        c,
        ..TerminalCell::default()
    }
}

/// A row of cells from `s`, padded to `cols` with default (blank) cells.
fn row(s: &str, cols: usize) -> Vec<TerminalCell> {
    let mut cells: Vec<TerminalCell> = s.chars().map(ch).collect();
    cells.resize(cols, TerminalCell::default());
    cells
}

/// Continuation cell (second half of a wide char) — blank, flagged.
fn cont() -> TerminalCell {
    TerminalCell {
        wide_continuation: true,
        ..TerminalCell::default()
    }
}

/// Mutate a cell's attributes inline: `styled(cell('x'), |c| c.dim = true)`.
fn styled(mut c: TerminalCell, f: impl FnOnce(&mut TerminalCell)) -> TerminalCell {
    f(&mut c);
    c
}

fn texts(cmds: &[DrawCmd]) -> Vec<(&str, DrawRect, Rgba, bool, bool, bool)> {
    cmds.iter()
        .filter_map(|c| match c {
            DrawCmd::Text {
                rect,
                text,
                color,
                bold,
                italic,
                wide,
            } => Some((text.as_str(), *rect, *color, *bold, *italic, *wide)),
            _ => None,
        })
        .collect()
}

fn rects(cmds: &[DrawCmd]) -> Vec<(DrawRect, Rgba)> {
    cmds.iter()
        .filter_map(|c| match c {
            DrawCmd::Rect { rect, color, .. } => Some((*rect, *color)),
            _ => None,
        })
        .collect()
}

/// (from, to, width, color) — aliased to keep the helper signature readable.
type LineSpec = ((f32, f32), (f32, f32), f32, Rgba);

fn lines(cmds: &[DrawCmd]) -> Vec<LineSpec> {
    cmds.iter()
        .filter_map(|c| match c {
            DrawCmd::Line {
                from,
                to,
                width,
                color,
            } => Some((*from, *to, *width, *color)),
            _ => None,
        })
        .collect()
}

fn kind(cmd: &DrawCmd) -> u8 {
    match cmd {
        DrawCmd::Text { .. } => 0,
        DrawCmd::Rect { .. } => 1,
        DrawCmd::Line { .. } => 2,
    }
}

// ── 1. Single-style ASCII row ────────────────────────────────────────────────
#[test]
fn single_style_row_is_one_text_no_rect() {
    let rows = vec![row("hello", 5)];
    let cmds = build(&scene(&rows));
    let t = texts(&cmds);
    assert_eq!(t.len(), 1);
    let (text, rect, color, bold, italic, wide) = t[0];
    assert_eq!(text, "hello");
    assert_eq!(rect, DrawRect { x: 100.0, y: 50.0, w: 40.0, h: 16.0 });
    // Default cells: plain default fg, opaque, no attrs, not wide.
    assert_eq!(color, (DEFAULT_FG.0, DEFAULT_FG.1, DEFAULT_FG.2, 255));
    assert!(!bold && !italic && !wide);
    // Background equals DEFAULT_BG → no fill.
    assert!(rects(&cmds).is_empty());
}

// ── 2. Style break mid-row ──────────────────────────────────────────────────
#[test]
fn style_break_splits_runs_at_exact_columns() {
    let fg_red = (255, 0, 0);
    let mut cells: Vec<TerminalCell> = "abcd".chars().map(ch).collect();
    for c in &mut cells[..2] {
        c.fg_color = fg_red;
    }
    let rows = vec![cells];
    let cmds = build(&scene(&rows));
    let t = texts(&cmds);
    assert_eq!(t.len(), 2);
    assert_eq!(t[0].0, "ab");
    assert_eq!(t[0].1, DrawRect { x: 100.0, y: 50.0, w: 16.0, h: 16.0 });
    assert_eq!(t[0].2, (255, 0, 0, 255));
    assert_eq!(t[1].0, "cd");
    assert_eq!(t[1].1, DrawRect { x: 116.0, y: 50.0, w: 16.0, h: 16.0 });
}

// ── 3. Non-default background → Rect immediately before its Text ────────────
#[test]
fn colored_background_emits_rect_before_text() {
    let bg = (30, 40, 50);
    let rows = vec![row("ab", 2)
        .into_iter()
        .map(|mut c| {
            c.bg_color = bg;
            c
        })
        .collect::<Vec<_>>()];
    let cmds = build(&scene(&rows));
    let (r, color) = rects(&cmds)[0];
    assert_eq!(r, DrawRect { x: 100.0, y: 50.0, w: 16.0, h: 16.0 });
    assert_eq!(color, (30, 40, 50, 255));
    // Rect sits directly before its run's Text.
    assert_eq!(kind(&cmds[0]), 1);
    assert_eq!(kind(&cmds[1]), 0);
}

// ── 4. Inverse swaps fg/bg ──────────────────────────────────────────────────
#[test]
fn inverse_swaps_colors() {
    let rows = vec![row("x", 2)
        .into_iter()
        .map(|c| styled(c, |c| {
            c.inverse = true;
            c.fg_color = (200, 0, 0);
            c.bg_color = (10, 20, 30);
        }))
        .collect::<Vec<_>>()];
    let cmds = build(&scene(&rows));
    assert_eq!(texts(&cmds)[0].2, (10, 20, 30, 255)); // text takes original bg
    assert_eq!(rects(&cmds)[0].1, (200, 0, 0, 255)); // fill takes original fg
}

// ── 5. Wide char forms a solo run of 2 columns ──────────────────────────────
#[test]
fn cjk_wide_char_is_solo_wide_run() {
    let cells = vec![ch('a'), ch('世'), cont(), ch('b')];
    let rows = vec![cells];
    let cmds = build(&scene(&rows));
    let t = texts(&cmds);
    assert_eq!(t.len(), 3);
    assert_eq!(t[0].0, "a");
    assert!(!t[0].5);
    assert_eq!(t[1].0, "世");
    assert!(t[1].5); // wide flag set — materializer must take the galley path
    assert_eq!(t[1].1, DrawRect { x: 108.0, y: 50.0, w: 16.0, h: 16.0 });
    assert_eq!(t[2].0, "b");
    assert_eq!(t[2].1, DrawRect { x: 124.0, y: 50.0, w: 8.0, h: 16.0 });
}

// ── 6. Orphan leading continuation cell is skipped ──────────────────────────
#[test]
fn orphan_continuation_cell_is_skipped() {
    let cells = vec![cont(), ch('a')];
    let rows = vec![cells];
    let cmds = build(&scene(&rows));
    let t = texts(&cmds);
    assert_eq!(t.len(), 1);
    // Run starts at col 1 (x = 108), not col 0.
    assert_eq!(t[0].1, DrawRect { x: 108.0, y: 50.0, w: 8.0, h: 16.0 });
    assert_eq!(t[0].0, "a");
}

// ── 7. Dim applies the attribute-derived alpha (128) core-side ──────────────
#[test]
fn dim_runs_carry_alpha_128_including_lines() {
    let rows = vec![row("ab", 4)
        .into_iter()
        .map(|c| styled(c, |c| {
            c.dim = true;
            c.underline = true;
            c.fg_color = (100, 100, 100);
        }))
        .collect::<Vec<_>>()];
    let cmds = build(&scene(&rows));
    assert_eq!(texts(&cmds)[0].2, (100, 100, 100, DIM_TEXT_ALPHA));
    let (_, _, _, color) = lines(&cmds)[0];
    assert_eq!(color, (100, 100, 100, DIM_TEXT_ALPHA));
}

// ── 8. Underline / strikethrough geometry ───────────────────────────────────
#[test]
fn underline_and_strikethrough_geometry() {
    let mk = |strike: bool| {
        row("ab", 2)
            .into_iter()
            .map(|c| styled(c, |c| {
                c.underline = true;
                c.strikethrough = strike;
            }))
            .collect::<Vec<_>>()
    };
    let under_rows = vec![mk(false)];
    let underline = lines(&build(&scene(&under_rows)));
    assert_eq!(underline.len(), 1);
    assert_eq!(underline[0].0, (100.0, 65.0)); // y = 50 + 16 - 1
    assert_eq!(underline[0].1, (116.0, 65.0));
    assert_eq!(underline[0].2, UNDERLINE_WIDTH);

    let strike_rows = vec![mk(true)];
    let strike = lines(&build(&scene(&strike_rows)));
    assert_eq!(strike.len(), 2); // underline + strikethrough
    assert_eq!(strike[1].0, (100.0, 58.0)); // y = 50 + 16 * 0.5
    assert_eq!(strike[1].1, (116.0, 58.0));
}

// ── 8b. Underline fires even for an all-space run (outside has_visible) ─────
#[test]
fn underline_survives_blank_run() {
    let rows = vec![row("  ", 4)
        .into_iter()
        .map(|c| styled(c, |c| c.underline = true))
        .collect::<Vec<_>>()];
    let cmds = build(&scene(&rows));
    assert!(texts(&cmds).is_empty()); // has_visible gate eats the text
    assert_eq!(lines(&cmds).len(), 1); // but not the underline
}

// ── 9. Blank run with colored background fills without text ─────────────────
#[test]
fn blank_run_with_background_fills_only() {
    let rows = vec![row("  ", 4)
        .into_iter()
        .map(|mut c| {
            c.bg_color = (1, 2, 3);
            c
        })
        .collect::<Vec<_>>()];
    let cmds = build(&scene(&rows));
    assert!(texts(&cmds).is_empty());
    assert_eq!(rects(&cmds).len(), 1);
}

// ── 10. screen_row → absolute row mapping ───────────────────────────────────
#[test]
fn screen_row_to_absolute_row_mapping() {
    // sb=100, offset=5: viewport top shows scrollback row 95.
    assert_eq!(screen_row_to_absolute_row(0, 100, 5), 95);
    assert_eq!(screen_row_to_absolute_row(4, 100, 5), 99);
    // screen 5 is past the offset → active grid row 0 → absolute 100.
    assert_eq!(screen_row_to_absolute_row(5, 100, 5), 100);
    // offset 0: pure grid mapping.
    assert_eq!(screen_row_to_absolute_row(3, 100, 0), 103);
}

// ── 11. absolute → screen row: guards + boundaries ──────────────────────────
#[test]
fn absolute_row_to_screen_row_guards() {
    let sb = 100;
    let offset = 5;
    let visible_len = 5;
    let grid_rows = 25;
    // Scrollback branch.
    assert_eq!(absolute_row_to_screen_row(95, sb, offset, visible_len, grid_rows), Some(0));
    assert_eq!(absolute_row_to_screen_row(99, sb, offset, visible_len, grid_rows), Some(4));
    assert_eq!(absolute_row_to_screen_row(94, sb, offset, visible_len, grid_rows), None); // above vis_start
    assert_eq!(absolute_row_to_screen_row(99, sb, offset, 4, grid_rows), None); // past viewport bottom
    // Grid branch.
    assert_eq!(absolute_row_to_screen_row(101, sb, 2, visible_len, grid_rows), Some(3));
    assert_eq!(absolute_row_to_screen_row(130, sb, offset, visible_len, grid_rows), None); // grid_row ≥ grid_rows
    assert_eq!(absolute_row_to_screen_row(100, sb, offset, visible_len, grid_rows), None); // screen 5 ≥ visible_len
    // offset 0 boundaries.
    assert_eq!(absolute_row_to_screen_row(99, sb, 0, visible_len, grid_rows), None);
    assert_eq!(absolute_row_to_screen_row(100, sb, 0, visible_len, grid_rows), Some(0));
}

// ── 12. Selection rect geometry ─────────────────────────────────────────────
#[test]
fn selection_single_row_partial_span() {
    let rows = vec![row("abcdefghij", 10)];
    let mut s = scene(&rows);
    s.selection = Some(((0, 2), (0, 4)));
    let (r, color) = rects(&build(&s))[0];
    assert_eq!(r, DrawRect { x: 116.0, y: 50.0, w: 24.0, h: 16.0 });
    assert_eq!(color, palette().selection);
}

#[test]
fn selection_multi_row_first_last_partial() {
    let rows = vec![row("abcdefghij", 10), row("abcdefghij", 10)];
    let mut s = scene(&rows);
    s.selection = Some(((0, 7), (1, 1)));
    let rs = rects(&build(&s));
    assert_eq!(rs.len(), 2);
    // Row 0: cols 7..10 (partial tail).
    assert_eq!(rs[0].0, DrawRect { x: 156.0, y: 50.0, w: 24.0, h: 16.0 });
    // Row 1: cols 0..2 (partial head).
    assert_eq!(rs[1].0, DrawRect { x: 100.0, y: 66.0, w: 16.0, h: 16.0 });
}

#[test]
fn selection_scrolled_out_rows_are_skipped() {
    // Viewport shows scrollback rows 7..9 + grid rows 0..2 (sb=10, offset=3).
    let rows = vec![row("aaaaa", 5); 5];
    let mut s = scene(&rows);
    s.viewport = DrawViewport { scrollback_len: 10, offset: 3, grid_cols: 5, grid_rows: 5, view_rows: 5 };
    // Selection over scrollback rows 5..6 — both above vis_start (7) → skipped.
    s.selection = Some(((5, 0), (6, 1)));
    assert!(rects(&build(&s)).is_empty());
    // Grid row beyond the viewport bottom (screen 2+3 = 5 ≥ 5) → break.
    s.selection = Some(((12, 0), (12, 1)));
    assert!(rects(&build(&s)).is_empty());
}

#[test]
fn selection_degenerate_above_viewport_drag_paints_screen_row_zero() {
    // offset == 0 with selection rows below scrollback_len: the original
    // renderer takes the grid branch and paints at screen row 0. This pins
    // that degenerate behavior — the shared helpers would skip it instead.
    let rows = vec![row("xxxxx", 5)];
    let mut s = scene(&rows);
    s.viewport = DrawViewport { scrollback_len: 10, offset: 0, grid_cols: 5, grid_rows: 5, view_rows: 5 };
    s.selection = Some(((3, 0), (3, 1)));
    let rs = rects(&build(&s));
    assert_eq!(rs.len(), 1);
    assert_eq!(rs[0].0, DrawRect { x: 100.0, y: 50.0, w: 16.0, h: 16.0 });
}

// ── 13. Search washes ───────────────────────────────────────────────────────
#[test]
fn search_current_vs_other_and_clamps() {
    let rows = vec![row("abcdefghij", 10); 2];
    let mut s = scene(&rows);
    s.search = Some(&[
        SearchMatch { row: 0, col_start: 0, col_end: 3 },   // current
        SearchMatch { row: 0, col_start: 4, col_end: 9 },   // clamped to cols 10 → 4..9
        SearchMatch { row: 0, col_start: 5, col_end: 9 },   // start ≥ clamped end → skipped... (5 < 9, kept)
        SearchMatch { row: 1, col_start: 0, col_end: 2 },   // normal, row 1
    ]);
    s.search_current = Some(0);
    let rs = rects(&build(&s));
    // Match 2 (4..9 clamped from 9 → stays 9 since cols=10; col_start 5 < 9 kept).
    assert_eq!(rs.len(), 4);
    assert_eq!(rs[0].1, palette().search_match_current);
    assert_eq!(rs[1].1, palette().search_match);
    assert_eq!(rs[1].0, DrawRect { x: 132.0, y: 50.0, w: 40.0, h: 16.0 });
    assert_eq!(rs[3].0, DrawRect { x: 100.0, y: 66.0, w: 16.0, h: 16.0 });
}

#[test]
fn search_clamp_and_viewport_skip() {
    let rows = vec![row("abcde", 5), row("abcde", 5)];
    let mut s = scene(&rows);
    s.viewport.grid_cols = 5;
    // col_end beyond cols clamps to 5; a match starting at the clamp is empty → skipped.
    s.search = Some(&[
        SearchMatch { row: 0, col_start: 3, col_end: 9 }, // → 3..5
        SearchMatch { row: 0, col_start: 5, col_end: 9 }, // 5 ≥ 5 → skipped
        SearchMatch { row: 7, col_start: 0, col_end: 2 }, // grid_row 7 ≥ grid_rows 5 → skipped
    ]);
    let rs = rects(&build(&s));
    assert_eq!(rs.len(), 1);
    assert_eq!(rs[0].0, DrawRect { x: 124.0, y: 50.0, w: 16.0, h: 16.0 });
}

#[test]
fn search_scrollback_guard_uses_offset_min_view_rows() {
    // sb=100, offset=10, view_rows=5: guard = vis_start(90) + min(10,5) = 95,
    // so scrollback rows 90..94 are visible even though offset is 10.
    let rows = vec![row("aaaaa", 5); 5];
    let mut s = scene(&rows);
    s.viewport = DrawViewport { scrollback_len: 100, offset: 10, grid_cols: 5, grid_rows: 5, view_rows: 5 };
    s.search = Some(&[
        SearchMatch { row: 89, col_start: 0, col_end: 1 }, // above vis_start → skip
        SearchMatch { row: 90, col_start: 0, col_end: 1 }, // screen 0
        SearchMatch { row: 94, col_start: 0, col_end: 1 }, // screen 4
        SearchMatch { row: 95, col_start: 0, col_end: 1 }, // hits the min() guard → skip
    ]);
    let rs = rects(&build(&s));
    assert_eq!(rs.len(), 2);
    assert_eq!(rs[0].0.y, 50.0);
    assert_eq!(rs[1].0.y, 50.0 + 4.0 * 16.0);
}

// ── 14. Cursor ──────────────────────────────────────────────────────────────
#[test]
fn cursor_focused_blink_on_emits_line() {
    let rows = vec![row("x", 4)];
    let mut s = scene(&rows);
    s.cursor = DrawCursorState { col: 2, row: 1, visible: true, focused: true, blink_on: true };
    let ls = lines(&build(&s));
    assert_eq!(ls.len(), 1);
    assert_eq!(ls[0].0, (116.0, 66.0)); // cell_top_left(2, 1)
    assert_eq!(ls[0].1, (116.0, 82.0));
    assert_eq!(ls[0].2, CURSOR_FOCUSED_WIDTH);
    assert_eq!(ls[0].3, palette().cursor);
}

#[test]
fn cursor_blink_off_and_gates() {
    // DrawScene borrows its rows, so every case builds a fresh scene.
    let mk_case = |cursor: DrawCursorState, offset: usize| {
        let rows = vec![row("x", 4)];
        let mut s = scene(&rows);
        s.viewport.offset = offset;
        s.cursor = cursor;
        build(&s)
    };
    // Focused + blink off → nothing.
    let cmds = mk_case(DrawCursorState { col: 2, row: 1, visible: true, focused: true, blink_on: false }, 0);
    assert!(lines(&cmds).is_empty());

    // Unfocused: visible but dimmer, regardless of blink phase.
    let cmds = mk_case(DrawCursorState { col: 2, row: 1, visible: true, focused: false, blink_on: false }, 0);
    let ls = lines(&cmds);
    assert_eq!(ls.len(), 1);
    assert_eq!(ls[0].2, CURSOR_UNFOCUSED_WIDTH);
    assert_eq!(ls[0].3, palette().cursor_unfocused);

    // Gates: offset > 0, invisible, col/row out of grid.
    let cmds = mk_case(DrawCursorState { col: 0, row: 0, visible: true, focused: true, blink_on: true }, 1);
    assert!(lines(&cmds).is_empty());
    let cmds = mk_case(DrawCursorState { col: 0, row: 0, visible: false, focused: true, blink_on: true }, 0);
    assert!(lines(&cmds).is_empty());
    let cmds = mk_case(DrawCursorState { col: 10, row: 0, visible: true, focused: true, blink_on: true }, 0);
    assert!(lines(&cmds).is_empty()); // col == grid_cols
    let cmds = mk_case(DrawCursorState { col: 0, row: 5, visible: true, focused: true, blink_on: true }, 0);
    assert!(lines(&cmds).is_empty()); // row == grid_rows
}

#[test]
fn cursor_is_active_matches_emission_gate() {
    let v = vp();
    let cases = [
        DrawCursorState { col: 0, row: 0, visible: true, focused: true, blink_on: true },
        DrawCursorState { col: 9, row: 4, visible: true, focused: true, blink_on: true },
        DrawCursorState { col: 10, row: 4, visible: true, focused: true, blink_on: true },
        DrawCursorState { col: 0, row: 5, visible: true, focused: true, blink_on: true },
        DrawCursorState { col: 0, row: 0, visible: false, focused: true, blink_on: true },
    ];
    for cursor in cases {
        let active = cursor_is_active(&cursor, &v);
        let rows = vec![row("x", 10); 1];
        let mut s = scene(&rows);
        s.viewport = v;
        s.cursor = cursor;
        let emitted = !lines(&build(&s)).is_empty();
        assert_eq!(active, emitted, "cursor_is_active {cursor:?} vs emission");
    }
}

// ── 15. URL underline geometry ──────────────────────────────────────────────
#[test]
fn url_underline_geometry() {
    let rows = vec![row("see http://x", 13)];
    let mut s = scene(&rows);
    s.hovered_url = Some(DrawUrlSpan { screen_row: 2, start_col: 4, end_col: 12 });
    let ls = lines(&build(&s));
    assert_eq!(ls.len(), 1);
    // y = 50 + 2*16 + 16 - 2 = 96; x from col 4 to col 12.
    assert_eq!(ls[0].0, (132.0, 96.0));
    assert_eq!(ls[0].1, (196.0, 96.0));
    assert_eq!(ls[0].2, URL_UNDERLINE_WIDTH);
    assert_eq!(ls[0].3, palette().url_underline);
}

// ── 16. pixel_to_cell branches ──────────────────────────────────────────────
#[test]
fn pixel_to_cell_branches() {
    let m = metrics();
    // In-viewport scrollback row (offset 5, screen row 2 < 5).
    let v = DrawViewport { scrollback_len: 100, offset: 5, grid_cols: 10, grid_rows: 5, view_rows: 5 };
    assert_eq!(pixel_to_cell(132.0, 90.0, m, v), (97, 4)); // screen 2 → sb 95+2; col 4
    // In-viewport grid row (offset 2, screen row 3 ≥ 2 → grid row 1).
    let v = DrawViewport { scrollback_len: 100, offset: 2, grid_cols: 10, grid_rows: 5, view_rows: 5 };
    assert_eq!(pixel_to_cell(132.0, 106.0, m, v), (101, 4)); // screen 3 → grid 1 → abs 101
    // Above the viewport: ceil into scrollback, col 0.
    let v = DrawViewport { scrollback_len: 100, offset: 5, grid_cols: 10, grid_rows: 5, view_rows: 5 };
    assert_eq!(pixel_to_cell(132.0, 40.0, m, v), (94, 0)); // 0.625 rows above → ceil 1 → 100-(5+1)
    assert_eq!(pixel_to_cell(132.0, 40.0, m, DrawViewport { offset: 0, ..v }), (99, 0));
    // Below the viewport: last content row.
    assert_eq!(pixel_to_cell(132.0, 500.0, m, v), (104, 4));
    // Column clamps.
    assert_eq!(pixel_to_cell(200.0, 90.0, m, v).1, 9); // x_in_row 100 / 8 = 12 → min 9
    assert_eq!(pixel_to_cell(90.0, 90.0, m, v).1, 0); // negative x floors at 0
}

// ── 17. Whole-scene emission order ──────────────────────────────────────────
#[test]
fn command_order_runs_then_selection_then_search_then_url_then_cursor() {
    let rows = vec![row("hello world", 12), row("second line", 12)];
    let mut s = scene(&rows);
    s.cursor = DrawCursorState { col: 1, row: 1, visible: true, focused: true, blink_on: true };
    s.selection = Some(((0, 0), (0, 2)));
    s.search = Some(&[
        SearchMatch { row: 0, col_start: 6, col_end: 8 },  // current
        SearchMatch { row: 1, col_start: 0, col_end: 2 },  // non-current
    ]);
    s.search_current = Some(0);
    s.hovered_url = Some(DrawUrlSpan { screen_row: 0, start_col: 6, end_col: 8 });
    let cmds = build(&s);
    let kinds: Vec<u8> = cmds.iter().map(kind).collect();
    // Find the boundaries: last run Text/Line before the first selection Rect, etc.
    let first_sel = kinds.iter().position(|&k| k == 1).unwrap();
    assert!(kinds[..first_sel].iter().all(|&k| k == 0 || k == 2), "runs (text+attr lines) precede selection");
    // First search rect: first selection-colored rect is kind 1 too — use colors instead.
    let sel_color = palette().selection;
    let search_color = palette().search_match;
    let sel_end = cmds.iter().position(|c| matches!(c, DrawCmd::Rect { color, .. } if *color == search_color)).unwrap();
    assert!(cmds[sel_end..].iter().all(|c| !matches!(c, DrawCmd::Rect { color, .. } if *color == sel_color)), "selection rects precede search rects");
    let url_line = cmds.iter().position(|c| matches!(c, DrawCmd::Line { color, .. } if *color == palette().url_underline)).unwrap();
    let cursor_line = cmds.iter().position(|c| matches!(c, DrawCmd::Line { color, .. } if *color == palette().cursor)).unwrap();
    assert!(url_line < cursor_line, "URL underline precedes cursor");
    assert!(kinds[..url_line].iter().filter(|&&k| k == 1).count() >= 2, "selection + search rects both before URL line");
}
