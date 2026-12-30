//! Portal - Modern Terminal Emulator with egui
//! Termius-inspired UI with native terminal input

#![allow(unexpected_cfgs)] // Suppress warnings from objc crate's macros

// UI layer and bin-only glue. Everything UI-agnostic lives in the
// `portal` library and is re-exported below, so the binary compiles the
// core exactly once (previously both targets compiled these 13 modules,
// producing two distinct type universes and double the compile work).
mod app;
mod integration;
mod ipc;
mod platform_hooks;
mod ui;
mod update;

use portal::{
    agent, attention, config, llm, local_auth, notify, opener, repaint, sftp, ssh, terminal,
    ui_port,
};

use app::PortalApp;
use std::time::Duration;

use ui::*;

impl eframe::App for PortalApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Apply visuals/fonts if dirty
        if self.visuals_dirty {
            self.apply_visuals(ctx);
            self.visuals_dirty = false;
        }
        if self.fonts_dirty {
            self.apply_fonts(ctx);
        }
        self.poll_deferred_cjk_font(ctx);

        // Attention sensing: window focus is free every frame; the OS idle
        // probe is throttled inside the monitor (~1 Hz). Transitions are
        // logged so the sensing layer is observable before any feature
        // consumes it.
        let focused = ctx.input(|i| i.viewport().focused);
        if focused != self.attention.snapshot().window_focused {
            log::debug!("attention: window focus -> {focused:?}");
        }
        self.attention.update(focused);
        self.handle_notification_activations(ctx);

        self.maybe_check_for_updates();

        // Hourly retention sweep: auto-record accumulates .cast files while
        // the app stays open; startup alone doesn't bound that. No-op when no
        // policy is set (enforce_retention early-returns).
        if std::time::Instant::now() >= self.next_retention_check {
            self.next_retention_check =
                std::time::Instant::now() + std::time::Duration::from_secs(3600);
            let removed = portal::terminal::cast::enforce_retention(
                &portal::terminal::cast::recordings_dir(),
                self.settings.recordings_retention_days,
                self.settings.recordings_max_total_mb,
            );
            if !removed.is_empty() {
                log::info!("retention: removed {} recording(s)", removed.len());
            }
        }

        // Debounced session-state save (at most one write per 20s window).
        self.maybe_save_sessions();
        // Debounced settings save (at most one write per 1s window).
        self.maybe_save_settings();
        self.harvest_host_capabilities();

        // Protected-host owner verification: poll in-flight checks for every
        // window. Must live here, not in render_window_content — a hidden
        // root window never renders but its gates still need to settle.
        for wi in 0..self.windows.len() {
            self.poll_owner_gate(wi);
        }

        // Handle "open here" requests (from CLI at startup, or forwarded from
        // a second instance over the IPC channel).
        self.handle_open_here_requests(ctx);

        // Service AI session-control requests (agent runner → GUI bridge).
        self.drain_ai_session_requests(ctx);

        // ── Window close handling ─────────────────────────────────────────────────────────────
        // IMPORTANT: eframe/egui architecture limitation
        //
        // The first window (index 0) is the ROOT viewport created by eframe::run_native().
        // - eframe's `update()` method is bound to the root viewport
        // - When root viewport closes, eframe STOPS calling `update()`
        // - Other windows (created via show_viewport_immediate) depend on `update()` for rendering
        //
        // Therefore, we CANNOT simply remove the first window when others exist:
        // - No root viewport → no `update()` calls → child windows can't render → app exits
        //
        // Solution: Keep first window alive but HIDDEN when other windows exist.
        // This is the standard approach for multi-window apps in eframe.
        //
        // Alternatives (not implemented):
        // - Use native window APIs directly: complex, cross-platform issues
        // - Switch to wry+tauri: more control but different architecture
        //
        let has_multiple_windows = self.windows.len() > 1;
        let first_window = self.windows.first();
        let first_window_hidden = first_window.is_some_and(|w| w.close_requested);

        // Handle first window close request
        if ctx.input(|i| i.viewport().close_requested()) {
            if has_multiple_windows {
                // Cancel close, hide first window, keep it alive
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                if let Some(w) = &mut self.windows.first_mut() {
                    w.close_requested = true;
                }
            } else {
                // Last window - let it close
                self.cleanup_sessions();
            }
        }

        // Keep first window alive (but hidden) while other windows exist
        if first_window_hidden && !self.windows.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            // The hidden root never renders, so its finished jobs would sit
            // undelivered until reshown. Route them here: the root viewport's
            // focus reading is `false` in this state, so the matrix yields
            // the same verdicts as any unfocused window (OS ping).
            self.poll_job_notifications(ctx, 0);
        }

        // ── Render windows ───────────────────────────────────────────────────────────────
        let mut pending_detach: Vec<(usize, usize)> = Vec::new();

        // Render first window content if visible
        if !first_window_hidden {
            // Send the native title only when it actually changed — winit
            // otherwise round-trips the command on every frame.
            {
                let w = self.windows.first().expect("first window always exists");
                let title = self.window_title_for(w);
                if w.last_title_sent.as_deref() != Some(title.as_str()) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
                    self.windows[0].last_title_sent = Some(title);
                }
            }
            let result = self.render_window_content(ctx, 0, false);
            pending_detach.extend(result.pending_detach);
        }

        // Render additional windows (using show_viewport_immediate)
        for i in 1..self.windows.len() {
            let viewport_id = self.windows[i].viewport_id;
            let builder = egui::ViewportBuilder::default()
                .with_title("Portal")
                .with_inner_size([1200.0, 800.0])
                .with_min_inner_size([600.0, 400.0]);
            ctx.show_viewport_immediate(viewport_id, builder, |ctx, _class| {
                // Update window title, but only when it actually changed —
                // winit otherwise round-trips the command on every frame.
                let title = self.window_title_for(&self.windows[i]);
                if self.windows[i].last_title_sent.as_deref() != Some(title.as_str()) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
                    self.windows[i].last_title_sent = Some(title);
                }

                if ctx.input(|i| i.viewport().close_requested()) {
                    self.windows[i].close_requested = true;
                }

                // Use unified window content rendering
                let result = self.render_window_content(ctx, i, true);
                pending_detach.extend(result.pending_detach);
            });
        }

        // Remove closed windows (except first window which is kept alive but hidden)
        let mut child_windows_closed = false;
        for i in (1..self.windows.len()).rev() {
            if self.windows[i].close_requested {
                self.windows.remove(i);
                child_windows_closed = true;
            }
        }

        // If all child windows closed and first window is hidden, show it again
        if child_windows_closed && self.windows.len() == 1 && self.windows[0].close_requested {
            self.windows[0].close_requested = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        }

        // If all windows are closed, exit app
        if self.windows.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        // Process deferred tab detaches
        // Process in reverse order so indices stay valid
        for &(win_idx, tab_idx) in pending_detach.iter().rev() {
            if win_idx < self.windows.len() {
                let dw = &mut self.windows[win_idx];
                if dw.tabs.len() > 1 && tab_idx < dw.tabs.len() {
                    let tab = dw.tabs.remove(tab_idx);
                    if dw.active_tab >= dw.tabs.len() {
                        dw.active_tab = dw.tabs.len().saturating_sub(1);
                    }
                    let id_val = self.next_viewport_id;
                    self.next_viewport_id += 1;
                    let viewport_id = egui::ViewportId::from_hash_of(format!("window_{}", id_val));
                    let next_id = dw.next_id;
                    dw.next_id += 100;
                    self.windows
                        .push(AppWindow::new_window(viewport_id, tab, next_id));
                }
            }
        }

        // ── Agent-run completion scan (all windows, hidden root included) ───────────────
        // Runs after the render pass, so each window's `focused` flag is
        // fresh from this frame; the runner's repaint-on-finalize
        // guarantees this scan sees every completion.
        self.poll_agent_notifications(ctx);

        // ── Poll SFTP browsers (per-window) ──────────────────────────────────────────────
        let mut sftp_active = false;
        // Finished-transfer notices, parked with their window index and
        // routed after the loop (the sink borrows self.windows).
        let mut transfer_notices: Vec<(usize, sftp::TransferNotice)> = Vec::new();
        for window_idx in 0..self.windows.len() {
            let window = &mut self.windows[window_idx];

            // Background local-panel listings (boot + refresh button) land here.
            window.local_browser_left.poll();
            window.local_browser_right.poll();

            // Poll right panel SFTP browser
            let mut pending_content: Option<(String, Vec<u8>)> = None;
            let mut pending_too_large: Option<(String, u64)> = None;
            let m = &mut window.m;
            if let Some(ref mut browser) = m.sftp_browser {
                if browser.transfer.is_some() {
                    sftp_active = true;
                }
                let had_transfer = browser.transfer.is_some();
                let was_download = browser.transfer.as_ref().is_some_and(|t| !t.is_upload);
                browser.poll();
                // Auto-refresh local browser after download completes
                if had_transfer && browser.transfer.is_none() && was_download {
                    m.local_browser_right.refresh_background();
                }
                // Park async editor reads; delivered after the borrow ends.
                pending_content = browser.pending_file_content.take();
                pending_too_large = browser.pending_file_too_large.take();
                if let Some(n) = browser.pending_notice.take() {
                    transfer_notices.push((window_idx, n));
                }
            }

            // Handle async file read results for the editor
            if let Some((path, data)) = pending_content {
                window.sftp_editor_deliver_file_content(
                    ui::types::SftpPanel::RightRemote,
                    path,
                    data,
                );
            }
            if let Some((_path, size)) = pending_too_large {
                window.sftp_editor_deliver_file_too_large(ui::types::SftpPanel::RightRemote, size);
            }

            // Poll left panel SFTP browser
            let mut pending_content: Option<(String, Vec<u8>)> = None;
            let mut pending_too_large: Option<(String, u64)> = None;
            let m = &mut window.m;
            if let Some(ref mut browser) = m.sftp_browser_left {
                if browser.transfer.is_some() {
                    sftp_active = true;
                }
                let had_transfer = browser.transfer.is_some();
                let was_download = browser.transfer.as_ref().is_some_and(|t| !t.is_upload);
                browser.poll();
                // Auto-refresh local browser after download completes
                if had_transfer && browser.transfer.is_none() && was_download {
                    m.local_browser_left.refresh_background();
                }
                // Park async editor reads; delivered after the borrow ends.
                pending_content = browser.pending_file_content.take();
                pending_too_large = browser.pending_file_too_large.take();
                if let Some(n) = browser.pending_notice.take() {
                    transfer_notices.push((window_idx, n));
                }
            }

            // Handle async file read results for the editor
            if let Some((path, data)) = pending_content {
                window.sftp_editor_deliver_file_content(
                    ui::types::SftpPanel::LeftRemote,
                    path,
                    data,
                );
            }
            if let Some((_path, size)) = pending_too_large {
                window.sftp_editor_deliver_file_too_large(ui::types::SftpPanel::LeftRemote, size);
            }
        }

        // Keep the SFTP transfer progress bar animating while a transfer is
        // active, since the app no longer repaints unconditionally.
        if sftp_active {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        // Route parked transfer notifications now that the browser borrow
        // has ended. The last transfer's completion is exactly the case
        // where nothing else will repaint — the routed burst schedules its
        // own wake.
        for (window_idx, notice) in transfer_notices {
            let focused = self.window_focus(window_idx);
            let Some(window) = self.windows.get(window_idx) else {
                continue;
            };
            let viewport_key = window.viewport_id.0.value();
            self.route_transfer_completion(ctx, viewport_key, focused, notice);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Graceful exit: flush the debounced settings write so the last
        // edits (made within the 1s debounce window) are not lost.
        self.flush_pending_settings();
    }
}

