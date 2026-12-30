//! # Incremental scrollback search index
//!
//! An index over the scrollback rows, maintained incrementally as rows are
//! pushed (`TerminalGrid::scroll_up`) and trimmed, so a full-history search
//! avoids rebuilding the entire history text on every query (the dominant
//! cost of the pre-index search on large scrollbacks).
//!
//! Two layers, one lifecycle:
//!
//! - **Per-row cached text** — the row's searchable string (original case,
//!   plus the case-folded copy when the two differ) and its lazy string-index
//!   → cell-column map, built once at push/rebuild time. Verification scans
//!   these with a plain substring search instead of rebuilding text from
//!   cells — this is what keeps queries whose needle is *common* (most rows
//!   are candidates, so pruning alone cannot help) fast.
//! - **Folded-bigram posting lists** — which rows contain each folded
//!   two-char pair, so rare needles prune the candidate set to a handful of
//!   rows instead of scanning every cached text.
//!
//! Design invariants:
//!
//! - **One trust boundary.** The cached text and the bigram keys are both
//!   derived from the cells at the same moments (push / rebuild), and share
//!   one validity rule: `rows_indexed == scrollback.len()` plus the enabled /
//!   not-disabled flags. Scrollback rows are immutable outside the resize
//!   paths, which all invalidate — the same discipline the bigram keys
//!   always relied on. `TerminalGrid::search` pins the indexed path and the
//!   unpruned full scan to identical results with differential tests.
//! - **Serial-based rows.** Each pushed row gets a monotonically increasing
//!   serial; posting lists store serials (ascending). `front_serial` is the
//!   serial of the row currently at the scrollback front, so a serial `s`
//!   maps to scrollback row `s - front_serial` and trimming never shifts
//!   entries — dead serials are lazily skipped and periodically compacted.
//! - **Bounded memory.** All index storage (cached texts, col maps, posting
//!   entries) is tracked in `index_bytes` and capped at a fraction of the
//!   grid's scrollback budget (`max_scrollback_bytes / 4`, 1 MB floor);
//!   exceeding the cap disables the index until the next invalidation, and
//!   the search falls back to the unpruned full scan. Hot bigrams stop
//!   posting past `HOT_BUCKET_CAP`, which keeps the posting lists small for
//!   prose corpora (frequent bigrams saturate early).

use std::collections::{HashMap, VecDeque};

use super::types::TerminalCell;

/// A posting list this long is a "hot" bigram (present in thousands of rows):
/// it prunes nothing useful and would dominate index memory, so it stops
/// accepting entries. The query side treats a hot bigram in the needle as
/// "no constraint" — the search falls back to scanning the cached row texts,
/// which is fast anyway. A bigram whose bucket is *absent* (never created)
/// is provably in no row, because hot-skipping only happens for buckets that
/// already exist — that inference is what lets a missing key prune to zero
/// candidates.
const HOT_BUCKET_CAP: usize = 2048;

/// Posting entries are accounted at 8 bytes each (4-byte serial plus Vec
/// growth slack) toward the index memory cap.
const POSTING_BYTES_PER_ENTRY: usize = 8;

/// Compact posting lists once this many dead (trimmed) serials have
/// accumulated. Dead serials are skipped at query time, so compaction is a
/// memory hygiene pass, not a correctness requirement.
const COMPACT_DEAD_ENTRIES: usize = 1_000_000;

