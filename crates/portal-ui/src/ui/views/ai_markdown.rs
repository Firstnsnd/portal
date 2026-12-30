//! # Lightweight Markdown rendering for the AI chat drawer
//!
//! A zero-dependency block + inline renderer for the subset of Markdown an
//! assistant reply is allowed to use: `**bold**`, `*italic*`, `` `inline
//! code` ``, `[text](url)` links, unordered/ordered lists, block quotes, and
//! `---` horizontal rules. ATX headings (`#`) and tables are NOT part of the
//! contract — the system prompt forbids them, and this renderer degrades both
//! gracefully (headings → bold lines, table rows → pipe-free text). Math is
//! written as LaTeX (`$...$` inline, `$$...$$` display) and converted to
//! plain Unicode. Fenced code blocks are handed to a
//! caller-provided callback *in place* so runnable command cards appear exactly
//! where the prose put them, not collected at the bottom of the bubble.
//!
//! Rendering is immediate-mode: each block is broken into inline spans, and each
//! span is drawn with the appropriate [`egui::RichText`] styling. Links are
//! clickable (opens the URL via `egui::Context::open_url`); the link `path` is
//! duplicated verbatim (with URL-encoded chars decoded) so the copy target is
//! the human-readable URL, not raw Markdown.

use eframe::egui;
use std::ops::Range;
use std::sync::Arc;

use crate::ui::theme::ThemeColors;

// ─── Selection capture ──────────────────────────────────────────────────────
//
// egui's own label selection (`LabelSelectionState`) paints the highlight and
// serves Cmd+C, but it keeps the selected *text* private — there is no public
// API to read it, and it materializes the text only on an explicit copy event.
// That makes a right-click "copy selection" action impossible to serve from
// egui's state (by the time a context-menu button is clicked, egui has already
// deselected: a pointer press over a menu is a press over no label).
//
// `SelectionCapture` mirrors the selection with public inputs only: every
// selectable span registers a pre-measured galley (laid out exactly the way
// `Label` lays it out), and mouse press/drag positions are mapped to
// (span, character) pairs via `Galley::cursor_from_pos`. The extracted text is
// kept in a sticky snapshot that survives the context-menu interaction, so the
// menu can offer "copy selection" / "send to AI" on just the fragment.
//
// Known limitation: the drag endpoint is resolved against the spans visible in
// the *current* frame. If the user scrolls the message list mid-drag, the
// endpoint resolution degrades (egui's own highlight stays exact; Cmd+C remains
// the precise copy path in that corner).

/// Memory key for the per-viewport capture state.
fn capture_id() -> egui::Id {
    egui::Id::new("portal_ai_selection_capture")
}

/// One registered selectable span.
#[derive(Clone)]
struct SpanReg {
    /// Union of the rendered row rects, in screen coordinates.
    rect: egui::Rect,
    /// Galley laid out identically to the rendered `Label`, for
    /// `cursor_from_pos` character mapping.
    galley: Arc<egui::Galley>,
    /// Top-left of the galley in screen coordinates.
    galley_pos: egui::Pos2,
    text: String,
    /// Starts a new rendered block (paragraph / list item / code card) — such
    /// spans join the extracted text with a newline boundary.
    block_start: bool,
}

/// Mirrors egui's label selection with public inputs only, so the chat's
/// right-click menu can act on the selected fragment (see module docs).
#[derive(Clone, Default)]
pub struct SelectionCapture {
    /// Spans registered this frame, in render order.
    spans: Vec<SpanReg>,
    /// Bubble hit areas covering the index ranges of their spans, so a drag
    /// that starts on a bubble's *padding* (a short message has little else to
    /// grab) still anchors to that bubble's nearest character instead of
    /// falling through to the scroll area.
    bubbles: Vec<(egui::Rect, Range<usize>)>,
    /// Where the current selection started: `(span index, char index)`.
    anchor: Option<(usize, usize)>,
    /// Live drag endpoint while the primary button is down; frozen on release.
    current: Option<egui::Pos2>,
    /// Last non-empty extracted selection. Sticky by design: it must survive
    /// the pointer press on a context-menu item (which deselects egui's own
    /// state one frame before the click lands).
    snapshot: Option<String>,
    /// Span index where the currently open bubble's spans start.
    open_bubble_from: Option<usize>,
    /// A transcript context menu is open this frame. egui's context menus do
    /// NOT register in `Memory::popup` (they live in the menu `BarState`),
    /// so `any_popup_open()` cannot see them — the menus report themselves
    /// via [`Self::note_menu_open`] so `end_frame` can guard the menu-item
    /// press.
    menu_open: bool,
    /// Sticky "a menu gesture is in flight" latch, updated once per frame in
    /// [`Self::end_frame`]: true from the moment the secondary button goes
    /// down (the press that opens the transcript menu) until the gesture ends
    /// (menu closed and button up). Unlike [`Self::menu_open`] it is NOT
    /// cleared in `begin_frame` — spans render *before* the menu code runs in
    /// a frame, so they need the previous frame's verdict to know the frozen
    /// selection must be self-highlighted.
    menu_window: bool,
}

impl SelectionCapture {
    /// Mutate the per-viewport state in place under a single data-lock
    /// acquisition. Replaces the old load-clone/store cycle, which copied the
    /// whole registry (every span's galley Arc refcount + text String) once
    /// per registered span — O(n²) per frame on large transcripts and diffs
    /// (a 4 000-line diff viewer spent seconds per frame there).
    fn with_mut<R>(ctx: &egui::Context, f: impl FnOnce(&mut Self) -> R) -> R {
        ctx.data_mut(|d| f(d.get_temp_mut_or_insert_with(capture_id(), Default::default)))
    }

    /// Clear the per-frame registries. Called once per drawer render, before
    /// any span registers.
    pub fn begin_frame(ctx: &egui::Context) {
        Self::with_mut(ctx, |st| {
            st.spans.clear();
            st.bubbles.clear();
            st.open_bubble_from = None;
            st.menu_open = false;
        });
    }

    /// Report that a transcript context menu is open this frame. Called right
    /// after `Response::context_menu` returns (its state is current then): on
    /// a dismiss press the menu has already closed and must NOT be reported.
    pub fn note_menu_open(ctx: &egui::Context) {
        Self::with_mut(ctx, |st| st.menu_open = true);
    }

    /// Mark the start of a bubble's span range. Pair with [`Self::close_bubble`].
    pub fn open_bubble(ctx: &egui::Context) {
        Self::with_mut(ctx, |st| st.open_bubble_from = Some(st.spans.len()));
    }

    /// Close the bubble opened by [`Self::open_bubble`], covering `rect`.
    pub fn close_bubble(ctx: &egui::Context, rect: egui::Rect) {
        Self::with_mut(ctx, |st| {
            let from = st.open_bubble_from.take().unwrap_or(st.spans.len());
            st.bubbles.push((rect, from..st.spans.len()));
        });
    }

    /// Register a selectable span whose galley was laid out exactly the way the
    /// rendered `Label` lays it out (see `measured_galley_wrapped`). Returns
    /// the rects covered by the frozen selection within this span (empty
    /// unless the self-highlight window is active — see
    /// [`Self::frozen_highlight_rects`]); the caller paints them so the
    /// selected text stays visibly highlighted while egui's own highlight is
    /// deselected by the menu interaction.
    pub fn register_span(
        ctx: &egui::Context,
        galley: Arc<egui::Galley>,
        galley_pos: egui::Pos2,
        text: &str,
        block_start: bool,
    ) -> Vec<egui::Rect> {
        // Read the pointer state BEFORE taking the data lock: `ctx.input`
        // acquires the same write lock as `data_mut`, so nesting it inside
        // `with_mut` self-deadlocks (a probe caught exactly that here).
        let secondary_down = ctx.input(|i| i.pointer.button_down(egui::PointerButton::Secondary));
        Self::with_mut(ctx, |st| {
            let rect = egui::Rect::from_min_size(galley_pos, galley.size());
            st.spans.push(SpanReg {
                rect,
                galley,
                galley_pos,
                text: text.to_owned(),
                block_start,
            });
            st.frozen_highlight_rects(secondary_down, st.spans.len() - 1)
        })
    }

