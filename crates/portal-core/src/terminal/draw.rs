//! # Toolkit-free draw commands — the grid paint layer as a display list
//!
//! Turns snapshotted terminal state (visible [`TerminalCell`] rows, cursor,
//! selection, search matches, hovered URL span) into a flat list of
//! pixel-space [`DrawCmd`]s. This module is the decoupling boundary between
//! the domain core and the GUI toolkit: it names no toolkit types (the crate
//! declares no toolkit dependency, pinned by `core_manifest_stays_toolkit_free`),
//! so the "what would be drawn" question is answerable headlessly — by tests,
//! benches, or a future non-egui renderer.
//!
//! The toolkit adapter (the `materialize` module in `portal-ui`) is a dumb
//! loop over the commands. Two invariants keep the split honest:
//!
//! - **Paint order is command order.** Commands are emitted exactly in the
//!   painter order of the original renderer: per-run `[bg Rect] [Text]
//!   [underline Line] [strikethrough Line]`, then all selection Rects, all
//!   search Rects, the URL underline Line, and finally the cursor Line.
//!   Painters are order-preserving, so a single flat list reproduces the
//!   original layering.
//! - **The math is transplanted, not reinvented.** The run-segmentation loop
//!   (style-break predicate, wide-char solo runs, continuation-cell skipping)
//!   and the selection/search row mappings are line-for-line ports of the
//!   original renderer's loops — including each loop's own inline viewport
//!   mapping. The three paint loops deliberately do NOT go through
//!   [`screen_row_to_absolute_row`]/[`absolute_row_to_screen_row`]: those
//!   helpers serve the *input* paths (click/double-click mapping), and the
//!   selection loop has a degenerate branch (an above-viewport drag start
//!   while `offset == 0` paints on screen row 0) plus a search-loop guard
//!   (`offset.min(view_rows)`) that must not silently change.
//!
//! What this layer deliberately does NOT cover: pane background fill and
//! background image (texture state is toolkit-side), IME preedit, scrollback
//! indicator, connection-state overlays, search bar, and any interactive
//! widget — those live in the adapter because they are either toolkit-typed
//! or interactive.

use super::color::DEFAULT_BG;
use super::types::TerminalCell;
use crate::model::session::SearchMatch;

/// Unmultiplied RGBA8. The adapter maps this to its toolkit's unmultiplied
/// color constructor (egui: `Color32::from_rgba_unmultiplied`, which equals
/// `from_rgb` at alpha 255).
pub type Rgba = (u8, u8, u8, u8);

// Numeric constants the original renderer carried inline at its paint sites;
// they live here so the emitted pixel data has one home. The adapter reads
// them when building its palette, so the numbers are not duplicated either.
//
// Alpha values applied *core-side* (attribute-derived, depend on the run):
/// Dim/faint text alpha (SGR 2).
pub const DIM_TEXT_ALPHA: u8 = 128;
// Alpha values applied *adapter-side* (theme-derived, see [`DrawPalette`]):
/// Selection wash alpha over the accent color.
pub const SELECTION_ALPHA: u8 = 60;
/// Search match wash alpha.
pub const SEARCH_MATCH_ALPHA: u8 = 80;
/// Current search match wash alpha.
pub const SEARCH_MATCH_CURRENT_ALPHA: u8 = 120;
/// Unfocused cursor alpha.
pub const CURSOR_UNFOCUSED_ALPHA: u8 = 140;

// Geometry constants (pixels, from the original renderer):
/// Per-run underline stroke width.
pub const UNDERLINE_WIDTH: f32 = 1.0;
/// Underline sits `line_height - UNDERLINE_INSET` pixels below the row top.
pub const UNDERLINE_INSET: f32 = 1.0;
/// Strikethrough sits at half the line height.
pub const STRIKE_CENTER: f32 = 0.5;
/// Focused cursor stroke width.
pub const CURSOR_FOCUSED_WIDTH: f32 = 2.0;
/// Unfocused cursor stroke width.
pub const CURSOR_UNFOCUSED_WIDTH: f32 = 1.5;
/// URL hover underline stroke width.
pub const URL_UNDERLINE_WIDTH: f32 = 1.5;
/// URL underline sits `line_height - URL_UNDERLINE_INSET` pixels below the row top.
pub const URL_UNDERLINE_INSET: f32 = 2.0;

