use std::time::{Duration, Instant};

use arboard::Clipboard;
use capx_capture::{MonitorInfo, RecordedSession, RegionRecorder};
use capx_core::Rect;
use capx_render::video::{apply_click_ripples, encode_gif, encode_mp4};
use capx_sync::{AppConfig, MyDayClient, save_local_capture, update_capture_urls};
use eframe::egui;

use crate::motion::{self, Btn, Fade};
use crate::placement::{NativeRect, Placement, Reveal, align_viewport};
use crate::toast::Toast;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoFormat {
    Gif,
    Mp4,
}

pub struct ActiveRecording {
    pub recorder: RegionRecorder,
    /// Recorded region in OS-native desktop units (absolute).
    pub region_native: Rect,
    /// Monitor the region lives on.
    pub monitor: MonitorInfo,
    pub pill_placement: Option<Placement>,
    pub project_slug: String,
    pub project_name: String,
    pub remote_project_id: Option<String>,
    pub expires_in_hours: Option<u32>,
    pub motion: RecordingMotion,
}

/// Animation state of the recording pill and border.
#[derive(Default)]
pub struct RecordingMotion {
    intro: Fade,
    paused: Fade,
    border_reveal: Reveal,
    pill_reveal: Reveal,
}

pub enum RecordingControlAction {
    Continue,
    Cancelled,
    StopRequested,
}

impl ActiveRecording {
    pub fn show(&mut self, ctx: &egui::Context) -> RecordingControlAction {
        let mut action = RecordingControlAction::Continue;
        // Fast enough for the dot to breathe, slow enough to stay out of the
        // recorder's way.
        ctx.request_repaint_after(Duration::from_millis(66));

        let k = self.monitor.native_per_point();
        let mon = self.monitor.native_rect();
        let reg = self.region_native;

        // 1. Click-through recording border placed 3pt OUTSIDE the captured rect,
        //    on the monitor being recorded (native coords, mixed-DPI safe).
        let border_id = egui::ViewportId::from_hash_of("capx_rec_border");
        let b_pad = 3.0_f32 * k;
        let border_target = NativeRect::new(
            (reg.x - b_pad).max(mon.x),
            (reg.y - b_pad).max(mon.y),
            (reg.width + b_pad * 2.0).max(20.0 * k),
            (reg.height + b_pad * 2.0).max(20.0 * k),
        );
        let (b_pos, b_size) = border_target.logical_guess(&self.monitor);
        let border_builder = egui::ViewportBuilder::default()
            .with_position(b_pos)
            .with_inner_size(b_size)
            .with_visible(false)
            .with_decorations(false)
            .with_transparent(true)
            .with_taskbar(false)
            .with_always_on_top();

        let paused = self.recorder.is_paused();
        let intro = self.motion.intro.tick(ctx, true, motion::SLOW);
        let paused_t = self.motion.paused.tick(ctx, paused, motion::BASE);
        let red = egui::Color32::from_rgb(239, 68, 68);
        let amber = egui::Color32::from_rgb(250, 204, 21);
        let state_col = motion::mix(red, amber, paused_t);
        ctx.show_viewport_immediate(border_id, border_builder, |ui_ctx, _class| {
            align_viewport(ui_ctx, border_target, true);
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui_ctx, |ui| {
                    ui.set_opacity(intro);
                    // The border closes in on the region as recording starts.
                    let r = ui.max_rect().shrink(1.0).expand(4.0 * (1.0 - intro));
                    ui.painter().rect_stroke(
                        r,
                        2.0,
                        egui::Stroke::new(2.0_f32, state_col),
                        egui::StrokeKind::Inside,
                    );
                });
            self.motion.border_reveal.tick_click_through(ui_ctx);
        });

        // 2. Floating Recording Pill (outside the capture region when possible)
        let pill_id = egui::ViewportId::from_hash_of("capx_rec_pill");
        let pill_w = 276.0_f32;
        let pill_h = 38.0_f32;
        let (pw, ph) = (pill_w * k, pill_h * k);
        let gap = 10.0 * k;
        let edge = 8.0 * k;
        let px = (reg.x + (reg.width - pw) * 0.5)
            .clamp(mon.x + edge, (mon.right() - pw - edge).max(mon.x + edge));
        let py = if reg.y - ph - gap >= mon.y + edge {
            reg.y - ph - gap
        } else if reg.bottom() + ph + gap <= mon.bottom() {
            reg.bottom() + gap
        } else {
            mon.y + 16.0 * k
        };
        let pill_target = NativeRect::new(px, py, pw, ph);
        let (pill_pos, _) = pill_target.logical_guess(&self.monitor);
        let pill_placement = self
            .pill_placement
            .get_or_insert_with(|| Placement::new(pill_target, false));

