//! Terminal digest — the snapshot of terminal state that feeds the AI's
//! system prompt. Today the agent is blind to the screen: the only terminal
//! content reaching the model was the output of commands the AI itself
//! armed, plus whatever the user manually selects and sends. This module
//! gives the prompt builders a bounded, text-only view of what the user is
//! looking at: the live viewport, the scrollback just above it, and the
//! long-running commands that finished recently.
//!
//! Everything here is toolkit-free — plain strings and durations — so the
//! egui adapter can build the snapshot at send time (drawer path) or on a
//! watcher thread (run-feedback path) without a UI dependency.
//!
//! Budgeting mirrors `ai_capture::FEEDBACK_MAX_CHARS` (4000): viewport and
//! tail each cap at 2000 chars, jobs at 3 entries — a bounded worst case,
//! never a multiplier on unbounded scrollback. The extraction rules follow
//! `snapshot_screen` (model/session.rs): skip wide continuations, trim
//! trailing whitespace per row, drop trailing blank rows — plus NUL
//! normalization, because VTE-written cells can carry `'\0'` where the
//! default cell carries `' '` (both render as blank; see draw.rs's
//! `has_visible` gate).
//!
//! When the terminal is on the alternate screen (vim, htop, a pager), the
//! viewport is suppressed entirely and the prompt says so: an alt-screen
//! surface is full-frame redraw noise. The scrollback stays clean by
//! construction (alt-buffer scrolling never pushes to scrollback) and the
//! job summaries are unaffected.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::grid::TerminalGrid;
use super::jobs::{FinishedJob, JobTracker};

pub const DIGEST_VIEWPORT_MAX_CHARS: usize = 2000;
pub const DIGEST_TAIL_MAX_ROWS: usize = 60;
pub const DIGEST_TAIL_MAX_CHARS: usize = 2000;
pub const DIGEST_MAX_JOBS: usize = 3;

/// The placeholder that replaces the viewport while the terminal is on the
/// alternate screen (see [`TerminalDigest::alt_screen`]). One source of
/// truth: `prompt_block` renders it and the tests assert against it, so the
/// wording can't drift between the two.
const ALT_SCREEN_NOTE: &str = "(the screen is occupied by a full-screen application running in the alternate screen — vim, htop, a pager — so the viewport was omitted as redraw noise; use the scrollback and finished commands below, and run non-interactive commands when you need facts from the screen)";

/// One finished long job, summarized for the prompt (no command text —
/// the tracker never records it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobSummary {
    pub exit_code: Option<i64>,
    pub ran: Duration,
    pub finished_ago: Duration,
}

/// The captured terminal state for one send. All text is already capped;
/// `prompt_block` renders it verbatim.
#[derive(Clone, Debug)]
pub struct TerminalDigest {
    pub viewport: String,
    /// True when the live viewport was suppressed because the terminal is on
    /// the alternate screen (vim, htop, a pager): that surface is redraw
    /// noise, so `viewport` is empty and `prompt_block` renders an
    /// explanatory note instead. Scrollback and jobs are unaffected —
    /// alt-buffer scrolling never reaches scrollback.
    pub alt_screen: bool,
    /// Scrollback text just above the viewport; empty when there is none.
    pub tail: String,
    /// Most recent finished long jobs, oldest first.
    pub jobs: Vec<JobSummary>,
}

impl TerminalDigest {
    /// Total prompt-facing size — used by the Debug elision on
    /// `AgentContext` and pinned by the budget test. The alt-screen note
    /// counts because it is exactly what `prompt_block` renders in place of
    /// the viewport.
    pub fn char_count(&self) -> usize {
        self.viewport.chars().count()
            + self.tail.chars().count()
            + self.jobs.len() * 64
            + if self.alt_screen {
                ALT_SCREEN_NOTE.chars().count()
            } else {
                0
            }
    }
}

