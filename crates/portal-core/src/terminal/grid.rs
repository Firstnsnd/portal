//! # Terminal Grid

//! This module contains the terminal grid implementation that manages
//! the visible screen content, cursor position, scrollback history,
//! and related terminal state.

use std::collections::VecDeque;
use unicode_width::UnicodeWidthChar;

use super::types::CellAttrs;
use super::types::TerminalCell;

/// Alternate screen buffer state: (cells, line_wrapped, cursor_col, cursor_row, autowrap)
type AltScreenState = (Vec<Vec<TerminalCell>>, Vec<bool>, usize, usize, bool);

/// Terminal grid state representing the visible screen content.
///
/// The grid contains the current screen content as a 2D array of cells,
/// plus scrollback history for content that has scrolled off the top.
pub struct TerminalGrid {
    /// Number of columns in the grid
    pub cols: usize,
    /// Number of rows in the grid
    pub rows: usize,
    /// 2D array of terminal cells [row][col]
    pub cells: Vec<Vec<TerminalCell>>,
    /// Current cursor column position (0-based)
    pub cursor_col: usize,
    /// Current cursor row position (0-based)
    pub cursor_row: usize,
    /// Whether the cursor is visible
    pub cursor_visible: bool,
    /// Saved cursor position for DECSC/DECRC
    pub saved_cursor: Option<(usize, usize)>,
    /// Alternate screen buffer state (cells, line_wrapped, cursor_col, cursor_row, autowrap)
    alt_screen: Option<AltScreenState>,
    /// Top row of scrolling region (inclusive)
    pub scroll_top: usize,
    /// Bottom row of scrolling region (inclusive)
    pub scroll_bottom: usize,
    /// Deferred line wrap: cursor hit last column, wrap on next printable char
    pub wrap_pending: bool,
    /// DECAWM (auto-wrap mode, `\e[?7h`/`\e[?7l`). When false, lines longer than
    /// `cols` are clipped at the last column instead of wrapping — TUI apps
    /// (vim, htop, Claude Code, …) disable it to manage their own layout. If we
    /// ignore it and wrap anyway, our row count diverges from the app's, so its
    /// redraws erase the wrong rows and stale frames persist/overlap.
    pub autowrap: bool,
    /// True between `\e[?2026h` (begin synchronized update) and `\e[?2026l`.
    /// A full-screen app batches a render into this window and expects the
    /// terminal to defer painting until the batch ends, so the user never sees
    /// half-erased/half-drawn intermediate frames. The reader applies each read
    /// chunk atomically (one lock), which keeps the renderer from interleaving
    /// mid-batch; this flag records the state for the renderer.
    pub in_sync_update: bool,
    /// True once the program has used absolute cursor positioning (CHA/CUP/VPA)
    /// in the main buffer. Shell output is sequential + auto-wrap, so reflowing
    /// it on resize is safe and nice. But a program using absolute positioning
    /// in the MAIN buffer (Claude Code, which never enters the alt screen)
    /// composes its screen as fixed-position art — reflow splits box borders
    /// across rows and relocates the cursor, scrambling the frame (worst while
    /// it's mid-output and can't do a full clear+redraw). When set, the main
    /// buffer is resized IN PLACE (like the alt screen) instead of reflowed.
    /// Reset on alt-screen enter/exit so it tracks the live main buffer only.
    pub program_uses_positioning: bool,
    /// Scrollback history buffer (oldest at front)
    pub scrollback: VecDeque<Vec<TerminalCell>>,
    /// Maximum scrollback memory in bytes (default: 100MB)
    max_scrollback_bytes: usize,
    /// Current scrollback memory usage in bytes
    current_scrollback_bytes: usize,
    /// Per-row flag: true if this row was soft-wrapped (auto-wrap at column boundary)
    pub line_wrapped: Vec<bool>,
    /// Per-scrollback-row wrapped flag
    pub scrollback_wrapped: VecDeque<bool>,
    /// Recycled blank rows (from trimmed scrollback / removed rows) to avoid a
    /// heap allocation on every scrolled line.
    blank_row_pool: Vec<Vec<TerminalCell>>,
    /// Current working directory (updated via OSC 7 sequence)
    pub cwd: Option<String>,
    /// Row index of the last known prompt (for protecting reflowed content)
    last_prompt_row: Option<usize>,
    /// Monotonic content version: bumped once per parsed PTY chunk (the single
    /// mutation path for cell/scrollback data) and by the direct mutation
    /// entry points that bypass parsing (`resize`, `clear`, …). Lets the
    /// renderer skip re-snapshotting visible rows when nothing changed —
    /// idle/blink frames then cost zero row clones and hold the grid lock
    /// only for the scalar reads.
    pub version: u64,
    /// Incremental folded-bigram index over the scrollback, maintained on
    /// scroll push/trim (see `search_index`). A pure accelerator for
    /// `search` — any staleness falls back to the unpruned full scan.
    search_index: super::search_index::SearchIndex,
}

impl TerminalGrid {
    /// Default scrollback limit: 100MB
    pub const DEFAULT_MAX_SCROLLBACK_BYTES: usize = 100 * 1024 * 1024;

    /// Create a new grid with default scrollback limit.
    pub fn new(cols: usize, rows: usize) -> Self {
        Self::with_scrollback_limit(cols, rows, Self::DEFAULT_MAX_SCROLLBACK_BYTES)
    }

