use std::borrow::Cow;

use arboard::{Clipboard, ImageData};
use capx_capture::CapturedFrame;
use capx_core::{
    Annotation, AnnotationDocument, AnnotationKind, Color, EditCommand, Point, Rect, StrokeStyle,
};
use capx_render::{BeautifyConfig, ExportFormat, encode_image, render_composite};
use capx_sync::{AppConfig, MyDayClient, save_local_capture, update_capture_urls};
use eframe::egui;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Select,
    Arrow,
    Rect,
    Ellipse,
    Freehand,
    Highlight,
    Blur,
    Pixelate,
    StepCounter,
    Text,
}

pub struct CapxOverlayApp {
    frame: CapturedFrame,
    texture: Option<egui::TextureHandle>,
    config: AppConfig,
    doc: AnnotationDocument,
    active_tool: Tool,
    active_color: Color,
    stroke_width: f32,
    beautify: BeautifyConfig,

    // Selection state in logical coordinates
    selection: Option<Rect>,
    selecting_anchor: Option<Point>,

    // Drawing state in logical coordinates
    drawing_start: Option<Point>,
    freehand_points: Vec<Point>,
    selected_annotation_idx: Option<usize>,
    drag_last_pos: Option<Point>,

    // Project switcher UI
    show_project_popup: bool,
    new_project_name: String,
    // Text tool inline input
    pending_text_pos: Option<Point>,
    pending_text_buf: String,
    status_message: Option<String>,
}

impl CapxOverlayApp {
    pub fn new(frame: CapturedFrame, config: AppConfig) -> Self {
        Self {
            frame,
            texture: None,
            config,
            doc: AnnotationDocument::new(),
            active_tool: Tool::Arrow,
            active_color: Color::RED,
            stroke_width: 3.0,
            beautify: BeautifyConfig::default(),
            selection: None,
            selecting_anchor: None,
            drawing_start: None,
            freehand_points: Vec::new(),
            selected_annotation_idx: None,
            drag_last_pos: None,
            show_project_popup: false,
            new_project_name: String::new(),
            pending_text_pos: None,
            pending_text_buf: String::new(),
            status_message: None,
        }
    }

    fn ensure_texture(&mut self, ctx: &egui::Context) -> &egui::TextureHandle {
        self.texture.get_or_insert_with(|| {
            let size = [self.frame.image.width() as usize, self.frame.image.height() as usize];
            let color_image =
                egui::ColorImage::from_rgba_unmultiplied(size, self.frame.image.as_raw());
            ctx.load_texture("captured_screen", color_image, egui::TextureOptions::NEAREST)
        })
    }

    fn render_selected_region(&self, scale: f32) -> anyhow::Result<image::RgbaImage> {
        let sel = self.selection.unwrap_or_else(|| {
            Rect::new(
                0.0,
                0.0,
                self.frame.image.width() as f32 / scale,
                self.frame.image.height() as f32 / scale,
            )
        });

        let phys_rect = sel.to_physical(scale);
        let cropped = self.frame.crop(phys_rect);

        let scaled_annotations: Vec<Annotation> = self
            .doc
            .items()
            .iter()
            .map(|a| scale_annotation(a, scale))
            .collect();

        let offset = Point::new(phys_rect.x, phys_rect.y);
        let rendered = render_composite(&cropped, &scaled_annotations, offset, &self.beautify)?;
        Ok(rendered)
    }

    fn copy_to_clipboard(&mut self, scale: f32) {
        match self.render_selected_region(scale) {
            Ok(img) => {
                let (w, h) = img.dimensions();
                if let Ok(mut cb) = Clipboard::new() {
                    let data = ImageData {
                        width: w as usize,
                        height: h as usize,
                        bytes: Cow::Owned(img.into_raw()),
                    };
                    if cb.set_image(data).is_ok() {
                        self.status_message = Some("Copied image to clipboard!".to_string());
                    }
                }
            }
            Err(e) => self.status_message = Some(format!("Copy failed: {e}")),
        }
    }

