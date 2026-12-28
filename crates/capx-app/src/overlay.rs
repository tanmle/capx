use std::borrow::Cow;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use arboard::{Clipboard, ImageData};
use capx_capture::{CapturedFrame, MonitorInfo};
use std::sync::Arc;
use capx_core::{
    Annotation, AnnotationDocument, AnnotationKind, Color, EditCommand, Point, Rect, StrokeStyle,
    skitch_arrow_polygon,
};
use capx_render::{BeautifyConfig, ExportFormat, encode_image, render_composite};
use capx_sync::{
    AppConfig, MyDayClient, fetch_screenshot_bundle, save_local_capture, update_capture_urls,
};
use eframe::egui;

use crate::capture_worker::Shot;
use crate::motion::{self, Btn, Fade};
use crate::placement::{self, NativeRect};
use crate::toast::Toast;

#[derive(Debug, Clone)]
pub enum OverlayOutcome {
    Continue,
    Close { toast: Option<Toast> },
    Pin { image: image::RgbaImage },
    /// Move the overlay to the next (`step > 0`) or previous screen.
    SwitchMonitor { step: i32 },
    StartRecord {
        region_phys: Rect,
        /// Recorded region in OS-native desktop units (absolute, multi-monitor safe).
        region_native: Rect,
        monitor: MonitorInfo,
        scale: f32,
        monitor_origin: (i32, i32),
        project_slug: String,
        project_name: String,
        remote_project_id: Option<String>,
        expires_in_hours: Option<u32>,
    },
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectionHandle {
    TL,
    T,
    TR,
    R,
    BR,
    B,
    BL,
    L,
}

impl SelectionHandle {
    fn cursor(self) -> egui::CursorIcon {
        match self {
            Self::TL | Self::BR => egui::CursorIcon::ResizeNwSe,
            Self::TR | Self::BL => egui::CursorIcon::ResizeNeSw,
            Self::T | Self::B => egui::CursorIcon::ResizeVertical,
            Self::L | Self::R => egui::CursorIcon::ResizeHorizontal,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnnHandle {
    Start,
    End,
    TL,
    TR,
    BR,
    BL,
}

/// Result of a background job started from the overlay.
enum JobDone {
    /// Finished: close the overlay and show this toast.
    Toast(String),
    /// Stay open and show this status.
    Status(Tone, String),
    /// Sensitive regions to pixelate, in logical overlay coordinates.
    PiiBoxes(Vec<Rect>),
}

/// How an in-overlay status message reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Good,
    Busy,
    Bad,
}

/// The message at the top of the overlay.
struct Status {
    text: String,
    tone: Tone,
    since: Instant,
    /// When it fades away; `None` while the work it reports is running.
    until: Option<Instant>,
}

/// Animation state of the overlay. Reset for every capture, so nothing from
/// the previous one is still mid-flight when the window reappears.
struct OverlayMotion {
    /// The dim settling over the frozen screen.
    intro: Fade,
    hint: Fade,
    /// Dim deepening once there is a selection to set off.
    dim: Fade,
    handles: Fade,
    tools: Fade,
    style: Fade,
    project: Fade,
    token: Fade,
    text: Fade,
    status: Fade,
    /// Annotations that pop in: id, when they were added, start delay.
    births: Vec<(u128, Instant, f32)>,
}

impl Default for OverlayMotion {
    fn default() -> Self {
        Self {
            intro: Fade::default(),
            hint: Fade::at(true),
            dim: Fade::default(),
            handles: Fade::default(),
            tools: Fade::default(),
            style: Fade::default(),
            project: Fade::default(),
            token: Fade::default(),
            text: Fade::default(),
            status: Fade::default(),
            births: Vec::new(),
        }
    }
}

impl OverlayMotion {
    /// Progress of `ann`'s pop-in, or `None` if it is not animating.
    fn pop_in(&self, ctx: &egui::Context, ann: &Annotation) -> Option<f32> {
        let id = ann.id.as_u128();
        let (_, born, delay) = self.births.iter().find(|b| b.0 == id)?;
        motion::progress_since(ctx, *born, *delay, 0.22)
    }
}

/// `ann` as it looks `t` of the way through its pop-in.
fn popped(ann: &Annotation, t: f32) -> Annotation {
    let mut out = ann.clone();
    if let AnnotationKind::StepCounter { radius, .. } = &mut out.kind {
        *radius *= motion::spring(t).max(0.05);
    }
    out
}

/// Runs exports that outlive the overlay (it closes at once, the work goes
/// on) one at a time, in the order they were requested.
#[derive(Clone)]
pub struct ExportQueue {
    jobs: mpsc::Sender<ExportJob>,
}

type ExportJob = Box<dyn FnOnce() -> Option<Toast> + Send>;

impl ExportQueue {
    /// `on_done` receives the toast a finished job wants shown, if any.
    pub fn spawn(on_done: impl Fn(Toast) + Send + 'static) -> Self {
        let (jobs, inbox) = mpsc::channel::<ExportJob>();
        std::thread::spawn(move || {
            while let Ok(job) = inbox.recv() {
                if let Some(toast) = job() {
                    on_done(toast);
                }
            }
        });
        Self { jobs }
    }

    fn run(&self, job: impl FnOnce() -> Option<Toast> + Send + 'static) {
        let _ = self.jobs.send(Box::new(job));
    }
}

fn set_clipboard_image(img: image::RgbaImage) -> Result<(), String> {
    let (w, h) = img.dimensions();
    let data = ImageData {
        width: w as usize,
        height: h as usize,
        bytes: Cow::Owned(img.into_raw()),
    };
    Clipboard::new()
        .and_then(|mut cb| cb.set_image(data))
        .map_err(|e| e.to_string())
}

pub struct CapxOverlayApp {
    frame: Arc<CapturedFrame>,
    /// Pixels waiting for the first frame to upload them.
    pending_texture: Option<egui::ColorImage>,
    texture: Option<egui::TextureHandle>,
    config: AppConfig,
    doc: AnnotationDocument,
    active_tool: Tool,
    active_color: Color,
    saved_color_before_highlight: Option<Color>,
    stroke_width: f32,
    beautify: BeautifyConfig,

    // Selection state in logical coordinates
    selection: Option<Rect>,
    selecting_anchor: Option<Point>,
    resizing_selection_handle: Option<SelectionHandle>,
    pending_remote_annotations: Option<Vec<Annotation>>,
    select_full_on_first_frame: bool,
    is_remote_editor: bool,
    remote_code: Option<String>,
    live_sync_rx: Option<mpsc::Receiver<Vec<Annotation>>>,

    // Drawing state in logical coordinates (with live drag preview)
    drawing_start: Option<Point>,
    drawing_current: Option<Point>,
    freehand_points: Vec<Point>,
    selected_annotation_idx: Option<usize>,
    drag_last_pos: Option<Point>,
    resizing_ann_handle: Option<AnnHandle>,
    ann_before_edit: Option<Annotation>,

    // Project switcher UI
    show_project_popup: bool,
    project_popup_pos: Option<egui::Pos2>,
    new_project_name: String,
    // Compact style popover (color + S/M/L)
    show_style_popup: bool,
    style_popup_pos: Option<egui::Pos2>,
    // Token settings popover (GUI, no CLI needed)
    show_token_popup: bool,
    token_input: String,
    server_input: String,
    expires_in_hours: Option<u32>,
    // Text tool inline input
    pending_text_pos: Option<Point>,
    pending_text_buf: String,
    pending_text_edit_idx: Option<usize>,
    status: Option<Status>,
    fx: OverlayMotion,
    shown: bool,
    close_at: Option<Instant>,
    /// The one slow job (upload, OCR, PII scan) running off the UI thread.
    job_rx: Option<mpsc::Receiver<JobDone>>,
    /// Set by the tray daemon, which outlives the overlay; a standalone
    /// overlay exits on close and so must finish its exports first.
    export_queue: Option<ExportQueue>,

    // Multi-monitor placement
    /// Where the overlay window must sit (native desktop units); `None` = free window.
    target: Option<NativeRect>,
    /// Frames spent waiting for the window to land before force-showing it.
    align_wait: u32,
    /// e.g. "Screen 2/3 · DELL U2720Q" when more than one screen is connected.
    screen_badge: Option<String>,
}

impl CapxOverlayApp {
    pub fn new(mut shot: Shot, config: AppConfig) -> Self {
        let server_input = config.server_url.clone();
        let token_input = config.api_token.clone().unwrap_or_default();
        Self {
            pending_texture: Some(shot.take_texture()),
            frame: shot.frame,
            texture: None,
            config,
            doc: AnnotationDocument::new(),
            active_tool: Tool::Arrow,
            active_color: Color::RED,
            saved_color_before_highlight: None,
            stroke_width: 2.0,
            beautify: BeautifyConfig::default(),
            selection: None,
            selecting_anchor: None,
            resizing_selection_handle: None,
            pending_remote_annotations: None,
            select_full_on_first_frame: false,
            is_remote_editor: false,
            remote_code: None,
            live_sync_rx: None,
            drawing_start: None,
            drawing_current: None,
            freehand_points: Vec::new(),
            selected_annotation_idx: None,
            drag_last_pos: None,
            resizing_ann_handle: None,
            ann_before_edit: None,
            show_project_popup: false,
            project_popup_pos: None,
            new_project_name: String::new(),
            show_style_popup: false,
            style_popup_pos: None,
            show_token_popup: false,
            token_input,
            server_input,
            expires_in_hours: None,
            pending_text_pos: None,
            pending_text_buf: String::new(),
            pending_text_edit_idx: None,
            status: None,
            fx: OverlayMotion::default(),
            shown: false,
            close_at: None,
            job_rx: None,
            export_queue: None,
            target: None,
            align_wait: 0,
            screen_badge: None,
        }
    }

    pub fn with_remote_bundle(
        shot: Shot,
        config: AppConfig,
        annotations: Vec<Annotation>,
        remote_code: Option<String>,
    ) -> Self {
        let mut app = Self::new(shot, config);
        app.select_full_on_first_frame = true;
        app.is_remote_editor = true;
        // The editor opens straight onto a full selection: nothing to fade in.
        app.fx.intro.snap(true);
        app.fx.hint.snap(false);
        app.remote_code = remote_code.clone();
        if !annotations.is_empty() {
            app.pending_remote_annotations = Some(annotations.clone());
            app.active_tool = Tool::Select;
        }
        if let Some(code) = remote_code {
            let server_url = app.config.server_url.clone();
            let mut last_json = serde_json::to_string(&annotations).unwrap_or_default();
            let (tx, rx) = mpsc::channel();
            app.live_sync_rx = Some(rx);
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_millis(1800));
                    if let Ok(bundle) = fetch_screenshot_bundle(&server_url, &code) {
                        let next_json =
                            serde_json::to_string(&bundle.annotations).unwrap_or_default();
                        if next_json != last_json {
                            last_json = next_json;
                            if tx.send(bundle.annotations).is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
        app
    }

    pub fn ensure_texture(&mut self, ctx: &egui::Context) -> &egui::TextureHandle {
        self.texture.get_or_insert_with(|| {
            let image = self.pending_texture.take().unwrap_or_else(|| {
                let frame = &self.frame.image;
                let size = [frame.width() as usize, frame.height() as usize];
                egui::ColorImage::from_rgba_unmultiplied(size, frame.as_raw())
            });
            ctx.load_texture("captured_screen", image, egui::TextureOptions::NEAREST)
        })
    }

    /// Everything needed to render the selection, detached from `self` so it
    /// can run on another thread.
    fn export_job(
        &self,
        scale: f32,
    ) -> impl FnOnce() -> anyhow::Result<image::RgbaImage> + Send + 'static {
        let sel = self.selection.unwrap_or_else(|| {
            Rect::new(
                0.0,
                0.0,
                self.frame.image.width() as f32 / scale,
                self.frame.image.height() as f32 / scale,
            )
        });
        let phys_rect = sel.to_physical(scale);
        let scaled_annotations: Vec<Annotation> = self
            .doc
            .items()
            .iter()
            .map(|a| scale_annotation(a, scale))
            .collect();
        let frame = Arc::clone(&self.frame);
        let beautify = self.beautify.clone();
        move || {
            let offset = Point::new(phys_rect.x, phys_rect.y);
            let cropped = frame.crop(phys_rect);
            Ok(render_composite(cropped, &scaled_annotations, offset, &beautify)?)
        }
    }

    fn render_selected_region(&self, scale: f32) -> anyhow::Result<image::RgbaImage> {
        self.export_job(scale)()
    }

    /// Shows `text` at the top of the overlay. Busy messages stay until
    /// replaced; the others fade away on their own.
    fn say(&mut self, tone: Tone, text: impl Into<String>) {
        let now = Instant::now();
        let hold = match tone {
            Tone::Busy => None,
            Tone::Good => Some(Duration::from_millis(2600)),
            Tone::Bad => Some(Duration::from_millis(4200)),
        };
        // An update in the same tone keeps its icon instead of redrawing it.
        let since = match &self.status {
            Some(s) if s.tone == tone => s.since,
            _ => now,
        };
        self.status = Some(Status {
            text: text.into(),
            tone,
            since,
            until: hold.map(|d| now + d),
        });
    }

    /// Copies the selection to the clipboard. Returns the outcome to close
    /// the overlay with, or `None` if the copy failed and it should stay open.
    fn copy_to_clipboard(&mut self, scale: f32) -> Option<OverlayOutcome> {
        let render = self.export_job(scale);
        let copy = move || render().map_err(|e| e.to_string()).and_then(set_clipboard_image);
        if let Some(queue) = &self.export_queue {
            // Confirm at once; only a failure needs a second word.
            queue.run(move || copy().err().map(|e| Toast::err(format!("Copy failed: {e}"))));
            return Some(OverlayOutcome::Close {
                toast: Some(Toast::ok("Copied to clipboard")),
            });
        }
        match copy() {
            Ok(()) => Some(OverlayOutcome::Close {
                toast: Some(Toast::ok("Copied to clipboard")),
            }),
            Err(e) => {
                self.say(Tone::Bad, format!("Copy failed: {e}"));
                None
            }
        }
    }

    fn delete_selected_annotation(&mut self) {
        if let Some(idx) = self.selected_annotation_idx.take()
            && let Some(removed) = self.doc.items().get(idx).cloned()
        {
            self.doc.apply(EditCommand::Delete {
                index: idx,
                annotation: removed,
            });
        }
    }

    fn save_local(&mut self, ctx: &egui::Context, scale: f32) {
        if self.job_rx.is_some() {
            return;
        }
        let render = self.export_job(scale);
        let config = self.config.clone();
        // Saving to disk all but always works, so say so now; the path (or
        // the rare failure) replaces this message when the write returns.
        let saved = format!("Saved to {}", config.registry.active().name);
        self.start_job(ctx, Tone::Good, &saved, move || {
            let encoded = render().and_then(|img| {
                Ok((img.width(), img.height(), encode_image(&img, ExportFormat::Png)?))
            });
            let (w, h, bytes) = match encoded {
                Ok(v) => v,
                Err(e) => return JobDone::Status(Tone::Bad, format!("Render failed: {e}")),
            };
            match save_local_capture(&config, &bytes, "png", w, h, None) {
                Ok(rec) => {
                    let _ = config.save(&AppConfig::default_config_path());
                    JobDone::Status(Tone::Good, format!("Saved: {}", rec.local_path.display()))
                }
                Err(e) => JobDone::Status(Tone::Bad, format!("Save failed: {e}")),
            }
        });
    }

    /// Lets copies finish after the overlay has closed. Only for hosts that
    /// keep running once it does.
    pub fn set_export_queue(&mut self, queue: ExportQueue) {
        self.export_queue = Some(queue);
    }

    /// Drops the screenshot (pixels, GPU texture, edit history) while the
    /// overlay is hidden. `reload_frame` brings it back to life.
    pub fn release_frame(&mut self) {
        self.texture = None;
        self.pending_texture = None;
        self.frame = Arc::new(CapturedFrame {
            monitor: self.frame.monitor.clone(),
            image: image::RgbaImage::new(1, 1),
        });
        self.doc.clear();
        self.freehand_points = Vec::new();
        self.job_rx = None;
    }

    pub fn reload_frame(&mut self, mut shot: Shot, config: AppConfig) {
        let image = shot.take_texture();
        match &mut self.texture {
            Some(tex) => tex.set(image, egui::TextureOptions::NEAREST),
            None => self.pending_texture = Some(image),
        }
        self.frame = shot.frame;
        self.config = config;
        self.doc.clear();
        self.selection = None;
        self.selecting_anchor = None;
        self.resizing_selection_handle = None;
        self.drawing_start = None;
        self.drawing_current = None;
        self.freehand_points.clear();
        self.selected_annotation_idx = None;
        self.drag_last_pos = None;
        self.resizing_ann_handle = None;
        self.ann_before_edit = None;
        self.show_project_popup = false;
        self.show_style_popup = false;
        self.show_token_popup = false;
        self.pending_text_pos = None;
        self.pending_text_buf.clear();
        self.pending_text_edit_idx = None;
        self.status = None;
        self.fx = OverlayMotion::default();
        self.shown = false;
        self.close_at = None;
        self.job_rx = None;
        self.align_wait = 0;
    }

    /// Pins the overlay to the bounds of the monitor its frame came from.
    /// `screen_badge` is shown in the hint pill when several screens exist.
    pub fn set_screen_context(&mut self, screen_badge: Option<String>) {
        self.target = Some(NativeRect::of_monitor(&self.frame.monitor));
        self.screen_badge = screen_badge;
    }

    /// True once the window has been told to appear on its screen.
    pub fn is_shown(&self) -> bool {
        self.shown
    }

    /// True while the user has not started selecting or annotating, i.e. the
    /// overlay can hop to another screen without losing any work.
    pub fn is_pristine(&self) -> bool {
        self.selection.is_none()
            && self.selecting_anchor.is_none()
            && self.doc.items().is_empty()
            && self.pending_text_pos.is_none()
            && !self.show_project_popup
            && !self.show_style_popup
            && !self.show_token_popup
            && self.close_at.is_none()
            && self.job_rx.is_none()
    }

    /// Image pixels per UI point, derived from how the frame is actually drawn
    /// (full-window), so it stays correct even if the window's DPI differs
    /// from the captured monitor's.
    fn image_scale(&self, ctx: &egui::Context) -> f32 {
        if self.is_remote_editor {
            return ctx.pixels_per_point();
        }
        let w = ctx.screen_rect().width();
        if w > 1.0 {
            self.frame.image.width() as f32 / w
        } else {
            ctx.pixels_per_point()
        }
    }

    fn start_record_outcome(&self, sel: Rect, scale: f32) -> OverlayOutcome {
        let active_proj = self.config.registry.active().clone();
        let region_phys = sel.to_physical(scale);
        let ppn = self.frame.pixels_per_native().max(0.01);
        let mon = &self.frame.monitor;
        let region_native = Rect::new(
            mon.x as f32 + region_phys.x / ppn,
            mon.y as f32 + region_phys.y / ppn,
            region_phys.width / ppn,
            region_phys.height / ppn,
        );
        OverlayOutcome::StartRecord {
            region_phys,
            region_native,
            monitor: mon.clone(),
            scale,
            monitor_origin: (mon.x, mon.y),
            project_slug: active_proj.slug,
            project_name: active_proj.name,
            remote_project_id: active_proj.remote_project_id,
            expires_in_hours: self.expires_in_hours,
        }
    }

    /// Uploads the selection. Where the host outlives the overlay, returns
    /// the outcome to close with right away and uploads behind a toast;
    /// otherwise the overlay stays open until the link is ready.
    fn start_upload_to_myday(&mut self, ctx: &egui::Context, scale: f32) -> Option<OverlayOutcome> {
        if self.job_rx.is_some() {
            return None;
        }
        let Some(token) = self.config.api_token.clone().filter(|t| !t.trim().is_empty()) else {
            self.show_token_popup = true;
            self.say(Tone::Bad, "Please enter your API token to upload");
            return None;
        };
        let sel = self.selection.unwrap_or_else(|| {
            Rect::new(
                0.0,
                0.0,
                self.frame.image.width() as f32 / scale,
                self.frame.image.height() as f32 / scale,
            )
        });
        let phys_rect = if self.is_remote_editor {
            Rect::new(
                0.0,
                0.0,
                self.frame.image.width() as f32,
                self.frame.image.height() as f32,
            )
        } else {
            sel.to_physical(scale)
        };
        let export_scale = if self.is_remote_editor {
            self.frame.image.width() as f32 / sel.width.max(1.0)
        } else {
            scale
        };
        let base_cropped = self.frame.crop(phys_rect);
        let offset = Point::new(phys_rect.x, phys_rect.y);
        let local_phys_anns: Vec<Annotation> = self
            .doc
            .items()
            .iter()
            .map(|a| {
                let mut s = scale_annotation(a, export_scale);
                s.translate(-offset.x, -offset.y);
                s
            })
            .collect();
        let beautify = self.beautify.clone();

        let server_url = self.config.server_url.clone();
        let remote_code = self.remote_code.clone();
        let config_clone = self.config.clone();
        let expires_in_hours = self.expires_in_hours;

        let work = move || -> Result<String, String> {
            let has_annotations = !local_phys_anns.is_empty();
            let base_bytes_opt = has_annotations
                .then(|| encode_image(&base_cropped, ExportFormat::Webp).ok())
                .flatten();
            let anns_json_opt = has_annotations
                .then(|| serde_json::to_string(&local_phys_anns).ok())
                .flatten();
            let ocr_text_opt = capx_ocr::recognize_rgba(&base_cropped)
                .ok()
                .map(|r| r.full_text)
                .filter(|t| !t.trim().is_empty());
            let rendered = render_composite(
                base_cropped,
                &local_phys_anns,
                Point::new(0.0, 0.0),
                &beautify,
            )
            .and_then(|img| {
                Ok((img.width(), img.height(), encode_image(&img, ExportFormat::Webp)?))
            });
            let (w, h, bytes) = match rendered {
                Ok(v) => v,
                Err(e) => return Err(format!("Render failed: {e}")),
            };

            if let Some(code) = remote_code {
                MyDayClient::new(&server_url, token)
                    .and_then(|c| c.update_by_code(&code, &bytes, w, h, anns_json_opt.as_deref()))
                    .map(|updated| {
                        if let Ok(mut cb) = Clipboard::new() {
                            let _ = cb.set_text(updated.share_url.clone());
                        }
                        let short_display = updated
                            .share_url
                            .trim_start_matches("https://www.")
                            .trim_start_matches("https://");
                        format!("Link copied: {short_display}")
                    })
                    .map_err(|e| format!("Update failed: {e}"))
            } else {
                match save_local_capture(&config_clone, &bytes, "webp", w, h, None) {
                    Ok(rec) => MyDayClient::new(&server_url, token)
                        .and_then(|c| {
                            c.upload_screenshot(
                                &rec,
                                &bytes,
                                "image/webp",
                                base_bytes_opt.as_deref(),
                                anns_json_opt.as_deref(),
                                ocr_text_opt.as_deref(),
                                expires_in_hours,
                            )
                        })
                        .map(|uploaded| {
                            let _ = update_capture_urls(
                                &config_clone.save_root,
                                rec.id,
                                &uploaded.id,
                                &uploaded.share_url,
                                &uploaded.raw_url,
                            );
                            if let Ok(mut cb) = Clipboard::new() {
                                let _ = cb.set_text(uploaded.share_url.clone());
                            }
                            let short_display = uploaded
                                .share_url
                                .trim_start_matches("https://www.")
                                .trim_start_matches("https://");
                            format!("Link copied: {short_display}")
                        })
                        .map_err(|e| format!("Upload failed (saved locally): {e}")),
                    Err(e) => Err(format!("Local save failed: {e}")),
                }
            }
        };

        // The remote editor replaces an existing link, so it waits for the
        // server's word; a fresh capture does not need to.
        if let Some(queue) = self.export_queue.as_ref().filter(|_| !self.is_remote_editor) {
            queue.run(move || {
                Some(match work() {
                    Ok(msg) => Toast::ok(msg).lasting(2600),
                    Err(e) => Toast::err(e),
                })
            });
            return Some(OverlayOutcome::Close {
                toast: Some(Toast::busy("Uploading...")),
            });
        }

        self.start_job(ctx, Tone::Busy, "Uploading...", move || match work() {
            Ok(msg) => JobDone::Toast(msg),
            Err(msg) => JobDone::Status(Tone::Bad, msg),
        });
        None
    }

    /// Runs `job` on its own thread; its result is picked up by the next frames.
    fn start_job(
        &mut self,
        ctx: &egui::Context,
        tone: Tone,
        status: &str,
        job: impl FnOnce() -> JobDone + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        self.job_rx = Some(rx);
        self.say(tone, status);
        let ctx_bg = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(job());
            ctx_bg.request_repaint();
        });
    }

    fn start_ocr_copy(&mut self, ctx: &egui::Context, scale: f32) {
        if self.job_rx.is_some() {
            return;
        }
        let img = match self.render_selected_region(scale) {
            Ok(img) => img,
            Err(e) => {
                self.say(Tone::Bad, format!("OCR failed: {e}"));
                return;
            }
        };
        self.start_job(ctx, Tone::Busy, "Reading text...", move || {
            match capx_ocr::recognize_rgba(&img) {
                Ok(res) => {
                    let text = res.full_text.trim().to_string();
                    if text.is_empty() {
                        return JobDone::Status(Tone::Bad, "No text detected in selection".to_string());
                    }
                    let chars = text.chars().count();
                    if let Ok(mut cb) = Clipboard::new() {
                        let _ = cb.set_text(text);
                    }
                    JobDone::Toast(format!("Copied {chars} chars (OCR)"))
                }
                Err(e) => JobDone::Status(Tone::Bad, format!("OCR failed: {e}")),
            }
        });
    }

    fn start_auto_redact_pii(&mut self, ctx: &egui::Context, scale: f32) {
        if self.job_rx.is_some() {
            return;
        }
        let sel = self.selection.unwrap_or_else(|| {
            Rect::new(
                0.0,
                0.0,
                self.frame.image.width() as f32 / scale,
                self.frame.image.height() as f32 / scale,
            )
        });
        let cropped = self.frame.crop(sel.to_physical(scale));
        let inv = if scale > 0.0 { 1.0 / scale } else { 1.0 };
        self.start_job(ctx, Tone::Busy, "Scanning for sensitive text...", move || {
            match capx_ocr::recognize_rgba(&cropped) {
                Ok(res) => JobDone::PiiBoxes(
                    capx_ocr::detect_pii_boxes(&res.words)
                        .into_iter()
                        .map(|b| {
                            Rect::new(
                                sel.x + b.x * inv,
                                sel.y + b.y * inv,
                                b.width * inv,
                                b.height * inv,
                            )
                        })
                        .collect(),
                ),
                Err(e) => JobDone::Status(Tone::Bad, format!("PII scan failed: {e}")),
            }
        });
    }

    fn pixelate_pii(&mut self, boxes: Vec<Rect>) {
        if boxes.is_empty() {
            self.say(Tone::Good, "No PII/secrets detected");
            return;
        }
        let count = boxes.len();
        let now = Instant::now();
        for (i, rect) in boxes.into_iter().enumerate() {
            let mask = Annotation::new(
                AnnotationKind::Pixelate {
                    rect,
                    block_size: 12,
                },
                StrokeStyle::default(),
            );
            // The masks land one after another, so the eye can count them.
            self.fx.births.push((mask.id.as_u128(), now, (i as f32 * 0.04).min(0.6)));
            self.doc.apply(EditCommand::Add(mask));
        }
        self.say(Tone::Good, format!("Masked {count} sensitive items"));
    }

    fn build_preview_annotation(&self) -> Option<Annotation> {
        let style = StrokeStyle {
            color: self.active_color,
            width: self.stroke_width,
        };
        if self.active_tool == Tool::Freehand && self.freehand_points.len() >= 2 {
            return Some(Annotation::new(
                AnnotationKind::Freehand {
                    points: self.freehand_points.clone(),
                },
                style,
            ));
        }
        let (Some(start), Some(end)) = (self.drawing_start, self.drawing_current) else {
            return None;
        };
        let rect = Rect::from_points(start, end);
        let kind = match self.active_tool {
            Tool::Arrow => Some(AnnotationKind::Arrow { start, end }),
            Tool::Rect => Some(AnnotationKind::Rect { rect, filled: false }),
            Tool::Ellipse => Some(AnnotationKind::Ellipse { rect, filled: false }),
            Tool::Highlight => Some(AnnotationKind::Highlight { rect }),
            Tool::Blur => Some(AnnotationKind::Blur { rect, radius: 10 }),
            Tool::Pixelate => Some(AnnotationKind::Pixelate {
                rect,
                block_size: 10,
            }),
            _ => None,
        }?;
        Some(Annotation::new(kind, style))
    }
}

#[derive(Clone, Copy)]
enum VecIcon {
    Select,
    Arrow,
    Rect,
    Circle,
    Pen,
    Highlight,
    Blur,
    Mosaic,
    Step,
    Text,
    Undo,
    Trash,
    Beautify,
    Copy,
    Save,
    Close,
}

fn vec_icon_btn(ui: &mut egui::Ui, icon: VecIcon, active: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(28.0, 26.0), egui::Sense::click());
    let ctx = ui.ctx();
    let hover = motion::state_t(ctx, resp.id.with("hover"), resp.hovered());
    let press = motion::state_t(ctx, resp.id.with("press"), resp.is_pointer_button_down_on());
    let on = motion::state_t(ctx, resp.id.with("on"), active);

