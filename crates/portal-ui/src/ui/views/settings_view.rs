use eframe::egui;

use crate::app::PortalApp;
use crate::app::SettingsSection;
use crate::ui::fonts;
use crate::ui::i18n::Language;
use crate::ui::icons::{self, Icon, IconStyle};
use crate::ui::theme::ThemePreset;
use crate::ui::tokens::*;
use crate::ui::widgets;

/// How often the notifications section re-probes the platform's permission
/// state while visible (cheap enough per probe, pointless per frame).
const NOTIFY_STATUS_PROBE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Shared widths for the settings page's form controls — every field sits on
/// the `widgets` framed input style at one of these widths, so rows from
/// different sections align.
const SETTINGS_FIELD_W: f32 = 300.0;
/// Width of the inline scope-value input (sits on the same row as its combo).
const SETTINGS_INLINE_W: f32 = 180.0;
/// Height cap of the nested memory-entry list (it scrolls internally).
const MEMORY_LIST_MAX_H: f32 = 240.0;

/// Compact relative label for a memory entry's last-used time (unix secs):
/// sub-day deltas render as a short `5m`-style chip, older entries fall back
/// to a plain date. Display only — matches the app's other hand-rolled time
/// labels.
fn memory_last_used(secs: u64) -> String {
    let d = portal::agent::memory::unix_now().saturating_sub(secs);
    if d < 60 {
        format!("{d}s")
    } else if d < 3600 {
        format!("{}m", d / 60)
    } else if d < 86_400 {
        format!("{}h", d / 3600)
    } else if d < 30 * 86_400 {
        format!("{}d", d / 86_400)
    } else {
        chrono::DateTime::from_timestamp(secs as i64, 0)
            .map(|t| t.format("%Y-%m-%d").to_string())
            .unwrap_or_default()
    }
}

/// Localized "N uses" label for a memory entry's injected-count chip.
fn memory_use_label(uses: u64, lang: &Language) -> String {
    lang.tf("uses_count", &uses.to_string())
}

/// A memory entry not injected for [`portal::agent::skill_stats::SKILL_STALE_DAYS`]
/// days reads as stale (the same 30-day rule the Skills tab uses — one
/// shared threshold, two surfaces).
fn memory_is_stale(last_used_at: u64) -> bool {
    portal::agent::skill_stats::is_stale(last_used_at, portal::agent::memory::unix_now())
}

/// Reverse attribution: the skills whose LAST approved load this entry was
/// part of (its id was in the injected set that turn). `None` = no skill
/// records it — the row gets no hover. Pure so tests pin the matching.
fn memory_influenced_by(
    stats: &[portal::agent::skill_stats::SkillStat],
    id: u64,
    lang: &Language,
) -> Option<String> {
    let names: Vec<&str> = stats
        .iter()
        .filter(|s| s.last_memory_ids.contains(&id))
        .map(|s| s.name.as_str())
        .collect();
    if names.is_empty() {
        None
    } else {
        Some(lang.tf("mem_used_by", &names.join(", ")))
    }
}

impl PortalApp {
    pub fn apply_visuals(&self, ctx: &egui::Context) {
        // Use light or dark base visuals depending on theme
        let is_light_theme = matches!(
            self.theme_preset,
            ThemePreset::SolarizedLight | ThemePreset::GitHubLight | ThemePreset::OneLight
        );
        let mut visuals = if is_light_theme {
            egui::Visuals::light()
        } else {
            egui::Visuals::dark()
        };

        visuals.panel_fill = self.theme.bg_primary;
        visuals.window_fill = self.theme.menu_bg;
        visuals.extreme_bg_color = self.theme.input_bg;
        visuals.faint_bg_color = self.theme.bg_elevated;

        // Border color derived from theme
        let border = self.theme.input_border;

        // Non-interactive widgets (labels, separators)
        visuals.widgets.noninteractive.bg_fill = self.theme.bg_secondary;
        visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, self.theme.fg_primary);

