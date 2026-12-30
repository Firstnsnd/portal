//! # Application Module
//!
//! This module contains the main application structure and core logic.

#![allow(unexpected_cfgs)]

pub(crate) mod ai_session_bridge;
mod job_notify;
mod owner_gate;
mod session_restore;
pub(crate) mod tab_management;
pub(crate) mod window_content;

use crate::config::{ConnectionRecord, Credential, HostEntry, ShortcutAction, Snippet};
use crate::ui::input::ShortcutResolver;
use crate::ui::pane::{AppWindow, Tab};
use crate::ui::terminal::TerminalBackground;
use crate::ui::types::dialogs::AppView;
use crate::ui::types::session::TerminalSession;
use crate::ui::{fonts, Language, ThemeColors, ThemePreset};
use std::path::PathBuf;

#[cfg(target_os = "macos")]
use objc::{msg_send, sel, sel_impl};

/// The main application structure for Portal terminal emulator
pub struct PortalApp {
    // Unified window management - all windows are equal
    pub windows: Vec<AppWindow>,
    pub next_viewport_id: u32,
    // Shared data (used by all windows)
    pub hosts: Vec<HostEntry>,
    pub hosts_file: PathBuf,
    pub credentials: Vec<Credential>,
    pub credentials_file: PathBuf,
    pub runtime: tokio::runtime::Runtime,
    pub snippets: Vec<Snippet>,

