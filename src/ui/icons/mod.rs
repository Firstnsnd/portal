//! # Lucide icon system
//!
//! Portal's UI icon library per the icon chapter of `docs/DESIGN_SPEC.md`:
//! [Lucide](https://lucide.dev) line icons rendered as epaint vector shapes.
//! The pinned lucide-static SVGs are flattened to polylines at generation
//! time (`make icons` → [`lucide_data`]); this module is a dumb interpreter —
//! uniform 24-unit → screen scale plus `PathShape` strokes and endpoint
//! discs. No icon font (epaint strokes can't vary width), no raster textures
//! (recoloring per theme/hover would churn a texture cache), zero new
//! dependencies.
//!
//! Conventions from the spec:
//! - Status indicators stay small filled dots ([`status_dot`]); only
//!   affordances get stroke icons.
//! - Size/stroke-width come from the [`IconStyle`] presets; call sites never
//!   hand-tune either value.
//! - Icon colors are opaque `ThemeColors` colors, never `*_alpha` — the
//!   cap/join discs overlap the stroke quad and translucent colors would
//!   show alpha seams.

pub mod lucide_data;
#[cfg(test)]
mod tests;

use super::theme::ThemeColors;
use super::tokens::RADIUS_SM;
use eframe::egui;
use egui::epaint::{CircleShape, PathShape, Shape};

/// Every shipped icon, ordered to match [`lucide_data::ICON_NAMES`] (the
/// order test cross-checks the two via the kebab names).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum Icon {
    // navigation / views
    Server,
    Terminal,
    FolderTree,
    KeyRound,
    History,
    Zap,
    Play,
    Settings,
    // tab bar / window chrome
    Plus,
    X,
    Ellipsis,
    Radio,
    // arrows
    ArrowLeft,
    ArrowDownUp,
    ArrowUp,
    ArrowDown,
    ArrowUpRight,
    // sftp / files
    Eye,
    EyeOff,
    RefreshCw,
    Unplug,
    Folder,
    FolderOpen,
    FolderPlus,
    Link2,
    File,
    FileText,
    FileCode,
    FileArchive,
    FileKey,
    FilePlus,
    Upload,
    Pencil,
    // status / dialogs
    TriangleAlert,
    CircleX,
    CircleCheck,
    Check,
    Info,
    // hosts / security
    HardDrive,
    Waypoints,
    Lock,
    Trash2,
    // ai / misc
    Sparkles,
    ChevronLeft,
    ChevronRight,
    ChevronUp,
    ChevronDown,
}

impl Icon {
    /// Test-only exhaustive list, ordered to match
    /// [`lucide_data::ICON_NAMES`] (the order test cross-checks the two via
    /// the kebab names). No production site iterates every icon, so the
    /// list is gated out of release builds.
    #[cfg(test)]
    pub const ALL: &'static [Icon] = &[
        Self::Server,
        Self::Terminal,
        Self::FolderTree,
        Self::KeyRound,
        Self::History,
        Self::Zap,
        Self::Play,
        Self::Settings,
        Self::Plus,
        Self::X,
        Self::Ellipsis,
        Self::Radio,
        Self::ArrowLeft,
        Self::ArrowDownUp,
        Self::ArrowUp,
        Self::ArrowDown,
        Self::ArrowUpRight,
        Self::Eye,
        Self::EyeOff,
        Self::RefreshCw,
        Self::Unplug,
        Self::Folder,
        Self::FolderOpen,
        Self::FolderPlus,
        Self::Link2,
        Self::File,
        Self::FileText,
        Self::FileCode,
        Self::FileArchive,
        Self::FileKey,
        Self::FilePlus,
        Self::Upload,
        Self::Pencil,
        Self::TriangleAlert,
        Self::CircleX,
        Self::CircleCheck,
        Self::Check,
        Self::Info,
        Self::HardDrive,
        Self::Waypoints,
        Self::Lock,
        Self::Trash2,
        Self::Sparkles,
        Self::ChevronLeft,
        Self::ChevronRight,
        Self::ChevronUp,
        Self::ChevronDown,
    ];
}

