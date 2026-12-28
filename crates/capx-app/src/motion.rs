//! Shared motion vocabulary for every CapX window.
//!
//! Everything here repaints only while something is actually moving, so an
//! idle window still costs nothing.

use std::time::Duration;

use eframe::egui;

/// Hover and press feedback.
pub const FAST: f32 = 0.10;
/// Popovers, toolbars, toasts.
pub const BASE: f32 = 0.16;
/// Whole-screen transitions.
pub const SLOW: f32 = 0.24;

pub fn ease_out(t: f32) -> f32 {
    egui::emath::easing::cubic_out(t.clamp(0.0, 1.0))
}

/// Overshoots slightly before settling; for things that pop into place.
pub fn spring(t: f32) -> f32 {
    egui::emath::easing::back_out(t.clamp(0.0, 1.0))
}

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub fn mix(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    a.lerp_to_gamma(b, t.clamp(0.0, 1.0))
}

/// Progress between "closed" (0) and "open" (1), advanced once per frame.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Fade(f32);

impl Fade {
    pub fn at(open: bool) -> Self {
        Self(if open { 1.0 } else { 0.0 })
    }

    pub fn snap(&mut self, open: bool) {
        *self = Self::at(open);
    }

    /// Steps toward `open` and returns the eased progress.
    pub fn tick(&mut self, ctx: &egui::Context, open: bool, secs: f32) -> f32 {
        let target = if open { 1.0 } else { 0.0 };
        if self.0 != target {
            let step = ctx.input(|i| i.stable_dt).min(0.05) / secs.max(0.001);
            self.0 = if open {
                (self.0 + step).min(1.0)
            } else {
                (self.0 - step).max(0.0)
            };
            if self.0 != target {
                ctx.request_repaint();
            }
        }
        ease_out(self.0)
    }

    /// Progress before easing, for callers that apply their own curve.
    pub fn linear(&self) -> f32 {
        self.0
    }

    /// False once fully closed, i.e. nothing is left to draw.
    pub fn visible(&self) -> bool {
        self.0 > 0.0
    }
}

/// Eased 0..1 progress of something that started `delay` seconds after
/// `born` and takes `secs`; `None` once it has finished.
pub fn progress_since(
    ctx: &egui::Context,
    born: std::time::Instant,
    delay: f32,
    secs: f32,
) -> Option<f32> {
    let t = (born.elapsed().as_secs_f32() - delay) / secs.max(0.001);
    if t >= 1.0 {
        return None;
    }
    ctx.request_repaint();
    Some(t.max(0.0))
}

/// Animated 0..1 for a widget state such as "hovered" or "active".
pub fn state_t(ctx: &egui::Context, id: egui::Id, on: bool) -> f32 {
    ctx.animate_bool_with_time(id, on, FAST)
}

/// A frameless popover whose frame and contents fade with `t`. Position it
/// with `fixed_pos`/`anchor`, then call `ui.set_opacity(t)` first thing inside.
pub fn popover(title: &str, frame: egui::Frame, t: f32, interactive: bool) -> egui::Window<'_> {
    egui::Window::new(title)
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .fade_in(false)
        .fade_out(false)
        .interactable(interactive)
        .frame(frame.multiply_with_opacity(t))
}

/// Keeps the current viewport animating at ~30 fps and returns the clock to
/// drive a looping animation with.
pub fn loop_clock(ctx: &egui::Context) -> f64 {
    ctx.request_repaint_after(Duration::from_millis(33));
    ctx.input(|i| i.time)
}

/// A rotating arc. Get `time` from [`loop_clock`].
pub fn spinner(painter: &egui::Painter, c: egui::Pos2, radius: f32, color: egui::Color32, time: f64) {
    let start = (time * 5.5) as f32;
    let sweep = std::f32::consts::TAU * 0.68;
    let points: Vec<egui::Pos2> = (0..=18)
        .map(|i| {
            let a = start + sweep * i as f32 / 18.0;
            c + radius * egui::vec2(a.cos(), a.sin())
        })
        .collect();
    painter.add(egui::Shape::line(points, egui::Stroke::new(1.8_f32, color)));
}