/// Pixel-space rectangle (origin top-left). The toolkit adapter converts to
/// its own rect type; kept local so commands stay toolkit-free.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrawRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Grid-internal pixel metrics. `origin` is the pixel position of cell
/// (0, 0) — the pane rect's top-left; the padding (pad_x 8.0 / pad_y_top 6.0)
/// is adapter policy and stays there. `char_width` and `line_height` are the
/// toolkit-measured text metrics (`"MM".width / 2` advance and
/// `row_height().ceil()`), passed in because only the toolkit can measure them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrawMetrics {
    pub origin_x: f32,
    pub origin_y: f32,
    pub char_width: f32,
    pub line_height: f32,
}

/// Which slice of the unified content (scrollback rows `0..scrollback_len`,
/// grid rows `scrollback_len..`) the viewport is showing.
///
/// `view_rows` is the viewport height in rows as computed from the pane size;
/// it can differ from `grid_rows` transiently around resizes, and the
/// transplanted loops distinguish the two exactly as the original did.
///
/// Caller invariant: [`DrawScene::rows`].len() == `grid_rows.min(view_rows)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrawViewport {
    pub scrollback_len: usize,
    /// Scroll offset in rows; 0 = bottom (live).
    pub offset: usize,
    pub grid_cols: usize,
    pub grid_rows: usize,
    pub view_rows: usize,
}

/// Cursor highlight request. The adapter merges its own policy into `visible`
/// and `focused` (session-disconnect gating, pane focus, search-bar focus);
/// the remaining gating — `offset == 0`, column/row inside the grid — is pure
/// viewport logic and lives in [`cursor_is_active`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrawCursorState {
    pub col: usize,
    pub row: usize,
    pub visible: bool,
    pub focused: bool,
    /// Blink phase; ignored unless `focused`.
    pub blink_on: bool,
}

/// Already-resolved URL hover hit on a visible row. Detecting the hit (pointer
/// scan + `scan_row_for_urls`) stays adapter-side since it needs pointer
/// state; this carries the result into the paint layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrawUrlSpan {
    pub screen_row: usize,
    /// Inclusive start column.
    pub start_col: usize,
    /// Exclusive end column.
    pub end_col: usize,
}

/// Ready-to-use RGBA colors for the non-cell paint layers. The adapter fills
/// this from its theme palette every frame (the theme palette stays
/// toolkit-typed by recorded decision — converting it would force a
/// conversion at hundreds of call sites for zero decoupling gain).
///
/// Theme-derived alphas are applied *at this conversion site* using the
/// constants above; the attribute-derived dim alpha (128) is applied
/// core-side inside run emission because it depends on the run's `dim` flag,
/// not the theme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrawPalette {
    /// Selection wash (`accent` at [`SELECTION_ALPHA`]).
    pub selection: Rgba,
    /// Search match wash at [`SEARCH_MATCH_ALPHA`].
    pub search_match: Rgba,
    /// Current search match wash at [`SEARCH_MATCH_CURRENT_ALPHA`].
    pub search_match_current: Rgba,
    /// Focused cursor (`cursor_color`, opaque).
    pub cursor: Rgba,
    /// Unfocused cursor at [`CURSOR_UNFOCUSED_ALPHA`].
    pub cursor_unfocused: Rgba,
    /// URL hover underline (`accent`, opaque).
    pub url_underline: Rgba,
}

