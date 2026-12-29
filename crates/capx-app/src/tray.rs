use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use capx_capture::{MonitorInfo, RegionRecorder, cursor_position, monitor_at_cursor};
use capx_sync::{DropItem, updater};
use eframe::egui;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::capture_worker::{CaptureWorker, Shot, ShotMsg};
use crate::config_cache::ConfigCache;
use crate::drop_ui::{
    DropPaletteState, PaletteOutcome, current_device_name, drop_clipboard_in_background,
};
use crate::overlay::{CapxOverlayApp, ExportQueue, OverlayOutcome};
use crate::motion;
use crate::placement::{NativeRect, Placement, Reveal};
use crate::recorder_ui::{
    ActiveRecording, PreviewOutcome, RecordingControlAction, RecordingPreviewState,
};
use crate::toast::{Toast, ToastView};

#[derive(Debug)]
pub enum TrayMsg {
    Capture,
    Shot(ShotMsg),
    DropClipboard,
    /// A file sent from Explorer began uploading.
    #[cfg(windows)]
    FileDropStarted(String),
    OpenDropPalette,
    DropsSynced(Vec<DropItem>),
    /// This device just created a drop; list it without waiting for a sync.
    DropCreated(DropItem),
    /// A background recording export failed; reopen its preview.
    ExportFailed(Box<RecordingPreviewState>, String),
    OpenFolder,
    OpenSettings,
    ToggleAutostart,
    CheckUpdate,
    Relaunch(PathBuf),
    Toast(Toast),
    Quit,
}

struct PinnedWindow {
    id: egui::ViewportId,
    width: u32,
    height: u32,
    zoom: f32,
    texture: Option<egui::TextureHandle>,
    raw_rgba: Vec<u8>,
    pinned_at: Instant,
    reveal: Reveal,
}

/// The screens of one capture press. Slots fill in as the worker delivers
/// them; the screen under the cursor always arrives first.
struct CaptureSession {
    generation: u64,
    shots: Vec<Option<Shot>>,
    active: usize,
}

impl CaptureSession {
    fn screen_at(&self, x: i32, y: i32) -> Option<usize> {
        self.shots
            .iter()
            .position(|s| s.as_ref().is_some_and(|s| s.frame.monitor.contains(x, y)))
    }

    /// Nearest captured screen walking `step` (±1) from the active one.
    fn neighbour(&self, step: i32) -> Option<usize> {
        let len = self.shots.len() as i32;
        (1..len)
            .map(|k| (self.active as i32 + step * k).rem_euclid(len) as usize)
            .find(|i| self.shots[*i].is_some())
    }
}

/// Measures hotkey-to-visible latency. Enable with `RUST_LOG=capx::latency=debug`.
#[derive(Default)]
struct LatencyProbe {
    started: Option<Instant>,
    shown_frames: u32,
}

impl LatencyProbe {
    fn start(&mut self) {
        self.started = Some(Instant::now());
        self.shown_frames = 0;
    }

    fn elapsed_ms(&self) -> Option<f64> {
        self.started.map(|t| t.elapsed().as_secs_f64() * 1000.0)
    }

    fn first_shot_ready(&self) {
        if let Some(ms) = self.elapsed_ms() {
            tracing::debug!(target: "capx::latency", "first shot ready after {ms:.1}ms");
        }
    }

    /// Call on every overlay frame after the window was told to appear. The
    /// window turns visible only once that frame ends, so the second such
    /// frame is the first one on screen; its start time is the latency.
    fn shown_frame(&mut self, ctx: &egui::Context) -> Option<f64> {
        let ms = self.elapsed_ms()?;
        self.shown_frames += 1;
        if self.shown_frames == 1 {
            ctx.request_repaint();
            return None;
        }
        self.started = None;
        tracing::debug!(target: "capx::latency", "overlay visible after {ms:.1}ms");
        Some(ms)
    }
}

/// `CAPX_BENCH_CAPTURES=N capx tray` opens and closes the overlay N times,
/// prints the hotkey-to-visible latency of each run, then exits.
struct CaptureBench {
    remaining: u32,
    samples: Vec<f64>,
    close_at: Option<Instant>,
    next_at: Instant,
}

impl CaptureBench {
    fn from_env() -> Option<Self> {
        let runs: u32 = std::env::var("CAPX_BENCH_CAPTURES").ok()?.parse().ok()?;
        Some(Self {
            remaining: runs,
            samples: Vec::new(),
            close_at: None,
            next_at: Instant::now() + Duration::from_secs(2),
        })
    }

    fn report(&self) {
        let mut sorted = self.samples.clone();
        sorted.sort_by(f64::total_cmp);
        let runs: Vec<String> = self.samples.iter().map(|ms| format!("{ms:.1}")).collect();
        println!("hotkey-to-visible ms per run: {}", runs.join(" "));
        if let Some(median) = sorted.get(sorted.len() / 2) {
            println!("median {median:.1}ms over {} runs", sorted.len());
        }
    }
}

struct ResidentTrayApp {
    _tray: Option<TrayIcon>,
    _hotkey_mgr: Option<GlobalHotKeyManager>,
    #[cfg(windows)]
    _instance_lock: Option<SingleInstanceGuard>,
    autostart_item: CheckMenuItem,
    tx: mpsc::Sender<TrayMsg>,
    rx: mpsc::Receiver<TrayMsg>,
    save_root: PathBuf,
    config: ConfigCache,
    /// Tells the drop poller that fresh drops matter right now.
    drop_sync_wake: mpsc::Sender<()>,