    /// Extracted selection text, if any (sticky across frames until a new
    /// selection begins, Escape, a press outside every bubble, or consumption).
    pub fn snapshot(ctx: &egui::Context) -> Option<String> {
        Self::with_mut(ctx, |st| st.snapshot.clone())
    }

    /// The menu acted on the snapshot — drop it so stale text can't resurface.
    pub fn consume(ctx: &egui::Context) {
        Self::with_mut(ctx, |st| {
            st.anchor = None;
            st.current = None;
            st.snapshot = None;
        });
    }

    /// Sub-rects of span `idx` covered by the *frozen* selection, when the
    /// frozen selection must be kept visibly highlighted.
    ///
    /// egui's own highlight cannot be relied on once the user right-clicks the
    /// selection: `LabelSelectionState` deselects on "a pointer press with no
    /// hovered selectable label", and while the menu floats over the
    /// transcript every press (including the menu item itself) is exactly
    /// that. The captured snapshot survives (sticky), but the blue highlight
    /// would vanish, leaving nothing to aim at. While the menu gesture is in
    /// flight ([`Self::menu_window`], or the secondary button is down on the
    /// press frame before any menu exists) the selected geometry is therefore
    /// recomputed from the frozen anchor/endpoints and returned for the
    /// caller to paint.
    fn frozen_highlight_rects(&self, secondary_down: bool, idx: usize) -> Vec<egui::Rect> {
        let menu_gesture = self.menu_window || self.menu_open || secondary_down;
        let (Some(anchor), Some(end)) = (self.anchor, self.current) else {
            return Vec::new();
        };
        if !menu_gesture {
            return Vec::new();
        }
        let Some(b) = self.resolve_endpoint(end) else {
            return Vec::new();
        };
        let (lo, hi) = if anchor <= b {
            (anchor, b)
        } else {
            (b, anchor)
        };
        if lo == hi {
            return Vec::new();
        }
        if idx < lo.0 || idx > hi.0 {
            return Vec::new();
        }
        let Some(s) = self.spans.get(idx) else {
            return Vec::new();
        };
        let chars: Vec<char> = s.text.chars().collect();
        let start = if idx == lo.0 {
            lo.1.min(chars.len())
        } else {
            0
        };
        let stop = if idx == hi.0 {
            hi.1.min(chars.len())
        } else {
            chars.len()
        };
        if start >= stop {
            return Vec::new();
        }
        span_selection_rects(&s.galley, s.galley_pos, start, stop)
    }

    /// End-of-frame pointer bookkeeping: restart capture on a *primary* press
    /// over a span/bubble, extend while dragging, and mirror egui's deselect
    /// rules (Escape, or a primary press over no bubble). While a popup or a
    /// transcript context menu is open the captured state is frozen entirely —
    /// presses are aimed at the menu, and the snapshot must survive until the
    /// menu acts on it.
    ///
    /// Only the primary button participates: a secondary press is the user
    /// opening the context menu, and the menu is not yet open on the very
    /// frame of that press (`any_popup_open` is still false), so treating it
    /// as a selection gesture used to re-anchor on the clicked span and wipe
    /// the just-dragged snapshot before the menu could read it.
    pub fn end_frame(ctx: &egui::Context) {
        // Pointer/key reads stay outside the data-lock closure: a nested
        // `ctx.memory` under `data_mut` would self-deadlock on the write lock.
        let (pressed, press_origin, primary_down, interact_pos, escape, secondary_down) = ctx
            .input(|i| {
                (
                    i.pointer.button_pressed(egui::PointerButton::Primary),
                    i.pointer.press_origin(),
                    i.pointer.primary_down(),
                    i.pointer.interact_pos(),
                    i.key_pressed(egui::Key::Escape),
                    i.pointer.button_down(egui::PointerButton::Secondary),
                )
            });
        let any_popup = ctx.memory(|m| m.any_popup_open());
        Self::with_mut(ctx, |st| {
            // Two popup systems: `Memory::popup` (any_popup_open) covers the
            // egui Popup API; the transcript's own right-click menus are
            // reported through `note_menu_open` (they never set Memory::popup).
            let popup_open = any_popup || st.menu_open;
            // The self-highlight window tracks the menu *gesture*, not the
            // menu itself: it opens when the secondary button goes down (the
            // press frame, before any menu exists) and stays open while the
            // menu is up, so the frozen selection stays visibly highlighted
            // throughout.
            st.menu_window = st.menu_open || secondary_down;

            if escape {
                st.anchor = None;
                st.current = None;
                st.snapshot = None;
                return;
            }

            if popup_open {
                // A context menu (or popup) is open: every press is aimed at
                // the menu, not at the transcript. Freeze the captured state —
                // a press on a menu item must not restart the capture, and
                // even tracking the pointer as a drag endpoint would recompose
                // the selection against the spans the floating menu happens to
                // overlap, corrupting the snapshot the menu is about to read.
                return;
            }

            if pressed {
                if let Some(p) = press_origin {
                    if let Some(anchor) = st.resolve_anchor(p) {
                        // A press over a span or a bubble starts a fresh capture
                        // (and invalidates any previous snapshot, like a click
                        // clearing a selection); anywhere else it deselects.
                        st.anchor = Some(anchor);
                        st.current = Some(p);
                        st.snapshot = None;
                    } else {
                        st.anchor = None;
                        st.current = None;
                        st.snapshot = None;
                    }
                }
            }

            if primary_down {
                if let Some(p) = interact_pos {
                    st.current = Some(p);
                }
            }

            if let (Some(anchor), Some(end)) = (st.anchor, st.current) {
                match st.compose(anchor, end) {
                    Some(text) if !text.trim().is_empty() => st.snapshot = Some(text),
                    _ => st.snapshot = None,
                }
            }
        });
    }

    /// Resolve a *press* position to a `(span, char)` anchor. Direct span hits
    /// win; a press on a bubble's padding anchors to that bubble's nearest
    /// character; a press over nothing resolves to `None`.
    fn resolve_anchor(&self, pos: egui::Pos2) -> Option<(usize, usize)> {
        for (i, s) in self.spans.iter().enumerate() {
            if s.rect.contains(pos) {
                return Some((i, char_at(s, pos)));
            }
        }
        for (rect, range) in &self.bubbles {
            if rect.contains(pos) {
                return nearest_in(self.spans.get(range.clone())?, pos)
                    .map(|(off, ch)| (range.start + off, ch));
            }
        }
        None
    }

    /// Resolve a live drag endpoint. Outside every bubble (dragging over the
    /// gaps between messages) it clamps to the vertically nearest span, so the
    /// selection keeps extending while the pointer travels.
    fn resolve_endpoint(&self, pos: egui::Pos2) -> Option<(usize, usize)> {
        for (i, s) in self.spans.iter().enumerate() {
            if s.rect.contains(pos) {
                return Some((i, char_at(s, pos)));
            }
        }
        let (off, ch) = nearest_in(&self.spans, pos)?;
        Some((off, ch))
    }

    /// Extract the text between the anchor and a live endpoint position.
    fn compose(&self, anchor: (usize, usize), end: egui::Pos2) -> Option<String> {
        let b = self.resolve_endpoint(end)?;
        let (lo, hi) = if anchor <= b {
            (anchor, b)
        } else {
            (b, anchor)
        };
        if lo == hi {
            return None; // a click without a drag selects nothing
        }
        let mut out = String::new();
        for i in lo.0..=hi.0 {
            let s = self.spans.get(i)?;
            let chars: Vec<char> = s.text.chars().collect();
            let start = if i == lo.0 { lo.1 } else { 0 };
            let end = if i == hi.0 { hi.1 } else { chars.len() };
            if !out.is_empty() && s.block_start {
                out.push('\n');
            }
            out.extend(&chars[start.min(chars.len())..end.min(chars.len())]);
        }
        Some(out)
    }
}

