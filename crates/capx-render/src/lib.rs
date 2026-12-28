pub mod video;

use std::io::Cursor;
use std::path::Path;
use std::sync::OnceLock;

use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use capx_core::{Annotation, AnnotationKind, Color, Point, Rect, skitch_arrow_polygon};
use image::{ImageFormat, RgbaImage};
use thiserror::Error;
use tiny_skia::{
    FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform,
};

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("invalid target dimensions: {0}x{1}")]
    InvalidDimensions(u32, u32),
    #[error("image encoding failed: {0}")]
    Encode(#[from] image::ImageError),
    #[error("video export failed: {0}")]
    Video(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Png,
    Webp,
    Jpeg,
}

#[derive(Debug, Clone)]
pub struct BeautifyConfig {
    pub enabled: bool,
    pub padding: u32,
    pub corner_radius: f32,
    pub background_start: Color,
    pub background_end: Color,
}

impl Default for BeautifyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            padding: 48,
            corner_radius: 14.0,
            // Deep Aurora Slate -> Indigo -> Ocean Teal (modern CleanShot/Shots.so look)
            background_start: Color::rgb(15, 23, 42),
            background_end: Color::rgb(30, 58, 138),
        }
    }
}

/// Renders non-destructive vector annotations onto a cropped RGBA image.
pub fn render_composite(
    base: RgbaImage,
    annotations: &[Annotation],
    crop_offset: Point,
    beautify: &BeautifyConfig,
) -> Result<RgbaImage, RenderError> {
    let width = base.width();
    let height = base.height();
    if width == 0 || height == 0 {
        return Err(RenderError::InvalidDimensions(width, height));
    }

    let mut working = base;

    // Pass 1: Pixel-level redaction effects (Blur / Pixelate) before vector strokes.
    for ann in annotations {
        match &ann.kind {
            AnnotationKind::Blur { rect, radius } => {
                let local = rect.translate(-crop_offset.x, -crop_offset.y);
                apply_blur_region(&mut working, local, (*radius).max(2));
            }
            AnnotationKind::Pixelate { rect, block_size } => {
                let local = rect.translate(-crop_offset.x, -crop_offset.y);
                apply_pixelate_region(&mut working, local, (*block_size).max(4));
            }
            _ => {}
        }
    }

    // Pass 2: Anti-aliased vector shapes via tiny-skia.
    let mut pixmap = Pixmap::from_vec(
        working.into_raw(),
        tiny_skia::IntSize::from_wh(width, height)
            .ok_or(RenderError::InvalidDimensions(width, height))?,
    )
    .ok_or(RenderError::InvalidDimensions(width, height))?;

    for ann in annotations {
        draw_annotation(&mut pixmap, ann, crop_offset);
    }

    let mut result = RgbaImage::from_raw(width, height, pixmap.take())
        .ok_or(RenderError::InvalidDimensions(width, height))?;

    // Pass 3: Render Text & StepCounter labels with system font via ab_glyph.
    let has_labels = annotations.iter().any(|a| {
        matches!(
            a.kind,
            AnnotationKind::Text { .. } | AnnotationKind::StepCounter { .. }
        )
    });
    if has_labels && let Some(font) = system_font() {
        for ann in annotations {
            match &ann.kind {
                AnnotationKind::Text {
                    position,
                    content,
                    font_size,
                } => {
                    let tx = position.x - crop_offset.x;
                    let ty = position.y - crop_offset.y;
                    for (ox, oy) in [
                        (-1.0_f32, 0.0),
                        (1.0, 0.0),
                        (0.0, -1.0),
                        (0.0, 1.0),
                        (-0.7, -0.7),
                        (0.7, -0.7),
                        (-0.7, 0.7),
                        (0.7, 0.7),
                    ] {
                        draw_text(&mut result, font, content, tx + ox, ty + oy, *font_size, Color::WHITE);
                    }
                    draw_text(
                        &mut result,
                        font,
                        content,
                        tx,
                        ty,
                        *font_size,
                        ann.style.color,
                    );
                }
                AnnotationKind::StepCounter {
                    center,
                    number,
                    radius,
                } => {
                    let label = number.to_string();
                    let font_size = (*radius * 1.05).max(12.0);
                    let scale = PxScale::from(font_size);
                    let scaled = font.as_scaled(scale);
                    let text_w: f32 = label.chars().map(|ch| scaled.h_advance(scaled.glyph_id(ch))).sum();
                    draw_text(
                        &mut result,
                        font,
                        &label,
                        center.x - crop_offset.x - text_w * 0.5,
                        center.y - crop_offset.y - (scaled.ascent() * 0.55),
                        font_size,
                        Color::WHITE,
                    );
                }
                _ => {}
            }
        }
    }

    if beautify.enabled {
        result = apply_beautify(&result, beautify)?;
    }

    Ok(result)
}

