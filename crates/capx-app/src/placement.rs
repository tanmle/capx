//! DPI-safe window placement across multiple monitors.
//!
//! egui positions windows in *logical points*, but converts them to physical
//! pixels using whatever scale factor the window happens to have at that moment
//! (at creation time: the primary monitor's). On a mixed-DPI desktop that makes
//! "logical desktop coordinates" ambiguous, and a window aimed at the second
//! monitor lands in the wrong place or with the wrong size.
//!
//! Instead, every target is expressed in **OS-native desktop units**
//! (Windows: physical virtual-desktop pixels, macOS: global points). Each frame
//! we read where the window really is, and if it is off we re-issue the move
//! using the window's *current* scale factor. After a DPI hop Windows rescales
//! the window, the next frame notices and corrects again; this converges in a
//! couple of frames.

use capx_capture::MonitorInfo;
use eframe::egui;

/// Pixel tolerance for "already in place" (absorbs float rounding).
const TOLERANCE: f32 = 2.0;

/// A window rectangle in OS-native desktop units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NativeRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl NativeRect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn of_monitor(m: &MonitorInfo) -> Self {
        let r = m.native_rect();
        Self::new(r.x, r.y, r.width, r.height)
    }

    /// Best-effort logical position/size for the initial `ViewportBuilder`,
    /// assuming the window ends up on `monitor`. `align_viewport` fixes the rest.
    pub fn logical_guess(&self, monitor: &MonitorInfo) -> ([f32; 2], [f32; 2]) {
        let k = monitor.native_per_point();
        ([self.x / k, self.y / k], [self.w / k, self.h / k])
    }
}

/// OS-native desktop units per egui point for the viewport `ctx` is rendering.
pub fn native_per_point(ctx: &egui::Context) -> f32 {
    if cfg!(target_os = "macos") {
        ctx.zoom_factor()
    } else {
        ctx.pixels_per_point()
    }
}

/// Nudges the current viewport toward `target`.
///
/// Positions are always enforced; sizes only when `fit_size` is set (for windows
/// whose size is expressed in native units, like the full-screen overlay).
/// Returns `true` when the window is already in place.
pub fn align_viewport(ctx: &egui::Context, target: NativeRect, fit_size: bool) -> bool {
    let k = native_per_point(ctx).max(0.01);
    let (outer, inner) = ctx.input(|i| (i.viewport().outer_rect, i.viewport().inner_rect));

    let pos_ok = outer.is_some_and(|o| {
        (o.min.x * k - target.x).abs() <= TOLERANCE && (o.min.y * k - target.y).abs() <= TOLERANCE
    });
    let size_ok = !fit_size
        || inner.is_some_and(|r| {
            (r.width() * k - target.w).abs() <= TOLERANCE
                && (r.height() * k - target.h).abs() <= TOLERANCE
        });

    if !pos_ok {
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
            target.x / k,
            target.y / k,
        )));
    }
    if !size_ok {
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
            target.w / k,
            target.h / k,
        )));
    }
    let aligned = pos_ok && size_ok;
    if !aligned {
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }
    aligned
}

/// One-shot placement for windows the user may drag afterwards: keeps
/// correcting for a few frames until the window lands, then lets go.
#[derive(Debug, Clone)]
pub struct Placement {
    target: NativeRect,
    fit_size: bool,
    frames_left: u8,
}

impl Placement {
    pub fn new(target: NativeRect, fit_size: bool) -> Self {
        Self {
            target,
            fit_size,
            frames_left: 30,
        }
    }

    /// Call once per frame from inside the viewport closure.
    pub fn tick(&mut self, ctx: &egui::Context) {
        if self.frames_left == 0 {
            return;
        }
        self.frames_left -= 1;
        if align_viewport(ctx, self.target, self.fit_size) {
            self.frames_left = 0;
        }
    }
}