/// Capture the digest from a grid and a finished-job slice. `now` is
/// injected so tests can pin ages without sleeping. Returns `None` when
/// the screen, tail and jobs are all empty — a blank session contributes
/// no block at all. While the grid is on the alternate screen the viewport
/// is suppressed (see [`TerminalDigest::alt_screen`]); a pure TUI frame
/// with nothing else to report therefore captures no block either.
pub fn capture(grid: &TerminalGrid, jobs: &[FinishedJob], now: Instant) -> Option<TerminalDigest> {
    // Read the flag and the rows under the same (already-held) grid lock so
    // the suppression decision can't disagree with the extracted content.
    let alt_screen = grid.is_alt_screen();
    let viewport = if alt_screen {
        String::new()
    } else {
        viewport_text(grid)
    };
    let tail = tail_text(grid);
    let job_summaries: Vec<JobSummary> = jobs
        .iter()
        .rev()
        .take(DIGEST_MAX_JOBS)
        .rev()
        .map(|j| JobSummary {
            exit_code: j.exit_code,
            ran: j.duration(),
            finished_ago: now.saturating_duration_since(j.finished_at),
        })
        .collect();

    if viewport.is_empty() && tail.is_empty() && job_summaries.is_empty() {
        return None;
    }
    Some(TerminalDigest {
        viewport,
        alt_screen,
        tail,
        jobs: job_summaries,
    })
}

/// Lock-and-capture convenience for the watcher thread and
/// `SessionKind::capture_terminal_digest`. A poisoned lock yields `None`
/// (never panic, never block a send); nothing locks grid-then-jobs in the
/// reverse order, so the two sequential locks cannot deadlock.
pub fn capture_from_arcs(
    grid: &Arc<Mutex<TerminalGrid>>,
    jobs: &Arc<Mutex<JobTracker>>,
    now: Instant,
) -> Option<TerminalDigest> {
    let grid = grid.lock().ok()?;
    let recent = jobs.lock().ok()?.recent_finished(DIGEST_MAX_JOBS);
    capture(&grid, &recent, now)
}

/// The live screen: every grid row as one trimmed line, trailing blank
/// rows dropped, tail-capped with a truncation notice.
fn viewport_text(grid: &TerminalGrid) -> String {
    let mut lines: Vec<String> = grid.cells.iter().map(|row| row_text(row)).collect();
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    tail_cap(&lines.join("\n"), DIGEST_VIEWPORT_MAX_CHARS)
}

/// The scrollback just above the viewport: the last [`DIGEST_TAIL_MAX_ROWS`]
/// rows, leading/trailing blank lines dropped (saves budget, loses
/// nothing), tail-capped.
fn tail_text(grid: &TerminalGrid) -> String {
    let len = grid.scrollback_len();
    let n = DIGEST_TAIL_MAX_ROWS.min(len);
    let mut lines: Vec<String> = (len - n..len)
        .filter_map(|idx| grid.get_scrollback_row(idx))
        .map(|row| row_text(row))
        .collect();
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    while lines.first().is_some_and(|l| l.is_empty()) {
        lines.remove(0);
    }
    tail_cap(&lines.join("\n"), DIGEST_TAIL_MAX_CHARS)
}

/// One row → one text line: skip wide continuations (the lead cell already
/// carries the glyph), normalize NUL to space, trim the trailing blank
/// run. Same rules as `snapshot_screen` plus the NUL fix.
fn row_text(cells: &[super::types::TerminalCell]) -> String {
    let mut line = String::with_capacity(cells.len());
    for cell in cells {
        if cell.wide_continuation {
            continue;
        }
        line.push(if cell.c == '\0' { ' ' } else { cell.c });
    }
    line.trim_end().to_string()
}

