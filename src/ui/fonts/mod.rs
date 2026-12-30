//! # Font loading utilities
//!
//! This module provides shared font loading functionality used during
//! app initialization and when font settings change.
//!
//! The platform-specific font sets (stock monospace + CJK fallback paths)
//! live in per-OS sibling modules behind [`install_platform_fonts`]:

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::{cjk_font_candidates, install_platform_fonts, install_platform_monospace};
#[cfg(target_os = "macos")]
pub use macos::{cjk_font_candidates, install_platform_fonts, install_platform_monospace};
#[cfg(windows)]
pub use windows::{cjk_font_candidates, install_platform_fonts, install_platform_monospace};

use eframe::egui;

/// Probe `path` and, if readable, register it under `name` as a fallback for
/// `families` (appended — existing fonts keep priority, this only fills gaps).
fn push_font(
    fonts: &mut egui::FontDefinitions,
    name: &str,
    path: &str,
    families: &[egui::FontFamily],
) {
    if let Ok(font_data) = std::fs::read(path) {
        fonts
            .font_data
            .insert(name.to_owned(), egui::FontData::from_owned(font_data));
        for family in families {
            fonts
                .families
                .entry(family.clone())
                .or_default()
                .push(name.to_owned());
        }
    }
}

/// Load the first readable path as the "CJK" fallback for both font families.
/// egui's bundled fonts contain no CJK glyphs, and it never reads system font
/// registries — without this, Chinese/Japanese/Korean renders as tofu boxes.
fn install_cjk_fallback(fonts: &mut egui::FontDefinitions, candidates: &[String]) {
    let families = [egui::FontFamily::Monospace, egui::FontFamily::Proportional];
    for path in candidates {
        if std::fs::metadata(path).is_ok() {
            push_font(fonts, "CJK", path, &families);
            return;
        }
    }
}

/// Load the base font set WITHOUT the CJK fallback: default fonts, custom
/// font if configured, and the platform monospace. Boot uses this — the CJK
/// fallback file can be tens of MB and reading it synchronously delayed the
/// first frame by its whole disk read (see [`spawn_deferred_cjk_loader`]).
pub fn load_fonts_base(custom_font_path: &str) -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();

    // Load custom font if specified
    if !custom_font_path.is_empty() {
        if let Ok(font_data) = std::fs::read(custom_font_path) {
            fonts.font_data.insert(
                "CustomFont".to_owned(),
                egui::FontData::from_owned(font_data),
            );
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_insert_with(Vec::new)
                .insert(0, "CustomFont".to_owned());
        }
    }

    // Platform monospace only — no CJK (per-OS sibling module).
    install_platform_monospace(&mut fonts);

    fonts
}

/// Load fonts based on the current configuration.
///
/// This function creates a `FontDefinitions` with:
/// - Default fonts
/// - Custom font if `custom_font_path` is provided
/// - A platform monospace font (Monaco/Consolas/DejaVu Sans Mono)
/// - CJK fallback fonts for Chinese/Japanese/Korean characters
///
/// The synchronous CJK file read is acceptable here (settings font changes
/// are rare); boot uses [`load_fonts_base`] plus the deferred loader instead.
pub fn load_fonts(custom_font_path: &str) -> egui::FontDefinitions {
    let mut fonts = load_fonts_base(custom_font_path);

    // Platform monospace + CJK fallback (per-OS sibling module).
    install_platform_fonts(&mut fonts);

    fonts
}

/// Read the platform CJK fallback font off the UI thread: the first readable
/// candidate's bytes, or `Err` when none exists / the read fails. Raw bytes
/// so the channel stays toolkit-free; the egui wrapper is built at the
/// injection point ([`inject_cjk_fallback`]).
pub fn read_cjk_fallback() -> Result<Vec<u8>, ()> {
    for path in cjk_font_candidates() {
        if std::fs::metadata(&path).is_ok() {
            if let Ok(font_data) = std::fs::read(&path) {
                return Ok(font_data);
            }
        }
    }
    Err(())
}

/// Spawn the worker thread that reads the CJK fallback; the UI injects the
/// result into a [`load_fonts_base`] set when it lands. Until then CJK text
/// renders as tofu for the first few frames.
pub fn spawn_deferred_cjk_loader() -> std::sync::mpsc::Receiver<Result<Vec<u8>, ()>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("cjk-fallback-load".into())
        .spawn(move || {
            let _ = tx.send(read_cjk_fallback());
        })
        .ok(); // On spawn failure the receiver just never resolves — CJK stays
               // tofu rather than blocking boot on a fallback path.
    rx
}

/// Register an already-loaded CJK font (from the deferred loader) under the
/// same name and family slots the synchronous path uses. Re-inserting
/// replaces identical data; the family lists never gain a duplicate entry.
pub fn inject_cjk_fallback(fonts: &mut egui::FontDefinitions, data: Vec<u8>) {
    fonts
        .font_data
        .insert("CJK".to_owned(), egui::FontData::from_owned(data));
    for family in [egui::FontFamily::Monospace, egui::FontFamily::Proportional] {
        let list = fonts.families.entry(family).or_default();
        if !list.iter().any(|name| name == "CJK") {
            list.push("CJK".to_owned());
        }
    }
}
