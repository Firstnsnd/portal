//! Tab management functionality for PortalApp

use super::PortalApp;
use crate::ui::pane::{PaneNode, SplitDirection, Tab};
use crate::ui::types::{
    dialogs::AppView,
    session::{SessionKind, TerminalSession},
};
use portal::config::{classify_auth, classify_proxy, HostEntry};
use portal::ssh::JumpHostInfo;

/// Why a shell could not run in `cwd` — `None` when it could. Two gates,
/// mirroring what the PTY child does: the path must resolve (canonicalize),
/// AND its parent directory must be readable — the child's first act in the
/// new cwd is `open("..")`, and macOS TCC denies the READ on a protected
/// parent (e.g. ~/Documents) while path resolution alone still succeeds,
/// which is what left shells stuck with an unresolvable working directory.
pub fn cwd_access_error(cwd: &str) -> Option<String> {
    let canon = match std::fs::canonicalize(cwd) {
        Ok(c) => c,
        Err(e) => return Some(format!("{cwd}: {e}")),
    };
    let parent = canon.parent().unwrap_or(&canon);
    if let Err(e) = std::fs::File::open(parent) {
        return Some(format!("{}: {}", parent.display(), e));
    }
    None
}

/// Whether a shell could actually run in `cwd`.
pub fn cwd_accessible(cwd: &str) -> bool {
    cwd_access_error(cwd).is_none()
}

impl PortalApp {
    /// Add a new local terminal tab to the main window (index 0)
    pub fn add_tab_local(&mut self) {
        self.add_tab_local_to_window(0)
    }

    /// Add a new local terminal tab to a specific window
    pub fn add_tab_local_to_window(&mut self, window_idx: usize) {
        self.add_local_tab_to_window_in(window_idx, None);
    }

    /// Add a local terminal tab to a specific window, optionally starting the
    /// shell in `cwd` ("New Portal Tab Here"). An inaccessible `cwd` opens the
    /// tab at ~ and raises the authorization dialog instead.
    pub fn add_local_tab_to_window_in(&mut self, window_idx: usize, cwd: Option<&str>) {
        // A permission-denied folder produces a broken shell; surface the
        // authorization dialog and fall back to ~ rather than spawning it.
        // (Probed before the window borrow so the dialog can go on `self`.)
        let mut cwd = cwd;
        let denied = cwd.filter(|c| !cwd_accessible(c)).map(|c| c.to_string());
        if denied.is_some() {
            cwd = None;
        }

        let window = if let Some(w) = self.windows.get_mut(window_idx) {
            w
        } else {
            return;
        };

        let id = window.next_id;
        window.next_id += 1;
        let default_shell = portal::terminal::default_shell_path();
        let tab = Tab {
            id: crate::ui::types::ids::next_id(),
            title: format!("Terminal {}", id),
            sessions: vec![TerminalSession::new_local_in(id, &default_shell, cwd)],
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
        };
        window.tabs.push(tab);
        window.active_tab = window.tabs.len() - 1;
        window.current_view = AppView::Terminal;
        if let Some(path) = denied {
            self.cwd_permission_dialog = Some(crate::ui::types::dialogs::CwdPermissionDialog {
                path,
                window_idx,
                open_window: false,
            });
        }
        self.mark_sessions_dirty();
    }

    /// Open a new native window with a single local terminal tab running in
    /// `cwd` ("New Portal Window Here"). The window renders via
    /// show_viewport_immediate on the next frame. An inaccessible `cwd`
    /// opens the window at ~ and raises the authorization dialog there.
    pub fn open_local_window_here(&mut self, cwd: &str) {
        let default_shell = portal::terminal::default_shell_path();
        let denied = !cwd_accessible(cwd);
        let session_cwd = if denied { None } else { Some(cwd) };
        // Session/tab ids must not collide with any existing window's ids.
        let id = self.windows.iter().map(|w| w.next_id).max().unwrap_or(0);
        let title = session_cwd
            .and_then(|c| std::path::Path::new(c).file_name())
            .map(|n| n.to_string_lossy().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("Terminal {}", id));
        let tab = Tab {
            id: crate::ui::types::ids::next_id(),
            title: title.clone(),
            sessions: vec![TerminalSession::new_local_in(
                id,
                &default_shell,
                session_cwd,
            )],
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
        };
        let viewport_id =
            egui::ViewportId::from_hash_of(format!("window_{}", self.next_viewport_id));
        self.next_viewport_id += 1;
        let window = crate::ui::pane::AppWindow::new_window(viewport_id, tab, id + 1);
        self.egui_host.register_viewport(viewport_id);
        self.windows.push(window);
        if denied {
            self.cwd_permission_dialog = Some(crate::ui::types::dialogs::CwdPermissionDialog {
                path: cwd.to_string(),
                window_idx: self.windows.len() - 1,
                open_window: true,
            });
        }
        self.mark_sessions_dirty();
    }

