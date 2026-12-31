//! # Pane & Tab Domain Model
//!
//! Toolkit-neutral half of the split-pane layout system (the egui-side
//! geometry and drag state live in `ui::pane`). This module implements a
//! recursive pane tree layout that supports:
//! - **Horizontal splits**: Left/right panes
//! - **Vertical splits**: Top/bottom panes
//! - **Unlimited nesting**: Recursive split depth
//! - **Dynamic restructuring**: Add/remove panes at runtime
//!
//! ## Data Structures
//!
//! ### PaneNode
//!
//! The core data structure representing the pane tree:
//!
//! ```text
//! PaneNode::Terminal(session_id)  // Leaf node - actual terminal
//! PaneNode::Split {               // Internal node - split pane
//!     direction: Horizontal/Vertical,
//!     ratio: 0.0-1.0,             // Split position (0.5 = center)
//!     first: Box<PaneNode>,      // Left or top child
//!     second: Box<PaneNode>,     // Right or bottom child
//! }
//! ```
//!
//! ### Example Tree
//!
//! ```text
//! Split(Vertical, 0.6)           // Top 60%, Bottom 40%
//! ├── Split(Horizontal, 0.5)     // Top half split 50/50
//! │   ├── Terminal(0)             // Top-left pane
//! │   └── Terminal(1)             // Top-right pane
//! └── Terminal(2)                 // Bottom pane
//! ```
//!
//! ## Operations
//!
//! ### replace
//! Replace a terminal node with another node (used for closing panes).
//!
//! ### remove
//! Remove a terminal node and collapse the tree:
//! - If removing from a split, collapse to the remaining child
//! - If only one child remains, replace the split with that child
//! - If removing the root, return None (drop entire tree)
//!
//! ### decrement_indices_above
//! After removing a session, decrement all higher indices to maintain continuity.
//!
//! ### offset_indices
//! Add offset to all indices (used when merging tabs).

use crate::model::ai_chat::AiChatState;
use crate::model::session::TerminalSession;

/// Split direction for pane layout
#[derive(Clone, Copy, PartialEq)]
pub enum SplitDirection {
    Horizontal, // left | right
    Vertical,   // top / bottom
}

/// Pane layout tree node
#[derive(Clone)]
pub enum PaneNode {
    Terminal(usize), // session index
    Split {
        direction: SplitDirection,
        ratio: f32,
        first: Box<PaneNode>,
        second: Box<PaneNode>,
    },
}

impl PaneNode {
    /// Replace a Terminal(target) with a new node
    pub fn replace(&mut self, target: usize, replacement: PaneNode) -> bool {
        match self {
            PaneNode::Terminal(idx) if *idx == target => {
                *self = replacement;
                true
            }
            PaneNode::Split { first, second, .. } => {
                first.replace(target, replacement.clone()) || second.replace(target, replacement)
            }
            _ => false,
        }
    }

    /// Remove Terminal(target) from the tree. Returns the node that should
    /// replace self: None means self was the target and should be dropped by caller.
    pub fn remove(self, target: usize) -> Option<PaneNode> {
        match self {
            PaneNode::Terminal(idx) => {
                if idx == target {
                    None
                } else {
                    Some(PaneNode::Terminal(idx))
                }
            }
            PaneNode::Split {
                direction,
                ratio,
                first,
                second,
            } => {
                match first.remove(target) {
                    None => Some(*second), // first was removed → collapse to second
                    Some(new_first) => {
                        match second.remove(target) {
                            None => Some(new_first), // second was removed → collapse to first
                            Some(new_second) => Some(PaneNode::Split {
                                direction,
                                ratio,
                                first: Box::new(new_first),
                                second: Box::new(new_second),
                            }),
                        }
                    }
                }
            }
        }
    }

