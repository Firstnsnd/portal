//! # Replay Playback State
//!
//! Toolkit-neutral playback engine for asciicast v2 (`.cast`) recordings:
//! a private [`TerminalGrid`] + VTE parser re-driven through the recorded
//! output events at their original pace. This is a text-stream replay —
//! not video — so the picture stays crisp at any window size and the file
//! stays tiny.
//!
//! State lives on `AppWindow.replay` (via `WindowModel`) so switching away
//! and back keeps the playback position. The renderer in `ui::views::replay_view`
//! reads the fields marked `pub` and drives playback through the methods.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::terminal::cast::{self, CastHeader, CastRecording, EventKind};
use crate::terminal::{CellAttrs, TerminalGrid, VteHandler};

/// Approximate repaint cadence while playing (~30fps).
pub(crate) const TICK_MS: u64 = 33;

/// Playback state for the replay view.
pub struct ReplayState {
    pub path: PathBuf,
    pub recording: CastRecording,
    /// Off-screen grid the recording is replayed into.
    pub grid: TerminalGrid,
    parser: vte::Parser,
    attrs: CellAttrs,
    /// Next event index to apply.
    pub cursor: usize,
    playing: bool,
    pub speed: f32,
    /// Virtual playback clock (seconds into the recording timeline).
    pub virtual_t: f64,
    /// Re-anchoring: (timeline position, wall-clock instant) captured at the
    /// last tick, so `virtual_t = anchor_vt + elapsed * speed` without drift.
    anchor_vt: f64,
    anchor_instant: Instant,
    /// Parse failure (or other fatal problem) shown as a banner.
    pub error: Option<String>,
}

impl ReplayState {
    /// Open a recording. Never fails: a parse error is stored in `error` and
    /// shown as a banner, keeping the view stable.
    pub fn load(path: &std::path::Path) -> Self {
        match cast::parse_cast(path) {
            Ok(recording) => Self {
                path: path.to_path_buf(),
                grid: TerminalGrid::new(
                    (recording.header.width as usize).max(2),
                    (recording.header.height as usize).max(2),
                ),
                parser: vte::Parser::new(),
                attrs: CellAttrs::default(),
                cursor: 0,
                playing: true,
                speed: 1.0,
                virtual_t: 0.0,
                anchor_vt: 0.0,
                anchor_instant: Instant::now(),
                error: None,
                recording,
            },
            Err(e) => Self {
                path: path.to_path_buf(),
                recording: CastRecording {
                    header: CastHeader {
                        version: 2,
                        width: 80,
                        height: 24,
                        timestamp: 0,
                        title: None,
                        portal_host: None,
                    },
                    events: Vec::new(),
                    duration: 0.0,
                },
                grid: TerminalGrid::new(80, 24),
                parser: vte::Parser::new(),
                attrs: CellAttrs::default(),
                cursor: 0,
                playing: false,
                speed: 1.0,
                virtual_t: 0.0,
                anchor_vt: 0.0,
                anchor_instant: Instant::now(),
                error: Some(e),
            },
        }
    }

    /// Apply every event at or before timeline position `t`. Idempotent in
    /// `t`: advancing to an earlier position is a no-op (no scrubbing in v1).
    pub fn apply_until(&mut self, t: f64) {
        let Self {
            grid,
            parser,
            attrs,
            cursor,
            recording,
            ..
        } = self;
        while *cursor < recording.events.len() && recording.events[*cursor].time <= t {
            let event = &recording.events[*cursor];
            match event.kind {
                EventKind::Output => {
                    let mut handler = VteHandler::new(grid, attrs);
                    for &b in event.data.as_bytes() {
                        parser.advance(&mut handler, b);
                    }
                }
                EventKind::Resize => {
                    if let Some((cols, rows)) = parse_size(&event.data) {
                        grid.resize(cols, rows);
                    }
                }
            }
            *cursor += 1;
        }
        self.virtual_t = self.virtual_t.max(t);
    }

