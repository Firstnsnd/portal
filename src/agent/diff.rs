//! # Line diff
//!
//! Zero-dependency line-level diff (Myers O(ND)) used to preview AI file
//! edits before they are applied. Pure functions — fully unit-tested.

/// Kind of one diff output line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Context,
    Add,
    Del,
}

/// One line of a diff, with its kind and 1-based line numbers: `old_no` is
/// set for Context/Del lines (position in the BEFORE text), `new_no` for
/// Context/Add lines (position in the AFTER text) — a gutter can show the
/// side the line belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffKind,
    pub text: String,
    pub old_no: Option<u32>,
    pub new_no: Option<u32>,
}

impl DiffLine {
    fn context(text: &str, old_no: usize, new_no: usize) -> Self {
        DiffLine {
            kind: DiffKind::Context,
            text: text.to_string(),
            old_no: Some(old_no as u32),
            new_no: Some(new_no as u32),
        }
    }
    fn del(text: &str, old_no: usize) -> Self {
        DiffLine {
            kind: DiffKind::Del,
            text: text.to_string(),
            old_no: Some(old_no as u32),
            new_no: None,
        }
    }
    fn add(text: &str, new_no: usize) -> Self {
        DiffLine {
            kind: DiffKind::Add,
            text: text.to_string(),
            old_no: None,
            new_no: Some(new_no as u32),
        }
    }
}

/// A computed before → after diff with change statistics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffView {
    pub added: usize,
    pub removed: usize,
    pub lines: Vec<DiffLine>,
}

/// Beyond this many input lines the O(ND) edit distance itself grows
/// quadratically, so very large pairs fall back to a trivial "delete all +
/// add all" diff (still correct, just not minimal).
const MAX_DIFF_LINES: usize = 20_000;

/// Cap on the flattened backtrack trace (`u16` entries — 64 MB at the cap).
/// The exact backtrack needs one entry per (step, diagonal) Myers visits —
/// Σ(d+1) for d ≤ D ≈ D²/2 — so the cap keeps an exact script for any edit
/// distance up to ~8 000 steps (~64 MB of trace) where the old
/// full-V-clone-per-step trace cost D × (n + m) isizes — 2.5 GB+ at the
/// same distance. Reach values are line indices ≤ MAX_DIFF_LINES, so they
/// always fit `u16`. Pairs beyond the cap take the same full-replace
/// fallback as over-sized inputs (still correct, just not minimal).
const MAX_TRACE_ENTRIES: usize = 32_000_000;

/// Split text into lines. A trailing newline does not produce a phantom
/// empty final line; `\r\n` line endings have the `\r` kept (diff shows the
/// real file content).
fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    lines
}

/// Trivial diff used when the exact algorithm is out of budget: every before
/// line becomes a Del, every after line an Add.
fn full_replace(a: &[&str], b: &[&str]) -> DiffView {
    let mut v = DiffView::default();
    for (i, line) in a.iter().enumerate() {
        v.lines.push(DiffLine::del(line, i + 1));
    }
    for (i, line) in b.iter().enumerate() {
        v.lines.push(DiffLine::add(line, i + 1));
    }
    v.removed = a.len();
    v.added = b.len();
    v
}