/// Character index within `span`'s text for a screen position (galley clamps
/// the position to the nearest row/character).
fn char_at(span: &SpanReg, pos: egui::Pos2) -> usize {
    span.galley
        .cursor_from_pos(pos - span.galley_pos)
        .ccursor
        .index
}

/// Vertically nearest span: `(offset, char index)` — the galley maps the
/// position onto its closest row, so points in the gaps between messages keep
/// the selection moving.
fn nearest_in(spans: &[SpanReg], pos: egui::Pos2) -> Option<(usize, usize)> {
    let (i, s) = spans.iter().enumerate().min_by(|(_, a), (_, b)| {
        let da = (a.rect.center().y - pos.y).abs();
        let db = (b.rect.center().y - pos.y).abs();
        da.total_cmp(&db)
    })?;
    Some((i, char_at(s, pos)))
}

/// Alpha for the self-painted frozen-selection wash (see
/// [`SelectionCapture::frozen_highlight_rects`]).
pub const FROZEN_SELECTION_ALPHA: u8 = 100;

/// The color [`paint_frozen_selection`] draws with: the theme's native
/// selection fill at [`FROZEN_SELECTION_ALPHA`]. Exposed so tests can match
/// the painted shapes exactly.
pub fn frozen_selection_color(ui: &egui::Ui) -> egui::Color32 {
    let bg = ui.visuals().selection.bg_fill;
    egui::Color32::from_rgba_unmultiplied(bg.r(), bg.g(), bg.b(), FROZEN_SELECTION_ALPHA)
}

/// Paint the frozen-selection rects returned by [`SelectionCapture::register_span`].
/// egui's own highlight is painted behind the glyphs inside the galley mesh;
/// this overlay goes over the text, so it must stay translucent.
pub fn paint_frozen_selection(ui: &egui::Ui, rects: &[egui::Rect]) {
    if rects.is_empty() {
        return;
    }
    let color = frozen_selection_color(ui);
    for rect in rects {
        ui.painter().rect_filled(*rect, 0.0, color);
    }
}

/// Row-exact rects covering chars `start..end` of `galley`, offset into screen
/// space by `galley_pos` — the same per-row geometry egui's own selection
/// paints (caret-edge to caret-edge on the first/last row, full row between).
fn span_selection_rects(
    galley: &egui::Galley,
    galley_pos: egui::Pos2,
    start: usize,
    end: usize,
) -> Vec<egui::Rect> {
    if start >= end || galley.rows.is_empty() {
        return Vec::new();
    }
    let start_c = galley.from_ccursor(egui::text::CCursor::new(start));
    let end_c = galley.from_ccursor(egui::text::CCursor::new(end));
    let first_row = start_c.rcursor.row;
    let last_row = end_c.rcursor.row;
    let mut out = Vec::new();
    for row_idx in first_row..=last_row.min(galley.rows.len() - 1) {
        let Some(row) = galley.rows.get(row_idx) else {
            continue;
        };
        if row.glyphs.is_empty() {
            continue;
        }
        let x0 = if row_idx == first_row {
            galley
                .pos_from_ccursor(egui::text::CCursor::new(start))
                .left()
        } else {
            row.rect.left()
        };
        let x1 = if row_idx == last_row {
            galley
                .pos_from_ccursor(egui::text::CCursor::new(end))
                .left()
        } else {
            row.rect.right()
        };
        let rect = egui::Rect::from_min_max(
            galley_pos + egui::vec2(x0, row.rect.top()),
            galley_pos + egui::vec2(x1.max(x0), row.rect.bottom()),
        );
        if rect.is_positive() {
            out.push(rect);
        }
    }
    out
}

/// An inline span: a run of text with a uniform style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Style {
    Plain,
    Bold,
    Italic,
    Code,
    Link,
    /// LaTeX math already converted to Unicode by [`latex_to_unicode`].
    Math,
}

struct Span {
    style: Style,
    text: String,
    /// For `Link`: the destination URL.
    href: Option<String>,
}

/// A single ordered unit in a Markdown document: either prose text or a fenced
/// code block. The order matters — a code block stays exactly where it appeared
/// in the source, so "foo\n```sh\nls\n```\nbar" yields `Text(foo), Code(ls),
/// Text(bar)`, not `Text(foo), Text(bar), Code(ls)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MarkdownBlock {
    Text(Arc<str>),
    Code(Arc<str>),
}

/// Split Markdown source into an ordered list of [`MarkdownBlock`]s, separating
/// fenced code blocks from prose while preserving their relative positions.
/// Fences are `` ``` `` (a leading triple backtick, optionally a language tag);
/// blocks without a closing fence are dropped (matching how prose Markdown
/// treats an unterminated fence).
fn split_blocks(text: &str) -> Vec<MarkdownBlock> {
    let mut blocks = Vec::new();
    let mut prose = String::new();
    let mut in_fence = false;
    let mut code = String::new();

    let flush_prose = |blocks: &mut Vec<MarkdownBlock>, prose: &mut String| {
        let trimmed = prose.trim_end();
        if !trimmed.is_empty() {
            blocks.push(MarkdownBlock::Text(Arc::from(trimmed)));
        }
        prose.clear();
    };

    for line in text.lines() {
        if is_fence_line(line) {
            if in_fence {
                // Closing fence.
                in_fence = false;
                let trimmed = code.trim_end();
                if !trimmed.is_empty() {
                    blocks.push(MarkdownBlock::Code(Arc::from(trimmed)));
                }
                code.clear();
            } else {
                // Opening fence — flush any pending prose first.
                in_fence = true;
                flush_prose(&mut blocks, &mut prose);
                code.clear();
            }
            continue;
        }
        if in_fence {
            code.push_str(line);
            code.push('\n');
        } else {
            prose.push_str(line);
            prose.push('\n');
        }
    }
    // Trailing prose (an unterminated trailing code block is intentionally
    // dropped, matching the closing-fence requirement).
    flush_prose(&mut blocks, &mut prose);
    blocks
}

/// True when a line is a Markdown fence: a leading `` ``` `` (optionally
/// followed by an info string like `sh` or `rust`), possibly indented.
fn is_fence_line(line: &str) -> bool {
    line.trim_start().starts_with("```")
}

/// Cheap multiply-xor hash of `text`, used as the cache key for per-message
/// AI-drawer artifacts (block split, bubble widths, sent galleys). Assistant
/// replies are stable across frames while streaming is idle, so the hash alone
/// identifies content; a font change is handled separately by callers that
/// care (egui invalidates its own galley cache, and width caches carry a font
/// epoch).
pub(crate) fn content_hash(text: &str) -> u64 {
    let mut hash: u64 = 0x9E37_79B9_7F4A_7C15;
    for b in text.as_bytes() {
        hash = (hash.rotate_left(5) ^ u64::from(*b)).wrapping_mul(0x517C_C1B7_2722_0A17);
    }
    hash ^ (text.len() as u64)
}

/// [`split_blocks`] with a per-message cache: an assistant reply is re-rendered
/// every frame the drawer is open, but its text only changes while streaming.
/// Splitting (scan + trim + allocate one `Arc<str>` per block) is redone only
/// when the content hash changes; every other frame clones one `Arc` handle.
///
/// Stored in egui temp data, so entries live as long as the context and are
/// pruned by egui's own temp-data GC.
pub(crate) fn cached_blocks(ctx: &egui::Context, text: &str) -> Arc<Vec<MarkdownBlock>> {
    let id = egui::Id::new(("ai_markdown_blocks", content_hash(text)));
    ctx.data_mut(|d| {
        if let Some(cached) = d.get_temp::<Arc<Vec<MarkdownBlock>>>(id) {
            return cached;
        }
        let blocks = Arc::new(split_blocks(text));
        d.insert_temp(id, Arc::clone(&blocks));
        blocks
    })
}

