//! Design tokens for consistent spacing, sizing, and typography

// Spacing scale
pub const SPACE_XS: f32 = 4.0;
pub const SPACE_SM: f32 = 8.0;
pub const SPACE_MD: f32 = 12.0;
pub const SPACE_LG: f32 = 16.0;
pub const SPACE_XL: f32 = 24.0;
pub const SPACE_2XL: f32 = 32.0;

// Component sizes
pub const LIST_ROW_HEIGHT: f32 = 52.0;
pub const DIALOG_WIDTH_SM: f32 = 300.0;
/// Height of every bottom bar — the window status bar, the SFTP panels'
/// footers, and the nav sidebar's settings row (they share one token so the
/// window's bottom edge stays one continuous line).
pub const STATUS_BAR_HEIGHT: f32 = 28.0;

// Border radius (shadcn mapping)
/// Rounded-sm: code blocks, error callouts, highlight washes.
pub const RADIUS_SM: f32 = 4.0;
/// Rounded-md: every control — buttons, inputs, selectors, chips.
pub const RADIUS_CONTROL: f32 = 6.0;
/// Rounded-lg: every surface — dialogs, popovers, menus, toasts, bubbles,
/// segmented-control containers.
pub const RADIUS_SURFACE: f32 = 8.0;

// Typography
pub const FONT_XS: f32 = 10.0;
pub const FONT_SM: f32 = 11.0;
pub const FONT_MD: f32 = 12.0;
pub const FONT_BASE: f32 = 13.0;
