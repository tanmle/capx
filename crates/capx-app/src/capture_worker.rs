//! Background screen capture for the tray daemon.
//!
//! The worker owns the warm [`ScreenGrabber`]. A request captures the screen
//! under the cursor first and reports it at once, then the remaining screens,
//! so the overlay can open on the first shot.

use std::sync::Arc;
use std::sync::mpsc;

use capx_capture::{CapturedFrame, MonitorInfo, ScreenGrabber, list_monitors};
use eframe::egui;

use crate::tray::TrayMsg;

/// A captured screen, ready to both edit and upload to the GPU.
pub struct Shot {
    pub frame: Arc<CapturedFrame>,
    /// The frame's pixels in the layout the GPU upload wants. Built off the UI
    /// thread, consumed by the first upload, rebuilt if ever needed again.
    texture: Option<egui::ColorImage>,
    opaque: bool,
}

impl Shot {
    /// For screen captures, which are always opaque.
    pub fn of_screen(frame: CapturedFrame) -> Self {
        Self {
            texture: Some(opaque_color_image(&frame.image)),
            frame: Arc::new(frame),
            opaque: true,
        }
    }

    /// For arbitrary images that may carry transparency.
    pub fn of_image(frame: CapturedFrame) -> Self {
        Self {
            texture: None,
            frame: Arc::new(frame),
            opaque: false,
        }
    }

    /// The pixels to upload; this shot stops holding them.
    pub fn take_texture(&mut self) -> egui::ColorImage {
        self.texture.take().unwrap_or_else(|| {
            let image = &self.frame.image;
            if self.opaque {
                opaque_color_image(image)
            } else {
                let size = [image.width() as usize, image.height() as usize];
                egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw())
            }
        })
    }

    /// A shot of the same frame that takes over the upload pixels.
    pub fn hand_off(&mut self) -> Shot {
        Shot {
            frame: Arc::clone(&self.frame),
            texture: self.texture.take(),
            opaque: self.opaque,
        }
    }
}

pub struct ShotMsg {
    /// Echo of the request this shot answers; stale generations are dropped.
    pub generation: u64,
    /// Position of this screen among `total` screens, ordered left-to-right.
    pub index: usize,
    pub total: usize,
    pub shot: Shot,
}

impl std::fmt::Debug for ShotMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ShotMsg(gen {}, screen {}/{})",
            self.generation,
            self.index + 1,
            self.total
        )
    }
}

struct Request {
    generation: u64,
    cursor: Option<(i32, i32)>,
}

pub struct CaptureWorker {
    requests: mpsc::Sender<Request>,
}

impl CaptureWorker {
    pub fn spawn(out: mpsc::Sender<TrayMsg>, ctx: egui::Context) -> Self {
        let (requests, inbox) = mpsc::channel::<Request>();
        std::thread::spawn(move || {
            let mut grabber = ScreenGrabber::new();
            while let Ok(mut request) = inbox.recv() {
                // Only the newest of several queued presses matters.
                while let Ok(newer) = inbox.try_recv() {
                    request = newer;
                }
                serve(&mut grabber, &request, &out, &ctx);
            }
        });
        Self { requests }
    }

    pub fn request(&self, generation: u64, cursor: Option<(i32, i32)>) {
        let _ = self.requests.send(Request { generation, cursor });
    }
}

fn serve(
    grabber: &mut ScreenGrabber,
    request: &Request,
    out: &mpsc::Sender<TrayMsg>,
    ctx: &egui::Context,
) {
    let send = |msg: TrayMsg| {
        let _ = out.send(msg);
        ctx.request_repaint();
    };
    let monitors = match list_monitors() {
        Ok(m) => m,
        Err(e) => return send(TrayMsg::Toast(crate::toast::Toast::err(format!("Capture failed: {e}")))),
    };
    let total = monitors.len();
    let first = first_screen(&monitors, request.cursor);

    let order = std::iter::once(first).chain((0..total).filter(|i| *i != first));
    for index in order {
        match grabber.capture(&monitors[index]) {
            Ok(frame) => send(TrayMsg::Shot(ShotMsg {
                generation: request.generation,
                index,
                total,
                shot: Shot::of_screen(frame),
            })),
            Err(e) if index == first => {
                return send(TrayMsg::Toast(crate::toast::Toast::err(format!("Capture failed: {e}"))));
            }
            Err(e) => tracing::warn!("skipping screen {index}: {e}"),
        }
    }
}

/// The screen under the cursor, else the primary, else the first.
fn first_screen(monitors: &[MonitorInfo], cursor: Option<(i32, i32)>) -> usize {
    cursor
        .and_then(|(x, y)| monitors.iter().position(|m| m.contains(x, y)))
        .or_else(|| monitors.iter().position(|m| m.is_primary))
        .unwrap_or(0)
}

/// A screenshot is opaque, so its bytes are already premultiplied: skip
/// egui's per-pixel alpha handling.
fn opaque_color_image(image: &image::RgbaImage) -> egui::ColorImage {
    let (rgba, _) = image.as_raw().as_chunks::<4>();
    let pixels = rgba
        .iter()
        .map(|p| egui::Color32::from_rgb(p[0], p[1], p[2]))
        .collect();
    egui::ColorImage {
        size: [image.width() as usize, image.height() as usize],
        pixels,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(x: i32, is_primary: bool) -> MonitorInfo {
        MonitorInfo {
            id: 0,
            name: "Test".into(),
            x,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            is_primary,
        }
    }

    #[test]
    fn first_screen_follows_cursor_then_primary() {
        let monitors = [monitor(-1920, false), monitor(0, true)];
        assert_eq!(first_screen(&monitors, Some((-10, 5))), 0);
        assert_eq!(first_screen(&monitors, Some((10, 5))), 1);
        assert_eq!(first_screen(&monitors, Some((9000, 5))), 1);
        assert_eq!(first_screen(&monitors, None), 1);
    }

    #[test]
    fn opaque_color_image_ignores_source_alpha() {
        let mut img = image::RgbaImage::new(2, 1);
        img.put_pixel(0, 0, image::Rgba([1, 2, 3, 0]));
        img.put_pixel(1, 0, image::Rgba([4, 5, 6, 255]));
        let out = opaque_color_image(&img);
        assert_eq!(out.size, [2, 1]);
        assert_eq!(out.pixels[0], egui::Color32::from_rgb(1, 2, 3));
        assert_eq!(out.pixels[1], egui::Color32::from_rgb(4, 5, 6));
    }
}