impl PortalApp {
    /// Inject the deferred CJK fallback font once the worker thread finishes
    /// reading it. Boot installed only the base set ([`ui::fonts::load_fonts_base`])
    /// to keep the multi-MB CJK file off the first-frame path; this completes
    /// the set on a later frame instead.
    fn poll_deferred_cjk_font(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.cjk_font_rx.as_ref() else {
            return;
        };
        let outcome = match rx.try_recv() {
            Ok(res) => res,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(()),
        };
        self.cjk_font_rx = None;
        if let Ok(data) = outcome {
            let mut fonts = ui::fonts::load_fonts_base(&self.custom_font_path);
            ui::fonts::inject_cjk_fallback(&mut fonts, data);
            ctx.set_fonts(fonts);
        }
        // On Err: no readable CJK candidate on this machine — stop polling and
        // let egui's bundled fonts handle it (CJK text stays tofu, as before).
    }

    /// Apply pending "open here" requests — gathered from the CLI at startup,
    /// or forwarded from a second instance over the IPC channel. A tab request
    /// lands in the most recently used visible window; a window request opens
    /// a new native window. Either way the target window is focused.
    fn handle_open_here_requests(&mut self, ctx: &egui::Context) {
        if self.windows.is_empty() {
            return;
        }
        for req in ipc::drain_requests() {
            match req {
                ipc::IpcRequest::OpenTab(path) => {
                    let idx = self
                        .windows
                        .iter()
                        .rposition(|w| !w.close_requested)
                        .unwrap_or(0);
                    if let Some(cwd) = path.to_str() {
                        self.add_local_tab_to_window_in(idx, Some(cwd));
                        if let Some(w) = self.windows.get(idx) {
                            ctx.send_viewport_cmd_to(w.viewport_id, egui::ViewportCommand::Focus);
                        }
                    }
                }
                ipc::IpcRequest::OpenWindow(path) => {
                    if let Some(cwd) = path.to_str() {
                        self.open_local_window_here(cwd);
                        // Front the app: a window created while Portal sits
                        // inactive in the background stays behind otherwise,
                        // and Focus doubles as activate-inside-winit.
                        if let Some(w) = self.windows.last() {
                            ctx.send_viewport_cmd_to(w.viewport_id, egui::ViewportCommand::Focus);
                        }
                    }
                }
            }
        }
    }
}