        // Inactive widgets (text inputs, buttons not hovered)
        visuals.widgets.inactive.bg_fill = self.theme.bg_secondary;
        visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, border);
        visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, self.theme.fg_primary);

        // Hovered widgets
        visuals.widgets.hovered.bg_fill = self.theme.bg_elevated;
        visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, self.theme.focus_ring);
        visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, self.theme.fg_primary);

        // Active / focused widgets
        visuals.widgets.active.bg_fill = self.theme.bg_elevated;
        visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0, self.theme.accent);
        visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0, self.theme.fg_primary);

        // Selection highlight
        visuals.selection.bg_fill = self.theme.accent_alpha(60);
        visuals.selection.stroke = egui::Stroke::new(1.0, self.theme.accent);

        // Override text cursor color
        visuals.text_cursor.stroke = egui::Stroke::new(2.0, self.theme.fg_primary);

        // Don't override text color - let individual widgets control it
        visuals.override_text_color = None;

        // Unified rounding (shadcn: 6px buttons/inputs, 8px windows)
        visuals.widgets.noninteractive.rounding = egui::Rounding::same(6.0);
        visuals.widgets.inactive.rounding = egui::Rounding::same(6.0);
        visuals.widgets.hovered.rounding = egui::Rounding::same(6.0);
        visuals.widgets.active.rounding = egui::Rounding::same(6.0);
        visuals.window_rounding = egui::Rounding::same(8.0);

        // Non-interactive border from theme
        visuals.widgets.noninteractive.bg_stroke = egui::Stroke::NONE;

        ctx.set_visuals(visuals);
    }

    pub fn apply_fonts(&mut self, ctx: &egui::Context) {
        // Full synchronous rebuild includes the CJK fallback, so the deferred
        // loader becomes moot.
        let fonts = fonts::load_fonts(&self.custom_font_path);
        ctx.set_fonts(fonts);
        self.fonts_dirty = false;
        self.cjk_font_rx = None;
    }

    pub fn show_settings_view(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        window_idx: usize,
    ) {
        let theme = self.theme.clone();
        let lang = self.language;
        let mut changed = false;

        ui.add_space(SPACE_XL);
        ui.horizontal(|ui| {
            ui.add_space(SPACE_XL);
            ui.label(widgets::section_header(lang.t("settings"), &theme));
        });
        ui.add_space(SPACE_LG);

        // Two-column layout: a fixed-width vertical nav on the left, the active
        // section's content fills the remaining width on the right (macOS System
        // Settings style). The right column is given an explicit width so its
        // vertical ScrollArea and containing fields lay out as a normal page
        // instead of being squeezed into a single row by the outer horizontal.
        const NAV_WIDTH: f32 = 176.0;
        ui.horizontal_top(|ui| {
            ui.add_space(SPACE_XL);
            let remaining = ui.available_width();

            // ── Left navigation ──
            ui.allocate_ui_with_layout(
                egui::vec2(NAV_WIDTH, ui.available_height()),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    let sections: [(SettingsSection, &str); 5] = [
                        (SettingsSection::General, "general"),
                        (SettingsSection::Appearance, "appearance"),
                        (SettingsSection::Terminal, "terminal"),
                        (SettingsSection::Ai, "ai"),
                        (SettingsSection::Shortcuts, "shortcuts"),
                    ];
                    for (section, key) in sections {
                        let selected = self.settings_section == section;
                        let text = if selected {
                            egui::RichText::new(lang.t(key))
                                .color(theme.fg_primary)
                                .size(FONT_BASE)
                                .strong()
                        } else {
                            egui::RichText::new(lang.t(key))
                                .color(theme.fg_dim)
                                .size(FONT_BASE)
                        };
                        let resp = ui.add_sized(
                            [NAV_WIDTH - 16.0, 26.0],
                            egui::SelectableLabel::new(selected, text),
                        );
                        if resp.clicked() {
                            self.settings_section = section;
                        }
                    }
                },
            );

            // ── Right content (fills the remaining width) ──
            ui.add_space(SPACE_MD);
            ui.separator();
            ui.add_space(SPACE_MD);

            let content_width = (remaining - NAV_WIDTH - 3.0 * SPACE_MD - 8.0).max(240.0);
            ui.allocate_ui_with_layout(
                egui::vec2(content_width, ui.available_height()),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            egui::Frame {
                                inner_margin: egui::Margin::symmetric(SPACE_LG, SPACE_MD),
                                ..Default::default()
                            }
                            .show(ui, |ui| {
                                ui.set_min_width(content_width - 2.0 * SPACE_LG);
                                ui.spacing_mut().item_spacing.y = 12.0;
                                match self.settings_section {
                                    SettingsSection::Appearance => {
                                        self.render_appearance_section(
                                            ctx,
                                            ui,
                                            &theme,
                                            lang,
                                            &mut changed,
                                        );
                                    }
                                    SettingsSection::Terminal => {
                                        self.render_terminal_section(
                                            ui,
                                            &theme,
                                            lang,
                                            &mut changed,
                                        );
                                    }
                                    SettingsSection::Ai => {
                                        self.render_ai_section(
                                            ctx,
                                            ui,
                                            &theme,
                                            lang,
                                            &mut changed,
                                            window_idx,
                                        );
                                    }
                                    SettingsSection::Shortcuts => {
                                        self.render_shortcuts_section(
                                            ctx,
                                            ui,
                                            &theme,
                                            lang,
                                            &mut changed,
                                        );
                                    }
                                    SettingsSection::General => {
                                        self.render_general_section(ui, &theme, lang, &mut changed);
                                    }
                                }
                            });
                        });
                },
            );
        });

        if changed {
            // Debounced: a slider drag sets `changed` every frame, and a
            // per-frame fsync'd write would hammer the disk for the drag.
            self.mark_settings_dirty();
        }
    }

    /// Appearance section: font, theme, and language.
    fn render_appearance_section(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        theme: &crate::ui::theme::ThemeColors,
        lang: crate::ui::i18n::Language,
        changed: &mut bool,
    ) {
        ui.label(
            egui::RichText::new(lang.t("font"))
                .color(theme.fg_primary)
                .size(14.0)
                .strong(),
        );
        ui.add_space(SPACE_XS);

        ui.horizontal(|ui| {
            ui.label(widgets::field_label(lang.t("font_size"), theme));
            ui.add_space(SPACE_SM);
            let slider = ui.add(
                egui::Slider::new(&mut self.settings.font_size, 8.0..=32.0)
                    .step_by(1.0)
                    .text("px"),
            );
            if slider.changed() {
                *changed = true;
            }
        });

        ui.horizontal(|ui| {
            ui.label(widgets::field_label(lang.t("custom_font"), theme));
            ui.add_space(SPACE_SM);
            let resp = widgets::fixed_input(
                ui,
                &mut self.custom_font_path,
                "/path/to/font.ttf",
                SETTINGS_FIELD_W,
                theme,
            );
            if resp.lost_focus() {
                self.fonts_dirty = true;
                *changed = true;
            }
        });

        ui.add_space(SPACE_LG);
        ui.separator();
        ui.add_space(SPACE_SM);

        ui.label(
            egui::RichText::new(lang.t("theme"))
                .color(theme.fg_primary)
                .size(14.0)
                .strong(),
        );
        ui.add_space(SPACE_XS);

        for preset in ThemePreset::all() {
            if ui
                .selectable_value(&mut self.theme_preset, *preset, preset.label())
                .clicked()
            {
                self.theme = self.theme_preset.colors();
                self.apply_visuals(ctx);
                *changed = true;
            }
        }

        ui.add_space(SPACE_LG);
        ui.separator();
        ui.add_space(SPACE_SM);

        // ── Background image ──
        // The texture itself loads lazily in render_terminal_content when the
        // user returns to a terminal view; here we only edit the settings.
        ui.label(
            egui::RichText::new(lang.t("terminal_background"))
                .color(theme.fg_primary)
                .size(14.0)
                .strong(),
        );
        ui.add_space(SPACE_XS);
        ui.label(
            egui::RichText::new(lang.t("terminal_background_desc"))
                .color(theme.fg_dim)
                .size(FONT_SM),
        );

        ui.horizontal(|ui| {
            ui.label(widgets::field_label(
                lang.t("terminal_background_image"),
                theme,
            ));
            ui.add_space(SPACE_SM);
            if ui.button(lang.t("choose_image")).clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("images", &["png", "jpg", "jpeg", "gif", "webp", "bmp"])
                    .pick_file()
                {
                    self.terminal_background_image = path.to_string_lossy().to_string();
                    *changed = true;
                }
            }
            if !self.terminal_background_image.is_empty()
                && ui.button(lang.t("clear_image")).clicked()
            {
                self.terminal_background_image.clear();
                *changed = true;
            }
        });
        if !self.terminal_background_image.is_empty() {
            ui.label(
                egui::RichText::new(&self.terminal_background_image)
                    .color(theme.hint_color())
                    .size(FONT_SM),
            );
        }

        ui.horizontal(|ui| {
            ui.label(widgets::field_label(lang.t("background_opacity"), theme));
            ui.add_space(SPACE_SM);
            let slider = ui.add(
                egui::Slider::new(&mut self.settings.terminal_background_opacity, 0.0..=1.0)
                    .custom_formatter(|v, _| format!("{}%", (v * 100.0).round() as i32))
                    .custom_parser(|s| {
                        s.trim()
                            .trim_end_matches('%')
                            .parse::<f64>()
                            .ok()
                            .map(|v| v / 100.0)
                    }),
            );
            if slider.changed() {
                *changed = true;
            }
        });
    }

    /// Terminal section: scrollback and SSH keepalive.
    fn render_terminal_section(
        &mut self,
        ui: &mut egui::Ui,
        theme: &crate::ui::theme::ThemeColors,
        lang: crate::ui::i18n::Language,
        changed: &mut bool,
    ) {
        ui.label(
            egui::RichText::new(lang.t("terminal"))
                .color(theme.fg_primary)
                .size(14.0)
                .strong(),
        );
        ui.add_space(SPACE_XS);

        ui.horizontal(|ui| {
            ui.label(widgets::field_label(lang.t("scrollback_limit"), theme));
            ui.add_space(SPACE_SM);
            let slider = ui.add(
                egui::Slider::new(&mut self.settings.scrollback_limit_mb, 10..=1000)
                    .step_by(10.0)
                    .text("MB"),
            );
            if slider.changed() {
                *changed = true;
            }
        });

        // Auto-record: every new session records as asciicast from byte zero.
        ui.add_space(SPACE_SM);
        if ui
            .checkbox(
                &mut self.settings.auto_record_sessions,
                lang.t("auto_record"),
            )
            .changed()
        {
            *changed = true;
        }
        ui.label(
            egui::RichText::new(lang.t("auto_record_desc"))
                .color(theme.fg_dim)
                .size(FONT_SM),
        );

        // Recordings: retention policy — the safety net for auto-record,
        // which otherwise accumulates .cast files forever.
        ui.add_space(SPACE_LG);
        ui.separator();
        ui.add_space(SPACE_SM);

        ui.label(
            egui::RichText::new(lang.t("recordings_section"))
                .color(theme.fg_primary)
                .size(14.0)
                .strong(),
        );
        ui.add_space(SPACE_XS);

        ui.horizontal(|ui| {
            ui.label(widgets::field_label(lang.t("recordings_retention"), theme));
            ui.add_space(SPACE_SM);
            let slider = ui.add(
                egui::Slider::new(&mut self.settings.recordings_retention_days, 0..=365)
                    .step_by(1.0)
                    .text(lang.t("unit_days")),
            );
            if slider.changed() {
                *changed = true;
            }
        });
        ui.label(
            egui::RichText::new(lang.t("recordings_retention_desc"))
                .color(theme.fg_dim)
                .size(FONT_SM),
        );

        ui.add_space(SPACE_SM);
        ui.horizontal(|ui| {
            ui.label(widgets::field_label(lang.t("recordings_max_total"), theme));
            ui.add_space(SPACE_SM);
            let slider = ui.add(
                egui::Slider::new(&mut self.settings.recordings_max_total_mb, 0..=10240)
                    .step_by(100.0)
                    .text("MB"),
            );
            if slider.changed() {
                *changed = true;
            }
        });
        ui.label(
            egui::RichText::new(lang.t("recordings_max_total_desc"))
                .color(theme.fg_dim)
                .size(FONT_SM),
        );

        // Current usage + a shortcut to the folder (the replay library is the
        // content manager; this is the policy page's reality check).
        ui.add_space(SPACE_SM);
        ui.horizontal(|ui| {
            let dir = portal::terminal::cast::recordings_dir();
            if ui.button(lang.t("replay_open_folder")).clicked() {
                let _ = portal::opener::open_folder(&dir);
            }
            let mut count = 0usize;
            let mut total: u64 = 0;
            // Shared, TTL-cached scan with the replay page (read_dir + header
            // peeks are file I/O — not per-frame work).
            for r in crate::ui::views::replay_view::cached_recordings(ui.ctx()).iter() {
                count += 1;
                total += r.size_bytes();
            }
            ui.label(
                egui::RichText::new(format!(
                    "{} · {}",
                    lang.tf("recordings_files", &count.to_string()),
                    crate::ui::views::sftp::format::format_file_size(total)
                ))
                .color(theme.fg_dim)
                .size(FONT_SM),
            );
        });

        ui.add_space(SPACE_LG);
        ui.separator();
        ui.add_space(SPACE_SM);

        ui.label(
            egui::RichText::new("SSH")
                .color(theme.fg_primary)
                .size(14.0)
                .strong(),
        );
        ui.add_space(SPACE_XS);

        ui.horizontal(|ui| {
            ui.label(widgets::field_label(lang.t("ssh_keepalive"), theme));
            ui.add_space(SPACE_SM);
            let slider = ui.add(
                egui::Slider::new(&mut self.settings.ssh_keepalive_interval, 0..=300)
                    .step_by(5.0)
                    .text("s"),
            );
            if slider.changed() {
                *changed = true;
            }
        });
        ui.label(
            egui::RichText::new(lang.t("ssh_keepalive_desc"))
                .color(theme.fg_dim)
                .size(FONT_SM),
        );
    }

    /// AI section: LLM provider, base URL, model, and API key.
    fn render_ai_section(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        theme: &crate::ui::theme::ThemeColors,
        lang: crate::ui::i18n::Language,
        changed: &mut bool,
        window_idx: usize,
    ) {
        ui.label(
            egui::RichText::new(lang.t("llm"))
                .color(theme.fg_primary)
                .size(14.0)
                .strong(),
        );
        ui.add_space(SPACE_XS);

        // Provider
        ui.horizontal(|ui| {
            ui.label(widgets::field_label(lang.t("llm_provider"), theme));
            ui.add_space(SPACE_SM);
            let backend = self.settings.llm.backend;
            let selected = match backend {
                portal::llm::types::LlmBackend::OpenAiCompatible => lang.t("llm_provider_openai"),
                portal::llm::types::LlmBackend::Anthropic => lang.t("llm_provider_anthropic"),
            };
            widgets::style_combo_button(ui, theme);
            egui::ComboBox::from_id_salt("llm_provider_combo")
                .selected_text(
                    egui::RichText::new(selected)
                        .color(theme.accent)
                        .size(FONT_MD),
                )
                .width(220.0)
                .show_ui(ui, |ui| {
                    widgets::style_dropdown(ui, theme);
                    if widgets::dropdown_item(
                        ui,
                        theme,
                        lang.t("llm_provider_openai"),
                        matches!(backend, portal::llm::types::LlmBackend::OpenAiCompatible),
                    )
                    .clicked()
                    {
                        self.settings.llm.backend =
                            portal::llm::types::LlmBackend::OpenAiCompatible;
                        *changed = true;
                        ui.close_menu();
                    }
                    if widgets::dropdown_item(
                        ui,
                        theme,
                        lang.t("llm_provider_anthropic"),
                        matches!(backend, portal::llm::types::LlmBackend::Anthropic),
                    )
                    .clicked()
                    {
                        self.settings.llm.backend = portal::llm::types::LlmBackend::Anthropic;
                        *changed = true;
                        ui.close_menu();
                    }
                });
        });

        // Base URL — required for OpenAI-compatible, optional for Anthropic
        // (blank falls back to https://api.anthropic.com).
        let base_url_hint: &str =
            if self.settings.llm.backend == portal::llm::types::LlmBackend::OpenAiCompatible {
                "https://api.openai.com/v1"
            } else {
                "https://api.anthropic.com"
            };
        ui.horizontal(|ui| {
            ui.label(widgets::field_label(lang.t("llm_base_url"), theme));
            ui.add_space(SPACE_SM);
            let resp = widgets::fixed_input(
                ui,
                &mut self.settings.llm.base_url,
                base_url_hint,
                SETTINGS_FIELD_W,
                theme,
            );
            if resp.lost_focus() {
                *changed = true;
            }
        });

        // Model
        ui.horizontal(|ui| {
            ui.label(widgets::field_label(lang.t("llm_model"), theme));
            ui.add_space(SPACE_SM);
            let resp = widgets::fixed_input(
                ui,
                &mut self.settings.llm.model,
                "gpt-4o / claude-sonnet-4-5",
                SETTINGS_FIELD_W,
                theme,
            );
            if resp.lost_focus() {
                *changed = true;
            }
        });

        // API key (stored in keychain, never echoed back)
        ui.horizontal(|ui| {
            ui.label(widgets::field_label(lang.t("llm_api_key"), theme));
            ui.add_space(SPACE_SM);
            widgets::fixed_password_input(
                ui,
                &mut self.llm_key_draft,
                if self.settings.llm.has_api_key {
                    "••••••••"
                } else {
                    ""
                },
                SETTINGS_FIELD_W,
                theme,
            );
            let save_clicked = ui
                .add(widgets::primary_button(lang.t("llm_api_key_save"), theme))
                .clicked();
            if save_clicked && !self.llm_key_draft.trim().is_empty() {
                // Storing the AI API key writes the OS keychain — owner-gated
                // like every other keychain operation.
                if self.owner_gate_or_request(
                    window_idx,
                    crate::ui::state::owner_gate::PendingOwnerAction::SaveLlmKey,
                    "owner_verify_reason_keychain",
                ) {
                    self.store_llm_key_from_draft();
                }
            }
        });

        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(lang.t("llm_api_key_desc"))
                    .color(theme.fg_dim)
                    .size(FONT_SM),
            );
            let clear_clicked = self.settings.llm.has_api_key
                && ui
                    .add(widgets::text_button(
                        lang.t("llm_api_key_clear"),
                        theme.fg_dim,
                    ))
                    .clicked();
            if clear_clicked
                && self.owner_gate_or_request(
                    window_idx,
                    crate::ui::state::owner_gate::PendingOwnerAction::ClearLlmKey,
                    "owner_verify_reason_keychain",
                )
            {
                self.clear_llm_key_now();
            }
        });

        // Terminal-context privacy gate: what the AI may read from the
        // focused terminal at send time (terminal/digest.rs). Read fresh
        // from settings each frame — the next send picks the toggle up
        // with no restart.
        ui.add_space(SPACE_LG);
        ui.separator();
        ui.add_space(SPACE_SM);
        let digest = ui.checkbox(
            &mut self.settings.ai_terminal_context,
            lang.t("ai_terminal_context"),
        );
        if digest.changed() {
            *changed = true;
        }
        ui.label(
            egui::RichText::new(lang.t("ai_terminal_context_desc"))
                .color(theme.fg_dim)
                .size(FONT_SM),
        );

        // Skills gate: whether the AI sees the user's saved snippets and
        // skill files and gets the run_skill / load_skill tools (which
        // still park on their approval modals every time). Read fresh each
        // frame — no restart.
        ui.add_space(SPACE_SM);
        let skills = ui.checkbox(&mut self.settings.ai_skills_enabled, lang.t("ai_skills"));
        if skills.changed() {
            *changed = true;
        }
        ui.label(
            egui::RichText::new(lang.t("ai_skills_desc"))
                .color(theme.fg_dim)
                .size(FONT_SM),
        );
        ui.add_space(SPACE_XS);
        ui.label(
            egui::RichText::new(lang.t("ai_skills_confirm"))
                .color(theme.fg_dim)
                .size(FONT_SM),
        );

        ui.add_space(SPACE_LG);
        ui.separator();
        ui.add_space(SPACE_SM);
        self.render_memory_manager(ctx, ui, theme, lang, changed);
    }

    /// Knowledge-memory manager: the AI-access toggle + the manual entry
    /// list/editor. Reads the store through the shared handle (short locks
    /// only — the AI runner parks between them, so nothing here can block a
    /// pending approval). Deliberately usable while `ai_memory_enabled` is
    /// off: the toggle gates AI access, not user management.
    fn render_memory_manager(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        theme: &crate::ui::theme::ThemeColors,
        lang: crate::ui::i18n::Language,
        changed: &mut bool,
    ) {
        let mem_toggle = ui.checkbox(&mut self.settings.ai_memory_enabled, lang.t("ai_memory"));
        if mem_toggle.changed() {
            *changed = true;
        }
        ui.label(
            egui::RichText::new(lang.t("ai_memory_desc"))
                .color(theme.fg_dim)
                .size(FONT_SM),
        );

        // Snapshot for display; the lock is held only for the clone.
        let mem = std::sync::Arc::clone(&self.ai_memory);
        let entries: Vec<portal::agent::memory::KnowledgeEntry> =
            portal::agent::memory::with_store(&mem, |s| s.entries().to_vec());
        // Skill-stats snapshot for the reverse-attribution hover (which
        // skills' last load this entry influenced); same short-lock rule.
        let skill_stats: Vec<portal::agent::skill_stats::SkillStat> =
            portal::agent::skill_stats::with_stats(&self.ai_skill_stats, |s| s.stats().to_vec());

        ui.add_space(SPACE_XS);
        ui.label(
            egui::RichText::new(lang.tf("ai_memory_entries", &entries.len().to_string()))
                .color(theme.fg_dim)
                .size(FONT_SM),
        );
        if !self.settings.ai_memory_enabled {
            ui.label(
                egui::RichText::new(lang.t("ai_memory_off_note"))
                    .color(theme.fg_dim)
                    .size(FONT_SM),
            );
        }

        egui::ScrollArea::vertical()
            .max_height(MEMORY_LIST_MAX_H)
            .show(ui, |ui| {
                if entries.is_empty() {
                    ui.label(
                        egui::RichText::new(lang.t("ai_memory_empty"))
                            .color(theme.fg_dim)
                            .size(FONT_SM),
                    );
                    return;
                }
                for e in &entries {
                    // Two-line house row (§3.7): the entry text on top
                    // (FONT_BASE), `#id · scope · uses · last-used` beneath
                    // (FONT_XS). Painter-side layout inside an exact-size
                    // allocation — the keychain row idiom.
                    let width = ui.available_width();
                    let (rect, row) = ui.allocate_exact_size(
                        egui::vec2(width, LIST_ROW_HEIGHT),
                        egui::Sense::hover(),
                    );
                    widgets::row_hover(ui, rect, row.hovered(), theme);

                    let text_x = rect.min.x + SPACE_MD;
                    let icon_side = 16.0;
                    let icon_rect = egui::Rect::from_center_size(
                        egui::pos2(rect.right() - SPACE_MD - icon_side / 2.0, rect.center().y),
                        egui::vec2(icon_side, icon_side),
                    );

                    // Line 1: the entry text, budgeted so it cannot run
                    // under the delete icon.
                    let text_galley = widgets::truncate_galley(
                        ui,
                        &e.text,
                        egui::FontId::proportional(FONT_BASE),
                        theme.fg_primary,
                        icon_rect.left() - SPACE_SM - text_x,
                    );
                    ui.painter().galley(
                        egui::pos2(text_x, rect.min.y + 18.0 - text_galley.size().y * 0.5),
                        text_galley,
                        theme.fg_primary,
                    );

                    // Line 2: the metadata run, painted segment by segment so
                    // the last-used chip can flag staleness in warning color;
                    // a run that would reach the delete icon clips with an
                    // ellipsis.
                    let last_color = if memory_is_stale(e.last_used_at) {
                        theme.warning
                    } else {
                        theme.fg_dim
                    };
                    let font = egui::FontId::proportional(FONT_XS);
                    let meta = [
                        (format!("#{}", e.id), theme.fg_dim),
                        (e.scope.label().to_owned(), theme.fg_dim),
                        (memory_use_label(e.use_count, &lang), theme.fg_dim),
                        (memory_last_used(e.last_used_at), last_color),
                    ];
                    let dot =
                        ui.painter()
                            .layout_no_wrap(" · ".to_owned(), font.clone(), theme.fg_dim);
                    let mut x = text_x;
                    let meta_budget = icon_rect.left() - SPACE_SM - x;
                    let meta_y = rect.min.y + 34.0;
                    let mut clipped = false;
                    for (i, (text, color)) in meta.iter().enumerate() {
                        let galley =
                            ui.painter()
                                .layout_no_wrap(text.clone(), font.clone(), *color);
                        let (w, h) = (galley.size().x, galley.size().y);
                        let advance = w + if i == 0 { 0.0 } else { dot.size().x };
                        if x + advance > meta_budget {
                            clipped = true;
                            break;
                        }
                        if i > 0 {
                            ui.painter().galley(
                                egui::pos2(x, meta_y - dot.size().y * 0.5),
                                dot.clone(),
                                theme.fg_dim,
                            );
                            x += dot.size().x;
                        }
                        ui.painter()
                            .galley(egui::pos2(x, meta_y - h * 0.5), galley, *color);
                        x += w;
                    }
                    if clipped {
                        let ell = ui
                            .painter()
                            .layout_no_wrap("…".to_string(), font, theme.fg_dim);
                        ui.painter().galley(
                            egui::pos2(x, meta_y - ell.size().y * 0.5),
                            ell,
                            theme.fg_dim,
                        );
                    }

                    // Row-edge delete: the trash icon, dim at rest and red on
                    // hover — the shared icon_button treatment, drawn inline
                    // (interact + paint) so it can pin inside the row already
                    // allocated above.
                    let trash = ui
                        .interact(
                            icon_rect,
                            ui.id().with("ai_memory_delete").with(e.id),
                            egui::Sense::click(),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if trash.hovered() {
                        ui.painter()
                            .rect_filled(icon_rect, RADIUS_CONTROL, theme.hover_bg);
                    }
                    icons::paint_in_rect(
                        ui.painter(),
                        icon_rect,
                        Icon::Trash2,
                        IconStyle::INLINE,
                        if trash.hovered() {
                            theme.red
                        } else {
                            theme.fg_dim
                        },
                    );
                    if trash.clicked() {
                        self.ai_memory_confirm_delete = Some(e.id);
                    }

                    // Reverse attribution hover: which skills' last load
                    // this entry was part of. Silent when none.
                    if let Some(hint) = memory_influenced_by(&skill_stats, e.id, &lang) {
                        row.on_hover_text(hint);
                    }
                }
            });

        // Inline error from the last add attempt (gate refusal / cap full /
        // too long). Cleared by the next successful add or blank no-op.
        if let Some(err) = &self.ai_memory_error {
            ui.add_space(SPACE_XS);
            ui.label(egui::RichText::new(err).color(theme.red).size(FONT_SM));
        }

        // Manual add: draft on its own row, then scope binding + Add.
        ui.add_space(SPACE_SM);
        ui.label(
            egui::RichText::new(lang.t("ai_memory_new_entry"))
                .color(theme.fg_primary)
                .size(FONT_SM)
                .strong(),
        );
        widgets::text_input(
            ui,
            &mut self.ai_memory_draft,
            lang.t("ai_memory_new_entry"),
            theme,
        );
        ui.horizontal(|ui| {
            ui.label(widgets::field_label(lang.t("ai_memory_scope"), theme));
            let scope_names = [
                lang.t("ai_memory_scope_global"),
                lang.t("ai_memory_scope_host"),
                lang.t("ai_memory_scope_dir"),
            ];
            let selected = scope_names[self.ai_memory_scope.min(2)];
            egui::ComboBox::from_id_salt("ai_memory_scope_combo")
                .selected_text(
                    egui::RichText::new(selected)
                        .color(theme.accent)
                        .size(FONT_MD),
                )
                .width(140.0)
                .show_ui(ui, |ui| {
                    widgets::style_dropdown(ui, theme);
                    for (i, name) in scope_names.iter().enumerate() {
                        if widgets::dropdown_item(ui, theme, *name, self.ai_memory_scope == i)
                            .clicked()
                        {
                            self.ai_memory_scope = i;
                            ui.close_menu();
                        }
                    }
                });
            // Host/dir bindings take a value (global ignores it).
            if self.ai_memory_scope != 0 {
                widgets::fixed_input(
                    ui,
                    &mut self.ai_memory_scope_value,
                    lang.t("ai_memory_scope_value"),
                    SETTINGS_INLINE_W,
                    theme,
                );
            }
            if ui
                .add(widgets::primary_button(lang.t("ai_memory_add"), theme))
                .clicked()
            {
                let draft = self.ai_memory_draft.trim().to_string();
                let binding = self.ai_memory_scope_value.trim().to_string();
                // A non-global scope with no binding would never match
                // anything — refuse rather than store dead weight.
                let scope = match self.ai_memory_scope {
                    1 if !binding.is_empty() => portal::agent::memory::MemoryScope::host(&binding),
                    2 if !binding.is_empty() => portal::agent::memory::MemoryScope::dir(&binding),
                    1 | 2 => {
                        self.ai_memory_error = Some(lang.t("ai_memory_error_generic").to_owned());
                        return;
                    }
                    _ => portal::agent::memory::MemoryScope::Global,
                };
                let result = portal::agent::memory::with_store(&mem, |s| {
                    s.add(&draft, scope, portal::agent::memory::unix_now())
                });
                self.ai_memory_error = match result {
                    Ok(_) => {
                        self.ai_memory_draft.clear();
                        None
                    }
                    Err(portal::agent::memory::AddError::Secret(cat)) => {
                        Some(lang.tf("ai_memory_gate_error", cat.as_str()))
                    }
                    Err(portal::agent::memory::AddError::Full) => {
                        Some(lang.t("ai_memory_cap_full").to_owned())
                    }
                    Err(portal::agent::memory::AddError::TooLong) => {
                        Some(lang.t("ai_memory_too_long").to_owned())
                    }
                    Err(portal::agent::memory::AddError::Empty) => None,
                };
            }
        });

        // Delete confirmation (same modal shape as snippets/keychain).
        if let Some(id) = self.ai_memory_confirm_delete {
            let mut open = true;
            let mut confirmed = false;
            let mut cancelled = false;
            widgets::modal_overlay(
                ctx,
                egui::Id::new("modal_overlay").with("delete_ai_memory"),
                theme,
            );
            egui::Window::new(lang.t("delete"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .fixed_size([340.0, 0.0])
                .title_bar(false)
                .frame(widgets::dialog_frame(theme))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        let _ = icons::show(ui, Icon::TriangleAlert, IconStyle::DIALOG, theme.red);
                        ui.add_space(SPACE_XS);
                        ui.label(
                            egui::RichText::new(lang.t("delete"))
                                .size(15.0)
                                .color(theme.fg_primary)
                                .strong(),
                        );
                    });
                    ui.add_space(10.0);
                    ui.label(
                        egui::RichText::new(lang.t("ai_memory_delete_confirm"))
                            .color(theme.fg_primary),
                    );
                    ui.add_space(SPACE_LG);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(widgets::danger_button(lang.t("delete"), theme))
                                .clicked()
                            {
                                confirmed = true;
                            }
                            if ui
                                .add(widgets::secondary_button(lang.t("cancel"), theme))
                                .clicked()
                            {
                                cancelled = true;
                            }
                        });
                    });
                });
            // Close paths: the X button (`open == false`) or Cancel. Delete
            // wins when both fire the same frame (impossible in practice).
            if !open || cancelled {
                self.ai_memory_confirm_delete = None;
            }
            if confirmed {
                portal::agent::memory::with_store(&mem, |s| {
                    s.remove(id);
                });
                self.ai_memory_confirm_delete = None;
            }
        }
    }

    /// The keychain write behind the AI API-key save button — shared by the
    /// immediate (already-verified) path and the gate dispatch.
    pub(crate) fn store_llm_key_from_draft(&mut self) {
        let backend = match self.settings.llm.backend {
            portal::llm::types::LlmBackend::OpenAiCompatible => "openai",
            portal::llm::types::LlmBackend::Anthropic => "anthropic",
        };
        if portal::config::store_llm_api_key(backend, self.llm_key_draft.trim()) {
            self.settings.llm.has_api_key = true;
            self.llm_key_draft.clear();
            self.save_settings_to_disk();
        }
    }

    /// The keychain delete behind the AI API-key clear button.
    pub(crate) fn clear_llm_key_now(&mut self) {
        let backend = match self.settings.llm.backend {
            portal::llm::types::LlmBackend::OpenAiCompatible => "openai",
            portal::llm::types::LlmBackend::Anthropic => "anthropic",
        };
        portal::config::delete_llm_api_key(backend);
        self.settings.llm.has_api_key = false;
        self.save_settings_to_disk();
    }

    /// Shortcuts section: per-binding recorders + reset-to-defaults.
    fn render_shortcuts_section(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        theme: &crate::ui::theme::ThemeColors,
        lang: crate::ui::i18n::Language,
        changed: &mut bool,
    ) {
        ui.label(
            egui::RichText::new(lang.t("keyboard_shortcuts"))
                .color(theme.fg_primary)
                .size(14.0)
                .strong(),
        );
        ui.add_space(SPACE_SM);

        use crate::ui::input::key_to_string;
        use portal::config::ShortcutAction;

        let actions = [
            (ShortcutAction::SplitHorizontal, "shortcut_split_h"),
            (ShortcutAction::SplitVertical, "shortcut_split_v"),
            (ShortcutAction::NewTab, "shortcut_new_tab"),
            (ShortcutAction::CloseTab, "shortcut_close_tab"),
            (ShortcutAction::ClosePane, "shortcut_close_pane"),
            (ShortcutAction::NextTab, "shortcut_next_tab"),
            (ShortcutAction::PrevTab, "shortcut_prev_tab"),
            (ShortcutAction::ToggleBroadcast, "shortcut_broadcast"),
            (ShortcutAction::Search, "shortcut_search"),
            (ShortcutAction::Copy, "shortcut_copy"),
            (ShortcutAction::Paste, "shortcut_paste"),
            (ShortcutAction::SelectAll, "shortcut_select_all"),
        ];

        let is_recording = self.recording_shortcut.is_some();

        for (action, label_key) in &actions {
            let display = self
                .shortcut_resolver
                .display_for(action)
                .unwrap_or_else(|| "—".to_string());

            let is_this_recording = self.recording_shortcut.as_ref() == Some(action);

            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(lang.t(label_key))
                        .color(theme.fg_primary)
                        .size(FONT_BASE),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if is_this_recording {
                        ui.label(
                            egui::RichText::new(lang.t("press_key"))
                                .color(theme.accent)
                                .size(FONT_BASE)
                                .strong(),
                        );
                    } else {
                        let edit_enabled = !is_recording;
                        if ui
                            .add_enabled(
                                edit_enabled,
                                egui::Button::new(
                                    egui::RichText::new(&display)
                                        .color(theme.fg_dim)
                                        .size(FONT_BASE),
                                )
                                .min_size(egui::vec2(80.0, 24.0)),
                            )
                            .clicked()
                        {
                            self.recording_shortcut = Some(action.clone());
                        }
                    }
                });
            });
            ui.add_space(SPACE_XS / 2.0);
        }

        // Capture key combination when recording
        if let Some(ref recording_action) = self.recording_shortcut.clone() {
            let captured = ctx.input(|i| {
                for event in &i.events {
                    if let egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } = event
                    {
                        if matches!(
                            key,
                            egui::Key::ArrowUp
                                | egui::Key::ArrowDown
                                | egui::Key::ArrowLeft
                                | egui::Key::ArrowRight
                        ) && !modifiers.command
                            && !modifiers.ctrl
                            && !modifiers.alt
                        {
                            continue;
                        }
                        if *key == egui::Key::Escape {
                            return Some(None);
                        }
                        let key_str = key_to_string(*key);
                        return Some(Some(portal::config::KeyBinding {
                            action: recording_action.clone(),
                            key: key_str,
                            ctrl: modifiers.ctrl,
                            alt: modifiers.alt,
                            shift: modifiers.shift,
                            command: modifiers.command,
                        }));
                    }
                }
                None
            });

            if let Some(result) = captured {
                if let Some(new_binding) = result {
                    let mut bindings: Vec<portal::config::KeyBinding> =
                        self.shortcut_resolver.bindings().to_vec();
                    if let Some(existing) =
                        bindings.iter_mut().find(|b| b.action == *recording_action)
                    {
                        existing.key = new_binding.key;
                        existing.ctrl = new_binding.ctrl;
                        existing.alt = new_binding.alt;
                        existing.shift = new_binding.shift;
                        existing.command = new_binding.command;
                    }
                    self.shortcut_resolver.update_bindings(bindings);
                    *changed = true;
                }
                self.recording_shortcut = None;
            }
        }

        ui.add_space(SPACE_MD);
        if ui
            .add(
                egui::Button::new(
                    egui::RichText::new(lang.t("reset_defaults"))
                        .color(theme.fg_dim)
                        .size(FONT_BASE),
                )
                .rounding(6.0)
                .min_size(egui::vec2(140.0, 30.0)),
            )
            .clicked()
        {
            self.shortcut_resolver
                .update_bindings(portal::config::default_shortcuts());
            *changed = true;
        }
    }

    /// General section: language and update checking.
    fn render_general_section(
        &mut self,
        ui: &mut egui::Ui,
        theme: &crate::ui::theme::ThemeColors,
        lang: crate::ui::i18n::Language,
        changed: &mut bool,
    ) {
        ui.label(
            egui::RichText::new(lang.t("language_label"))
                .color(theme.fg_primary)
                .size(14.0)
                .strong(),
        );
        ui.add_space(SPACE_XS);
        for lang_opt in Language::all() {
            if ui
                .selectable_value(&mut self.language, *lang_opt, lang_opt.label())
                .clicked()
            {
                *changed = true;
            }
        }

        ui.add_space(SPACE_LG);
        ui.separator();
        ui.add_space(SPACE_SM);

        ui.label(
            egui::RichText::new(lang.t("updates"))
                .color(theme.fg_primary)
                .size(14.0)
                .strong(),
        );
        ui.add_space(SPACE_XS);
        let check = ui.checkbox(
            &mut self.settings.check_for_updates,
            lang.t("check_for_updates"),
        );
        if check.changed() {
            *changed = true;
            if self.settings.check_for_updates {
                self.next_update_check = std::time::Instant::now();
            }
        }
        ui.label(
            egui::RichText::new(lang.t("check_for_updates_desc"))
                .color(theme.fg_dim)
                .size(FONT_SM),
        );

        ui.add_space(SPACE_LG);
        ui.separator();
        ui.add_space(SPACE_SM);

        ui.label(
            egui::RichText::new(lang.t("restore_sessions"))
                .color(theme.fg_primary)
                .size(14.0)
                .strong(),
        );
        ui.add_space(SPACE_XS);
        let restore = ui.checkbox(
            &mut self.settings.restore_sessions,
            lang.t("restore_sessions"),
        );
        if restore.changed() {
            *changed = true;
        }
        ui.label(
            egui::RichText::new(lang.t("restore_sessions_desc"))
                .color(theme.fg_dim)
                .size(FONT_SM),
        );

        ui.add_space(SPACE_LG);
        ui.separator();
        ui.add_space(SPACE_SM);

        ui.label(
            egui::RichText::new(lang.t("notifications"))
                .color(theme.fg_primary)
                .size(14.0)
                .strong(),
        );
        ui.add_space(SPACE_XS);
        let job = ui.checkbox(
            &mut self.settings.job_notifications,
            lang.t("job_notifications"),
        );
        if job.changed() {
            // Route through the setter so the queue and the OS grant stay
            // consistent with the flag (encapsulated — the pending queue is
            // private to the app module).
            self.set_job_notifications(self.settings.job_notifications);
            *changed = true;
        }
        ui.label(
            egui::RichText::new(lang.t("job_notifications_desc"))
                .color(theme.fg_dim)
                .size(FONT_SM),
        );

        if self.settings.job_notifications {
            // Per-source switches, shown only while the master is on. Each
            // gates delivery only — the scans keep running (see
            // `job_notify`), so re-enabling a source never replays the
            // events that finished while it was off.
            let terminal = ui.checkbox(
                &mut self.settings.job_notifications_terminal,
                lang.t("job_notifications_terminal"),
            );
            let agent = ui.checkbox(
                &mut self.settings.job_notifications_agent,
                lang.t("job_notifications_agent"),
            );
            let transfers = ui.checkbox(
                &mut self.settings.job_notifications_transfers,
                lang.t("job_notifications_transfers"),
            );
            if terminal.changed() || agent.changed() || transfers.changed() {
                *changed = true;
            }
            ui.add_space(SPACE_XS);

            // Drain the permission read-back channel (platform callbacks
            // push from their own threads). Borrowing only the rx keeps the
            // disjoint-field rule: the loop writes self.notify_status and
            // never touches self.notify_status_rx.
            if let Some(rx) = self.notify_status_rx.as_ref() {
                while let Ok(status) = rx.try_recv() {
                    self.notify_status = Some(status);
                }
            }
            // Re-probe on a throttle, not per frame — the probe runs on a
            // worker thread (Windows initializes COM for its query), so an
            // unbundled dev build skips it entirely rather than spawning a
            // no-op every 5 s.
            if portal::notify::can_request_permission() {
                let stale = self
                    .notify_status_queried_at
                    .map_or(true, |t| t.elapsed() > NOTIFY_STATUS_PROBE_INTERVAL);
                if stale {
                    portal::notify::query_permission_status();
                    self.notify_status_queried_at = Some(std::time::Instant::now());
                }
            }

            if let Some(status) = self.notify_status {
                if status != portal::notify::PermissionStatus::Unknown {
                    let status_key = match status {
                        portal::notify::PermissionStatus::Granted => {
                            "notification_permission_granted"
                        }
                        portal::notify::PermissionStatus::Denied => {
                            "notification_permission_denied"
                        }
                        portal::notify::PermissionStatus::NotDetermined => {
                            "notification_permission_not_determined"
                        }
                        portal::notify::PermissionStatus::Unknown => "notification_permission",
                    };
                    let color = if status == portal::notify::PermissionStatus::Denied {
                        theme.warning
                    } else {
                        theme.fg_dim
                    };
                    ui.label(
                        egui::RichText::new(format!(
                            "{}: {}",
                            lang.t("notification_permission"),
                            lang.t(status_key)
                        ))
                        .color(color)
                        .size(FONT_SM),
                    );
                }
            }

            // The action row follows the state: not asked → pop the system
            // grant dialog (one click, the app is named right in it);
            // denied → the settings pane is macOS's only remaining path (no
            // re-prompt API, no per-app deep link); granted → nothing;
            // unbundled dev build → explain, instead of pointing at a
            // settings list the app doesn't appear in.
            if !portal::notify::can_request_permission() {
                ui.label(
                    egui::RichText::new(lang.t("notification_permission_dev_hint"))
                        .color(theme.fg_dim)
                        .size(FONT_SM),
                );
            } else if self.notify_status == Some(portal::notify::PermissionStatus::NotDetermined) {
                if ui
                    .button(lang.t("request_notification_permission"))
                    .clicked()
                {
                    // Idempotent while undecided: the system pops its grant
                    // dialog again; a recorded answer is just reported back.
                    portal::notify::request_permission();
                }
            } else if portal::notify::can_open_system_settings() {
                if ui.button(lang.t("open_notification_settings")).clicked() {
                    if let Err(e) = portal::notify::open_system_settings() {
                        log::warn!("notify: opening system settings failed: {e}");
                    }
                }
            }
        }

        // ZMODEM download directory — only where the transfer engine exists
        // (see terminal::zmodem); the section vanishes elsewhere.
        if portal::terminal::zmodem::platform_supports_zmodem() {
            ui.add_space(SPACE_LG);
            ui.separator();
            ui.add_space(SPACE_SM);

            ui.label(
                egui::RichText::new(lang.t("zmodem_download_dir"))
                    .color(theme.fg_primary)
                    .size(14.0)
                    .strong(),
            );
            ui.add_space(SPACE_XS);
            ui.horizontal(|ui| {
                ui.label(widgets::field_label(lang.t("zmodem_download_dir"), theme));
                ui.add_space(SPACE_SM);
                let resp = widgets::fixed_input(
                    ui,
                    &mut self.zmodem_download_dir,
                    "~/Downloads",
                    SETTINGS_FIELD_W,
                    theme,
                );
                if resp.changed() || resp.lost_focus() {
                    *changed = true;
                }
            });
            ui.label(
                egui::RichText::new(lang.t("zmodem_download_dir_desc"))
                    .color(theme.fg_dim)
                    .size(FONT_SM),
            );
        }

        ui.add_space(SPACE_LG);
        ui.separator();
        ui.add_space(SPACE_SM);

        // File-manager integration: the OS right-click "Open new Portal
        // tab/window here" actions (Finder Quick Actions / Nautilus / Dolphin)
        // that feed the single-instance IPC.
        ui.label(
            egui::RichText::new(lang.t("integration_section"))
                .color(theme.fg_primary)
                .size(14.0)
                .strong(),
        );
        ui.add_space(SPACE_XS);
        ui.label(
            egui::RichText::new(
                lang.tf("integration_desc", crate::integration::file_manager_name()),
            )
            .color(theme.fg_dim)
            .size(FONT_SM),
        );
        ui.add_space(SPACE_XS);
        {
            use crate::integration::{self, IntegrationStatus};
            ui.horizontal(|ui| {
                let (status_key, status_color) = match integration::status() {
                    IntegrationStatus::Installed => ("integration_installed", theme.green),
                    IntegrationStatus::Stale => ("integration_stale", theme.accent),
                    IntegrationStatus::NotInstalled => ("integration_not_installed", theme.fg_dim),
                };
                ui.label(
                    egui::RichText::new(lang.t(status_key))
                        .color(status_color)
                        .size(FONT_SM),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if integration::status() != IntegrationStatus::Installed
                        && ui.button(lang.t("integration_install")).clicked()
                    {
                        if let Err(e) = integration::install() {
                            log::error!("integration install failed: {}", e);
                        }
                    }
                    if integration::status() != IntegrationStatus::NotInstalled
                        && ui.button(lang.t("integration_uninstall")).clicked()
                    {
                        if let Err(e) = integration::uninstall() {
                            log::error!("integration uninstall failed: {}", e);
                        }
                    }
                });
            });
        }
    }
}