/// Per-context size and stroke-width, from the spec's usage table. Both are
/// in the 24-unit SVG space; the renderer scales the stroke by `size/24`
/// (the same semantics as Lucide on the web: "16px, stroke 1.75" lands at
/// ≈1.17 screen px).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IconStyle {
    pub size: f32,
    pub stroke_width: f32,
}

impl IconStyle {
    pub const NAV: IconStyle = IconStyle {
        size: 16.0,
        stroke_width: 1.75,
    };
    pub const TOOLBAR: IconStyle = IconStyle {
        size: 16.0,
        stroke_width: 1.75,
    };
    pub const ROW: IconStyle = IconStyle {
        size: 14.0,
        stroke_width: 1.75,
    };
    pub const INLINE: IconStyle = IconStyle {
        size: 12.0,
        stroke_width: 2.0,
    };
    pub const TAB: IconStyle = IconStyle {
        size: 14.0,
        stroke_width: 2.0,
    };
    pub const DIALOG: IconStyle = IconStyle {
        size: 20.0,
        stroke_width: 1.5,
    };
    pub const DIALOG_LG: IconStyle = IconStyle {
        size: 24.0,
        stroke_width: 1.5,
    };
    pub const EMPTY: IconStyle = IconStyle {
        size: 32.0,
        stroke_width: 1.5,
    };
    pub const PRIMARY: IconStyle = IconStyle {
        size: 16.0,
        stroke_width: 2.0,
    };

    /// Screen-space square with its left edge at `pos.x` and vertical center
    /// at `pos.y` — mirrors `Align2::LEFT_CENTER` so painter-based call sites
    /// keep their anchors.
    pub fn left_centered_rect(self, pos: egui::Pos2) -> egui::Rect {
        self.snapped(egui::pos2(pos.x, pos.y - self.size * 0.5))
    }

    /// Screen-space square centered on `center`.
    pub fn centered_rect(self, center: egui::Pos2) -> egui::Rect {
        self.snapped(center - egui::vec2(self.size * 0.5, self.size * 0.5))
    }

    fn snapped(self, min: egui::Pos2) -> egui::Rect {
        let r = egui::Rect::from_min_size(min, egui::vec2(self.size, self.size));
        egui::Rect::from_min_max(r.min.round(), r.max.round())
    }
}

/// Paint an icon with its box's left edge at `pos` (vertical center `pos.y`).
pub fn paint_left_centered(
    p: &egui::Painter,
    pos: egui::Pos2,
    icon: Icon,
    s: IconStyle,
    color: egui::Color32,
) {
    paint_in_rect(p, s.left_centered_rect(pos), icon, s, color);
}

/// Paint an icon centered on `pos`.
pub fn paint_centered(
    p: &egui::Painter,
    pos: egui::Pos2,
    icon: Icon,
    s: IconStyle,
    color: egui::Color32,
) {
    paint_in_rect(p, s.centered_rect(pos), icon, s, color);
}

/// Paint an icon filling `rect` (the rect is re-derived from the style's
/// size at `rect.min` so the aspect stays square).
pub fn paint_in_rect(
    p: &egui::Painter,
    rect: egui::Rect,
    icon: Icon,
    s: IconStyle,
    color: egui::Color32,
) {
    let rect = {
        let r = egui::Rect::from_min_size(rect.min, egui::vec2(s.size, s.size));
        egui::Rect::from_min_max(r.min.round(), r.max.round())
    };
    let scale = s.size / 24.0;
    let stroke_w = s.stroke_width * scale;
    let stroke = egui::Stroke::new(stroke_w, color);
    // Each element paints a path plus up to a few joint discs.
    let mut shapes: Vec<Shape> = Vec::with_capacity(lucide_data::elements(icon as usize).len() * 2);
    for elem in lucide_data::elements(icon as usize) {
        match elem {
            lucide_data::IconElem::Stroke(polyline) => {
                let pts: Vec<egui::Pos2> = polyline
                    .pts
                    .iter()
                    .map(|(x, y)| rect.min + egui::vec2(x * scale, y * scale))
                    .collect();
                // Round caps + round joins: epaint strokes end in butt caps
                // and miter joins, so the generator precomputed the vertices
                // that need a half-stroke-width disc. Joints are looked up
                // BEFORE the points move into the PathShape (no clone).
                for &joint in polyline.joints {
                    if let Some(&pt) = pts.get(joint) {
                        shapes.push(Shape::Circle(CircleShape::filled(
                            pt,
                            stroke_w * 0.5,
                            color,
                        )));
                    }
                }
                shapes.push(Shape::Path(PathShape::line(pts, stroke)));
            }
            lucide_data::IconElem::Circle { c, r, filled } => {
                let center = rect.min + egui::vec2(c.0 * scale, c.1 * scale);
                let radius = r * scale;
                shapes.push(Shape::Circle(if *filled {
                    CircleShape::filled(center, radius, color)
                } else {
                    CircleShape::stroke(center, radius, egui::Stroke::new(stroke_w, color))
                }));
            }
        }
    }
    p.extend(shapes);
}

