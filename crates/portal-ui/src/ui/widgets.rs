use super::icons::{self, Icon, IconStyle};
use super::theme::ThemeColors;
use eframe::egui;

// ============================================================================
// Design Tokens for Forms
// ============================================================================

/// Drawer width (all drawers should use this)
pub const DRAWER_WIDTH: f32 = 380.0;

/// Fixed height of the drawer header band (see [`drawer_header`]).
pub const DRAWER_HEADER_H: f32 = 56.0;

/// Title font size inside the drawer header band.
pub const DRAWER_TITLE_SIZE: f32 = 16.0;

/// Form label width (fixed, for alignment)
///
/// Font sizes
pub const FONT_SIZE_LABEL: f32 = 12.0;
pub const FONT_SIZE_INPUT: f32 = 12.0;
pub const FONT_SIZE_TITLE: f32 = 14.0;

/// Spacing
pub const SPACING_FIELD: f32 = 12.0; // Between fields
pub const SPACING_LABEL: f32 = 4.0; // Between label and input
pub const SPACING_INLINE: f32 = 8.0; // Between inline fields

/// Input dimensions
pub const INPUT_HEIGHT: f32 = 20.0; // Standard input height (compact)
pub const INPUT_ROUNDING: f32 = crate::ui::tokens::RADIUS_CONTROL; // Standard border radius
pub const INPUT_PADDING_X: f32 = 8.0;
pub const INPUT_PADDING_Y: f32 = 3.0;

/// Form layout
pub const FORM_LEFT_MARGIN: f32 = 12.0; // Left margin for form content

/// Height to reserve below a drawer's scrolling form for its fixed action
/// footer: item spacing (8) + gap above buttons (12) + button row (32) +
/// bottom edge padding (12). A drawer's `ScrollArea` must cap its
/// `max_height` at `available_height - DRAWER_FOOTER_H`, otherwise a long
/// form pushes the Save/Cancel buttons below the panel edge.
pub const DRAWER_FOOTER_H: f32 = 64.0;

// ============================================================================
// Basic Buttons
// ============================================================================

/// Primary action button (accent-colored fill, white text).
pub fn primary_button<'a>(text: &'a str, theme: &'a ThemeColors) -> egui::Button<'a> {
    egui::Button::new(
        egui::RichText::new(text)
            .color(theme.button_text)
            .size(13.0),
    )
    .fill(theme.accent)
    .rounding(crate::ui::tokens::RADIUS_CONTROL)
    .min_size(egui::vec2(80.0, 32.0))
}

/// Secondary / cancel button (elevated bg, dim text).
pub fn secondary_button<'a>(text: &'a str, theme: &'a ThemeColors) -> egui::Button<'a> {
    egui::Button::new(egui::RichText::new(text).color(theme.fg_dim).size(13.0))
        .fill(theme.bg_elevated)
        .rounding(crate::ui::tokens::RADIUS_CONTROL)
        .min_size(egui::vec2(80.0, 32.0))
}

/// Danger / destructive action button (red fill, white text).
pub fn danger_button<'a>(text: &'a str, theme: &'a ThemeColors) -> egui::Button<'a> {
    egui::Button::new(
        egui::RichText::new(text)
            .color(theme.button_text)
            .size(13.0),
    )
    .fill(theme.red)
    .rounding(crate::ui::tokens::RADIUS_CONTROL)
    .min_size(egui::vec2(80.0, 32.0))
}

/// Text-only button with no background frame.
pub fn text_button(text: &str, color: egui::Color32) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(text).color(color).size(12.0)).frame(false)
}

// ============================================================================
// Icon Buttons (Lucide vector icons — see ui/icons)
// ============================================================================

/// Frameless clickable icon (tab close, drawer close, row actions). Unlike
/// [`primary_button`], which returns a builder, this must paint the glyph
/// itself, so it takes `&mut Ui` and hands back the `Response` — the same
/// shape as [`dropdown_item`]. Allocates at least a 16px click target even
/// for smaller styles; hover paints a flat `hover_bg` wash and, if
/// `hover_color` is given, recolors the glyph.
pub fn icon_button(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    icon: Icon,
    style: IconStyle,
    color: egui::Color32,
    hover_color: Option<egui::Color32>,
) -> egui::Response {
    let side = style.size.max(16.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::click());
    let painted = if resp.hovered() {
        ui.painter()
            .rect_filled(rect, crate::ui::tokens::RADIUS_CONTROL, theme.hover_bg);
        hover_color.unwrap_or(color)
    } else {
        color
    };
    icons::paint_in_rect(ui.painter(), rect, icon, style, painted);
    resp
}

/// Frameless icon + label button — the replacement for glyph-prefixed text
/// buttons like `"+ New Host"`. Clickable across both the icon and the
/// label.
pub fn icon_text_button(
    ui: &mut egui::Ui,
    icon: Icon,
    style: IconStyle,
    text: &str,
    color: egui::Color32,
) -> egui::Response {
    let mut icon_resp = None;
    let label_resp = ui
        .horizontal(|ui| {
            // The icon half is allocated click-sensed here — unlike the
            // hover-only `icons::show`, which labels elsewhere use — so a
            // click on the glyph registers on the button instead of
            // falling through to whatever sits behind it.
            let (rect, resp) =
                ui.allocate_exact_size(egui::vec2(style.size, style.size), egui::Sense::click());
            icons::paint_in_rect(ui.painter(), rect, icon, style, color);
            icon_resp = Some(resp);
            ui.label(egui::RichText::new(text).color(color).size(FONT_SIZE_LABEL))
        })
        .inner;
    match icon_resp {
        Some(icon) => icon.union(label_resp),
        None => label_resp,
    }
}