    // The overlay window lives for the whole process and is only hidden
    // between captures, so a capture never pays for window or surface creation.
    overlay: Option<CapxOverlayApp>,
    overlay_bounds: ([f32; 2], [f32; 2]),
    /// Moves the hidden window to the cursor's screen while the capture runs.
    overlay_prealign: Option<Placement>,
    capture_worker: CaptureWorker,
    export_queue: ExportQueue,
    /// Bumped per capture press and whenever a session ends; shots answering
    /// an older generation are dropped.
    requested_generation: u64,
    /// `Some` exactly while the overlay shows a capture.
    session: Option<CaptureSession>,
    active_monitor: MonitorInfo,
    latency: LatencyProbe,
    bench: Option<CaptureBench>,

    // Pinned floating reference windows
    pinned_windows: Vec<PinnedWindow>,
    next_pin_id: u64,

    // Non-blocking floating desktop toast (outlives the overlay)
    toast: ToastView,

    // Screen / GIF / MP4 recording & mini trim preview
    active_recording: Option<ActiveRecording>,
    recording_preview: Option<RecordingPreviewState>,

    // Cross-device Drop Palette & live sync
    drop_palette: Option<DropPaletteState>,
    last_seen_drop_id: Option<String>,
    drops_initialized: bool,
    /// Drops as of the last sync, so the palette opens already filled.
    drops_cache: Vec<DropItem>,
}

impl ResidentTrayApp {
    fn show_toast(&mut self, ctx: &egui::Context, toast: Toast) {
        self.toast.show(ctx, toast);
    }

    fn load_overlay_frame(&mut self, idx: usize) {
        let Some(session) = &mut self.session else {
            return;
        };
        let Some(shot) = session.shots.get_mut(idx).and_then(Option::as_mut).map(Shot::hand_off)
        else {
            return;
        };
        session.active = idx;
        let total = session.shots.len();
        let monitor = &shot.frame.monitor;
        self.active_monitor = monitor.clone();
        self.overlay_bounds = NativeRect::of_monitor(monitor).logical_guess(monitor);
        let badge =
            (total > 1).then(|| format!("Screen {}/{total} · {}", idx + 1, monitor.name));

        let cfg = self.config.get().clone();
        let overlay = match &mut self.overlay {
            Some(overlay) => {
                overlay.reload_frame(shot, cfg);
                overlay
            }
            None => {
                let overlay = self.overlay.insert(CapxOverlayApp::new(shot, cfg));
                overlay.set_export_queue(self.export_queue.clone());
                overlay
            }
        };
        overlay.set_screen_context(badge);
    }

    fn request_capture(&mut self) {
        self.requested_generation += 1;
        self.latency.start();
        if self.session.is_none()
            && let Some(monitor) = monitor_at_cursor()
        {
            let target = NativeRect::of_monitor(&monitor);
            self.overlay_bounds = target.logical_guess(&monitor);
            self.overlay_prealign = Some(Placement::new(target, true));
        }
        self.capture_worker
            .request(self.requested_generation, cursor_position());
    }

    fn accept_shot(&mut self, ctx: &egui::Context, msg: ShotMsg) {
        if msg.generation != self.requested_generation || msg.index >= msg.total {
            return;
        }
        match &mut self.session {
            Some(session) if session.generation == msg.generation => {
                if let Some(slot) = session.shots.get_mut(msg.index) {
                    *slot = Some(msg.shot);
                }
            }
            _ => {
                let mut shots: Vec<Option<Shot>> = (0..msg.total).map(|_| None).collect();
                shots[msg.index] = Some(msg.shot);
                self.session = Some(CaptureSession {
                    generation: msg.generation,
                    shots,
                    active: msg.index,
                });
                self.overlay_prealign = None;
                crate::cloak::set_overlay_cloaked(false);
                self.latency.first_shot_ready();
                self.load_overlay_frame(msg.index);
            }
        }
        ctx.request_repaint();
    }

    fn end_session(&mut self, ctx: &egui::Context) {
        self.session = None;
        self.requested_generation += 1;
        crate::cloak::set_overlay_cloaked(true);
        ctx.send_viewport_cmd_to(overlay_viewport_id(), egui::ViewportCommand::Visible(false));
        // Nothing of the screenshot stays in memory between captures. The GPU
        // texture is only freed by the next frame, hence the repaint.
        if let Some(overlay) = &mut self.overlay {
            overlay.release_frame();
        }
        ctx.request_repaint();
    }

    fn drive_bench(&mut self, ctx: &egui::Context, visible_ms: Option<f64>) {
        let Some(mut bench) = self.bench.take() else {
            return;
        };
        let now = Instant::now();
        if let Some(ms) = visible_ms {
            bench.samples.push(ms);
            bench.close_at = Some(now + Duration::from_millis(300));
        }
        if bench.close_at.is_some_and(|t| now >= t) {
            bench.close_at = None;
            bench.next_at = now + Duration::from_millis(700);
            self.end_session(ctx);
        } else if bench.close_at.is_none() && self.session.is_none() && now >= bench.next_at {
            if bench.remaining == 0 {
                bench.report();
                std::process::exit(0);
            }
            bench.remaining -= 1;
            bench.next_at = now + Duration::from_secs(5);
            self.request_capture();
        }
        ctx.request_repaint_after(Duration::from_millis(20));
        self.bench = Some(bench);
    }
}

fn overlay_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("capx_resident_overlay")
}

