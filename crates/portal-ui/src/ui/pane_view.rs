//! # Pane View Rendering
//!
//! This module implements view rendering methods for `AppWindow`.
//! Each window renders its own views, receiving shared data via `WindowContext`.

use eframe::egui;
use std::path::PathBuf;

use crate::ui::pane::AppWindow;
use crate::ui::types::dialogs::AppView;
use crate::ui::{Language, ThemeColors};
use portal::config::{ConnectionRecord, Credential, HostEntry, Snippet};

// Import view rendering functions
use crate::ui::views::{history_view, hosts_view, keychain_view, sftp_view, snippets_view};

/// Actions that a view may request to be performed after rendering.
/// These are returned from view methods and executed by the caller.
#[derive(Default)]
pub struct ViewActions {
    /// Request to create a new local terminal tab
    pub add_local_tab: bool,
    /// Request to open a local terminal tab AT the given directory
    /// (SFTP local panel right-click "Open Terminal Here")
    pub open_terminal_at: Option<String>,
    /// Request to connect to an SSH host
    pub connect_ssh: Option<HostEntry>,
    /// Request to clear connection history
    pub clear_history: bool,
    /// Request to save hosts to file
    pub save_hosts: bool,
    /// Request to save credentials to file
    pub save_credentials: bool,
    /// Request to delete a host (index into hosts)
    pub delete_host: Option<usize>,
    /// Request to delete a credential (id) — routed through the app layer:
    /// keychain operations must clear the owner gate first, and the delete
    /// body also unbinds every host that referenced the credential.
    pub delete_credential: Option<String>,
    /// Request to open the new-credential drawer — owner-gated at the app
    /// layer (all keychain operations require identity verification).
    pub new_credential: bool,
    /// Request to open the edit drawer for a credential (id) — owner-gated.
    pub edit_credential: Option<String>,
    /// Request to open the edit drawer for a host — routed through the app
    /// layer because protected hosts must clear the owner gate first.
    pub request_edit_host: Option<usize>,
    /// Request to connect the SFTP left panel to a host (index into hosts)
    pub connect_sftp_left: Option<usize>,
    /// Request to connect the SFTP right panel to a host (index into hosts)
    pub connect_sftp_right: Option<usize>,
}

/// Shared context passed to window view methods.
/// Contains references to data shared across all windows.
pub struct WindowContext<'a> {
    // Shared data
    pub hosts: &'a mut Vec<HostEntry>,
    pub credentials: &'a mut Vec<Credential>,
    pub snippets: &'a mut Vec<Snippet>,
    pub connection_history: &'a mut Vec<ConnectionRecord>,

    /// Probed SFTP support per host ("host:port" → capability), harvested
    /// from live SSH sessions by PortalApp each frame. Read-only here —
    /// only the hosts-list badge consumes it.
    pub host_sftp_support:
        &'a std::collections::HashMap<String, portal::ssh::capability::HostCapability>,

    // File paths
    pub hosts_file: &'a PathBuf,
    /// Credential store path — the credential drawer and host drawer save
    /// credentials.json directly (the `save_credentials` ViewAction has no
    /// sender for the drawer paths, which would drop every credential edit
    /// on restart).
    pub credentials_file: &'a PathBuf,

    // Settings and theme
    pub theme: &'a ThemeColors,
    pub language: Language,

    // Runtime for async operations
    pub runtime: &'a tokio::runtime::Runtime,

    // Font settings
    pub font_size: f32,

    // LLM integration config (non-secret; API key lives in keychain)
    pub llm_config: &'a portal::llm::types::LlmConfig,

    /// Whether the AI may see a snapshot of the focused terminal (settings
    /// privacy gate, read fresh each frame — toggling applies on the next
    /// send without a restart).
    pub ai_terminal_context: bool,

    /// The cross-conversation knowledge store + whether the AI may use it
    /// this turn. The handle is process-wide; the flag is read fresh each
    /// frame and folded into `AgentContext.memory` (`Some` ⇔ enabled) at
    /// send time.
    pub ai_memory_enabled: bool,
    pub ai_memory: portal::agent::memory::MemoryHandle,

    /// Whether the AI may see (and run) the user's saved snippets this
    /// turn. Read fresh each frame and folded into `AgentContext.skills`
    /// (empty ⇔ disabled) at send time.
    pub ai_skills_enabled: bool,

    /// File-skill usage stats (read-only here; the runner thread records).
    /// Pure observability — no enable gate — folded into every turn's
    /// `AgentContext.skill_stats`.
    pub ai_skill_stats: portal::agent::skill_stats::SkillStatsHandle,
}

