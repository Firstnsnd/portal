use super::*;
use crate::ui::widgets;
use eframe::egui;

fn test_theme() -> ThemeColors {
    crate::ui::theme::ThemePreset::TokyoNight.colors()
}

/// epaint's `PathStroke` stores its color as a `ColorMode`; icons always
/// paint solid colors.
fn stroke_is_solid(mode: &egui::epaint::ColorMode, color: egui::Color32) -> bool {
    matches!(mode, egui::epaint::ColorMode::Solid(actual) if *actual == color)
}

fn rect(w: f32, h: f32) -> egui::Rect {
    egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h))
}

// ---------------------------------------------------------------------------
// Data invariants (no egui)
// ---------------------------------------------------------------------------

#[test]
fn enum_and_generated_table_stay_in_sync() {
    assert_eq!(
        Icon::ALL.len(),
        lucide_data::ICON_COUNT,
        "Icon enum and generated table must ship the same icon count"
    );
    for (idx, icon) in Icon::ALL.iter().enumerate() {
        let kebab = lucide_data::ICON_NAMES[idx];
        let debug = format!("{icon:?}").to_lowercase();
        assert_eq!(
            debug,
            kebab.replace('-', ""),
            "Icon::{icon:?} must match generated name {kebab:?} at position {idx}"
        );
    }
}

#[test]
fn every_icon_has_valid_geometry() {
    for icon in Icon::ALL {
        let elems = lucide_data::elements(*icon as usize);
        assert!(
            !elems.is_empty(),
            "Icon::{icon:?} has no geometry — enum/table drift"
        );
        let mut total_points = 0usize;
        for elem in elems {
            match elem {
                lucide_data::IconElem::Stroke(polyline) => {
                    let pts = polyline.pts;
                    total_points += pts.len();
                    assert!(pts.len() >= 2, "Icon::{icon:?} polyline with <2 points");
                    for (x, y) in pts {
                        assert!(
                            (-0.05..=24.05).contains(x) && (-0.05..=24.05).contains(y),
                            "Icon::{icon:?} point ({x},{y}) escapes the 24-unit viewBox"
                        );
                    }
                    let joints = polyline.joints;
                    assert!(!joints.is_empty(), "Icon::{icon:?} has no joints");
                    assert_eq!(joints[0], 0, "Icon::{icon:?} first joint must be index 0");
                    assert_eq!(
                        joints[joints.len() - 1],
                        pts.len() - 1,
                        "Icon::{icon:?} last joint must be the final vertex (round cap)"
                    );
                    for pair in joints.windows(2) {
                        assert!(
                            pair[0] < pair[1],
                            "Icon::{icon:?} joints not strictly increasing"
                        );
                    }
                    assert!(
                        *joints.iter().max().unwrap() < pts.len(),
                        "Icon::{icon:?} joint index out of range"
                    );
                }
                lucide_data::IconElem::Circle { c, r, .. } => {
                    assert!(*r > 0.0, "Icon::{icon:?} circle with r={r}");
                    assert!(
                        c.0 + r <= 24.5 && c.1 + r <= 24.5 && c.0 - r >= -0.5 && c.1 - r >= -0.5,
                        "Icon::{icon:?} circle escapes the viewBox"
                    );
                }
            }
        }
        assert!(
            total_points <= 400,
            "Icon::{icon:?} flattened to {total_points} points — runaway tessellation"
        );
    }
}

// ---------------------------------------------------------------------------
// Headless paint smoke
// ---------------------------------------------------------------------------

/// Paint one icon in a bare context and return the emitted shapes.
fn shapes_for_icon(icon: Icon, s: IconStyle, color: egui::Color32) -> Vec<egui::epaint::Shape> {
    let ctx = egui::Context::default();
    let raw = egui::RawInput {
        screen_rect: Some(rect(100.0, 100.0)),
        ..Default::default()
    };
    let out = ctx.run(raw, |ctx| {
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Background,
            egui::Id::new("icon-test"),
        ));
        paint_in_rect(
            &painter,
            egui::Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(s.size, s.size)),
            icon,
            s,
            color,
        );
    });
    out.shapes.into_iter().map(|cs| cs.shape).collect()
}

/// Union bounds of the paintable geometry in `shapes` (galleys ignored —
/// icons never emit them).
fn geometry_bounds(shapes: &[egui::epaint::Shape]) -> Option<egui::Rect> {
    fn include(r: egui::Rect, bounds: &mut Option<egui::Rect>) {
        *bounds = Some(match *bounds {
            Some(b) => b.union(r),
            None => r,
        });
    }
    let mut bounds: Option<egui::Rect> = None;
    for shape in shapes {
        match shape {
            egui::Shape::Noop => {}
            egui::Shape::Vec(nested) => {
                if let Some(inner) = geometry_bounds(nested) {
                    include(inner, &mut bounds);
                }
            }
            egui::Shape::Circle(circle) => {
                let stroke_pad = circle.stroke.width * 0.5 + 1.0;
                let side = circle.radius * 2.0 + stroke_pad * 2.0;
                include(
                    egui::Rect::from_center_size(circle.center, egui::vec2(side, side)),
                    &mut bounds,
                );
            }
            egui::Shape::Path(path) => {
                let pad = path.stroke.width * 0.5 + 1.0;
                let mut pts_bounds: Option<egui::Rect> = None;
                for pt in &path.points {
                    include(
                        egui::Rect::from_center_size(*pt, egui::Vec2::ZERO),
                        &mut pts_bounds,
                    );
                }
                if let Some(b) = pts_bounds {
                    include(b.expand(pad), &mut bounds);
                }
            }
            egui::Shape::Rect(rr) => {
                include(rr.rect.expand(rr.stroke.width * 0.5), &mut bounds);
            }
            _ => {}
        }
    }
    bounds
}

