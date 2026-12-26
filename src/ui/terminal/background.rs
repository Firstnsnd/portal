//! # Terminal background image
//!
//! User-configurable image painted behind the terminal grid. The decoded
//! texture travels down the pane-render call chain as an owned
//! [`TerminalBackground`] (`TextureHandle` clones are cheap — passing it owned
//! avoids borrowing conflicts at the `render_pane_tree` call site).
//!
//! The image is viewport-fixed (scrolling never moves it) and painted with a
//! premultiplied-alpha tint so it fades toward the pane's solid fill while
//! ANSI-colored cell backgrounds stay opaque on top of it.
//!
//! Animated images (GIF / APNG / animated WebP) decode to their full frame
//! sequence via [`load_background_animation`]; playback state lives in
//! [`BackgroundPlayback`].

use eframe::egui;
use image::AnimationDecoder;

/// Per-side pixel cap: keeps the GPU texture well inside wgpu device limits.
/// Larger frames (static or animated) are downsampled to fit.
const MAX_TEXTURE_DIM: u32 = 4096;

/// Per-side cap for *animated* frames. A background wash reads fine well
/// below its pixel resolution, so animations are additionally downsampled to
/// this — each playback frame switch otherwise re-uploads the full texture
/// to the GPU at up to 60 Hz (a 4096² frame is 64 MiB per switch).
const MAX_ANIM_TEXTURE_DIM: u32 = 2048;

/// Total decoded-RGBA budget for an animation (≈30 full-HD frames). Beyond
/// this, frame collection stops and the animation plays its truncated prefix.
const MAX_ANIM_RGBA_BYTES: u64 = 256 * 1024 * 1024;

/// Prepared background-image layer passed down the pane-render call chain.
#[derive(Clone)]
pub struct TerminalBackground {
    /// Decoded texture; `None` = disabled or last load attempt failed.
    pub texture: Option<egui::TextureHandle>,
    /// Blend strength, 0.0–1.0 (applied via `gamma_multiply` at paint time).
    pub opacity: f32,
}

/// A decoded animation: every frame is a full-canvas RGBA image (decoders
/// composite partial frames for us, so `left`/`top` offsets are always 0).
/// Frames are shared — the playback texture takes them by reference
/// ([`egui::ImageData::Color`] holds the same `Arc`), so a frame switch
/// uploads the GPU texture without ever copying pixels.
pub(crate) struct BackgroundAnimation {
    pub frames: Vec<std::sync::Arc<egui::ColorImage>>,
    /// Per-frame hold time in milliseconds, same length as `frames`.
    pub delays_ms: Vec<u32>,
}

/// Playback state for the current background animation. The texture is
/// created once for frame 0 and updated in place via `TextureHandle::set`,
/// so frame switches never change the texture id and the paint path is
/// oblivious to animation.
pub(crate) struct BackgroundPlayback {
    pub key: String,
    pub texture: Option<egui::TextureHandle>,
    pub frames: Vec<std::sync::Arc<egui::ColorImage>>,
    pub delays_ms: Vec<u32>,
    pub index: usize,
    /// Deadline for advancing to the next frame; `None` = still image.
    pub next_frame_at: Option<std::time::Instant>,
}

/// Center-crop UV so the image fills `rect_size` (CSS `cover`): aspect ratio
/// preserved, overflow cropped. Degenerate sizes fall back to the full 0..1
/// UV rect (painter clamps anyway).
pub(crate) fn cover_uv(tex: egui::Vec2, rect_size: egui::Vec2) -> egui::Rect {
    if tex.x <= 0.0 || tex.y <= 0.0 || rect_size.x <= 0.0 || rect_size.y <= 0.0 {
        return egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    }
    let tex_ar = tex.x / tex.y;
    let rect_ar = rect_size.x / rect_size.y;
    if rect_ar > tex_ar {
        // Rect is relatively wider: fill width, crop top/bottom.
        let visible = (tex_ar / rect_ar).min(1.0);
        let y0 = (1.0 - visible) / 2.0;
        egui::Rect::from_min_max(egui::pos2(0.0, y0), egui::pos2(1.0, y0 + visible))
    } else {
        // Rect is relatively taller (or equal): fill height, crop sides.
        let visible = (rect_ar / tex_ar).min(1.0);
        let x0 = (1.0 - visible) / 2.0;
        egui::Rect::from_min_max(egui::pos2(x0, 0.0), egui::pos2(x0 + visible, 1.0))
    }
}