/// Encodes a rendered RGBA image into PNG, WebP, or JPEG bytes.
pub fn encode_image(img: &RgbaImage, format: ExportFormat) -> Result<Vec<u8>, RenderError> {
    let mut buf = Cursor::new(Vec::new());
    let image_fmt = match format {
        ExportFormat::Png => ImageFormat::Png,
        ExportFormat::Webp => ImageFormat::WebP,
        ExportFormat::Jpeg => ImageFormat::Jpeg,
    };
    match format {
        // JPEG has no alpha channel, so it needs a converted copy.
        ExportFormat::Jpeg => {
            image::DynamicImage::ImageRgba8(img.clone()).write_to(&mut buf, image_fmt)?
        }
        ExportFormat::Png | ExportFormat::Webp => img.write_to(&mut buf, image_fmt)?,
    }
    Ok(buf.into_inner())
}

fn to_skia_paint(color: Color) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(color.r, color.g, color.b, color.a);
    paint.anti_alias = true;
    paint
}

fn draw_annotation(pixmap: &mut Pixmap, ann: &Annotation, offset: Point) {
    let paint = to_skia_paint(ann.style.color);
    let stroke = Stroke {
        width: ann.style.width.max(1.0),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };

    match &ann.kind {
        AnnotationKind::Line { start, end } => {
            let mut pb = PathBuilder::new();
            pb.move_to(start.x - offset.x, start.y - offset.y);
            pb.line_to(end.x - offset.x, end.y - offset.y);
            if let Some(path) = pb.finish() {
                pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }
        AnnotationKind::Arrow { start, end } => {
            let s = Point::new(start.x - offset.x, start.y - offset.y);
            let e = Point::new(end.x - offset.x, end.y - offset.y);
            if let Some(poly) = skitch_arrow_polygon(s, e, ann.style.width) {
                let mut pb = PathBuilder::new();
                pb.move_to(poly[0].x, poly[0].y);
                for pt in &poly[1..] {
                    pb.line_to(pt.x, pt.y);
                }
                pb.close();
                if let Some(path) = pb.finish() {
                    // Skitch-style white outer halo for contrast on any background
                    let halo = to_skia_paint(Color::WHITE);
                    let halo_stroke = Stroke {
                        width: (ann.style.width * 0.9).max(2.5),
                        line_cap: LineCap::Round,
                        line_join: LineJoin::Round,
                        ..Stroke::default()
                    };
                    pixmap.stroke_path(&path, &halo, &halo_stroke, Transform::identity(), None);
                    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
                }
            }
        }
        AnnotationKind::Rect { rect, filled } => {
            let local = rect.translate(-offset.x, -offset.y);
            if let Some(sk_rect) =
                tiny_skia::Rect::from_xywh(local.x, local.y, local.width.max(1.0), local.height.max(1.0))
            {
                let path = PathBuilder::from_rect(sk_rect);
                if *filled {
                    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
                } else {
                    let halo = to_skia_paint(Color::rgba(255, 255, 255, 210));
                    let halo_stroke = Stroke {
                        width: stroke.width + 2.5,
                        line_cap: LineCap::Round,
                        line_join: LineJoin::Round,
                        ..Stroke::default()
                    };
                    pixmap.stroke_path(&path, &halo, &halo_stroke, Transform::identity(), None);
                    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
                }
            }
        }
        AnnotationKind::Ellipse { rect, filled } => {
            let local = rect.translate(-offset.x, -offset.y);
            if let Some(sk_rect) =
                tiny_skia::Rect::from_xywh(local.x, local.y, local.width.max(1.0), local.height.max(1.0))
                && let Some(path) = PathBuilder::from_oval(sk_rect)
            {
                if *filled {
                    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
                } else {
                    let halo = to_skia_paint(Color::rgba(255, 255, 255, 210));
                    let halo_stroke = Stroke {
                        width: stroke.width + 2.5,
                        line_cap: LineCap::Round,
                        line_join: LineJoin::Round,
                        ..Stroke::default()
                    };
                    pixmap.stroke_path(&path, &halo, &halo_stroke, Transform::identity(), None);
                    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
                }
            }
        }
        AnnotationKind::Freehand { points } => {
            if points.len() < 2 {
                return;
            }
            let mut pb = PathBuilder::new();
            pb.move_to(points[0].x - offset.x, points[0].y - offset.y);
            for pt in &points[1..] {
                pb.line_to(pt.x - offset.x, pt.y - offset.y);
            }
            if let Some(path) = pb.finish() {
                pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }
        AnnotationKind::Highlight { rect } => {
            let local = rect.translate(-offset.x, -offset.y);
            if let Some(sk_rect) =
                tiny_skia::Rect::from_xywh(local.x, local.y, local.width.max(1.0), local.height.max(1.0))
            {
                let mut hi_paint = to_skia_paint(Color::rgba(
                    ann.style.color.r,
                    ann.style.color.g,
                    ann.style.color.b,
                    160,
                ));
                hi_paint.blend_mode = tiny_skia::BlendMode::Multiply;
                let path = PathBuilder::from_rect(sk_rect);
                pixmap.fill_path(&path, &hi_paint, FillRule::Winding, Transform::identity(), None);
            }
        }
        AnnotationKind::StepCounter { center, radius, .. } => {
            let cx = center.x - offset.x;
            let cy = center.y - offset.y;
            if let Some(path) = PathBuilder::from_circle(cx, cy, *radius) {
                pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
                let white_stroke = Stroke {
                    width: 2.0,
                    ..Stroke::default()
                };
                let white = to_skia_paint(Color::WHITE);
                pixmap.stroke_path(&path, &white, &white_stroke, Transform::identity(), None);
            }
        }
        AnnotationKind::Blur { .. } | AnnotationKind::Pixelate { .. } | AnnotationKind::Text { .. } => {
            // Blur/Pixelate handled in pass 1; Text rendering handled by UI/font layer.
        }
    }
}

fn apply_pixelate_region(img: &mut RgbaImage, region: Rect, block: u32) {
    let bounds = Rect::new(0.0, 0.0, img.width() as f32, img.height() as f32);
    let clamped = region.clamp_to(bounds);
    if clamped.is_empty() {
        return;
    }
    let x0 = clamped.x as u32;
    let y0 = clamped.y as u32;
    let x1 = clamped.right().min(img.width() as f32) as u32;
    let y1 = clamped.bottom().min(img.height() as f32) as u32;

    let mut by = y0;
    while by < y1 {
        let mut bx = x0;
        while bx < x1 {
            let bw = (bx + block).min(x1) - bx;
            let bh = (by + block).min(y1) - by;
            let mut sum = [0u64; 4];
            let count = (bw * bh) as u64;
            for py in by..by + bh {
                for px in bx..bx + bw {
                    let p = img.get_pixel(px, py);
                    for i in 0..4 {
                        sum[i] += p[i] as u64;
                    }
                }
            }
            let avg = image::Rgba([
                (sum[0] / count) as u8,
                (sum[1] / count) as u8,
                (sum[2] / count) as u8,
                (sum[3] / count) as u8,
            ]);
            for py in by..by + bh {
                for px in bx..bx + bw {
                    img.put_pixel(px, py, avg);
                }
            }
            bx += block;
        }
        by += block;
    }
}

fn apply_blur_region(img: &mut RgbaImage, region: Rect, radius: u32) {
    let bounds = Rect::new(0.0, 0.0, img.width() as f32, img.height() as f32);
    let clamped = region.clamp_to(bounds);
    if clamped.is_empty() {
        return;
    }
    let x0 = clamped.x as u32;
    let y0 = clamped.y as u32;
    let w = (clamped.width as u32).max(1);
    let h = (clamped.height as u32).max(1);

    let sub = image::imageops::crop_imm(img, x0, y0, w, h).to_image();
    let blurred = image::imageops::fast_blur(&sub, radius as f32);
    image::imageops::replace(img, &blurred, x0 as i64, y0 as i64);
}

fn apply_beautify(img: &RgbaImage, cfg: &BeautifyConfig) -> Result<RgbaImage, RenderError> {
    let pad = cfg.padding.max(40);
    let out_w = img.width() + pad * 2;
    let out_h = img.height() + pad * 2;
    let mut canvas = RgbaImage::new(out_w, out_h);

    // 1. Smooth multi-stop diagonal aurora backdrop (Shots.so / CleanShot style)
    let denom = (out_w + out_h).max(1) as f32;
    let mid = Color::rgb(49, 46, 129);
    for y in 0..out_h {
        for x in 0..out_w {
            let t = ((x + y) as f32 / denom).clamp(0.0, 1.0);
            let (c0, c1, local_t) = if t < 0.55 {
                (cfg.background_start, mid, t / 0.55)
            } else {
                (mid, cfg.background_end, (t - 0.55) / 0.45)
            };
            let r = lerp(c0.r, c1.r, local_t);
            let g = lerp(c0.g, c1.g, local_t);
            let b = lerp(c0.b, c1.b, local_t);
            canvas.put_pixel(x, y, image::Rgba([r, g, b, 255]));
        }
    }

    // 2. Soft drop shadow underneath the rounded screenshot
    let shadow_offset_y = 12i64;
    let shadow_blur = 22.0f32;
    let mut shadow_mask = RgbaImage::from_pixel(out_w, out_h, image::Rgba([0, 0, 0, 0]));
    let r_corner = cfg.corner_radius.max(12.0);
    for sy in 0..img.height() {
        for sx in 0..img.width() {
            let alpha = rounded_rect_alpha(sx as f32, sy as f32, img.width() as f32, img.height() as f32, r_corner);
            if alpha > 0.0 {
                let cx = pad + sx;
                let cy = (pad as i64 + sy as i64 + shadow_offset_y).clamp(0, out_h as i64 - 1) as u32;
                shadow_mask.put_pixel(cx, cy, image::Rgba([0, 0, 0, (alpha * 145.0) as u8]));
            }
        }
    }
    let blurred_shadow = image::imageops::fast_blur(&shadow_mask, shadow_blur);
    image::imageops::overlay(&mut canvas, &blurred_shadow, 0, 0);

    // 3. Round the screenshot corners with anti-aliased alpha & subtle 1px border
    let mut rounded = img.clone();
    for sy in 0..rounded.height() {
        for sx in 0..rounded.width() {
            let mask_a = rounded_rect_alpha(
                sx as f32,
                sy as f32,
                rounded.width() as f32,
                rounded.height() as f32,
                r_corner,
            );
            let px = rounded.get_pixel_mut(sx, sy);
            px[3] = ((px[3] as f32) * mask_a).round() as u8;
        }
    }

    image::imageops::overlay(&mut canvas, &rounded, pad as i64, pad as i64);
    Ok(canvas)
}

fn rounded_rect_alpha(x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let r = r.min(w * 0.5).min(h * 0.5);
    let cx = if x < r {
        r
    } else if x > w - 1.0 - r {
        w - 1.0 - r
    } else {
        x
    };
    let cy = if y < r {
        r
    } else if y > h - 1.0 - r {
        h - 1.0 - r
    } else {
        y
    };
    let dx = x - cx;
    let dy = y - cy;
    let dist = (dx * dx + dy * dy).sqrt();
    if dist <= r - 0.75 {
        1.0
    } else if dist >= r + 0.75 {
        0.0
    } else {
        (r + 0.75 - dist) / 1.5
    }
}

fn lerp(a: u8, b: u8, t: f32) -> u8 {
    ((a as f32) + ((b as f32) - (a as f32)) * t).round().clamp(0.0, 255.0) as u8
}

/// The label font, read from disk once per process.
fn system_font() -> Option<&'static FontArc> {
    static FONT: OnceLock<Option<FontArc>> = OnceLock::new();
    FONT.get_or_init(load_system_font).as_ref()
}

fn load_system_font() -> Option<FontArc> {
    let candidates = [
        r"C:\Windows\Fonts\segoeuib.ttf",
        r"C:\Windows\Fonts\arialbd.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\arial.ttf",
        "/System/Library/Fonts/SFNS.ttf",
        "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    ];
    for path in candidates {
        if Path::new(path).exists()
            && let Ok(bytes) = std::fs::read(path)
            && let Ok(font) = FontArc::try_from_vec(bytes)
        {
            return Some(font);
        }
    }
    None
}

fn draw_text(
    img: &mut RgbaImage,
    font: &FontArc,
    text: &str,
    x: f32,
    y: f32,
    font_size: f32,
    color: Color,
) {
    let scale = PxScale::from(font_size.max(8.0));
    let scaled = font.as_scaled(scale);
    let mut cursor_x = x;
    let baseline_y = y + scaled.ascent();

    for ch in text.chars() {
        let glyph_id = scaled.glyph_id(ch);
        let glyph = glyph_id.with_scale_and_position(scale, ab_glyph::point(cursor_x, baseline_y));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, coverage| {
                let px = bounds.min.x as i32 + gx as i32;
                let py = bounds.min.y as i32 + gy as i32;
                if px >= 0 && py >= 0 && (px as u32) < img.width() && (py as u32) < img.height() {
                    let alpha = (coverage * (color.a as f32 / 255.0)).clamp(0.0, 1.0);
                    let dst = img.get_pixel(px as u32, py as u32);
                    let r = ((color.r as f32 * alpha) + (dst[0] as f32 * (1.0 - alpha))) as u8;
                    let g = ((color.g as f32 * alpha) + (dst[1] as f32 * (1.0 - alpha))) as u8;
                    let b = ((color.b as f32 * alpha) + (dst[2] as f32 * (1.0 - alpha))) as u8;
                    img.put_pixel(px as u32, py as u32, image::Rgba([r, g, b, 255]));
                }
            });
        }
        cursor_x += scaled.h_advance(glyph_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use capx_core::StrokeStyle;

    #[test]
    fn render_arrow_and_encode_png_webp() {
        let base = RgbaImage::from_pixel(200, 150, image::Rgba([255, 255, 255, 255]));
        let arrow = Annotation::new(
            AnnotationKind::Arrow {
                start: Point::new(20.0, 20.0),
                end: Point::new(150.0, 100.0),
            },
            StrokeStyle::default(),
        );
        let out = render_composite(base, &[arrow], Point::new(0.0, 0.0), &BeautifyConfig::default())
            .unwrap();
        assert_eq!(out.dimensions(), (200, 150));
        // Skitch arrowhead body should be painted red
        assert_eq!(out.get_pixel(135, 91)[0], 239);

        let png = encode_image(&out, ExportFormat::Png).unwrap();
        assert!(png.starts_with(b"\x89PNG"));

        let webp = encode_image(&out, ExportFormat::Webp).unwrap();
        assert!(webp.starts_with(b"RIFF"));
    }

    #[test]
    fn pixelate_replaces_region_with_blocks() {
        let mut base = RgbaImage::new(40, 40);
        for y in 0..40 {
            for x in 0..40 {
                let c = if (x + y) % 2 == 0 { 0 } else { 255 };
                base.put_pixel(x, y, image::Rgba([c, c, c, 255]));
            }
        }
        let ann = Annotation::new(
            AnnotationKind::Pixelate {
                rect: Rect::new(0.0, 0.0, 20.0, 20.0),
                block_size: 10,
            },
            StrokeStyle::default(),
        );
        let out = render_composite(base, &[ann], Point::new(0.0, 0.0), &BeautifyConfig::default())
            .unwrap();
        let p0 = out.get_pixel(0, 0);
        let p1 = out.get_pixel(5, 5);
        assert_eq!(p0, p1);
    }
}