    let idle = motion::mix(
        egui::Color32::from_rgb(30, 41, 59),
        egui::Color32::from_rgb(51, 65, 85),
        hover,
    );
    let bg = motion::mix(idle, egui::Color32::from_rgb(37, 99, 235), on);
    ui.painter().rect_filled(rect.shrink(press), 6.0, bg);

    let fg = motion::mix(egui::Color32::from_rgb(226, 232, 240), egui::Color32::WHITE, on.max(hover));
    draw_vector_icon(ui.painter(), rect.center() + egui::vec2(0.0, press * 0.5), icon, fg);
    resp
}

fn draw_vector_icon(painter: &egui::Painter, c: egui::Pos2, icon: VecIcon, fg: egui::Color32) {
    let s = egui::Stroke::new(1.5_f32, fg);
    match icon {
        VecIcon::Select => {
            let pts = vec![
                c + egui::vec2(-4.0, -6.0),
                c + egui::vec2(-4.0, 5.0),
                c + egui::vec2(-1.0, 2.5),
                c + egui::vec2(3.5, 5.5),
                c + egui::vec2(4.5, 1.5),
            ];
            painter.add(egui::Shape::closed_line(pts, s));
        }
        VecIcon::Arrow => {
            let p0 = c + egui::vec2(-5.5, 5.5);
            let p1 = c + egui::vec2(5.5, -5.5);
            painter.line_segment([p0, p1], s);
            painter.line_segment([p1, c + egui::vec2(0.0, -5.5)], s);
            painter.line_segment([p1, c + egui::vec2(5.5, 0.0)], s);
        }
        VecIcon::Rect => {
            painter.rect_stroke(
                egui::Rect::from_center_size(c, egui::vec2(12.0, 10.0)),
                1.5,
                s,
                egui::StrokeKind::Middle,
            );
        }
        VecIcon::Circle => {
            painter.circle_stroke(c, 5.5, s);
        }
        VecIcon::Pen => {
            painter.add(egui::Shape::line(
                vec![
                    c + egui::vec2(-6.0, 4.0),
                    c + egui::vec2(-2.0, -4.0),
                    c + egui::vec2(2.0, 3.0),
                    c + egui::vec2(6.0, -3.0),
                ],
                s,
            ));
        }
        VecIcon::Highlight => {
            painter.rect_filled(
                egui::Rect::from_center_size(c, egui::vec2(12.0, 6.0)),
                1.5,
                egui::Color32::from_rgba_unmultiplied(fg.r(), fg.g(), fg.b(), 140),
            );
            painter.line_segment(
                [c + egui::vec2(-6.0, 5.0), c + egui::vec2(6.0, 5.0)],
                s,
            );
        }
        VecIcon::Blur => {
            painter.circle_stroke(c + egui::vec2(0.0, 1.5), 4.5, s);
            painter.line_segment([c + egui::vec2(0.0, -6.0), c + egui::vec2(-3.5, -0.5)], s);
            painter.line_segment([c + egui::vec2(0.0, -6.0), c + egui::vec2(3.5, -0.5)], s);
        }
        VecIcon::Mosaic => {
            for dy in [-4.0_f32, 0.0, 4.0] {
                for dx in [-4.0_f32, 0.0, 4.0] {
                    if ((dx + dy) as i32) % 8 == 0 {
                        painter.rect_filled(
                            egui::Rect::from_center_size(c + egui::vec2(dx, dy), egui::vec2(3.2, 3.2)),
                            0.5,
                            fg,
                        );
                    }
                }
            }
        }
        VecIcon::Step => {
            painter.circle_stroke(c, 6.5, s);
            painter.text(c, egui::Align2::CENTER_CENTER, "1", egui::FontId::proportional(10.0), fg);
        }
        VecIcon::Text => {
            painter.text(c, egui::Align2::CENTER_CENTER, "T", egui::FontId::proportional(14.0), fg);
        }
        VecIcon::Undo => {
            painter.line_segment([c + egui::vec2(-5.0, -1.0), c + egui::vec2(4.0, -1.0)], s);
            painter.line_segment([c + egui::vec2(4.0, -1.0), c + egui::vec2(4.0, 4.0)], s);
            painter.line_segment([c + egui::vec2(-5.0, -1.0), c + egui::vec2(-1.5, -4.5)], s);
            painter.line_segment([c + egui::vec2(-5.0, -1.0), c + egui::vec2(-1.5, 2.5)], s);
        }
        VecIcon::Trash => {
            painter.line_segment([c + egui::vec2(-5.0, -4.0), c + egui::vec2(5.0, -4.0)], s);
            painter.rect_stroke(
                egui::Rect::from_center_size(c + egui::vec2(0.0, 1.5), egui::vec2(8.0, 8.0)),
                1.0,
                s,
                egui::StrokeKind::Middle,
            );
        }
        VecIcon::Beautify => {
            painter.line_segment([c + egui::vec2(0.0, -6.0), c + egui::vec2(0.0, 6.0)], s);
            painter.line_segment([c + egui::vec2(-6.0, 0.0), c + egui::vec2(6.0, 0.0)], s);
            painter.line_segment([c + egui::vec2(-3.5, -3.5), c + egui::vec2(3.5, 3.5)], s);
            painter.line_segment([c + egui::vec2(-3.5, 3.5), c + egui::vec2(3.5, -3.5)], s);
        }
        VecIcon::Copy => {
            painter.rect_stroke(
                egui::Rect::from_center_size(c + egui::vec2(-1.5, -1.5), egui::vec2(8.0, 9.0)),
                1.0,
                s,
                egui::StrokeKind::Middle,
            );
            painter.rect_stroke(
                egui::Rect::from_center_size(c + egui::vec2(2.0, 2.0), egui::vec2(8.0, 9.0)),
                1.0,
                s,
                egui::StrokeKind::Middle,
            );
        }
        VecIcon::Save => {
            painter.rect_stroke(
                egui::Rect::from_center_size(c, egui::vec2(11.0, 11.0)),
                1.5,
                s,
                egui::StrokeKind::Middle,
            );
            painter.rect_filled(
                egui::Rect::from_center_size(c + egui::vec2(0.0, -3.0), egui::vec2(6.0, 3.0)),
                0.5,
                fg,
            );
        }
        VecIcon::Close => {
            painter.line_segment([c + egui::vec2(-4.5, -4.5), c + egui::vec2(4.5, 4.5)], s);
            painter.line_segment([c + egui::vec2(4.5, -4.5), c + egui::vec2(-4.5, 4.5)], s);
        }
    }
}

fn dark_pill_btn(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    Btn::new(label).active(active).show(ui)
}

fn glass_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(egui::Color32::from_rgba_unmultiplied(15, 23, 42, 238))
        .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(51, 65, 85)))
        .corner_radius(12.0)
        .inner_margin(egui::Margin::symmetric(12, 8))
}