    fn save_local(&mut self, scale: f32) {
        match self
            .render_selected_region(scale)
            .and_then(|img| Ok((img.width(), img.height(), encode_image(&img, ExportFormat::Png)?)))
        {
            Ok((w, h, bytes)) => match save_local_capture(&self.config, &bytes, "png", w, h, None) {
                Ok(rec) => {
                    let _ = self.config.save(&AppConfig::default_config_path());
                    self.status_message =
                        Some(format!("Saved to {}", rec.local_path.display()));
                }
                Err(e) => self.status_message = Some(format!("Save failed: {e}")),
            },
            Err(e) => self.status_message = Some(format!("Render failed: {e}")),
        }
    }

    fn upload_to_myday(&mut self, scale: f32) {
        let Some(token) = self.config.api_token.clone() else {
            self.status_message =
                Some("Set API token first: capx config set-token <TOKEN>".to_string());
            return;
        };
        match self.render_selected_region(scale).and_then(|img| {
            Ok((
                img.width(),
                img.height(),
                encode_image(&img, ExportFormat::Webp)?,
            ))
        }) {
            Ok((w, h, bytes)) => match save_local_capture(&self.config, &bytes, "webp", w, h, None)
            {
                Ok(rec) => match MyDayClient::new(&self.config.server_url, token)
                    .and_then(|c| c.upload_screenshot(&rec, &bytes, "image/webp"))
                {
                    Ok(uploaded) => {
                        let _ = update_capture_urls(
                            &self.config.save_root,
                            rec.id,
                            &uploaded.id,
                            &uploaded.share_url,
                            &uploaded.raw_url,
                        );
                        if let Ok(mut cb) = Clipboard::new() {
                            let _ = cb.set_text(uploaded.share_url.clone());
                        }
                        self.status_message =
                            Some(format!("Uploaded & copied: {}", uploaded.share_url));
                    }
                    Err(e) => self.status_message = Some(format!("Upload failed: {e}")),
                },
                Err(e) => self.status_message = Some(format!("Local save failed: {e}")),
            },
            Err(e) => self.status_message = Some(format!("Render failed: {e}")),
        }
    }
}