    /// Advance playback one frame. Returns the delay until the next repaint,
    /// or `None` when paused or the recording has finished.
    pub fn tick(&mut self) -> Option<Duration> {
        if !self.playing {
            return None;
        }
        if self.cursor >= self.recording.events.len() {
            // All events consumed (or nothing to play).
            self.playing = false;
            self.virtual_t = self.recording.duration.max(self.virtual_t);
            return None;
        }
        let elapsed = self.anchor_instant.elapsed().as_secs_f64() * self.speed as f64;
        self.apply_until(self.anchor_vt + elapsed);
        if self.cursor >= self.recording.events.len() {
            // This frame consumed the final events.
            self.playing = false;
            self.virtual_t = self.recording.duration.max(self.virtual_t);
            return None;
        }
        // Re-anchor so wall-clock multiplication can't accumulate drift.
        self.anchor_vt = self.virtual_t;
        self.anchor_instant = Instant::now();
        Some(Duration::from_millis(TICK_MS))
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// Toggle playback. Pressing play after the recording finished restarts
    /// it from the beginning.
    pub fn toggle_play(&mut self) {
        if self.error.is_some() {
            return;
        }
        if !self.playing && self.cursor >= self.recording.events.len() {
            self.rewind();
            self.playing = true;
            return;
        }
        self.playing = !self.playing;
        if self.playing {
            self.anchor_vt = self.virtual_t;
            self.anchor_instant = Instant::now();
        }
    }

    /// Change playback speed, re-anchoring so the picture doesn't jump.
    pub fn set_speed(&mut self, speed: f32) {
        if self.playing {
            let t =
                self.anchor_vt + self.anchor_instant.elapsed().as_secs_f64() * self.speed as f64;
            self.virtual_t = self.virtual_t.max(t);
            self.anchor_vt = self.virtual_t;
            self.anchor_instant = Instant::now();
        }
        self.speed = speed;
    }

    /// Reset playback to the beginning (fresh grid, fresh parser).
    fn rewind(&mut self) {
        let (cols, rows) = (self.grid.cols, self.grid.rows);
        self.grid = TerminalGrid::new(cols, rows);
        self.parser = vte::Parser::new();
        self.attrs = CellAttrs::default();
        self.cursor = 0;
        self.virtual_t = 0.0;
        self.anchor_vt = 0.0;
        self.anchor_instant = Instant::now();
    }
}

/// `"COLSxROWS"` → `(cols, rows)`; resize events from a recorder always have
/// this shape, but a hand-edited file might not.
fn parse_size(s: &str) -> Option<(usize, usize)> {
    let (cols, rows) = s.split_once('x')?;
    Some((cols.trim().parse().ok()?, rows.trim().parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::cast::CastEvent;

    /// `apply_until` drives the recorded byte stream through a real VTE
    /// parser: events land in the grid in order, only up to the given time.
    #[test]
    fn apply_until_replays_events_in_time_order() {
        let mut state = {
            let rec = CastRecording {
                header: CastHeader {
                    version: 2,
                    width: 20,
                    height: 5,
                    timestamp: 0,
                    title: None,
                    portal_host: None,
                },
                events: vec![
                    CastEvent {
                        time: 0.0,
                        kind: EventKind::Output,
                        data: "hel".into(),
                    },
                    CastEvent {
                        time: 1.0,
                        kind: EventKind::Output,
                        data: "lo".into(),
                    },
                    CastEvent {
                        time: 2.0,
                        kind: EventKind::Output,
                        data: " world".into(),
                    },
                ],
                duration: 2.0,
            };
            ReplayState {
                path: PathBuf::from("test.cast"),
                recording: rec,
                grid: TerminalGrid::new(20, 5),
                parser: vte::Parser::new(),
                attrs: CellAttrs::default(),
                cursor: 0,
                playing: false,
                speed: 1.0,
                virtual_t: 0.0,
                anchor_vt: 0.0,
                anchor_instant: Instant::now(),
                error: None,
            }
        };

        // t=0.5: only the first event.
        state.apply_until(0.5);
        assert_eq!(state.cursor, 1);
        let text: String = state.grid.cells[0].iter().map(|c| c.c).collect();
        assert!(text.starts_with("hel"), "got: {text:?}");

        // t=1.5: second event applied.
        state.apply_until(1.5);
        assert_eq!(state.cursor, 2);
        let text: String = state.grid.cells[0].iter().map(|c| c.c).collect();
        assert!(text.starts_with("hello"), "got: {text:?}");

        // Replaying an earlier time is a no-op (no scrubbing in v1).
        state.apply_until(0.1);
        assert_eq!(state.cursor, 2);

        // Past the end: everything applied.
        state.apply_until(99.0);
        assert_eq!(state.cursor, 3);
        let text: String = state.grid.cells[0].iter().map(|c| c.c).collect();
        assert!(text.starts_with("hello world"), "got: {text:?}");
    }

    #[test]
    fn parse_size_reads_cols_x_rows() {
        assert_eq!(parse_size("100x40"), Some((100, 40)));
        assert_eq!(parse_size(" 80 x 24 "), Some((80, 24)));
        assert_eq!(parse_size("bogus"), None);
        assert_eq!(parse_size("10x"), None);
    }
}