/// One paint primitive in pixel space. The vocabulary is exactly what the
/// original paint block emitted — nothing more.
#[derive(Debug, Clone, PartialEq)]
pub enum DrawCmd {
    /// Filled rectangle. Materialized unclipped (matches the original: run
    /// backgrounds, selection and search washes all paint unclipped).
    /// `rounding` is always 0.0 today; kept for future consumers.
    Rect {
        rect: DrawRect,
        rounding: f32,
        color: Rgba,
    },
    /// One style-uniform text run. `rect` is the RUN BOX (origin = cell
    /// origin, size = run width × line height): the adapter clips to
    /// `painter clip ∩ rect` and derives the text anchor from the `wide`
    /// flag — narrow runs anchor at the box's vertical center; wide (CJK)
    /// runs build a galley and pin it at the box origin, vertically
    /// centered by the galley's own height. That two-path distinction is
    /// load-bearing (the galley path kills CJK left-bearing drift; see the
    /// original renderer's comment) and must not be collapsed.
    ///
    /// `bold`/`italic` are carried for future consumers; the current adapter
    /// ignores them (it always shapes with the plain monospace font) — a
    /// recorded gap, not a regression.
    Text {
        rect: DrawRect,
        text: String,
        color: Rgba,
        bold: bool,
        italic: bool,
        wide: bool,
    },
    /// Unclipped line segment: per-run underline/strikethrough, the cursor
    /// caret, and the URL hover underline.
    Line {
        from: (f32, f32),
        to: (f32, f32),
        width: f32,
        color: Rgba,
    },
}

/// The drawable terminal state for one frame. All fields are snapshots —
/// the caller takes them under the grid lock exactly as the original
/// renderer did, then releases the lock before painting.
pub struct DrawScene<'a> {
    /// Visible rows in screen order (screen row 0 = viewport top), i.e. the
    /// snapshot payload. NOT the grid and NOT under a lock.
    pub rows: &'a [Vec<TerminalCell>],
    pub cursor: DrawCursorState,
    /// `Selection::ordered()` result when `has_selection()`, else `None`.
    pub selection: Option<((usize, usize), (usize, usize))>,
    /// Active search matches, if a search is open.
    pub search: Option<&'a [SearchMatch]>,
    /// Current match index; compared exactly, matching the original.
    pub search_current: Option<usize>,
    pub hovered_url: Option<DrawUrlSpan>,
    pub metrics: DrawMetrics,
    pub viewport: DrawViewport,
    pub palette: DrawPalette,
}

/// Builds the grid paint layer into `out`. The caller owns the buffer and
/// clears it between frames to reuse the allocation.
pub fn build_draw_commands(scene: &DrawScene<'_>, out: &mut Vec<DrawCmd>) {
    push_text_runs(scene, out);
    push_selection(scene, out);
    push_search(scene, out);
    push_url_underline(scene, out);
    push_cursor(scene, out);
}

/// Pure cursor gate shared by the builder and the adapter's repaint
/// scheduler: `offset == 0 && cursor.visible && col/row inside the grid`.
/// (The original gate also folds in the session-disconnect check, which is
/// adapter policy — the adapter folds it into `DrawCursorState::visible`.)
pub fn cursor_is_active(cursor: &DrawCursorState, viewport: &DrawViewport) -> bool {
    viewport.offset == 0
        && cursor.visible
        && cursor.col < viewport.grid_cols
        && cursor.row < viewport.grid_rows
}

/// Screen row (0 = viewport top) → absolute unified row index (scrollback
/// rows `0..scrollback_len`, grid rows `scrollback_len..`). Serves the
/// *input* paths; the paint loops carry their own inline mappings (see the
/// module docs for why).
pub fn screen_row_to_absolute_row(
    screen_row: usize,
    scrollback_len: usize,
    offset: usize,
) -> usize {
    if offset > 0 && screen_row < offset {
        scrollback_len.saturating_sub(offset) + screen_row
    } else {
        scrollback_len + screen_row.saturating_sub(offset)
    }
}