/// Cross-crate sanity for the memory store as the settings manager drives
/// it: the secret gate fires on the manual path too, a delete persists, and
/// ids keep rising across reloads. (The cap and scope semantics have their
/// exhaustive suites in portal-core; this only covers the surface the UI
/// calls.)
#[cfg(test)]
mod memory_store_tests {
    use portal::agent::memory::{self, MemoryScope};

    /// Fresh store path under the OS temp dir (unique per test).
    fn temp_path(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "portal-memory-ui-{tag}-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("t")
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir.join("ai_memory.json")
    }

    fn handle_at(path: &std::path::Path) -> memory::MemoryHandle {
        std::sync::Arc::new(std::sync::Mutex::new(memory::MemoryStore::load(path)))
    }

    #[test]
    fn manual_add_is_gated_then_persists_and_ids_survive_reloads() {
        let path = temp_path("lifecycle");
        let _ = std::fs::remove_file(&path);

        let handle = handle_at(&path);

        // Gate: a paste-shaped token is refused on the manual path too, and
        // nothing lands in the store.
        let refused = memory::with_store(&handle, |s| {
            s.add(
                "token: ghp_0123456789abcdefghij0123456789abcd",
                MemoryScope::Global,
                memory::unix_now(),
            )
        });
        assert!(
            matches!(refused, Err(memory::AddError::Secret(_))),
            "expected the gate to refuse a token-shaped add"
        );
        assert_eq!(memory::with_store(&handle, |s| s.entry_count()), 0);

        // Prose passes and persists.
        let id = memory::with_store(&handle, |s| {
            s.add(
                "this project uses pnpm",
                MemoryScope::Global,
                memory::unix_now(),
            )
        })
        .expect("prose add should pass the gate");

        // A fresh handle (simulated restart) still sees it and can remove it.
        let reloaded = handle_at(&path);
        assert_eq!(memory::with_store(&reloaded, |s| s.entry_count()), 1);
        assert!(memory::with_store(&reloaded, |s| s.remove(id)));

        // And ids never get reused across reloads.
        let after_delete = handle_at(&path);
        let next = memory::with_store(&after_delete, |s| {
            s.add("second entry", MemoryScope::Global, memory::unix_now())
        })
        .expect("post-delete add");
        assert!(
            next > id,
            "ids must keep rising across reloads, got {next} after {id}"
        );

        let _ = std::fs::remove_file(&path);
    }
}