impl eframe::App for ResidentTrayApp {
    /// Toasts, the drop palette and the recording pill are see-through
    /// windows that fade; nothing may be painted behind their contents.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                TrayMsg::Capture => {
                    if self.session.is_none()
                        || self.overlay.as_ref().is_some_and(CapxOverlayApp::is_pristine)
                    {
                        self.request_capture();
                    } else {
                        let overlay_id = overlay_viewport_id();
                        ctx.send_viewport_cmd_to(overlay_id, egui::ViewportCommand::Visible(true));
                        ctx.send_viewport_cmd_to(overlay_id, egui::ViewportCommand::Focus);
                        ctx.request_repaint();
                    }
                }
                TrayMsg::Shot(msg) => self.accept_shot(ctx, msg),
                TrayMsg::DropClipboard => {
                    // Answer the hotkey at once; the upload reports back later.
                    if let Some(mon) = monitor_at_cursor() {
                        self.active_monitor = mon;
                    }
                    self.show_toast(ctx, Toast::busy("Dropping clipboard..."));
                    drop_clipboard_in_background(self.tx.clone(), ctx.clone());
                }
                #[cfg(windows)]
                TrayMsg::FileDropStarted(name) => {
                    if let Some(mon) = monitor_at_cursor() {
                        self.active_monitor = mon;
                    }
                    self.show_toast(ctx, Toast::busy(format!("Dropping {name}...")));
                }
                TrayMsg::OpenDropPalette => {
                    if let Some(palette) = &mut self.drop_palette {
                        palette.request_close();
                    } else {
                        let mon = monitor_at_cursor().unwrap_or_else(|| self.active_monitor.clone());
                        self.active_monitor = mon.clone();
                        self.drop_palette = Some(DropPaletteState::open(
                            self.save_root.clone(),
                            &mon,
                            self.drops_cache.clone(),
                        ));
                        let _ = self.drop_sync_wake.send(());
                    }
                    ctx.request_repaint();
                }
                TrayMsg::DropCreated(item) => {
                    self.last_seen_drop_id = Some(item.id.clone());
                    self.drops_cache.retain(|d| d.id != item.id);
                    self.drops_cache.insert(0, item.clone());
                    if let Some(palette) = &mut self.drop_palette {
                        palette.insert_created(item);
                    }
                }
                TrayMsg::ExportFailed(preview, error) => {
                    self.show_toast(ctx, Toast::err(error));
                    if self.recording_preview.is_none() {
                        self.recording_preview = Some(*preview);
                    }
                }
                TrayMsg::DropsSynced(items) => {
                    let newest = items.first().cloned();
                    self.drops_cache.clone_from(&items);
                    if let Some(palette) = &mut self.drop_palette {
                        palette.merge_live_drops(items);
                    }
                    if let Some(top) = newest {
                        let is_new = self.last_seen_drop_id.as_deref() != Some(top.id.as_str());
                        if self.drops_initialized
                            && is_new
                            && self.session.is_none()
                            && top.device_name != current_device_name()
                        {
                            let preview = top
                                .title
                                .as_deref()
                                .or(top.file_name.as_deref())
                                .unwrap_or("item");
                            let short: String = preview.chars().take(36).collect();
                            self.show_toast(
                                ctx,
                                Toast::ok(format!("New Drop from {}: {}", top.device_name, short))
                                    .lasting(2600),
                            );
                        }
                        self.last_seen_drop_id = Some(top.id);
                    }
                    self.drops_initialized = true;
                }
                TrayMsg::OpenFolder => open_folder(&self.save_root),
                TrayMsg::OpenSettings => spawn_subcommand("settings"),
                TrayMsg::ToggleAutostart => {
                    let target = self.autostart_item.is_checked();
                    // The menu already shows the new state; undo it on failure.
                    if let Err(e) = crate::autostart::set_enabled(target) {
                        self.autostart_item.set_checked(!target);
                        self.show_toast(ctx, Toast::err(format!("Launch at login not changed: {e}")));
                    }
                }
                TrayMsg::CheckUpdate => {
                    self.show_toast(ctx, Toast::busy("Checking for updates..."));
                    let tx = self.tx.clone();
                    let ctx_bg = ctx.clone();
                    std::thread::spawn(move || {
                        let current = env!("CARGO_PKG_VERSION");
                        match updater::check_for_update(current) {
                            Ok(None) => {
                                let _ = tx.send(TrayMsg::Toast(Toast::ok(format!(
                                    "CapX v{current} is up to date"
                                ))));
                            }
                            Ok(Some(avail)) => {
                                let _ = tx.send(TrayMsg::Toast(Toast::busy(format!(
                                    "Downloading CapX v{}...",
                                    avail.version
                                ))));
                                ctx_bg.request_repaint();
                                match updater::apply_self_update(&avail.url, &avail.sha256) {
                                    Ok(exe_path) => {
                                        let _ = tx.send(TrayMsg::Relaunch(exe_path));
                                    }
                                    Err(e) => {
                                        let _ = tx.send(TrayMsg::Toast(Toast::err(format!(
                                            "Update failed: {e}"
                                        ))));
                                    }
                                }
                            }
                            Err(e) => {
                                let _ = tx.send(TrayMsg::Toast(Toast::err(format!(
                                    "Update check failed: {e}"
                                ))));
                            }
                        }
                        ctx_bg.request_repaint();
                    });
                }
                TrayMsg::Relaunch(exe_path) => {
                    if let Some(rec) = self.active_recording.take() {
                        let _ = rec.recorder.stop();
                    }
                    drop(self._hotkey_mgr.take());
                    drop(self._tray.take());
                    #[cfg(windows)]
                    drop(self._instance_lock.take());
                    let _ = Command::new(&exe_path).spawn();
                    std::process::exit(0);
                }
                TrayMsg::Toast(toast) => self.show_toast(ctx, toast),
                TrayMsg::Quit => {
                    if let Some(rec) = self.active_recording.take() {
                        let _ = rec.recorder.stop();
                    }
                    // Drop tray icon & hotkeys explicitly so Windows removes the
                    // icon immediately instead of leaving a ghost icon behind.
                    drop(self._hotkey_mgr.take());
                    drop(self._tray.take());
                    #[cfg(windows)]
                    drop(self._instance_lock.take());
                    std::process::exit(0);
                }
            }
        }

        // 1. Resident overlay viewport: declared every frame so eframe keeps the
        // window and its surface alive; it is merely hidden between captures.
        // Follow the mouse across screens until the user starts selecting.
        if let Some(session) = &self.session
            && session.shots.len() > 1
            && self.overlay.as_ref().is_some_and(CapxOverlayApp::is_pristine)
        {
            if let Some((cx, cy)) = cursor_position()
                && let Some(idx) = session.screen_at(cx, cy)
                && idx != session.active
            {
                self.load_overlay_frame(idx);
            }
            ctx.request_repaint_after(Duration::from_millis(60));
        }

        let overlay_id = overlay_viewport_id();
        let (pos, size) = self.overlay_bounds;
        let builder = egui::ViewportBuilder::default()
            .with_position(pos)
            .with_inner_size(size)
            .with_decorations(false)
            .with_title(crate::cloak::OVERLAY_TITLE)
            .with_visible(false)
            .with_taskbar(false)
            .with_always_on_top();

        let showing = self.session.is_some();
        let mut close_outcome: Option<OverlayOutcome> = None;
        ctx.show_viewport_immediate(overlay_id, builder, |ui_ctx, _class| {
            if showing {
                if let Some(ov) = &mut self.overlay {
                    let res = ov.render_overlay_ui(ui_ctx);
                    if !matches!(res, OverlayOutcome::Continue) {
                        close_outcome = Some(res);
                    }
                }
            } else if let Some(prealign) = &mut self.overlay_prealign {
                prealign.tick(ui_ctx);
            }
        });

        let visible_ms = if showing && self.overlay.as_ref().is_some_and(CapxOverlayApp::is_shown)
        {
            self.latency.shown_frame(ctx)
        } else {
            None
        };
        self.drive_bench(ctx, visible_ms);

        match close_outcome {
            Some(OverlayOutcome::SwitchMonitor { step }) => {
                if let Some(next) = self.session.as_ref().and_then(|s| s.neighbour(step)) {
                    self.load_overlay_frame(next);
                }
                ctx.request_repaint();
            }
            Some(OverlayOutcome::Close { toast }) => {
                self.end_session(ctx);
                if let Some(toast) = toast {
                    self.show_toast(ctx, toast);
                }
                ctx.request_repaint();
            }
            Some(OverlayOutcome::Pin { image }) => {
                self.end_session(ctx);
                self.next_pin_id += 1;
                let pin_id = egui::ViewportId::from_hash_of(format!(
                    "capx_pin_{}",
                    self.next_pin_id
                ));
                let (w, h) = image.dimensions();
                self.pinned_windows.push(PinnedWindow {
                    id: pin_id,
                    width: w,
                    height: h,
                    zoom: 1.0,
                    texture: None,
                    raw_rgba: image.into_raw(),
                    pinned_at: Instant::now(),
                    reveal: Reveal::default(),
                });
                ctx.request_repaint();
            }
            Some(OverlayOutcome::StartRecord {
                region_phys,
                region_native,
                monitor,
                scale,
                monitor_origin,
                project_slug,
                project_name,
                remote_project_id,
                expires_in_hours,
            }) => {
                self.end_session(ctx);
                self.active_monitor = monitor.clone();
                match RegionRecorder::start(region_phys, 15, monitor_origin, scale) {
                    Ok(recorder) => {
                        self.active_recording = Some(ActiveRecording {
                            recorder,
                            region_native,
                            monitor,
                            pill_placement: None,
                            project_slug,
                            project_name,
                            remote_project_id,
                            expires_in_hours,
                            motion: Default::default(),
                        });
                    }
                    Err(e) => {
                        self.show_toast(ctx, Toast::err(format!("Recording failed: {e}")));
                    }
                }
                ctx.request_repaint();
            }
            _ => {}
        }

        // 1b. Floating Pin-to-Screen Reference Windows
        let mut to_unpin: Vec<egui::ViewportId> = Vec::new();
        for pin in &mut self.pinned_windows {
            let win_w = (pin.width as f32 * pin.zoom).clamp(80.0, 1400.0);
            let win_h = (pin.height as f32 * pin.zoom).clamp(60.0, 900.0);
            let builder = egui::ViewportBuilder::default()
                .with_inner_size([win_w, win_h])
                .with_visible(false)
                .with_decorations(false)
                .with_always_on_top()
                .with_resizable(false);

            let pin_id = pin.id;
            ctx.show_viewport_immediate(pin_id, builder, |ui_ctx, _class| {
                let tex = pin.texture.get_or_insert_with(|| {
                    let color_img = egui::ColorImage::from_rgba_unmultiplied(
                        [pin.width as usize, pin.height as usize],
                        &pin.raw_rgba,
                    );
                    ui_ctx.load_texture("capx_pin_tex", color_img, egui::TextureOptions::LINEAR)
                });
                let tex_id = tex.id();

                if ui_ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                    to_unpin.push(pin_id);
                }
                let scroll = ui_ctx.input(|i| i.smooth_scroll_delta.y);
                if scroll.abs() > 0.1 {
                    pin.zoom = (pin.zoom + scroll * 0.002).clamp(0.3, 3.0);
                    ui_ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                        (pin.width as f32 * pin.zoom).clamp(80.0, 1400.0),
                        (pin.height as f32 * pin.zoom).clamp(60.0, 900.0),
                    )));
                }

                // A fresh pin announces itself with a border that flashes
                // white and settles to the resting indigo.
                let settle = motion::progress_since(ui_ctx, pin.pinned_at, 0.0, 0.45)
                    .map_or(1.0, motion::ease_out);
                let border = egui::Stroke::new(
                    motion::lerp(4.0, 1.5, settle),
                    motion::mix(
                        egui::Color32::WHITE,
                        egui::Color32::from_rgb(99, 102, 241),
                        settle,
                    ),
                );
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.stroke(border))
                    .show(ui_ctx, |ui| {
                        let rect = ui.max_rect();
                        ui.painter().image(
                            tex_id,
                            rect,
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            egui::Color32::WHITE,
                        );
                        let resp = ui.interact(rect, ui.id(), egui::Sense::click_and_drag());
                        if resp.drag_started() {
                            ui_ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                        }
                        if resp.double_clicked() || resp.secondary_clicked() {
                            to_unpin.push(pin_id);
                        }
                    });
                pin.reveal.tick(ui_ctx);
            });
        }
        if !to_unpin.is_empty() {
            for id in &to_unpin {
                ctx.send_viewport_cmd_to(*id, egui::ViewportCommand::Close);
            }
            self.pinned_windows.retain(|p| !to_unpin.contains(&p.id));
        }

        // 1c. Active Screen Recording Pill & Border
        if let Some(mut rec) = self.active_recording.take() {
            match rec.show(ctx) {
                RecordingControlAction::Continue => {
                    self.active_recording = Some(rec);
                }
                RecordingControlAction::Cancelled => {
                    let _ = rec.recorder.stop();
                    self.show_toast(ctx, Toast::ok("Recording discarded").lasting(1400));
                }
                RecordingControlAction::StopRequested => {
                    let slug = rec.project_slug;
                    let name = rec.project_name;
                    let remote_id = rec.remote_project_id;
                    let expires = rec.expires_in_hours;
                    if let Some(session) = rec.recorder.stop() {
                        if session.frames.is_empty() {
                            self.show_toast(ctx, Toast::err("No frames captured").lasting(1600));
                        } else {
                            self.recording_preview = Some(RecordingPreviewState::new(
                                session,
                                slug,
                                name,
                                remote_id,
                                expires,
                                self.save_root.clone(),
                            ));
                        }
                    }
                    ctx.request_repaint();
                }
            }
        }

        // 1d. Recording Trim & Export Preview Window
        if let Some(mut preview) = self.recording_preview.take() {
            match preview.show(ctx) {
                PreviewOutcome::Continue => {
                    self.recording_preview = Some(preview);
                }
                PreviewOutcome::Close => ctx.request_repaint(),
                PreviewOutcome::Export { upload } => {
                    // The preview is gone already; the toast carries the
                    // progress, and a failure brings the preview back.
                    let (busy, job) = preview.into_export_job(upload);
                    self.show_toast(ctx, busy);
                    let tx = self.tx.clone();
                    let ctx_bg = ctx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(match job() {
                            Ok(toast) => TrayMsg::Toast(toast),
                            Err((preview, error)) => TrayMsg::ExportFailed(preview, error),
                        });
                        ctx_bg.request_repaint();
                    });
                }
            }
        }

        // 1e. Cross-Device Drop Palette
        if let Some(mut palette) = self.drop_palette.take() {
            match palette.show(ctx, &self.tx) {
                PaletteOutcome::Continue => {
                    self.drop_palette = Some(palette);
                }
                PaletteOutcome::Close { toast } => {
                    if let Some(toast) = toast {
                        self.show_toast(ctx, toast);
                    }
                    ctx.request_repaint();
                }
            }
        }

        // 2. Floating toast (outlives the overlay)
        self.toast.ui(ctx, &self.active_monitor);
    }
}