/// Absolute unified row → screen row, `None` if outside the visible viewport.
/// The two `None` guards per branch are exactly the checks the input paths
/// perform today (double-click row lookup, click-to-open-URL row source).
pub fn absolute_row_to_screen_row(
    abs_row: usize,
    scrollback_len: usize,
    offset: usize,
    visible_len: usize,
    grid_rows: usize,
) -> Option<usize> {
    if abs_row < scrollback_len {
        let vis_start = scrollback_len.saturating_sub(offset);
        if abs_row < vis_start {
            return None;
        }
        let screen = abs_row - vis_start;
        if screen >= visible_len {
            return None;
        }
        Some(screen)
    } else {
        let grid_row = abs_row - scrollback_len;
        if grid_row >= grid_rows {
            return None;
        }
        let screen = grid_row + offset;
        if screen >= visible_len {
            return None;
        }
        Some(screen)
    }
}

/// Pixel position → (absolute unified row, column). Ported line-for-line
/// from the original renderer's `pixel_to_cell` closure: above-viewport
/// positions ceil into the scrollback (column 0), below-viewport positions
/// clamp to the last content row, columns clamp to the grid, and negative
/// x floors at column 0.
pub fn pixel_to_cell(
    px: f32,
    py: f32,
    metrics: DrawMetrics,
    viewport: DrawViewport,
) -> (usize, usize) {
    let screen_row_float = (py - metrics.origin_y) / metrics.line_height;

    // Position above viewport — select from scrollback.
    if screen_row_float < 0.0 {
        let rows_above = (-screen_row_float).ceil() as usize;
        // When above viewport with offset, we're selecting deeper into scrollback.
        let sb_idx = viewport
            .scrollback_len
            .saturating_sub(viewport.offset + rows_above);
        return (sb_idx, 0);
    }

    let screen_row = screen_row_float as usize;

    let grid_row_idx = if screen_row < viewport.view_rows {
        if viewport.offset > 0 && screen_row < viewport.offset {
            // Viewport is showing scrollback content.
            viewport.scrollback_len.saturating_sub(viewport.offset) + screen_row
        } else {
            // Viewport is showing active grid content.
            let grid_row = screen_row.saturating_sub(viewport.offset);
            let grid_row = grid_row.min(viewport.grid_rows.saturating_sub(1));
            viewport.scrollback_len + grid_row
        }
    } else {
        // Below viewport — extend to bottom of content.
        viewport.scrollback_len + viewport.grid_rows.saturating_sub(1)
    };

    let x_in_row = (px - metrics.origin_x).max(0.0);
    let col = (x_in_row / metrics.char_width).floor() as usize;
    let col = col.min(viewport.grid_cols.saturating_sub(1));

    (grid_row_idx, col)
}

/// Pixel top-left of a cell in the viewport.
pub fn cell_top_left(metrics: DrawMetrics, col: usize, screen_row: usize) -> (f32, f32) {
    (
        metrics.origin_x + col as f32 * metrics.char_width,
        metrics.origin_y + screen_row as f32 * metrics.line_height,
    )
}

