#[cfg(windows)]
mod dxgi;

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

impl MonitorInfo {
    /// Monitor bounds in OS-native desktop units
    /// (Windows: physical pixels of the virtual desktop, macOS: global points).
    pub fn native_rect(&self) -> Rect {
        Rect::new(
            self.x as f32,
            self.y as f32,
            self.width as f32,
            self.height as f32,
        )
    }

    /// True when the OS-native desktop point `(x, y)` lies on this monitor.
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x
            && y >= self.y
            && (x as i64) < self.x as i64 + self.width as i64
            && (y as i64) < self.y as i64 + self.height as i64
    }

    /// How many OS-native desktop units one logical UI point spans on this monitor.
    /// Windows positions windows in physical pixels, macOS in points.
    pub fn native_per_point(&self) -> f32 {
        if cfg!(target_os = "macos") {
            1.0
        } else if self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        }
    }

    fn from_xcap(m: &xcap::Monitor, fallback_name: &str) -> Self {
        Self {
            id: m.id().unwrap_or(0),
            name: m
                .friendly_name()
                .ok()
                .filter(|n| !n.trim().is_empty() && !n.starts_with("Unknown Monitor"))
                .or_else(|| m.name().ok())
                .unwrap_or_else(|| fallback_name.to_string()),
            x: m.x().unwrap_or(0),
            y: m.y().unwrap_or(0),
            width: m.width().unwrap_or(0),
            height: m.height().unwrap_or(0),
            scale_factor: m.scale_factor().unwrap_or(1.0),
            is_primary: m.is_primary().unwrap_or(false),
        }
    }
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

    /// Image pixels per OS-native desktop unit (1.0 on Windows, backing scale on macOS).
    pub fn pixels_per_native(&self) -> f32 {
        if self.monitor.width == 0 {
            return 1.0;
        }
        self.image.width() as f32 / self.monitor.width as f32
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
    let target = monitors
        .iter()
        .find(|m| m.is_primary().unwrap_or(false))
        .or_else(|| monitors.first())
        .ok_or(CaptureError::NoMonitors)?;
    capture_xcap_monitor(target)
}

/// Captures the monitor currently under the mouse cursor (falls back to the primary).
pub fn capture_monitor_at_cursor() -> Result<CapturedFrame, CaptureError> {
    if let Some((x, y)) = cursor_position()
        && let Ok(m) = xcap::Monitor::from_point(x, y)
    {
        return capture_xcap_monitor(&m);
    }
    capture_primary_monitor()
}

/// Reusable grabber for repeated captures.
///
/// On Windows it keeps a Desktop Duplication session open per display and
/// reads the latest composed frame from it, several times faster than a GDI
/// blit. Displays that path cannot serve right now (rotated, duplication
/// denied, nothing composed since the session opened) and other platforms go
/// through `xcap`.
pub struct ScreenGrabber {
    #[cfg(windows)]
    duplicator: Option<dxgi::Duplicator>,
}

impl ScreenGrabber {
    /// Slow on Windows (creates the graphics device): call it off the UI thread.
    pub fn new() -> Self {
        Self {
            #[cfg(windows)]
            duplicator: dxgi::Duplicator::new(),
        }
    }

    pub fn capture(&mut self, monitor: &MonitorInfo) -> Result<CapturedFrame, CaptureError> {
        #[cfg(windows)]
        if let Some(duplicator) = &mut self.duplicator
            && let Some(image) =
                duplicator.grab((monitor.x, monitor.y), (monitor.width, monitor.height))
        {
            return Ok(CapturedFrame {
                monitor: monitor.clone(),
                image,
            });
        }
        let live = find_monitor_by_origin((monitor.x, monitor.y)).ok_or(CaptureError::NoMonitors)?;
        capture_xcap_monitor(&live)
    }
}

impl Default for ScreenGrabber {
    fn default() -> Self {
        Self::new()
    }
}

/// Lists connected monitors without capturing pixels, sorted left-to-right.
pub fn list_monitors() -> Result<Vec<MonitorInfo>, CaptureError> {
    let monitors = xcap::Monitor::all().map_err(|e| CaptureError::Backend(e.to_string()))?;
    if monitors.is_empty() {
        return Err(CaptureError::NoMonitors);
    }
    let mut infos: Vec<MonitorInfo> = monitors
        .iter()
        .map(|m| MonitorInfo::from_xcap(m, "Display"))
        .collect();
    infos.sort_by_key(|m| (m.x, m.y));
    Ok(infos)
}