/// Folded-bigram inverted index + per-row cached text over scrollback rows
/// (see module docs).
pub(crate) struct SearchIndex {
    /// Original-case searchable text per row (wide continuation cells carry
    /// no char), parallel to the scrollback.
    texts: VecDeque<Box<str>>,
    /// Case-folded copy per row when it differs from the original; `None`
    /// means "fold with `make_ascii_lowercase` is the identity here" — the
    /// folded haystack is then the original text itself.
    folded: VecDeque<Option<Box<str>>>,
    /// Text indices of wide (double-column) lead chars per row; `None` =
    /// narrow row (no wide chars, the column mapping is the identity).
    /// A wide lead at text index `p` shifts every later text index one cell
    /// right, so `col_of(idx) = idx + |{p < idx}|` — a handful of entries
    /// per row instead of a full per-char map.
    colmaps: VecDeque<Option<Vec<u32>>>,
    /// Text char count per row (`col_limit` for the find loop).
    text_lens: VecDeque<u32>,
    /// Folded bigram → ascending row serials containing it.
    bigrams: HashMap<[char; 2], Vec<u32>>,
    /// Serial of the row currently at the scrollback front.
    front_serial: u32,
    /// Serial to assign to the next pushed row.
    next_serial: u32,
    /// Rows currently covered by the index (`== scrollback.len()` when in
    /// sync).
    rows_indexed: u32,
    /// Live posting entries (compaction accounting).
    entries: usize,
    /// Rough total index memory in bytes, for the cap.
    index_bytes: usize,
    /// Index memory cap (a fraction of the grid's scrollback budget).
    max_bytes: usize,
    /// Dead serials accumulated since the last compaction.
    dead_entries: usize,
    /// Entry cap exceeded — index off until the next invalidation.
    disabled: bool,
    /// Index actively maintained. Off until the first search builds it, so
    /// output-only sessions (the PTY feed path) pay nothing; `invalidate`
    /// turns it off again until the next search.
    enabled: bool,
    /// Scratch buffers for building a pushed row's data (reused across
    /// pushes; empty between calls).
    text_scratch: String,
    folded_scratch: String,
    colmap_scratch: Vec<u32>,
    grams_scratch: Vec<[char; 2]>,
}

impl SearchIndex {
    /// Index capped at a quarter of the grid's scrollback byte budget (1 MB
    /// floor) — proportionate overhead, and tiny-budget grids can never
    /// accumulate enough rows to matter anyway.
    pub(crate) fn with_cap(max_scrollback_bytes: usize) -> Self {
        Self {
            max_bytes: (max_scrollback_bytes / 4).max(1024 * 1024),
            ..Self::empty()
        }
    }

    fn empty() -> Self {
        Self {
            texts: VecDeque::new(),
            folded: VecDeque::new(),
            colmaps: VecDeque::new(),
            text_lens: VecDeque::new(),
            bigrams: HashMap::new(),
            front_serial: 0,
            next_serial: 0,
            rows_indexed: 0,
            entries: 0,
            index_bytes: 0,
            max_bytes: usize::MAX,
            dead_entries: 0,
            disabled: false,
            enabled: false,
            text_scratch: String::new(),
            folded_scratch: String::new(),
            colmap_scratch: Vec::new(),
            grams_scratch: Vec::new(),
        }
    }