        let pill_builder = egui::ViewportBuilder::default()
            .with_position(pill_pos)
            .with_inner_size([pill_w, pill_h])
            .with_visible(false)
            .with_decorations(false)
            .with_transparent(true)
            .with_taskbar(false)
            .with_always_on_top();

        let elapsed_s = self.recorder.elapsed_ms() / 1000;
        let timer_txt = format!("{:02}:{:02}", elapsed_s / 60, elapsed_s % 60);

        let mut do_stop = false;
        let mut do_cancel = false;
        let mut do_toggle_pause = false;

        ctx.show_viewport_immediate(pill_id, pill_builder, |ui_ctx, _class| {
            pill_placement.tick(ui_ctx);
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgba_unmultiplied(15, 23, 42, 244))
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            egui::Color32::from_rgb(51, 65, 85),
                        ))
                        .corner_radius(19.0)
                        .inner_margin(egui::Margin::symmetric(12, 6))
                        .multiply_with_opacity(intro),
                )
                .show(ui_ctx, |ui| {
                    ui.set_opacity(intro);
                    ui.horizontal_centered(|ui| {
                        let (dot_rect, drag_resp) = ui.allocate_exact_size(
                            egui::vec2(12.0, 12.0),
                            egui::Sense::click_and_drag(),
                        );
                        if drag_resp.drag_started() {
                            ui_ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                        }
                        // Breathes once a second while recording, holds
                        // steady amber while paused.
                        let phase = self.recorder.elapsed_ms() as f32 / 1000.0 * std::f32::consts::TAU;
                        let breath = (0.5 + 0.5 * phase.cos()) * (1.0 - paused_t);
                        let dot = dot_rect.center();
                        ui.painter().circle_filled(
                            dot,
                            4.5 + 3.5 * (1.0 - breath) * (1.0 - paused_t),
                            state_col.gamma_multiply(0.28 * breath),
                        );
                        ui.painter().circle_filled(
                            dot,
                            4.5,
                            motion::mix(egui::Color32::from_rgb(153, 27, 27), state_col, breath.max(paused_t)),
                        );

                        ui.label(
                            egui::RichText::new(&timer_txt)
                                .monospace()
                                .strong()
                                .size(13.0)
                                .color(egui::Color32::WHITE),
                        );

                        ui.add_space(6.0);
                        let pause_lbl = if paused { "Resume" } else { "Pause" };
                        // A fixed width keeps Stop from jumping when the label swaps.
                        if Btn::new(pause_lbl)
                            .size(11.5)
                            .fg(egui::Color32::WHITE)
                            .min_size(egui::vec2(54.0, 0.0))
                            .show(ui)
                            .clicked()
                        {
                            do_toggle_pause = true;
                        }

                        if Btn::new("Stop")
                            .size(11.5)
                            .fg(egui::Color32::WHITE)
                            .fill(egui::Color32::from_rgb(220, 38, 38))
                            .show(ui)
                            .clicked()
                        {
                            do_stop = true;
                        }

                        if Btn::new("X")
                            .size(11.0)
                            .fg(egui::Color32::from_rgb(148, 163, 184))
                            .fill(egui::Color32::TRANSPARENT)
                            .show(ui)
                            .on_hover_text("Discard recording")
                            .clicked()
                        {
                            do_cancel = true;
                        }
                    });
                });
            self.motion.pill_reveal.tick(ui_ctx);
        });

        if do_toggle_pause {
            self.recorder.set_paused(!paused);
        }
        if do_cancel {
            ctx.send_viewport_cmd_to(border_id, egui::ViewportCommand::Visible(false));
            ctx.send_viewport_cmd_to(pill_id, egui::ViewportCommand::Visible(false));
            action = RecordingControlAction::Cancelled;
        } else if do_stop {
            ctx.send_viewport_cmd_to(border_id, egui::ViewportCommand::Visible(false));
            ctx.send_viewport_cmd_to(pill_id, egui::ViewportCommand::Visible(false));
            action = RecordingControlAction::StopRequested;
        }

        action
    }
}