impl eframe::App for CapxOverlayApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let OverlayOutcome::Close { .. } = self.render_overlay_ui(ctx) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

impl CapxOverlayApp {
    pub fn render_overlay_ui(&mut self, ctx: &egui::Context) -> OverlayOutcome {
        let scale = self.image_scale(ctx);
        let mut outcome = OverlayOutcome::Continue;

        // Keep the window glued to its monitor (handles mixed-DPI hops), and
        // stay hidden until it has landed so it never flashes on the wrong screen.
        let aligned = self
            .target
            .is_none_or(|t| placement::align_viewport(ctx, t, true));
        if !self.shown {
            if aligned || self.align_wait >= 24 {
                self.shown = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            } else {
                if self.align_wait == 0 {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                }
                self.align_wait += 1;
                ctx.request_repaint();
                return OverlayOutcome::Continue;
            }
        }

        let intro = self.fx.intro.tick(ctx, true, motion::SLOW);
        self.fx
            .births
            .retain(|(_, born, delay)| born.elapsed().as_secs_f32() < delay + 0.5);

        if let Some(rx) = &self.job_rx {
            match rx.try_recv() {
                Ok(JobDone::Toast(msg)) => {
                    self.job_rx = None;
                    return OverlayOutcome::Close {
                        toast: Some(Toast::ok(msg).lasting(2600)),
                    };
                }
                Ok(JobDone::Status(tone, msg)) => {
                    self.job_rx = None;
                    self.say(tone, msg);
                }
                Ok(JobDone::PiiBoxes(boxes)) => {
                    self.job_rx = None;
                    self.pixelate_pii(boxes);
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(50));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.job_rx = None;
                    if self.status.as_ref().is_some_and(|s| s.tone == Tone::Busy) {
                        self.status = None;
                    }
                }
            }
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            return OverlayOutcome::Close { toast: None };
        }

