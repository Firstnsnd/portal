//! Window content rendering - unified for both main and detached windows
//!
//! This module provides a single `render_window_content()` function that
//! renders all UI elements for any window (main or detached).
//!
//! When adding new features, you only need to modify this file and the
//! AppWindow data structure - no need to update separate rendering logic.

use eframe::egui;

use crate::ui::pane::{PaneNode, SplitDirection, Tab};
use crate::ui::pane_view::ViewActions;
use crate::ui::types::session::TerminalSession;
use crate::ui::views::tab_view::TabBarAction;
use portal::config;

use super::PortalApp;

/// Pending actions from window content rendering that need deferred processing
#[derive(Default)]
pub struct WindowContentResult {
    /// Tabs to detach from windows (window_idx, tab_idx)
    pub pending_detach: Vec<(usize, usize)>,
}

impl PortalApp {
    pub(crate) fn handle_tab_bar_action(
        &mut self,
        window_idx: usize,
        action: TabBarAction,
        result: &mut WindowContentResult,
        is_detached: bool,
    ) {
        let _more_menu_id = if is_detached {
            egui::Id::new("dw_tab_bar_more_menu").with(window_idx)
        } else {
            egui::Id::new("tab_bar_more_menu")
        };

        match action {
            TabBarAction::ActivateTab(ti) => {
                self.windows[window_idx].active_tab = ti;
            }
            TabBarAction::CloseTab(ti) => {
                let window = &mut self.windows[window_idx];
                if window.tabs.len() > 1 {
                    window.tabs.remove(ti);
                    if window.active_tab >= window.tabs.len() {
                        window.active_tab = window.tabs.len() - 1;
                    } else if window.active_tab > ti {
                        window.active_tab -= 1;
                    }
                    self.mark_sessions_dirty();
                }
            }
            TabBarAction::ReconnectTab(ti) => {
                let si = self.windows[window_idx].tabs[ti].focused_session;
                // Only SSH sessions support reconnection; Local sessions have
                // no connection concept and must never reach reconnect_ssh
                // (enforced inside gate_reconnect → reconnect_session).
                self.gate_reconnect(window_idx, ti, si, false);
            }
            TabBarAction::DetachTab(ti) => {
                if self.windows[window_idx].tabs.len() > 1 {
                    result.pending_detach.push((window_idx, ti));
                }
            }
            TabBarAction::MergeTabs { src, dst } => {
                let window = &mut self.windows[window_idx];
                let mut src_tab = window.tabs.remove(src);
                let dst = if src < dst { dst - 1 } else { dst };
                let dst_tab = &mut window.tabs[dst];
                let offset = dst_tab.sessions.len();
                src_tab.layout.offset_indices(offset);
                dst_tab.sessions.extend(src_tab.sessions);
                let old_layout = std::mem::replace(&mut dst_tab.layout, PaneNode::Terminal(0));
                dst_tab.layout = PaneNode::Split {
                    direction: SplitDirection::Horizontal,
                    ratio: 0.5,
                    first: Box::new(old_layout),
                    second: Box::new(src_tab.layout),
                };
                if window.active_tab == src {
                    window.active_tab = dst;
                } else if window.active_tab > src && window.active_tab > 0 {
                    window.active_tab -= 1;
                }
                if window.active_tab >= window.tabs.len() {
                    window.active_tab = window.tabs.len().saturating_sub(1);
                }
                self.mark_sessions_dirty();
            }
            TabBarAction::ReorderTab {
                src,
                dst,
                insert_before,
            } => {
                let window = &mut self.windows[window_idx];
                let src_tab = window.tabs.remove(src);
                let insert_idx = if insert_before {
                    if src < dst {
                        dst.saturating_sub(1)
                    } else {
                        dst
                    }
                } else if src < dst {
                    dst
                } else {
                    (dst + 1).min(window.tabs.len())
                };
                window.tabs.insert(insert_idx, src_tab);
                window.active_tab = insert_idx;
                self.mark_sessions_dirty();
            }
            TabBarAction::NewTab => {
                let window = &mut self.windows[window_idx];
                let id = window.next_id;
                window.next_id += 1;
                let default_shell = portal::terminal::default_shell_path();
                let new_tab = Tab {
                    id: crate::ui::types::ids::next_id(),
                    title: format!("Terminal {}", id),
                    sessions: vec![TerminalSession::new_local(id, &default_shell)],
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
                window.tabs.push(new_tab);
                window.active_tab = window.tabs.len() - 1;
                self.mark_sessions_dirty();
            }
            TabBarAction::ToggleToolsDrawer => {
                let window = &mut self.windows[window_idx];
                let active_tab = window.active_tab;
                if let Some(tab) = window.tabs.get_mut(active_tab) {
                    if tab.tools_drawer_open {
                        tab.tools_drawer_open = false;
                    } else {
                        tab.tools_drawer_open = true;
                        tab.tools_tab = 0; // default to Metrics
                                           // The tools drawer and AI drawer share the right-hand
                                           // rail — opening tools dismisses the AI drawer.
                        if let Ok(mut ai) = tab.ai_chat.lock() {
                            ai.open = false;
                        }
                    }
                }
            }
            TabBarAction::None => {}
        }
    }

    /// Handle actions returned from view rendering
    pub(crate) fn handle_view_actions(&mut self, actions: ViewActions, window_idx: usize) {
        if actions.add_local_tab {
            self.add_tab_local();
        }
        if let Some(cwd) = actions.open_terminal_at {
            // Open in the window the request came from, then raise it.
            self.add_local_tab_to_window_in(window_idx, Some(&cwd));
            if let Some(w) = self.windows.get(window_idx) {
                // The port, not a raw viewport command: same Focus for the
                // egui adapter, toolkit-neutral on the app side.
                self.ui.focus_window(w.token());
            }
        }
        if let Some(host) = actions.connect_ssh {
            self.gate_connect_ssh(window_idx, &host);
        }
        if actions.clear_history {
            self.connection_history.clear();
            config::save_history(&[]);
        }
        if actions.save_hosts {
            config::save_hosts(&self.hosts_file, &self.hosts);
        }
        if actions.save_credentials {
            config::save_credentials(&self.credentials_file, &self.credentials);
        }
        if let Some(idx) = actions.delete_host {
            self.gate_delete_host(window_idx, idx);
        }
        if let Some(idx) = actions.request_edit_host {
            self.gate_open_host_edit(window_idx, idx);
        }
        if let Some(idx) = actions.connect_sftp_left {
            self.gate_connect_sftp(window_idx, true, idx);
        }
        if let Some(idx) = actions.connect_sftp_right {
            self.gate_connect_sftp(window_idx, false, idx);
        }
        if actions.new_credential {
            self.gate_keychain_new(window_idx);
        }
        if let Some(id) = actions.edit_credential {
            self.gate_keychain_edit(window_idx, id);
        }
        if let Some(id) = &actions.delete_credential {
            // Gated + unbinds referencing hosts (delete_credential_everywhere).
            self.gate_delete_credential(window_idx, id.clone());
        }
    }
}