#[test]
fn all_icons_paint_inside_their_rect() {
    let color = egui::Color32::from_rgb(200, 200, 200); // test-only neutral
    for icon in Icon::ALL {
        let s = IconStyle::ROW;
        let shapes = shapes_for_icon(*icon, s, color);
        assert!(
            !shapes.is_empty(),
            "Icon::{icon:?} painted no shapes at all"
        );
        let icon_rect =
            egui::Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(s.size, s.size));
        let stroke_w = s.stroke_width * (s.size / 24.0);
        if let Some(bounds) = geometry_bounds(&shapes) {
            let allowed = icon_rect.expand(stroke_w * 0.5 + 1.0);
            assert!(
                allowed.contains_rect(bounds),
                "Icon::{icon:?} geometry {bounds:?} escapes its box {allowed:?}"
            );
        } else {
            panic!("Icon::{icon:?} painted no measurable geometry");
        }
    }
}

#[test]
fn shape_count_is_size_independent() {
    // The data path must be identical at any scale — only the transform
    // changes, never the number of shapes.
    for icon in Icon::ALL {
        let color = egui::Color32::from_rgb(200, 200, 200);
        let small = shapes_for_icon(*icon, IconStyle::TAB, color).len();
        let large = shapes_for_icon(*icon, IconStyle::EMPTY, color).len();
        assert_eq!(
            small, large,
            "Icon::{icon:?} emits different shape counts at different sizes"
        );
    }
}

// ---------------------------------------------------------------------------
// IconStyle anchoring
// ---------------------------------------------------------------------------

#[test]
fn icon_style_rects_match_their_anchors() {
    let s = IconStyle::ROW; // 14.0
    let left = s.left_centered_rect(egui::pos2(10.0, 30.0));
    assert_eq!(left.left(), 10.0, "left edge must stay at pos.x");
    assert_eq!(left.center().y, 30.0, "vertical center must stay at pos.y");
    assert_eq!(left.width(), 14.0);

    let centered = s.centered_rect(egui::pos2(50.0, 50.0));
    assert_eq!(centered.center(), egui::pos2(50.0, 50.0));
    assert_eq!(centered.width(), 14.0);
}

// ---------------------------------------------------------------------------
// Widget helpers
// ---------------------------------------------------------------------------

#[test]
fn icon_button_reports_clicks() {
    let theme = test_theme();
    let ctx = egui::Context::default();
    let raw = egui::RawInput {
        screen_rect: Some(rect(320.0, 200.0)),
        ..Default::default()
    };

    // Frame 1: layout, remember the button rect.
    let mut btn_rect = egui::Rect::ZERO;
    let _ = ctx.run(raw.clone(), |ctx| {
        egui::CentralPanel::default()
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                btn_rect = widgets::icon_button(
                    ui,
                    &theme,
                    Icon::X,
                    IconStyle::TAB,
                    theme.fg_dim,
                    Some(theme.fg_primary),
                )
                .rect;
            });
    });

    // Frames 2+3: press then release on the button → clicked.
    let press = egui::RawInput {
        screen_rect: Some(rect(320.0, 200.0)),
        events: vec![egui::Event::PointerButton {
            pos: btn_rect.center(),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        }],
        ..Default::default()
    };
    let release = egui::RawInput {
        screen_rect: Some(rect(320.0, 200.0)),
        events: vec![egui::Event::PointerButton {
            pos: btn_rect.center(),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        }],
        ..Default::default()
    };
    // The press frame must still lay the button out: egui drops a pending
    // click if the pressed widget isn't present in the next frame's widgets.
    let _ = ctx.run(press, |ctx| {
        egui::CentralPanel::default()
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                let _ = widgets::icon_button(
                    ui,
                    &theme,
                    Icon::X,
                    IconStyle::TAB,
                    theme.fg_dim,
                    Some(theme.fg_primary),
                );
            });
    });
    let mut clicked = false;
    let out = ctx.run(release, |ctx| {
        egui::CentralPanel::default()
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                clicked = widgets::icon_button(
                    ui,
                    &theme,
                    Icon::X,
                    IconStyle::TAB,
                    theme.fg_dim,
                    Some(theme.fg_primary),
                )
                .clicked();
            });
    });
    assert!(
        clicked,
        "press+release on the icon button must register as a click"
    );
    // The click sequence must also have painted glyphs somewhere.
    assert!(!out.shapes.is_empty());
}

