//! The floating desktop toast: slides in under the top edge of the active
//! screen, shows progress or an outcome, and fades away on its own.

use std::time::{Duration, Instant};

use capx_capture::MonitorInfo;
use eframe::egui;

use crate::motion::{self, Fade};
use crate::placement::{self, Reveal};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Success,
    /// Work in progress; stays until another toast replaces it.
    Busy,
    Error,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub text: String,
    pub kind: ToastKind,
    hold: Option<Duration>,
}

impl Toast {
    fn new(text: impl Into<String>, kind: ToastKind) -> Self {
        Self {
            text: text.into(),
            kind,
            hold: None,
        }
    }

    pub fn ok(text: impl Into<String>) -> Self {
        Self::new(text, ToastKind::Success)
    }

    pub fn busy(text: impl Into<String>) -> Self {
        Self::new(text, ToastKind::Busy)
    }

    pub fn err(text: impl Into<String>) -> Self {
        Self::new(text, ToastKind::Error)
    }

    /// Overrides how long the toast stays up.
    pub fn lasting(mut self, ms: u64) -> Self {
        self.hold = Some(Duration::from_millis(ms));
        self
    }

    fn hold(&self) -> Duration {
        self.hold.unwrap_or(match self.kind {
            ToastKind::Success => Duration::from_millis(1800),
            ToastKind::Error => Duration::from_millis(3200),
            // A lost job must not leave its spinner up forever.
            ToastKind::Busy => Duration::from_secs(120),
        })
    }
}

struct Live {
    toast: Toast,
    since: Instant,
    until: Instant,
    width: f32,
}

#[derive(Default)]
pub struct ToastView {
    live: Option<Live>,
    /// Shown on the first frame, once fonts exist to measure it with.
    queued: Option<Toast>,
    fade: Fade,
    reveal: Reveal,
}

const PILL_H: f32 = 34.0;
const SLIDE: f32 = 10.0;
const FONT_SIZE: f32 = 12.5;

fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("capx_floating_toast")
}

impl ToastView {
    pub fn starting_with(toast: Option<Toast>) -> Self {
        Self {
            queued: toast,
            ..Default::default()
        }
    }

    /// Shows `toast`, replacing the current one in place if there is one.
    pub fn show(&mut self, ctx: &egui::Context, toast: Toast) {
        let text_w = ctx.fonts(|f| {
            f.layout_no_wrap(
                toast.text.clone(),
                egui::FontId::proportional(FONT_SIZE),
                egui::Color32::WHITE,
            )
            .size()
            .x
        });
        let now = Instant::now();
        self.live = Some(Live {
            until: now + toast.hold(),
            since: now,
            width: (text_w + 54.0).clamp(150.0, 560.0),
            toast,
        });
        ctx.request_repaint();
    }

    pub fn ui(&mut self, ctx: &egui::Context, monitor: &MonitorInfo) {
        if let Some(toast) = self.queued.take() {
            self.show(ctx, toast);
        }
        let Some(live) = &self.live else {
            return;
        };
        let now = Instant::now();
        let open = now < live.until;
        let t = self.fade.tick(ctx, open, motion::BASE);
        if !open && !self.fade.visible() {
            self.live = None;
            // The window is gone with it; the next toast opens a new one.
            self.reveal = Reveal::default();
            ctx.send_viewport_cmd_to(viewport_id(), egui::ViewportCommand::Visible(false));
            return;
        }
        if open {
            ctx.request_repaint_after(live.until - now);
        }

        let size = [live.width, PILL_H + SLIDE];
        let target = placement::top_center_on(monitor, size, 22.0 - SLIDE);
        let (pos, _) = target.logical_guess(monitor);
        let builder = egui::ViewportBuilder::default()
            .with_position(pos)
            .with_inner_size(size)
            .with_visible(false)
            .with_decorations(false)
            .with_transparent(true)
            .with_taskbar(false)
            .with_always_on_top();

        ctx.show_viewport_immediate(viewport_id(), builder, |ui_ctx, _class| {
            placement::align_viewport(ui_ctx, target, false);
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui_ctx, |ui| {
                    ui.set_opacity(t);
                    let full = ui.max_rect();
                    let pill = egui::Rect::from_min_size(
                        egui::pos2(full.min.x, full.min.y + SLIDE * t),
                        egui::vec2(full.width(), PILL_H),
                    );
                    paint_pill(ui_ctx, &ui.painter().with_clip_rect(pill), pill, live);
                });
            self.reveal.tick_click_through(ui_ctx);
        });
    }
}

fn paint_pill(ctx: &egui::Context, painter: &egui::Painter, pill: egui::Rect, live: &Live) {
    let green = egui::Color32::from_rgb(34, 197, 94);
    let red = egui::Color32::from_rgb(248, 113, 113);
    let border = match live.toast.kind {
        ToastKind::Error => egui::Color32::from_rgb(127, 29, 29),
        _ => egui::Color32::from_rgb(51, 65, 85),
    };
    painter.rect_filled(pill, 17.0, egui::Color32::from_rgba_unmultiplied(15, 23, 42, 238));
    painter.rect_stroke(
        pill,
        17.0,
        egui::Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );

    let icon = egui::pos2(pill.left() + 21.0, pill.center().y);
    // The icon draws itself when the toast (or its replacement) arrives.
    let drawn = motion::progress_since(ctx, live.since, 0.06, 0.28).map_or(1.0, motion::ease_out);
    match live.toast.kind {
        ToastKind::Success => motion::check(painter, icon, green, drawn),
        ToastKind::Error => motion::cross(painter, icon, red, drawn),
        ToastKind::Busy => motion::spinner(
            painter,
            icon,
            5.5,
            egui::Color32::from_rgb(165, 180, 252),
            motion::loop_clock(ctx),
        ),
    }
    painter.text(
        egui::pos2(pill.left() + 38.0, pill.center().y),
        egui::Align2::LEFT_CENTER,
        &live.toast.text,
        egui::FontId::proportional(FONT_SIZE),
        egui::Color32::from_rgb(241, 245, 249),
    );
}
