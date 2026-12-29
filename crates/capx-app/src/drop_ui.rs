use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use arboard::{Clipboard, ImageData};
use capx_capture::MonitorInfo;
use capx_sync::{AppConfig, DropItem, MyDayClient};
use eframe::egui;
use image::{ImageFormat, RgbaImage};

use crate::motion::{self, Btn, Fade};
use crate::placement::{Placement, Reveal, anchored_on};
use crate::toast::Toast;
use crate::tray::TrayMsg;

fn mime_from_filename(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "mp4" => "video/mp4",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

fn is_image_drop(item: &DropItem) -> bool {
    if item.kind == "image" {
        return true;
    }
    if let Some(m) = &item.mime_type
        && m.starts_with("image/")
    {
        return true;
    }
    if let Some(name) = &item.file_name {
        return mime_from_filename(name).starts_with("image/");
    }
    false
}

pub fn current_device_name() -> String {
    #[cfg(windows)]
    {
        std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows".to_string())
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("scutil")
            .args(["--get", "ComputerName"])
            .output()
            && out.status.success()
        {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
        std::env::var("HOSTNAME").unwrap_or_else(|_| "Mac".to_string())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        std::env::var("HOSTNAME").unwrap_or_else(|_| "Desktop".to_string())
    }
}

#[cfg(windows)]
fn read_clipboard_first_file() -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(hwnd: *mut std::ffi::c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn GetClipboardData(format: u32) -> *mut std::ffi::c_void;
    }
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn DragQueryFileW(
            hdrop: *mut std::ffi::c_void,
            ifile: u32,
            lpsz_file: *mut u16,
            cch: u32,
        ) -> u32;
    }

    const CF_HDROP: u32 = 15;
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let hdrop = GetClipboardData(CF_HDROP);
        let result = if !hdrop.is_null() {
            let count = DragQueryFileW(hdrop, u32::MAX, std::ptr::null_mut(), 0);
            if count > 0 {
                let len = DragQueryFileW(hdrop, 0, std::ptr::null_mut(), 0);
                if len > 0 && len < 4096 {
                    let mut buf = vec![0u16; (len + 1) as usize];
                    let copied = DragQueryFileW(hdrop, 0, buf.as_mut_ptr(), len + 1);
                    if copied > 0 {
                        let os = OsString::from_wide(&buf[..copied as usize]);
                        let p = PathBuf::from(os);
                        if p.is_file() { Some(p) } else { None }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
fn read_clipboard_first_file() -> Option<PathBuf> {
    None
}

fn make_client() -> Result<MyDayClient, String> {
    let cfg = AppConfig::load_or_default(&AppConfig::default_config_path());
    let token = cfg
        .api_token
        .clone()
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| "No API token configured (`capx config set-token <TOKEN>`)".to_string())?;
    MyDayClient::new(cfg.server_url, token).map_err(|e| format!("Client error: {e}"))
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| "file.bin".to_string(), |n| n.to_string_lossy().into_owned())
}

/// Uploads one file as a drop.
pub fn drop_file(path: &Path) -> Result<DropItem, String> {
    let name = file_label(path);
    let bytes = std::fs::read(path).map_err(|e| format!("Read failed: {e}"))?;
    make_client()?
        .create_file_drop(
            &current_device_name(),
            &name,
            mime_from_filename(&name),
            &bytes,
            false,
            None,
        )
        .map_err(|e| format!("Upload failed: {e}"))
}

/// Uploads files sent from Explorer one after another. Files that arrive
/// while others are uploading join the same batch, which ends in one toast.
#[cfg(windows)]
pub fn spawn_file_drops(tx: mpsc::Sender<TrayMsg>, ctx: egui::Context) -> mpsc::Sender<PathBuf> {
    let (queue, paths) = mpsc::channel::<PathBuf>();
    std::thread::spawn(move || {
        let send = |msg| {
            let _ = tx.send(msg);
            ctx.request_repaint();
        };
        while let Ok(first) = paths.recv() {
            let mut next = Some(first);
            let mut dropped = Vec::new();
            let mut failed = Vec::new();
            while let Some(path) = next {
                let name = file_label(&path);
                send(TrayMsg::FileDropStarted(name.clone()));
                match drop_file(&path) {
                    Ok(item) => {
                        send(TrayMsg::DropCreated(item));
                        dropped.push(name);
                    }
                    Err(e) => failed.push((name, e)),
                }
                next = paths.try_recv().ok();
            }
            send(TrayMsg::Toast(batch_toast(&dropped, &failed)));
        }
    });
    queue
}

#[cfg(windows)]
fn batch_toast(dropped: &[String], failed: &[(String, String)]) -> Toast {
    match (dropped, failed) {
        ([name], []) => Toast::ok(format!("Dropped file: {name}")),
        (_, []) => Toast::ok(format!("Dropped {} files", dropped.len())),
        ([], [(name, error)]) => Toast::err(format!("{name}: {error}")),
        (_, [(_, error), ..]) => Toast::err(format!(
            "{} of {} files failed: {error}",
            failed.len(),
            dropped.len() + failed.len()
        )),
    }
}

/// Sends whatever the clipboard holds (a copied file, a path, text, or an
/// image) to MyDay. Returns what to tell the user and the drop it created.
fn drop_clipboard() -> Result<(String, DropItem), String> {
    let client = make_client()?;
    let device = current_device_name();
    // `None` when the file cannot be read, so the caller can try the next source.
    let drop_file = |path: &std::path::Path| {
        let bytes = std::fs::read(path).ok()?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file.bin");
        Some(
            client
                .create_file_drop(&device, name, mime_from_filename(name), &bytes, false, None)
                .map(|item| (format!("Dropped file: {name}"), item))
                .map_err(|e| format!("Drop failed: {e}")),
        )
    };

    if let Some(path) = read_clipboard_first_file()
        && let Some(res) = drop_file(&path)
    {
        return res;
    }

    let mut cb = Clipboard::new().map_err(|e| format!("Clipboard error: {e}"))?;
    if let Ok(text) = cb.get_text() {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            let candidate = PathBuf::from(trimmed.trim_matches('"'));
            if candidate.is_file()
                && let Some(res) = drop_file(&candidate)
            {
                return res;
            }
            return client
                .create_text_drop(&device, trimmed, false, None)
                .map(|item| {
                    let lbl = if item.kind == "link" { "link" } else { "text" };
                    (format!("Dropped {lbl} to MyDay"), item)
                })
                .map_err(|e| format!("Drop failed: {e}"));
        }
    }

    if let Ok(img_data) = cb.get_image()
        && let Some(rgba) = RgbaImage::from_raw(
            img_data.width as u32,
            img_data.height as u32,
            img_data.bytes.into_owned(),
        )
    {
        let mut png_bytes = Vec::new();
        if rgba
            .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .is_ok()
        {
            return client
                .create_file_drop(&device, "clipboard.png", "image/png", &png_bytes, false, None)
                .map(|item| ("Dropped image to MyDay".to_string(), item))
                .map_err(|e| format!("Drop failed: {e}"));
        }
    }

    Err("Clipboard is empty".to_string())
}

pub fn drop_clipboard_in_background(tx: mpsc::Sender<TrayMsg>, ctx: egui::Context) {
    std::thread::spawn(move || {
        match drop_clipboard() {
            Ok((msg, item)) => {
                let _ = tx.send(TrayMsg::DropCreated(item));
                let _ = tx.send(TrayMsg::Toast(Toast::ok(msg)));
            }
            Err(e) => {
                let _ = tx.send(TrayMsg::Toast(Toast::err(e)));
            }
        }
        ctx.request_repaint();
    });
}

pub enum PaletteOutcome {
    Continue,
    Close { toast: Option<Toast> },
}

enum PaletteBgMsg {
    Loaded(Result<Vec<DropItem>, String>),
    /// An upload shown as placeholder row `key` finished.
    Uploaded {
        key: u64,
        res: Result<DropItem, String>,
    },
    /// The server refused a delete; put `item` back at `index`.
    DeleteFailed {
        item: Box<DropItem>,
        index: usize,
        error: String,
    },
}

/// A drop on its way to the server, listed before the server knows it.
struct Upload {
    key: u64,
    label: String,
}

const ROW_FADE: f32 = 0.2;
const REMOVE_SECS: f32 = 0.24;

pub struct DropPaletteState {
    items: Vec<DropItem>,
    query: String,
    selected: usize,
    refreshing: bool,
    /// Message under the list, and whether it reports a failure.
    status: Option<(String, bool)>,
    bg_tx: mpsc::Sender<PaletteBgMsg>,
    bg_rx: mpsc::Receiver<PaletteBgMsg>,
    thumb_tx: mpsc::Sender<(String, RgbaImage)>,
    thumb_rx: mpsc::Receiver<(String, RgbaImage)>,
    thumbs: HashMap<String, (egui::TextureHandle, Instant)>,
    pending_thumbs: HashSet<String>,
    uploads: Vec<Upload>,
    next_upload_key: u64,
    /// Rows fading out after Del, by when the fade began.
    removing: HashMap<String, Instant>,
    /// Deleted here; kept out of server lists that have not caught up yet.
    hidden: HashSet<String>,
    /// When each row first appeared and how long its fade-in waits.
    first_seen: HashMap<String, (Instant, f32)>,
    row_heights: HashMap<String, f32>,
    fade: Fade,
    file_hover: Fade,
    /// `Some` once closing; holds the toast to leave behind.
    closing: Option<Option<Toast>>,
    focus_search: bool,
    placement: Placement,
    reveal: Reveal,
    initial_pos: [f32; 2],
    save_root: PathBuf,
}

impl DropPaletteState {
    /// Opens on `cached`, the drops last seen by the background sync, so the
    /// list is there at once; a refresh then brings it up to date.
    pub fn open(save_root: PathBuf, monitor: &MonitorInfo, cached: Vec<DropItem>) -> Self {
        let (thumb_tx, thumb_rx) = mpsc::channel();
        let (bg_tx, bg_rx) = mpsc::channel();
        let target = anchored_on(monitor, [640.0, 460.0], 0.5, 0.28, 16.0);
        let (initial_pos, _) = target.logical_guess(monitor);
        let mut s = Self {
            items: cached,
            query: String::new(),
            selected: 0,
            refreshing: false,
            status: None,
            bg_tx,
            bg_rx,
            thumb_tx,
            thumb_rx,
            thumbs: HashMap::new(),
            pending_thumbs: HashSet::new(),
            uploads: Vec::new(),
            next_upload_key: 0,
            removing: HashMap::new(),
            hidden: HashSet::new(),
            first_seen: HashMap::new(),
            row_heights: HashMap::new(),
            fade: Fade::default(),
            file_hover: Fade::default(),
            closing: None,
            focus_search: true,
            placement: Placement::new(target, false),
            reveal: Reveal::default(),
            initial_pos,
            save_root,
        };
        s.refresh();
        s
    }

    pub fn refresh(&mut self) {
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let res = make_client().and_then(|c| c.list_drops(30).map_err(|e| format!("{e}")));
            let _ = tx.send(PaletteBgMsg::Loaded(res));
        });
    }

    /// Fades the palette out; `show` reports `Close` once it is gone.
    pub fn request_close(&mut self) {
        self.close_with(None);
    }

    fn close_with(&mut self, toast: Option<Toast>) {
        if self.closing.is_none() {
            self.closing = Some(toast);
        }
    }

    pub fn merge_live_drops(&mut self, fresh: Vec<DropItem>) {
        let fresh: Vec<DropItem> = fresh
            .into_iter()
            .filter(|d| !self.hidden.contains(&d.id))
            .collect();
        if self.items.len() == fresh.len()
            && self
                .items
                .iter()
                .zip(fresh.iter())
                .all(|(a, b)| a.id == b.id)
        {
            return;
        }
        self.items = fresh;
        if !self.items.is_empty() && self.selected >= self.items.len() {
            self.selected = self.items.len() - 1;
        }
    }

    /// Lists a drop this device just created, ahead of the next sync.
    pub fn insert_created(&mut self, item: DropItem) {
        if !self.items.iter().any(|d| d.id == item.id) {
            self.items.insert(0, item);
            self.selected = 0;
        }
    }

    fn begin_upload(&mut self, label: String) -> u64 {
        self.next_upload_key += 1;
        self.uploads.insert(
            0,
            Upload {
                key: self.next_upload_key,
                label,
            },
        );
        self.status = None;
        self.next_upload_key
    }

    fn upload_file(&mut self, ctx: &egui::Context, path: PathBuf) {
        let key = self.begin_upload(file_label(&path));
        let tx = self.bg_tx.clone();
        let ctx_bg = ctx.clone();
        std::thread::spawn(move || {
            let res = drop_file(&path);
            let _ = tx.send(PaletteBgMsg::Uploaded { key, res });
            ctx_bg.request_repaint();
        });
    }

    fn upload_clipboard(&mut self, ctx: &egui::Context) {
        let key = self.begin_upload("Clipboard".to_string());
        let tx = self.bg_tx.clone();
        let ctx_bg = ctx.clone();
        std::thread::spawn(move || {
            let res = drop_clipboard().map(|(_, item)| item);
            let _ = tx.send(PaletteBgMsg::Uploaded { key, res });
            ctx_bg.request_repaint();
        });
    }

    /// Fades the row out and deletes the drop on the server; a refused
    /// delete brings the row back.
    fn delete_item(&mut self, ctx: &egui::Context, id: &str) {
        let Some(index) = self.items.iter().position(|d| d.id == id) else {
            return;
        };
        if self.removing.contains_key(id) {
            return;
        }
        self.removing.insert(id.to_string(), Instant::now());
        let item = Box::new(self.items[index].clone());
        let tx = self.bg_tx.clone();
        let ctx_bg = ctx.clone();
        std::thread::spawn(move || {
            let res = make_client().and_then(|c| c.delete_drop(&item.id).map_err(|e| format!("{e}")));
            if let Err(e) = res {
                let _ = tx.send(PaletteBgMsg::DeleteFailed {
                    item,
                    index,
                    error: format!("Delete failed: {e}"),
                });
                ctx_bg.request_repaint();
            }
        });
    }

    /// Text and links are copied on the spot. Files close the palette at
    /// once and download behind a progress toast.
    fn pull_item(
        &mut self,
        ctx: &egui::Context,
        tx_main: &mpsc::Sender<TrayMsg>,
        item: DropItem,
        open_link: bool,
        copy_only: bool,
    ) {
        if let Some(txt) = &item.content_text {
            let opened = open_link && item.kind == "link";
            if opened {
                let _ = open_url(txt.trim());
            }
            let copied = Clipboard::new().and_then(|mut cb| cb.set_text(txt.trim().to_string()));
            if let Err(e) = copied {
                self.status = Some((format!("Clipboard failed: {e}"), true));
                return;
            }
            if item.burn_after_read {
                let id = item.id.clone();
                std::thread::spawn(move || {
                    if let Ok(c) = make_client() {
                        let _ = c.delete_drop(&id);
                    }
                });
            }
            self.close_with(Some(Toast::ok(if opened {
                "Opened & copied link"
            } else {
                "Copied to clipboard"
            })));
            return;
        }

        let name = item.file_name.clone().unwrap_or_else(|| "file".to_string());
        // Queued before the worker starts, so its result always lands after.
        let _ = tx_main.send(TrayMsg::Toast(Toast::busy(format!("Fetching {name}..."))));
        self.close_with(None);
        let tx = tx_main.clone();
        let save_root = self.save_root.clone();
        let ctx_bg = ctx.clone();
        std::thread::spawn(move || {
            let toast = match fetch_drop_file(&item, copy_only, &save_root) {
                Ok(msg) => Toast::ok(msg),
                Err(e) => Toast::err(e),
            };
            let _ = tx.send(TrayMsg::Toast(toast));
            ctx_bg.request_repaint();
        });
    }

    fn handle_bg(&mut self, msg: PaletteBgMsg) {
        match msg {
            PaletteBgMsg::Loaded(Ok(items)) => {
                self.refreshing = false;
                self.merge_live_drops(items);
                if self.status.as_ref().is_some_and(|(_, failed)| *failed) {
                    self.status = None;
                }
            }
            PaletteBgMsg::Loaded(Err(e)) => {
                self.refreshing = false;
                self.status = Some((e, true));
            }
            PaletteBgMsg::Uploaded { key, res } => {
                self.uploads.retain(|u| u.key != key);
                match res {
                    Ok(item) => {
                        let name = item
                            .file_name
                            .clone()
                            .unwrap_or_else(|| item.kind.clone());
                        // The placeholder was already on screen; its real row
                        // takes over without fading in again.
                        self.first_seen
                            .insert(item.id.clone(), (Instant::now() - Duration::from_secs(1), 0.0));
                        self.insert_created(item);
                        self.status = Some((format!("Dropped {name}"), false));
                    }
                    Err(e) => self.status = Some((e, true)),
                }
            }
            PaletteBgMsg::DeleteFailed { item, index, error } => {
                self.removing.remove(&item.id);
                self.hidden.remove(&item.id);
                if !self.items.iter().any(|d| d.id == item.id) {
                    self.items.insert(index.min(self.items.len()), *item);
                }
                self.status = Some((error, true));
            }
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, tx_main: &mpsc::Sender<TrayMsg>) -> PaletteOutcome {
        while let Ok(msg) = self.bg_rx.try_recv() {
            self.handle_bg(msg);
        }

        while let Ok((id, img)) = self.thumb_rx.try_recv() {
            self.pending_thumbs.remove(&id);
            let color_img = egui::ColorImage::from_rgba_unmultiplied(
                [img.width() as usize, img.height() as usize],
                img.as_raw(),
            );
            let tex = ctx.load_texture(
                format!("drop_thumb_{id}"),
                color_img,
                egui::TextureOptions::LINEAR,
            );
            self.thumbs.insert(id, (tex, Instant::now()));
        }

        // Rows whose fade-out has finished leave the list for good.
        let gone: Vec<String> = self
            .removing
            .iter()
            .filter(|(_, since)| since.elapsed().as_secs_f32() >= REMOVE_SECS)
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            self.removing.remove(&id);
            self.items.retain(|d| d.id != id);
            self.hidden.insert(id);
        }

        for item in &self.items {
            if is_image_drop(item)
                && !item.burn_after_read
                && !self.thumbs.contains_key(&item.id)
                && !self.pending_thumbs.contains(&item.id)
            {
                self.pending_thumbs.insert(item.id.clone());
                let id = item.id.clone();
                let tx = self.thumb_tx.clone();
                let ctx_bg = ctx.clone();
                std::thread::spawn(move || {
                    if let Ok(c) = make_client()
                        && let Ok(bytes) = c.download_drop_file(&id, false)
                        && let Ok(dyn_img) = image::load_from_memory(&bytes)
                    {
                        let thumb = dyn_img.thumbnail(140, 96).to_rgba8();
                        let _ = tx.send((id, thumb));
                        ctx_bg.request_repaint();
                    }
                });
            }
        }

        let palette_id = egui::ViewportId::from_hash_of("capx_drop_palette");
        let w = 640.0_f32;
        let h = 460.0_f32;

        let open = self.closing.is_none();
        let appear = self.fade.tick(ctx, open, motion::BASE);
        if !open && !self.fade.visible() {
            ctx.send_viewport_cmd_to(palette_id, egui::ViewportCommand::Visible(false));
            return PaletteOutcome::Close {
                toast: self.closing.take().flatten(),
            };
        }

        let builder = egui::ViewportBuilder::default()
            .with_position(self.initial_pos)
            .with_inner_size([w, h])
            .with_visible(false)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top();

        let mut close_requested = false;
        let mut trigger_pull: Option<(DropItem, bool, bool)> = None;
        let mut trigger_delete: Option<String> = None;
        let mut trigger_refresh = false;
        let mut trigger_drop_clip = false;
        let mut dropped_paths: Vec<PathBuf> = Vec::new();

        ctx.show_viewport_immediate(palette_id, builder, |ui_ctx, _class| {
            self.placement.tick(ui_ctx);
            if ui_ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.viewport().close_requested())
            {
                close_requested = true;
            }
            let is_hovering_file = ui_ctx.input(|i| !i.raw.hovered_files.is_empty());
            let hover_t = self.file_hover.tick(ui_ctx, is_hovering_file, motion::FAST);
            let dropped = ui_ctx.input(|i| i.raw.dropped_files.clone());
            for f in dropped {
                if let Some(p) = f.path {
                    dropped_paths.push(p);
                }
            }

            let q_lower = self.query.trim().to_lowercase();
            let filtered: Vec<DropItem> = self
                .items
                .iter()
                .filter(|d| {
                    if q_lower.is_empty() {
                        return true;
                    }
                    d.title
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&q_lower)
                        || d.content_text
                            .as_deref()
                            .unwrap_or("")
                            .to_lowercase()
                            .contains(&q_lower)
                        || d.device_name.to_lowercase().contains(&q_lower)
                })
                .cloned()
                .collect();

            if !filtered.is_empty() && open {
                if self.selected >= filtered.len() {
                    self.selected = filtered.len() - 1;
                }
                if ui_ctx.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
                    self.selected = (self.selected + 1) % filtered.len();
                }
                if ui_ctx.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
                    self.selected = (self.selected + filtered.len() - 1) % filtered.len();
                }
                if ui_ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
                    let open_link = ui_ctx.input(|i| i.modifiers.ctrl || i.modifiers.command);
                    let sel_item = filtered[self.selected].clone();
                    let copy_only = is_image_drop(&sel_item);
                    trigger_pull = Some((sel_item, open_link, copy_only));
                }
            }

            // The first batch of rows cascades in; later arrivals just fade.
            let cascade = self.first_seen.is_empty();
            let now = Instant::now();
            let muted = egui::Color32::from_rgb(148, 163, 184);

            egui::CentralPanel::default()
                .frame(
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgba_unmultiplied(15, 23, 42, 248))
                        .stroke(egui::Stroke::new(
                            1.2_f32,
                            egui::Color32::from_rgb(71, 85, 105),
                        ))
                        .corner_radius(16.0)
                        .inner_margin(egui::Margin::same(14))
                        .multiply_with_opacity(appear),
                )
                .show(ui_ctx, |ui| {
                    ui.set_opacity(appear);
                    // Contents rise into place as the palette fades in.
                    ui.add_space(8.0 * (1.0 - appear));
                    let inner_w = w - 28.0;
                    ui.set_max_width(inner_w);
                    ui.horizontal(|ui| {
                        ui.set_width(inner_w);
                        let title_resp = ui.add(
                            egui::Label::new(
                                egui::RichText::new("CapX Drop  ::  drag here to move")
                                    .strong()
                                    .size(14.5)
                                    .color(egui::Color32::WHITE),
                            )
                            .sense(egui::Sense::click_and_drag()),
                        );
                        if title_resp.drag_started() {
                            ui_ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                        }
                        let filler_w = (ui.available_width() - 250.0).max(20.0);
                        let (_, drag_filler) = ui.allocate_exact_size(
                            egui::vec2(filler_w, 24.0),
                            egui::Sense::click_and_drag(),
                        );
                        if drag_filler.drag_started() {
                            ui_ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if Btn::new("Close").show(ui).clicked() {
                                close_requested = true;
                            }
                            if Btn::new("Refresh").busy(self.refreshing).show(ui).clicked() {
                                trigger_refresh = true;
                            }
                            if Btn::new("+ Drop Clipboard")
                                .size(12.0)
                                .fg(egui::Color32::WHITE)
                                .fill(egui::Color32::from_rgb(79, 70, 229))
                                .show(ui)
                                .clicked()
                            {
                                trigger_drop_clip = true;
                            }
                        });
                    });

                    ui.add_space(8.0);
                    let search = egui::TextEdit::singleline(&mut self.query)
                        .hint_text("Type to filter drops, or drag & drop files here...")
                        .desired_width(inner_w - 4.0)
                        .margin(egui::Margin::symmetric(10, 8));
                    let search_resp = ui.add(search);
                    if self.focus_search {
                        search_resp.request_focus();
                        self.focus_search = false;
                    }

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    if filtered.is_empty() && self.uploads.is_empty() {
                        ui.centered_and_justified(|ui| {
                            ui.label(
                                egui::RichText::new(if self.refreshing {
                                    "Loading drops..."
                                } else {
                                    "No drops yet. Copy anything and press Alt+Shift+D!"
                                })
                                .color(muted),
                            );
                        });
                    } else {
                        egui::ScrollArea::vertical()
                            .max_height(310.0)
                            .show(ui, |ui| {
                                ui.style_mut().spacing.item_spacing = egui::vec2(4.0, 6.0);
                                let row_frame = egui::Frame::NONE
                                    .corner_radius(10.0)
                                    .inner_margin(egui::Margin::symmetric(10, 8));

                                // Drops still uploading, listed before the server has them.
                                let clock = (!self.uploads.is_empty()).then(|| motion::loop_clock(ui_ctx));
                                for upload in &self.uploads {
                                    let pulse = clock.map_or(1.0, |t| 0.7 + 0.3 * (t * 4.0).sin() as f32);
                                    row_frame
                                        .fill(egui::Color32::from_rgba_unmultiplied(30, 41, 59, 150))
                                        .stroke(egui::Stroke::new(
                                            1.0_f32,
                                            egui::Color32::from_rgb(79, 70, 229).gamma_multiply(pulse),
                                        ))
                                        .show(ui, |ui| {
                                            ui.set_width(inner_w - 28.0);
                                            ui.horizontal(|ui| {
                                                let (spin, _) = ui.allocate_exact_size(
                                                    egui::vec2(14.0, 14.0),
                                                    egui::Sense::hover(),
                                                );
                                                motion::spinner(
                                                    ui.painter(),
                                                    spin.center(),
                                                    5.5,
                                                    egui::Color32::from_rgb(165, 180, 252),
                                                    clock.unwrap_or(0.0),
                                                );
                                                ui.label(
                                                    egui::RichText::new(&upload.label)
                                                        .size(13.0)
                                                        .color(egui::Color32::WHITE),
                                                );
                                                ui.label(
                                                    egui::RichText::new("Uploading...")
                                                        .size(11.0)
                                                        .color(muted),
                                                );
                                            });
                                        });
                                }

                                for (idx, item) in filtered.iter().enumerate() {
                                    // Deleted rows fade out, then their gap closes.
                                    let mut row_alpha = 1.0_f32;
                                    if let Some(since) = self.removing.get(&item.id) {
                                        ui_ctx.request_repaint();
                                        let p = since.elapsed().as_secs_f32() / REMOVE_SECS;
                                        if p >= 0.5 {
                                            let full = self.row_heights.get(&item.id).copied().unwrap_or(40.0);
                                            let left = full * (1.0 - motion::ease_out((p - 0.5) * 2.0));
                                            ui.allocate_space(egui::vec2(inner_w - 8.0, left.max(0.0)));
                                            continue;
                                        }
                                        row_alpha = 1.0 - p * 2.0;
                                    }
                                    let (born, delay) = *self
                                        .first_seen
                                        .entry(item.id.clone())
                                        .or_insert((now, if cascade { (idx as f32 * 0.03).min(0.24) } else { 0.0 }));
                                    row_alpha *= motion::progress_since(ui_ctx, born, delay, ROW_FADE)
                                        .map_or(1.0, motion::ease_out);

                                    let is_sel = idx == self.selected;
                                    let sel_t = motion::state_t(
                                        ui_ctx,
                                        egui::Id::new(("capx_drop_row", &item.id)),
                                        is_sel,
                                    );
                                    let bg = motion::mix(
                                        egui::Color32::from_rgba_unmultiplied(15, 23, 42, 180),
                                        egui::Color32::from_rgb(30, 41, 59),
                                        sel_t,
                                    );
                                    let stroke_col = motion::mix(
                                        egui::Color32::from_rgb(51, 65, 85),
                                        egui::Color32::from_rgb(129, 140, 248),
                                        sel_t,
                                    );

                                    let row = ui.scope(|ui| {
                                        ui.multiply_opacity(row_alpha);
                                        row_frame
                                        .fill(bg)
                                        .stroke(egui::Stroke::new(1.0_f32, stroke_col))
                                        .show(ui, |ui| {
                                            ui.set_width(inner_w - 28.0);
                                            ui.horizontal(|ui| {
                                                let (k_col, k_lbl) = if is_image_drop(item) {
                                                    (egui::Color32::from_rgb(52, 211, 153), "IMG")
                                                } else {
                                                    match item.kind.as_str() {
                                                        "link" => (egui::Color32::from_rgb(56, 189, 248), "LINK"),
                                                        "file" => (egui::Color32::from_rgb(244, 114, 182), "FILE"),
                                                        _ => (egui::Color32::from_rgb(129, 140, 248), "TEXT"),
                                                    }
                                                };
                                                ui.label(
                                                    egui::RichText::new(k_lbl)
                                                        .size(10.5)
                                                        .strong()
                                                        .color(k_col),
                                                );
                                                ui.label(
                                                    egui::RichText::new(&item.device_name)
                                                        .size(11.0)
                                                        .color(muted),
                                                );
                                                if item.burn_after_read {
                                                    ui.label(
                                                        egui::RichText::new("BURN")
                                                            .size(10.0)
                                                            .strong()
                                                            .color(egui::Color32::from_rgb(251, 191, 36)),
                                                    );
                                                }
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        if Btn::new("Del").show(ui).clicked() {
                                                            trigger_delete = Some(item.id.clone());
                                                        }
                                                        if is_image_drop(item) {
                                                            if Btn::new("Save").show(ui).clicked() {
                                                                trigger_pull = Some((item.clone(), false, false));
                                                            }
                                                            if Btn::new("Copy").show(ui).clicked() {
                                                                trigger_pull = Some((item.clone(), false, true));
                                                            }
                                                        } else if item.kind == "file" {
                                                            if Btn::new("Save").show(ui).clicked() {
                                                                trigger_pull = Some((item.clone(), false, false));
                                                            }
                                                        } else if Btn::new("Copy").show(ui).clicked() {
                                                            trigger_pull = Some((item.clone(), false, true));
                                                        }
                                                    },
                                                );
                                            });
                                            let preview = item
                                                .title
                                                .as_deref()
                                                .or(item.file_name.as_deref())
                                                .or(item.content_text.as_deref())
                                                .unwrap_or("Drop item");
                                            if let Some((tex, loaded)) = self.thumbs.get(&item.id) {
                                                ui.horizontal(|ui| {
                                                    let sz = tex.size_vec2();
                                                    let max_h = 54.0_f32;
                                                    let scale = (max_h / sz.y.max(1.0)).min(1.0);
                                                    let reveal = motion::progress_since(ui_ctx, *loaded, 0.0, ROW_FADE)
                                                        .map_or(1.0, motion::ease_out);
                                                    ui.add(
                                                        egui::Image::new((tex.id(), sz * scale))
                                                            .corner_radius(6.0)
                                                            .tint(egui::Color32::WHITE.gamma_multiply(reveal)),
                                                    );
                                                    ui.label(
                                                        egui::RichText::new(preview)
                                                            .size(12.5)
                                                            .color(egui::Color32::WHITE),
                                                    );
                                                });
                                            } else {
                                                ui.label(
                                                    egui::RichText::new(preview)
                                                        .size(13.0)
                                                        .color(egui::Color32::WHITE),
                                                );
                                            }
                                        });
                                    });
                                    self.row_heights
                                        .insert(item.id.clone(), row.response.rect.height());
                                }
                            });
                    }

                    if let Some((st, failed)) = &self.status {
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new(st).size(11.5).color(if *failed {
                            egui::Color32::from_rgb(252, 165, 165)
                        } else {
                            egui::Color32::from_rgb(134, 239, 172)
                        }));
                    }

                    if hover_t > 0.0 {
                        let full = ui.max_rect();
                        let painter = ui.painter();
                        painter.rect_filled(
                            full,
                            12.0,
                            egui::Color32::from_rgba_unmultiplied(16, 185, 129, 42).gamma_multiply(hover_t),
                        );
                        painter.rect_stroke(
                            full.shrink(2.0 + 6.0 * (1.0 - hover_t)),
                            12.0,
                            egui::Stroke::new(
                                2.0_f32,
                                egui::Color32::from_rgb(52, 211, 153).gamma_multiply(hover_t),
                            ),
                            egui::StrokeKind::Inside,
                        );
                        painter.text(
                            full.center(),
                            egui::Align2::CENTER_CENTER,
                            "Release to drop file to MyDay",
                            egui::FontId::proportional(16.0),
                            egui::Color32::WHITE.gamma_multiply(hover_t),
                        );
                    }
                });
            self.reveal.tick(ui_ctx);
        });

        if !open {
            return PaletteOutcome::Continue;
        }
        for path in dropped_paths {
            self.upload_file(ctx, path);
        }
        if trigger_drop_clip {
            self.upload_clipboard(ctx);
        }
        if trigger_refresh {
            self.refresh();
        }
        if let Some((item, open_link, copy_only)) = trigger_pull
            && !self.removing.contains_key(&item.id)
        {
            self.pull_item(ctx, tx_main, item, open_link, copy_only);
        }
        if let Some(del_id) = trigger_delete {
            self.delete_item(ctx, &del_id);
        }
        if close_requested {
            self.request_close();
        }
        PaletteOutcome::Continue
    }
}