    /// Decrement all Terminal indices that are strictly greater than `threshold`.
    /// Call after removing session at index `threshold` from the sessions vec.
    pub fn decrement_indices_above(&mut self, threshold: usize) {
        match self {
            PaneNode::Terminal(idx) => {
                if *idx > threshold {
                    *idx -= 1;
                }
            }
            PaneNode::Split { first, second, .. } => {
                first.decrement_indices_above(threshold);
                second.decrement_indices_above(threshold);
            }
        }
    }

    /// Add `offset` to all Terminal indices in this subtree.
    /// Used when merging another tab's layout into this one.
    pub fn offset_indices(&mut self, offset: usize) {
        match self {
            PaneNode::Terminal(idx) => {
                *idx += offset;
            }
            PaneNode::Split { first, second, .. } => {
                first.offset_indices(offset);
                second.offset_indices(offset);
            }
        }
    }
}

/// Action triggered from within a terminal pane
#[derive(Clone, Copy)]
pub enum PaneAction {
    Focus,
    SplitHorizontal,
    SplitVertical,
    ClosePane,
    ToggleBroadcast,
    /// Start/stop asciicast recording on the pane's session
    ToggleRecording,
    /// Open the replay library filtered to the pane session's host
    ViewHostRecordings,
    /// Pick a local file and ZMODEM-upload it into this pane's session
    /// (hidden on platforms without the engine — see `terminal::zmodem`)
    ZmodemUpload,
    /// Open the remote-path prompt for a ZMODEM download into this pane
    ZmodemDownload,
    /// Cancel the active ZMODEM transfer / dismiss its status chip
    ZmodemCancel,
    /// Hand the pane's selected text to the AI assistant composer (prefill;
    /// the dispatcher re-extracts the selection with `selected_text_of`)
    SendSelectionToAi,
    /// Remove old SSH host key from known_hosts
    RemoveHostKey,
    /// Reconnect a disconnected SSH session
    Reconnect,
}

/// A workspace tab: one or more split panes sharing a single tab entry.
pub struct Tab {
    /// Stable process-unique id for AI addressing (see `model::ids`).
    /// Not persisted; session restore assigns fresh ids.
    pub id: u64,
    pub title: String,
    pub sessions: Vec<TerminalSession>,
    pub layout: PaneNode,
    pub focused_session: usize,
    pub broadcast_enabled: bool,
    /// Whether the unified tools drawer (broadcast + snippets + metrics) is open
    pub tools_drawer_open: bool,
    /// Which tools-drawer content tab is active (see the arms below).
    pub tools_tab: u8, // 0=Metrics 1=Snippets 2=Tunnels 3=Skills
    /// Cached LOCAL file-skill listing for the tools drawer's Skills tab
    /// with its scan time (a 2 s TTL governs rescans). `None` = the tab has
    /// not opened the Skills tab yet — no disk I/O until then.
    pub skills_cache: Option<(
        std::time::Instant,
        Vec<crate::agent::skill_files::SkillFile>,
    )>,
    /// Pending snippet command to execute on next frame (after drawer closes and PTY resizes)
    pub pending_snippet: Option<String>,
    /// AI chat state + draggable orb for this tab.
    pub ai_chat: std::sync::Arc<std::sync::Mutex<AiChatState>>,
    /// Command queued by the AI drawer to run on the next frame.
    pub pending_ai_command: Option<String>,
    /// Reconnect requested by the AI drawer's disconnected-session hint —
    /// consumed next frame through the same guarded path as the terminal
    /// reconnect banner (`gate_reconnect`, so protected hosts still ask the
    /// owner to verify).
    pub pending_ai_reconnect: bool,
}

/// Per-tab animation state for smooth reordering
#[derive(Clone, Default)]
pub struct TabAnimation {
    /// Current X offset (animation progress)
    current_offset: f32,
    /// Target X offset (where we want to be)
    target_offset: f32,
    /// Start X offset (where animation began)
    start_offset: f32,
    /// Animation start time
    start_time: Option<f64>,
}

