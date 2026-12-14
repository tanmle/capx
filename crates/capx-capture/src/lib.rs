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
    let mut monitors = xcap::Monitor::all().map_err(|e| CaptureError::Backend(e.to_string()))?;
    if monitors.is_empty() {
        return Err(CaptureError::NoMonitors);
    }

    let pos = monitors
        .iter()
        .position(|m| m.is_primary().unwrap_or(false))
        .unwrap_or(0);
    let target = monitors.swap_remove(pos);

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

#[derive(Debug, Clone)]
pub struct ClickEvent {
    pub x: f32,
    pub y: f32,
    pub time_ms: u64,
}

#[derive(Debug, Clone)]
pub struct RecordedFrame {
    pub image: RgbaImage,
    pub time_ms: u64,
}

#[derive(Debug, Clone)]
pub struct RecordedSession {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub duration_ms: u64,
    pub frames: Vec<RecordedFrame>,
    pub clicks: Vec<ClickEvent>,
}

pub struct RegionRecorder {
    stop_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pause_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    elapsed_ms: std::sync::Arc<std::sync::atomic::AtomicU64>,
    frame_count: std::sync::Arc<std::sync::atomic::AtomicU64>,
    handle: Option<std::thread::JoinHandle<RecordedSession>>,
}

impl RegionRecorder {
    pub fn start(
        region_phys: Rect,
        target_fps: u32,
        monitor_origin: (i32, i32),
        scale_factor: f32,
    ) -> Result<Self, CaptureError> {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        use std::time::{Duration, Instant};

        let fps = target_fps.clamp(5, 30);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let pause_flag = Arc::new(AtomicBool::new(false));
        let elapsed_ms = Arc::new(AtomicU64::new(0));
        let frame_count = Arc::new(AtomicU64::new(0));

        let stop_bg = Arc::clone(&stop_flag);
        let pause_bg = Arc::clone(&pause_flag);
        let elapsed_bg = Arc::clone(&elapsed_ms);
        let count_bg = Arc::clone(&frame_count);

        let rx = (region_phys.x.round() as i64).max(0) as u32;
        let ry = (region_phys.y.round() as i64).max(0) as u32;
        let rw = (region_phys.width.round() as u32).max(2);
        let rh = (region_phys.height.round() as u32).max(2);

        let handle = std::thread::spawn(move || {
            let mut frames: Vec<RecordedFrame> = Vec::new();
            let mut clicks: Vec<ClickEvent> = Vec::new();
            let monitors = xcap::Monitor::all().unwrap_or_default();
            let pos = monitors
                .iter()
                .position(|m| m.is_primary().unwrap_or(false))
                .unwrap_or(0);
            let monitor = monitors.into_iter().nth(pos);

            let frame_interval = Duration::from_millis((1000 / fps as u64).max(16));
            let mut active_ms: u64 = 0;
            let mut last_tick = Instant::now();
            let mut was_down = false;
            let max_frames = (fps as usize) * 120; // cap at 120s to bound RAM

            while !stop_bg.load(Ordering::Relaxed) && frames.len() < max_frames {
                let tick_start = Instant::now();
                let dt = tick_start.saturating_duration_since(last_tick).as_millis() as u64;
                last_tick = tick_start;

                if !pause_bg.load(Ordering::Relaxed) {
                    active_ms += dt;
                    elapsed_bg.store(active_ms, Ordering::Relaxed);

                    if let Some((px, py, is_down)) =
                        poll_pointer_state(monitor_origin, scale_factor)
                    {
                        if is_down && !was_down {
                            let rel_x = px - rx as f32;
                            let rel_y = py - ry as f32;
                            if rel_x >= 0.0
                                && rel_y >= 0.0
                                && rel_x <= rw as f32
                                && rel_y <= rh as f32
                            {
                                clicks.push(ClickEvent {
                                    x: rel_x,
                                    y: rel_y,
                                    time_ms: active_ms,
                                });
                            }
                        }
                        was_down = is_down;
                    }

                    if let Some(m) = &monitor
                        && let Ok(full) = m.capture_image()
                    {
                        let cw = rw.min(full.width().saturating_sub(rx)).max(1);
                        let ch = rh.min(full.height().saturating_sub(ry)).max(1);
                        let cropped = image::imageops::crop_imm(&full, rx, ry, cw, ch).to_image();
                        frames.push(RecordedFrame {
                            image: cropped,
                            time_ms: active_ms,
                        });
                        count_bg.store(frames.len() as u64, Ordering::Relaxed);
                    }
                }

                let spent = tick_start.elapsed();
                if spent < frame_interval {
                    std::thread::sleep(frame_interval - spent);
                }
            }

            let (out_w, out_h) = frames
                .first()
                .map(|f| f.image.dimensions())
                .unwrap_or((rw, rh));
            RecordedSession {
                width: out_w,
                height: out_h,
                fps,
                duration_ms: active_ms,
                frames,
                clicks,
            }
        });

        Ok(Self {
            stop_flag,
            pause_flag,
            elapsed_ms,
            frame_count,
            handle: Some(handle),
        })
    }

    pub fn set_paused(&self, paused: bool) {
        self.pause_flag
            .store(paused, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn is_paused(&self) -> bool {
        self.pause_flag.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.elapsed_ms.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn frame_count(&self) -> u64 {
        self.frame_count.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn stop(mut self) -> Option<RecordedSession> {
        self.stop_flag
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.handle.take().and_then(|h| h.join().ok())
    }
}

#[cfg(windows)]
fn poll_pointer_state(monitor_origin: (i32, i32), _scale: f32) -> Option<(f32, f32, bool)> {
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetCursorPos(lp_point: *mut Point) -> i32;
        fn GetAsyncKeyState(v_key: i32) -> i16;
    }
    let mut pt = Point { x: 0, y: 0 };
    let ok = unsafe { GetCursorPos(&mut pt) };
    if ok == 0 {
        return None;
    }
    let down = unsafe { GetAsyncKeyState(0x01) } < 0;
    Some((
        (pt.x - monitor_origin.0) as f32,
        (pt.y - monitor_origin.1) as f32,
        down,
    ))
}

#[cfg(target_os = "macos")]
fn poll_pointer_state(monitor_origin: (i32, i32), scale: f32) -> Option<(f32, f32, bool)> {
    #[repr(C)]
    #[derive(Copy, Clone)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreate(source: *const std::ffi::c_void) -> *const std::ffi::c_void;
        fn CGEventGetLocation(event: *const std::ffi::c_void) -> CGPoint;
        fn CGEventSourceButtonState(state_id: u32, button: u32) -> bool;
        fn CFRelease(cf: *const std::ffi::c_void);
    }
    unsafe {
        let ev = CGEventCreate(std::ptr::null());
        if ev.is_null() {
            return None;
        }
        let pt = CGEventGetLocation(ev);
        CFRelease(ev);
        let down = CGEventSourceButtonState(1, 0);
        let s = if scale > 0.0 { scale } else { 1.0 };
        Some((
            (pt.x as f32 - monitor_origin.0 as f32) * s,
            (pt.y as f32 - monitor_origin.1 as f32) * s,
            down,
        ))
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn poll_pointer_state(_monitor_origin: (i32, i32), _scale: f32) -> Option<(f32, f32, bool)> {
    None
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
