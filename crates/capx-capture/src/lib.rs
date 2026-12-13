use capx_core::{Color, Rect};
use image::RgbaImage;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("no monitors detected")]
    NoMonitors,
    #[error("screen capture failed: {0}")]
    Backend(String),
}

/// Metadata for a physical display monitor.
#[derive(Debug, Clone)]
pub struct MonitorInfo {
    pub id: u32,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
    pub is_primary: bool,
}

/// Captured RGBA framebuffer for a single monitor or composited virtual desktop.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub monitor: MonitorInfo,
    pub image: RgbaImage,
}

impl CapturedFrame {
    /// Samples the RGBA color at physical pixel coordinates `(x, y)`.
    pub fn sample_pixel(&self, x: u32, y: u32) -> Option<Color> {
        if x >= self.image.width() || y >= self.image.height() {
            return None;
        }
        let px = self.image.get_pixel(x, y);
        Some(Color::rgba(px[0], px[1], px[2], px[3]))
    }

    /// Crops a physical-pixel rectangle from this frame, clamped to image bounds.
    pub fn crop(&self, rect: Rect) -> RgbaImage {
        let bounds = Rect::new(0.0, 0.0, self.image.width() as f32, self.image.height() as f32);
        let clamped = rect.clamp_to(bounds);
        let x = clamped.x.round() as u32;
        let y = clamped.y.round() as u32;
        let w = (clamped.width.round() as u32).max(1);
        let h = (clamped.height.round() as u32).max(1);
        image::imageops::crop_imm(&self.image, x, y, w, h).to_image()
    }
}

/// Captures the primary monitor immediately using `xcap` (Windows DXGI/GDI & macOS ScreenCaptureKit).
pub fn capture_primary_monitor() -> Result<CapturedFrame, CaptureError> {
    let monitors = xcap::Monitor::all().map_err(|e| CaptureError::Backend(e.to_string()))?;
    if monitors.is_empty() {
        return Err(CaptureError::NoMonitors);
    }

    let target = monitors
        .into_iter()
        .find(|m| m.is_primary().unwrap_or(false))
        .or_else(|| xcap::Monitor::all().ok()?.into_iter().next())
        .ok_or(CaptureError::NoMonitors)?;

    let info = MonitorInfo {
        id: target.id().unwrap_or(0),
        name: target.name().unwrap_or_else(|_| "Primary".to_string()),
        x: target.x().unwrap_or(0),
        y: target.y().unwrap_or(0),
        width: target.width().unwrap_or(0),
        height: target.height().unwrap_or(0),
        scale_factor: target.scale_factor().unwrap_or(1.0),
        is_primary: target.is_primary().unwrap_or(true),
    };

    let image = target
        .capture_image()
        .map_err(|e| CaptureError::Backend(e.to_string()))?;

    Ok(CapturedFrame {
        monitor: info,
        image,
    })
}

/// Captures all connected monitors simultaneously.
pub fn capture_all_monitors() -> Result<Vec<CapturedFrame>, CaptureError> {
    let monitors = xcap::Monitor::all().map_err(|e| CaptureError::Backend(e.to_string()))?;
    if monitors.is_empty() {
        return Err(CaptureError::NoMonitors);
    }

    let mut frames = Vec::with_capacity(monitors.len());
    for m in monitors {
        let info = MonitorInfo {
            id: m.id().unwrap_or(0),
            name: m.name().unwrap_or_else(|_| "Display".to_string()),
            x: m.x().unwrap_or(0),
            y: m.y().unwrap_or(0),
            width: m.width().unwrap_or(0),
            height: m.height().unwrap_or(0),
            scale_factor: m.scale_factor().unwrap_or(1.0),
            is_primary: m.is_primary().unwrap_or(false),
        };
        let image = m
            .capture_image()
            .map_err(|e| CaptureError::Backend(e.to_string()))?;
        frames.push(CapturedFrame {
            monitor: info,
            image,
        });
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_frame() -> CapturedFrame {
        let mut img = RgbaImage::new(100, 100);
        img.put_pixel(10, 20, image::Rgba([255, 128, 0, 255]));
        CapturedFrame {
            monitor: MonitorInfo {
                id: 1,
                name: "Mock".to_string(),
                x: 0,
                y: 0,
                width: 100,
                height: 100,
                scale_factor: 1.0,
                is_primary: true,
            },
            image: img,
        }
    }

    #[test]
    fn sample_pixel_returns_exact_color() {
        let frame = synthetic_frame();
        assert_eq!(frame.sample_pixel(10, 20), Some(Color::rgb(255, 128, 0)));
        assert_eq!(frame.sample_pixel(200, 200), None);
    }

    #[test]
    fn crop_clamps_to_frame_bounds() {
        let frame = synthetic_frame();
        let cropped = frame.crop(Rect::new(80.0, 80.0, 50.0, 50.0));
        assert_eq!(cropped.width(), 20);
        assert_eq!(cropped.height(), 20);
    }
}