/// One decoded frame: `(full-canvas RGBA, hold time in ms)`. An `Err` fails
/// the whole load.
type DecodedFrame = Result<(egui::ColorImage, u32), String>;

/// Decode an image file into a frame sequence. The format is sniffed from the
/// file content (never trusted from the extension). GIF, APNG and animated
/// WebP decode all frames (each composited to the full canvas by the codec);
/// every other format — including still PNG/WebP — yields a single frame.
/// Frame collection stops early once the decoded-RGBA budget
/// ([`MAX_ANIM_RGBA_BYTES`]) is exhausted; a decoder error fails the whole
/// load, matching the still-image error semantics.
pub(crate) fn load_background_animation(path: &str) -> Result<BackgroundAnimation, String> {
    let format = image::ImageReader::open(path)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .format();
    let open = || std::fs::File::open(path).map_err(|e| e.to_string());
    let frames: Box<dyn Iterator<Item = DecodedFrame>> = match format {
        Some(image::ImageFormat::Gif) => {
            let decoder = image::codecs::gif::GifDecoder::new(std::io::BufReader::new(open()?))
                .map_err(|e| e.to_string())?;
            Box::new(
                decoder
                    .into_frames()
                    .map(|r| r.map_err(|e| e.to_string()).map(frame_to_parts)),
            )
        }
        Some(image::ImageFormat::Png) => {
            // ApngDecoder falls back to a single frame for non-animated PNGs,
            // so this one path covers both.
            let apng = image::codecs::png::PngDecoder::new(std::io::BufReader::new(open()?))
                .map_err(|e| e.to_string())?
                .apng()
                .map_err(|e| e.to_string())?;
            Box::new(
                apng.into_frames()
                    .map(|r| r.map_err(|e| e.to_string()).map(frame_to_parts)),
            )
        }
        Some(image::ImageFormat::WebP) => {
            let decoder = image::codecs::webp::WebPDecoder::new(std::io::BufReader::new(open()?))
                .map_err(|e| e.to_string())?;
            if decoder.has_animation() {
                Box::new(
                    decoder
                        .into_frames()
                        .map(|r| r.map_err(|e| e.to_string()).map(frame_to_parts)),
                )
            } else {
                still_frame(path)?
            }
        }
        _ => still_frame(path)?,
    };
    collect_animation(frames, MAX_ANIM_RGBA_BYTES)
}

/// Decode an image file into a single egui texture payload — the still-image
/// fallback behind [`load_background_animation`] for formats without (or with
/// unreadable) animation. The format is sniffed from the file content (never
/// trusted from the extension). Oversized images are downsampled so the GPU
/// texture stays within safe limits.
fn load_background_image(path: &str) -> Result<egui::ColorImage, String> {
    let img = image::ImageReader::open(path)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| e.to_string())?;
    // Larger source files are silently downsampled.
    let img = if img.width().max(img.height()) > MAX_TEXTURE_DIM {
        img.thumbnail(MAX_TEXTURE_DIM, MAX_TEXTURE_DIM)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    ))
}

/// Wrap the still-image decode as the single-element frame stream.
fn still_frame(path: &str) -> Result<Box<dyn Iterator<Item = DecodedFrame>>, String> {
    let img = load_background_image(path)?;
    Ok(Box::new(std::iter::once(Ok((img, 0)))))
}

/// Convert one codec frame into `(full-canvas RGBA, delay_ms)` for the
/// playback buffer, downsampling oversized frames to
/// [`MAX_ANIM_TEXTURE_DIM`].
fn frame_to_parts(frame: image::Frame) -> (egui::ColorImage, u32) {
    let buffer = frame.buffer();
    let (w, h) = (buffer.width(), buffer.height());
    let owned;
    let buffer = if w.max(h) > MAX_ANIM_TEXTURE_DIM {
        let scale = MAX_ANIM_TEXTURE_DIM as f32 / w.max(h) as f32;
        owned = image::imageops::thumbnail(
            buffer,
            ((w as f32 * scale).round() as u32).max(1),
            ((h as f32 * scale).round() as u32).max(1),
        );
        &owned
    } else {
        buffer
    };
    let img = egui::ColorImage::from_rgba_unmultiplied(
        [buffer.width() as usize, buffer.height() as usize],
        buffer.as_raw(),
    );
    let (num, den) = frame.delay().numer_denom_ms();
    // GIF holds whole 10 ms ticks and APNG may carry fractional milliseconds;
    // integer milliseconds are plenty once playback clamps to a 16 ms floor.
    (img, num / den.max(1))
}