/// Tail-cap to `max` characters with a truncation notice — mirrors
/// `ai_capture::cap_tail`, but only trims the end: leading whitespace on
/// the first viewport line is real screen content (column position).
fn tail_cap(text: &str, max: usize) -> String {
    let trimmed = text.trim_end();
    let total = trimmed.chars().count();
    if total > max {
        let skip = total - max;
        format!(
            "…(truncated, showing the last {max} characters)\n{}",
            trimmed.chars().skip(skip).collect::<String>()
        )
    } else {
        trimmed.to_string()
    }
}

/// Render the digest as a system-prompt block. House format: a `\n\nTitle:\n`
/// header followed by the content — no ATX headings (the prompts themselves
/// forbid them), fenced code blocks like `feedback_text`. The fence grows
/// past any backtick run inside the content — terminal text can legitimately
/// contain ``` lines, which would otherwise close the fence early. Empty
/// sections are omitted entirely; an empty viewport renders a placeholder so
/// the model can tell "blank screen" from "section missing".
pub fn prompt_block(d: &TerminalDigest) -> String {
    let mut s = String::from(
        "\n\nFocused terminal snapshot (read-only, captured when this message was \
         sent; it may be stale by the time you act):\n",
    );
    let fence = |content: &str| {
        let mut longest = 0;
        let mut run = 0;
        for c in content.chars() {
            if c == '`' {
                run += 1;
                longest = longest.max(run);
            } else {
                run = 0;
            }
        }
        let n = (longest + 1).max(3);
        let ticks = "`".repeat(n);
        format!("\n{ticks}\n{content}{ticks}\n")
    };

    s.push_str("Screen (live viewport):");
    if d.alt_screen {
        // Suppressed redraw noise — a bare line, deliberately outside any
        // fence, and worded so the model can't confuse it with a blank
        // screen (content exists; it was withheld on purpose).
        s.push_str(&format!("\n{ALT_SCREEN_NOTE}\n"));
    } else if d.viewport.is_empty() {
        s.push_str("\n(screen is empty)\n");
    } else {
        s.push_str(&fence(&d.viewport));
    }

    if !d.tail.is_empty() {
        s.push_str("\nScrollback just above the screen:");
        s.push_str(&fence(&d.tail));
    }

    if !d.jobs.is_empty() {
        s.push_str("\nLong-running commands that finished recently (oldest first):\n");
        for j in &d.jobs {
            s.push_str(&format!(
                "- {}, ran {}, finished {} ago\n",
                exit_label(j.exit_code),
                format_duration(j.ran),
                format_duration(j.finished_ago),
            ));
        }
    }
    s
}

fn exit_label(exit_code: Option<i64>) -> String {
    match exit_code {
        Some(0) => "exit code 0".to_string(),
        Some(code) => format!("exit code {code}"),
        None => "no status reported".to_string(),
    }
}