pub enum PreviewOutcome {
    Continue,
    Close,
    /// Close now and export in the background.
    Export { upload: bool },
}

/// What a background export ends with: the toast to show, or the preview to
/// reopen alongside the reason it failed.
pub type ExportResult = Result<Toast, (Box<RecordingPreviewState>, String)>;

pub struct RecordingPreviewState {
    pub session: RecordedSession,
    pub trim_start_s: f32,
    pub trim_end_s: f32,
    pub format: VideoFormat,
    pub speed: f32,
    pub show_ripples: bool,
    pub playing: bool,
    pub play_idx: usize,
    pub last_frame_at: Instant,
    pub texture: Option<egui::TextureHandle>,
    /// The shown frame changed and `texture` must be refilled.
    frame_dirty: bool,
    pub status_msg: Option<String>,
    intro: Fade,
    reveal: Reveal,
    pub project_slug: String,
    pub project_name: String,
    pub remote_project_id: Option<String>,
    pub expires_in_hours: Option<u32>,
}

impl std::fmt::Debug for RecordingPreviewState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordingPreviewState").finish_non_exhaustive()
    }
}

impl RecordingPreviewState {
    pub fn new(
        session: RecordedSession,
        project_slug: String,
        project_name: String,
        remote_project_id: Option<String>,
        expires_in_hours: Option<u32>,
        _save_root: std::path::PathBuf,
    ) -> Self {
        let dur_s = (session.duration_ms as f32 / 1000.0).max(0.1);
        Self {
            session,
            trim_start_s: 0.0,
            trim_end_s: dur_s,
            format: VideoFormat::Gif,
            speed: 1.0,
            show_ripples: true,
            playing: true,
            play_idx: 0,
            last_frame_at: Instant::now(),
            texture: None,
            frame_dirty: true,
            status_msg: None,
            intro: Fade::default(),
            reveal: Reveal::default(),
            project_slug,
            project_name,
            remote_project_id,
            expires_in_hours,
        }
    }

    /// Hands the recording to a background export. The preview closes at
    /// once; should the export fail, the job gives the preview back so no
    /// recording is ever lost to a failed encode or upload.
    pub fn into_export_job(
        mut self,
        upload: bool,
    ) -> (Toast, impl FnOnce() -> ExportResult + Send + 'static) {
        self.texture = None;
        self.frame_dirty = true;
        self.intro = Fade::default();
        self.reveal = Reveal::default();
        let ext = match self.format {
            VideoFormat::Gif => "GIF",
            VideoFormat::Mp4 => "MP4",
        };
        let busy = Toast::busy(if upload {
            format!("Encoding & uploading {ext}...")
        } else {
            format!("Encoding {ext}...")
        });
        (busy, move || match self.export(upload) {
            Ok(toast) => Ok(toast),
            Err(e) => {
                self.status_msg = Some(e.clone());
                Err((Box::new(self), e))
            }
        })
    }