// ============================================================================
// Dialog Frame
// ============================================================================

/// The one light shadow for floating surfaces — dialogs, popovers, menus —
/// deliberately identical to the toast shadow so they converge. Drawers and
/// panels are flat instead (see [`drawer_seam`]).
pub const DIALOG_SHADOW: egui::epaint::Shadow = egui::epaint::Shadow {
    offset: egui::Vec2::new(0.0, 4.0),
    blur: 12.0,
    spread: 0.0,
    color: egui::Color32::from_black_alpha(40),
};

/// Standard dialog/modal frame with the light shared shadow.
pub fn dialog_frame(theme: &ThemeColors) -> egui::Frame {
    egui::Frame {
        fill: theme.bg_secondary,
        rounding: egui::Rounding::same(crate::ui::tokens::RADIUS_SURFACE),
        inner_margin: egui::Margin::same(20.0),
        stroke: egui::Stroke::new(1.0, theme.border),
        shadow: DIALOG_SHADOW,
        ..Default::default()
    }
}

/// A dialog's title row: DIALOG-size icon, one `SPACE_XS` gap, strong
/// `DIALOG_TITLE_SIZE` heading in `fg_primary`, then `DIALOG_TITLE_GAP`
/// before the body. Every modal title — the confirm dialogs (via
/// [`confirm_dialog`]) and the bespoke form dialogs — renders through this
/// so size and gap cannot drift between dialogs.
pub fn dialog_title(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    icon: Icon,
    color: egui::Color32,
    text: &str,
) {
    ui.horizontal(|ui| {
        let _ = icons::show(ui, icon, IconStyle::DIALOG, color);
        ui.add_space(crate::ui::tokens::SPACE_XS);
        ui.label(
            egui::RichText::new(text)
                .size(crate::ui::tokens::DIALOG_TITLE_SIZE)
                .color(theme.fg_primary)
                .strong(),
        );
    });
    ui.add_space(crate::ui::tokens::DIALOG_TITLE_GAP);
}

/// Completely flat drawer/panel frame: no shadow, no rounding, no stroke, no
/// margin. Pair with [`drawer_seam`] for the 1px content-facing hairline.
pub fn flat_drawer_frame(fill: egui::Color32) -> egui::Frame {
    egui::Frame {
        fill,
        inner_margin: egui::Margin::ZERO,
        ..Default::default()
    }
}

/// 1px hairline on a drawer's content-facing (left) edge. Drawers are flat
/// (see [`flat_drawer_frame`]); this seam is what separates them from the
/// content behind instead of a shadow. Call first thing inside the panel's
/// `show` closure.
pub fn drawer_seam(ui: &mut egui::Ui, theme: &ThemeColors) {
    let max = ui.max_rect();
    let rect = egui::Rect::from_min_size(max.left_top(), egui::vec2(1.0, max.height()));
    ui.painter().rect_filled(rect, 0.0, theme.border);
}

/// Drawer header band: 56px fixed, title left, action icons right. Every
/// SidePanel drawer renders its header through this so widths, paddings and
/// title size can't drift between views (the one bespoke header is the AI
/// drawer's, whose header carries functional controls).
///
/// `panel_id` must be unique per drawer (a literal). `trailing` paints extra
/// icons (delete, …) to the LEFT of the close button. Returns true when the
/// close (X) button was clicked.
pub fn drawer_header(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    panel_id: &'static str,
    title: &str,
    trailing: impl FnOnce(&mut egui::Ui, &ThemeColors),
) -> bool {
    let mut close_clicked = false;
    egui::TopBottomPanel::top(panel_id)
        .exact_height(DRAWER_HEADER_H)
        .frame(egui::Frame {
            fill: theme.bg_elevated,
            inner_margin: egui::Margin {
                left: 24.0,
                right: 16.0,
                top: 16.0,
                bottom: 16.0,
            },
            ..Default::default()
        })
        .show_inside(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(title)
                        .size(DRAWER_TITLE_SIZE)
                        .strong()
                        .color(theme.fg_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    if icon_button(
                        ui,
                        theme,
                        Icon::X,
                        IconStyle::DIALOG,
                        theme.fg_dim,
                        Some(theme.fg_primary),
                    )
                    .clicked()
                    {
                        close_clicked = true;
                    }
                    trailing(ui, theme);
                });
            });
        });
    close_clicked
}

/// Flat hover treatment for list rows: a plain `hover_bg` wash, nothing else.
/// (The old idiom — a 1px bottom `hover_shadow` strip — is retired.)
pub fn row_hover(ui: &mut egui::Ui, rect: egui::Rect, hovered: bool, theme: &ThemeColors) {
    if hovered {
        ui.painter().rect_filled(rect, 0.0, theme.hover_bg);
    }
}

/// Full-pill rounding for badges: half the badge's height.
pub fn pill_rounding(rect: egui::Rect) -> f32 {
    rect.height() * 0.5
}

/// Lay `text` out on one line, elided with `…` at `max_width` px, and
/// return the galley for `Painter::galley(pos, galley, color)` (pos is the
/// galley's top-left). egui lays the glyphs out, so CJK input cannot panic
/// the way byte slicing would. The color is baked into the galley — a hover
/// recolor must re-lay-out (one short line per frame is negligible).
/// Elision is visual: [`egui::Galley::text`] still returns the full input —
/// the clipped shape lives in [`egui::Galley::rows`] (`elided` is set).
pub fn truncate_galley(
    ui: &egui::Ui,
    text: &str,
    font: egui::FontId,
    color: egui::Color32,
    max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_width);
    ui.fonts(|f| f.layout_job(job))
}