/// Monitor currently under the mouse cursor, falling back to the primary monitor.
pub fn monitor_at_cursor() -> Option<MonitorInfo> {
    if let Some((x, y)) = cursor_position()
        && let Ok(m) = xcap::Monitor::from_point(x, y)
    {
        return Some(MonitorInfo::from_xcap(&m, "Display"));
    }
    let monitors = list_monitors().ok()?;
    monitors
        .iter()
        .find(|m| m.is_primary)
        .or_else(|| monitors.first())
        .cloned()
}

fn capture_xcap_monitor(m: &xcap::Monitor) -> Result<CapturedFrame, CaptureError> {
    let info = MonitorInfo::from_xcap(m, "Display");
    let image = m
        .capture_image()
        .map_err(|e| CaptureError::Backend(e.to_string()))?;
    Ok(CapturedFrame {
        monitor: info,
        image,
    })
}

/// Finds the live xcap monitor whose desktop origin matches `origin`.
fn find_monitor_by_origin(origin: (i32, i32)) -> Option<xcap::Monitor> {
    let monitors = xcap::Monitor::all().ok()?;
    let idx = monitors
        .iter()
        .position(|m| (m.x().unwrap_or(i32::MIN), m.y().unwrap_or(i32::MIN)) == origin)
        .or_else(|| monitors.iter().position(|m| m.is_primary().unwrap_or(false)))
        .unwrap_or(0);
    monitors.into_iter().nth(idx)
}

/// Mouse cursor position in OS-native desktop units
/// (Windows: physical virtual-desktop pixels for DPI-aware processes, macOS: global points).
#[cfg(windows)]
pub fn cursor_position() -> Option<(i32, i32)> {
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetCursorPos(lp_point: *mut Point) -> i32;
    }
    let mut pt = Point { x: 0, y: 0 };
    let ok = unsafe { GetCursorPos(&mut pt) };
    (ok != 0).then_some((pt.x, pt.y))
}

#[cfg(target_os = "macos")]
pub fn cursor_position() -> Option<(i32, i32)> {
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
        fn CFRelease(cf: *const std::ffi::c_void);
    }
    unsafe {
        let ev = CGEventCreate(std::ptr::null());
        if ev.is_null() {
            return None;
        }
        let pt = CGEventGetLocation(ev);
        CFRelease(ev);
        Some((pt.x.floor() as i32, pt.y.floor() as i32))
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn cursor_position() -> Option<(i32, i32)> {
    None
}

/// Opts the process into Per-Monitor-V2 DPI awareness so cursor positions,
/// monitor bounds and GDI captures all share one physical coordinate space.
/// Must run before any window is created; later calls are harmless no-ops.
#[cfg(windows)]
pub fn ensure_dpi_awareness() {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetProcessDpiAwarenessContext(value: isize) -> i32;
    }
    // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 == (HANDLE)-4
    unsafe {
        SetProcessDpiAwarenessContext(-4);
    }
}

#[cfg(not(windows))]
pub fn ensure_dpi_awareness() {}

#[derive(Debug, Clone)]
pub struct ClickEvent {
    pub x: f32,
    pub y: f32,
    pub time_ms: u64,
}

/// One recorded frame, held LZ4-compressed. Raw RGBA at 15 fps would need
/// gigabytes for a full-screen recording; screen content packs many times
/// smaller, and identical consecutive frames share one allocation.
#[derive(Debug, Clone)]
pub struct RecordedFrame {
    packed: std::sync::Arc<PackedImage>,
    pub time_ms: u64,
}

#[derive(Debug)]
struct PackedImage {
    width: u32,
    height: u32,
    lz4: Vec<u8>,
}

impl RecordedFrame {
    pub fn new(image: &RgbaImage, time_ms: u64) -> Self {
        Self {
            packed: std::sync::Arc::new(PackedImage {
                width: image.width(),
                height: image.height(),
                lz4: lz4_flex::block::compress(image.as_raw()),
            }),
            time_ms,
        }
    }