/// The run-segmentation + emission loop, ported line-for-line from the
/// original renderer (style-break predicate over fg/bg/bold/italic/underline/
/// strikethrough/dim/inverse; wide chars always solo runs; continuation
/// cells skipped but counted; per-run background fill skipped on the default
/// background; `has_visible` gate; underline/strikethrough emitted outside
/// the `has_visible` gate). Painter calls are replaced by pushes of the
/// mathematically identical primitives.
fn push_text_runs(scene: &DrawScene<'_>, out: &mut Vec<DrawCmd>) {
    let m = scene.metrics;
    let vp = scene.viewport;

    // One scratch buffer reused for every run of the frame: clearing a String
    // keeps its allocation (same trick as the original renderer's `run_text`).
    let mut run_text = String::with_capacity(64);
    for screen_row in 0..scene.rows.len() {
        let row_y = m.origin_y + screen_row as f32 * m.line_height;

        let Some(cells) = scene.rows.get(screen_row) else {
            continue;
        };
        let row_cols = vp.grid_cols.min(cells.len());

        let mut col = 0;
        while col < row_cols {
            let cell = &cells[col];
            // Skip continuation cells — their owning wide char handles the pixel width.
            if cell.wide_continuation {
                col += 1;
                continue;
            }

            let (fg, bg) = if cell.inverse {
                (cell.bg_color, cell.fg_color)
            } else {
                (cell.fg_color, cell.bg_color)
            };

            let run_start_col = col;
            let run_fg = fg;
            let run_bg = bg;
            let run_bold = cell.bold;
            let run_italic = cell.italic;
            let run_underline = cell.underline;
            let run_strikethrough = cell.strikethrough;
            let run_dim = cell.dim;
            let run_inverse = cell.inverse;
            run_text.clear();
            let mut run_end_col = col;

            // Determine if the first cell of this run is a wide (CJK) character.
            // Wide chars always form a solo run — they must start at an exact
            // grid column pixel boundary and must not be mixed with adjacent ASCII.
            let first_is_wide = col + 1 < row_cols && cells[col + 1].wide_continuation;

            // Accumulate characters into a run.
            // Invariant: all chars in the run share the same visual style.
            // CJK (wide) chars always terminate the run immediately after being
            // added — they are never combined with preceding or following chars.
            while run_end_col < row_cols {
                let c = &cells[run_end_col];
                // Continuation cells carry no character — skip over them but count
                // their column so run_end_col advances to the next real cell.
                if c.wide_continuation {
                    run_end_col += 1;
                    continue;
                }

                let is_wide =
                    run_end_col + 1 < row_cols && cells[run_end_col + 1].wide_continuation;

                // If we have already accumulated at least one ASCII character and
                // the next character is wide, flush the ASCII run first so the
                // wide char can start its own run at the correct pixel column.
                if is_wide && run_end_col > run_start_col {
                    break;
                }

                let (c_fg, c_bg) = if c.inverse {
                    (c.bg_color, c.fg_color)
                } else {
                    (c.fg_color, c.bg_color)
                };

                // Style break — start a new run.
                if run_end_col > run_start_col
                    && (c_fg != run_fg
                        || c_bg != run_bg
                        || c.bold != run_bold
                        || c.italic != run_italic
                        || c.underline != run_underline
                        || c.strikethrough != run_strikethrough
                        || c.dim != run_dim
                        || c.inverse != run_inverse)
                {
                    break;
                }

                run_text.push(c.c);
                run_end_col += 1;
                // Advance past any continuation cells so run_end_col points at
                // the next non-continuation cell (or row_cols if at end).
                while run_end_col < row_cols && cells[run_end_col].wide_continuation {
                    run_end_col += 1;
                }

                // Wide char: isolate it as a solo run and stop here.
                if is_wide {
                    break;
                }
            }

            let cell_x = m.origin_x + run_start_col as f32 * m.char_width;
            let run_cell_width = (run_end_col - run_start_col) as f32 * m.char_width;

            // Background fill (skipped on the default background — same rule
            // as the original, which compares against the core's DEFAULT_BG).
            if run_bg != DEFAULT_BG {
                out.push(DrawCmd::Rect {
                    rect: DrawRect {
                        x: cell_x,
                        y: row_y,
                        w: run_cell_width,
                        h: m.line_height,
                    },
                    rounding: 0.0,
                    color: (run_bg.0, run_bg.1, run_bg.2, 255),
                });
            }

            // Text rendering.
            let has_visible = run_text.chars().any(|c| c != ' ' && c != '\0');
            if has_visible {
                let color = if run_dim {
                    (run_fg.0, run_fg.1, run_fg.2, DIM_TEXT_ALPHA)
                } else {
                    (run_fg.0, run_fg.1, run_fg.2, 255)
                };
                out.push(DrawCmd::Text {
                    rect: DrawRect {
                        x: cell_x,
                        y: row_y,
                        w: run_cell_width,
                        h: m.line_height,
                    },
                    text: run_text.clone(),
                    color,
                    bold: run_bold,
                    italic: run_italic,
                    wide: first_is_wide,
                });
            }

            // Underline — emitted outside the `has_visible` gate, exactly as
            // the original does (an underlined blank run still underlines).
            if run_underline {
                let color = if run_dim {
                    (run_fg.0, run_fg.1, run_fg.2, DIM_TEXT_ALPHA)
                } else {
                    (run_fg.0, run_fg.1, run_fg.2, 255)
                };
                let y = row_y + m.line_height - UNDERLINE_INSET;
                out.push(DrawCmd::Line {
                    from: (cell_x, y),
                    to: (cell_x + run_cell_width, y),
                    width: UNDERLINE_WIDTH,
                    color,
                });
            }

            // Strikethrough — same placement rules as the underline.
            if run_strikethrough {
                let color = if run_dim {
                    (run_fg.0, run_fg.1, run_fg.2, DIM_TEXT_ALPHA)
                } else {
                    (run_fg.0, run_fg.1, run_fg.2, 255)
                };
                let y = row_y + m.line_height * STRIKE_CENTER;
                out.push(DrawCmd::Line {
                    from: (cell_x, y),
                    to: (cell_x + run_cell_width, y),
                    width: UNDERLINE_WIDTH,
                    color,
                });
            }

            col = run_end_col;
        }
    }
}