/// Dim the whole screen behind a modal dialog. The overlay is an
/// interactable, non-movable Area in `Order::PanelResizeLine` — egui's slot
/// between panels and windows: above every panel, below every dialog no
/// matter the dialog's own order. Clicks land on the overlay (the response
/// is deliberately ignored — an outside click must never dismiss a dialog
/// or trigger its default action) and never reach the panels below. Do NOT
/// "simplify" the order: `Middle` would let the overlay's `move_to_top`
/// jump above the dialog on the first click and permanently block it, and
/// `Foreground` would hide the default-order dialogs outright.
pub fn modal_overlay(ctx: &egui::Context, id: egui::Id, theme: &ThemeColors) {
    let screen = ctx.screen_rect();
    egui::Area::new(id)
        .order(egui::Order::PanelResizeLine)
        .fixed_pos(screen.left_top())
        .default_size(screen.size())
        .movable(false)
        // Backdrops dim instantly; also, egui's fade-in starts at opacity 0,
        // which headless single-frame tests (RawInput.time never advances)
        // would otherwise capture as nothing painted at all.
        .fade_in(false)
        .show(ctx, |ui| {
            ui.painter().rect_filled(screen, 0.0, theme.overlay_bg);
            ui.allocate_rect(screen, egui::Sense::click());
        });
}

// ============================================================================
// Confirm Dialogs
// ============================================================================

/// How a [`confirm_dialog`] interaction ended. There is no Esc / X close:
/// these dialogs have no title bar and the builder wires no Esc shortcut
/// (the modal overlay deliberately does not block keyboard, and a global
/// Esc here would fight the terminal underneath), so `Cancelled` means the
/// cancel button.
#[derive(Debug)]
pub enum ConfirmOutcome {
    Confirmed,
    Cancelled,
}

/// Spec for [`confirm_dialog`] — the shared destructive-confirmation modal
/// (hosts / snippets / credentials / AI memory / SFTP delete). The alert
/// icon row, token width (`DIALOG_WIDTH_MD`), centered anchor, right-aligned
/// danger+secondary footer and the modal overlay are all built in — no
/// variant knobs, the five sites are byte-identical modulo text.
pub struct ConfirmDialog<'a> {
    /// Site identity: the window's egui id (tests read its area rect) and
    /// the overlay's suffix (`modal_overlay` + `with(self)`). Explicit ids
    /// keep windows apart even when two sites share a localized title
    /// ("Delete" would otherwise hash to the same auto id).
    pub id: egui::Id,
    pub title: &'a str,
    pub message: &'a str,
    /// Second line, `FONT_SM` `fg_dim` ("this cannot be undone" class).
    pub detail: Option<&'a str>,
    /// Red `FONT_SM` warning above `detail` (e.g. the bound-hosts list).
    pub warning: Option<&'a str>,
    pub confirm_label: &'a str,
    pub cancel_label: &'a str,
}

/// Draw the shared destructive-confirmation modal. Call while the site's
/// confirm flag is set; `Some(ConfirmOutcome::Confirmed)` runs the
/// destruction, any other result (or `None` = still open, nothing clicked)
/// clears the flag.
pub fn confirm_dialog(
    ctx: &egui::Context,
    theme: &ThemeColors,
    spec: ConfirmDialog<'_>,
) -> Option<ConfirmOutcome> {
    let mut outcome = None;
    modal_overlay(ctx, egui::Id::new("modal_overlay").with(spec.id), theme);
    egui::Window::new(spec.title)
        .id(spec.id)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .fixed_size([crate::ui::tokens::DIALOG_WIDTH_MD, 0.0])
        .title_bar(false)
        .frame(dialog_frame(theme))
        .show(ctx, |ui| {
            dialog_title(ui, theme, Icon::TriangleAlert, theme.red, spec.title);
            ui.label(
                egui::RichText::new(spec.message)
                    .color(theme.fg_primary)
                    .size(crate::ui::tokens::FONT_BASE),
            );
            if let Some(warning) = spec.warning {
                ui.add_space(crate::ui::tokens::SPACE_XS);
                ui.label(
                    egui::RichText::new(warning)
                        .color(theme.red)
                        .size(crate::ui::tokens::FONT_SM),
                );
            }
            if let Some(detail) = spec.detail {
                ui.add_space(crate::ui::tokens::SPACE_XS);
                ui.label(
                    egui::RichText::new(detail)
                        .color(theme.fg_dim)
                        .size(crate::ui::tokens::FONT_SM),
                );
            }
            ui.add_space(crate::ui::tokens::SPACE_LG);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(danger_button(spec.confirm_label, theme)).clicked() {
                        outcome = Some(ConfirmOutcome::Confirmed);
                    }
                    if ui.add(secondary_button(spec.cancel_label, theme)).clicked() {
                        outcome = Some(ConfirmOutcome::Cancelled);
                    }
                });
            });
        });
    outcome
}