/// Render one message body as styled Markdown.
///
/// `max_width` is the inner width available to the bubble content; text wraps
/// within it. `base_size` is the point size of plain body text.
///
/// Fenced code blocks are handed to `code_block` (a runnable command card) at
/// their *original* position in the prose, so a reply like "run this\n```sh\n…
/// ```\nthen check" renders the command between the two paragraphs instead of
/// collecting it at the bottom of the bubble.
///
/// `context_menu` is attached to every selectable span so a right-click over
/// prose text offers the bubble's actions (copy / add-to-composer) — the
/// labels sit above the bubble frame in the hit test, so the frame alone
/// would only ever see right-clicks on the bubble's margins.
pub fn render_markdown(
    ui: &mut egui::Ui,
    text: &str,
    theme: &ThemeColors,
    base_size: f32,
    max_width: f32,
    mut code_block: impl FnMut(&mut egui::Ui, &str),
    mut context_menu: impl FnMut(&mut egui::Ui),
) {
    for block in cached_blocks(ui.ctx(), text).iter() {
        match block {
            MarkdownBlock::Text(s) => {
                // Line-level Markdown only ever saw the FIRST line of a
                // multi-line prose block (headings/lists mid-reply rendered
                // as raw text), so every line goes through the parser now.
                // A bare `$$` line toggles a display-math section whose
                // lines are collected and rendered as one formula.
                let mut in_display = false;
                let mut display_buf = String::new();
                let mut prev_kind = LineKind::Blank;
                for line in s.split('\n') {
                    let trimmed = line.trim();
                    if in_display {
                        if trimmed == "$$" {
                            in_display = false;
                            render_display_math(
                                ui,
                                &display_buf,
                                theme,
                                base_size,
                                max_width,
                                &mut context_menu,
                            );
                            display_buf.clear();
                        } else {
                            display_buf.push_str(trimmed);
                            display_buf.push(' ');
                        }
                        continue;
                    }
                    if trimmed == "$$" {
                        in_display = true;
                        display_buf.clear();
                        continue;
                    }
                    // Tables are deliberately unsupported (the prompt forbids
                    // them): alignment rules are dropped, data rows degrade to
                    // pipe-free "a · b" text so no raw `|` markup shows.
                    if looks_like_table_row(trimmed) {
                        if is_table_separator_row(trimmed) {
                            continue;
                        }
                        if !matches!(prev_kind, LineKind::Blank) {
                            ui.add_space(2.0);
                        }
                        ui.set_max_width(max_width);
                        render_inline(
                            ui,
                            &table_row_text(trimmed),
                            theme,
                            base_size,
                            false,
                            max_width,
                            &mut context_menu,
                        );
                        prev_kind = LineKind::Other;
                        continue;
                    }
                    if trimmed.is_empty() {
                        prev_kind = LineKind::Blank;
                        ui.add_space(4.0);
                        continue;
                    }
                    let kind = classify_line(trimmed);
                    // List items stay tight against each other; everything
                    // else gets a small paragraph gap (blank lines already
                    // spaced themselves).
                    let tight = prev_kind == LineKind::ListItem && kind == LineKind::ListItem;
                    if prev_kind != LineKind::Blank && !tight {
                        ui.add_space(2.0);
                    }
                    render_block(ui, trimmed, theme, base_size, max_width, &mut context_menu);
                    prev_kind = kind;
                }
                if in_display && !display_buf.trim().is_empty() {
                    render_display_math(
                        ui,
                        &display_buf,
                        theme,
                        base_size,
                        max_width,
                        &mut context_menu,
                    );
                }
            }
            MarkdownBlock::Code(c) => {
                ui.add_space(4.0);
                code_block(ui, c);
                ui.add_space(4.0);
            }
        }
    }
}

/// What a single prose line is, for spacing decisions (list items stay tight).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineKind {
    Blank,
    ListItem,
    Other,
}

fn classify_line(trimmed: &str) -> LineKind {
    let is_unordered = ["- ", "* ", "+ "].iter().any(|m| trimmed.starts_with(m));
    if is_unordered || parse_ordered(trimmed).is_some() {
        LineKind::ListItem
    } else {
        LineKind::Other
    }
}

/// Render an accumulated display-math section as one formula line.
fn render_display_math(
    ui: &mut egui::Ui,
    latex: &str,
    theme: &ThemeColors,
    base_size: f32,
    max_width: f32,
    context_menu: &mut dyn FnMut(&mut egui::Ui),
) {
    let converted = latex_to_unicode(latex.trim());
    ui.set_max_width(max_width);
    let rt = egui::RichText::new(converted.clone())
        .monospace()
        .size(base_size)
        .color(theme.fg_primary);
    // Selection capture: measure the galley the way `Label` will on this
    // (non-wrapping) layout, then register it. Rendered label stays unchanged.
    let resp = ui.add(egui::Label::new(rt.clone()));
    {
        let mut job = egui::WidgetText::from(rt).into_layout_job(
            ui.style(),
            egui::FontSelection::Default,
            ui.text_valign(),
        );
        job.wrap.max_width = max_width;
        job.halign = ui.layout().horizontal_placement();
        job.justify = ui.layout().horizontal_justify();
        let galley = ui.fonts(|f| f.layout_job(job));
        let frozen = SelectionCapture::register_span(
            ui.ctx(),
            galley,
            resp.rect.left_top(),
            &converted,
            true,
        );
        paint_frozen_selection(ui, &frozen);
    }
    resp.context_menu(|ui| context_menu(ui));
    // A press on a menu item must not wipe the selection snapshot: report
    // the open menu (after the call — a dismiss press has already closed it
    // at this point, and that press SHOULD clear).
    if resp.context_menu_opened() {
        SelectionCapture::note_menu_open(ui.ctx());
    }
}

fn render_block(
    ui: &mut egui::Ui,
    line: &str,
    theme: &ThemeColors,
    base_size: f32,
    max_width: f32,
    context_menu: &mut dyn FnMut(&mut egui::Ui),
) {
    let trimmed = line.trim_end();

    // Horizontal rule.
    let rule_chars = trimmed.trim();
    if !rule_chars.is_empty()
        && rule_chars.chars().all(|c| c == '-' || c == '_' || c == '*')
        && rule_chars.len() >= 3
    {
        ui.add_space(2.0);
        ui.separator();
        ui.add_space(2.0);
        return;
    }

    // ATX headings are banned for assistant replies (the system prompt
    // forbids them). If one still arrives, degrade to a bold body-size line
    // rather than showing raw `#` markup.
    if let Some((_, rest)) = parse_heading(trimmed) {
        ui.set_max_width(max_width);
        render_inline(ui, rest, theme, base_size, true, max_width, context_menu);
        return;
    }

    // Block quote: a leading `>`.
    if let Some(rest) = trimmed.strip_prefix('>') {
        let quote = rest.trim_start_matches(' ').trim_start();
        ui.set_max_width(max_width - 8.0);
        egui::Frame::none()
            .inner_margin(egui::Margin {
                left: 8.0,
                right: 0.0,
                top: 0.0,
                bottom: 0.0,
            })
            .show(ui, |ui| {
                // Accent left bar.
                let (rect, _) = ui.allocate_exact_size(egui::vec2(2.0, 12.0), egui::Sense::hover());
                ui.painter().rect_filled(rect, 2.0, theme.divider);
                ui.horizontal(|ui| {
                    render_inline(
                        ui,
                        quote,
                        theme,
                        base_size,
                        false,
                        max_width - 12.0,
                        context_menu,
                    );
                });
            });
        return;
    }

    // Unordered list item: `- `, `* `, or `+ `.
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = trimmed.strip_prefix(marker) {
            render_list_item(
                ui,
                "\u{2022}",
                rest.trim_start(),
                theme,
                base_size,
                max_width,
                context_menu,
            );
            return;
        }
    }
    // Ordered list item: `1. `, `2. `, …
    if let Some(rest) = parse_ordered(trimmed) {
        let (num, body) = rest;
        render_list_item(
            ui,
            &format!("{num}."),
            body,
            theme,
            base_size,
            max_width,
            context_menu,
        );
        return;
    }

    // Plain paragraph.
    ui.set_max_width(max_width);
    render_inline(
        ui,
        trimmed,
        theme,
        base_size,
        false,
        max_width,
        context_menu,
    );
}