    /// Default cap (test helper): the app grids pass their own budget.
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::with_cap(100 * 1024 * 1024)
    }

    /// True when the index covers exactly `scrollback_len` rows and is not
    /// disabled — i.e. its cached rows and candidates are trustworthy for the
    /// current scrollback.
    pub(crate) fn in_sync_with(&self, scrollback_len: usize) -> bool {
        !self.disabled && self.enabled && self.rows_indexed as usize == scrollback_len
    }

    /// Test-only: whether the memory cap tripped.
    #[cfg(test)]
    pub(crate) fn is_disabled(&self) -> bool {
        self.disabled
    }

    /// Cached original-case text of scrollback row `row`.
    pub(crate) fn row_text(&self, row: usize) -> Option<&str> {
        self.texts.get(row).map(|s| &**s)
    }

    /// Cached case-folded text of scrollback row `row` (the folded copy when
    /// folding changed the text, the original otherwise).
    pub(crate) fn row_folded(&self, row: usize) -> Option<&str> {
        match (self.texts.get(row), self.folded.get(row)) {
            (Some(orig), Some(None)) => Some(&**orig),
            (Some(_), Some(Some(f))) => Some(&**f),
            _ => None,
        }
    }

    /// Cached wide-lead text positions of row `row`; `None` = narrow row.
    pub(crate) fn row_colmap(&self, row: usize) -> Option<&[u32]> {
        self.colmaps.get(row).and_then(|m| m.as_deref())
    }

    /// Cached text char count of row `row`.
    pub(crate) fn row_text_len(&self, row: usize) -> Option<usize> {
        self.text_lens.get(row).map(|&l| l as usize)
    }

    /// Record a row being pushed onto the scrollback (its serial is assigned
    /// here). No-op while disabled or not enabled.
    pub(crate) fn note_push(&mut self, cells: &[TerminalCell]) {
        if self.disabled || !self.enabled {
            return;
        }
        let serial = self.next_serial;
        self.next_serial += 1;
        self.rows_indexed += 1;

        // Original-case searchable text + wide-lead positions — the same
        // build the full scan does per query, done once here.
        let text = &mut self.text_scratch;
        text.clear();
        let colmap = &mut self.colmap_scratch;
        colmap.clear();
        let mut text_idx: u32 = 0;
        for (col, cell) in cells.iter().enumerate() {
            if cell.wide_continuation {
                continue;
            }
            // A lead cell is wide iff the next cell is its continuation.
            if cells
                .get(col + 1)
                .is_some_and(|next| next.wide_continuation)
            {
                colmap.push(text_idx);
            }
            text.push(cell.c);
            text_idx += 1;
        }

        // Case-folded copy (same folding `TerminalGrid::search` applies):
        // ASCII folds in place, non-ASCII takes `to_lowercase`.
        let folded = &mut self.folded_scratch;
        folded.clear();
        if text.is_ascii() {
            folded.push_str(text);
            folded.make_ascii_lowercase();
        } else {
            *folded = text.to_lowercase();
        }

        // Distinct folded bigrams — the posting keys. Single pass (the old
        // zip-with-skip decoded the folded string twice per row).
        let grams = &mut self.grams_scratch;
        grams.clear();
        let mut prev: Option<char> = None;
        for c in folded.chars() {
            if let Some(p) = prev {
                grams.push([p, c]);
            }
            prev = Some(c);
        }
        grams.sort_unstable();
        grams.dedup();

        // Take the scratch contents into their slots (mem::take leaves the
        // scratches empty for reuse — no copies).
        let orig: Box<str> = std::mem::take(text).into_boxed_str();
        let same_case = &*folded == &*orig;
        let folded_slot = if same_case {
            None
        } else {
            Some(std::mem::take(folded).into_boxed_str())
        };
        let colmap_slot = if colmap.is_empty() {
            None
        } else {
            Some(std::mem::take(colmap))
        };

        self.index_bytes += orig.len()
            + folded_slot.as_ref().map_or(0, |f| f.len())
            + colmap_slot.as_ref().map_or(0, |m| m.len() * 4)
            + 4; // text_lens entry
        for gram in grams.iter() {
            let bucket = self.bigrams.entry(*gram).or_default();
            if bucket.len() < HOT_BUCKET_CAP {
                bucket.push(serial);
                self.entries += 1;
                self.index_bytes += POSTING_BYTES_PER_ENTRY;
            }
            // Hot bigram: stop posting. See `HOT_BUCKET_CAP` — the query
            // side treats it as "no constraint".
        }
        self.texts.push_back(orig);
        self.folded.push_back(folded_slot);
        self.colmaps.push_back(colmap_slot);
        self.text_lens.push_back(text_idx);

        if self.index_bytes > self.max_bytes {
            // Memory cap tripped: drop the index entirely and stay disabled
            // until the next invalidation — rebuilding per search would cost
            // more than the full scan it replaces.
            self.reset();
            self.disabled = true;
        }
    }

    /// Record `n` rows being removed from the scrollback front. Dead serials
    /// stay in the posting lists (skipped at query time) until compaction.
    pub(crate) fn note_trim(&mut self, n: usize) {
        if self.disabled || !self.enabled || n == 0 {
            return;
        }
        let n = n.min(self.rows_indexed as usize);
        self.front_serial += n as u32;
        self.rows_indexed -= n as u32;
        self.dead_entries += n;
        for _ in 0..n {
            let (Some(orig), Some(folded), Some(colmap)) = (
                self.texts.pop_front(),
                self.folded.pop_front(),
                self.colmaps.pop_front(),
            ) else {
                break;
            };
            self.text_lens.pop_front();
            self.index_bytes -= orig
                .len()
                .saturating_sub(folded.as_ref().map_or(0, |f| f.len()))
                + folded.as_ref().map_or(0, |f| f.len())
                + colmap.as_ref().map_or(0, |m| m.len() * 4)
                + 4;
        }
        if self.dead_entries >= COMPACT_DEAD_ENTRIES {
            self.compact();
        }
    }

    /// Drop all state; the next search rebuilds from scratch. Re-arms a
    /// disabled index (the cap is re-evaluated on the next rebuild).
    pub(crate) fn invalidate(&mut self) {
        self.reset();
        self.disabled = false;
    }

    /// Rebuild the index from the full scrollback. No-op while disabled (the
    /// cap tripped; stay off until `invalidate`).
    pub(crate) fn rebuild(&mut self, scrollback: &VecDeque<Vec<TerminalCell>>) {
        if self.disabled {
            return;
        }
        self.reset();
        self.enabled = true;
        for row in scrollback {
            self.note_push(row);
            if self.disabled {
                // Cap tripped mid-rebuild — the reset inside note_push left
                // consistent (empty) state; remain disabled.
                break;
            }
        }
    }

    /// Candidate scrollback rows for a needle given as folded chars.
    ///
    /// Returns `None` when the index cannot prune at all — the needle has
    /// fewer than two folded chars, or every one of its bigrams is hot
    /// (incomplete posting lists). The caller must then scan every cached
    /// row text.
    ///
    /// Otherwise the returned candidate row indices are ascending and form a
    /// **superset** of the rows whose folded text contains the needle:
    /// - a missing bigram key (no indexed row has it) prunes to zero
    ///   candidates — a matching row would have to contain it;
    /// - hot bigrams contribute no constraint (a matching row may hide among
    ///   their unposted rows), but pruning with the *complete* bigrams alone
    ///   stays sound — a matching row contains every needle bigram, hence
    ///   every complete one.
    pub(crate) fn candidates(&self, needle_chars: &[char]) -> Option<Candidates<'_>> {
        // Distinct folded bigrams in first-appearance order; needles are
        // short, so the linear dedup is fine.
        let mut grams: Vec<[char; 2]> = Vec::with_capacity(needle_chars.len());
        for w in needle_chars.windows(2) {
            let gram = [w[0], w[1]];
            if !grams.contains(&gram) {
                grams.push(gram);
            }
        }
        if grams.is_empty() {
            return None;
        }

        let front = self.front_serial;
        let mut missing = false;
        let mut driver: Option<&[u32]> = None;
        let mut others: Vec<&[u32]> = Vec::with_capacity(grams.len() - 1);
        for gram in &grams {
            let Some(bucket) = self.bigrams.get(gram) else {
                missing = true;
                continue;
            };
            if bucket.len() >= HOT_BUCKET_CAP {
                // Hot gram: no constraint (see doc comment).
                continue;
            }
            let valid = valid_suffix(bucket, front);
            match driver {
                None => driver = Some(valid),
                Some(d) if valid.len() < d.len() => {
                    others.push(d);
                    driver = Some(valid);
                }
                Some(_) => others.push(valid),
            }
        }
        if missing {
            // A matching row must contain the absent bigram — none does.
            return Some(Candidates {
                driver: &[],
                front_serial: front,
                others: Vec::new(),
            });
        }
        Some(Candidates {
            driver: driver?,
            front_serial: front,
            others,
        })
    }

    /// Rebuild the posting lists without the dead serials.
    fn compact(&mut self) {
        let front = self.front_serial;
        let mut live = 0usize;
        self.bigrams.retain(|_, bucket| {
            bucket.retain(|&serial| serial >= front);
            live += bucket.len();
            !bucket.is_empty()
        });
        self.index_bytes -= (self.entries - live) * POSTING_BYTES_PER_ENTRY;
        self.entries = live;
        self.dead_entries = 0;
    }

    fn reset(&mut self) {
        self.texts.clear();
        self.texts.shrink_to_fit();
        self.folded.clear();
        self.folded.shrink_to_fit();
        self.colmaps.clear();
        self.colmaps.shrink_to_fit();
        self.text_lens.clear();
        self.text_lens.shrink_to_fit();
        self.bigrams.clear();
        self.bigrams.shrink_to_fit();
        self.front_serial = 0;
        self.next_serial = 0;
        self.rows_indexed = 0;
        self.entries = 0;
        self.index_bytes = 0;
        self.dead_entries = 0;
        self.enabled = false;
    }

    /// Test-only: force the full-scan fallback (differential testing against
    /// the indexed path).
    #[cfg(test)]
    pub(crate) fn force_disable(&mut self) {
        self.reset();
        self.disabled = true;
    }
}