    // Settings. `settings` is the single persisted source of truth; the UI
    // binds its fields directly except for the three `String` editor buffers
    // below, which sync back into their `Option<String>` settings fields at
    // save time (see [`PortalApp::save_settings_to_disk`]).
    pub settings: crate::config::PortalSettings,
    pub theme: ThemeColors,
    pub theme_preset: ThemePreset, // For UI selection only, not persisted
    pub language: Language,
    /// Editor buffer for `settings.custom_font_path` (empty = default font).
    pub custom_font_path: String,
    pub fonts_dirty: bool,
    /// Deferred CJK fallback loader (boot): lands the multi-MB CJK font
    /// off the startup path. Cleared once delivered or after apply_fonts
    /// rebuilds the full set synchronously.
    pub cjk_font_rx: Option<std::sync::mpsc::Receiver<Result<egui::FontData, ()>>>,
    pub visuals_dirty: bool,
    pub connection_history: Vec<ConnectionRecord>,
    pub shortcut_resolver: ShortcutResolver,
    pub recording_shortcut: Option<ShortcutAction>,
    /// "Open here" landed on a folder Portal can't enter — offers to open
    /// the macOS authorization settings and retry (app-global, one at a time).
    pub cwd_permission_dialog: Option<crate::ui::types::dialogs::CwdPermissionDialog>,
    // Update checking
    pub update_state: std::sync::Arc<std::sync::Mutex<crate::update::UpdateState>>,
    pub next_update_check: std::time::Instant,
    /// Receiver half of the notification-permission read-back channel;
    /// platform callbacks push, the settings page drains per frame.
    pub notify_status_rx: Option<std::sync::mpsc::Receiver<crate::notify::PermissionStatus>>,
    /// Last permission answer, shown next to the toggle on the settings
    /// page (`None` = nothing reported yet / no API on this platform).
    pub notify_status: Option<crate::notify::PermissionStatus>,
    /// When the status was last probed — throttles re-querying to once per
    /// visibility interval instead of every frame.
    pub notify_status_queried_at: Option<std::time::Instant>,
    /// Editor buffer for `settings.zmodem_download_dir` (empty = default).
    pub zmodem_download_dir: String,
    /// Editor buffer for `settings.terminal_background_image` (empty = off).
    pub terminal_background_image: String,
    /// Decoded background-animation playback state: `None` = disabled or the
    /// last load attempt failed (do not retry). Re-decodes only when the path
    /// key changes; animated files advance frames in place from here.
    pub terminal_bg_cache: Option<crate::ui::terminal::background::BackgroundPlayback>,
    /// In-flight background decode on the worker thread, consumed by
    /// [`PortalApp::ensure_background_texture`] when ready.
    terminal_bg_pending: Option<TerminalBgLoad>,
    /// Path key whose decode last failed — suppresses per-frame retry for a
    /// bad image path (the old code retried a failing decode every frame).
    terminal_bg_failed_key: Option<String>,
    /// Next periodic retention sweep (hourly; startup already swept).
    pub next_retention_check: std::time::Instant,
    // LLM integration (config persisted under `settings.llm`)
    /// Draft API key text in the settings input (never shown back once stored).
    pub llm_key_draft: String,
    /// Active settings page section (left-hand nav, non-persisted).
    pub settings_section: SettingsSection,
    // Session restore
    /// Tab/session structure changed since the last snapshot save.
    pub sessions_dirty: bool,
    /// A settings edit landed since the last flush (debounced — a slider
    /// drag marks this every frame, and a per-frame fsync'd write would
    /// hammer the disk).
    pub settings_save_dirty: bool,
    /// Time of the last settings flush to disk (debounce anchor).
    pub last_settings_save: std::time::Instant,
    /// Probed SFTP support per host ("host:port" → capability), harvested
    /// from live SSH sessions each frame. Not persisted — a fresh connect
    /// re-probes, so restarts just show no badge until then.
    pub host_sftp_support:
        std::collections::HashMap<String, crate::ssh::capability::HostCapability>,
    /// When the debounced snapshot saver last wrote (or app start).
    pub last_session_save: std::time::Instant,
    /// Process-wide owner-verification grace window (protected hosts). Shared
    /// by all windows — sudo semantics, not per-window.
    pub owner_verified: crate::ui::state::owner_gate::OwnerVerification,
    /// Window-focus + system-wide user-activity sensing, refreshed every
    /// frame (window focus free, OS idle probe throttled to ~1 Hz). Feature
    /// callers read [`AttentionSnapshot`]; nothing consumes it at boot.
    pub attention: crate::attention::AttentionMonitor,
    /// OS-bound job completions waiting out the burst-coalescing window
    /// before one summary or individual pings go out. See `job_notify`.
    os_burst: job_notify::OsBurst,
    /// Click-through half: OS notification taps arrive on platform
    /// callback threads and land here; the app loop drains per frame and
    /// focuses the target window/tab. Sender installed on `crate::notify`.
    activation_rx: std::sync::mpsc::Receiver<crate::notify::Activation>,
    /// UI port seam (`portal::ui_port`): window services behind a trait so
    /// app-layer code never names egui. The concrete egui adapter lives
    /// alongside so egui-side frame code can register live viewports into
    /// it — both fields are views on the same Arc.
    pub ui: std::sync::Arc<dyn portal::ui_port::UiHost>,
    pub egui_host: std::sync::Arc<crate::ui::egui_host::EguiHost>,
}

/// Categories shown in the Settings page's left-hand navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSection {
    Appearance,
    Terminal,
    Ai,
    Shortcuts,
    General,
}

/// Minimum interval between session-state writes. SIGTERM cannot run
/// snapshot code (the process replaces itself), so the debounce bounds
/// crash/TERM loss to this window.
const SESSION_SAVE_DEBOUNCE: std::time::Duration = std::time::Duration::from_secs(20);

/// Minimum interval between settings flushes. A slider drag marks the dirty
/// flag every frame; without the debounce that is an fsync'd settings write
/// per frame (~60-120/s) for the whole drag.
const SETTINGS_SAVE_DEBOUNCE: std::time::Duration = std::time::Duration::from_secs(1);