impl eframe::App for CapxOverlayApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let scale = ctx.pixels_per_point();

        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        // Keyboard shortcuts
        ctx.input(|i| {
            if i.modifiers.ctrl && i.key_pressed(egui::Key::Z) {
                self.doc.undo();
            }
            if i.modifiers.ctrl && i.key_pressed(egui::Key::Y) {
                self.doc.redo();
            }
        });

        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::C)) {
            self.copy_to_clipboard(scale);
        }
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::S)) {
            self.save_local(scale);
        }
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::U)) {
            self.upload_to_myday(scale);
        }

        let tex_id = self.ensure_texture(ctx).id();

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let screen_rect = ui.max_rect();
                let painter = ui.painter();

                // 1. Background captured screen
                painter.image(
                    tex_id,
                    screen_rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );

                // 2. Dim overlay outside selection
                if let Some(sel) = self.selection {
                    let dim = egui::Color32::from_black_alpha(135);
                    let r = egui::Rect::from_min_size(
                        egui::pos2(sel.x, sel.y),
                        egui::vec2(sel.width, sel.height),
                    );
                    painter.rect_filled(
                        egui::Rect::from_min_max(screen_rect.min, egui::pos2(screen_rect.max.x, r.min.y)),
                        0.0,
                        dim,
                    );
                    painter.rect_filled(
                        egui::Rect::from_min_max(egui::pos2(screen_rect.min.x, r.max.y), screen_rect.max),
                        0.0,
                        dim,
                    );
                    painter.rect_filled(
                        egui::Rect::from_min_max(egui::pos2(screen_rect.min.x, r.min.y), egui::pos2(r.min.x, r.max.y)),
                        0.0,
                        dim,
                    );
                    painter.rect_filled(
                        egui::Rect::from_min_max(egui::pos2(r.max.x, r.min.y), egui::pos2(screen_rect.max.x, r.max.y)),
                        0.0,
                        dim,
                    );
                    painter.rect_stroke(
                        r,
                        0.0,
                        egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(59, 130, 246)),
                        egui::StrokeKind::Outside,
                    );
                } else {
                    painter.rect_filled(screen_rect, 0.0, egui::Color32::from_black_alpha(100));
                }

                // 3. Draw committed vector annotations
                for (idx, ann) in self.doc.items().iter().enumerate() {
                    draw_egui_annotation(painter, ann, self.selected_annotation_idx == Some(idx));
                }

                // 4. Pointer interaction (selection or annotation)
                let response = ui.interact(screen_rect, ui.id(), egui::Sense::click_and_drag());
                if let Some(pos) = response.interact_pointer_pos() {
                    let p = Point::new(pos.x, pos.y);
                    if self.selection.is_none() || self.selecting_anchor.is_some() {
                        if response.drag_started() {
                            self.selecting_anchor = Some(p);
                            self.selection = Some(Rect::from_points(p, p));
                        } else if response.dragged()
                            && let Some(anchor) = self.selecting_anchor
                        {
                            self.selection = Some(Rect::from_points(anchor, p));
                        } else if response.drag_stopped() {
                            self.selecting_anchor = None;
                        }
                    } else {
                        self.handle_annotation_pointer(&response, p);
                    }
                }

                // 5. Pixel & HEX color HUD near cursor
                if let Some(hover) = ctx.pointer_hover_pos() {
                    let px = (hover.x * scale) as u32;
                    let py = (hover.y * scale) as u32;
                    if let Some(col) = self.frame.sample_pixel(px, py) {
                        let hex = col.to_hex();
                        let label_pos = egui::pos2(
                            (hover.x + 16.0).min(screen_rect.max.x - 130.0),
                            (hover.y + 16.0).min(screen_rect.max.y - 36.0),
                        );
                        painter.rect_filled(
                            egui::Rect::from_min_size(label_pos, egui::vec2(120.0, 24.0)),
                            4.0,
                            egui::Color32::from_black_alpha(200),
                        );
                        painter.text(
                            label_pos + egui::vec2(8.0, 5.0),
                            egui::Align2::LEFT_TOP,
                            format!("{px},{py} {hex}"),
                            egui::FontId::monospace(11.0),
                            egui::Color32::WHITE,
                        );
                    }
                }
            });

        // 6. Floating Toolbar & Project Switcher
        if self.selection.is_some() && self.selecting_anchor.is_none() {
            egui::Window::new("CapX Toolbar")
                .title_bar(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -24.0))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        for (tool, label) in [
                            (Tool::Select, "Select"),
                            (Tool::Arrow, "Arrow"),
                            (Tool::Rect, "Rect"),
                            (Tool::Ellipse, "Ellipse"),
                            (Tool::Freehand, "Pen"),
                            (Tool::Highlight, "Hi"),
                            (Tool::Blur, "Blur"),
                            (Tool::Pixelate, "Pixel"),
                            (Tool::StepCounter, "123"),
                            (Tool::Text, "Text"),
                        ] {
                            if ui.selectable_label(self.active_tool == tool, label).clicked() {
                                self.active_tool = tool;
                            }
                        }

                        ui.separator();
                        if ui.button("Undo").clicked() {
                            self.doc.undo();
                        }
                        if ui.button("Redo").clicked() {
                            self.doc.redo();
                        }
                        ui.checkbox(&mut self.beautify.enabled, "Beautify");

                        ui.separator();
                        let proj_label = format!("Project: {}", self.config.registry.active().name);
                        if ui.button(proj_label).clicked() {
                            self.show_project_popup = !self.show_project_popup;
                        }

                        ui.separator();
                        if ui.button("Copy").clicked() {
                            self.copy_to_clipboard(scale);
                        }
                        if ui.button("Save").clicked() {
                            self.save_local(scale);
                        }
                        if ui.button("Upload (myday.io.vn)").clicked() {
                            self.upload_to_myday(scale);
                        }
                    });
                    if let Some(msg) = &self.status_message {
                        ui.label(msg);
                    }
                });
        }

        if self.show_project_popup {
            egui::Window::new("Select or Create Project")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    let slugs: Vec<(String, String)> = self
                        .config
                        .registry
                        .projects
                        .iter()
                        .map(|p| (p.slug.clone(), p.name.clone()))
                        .collect();
                    for (slug, name) in slugs {
                        let is_active = self.config.registry.active_slug == slug;
                        if ui.selectable_label(is_active, &name).clicked() {
                            self.config.registry.set_active(&slug);
                            let _ = self.config.save(&AppConfig::default_config_path());
                            self.show_project_popup = false;
                        }
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.text_edit_singleline(&mut self.new_project_name);
                        if ui.button("+ Create").clicked() && !self.new_project_name.trim().is_empty()
                        {
                            let name = self.new_project_name.trim().to_string();
                            self.config.registry.add_or_select_local(&name);
                            let _ = self.config.save(&AppConfig::default_config_path());
                            self.new_project_name.clear();
                            self.show_project_popup = false;
                        }
                    });
                });
        }

        if let Some(pos) = self.pending_text_pos {
            egui::Window::new("Add Text")
                .title_bar(false)
                .resizable(false)
                .fixed_pos(egui::pos2(pos.x, pos.y))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        let resp = ui.text_edit_singleline(&mut self.pending_text_buf);
                        resp.request_focus();
                        let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if (ui.button("OK").clicked() || enter_pressed)
                            && !self.pending_text_buf.trim().is_empty()
                        {
                            let content = std::mem::take(&mut self.pending_text_buf);
                            self.doc.apply(EditCommand::Add(Annotation::new(
                                AnnotationKind::Text {
                                    position: pos,
                                    content,
                                    font_size: 20.0,
                                },
                                StrokeStyle {
                                    color: self.active_color,
                                    width: self.stroke_width,
                                },
                            )));
                            self.pending_text_pos = None;
                        }
                        if ui.button("Cancel").clicked() {
                            self.pending_text_buf.clear();
                            self.pending_text_pos = None;
                        }
                    });
                });
        }
    }
}