/// Drag state for tab ghost visualization
#[derive(Clone, Default)]
pub struct TabDragState {
    pub source_index: Option<usize>,
    pub target_index: Option<usize>,
    pub ghost_title: String,
    /// Ghost size as `(width, height)` in UI points — toolkit-neutral; the
    /// tab renderer converts to its own size type.
    pub ghost_size: (f32, f32),
    /// Insert position: true = insert before target, false = insert after target
    pub insert_before: bool,
    /// true = merge tabs, false = reorder tabs
    pub is_merge: bool,
    /// Per-tab animation states (index in this vec = tab index)
    tab_animations: Vec<TabAnimation>,
}

impl TabDragState {
    /// Ensure animations vector has correct size
    pub fn ensure_size(&mut self, tab_count: usize) {
        while self.tab_animations.len() < tab_count {
            self.tab_animations.push(TabAnimation::default());
        }
        while self.tab_animations.len() > tab_count {
            self.tab_animations.pop();
        }
    }

    /// Update animation target for a specific tab
    pub fn set_target_offset(&mut self, tab_index: usize, offset: f32, current_time: f64) {
        if tab_index < self.tab_animations.len() {
            let anim = &mut self.tab_animations[tab_index];
            if anim.target_offset != offset {
                anim.start_offset = anim.current_offset;
                anim.target_offset = offset;
                anim.start_time = Some(current_time);
            }
        }
    }

    /// Get current animated offset for a tab
    pub fn get_offset(&mut self, tab_index: usize, current_time: f64) -> f32 {
        if tab_index >= self.tab_animations.len() {
            return 0.0;
        }
        let anim = &mut self.tab_animations[tab_index];
        if let Some(start_time) = anim.start_time {
            let elapsed = (current_time - start_time) as f32;
            let duration = 0.25; // 250ms for snappy but smooth animation
            let progress = (elapsed / duration).min(1.0);

            // Ease-out cubic: fast start, slow end
            let eased = 1.0 - (1.0 - progress).powi(3);

            anim.current_offset =
                anim.start_offset + (anim.target_offset - anim.start_offset) * eased;

            if progress >= 1.0 {
                anim.start_time = None; // Animation complete
            }
        } else {
            anim.current_offset = anim.target_offset;
        }
        anim.current_offset
    }