/// Lay out an icon in the UI flow (a hover-sensed square) and paint it —
/// the drop-in replacement for `ui.label(RichText::new(glyph))`.
pub fn show(ui: &mut egui::Ui, icon: Icon, s: IconStyle, color: egui::Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(s.size, s.size), egui::Sense::hover());
    paint_in_rect(ui.painter(), rect, icon, s, color);
    resp
}

/// Small solid status dot — the spec's mandated form for state indicators
/// (connection state, recording, dirty marks). Not a stroke icon.
pub fn status_dot(p: &egui::Painter, center: egui::Pos2, radius: f32, color: egui::Color32) {
    p.circle_filled(center, radius, color);
}

/// Translucent accent wash behind a folder icon in SFTP file rows (the
/// spec's "folders may get a translucent accent fill" — done as a wash
/// behind the stroke icon, since filled outlines aren't supported).
pub fn paint_folder_wash(p: &egui::Painter, rect: egui::Rect, theme: &ThemeColors) {
    p.rect_filled(rect.expand(2.0), RADIUS_SM, theme.accent_alpha(20));
}

// ---------------------------------------------------------------------------
// File-type icons (SFTP rows / drag ghost / editor title)
// ---------------------------------------------------------------------------

const CODE_EXTS: &[&str] = &[
    "rs", "py", "js", "ts", "jsx", "tsx", "go", "c", "h", "cpp", "cc", "hpp", "java", "kt", "rb",
    "php", "pl", "lua", "sh", "bash", "zsh", "fish", "toml", "yaml", "yml", "json", "ini", "conf",
    "cfg", "env", "service", "lock",
];
const ARCHIVE_EXTS: &[&str] = &[
    "tar", "zip", "gz", "tgz", "bz2", "xz", "zst", "7z", "rar", "iso",
];
const KEY_EXTS: &[&str] = &["pem", "key", "pub", "ppk", "crt", "cer", "asc", "gpg"];
const TEXT_EXTS: &[&str] = &["txt", "md", "log", "csv", "rst"];
/// Multi-part archives whose first component names the format.
const COMPOUND_ARCHIVES: &[&str] = &["tar.gz", "tar.bz2", "tar.xz", "tar.zst", "tar.br"];

/// Extension-aware icon for a file listing entry. Directories win, symlinks
/// come next, otherwise the (last) extension decides. Pure function — no
/// egui types — so the mapping is unit-testable.
pub fn entry_icon(name: &str, is_dir: bool, is_symlink: bool) -> Icon {
    if is_dir {
        Icon::Folder
    } else if is_symlink {
        Icon::Link2
    } else {
        match file_kind(name) {
            FileKind::Code => Icon::FileCode,
            FileKind::Archive => Icon::FileArchive,
            FileKind::Key => Icon::FileKey,
            FileKind::Text => Icon::FileText,
            FileKind::Other => Icon::File,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Code,
    Archive,
    Key,
    Text,
    Other,
}

fn file_kind(name: &str) -> FileKind {
    let lower = name.to_ascii_lowercase();
    let compound = COMPOUND_ARCHIVES.iter().any(|c| lower.ends_with(c));
    let ext = if compound {
        "tar"
    } else {
        std::path::Path::new(&lower)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
    };
    if ARCHIVE_EXTS.contains(&ext) {
        FileKind::Archive
    } else if KEY_EXTS.contains(&ext) {
        FileKind::Key
    } else if CODE_EXTS.contains(&ext) {
        FileKind::Code
    } else if TEXT_EXTS.contains(&ext) {
        FileKind::Text
    } else {
        FileKind::Other
    }
}