/// Style a dropdown/combobox popup for consistent appearance.
pub fn style_dropdown(ui: &mut egui::Ui, theme: &ThemeColors) {
    ui.style_mut().visuals.window_fill = theme.menu_bg;
    ui.style_mut().visuals.widgets.inactive.bg_fill = egui::Color32::TRANSPARENT;
    ui.style_mut().visuals.widgets.hovered.bg_fill = theme.hover_bg;
    ui.style_mut().visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, theme.fg_primary);
    ui.style_mut().visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, theme.fg_primary);
    ui.style_mut().visuals.selection.bg_fill = theme.accent_alpha(30);
    ui.style_mut().visuals.selection.stroke = egui::Stroke::NONE;
}

/// Style the closed combobox button as an input field: input background with
/// themed border strokes for every interaction state (hover = focus_ring,
/// active/open = accent). Call BEFORE `ComboBox::show_ui` — the popup `ui`
/// inside the closure is styled separately by [`style_dropdown`].
pub fn style_combo_button(ui: &mut egui::Ui, theme: &ThemeColors) {
    let input_bg = ui.visuals().extreme_bg_color;
    ui.style_mut().visuals.widgets.inactive.bg_fill = input_bg;
    ui.style_mut().visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, theme.input_border);
    ui.style_mut().visuals.widgets.hovered.bg_fill = input_bg;
    ui.style_mut().visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, theme.focus_ring);
    ui.style_mut().visuals.widgets.active.bg_fill = input_bg;
    ui.style_mut().visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0, theme.accent);
    ui.style_mut().visuals.widgets.open.bg_fill = input_bg;
    ui.style_mut().visuals.widgets.open.bg_stroke = egui::Stroke::new(1.0, theme.accent);
}

/// Frameless dropdown menu item, accent-colored when selected (the standard
/// combobox menu-item look). Pair with [`style_dropdown`] inside the
/// `show_ui` closure; the caller handles click + `ui.close_menu()`.
pub fn dropdown_item(
    ui: &mut egui::Ui,
    theme: &ThemeColors,
    text: impl Into<String>,
    selected: bool,
) -> egui::Response {
    let label = egui::RichText::new(text.into())
        .color(if selected {
            theme.accent
        } else {
            theme.fg_primary
        })
        .size(FONT_SIZE_INPUT);
    ui.add(egui::Button::new(label).frame(false))
}

// ============================================================================
// Form Components - Professional Layout
// ============================================================================

/// Hint text style: italic with transparency
fn hint_text_style(text: &str, theme: &ThemeColors) -> egui::RichText {
    egui::RichText::new(text.to_string())
        .color(theme.hint_color())
        .size(FONT_SIZE_INPUT)
        .italics()
}

/// Form field label (fixed width for alignment)
pub fn form_label(ui: &mut egui::Ui, text: &str, required: bool, theme: &ThemeColors) {
    let label = egui::RichText::new(text)
        .color(theme.fg_dim)
        .size(FONT_SIZE_LABEL);

    ui.horizontal(|ui| {
        if required {
            ui.label(
                egui::RichText::new("*")
                    .color(theme.red)
                    .size(FONT_SIZE_LABEL),
            );
        }
        ui.label(label);
    });
}

/// Focus/hover ring shared by every input wrapper: egui draws the frame
/// before the inner TextEdit's focus state is known, so the ring is painted
/// over the border after the fact — same geometry, swapped color.
fn input_focus_ring(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    inner: &egui::Response,
    theme: &ThemeColors,
) {
    if inner.has_focus() || inner.hovered() {
        ui.painter().rect_stroke(
            rect,
            INPUT_ROUNDING,
            egui::Stroke::new(1.0, theme.focus_ring),
        );
    }
}

/// Standard text input field
pub fn text_input(
    ui: &mut egui::Ui,
    content: &mut String,
    hint: &str,
    theme: &ThemeColors,
) -> egui::Response {
    let frame = egui::Frame::none()
        .fill(theme.bg_secondary)
        .stroke(egui::Stroke::new(1.0, theme.input_border))
        .rounding(INPUT_ROUNDING)
        .inner_margin(egui::Margin::symmetric(INPUT_PADDING_X, INPUT_PADDING_Y))
        .show(ui, |ui| {
            let available_width = ui.available_width();
            ui.add_sized(
                [available_width, INPUT_HEIGHT],
                egui::TextEdit::singleline(content)
                    .hint_text(hint_text_style(hint, theme))
                    .frame(false),
            )
        });
    input_focus_ring(ui, frame.response.rect, &frame.inner, theme);
    frame.inner
}

/// Password input field
pub fn password_input(
    ui: &mut egui::Ui,
    content: &mut String,
    hint: &str,
    theme: &ThemeColors,
) -> egui::Response {
    let frame = egui::Frame::none()
        .fill(theme.bg_secondary)
        .stroke(egui::Stroke::new(1.0, theme.input_border))
        .rounding(INPUT_ROUNDING)
        .inner_margin(egui::Margin::symmetric(INPUT_PADDING_X, INPUT_PADDING_Y))
        .show(ui, |ui| {
            let available_width = ui.available_width();
            ui.add_sized(
                [available_width, INPUT_HEIGHT],
                egui::TextEdit::singleline(content)
                    .password(true)
                    .hint_text(hint_text_style(hint, theme))
                    .frame(false),
            )
        });
    input_focus_ring(ui, frame.response.rect, &frame.inner, theme);
    frame.inner
}