    /// Reset all animations
    pub fn reset(&mut self) {
        self.source_index = None;
        self.target_index = None;
        self.ghost_title.clear();
        self.ghost_size = (0.0, 0.0);
        self.insert_before = true;
        self.is_merge = false;
        for anim in &mut self.tab_animations {
            anim.current_offset = 0.0;
            anim.target_offset = 0.0;
            anim.start_offset = 0.0;
            anim.start_time = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── PaneNode lifecycle tests ──────────────────────────────────────────
    //
    // These tests verify the pane tree operations used when closing sessions
    // and managing split layouts. Regressions here cause zombie panes,
    // index corruption, and crash-on-close bugs.

    /// remove(Terminal(N)) on a single terminal returns None.
    #[test]
    fn test_pane_node_remove_single_terminal() {
        let node = PaneNode::Terminal(0);
        let result = node.remove(0);
        assert!(
            result.is_none(),
            "Removing the only terminal must return None"
        );
    }

    /// remove(Terminal(N)) on a different terminal returns Some(Terminal(N)).
    #[test]
    fn test_pane_node_remove_wrong_terminal() {
        let node = PaneNode::Terminal(5);
        let result = node.remove(3);
        assert!(
            matches!(result, Some(PaneNode::Terminal(5))),
            "Removing a non-matching terminal must return the original node"
        );
    }

    /// remove on a Split collapses to the surviving child.
    #[test]
    fn test_pane_node_remove_from_split_collapses() {
        // Split(Terminal(0), Terminal(1))
        let split = PaneNode::Split {
            direction: SplitDirection::Horizontal,
            ratio: 0.5,
            first: Box::new(PaneNode::Terminal(0)),
            second: Box::new(PaneNode::Terminal(1)),
        };

        // Remove first child → collapses to second
        let result = split.remove(0);
        assert!(
            matches!(result, Some(PaneNode::Terminal(1))),
            "Removing first child must collapse to second"
        );

        // Remove second child → collapses to first
        let split = PaneNode::Split {
            direction: SplitDirection::Horizontal,
            ratio: 0.5,
            first: Box::new(PaneNode::Terminal(0)),
            second: Box::new(PaneNode::Terminal(1)),
        };
        let result = split.remove(1);
        assert!(
            matches!(result, Some(PaneNode::Terminal(0))),
            "Removing second child must collapse to first"
        );
    }

    /// remove on a deep tree removes the target and collapses correctly.
    #[test]
    fn test_pane_node_remove_deep_tree() {
        //     Split
        //    /     \
        //  T(0)   Split
        //         /    \
        //       T(1)  T(2)
        let tree = PaneNode::Split {
            direction: SplitDirection::Vertical,
            ratio: 0.5,
            first: Box::new(PaneNode::Terminal(0)),
            second: Box::new(PaneNode::Split {
                direction: SplitDirection::Horizontal,
                ratio: 0.5,
                first: Box::new(PaneNode::Terminal(1)),
                second: Box::new(PaneNode::Terminal(2)),
            }),
        };

        // Remove T(1) → right side collapses to T(2)
        let result = tree.remove(1);
        assert!(result.is_some(), "remove(1) must return Some");
        let tree = result.unwrap();
        // Should be Split(T(0), T(2))
        match &tree {
            PaneNode::Split { first, second, .. } => {
                assert!(
                    matches!(**first, PaneNode::Terminal(0)),
                    "first must be T(0)"
                );
                assert!(
                    matches!(**second, PaneNode::Terminal(2)),
                    "second must be T(2)"
                );
            }
            _ => panic!("Expected Split, got Terminal"),
        }
    }

    /// decrement_indices_above shifts indices > threshold down by 1.
    #[test]
    fn test_pane_node_decrement_indices_above() {
        let mut tree = PaneNode::Split {
            direction: SplitDirection::Horizontal,
            ratio: 0.5,
            first: Box::new(PaneNode::Terminal(0)),
            second: Box::new(PaneNode::Split {
                direction: SplitDirection::Vertical,
                ratio: 0.5,
                first: Box::new(PaneNode::Terminal(2)),
                second: Box::new(PaneNode::Terminal(4)),
            }),
        };

        // After removing session at index 1, decrement indices > 1
        tree.decrement_indices_above(1);

        // Index 0 → unchanged, Index 2 → 1, Index 4 → 3
        match &tree {
            PaneNode::Split { first, second, .. } => {
                assert!(
                    matches!(**first, PaneNode::Terminal(0)),
                    "Index 0 unchanged"
                );
                match &**second {
                    PaneNode::Split { first, second, .. } => {
                        assert!(matches!(**first, PaneNode::Terminal(1)), "Index 2 → 1");
                        assert!(matches!(**second, PaneNode::Terminal(3)), "Index 4 → 3");
                    }
                    _ => panic!("Expected nested Split"),
                }
            }
            _ => panic!("Expected Split"),
        }
    }

    /// decrement_indices_above does not affect indices <= threshold.
    #[test]
    fn test_pane_node_decrement_preserves_lower_indices() {
        let mut tree = PaneNode::Split {
            direction: SplitDirection::Horizontal,
            ratio: 0.5,
            first: Box::new(PaneNode::Terminal(0)),
            second: Box::new(PaneNode::Terminal(1)),
        };

        tree.decrement_indices_above(5);

        // No indices > 5, nothing changes
        assert!(matches!(tree, PaneNode::Split { .. }));
    }

    /// replace(Terminal(N), new_node) correctly substitutes the target.
    #[test]
    fn test_pane_node_replace_target() {
        let mut tree = PaneNode::Split {
            direction: SplitDirection::Horizontal,
            ratio: 0.5,
            first: Box::new(PaneNode::Terminal(0)),
            second: Box::new(PaneNode::Terminal(1)),
        };

        let replaced = tree.replace(1, PaneNode::Terminal(99));
        assert!(replaced, "replace must return true when target is found");

        // Verify the replacement took effect
        match &tree {
            PaneNode::Split { first, second, .. } => {
                assert!(matches!(**first, PaneNode::Terminal(0)));
                assert!(matches!(**second, PaneNode::Terminal(99)));
            }
            _ => panic!("Expected Split"),
        }
    }

    /// replace returns false when target is not in the tree.
    #[test]
    fn test_pane_node_replace_not_found() {
        let mut tree = PaneNode::Terminal(0);
        let replaced = tree.replace(99, PaneNode::Terminal(1));
        assert!(!replaced, "replace must return false when target not found");
    }

    /// offset_indices adds offset to all terminal indices.
    #[test]
    fn test_pane_node_offset_indices() {
        let mut tree = PaneNode::Split {
            direction: SplitDirection::Horizontal,
            ratio: 0.5,
            first: Box::new(PaneNode::Terminal(0)),
            second: Box::new(PaneNode::Terminal(1)),
        };

        tree.offset_indices(5);

        match &tree {
            PaneNode::Split { first, second, .. } => {
                assert!(matches!(**first, PaneNode::Terminal(5)));
                assert!(matches!(**second, PaneNode::Terminal(6)));
            }
            _ => panic!("Expected Split"),
        }
    }

    /// Full lifecycle: split, remove, decrement — simulates closing a pane.
    #[test]
    fn test_pane_lifecycle_close_focused_pane() {
        // Start: Split(T(0), T(1)) — two panes, focused on T(1)
        let mut tree = PaneNode::Split {
            direction: SplitDirection::Horizontal,
            ratio: 0.5,
            first: Box::new(PaneNode::Terminal(0)),
            second: Box::new(PaneNode::Terminal(1)),
        };

        // Step 1: Remove T(1)
        let new_tree = tree.remove(1);
        assert!(
            matches!(new_tree, Some(PaneNode::Terminal(0))),
            "After closing T(1), tree must collapse to T(0)"
        );
        tree = new_tree.unwrap();

        // Step 2: decrement_indices_above(1) — no-op since tree has only T(0)
        tree.decrement_indices_above(1);
        assert!(matches!(tree, PaneNode::Terminal(0)));
    }

    /// Full lifecycle with 3 sessions: close middle, verify indices adjust.
    #[test]
    fn test_pane_lifecycle_close_middle_session() {
        // Split(T(0), Split(T(1), T(2)))
        let mut tree = PaneNode::Split {
            direction: SplitDirection::Horizontal,
            ratio: 0.5,
            first: Box::new(PaneNode::Terminal(0)),
            second: Box::new(PaneNode::Split {
                direction: SplitDirection::Vertical,
                ratio: 0.5,
                first: Box::new(PaneNode::Terminal(1)),
                second: Box::new(PaneNode::Terminal(2)),
            }),
        };

        // Close session 1 (middle)
        let new_tree = tree.remove(1);
        tree = new_tree.expect("remove must return Some for multi-node tree");
        tree.decrement_indices_above(1);

        // Expected: Split(T(0), T(1)) — T(2) shifted down to T(1)
        match &tree {
            PaneNode::Split { first, second, .. } => {
                assert!(matches!(**first, PaneNode::Terminal(0)));
                assert!(
                    matches!(**second, PaneNode::Terminal(1)),
                    "Index 2 must be decremented to 1 after removing session at index 1"
                );
            }
            _ => panic!("Tree must remain a Split after closing one of 3 panes"),
        }
    }
}