/// Streaming frame accumulator: converts and keeps frames until the decoded
/// RGBA total would exceed `budget`, then warns and stops. The first frame is
/// always kept even if it alone exceeds the budget, so degenerate inputs still
/// yield a playable (single-frame) animation.
fn collect_animation<I>(frames: I, budget: u64) -> Result<BackgroundAnimation, String>
where
    I: Iterator<Item = Result<(egui::ColorImage, u32), String>>,
{
    let mut anim = BackgroundAnimation {
        frames: Vec::new(),
        delays_ms: Vec::new(),
    };
    let mut used = 0u64;
    for frame in frames {
        let (img, delay_ms) = frame?;
        let bytes = frame_rgba_bytes(&img);
        if used + bytes > budget && !anim.frames.is_empty() {
            log::warn!(
                "terminal background animation truncated at {} frames (RGBA budget {} MiB reached)",
                anim.frames.len(),
                budget / (1024 * 1024)
            );
            break;
        }
        used += bytes;
        anim.frames.push(std::sync::Arc::new(img));
        anim.delays_ms.push(delay_ms);
    }
    if anim.frames.is_empty() {
        return Err("animation contains no decodable frames".into());
    }
    Ok(anim)
}

fn frame_rgba_bytes(img: &egui::ColorImage) -> u64 {
    (img.width() as u64) * (img.height() as u64) * 4
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uv(x0: f32, y0: f32, x1: f32, y1: f32) -> egui::Rect {
        egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1))
    }

    #[test]
    fn wide_image_in_square_rect_crops_sides() {
        // 2:1 texture in a 1:1 pane: keep the middle half horizontally.
        assert_eq!(
            cover_uv(egui::vec2(200.0, 100.0), egui::vec2(100.0, 100.0)),
            uv(0.25, 0.0, 0.75, 1.0)
        );
    }

    #[test]
    fn tall_image_in_square_rect_crops_top_bottom() {
        // 1:2 texture in a 1:1 pane: keep the middle half vertically.
        assert_eq!(
            cover_uv(egui::vec2(100.0, 200.0), egui::vec2(100.0, 100.0)),
            uv(0.0, 0.25, 1.0, 0.75)
        );
    }

    #[test]
    fn matching_aspect_uses_full_uv() {
        assert_eq!(
            cover_uv(egui::vec2(800.0, 600.0), egui::vec2(400.0, 300.0)),
            uv(0.0, 0.0, 1.0, 1.0)
        );
        assert_eq!(
            cover_uv(egui::vec2(100.0, 100.0), egui::vec2(500.0, 500.0)),
            uv(0.0, 0.0, 1.0, 1.0)
        );
    }

    #[test]
    fn wide_pane_with_wide_image_fills_width() {
        // 16:9 texture in a 21:9 pane: fill width, crop some height.
        let got = cover_uv(egui::vec2(1920.0, 1080.0), egui::vec2(2100.0, 900.0));
        let visible = ((1920.0f32 / 1080.0) / (2100.0 / 900.0)).min(1.0);
        let y0 = (1.0 - visible) / 2.0;
        assert_eq!(got, uv(0.0, y0, 1.0, y0 + visible));
    }

    #[test]
    fn degenerate_sizes_fall_back_to_full_uv() {
        let full = uv(0.0, 0.0, 1.0, 1.0);
        assert_eq!(cover_uv(egui::Vec2::ZERO, egui::vec2(100.0, 100.0)), full);
        assert_eq!(cover_uv(egui::vec2(100.0, 100.0), egui::Vec2::ZERO), full);
        assert_eq!(
            cover_uv(egui::vec2(-1.0, 100.0), egui::vec2(10.0, 10.0)),
            full
        );
    }

    #[test]
    fn decodes_png_from_content_not_extension() {
        // Real 2x2 PNG written with a bogus extension: the decoder must still
        // sniff the format from the bytes.
        let img = image::RgbaImage::from_raw(2, 2, [10u8, 20, 30, 255].repeat(4)).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("not-really.dat");
        img.write_to(
            &mut std::io::BufWriter::new(std::fs::File::create(&path).unwrap()),
            image::ImageFormat::Png,
        )
        .unwrap();
        let decoded = load_background_image(path.to_str().unwrap()).expect("decode should succeed");
        assert_eq!(decoded.size, [2, 2]);
    }

    #[test]
    fn missing_file_is_an_error_not_a_panic() {
        assert!(load_background_image("/nonexistent/bg.png").is_err());
    }

    #[test]
    fn animated_gif_decodes_all_frames_with_delays() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("anim.gif");
        let mut encoder =
            image::codecs::gif::GifEncoder::new(std::fs::File::create(&path).unwrap());
        for i in 0..3u32 {
            let img =
                image::RgbaImage::from_pixel(4, 4, image::Rgba([(i * 60) as u8, 10, 20, 255]));
            encoder
                .encode_frame(image::Frame::from_parts(
                    img,
                    0,
                    0,
                    image::Delay::from_numer_denom_ms(100 * (i + 1), 1),
                ))
                .unwrap();
        }
        drop(encoder); // flush the trailer before reading back
        let anim = load_background_animation(path.to_str().unwrap()).unwrap();
        assert_eq!(anim.frames.len(), 3);
        assert_eq!(anim.delays_ms, [100u32, 200, 300]);
        for img in &anim.frames {
            assert_eq!(img.size, [4, 4]);
        }
        // Quantization makes exact pixels unstable, but solid distinct colors
        // must survive as distinct frames.
        assert_ne!(anim.frames[0].pixels[0], anim.frames[1].pixels[0]);
        assert_ne!(anim.frames[1].pixels[0], anim.frames[2].pixels[0]);
    }

    #[test]
    fn static_jpeg_wraps_to_single_frame() {
        let img: image::RgbImage = image::RgbImage::from_pixel(3, 3, image::Rgb([200, 100, 50]));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("still.jpg");
        img.write_to(
            &mut std::io::BufWriter::new(std::fs::File::create(&path).unwrap()),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
        let anim = load_background_animation(path.to_str().unwrap()).unwrap();
        assert_eq!(anim.frames.len(), 1);
        assert_eq!(anim.delays_ms, [0u32]);
        assert_eq!(anim.frames[0].size, [3, 3]);
    }

    #[test]
    fn oversized_animation_budget_truncates() {
        let frame = |v: u8| {
            (
                egui::ColorImage::from_rgba_unmultiplied([16, 16], &[v, v, v, 255].repeat(16 * 16)),
                33u32,
            )
        };
        let bytes_per_frame = (16 * 16 * 4) as u64;
        // Two frames fit within the budget; the third would exceed it.
        let frames = vec![Ok(frame(1)), Ok(frame(2)), Ok(frame(3))];
        let anim = collect_animation(frames.into_iter(), bytes_per_frame * 2 + 1).unwrap();
        assert_eq!(anim.frames.len(), 2);
        assert_eq!(anim.delays_ms, [33u32, 33]);

        // A single oversized frame is always kept so the background stays usable.
        let frames = vec![Ok(frame(9))];
        let anim = collect_animation(frames.into_iter(), 8).unwrap();
        assert_eq!(anim.frames.len(), 1);

        // Decoder errors propagate: a mid-stream failure fails the whole load.
        let frames: Vec<Result<(egui::ColorImage, u32), String>> =
            vec![Ok(frame(1)), Err("boom".into()), Ok(frame(2))];
        assert!(collect_animation(frames.into_iter(), u64::MAX).is_err());

        // Zero decodable frames is an error, not an empty animation.
        let frames: Vec<Result<(egui::ColorImage, u32), String>> = vec![];
        assert!(collect_animation(frames.into_iter(), u64::MAX).is_err());
    }
}