/// Selection washes. The row mapping is ported line-for-line from the
/// original loop, INCLUDING its degenerate branch: when `offset == 0`, a
/// selection row below `scrollback_len` (possible when a drag starts above
/// the viewport) takes the grid branch and paints at screen row 0. The
/// shared mapping helpers would skip that row — do not "modernize" this loop.
fn push_selection(scene: &DrawScene<'_>, out: &mut Vec<DrawCmd>) {
    let Some(((sr, sc), (er, ec))) = scene.selection else {
        return;
    };
    let m = scene.metrics;
    let vp = scene.viewport;

    for sel_row in sr..=er {
        let (grid_row_idx, is_scrollback) = if vp.offset > 0 && sel_row < vp.scrollback_len {
            (sel_row, true)
        } else {
            (sel_row.saturating_sub(vp.scrollback_len), false)
        };

        let screen_row = if is_scrollback {
            if sel_row >= vp.scrollback_len {
                continue;
            }
            // Scrollback display position: when offset > 0 the viewport shows
            // scrollback[scrollback_len-offset .. scrollback_len-1]; sel_row is
            // an absolute scrollback index (0 = oldest).
            let scrollback_visible_start = vp.scrollback_len.saturating_sub(vp.offset);
            if sel_row < scrollback_visible_start {
                continue; // Not in visible portion.
            }
            sel_row - scrollback_visible_start
        } else {
            if grid_row_idx >= vp.grid_rows {
                break;
            }
            grid_row_idx + vp.offset
        };

        if screen_row >= scene.rows.len() {
            if is_scrollback {
                continue;
            } else {
                break;
            }
        }

        let row_cols = scene
            .rows
            .get(screen_row)
            .map(|c| c.len().min(vp.grid_cols))
            .unwrap_or(vp.grid_cols);

        let col_start = if sel_row == sr { sc.min(row_cols) } else { 0 };
        let col_end = if sel_row == er {
            (ec + 1).min(row_cols)
        } else {
            row_cols
        };
        if col_start >= col_end {
            continue;
        }

        let start_x = m.origin_x + col_start as f32 * m.char_width;
        let end_x = m.origin_x + col_end as f32 * m.char_width;
        let row_y = m.origin_y + screen_row as f32 * m.line_height;

        out.push(DrawCmd::Rect {
            rect: DrawRect {
                x: start_x,
                y: row_y,
                w: end_x - start_x,
                h: m.line_height,
            },
            rounding: 0.0,
            color: scene.palette.selection,
        });
    }
}