impl PortalApp {
    /// Native title for a window, derived from its current view + active tab.
    /// Single source of truth — the per-frame title match used to be
    /// copy-pasted at every viewport site (and the root window's title was
    /// sent to the OS twice per frame).
    pub fn window_title_for(&self, window: &AppWindow) -> String {
        match window.current_view {
            AppView::Terminal => window
                .tabs
                .get(window.active_tab)
                .map(|t| t.title.clone())
                .unwrap_or_else(|| "Terminal".to_string()),
            AppView::Hosts => self.language.t("hosts").to_string(),
            AppView::Sftp => self.language.t("sftp").to_string(),
            AppView::Keychain => self.language.t("keychain").to_string(),
            AppView::History => self.language.t("connection_history").to_string(),
            AppView::Settings => self.language.t("settings").to_string(),
            AppView::Snippets => "Snippets".to_string(),
            AppView::Replay => "Replay".to_string(),
        }
    }

    /// Create a new PortalApp instance
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        // On macOS, ensure windows appear in Dock menu
        #[cfg(target_os = "macos")]
        {
            use cocoa::appkit::NSApp;
            use cocoa::base::{id, YES};

            #[allow(unexpected_cfgs)] // Suppress warning from objc crate's msg_send! macro
            unsafe {
                let app: id = NSApp();
                // Force the app to be active and show in Dock
                let _: id = msg_send![app, activateIgnoringOtherApps: YES];
            }
        }

        // Load settings. Scalar fields stay on `settings` (the UI binds them
        // directly); the three String mirrors below are TextEdit editor
        // buffers over their `Option<String>` settings fields and only sync
        // back at save time.
        let settings = crate::config::load_settings();
        let language = Language::from_id(&settings.language);
        let custom_font_path = settings.custom_font_path.clone().unwrap_or_default();
        let shortcut_resolver = ShortcutResolver::new(settings.keyboard_shortcuts.clone());
        let zmodem_download_dir = settings.zmodem_download_dir.clone().unwrap_or_default();
        let terminal_background_image = settings
            .terminal_background_image
            .clone()
            .unwrap_or_default();

        // Ask macOS for notification authorization once, up front, when the
        // feature flag is on. Idempotent (a recorded decision is reported
        // back without a second prompt); Windows/freedesktop are documented
        // no-ops. Without this, fresh installs (flag default-on) never see
        // the authorization prompt — the only other call site runs on toggle.
        if settings.job_notifications {
            crate::notify::request_permission();
        }

        // Retention sweep at startup: with auto-record on, recordings would
        // otherwise accumulate forever. Cheap no-op when both limits are 0.
        let removed = crate::terminal::cast::enforce_retention(
            &crate::terminal::cast::recordings_dir(),
            settings.recordings_retention_days,
            settings.recordings_max_total_mb,
        );
        if !removed.is_empty() {
            log::info!(
                "retention: removed {} recording(s) at startup",
                removed.len()
            );
        }
        // Use default theme preset (Tokyo Night)
        let theme_preset = ThemePreset::TokyoNight;
        let theme = theme_preset.colors();

        // Load fonts using shared utility. Boot installs the base set only —
        // the CJK fallback file can be tens of MB, so it loads on a worker
        // thread and is injected on a later frame (brief CJK tofu at boot).
        let fonts = fonts::load_fonts_base(&custom_font_path);
        cc.egui_ctx.set_fonts(fonts);
        let cjk_font_rx = fonts::spawn_deferred_cjk_loader();

        // Install the process-wide repaint notifier so reader threads (PTY/SSH)
        // can wake the UI when terminal output arrives — the app no longer
        // repaints unconditionally at 60 FPS.
        let repaint_ctx = cc.egui_ctx.clone();
        crate::repaint::set_global_repaint_notifier(std::sync::Arc::new(move || {
            repaint_ctx.request_repaint();
        }));

        // UI port seam: the egui adapter, shared as the concrete handle
        // (viewport registration) and the trait object (app-layer calls).
        let egui_host = crate::ui::egui_host::EguiHost::new(cc.egui_ctx.clone());

        // Visuals will be applied on the first frame via visuals_dirty flag,
        // because eframe may override visuals set during new().

        let runtime = tokio::runtime::Runtime::new().expect("Failed to create tokio runtime");

        // Hosts/credentials must load BEFORE tab creation: session restore
        // resolves SSH sessions against them.
        let connection_history = crate::config::load_history();
        let snippets = crate::config::load_snippets(&crate::config::snippets_file_path());