impl CapxOverlayApp {
    fn handle_annotation_pointer(&mut self, response: &egui::Response, p: Point) {
        let style = StrokeStyle {
            color: self.active_color,
            width: self.stroke_width,
        };

        if self.active_tool == Tool::Select {
            if response.drag_started() {
                self.selected_annotation_idx = self
                    .doc
                    .items()
                    .iter()
                    .rposition(|a| a.hit_test(p, 8.0));
                self.drag_last_pos = Some(p);
            } else if response.dragged()
                && let (Some(idx), Some(last)) = (self.selected_annotation_idx, self.drag_last_pos)
                && let Some(item) = self.doc.items().get(idx)
            {
                let dx = p.x - last.x;
                let dy = p.y - last.y;
                self.doc.apply(EditCommand::Move {
                    id: item.id,
                    dx,
                    dy,
                });
                self.drag_last_pos = Some(p);
            } else if response.drag_stopped() {
                self.drag_last_pos = None;
            }
            return;
        }

        if self.active_tool == Tool::StepCounter && response.clicked() {
            let num = self.doc.next_step_number();
            self.doc.apply(EditCommand::Add(Annotation::new(
                AnnotationKind::StepCounter {
                    center: p,
                    number: num,
                    radius: 14.0,
                },
                style,
            )));
            return;
        }

        if self.active_tool == Tool::Text && response.clicked() {
            self.pending_text_pos = Some(p);
            self.pending_text_buf.clear();
            return;
        }

        if response.drag_started() {
            self.drawing_start = Some(p);
            if self.active_tool == Tool::Freehand {
                self.freehand_points = vec![p];
            }
        } else if response.dragged() && self.active_tool == Tool::Freehand {
            self.freehand_points.push(p);
        } else if response.drag_stopped()
            && let Some(start) = self.drawing_start.take()
        {
            let rect = Rect::from_points(start, p);
            let kind = match self.active_tool {
                Tool::Arrow => Some(AnnotationKind::Arrow { start, end: p }),
                Tool::Rect => Some(AnnotationKind::Rect { rect, filled: false }),
                Tool::Ellipse => Some(AnnotationKind::Ellipse { rect, filled: false }),
                Tool::Highlight => Some(AnnotationKind::Highlight { rect }),
                Tool::Blur => Some(AnnotationKind::Blur { rect, radius: 10 }),
                Tool::Pixelate => Some(AnnotationKind::Pixelate {
                    rect,
                    block_size: 10,
                }),
                Tool::Freehand => Some(AnnotationKind::Freehand {
                    points: std::mem::take(&mut self.freehand_points),
                }),
                Tool::Select | Tool::StepCounter | Tool::Text => None,
            };
            if let Some(k) = kind {
                self.doc.apply(EditCommand::Add(Annotation::new(k, style)));
            }
        }
    }
}

