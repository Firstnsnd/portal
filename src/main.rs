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
use eframe::egui;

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

    if let Some(icon) = ui::frame::load_app_icon() {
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