        if let Some(deadline) = self.close_at {
            if Instant::now() >= deadline {
                return OverlayOutcome::Close { toast: None };
            }
            ctx.request_repaint_after(Duration::from_millis(40));
        }

        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.pending_text_pos.is_some() {
                self.pending_text_pos = None;
                self.pending_text_buf.clear();
            } else {
                return OverlayOutcome::Close { toast: None };
            }
        }

        // Keyboard shortcuts (when not typing text)
        if self.pending_text_pos.is_none() && !self.show_project_popup && !self.show_token_popup {
            ctx.input(|i| {
                if i.modifiers.ctrl && i.key_pressed(egui::Key::Z) {
                    self.doc.undo();
                }
                if i.modifiers.ctrl && i.key_pressed(egui::Key::Y) {
                    self.doc.redo();
                }
            });

            if self.screen_badge.is_some()
                && let Some(back) = ctx.input(|i| {
                    i.key_pressed(egui::Key::Tab).then_some(i.modifiers.shift)
                })
            {
                return OverlayOutcome::SwitchMonitor {
                    step: if back { -1 } else { 1 },
                };
            }

            if ctx.input(|i| i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace))
            {
                self.delete_selected_annotation();
            }

            let copy_triggered = ctx.input(|i| {
                i.events.iter().any(|e| matches!(e, egui::Event::Copy))
                    || (i.modifiers.command && i.key_pressed(egui::Key::C))
            });
            if copy_triggered && let Some(close) = self.copy_to_clipboard(scale) {
                return close;
            }
            if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::S)) {
                self.save_local(ctx, scale);
            }
            if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::U))
                && let Some(close) = self.start_upload_to_myday(ctx, scale)
            {
                return close;
            }
            if (self.selection.is_none() || self.selecting_anchor.is_some())
                && ctx.input(|i| !i.modifiers.any() && i.key_pressed(egui::Key::C))
                && let Some(hover) = ctx.pointer_hover_pos()
                && let Some(col) =
                    self.frame.sample_pixel((hover.x * scale) as u32, (hover.y * scale) as u32)
            {
                let hex = col.to_hex();
                if let Ok(mut cb) = Clipboard::new() {
                    let _ = cb.set_text(hex.clone());
                }
                return OverlayOutcome::Close {
                    toast: Some(Toast::ok(format!("Copied HEX {hex}"))),
                };
            }
            if self.selection.is_some()
                && ctx.input(|i| !i.modifiers.any() && i.key_pressed(egui::Key::O))
            {
                self.start_ocr_copy(ctx, scale);
            }
            if self.selection.is_some()
                && ctx.input(|i| !i.modifiers.any() && i.key_pressed(egui::Key::P))
                && let Ok(img) = self.render_selected_region(scale)
            {
                return OverlayOutcome::Pin { image: img };
            }
            if let Some(sel) = self.selection
                && ctx.input(|i| !i.modifiers.any() && i.key_pressed(egui::Key::R))
            {
                return self.start_record_outcome(sel, scale);
            }
        }

        let tex_id = self.ensure_texture(ctx).id();

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let screen_rect = ui.max_rect();
                if self.select_full_on_first_frame {
                    self.select_full_on_first_frame = false;
                    self.selection = Some(Rect::new(0.0, 0.0, screen_rect.width(), screen_rect.height()));
                }
                let img_to_ui_scale = if self.is_remote_editor {
                    screen_rect.width() / self.frame.image.width().max(1) as f32
                } else if scale > 0.0 {
                    1.0 / scale
                } else {
                    1.0
                };
                if let Some(remote_anns) = self.pending_remote_annotations.take() {
                    for ann in remote_anns {
                        self.doc.apply(EditCommand::Add(scale_annotation(&ann, img_to_ui_scale)));
                    }
                }
                if let Some(rx) = &self.live_sync_rx {
                    let mut synced = false;
                    while let Ok(fresh_anns) = rx.try_recv() {
                        self.doc.clear();
                        for ann in fresh_anns {
                            self.doc.apply(EditCommand::Add(scale_annotation(&ann, img_to_ui_scale)));
                        }
                        synced = true;
                    }
                    ctx.request_repaint_after(Duration::from_millis(500));
                    if synced {
                        self.say(Tone::Good, "Synced live edits from Web");
                    }
                }
                let painter = ui.painter();

                // 1. Background captured screen
                painter.image(
                    tex_id,
                    screen_rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );

                // 2. Dim overlay outside selection. It settles over the frozen
                // screen as the overlay opens, and deepens once a selection
                // gives it something to set off.
                let has_sel = self.selection.is_some();
                let dim_t = self.fx.dim.tick(ctx, has_sel, motion::BASE);
                let dim = egui::Color32::from_black_alpha(
                    (motion::lerp(110.0, 140.0, dim_t) * intro) as u8,
                );
                // Resize handles pop out when the drag is released.
                self.fx
                    .handles
                    .tick(ctx, has_sel && self.selecting_anchor.is_none(), motion::BASE);
                let handle_r = 3.5 * motion::spring(self.fx.handles.linear()).max(0.0);
                if let Some(sel) = self.selection {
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
                    // Dashed selection border (....) + corner handles (hidden in remote editor)
                    if !self.is_remote_editor {
                        let dash_stroke = egui::Stroke::new(1.5_f32, egui::Color32::WHITE);
                        let tl = r.left_top();
                        let tr = r.right_top();
                        let br = r.right_bottom();
                        let bl = r.left_bottom();
                        for (a, b) in [(tl, tr), (tr, br), (br, bl), (bl, tl)] {
                            painter.add(egui::Shape::dashed_line(
                                &[a, b],
                                dash_stroke,
                                5.0,
                                4.0,
                            ));
                        }
                        for handle in [
                            tl,
                            tr,
                            br,
                            bl,
                            egui::pos2(r.center().x, r.min.y),
                            egui::pos2(r.center().x, r.max.y),
                            egui::pos2(r.min.x, r.center().y),
                            egui::pos2(r.max.x, r.center().y),
                        ] {
                            if handle_r < 0.2 {
                                break;
                            }
                            painter.circle_filled(handle, handle_r, egui::Color32::from_rgb(59, 130, 246));
                            painter.circle_stroke(
                                handle,
                                handle_r,
                                egui::Stroke::new(1.0_f32, egui::Color32::WHITE),
                            );
                        }
                    }

                    // Selection dimensions pill
                    let phys_w = (sel.width * scale).round() as u32;
                    let phys_h = (sel.height * scale).round() as u32;
                    if phys_w > 0 && phys_h > 0 {
                        let badge_y = if r.min.y > 28.0 { r.min.y - 24.0 } else { r.min.y + 6.0 };
                        let badge_pos = egui::pos2(r.min.x.max(6.0), badge_y);
                        painter.rect_filled(
                            egui::Rect::from_min_size(badge_pos, egui::vec2(92.0, 20.0)),
                            6.0,
                            egui::Color32::from_rgba_unmultiplied(15, 23, 42, 225),
                        );
                        painter.text(
                            badge_pos + egui::vec2(8.0, 4.0),
                            egui::Align2::LEFT_TOP,
                            format!("{phys_w} × {phys_h}"),
                            egui::FontId::monospace(11.0),
                            egui::Color32::from_rgb(226, 232, 240),
                        );
                    }
                } else {
                    painter.rect_filled(screen_rect, 0.0, dim);
                }

                // "Select area" hint pill (+ which screen, when there are several).
                // It drops in with the dim and fades out as a selection begins.
                let hint_t = self.fx.hint.tick(ctx, !has_sel, motion::BASE) * intro;
                if hint_t > 0.0 {
                    let mut hint = painter.clone();
                    hint.set_opacity(hint_t);
                    let rise = -12.0 * (1.0 - intro);
                    let hint_w = if self.screen_badge.is_some() { 300.0 } else { 250.0 };
                    let hint_h = if self.screen_badge.is_some() { 48.0 } else { 32.0 };
                    let hint_pos = egui::pos2(screen_rect.center().x - hint_w * 0.5, 28.0 + rise);
                    let hint_rect = egui::Rect::from_min_size(hint_pos, egui::vec2(hint_w, hint_h));
                    hint.rect_filled(
                        hint_rect,
                        16.0,
                        egui::Color32::from_rgba_unmultiplied(15, 23, 42, 235),
                    );
                    hint.rect_stroke(
                        hint_rect,
                        16.0,
                        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(51, 65, 85)),
                        egui::StrokeKind::Inside,
                    );
                    hint.text(
                        egui::pos2(screen_rect.center().x, 44.0 + rise),
                        egui::Align2::CENTER_CENTER,
                        "Select area  •  Drag to capture",
                        egui::FontId::proportional(13.0),
                        egui::Color32::WHITE,
                    );
                    if let Some(badge) = &self.screen_badge {
                        hint.text(
                            egui::pos2(screen_rect.center().x, 62.0 + rise),
                            egui::Align2::CENTER_CENTER,
                            format!("{badge}  •  Tab: next screen"),
                            egui::FontId::proportional(11.0),
                            egui::Color32::from_rgb(148, 163, 184),
                        );
                    }
                }

                // 3. Draw committed vector annotations
                for (idx, ann) in self.doc.items().iter().enumerate() {
                    let selected = self.selected_annotation_idx == Some(idx);
                    match self.fx.pop_in(ctx, ann) {
                        Some(t) => {
                            let mut fading = painter.clone();
                            fading.set_opacity(motion::ease_out(t));
                            draw_egui_annotation(&fading, &popped(ann, t), selected);
                        }
                        None => draw_egui_annotation(painter, ann, selected),
                    }
                }

                // 3b. Draw live in-progress annotation following the mouse cursor!
                if let Some(preview) = self.build_preview_annotation() {
                    draw_egui_annotation(painter, &preview, false);
                }

                // 4. Pointer interaction (selection handles, new selection, or annotation)
                let response = ui.interact(screen_rect, ui.id(), egui::Sense::click_and_drag());
                if let Some(pos) = response.interact_pointer_pos() {
                    let p = Point::new(pos.x, pos.y);
                    // A drag is only recognised once the pointer has travelled a few
                    // pixels, so what was grabbed is judged by where the button went down.
                    let origin = ctx
                        .input(|i| i.pointer.press_origin())
                        .map_or(p, |o| Point::new(o.x, o.y));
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
                    } else if !self.is_remote_editor
                        && (self.resizing_selection_handle.is_some()
                            || (response.drag_started()
                                && self.selection.and_then(|s| hit_selection_handle(s, origin)).is_some()))
                    {
                        if response.drag_started() {
                            self.resizing_selection_handle =
                                self.selection.and_then(|s| hit_selection_handle(s, origin));
                        } else if response.dragged()
                            && let (Some(handle), Some(sel)) =
                                (self.resizing_selection_handle, self.selection)
                        {
                            self.selection = Some(resize_selection_by_handle(sel, handle, p));
                        } else if response.drag_stopped() {
                            self.resizing_selection_handle = None;
                        }
                    } else if let Some(sel) = self.selection {
                        // Annotations live inside the selection: a gesture must begin
                        // there, and the pointer is held to its bounds while it lasts.
                        let begins = response.drag_started()
                            || response.clicked()
                            || response.secondary_clicked()
                            || response.double_clicked();
                        if !begins || sel.contains(origin) {
                            let clamp = |q: Point| {
                                Point::new(
                                    q.x.clamp(sel.x, sel.right()),
                                    q.y.clamp(sel.y, sel.bottom()),
                                )
                            };
                            self.handle_annotation_pointer(&response, clamp(p), clamp(origin));
                        }
                    }
                }

                // 4b. Resize cursor over (or while dragging) a selection handle
                if !self.is_remote_editor
                    && self.selecting_anchor.is_none()
                    && let Some(sel) = self.selection
                    && let Some(handle) = self.resizing_selection_handle.or_else(|| {
                        let hover = response.hover_pos()?;
                        hit_selection_handle(sel, Point::new(hover.x, hover.y))
                    })
                {
                    ctx.set_cursor_icon(handle.cursor());
                }

                // 5. 11x11 Pixel Loupe Magnifier + HEX color HUD near cursor (when selecting)
                if (self.selection.is_none() || self.selecting_anchor.is_some())
                    && let Some(hover) = ctx.pointer_hover_pos()
                {
                    let px = (hover.x * scale) as i32;
                    let py = (hover.y * scale) as i32;
                    if px >= 0 && py >= 0
                        && let Some(col) = self.frame.sample_pixel(px as u32, py as u32)
                    {
                        let hex = col.to_hex();
                        let hud_w = 148.0_f32;
                        let loupe_size = 88.0_f32;
                        let total_h = loupe_size + 30.0;
                        let base_x = (hover.x + 18.0).min(screen_rect.max.x - hud_w - 8.0);
                        let base_y = (hover.y + 18.0).min(screen_rect.max.y - total_h - 8.0);

                        // Background card
                        let card_rect = egui::Rect::from_min_size(
                            egui::pos2(base_x, base_y),
                            egui::vec2(hud_w, total_h),
                        );
                        painter.rect_filled(
                            card_rect,
                            8.0,
                            egui::Color32::from_rgba_unmultiplied(15, 23, 42, 238),
                        );
                        painter.rect_stroke(
                            card_rect,
                            8.0,
                            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(51, 65, 85)),
                            egui::StrokeKind::Inside,
                        );

                        // 11x11 zoomed pixel grid: one quad sampling the screenshot
                        // texture, whose NEAREST filter keeps every pixel a crisp cell.
                        let grid_origin = egui::pos2(base_x + (hud_w - loupe_size) * 0.5, base_y + 6.0);
                        let cell = 8.0_f32;
                        let img_w = self.frame.image.width() as i32;
                        let img_h = self.frame.image.height() as i32;
                        let (x0, y0) = ((px - 5).max(0), (py - 5).max(0));
                        let (x1, y1) = ((px + 6).min(img_w), (py + 6).min(img_h));
                        let cell_corner = |x: i32, y: i32| {
                            egui::pos2(
                                grid_origin.x + (x - (px - 5)) as f32 * cell,
                                grid_origin.y + (y - (py - 5)) as f32 * cell,
                            )
                        };
                        painter.image(
                            tex_id,
                            egui::Rect::from_min_max(cell_corner(x0, y0), cell_corner(x1, y1)),
                            egui::Rect::from_min_max(
                                egui::pos2(x0 as f32 / img_w as f32, y0 as f32 / img_h as f32),
                                egui::pos2(x1 as f32 / img_w as f32, y1 as f32 / img_h as f32),
                            ),
                            egui::Color32::WHITE,
                        );
                        // Center pixel crosshair
                        let center_cell = egui::Rect::from_min_size(
                            egui::pos2(grid_origin.x + 5.0 * cell, grid_origin.y + 5.0 * cell),
                            egui::vec2(cell, cell),
                        );
                        painter.rect_stroke(
                            center_cell,
                            0.0,
                            egui::Stroke::new(1.5_f32, egui::Color32::WHITE),
                            egui::StrokeKind::Outside,
                        );

                        // HEX & coordinates footer
                        let footer_y = base_y + loupe_size + 10.0;
                        painter.rect_filled(
                            egui::Rect::from_min_size(
                                egui::pos2(base_x + 8.0, footer_y),
                                egui::vec2(14.0, 14.0),
                            ),
                            3.0,
                            egui::Color32::from_rgb(col.r, col.g, col.b),
                        );
                        painter.text(
                            egui::pos2(base_x + 28.0, footer_y + 1.0),
                            egui::Align2::LEFT_TOP,
                            format!("{hex} [C]"),
                            egui::FontId::monospace(11.0),
                            egui::Color32::WHITE,
                        );
                    }
                }
            });

        // Status toast at top-center
        let now = Instant::now();
        let status_open = self
            .status
            .as_ref()
            .is_some_and(|s| s.until.is_none_or(|until| now < until));
        let status_t = self.fx.status.tick(ctx, status_open, motion::BASE);
        if !status_open && !self.fx.status.visible() {
            self.status = None;
        }
        if let Some(status) = &self.status {
            if status_open && let Some(until) = status.until {
                ctx.request_repaint_after(until - now);
            }
            motion::popover("CapX Toast", glass_frame(), status_t, false)
                .anchor(
                    egui::Align2::CENTER_TOP,
                    egui::vec2(0.0, 18.0 - 10.0 * (1.0 - status_t)),
                )
                .show(ctx, |ui| {
                    ui.set_opacity(status_t);
                    ui.horizontal(|ui| {
                        let (icon, _) =
                            ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                        let drawn = motion::progress_since(ctx, status.since, 0.0, 0.28)
                            .map_or(1.0, motion::ease_out);
                        let color = match status.tone {
                            Tone::Good => egui::Color32::from_rgb(134, 239, 172),
                            Tone::Busy => egui::Color32::from_rgb(199, 210, 254),
                            Tone::Bad => egui::Color32::from_rgb(252, 165, 165),
                        };
                        match status.tone {
                            Tone::Good => motion::check(ui.painter(), icon.center(), color, drawn),
                            Tone::Bad => motion::cross(ui.painter(), icon.center(), color, drawn),
                            Tone::Busy => motion::spinner(
                                ui.painter(),
                                icon.center(),
                                5.5,
                                color,
                                motion::loop_clock(ctx),
                            ),
                        }
                        ui.label(egui::RichText::new(&status.text).color(color));
                    });
                });
        }

        // 6. Compact Lightshot-style L-shaped Vector Toolbars (zero tofu boxes!)
        // Both bars glide out from the selection when the drag is released.
        let tools_t = self.fx.tools.tick(
            ctx,
            self.selection.is_some() && self.selecting_anchor.is_none(),
            motion::BASE,
        );
        if let Some(sel) = self.selection
            && self.selecting_anchor.is_none()
        {
            let screen_size = ctx.screen_rect().size();
            let compact_frame = egui::Frame::NONE
                .fill(egui::Color32::from_rgba_unmultiplied(15, 23, 42, 240))
                .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(51, 65, 85)))
                .corner_radius(8.0)
                .inner_margin(egui::Margin::same(4));
            let tools_slide = 10.0 * (1.0 - tools_t);

            // 6a. Slim Vertical Right Bar (bottom-aligned to sel.bottom(), ~38px wide!)
            let v_w = 38.0_f32;
            let v_h = 376.0_f32;
            let v_x = if sel.right() + v_w + 10.0 <= screen_size.x {
                sel.right() + 6.0
            } else if sel.x - v_w - 10.0 >= 6.0 {
                sel.x - v_w - 6.0
            } else {
                (sel.right() - v_w - 6.0).clamp(6.0, screen_size.x - v_w - 6.0)
            };
            let v_y = (sel.bottom() - v_h).clamp(6.0, (screen_size.y - v_h - 48.0).max(6.0));

            motion::popover("CapX Tools", compact_frame, tools_t, true)
                .fixed_pos(egui::pos2(v_x - tools_slide, v_y))
                .show(ctx, |ui| {
                    ui.set_opacity(tools_t);
                    ui.set_width(28.0);
                    ui.style_mut().spacing.item_spacing = egui::vec2(2.0, 3.0);
                    ui.vertical(|ui| {
                        for (tool, icon, tip) in [
                            (Tool::Select, VecIcon::Select, "Select / Move / Right-click Delete"),
                            (Tool::Arrow, VecIcon::Arrow, "Arrow"),
                            (Tool::Rect, VecIcon::Rect, "Rect"),
                            (Tool::Ellipse, VecIcon::Circle, "Circle"),
                            (Tool::Highlight, VecIcon::Highlight, "Highlight"),
                            (Tool::Pixelate, VecIcon::Mosaic, "Redact / Pixelate"),
                            (Tool::StepCounter, VecIcon::Step, "Step (1, 2, 3)"),
                            (Tool::Text, VecIcon::Text, "Text"),
                        ] {
                            if vec_icon_btn(ui, icon, self.active_tool == tool)
                                .on_hover_text(tip)
                                .clicked()
                            {
                                let prev_tool = self.active_tool;
                                self.active_tool = tool;
                                if tool == Tool::Highlight && prev_tool != Tool::Highlight {
                                    self.saved_color_before_highlight = Some(self.active_color);
                                    if self.active_color == Color::RED
                                        || self.active_color == Color::BLACK
                                    {
                                        self.active_color = Color::YELLOW;
                                    }
                                } else if prev_tool == Tool::Highlight && tool != Tool::Highlight {
                                    if let Some(prev_col) = self.saved_color_before_highlight.take() {
                                        self.active_color = prev_col;
                                    }
                                }
                            }
                        }

                        // Active color + stroke width swatch button (opens compact popover)
                        let (c_rect, c_resp) = ui.allocate_exact_size(
                            egui::vec2(28.0, 26.0),
                            egui::Sense::click(),
                        );
                        let swatch_press = motion::state_t(
                            ui.ctx(),
                            c_resp.id.with("press"),
                            c_resp.is_pointer_button_down_on(),
                        );
                        let swatch = c_rect.shrink(4.0 + swatch_press);
                        ui.painter().rect_filled(
                            swatch,
                            4.0,
                            egui::Color32::from_rgb(
                                self.active_color.r,
                                self.active_color.g,
                                self.active_color.b,
                            ),
                        );
                        ui.painter().rect_stroke(
                            swatch,
                            4.0,
                            egui::Stroke::new(1.2_f32, egui::Color32::WHITE),
                            egui::StrokeKind::Outside,
                        );
                        if c_resp.on_hover_text("Color & Stroke Size (S/M/L)").clicked() {
                            self.show_style_popup = !self.show_style_popup;
                            if self.show_style_popup {
                                let px = if v_x - 160.0 >= 8.0 {
                                    v_x - 156.0
                                } else {
                                    v_x + v_w + 6.0
                                };
                                self.style_popup_pos = Some(egui::pos2(px, c_rect.top() - 40.0));
                            }
                        }

                        if vec_icon_btn(ui, VecIcon::Undo, false)
                            .on_hover_text("Undo (Ctrl+Z)")
                            .clicked()
                        {
                            self.doc.undo();
                        }
                    });
                });

            // 6b. Compact Horizontal Bottom Action Bar (right-aligned to sel.right())
            let h_w = 472.0_f32.min(screen_size.x - 16.0);
            let h_h = 36.0_f32;
            let h_x = (sel.right() - h_w).clamp(6.0, (screen_size.x - h_w - 6.0).max(6.0));
            let h_y = if sel.bottom() + h_h + 10.0 <= screen_size.y {
                sel.bottom() + 6.0
            } else if sel.y - h_h - 10.0 >= 6.0 {
                sel.y - h_h - 6.0
            } else {
                (sel.bottom() - h_h - 8.0).clamp(6.0, screen_size.y - h_h - 8.0)
            };

            motion::popover("CapX Actions", compact_frame, tools_t, true)
                .fixed_pos(egui::pos2(h_x, h_y - tools_slide))
                .show(ctx, |ui| {
                    ui.set_opacity(tools_t);
                    ui.style_mut().spacing.item_spacing = egui::vec2(4.0, 2.0);
                    ui.horizontal(|ui| {
                        if self.selected_annotation_idx.is_some()
                            && vec_icon_btn(ui, VecIcon::Trash, false)
                                .on_hover_text("Delete selected")
                                .clicked()
                        {
                            self.delete_selected_annotation();
                        }
                        if vec_icon_btn(ui, VecIcon::Beautify, self.beautify.enabled)
                            .on_hover_text("Beautify (rounded + shadow + aurora)")
                            .clicked()
                        {
                            self.beautify.enabled = !self.beautify.enabled;
                        }

                        let proj_name = &self.config.registry.active().name;
                        let proj_label = match self.expires_in_hours {
                            None => proj_name.clone(),
                            Some(1) => format!("{proj_name} · 1h"),
                            Some(24) => format!("{proj_name} · 24h"),
                            _ => format!("{proj_name} · 7d"),
                        };
                        let proj_resp = dark_pill_btn(ui, &proj_label, self.show_project_popup)
                            .on_hover_text("Switch project or set link expiry");
                        if proj_resp.clicked() {
                            self.show_project_popup = !self.show_project_popup;
                            if self.show_project_popup {
                                let btn_rect = proj_resp.rect;
                                let pop_w = 276.0_f32;
                                let pop_h = 240.0_f32;
                                let max_x = (v_x - pop_w - 8.0).max(8.0);
                                let px = (btn_rect.left() - 20.0).clamp(8.0, max_x);
                                let py = if btn_rect.top() - pop_h - 10.0 >= 8.0 {
                                    btn_rect.top() - pop_h - 8.0
                                } else {
                                    (btn_rect.bottom() + 8.0)
                                        .clamp(8.0, (screen_size.y - pop_h - 8.0).max(8.0))
                                };
                                self.project_popup_pos = Some(egui::pos2(px, py));
                            }
                        }

                        if vec_icon_btn(ui, VecIcon::Copy, false)
                            .on_hover_text("Copy to clipboard (Ctrl+C) · Save (Ctrl+S)")
                            .clicked()
                            && let Some(close) = self.copy_to_clipboard(scale)
                        {
                            outcome = close;
                        }
                        if dark_pill_btn(ui, "OCR", false)
                            .on_hover_text("Extract & copy text offline (O)")
                            .clicked()
                        {
                            self.start_ocr_copy(ctx, scale);
                        }
                        if dark_pill_btn(ui, "PII", false)
                            .on_hover_text("Auto-redact emails, API keys & phones")
                            .clicked()
                        {
                            self.start_auto_redact_pii(ctx, scale);
                        }
                        if dark_pill_btn(ui, "Pin", false)
                            .on_hover_text("Pin floating window on screen (P)")
                            .clicked()
                            && let Ok(img) = self.render_selected_region(scale)
                        {
                            outcome = OverlayOutcome::Pin { image: img };
                        }
                        if dark_pill_btn(ui, "Rec", false)
                            .on_hover_text("Record GIF / MP4 of selected region (R)")
                            .clicked()
                        {
                            outcome = self.start_record_outcome(sel, scale);
                        }
                        if Btn::new("Upload")
                            .fg(egui::Color32::WHITE)
                            .min_size(egui::vec2(58.0, 26.0))
                            .fill(egui::Color32::from_rgb(16, 185, 129))
                            .busy(self.job_rx.is_some())
                            .show(ui)
                            .on_hover_text("Upload to myday.io.vn (Ctrl+U)")
                            .clicked()
                            && let Some(close) = self.start_upload_to_myday(ctx, scale)
                        {
                            outcome = close;
                        }
                        if vec_icon_btn(ui, VecIcon::Close, false)
                            .on_hover_text("Close (Esc)")
                            .clicked()
                        {
                            outcome = OverlayOutcome::Close { toast: None };
                        }
                    });
                });
        }

        let style_t = self.fx.style.tick(ctx, self.show_style_popup, motion::FAST);
        if self.fx.style.visible() {
            let sp_pos = self.style_popup_pos.unwrap_or(egui::pos2(100.0, 100.0));
            motion::popover("CapX Style", glass_frame(), style_t, self.show_style_popup)
                .fixed_pos(sp_pos + egui::vec2(8.0 * (1.0 - style_t), 0.0))
                .show(ctx, |ui| {
                    ui.set_opacity(style_t);
                    ui.horizontal(|ui| {
                        for col in [
                            Color::RED,
                            Color::YELLOW,
                            Color::GREEN,
                            Color::BLUE,
                            Color::WHITE,
                            Color::BLACK,
                        ] {
                            let is_cur = self.active_color == col;
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(18.0, 18.0),
                                egui::Sense::click(),
                            );
                            // The current colour sits larger; the others swell under the pointer.
                            let cur = motion::state_t(ctx, resp.id.with("cur"), is_cur);
                            let grow = cur.max(0.6 * motion::state_t(ctx, resp.id.with("hover"), resp.hovered()));
                            ui.painter().circle_filled(
                                rect.center(),
                                motion::lerp(6.0, 7.5, grow),
                                egui::Color32::from_rgb(col.r, col.g, col.b),
                            );
                            ui.painter().circle_stroke(
                                rect.center(),
                                motion::lerp(6.5, 8.5, grow),
                                egui::Stroke::new(
                                    motion::lerp(1.0, 1.8, cur),
                                    motion::mix(
                                        egui::Color32::from_rgb(100, 116, 139),
                                        egui::Color32::WHITE,
                                        cur,
                                    ),
                                ),
                            );
                            if resp.clicked() {
                                self.active_color = col;
                                self.show_style_popup = false;
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        for (w, lbl) in [(2.0_f32, "S"), (4.0_f32, "M"), (7.0_f32, "L")] {
                            let active = (self.stroke_width - w).abs() < 0.5;
                            if dark_pill_btn(ui, lbl, active).clicked() {
                                self.stroke_width = w;
                                self.show_style_popup = false;
                            }
                        }
                    });
                });
        }

        let project_t = self.fx.project.tick(ctx, self.show_project_popup, motion::BASE);
        if self.fx.project.visible() {
            let pop_pos = self.project_popup_pos.unwrap_or(egui::pos2(24.0, 24.0));
            motion::popover(
                "Select or Create Project",
                glass_frame(),
                project_t,
                self.show_project_popup,
            )
                .fixed_pos(pop_pos + egui::vec2(0.0, 10.0 * (1.0 - project_t)))
                .show(ctx, |ui| {
                    ui.set_opacity(project_t);
                    ui.set_width(256.0);
                    ui.visuals_mut().extreme_bg_color = egui::Color32::from_rgb(30, 41, 59);
                    ui.visuals_mut().widgets.inactive.bg_stroke =
                        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(71, 85, 105));

                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Switch Project")
                                .strong()
                                .size(13.5)
                                .color(egui::Color32::WHITE),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if vec_icon_btn(ui, VecIcon::Close, false).clicked() {
                                self.show_project_popup = false;
                            }
                        });
                    });
                    ui.add_space(4.0);
                    ui.separator();
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Link Expiry:")
                                .size(11.5)
                                .color(egui::Color32::from_rgb(148, 163, 184)),
                        );
                        for (val, lbl) in [
                            (None, "Never"),
                            (Some(1_u32), "1h"),
                            (Some(24_u32), "24h"),
                            (Some(168_u32), "7d"),
                        ] {
                            let active = self.expires_in_hours == val;
                            if dark_pill_btn(ui, lbl, active).clicked() {
                                self.expires_in_hours = val;
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.separator();
                    ui.add_space(4.0);

                    let projects: Vec<(String, String, bool)> = self
                        .config
                        .registry
                        .projects
                        .iter()
                        .map(|p| (p.slug.clone(), p.name.clone(), p.remote_project_id.is_some()))
                        .collect();

                    egui::ScrollArea::vertical().max_height(155.0).show(ui, |ui| {
                        ui.style_mut().spacing.item_spacing = egui::vec2(4.0, 4.0);
                        for (slug, name, is_remote) in projects {
                            let is_active = self.config.registry.active_slug == slug;
                            let (row_rect, row_resp) = ui.allocate_exact_size(
                                egui::vec2(248.0, 30.0),
                                egui::Sense::click(),
                            );
                            // Keyed by project, so the highlight glides from
                            // the old choice to the new one.
                            let row_id = egui::Id::new(("capx_project_row", &slug));
                            let active_t = motion::state_t(ctx, row_id.with("active"), is_active);
                            let hover_t = motion::state_t(ctx, row_id.with("hover"), row_resp.hovered());
                            let bg = motion::mix(
                                motion::mix(
                                    egui::Color32::from_rgb(30, 41, 59),
                                    egui::Color32::from_rgb(51, 65, 85),
                                    hover_t,
                                ),
                                egui::Color32::from_rgb(37, 99, 235),
                                active_t,
                            );
                            ui.painter().rect_filled(row_rect, 7.0, bg);

                            // Crisp active dot indicator (no Unicode tofu box!)
                            let dot_pos = egui::pos2(row_rect.left() + 14.0, row_rect.center().y);
                            if is_active {
                                ui.painter().circle_filled(dot_pos, 4.0, egui::Color32::from_rgb(134, 239, 172));
                            } else {
                                ui.painter().circle_stroke(
                                    dot_pos,
                                    3.5,
                                    egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(100, 116, 139)),
                                );
                            }

                            ui.painter().text(
                                egui::pos2(row_rect.left() + 26.0, row_rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                &name,
                                egui::FontId::proportional(13.0),
                                egui::Color32::WHITE,
                            );

                            let tag = if is_remote { "Cloud" } else { "Local" };
                            ui.painter().text(
                                egui::pos2(row_rect.right() - 10.0, row_rect.center().y),
                                egui::Align2::RIGHT_CENTER,
                                tag,
                                egui::FontId::proportional(10.5),
                                if is_active {
                                    egui::Color32::from_rgb(191, 219, 254)
                                } else {
                                    egui::Color32::from_rgb(148, 163, 184)
                                },
                            );

                            if row_resp.clicked() {
                                self.config.registry.set_active(&slug);
                                let _ = self.config.save(&AppConfig::default_config_path());
                                self.show_project_popup = false;
                            }
                        }
                    });

                    ui.add_space(4.0);
                    ui.separator();
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Link Expiry:")
                                .size(11.5)
                                .color(egui::Color32::from_rgb(148, 163, 184)),
                        );
                        for (val, lbl) in [
                            (None, "Never"),
                            (Some(1_u32), "1h"),
                            (Some(24_u32), "24h"),
                            (Some(168_u32), "7d"),
                        ] {
                            let active = self.expires_in_hours == val;
                            if dark_pill_btn(ui, lbl, active).clicked() {
                                self.expires_in_hours = val;
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.separator();
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let edit = egui::TextEdit::singleline(&mut self.new_project_name)
                            .hint_text(
                                egui::RichText::new("New project...")
                                    .color(egui::Color32::from_rgb(148, 163, 184)),
                            )
                            .desired_width(170.0)
                            .margin(egui::Margin::symmetric(8, 6))
                            .text_color(egui::Color32::WHITE);
                        let resp = ui.add(edit);
                        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let create_btn = Btn::new("+ Create")
                            .fg(egui::Color32::WHITE)
                            .min_size(egui::vec2(68.0, 28.0))
                            .fill(egui::Color32::from_rgb(16, 185, 129));
                        if (create_btn.show(ui).clicked() || enter)
                            && !self.new_project_name.trim().is_empty()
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

        let token_t = self.fx.token.tick(ctx, self.show_token_popup, motion::BASE);
        if self.fx.token.visible() {
            motion::popover("CapX Server & Token", glass_frame(), token_t, self.show_token_popup)
                .anchor(
                    egui::Align2::CENTER_CENTER,
                    egui::vec2(0.0, 12.0 * (1.0 - token_t)),
                )
                .show(ctx, |ui| {
                    ui.set_opacity(token_t);
                    ui.set_width(320.0);
                    ui.visuals_mut().extreme_bg_color = egui::Color32::from_rgb(30, 41, 59);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Server & API Token")
                                .strong()
                                .size(13.5)
                                .color(egui::Color32::WHITE),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if vec_icon_btn(ui, VecIcon::Close, false).clicked() {
                                self.show_token_popup = false;
                            }
                        });
                    });
                    ui.separator();
                    ui.label(
                        egui::RichText::new("Server URL")
                            .size(11.5)
                            .color(egui::Color32::from_rgb(148, 163, 184)),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.server_input)
                            .desired_width(305.0)
                            .text_color(egui::Color32::WHITE),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new("API Token (CAPX_API_SECRET)")
                            .size(11.5)
                            .color(egui::Color32::from_rgb(148, 163, 184)),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.token_input)
                            .password(true)
                            .hint_text("Paste token...")
                            .desired_width(305.0)
                            .text_color(egui::Color32::WHITE),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let save_btn = Btn::new("Save Token")
                            .fg(egui::Color32::WHITE)
                            .fill(egui::Color32::from_rgb(16, 185, 129));
                        if save_btn.show(ui).clicked() && !self.token_input.trim().is_empty() {
                            self.config.server_url = self.server_input.trim().to_string();
                            self.config.api_token = Some(self.token_input.trim().to_string());
                            let _ = self.config.save(&AppConfig::default_config_path());
                            self.show_token_popup = false;
                            self.say(Tone::Good, "Saved API token");
                        }
                        if dark_pill_btn(ui, "Cancel", false).clicked() {
                            self.show_token_popup = false;
                        }
                    });
                });
        }

        let text_t = self.fx.text.tick(ctx, self.pending_text_pos.is_some(), motion::FAST);
        if self.pending_text_pos.is_none() {
            self.fx.text.snap(false);
        }
        if let Some(pos) = self.pending_text_pos {
            motion::popover("Add Text", glass_frame(), text_t, true)
                .fixed_pos(egui::pos2(pos.x, pos.y + 6.0 * (1.0 - text_t)))
                .show(ctx, |ui| {
                    ui.set_opacity(text_t);
                    ui.visuals_mut().extreme_bg_color = egui::Color32::from_rgb(30, 41, 59);
                    ui.horizontal(|ui| {
                        let edit = egui::TextEdit::singleline(&mut self.pending_text_buf)
                            .desired_width(180.0)
                            .text_color(egui::Color32::WHITE);
                        let resp = ui.add(edit);
                        resp.request_focus();
                        let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if (dark_pill_btn(ui, "OK", true).clicked() || enter_pressed)
                            && !self.pending_text_buf.trim().is_empty()
                        {
                            let content = std::mem::take(&mut self.pending_text_buf);
                            if let Some(edit_idx) = self.pending_text_edit_idx.take()
                                && let Some(before) = self.doc.items().get(edit_idx).cloned()
                            {
                                let mut after = before.clone();
                                if let AnnotationKind::Text { content: ref mut c, .. } = after.kind
                                {
                                    *c = content;
                                }
                                self.doc.apply(EditCommand::Update { before, after });
                            } else {
                                let font_size = if self.stroke_width <= 2.0 {
                                    18.0
                                } else if self.stroke_width <= 4.0 {
                                    28.0
                                } else {
                                    42.0
                                };
                                let label = Annotation::new(
                                    AnnotationKind::Text {
                                        position: pos,
                                        content,
                                        font_size,
                                    },
                                    StrokeStyle {
                                        color: self.active_color,
                                        width: self.stroke_width,
                                    },
                                );
                                self.fx.births.push((label.id.as_u128(), Instant::now(), 0.0));
                                self.doc.apply(EditCommand::Add(label));
                            }
                            self.pending_text_pos = None;
                        }
                        if dark_pill_btn(ui, "Cancel", false).clicked() {
                            self.pending_text_buf.clear();
                            self.pending_text_pos = None;
                            self.pending_text_edit_idx = None;
                        }
                    });
                });
        }

        outcome
    }
}

