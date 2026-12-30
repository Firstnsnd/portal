//! # Stable process-local ids
//!
//! One global counter allocates ids for both tabs (`portal_ui::ui::pane::Tab`)
//! and terminal sessions (`portal_ui::ui::types::session::TerminalSession`) so
//! every addressable object in the process has a unique number the AI
//! assistant can refer to. Ids are NOT persisted: session restore assigns
//! fresh ids, and a closed tab's id is never reused within the same run.
//!
//! This is deliberately separate from `AppWindow::next_id`, which numbers PTY
//! spawns for tab titles ("Terminal 7") and stays per-window.

use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Allocate the next process-unique id. Monotonically increasing; never
/// reused.
pub fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_strictly_increasing() {
        // Other tests may have advanced the global counter already, so only
        // relative order and uniqueness hold — not absolute values.
        let a = next_id();
        let b = next_id();
        let c = next_id();
        assert!(a < b && b < c, "ids must strictly increase: {a}, {b}, {c}");
    }
}