    fn export(&self, upload: bool) -> Result<Toast, String> {
        let session = &self.session;
        let trim_start_ms = (self.trim_start_s * 1000.0).round() as u64;
        let trim_end_ms = (self.trim_end_s * 1000.0).round() as u64;
        let (speed, show_ripples) = (self.speed, self.show_ripples);
        let bytes = match self.format {
            VideoFormat::Gif => encode_gif(session, trim_start_ms, trim_end_ms, speed, show_ripples),
            VideoFormat::Mp4 => encode_mp4(session, trim_start_ms, trim_end_ms, speed, show_ripples),
        }
        .map_err(|e| format!("Encoding failed: {e}"))?;
        let (ext, mime) = match self.format {
            VideoFormat::Gif => ("gif", "image/gif"),
            VideoFormat::Mp4 => ("mp4", "video/mp4"),
        };

        let mut cfg = AppConfig::load_or_default(&AppConfig::default_config_path());
        cfg.registry.set_active(&self.project_slug);
        let record = save_local_capture(&cfg, &bytes, ext, session.width, session.height, None)
            .map_err(|e| format!("Save failed: {e}"))?;

        if !upload {
            if let Ok(mut cb) = Clipboard::new() {
                let _ = cb.set_text(record.local_path.display().to_string());
            }
            return Ok(Toast::ok(format!(
                "Saved {} ({} KB)",
                ext.to_uppercase(),
                bytes.len() / 1024
            )));
        }

        let token = cfg
            .api_token
            .clone()
            .filter(|t| !t.trim().is_empty())
            .ok_or("No API token configured. Run `capx config set-token <TOKEN>`")?;
        let client = MyDayClient::new(cfg.server_url.clone(), token)
            .map_err(|_| "Invalid server configuration".to_string())?;
        let uploaded = client
            .upload_screenshot(&record, &bytes, mime, None, None, None, self.expires_in_hours)
            .map_err(|e| format!("Upload failed (saved locally): {e}"))?;
        let _ = update_capture_urls(
            &cfg.save_root,
            record.id,
            &uploaded.id,
            &uploaded.share_url,
            &uploaded.raw_url,
        );
        if let Ok(mut cb) = Clipboard::new() {
            let _ = cb.set_text(uploaded.share_url.clone());
        }
        Ok(Toast::ok(format!("Uploaded {} & copied link", ext.to_uppercase())))
    }