/// Multiline text area
pub fn text_area(
    ui: &mut egui::Ui,
    content: &mut String,
    hint: &str,
    height: f32,
    theme: &ThemeColors,
) {
    let mut inner = None;
    let frame = egui::Frame::none()
        .fill(theme.bg_secondary)
        .stroke(egui::Stroke::new(1.0, theme.input_border))
        .rounding(INPUT_ROUNDING)
        .inner_margin(egui::Margin::symmetric(INPUT_PADDING_X, INPUT_PADDING_Y))
        .show(ui, |ui| {
            inner = Some(
                ui.add_sized(
                    [ui.available_width(), height],
                    egui::TextEdit::multiline(content)
                        .hint_text(hint_text_style(hint, theme))
                        .frame(false),
                ),
            );
        });
    if let Some(inner) = inner.as_ref() {
        input_focus_ring(ui, frame.response.rect, inner, theme);
    }
}

/// Fixed-width input for inline use. Like [`text_input`], it hands back the
/// inner TextEdit's response so callers can key on `lost_focus`/`changed`.
pub fn fixed_input(
    ui: &mut egui::Ui,
    content: &mut String,
    hint: &str,
    width: f32,
    theme: &ThemeColors,
) -> egui::Response {
    let mut inner = None;
    let frame = egui::Frame::none()
        .fill(theme.bg_secondary)
        .stroke(egui::Stroke::new(1.0, theme.input_border))
        .rounding(INPUT_ROUNDING)
        .inner_margin(egui::Margin::symmetric(INPUT_PADDING_X, INPUT_PADDING_Y))
        .show(ui, |ui| {
            inner = Some(
                ui.add_sized(
                    [width, INPUT_HEIGHT],
                    egui::TextEdit::singleline(content)
                        .hint_text(hint_text_style(hint, theme))
                        .frame(false),
                ),
            );
        });
    if let Some(inner) = inner.as_ref() {
        input_focus_ring(ui, frame.response.rect, inner, theme);
    }
    inner.expect("the frame's closure always runs")
}

/// Fixed-width password input for inline use. Returns the inner response,
/// like [`fixed_input`].
pub fn fixed_password_input(
    ui: &mut egui::Ui,
    content: &mut String,
    hint: &str,
    width: f32,
    theme: &ThemeColors,
) -> egui::Response {
    let mut inner = None;
    let frame = egui::Frame::none()
        .fill(theme.bg_secondary)
        .stroke(egui::Stroke::new(1.0, theme.input_border))
        .rounding(INPUT_ROUNDING)
        .inner_margin(egui::Margin::symmetric(INPUT_PADDING_X, INPUT_PADDING_Y))
        .show(ui, |ui| {
            inner = Some(
                ui.add_sized(
                    [width, INPUT_HEIGHT],
                    egui::TextEdit::singleline(content)
                        .password(true)
                        .hint_text(hint_text_style(hint, theme))
                        .frame(false),
                ),
            );
        });
    if let Some(inner) = inner.as_ref() {
        input_focus_ring(ui, frame.response.rect, inner, theme);
    }
    inner.expect("the frame's closure always runs")
}

// ============================================================================
// Form Row Layouts
// ============================================================================

/// Single form field: label above, input below (fills width).
pub fn form_field(
    ui: &mut egui::Ui,
    label: &str,
    required: bool,
    content: &mut String,
    hint: &str,
    theme: &ThemeColors,
) {
    ui.vertical(|ui| {
        form_label(ui, label, required, theme);
        ui.add_space(SPACING_LABEL);
        text_input(ui, content, hint, theme);
    });
}

/// Password form field: label above, input below.
pub fn form_field_password(
    ui: &mut egui::Ui,
    label: &str,
    required: bool,
    content: &mut String,
    hint: &str,
    theme: &ThemeColors,
) {
    ui.vertical(|ui| {
        form_label(ui, label, required, theme);
        ui.add_space(SPACING_LABEL);
        password_input(ui, content, hint, theme);
    });
}

/// Two fields in one row: each with label above, input below
#[allow(clippy::too_many_arguments)]
pub fn form_field_2col(
    ui: &mut egui::Ui,
    label1: &str,
    required1: bool,
    content1: &mut String,
    hint1: &str,
    width1: f32,
    label2: &str,
    required2: bool,
    content2: &mut String,
    hint2: &str,
    width2: f32,
    theme: &ThemeColors,
) {
    ui.horizontal(|ui| {
        // First field: label above, input below
        ui.vertical(|ui| {
            form_label(ui, label1, required1, theme);
            ui.add_space(SPACING_LABEL);
            fixed_input(ui, content1, hint1, width1, theme);
        });

        ui.add_space(SPACING_INLINE);

        // Second field: label above, input below
        ui.vertical(|ui| {
            form_label(ui, label2, required2, theme);
            ui.add_space(SPACING_LABEL);
            fixed_input(ui, content2, hint2, width2, theme);
        });
    });
}

/// Two fields in one row: first text, second password (each with label above)
#[allow(clippy::too_many_arguments)]
pub fn form_field_2col_mixed(
    ui: &mut egui::Ui,
    label1: &str,
    required1: bool,
    content1: &mut String,
    hint1: &str,
    width1: f32,
    label2: &str,
    required2: bool,
    content2: &mut String,
    hint2: &str,
    width2: f32,
    theme: &ThemeColors,
) {
    ui.horizontal(|ui| {
        // First field: label above, input below
        ui.vertical(|ui| {
            form_label(ui, label1, required1, theme);
            ui.add_space(SPACING_LABEL);
            fixed_input(ui, content1, hint1, width1, theme);
        });

        ui.add_space(SPACING_INLINE);

        // Second field: label above, password input below
        ui.vertical(|ui| {
            form_label(ui, label2, required2, theme);
            ui.add_space(SPACING_LABEL);
            fixed_password_input(ui, content2, hint2, width2, theme);
        });
    });
}