        let hosts_file = crate::config::hosts_file_path();
        let mut hosts = crate::config::load_hosts(&hosts_file);

        // Load credentials and run migration. Save only when the migration
        // actually changed something — on the normal already-migrated config
        // this used to fsync hosts.json + credentials.json on every launch.
        let credentials_file = crate::config::credentials_file_path();
        let mut credentials = crate::config::load_credentials(&credentials_file);
        if crate::config::migrate_hosts_to_credentials(&mut hosts, &mut credentials) {
            crate::config::save_credentials(&credentials_file, &credentials);
            crate::config::save_hosts(&hosts_file, &hosts);
        }

        // Restore the previous session's tabs, or start with one local shell.
        let (first_tabs, restored_active_tab, restored_next_id) =
            match session_restore::restore_root_tabs(&hosts, &credentials, &runtime) {
                Some((tabs, active_tab, next_id)) => (tabs, Some(active_tab), next_id),
                None => {
                    let default_shell = crate::terminal::default_shell_path();
                    let first_tab = Tab {
                        id: crate::ui::types::ids::next_id(),
                        title: "Terminal 1".to_owned(),
                        sessions: vec![TerminalSession::new_local(0, &default_shell)],
                        layout: crate::ui::pane::PaneNode::Terminal(0),
                        focused_session: 0,
                        broadcast_enabled: false,
                        tools_drawer_open: false,
                        tools_tab: 0,
                        pending_snippet: None,
                        ai_chat: std::sync::Arc::new(std::sync::Mutex::new(
                            crate::ui::state::ai_chat::AiChatState::default(),
                        )),
                        pending_ai_command: None,
                        pending_ai_reconnect: false,
                    };
                    (vec![first_tab], None, 1)
                }
            };

        // Create the first (main) window
        let mut first_tab_iter = first_tabs.into_iter();
        let first_window_tab = first_tab_iter.next().expect("at least one tab");
        let mut first_window =
            AppWindow::new_window(egui::ViewportId::ROOT, first_window_tab, restored_next_id);
        first_window.tabs.extend(first_tab_iter);
        if let Some(active) = restored_active_tab {
            first_window.active_tab = active.min(first_window.tabs.len() - 1);
        }
        egui_host.register_viewport(first_window.viewport_id);