    /// Create a new grid with a specific scrollback memory limit.
    pub fn with_scrollback_limit(cols: usize, rows: usize, max_bytes: usize) -> Self {
        let cells = vec![vec![TerminalCell::default(); cols]; rows];
        // Initial cwd matches the PTY, which starts in the user's home dir.
        let cwd = dirs::home_dir()
            .map(|p| p.to_string_lossy().to_string())
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|p| p.to_string_lossy().to_string())
            });
        Self {
            cols,
            rows,
            cells,
            cursor_col: 0,
            cursor_row: 0,
            cursor_visible: true,
            saved_cursor: None,
            alt_screen: None,
            scroll_top: 0,
            scroll_bottom: rows.saturating_sub(1),
            wrap_pending: false,
            autowrap: true,
            program_uses_positioning: false,
            in_sync_update: false,
            scrollback: VecDeque::new(),
            max_scrollback_bytes: max_bytes,
            current_scrollback_bytes: 0,
            line_wrapped: vec![false; rows],
            scrollback_wrapped: VecDeque::new(),
            blank_row_pool: Vec::new(),
            search_index: super::search_index::SearchIndex::with_cap(max_bytes),
            cwd,
            last_prompt_row: None,
            version: 0,
        }
    }

    /// Resize the grid to new dimensions.
    ///
    /// Uses reflow logic when column count changes to ensure historical
    /// output in scrollback is re-wrapped at the new width. The main grid
    /// is only reflown when not in alt screen mode (alt screen content
    /// is position-sensitive and should not be reflowed).
    /// Enforce the invariant "every row (visible + scrollback) == cols wide".
    /// Any row that ended up shorter (e.g. built at an older, narrower width)
    /// is padded; longer rows are truncated. Guards the renderer / clear_* /
    /// erase_* paths against indexing a narrow row by grid.cols — the
    /// "len is N but index is N" crash seen when a resized grid kept stale
    /// rows.
    ///
    /// The invariant is now maintained by every write path and by
    /// `resize()`/reflow, so the per-chunk call was removed (it was an
    /// O(scrollback) scan per read chunk). Kept as a defensive helper and for
    /// the regression test that documents the invariant.
    #[allow(dead_code)]
    pub fn normalize_row_widths(&mut self) {
        self.version = self.version.wrapping_add(1);
        for row in self.cells.iter_mut() {
            row.resize(self.cols, TerminalCell::default());
        }
        for row in self.scrollback.iter_mut() {
            row.resize(self.cols, TerminalCell::default());
        }
        self.search_index.invalidate();
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        if cols == self.cols && rows == self.rows {
            return;
        }
        self.version = self.version.wrapping_add(1);
        // Rows may be truncated, re-wrapped, or rebuilt below — the index
        // rebuilds lazily on the next search.
        self.search_index.invalidate();
        if cols != self.cols {
            // Column change. Two modes:
            //  - Reflow (main buffer + sequential writes, i.e. shell output):
            //    re-wrap the text to fit the new width, preserving every char.
            //  - In-place (alt screen, OR a main-buffer app using absolute
            //    positioning like Claude Code): the screen is fixed-position art
            //    — reflow would split box borders across rows and relocate the
            //    cursor, scrambling the frame (worst while mid-output, when the
            //    app can't do a full clear+redraw to recover). Resize in place:
            //    cells keep their (row, col), out-of-bounds cells drop, the
            //    cursor is only clamped.
            //
            if self.alt_screen.is_none() && !self.program_uses_positioning {
                self.resize_reflow(cols, rows);
            } else {
                // Position-based screen: the visible frame is fixed-position art
                // and is redrawn by the app on SIGWINCH, so it's resized in
                // place. But SCROLLBACK must never be truncated on a width
                // change — that would permanently cut the right side of history
                // after a shrink→widen. So reflow the scrollback first (re-wrap
                // preserving every char), then resize the visible grid in place.
                // (resize_reflow_scrollback_only now leaves self.cols alone, so
                // the following resize_screen is safe.)
                self.resize_reflow_scrollback_only(cols);
                self.resize_screen(cols, rows);
            }
        } else {
            // Row-only change: simple resize is sufficient
            self.resize_screen(cols, rows);
        }
    }

    /// Resize the grid without reflow (simple resize).
    fn resize_screen(&mut self, cols: usize, rows: usize) {
        if cols == self.cols && rows == self.rows {
            return;
        }

        // NOTE: standard terminal behavior on a height shrink is to clip the
        // bottom rows and clamp the cursor — NOT to scroll content into
        // scrollback (which would push rows out of the app's coordinate space
        // and, for a main-buffer TUI, leave stale frames in the scrollback).
        let mut new_cells = vec![vec![TerminalCell::default(); cols]; rows];
        let copy_rows = rows.min(self.rows);
        let copy_cols = cols.min(self.cols);
        for (new_row, old_row) in new_cells.iter_mut().zip(self.cells.iter()).take(copy_rows) {
            for (new_cell, old_cell) in new_row.iter_mut().zip(old_row.iter()).take(copy_cols) {
                *new_cell = old_cell.clone();
            }
        }
        // Rebuild line_wrapped for new row count
        let mut new_wrapped = vec![false; rows];
        let n = rows.min(self.rows);
        new_wrapped[..n].copy_from_slice(&self.line_wrapped[..n]);
        self.line_wrapped = new_wrapped;
        self.cells = new_cells;
        // Keep the invariant "every row == cols wide" across SCROLLBACK too:
        // rows scrolled off at an older, narrower width must be padded (or
        // truncated) to the new width, or any render path that indexes them by
        // grid.cols goes out of bounds.
        for row in self.scrollback.iter_mut() {
            row.resize(cols, TerminalCell::default());
        }
        self.cols = cols;
        self.rows = rows;
        self.scroll_bottom = rows.saturating_sub(1);
        self.cursor_col = self.cursor_col.min(cols.saturating_sub(1));
        self.cursor_row = self.cursor_row.min(rows.saturating_sub(1));
    }

    /// Write a character to the grid at the current cursor position with given attributes.
    pub fn write_char_with_attrs(&mut self, c: char, attrs: &CellAttrs) {
        // Handle control characters
        if c < ' ' && c != '\t' && c != '\n' && c != '\r' {
            return; // Skip other control characters
        }

        // Get character width (1 or 2 for CJK)
        let char_width = c.width().unwrap_or(1);

        // Handle pending wrap from hitting last column (only under DECAWM)
        if self.autowrap && self.wrap_pending {
            // Mark the previous row as wrapped
            if self.cursor_row < self.rows {
                self.line_wrapped[self.cursor_row] = true;
            }
            self.cursor_col = 0;
            self.cursor_row += 1;
            if self.cursor_row > self.scroll_bottom {
                self.scroll_up(self.scroll_top, self.scroll_bottom);
                self.cursor_row = self.scroll_bottom;
            }
            self.wrap_pending = false;
        }

        let (fg, bg) = if attrs.inverse {
            (attrs.bg_color, attrs.fg_color)
        } else {
            (attrs.fg_color, attrs.bg_color)
        };
        self.cells[self.cursor_row][self.cursor_col] = TerminalCell {
            c,
            fg_color: fg,
            bg_color: bg,
            bold: attrs.bold,
            italic: attrs.italic,
            underline: attrs.underline,
            inverse: false, // already applied
            dim: attrs.dim,
            strikethrough: attrs.strikethrough,
            wide_continuation: false,
        };
        self.cursor_col += 1;

        // For wide (CJK) characters, place a continuation placeholder in the next cell
        if char_width == 2 && self.cursor_col < self.cols {
            self.cells[self.cursor_row][self.cursor_col] = TerminalCell {
                c: ' ',
                fg_color: fg,
                bg_color: bg,
                wide_continuation: true,
                ..TerminalCell::default()
            };
            self.cursor_col += 1;
        }

        // At last column: clamp to the final cell.
        if self.cursor_col >= self.cols {
            self.cursor_col = self.cols.saturating_sub(1);
            if self.autowrap {
                // DECAWM on: defer the wrap until the next printable char
                // (xterm deferred-wrap behavior).
                self.wrap_pending = true;
            }
            // DECAWM off: stay clamped here; the next printable char overwrites
            // the last column instead of wrapping. Programs that disabled
            // auto-wrap manage their own line layout and rely on this.
        }
    }

    /// Clear the entire grid and reset cursor to home position.
    pub fn clear(&mut self) {
        self.version = self.version.wrapping_add(1);
        // Reset in place: dropping and re-allocating every row is pure
        // allocation churn for a fill-with-default operation.
        for row in &mut self.cells {
            row.clear();
            row.resize(self.cols, TerminalCell::default());
        }
        for wrapped in &mut self.line_wrapped {
            *wrapped = false;
        }
        self.cursor_col = 0;
        self.cursor_row = 0;
    }

    /// Erase from cursor to end of display.
    pub fn erase_below(&mut self) {
        // Erase from cursor to end of current line
        self.clear_row_range(self.cursor_row, self.cursor_col, self.cols);
        // Erase all lines below
        for r in (self.cursor_row + 1)..self.rows {
            self.clear_row(r);
        }
        // Clear line_wrapped flags for erased rows
        for r in self.cursor_row..self.rows {
            self.line_wrapped[r] = false;
        }
    }

    /// Erase from start of display to cursor.
    pub fn erase_above(&mut self) {
        // Erase all lines above
        for r in 0..self.cursor_row {
            self.clear_row(r);
        }
        // Erase from start of current line to cursor
        self.clear_row_range(self.cursor_row, 0, self.cursor_col + 1);
    }

    /// Erase from cursor to end of line.
    pub fn erase_line_right(&mut self) {
        self.clear_row_range(self.cursor_row, self.cursor_col, self.cols);
    }

    /// Erase from start of line to cursor.
    pub fn erase_line_left(&mut self) {
        self.clear_row_range(self.cursor_row, 0, self.cursor_col + 1);
    }

    /// Erase entire current line.
    pub fn erase_line_all(&mut self) {
        if self.cursor_row < self.rows {
            self.clear_row(self.cursor_row);
            self.line_wrapped[self.cursor_row] = false;
            // If previous row was wrapped into this one, clear its flag too
            if self.cursor_row > 0 {
                self.line_wrapped[self.cursor_row - 1] = false;
            }
        }
    }

    /// Calculate the memory usage of a row in bytes.
    fn row_memory_usage(row: &[TerminalCell]) -> usize {
        std::mem::size_of_val(row)
    }

    /// Clear a row to default cells.
    fn clear_row(&mut self, row: usize) {
        if row < self.rows {
            self.cells[row].fill(TerminalCell::default());
        }
    }

    /// Clear a range of columns in a row.
    fn clear_row_range(&mut self, row: usize, col_start: usize, col_end: usize) {
        if row < self.rows {
            let end = col_end.min(self.cols);
            let cells = &mut self.cells[row];
            let end = end.min(cells.len());
            cells[col_start.min(end)..end].fill(TerminalCell::default());
        }
    }

    /// Take a blank row of `cols` width, reusing a pooled allocation if possible.
    fn take_blank_row(&mut self) -> Vec<TerminalCell> {
        match self.blank_row_pool.pop() {
            Some(mut row) => {
                row.clear();
                row.resize(self.cols, TerminalCell::default());
                row
            }
            None => vec![TerminalCell::default(); self.cols],
        }
    }

    /// Return a row's allocation to the pool (contents discarded). Capped so a
    /// huge trimmed scrollback can't pin unbounded memory.
    fn recycle_row(&mut self, mut row: Vec<TerminalCell>) {
        row.clear();
        if self.blank_row_pool.len() < self.rows + 4 {
            self.blank_row_pool.push(row);
        }
    }

    /// Remove a row at one index and insert a blank row at another.
    fn remove_and_insert_row(&mut self, remove_idx: usize, insert_idx: usize) {
        if remove_idx < self.cells.len() {
            let removed = self.cells.remove(remove_idx);
            self.line_wrapped.remove(remove_idx);
            self.recycle_row(removed);
        }
        if insert_idx <= self.cells.len() {
            let blank = self.take_blank_row();
            self.cells.insert(insert_idx, blank);
            self.line_wrapped.insert(insert_idx, false);
        }
    }

    /// Scroll up within a region: remove top line, add blank at bottom.
    /// When scrolling from absolute top (top == 0), save to scrollback.
    pub fn scroll_up(&mut self, top: usize, bottom: usize) {
        if top < bottom && bottom < self.rows {
            // Save to scrollback only when scrolling from absolute top and not in alt screen
            if top == 0 && self.alt_screen.is_none() {
                let removed = self.cells.remove(top);
                let wrapped = self.line_wrapped.remove(top);
                let removed_bytes = Self::row_memory_usage(&removed);

                self.search_index.note_push(&removed);
                self.scrollback.push_back(removed);
                self.scrollback_wrapped.push_back(wrapped);
                self.current_scrollback_bytes += removed_bytes;

                // Remove oldest entries if we exceed the memory limit
                let mut trimmed = 0usize;
                while self.current_scrollback_bytes > self.max_scrollback_bytes {
                    if let Some(oldest) = self.scrollback.pop_front() {
                        let oldest_bytes = Self::row_memory_usage(&oldest);
                        self.current_scrollback_bytes -= oldest_bytes;
                        self.recycle_row(oldest);
                        trimmed += 1;
                    }
                    self.scrollback_wrapped.pop_front();
                }
                if trimmed > 0 {
                    self.search_index.note_trim(trimmed);
                }
            } else {
                let removed = self.cells.remove(top);
                self.line_wrapped.remove(top);
                self.recycle_row(removed);
            }
            let blank = self.take_blank_row();
            self.cells.insert(bottom, blank);
            self.line_wrapped.insert(bottom, false);
        }
    }

    /// Number of lines in scrollback history.
    pub fn scrollback_len(&self) -> usize {
        self.scrollback.len()
    }

    /// Get a scrollback row by index (0 = oldest).
    pub fn get_scrollback_row(&self, idx: usize) -> Option<&Vec<TerminalCell>> {
        self.scrollback.get(idx)
    }

    /// Scroll down within a region: remove bottom line, add blank at top.
    pub fn scroll_down(&mut self, top: usize, bottom: usize) {
        if top < bottom && bottom < self.rows {
            self.remove_and_insert_row(bottom, top);
        }
    }

    /// Insert n blank lines at cursor row.
    pub fn insert_lines(&mut self, n: usize) {
        let top = self.cursor_row;
        let bottom = self.scroll_bottom;
        for _ in 0..n {
            if top <= bottom && bottom < self.rows {
                self.remove_and_insert_row(bottom, top);
            }
        }
    }

    /// Delete n lines at cursor row.
    pub fn delete_lines(&mut self, n: usize) {
        let top = self.cursor_row;
        let bottom = self.scroll_bottom;
        for _ in 0..n {
            if top <= bottom && bottom < self.rows {
                self.remove_and_insert_row(top, bottom);
            }
        }
    }

    /// Insert n blank characters at cursor position.
    pub fn insert_chars(&mut self, n: usize) {
        let row = self.cursor_row;
        let col = self.cursor_col;
        if row < self.rows && col < self.cols {
            let shift = n.min(self.cols - col);
            let cells = &mut self.cells[row];
            // Batch the shift: per-character Vec::insert + pop memmoves the
            // tail once per char (O(n²) for full-row ICH, which TUI redraws
            // emit constantly). One splice moves the tail exactly once.
            cells.splice(
                col..col,
                std::iter::repeat(TerminalCell::default()).take(shift),
            );
            cells.truncate(self.cols);
        }
    }

    /// Delete n characters at cursor position.
    pub fn delete_chars(&mut self, n: usize) {
        let row = self.cursor_row;
        let col = self.cursor_col;
        if row < self.rows {
            let remaining = self.cols.saturating_sub(col);
            let to_delete = n.min(remaining);
            let cells = &mut self.cells[row];
            // Batch the shift (see insert_chars): one drain + fill instead of
            // per-character remove + push.
            let end = (col + to_delete).min(cells.len());
            cells.drain(col..end);
            cells.resize(self.cols, TerminalCell::default());
        }
    }

    /// True while the terminal paints the alternate screen buffer (vim,
    /// htop, a pager, …). Read-only probe for consumers like the AI terminal
    /// digest: an alt-screen surface is full-frame redraw noise, not shell
    /// output. Driven by DECSET/DECRST 1049 in the VTE handler.
    pub fn is_alt_screen(&self) -> bool {
        self.alt_screen.is_some()
    }

    /// Enter alternate screen mode (save current screen and switch to alt buffer).
    pub fn enter_alt_screen(&mut self) {
        if self.alt_screen.is_none() {
            let saved_cells = std::mem::replace(
                &mut self.cells,
                vec![vec![TerminalCell::default(); self.cols]; self.rows],
            );
            let saved_wrapped = std::mem::replace(&mut self.line_wrapped, vec![false; self.rows]);
            // Save DECAWM so it's restored when leaving the alt buffer, and
            // reset it to the DEC default (on) for the fresh alt screen.
            let saved_autowrap = self.autowrap;
            self.alt_screen = Some((
                saved_cells,
                saved_wrapped,
                self.cursor_col,
                self.cursor_row,
                saved_autowrap,
            ));
            self.autowrap = true;
            // Alt buffer is a fresh surface — drop any main-buffer positioning
            // signal so it reflects only the live main buffer (re-established on exit).
            self.program_uses_positioning = false;
            self.clear();
        }
    }

    /// Exit alternate screen mode (restore saved screen).
    pub fn exit_alt_screen(&mut self) {
        if let Some((cells, wrapped, col, row, autowrap)) = self.alt_screen.take() {
            self.cells = cells;
            self.line_wrapped = wrapped;
            self.cursor_col = col;
            self.cursor_row = row;
            self.autowrap = autowrap;
            // Main buffer restored fresh — let its own writes say whether it
            // uses positioning again.
            self.program_uses_positioning = false;
        }
    }

    /// Search terminal content (scrollback + grid) for all occurrences of a query.
    ///
    /// Returns matches sorted by row then column. Each match contains a global row
    /// index (scrollback rows 0..scrollback_len, grid rows scrollback_len..scrollback_len+rows)
    /// and column range (col_start inclusive, col_end exclusive).
    ///
    /// The scrollback portion is bigram-pruned through the incremental search
    /// index when it covers the current history and the needle has at least
    /// two folded chars; otherwise (and for the visible screen, which mutates
    /// every frame) every row is scanned directly.
    pub fn search(&mut self, query: &str, case_sensitive: bool) -> Vec<(usize, usize, usize)> {
        if query.is_empty() {
            return Vec::new();
        }

        let query_lower: String;
        let search_query = if case_sensitive {
            query
        } else {
            query_lower = query.to_lowercase();
            &query_lower
        };

        // Folded needle chars drive the bigram pruning. Case-insensitive keys
        // keep the candidate set a superset of what any case-sensitive needle
        // can match — verification below still matches exact case.
        let folded_query = query.to_lowercase();
        let needle_chars: Vec<char> = folded_query.chars().collect();

        let sb_len = self.scrollback.len();
        let mut matches = Vec::new();

        // Keep the index in sync (no-op when current); it is a pure
        // accelerator — any mismatch falls back to the unpruned scan.
        if !self.search_index.in_sync_with(sb_len) {
            self.search_index.rebuild(&self.scrollback);
        }
        let use_index = self.search_index.in_sync_with(sb_len) && needle_chars.len() >= 2;

        // Buffers hoisted out of the row loop and reused: allocating a fresh
        // text String + wide-lead Vec per row made a scrollback-wide search
        // ~2-3 allocations per row.
        let mut text = String::new();
        let mut wide_scratch: Vec<u32> = Vec::new();

        if use_index {
            match self.search_index.candidates(&needle_chars) {
                // Bigram-pruned rows, verified against the cached row text
                // (built at push/rebuild time from the same cells the bigram
                // keys come from — one trust boundary, covered by the
                // differential tests).
                Some(candidates) => {
                    for row_idx in candidates.row_indices() {
                        self.match_cached_row(row_idx, search_query, case_sensitive, &mut matches);
                    }
                }
                // Unpruned (a needle bigram is hot): scan every cached row
                // text — still far cheaper than rebuilding text from cells.
                None => {
                    for row_idx in 0..sb_len {
                        self.match_cached_row(row_idx, search_query, case_sensitive, &mut matches);
                    }
                }
            }
        } else {
            for global_row in 0..sb_len {
                if let Some(cells) = self.scrollback.get(global_row) {
                    Self::match_row(
                        cells,
                        global_row,
                        search_query,
                        case_sensitive,
                        &mut text,
                        &mut wide_scratch,
                        &mut matches,
                    );
                }
            }
        }

        for grid_row in 0..self.rows {
            Self::match_row(
                &self.cells[grid_row],
                sb_len + grid_row,
                search_query,
                case_sensitive,
                &mut text,
                &mut wide_scratch,
                &mut matches,
            );
        }

        matches
    }

    /// Match `search_query` against one row built live from `cells`,
    /// appending `(global_row, col_start, col_end)` tuples. Shared by the
    /// full scan (and the index rebuild) so the cached-text path can be
    /// pinned to identical results by the differential tests.
    fn match_row(
        cells: &[TerminalCell],
        global_row: usize,
        search_query: &str,
        case_sensitive: bool,
        text: &mut String,
        wide_scratch: &mut Vec<u32>,
        matches: &mut Vec<(usize, usize, usize)>,
    ) {
        // Build the searchable string plus the wide-lead positions (text
        // indices of double-column lead chars — continuation cells carry no
        // char and only shift later columns).
        text.clear();
        wide_scratch.clear();
        let mut text_idx: usize = 0;
        for (col, cell) in cells.iter().enumerate() {
            if cell.wide_continuation {
                continue;
            }
            if cells
                .get(col + 1)
                .is_some_and(|next| next.wide_continuation)
            {
                wide_scratch.push(text_idx as u32);
            }
            text.push(cell.c);
            text_idx += 1;
        }

        let search_text: String;
        let haystack: &str = if case_sensitive {
            text
        } else if text.is_ascii() {
            // In-place ASCII fold: exactly what `to_lowercase` maps ASCII
            // through, without the per-row String allocation. Non-ASCII
            // rows take the general path below.
            text.make_ascii_lowercase();
            text
        } else {
            search_text = text.to_lowercase();
            &search_text
        };

        let wide: Option<&[u32]> = if wide_scratch.is_empty() {
            None
        } else {
            Some(wide_scratch)
        };
        Self::find_in_haystack(
            haystack,
            search_query,
            wide,
            text_idx,
            cells.len(),
            global_row,
            matches,
        );
    }

    /// Find all occurrences of `search_query` in a pre-built `haystack`,
    /// mapping text indices to cell columns through `wide_leads` (sorted
    /// text indices of wide lead chars; `None` = narrow row, identity
    /// mapping). `text_len` bounds valid text indices, `cell_len` clamps the
    /// end column. Shared by the live-cell matcher and the cached-text index
    /// path so both produce identical results.
    fn find_in_haystack(
        haystack: &str,
        search_query: &str,
        wide_leads: Option<&[u32]>,
        text_len: usize,
        cell_len: usize,
        global_row: usize,
        matches: &mut Vec<(usize, usize, usize)>,
    ) {
        // Column for a text index: every wide lead before it shifts the
        // cell column one to the right.
        let col_of = |idx: usize| -> usize {
            match wide_leads {
                None => idx,
                Some(leads) => {
                    let shift = leads.partition_point(|&p| (p as usize) < idx);
                    idx + shift
                }
            }
        };
        let col_limit = text_len;

        // Prefiltered scan: seek the needle's first char with the std memchr
        // fast path, then verify with starts_with. Plain `str::find` on a
        // short-row haystack measured ~235 MB/s (two-way with a long needle
        // and a common first byte); the prefilter turns the scan into a
        // memchr sweep plus rare 2-byte rejections. Same semantics as the
        // old find loop: first occurrence at or after `start`, then jump
        // past it (non-overlapping successive matches).
        let Some(first_char) = search_query.chars().next() else {
            return;
        };
        let needle_chars = search_query.chars().count();
        // Char-count fast path: ASCII slices have byte length == char count.
        let char_count = |s: &str| -> usize {
            if s.is_ascii() {
                s.len()
            } else {
                s.chars().count()
            }
        };
        let mut start = 0;
        let mut chars_before_start = 0usize;
        'rowscan: while start < haystack.len() {
            let mut candidates = haystack[start..].match_indices(first_char);
            loop {
                match candidates.next() {
                    Some((off, _)) => {
                        let pos = start + off;
                        if haystack[pos..].starts_with(search_query) {
                            let char_start =
                                chars_before_start + char_count(&haystack[start..start + off]);
                            let char_end = char_start + needle_chars;

                            if char_start < col_limit && char_end > 0 {
                                let col_start = col_of(char_start);
                                let col_end = if char_end < col_limit {
                                    col_of(char_end)
                                } else {
                                    // Match reaches the row's text end: the
                                    // old full-map path ended one column past
                                    // the last text char (clamped to the row).
                                    col_of(text_len.saturating_sub(1))
                                        .saturating_add(1)
                                        .min(cell_len)
                                };
                                matches.push((global_row, col_start, col_end));
                            }

                            start = pos + search_query.len();
                            chars_before_start = char_start + needle_chars;
                            continue 'rowscan;
                        }
                        // First char matched but not the needle: keep
                        // scanning candidates from the same iterator.
                    }
                    None => break 'rowscan,
                }
            }
        }
    }

    /// Verify one scrollback row against its cached text (see
    /// `search_index`): substring search over the row's cached
    /// original/folded text instead of rebuilding text from cells.
    fn match_cached_row(
        &self,
        row_idx: usize,
        search_query: &str,
        case_sensitive: bool,
        matches: &mut Vec<(usize, usize, usize)>,
    ) {
        let Some(cells) = self.scrollback.get(row_idx) else {
            return;
        };
        let haystack = if case_sensitive {
            self.search_index.row_text(row_idx)
        } else {
            self.search_index.row_folded(row_idx)
        };
        let Some(haystack) = haystack else {
            return;
        };
        let colmap = self.search_index.row_colmap(row_idx);
        let text_len = self
            .search_index
            .row_text_len(row_idx)
            .unwrap_or_else(|| haystack.chars().count());
        Self::find_in_haystack(
            haystack,
            search_query,
            colmap,
            text_len,
            cells.len(),
            row_idx,
            matches,
        );
    }

    /// Drop the scrollback search index; the next search rebuilds it lazily.
    /// Doc-hidden expert knob (benchmarks; the app never calls it), not part
    /// of the app API — hence the dead-code allowance in the binary build.
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn invalidate_search_index(&mut self) {
        self.search_index.invalidate();
    }

    /// Test-only: force the search-index path off so the full-scan fallback
    /// can be compared against the indexed path on the same grid.
    #[cfg(test)]
    pub(crate) fn search_index_force_disable(&mut self) {
        self.search_index.force_disable();
    }

    /// Resize with reflow logic (for column changes when not in alt screen).
    /// Re-wraps all content at the new column boundary to preserve text.
    fn resize_reflow(&mut self, new_cols: usize, new_rows: usize) {
        let old_cols = self.cols;
        if old_cols == new_cols {
            self.resize_screen(new_cols, new_rows);
            return;
        }

        // Clear any cached prompt row to prevent duplication
        self.last_prompt_row = None;

        // Step 1: Collect logical lines separately from scrollback and grid.
        // Move (not clone) cells into the logical lines: both the scrollback
        // and the visible grid are fully replaced below, so per-cell clones
        // were pure churn (a full memcpy of all history per resize event).
        let mut scrollback_logical_lines: Vec<Vec<TerminalCell>> = Vec::new();
        let mut grid_logical_lines: Vec<Vec<TerminalCell>> = Vec::new();
        let mut current_line: Vec<TerminalCell> = Vec::new();

        let mut old_scrollback = std::mem::take(&mut self.scrollback);
        let old_scrollback_wrapped = std::mem::take(&mut self.scrollback_wrapped);

        // Process scrollback first
        for (row_idx, row) in old_scrollback.iter_mut().enumerate() {
            let was_wrapped = old_scrollback_wrapped
                .get(row_idx)
                .copied()
                .unwrap_or(false);
            current_line.append(row);
            if !was_wrapped {
                scrollback_logical_lines.push(std::mem::take(&mut current_line));
            }
        }
        // If the last scrollback row was wrapped, it continues into the first
        // grid row — keep current_line to carry across the boundary. Only flush
        // it as a standalone scrollback line when the logical line ended there.
        let scrollback_tail_wrapped = old_scrollback_wrapped.back().copied().unwrap_or(false);
        if !current_line.is_empty() && !scrollback_tail_wrapped {
            scrollback_logical_lines.push(std::mem::take(&mut current_line));
        }

        // Process visible grid
        let mut old_grid = std::mem::take(&mut self.cells);
        let old_line_wrapped = std::mem::take(&mut self.line_wrapped);
        for (row_idx, row) in old_grid.iter_mut().enumerate() {
            let was_wrapped = old_line_wrapped.get(row_idx).copied().unwrap_or(false);
            current_line.append(row);

            // If this row was not wrapped OR it's the last row, end the logical line
            if !was_wrapped || row_idx == self.rows - 1 {
                // Don't add if it's empty and we already have content
                if !current_line.is_empty() {
                    grid_logical_lines.push(std::mem::take(&mut current_line));
                }
            }
        }

        // Step 2: Re-wrap scrollback logical lines at new column width
        let reflow_line =
            |logical_lines: &[Vec<TerminalCell>], new_cols: usize| -> VecDeque<Vec<TerminalCell>> {
                let mut result = VecDeque::new();
                for logical_line in logical_lines {
                    // Find actual content length (skip trailing spaces/nuls)
                    let line_len = logical_line
                        .iter()
                        .rposition(|c| c.c != ' ' && c.c != '\0')
                        .map(|p| p + 1)
                        .unwrap_or(0);

                    if line_len == 0 {
                        continue;
                    }

                    // Split logical line into chunks of new_cols
                    let chunks = logical_line[..line_len]
                        .chunks(new_cols)
                        .collect::<Vec<_>>();
                    for chunk in chunks {
                        let mut row = vec![TerminalCell::default(); new_cols];
                        for (i, cell) in chunk.iter().enumerate() {
                            if i < new_cols {
                                row[i] = cell.clone();
                            }
                        }
                        result.push_back(row);
                    }
                }
                result
            };

        // Re-wrap scrollback content
        let mut new_scrollback = reflow_line(&scrollback_logical_lines, new_cols);
        // Calculate wrapped flags for scrollback
        let scrollback_row_counts: Vec<usize> = scrollback_logical_lines
            .iter()
            .map(|line| {
                let line_len = line
                    .iter()
                    .rposition(|c| c.c != ' ' && c.c != '\0')
                    .map(|p| p + 1)
                    .unwrap_or(0);
                if line_len == 0 {
                    0
                } else {
                    line_len.div_ceil(new_cols)
                }
            })
            .collect();

        // Re-wrap grid content
        let mut new_grid_content = reflow_line(&grid_logical_lines, new_cols);
        // Calculate wrapped flags for grid
        let grid_row_counts: Vec<usize> = grid_logical_lines
            .iter()
            .map(|line| {
                let line_len = line
                    .iter()
                    .rposition(|c| c.c != ' ' && c.c != '\0')
                    .map(|p| p + 1)
                    .unwrap_or(0);
                if line_len == 0 {
                    0
                } else {
                    line_len.div_ceil(new_cols)
                }
            })
            .collect();

        // Helper to calculate wrapped flags from row counts
        let calc_wrapped_flags = |row_counts: &[usize]| -> VecDeque<bool> {
            let mut flags = VecDeque::new();
            for &count in row_counts {
                for i in 0..count {
                    flags.push_back(i < count.saturating_sub(1));
                }
            }
            flags
        };

        // Step 3: Distribute rows between scrollback and visible grid
        let scrollback_rows = new_scrollback.len();
        let grid_rows = new_grid_content.len();
        let total_rows = scrollback_rows + grid_rows;

        if total_rows == 0 {
            // Empty terminal - create all empty rows
            self.cells = vec![vec![TerminalCell::default(); new_cols]; new_rows];
            self.line_wrapped = vec![false; new_rows];
            self.scrollback.clear();
            self.scrollback_wrapped.clear();
        } else if total_rows <= new_rows {
            if new_cols >= old_cols {
                // Widening: pull ALL reflowed content back into the visible
                // grid and clear scrollback. Otherwise content that overflowed
                // into scrollback on a previous shrink stays buried there after
                // widening back — a position-based frame (e.g. Claude Code's
                // welcome box) ends up permanently truncated.
                let mut all = new_scrollback.into_iter().chain(new_grid_content);
                let mut all_wrapped = calc_wrapped_flags(&scrollback_row_counts)
                    .into_iter()
                    .chain(calc_wrapped_flags(&grid_row_counts));
                self.scrollback.clear();
                self.scrollback_wrapped.clear();
                self.cells = Vec::new();
                self.line_wrapped = Vec::new();
                while self.cells.len() < new_rows {
                    match (all.next(), all_wrapped.next()) {
                        (Some(row), Some(w)) => {
                            self.cells.push(row);
                            self.line_wrapped.push(w);
                        }
                        _ => {
                            self.cells.push(vec![TerminalCell::default(); new_cols]);
                            self.line_wrapped.push(false);
                        }
                    }
                }
            } else {
                // Shrinking: keep the prior separation so history stays in
                // scrollback (even if it would fit, users expect to scroll it).
                self.scrollback = new_scrollback;
                self.scrollback_wrapped = calc_wrapped_flags(&scrollback_row_counts)
                    .into_iter()
                    .collect();
                self.cells = new_grid_content.into_iter().collect();
                self.line_wrapped = calc_wrapped_flags(&grid_row_counts).into_iter().collect();
                while self.cells.len() < new_rows {
                    self.cells.push(vec![TerminalCell::default(); new_cols]);
                    self.line_wrapped.push(false);
                }
            }
        } else {
            // total_rows > new_rows: need to keep scrollback
            // Most recent new_rows content goes to grid, rest to scrollback
            let rows_for_grid = new_rows;

            // Calculate all wrapped flags for grid content first
            let all_grid_wrapped = calc_wrapped_flags(&grid_row_counts);

            // Pop rows for the visible grid (from the back, so we get the most recent content)
            self.cells = Vec::new();
            self.line_wrapped = Vec::new();
            for _ in 0..rows_for_grid {
                if let Some(row) = new_grid_content.pop_back() {
                    self.cells.push(row);
                }
            }
            // Reverse since we popped from the back
            self.cells.reverse();

            // Take the last rows_for_grid wrapped flags (most recent content)
            let grid_wrapped_start = all_grid_wrapped.len().saturating_sub(rows_for_grid);
            for flag in all_grid_wrapped.iter().skip(grid_wrapped_start) {
                self.line_wrapped.push(*flag);
            }

            // Fill remaining rows with empty cells if needed
            while self.cells.len() < new_rows {
                self.cells.push(vec![TerminalCell::default(); new_cols]);
                self.line_wrapped.push(false);
            }

            // Remaining grid content + scrollback goes to scrollback
            while let Some(row) = new_grid_content.pop_front() {
                new_scrollback.push_back(row);
            }
            self.scrollback = new_scrollback;

            // Set wrapped flags for scrollback (scrollback content + overflow from grid)
            let mut scrollback_wrapped = calc_wrapped_flags(&scrollback_row_counts);
            // Add wrapped flags for overflow grid content (first rows that didn't fit)
            let mut grid_row_idx = 0;
            let overflow_count = grid_rows.saturating_sub(rows_for_grid);
            for &count in &grid_row_counts {
                for i in 0..count {
                    if grid_row_idx < overflow_count {
                        scrollback_wrapped.push_back(i < count.saturating_sub(1));
                    }
                    grid_row_idx += 1;
                }
            }
            self.scrollback_wrapped = scrollback_wrapped;
        }

        // Update grid dimensions
        self.cols = new_cols;
        self.rows = new_rows;
        self.scroll_bottom = new_rows.saturating_sub(1);

        // Position cursor at the end of actual content (not at old clamped position)
        // Find the last non-empty row to place the cursor correctly
        let mut last_content_row = None;
        for row_idx in (0..self.cells.len()).rev() {
            let has_content = self.cells[row_idx]
                .iter()
                .any(|c| c.c != ' ' && c.c != '\0');
            if has_content {
                last_content_row = Some(row_idx);
                break;
            }
        }

        // Set cursor based on whether we found content
        match last_content_row {
            Some(row) => {
                // Find the last non-empty column in that row
                let mut last_content_col = 0;
                for col_idx in (0..self.cols).rev() {
                    if self.cells[row][col_idx].c != ' ' && self.cells[row][col_idx].c != '\0' {
                        last_content_col = col_idx;
                        break;
                    }
                }
                self.cursor_row = row;
                self.cursor_col = if last_content_col < self.cols.saturating_sub(1) {
                    last_content_col + 1
                } else {
                    self.cols.saturating_sub(1)
                };
            }
            None => {
                // Empty terminal - cursor at origin
                self.cursor_row = 0;
                self.cursor_col = 0;
            }
        }

        // Recalculate scrollback memory usage
        self.current_scrollback_bytes = self
            .scrollback
            .iter()
            .map(|row| Self::row_memory_usage(row))
            .sum();

        // Trim scrollback if needed (after reflow we might exceed limit)
        while self.current_scrollback_bytes > self.max_scrollback_bytes {
            if let Some(oldest) = self.scrollback.pop_front() {
                let oldest_bytes = Self::row_memory_usage(&oldest);
                self.current_scrollback_bytes -= oldest_bytes;
            }
            self.scrollback_wrapped.pop_front();
        }
    }

    /// Reflow only the scrollback buffer at a new column width.
    ///
    /// This is used when in alt screen mode: the main grid should not be
    /// reflown (alt screen content is position-sensitive), but scrollback
    /// should still be reflowed to match the current pane width.
    /// Reflow only the scrollback buffer at a new column width.
    ///
    /// WARNING: DO NOT call this right before `resize_screen`. It sets
    /// `self.cols = new_cols` without resizing `self.cells`, which makes
    /// `resize_screen` early-return and leaves every row at the old width while
    /// `cols` reports the new width — a corrupted grid. (That bug lived in the
    /// alt-screen resize path in 0.14.4; in-place resizes now use
    /// `resize_screen` alone, with this helper handling the scrollback side.)
    fn resize_reflow_scrollback_only(&mut self, new_cols: usize) {
        let old_cols = self.cols;
        if old_cols == new_cols {
            return;
        }
        self.version = self.version.wrapping_add(1);

        // Collect logical lines from scrollback. Rows are moved, not cloned —
        // every old row is discarded by the re-wrap below, so the clone was
        // pure churn (a full extra copy of the scrollback on this path).
        let mut old_rows = std::mem::take(&mut self.scrollback);
        let mut scrollback_logical_lines: Vec<Vec<TerminalCell>> = Vec::new();
        let mut current_line: Vec<TerminalCell> = Vec::new();

        let mut row_idx = 0usize;
        while let Some(mut row) = old_rows.pop_front() {
            let was_wrapped = self
                .scrollback_wrapped
                .get(row_idx)
                .copied()
                .unwrap_or(false);
            row_idx += 1;
            current_line.append(&mut row);
            if !was_wrapped {
                scrollback_logical_lines.push(std::mem::take(&mut current_line));
            }
        }
        // Add any remaining line from scrollback
        if !current_line.is_empty() {
            scrollback_logical_lines.push(std::mem::take(&mut current_line));
        }

        // Re-wrap scrollback logical lines at new column width
        let mut new_scrollback: VecDeque<Vec<TerminalCell>> = VecDeque::new();
        let mut new_scrollback_wrapped: VecDeque<bool> = VecDeque::new();

        for logical_line in &scrollback_logical_lines {
            let line_len = logical_line
                .iter()
                .rposition(|c| c.c != ' ' && c.c != '\0')
                .map(|p| p + 1)
                .unwrap_or(0);

            if line_len == 0 {
                continue;
            }

            // Split logical line into chunks of new_cols
            let chunks = logical_line[..line_len]
                .chunks(new_cols)
                .collect::<Vec<_>>();
            let chunk_count = chunks.len();

            for (i, chunk) in chunks.iter().enumerate() {
                let mut row = vec![TerminalCell::default(); new_cols];
                for (j, cell) in chunk.iter().enumerate() {
                    if j < new_cols {
                        row[j] = cell.clone();
                    }
                }
                new_scrollback.push_back(row);
                // Mark as wrapped if not the last chunk
                new_scrollback_wrapped.push_back(i < chunk_count.saturating_sub(1));
            }
        }

        self.scrollback = new_scrollback;
        self.scrollback_wrapped = new_scrollback_wrapped;

        // NOTE: do NOT set self.cols here. It must stay at the OLD width so a
        // following resize_screen computes copy_cols = min(new, old) and safely
        // copies without indexing out of bounds. (Setting it here was the root of
        // the 0.14.4 alt-screen grid-corruption bug.)

        // Recalculate scrollback memory usage
        self.current_scrollback_bytes = self
            .scrollback
            .iter()
            .map(|row| Self::row_memory_usage(row))
            .sum();

        // Trim scrollback if needed (after reflow we might exceed limit)
        while self.current_scrollback_bytes > self.max_scrollback_bytes {
            if let Some(oldest) = self.scrollback.pop_front() {
                let oldest_bytes = Self::row_memory_usage(&oldest);
                self.current_scrollback_bytes -= oldest_bytes;
            }
            self.scrollback_wrapped.pop_front();
        }
    }
}