    pub fn show(&mut self, ctx: &egui::Context) -> PreviewOutcome {
        let total_s = (self.session.duration_ms as f32 / 1000.0).max(0.1);
        let trim_start_ms = (self.trim_start_s * 1000.0).round() as u64;
        let trim_end_ms = (self.trim_end_s * 1000.0).round() as u64;

        let valid_indices: Vec<usize> = self
            .session
            .frames
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                if f.time_ms >= trim_start_ms && f.time_ms <= trim_end_ms {
                    Some(i)
                } else {
                    None
                }
            })
            .collect();

        if !valid_indices.is_empty() && self.playing {
            let interval_ms =
                ((1000.0 / (self.session.fps.max(1) as f32 * self.speed)).round() as u64).max(16);
            if self.last_frame_at.elapsed() >= Duration::from_millis(interval_ms) {
                self.play_idx = (self.play_idx + 1) % valid_indices.len();
                self.last_frame_at = Instant::now();
                self.frame_dirty = true;
            }
            ctx.request_repaint_after(Duration::from_millis(interval_ms));
        }

        let preview_id = egui::ViewportId::from_hash_of("capx_rec_preview");
        let builder = egui::ViewportBuilder::default()
            .with_title("CapX Recording Preview")
            .with_inner_size([760.0, 560.0])
            .with_visible(false)
            .with_decorations(true)
            .with_always_on_top();

        let mut outcome = PreviewOutcome::Continue;
        ctx.show_viewport_immediate(preview_id, builder, |ui_ctx, _class| {
            if ui_ctx.input(|i| i.viewport().close_requested() || i.key_pressed(egui::Key::Escape))
            {
                outcome = PreviewOutcome::Close;
            }
            let intro = self.intro.tick(ui_ctx, true, motion::SLOW);

            if !valid_indices.is_empty() && self.frame_dirty {
                self.frame_dirty = false;
                let frame_idx = valid_indices[self.play_idx % valid_indices.len()];
                let frame = &self.session.frames[frame_idx];
                let mut img = frame.image();
                if self.show_ripples && !self.session.clicks.is_empty() {
                    apply_click_ripples(&mut img, frame.time_ms, &self.session.clicks, 1.0, 1.0);
                }
                let size = [img.width() as usize, img.height() as usize];
                let color_img = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
                let options = egui::TextureOptions::LINEAR;
                match &mut self.texture {
                    // Same size: overwrite the pixels instead of allocating a
                    // new GPU texture for every played frame.
                    Some(tex) if tex.size() == size => tex.set_partial([0, 0], color_img, options),
                    _ => self.texture = Some(ui_ctx.load_texture("capx_rec_frame", color_img, options)),
                }
            }

            egui::CentralPanel::default()
                .frame(
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgb(15, 23, 42))
                        .inner_margin(egui::Margin::same(14)),
                )
                .show(ui_ctx, |ui| {
                    ui.set_opacity(intro);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "Recording · {}x{} · {:.1}s",
                                self.session.width,
                                self.session.height,
                                (self.trim_end_s - self.trim_start_s).max(0.0)
                            ))
                            .strong()
                            .size(14.0)
                            .color(egui::Color32::WHITE),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new(&self.project_name)
                                    .size(12.0)
                                    .color(egui::Color32::from_rgb(148, 163, 184)),
                            );
                        });
                    });

                    ui.add_space(8.0);

                    let avail = ui.available_size();
                    let preview_h = (avail.y - 115.0).max(200.0);
                    let (box_rect, _) = ui.allocate_exact_size(
                        egui::vec2(avail.x, preview_h),
                        egui::Sense::hover(),
                    );
                    ui.painter()
                        .rect_filled(box_rect, 8.0, egui::Color32::from_rgb(2, 6, 23));

                    if let Some(tex) = &self.texture {
                        let img_size = tex.size_vec2();
                        let scale = (box_rect.width() / img_size.x.max(1.0))
                            .min(box_rect.height() / img_size.y.max(1.0))
                            .min(1.0);
                        let draw_sz = img_size * scale;
                        let draw_rect =
                            egui::Rect::from_center_size(box_rect.center(), draw_sz);
                        ui.painter().image(
                            tex.id(),
                            draw_rect,
                            egui::Rect::from_min_max(
                                egui::pos2(0.0, 0.0),
                                egui::pos2(1.0, 1.0),
                            ),
                            egui::Color32::WHITE,
                        );
                    }

                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if Btn::new(if self.playing { "Pause" } else { "Play" })
                            .min_size(egui::vec2(50.0, 0.0))
                            .show(ui)
                            .clicked()
                        {
                            self.playing = !self.playing;
                        }
                        ui.label("Start:");
                        if ui
                            .add(
                                egui::Slider::new(&mut self.trim_start_s, 0.0..=total_s)
                                    .max_decimals(1)
                                    .suffix("s"),
                            )
                            .changed()
                        {
                            if self.trim_start_s >= self.trim_end_s {
                                self.trim_end_s = (self.trim_start_s + 0.1).min(total_s);
                            }
                            self.frame_dirty = true;
                        }
                        ui.label("End:");
                        if ui
                            .add(
                                egui::Slider::new(&mut self.trim_end_s, 0.0..=total_s)
                                    .max_decimals(1)
                                    .suffix("s"),
                            )
                            .changed()
                        {
                            if self.trim_end_s <= self.trim_start_s {
                                self.trim_start_s = (self.trim_end_s - 0.1).max(0.0);
                            }
                            self.frame_dirty = true;
                        }
                    });

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.format, VideoFormat::Gif, "GIF");
                        ui.selectable_value(&mut self.format, VideoFormat::Mp4, "MP4");
                        ui.separator();
                        for (sp, lbl) in [(1.0_f32, "1x"), (1.5_f32, "1.5x"), (2.0_f32, "2x")] {
                            if ui.selectable_label((self.speed - sp).abs() < 0.05, lbl).clicked() {
                                self.speed = sp;
                            }
                        }
                        ui.separator();
                        if ui.checkbox(&mut self.show_ripples, "Click Ripple").changed() {
                            self.frame_dirty = true;
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if Btn::new("Upload")
                                .fg(egui::Color32::WHITE)
                                .fill(egui::Color32::from_rgb(16, 185, 129))
                                .show(ui)
                                .clicked()
                            {
                                outcome = PreviewOutcome::Export { upload: true };
                            }
                            if Btn::new("Save").show(ui).clicked() {
                                outcome = PreviewOutcome::Export { upload: false };
                            }
                            if Btn::new("Discard").show(ui).clicked() {
                                outcome = PreviewOutcome::Close;
                            }
                        });
                    });

                    if let Some(msg) = &self.status_msg {
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new(msg)
                                .size(12.0)
                                .color(egui::Color32::from_rgb(252, 165, 165)),
                        );
                    }
                });
            self.reveal.tick(ui_ctx);
        });

        if !matches!(outcome, PreviewOutcome::Continue) {
            ctx.send_viewport_cmd_to(preview_id, egui::ViewportCommand::Visible(false));
        }
        outcome
    }
}