/// Search-match washes. Ported line-for-line including the scrollback
/// branch's `offset.min(view_rows)` visibility guard and its `continue`
/// (not `break`) semantics — the shared helpers do not serve this loop.
fn push_search(scene: &DrawScene<'_>, out: &mut Vec<DrawCmd>) {
    let Some(matches) = scene.search else {
        return;
    };
    let m = scene.metrics;
    let vp = scene.viewport;

    for (match_idx, sm) in matches.iter().enumerate() {
        let is_current = scene.search_current == Some(match_idx);

        let (grid_row_idx, is_scrollback) = if sm.row < vp.scrollback_len {
            (sm.row, true)
        } else {
            (sm.row.saturating_sub(vp.scrollback_len), false)
        };

        let screen_row = if is_scrollback {
            if sm.row >= vp.scrollback_len {
                continue;
            }
            let vis_start = vp.scrollback_len.saturating_sub(vp.offset);
            if sm.row < vis_start || sm.row >= vis_start + vp.offset.min(vp.view_rows) {
                continue;
            }
            sm.row - vis_start
        } else {
            if grid_row_idx >= vp.grid_rows {
                continue;
            }
            grid_row_idx + vp.offset
        };

        if screen_row >= scene.rows.len() {
            continue;
        }

        let col_end_clamped = sm.col_end.min(vp.grid_cols);
        let col_start_clamped = sm.col_start.min(col_end_clamped);
        if col_start_clamped >= col_end_clamped {
            continue;
        }

        let start_x = m.origin_x + col_start_clamped as f32 * m.char_width;
        let end_x = m.origin_x + col_end_clamped as f32 * m.char_width;
        let row_y = m.origin_y + screen_row as f32 * m.line_height;

        out.push(DrawCmd::Rect {
            rect: DrawRect {
                x: start_x,
                y: row_y,
                w: end_x - start_x,
                h: m.line_height,
            },
            rounding: 0.0,
            color: if is_current {
                scene.palette.search_match_current
            } else {
                scene.palette.search_match
            },
        });
    }
}

/// URL hover underline. The adapter resolves the hit (pointer scan +
/// `scan_row_for_urls`); this only draws it — unclipped, 1.5 px accent line
/// near the row bottom, exactly as the original does.
fn push_url_underline(scene: &DrawScene<'_>, out: &mut Vec<DrawCmd>) {
    let Some(span) = scene.hovered_url else {
        return;
    };
    let m = scene.metrics;

    let x0 = m.origin_x + span.start_col as f32 * m.char_width;
    let x1 = m.origin_x + span.end_col as f32 * m.char_width;
    let y =
        m.origin_y + span.screen_row as f32 * m.line_height + m.line_height - URL_UNDERLINE_INSET;
    out.push(DrawCmd::Line {
        from: (x0, y),
        to: (x1, y),
        width: URL_UNDERLINE_WIDTH,
        color: scene.palette.url_underline,
    });
}

/// Cursor caret. The adapter merges disconnect/focus/search-bar policy into
/// [`DrawCursorState`]; the offset and in-grid gating live in
/// [`cursor_is_active`]. Focused: blink-phase-gated 2 px line; unfocused:
/// always-visible 1.5 px dimmed line (the original always repaints the
/// unfocused cursor regardless of blink phase).
fn push_cursor(scene: &DrawScene<'_>, out: &mut Vec<DrawCmd>) {
    if !cursor_is_active(&scene.cursor, &scene.viewport) {
        return;
    }
    let m = scene.metrics;
    // offset == 0 is guaranteed by `cursor_is_active`, so the grid cursor row
    // IS the screen row.
    let (x, y) = cell_top_left(m, scene.cursor.col, scene.cursor.row);
    let top = (x, y);
    let bottom = (x, y + m.line_height);

    if scene.cursor.focused {
        if scene.cursor.blink_on {
            out.push(DrawCmd::Line {
                from: top,
                to: bottom,
                width: CURSOR_FOCUSED_WIDTH,
                color: scene.palette.cursor,
            });
        }
    } else {
        out.push(DrawCmd::Line {
            from: top,
            to: bottom,
            width: CURSOR_UNFOCUSED_WIDTH,
            color: scene.palette.cursor_unfocused,
        });
    }
}

#[cfg(test)]
mod tests {
    include!("draw_tests.rs");
}