        Self {
            windows: vec![first_window],
            next_viewport_id: 1,
            hosts,
            hosts_file,
            credentials,
            credentials_file,
            runtime,
            settings,
            theme,
            theme_preset,
            language,
            custom_font_path,
            fonts_dirty: false,
            cjk_font_rx: Some(cjk_font_rx),
            visuals_dirty: true,
            connection_history,
            shortcut_resolver,
            recording_shortcut: None,
            cwd_permission_dialog: None,
            snippets,
            update_state: std::sync::Arc::new(std::sync::Mutex::new(
                crate::update::UpdateState::Idle,
            )),
            next_update_check: std::time::Instant::now(),
            zmodem_download_dir,
            terminal_background_image,
            terminal_bg_cache: None,
            terminal_bg_pending: None,
            terminal_bg_failed_key: None,
            // First periodic sweep one hour after launch (startup already swept).
            next_retention_check: std::time::Instant::now() + std::time::Duration::from_secs(3600),
            llm_key_draft: String::new(),
            settings_section: SettingsSection::General,
            sessions_dirty: false,
            settings_save_dirty: false,
            last_settings_save: std::time::Instant::now(),
            host_sftp_support: std::collections::HashMap::new(),
            last_session_save: std::time::Instant::now(),
            owner_verified: crate::ui::state::owner_gate::OwnerVerification::default(),
            attention: crate::attention::AttentionMonitor::new(),
            os_burst: job_notify::OsBurst::default(),
            // Click-through channel: platform callbacks send, the update
            // loop drains on the UI thread.
            activation_rx: {
                let (tx, rx) = std::sync::mpsc::channel();
                crate::notify::install_activation_sender(tx);
                rx
            },
            // Permission read-back, same shape: platform probes push, the
            // settings page drains per frame.
            notify_status_rx: {
                let (tx, rx) = std::sync::mpsc::channel();
                crate::notify::install_status_sender(tx);
                Some(rx)
            },
            notify_status: None,
            notify_status_queried_at: None,
            ui: egui_host.clone(),
            egui_host,
        }
    }

    /// Mark the tab/session structure changed — the debounced saver will
    /// snapshot it within [`SESSION_SAVE_DEBOUNCE`].
    pub fn mark_sessions_dirty(&mut self) {
        self.sessions_dirty = true;
    }

    /// Prepare the terminal background-image layer for this frame: decode the
    /// configured path only when it changed (opacity edits do not reload), and
    /// advance animations whose next-frame deadline has passed.
    ///
    /// Decoding runs on a worker thread — a 4096² GIF stalled the frame for
    /// its whole decode — and the result is picked up here when ready; the
    /// previous image (if any) keeps showing until then. A failed decode is
    /// remembered per key so a bad path logs once instead of retrying every
    /// frame; picking a different file or clearing the setting resets the key
    /// and recovers.
    pub fn ensure_background_texture(&mut self, ctx: &eframe::egui::Context) -> TerminalBackground {
        let key = self.terminal_background_image.trim().to_string();

        // Pick up a finished decode — only if it is still for the current key
        // (a rapid settings change supersedes its own in-flight load).
        if let Some(load) = &self.terminal_bg_pending {
            if let Ok(result) = load.rx.try_recv() {
                let load_key = load.key.clone();
                self.terminal_bg_pending = None;
                if load_key == key {
                    self.terminal_bg_cache = background_playback_from(
                        &load_key,
                        ctx,
                        result,
                        &mut self.terminal_bg_failed_key,
                    );
                }
            }
        }

        let needs_load = !key.is_empty()
            && self
                .terminal_bg_cache
                .as_ref()
                .map_or(true, |p| p.key != key)
            && self.terminal_bg_failed_key.as_deref() != Some(key.as_str())
            && self
                .terminal_bg_pending
                .as_ref()
                .map_or(true, |l| l.key != key);
        if needs_load {
            let (tx, rx) = std::sync::mpsc::channel();
            let key_for_thread = key.clone();
            match std::thread::Builder::new()
                .name("terminal-bg-decode".into())
                .spawn(move || {
                    let result =
                        crate::ui::terminal::background::load_background_animation(&key_for_thread);
                    let _ = tx.send(result);
                }) {
                Ok(_handle) => {
                    self.terminal_bg_pending = Some(TerminalBgLoad {
                        key: key.clone(),
                        rx,
                    });
                }
                // No thread available: fall back to decoding inline (worst
                // case this frame stalls, which is the pre-thread behavior).
                Err(_) => {
                    let result = crate::ui::terminal::background::load_background_animation(&key);
                    self.terminal_bg_cache = background_playback_from(
                        &key,
                        ctx,
                        result,
                        &mut self.terminal_bg_failed_key,
                    );
                }
            }
        }

        if let Some(playback) = &mut self.terminal_bg_cache {
            if let Some(next_at) = playback.next_frame_at {
                let now = std::time::Instant::now();
                if now >= next_at {
                    let upcoming = (playback.index + 1) % playback.frames.len();
                    if let Some((index, hold)) = next_frame_step(
                        playback.index,
                        playback.frames.len(),
                        playback.delays_ms[upcoming],
                    ) {
                        playback.index = index;
                        if let Some(texture) = &mut playback.texture {
                            // Zero-copy upload: the frame's Arc travels as-is
                            // (ImageData::Color), so a switch never clones the
                            // pixels — at 1080p/60 that was ~500 MB/s of memcpy.
                            texture.set(
                                eframe::egui::ImageData::Color(std::sync::Arc::clone(
                                    &playback.frames[index],
                                )),
                                eframe::egui::TextureOptions::LINEAR,
                            );
                        }
                        playback.next_frame_at = Some(std::time::Instant::now() + hold);
                        ctx.request_repaint_after(hold);
                    }
                } else {
                    ctx.request_repaint_after(next_at.saturating_duration_since(now));
                }
            }
        }
        TerminalBackground {
            texture: self
                .terminal_bg_cache
                .as_ref()
                .and_then(|p| p.texture.clone()),
            opacity: self.settings.terminal_background_opacity.clamp(0.0, 1.0),
        }
    }

    /// Pull capability probe results from live SSH sessions into the
    /// hosts-list cache (keyed "host:port"). Cheap: a few atomic loads
    /// per frame.
    pub fn harvest_host_capabilities(&mut self) {
        for w in &self.windows {
            for tab in &w.tabs {
                for s in &tab.sessions {
                    if let crate::ui::types::session::SessionKind::Ssh(sess, host, _) = &s.kind {
                        let cap = sess.sftp_support();
                        if cap == crate::ssh::capability::HostCapability::Unknown {
                            continue;
                        }
                        let key = format!("{}:{}", host.host, host.port);
                        if self.host_sftp_support.get(&key) != Some(&cap) {
                            self.host_sftp_support.insert(key, cap);
                        }
                    }
                }
            }
        }
    }

    /// Debounced session-state save: called once per frame from update().
    /// SIGTERM/kill paths can't run snapshot code, so periodic debounced
    /// writes cap the worst-case loss at the debounce window.
    pub fn maybe_save_sessions(&mut self) {
        if !self.sessions_dirty {
            return;
        }
        if self.last_session_save.elapsed() < SESSION_SAVE_DEBOUNCE {
            return;
        }
        self.save_sessions_now();
    }

    /// Snapshot + write immediately (also resets the dirty flag).
    pub fn save_sessions_now(&mut self) {
        let state = session_restore::snapshot(&self.windows);
        crate::config::session_state::save_session_state(
            &crate::config::session_state::session_state_file_path(),
            &state,
        );
        self.sessions_dirty = false;
        self.last_session_save = std::time::Instant::now();
    }

    /// Mark settings as needing a flush (called from Settings UI on edits).
    pub fn mark_settings_dirty(&mut self) {
        self.settings_save_dirty = true;
    }

    /// Debounced settings flush: called once per frame from update().
    pub fn maybe_save_settings(&mut self) {
        if !self.settings_save_dirty {
            return;
        }
        if self.last_settings_save.elapsed() < SETTINGS_SAVE_DEBOUNCE {
            return;
        }
        self.save_settings_to_disk();
        self.settings_save_dirty = false;
        self.last_settings_save = std::time::Instant::now();
    }

    /// Flush any pending debounced settings write (exit paths).
    pub fn flush_pending_settings(&mut self) {
        if self.settings_save_dirty {
            self.save_settings_to_disk();
            self.settings_save_dirty = false;
        }
    }

    /// Persist the current settings. Lives here — next to the debounce and
    /// dismiss paths that call it — instead of in the settings view: it is
    /// app state management, not rendering.
    ///
    /// Most UI state binds `self.settings` directly; the three `String`
    /// editor buffers below are the exception (egui TextEdits need an owned
    /// buffer — binding an `Option<String>` field through a per-frame copy
    /// resets the cursor) and are folded back into their settings fields
    /// here, preserving each one's original empty-means-default semantics.
    pub fn save_settings_to_disk(&mut self) {
        if self.custom_font_path.is_empty() {
            self.settings.custom_font_path = None;
        } else {
            self.settings.custom_font_path = Some(self.custom_font_path.clone());
        }
        if self.zmodem_download_dir.trim().is_empty() {
            self.settings.zmodem_download_dir = None;
        } else {
            self.settings.zmodem_download_dir = Some(self.zmodem_download_dir.trim().to_string());
        }
        if self.terminal_background_image.is_empty() {
            self.settings.terminal_background_image = None;
        } else {
            self.settings.terminal_background_image = Some(self.terminal_background_image.clone());
        }
        // Derived caches over settings, synced at the single save point.
        self.settings.language = self.language.id().to_string();
        self.settings.keyboard_shortcuts = self.shortcut_resolver.bindings().to_vec();
        crate::config::save_settings(&self.settings);
    }

    /// Called once per frame. When the toggle is on and enough time has passed
    /// since the last check, kick off a background GitHub check — but never
    /// while a check/download is in flight or a dialog is showing.
    pub fn maybe_check_for_updates(&mut self) {
        if !self.settings.check_for_updates {
            return;
        }
        if std::time::Instant::now() < self.next_update_check {
            return;
        }
        {
            let guard = self.update_state.lock().expect("update_state lock");
            if !matches!(
                *guard,
                crate::update::UpdateState::Idle | crate::update::UpdateState::Error(_)
            ) {
                return;
            }
        }
        self.next_update_check =
            std::time::Instant::now() + std::time::Duration::from_secs(24 * 3600);
        if let Ok(mut guard) = self.update_state.lock() {
            *guard = crate::update::UpdateState::Checking;
        }
        let arc = std::sync::Arc::clone(&self.update_state);
        std::thread::spawn(move || {
            let next = crate::update::check_latest(env!("CARGO_PKG_VERSION"));
            if let Ok(mut g) = arc.lock() {
                *g = next;
            }
        });
    }

    /// Transition from `Available` to `Downloading` and spawn the download +
    /// reveal on a background thread.
    pub fn begin_update_download(&mut self) {
        let (version, url, asset_name, digest) = {
            let guard = self.update_state.lock().expect("update_state lock");
            match &*guard {
                crate::update::UpdateState::Available {
                    version,
                    url,
                    asset_name,
                    digest,
                } => (
                    version.clone(),
                    url.clone(),
                    asset_name.clone(),
                    digest.clone(),
                ),
                _ => return,
            }
        };
        if let Ok(mut guard) = self.update_state.lock() {
            *guard = crate::update::UpdateState::Downloading {
                version: version.clone(),
                asset_name: asset_name.clone(),
                received: 0,
                total: None,
            };
        }
        let arc = std::sync::Arc::clone(&self.update_state);
        let v = version.clone();
        let a = asset_name.clone();
        std::thread::spawn(move || {
            let next = crate::update::download_and_install(
                &version,
                &asset_name,
                &url,
                &digest,
                |received, total| {
                    if let Ok(mut g) = arc.lock() {
                        *g = crate::update::UpdateState::Downloading {
                            version: v.clone(),
                            asset_name: a.clone(),
                            received,
                            total,
                        };
                    }
                },
            );
            if let Ok(mut g) = arc.lock() {
                *g = next;
            }
        });
    }

    /// Record a dismissed version and return the update state to `Idle`.
    pub fn dismiss_update(&mut self, version: &str) {
        self.settings.last_dismissed_update_version = Some(version.to_string());
        self.save_settings_to_disk();
        if let Ok(mut guard) = self.update_state.lock() {
            *guard = crate::update::UpdateState::Idle;
        }
    }

    /// Clean up all terminal sessions on exit to prevent PTY leaks
    /// This is critical because PTY devices are limited system resources.
    /// Dropping the sessions runs `RealPtySession`'s `Drop`, which kills the
    /// child and reaps it.
    pub fn cleanup_sessions(&mut self) {
        // Snapshot BEFORE clearing: the whole point of a clean exit is that
        // the next launch puts the tabs back.
        if self.settings.restore_sessions {
            self.save_sessions_now();
        }
        for window in &mut self.windows {
            for tab in &mut window.tabs {
                tab.sessions.clear();
            }
        }
        // NOTE: deliberately does NOT unlink the IPC socket. This can run
        // while the process stays alive (e.g. closing the last visible
        // window only hides the root viewport), and a removed socket would
        // silently break every later "open here" forward.
    }
}