/// Parse a leading `1.`/`12.` ordered-list marker; returns `(number, rest)`.
fn parse_ordered(line: &str) -> Option<(u32, &str)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i >= bytes.len() {
        return None;
    }
    if bytes[i] == b'.' {
        let num: u32 = line[..i].parse().ok()?;
        let rest = line[i + 1..].trim_start();
        Some((num, rest))
    } else {
        None
    }
}

fn parse_heading(line: &str) -> Option<(u32, &str)> {
    let hashes = line.chars().take_while(|&c| c == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let after = &line[hashes..];
    if !after.starts_with(' ') && !after.is_empty() {
        return None;
    }
    Some((hashes as u32, after.trim_start()))
}

fn render_list_item(
    ui: &mut egui::Ui,
    marker: &str,
    body: &str,
    theme: &ThemeColors,
    base_size: f32,
    max_width: f32,
    context_menu: &mut dyn FnMut(&mut egui::Ui),
) {
    ui.set_max_width(max_width);
    ui.horizontal_top(|ui| {
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new(marker)
                .color(theme.fg_dim)
                .size(base_size),
        );
        ui.add_space(4.0);
        render_inline(
            ui,
            body,
            theme,
            base_size,
            false,
            max_width - 18.0,
            context_menu,
        );
    });
}

/// Render one line's inline content, splitting on `**`, `` ` ``, `*`, and links.
fn render_inline(
    ui: &mut egui::Ui,
    text: &str,
    theme: &ThemeColors,
    size: f32,
    strong: bool,
    max_width: f32,
    context_menu: &mut dyn FnMut(&mut egui::Ui),
) {
    let spans = parse_spans(text);
    ui.set_max_width(max_width);
    let first_span = !spans.is_empty();
    ui.horizontal_wrapped(|ui| {
        for (n, span) in spans.iter().enumerate() {
            let mut rt = egui::RichText::new(&span.text)
                .size(size)
                .color(theme.fg_primary);
            match span.style {
                Style::Bold => {
                    rt = rt.strong();
                }
                Style::Italic => {
                    rt = rt.italics();
                }
                Style::Code => {
                    // Inline code keeps the SAME point size as surrounding prose
                    // (only the font family changes to monospace) so all spans in
                    // a wrapped line share one line height and stay baseline-
                    // aligned. Tinting the glyphs + background marks it as code
                    // without disturbing the layout.
                    rt = rt
                        .monospace()
                        .color(theme.accent)
                        .background_color(theme.input_bg);
                }
                Style::Link => {
                    rt = rt.color(theme.accent).underline();
                }
                Style::Math => {
                    // Monospace sets formulas apart from prose; the glyphs are
                    // plain Unicode so no KaTeX font is needed.
                    rt = rt.monospace();
                }
                Style::Plain => {}
            }
            if strong && span.style != Style::Code {
                rt = rt.strong();
            }

            // For selection capture: measure a galley laid out exactly the way
            // `Label` will lay out this text on the wrapping-horizontal layout
            // (leading space after the previous widget, wrap at the remaining
            // row width), so pointer positions map back to characters. The
            // widget itself still renders from the `RichText` unchanged.
            {
                let mut job = egui::WidgetText::from(rt.clone()).into_layout_job(
                    ui.style(),
                    egui::FontSelection::Default,
                    ui.text_valign(),
                );
                let available_width = ui.available_width();
                if ui.layout().main_dir() == egui::Direction::LeftToRight
                    && ui.layout().main_wrap()
                    && available_width.is_finite()
                {
                    job.wrap.max_width = available_width;
                    job.first_row_min_height = ui.cursor().height();
                    job.halign = egui::Align::Min;
                    job.justify = false;
                    if let Some(first_section) = job.sections.first_mut() {
                        first_section.leading_space =
                            available_width - ui.available_size_before_wrap().x;
                    }
                    let galley = ui.fonts(|f| f.layout_job(job));
                    let galley_pos = egui::pos2(ui.max_rect().left(), ui.cursor().top());
                    let frozen = SelectionCapture::register_span(
                        ui.ctx(),
                        galley,
                        galley_pos,
                        &span.text,
                        first_span && n == 0,
                    );
                    // Painted before the `Label` below is added, so the wash
                    // sits behind this span's glyphs.
                    paint_frozen_selection(ui, &frozen);
                }
            }

            if let Some(href) = &span.href {
                // Keep the selectable sense (click AND drag): overriding it with
                // `Sense::click()` used to kill drag-selection across the link,
                // so selecting text that includes a link silently failed.
                // `selectable(true)` already senses clicks, so `clicked()` works.
                let resp = ui
                    .add(egui::Label::new(rt).selectable(true))
                    .on_hover_text(href);
                if resp.clicked() {
                    ui.ctx().open_url(egui::OpenUrl::same_tab(href));
                }
                resp.context_menu(|ui| context_menu(ui));
                if resp.context_menu_opened() {
                    SelectionCapture::note_menu_open(ui.ctx());
                }
            } else {
                let resp = ui.add(egui::Label::new(rt).selectable(true));
                resp.context_menu(|ui| context_menu(ui));
                if resp.context_menu_opened() {
                    SelectionCapture::note_menu_open(ui.ctx());
                }
            }
        }
    });
}

/// Split a line of Markdown into styled spans, resolving the three inline
/// markers: `**bold**`, `` `code` ``, `*italic*`, and `[text](url)`.
fn parse_spans(text: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut buf = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;

    let flush = |buf: &mut String, spans: &mut Vec<Span>| {
        if !buf.is_empty() {
            spans.push(Span {
                style: Style::Plain,
                text: std::mem::take(buf),
                href: None,
            });
        }
    };

    while i < chars.len() {
        let c = chars[i];

        // Bold `**...**`
        if c == '*' && i + 1 < chars.len() && chars[i + 1] == '*' {
            flush(&mut buf, &mut spans);
            i += 2;
            let mut inner = String::new();
            while i < chars.len()
                && !(chars[i] == '*' && i + 1 < chars.len() && chars[i + 1] == '*')
            {
                inner.push(chars[i]);
                i += 1;
            }
            if i < chars.len() {
                i += 2; // consume closing `**`
                spans.push(Span {
                    style: Style::Bold,
                    text: inner,
                    href: None,
                });
            } else {
                // Unterminated: fall back to literal.
                spans.push(Span {
                    style: Style::Plain,
                    text: format!("**{inner}"),
                    href: None,
                });
            }
            continue;
        }

        // Inline code `` `...` ``
        if c == '`' {
            flush(&mut buf, &mut spans);
            i += 1;
            let mut inner = String::new();
            while i < chars.len() && chars[i] != '`' {
                inner.push(chars[i]);
                i += 1;
            }
            if i < chars.len() {
                i += 1; // consume closing backtick
                spans.push(Span {
                    style: Style::Code,
                    text: inner,
                    href: None,
                });
            } else {
                spans.push(Span {
                    style: Style::Plain,
                    text: format!("`{inner}"),
                    href: None,
                });
            }
            continue;
        }

        // Italic `*...*`
        if c == '*' {
            flush(&mut buf, &mut spans);
            i += 1;
            let mut inner = String::new();
            while i < chars.len() && chars[i] != '*' {
                inner.push(chars[i]);
                i += 1;
            }
            if i < chars.len() {
                i += 1;
                spans.push(Span {
                    style: Style::Italic,
                    text: inner,
                    href: None,
                });
            } else {
                spans.push(Span {
                    style: Style::Plain,
                    text: format!("*{inner}"),
                    href: None,
                });
            }
            continue;
        }

        // Math `$...$` and single-line `$$...$$` → converted Unicode. On a
        // failed match (currency, unbalanced) only ONE `$` is emitted so the
        // next `$` gets its own chance as an opener.
        if c == '$' {
            let display = i + 1 < chars.len() && chars[i + 1] == '$';
            let mut j = i + if display { 2 } else { 1 };
            let mut inner = String::new();
            while j < chars.len() {
                if chars[j] == '$' && (!display || (j + 1 < chars.len() && chars[j + 1] == '$')) {
                    break;
                }
                inner.push(chars[j]);
                j += 1;
            }
            if j < chars.len() && is_mathish(&inner) {
                flush(&mut buf, &mut spans);
                spans.push(Span {
                    style: Style::Math,
                    text: latex_to_unicode(&inner),
                    href: None,
                });
                i = if display { j + 2 } else { j + 1 };
            } else {
                buf.push('$');
                i += 1;
            }
            continue;
        }

        // Link `[text](url)` — only when it starts a fresh token.
        if c == '[' {
            if let Some(rest) = text[i..].strip_prefix('[') {
                if let Some(close) = rest.find(']') {
                    let label = &rest[..close];
                    let after = &rest[close + 1..];
                    if let Some(url) = after
                        .strip_prefix('(')
                        .and_then(|s| s.find(')').map(|p| &s[..p]))
                    {
                        flush(&mut buf, &mut spans);
                        spans.push(Span {
                            style: Style::Link,
                            text: label.to_string(),
                            href: Some(url.to_string()),
                        });
                        // Advance past `[label](url)`.
                        i += close + 2 + url.len() + 1;
                        continue;
                    }
                }
            }
        }

        buf.push(c);
        i += 1;
    }
    flush(&mut buf, &mut spans);
    spans
}