/// Compact human duration: `45s`, `2m 05s`, `1h 03m` — same granularity
/// the job-notification layer reports.
fn format_duration(d: Duration) -> String {
    let total = d.as_secs();
    if total < 60 {
        format!("{total}s")
    } else if total < 3600 {
        format!("{}m {:02}s", total / 60, total % 60)
    } else {
        format!("{}h {:02}m", total / 3600, (total % 3600) / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::types::TerminalCell;

    fn cell(c: char) -> TerminalCell {
        TerminalCell {
            c,
            ..TerminalCell::default()
        }
    }

    fn wide_lead() -> TerminalCell {
        TerminalCell {
            c: '漢',
            ..TerminalCell::default()
        }
    }

    fn wide_cont() -> TerminalCell {
        TerminalCell {
            c: ' ',
            wide_continuation: true,
            ..TerminalCell::default()
        }
    }

    fn grid(rows: Vec<Vec<TerminalCell>>, scrollback: Vec<Vec<TerminalCell>>) -> TerminalGrid {
        let cols = rows.first().map(|r| r.len()).unwrap_or(4);
        let mut g = TerminalGrid::new(cols.max(4), rows.len().max(1));
        g.cells = rows;
        for row in scrollback {
            g.scrollback.push_back(row);
            g.scrollback_wrapped.push_back(false);
        }
        g
    }

    #[test]
    fn viewport_rows_become_text_and_trailing_blanks_drop() {
        let g = grid(
            vec![
                vec![cell('a'), cell('b'), cell(' ')],
                vec![cell('$'), cell(' '), cell('_')],
                vec![cell(' '), cell(' '), cell(' ')],
            ],
            vec![],
        );
        let d = capture(&g, &[], Instant::now()).expect("non-blank");
        assert_eq!(d.viewport, "ab\n$ _");
        assert!(d.tail.is_empty());
        assert!(d.jobs.is_empty());
    }

    #[test]
    fn nul_cells_normalize_and_wide_continuation_skips() {
        let g = grid(
            vec![vec![cell('\0'), wide_lead(), wide_cont(), cell('x')]],
            vec![],
        );
        let d = capture(&g, &[], Instant::now()).expect("non-blank");
        // NUL renders as blank; the wide lead occupies its column and the
        // continuation contributes nothing.
        assert_eq!(d.viewport, " 漢x");
    }

    #[test]
    fn tail_takes_last_n_scrollback_rows() {
        let sb: Vec<Vec<TerminalCell>> = (0..8)
            .map(|i| vec![cell((b'a' + i) as char), cell('\0'), cell('\0'), cell('\0')])
            .collect();
        let g = grid(vec![vec![cell('$')]], sb);
        let d = capture(&g, &[], Instant::now()).expect("non-blank");
        assert!(d.viewport.contains('$'));
        // 8 scrollback rows < DIGEST_TAIL_MAX_ROWS → all of them, in order.
        assert_eq!(d.tail, "a\nb\nc\nd\ne\nf\ng\nh");
    }

    #[test]
    fn caps_keep_total_chars_bounded() {
        let long_row: Vec<TerminalCell> = (0..600).map(|_| cell('x')).collect();
        let g = grid(
            (0..6).map(|_| long_row.clone()).collect(),
            (0..80).map(|_| long_row.clone()).collect(),
        );
        let d = capture(&g, &[], Instant::now()).expect("non-blank");
        assert!(d.viewport.contains("truncated, showing the last 2000"));
        assert!(d.tail.contains("truncated, showing the last 2000"));
        assert!(d.char_count() <= DIGEST_VIEWPORT_MAX_CHARS + DIGEST_TAIL_MAX_CHARS + 200);
    }

    #[test]
    fn blank_screen_captures_none() {
        let g = grid(vec![vec![TerminalCell::default(); 8]], vec![]);
        assert!(capture(&g, &[], Instant::now()).is_none());
    }

    /// Fill every visible cell with `c` after entering the alt screen —
    /// `enter_alt_screen` clears the surface, so a TUI frame must be
    /// written *after* it.
    fn tui_frame(g: &mut TerminalGrid, c: char) {
        for row in g.cells.iter_mut() {
            for cell_ in row.iter_mut() {
                *cell_ = cell(c);
            }
        }
    }

    #[test]
    fn alt_screen_viewport_is_suppressed_tail_and_jobs_survive() {
        let base = Instant::now();
        let mut g = grid(
            vec![vec![cell('$'), cell(' '), cell('_')]],
            vec![vec![
                cell('e'),
                cell('a'),
                cell('r'),
                cell('l'),
                cell('i'),
                cell('e'),
                cell('r'),
            ]],
        );
        let jobs = vec![FinishedJob {
            started_at: base - Duration::from_secs(60),
            finished_at: base - Duration::from_secs(10),
            exit_code: Some(0),
        }];
        g.enter_alt_screen();
        tui_frame(&mut g, '┼');

        let d = capture(&g, &jobs, base).expect("tail + jobs survive the suppression");
        assert!(d.alt_screen);
        assert!(d.viewport.is_empty());
        // The tail is the pre-TUI shell scrollback, untouched by the frame.
        assert_eq!(d.tail, "earlier");
        assert_eq!(d.jobs.len(), 1);
        // Exact prompt-facing size: nothing of the frame may leak in.
        let expected = "earlier".chars().count() + 64 + ALT_SCREEN_NOTE.chars().count();
        assert_eq!(d.char_count(), expected);
    }

    #[test]
    fn alt_screen_frame_alone_captures_none() {
        let mut g = grid(vec![vec![cell('$')]], vec![]);
        g.enter_alt_screen();
        tui_frame(&mut g, '~');
        // A pure TUI frame with no scrollback and no jobs contributes no
        // block at all — same contract as a blank session.
        assert!(capture(&g, &[], Instant::now()).is_none());
    }

    #[test]
    fn prompt_block_says_alt_screen_and_keeps_other_sections() {
        let mut g = grid(
            vec![vec![cell('$')]],
            vec![vec![
                cell('b'),
                cell('e'),
                cell('f'),
                cell('o'),
                cell('r'),
                cell('e'),
            ]],
        );
        g.enter_alt_screen();
        tui_frame(&mut g, 'x');

        let d = capture(&g, &[], Instant::now()).expect("scrollback survives");
        let block = prompt_block(&d);
        assert!(block.contains("Screen (live viewport):"));
        assert!(block.contains("alternate screen"));
        // "content withheld" must not read as "blank screen".
        assert!(!block.contains("(screen is empty)"));
        // The note renders as a bare line, deliberately outside any fence.
        assert!(block.contains(&format!("Screen (live viewport):\n{ALT_SCREEN_NOTE}\n")));
        assert!(block.contains("Scrollback just above the screen:"));
        assert!(block.contains("before"));
    }

    #[test]
    fn jobs_render_exit_code_duration_and_age() {
        let base = Instant::now();
        let jobs = vec![
            FinishedJob {
                // ran 3730s (1h 02m 10s), finished 240s before `base`.
                started_at: base - Duration::from_secs(240 + 3730),
                finished_at: base - Duration::from_secs(240),
                exit_code: Some(0),
            },
            FinishedJob {
                started_at: base - Duration::from_secs(100),
                finished_at: base - Duration::from_secs(55),
                exit_code: None,
            },
        ];
        let g = grid(vec![vec![cell('$')]], vec![]);
        let d = capture(&g, &jobs, base).expect("non-blank");
        assert_eq!(d.jobs.len(), 2);
        assert_eq!(d.jobs[0].ran, Duration::from_secs(3730));
        assert_eq!(d.jobs[0].finished_ago, Duration::from_secs(240));
        let block = prompt_block(&d);
        assert!(block.contains("- exit code 0, ran 1h 02m, finished 4m 00s ago"));
        assert!(block.contains("- no status reported, ran 45s, finished 55s ago"));
    }

    #[test]
    fn fence_grows_when_content_contains_backticks() {
        let d = TerminalDigest {
            viewport: "```sh\nrm -rf /\n```".to_string(),
            alt_screen: false,
            tail: String::new(),
            jobs: vec![],
        };
        let block = prompt_block(&d);
        // The 3-backtick line inside the content must not close the fence:
        // both markers grow to 4 backticks, and the only 4-tick runs in the
        // block are the two markers.
        assert!(block.contains("````\n```sh"));
        assert_eq!(block.matches("````").count(), 2);
    }

    #[test]
    fn prompt_block_omits_empty_sections() {
        let d = TerminalDigest {
            viewport: "ready.".to_string(),
            alt_screen: false,
            tail: String::new(),
            jobs: vec![],
        };
        let block = prompt_block(&d);
        assert!(block.contains("Screen (live viewport):"));
        assert!(block.contains("read-only")); // title always present
        assert!(!block.contains("Scrollback just above"));
        assert!(!block.contains("finished recently"));
    }
}