impl Drop for PortalApp {
    fn drop(&mut self) {
        // Ensure all PTY sessions are properly cleaned up
        self.cleanup_sessions();
        // The socket is unlinked ONLY here (and in the signal handler):
        // cleanup_sessions also runs on last-visible-window close, where the
        // process — and the IPC endpoint — must stay alive.
        crate::ipc::cleanup();
    }
}

/// Lower bound for a frame's on-screen hold: many GIFs encode 0 or 10 ms
/// delays, which would otherwise drive a repaint storm.
const MIN_FRAME_DELAY_MS: u64 = 16;

/// Hold duration for a frame whose file metadata says `delay_ms`, clamped to
/// [`MIN_FRAME_DELAY_MS`].
fn frame_hold_ms(delay_ms: u32) -> std::time::Duration {
    std::time::Duration::from_millis((delay_ms as u64).max(MIN_FRAME_DELAY_MS))
}

/// Advance playback past `index` in a `frame_count` sequence: wraps back to 0
/// after the last frame and holds the upcoming frame for `upcoming_delay_ms`.
/// Animations loop forever (wallpaper semantics — the file's own loop-count
/// metadata is ignored). `None` for still images.
fn next_frame_step(
    index: usize,
    frame_count: usize,
    upcoming_delay_ms: u32,
) -> Option<(usize, std::time::Duration)> {
    if frame_count <= 1 {
        return None;
    }
    Some(((index + 1) % frame_count, frame_hold_ms(upcoming_delay_ms)))
}

