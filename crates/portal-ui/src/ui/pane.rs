//! # Split Pane Layout — Window Shell
//!
//! The egui-side half of the window: identity (viewport), input quirks
//! (IME), tab-drag animation state, and the [`AppWindow`] shell that derefs
//! to the domain model ([`portal::model::window::WindowModel`], where tabs,
//! pane trees, dialogs, and SFTP state live — see `portal::model::pane`).
//!
//! `split_rect` divides a rectangle into two sub-rectangles based on
//! direction and ratio, accounting for a 2-pixel divider gap.

use eframe::egui;

use portal::model::sftp_types::{SftpPanel, SftpSide};
use portal::model::window::WindowModel;

// Domain pane/tab types moved to the lib (`portal::model::pane`); these
// re-exports keep the old `ui::pane::…` paths working.
pub use portal::model::pane::{PaneAction, PaneNode, SplitDirection, Tab, TabDragState};

/// Split a rect into two parts based on direction and ratio
pub fn split_rect(
    rect: egui::Rect,
    direction: SplitDirection,
    ratio: f32,
) -> (egui::Rect, egui::Rect) {
    let gap = 2.0; // divider width
    match direction {
        SplitDirection::Horizontal => {
            let split_x = rect.min.x + rect.width() * ratio - gap / 2.0;
            (
                egui::Rect::from_min_max(rect.min, egui::pos2(split_x, rect.max.y)),
                egui::Rect::from_min_max(egui::pos2(split_x + gap, rect.min.y), rect.max),
            )
        }
        SplitDirection::Vertical => {
            let split_y = rect.min.y + rect.height() * ratio - gap / 2.0;
            (
                egui::Rect::from_min_max(rect.min, egui::pos2(rect.max.x, split_y)),
                egui::Rect::from_min_max(egui::pos2(rect.min.x, split_y + gap), rect.max),
            )
        }
    }
}

/// A window containing one or more tabs: the egui shell (viewport identity)
/// around the domain [`WindowModel`]. Field access derefs, so `window.tabs`
/// etc. keep working unchanged. Note: within a single expression, fields
/// reached through this Deref don't participate in the borrow checker's
/// field-level disjointness — mixed accesses need a `let m = &mut window.m;`
/// hoist (see render sites in `app::window_content`).
pub struct AppWindow {
    pub viewport_id: egui::ViewportId,
    /// Domain model: tabs, dialogs, SFTP, replay, notifications, IME state,
    /// tab-drag animation.
    pub m: WindowModel,
}

impl std::ops::Deref for AppWindow {
    type Target = WindowModel;

    fn deref(&self) -> &Self::Target {
        &self.m
    }
}

impl std::ops::DerefMut for AppWindow {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.m
    }
}

impl AppWindow {
    /// egui Id of the AI composer's TextEdit, scoped to this window's
    /// viewport so detached windows can't collide. The terminal panes query
    /// it to decide when to stand down from re-claiming keyboard focus.
    pub fn ai_composer_id(&self) -> egui::Id {
        egui::Id::new("ai_composer").with(self.viewport_id)
    }

    /// Opaque token for the port surface (`portal::ui_port`): agent
    /// session-control requests and notification activations name this
    /// window by it. Derived from the viewport id — egui keeps the only
    /// stored identity, and the u64 key matches the one already stamped
    /// into `notify::Activation.viewport_key`.
    pub fn token(&self) -> portal::ui_port::WindowToken {
        portal::ui_port::WindowToken(self.viewport_id.0.value())
    }

    /// Deliver an async remote file read to the embedded editor that
    /// requested it. Safe no-op when the editor was closed (or replaced by
    /// another file) mid-flight.
    pub fn sftp_editor_deliver_file_content(
        &mut self,
        panel: SftpPanel,
        path: String,
        data: Vec<u8>,
    ) {
        let slot = match panel.side() {
            SftpSide::Left => &mut self.sftp_editor_left,
            SftpSide::Right => &mut self.sftp_editor_right,
        };
        let Some(editor) = slot.as_mut() else { return };
        if !editor.loading || editor.panel != panel {
            return;
        }
        match String::from_utf8(data) {
            Ok(text) => {
                editor.content = text.clone();
                editor.original_content = text;
                editor.file_path = path;
                editor.loading = false;
            }
            Err(_) => {
                editor.error = "Not valid UTF-8".to_string();
                editor.loading = false;
            }
        }
    }