/// Downloads a file drop, then copies it to the clipboard (images) and/or
/// saves it to the downloads folder. Returns what to tell the user.
fn fetch_drop_file(item: &DropItem, copy_only: bool, save_root: &std::path::Path) -> Result<String, String> {
    let client = make_client()?;
    let bytes = client
        .download_drop_file(&item.id, item.burn_after_read)
        .map_err(|e| format!("Download failed: {e}"))?;
    let copy_image = |bytes: &[u8]| -> Result<(), String> {
        let rgba = image::load_from_memory(bytes)
            .map_err(|e| format!("Decode failed: {e}"))?
            .to_rgba8();
        Clipboard::new()
            .and_then(|mut cb| {
                cb.set_image(ImageData {
                    width: rgba.width() as usize,
                    height: rgba.height() as usize,
                    bytes: std::borrow::Cow::Owned(rgba.into_raw()),
                })
            })
            .map_err(|e| format!("Clipboard failed: {e}"))
    };

    if copy_only && is_image_drop(item) {
        copy_image(&bytes)?;
        return Ok("Copied image to clipboard".to_string());
    }

    let dl_dir = dirs_downloads().unwrap_or_else(|| save_root.join("drops"));
    let _ = std::fs::create_dir_all(&dl_dir);
    let fname = item
        .file_name
        .clone()
        .unwrap_or_else(|| format!("drop_{}.bin", &item.id[..8.min(item.id.len())]));
    let out_path = dl_dir.join(&fname);
    let copied_img = is_image_drop(item) && copy_image(&bytes).is_ok();
    std::fs::write(&out_path, &bytes).map_err(|e| format!("Write failed: {e}"))?;
    if copied_img {
        return Ok(format!("Copied image & saved {fname}"));
    }
    if let Ok(mut cb) = Clipboard::new() {
        let _ = cb.set_text(out_path.display().to_string());
    }
    Ok(format!("Saved {fname} (path copied)"))
}

fn dirs_downloads() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var("USERPROFILE")
            .ok()
            .map(|p| PathBuf::from(p).join("Downloads").join("CapX Drop"))
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME")
            .ok()
            .map(|p| PathBuf::from(p).join("Downloads").join("CapX Drop"))
    }
}

fn open_url(url: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn()?;
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(url).spawn()?;
    }
    Ok(())
}