/// Shows a window only once its first frame is painted.
///
/// winit makes a window visible before sizing and moving it, so one built
/// visible flashes blank at the OS default bounds and again at its own until
/// something is drawn. Build it with `.with_visible(false)`, call [`tick`] last
/// in the viewport closure, and use a fresh `Reveal` for every new window.
///
/// [`tick`]: Reveal::tick
#[derive(Debug, Default)]
pub struct Reveal {
    shown: bool,
}

impl Reveal {
    pub fn tick(&mut self, ctx: &egui::Context) {
        self.reveal(ctx, false);
    }

    /// For windows the mouse passes through. Leave `with_mouse_passthrough`
    /// off the builder: on Windows, a window made click-through while still
    /// hidden never appears.
    pub fn tick_click_through(&mut self, ctx: &egui::Context) {
        self.reveal(ctx, true);
    }

    fn reveal(&mut self, ctx: &egui::Context, click_through: bool) {
        if self.shown {
            return;
        }
        self.shown = true;
        // Commands run after this frame has been presented.
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        if click_through {
            ctx.send_viewport_cmd(egui::ViewportCommand::MousePassthrough(true));
        }
        ctx.request_repaint();
    }
}

/// Top-left corner (native units) that centers a `size_pts` window horizontally
/// on `monitor`, `top_pts` points below its top edge.
pub fn top_center_on(monitor: &MonitorInfo, size_pts: [f32; 2], top_pts: f32) -> NativeRect {
    let k = monitor.native_per_point();
    let r = monitor.native_rect();
    let w = size_pts[0] * k;
    let h = size_pts[1] * k;
    NativeRect::new(r.x + (r.width - w) * 0.5, r.y + top_pts * k, w, h)
}

/// Window of `size_pts` placed on `monitor` at fractional anchor `(fx, fy)` of
/// the free space, kept at least `margin_pts` away from the edges.
pub fn anchored_on(monitor: &MonitorInfo, size_pts: [f32; 2], fx: f32, fy: f32, margin_pts: f32) -> NativeRect {
    let k = monitor.native_per_point();
    let r = monitor.native_rect();
    let w = size_pts[0] * k;
    let h = size_pts[1] * k;
    let m = margin_pts * k;
    let x = r.x + ((r.width - w) * fx).max(m);
    let y = r.y + ((r.height - h) * fy).max(m);
    NativeRect::new(x, y, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(x: i32, y: i32, w: u32, h: u32, scale: f32) -> MonitorInfo {
        MonitorInfo {
            id: 1,
            name: "Test".into(),
            x,
            y,
            width: w,
            height: h,
            scale_factor: scale,
            is_primary: x == 0 && y == 0,
        }
    }

    #[test]
    fn logical_guess_divides_by_target_scale() {
        let m = monitor(2560, 0, 1920, 1080, 1.5);
        let (pos, size) = NativeRect::of_monitor(&m).logical_guess(&m);
        if cfg!(target_os = "macos") {
            assert_eq!(pos, [2560.0, 0.0]);
        } else {
            assert_eq!(pos, [2560.0 / 1.5, 0.0]);
            assert_eq!(size, [1280.0, 720.0]);
        }
    }

    #[test]
    fn top_center_handles_negative_origin() {
        // Secondary monitor to the LEFT of the primary.
        let m = monitor(-1920, 0, 1920, 1080, 1.0);
        let r = top_center_on(&m, [200.0, 30.0], 20.0);
        assert_eq!(r.x, -1920.0 + (1920.0 - 200.0) * 0.5);
        assert_eq!(r.y, 20.0);
    }

    #[test]
    fn anchored_respects_margin() {
        let m = monitor(0, -1080, 800, 600, 1.0);
        let r = anchored_on(&m, [1000.0, 100.0], 0.5, 0.0, 16.0);
        assert_eq!(r.x, 16.0);
        assert_eq!(r.y, -1080.0 + 16.0);
    }
}