#[test]
fn icon_button_hover_recolors() {
    let theme = test_theme();
    let ctx = egui::Context::default();
    let mut btn_rect = egui::Rect::ZERO;
    let raw = egui::RawInput {
        screen_rect: Some(rect(320.0, 200.0)),
        ..Default::default()
    };
    let _ = ctx.run(raw.clone(), |ctx| {
        egui::CentralPanel::default()
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                btn_rect = widgets::icon_button(
                    ui,
                    &theme,
                    Icon::X,
                    IconStyle::TAB,
                    theme.fg_dim,
                    Some(theme.fg_primary),
                )
                .rect;
            });
    });
    let hover = egui::RawInput {
        screen_rect: Some(rect(320.0, 200.0)),
        events: vec![egui::Event::PointerMoved(btn_rect.center())],
        ..Default::default()
    };
    let out = ctx.run(hover, |ctx| {
        egui::CentralPanel::default()
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                let _ = widgets::icon_button(
                    ui,
                    &theme,
                    Icon::X,
                    IconStyle::TAB,
                    theme.fg_dim,
                    Some(theme.fg_primary),
                );
            });
    });
    let mut hover_painted = false;
    let mut base_painted = false;
    for cs in &out.shapes {
        match &cs.shape {
            egui::Shape::Circle(c) => {
                if c.fill == theme.fg_primary || c.stroke.color == theme.fg_primary {
                    hover_painted = true;
                } else if c.fill == theme.fg_dim || c.stroke.color == theme.fg_dim {
                    base_painted = true;
                }
            }
            egui::Shape::Path(p) => {
                if stroke_is_solid(&p.stroke.color, theme.fg_primary) {
                    hover_painted = true;
                } else if stroke_is_solid(&p.stroke.color, theme.fg_dim) {
                    base_painted = true;
                }
            }
            _ => {}
        }
    }
    assert!(
        hover_painted,
        "hovered icon button must repaint in the hover color"
    );
    assert!(
        !base_painted,
        "hovered icon button must not keep the base color"
    );
}

#[test]
fn icon_text_button_paints_icon_and_label() {
    let theme = test_theme();
    let ctx = egui::Context::default();
    let raw = egui::RawInput {
        screen_rect: Some(rect(400.0, 200.0)),
        ..Default::default()
    };
    let out = ctx.run(raw, |ctx| {
        egui::CentralPanel::default()
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                let _ = widgets::icon_text_button(
                    ui,
                    Icon::Plus,
                    IconStyle::TAB,
                    "New Host",
                    theme.accent,
                );
            });
    });
    let mut has_glyph = false;
    let mut has_galley = false;
    for cs in &out.shapes {
        match &cs.shape {
            egui::Shape::Text(_) => has_galley = true,
            egui::Shape::Path(p) => {
                if stroke_is_solid(&p.stroke.color, theme.accent) {
                    has_glyph = true;
                }
            }
            egui::Shape::Circle(c) => {
                if c.fill == theme.accent || c.stroke.color == theme.accent {
                    has_glyph = true;
                }
            }
            _ => {}
        }
    }
    assert!(has_glyph, "icon part must be painted in the given color");
    assert!(has_galley, "label part must produce a text galley");
}

// ---------------------------------------------------------------------------
// entry_icon mapping
// ---------------------------------------------------------------------------

#[test]
fn entry_icon_maps_by_extension() {
    let cases: &[(&str, bool, bool, Icon)] = &[
        ("main.rs", false, false, Icon::FileCode),
        ("app.py", false, false, Icon::FileCode),
        ("Cargo.toml", false, false, Icon::FileCode),
        ("backup.tar.gz", false, false, Icon::FileArchive),
        ("dump.zip", false, false, Icon::FileArchive),
        ("pkg.tgz", false, false, Icon::FileArchive),
        ("disk.iso", false, false, Icon::FileArchive),
        ("id_ed25519.pub", false, false, Icon::FileKey),
        ("server.pem", false, false, Icon::FileKey),
        ("ca.crt", false, false, Icon::FileKey),
        ("README.md", false, false, Icon::FileText),
        ("notes.txt", false, false, Icon::FileText),
        ("error.log", false, false, Icon::FileText),
        ("notes.txt.old", false, false, Icon::File), // last extension wins
        ("Makefile", false, false, Icon::File),      // no extension
        ("photo.PNG", false, false, Icon::File),
        ("backup.ZIP", false, false, Icon::FileArchive), // case-insensitive
        ("src", true, false, Icon::Folder),
        ("link", false, true, Icon::Link2),
    ];
    for (name, is_dir, is_symlink, expected) in cases {
        assert_eq!(
            entry_icon(name, *is_dir, *is_symlink),
            *expected,
            "entry_icon({name}) mismatch"
        );
    }
}