/// Heuristic: does the text between `$` delimiters look like math rather than
/// currency or prose? "$5 and $10" must stay literal. Requires non-space right
/// inside BOTH delimiters, plus an explicit LaTeX signal (backslash / `^` / `_`
/// / braces), or a compact token containing a letter, or a spaced expression
/// with a real operator.
fn is_mathish(content: &str) -> bool {
    if content.is_empty()
        || content.starts_with(char::is_whitespace)
        || content.ends_with(char::is_whitespace)
    {
        return false;
    }
    if content.contains(['\\', '^', '_', '{', '}']) {
        return true;
    }
    let has_alpha = content.chars().any(char::is_alphabetic);
    if !content.contains(char::is_whitespace) {
        // Compact token: $x$, $n+1$, $dx$ — but not $5-$ or $3.50$.
        return has_alpha
            && !content
                .chars()
                .all(|c| c.is_ascii_digit() || "+-.,()".contains(c));
    }
    // Spaced math like `$a + b$` / `$2 + 2 = 4$` needs a real operator.
    content.contains(['=', '+', '<', '>'])
        && (has_alpha || content.chars().any(|c| c.is_ascii_digit()))
}

/// Convert a LaTeX math fragment to a plain-Unicode approximation: Greek
/// letters, operators/arrows/relations, `\frac`, `\sqrt`, super/subscripts and
/// common text commands. Anything unrecognized degrades to a readable literal
/// (the bare word, or `^{…}` with the marker kept) rather than hiding content.
/// Good enough for chat prose — a rendering nicety, not a TeX engine.
fn latex_to_unicode(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' {
            if let Some(&n) = chars.get(i + 1) {
                if !n.is_ascii_alphabetic() {
                    // Escaped literals (`\%`, `\$`, …) and spacing macros.
                    match n {
                        ',' | ';' | ':' | ' ' => out.push(' '),
                        '!' => {}
                        '\\' => out.push_str(" | "),
                        _ => out.push(n),
                    }
                    i += 2;
                    continue;
                }
            }
            let start = i + 1;
            let mut end = start;
            while end < chars.len() && chars[end].is_ascii_alphabetic() {
                end += 1;
            }
            let cmd: String = chars[start..end].iter().collect();
            i = end;
            match cmd.as_str() {
                "frac" => {
                    let (a, ni) = read_group(&chars, i);
                    let (b, ni) = read_group(&chars, ni);
                    i = ni;
                    out.push_str(&frac_str(&latex_to_unicode(&a), &latex_to_unicode(&b)));
                }
                "sqrt" => {
                    let mut ni = i;
                    if chars.get(ni) == Some(&'[') {
                        // Optional root degree: \sqrt[3]{x} → ³√(x)
                        let mut j = ni + 1;
                        let mut deg = String::new();
                        while j < chars.len() && chars[j] != ']' {
                            deg.push(chars[j]);
                            j += 1;
                        }
                        ni = (j + 1).min(chars.len());
                        if let Some(s) = to_superscript(&latex_to_unicode(&deg)) {
                            out.push_str(&s);
                        }
                    }
                    let (g, gi) = read_group(&chars, ni);
                    i = gi;
                    out.push_str("√(");
                    out.push_str(&latex_to_unicode(&g));
                    out.push(')');
                }
                "text" | "mathrm" | "operatorname" | "textbf" | "mathit" => {
                    let (g, gi) = read_group(&chars, i);
                    i = gi;
                    out.push_str(&g);
                }
                "mathbb" => {
                    let (g, gi) = read_group(&chars, i);
                    i = gi;
                    out.push_str(&double_struck(&g));
                }
                "begin" | "end" => {
                    // Environment tag: drop the tag, keep converting the rest.
                    let (_g, gi) = read_group(&chars, i);
                    i = gi;
                }
                "left" | "right" => {
                    // Big-delimiter prefix: keep the delimiter itself.
                    if let Some(&d) = chars.get(i) {
                        if d != '.' && !d.is_ascii_alphabetic() {
                            out.push(d);
                            i += 1;
                        }
                    }
                }
                _ => {
                    if let Some(sym) = lookup_symbol(&cmd) {
                        out.push_str(sym);
                    } else {
                        // Unknown command: keep the word (readable degradation).
                        out.push_str(&cmd);
                    }
                }
            }
            continue;
        }
        if c == '^' || c == '_' {
            let mut ni = i + 1;
            let raw: String = if chars.get(ni) == Some(&'{') {
                let (g, gi) = read_group(&chars, ni);
                ni = gi;
                g
            } else if chars.get(ni) == Some(&'\\') {
                // Script of a command: ^\infty — the command (with its
                // backslash, so it converts to a symbol) is the argument.
                let start = ni + 1;
                let mut end = start;
                while end < chars.len() && chars[end].is_ascii_alphabetic() {
                    end += 1;
                }
                ni = end;
                format!("\\{}", chars[start..end].iter().collect::<String>())
            } else {
                let (g, gi) = read_group(&chars, ni);
                ni = gi;
                g
            };
            i = ni;
            let converted = latex_to_unicode(&raw);
            let mapped = if c == '^' {
                to_superscript(&converted)
            } else {
                to_subscript(&converted)
            };
            match mapped {
                Some(s) => out.push_str(&s),
                None => {
                    out.push(c);
                    out.push_str(&converted);
                }
            }
            continue;
        }
        if c == '{' || c == '}' {
            // Bare grouping braces carry no meaning in plain text.
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// LaTeX command → Unicode symbol table (linear scan; called per token only).
const LATEX_SYMBOLS: &[(&str, &str)] = &[
    // Greek
    ("alpha", "α"),
    ("beta", "β"),
    ("gamma", "γ"),
    ("delta", "δ"),
    ("epsilon", "ε"),
    ("varepsilon", "ε"),
    ("zeta", "ζ"),
    ("eta", "η"),
    ("theta", "θ"),
    ("vartheta", "ϑ"),
    ("iota", "ι"),
    ("kappa", "κ"),
    ("lambda", "λ"),
    ("mu", "μ"),
    ("nu", "ν"),
    ("xi", "ξ"),
    ("pi", "π"),
    ("rho", "ρ"),
    ("sigma", "σ"),
    ("tau", "τ"),
    ("upsilon", "υ"),
    ("phi", "φ"),
    ("varphi", "ϕ"),
    ("chi", "χ"),
    ("psi", "ψ"),
    ("omega", "ω"),
    ("Gamma", "Γ"),
    ("Delta", "Δ"),
    ("Theta", "Θ"),
    ("Lambda", "Λ"),
    ("Xi", "Ξ"),
    ("Pi", "Π"),
    ("Sigma", "Σ"),
    ("Phi", "Φ"),
    ("Psi", "Ψ"),
    ("Omega", "Ω"),
    // Operators
    ("times", "×"),
    ("div", "÷"),
    ("pm", "±"),
    ("mp", "∓"),
    ("cdot", "·"),
    ("ast", "∗"),
    ("star", "⋆"),
    ("circ", "∘"),
    ("bullet", "•"),
    ("oplus", "⊕"),
    ("otimes", "⊗"),
    ("perp", "⊥"),
    ("parallel", "∥"),
    ("angle", "∠"),
    ("degree", "°"),
    // Relations
    ("leq", "≤"),
    ("le", "≤"),
    ("geq", "≥"),
    ("ge", "≥"),
    ("neq", "≠"),
    ("ne", "≠"),
    ("approx", "≈"),
    ("equiv", "≡"),
    ("sim", "∼"),
    ("simeq", "≃"),
    ("cong", "≅"),
    ("propto", "∝"),
    // Arrows
    ("to", "→"),
    ("rightarrow", "→"),
    ("leftarrow", "←"),
    ("gets", "←"),
    ("leftrightarrow", "↔"),
    ("Rightarrow", "⇒"),
    ("Leftarrow", "⇐"),
    ("Leftrightarrow", "⇔"),
    ("uparrow", "↑"),
    ("downarrow", "↓"),
    ("mapsto", "↦"),
    // Sets & logic
    ("in", "∈"),
    ("notin", "∉"),
    ("ni", "∋"),
    ("subset", "⊂"),
    ("subseteq", "⊆"),
    ("supset", "⊃"),
    ("supseteq", "⊇"),
    ("cup", "∪"),
    ("cap", "∩"),
    ("emptyset", "∅"),
    ("varnothing", "∅"),
    ("forall", "∀"),
    ("exists", "∃"),
    ("nexists", "∄"),
    ("neg", "¬"),
    ("lnot", "¬"),
    ("land", "∧"),
    ("wedge", "∧"),
    ("lor", "∨"),
    ("vee", "∨"),
    ("therefore", "∴"),
    ("because", "∵"),
    // Calculus & misc
    ("infty", "∞"),
    ("partial", "∂"),
    ("nabla", "∇"),
    ("hbar", "ℏ"),
    ("ell", "ℓ"),
    ("aleph", "ℵ"),
    ("sum", "∑"),
    ("prod", "∏"),
    ("coprod", "∐"),
    ("int", "∫"),
    ("iint", "∬"),
    ("iiint", "∭"),
    ("oint", "∮"),
    ("prime", "′"),
    ("dagger", "†"),
    ("ddagger", "‡"),
    ("checkmark", "✓"),
    ("ldots", "…"),
    ("cdots", "…"),
    ("dots", "…"),
    ("vdots", "⋮"),
    ("quad", " "),
    ("qquad", " "),
    // Multi-letter operators (rendered as plain words)
    ("lim", "lim"),
    ("log", "log"),
    ("ln", "ln"),
    ("exp", "exp"),
    ("sin", "sin"),
    ("cos", "cos"),
    ("tan", "tan"),
    ("cot", "cot"),
    ("sec", "sec"),
    ("csc", "csc"),
    ("arcsin", "arcsin"),
    ("arccos", "arccos"),
    ("arctan", "arctan"),
    ("min", "min"),
    ("max", "max"),
    ("gcd", "gcd"),
    ("det", "det"),
    ("deg", "deg"),
];

fn lookup_symbol(cmd: &str) -> Option<&'static str> {
    LATEX_SYMBOLS
        .iter()
        .find(|(name, _)| *name == cmd)
        .map(|(_, sym)| *sym)
}