impl<'a> WindowContext<'a> {
    /// Create a new window context
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        hosts: &'a mut Vec<HostEntry>,
        credentials: &'a mut Vec<Credential>,
        snippets: &'a mut Vec<Snippet>,
        connection_history: &'a mut Vec<ConnectionRecord>,
        hosts_file: &'a PathBuf,
        credentials_file: &'a PathBuf,
        theme: &'a ThemeColors,
        language: Language,
        runtime: &'a tokio::runtime::Runtime,
        font_size: f32,
        llm_config: &'a portal::llm::types::LlmConfig,
        ai_terminal_context: bool,
        ai_memory_enabled: bool,
        ai_memory: portal::agent::memory::MemoryHandle,
        ai_skills_enabled: bool,
        ai_skill_stats: portal::agent::skill_stats::SkillStatsHandle,
        host_sftp_support: &'a std::collections::HashMap<
            String,
            portal::ssh::capability::HostCapability,
        >,
    ) -> Self {
        Self {
            hosts,
            credentials,
            snippets,
            connection_history,
            host_sftp_support,
            hosts_file,
            credentials_file,
            theme,
            language,
            runtime,
            font_size,
            llm_config,
            ai_terminal_context,
            ai_memory_enabled,
            ai_memory,
            ai_skills_enabled,
            ai_skill_stats,
        }
    }
}

impl AppWindow {
    /// Render the central panel content for this window
    pub fn render_central_content(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        cx: &mut WindowContext,
    ) -> ViewActions {
        match self.current_view {
            AppView::Terminal => {
                // Terminal rendering is handled separately
                ViewActions::default()
            }
            AppView::Hosts => hosts_view::render_hosts_view(self, ctx, ui, cx),
            AppView::Sftp => sftp_view::render_sftp_view(self, ui, cx),
            AppView::Keychain => keychain_view::render_keychain_view(self, ctx, ui, cx),
            AppView::History => history_view::render_history_view(self, ctx, cx),
            AppView::Settings => {
                // Settings rendering
                ViewActions::default()
            }
            AppView::Snippets => snippets_view::render_snippets_view(self, ctx, ui, cx),
            // Replay is dispatched directly in window_content (its state lives
            // on the window itself, not in the shared WindowContext).
            AppView::Replay => ViewActions::default(),
        }
    }

    /// Render drawers (right panels) for this window
    pub fn render_drawers(&mut self, ctx: &egui::Context, cx: &mut WindowContext) {
        // Host add/edit drawer
        if self.current_view == AppView::Hosts && self.add_host_dialog.open {
            hosts_view::render_add_host_drawer(self, ctx, cx);
        }

        // Credential drawer
        if self.current_view == AppView::Keychain && self.credential_dialog.open {
            keychain_view::render_credential_drawer(self, ctx, cx);
        }

        // Snippet drawer (snippets page)
        if self.current_view == AppView::Snippets && self.snippet_view_state.open {
            snippets_view::render_snippet_drawer(self, ctx, cx);
        }

        // Snippet fill-params run modal — guarded by pending_run alone so
        // it survives the tools drawer closing mid-fill.
        if self.snippet_view_state.pending_run.is_some() {
            snippets_view::render_snippet_run_modal(self, ctx, cx);
        }

        // Terminal tools drawer (broadcast + snippets + metrics in one panel)
        if self.current_view == AppView::Terminal && self.tabs[self.active_tab].tools_drawer_open {
            crate::ui::views::metrics_drawer::render_tools_drawer(self, ctx, cx);
        }

        // AI chat drawer (one per tab; opened via the draggable orb)
        if self.current_view == AppView::Terminal {
            crate::ui::views::ai_drawer::render_ai_drawer(self, ctx, cx);
        }
    }
}