    /// Deliver a "file exceeds the 10 MB read cap" reply to the requesting
    /// editor (same routing rules as [`Self::sftp_editor_deliver_file_content`]).
    pub fn sftp_editor_deliver_file_too_large(&mut self, panel: SftpPanel, size: u64) {
        let slot = match panel.side() {
            SftpSide::Left => &mut self.sftp_editor_left,
            SftpSide::Right => &mut self.sftp_editor_right,
        };
        let Some(editor) = slot.as_mut() else { return };
        if !editor.loading || editor.panel != panel {
            return;
        }
        editor.loading = false;
        editor.error = format!("File too large ({} bytes)", size);
    }

    /// Create a fresh window around a single tab with fresh SFTP/dialog state.
    /// Used for the root window at startup, for detached tabs, and for
    /// "New Portal Window Here".
    pub fn new_window(viewport_id: egui::ViewportId, tab: Tab, next_id: usize) -> Self {
        Self {
            viewport_id,
            m: WindowModel::new(tab, next_id),
        }
    }
}

/// Minimal Tab for tests in other modules (pane-local tests use
/// [`create_test_tab`], which delegates here).
#[cfg(test)]
pub(crate) fn test_tab(title: &str) -> Tab {
    Tab {
        id: crate::ui::types::ids::next_id(),
        title: title.to_string(),
        sessions: vec![],
        layout: PaneNode::Terminal(0),
        focused_session: 0,
        broadcast_enabled: false,
        tools_drawer_open: false,
        tools_tab: 0,
        pending_snippet: None,
        skills_cache: None,
        ai_chat: std::sync::Arc::new(std::sync::Mutex::new(
            crate::ui::state::ai_chat::AiChatState::default(),
        )),
        pending_ai_command: None,
        pending_ai_reconnect: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use portal::model::sftp_types::SftpEmbeddedEditor;

    /// Helper to create a minimal Tab for testing
    fn create_test_tab(title: &str) -> Tab {
        test_tab(title)
    }

    #[test]
    fn test_tab_default_tools_drawer_closed() {
        let tab = create_test_tab("Test Tab");
        assert!(
            !tab.tools_drawer_open,
            "New tabs should have tools drawer closed by default"
        );
    }

    #[test]
    fn test_tools_drawer_state_per_tab() {
        // Create two tabs
        let mut tab_a = create_test_tab("Tab A");
        let mut tab_b = create_test_tab("Tab B");

        // Open tools drawer on Tab A only
        tab_a.tools_drawer_open = true;
        assert!(
            tab_a.tools_drawer_open,
            "Tab A should have tools drawer open"
        );
        assert!(!tab_b.tools_drawer_open, "Tab B should remain closed");

        // Close Tab A's drawer
        tab_a.tools_drawer_open = false;
        assert!(!tab_a.tools_drawer_open, "Tab A should now be closed");

        // Open Tab B's drawer
        tab_b.tools_drawer_open = true;
        assert!(
            tab_b.tools_drawer_open,
            "Tab B should have tools drawer open"
        );
        assert!(!tab_a.tools_drawer_open, "Tab A should remain closed");
    }

    #[test]
    fn test_snippet_drawer_state_preserved_on_tab_switch() {
        // Simulate multiple tabs with independent drawer states
        let mut tabs = [
            create_test_tab("Tab 1"),
            create_test_tab("Tab 2"),
            create_test_tab("Tab 3"),
        ];

        // Open drawer on tabs 0 and 2, leave tab 1 closed
        tabs[0].tools_drawer_open = true;
        tabs[2].tools_drawer_open = true;

        // Simulate switching tabs and verifying states are preserved
        let active_tab = 0;
        assert!(
            tabs[active_tab].tools_drawer_open,
            "Tab 0 should have drawer open"
        );

        let active_tab = 1;
        assert!(
            !tabs[active_tab].tools_drawer_open,
            "Tab 1 should have drawer closed"
        );

        let active_tab = 2;
        assert!(
            tabs[active_tab].tools_drawer_open,
            "Tab 2 should have drawer open"
        );

        // Switch back to tab 0
        let active_tab = 0;
        assert!(
            tabs[active_tab].tools_drawer_open,
            "Tab 0 drawer should still be open after switching"
        );
    }

    #[test]
    fn test_multiple_tabs_independent_state() {
        // Create a vector of tabs
        let mut tabs: Vec<Tab> = (0..5)
            .map(|i| {
                let mut tab = create_test_tab(&format!("Tab {}", i));
                // Alternate drawer states
                tab.tools_drawer_open = i % 2 == 0;
                tab
            })
            .collect();

        // Verify each tab maintains its independent state
        for (i, tab) in tabs.iter().enumerate() {
            let expected_open = i % 2 == 0;
            assert_eq!(
                tab.tools_drawer_open,
                expected_open,
                "Tab {} should have drawer {}",
                i,
                if expected_open { "open" } else { "closed" }
            );
        }

        // Modify one tab's state
        tabs[2].tools_drawer_open = false;

        // Verify other tabs are unaffected
        assert!(tabs[0].tools_drawer_open, "Tab 0 should be unaffected");
        assert!(!tabs[1].tools_drawer_open, "Tab 1 should be unaffected");
        assert!(!tabs[2].tools_drawer_open, "Tab 2 should now be closed");
        assert!(
            !tabs[3].tools_drawer_open,
            "Tab 3 should be unaffected (was closed originally)"
        );
        assert!(tabs[4].tools_drawer_open, "Tab 4 should be unaffected");
    }

    fn make_loading_editor(panel: SftpPanel) -> SftpEmbeddedEditor {
        SftpEmbeddedEditor {
            panel,
            file_path: "/srv/a.txt".to_string(),
            file_name: "a.txt".to_string(),
            directory: "/srv".to_string(),
            content: String::new(),
            original_content: String::new(),
            loading: true,
            error: String::new(),
            confirm_close: false,
        }
    }

    #[test]
    fn test_sftp_editor_delivery_routes_by_side() {
        let mut window = AppWindow::new_window(
            egui::ViewportId(egui::Id::new("test-editor-win")),
            create_test_tab("Tab 1"),
            1,
        );
        window.sftp_editor_left = Some(make_loading_editor(SftpPanel::LeftRemote));

        // The matching payload lands in the left slot.
        window.sftp_editor_deliver_file_content(
            SftpPanel::LeftRemote,
            "/srv/a.txt".to_string(),
            b"hello".to_vec(),
        );
        {
            let ed = window.sftp_editor_left.as_ref().unwrap();
            assert_eq!(ed.content, "hello");
            assert_eq!(ed.original_content, "hello");
            assert_eq!(ed.file_path, "/srv/a.txt");
            assert!(!ed.loading);
            assert!(!ed.is_dirty());
        }

        // A payload for the other side's remote panel must not touch it.
        window.sftp_editor_deliver_file_content(
            SftpPanel::RightRemote,
            "/x".to_string(),
            b"nope".to_vec(),
        );
        assert_eq!(window.sftp_editor_left.as_ref().unwrap().content, "hello");
        assert!(window.sftp_editor_right.is_none());

        // A non-loading editor ignores further deliveries.
        window.sftp_editor_deliver_file_content(
            SftpPanel::LeftRemote,
            "/srv/a.txt".to_string(),
            b"late".to_vec(),
        );
        assert_eq!(window.sftp_editor_left.as_ref().unwrap().content, "hello");

        // Closed editor → delivery is a safe no-op (no panic).
        window.sftp_editor_left = None;
        window.sftp_editor_deliver_file_content(
            SftpPanel::LeftRemote,
            "/srv/a.txt".to_string(),
            b"boom".to_vec(),
        );
        assert!(window.sftp_editor_left.is_none());
    }

    #[test]
    fn test_sftp_editor_too_large_delivery() {
        let mut window = AppWindow::new_window(
            egui::ViewportId(egui::Id::new("test-editor-win2")),
            create_test_tab("Tab 1"),
            1,
        );
        window.sftp_editor_right = Some(make_loading_editor(SftpPanel::RightRemote));

        window.sftp_editor_deliver_file_too_large(SftpPanel::RightRemote, 12_582_912);
        {
            let ed = window.sftp_editor_right.as_ref().unwrap();
            assert!(!ed.loading);
            assert!(ed.error.contains("File too large"), "error: {}", ed.error);
            assert!(ed.error.contains("12582912"), "error: {}", ed.error);
        }

        // Mismatched panel is ignored.
        window.sftp_editor_deliver_file_too_large(SftpPanel::LeftRemote, 1);
        assert!(!window
            .sftp_editor_right
            .as_ref()
            .unwrap()
            .error
            .contains("(1 bytes)"));
    }
}