/// Read the argument at `i`: a braced group (nesting-aware) or a single char.
/// Returns `(content, index_after)`; at end of input returns an empty group.
fn read_group(chars: &[char], i: usize) -> (String, usize) {
    if i >= chars.len() {
        return (String::new(), i);
    }
    if chars[i] != '{' {
        return (chars[i].to_string(), i + 1);
    }
    let mut depth = 0usize;
    let mut inner = String::new();
    let mut j = i;
    while j < chars.len() {
        let c = chars[j];
        if c == '{' {
            depth += 1;
            if depth == 1 {
                j += 1;
                continue;
            }
        } else if c == '}' {
            depth -= 1;
            if depth == 0 {
                j += 1;
                break;
            }
        }
        inner.push(c);
        j += 1;
    }
    (inner, j)
}

/// `\frac{a}{b}` → `a/b`, parenthesizing compound operands.
fn frac_str(a: &str, b: &str) -> String {
    let wrap = |s: &str| {
        if s.chars().count() > 1 && s.chars().any(|c| !c.is_alphanumeric()) {
            format!("({s})")
        } else {
            s.to_string()
        }
    };
    format!("{}/{}", wrap(a), wrap(b))
}

/// `\mathbb{R}` → ℝ for the common number-system letters.
fn double_struck(g: &str) -> String {
    g.chars()
        .map(|c| match c {
            'N' => 'ℕ',
            'Z' => 'ℤ',
            'Q' => 'ℚ',
            'R' => 'ℝ',
            'C' => 'ℂ',
            'H' => 'ℍ',
            'P' => 'ℙ',
            'E' => '𝔼',
            other => other,
        })
        .collect()
}

/// Map every char to its Unicode superscript, or `None` if any char is
/// unmappable (the caller then keeps the literal `^{…}` form).
fn to_superscript(s: &str) -> Option<String> {
    s.chars()
        .map(|c| {
            Some(match c {
                '0' => '⁰',
                '1' => '¹',
                '2' => '²',
                '3' => '³',
                '4' => '⁴',
                '5' => '⁵',
                '6' => '⁶',
                '7' => '⁷',
                '8' => '⁸',
                '9' => '⁹',
                '+' => '⁺',
                '-' => '⁻',
                '=' => '⁼',
                '(' => '⁽',
                ')' => '⁾',
                'n' => 'ⁿ',
                'i' => 'ⁱ',
                'a' => 'ᵃ',
                'b' => 'ᵇ',
                'c' => 'ᶜ',
                'd' => 'ᵈ',
                'e' => 'ᵉ',
                'f' => 'ᶠ',
                'g' => 'ᵍ',
                'h' => 'ʰ',
                'j' => 'ʲ',
                'k' => 'ᵏ',
                'l' => 'ˡ',
                'm' => 'ᵐ',
                'o' => 'ᵒ',
                'p' => 'ᵖ',
                'r' => 'ʳ',
                's' => 'ˢ',
                't' => 'ᵗ',
                'u' => 'ᵘ',
                'v' => 'ᵛ',
                'w' => 'ʷ',
                'x' => 'ˣ',
                'y' => 'ʸ',
                'z' => 'ᶻ',
                _ => return None,
            })
        })
        .collect()
}

/// Map every char to its Unicode subscript, or `None` if any char is
/// unmappable (the caller then keeps the literal `_{…}` form).
fn to_subscript(s: &str) -> Option<String> {
    s.chars()
        .map(|c| {
            Some(match c {
                '0' => '₀',
                '1' => '₁',
                '2' => '₂',
                '3' => '₃',
                '4' => '₄',
                '5' => '₅',
                '6' => '₆',
                '7' => '₇',
                '8' => '₈',
                '9' => '₉',
                '+' => '₊',
                '-' => '₋',
                '=' => '₌',
                '(' => '₍',
                ')' => '₎',
                'a' => 'ₐ',
                'e' => 'ₑ',
                'h' => 'ₕ',
                'i' => 'ᵢ',
                'j' => 'ⱼ',
                'k' => 'ₖ',
                'l' => 'ₗ',
                'm' => 'ₘ',
                'n' => 'ₙ',
                'o' => 'ₒ',
                'p' => 'ₚ',
                'r' => 'ᵣ',
                's' => 'ₛ',
                't' => 'ₜ',
                'u' => 'ᵤ',
                'v' => 'ᵥ',
                'x' => 'ₓ',
                _ => return None,
            })
        })
        .collect()
}