/// Textarea form field: label above, textarea below
pub fn form_field_textarea(
    ui: &mut egui::Ui,
    label: &str,
    required: bool,
    content: &mut String,
    hint: &str,
    height: f32,
    theme: &ThemeColors,
) {
    ui.vertical(|ui| {
        form_label(ui, label, required, theme);
        ui.add_space(SPACING_LABEL);
        text_area(ui, content, hint, height, theme);
    });
}

/// Form separator line
pub fn form_separator(ui: &mut egui::Ui) {
    ui.add_space(8.0);
    ui.add(egui::Separator::default().spacing(0.0).horizontal());
    ui.add_space(8.0);
}

/// Section header label (for list headers, not form sections)
pub fn section_header(text: &str, theme: &ThemeColors) -> egui::RichText {
    egui::RichText::new(text)
        .color(theme.fg_dim)
        .size(12.0)
        .strong()
}

/// Form field label (alias for compatibility)
pub fn field_label(text: &str, theme: &ThemeColors) -> egui::RichText {
    egui::RichText::new(text).color(theme.fg_dim).size(12.0)
}

#[cfg(test)]
mod visual_tests {
    use super::*;
    use crate::ui::theme::ThemePreset;

    fn test_theme() -> ThemeColors {
        ThemePreset::TokyoNight.colors()
    }

    #[test]
    fn dialog_frame_uses_light_surface_style() {
        let theme = test_theme();
        let frame = dialog_frame(&theme);
        assert_eq!(
            frame.shadow, DIALOG_SHADOW,
            "dialogs share the one light shadow"
        );
        assert_eq!(
            frame.rounding,
            egui::Rounding::same(crate::ui::tokens::RADIUS_SURFACE),
            "dialogs use the surface rounding token"
        );
    }

    #[test]
    fn flat_drawer_frame_is_completely_flat() {
        let frame = flat_drawer_frame(egui::Color32::BLACK);
        assert_eq!(
            frame.shadow,
            egui::epaint::Shadow::NONE,
            "drawers carry no shadow"
        );
        assert_eq!(frame.rounding, egui::Rounding::ZERO);
        assert_eq!(frame.stroke, egui::Stroke::NONE);
        assert_eq!(frame.inner_margin, egui::Margin::ZERO);
    }