pub fn run_tray_daemon() -> anyhow::Result<()> {
    // A bench run measures alongside the installed daemon, so it takes
    // neither the single-instance lock nor the global hotkeys.
    let bench = CaptureBench::from_env();
    #[cfg(windows)]
    let instance_lock = if bench.is_some() {
        None
    } else {
        match SingleInstanceGuard::acquire() {
            Some(g) => Some(g),
            None => {
                tracing::info!("CapX tray daemon is already running; exiting duplicate instance.");
                return Ok(());
            }
        }
    };

    #[cfg(windows)]
    stay_responsive_while_hidden();
    // A bench run must not repoint capx:// links at the binary under test.
    if bench.is_none() {
        let _ = crate::register_url_protocol();
        #[cfg(windows)]
        if let Err(e) = crate::shell_drop::register_menu() {
            tracing::warn!("could not add the Explorer menu entry: {e}");
        }
    }
    updater::cleanup_old_binary();
    let mut config = ConfigCache::new();
    let cfg = config.get().clone();

    let menu = Menu::new();
    let capture_item = MenuItem::new("Capture Now (Alt+Shift+A / PrtSc)", true, None);
    let drop_clip_item = MenuItem::new("Drop Clipboard (Alt+Shift+D)", true, None);
    let drop_palette_item = MenuItem::new("Open Drop Palette (Alt+Shift+V)", true, None);
    let project_item = MenuItem::new(
        format!("Project: {}", cfg.registry.active().name),
        false,
        None,
    );
    let open_folder_item = MenuItem::new("Open Captures Folder", true, None);
    let settings_item = MenuItem::new("Server & Token Settings...", true, None);
    let autostart_item = CheckMenuItem::new(
        "Launch at Login",
        true,
        crate::autostart::is_enabled(),
        None,
    );
    let update_item = MenuItem::new("Check for Updates", true, None);
    let quit_item = MenuItem::new("Quit CapX", true, None);
    menu.append(&capture_item)?;
    menu.append(&drop_clip_item)?;
    menu.append(&drop_palette_item)?;
    menu.append(&project_item)?;
    menu.append(&open_folder_item)?;
    menu.append(&settings_item)?;
    menu.append(&autostart_item)?;
    menu.append(&update_item)?;
    menu.append(&quit_item)?;

    let icon = build_tray_icon()?;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("CapX — Left-click or Alt+Shift+A to capture")
        .with_icon(icon)
        .build()?;

    let hotkey_mgr = GlobalHotKeyManager::new()?;
    let hotkey = HotKey::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::KeyA);
    let prt_hotkey = HotKey::new(None, Code::PrintScreen);
    let drop_hotkey = HotKey::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::KeyD);
    let palette_hotkey = HotKey::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::KeyV);
    let mut taken_hotkeys: Vec<&str> = Vec::new();
    if bench.is_none() {
        for (key, label) in [
            (hotkey, "Alt+Shift+A"),
            (prt_hotkey, "PrtSc"),
            (drop_hotkey, "Alt+Shift+D"),
            (palette_hotkey, "Alt+Shift+V"),
        ] {
            if let Err(e) = hotkey_mgr.register(key) {
                tracing::warn!("could not register hotkey {label}: {e}");
                taken_hotkeys.push(label);
            }
        }
    }
    let startup_toast = (!taken_hotkeys.is_empty()).then(|| {
        Toast::err(format!(
            "Hotkey taken by another app: {}",
            taken_hotkeys.join(", ")
        ))
        .lasting(6000)
    });

    let (tx, rx) = mpsc::channel::<TrayMsg>();

    let (icon_rgba, icon_size) = build_app_icon_rgba();
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: crate::gpu::wgpu_options(),
        viewport: egui::ViewportBuilder::default()
            .with_position([-32000.0, -32000.0])
            .with_inner_size([1.0, 1.0])
            .with_decorations(false)
            .with_transparent(true)
            .with_taskbar(false)
            .with_icon(egui::IconData {
                rgba: icon_rgba,
                width: icon_size,
                height: icon_size,
            }),
        ..Default::default()
    };

    let capture_id = capture_item.id().clone();
    let drop_clip_id = drop_clip_item.id().clone();
    let drop_palette_id = drop_palette_item.id().clone();
    let open_folder_id = open_folder_item.id().clone();
    let settings_id = settings_item.id().clone();
    let autostart_id = autostart_item.id().clone();
    let update_id = update_item.id().clone();
    let quit_id = quit_item.id().clone();
    let hotkey_id = hotkey.id();
    let prt_id = prt_hotkey.id();
    let drop_hotkey_id = drop_hotkey.id();
    let palette_hotkey_id = palette_hotkey.id();
    let save_root = cfg.save_root;

    eframe::run_native(
        "CapX Daemon",
        options,
        Box::new(move |cc| {
            // Reading the font file must not hold up the tray icon.
            let font_ctx = cc.egui_ctx.clone();
            std::thread::spawn(move || {
                install_unicode_font(&font_ctx);
                font_ctx.request_repaint();
            });
            let ctx1 = cc.egui_ctx.clone();
            let tx1 = tx.clone();
            TrayIconEvent::set_event_handler(Some(move |ev| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Down,
                    ..
                } = ev
                {
                    let _ = tx1.send(TrayMsg::Capture);
                    ctx1.request_repaint();
                }
            }));

            let ctx2 = cc.egui_ctx.clone();
            let tx2 = tx.clone();
            MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
                let msg = if ev.id == capture_id {
                    Some(TrayMsg::Capture)
                } else if ev.id == drop_clip_id {
                    Some(TrayMsg::DropClipboard)
                } else if ev.id == drop_palette_id {
                    Some(TrayMsg::OpenDropPalette)
                } else if ev.id == open_folder_id {
                    Some(TrayMsg::OpenFolder)
                } else if ev.id == settings_id {
                    Some(TrayMsg::OpenSettings)
                } else if ev.id == autostart_id {
                    Some(TrayMsg::ToggleAutostart)
                } else if ev.id == update_id {
                    Some(TrayMsg::CheckUpdate)
                } else if ev.id == quit_id {
                    Some(TrayMsg::Quit)
                } else {
                    None
                };
                if let Some(m) = msg {
                    let _ = tx2.send(m);
                    ctx2.request_repaint();
                }
            }));

            let ctx3 = cc.egui_ctx.clone();
            let tx3 = tx.clone();
            GlobalHotKeyEvent::set_event_handler(Some(move |ev: GlobalHotKeyEvent| {
                if ev.state == HotKeyState::Pressed {
                    if ev.id == hotkey_id || ev.id == prt_id {
                        let _ = tx3.send(TrayMsg::Capture);
                        ctx3.request_repaint();
                    } else if ev.id == drop_hotkey_id {
                        let _ = tx3.send(TrayMsg::DropClipboard);
                        ctx3.request_repaint();
                    } else if ev.id == palette_hotkey_id {
                        let _ = tx3.send(TrayMsg::OpenDropPalette);
                        ctx3.request_repaint();
                    }
                }
            }));

            let ctx4 = cc.egui_ctx.clone();
            let tx4 = tx.clone();
            let (drop_sync_wake, wake_rx) = mpsc::channel::<()>();
            std::thread::spawn(move || {
                let mut config = ConfigCache::new();
                let mut cached_client: Option<(String, String, capx_sync::MyDayClient)> = None;
                let mut last_sig: Option<(Option<String>, usize)> = None;
                let mut interval = DROP_POLL_MIN;
                loop {
                    let cfg = config.get();
                    let token_opt = cfg.api_token.clone().filter(|t| !t.trim().is_empty());
                    if let Some(token) = token_opt {
                        let need_rebuild = cached_client
                            .as_ref()
                            .is_none_or(|(u, t, _)| u != &cfg.server_url || t != &token);
                        if need_rebuild {
                            cached_client = capx_sync::MyDayClient::new(&cfg.server_url, &token)
                                .ok()
                                .map(|c| (cfg.server_url.clone(), token, c));
                        }
                        let mut changed = false;
                        if let Some((_, _, client)) = &cached_client
                            && let Ok(items) = client.list_drops(30)
                        {
                            let sig = (items.first().map(|d| d.id.clone()), items.len());
                            if last_sig.as_ref() != Some(&sig) {
                                last_sig = Some(sig);
                                changed = true;
                                let _ = tx4.send(TrayMsg::DropsSynced(items));
                                ctx4.request_repaint();
                            }
                        }
                        // Poll fast while drops are moving or the palette was
                        // just opened, and ever slower while nothing happens.
                        let woken = wake_rx.recv_timeout(interval).is_ok();
                        while wake_rx.try_recv().is_ok() {}
                        interval = next_drop_poll_interval(interval, changed || woken);
                    } else {
                        cached_client = None;
                        std::thread::sleep(Duration::from_secs(15));
                    }
                }
            });

            let initial_monitor = monitor_at_cursor().unwrap_or(MonitorInfo {
                id: 0,
                name: "Primary".to_string(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: true,
            });
            #[cfg(windows)]
            if bench.is_none() {
                let queue = crate::drop_ui::spawn_file_drops(tx.clone(), cc.egui_ctx.clone());
                crate::shell_drop::listen(move |path| {
                    let _ = queue.send(path);
                });
            }
            let capture_worker = CaptureWorker::spawn(tx.clone(), cc.egui_ctx.clone());
            let export_queue = {
                let tx = tx.clone();
                let ctx = cc.egui_ctx.clone();
                ExportQueue::spawn(move |toast| {
                    let _ = tx.send(TrayMsg::Toast(toast));
                    ctx.request_repaint();
                })
            };
            Ok(Box::new(ResidentTrayApp {
                _tray: Some(tray),
                _hotkey_mgr: Some(hotkey_mgr),
                #[cfg(windows)]
                _instance_lock: instance_lock,
                autostart_item,
                tx,
                rx,
                save_root,
                config,
                drop_sync_wake,
                overlay: None,
                overlay_bounds: NativeRect::of_monitor(&initial_monitor)
                    .logical_guess(&initial_monitor),
                overlay_prealign: None,
                capture_worker,
                export_queue,
                requested_generation: 0,
                session: None,
                active_monitor: initial_monitor,
                latency: LatencyProbe::default(),
                bench,
                pinned_windows: Vec::new(),
                next_pin_id: 0,
                toast: ToastView::starting_with(startup_toast),
                active_recording: None,
                recording_preview: None,
                drop_palette: None,
                last_seen_drop_id: None,
                drops_initialized: false,
                drops_cache: Vec::new(),
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("tray daemon error: {e}"))
}

const DROP_POLL_MIN: Duration = Duration::from_secs(10);
const DROP_POLL_MAX: Duration = Duration::from_secs(120);

/// Back to the fastest pace after activity, otherwise twice as slow, capped.
fn next_drop_poll_interval(current: Duration, active: bool) -> Duration {
    if active {
        DROP_POLL_MIN
    } else {
        (current * 2).min(DROP_POLL_MAX)
    }
}

/// Windows runs a process whose windows are all hidden at efficiency QoS
/// (slow cores, low clock), which is exactly a tray app waiting for its
/// hotkey. Opt out so the first capture after a long idle is not sluggish.
#[cfg(windows)]
fn stay_responsive_while_hidden() {
    const PROCESS_POWER_THROTTLING: i32 = 4;
    const EXECUTION_SPEED: u32 = 0x1;
    #[repr(C)]
    struct PowerThrottlingState {
        version: u32,
        control_mask: u32,
        state_mask: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn SetProcessInformation(
            process: isize,
            class: i32,
            info: *const std::ffi::c_void,
            size: u32,
        ) -> i32;
    }
    // Controlling execution speed with the throttle bit cleared = never throttle.
    let state = PowerThrottlingState {
        version: 1,
        control_mask: EXECUTION_SPEED,
        state_mask: 0,
    };
    unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            PROCESS_POWER_THROTTLING,
            (&raw const state).cast(),
            size_of::<PowerThrottlingState>() as u32,
        );
    }
}