/// Pure-label tests for the usage chips the memory manager renders next to
/// each entry (count + stale flag boundaries).
#[cfg(test)]
mod usage_hint_tests {
    use super::*;

    #[test]
    fn memory_use_label_formats_the_count() {
        let lang = crate::ui::Language::English;
        assert_eq!(memory_use_label(0, &lang), "0 uses");
        assert_eq!(memory_use_label(1, &lang), "1 uses");
        assert_eq!(memory_use_label(42, &lang), "42 uses");
    }

    /// Stale = not injected for SKILL_STALE_DAYS (30 d). Saturating math:
    /// a future (clock-skewed) timestamp reads as fresh, "now" is fresh,
    /// 30 d exactly is stale.
    #[test]
    fn memory_is_stale_marks_thirty_days_and_beyond() {
        let now = portal::agent::memory::unix_now();
        assert!(!memory_is_stale(now));
        assert!(memory_is_stale(
            now - portal::agent::skill_stats::SKILL_STALE_DAYS * 86_400
        ));
        assert!(
            !memory_is_stale(now - (portal::agent::skill_stats::SKILL_STALE_DAYS * 86_400 - 1)),
            "one second under 30 d must still be fresh"
        );
    }

    fn stat(name: &str, ids: &[u64]) -> portal::agent::skill_stats::SkillStat {
        portal::agent::skill_stats::SkillStat {
            name: name.to_string(),
            uses: 1,
            last_used_at: 0,
            last_path: String::new(),
            last_trigger: String::new(),
            last_memory_ids: ids.to_vec(),
        }
    }

    /// The reverse-attribution hover lists every skill whose last load
    /// carried the entry's id; an entry no skill records gets no hover.
    #[test]
    fn memory_influenced_by_lists_matching_skills_and_hides_when_absent() {
        let lang = crate::ui::Language::English;
        let stats = vec![stat("deploy", &[1, 2]), stat("rotate", &[2])];
        assert_eq!(
            memory_influenced_by(&stats, 1, &lang),
            Some("Last influenced skills: deploy".to_string())
        );
        assert_eq!(
            memory_influenced_by(&stats, 2, &lang),
            Some("Last influenced skills: deploy, rotate".to_string())
        );
        assert_eq!(
            memory_influenced_by(&stats, 9, &lang),
            None,
            "no skill records id 9 → no hover"
        );
    }
}