    #[test]
    fn truncate_galley_elides_at_width() {
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(320.0, 200.0),
            )),
            ..Default::default()
        };
        let color = egui::Color32::WHITE;
        let font = egui::FontId::proportional(13.0);
        let out = ctx.run(raw, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::none())
                .show(ctx, |ui| {
                    // A 100-char ASCII line and a CJK run both clip to the
                    // budget (byte slicing would panic on the CJK one).
                    // Elision is visual: `Galley::text()` still holds the
                    // full input, so assert on the laid-out row's glyphs.
                    for text in ["x".repeat(100), "部".repeat(80)] {
                        let g = truncate_galley(ui, &text, font.clone(), color, 120.0);
                        assert!(g.elided, "clipped galley reports elided");
                        assert_eq!(g.rows.len(), 1, "one row");
                        assert!(
                            g.size().x <= 120.0,
                            "galley width {} exceeds the budget",
                            g.size().x
                        );
                        assert_eq!(
                            g.rows[0].glyphs.last().map(|gl| gl.chr),
                            Some('…'),
                            "clipped row ends on the ellipsis"
                        );
                    }
                    // A short line comes back whole, no ellipsis.
                    let g = truncate_galley(ui, "short", font.clone(), color, 120.0);
                    assert!(!g.elided);
                    assert_eq!(g.rows[0].text(), "short");
                });
        });
        assert!(!out.shapes.is_empty());
    }

    #[test]
    fn row_hover_paints_flat_wash_no_strip() {
        let theme = test_theme();
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(320.0, 200.0),
            )),
            ..Default::default()
        };
        let row = egui::Rect::from_min_size(egui::pos2(8.0, 16.0), egui::vec2(300.0, 52.0));
        let out = ctx.run(raw, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::none())
                .show(ctx, |ui| {
                    row_hover(ui, row, true, &theme);
                });
        });
        let mut washes = 0usize;
        let mut strips = 0usize;
        for cs in &out.shapes {
            if let egui::Shape::Rect(r) = &cs.shape {
                if r.fill == theme.hover_bg && r.rect == row {
                    washes += 1;
                }
                // Any ≤1.5px-tall rect inside the row band is the retired
                // bottom-strip idiom.
                if r.rect.height() <= 1.5 && row.intersects(r.rect) {
                    strips += 1;
                }
            }
        }
        assert_eq!(washes, 1, "exactly one full-row hover_bg wash");
        assert_eq!(strips, 0, "no bottom shadow strip inside the row band");
    }

    /// A focused input wrapper repaints its border with the focus-ring
    /// color (shadcn inputs highlight on focus; the static border didn't).
    #[test]
    fn input_wrapper_shows_focus_ring() {
        let theme = test_theme();
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(320.0, 200.0),
            )),
            ..Default::default()
        };
        let mut content = String::new();
        // Frame 1: render and grab focus on the inner TextEdit.
        let _ = ctx.run(raw.clone(), |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::none())
                .show(ctx, |ui| {
                    let resp = text_input(ui, &mut content, "hint", &theme);
                    resp.request_focus();
                });
        });
        // Frame 2: while focused, the wrapper must repaint a focus_ring stroke.
        let out = ctx.run(raw, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::none())
                .show(ctx, |ui| {
                    let _ = text_input(ui, &mut content, "hint", &theme);
                });
        });
        let ring = out.shapes.iter().any(|cs| {
            matches!(
                &cs.shape,
                egui::Shape::Rect(r)
                    if r.stroke.width > 0.0 && r.stroke.color == theme.focus_ring
            )
        });
        assert!(
            ring,
            "a focused input wrapper must repaint its border with focus_ring"
        );
    }

    #[test]
    fn pill_rounding_is_half_height() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(56.0, 18.0));
        assert_eq!(pill_rounding(rect), 9.0);
    }

    #[test]
    fn modal_overlay_paints_full_screen_backdrop() {
        let theme = test_theme();
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0));
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        // Frame 1 is the Area's sizing pass (egui paints new areas
        // invisibly while measuring); frame 2 actually paints.
        let _ = ctx.run(raw.clone(), |ctx| {
            modal_overlay(ctx, egui::Id::new("overlay"), &theme);
        });
        let out = ctx.run(raw, |ctx| {
            modal_overlay(ctx, egui::Id::new("overlay"), &theme);
        });
        let painted = out.shapes.iter().any(|cs| {
            matches!(&cs.shape,
                egui::Shape::Rect(r)
                    if r.fill == theme.overlay_bg
                        && r.rect.width() >= screen.width()
                        && r.rect.height() >= screen.height()
            )
        });
        assert!(
            painted,
            "the overlay paints a full-screen overlay_bg backdrop"
        );
    }

    /// The overlay must block pointer hits on the panels below it while
    /// leaving the dialog itself clickable. This catches BOTH failure modes:
    /// an overlay that doesn't block (background flag set) and one whose
    /// layer order eats the dialog's clicks (dialog flag unset).
    #[test]
    fn modal_overlay_blocks_background_clicks_but_not_the_dialog() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let theme = test_theme();
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0));
        let background_clicked = std::sync::Arc::new(AtomicBool::new(false));
        let dialog_clicked = std::sync::Arc::new(AtomicBool::new(false));
        let dialog_btn_rect = std::sync::Arc::new(std::sync::Mutex::new(None::<egui::Rect>));

        let draw = |ctx: &egui::Context| {
            egui::CentralPanel::default()
                .frame(egui::Frame::none())
                .show(ctx, |ui| {
                    let bg_rect =
                        egui::Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(60.0, 30.0));
                    if ui.allocate_rect(bg_rect, egui::Sense::click()).clicked() {
                        background_clicked.store(true, Ordering::Relaxed);
                    }
                });
            modal_overlay(ctx, egui::Id::new("overlay"), &theme);
            egui::Window::new("dialog")
                .fixed_pos(egui::pos2(140.0, 100.0))
                .show(ctx, |ui| {
                    let resp = ui.button("OK");
                    *dialog_btn_rect.lock().unwrap() = Some(resp.rect);
                    if resp.clicked() {
                        dialog_clicked.store(true, Ordering::Relaxed);
                    }
                });
        };

        let raw = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        // Frame 1: register everything (hit-testing uses the previous pass).
        // Frame 2: settle — a Window does not honor fixed_pos on its first
        // pass, so the button rect used for clicking comes from THIS frame.
        let _ = ctx.run(raw.clone(), draw);
        let _ = ctx.run(raw.clone(), draw);
        let btn = dialog_btn_rect
            .lock()
            .unwrap()
            .expect("the dialog button rendered");

        let press_at = |ctx: &egui::Context, pos: egui::Pos2, pressed: bool| {
            let mut raw = raw.clone();
            raw.events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            });
            let _ = ctx.run(raw, draw);
        };
        let bg_center = egui::pos2(50.0, 35.0);
        press_at(&ctx, bg_center, true);
        press_at(&ctx, bg_center, false);
        assert!(
            !background_clicked.load(Ordering::Relaxed),
            "the overlay must swallow background clicks"
        );

        let btn_center = btn.center();
        press_at(&ctx, btn_center, true);
        press_at(&ctx, btn_center, false);
        assert!(
            dialog_clicked.load(Ordering::Relaxed),
            "the overlay must leave the dialog itself clickable"
        );
    }

    // -- confirm_dialog ------------------------------------------------------

    fn confirm_screen() -> egui::Rect {
        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0))
    }

    fn confirm_raw() -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(confirm_screen()),
            ..Default::default()
        }
    }

    /// The spec every confirm test uses. The button labels differ from the
    /// title on purpose — online sites reuse the title text as the confirm
    /// label ("Delete"), which would make shape-scanning ambiguous.
    fn confirm_spec(
        detail: Option<&'static str>,
        warning: Option<&'static str>,
    ) -> ConfirmDialog<'static> {
        ConfirmDialog {
            id: egui::Id::new("confirm_test"),
            title: "Remove it",
            message: "Are you sure?",
            detail,
            warning,
            confirm_label: "Confirm!",
            cancel_label: "Dismiss!",
        }
    }

    /// Shared fixture: draw the dialog for two settling frames (a Window does
    /// not honor its anchor on the first pass). Returns the context, the
    /// settled window rect, the settling frame's shapes, and the draw closure
    /// so click tests can keep rendering the SAME dialog across event frames.
    fn confirm_dialog_fixture(
        detail: Option<&'static str>,
        warning: Option<&'static str>,
    ) -> (
        egui::Context,
        egui::Rect,
        Vec<egui::epaint::ClippedShape>,
        impl Fn(&egui::Context, &mut Option<ConfirmOutcome>),
    ) {
        let theme = test_theme();
        let ctx = egui::Context::default();
        let draw = move |ctx: &egui::Context, outcome: &mut Option<ConfirmOutcome>| {
            *outcome = confirm_dialog(ctx, &theme, confirm_spec(detail, warning));
        };
        let mut outcome = None;
        let _ = ctx.run(confirm_raw(), |ctx| draw(ctx, &mut outcome));
        let out = ctx.run(confirm_raw(), |ctx| draw(ctx, &mut outcome));
        // Read the settled geometry AFTER frame 2: the first pass leaves the
        // window at the origin (sizing pass), the anchor lands on the second.
        let area = ctx.memory(|m| m.area_rect(egui::Id::new("confirm_test")));
        (
            ctx,
            area.expect("the dialog window rendered"),
            out.shapes,
            draw,
        )
    }

    /// The painted rect of the LAST (lowest) text shape matching `text` —
    /// the footer row when a string could appear twice. Buttons carry no
    /// explicit egui id, so shape-scanning is how tests find them.
    fn lowest_text_rect(shapes: &[egui::epaint::ClippedShape], text: &str) -> Option<egui::Rect> {
        shapes
            .iter()
            .filter_map(|cs| match &cs.shape {
                egui::Shape::Text(t) if t.galley.text() == text => {
                    Some(t.galley.rect.translate(t.pos.to_vec2()))
                }
                _ => None,
            })
            .max_by_key(|r: &egui::Rect| r.top().to_bits())
    }

    /// Press + release at `at`, rendering the same dialog each frame.
    fn click_confirm_dialog(
        ctx: &egui::Context,
        draw: &impl Fn(&egui::Context, &mut Option<ConfirmOutcome>),
        at: egui::Pos2,
        outcome: &mut Option<ConfirmOutcome>,
    ) {
        for pressed in [true, false] {
            let mut raw = confirm_raw();
            raw.events.push(egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            });
            let _ = ctx.run(raw, |ctx| draw(ctx, outcome));
        }
    }

    #[test]
    fn confirm_dialog_paints_overlay_and_centered_token_width_window() {
        let theme = test_theme();
        let (ctx, window, shapes, _draw) = confirm_dialog_fixture(None, None);
        let _ = ctx;
        let screen = confirm_screen();
        assert!(
            shapes.iter().any(|cs| matches!(&cs.shape,
                egui::Shape::Rect(r)
                    if r.fill == theme.overlay_bg
                        && r.rect.width() >= screen.width()
                        && r.rect.height() >= screen.height())),
            "the dialog must paint the full-screen overlay backdrop"
        );
        let eps = 0.5;
        assert!(
            (window.center().x - screen.center().x).abs() <= eps
                && (window.center().y - screen.center().y).abs() <= eps,
            "the dialog must sit centered on screen, got {window:?}"
        );
        let want = crate::ui::tokens::DIALOG_WIDTH_MD + 2.0 * 20.0;
        assert!(
            (window.width() - want).abs() <= eps,
            "the dialog width must be the DIALOG_WIDTH_MD token plus the frame's \
             two 20px margins, got {} (want {want})",
            window.width()
        );
    }

    #[test]
    fn confirm_dialog_confirms_on_confirm_click() {
        let (ctx, _window, shapes, draw) = confirm_dialog_fixture(None, None);
        let at = lowest_text_rect(&shapes, "Confirm!")
            .expect("the confirm button's text must be painted")
            .center();
        let mut outcome = None;
        click_confirm_dialog(&ctx, &draw, at, &mut outcome);
        assert!(
            matches!(outcome, Some(ConfirmOutcome::Confirmed)),
            "clicking the confirm button must report Confirmed, got {outcome:?}"
        );
    }

    #[test]
    fn confirm_dialog_cancels_on_cancel_click() {
        let (ctx, _window, shapes, draw) = confirm_dialog_fixture(None, None);
        let at = lowest_text_rect(&shapes, "Dismiss!")
            .expect("the cancel button's text must be painted")
            .center();
        let mut outcome = None;
        click_confirm_dialog(&ctx, &draw, at, &mut outcome);
        assert!(
            matches!(outcome, Some(ConfirmOutcome::Cancelled)),
            "clicking the cancel button must report Cancelled, got {outcome:?}"
        );
    }

    #[test]
    fn confirm_dialog_renders_warning_and_detail_rows_when_present() {
        let (_ctx, _window, shapes, _draw) =
            confirm_dialog_fixture(Some("Cannot be undone"), Some("3 hosts use it"));
        for text in ["Are you sure?", "3 hosts use it", "Cannot be undone"] {
            assert!(
                shapes
                    .iter()
                    .any(|cs| matches!(&cs.shape, egui::Shape::Text(t) if t.galley.text() == text)),
                "the dialog must paint the {text:?} row"
            );
        }
    }

    #[test]
    fn confirm_dialog_omits_warning_and_detail_rows_when_none() {
        let (_ctx, _window, shapes, _draw) = confirm_dialog_fixture(None, None);
        for text in ["3 hosts use it", "Cannot be undone"] {
            assert!(
                !shapes
                    .iter()
                    .any(|cs| matches!(&cs.shape, egui::Shape::Text(t) if t.galley.text() == text)),
                "a dialog without {text:?} must not paint that row"
            );
        }
    }
}