    pub(crate) fn resolve_jump_host(&self, host: &HostEntry) -> Option<JumpHostInfo> {
        let jump_name = host.jump_host.as_ref()?;
        let jump_entry = self.hosts.iter().find(|h| &h.name == jump_name)?;
        Some(JumpHostInfo {
            host: jump_entry.host.clone(),
            port: jump_entry.port,
            username: TerminalSession::get_effective_username(&jump_entry.username),
            // Classified only; secrets (and the jump proxy password) resolve
            // inside the connect task. A jump host whose credentials are
            // missing fails the connect loudly there instead of being
            // silently bypassed here.
            auth: classify_auth(jump_entry, &self.credentials),
            proxy: classify_proxy(jump_entry),
        })
    }

    /// Add a new SSH terminal tab to the main window (index 0)
    pub fn add_tab_ssh(&mut self, host: &HostEntry) {
        self.add_tab_ssh_to_window(0, host)
    }

    /// Add a new SSH terminal tab to a specific window
    pub fn add_tab_ssh_to_window(&mut self, window_idx: usize, host: &HostEntry) {
        // First, collect all data needed before borrowing windows. Only the
        // cheap classification runs here — secrets load in the connect task.
        let auth = classify_auth(host, &self.credentials);
        let jump = self.resolve_jump_host(host);
        let session = TerminalSession::new_ssh(host, auth, &self.runtime, jump);
        let tab = Tab {
            id: crate::ui::types::ids::next_id(),
            title: TerminalSession::ssh_tab_title(&host.username, &host.name),
            sessions: vec![session],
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
        };
        let window = if let Some(w) = self.windows.get_mut(window_idx) {
            w
        } else {
            return;
        };
        window.tabs.push(tab);
        window.active_tab = window.tabs.len() - 1;
        window.current_view = AppView::Terminal;
        // Mirror the record new_ssh just appended (off-thread) into the
        // in-memory list directly — re-reading the file here raced the
        // background write and paid a full read+parse per connect for a
        // list the append already knows.
        self.connection_history
            .push(TerminalSession::connection_record(host));
        if self.connection_history.len() > 200 {
            let drain_count = self.connection_history.len() - 200;
            self.connection_history.drain(..drain_count);
        }
        self.mark_sessions_dirty();
    }

    /// Split the currently focused pane in a specific window
    pub fn split_focused_pane_in_window(&mut self, window_idx: usize, direction: SplitDirection) {
        // First, extract data from window without mutation
        let (new_id, active_tab, old_idx, ssh_host, resolved_auth) = {
            let window = if let Some(w) = self.windows.get(window_idx) {
                w
            } else {
                return;
            };
            let new_id = window.next_id;
            let active_tab = window.active_tab;
            let tab = &window.tabs[active_tab];
            let old_idx = tab.focused_session;
            let (ssh_host, resolved_auth) = match tab.sessions.get(old_idx).map(|s| &s.kind) {
                Some(SessionKind::Ssh(_, host, auth)) => (Some(host.clone()), Some(auth.clone())),
                _ => (None, None),
            };
            (new_id, active_tab, old_idx, ssh_host, resolved_auth)
        };

        // Create new session (may need self for resolve_jump_host)
        let new_session = if let Some(host) = &ssh_host {
            let auth = resolved_auth.expect("SSH session must have resolved auth");
            let jump = self.resolve_jump_host(host);
            TerminalSession::new_ssh(host, auth, &self.runtime, jump)
        } else {
            let default_shell = portal::terminal::default_shell_path();
            TerminalSession::new_local(new_id, &default_shell)
        };

        // Now mutate window
        let window = if let Some(w) = self.windows.get_mut(window_idx) {
            w
        } else {
            return;
        };
        window.next_id += 1;

        let tab = &mut window.tabs[active_tab];
        tab.sessions.push(new_session);
        let new_idx = tab.sessions.len() - 1;
        tab.layout.replace(
            old_idx,
            PaneNode::Split {
                direction,
                ratio: 0.5,
                first: Box::new(PaneNode::Terminal(old_idx)),
                second: Box::new(PaneNode::Terminal(new_idx)),
            },
        );
        tab.focused_session = new_idx;
        self.mark_sessions_dirty();
    }

    /// Save hosts to disk
    pub fn save_hosts(&self) {
        portal::config::save_hosts(&self.hosts_file, &self.hosts);
    }
}

#[cfg(test)]
mod tests {
    use super::cwd_accessible;

    #[test]
    fn cwd_accessible_rejects_missing_paths() {
        let dir = std::env::temp_dir().join("portal-cwd-probe-test");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(cwd_accessible(&dir.to_string_lossy()));
        // Nonexistent: canonicalize fails → shell would start at ~ + dialog.
        assert!(!cwd_accessible(&dir.join("nope").to_string_lossy()));
        std::fs::remove_dir(&dir).unwrap();
    }
}
