use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use arboard::{Clipboard, ImageData};
use capx_sync::{AppConfig, DropItem, MyDayClient};
use eframe::egui;
use image::{ImageFormat, RgbaImage};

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

pub fn drop_clipboard_in_background(tx: mpsc::Sender<TrayMsg>, ctx: egui::Context) {
    std::thread::spawn(move || {
        let client = match make_client() {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(TrayMsg::Toast(e));
                ctx.request_repaint();
                return;
            }
        };
        let device = current_device_name();

        if let Some(file_path) = read_clipboard_first_file() {
            let file_name = file_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file.bin")
                .to_string();
            if let Ok(bytes) = std::fs::read(&file_path) {
                match client.create_file_drop(
                    &device,
                    &file_name,
                    mime_from_filename(&file_name),
                    &bytes,
                    false,
                    None,
                ) {
                    Ok(_) => {
                        let _ = tx.send(TrayMsg::Toast(format!("Dropped file: {file_name}")));
                    }
                    Err(e) => {
                        let _ = tx.send(TrayMsg::Toast(format!("Drop failed: {e}")));
                    }
                }
                ctx.request_repaint();
                return;
            }
        }

        let mut cb = match Clipboard::new() {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(TrayMsg::Toast(format!("Clipboard error: {e}")));
                ctx.request_repaint();
                return;
            }
        };

        if let Ok(text) = cb.get_text() {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                let path_candidate = PathBuf::from(trimmed.trim_matches('"'));
                if path_candidate.is_file()
                    && let Ok(bytes) = std::fs::read(&path_candidate)
                {
                    let fname = path_candidate
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("file.bin");
                    match client.create_file_drop(
                        &device,
                        fname,
                        mime_from_filename(fname),
                        &bytes,
                        false,
                        None,
                    ) {
                        Ok(_) => {
                            let _ = tx.send(TrayMsg::Toast(format!("Dropped file: {fname}")));
                        }
                        Err(e) => {
                            let _ = tx.send(TrayMsg::Toast(format!("Drop failed: {e}")));
                        }
                    }
                    ctx.request_repaint();
                    return;
                }

                match client.create_text_drop(&device, trimmed, false, None) {
                    Ok(item) => {
                        let lbl = if item.kind == "link" { "link" } else { "text" };
                        let _ = tx.send(TrayMsg::Toast(format!("Dropped {lbl} to MyDay")));
                    }
                    Err(e) => {
                        let _ = tx.send(TrayMsg::Toast(format!("Drop failed: {e}")));
                    }
                }
                ctx.request_repaint();
                return;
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
                match client.create_file_drop(
                    &device,
                    "clipboard.png",
                    "image/png",
                    &png_bytes,
                    false,
                    None,
                ) {
                    Ok(_) => {
                        let _ = tx.send(TrayMsg::Toast("Dropped image to MyDay".to_string()));
                    }
                    Err(e) => {
                        let _ = tx.send(TrayMsg::Toast(format!("Drop failed: {e}")));
                    }
                }
                ctx.request_repaint();
                return;
            }
        }

        let _ = tx.send(TrayMsg::Toast("Clipboard is empty".to_string()));
        ctx.request_repaint();
    });
}

pub fn fetch_drops_once() -> Option<Vec<DropItem>> {
    make_client().ok()?.list_drops(30).ok()
}

pub enum PaletteOutcome {
    Continue,
    Close { toast: Option<String> },
}

enum PaletteBgMsg {
    Loaded(Result<Vec<DropItem>, String>),
    ActionDone(Result<String, String>),
    FileDropped(Result<DropItem, String>),
}

pub struct DropPaletteState {
    items: Vec<DropItem>,
    query: String,
    selected: usize,
    loading: bool,
    status: Option<String>,
    rx: Option<mpsc::Receiver<PaletteBgMsg>>,
    thumb_tx: mpsc::Sender<(String, RgbaImage)>,
    thumb_rx: mpsc::Receiver<(String, RgbaImage)>,
    thumbs: HashMap<String, egui::TextureHandle>,
    pending_thumbs: HashSet<String>,
    focus_search: bool,
    positioned: bool,
    save_root: PathBuf,
}

impl DropPaletteState {
    pub fn open(save_root: PathBuf) -> Self {
        let (thumb_tx, thumb_rx) = mpsc::channel();
        let mut s = Self {
            items: Vec::new(),
            query: String::new(),
            selected: 0,
            loading: false,
            status: None,
            rx: None,
            thumb_tx,
            thumb_rx,
            thumbs: HashMap::new(),
            pending_thumbs: HashSet::new(),
            focus_search: true,
            positioned: false,
            save_root,
        };
        s.refresh();
        s
    }

