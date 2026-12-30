//! egui adapter for the [`portal::ui_port::UiHost`] seam — the only place
//! below the frame loop that turns [`WindowToken`]s back into egui
//! operations.
//!
//! One instance is shared as two views on the same Arc: the concrete
//! [`EguiHost`] handle for egui-side frame code, which registers live
//! viewport ids here at window creation, and the `Arc<dyn UiHost>` trait
//! object the app layer calls. egui cannot rebuild a `ViewportId` from its
//! raw hash (`egui::Id`'s inner value is private), so the adapter learns
//! the token → viewport mapping instead of deriving it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;

use portal::ui_port::{UiHost, WindowToken};

pub struct EguiHost {
    ctx: egui::Context,
    /// Token → live viewport, learned from window creation
    /// ([`PortalApp::new`] and the detach / "new window here" paths).
    viewports: Mutex<HashMap<u64, egui::ViewportId>>,
}

impl EguiHost {
    pub fn new(ctx: egui::Context) -> Arc<Self> {
        Arc::new(Self {
            ctx,
            viewports: Mutex::new(HashMap::new()),
        })
    }

    /// Learn a live viewport. Called wherever an `AppWindow` is created;
    /// the map key is the same u64 that `AppWindow::token()` derives.
    pub fn register_viewport(&self, viewport_id: egui::ViewportId) {
        self.viewports
            .lock()
            .expect("viewport registry poisoned")
            .insert(viewport_id.0.value(), viewport_id);
    }
}

impl UiHost for EguiHost {
    fn focus_window(&self, window: WindowToken) {
        if let Some(id) = self
            .viewports
            .lock()
            .expect("viewport registry poisoned")
            .get(&window.0)
        {
            self.ctx
                .send_viewport_cmd_to(*id, egui::ViewportCommand::Focus);
        }
    }

    fn set_window_title(&self, window: WindowToken, title: String) {
        if let Some(id) = self
            .viewports
            .lock()
            .expect("viewport registry poisoned")
            .get(&window.0)
        {
            self.ctx
                .send_viewport_cmd_to(*id, egui::ViewportCommand::Title(title));
        }
    }

    fn request_repaint_after(&self, delay: Duration) {
        self.ctx.request_repaint_after(delay);
    }

    fn focused_window(&self) -> Option<WindowToken> {
        // egui reports focus per viewport for the frame in flight; during
        // the app update that is the root window (see trait doc).
        let focused = self.ctx.input(|i| i.viewport().focused);
        if focused == Some(true) {
            Some(WindowToken(self.ctx.viewport_id().0.value()))
        } else {
            None
        }
    }
}
