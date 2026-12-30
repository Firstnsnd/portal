//! # User Interface Module
//!
//! This module contains all egui-based UI components for the terminal emulator.
//!
//! ## Module Organization
//!
//! - **theme**: Color schemes and visual styling
//! - **i18n**: Internationalization (EN/ZH/JA/KO)
//! - **input**: Keyboard input handling and shortcuts
//! - **types**: Shared data structures (sessions, panes, dialogs)
//! - **pane**: Split pane layout management
//! - **terminal**: Terminal content rendering and text selection
//! - **views**: View-specific UI implementations (SFTP, Hosts, Settings, etc.)
//! - **widgets**: Reusable UI widgets
//!
//! ## Key Concepts
//!
//! ### Pane Tree
//!
//! Terminal sessions are organized in a tree structure that supports:
//! - **Leaf nodes**: Individual terminal sessions
//! - **Split nodes**: Horizontal or vertical splits with adjustable ratios
//! - **Recursive nesting**: Unlimited split depth
//!
//! ### Terminal Sessions
//!
//! Each terminal session (`TerminalSession`) maintains:
//! - Terminal grid (character cells + attributes)
//! - Scrollback buffer (historical content)
//! - Selection state (mouse drag, double-click, triple-click)
//! - SSH session or local PTY
//!
//! ### Session Backend
//!
//! Sessions can be backed by different implementations:
//! - **Local**: Unix PTY for local shell
//! - **SSH**: Remote SSH connection
//! - Future: Telnet, serial, etc.

pub mod egui_host;
pub mod fonts;
// The eframe frame loop (`eframe::App for PortalApp` + frame-level helpers),
// extracted from main.rs so main stays a pure composition root.
pub mod frame;
// Re-export of the lib-side `i18n` module (moved out of `ui` so engine code
// like `app::job_notify` can share it): `ui::i18n` and the `Language`
// re-export below keep their old paths.
pub use portal::i18n;
pub mod icons;
pub mod input;
pub mod pane;
pub mod pane_view;
pub mod state;
pub mod terminal;
pub mod theme;
pub mod tokens;
pub mod types;
pub mod views;
pub mod widgets;
// Render halves split out of app/ (inherent PortalApp methods); the app-side
// state machines live in `app::window_content` / `app::owner_gate`.
pub mod owner_gate_dialog;
pub mod window_content;

// Re-export all public types for convenient access via `use ui::*`
pub use i18n::Language;
#[allow(unused_imports)]
pub use pane_view::{ViewActions, WindowContext};
pub use terminal::render_pane_tree;
pub use theme::{ThemeColors, ThemePreset};
pub use tokens::STATUS_BAR_HEIGHT;