fn spawn_subcommand(arg: &str) {
    if let Ok(exe) = std::env::current_exe() {
        let mut cmd = Command::new(exe);
        cmd.arg(arg);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let _ = cmd.spawn();
    }
}

fn open_folder(path: &std::path::Path) {
    let _ = std::fs::create_dir_all(path);
    #[cfg(windows)]
    {
        let _ = Command::new("explorer").arg(path).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(path).spawn();
    }
}

fn build_tray_icon() -> anyhow::Result<Icon> {
    let (rgba, size) = build_tray_icon_rgba();
    Ok(Icon::from_rgba(rgba, size, size)?)
}

/// Renders a crisp, transparent-background 32x32 tray icon (high-contrast crop
/// frame + Cyan->Emerald diagonal arrow) so it stays sharp on small taskbars.
fn build_tray_icon_rgba() -> (Vec<u8>, u32) {
    use tiny_skia::{
        Color, GradientStop, LineCap, LineJoin, LinearGradient, Paint, PathBuilder, Pixmap, Point,
        SpreadMode, Stroke, Transform,
    };

    let size = 32u32;
    let s = size as f32;
    let mut pm = Pixmap::new(size, size).unwrap();

    // Subtle dark backing plate inside the crop frame for contrast on light taskbars
    let mut frame_pb = PathBuilder::new();
    let (lo, hi, r) = (4.5_f32, 26.5_f32, 3.5_f32);
    frame_pb.move_to(lo + r, lo);
    frame_pb.line_to(hi - r, lo);
    frame_pb.quad_to(hi, lo, hi, lo + r);
    frame_pb.line_to(hi, hi - r);
    frame_pb.quad_to(hi, hi, hi - r, hi);
    frame_pb.line_to(lo + r, hi);
    frame_pb.quad_to(lo, hi, lo, hi - r);
    frame_pb.line_to(lo, lo + r);
    frame_pb.quad_to(lo, lo, lo + r, lo);
    frame_pb.close();
    let frame_path = frame_pb.finish().unwrap();

    let mut inner_bg = Paint::default();
    inner_bg.anti_alias = true;
    inner_bg.set_color_rgba8(15, 23, 42, 185);
    pm.fill_path(
        &frame_path,
        &inner_bg,
        tiny_skia::FillRule::Winding,
        Transform::identity(),
        None,
    );

    let mut frame_paint = Paint::default();
    frame_paint.anti_alias = true;
    frame_paint.set_color_rgba8(226, 232, 240, 245);
    pm.stroke_path(
        &frame_path,
        &frame_paint,
        &Stroke {
            width: 2.6,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        },
        Transform::identity(),
        None,
    );

    // Glowing Cyan -> Emerald diagonal arrow
    let mut arrow_paint = Paint::default();
    arrow_paint.anti_alias = true;
    arrow_paint.shader = LinearGradient::new(
        Point::from_xy(7.0, 24.0),
        Point::from_xy(27.0, 4.0),
        vec![
            GradientStop::new(0.0, Color::from_rgba8(34, 211, 238, 255)),
            GradientStop::new(1.0, Color::from_rgba8(52, 211, 153, 255)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();

    let mut shaft = PathBuilder::new();
    shaft.move_to(8.5, 23.0);
    shaft.line_to(25.5, 6.0);
    let shaft = shaft.finish().unwrap();
    pm.stroke_path(
        &shaft,
        &arrow_paint,
        &Stroke {
            width: 3.2,
            line_cap: LineCap::Round,
            ..Default::default()
        },
        Transform::identity(),
        None,
    );

    let mut head = PathBuilder::new();
    head.move_to(16.5, 6.0);
    head.line_to(25.5, 6.0);
    head.line_to(25.5, 15.0);
    let head = head.finish().unwrap();
    pm.stroke_path(
        &head,
        &arrow_paint,
        &Stroke {
            width: 3.2,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        },
        Transform::identity(),
        None,
    );

    let _ = s;
    (pm.take(), size)
}

fn install_unicode_font(ctx: &egui::Context) {
    #[cfg(windows)]
    let candidates = [
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\tahoma.ttf",
        r"C:\Windows\Fonts\arial.ttf",
    ];
    #[cfg(target_os = "macos")]
    let candidates = [
        "/System/Library/Fonts/SFNS.ttf",
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        "/Library/Fonts/Arial.ttf",
    ];
    #[cfg(not(any(windows, target_os = "macos")))]
    let candidates = ["/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"];

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "system_unicode".to_owned(),
                std::sync::Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "system_unicode".to_owned());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("system_unicode".to_owned());
            ctx.set_fonts(fonts);
            break;
        }
    }
}