    /// A frame showing the same pixels as `self` at a later time.
    fn repeated_at(&self, time_ms: u64) -> Self {
        Self {
            packed: std::sync::Arc::clone(&self.packed),
            time_ms,
        }
    }

    pub fn width(&self) -> u32 {
        self.packed.width
    }

    pub fn height(&self) -> u32 {
        self.packed.height
    }

    /// Bytes this frame's pixels occupy in memory.
    fn packed_len(&self) -> usize {
        self.packed.lz4.len()
    }

    /// Unpacks the pixels.
    pub fn image(&self) -> RgbaImage {
        let (w, h) = (self.packed.width, self.packed.height);
        let raw = lz4_flex::block::decompress(&self.packed.lz4, w as usize * h as usize * 4)
            .expect("frame was packed by RecordedFrame::new");
        RgbaImage::from_raw(w, h, raw).expect("unpacked size matches the frame dimensions")
    }
}

/// Recording stops by itself once the packed frames reach this size.
const RECORDING_MEMORY_BUDGET: usize = 1536 * 1024 * 1024;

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
            // Record the monitor the region was selected on (not blindly the primary).
            let monitor = find_monitor_by_origin(monitor_origin);
            let monitor_px = monitor
                .as_ref()
                .map(|m| (m.width().unwrap_or(0), m.height().unwrap_or(0)));

            let frame_interval = Duration::from_millis((1000 / fps as u64).max(16));
            let mut active_ms: u64 = 0;
            let mut last_tick = Instant::now();
            let mut was_down = false;
            let max_frames = (fps as usize) * 120;
            let mut last_raw: Vec<u8> = Vec::new();
            let mut packed_bytes: usize = 0;

            while !stop_bg.load(Ordering::Relaxed)
                && frames.len() < max_frames
                && packed_bytes < RECORDING_MEMORY_BUDGET
            {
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
                        && let Some(cropped) = grab_region(m, rx, ry, rw, rh, monitor_px)
                    {
                        let unchanged = frames
                            .last()
                            .filter(|_| last_raw == *cropped.as_raw())
                            .map(|prev| prev.repeated_at(active_ms));
                        let frame = unchanged.unwrap_or_else(|| {
                            let frame = RecordedFrame::new(&cropped, active_ms);
                            packed_bytes += frame.packed_len();
                            last_raw = cropped.into_raw();
                            frame
                        });
                        frames.push(frame);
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
                .map(|f| (f.width(), f.height()))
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

/// Grabs one recording frame. On Windows only the region is blitted (much
/// cheaper than a full-monitor grab + crop); elsewhere we crop a full capture.
fn grab_region(
    m: &xcap::Monitor,
    rx: u32,
    ry: u32,
    rw: u32,
    rh: u32,
    monitor_px: Option<(u32, u32)>,
) -> Option<RgbaImage> {
    #[cfg(windows)]
    if let Some((mw, mh)) = monitor_px
        && rx < mw
        && ry < mh
    {
        let cw = rw.min(mw - rx).max(1);
        let ch = rh.min(mh - ry).max(1);
        if let Ok(img) = m.capture_region(rx, ry, cw, ch) {
            return Some(img);
        }
    }
    #[cfg(not(windows))]
    let _ = monitor_px;
    let full = m.capture_image().ok()?;
    if rx >= full.width() || ry >= full.height() {
        return None;
    }
    let cw = rw.min(full.width() - rx).max(1);
    let ch = rh.min(full.height() - ry).max(1);
    Some(image::imageops::crop_imm(&full, rx, ry, cw, ch).to_image())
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
    fn recorded_frame_round_trips_pixels() {
        let frame = synthetic_frame();
        let recorded = RecordedFrame::new(&frame.image, 40);
        assert_eq!((recorded.width(), recorded.height()), (100, 100));
        assert_eq!(recorded.image(), frame.image);
        assert!(recorded.packed_len() < frame.image.as_raw().len() / 10);

        let later = recorded.repeated_at(80);
        assert_eq!(later.time_ms, 80);
        assert_eq!(later.image(), frame.image);
    }

    #[test]
    fn crop_clamps_to_frame_bounds() {
        let frame = synthetic_frame();
        let cropped = frame.crop(Rect::new(80.0, 80.0, 50.0, 50.0));
        assert_eq!(cropped.width(), 20);
        assert_eq!(cropped.height(), 20);
    }
}