fn load_app_icon() -> Option<egui::IconData> {
    let png_bytes = include_bytes!("../assets/portal-icon-1024.png");
    let decoder = eframe::icon_data::from_png_bytes(png_bytes);
    decoder.ok()
}

fn main() -> eframe::Result<()> {
    env_logger::init();

    // File-manager integration management (Settings UI / `make integrate`):
    // local file/registry writes, then exit — handled before the IPC block
    // since these are not "open here" requests.
    match std::env::args().nth(1).as_deref() {
        Some("--install-integration") => {
            return match integration::install() {
                Ok(()) => {
                    println!("Installed file-manager actions.");
                    Ok(())
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            };
        }
        Some("--uninstall-integration") => {
            return match integration::uninstall() {
                Ok(()) => {
                    println!("Removed file-manager actions.");
                    Ok(())
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            };
        }
        _ => {}
    }

    // Single-instance "open here" requests (Finder Quick Actions / Nautilus
    // scripts / Dolphin service menus / Explorer context menus): if a Portal
    // instance is already running, hand the requests over and exit before
    // creating any window; otherwise keep them for ourselves and become the
    // IPC server.
    {
        let requests = ipc::parse_cli_requests(std::env::args().skip(1));
        if !requests.is_empty() && ipc::forward(&requests) {
            log::info!(
                "Forwarded {} open-here request(s) to the running instance",
                requests.len()
            );
            return Ok(());
        }
        ipc::set_initial(requests);
        ipc::start_server();
    }

    // Platform startup hooks: PTY-cleanup signal handling (unix) and GUI
    // presence (macOS Dock policy). Per-OS implementations in
    // platform_hooks/{unix,macos,windows}.rs.
    crate::platform_hooks::install_signal_cleanup();
    crate::platform_hooks::activate_gui();

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1400.0, 900.0])
        .with_min_inner_size([800.0, 600.0])
        .with_title("Portal");

    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }

    let options = eframe::NativeOptions {
        viewport,
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        "Portal",
        options,
        Box::new(|cc| Ok(Box::new(PortalApp::new(cc)))),
    )
}