pub fn build_app_icon_rgba() -> (Vec<u8>, u32) {
    const ICON_PNG: &[u8] = include_bytes!("../assets/capx-icon.png");
    let img = image::load_from_memory(ICON_PNG)
        .expect("embedded capx-icon.png must decode")
        .into_rgba8();
    let (w, h) = img.dimensions();
    (img.into_raw(), w.max(h))
}

#[cfg(windows)]
struct SingleInstanceGuard(isize);

#[cfg(windows)]
impl SingleInstanceGuard {
    fn acquire() -> Option<Self> {
        const ERROR_ALREADY_EXISTS: u32 = 183;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateMutexW(
                lp_mutex_attributes: *const std::ffi::c_void,
                b_initial_owner: i32,
                lp_name: *const u16,
            ) -> isize;
            fn GetLastError() -> u32;
            fn CloseHandle(h_object: isize) -> i32;
        }
        let name: Vec<u16> = "Local\\CapX_Tray_SingleInstance\0"
            .encode_utf16()
            .collect();
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle == 0 {
            return None;
        }
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe { CloseHandle(handle) };
            return None;
        }
        Some(Self(handle))
    }
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CloseHandle(h_object: isize) -> i32;
        }
        if self.0 != 0 {
            unsafe { CloseHandle(self.0) };
            self.0 = 0;
        }
    }
}