impl CapxOverlayApp {
    /// `p` is where the pointer is now, `origin` where the button went down.
    fn handle_annotation_pointer(&mut self, response: &egui::Response, p: Point, origin: Point) {
        let style = StrokeStyle {
            color: self.active_color,
            width: self.stroke_width,
        };

        if self.active_tool == Tool::Select {
            if response.secondary_clicked()
                && let Some(pos) = response.interact_pointer_pos()
                && let Some(idx) = self
                    .doc
                    .items()
                    .iter()
                    .rposition(|a| a.hit_test(Point::new(pos.x, pos.y), 8.0))
                && let Some(removed) = self.doc.items().get(idx).cloned()
            {
                self.doc.apply(EditCommand::Delete {
                    index: idx,
                    annotation: removed,
                });
                self.selected_annotation_idx = None;
                return;
            }
            if response.double_clicked()
                && let Some(idx) = self
                    .doc
                    .items()
                    .iter()
                    .rposition(|a| a.hit_test(p, 10.0))
                && let Some(Annotation {
                    kind: AnnotationKind::Text { position, content, .. },
                    ..
                }) = self.doc.items().get(idx)
            {
                self.pending_text_pos = Some(*position);
                self.pending_text_buf = content.clone();
                self.pending_text_edit_idx = Some(idx);
                return;
            }
            if response.clicked() {
                self.selected_annotation_idx = self
                    .doc
                    .items()
                    .iter()
                    .rposition(|a| a.hit_test(p, 10.0));
            }
            if response.drag_started() {
                // A drag is reported only after the pointer has travelled, by
                // which time it has left the small handle it pressed on. What
                // was grabbed is decided by where the button went down.
                if let Some(idx) = self.selected_annotation_idx
                    && let Some(ann) = self.doc.items().get(idx)
                    && let Some(handle) = hit_ann_handle(ann, origin)
                {
                    self.resizing_ann_handle = Some(handle);
                    self.ann_before_edit = Some(ann.clone());
                    self.doc.set_live(apply_ann_handle_drag(ann.clone(), handle, p));
                    return;
                }
                self.selected_annotation_idx = self
                    .doc
                    .items()
                    .iter()
                    .rposition(|a| a.hit_test(origin, 10.0));
                if let Some(idx) = self.selected_annotation_idx
                    && let Some(ann) = self.doc.items().get(idx)
                {
                    self.ann_before_edit = Some(ann.clone());
                }
                // Measured from the press, so the first stretch of the drag
                // moves the annotation too.
                self.drag_last_pos = Some(origin);
            } else if response.dragged() {
                if let (Some(idx), Some(handle)) =
                    (self.selected_annotation_idx, self.resizing_ann_handle)
                    && let Some(ann) = self.doc.items().get(idx).cloned()
                {
                    self.doc.set_live(apply_ann_handle_drag(ann, handle, p));
                } else if let (Some(idx), Some(last)) =
                    (self.selected_annotation_idx, self.drag_last_pos)
                    && let Some(mut moved) = self.doc.items().get(idx).cloned()
                {
                    moved.translate(p.x - last.x, p.y - last.y);
                    self.doc.set_live(moved);
                    self.drag_last_pos = Some(p);
                }
            } else if response.drag_stopped() {
                self.drag_last_pos = None;
                self.resizing_ann_handle = None;
                // The whole drag becomes one undo step.
                if let Some(before) = self.ann_before_edit.take() {
                    self.doc.commit_edit(before);
                }
            }
            return;
        }

        if self.active_tool == Tool::StepCounter && response.clicked() {
            let num = self.doc.next_step_number();
            let step = Annotation::new(
                AnnotationKind::StepCounter {
                    center: p,
                    number: num,
                    radius: 14.0,
                },
                style,
            );
            self.fx.births.push((step.id.as_u128(), Instant::now(), 0.0));
            self.doc.apply(EditCommand::Add(step));
            return;
        }

        if self.active_tool == Tool::Text && response.clicked() {
            self.pending_text_pos = Some(p);
            self.pending_text_buf.clear();
            return;
        }

        if response.drag_started() {
            self.drawing_start = Some(p);
            self.drawing_current = Some(p);
            if self.active_tool == Tool::Freehand {
                self.freehand_points = vec![p];
            }
        } else if response.dragged() && self.drawing_start.is_some() {
            self.drawing_current = Some(p);
            if self.active_tool == Tool::Freehand {
                self.freehand_points.push(p);
            }
        } else if response.drag_stopped()
            && let Some(start) = self.drawing_start.take()
        {
            self.drawing_current = None;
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
        AnnotationKind::Line { start, end } => {
            painter.line_segment([egui::pos2(start.x, start.y), egui::pos2(end.x, end.y)], stroke);
        }
        AnnotationKind::Arrow { start, end } => {
            if let Some(poly) = skitch_arrow_polygon(*start, *end, ann.style.width) {
                let pts: Vec<egui::Pos2> = poly.iter().map(|p| egui::pos2(p.x, p.y)).collect();
                // Draw white outer halo first, then two guaranteed-convex pieces (shaft + head)
                painter.add(egui::Shape::closed_line(
                    pts.clone(),
                    egui::Stroke::new(3.0_f32, egui::Color32::WHITE),
                ));
                let shaft = vec![pts[0], pts[1], pts[5], pts[6]];
                let head = vec![pts[2], pts[3], pts[4]];
                painter.add(egui::Shape::convex_polygon(shaft, c, egui::Stroke::NONE));
                painter.add(egui::Shape::convex_polygon(head, c, egui::Stroke::NONE));
            }
        }
        AnnotationKind::Rect { rect, .. } => {
            let r = egui::Rect::from_min_size(
                egui::pos2(rect.x, rect.y),
                egui::vec2(rect.width, rect.height),
            );
            painter.rect_stroke(
                r,
                4.0,
                egui::Stroke::new(stroke.width + 2.5, egui::Color32::from_white_alpha(200)),
                egui::StrokeKind::Middle,
            );
            painter.rect_stroke(r, 4.0, stroke, egui::StrokeKind::Middle);
        }
        AnnotationKind::Ellipse { rect, .. } => {
            let center = egui::pos2(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
            let rx = (rect.width * 0.5).max(1.0);
            let ry = (rect.height * 0.5).max(1.0);
            let pts: Vec<egui::Pos2> = (0..64)
                .map(|i| {
                    let t = (i as f32) * std::f32::consts::TAU / 64.0;
                    egui::pos2(center.x + rx * t.cos(), center.y + ry * t.sin())
                })
                .collect();
            painter.add(egui::Shape::closed_line(
                pts.clone(),
                egui::Stroke::new(stroke.width + 2.5, egui::Color32::from_white_alpha(200)),
            ));
            painter.add(egui::Shape::closed_line(pts, stroke));
        }
        AnnotationKind::Highlight { rect } => {
            let r = egui::Rect::from_min_size(
                egui::pos2(rect.x, rect.y),
                egui::vec2(rect.width, rect.height),
            );
            painter.rect_filled(
                r,
                4.0,
                egui::Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 115),
            );
        }
        AnnotationKind::Blur { rect, .. } => {
            let r = egui::Rect::from_min_size(
                egui::pos2(rect.x, rect.y),
                egui::vec2(rect.width, rect.height),
            );
            painter.rect_filled(r, 4.0, egui::Color32::from_black_alpha(130));
            painter.rect_stroke(
                r,
                4.0,
                egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(80)),
                egui::StrokeKind::Middle,
            );
        }
        AnnotationKind::Pixelate { rect, .. } => {
            let r = egui::Rect::from_min_size(
                egui::pos2(rect.x, rect.y),
                egui::vec2(rect.width, rect.height),
            );
            painter.rect_filled(r, 2.0, egui::Color32::from_black_alpha(110));
            // Draw mosaic grid preview so Mosaic is visually distinct from Blur
            let step = 10.0_f32;
            let grid_stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(45));
            let mut gx = r.min.x + step;
            while gx < r.max.x {
                painter.line_segment([egui::pos2(gx, r.min.y), egui::pos2(gx, r.max.y)], grid_stroke);
                gx += step;
            }
            let mut gy = r.min.y + step;
            while gy < r.max.y {
                painter.line_segment([egui::pos2(r.min.x, gy), egui::pos2(r.max.x, gy)], grid_stroke);
                gy += step;
            }
            painter.rect_stroke(
                r,
                2.0,
                egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(90)),
                egui::StrokeKind::Middle,
            );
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
            painter.circle_stroke(
                pos,
                *radius,
                egui::Stroke::new(2.0_f32, egui::Color32::WHITE),
            );
            painter.text(
                pos + egui::vec2(0.0, 0.5),
                egui::Align2::CENTER_CENTER,
                number.to_string(),
                egui::FontId::proportional((*radius * 1.05).max(12.0)),
                egui::Color32::WHITE,
            );
        }
        AnnotationKind::Text {
            position,
            content,
            font_size,
        } => {
            let font = egui::FontId::proportional(*font_size);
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
                painter.text(
                    egui::pos2(position.x + ox, position.y + oy),
                    egui::Align2::LEFT_TOP,
                    content,
                    font.clone(),
                    egui::Color32::WHITE,
                );
            }
            // Subtle bold pass on foreground text
            for (ox, oy) in [(0.0_f32, 0.0), (0.4, 0.0)] {
                painter.text(
                    egui::pos2(position.x + ox, position.y + oy),
                    egui::Align2::LEFT_TOP,
                    content,
                    font.clone(),
                    c,
                );
            }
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

        let handle_pts: Vec<egui::Pos2> = match &ann.kind {
            AnnotationKind::Arrow { start, end } | AnnotationKind::Line { start, end } => {
                vec![egui::pos2(start.x, start.y), egui::pos2(end.x, end.y)]
            }
            _ => vec![
                egui::pos2(b.x, b.y),
                egui::pos2(b.right(), b.y),
                egui::pos2(b.right(), b.bottom()),
                egui::pos2(b.x, b.bottom()),
            ],
        };
        for hp in handle_pts {
            painter.circle_filled(hp, 4.5, egui::Color32::WHITE);
            painter.circle_stroke(
                hp,
                4.5,
                egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(37, 99, 235)),
            );
        }
    }
}