/// The part of a posting list with serials still live (`>= front`); lists are
/// ascending, so dead serials are a prefix.
fn valid_suffix<'a>(bucket: &'a [u32], front: u32) -> &'a [u32] {
    &bucket[bucket.partition_point(|&serial| serial < front)..]
}

/// Pruned candidate rows for one search (see `SearchIndex::candidates`).
pub(crate) struct Candidates<'a> {
    /// Rarest bigram's live serials (ascending) — drives the iteration.
    driver: &'a [u32],
    front_serial: u32,
    /// Remaining bigrams' live serials — membership pre-check via binary
    /// search before the (more expensive) per-row verification.
    others: Vec<&'a [u32]>,
}

impl<'a> Candidates<'a> {
    /// Candidate scrollback row indices, ascending.
    pub(crate) fn row_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.driver
            .iter()
            .copied()
            .filter(|&serial| {
                self.others
                    .iter()
                    .all(|bucket| bucket.binary_search(&serial).is_ok())
            })
            .map(move |serial| (serial - self.front_serial) as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthChar;

    fn cell(c: char) -> TerminalCell {
        TerminalCell {
            c,
            ..TerminalCell::default()
        }
    }

    fn row_of(s: &str) -> Vec<TerminalCell> {
        s.chars().map(cell).collect()
    }

    /// Index built the way `TerminalGrid::search` builds it — via `rebuild`
    /// over a scrollback — so the `enabled` gate is on.
    fn index_with(rows: &[&str]) -> SearchIndex {
        let sb: VecDeque<Vec<TerminalCell>> = rows.iter().map(|s| row_of(s)).collect();
        let mut index = SearchIndex::new();
        index.rebuild(&sb);
        index
    }

    /// Candidate row indices for a query against a built index, as a Vec for
    /// asserting.
    fn candidates_of(index: &SearchIndex, query: &str) -> Vec<usize> {
        let folded = query.to_lowercase();
        let chars: Vec<char> = folded.chars().collect();
        match index.candidates(&chars) {
            Some(c) => c.row_indices().collect(),
            None => (0..index.rows_indexed as usize).collect(), // unpruned fallback
        }
    }

    #[test]
    fn candidates_are_a_superset_of_real_matches() {
        let index = index_with(&[
            "hello world",
            "fleet foot",
            "HELLO AGAIN",
            "其他 row",
            "zzz",
        ]);

        // Case-insensitive: folding makes "hello" and "HELLO" the same keys.
        assert_eq!(candidates_of(&index, "hello"), vec![0, 2]);
        assert_eq!(candidates_of(&index, "foot"), vec![1]);
        // Bigram absent from every row → pruned to nothing.
        assert!(candidates_of(&index, "qq").is_empty());
        // CJK bigram prunes to its own row.
        assert_eq!(candidates_of(&index, "其他"), vec![3]);
    }

    #[test]
    fn cached_text_matches_live_build() {
        // Wide row: each CJK char is a lead cell followed by a continuation
        // cell, so text indices (4 CJK + space + 8 letters) map onto cell
        // columns with the doubled CJK columns.
        let mut wide_row: Vec<TerminalCell> = Vec::new();
        for c in "你好世界 terminal".chars() {
            wide_row.push(cell(c));
            if c.width().unwrap_or(1) == 2 {
                wide_row.push(TerminalCell {
                    wide_continuation: true,
                    ..TerminalCell::default()
                });
            }
        }
        let sb: VecDeque<Vec<TerminalCell>> =
            [row_of("Mixed CASE text"), wide_row].into_iter().collect();
        let mut index = SearchIndex::new();
        index.rebuild(&sb);

        assert_eq!(index.row_text(0), Some("Mixed CASE text"));
        // Folding changed the text → the folded copy is stored.
        assert_eq!(index.row_folded(0), Some("mixed case text"));
        // Narrow row → no col map.
        assert_eq!(index.row_colmap(0), None);
        // Wide row → the wide-lead positions are the four CJK text indices.
        assert_eq!(index.row_text(1), Some("你好世界 terminal"));
        let colmap = index.row_colmap(1).expect("wide row has a col map");
        assert_eq!(colmap, &[0, 1, 2, 3]);
        assert_eq!(index.row_text_len(1), Some(13));
    }

    #[test]
    fn trim_front_shifts_row_indices() {
        let mut index = index_with(&["alpha", "beta", "gamma"]);
        index.note_trim(1); // "alpha" gone

        assert_eq!(index.rows_indexed, 2);
        // "gamma" was row 2, now row 1 after the trim.
        assert_eq!(candidates_of(&index, "gamma"), vec![1]);
        assert_eq!(candidates_of(&index, "beta"), vec![0]);
        assert!(candidates_of(&index, "alpha").is_empty());
        assert_eq!(index.row_text(0), Some("beta"));
        assert_eq!(index.row_text(1), Some("gamma"));
    }

    #[test]
    fn rebuild_restores_full_coverage() {
        let mut index = index_with(&["stale", "rows"]);
        index.invalidate();
        assert_eq!(index.rows_indexed, 0);

        let scrollback: VecDeque<Vec<TerminalCell>> = ["fresh one", "fresh two"]
            .iter()
            .map(|s| row_of(s))
            .collect();
        index.rebuild(&scrollback);
        assert!(index.in_sync_with(2));
        assert_eq!(candidates_of(&index, "fresh"), vec![0, 1]);
        assert_eq!(index.row_text(1), Some("fresh two"));
    }

    #[test]
    fn memory_cap_disables_until_invalidate() {
        let mut index = index_with(&["seed"]);
        // The default cap is 25MB (a quarter of the 100MB scrollback budget)
        // — instead of pushing megabytes of rows, drive the cap through the
        // accounting field directly.
        index.index_bytes = index.max_bytes;
        index.note_push(&row_of("trigger"));
        assert!(index.is_disabled());
        assert_eq!(index.rows_indexed, 0);
        // Disabled pushes and rebuilds are no-ops...
        index.note_push(&row_of("more"));
        let sb: VecDeque<Vec<TerminalCell>> = [row_of("x")].into_iter().collect();
        index.rebuild(&sb);
        assert!(index.is_disabled());
        // ...until invalidation re-arms.
        index.invalidate();
        assert!(!index.is_disabled());
        index.rebuild(&sb);
        assert!(index.in_sync_with(1));
    }

    #[test]
    fn single_char_needle_reports_unpruned() {
        let index = index_with(&["ab", "bc"]);
        let chars: Vec<char> = "a".chars().collect();
        assert!(index.candidates(&chars).is_none());
    }

    #[test]
    fn wide_continuation_cells_contribute_no_bigrams() {
        // "你a" — the continuation cell after 你 must not produce a bigram.
        let mut row = vec![cell('你'), cell('a')];
        row.insert(
            1,
            TerminalCell {
                wide_continuation: true,
                ..TerminalCell::default()
            },
        );
        let sb: VecDeque<Vec<TerminalCell>> = [row].into_iter().collect();
        let mut index = SearchIndex::new();
        index.rebuild(&sb);
        // The indexed bigram is 你→a (text chars only), not 你→continuation.
        assert_eq!(candidates_of(&index, "你a"), vec![0]);
        assert!(candidates_of(&index, "ah").is_empty());
    }

    #[test]
    fn hot_bigram_forces_unpruned_fallback() {
        // Saturate the "aa" bucket: rows 0..HOT_BUCKET_CAP are posted, the
        // rest are hot-skipped, so the bucket is incomplete.
        let sb: VecDeque<Vec<TerminalCell>> = (0..HOT_BUCKET_CAP)
            .map(|i| row_of(&format!("aa{i:04}")))
            .collect();
        let mut index = SearchIndex::new();
        index.rebuild(&sb);
        assert_eq!(
            index.bigrams[&['a', 'a']].len(),
            HOT_BUCKET_CAP,
            "bucket saturated"
        );

        // A needle containing the hot bigram must be unpruned — matches may
        // hide among the unposted rows.
        let chars: Vec<char> = "aa".chars().collect();
        assert!(index.candidates(&chars).is_none());

        // A needle whose bigrams are all absent prunes to zero candidates
        // (absent ⟹ no row ever posted it ⟹ no row contains it).
        let chars: Vec<char> = "zz".chars().collect();
        let cands = index.candidates(&chars).expect("absent bigram prunes");
        assert_eq!(cands.row_indices().count(), 0);

        // A needle mixing a hot bigram with an absent one still prunes to
        // zero: a matching row would have to contain the absent bigram.
        let chars: Vec<char> = "aazz".chars().collect();
        let cands = index.candidates(&chars).expect("absent dominates hot");
        assert_eq!(cands.row_indices().count(), 0);
    }

    #[test]
    fn compaction_drops_dead_serials() {
        let mut index = index_with(&["alpha", "beta"]);
        index.note_trim(1);
        // Reaching the real compaction threshold would take millions of
        // trims; force the accounting and check the pass instead.
        index.dead_entries = COMPACT_DEAD_ENTRIES;
        index.compact();
        assert_eq!(index.dead_entries, 0);
        assert_eq!(index.entries, 3); // beta's bigrams: be/et/ta
        assert_eq!(candidates_of(&index, "beta"), vec![0]);
    }
}