    pub fn refresh(&mut self) {
        self.loading = true;
        self.status = Some("Syncing drops...".to_string());
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        std::thread::spawn(move || {
            let res = make_client().and_then(|c| c.list_drops(30).map_err(|e| format!("{e}")));
            let _ = tx.send(PaletteBgMsg::Loaded(res));
        });
    }

    pub fn merge_live_drops(&mut self, fresh: Vec<DropItem>) {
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
        self.loading = false;
        self.status = None;
    }

    fn pull_item(&mut self, ctx: &egui::Context, item: DropItem, open_link: bool, copy_only: bool) {
        self.loading = true;
        self.status = Some("Fetching...".to_string());
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let save_root = self.save_root.clone();
        let ctx_bg = ctx.clone();

        std::thread::spawn(move || {
            if let Some(txt) = &item.content_text {
                if open_link && item.kind == "link" {
                    let _ = open_url(txt.trim());
                }
                if let Ok(mut cb) = Clipboard::new() {
                    let _ = cb.set_text(txt.trim().to_string());
                }
                if item.burn_after_read
                    && let Ok(c) = make_client()
                {
                    let _ = c.delete_drop(&item.id);
                }
                let msg = if open_link && item.kind == "link" {
                    "Opened & copied link".to_string()
                } else {
                    "Copied to clipboard".to_string()
                };
                let _ = tx.send(PaletteBgMsg::ActionDone(Ok(msg)));
                ctx_bg.request_repaint();
                return;
            }

            let client = match make_client() {
                Ok(c) => c,
                Err(e) => {
                    let _ = tx.send(PaletteBgMsg::ActionDone(Err(e)));
                    ctx_bg.request_repaint();
                    return;
                }
            };
            match client.download_drop_file(&item.id, item.burn_after_read) {
                Ok(bytes) => {
                    if copy_only && is_image_drop(&item) {
                        match image::load_from_memory(&bytes) {
                            Ok(dyn_img) => {
                                let rgba = dyn_img.to_rgba8();
                                match Clipboard::new().and_then(|mut cb| {
                                    cb.set_image(ImageData {
                                        width: rgba.width() as usize,
                                        height: rgba.height() as usize,
                                        bytes: std::borrow::Cow::Owned(rgba.into_raw()),
                                    })
                                }) {
                                    Ok(_) => {
                                        let _ = tx.send(PaletteBgMsg::ActionDone(Ok(
                                            "Copied image to clipboard".to_string(),
                                        )));
                                    }
                                    Err(e) => {
                                        let _ = tx.send(PaletteBgMsg::ActionDone(Err(format!(
                                            "Clipboard failed: {e}"
                                        ))));
                                    }
                                }
                            }
                            Err(e) => {
                                let _ = tx.send(PaletteBgMsg::ActionDone(Err(format!(
                                    "Decode failed: {e}"
                                ))));
                            }
                        }
                        ctx_bg.request_repaint();
                        return;
                    }

                    let dl_dir = dirs_downloads().unwrap_or_else(|| save_root.join("drops"));
                    let _ = std::fs::create_dir_all(&dl_dir);
                    let fname = item
                        .file_name
                        .clone()
                        .unwrap_or_else(|| format!("drop_{}.bin", &item.id[..8.min(item.id.len())]));
                    let out_path = dl_dir.join(&fname);
                    let mut copied_img = false;
                    if is_image_drop(&item)
                        && let Ok(dyn_img) = image::load_from_memory(&bytes)
                    {
                        let rgba = dyn_img.to_rgba8();
                        if let Ok(mut cb) = Clipboard::new() {
                            let _ = cb.set_image(ImageData {
                                width: rgba.width() as usize,
                                height: rgba.height() as usize,
                                bytes: std::borrow::Cow::Owned(rgba.into_raw()),
                            });
                            copied_img = true;
                        }
                    }
                    match std::fs::write(&out_path, &bytes) {
                        Ok(_) => {
                            if !copied_img
                                && let Ok(mut cb) = Clipboard::new()
                            {
                                let _ = cb.set_text(out_path.display().to_string());
                            }
                            let msg = if copied_img {
                                format!("Copied image & saved {fname}")
                            } else {
                                format!("Saved {fname} (path copied)")
                            };
                            let _ = tx.send(PaletteBgMsg::ActionDone(Ok(msg)));
                        }
                        Err(e) => {
                            let _ = tx.send(PaletteBgMsg::ActionDone(Err(format!("Write failed: {e}"))));
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(PaletteBgMsg::ActionDone(Err(format!("Download failed: {e}"))));
                }
            }
            ctx_bg.request_repaint();
        });
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        screen_bounds: ([f32; 2], [f32; 2]),
        tx_main: &mpsc::Sender<TrayMsg>,
    ) -> PaletteOutcome {
        if let Some(rx) = &self.rx
            && let Ok(msg) = rx.try_recv()
        {
            self.loading = false;
            self.rx = None;
            match msg {
                PaletteBgMsg::Loaded(Ok(items)) => {
                    self.items = items;
                    self.selected = 0;
                    self.status = None;
                }
                PaletteBgMsg::Loaded(Err(e)) => {
                    self.status = Some(e);
                }
                PaletteBgMsg::ActionDone(Ok(toast)) => {
                    let id = egui::ViewportId::from_hash_of("capx_drop_palette");
                    ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Visible(false));
                    return PaletteOutcome::Close { toast: Some(toast) };
                }
                PaletteBgMsg::ActionDone(Err(e)) => {
                    self.status = Some(e);
                }
                PaletteBgMsg::FileDropped(Ok(item)) => {
                    let fname = item.file_name.clone().unwrap_or_else(|| "file".to_string());
                    self.items.insert(0, item);
                    self.selected = 0;
                    self.status = Some(format!("Dropped {fname}"));
                }
                PaletteBgMsg::FileDropped(Err(e)) => {
                    self.status = Some(e);
                }
            }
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
            self.thumbs.insert(id, tex);
        }

        if self.loading || !self.pending_thumbs.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(50));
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
        let mon_w = screen_bounds.1[0].max(1280.0);
        let mon_h = screen_bounds.1[1].max(720.0);
        let px = ((mon_w - w) * 0.5).max(16.0);
        let py = ((mon_h - h) * 0.28).max(32.0);

        let mut builder = egui::ViewportBuilder::default()
            .with_inner_size([w, h])
            .with_visible(true)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top();
        if !self.positioned {
            builder = builder.with_position([px, py]);
            self.positioned = true;
        }

        let mut outcome = PaletteOutcome::Continue;
        let mut trigger_pull: Option<(DropItem, bool, bool)> = None;
        let mut trigger_delete: Option<String> = None;
        let mut trigger_refresh = false;
        let mut trigger_drop_clip = false;
        let mut dropped_paths: Vec<PathBuf> = Vec::new();
        let mut is_hovering_file = false;

        ctx.show_viewport_immediate(palette_id, builder, |ui_ctx, _class| {
            if ui_ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.viewport().close_requested())
            {
                outcome = PaletteOutcome::Close { toast: None };
            }
            is_hovering_file = ui_ctx.input(|i| !i.raw.hovered_files.is_empty());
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

            if !filtered.is_empty() {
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

            egui::CentralPanel::default()
                .frame(
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgba_unmultiplied(15, 23, 42, 248))
                        .stroke(egui::Stroke::new(
                            1.2_f32,
                            egui::Color32::from_rgb(71, 85, 105),
                        ))
                        .corner_radius(16.0)
                        .inner_margin(egui::Margin::same(14)),
                )
                .show(ui_ctx, |ui| {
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
                            if ui.button("Close").clicked() {
                                outcome = PaletteOutcome::Close { toast: None };
                            }
                            if ui.button("Refresh").clicked() {
                                trigger_refresh = true;
                            }
                            let drop_btn = egui::Button::new(
                                egui::RichText::new("+ Drop Clipboard")
                                    .size(12.0)
                                    .strong()
                                    .color(egui::Color32::WHITE),
                            )
                            .fill(egui::Color32::from_rgb(79, 70, 229));
                            if ui.add(drop_btn).clicked() {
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

                    if filtered.is_empty() {
                        ui.centered_and_justified(|ui| {
                            ui.label(
                                egui::RichText::new(if self.loading {
                                    "Loading drops..."
                                } else {
                                    "No drops yet. Copy anything and press Alt+Shift+D!"
                                })
                                .color(egui::Color32::from_rgb(148, 163, 184)),
                            );
                        });
                    } else {
                        egui::ScrollArea::vertical()
                            .max_height(310.0)
                            .show(ui, |ui| {
                                ui.style_mut().spacing.item_spacing = egui::vec2(4.0, 6.0);
                                for (idx, item) in filtered.iter().enumerate() {
                                    let is_sel = idx == self.selected;
                                    let bg = if is_sel {
                                        egui::Color32::from_rgb(30, 41, 59)
                                    } else {
                                        egui::Color32::from_rgba_unmultiplied(15, 23, 42, 180)
                                    };
                                    let stroke_col = if is_sel {
                                        egui::Color32::from_rgb(129, 140, 248)
                                    } else {
                                        egui::Color32::from_rgb(51, 65, 85)
                                    };

                                    egui::Frame::NONE
                                        .fill(bg)
                                        .stroke(egui::Stroke::new(1.0_f32, stroke_col))
                                        .corner_radius(10.0)
                                        .inner_margin(egui::Margin::symmetric(10, 8))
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
                                                        .color(egui::Color32::from_rgb(148, 163, 184)),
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
                                                        if ui.button("Del").clicked() {
                                                            trigger_delete = Some(item.id.clone());
                                                        }
                                                        if is_image_drop(item) {
                                                            if ui.button("Save").clicked() {
                                                                trigger_pull = Some((item.clone(), false, false));
                                                            }
                                                            if ui.button("Copy").clicked() {
                                                                trigger_pull = Some((item.clone(), false, true));
                                                            }
                                                        } else if item.kind == "file" {
                                                            if ui.button("Save").clicked() {
                                                                trigger_pull = Some((item.clone(), false, false));
                                                            }
                                                        } else if ui.button("Copy").clicked() {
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
                                            if let Some(tex) = self.thumbs.get(&item.id) {
                                                ui.horizontal(|ui| {
                                                    let sz = tex.size_vec2();
                                                    let max_h = 54.0_f32;
                                                    let scale = (max_h / sz.y.max(1.0)).min(1.0);
                                                    ui.add(
                                                        egui::Image::new((tex.id(), sz * scale))
                                                            .corner_radius(6.0),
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
                                }
                            });
                    }

                    if let Some(st) = &self.status {
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new(st)
                                .size(11.5)
                                .color(egui::Color32::from_rgb(199, 210, 254)),
                        );
                    }

                    if is_hovering_file {
                        let full = ui.max_rect();
                        ui.painter().rect_filled(
                            full,
                            12.0,
                            egui::Color32::from_rgba_unmultiplied(16, 185, 129, 42),
                        );
                        ui.painter().rect_stroke(
                            full.shrink(2.0),
                            12.0,
                            egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(52, 211, 153)),
                            egui::StrokeKind::Inside,
                        );
                        ui.painter().text(
                            full.center(),
                            egui::Align2::CENTER_CENTER,
                            "Release to drop file to MyDay",
                            egui::FontId::proportional(16.0),
                            egui::Color32::WHITE,
                        );
                    }
                });
        });

        if let Some(path) = dropped_paths.into_iter().next() {
            self.loading = true;
            let fname = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file.bin")
                .to_string();
            self.status = Some(format!("Uploading {fname}..."));
            let (tx, rx) = mpsc::channel();
            self.rx = Some(rx);
            std::thread::spawn(move || {
                let res = (|| -> Result<DropItem, String> {
                    let bytes = std::fs::read(&path).map_err(|e| format!("Read failed: {e}"))?;
                    let client = make_client()?;
                    let device = current_device_name();
                    client
                        .create_file_drop(
                            &device,
                            &fname,
                            mime_from_filename(&fname),
                            &bytes,
                            false,
                            None,
                        )
                        .map_err(|e| format!("Upload failed: {e}"))
                })();
                let _ = tx.send(PaletteBgMsg::FileDropped(res));
            });
        }

        if trigger_drop_clip {
            drop_clipboard_in_background(tx_main.clone(), ctx.clone());
            self.status = Some("Dropping clipboard...".to_string());
        }
        if trigger_refresh {
            self.refresh();
        }
        if let Some((item, open_link, copy_only)) = trigger_pull {
            self.pull_item(ctx, item, open_link, copy_only);
        }
        if let Some(del_id) = trigger_delete {
            self.items.retain(|i| i.id != del_id);
            std::thread::spawn(move || {
                if let Ok(c) = make_client() {
                    let _ = c.delete_drop(&del_id);
                }
            });
        }

        if matches!(outcome, PaletteOutcome::Close { .. }) {
            ctx.send_viewport_cmd_to(palette_id, egui::ViewportCommand::Visible(false));
        }
        outcome
    }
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