/// In-flight background decode on the worker thread (see
/// [`PortalApp::ensure_background_texture`]).
struct TerminalBgLoad {
    key: String,
    rx: std::sync::mpsc::Receiver<
        Result<crate::ui::terminal::background::BackgroundAnimation, String>,
    >,
}

/// Turn a finished decode into playback state, or remember the failure per
/// key. The frame-0 texture wraps the decoded image's existing `Arc` — no
/// pixel copy.
fn background_playback_from(
    key: &str,
    ctx: &eframe::egui::Context,
    result: Result<crate::ui::terminal::background::BackgroundAnimation, String>,
    failed_key: &mut Option<String>,
) -> Option<crate::ui::terminal::background::BackgroundPlayback> {
    match result {
        Ok(anim) => {
            *failed_key = None;
            let texture = ctx.load_texture(
                "terminal_bg",
                eframe::egui::ImageData::Color(std::sync::Arc::clone(&anim.frames[0])),
                eframe::egui::TextureOptions::LINEAR,
            );
            let next_frame_at = if anim.frames.len() > 1 {
                Some(std::time::Instant::now() + frame_hold_ms(anim.delays_ms[0]))
            } else {
                None
            };
            Some(crate::ui::terminal::background::BackgroundPlayback {
                key: key.to_string(),
                texture: Some(texture),
                frames: anim.frames,
                delays_ms: anim.delays_ms,
                index: 0,
                next_frame_at,
            })
        }
        Err(e) => {
            log::warn!("terminal background image {key:?} failed to load: {e}");
            *failed_key = Some(key.to_string());
            None
        }
    }
}

#[cfg(test)]
mod background_playback_tests {
    use super::*;

    #[test]
    fn frame_advance_and_wrap() {
        let hold = |ms: u32| std::time::Duration::from_millis((ms as u64).max(MIN_FRAME_DELAY_MS));
        // Mid-sequence advance and wrap-around.
        assert_eq!(
            next_frame_step(0, 3, 100),
            Some((1, hold(100))),
            "advances within the sequence"
        );
        assert_eq!(
            next_frame_step(2, 3, 100),
            Some((0, hold(100))),
            "wraps back to the first frame"
        );
        assert_eq!(
            next_frame_step(0, 2, 0),
            Some((1, hold(0))),
            "zero delay clamps to the repaint floor"
        );
        // Still images never step.
        assert_eq!(next_frame_step(0, 1, 100), None);
        assert_eq!(next_frame_step(0, 0, 100), None);
        // Clamp floor: 5 ms metadata becomes 16 ms of hold.
        assert_eq!(
            next_frame_step(4, 5, 5),
            Some((0, hold(5))),
            "sub-floor delay is clamped"
        );
    }
}