/// Diff two text bodies line-by-line.
pub fn diff_lines(before: &str, after: &str) -> DiffView {
    let a = split_lines(before);
    let b = split_lines(after);
    if a.len() + b.len() > MAX_DIFF_LINES {
        return full_replace(&a, &b);
    }

    let n = a.len();
    let m = b.len();
    let max = n + m;
    let off = max as isize;
    // v[k + off] = furthest x reachable on diagonal k with the current d.
    let mut v = vec![0isize; 2 * max + 1];
    // Flattened backtrack trace: step t's slice holds the x reached on each
    // diagonal k = -t, -t+2, …, t (slice index (k + t) / 2). The backtrack
    // only ever reads diagonals written at the previous step (same parity),
    // so per-step writes replace the old full-V-clone-per-step snapshot and
    // trace memory drops from D × (n + m) isizes to D²/2 u16 entries.
    let mut trace: Vec<u16> = Vec::new();
    let mut step_starts: Vec<usize> = Vec::new();

    let mut found_d: Option<usize> = None;
    for d in 0..=max {
        if trace.len() + d + 1 > MAX_TRACE_ENTRIES {
            // Edit distance too large for a bounded trace — the files are
            // mostly rewritten; return the trivial full replace.
            return full_replace(&a, &b);
        }
        step_starts.push(trace.len());
        let di = d as isize;
        let mut k = -di;
        while k <= di {
            let idx = (k + off) as usize;
            let mut x = if k == -di || (k != di && v[idx - 1] < v[idx + 1]) {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = x - k;
            while (x as usize) < n && (y as usize) < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            trace.push(x as u16);
            if x as usize >= n && y as usize >= m {
                found_d = Some(d);
                break;
            }
            k += 2;
        }
        if found_d.is_some() {
            break;
        }
    }

    // Backtrack from (n, m) through the stored per-step writes, collecting
    // the edit script in reverse. Step d's move is decided by comparing the
    // diagonals written at step d-1 (k±1 share d-1's parity, so they are
    // exactly the entries that step wrote).
    let mut script: Vec<DiffLine> = Vec::new();
    let mut x = n as isize;
    let mut y = m as isize;
    let d_total = found_d.unwrap_or(0);
    let mut d = d_total as isize;
    while d > 0 {
        let prev_d = d - 1;
        let prev_writes = &trace[step_starts[prev_d as usize]..step_starts[d as usize]];
        let k = x - y;
        // Which move produced this cell?
        let came_down = if k == -d {
            true
        } else if k == d {
            false
        } else {
            let down = prev_writes[(((k - 1) + prev_d) / 2) as usize];
            let right = prev_writes[(((k + 1) + prev_d) / 2) as usize];
            down < right
        };
        let prev_k = if came_down { k + 1 } else { k - 1 };
        let prev_x = prev_writes[((prev_k + prev_d) / 2) as usize] as isize;
        let prev_y = prev_x - prev_k;
        // Snake first (common lines after the move).
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            script.push(DiffLine::context(
                a[x as usize],
                x as usize + 1,
                y as usize + 1,
            ));
        }
        if x == prev_x {
            // Insertion from the previous diagonal.
            y -= 1;
            script.push(DiffLine::add(b[y as usize], y as usize + 1));
        } else {
            x -= 1;
            script.push(DiffLine::del(a[x as usize], x as usize + 1));
        }
        d -= 1;
    }
    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        script.push(DiffLine::context(
            a[x as usize],
            x as usize + 1,
            y as usize + 1,
        ));
    }
    while y > 0 {
        y -= 1;
        script.push(DiffLine::add(b[y as usize], y as usize + 1));
    }
    while x > 0 {
        x -= 1;
        script.push(DiffLine::del(a[x as usize], x as usize + 1));
    }
    script.reverse();

    let mut view = DiffView::default();
    for line in script {
        match line.kind {
            DiffKind::Add => view.added += 1,
            DiffKind::Del => view.removed += 1,
            DiffKind::Context => {}
        }
        view.lines.push(line);
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(v: &DiffView) -> Vec<DiffKind> {
        v.lines.iter().map(|l| l.kind).collect()
    }

    #[test]
    fn identical_texts_are_all_context() {
        let v = diff_lines("a\nb\nc", "a\nb\nc");
        assert_eq!(kinds(&v), vec![DiffKind::Context; 3]);
        assert_eq!((v.added, v.removed), (0, 0));
    }

    #[test]
    fn empty_to_content_is_all_add() {
        let v = diff_lines("", "x\ny");
        assert_eq!(kinds(&v), vec![DiffKind::Add, DiffKind::Add]);
        assert_eq!(v.added, 2);
        assert_eq!(
            v.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            ["x", "y"]
        );
    }

    #[test]
    fn content_to_empty_is_all_del() {
        let v = diff_lines("x\ny", "");
        assert_eq!(kinds(&v), vec![DiffKind::Del, DiffKind::Del]);
        assert_eq!(v.removed, 2);
    }

    #[test]
    fn trailing_newline_makes_no_phantom_line() {
        let v = diff_lines("same\n", "same\n");
        assert_eq!(v.lines.len(), 1);
        let v = diff_lines("a\n", "a\nb\n");
        assert_eq!(kinds(&v), vec![DiffKind::Context, DiffKind::Add]);
    }

    #[test]
    fn single_line_change_is_one_del_one_add() {
        let v = diff_lines("hello\nworld\n", "hello\nportal\n");
        assert_eq!(
            kinds(&v),
            vec![DiffKind::Context, DiffKind::Del, DiffKind::Add]
        );
        assert_eq!((v.added, v.removed), (1, 1));
    }

    #[test]
    fn middle_insertion_keeps_context_flanks() {
        let v = diff_lines("a\nc\n", "a\nb\nc\n");
        assert_eq!(
            kinds(&v),
            vec![DiffKind::Context, DiffKind::Add, DiffKind::Context]
        );
    }

    #[test]
    fn multiple_hunks_are_found() {
        let v = diff_lines("1\n2\n3\n4\n5\n6\n", "1\nX\n3\n4\nY\n6\n");
        assert_eq!((v.added, v.removed), (2, 2));
        // Context must still flank both hunks.
        let first = v.lines.first().unwrap();
        let last = v.lines.last().unwrap();
        assert_eq!(first.kind, DiffKind::Context);
        assert_eq!(last.kind, DiffKind::Context);
    }

    #[test]
    fn script_reconstructs_both_sides() {
        let before = "alpha\nbeta\ngamma\ndelta\n";
        let after = "alpha\nBETA\ngamma\ndelta\nepsilon\n";
        let v = diff_lines(before, after);
        let fwd: Vec<&str> = v
            .lines
            .iter()
            .filter(|l| l.kind != DiffKind::Del)
            .map(|l| l.text.as_str())
            .collect();
        let back: Vec<&str> = v
            .lines
            .iter()
            .filter(|l| l.kind != DiffKind::Add)
            .map(|l| l.text.as_str())
            .collect();
        assert_eq!(fwd.join("\n"), after.trim_end_matches('\n'));
        assert_eq!(back.join("\n"), before.trim_end_matches('\n'));
    }

    #[test]
    fn cjk_and_unicode_lines_survive() {
        let v = diff_lines("配置文件\n", "配置文件已修改\n");
        assert_eq!((v.added, v.removed), (1, 1));
        assert_eq!(v.lines[1].text, "配置文件已修改");
    }

    #[test]
    fn oversized_input_falls_back_to_full_replace() {
        let big_a = "x\n".repeat(12_000);
        let big_b = "y\n".repeat(12_000);
        let v = diff_lines(&big_a, &big_b);
        assert_eq!(v.removed, 12_000);
        assert_eq!(v.added, 12_000);
        assert_eq!(v.lines.len(), 24_000);
    }

    fn xorshift(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    #[test]
    fn scattered_edits_across_large_files_reconstruct_both_sides() {
        // Deterministic pseudo-random 10k-line base with 60 scattered
        // single-line replacements: exercises the flat trace across many
        // interleaved hunks and asserts a minimal, reconstructing script.
        let mut rng = 0x2545F4914F6CDD1Du64;
        let base: Vec<String> = (0..10_000)
            .map(|i| format!("line-{i}-{}", xorshift(&mut rng) % 1_000_000))
            .collect();
        let mut after = base.clone();
        for i in 0..60 {
            // 31 is coprime with 10_000, so the touched indices are distinct.
            let idx = (i * 31 + 7) % 10_000;
            after[idx] = format!("EDIT-{i}");
        }
        let before = base.join("\n");
        let after = format!("{}\n", after.join("\n"));

        let v = diff_lines(&before, &after);
        // Exactly 60 del + 60 add — also the minimal edit count.
        assert_eq!((v.added, v.removed), (60, 60));
        let fwd: Vec<&str> = v
            .lines
            .iter()
            .filter(|l| l.kind != DiffKind::Del)
            .map(|l| l.text.as_str())
            .collect();
        let back: Vec<&str> = v
            .lines
            .iter()
            .filter(|l| l.kind != DiffKind::Add)
            .map(|l| l.text.as_str())
            .collect();
        assert_eq!(fwd.join("\n"), after.trim_end_matches('\n'));
        assert_eq!(back.join("\n"), before);
    }

    #[test]
    fn trace_budget_abort_falls_back_to_full_replace() {
        // Two 10k-line files with nothing in common: an exact Myers script
        // would need a ~20 000-step trace, so the budget aborts to the
        // trivial full replace instead of allocating hundreds of MB.
        let a = "old\n".repeat(10_000);
        let b = "new\n".repeat(10_000);
        let v = diff_lines(&a, &b);
        assert_eq!(v.removed, 10_000);
        assert_eq!(v.added, 10_000);
        assert_eq!(v.lines.len(), 20_000);
        assert_eq!(v.lines[0].old_no, Some(1));
        assert_eq!(v.lines[9_999].old_no, Some(10_000));
        assert_eq!(v.lines[10_000].new_no, Some(1));
        assert_eq!(v.lines[19_999].new_no, Some(10_000));
    }

    #[test]
    fn line_numbers_track_each_side() {
        // a→B is old 2 → new 2; d is appended at new 4.
        let v = diff_lines("a\nb\nc\n", "a\nB\nc\nd\n");
        let nums: Vec<(Option<u32>, Option<u32>)> =
            v.lines.iter().map(|l| (l.old_no, l.new_no)).collect();
        assert_eq!(
            nums,
            vec![
                (Some(1), Some(1)),
                (Some(2), None),
                (None, Some(2)),
                (Some(3), Some(3)),
                (None, Some(4)),
            ]
        );
    }

    #[test]
    fn context_numbers_stay_aligned_across_hunks() {
        // Two insertions; the second insertion shifts "5" from old 5 to new 7.
        let v = diff_lines("1\n2\n3\n4\n5\n", "1\nX\n2\n3\n4\nY\n5\n");
        let nums: Vec<(Option<u32>, Option<u32>)> =
            v.lines.iter().map(|l| (l.old_no, l.new_no)).collect();
        assert_eq!(
            nums,
            vec![
                (Some(1), Some(1)),
                (None, Some(2)),
                (Some(2), Some(3)),
                (Some(3), Some(4)),
                (Some(4), Some(5)),
                (None, Some(6)),
                (Some(5), Some(7)),
            ]
        );
    }

    #[test]
    fn fallback_path_numbers_are_sequential() {
        let big_a = "x\n".repeat(12_000);
        let big_b = "y\n".repeat(12_000);
        let v = diff_lines(&big_a, &big_b);
        assert_eq!(v.lines[0].old_no, Some(1));
        assert_eq!(v.lines[0].new_no, None);
        let last_del = &v.lines[11_999];
        assert_eq!(last_del.old_no, Some(12_000));
        let first_add = &v.lines[12_000];
        assert_eq!(first_add.old_no, None);
        assert_eq!(first_add.new_no, Some(1));
        assert_eq!(v.lines[23_999].new_no, Some(12_000));
    }
}
