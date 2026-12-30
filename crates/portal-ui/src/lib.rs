//! Portal GUI layer: the egui adapter and app orchestration that sits on
//! top of the `portal` domain core (`portal-core`).
//!
//! The seam between the two crates is [`portal::ui_port`] (`WindowToken` +
//! [`portal::ui_port::UiHost`]) plus `portal::repaint` — see that module's
//! contract documentation for what a toolkit adapter must provide.
//!
//! Module map:
//! - `app` — orchestration/state layer over the domain core (no drawing).
//! - `ui` — egui adapters: views, panes, input mapping, frame loop.
//! - `ipc` — single-instance activation plumbing.
//! - `integration` — OS file-manager context-menu actions.
//! - `update` — update check/download/apply.

#![allow(unexpected_cfgs)] // Suppress warnings from objc crate's macros

pub mod app;
pub mod integration;
pub mod ipc;
pub mod ui;
pub mod update;