fn hit_selection_handle(sel: Rect, p: Point) -> Option<SelectionHandle> {
    let handles = [
        (SelectionHandle::TL, Point::new(sel.x, sel.y)),
        (SelectionHandle::T, Point::new(sel.x + sel.width * 0.5, sel.y)),
        (SelectionHandle::TR, Point::new(sel.right(), sel.y)),
        (SelectionHandle::R, Point::new(sel.right(), sel.y + sel.height * 0.5)),
        (SelectionHandle::BR, Point::new(sel.right(), sel.bottom())),
        (SelectionHandle::B, Point::new(sel.x + sel.width * 0.5, sel.bottom())),
        (SelectionHandle::BL, Point::new(sel.x, sel.bottom())),
        (SelectionHandle::L, Point::new(sel.x, sel.y + sel.height * 0.5)),
    ];
    handles
        .into_iter()
        .find(|(_, hp)| p.distance_to(*hp) <= 10.0)
        .map(|(h, _)| h)
}

fn resize_selection_by_handle(sel: Rect, handle: SelectionHandle, p: Point) -> Rect {
    let (mut l, mut t, mut r, mut b) = (sel.x, sel.y, sel.right(), sel.bottom());
    match handle {
        SelectionHandle::TL => {
            l = p.x;
            t = p.y;
        }
        SelectionHandle::T => t = p.y,
        SelectionHandle::TR => {
            r = p.x;
            t = p.y;
        }
        SelectionHandle::R => r = p.x,
        SelectionHandle::BR => {
            r = p.x;
            b = p.y;
        }
        SelectionHandle::B => b = p.y,
        SelectionHandle::BL => {
            l = p.x;
            b = p.y;
        }
        SelectionHandle::L => l = p.x,
    }
    Rect::from_points(Point::new(l, t), Point::new(r, b))
}