fn scale_annotation(ann: &Annotation, s: f32) -> Annotation {
    let mut out = ann.clone();
    out.style.width *= s;
    match &mut out.kind {
        AnnotationKind::Arrow { start, end } | AnnotationKind::Line { start, end } => {
            *start = start.to_physical(s);
            *end = end.to_physical(s);
        }
        AnnotationKind::Rect { rect, .. }
        | AnnotationKind::Ellipse { rect, .. }
        | AnnotationKind::Highlight { rect }
        | AnnotationKind::Blur { rect, .. }
        | AnnotationKind::Pixelate { rect, .. } => {
            *rect = rect.to_physical(s);
        }
        AnnotationKind::Freehand { points } => {
            for pt in points {
                *pt = pt.to_physical(s);
            }
        }
        AnnotationKind::StepCounter { center, radius, .. } => {
            *center = center.to_physical(s);
            *radius *= s;
        }
        AnnotationKind::Text {
            position,
            font_size,
            ..
        } => {
            *position = position.to_physical(s);
            *font_size *= s;
        }
    }
    out
}

fn draw_egui_annotation(painter: &egui::Painter, ann: &Annotation, is_selected: bool) {
    let c = egui::Color32::from_rgba_unmultiplied(
        ann.style.color.r,
        ann.style.color.g,
        ann.style.color.b,
        ann.style.color.a,
    );
    let stroke = egui::Stroke::new(ann.style.width, c);

    match &ann.kind {
        AnnotationKind::Line { start, end } | AnnotationKind::Arrow { start, end } => {
            painter.line_segment([egui::pos2(start.x, start.y), egui::pos2(end.x, end.y)], stroke);
        }
        AnnotationKind::Rect { rect, .. } => {
            let r = egui::Rect::from_min_size(
                egui::pos2(rect.x, rect.y),
                egui::vec2(rect.width, rect.height),
            );
            painter.rect_stroke(r, 0.0, stroke, egui::StrokeKind::Middle);
        }
        AnnotationKind::Ellipse { rect, .. } => {
            let center = egui::pos2(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
            painter.circle_stroke(center, rect.width.min(rect.height) * 0.5, stroke);
        }
        AnnotationKind::Highlight { rect } => {
            let r = egui::Rect::from_min_size(
                egui::pos2(rect.x, rect.y),
                egui::vec2(rect.width, rect.height),
            );
            painter.rect_filled(
                r,
                0.0,
                egui::Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 80),
            );
        }
        AnnotationKind::Blur { rect, .. } | AnnotationKind::Pixelate { rect, .. } => {
            let r = egui::Rect::from_min_size(
                egui::pos2(rect.x, rect.y),
                egui::vec2(rect.width, rect.height),
            );
            painter.rect_filled(r, 2.0, egui::Color32::from_black_alpha(110));
        }
        AnnotationKind::Freehand { points } => {
            let pts: Vec<egui::Pos2> = points.iter().map(|p| egui::pos2(p.x, p.y)).collect();
            painter.add(egui::Shape::line(pts, stroke));
        }
        AnnotationKind::StepCounter {
            center,
            number,
            radius,
        } => {
            let pos = egui::pos2(center.x, center.y);
            painter.circle_filled(pos, *radius, c);
            painter.text(
                pos,
                egui::Align2::CENTER_CENTER,
                number.to_string(),
                egui::FontId::proportional(14.0),
                egui::Color32::WHITE,
            );
        }
        AnnotationKind::Text {
            position,
            content,
            font_size,
        } => {
            painter.text(
                egui::pos2(position.x, position.y),
                egui::Align2::LEFT_TOP,
                content,
                egui::FontId::proportional(*font_size),
                c,
            );
        }
    }

    if is_selected {
        let b = ann.bounding_box();
        let r = egui::Rect::from_min_size(
            egui::pos2(b.x - 4.0, b.y - 4.0),
            egui::vec2(b.width + 8.0, b.height + 8.0),
        );
        painter.rect_stroke(
            r,
            2.0,
            egui::Stroke::new(1.0_f32, egui::Color32::LIGHT_BLUE),
            egui::StrokeKind::Outside,
        );
    }
}