/// A fully-piped table row, e.g. `| a | b |`. Tables are not part of the
/// reply contract, so these lines degrade to readable text.
fn looks_like_table_row(trimmed: &str) -> bool {
    trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.chars().count() >= 2
}

/// The `| --- | :---: |` alignment rule row of a table.
fn is_table_separator_row(trimmed: &str) -> bool {
    trimmed.chars().all(|c| matches!(c, '|' | ':' | '-' | ' ')) && trimmed.contains('-')
}

/// `| a | b |` → `a · b` — pipe-free and readable.
fn table_row_text(trimmed: &str) -> String {
    trimmed
        .trim_matches('|')
        .split('|')
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_heading_levels() {
        assert_eq!(parse_heading("# Title"), Some((1, "Title")));
        assert_eq!(parse_heading("### Sub"), Some((3, "Sub")));
        assert_eq!(parse_heading("not heading"), None);
        assert_eq!(parse_heading("#NoSpace"), None);
        assert_eq!(parse_heading("####### too many"), None);
    }

    #[test]
    fn parses_ordered_list_items() {
        assert_eq!(parse_ordered("1. first"), Some((1, "first")));
        assert_eq!(parse_ordered("12. twelve"), Some((12, "twelve")));
        assert_eq!(parse_ordered("no-num"), None);
        assert_eq!(parse_ordered("1 no dot"), None);
    }

    #[test]
    fn splits_bold_code_link_italic() {
        let spans = parse_spans("**bold** and `code` and [link](https://x.io) and *it*");
        let kinds: Vec<Style> = spans.iter().map(|s| s.style).collect();
        assert_eq!(
            kinds,
            vec![
                Style::Bold,
                Style::Plain,
                Style::Code,
                Style::Plain,
                Style::Link,
                Style::Plain,
                Style::Italic,
            ]
        );
        // The link carries its URL.
        let link = spans.iter().find(|s| s.style == Style::Link).unwrap();
        assert_eq!(link.text, "link");
        assert_eq!(link.href.as_deref(), Some("https://x.io"));
    }

    #[test]
    fn balks_at_unterminated_bold() {
        let spans = parse_spans("**unclosed");
        assert!(spans
            .iter()
            .any(|s| s.style == Style::Plain && s.text == "**unclosed"));
    }

    #[test]
    fn detects_fence_lines() {
        assert!(is_fence_line("```sh"));
        assert!(is_fence_line("```"));
        assert!(is_fence_line("   ```rust"));
        assert!(!is_fence_line("echo hi"));
        assert!(!is_fence_line("code"));
        // A triple backtick only counts at the start; inline backticks don't.
        assert!(!is_fence_line("echo ``` not a fence"));
    }

    #[test]
    fn split_keeps_code_block_in_place() {
        // The motivating bug: a code block between two paragraphs used to be
        // re-appended to the bottom of the bubble. It must stay in place.
        let blocks = split_blocks("before\n```sh\nls -la\n```\nafter");
        assert_eq!(
            blocks,
            vec![
                MarkdownBlock::Text("before".into()),
                MarkdownBlock::Code("ls -la".into()),
                MarkdownBlock::Text("after".into()),
            ]
        );
    }

    #[test]
    fn split_handles_multiple_code_blocks_with_identical_content() {
        // Two code blocks with the *same* command must still be two distinct,
        // position-preserved blocks (this guards the ScrollArea id-clash fix).
        let blocks = split_blocks("a\n```sh\necho hi\n```\nb\n```\necho hi\n```\nc");
        assert_eq!(
            blocks,
            vec![
                MarkdownBlock::Text("a".into()),
                MarkdownBlock::Code("echo hi".into()),
                MarkdownBlock::Text("b".into()),
                MarkdownBlock::Code("echo hi".into()),
                MarkdownBlock::Text("c".into()),
            ]
        );
    }

    #[test]
    fn split_keeps_language_tag_out_of_code_body() {
        // The info string (`sh`) belongs to the fence, not the command.
        let blocks = split_blocks("```bash\necho hello\n```");
        assert_eq!(blocks, vec![MarkdownBlock::Code("echo hello".into())]);
    }

    #[test]
    fn split_drops_unterminated_code_block() {
        // No closing fence → the fenced content is not emitted as a code block.
        let blocks = split_blocks("before\n```sh\nnot closed");
        assert_eq!(blocks, vec![MarkdownBlock::Text("before".into())]);
    }

    #[test]
    fn split_trims_trailing_blank_line() {
        let blocks = split_blocks("hello\n");
        assert_eq!(blocks, vec![MarkdownBlock::Text("hello".into())]);
    }

    #[test]
    fn split_empty_input_yields_no_blocks() {
        assert!(split_blocks("").is_empty());
        assert!(split_blocks("\n\n").is_empty());
    }

    #[test]
    fn split_preserves_multiline_code_body() {
        let blocks = split_blocks("```sh\nline1\nline2\n```");
        assert_eq!(blocks, vec![MarkdownBlock::Code("line1\nline2".into())]);
    }

    #[test]
    fn classifies_list_lines() {
        assert_eq!(classify_line("- bullet"), LineKind::ListItem);
        assert_eq!(classify_line("* star"), LineKind::ListItem);
        assert_eq!(classify_line("1. step"), LineKind::ListItem);
        assert_eq!(classify_line("just prose"), LineKind::Other);
    }

    #[test]
    fn math_inline_parses_and_converts() {
        let spans = parse_spans("so $x$ then $E=mc^2$");
        let kinds: Vec<Style> = spans.iter().map(|s| s.style).collect();
        assert_eq!(
            kinds,
            vec![Style::Plain, Style::Math, Style::Plain, Style::Math]
        );
        assert_eq!(spans[1].text, "x");
        assert_eq!(spans[3].text, "E=mc²");
    }

    #[test]
    fn display_math_inline_parses() {
        let spans = parse_spans("$$a+b$$");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].style, Style::Math);
        assert_eq!(spans[0].text, "a+b");
    }

    #[test]
    fn currency_stays_literal() {
        let text = "costs $5 and $10 total";
        let spans = parse_spans(text);
        assert!(spans.iter().all(|s| s.style == Style::Plain));
        let joined: String = spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(joined, text);
    }

    #[test]
    fn latex_converts_symbols_and_structures() {
        assert_eq!(latex_to_unicode("\\alpha \\times \\beta"), "α × β");
        assert_eq!(latex_to_unicode("\\frac{1}{2}"), "1/2");
        assert_eq!(latex_to_unicode("\\frac{a+b}{c}"), "(a+b)/c");
        assert_eq!(latex_to_unicode("\\frac{dx}{dt}"), "dx/dt");
        assert_eq!(latex_to_unicode("\\sqrt{2}"), "√(2)");
        assert_eq!(latex_to_unicode("\\sqrt[3]{x}"), "³√(x)");
        assert_eq!(latex_to_unicode("x^{10}"), "x¹⁰");
        assert_eq!(latex_to_unicode("x_{i+1}"), "xᵢ₊₁");
        assert_eq!(latex_to_unicode("\\int_0^\\infty"), "∫₀^∞");
        assert_eq!(latex_to_unicode("\\mathbb{R}"), "ℝ");
        // Unmappable script degrades to a readable literal, not dropped text.
        assert_eq!(latex_to_unicode("2^{99}"), "2⁹⁹");
    }

    #[test]
    fn table_rows_degrade_and_rules_drop() {
        assert!(looks_like_table_row("| a | b |"));
        assert!(!looks_like_table_row("- item"));
        assert!(is_table_separator_row("| --- | :---: |"));
        assert!(!is_table_separator_row("| a | b |"));
        assert_eq!(table_row_text("| a | b |"), "a · b");
        assert_eq!(table_row_text("| 1 | two |"), "1 · two");
    }
}