fn hit_ann_handle(ann: &Annotation, p: Point) -> Option<AnnHandle> {
    let b = ann.bounding_box();
    let candidates: Vec<(AnnHandle, Point)> = match &ann.kind {
        AnnotationKind::Arrow { start, end } | AnnotationKind::Line { start, end } => {
            vec![(AnnHandle::Start, *start), (AnnHandle::End, *end)]
        }
        _ => vec![
            (AnnHandle::TL, Point::new(b.x, b.y)),
            (AnnHandle::TR, Point::new(b.right(), b.y)),
            (AnnHandle::BR, Point::new(b.right(), b.bottom())),
            (AnnHandle::BL, Point::new(b.x, b.bottom())),
        ],
    };
    candidates
        .into_iter()
        .find(|(_, hp)| p.distance_to(*hp) <= 10.0)
        .map(|(h, _)| h)
}

fn apply_ann_handle_drag(mut ann: Annotation, handle: AnnHandle, p: Point) -> Annotation {
    match &mut ann.kind {
        AnnotationKind::Arrow { start, end } | AnnotationKind::Line { start, end } => match handle {
            AnnHandle::Start => *start = p,
            AnnHandle::End => *end = p,
            _ => {}
        },
        AnnotationKind::Rect { rect, .. }
        | AnnotationKind::Ellipse { rect, .. }
        | AnnotationKind::Highlight { rect }
        | AnnotationKind::Blur { rect, .. }
        | AnnotationKind::Pixelate { rect, .. } => {
            let anchor = match handle {
                AnnHandle::TL => Point::new(rect.right(), rect.bottom()),
                AnnHandle::TR => Point::new(rect.x, rect.bottom()),
                AnnHandle::BR => Point::new(rect.x, rect.y),
                AnnHandle::BL => Point::new(rect.right(), rect.y),
                _ => Point::new(rect.x, rect.y),
            };
            *rect = Rect::from_points(anchor, p);
        }
        AnnotationKind::StepCounter { center, radius, .. } => {
            *radius = center.distance_to(p).clamp(10.0, 48.0);
        }
        AnnotationKind::Text {
            position,
            font_size,
            ..
        } => {
            let dist = (p.y - position.y).abs().max(12.0);
            *font_size = (dist * 0.7).clamp(12.0, 72.0);
        }
        AnnotationKind::Freehand { .. } => {}
    }
    ann
}