/// A check mark that draws itself as `t` goes 0..1.
pub fn check(painter: &egui::Painter, c: egui::Pos2, color: egui::Color32, t: f32) {
    let stroke = egui::Stroke::new(2.0_f32, color);
    let (a, b, d) = (
        c + egui::vec2(-5.0, 0.0),
        c + egui::vec2(-1.5, 3.5),
        c + egui::vec2(5.0, -4.0),
    );
    let first = (t / 0.4).clamp(0.0, 1.0);
    let second = ((t - 0.4) / 0.6).clamp(0.0, 1.0);
    if first > 0.0 {
        painter.line_segment([a, a + (b - a) * first], stroke);
    }
    if second > 0.0 {
        painter.line_segment([b, b + (d - b) * second], stroke);
    }
}

/// A cross that grows from its centre as `t` goes 0..1.
pub fn cross(painter: &egui::Painter, c: egui::Pos2, color: egui::Color32, t: f32) {
    let stroke = egui::Stroke::new(2.0_f32, color);
    let r = 4.0 * spring(t).max(0.0);
    painter.line_segment([c + egui::vec2(-r, -r), c + egui::vec2(r, r)], stroke);
    painter.line_segment([c + egui::vec2(r, -r), c + egui::vec2(-r, r)], stroke);
}

/// A text button with animated hover, press and selection feedback. Sized
/// like `egui::Button`, so swapping one for the other keeps layouts intact.
pub struct Btn<'a> {
    text: &'a str,
    fill: egui::Color32,
    active_fill: egui::Color32,
    fg: egui::Color32,
    size: f32,
    min_size: egui::Vec2,
    active: bool,
    busy: bool,
}

const SLATE: egui::Color32 = egui::Color32::from_rgb(30, 41, 59);
const BLUE: egui::Color32 = egui::Color32::from_rgb(37, 99, 235);

impl<'a> Btn<'a> {
    pub fn new(text: &'a str) -> Self {
        Self {
            text,
            fill: SLATE,
            active_fill: BLUE,
            fg: egui::Color32::from_rgb(226, 232, 240),
            size: 12.5,
            min_size: egui::Vec2::ZERO,
            active: false,
            busy: false,
        }
    }

    pub fn fill(mut self, fill: egui::Color32) -> Self {
        self.fill = fill;
        self
    }

    pub fn fg(mut self, fg: egui::Color32) -> Self {
        self.fg = fg;
        self
    }

    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    pub fn min_size(mut self, min_size: egui::Vec2) -> Self {
        self.min_size = min_size;
        self
    }

    /// Shown in the selected colour.
    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    /// Replaces the label with a spinner and ignores clicks.
    pub fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    pub fn show(self, ui: &mut egui::Ui) -> egui::Response {
        let font = egui::FontId::proportional(self.size);
        let galley = ui.painter().layout_no_wrap(self.text.to_owned(), font, self.fg);
        let padding = ui.spacing().button_padding;
        let mut desired = galley.size() + 2.0 * padding;
        desired.y = desired.y.max(ui.spacing().interact_size.y);
        let desired = desired.max(self.min_size);

        let clickable = !self.busy;
        let sense = if clickable { egui::Sense::click() } else { egui::Sense::hover() };
        let (rect, resp) = ui.allocate_exact_size(desired, sense);
        if !ui.is_rect_visible(rect) {
            return resp;
        }

        let ctx = ui.ctx();
        let hover = state_t(ctx, resp.id.with("hover"), clickable && resp.hovered());
        let press = state_t(ctx, resp.id.with("press"), resp.is_pointer_button_down_on());
        let active = state_t(ctx, resp.id.with("active"), self.active);

        let base = mix(self.fill, self.active_fill, active);
        let lit = if base.a() == 0 {
            egui::Color32::from_white_alpha(22)
        } else {
            mix(base, egui::Color32::WHITE, 0.14)
        };
        let painter = ui.painter();
        let body = rect.shrink(press);
        painter.rect_filled(body, 6.0, mix(base, lit, hover));
        if self.busy {
            spinner(painter, body.center(), 5.5, self.fg, loop_clock(ctx));
        } else {
            let fg = mix(self.fg, egui::Color32::WHITE, active.max(hover * 0.5));
            let pos = body.center() - galley.size() * 0.5;
            painter.galley_with_override_text_color(pos, galley, fg);
        }
        resp
    }
}
