#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod capture_worker;
mod cloak;
mod config_cache;
mod drop_ui;
mod gpu;
mod motion;
mod overlay;
mod placement;
mod recorder_ui;
#[cfg(windows)]
mod registry;
#[cfg(windows)]
mod shell_drop;
mod toast;
mod tray;

use arboard::Clipboard;
use capx_capture::{CapturedFrame, MonitorInfo, capture_monitor_at_cursor};
use capx_sync::{AppConfig, MyDayClient, fetch_screenshot_bundle, load_recent_captures, updater};
use clap::{Parser, Subcommand};
use eframe::egui;

use crate::capture_worker::Shot;
use crate::overlay::CapxOverlayApp;

#[derive(Parser)]
#[command(name = "capx", version, about = "10x Lightshot screenshot tool in Rust")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Run background System Tray / Menu Bar daemon with global hotkeys (default)
    Tray,
    /// Capture screen and open interactive annotation overlay immediately
    Capture,
    /// Manage hybrid local & remote projects
    Projects {
        #[command(subcommand)]
        action: ProjectAction,
    },
    /// Manage CapX configuration and myday.io.vn token
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// List recent local captures
    Recent {
        #[arg(short, long, default_value_t = 10)]
        limit: usize,
    },
    /// Regenerate a short URL on https://www.myday.io.vn/ and copy to clipboard
    RegenerateUrl {
        /// Remote screenshot ID returned by myday.io.vn
        screenshot_id: String,
    },
    /// Check for and install updates from GitHub Releases
    Update {
        #[arg(long)]
        check: bool,
    },
    /// Open a remote screenshot URL or capx://open?... URI for editing
    OpenUrl {
        uri: String,
    },
    /// Send a file to MyDay Drop (used by "Drop to CapX" in Explorer)
    DropFile {
        path: std::path::PathBuf,
    },
    /// Register capx:// custom URL protocol on this OS
    RegisterProtocol,
    /// Configure CapX to launch automatically on Windows/macOS login
    Autostart {
        #[command(subcommand)]
        action: AutostartAction,
    },
    /// Open GUI settings window to configure Server URL and API Token
    Settings,
}

#[derive(Subcommand)]
enum AutostartAction {
    Enable,
    Disable,
    Status,
}

#[derive(Subcommand)]
enum ProjectAction {
    List,
    Add { name: String },
    Use { slug: String },
    SyncRemote,
}

#[derive(Subcommand)]
enum ConfigAction {
    Show,
    SetToken { token: String },
    SetServer { url: String },
}

fn main() -> anyhow::Result<()> {
    capx_capture::ensure_dpi_awareness();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let cli = Cli::parse();
    let cfg_path = AppConfig::default_config_path();
    let mut cfg = AppConfig::load_or_default(&cfg_path);

    match cli.command.unwrap_or(Commands::Tray) {
        Commands::Tray => tray::run_tray_daemon()?,
        Commands::Capture => run_overlay(cfg)?,
        Commands::Projects { action } => match action {
            ProjectAction::List => {
                for p in &cfg.registry.projects {
                    let marker = if p.slug == cfg.registry.active_slug {
                        "*"
                    } else {
                        " "
                    };
                    let remote = p.remote_project_id.as_deref().unwrap_or("local");
                    println!("{marker} {} ({}) [{}]", p.name, p.slug, remote);
                }
            }
            ProjectAction::Add { name } => {
                let p = cfg.registry.add_or_select_local(&name).clone();
                cfg.save(&cfg_path)?;
                println!("Created & selected project: {} ({})", p.name, p.slug);
            }
            ProjectAction::Use { slug } => {
                if cfg.registry.set_active(&slug) {
                    cfg.save(&cfg_path)?;
                    println!("Active project: {}", slug);
                } else {
                    eprintln!("Project slug not found: {slug}");
                    std::process::exit(1);
                }
            }
            ProjectAction::SyncRemote => {
                let Some(token) = cfg.api_token.clone() else {
                    anyhow::bail!("API token not configured. Run: capx config set-token <TOKEN>");
                };
                let client = MyDayClient::new(&cfg.server_url, token)?;
                let remote = client.fetch_remote_projects()?;
                let count = remote.len();
                cfg.registry.merge_remote(remote);
                cfg.save(&cfg_path)?;
                println!("Synced {count} remote projects from {}", cfg.server_url);
            }
        },
        Commands::Config { action } => match action {
            ConfigAction::Show => {
                println!("Config file: {}", cfg_path.display());
                println!("Save root:   {}", cfg.save_root.display());
                println!("Server URL:  {}", cfg.server_url);
                println!(
                    "API token:   {}",
                    if cfg.api_token.is_some() {
                        "<configured>"
                    } else {
                        "<not set>"
                    }
                );
            }
            ConfigAction::SetToken { token } => {
                cfg.api_token = Some(token);
                cfg.save(&cfg_path)?;
                println!("Saved API token to {}", cfg_path.display());
            }
            ConfigAction::SetServer { url } => {
                cfg.server_url = url;
                cfg.save(&cfg_path)?;
                println!("Saved server URL: {}", cfg.server_url);
            }
        },
        Commands::Recent { limit } => {
            let items = load_recent_captures(&cfg.save_root, limit);
            if items.is_empty() {
                println!("No captures found in {}", cfg.save_root.display());
            } else {
                for item in items {
                    let url = item.share_url.as_deref().unwrap_or("<local only>");
                    println!(
                        "[{}] {} ({}x{}) -> {} | {}",
                        item.project_slug,
                        item.local_path.display(),
                        item.width,
                        item.height,
                        url,
                        item.created_at.format("%Y-%m-%d %H:%M:%S")
                    );
                }
            }
        }
        Commands::RegenerateUrl { screenshot_id } => {
            let Some(token) = cfg.api_token.clone() else {
                anyhow::bail!("API token not configured. Run: capx config set-token <TOKEN>");
            };
            let client = MyDayClient::new(&cfg.server_url, token)?;
            let updated = client.regenerate_url(&screenshot_id)?;
            if let Ok(mut cb) = Clipboard::new() {
                let _ = cb.set_text(updated.share_url.clone());
            }
            println!("Regenerated URL (copied): {}", updated.share_url);
            println!("Raw image URL: {}", updated.raw_url);
        }
        Commands::Update { check } => {
            let current = env!("CARGO_PKG_VERSION");
            println!("Current version: v{current}");
            match updater::check_for_update(current)? {
                None => println!("CapX is already up to date."),
                Some(avail) => {
                    println!("New version available: {}", avail.version);
                    if !avail.notes.is_empty() {
                        println!("\n{}\n", avail.notes);
                    }
                    if check {
                        println!("Run `capx update` to install.");
                    } else {
                        println!("Downloading {}...", avail.url);
                        let path = updater::apply_self_update(&avail.url, &avail.sha256)?;
                        println!("Updated successfully at {}. Please restart CapX.", path.display());
                    }
                }
            }
        }
        Commands::OpenUrl { uri } => {
            open_remote_image(&uri, cfg)?;
        }
        Commands::DropFile { path } => {
            #[cfg(windows)]
            shell_drop::send_to_daemon(&path)?;
            #[cfg(not(windows))]
            {
                drop_ui::drop_file(&path).map_err(anyhow::Error::msg)?;
                println!("Dropped {}", path.display());
            }
        }
        Commands::RegisterProtocol => {
            register_url_protocol()?;
            println!("Registered capx:// URL protocol.");
        }
        Commands::Autostart { action } => match action {
            AutostartAction::Enable => {
                autostart::set_enabled(true)?;
                println!("Enabled CapX launch at login.");
            }
            AutostartAction::Disable => {
                autostart::set_enabled(false)?;
                println!("Disabled CapX launch at login.");
            }
            AutostartAction::Status => {
                println!(
                    "Launch at login: {}",
                    if autostart::is_enabled() {
                        "enabled"
                    } else {
                        "disabled"
                    }
                );
            }
        },
        Commands::Settings => run_settings_window(cfg)?,
    }

    Ok(())
}

fn run_overlay(cfg: AppConfig) -> anyhow::Result<()> {
    let frame = capture_monitor_at_cursor()?;
    let (pos, size) = placement::NativeRect::of_monitor(&frame.monitor).logical_guess(&frame.monitor);

    // Hidden until first wgpu/Metal/DX12 frame is ready to avoid any flash on open.
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: gpu::wgpu_options(),
        viewport: egui::ViewportBuilder::default()
            .with_position(pos)
            .with_inner_size(size)
            .with_decorations(false)
            .with_transparent(true)
            .with_visible(false)
            .with_always_on_top(),
        ..Default::default()
    };

    eframe::run_native(
        "CapX",
        options,
        Box::new(|cc| {
            let mut app = CapxOverlayApp::new(Shot::of_screen(frame), cfg);
            app.set_screen_context(None);
            app.ensure_texture(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("overlay error: {e}"))
}

fn open_remote_image(uri: &str, cfg: AppConfig) -> anyhow::Result<()> {
    let (code_opt, fallback_raw) = extract_code_and_raw(uri)?;
    let (raw_url, initial_annotations) = if let Some(code) = &code_opt {
        match fetch_screenshot_bundle(&cfg.server_url, code) {
            Ok(bundle) => (bundle.base_url, bundle.annotations),
            Err(_) => (fallback_raw, Vec::new()),
        }
    } else {
        (fallback_raw, Vec::new())
    };

    let bytes = reqwest::blocking::get(&raw_url)?.error_for_status()?.bytes()?;
    let rgba = image::load_from_memory(&bytes)?.to_rgba8();
    let (w, h) = rgba.dimensions();

    let frame = CapturedFrame {
        monitor: MonitorInfo {
            id: 0,
            name: "Remote".to_string(),
            x: 0,
            y: 0,
            width: w,
            height: h,
            scale_factor: 1.0,
            is_primary: true,
        },
        image: rgba,
    };

    let fit_scale = (1280.0 / w as f32).min(820.0 / h as f32).min(1.0);
    let win_w = (w as f32 * fit_scale).max(460.0);
    let win_h = (h as f32 * fit_scale).max(340.0);
    let (icon_rgba, icon_size) = tray::build_app_icon_rgba();
    let icon_data = egui::IconData {
        rgba: icon_rgba,
        width: icon_size,
        height: icon_size,
    };
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: gpu::wgpu_options(),
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([win_w, win_h])
            .with_resizable(false)
            .with_icon(icon_data)
            .with_decorations(true),
        ..Default::default()
    };

    eframe::run_native(
        "CapX Editor",
        options,
        Box::new(|cc| {
            let mut app = CapxOverlayApp::with_remote_bundle(Shot::of_image(frame), cfg, initial_annotations, code_opt);
            app.ensure_texture(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("editor error: {e}"))
}

fn extract_code_and_raw(uri: &str) -> anyhow::Result<(Option<String>, String)> {
    if uri.starts_with("http://") || uri.starts_with("https://") {
        return Ok((None, uri.to_string()));
    }
    let query = uri.split_once('?').map(|(_, q)| q).unwrap_or("");
    let mut code = None;
    let mut raw = None;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "code" {
                code = Some(percent_decode(v));
            } else if k == "raw" {
                raw = Some(percent_decode(v));
            }
        }
    }
    let raw_url = raw.ok_or_else(|| anyhow::anyhow!("Missing raw image URL in capx:// URI: {uri}"))?;
    Ok((code, raw_url))
}

fn percent_decode(input: &str) -> String {
    let mut out = Vec::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
                && let Ok(val) = u8::from_str_radix(hex_str, 16)
            {
                out.push(val);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn register_url_protocol() -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe()?;
        let command = format!("\"{}\" open-url \"%1\"", exe.display());
        let key = r"Software\Classes\capx";
        let _ = registry::set_string(key, None, "URL:CapX Protocol");
        let _ = registry::set_string(key, Some("URL Protocol"), "");
        let _ = registry::set_string(&format!(r"{key}\shell\open\command"), None, &command);
    }
    Ok(())
}

fn run_settings_window(mut cfg: AppConfig) -> anyhow::Result<()> {
    let (icon_rgba, icon_size) = tray::build_app_icon_rgba();
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: gpu::wgpu_options(),
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([400.0, 230.0])
            .with_resizable(false)
            .with_icon(egui::IconData {
                rgba: icon_rgba,
                width: icon_size,
                height: icon_size,
            }),
        ..Default::default()
    };

    let mut server = cfg.server_url.clone();
    let mut token = cfg.api_token.clone().unwrap_or_default();
    // Outcome of the last save: message, whether it failed, and when.
    let mut saved_msg: Option<(String, bool, std::time::Instant)> = None;
    let mut intro = motion::Fade::default();
    let mut saved_fade = motion::Fade::default();

    eframe::run_simple_native("CapX Settings", options, move |ctx, _frame| {
        let appear = intro.tick(ctx, true, motion::SLOW);
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(15, 23, 42))
                    .inner_margin(egui::Margin::same(18)),
            )
            .show(ctx, |ui| {
                ui.set_opacity(appear);
                ui.add_space(8.0 * (1.0 - appear));
                ui.visuals_mut().extreme_bg_color = egui::Color32::from_rgb(30, 41, 59);
                ui.label(
                    egui::RichText::new("CapX Server & API Token")
                        .strong()
                        .size(16.0)
                        .color(egui::Color32::WHITE),
                );
                ui.add_space(10.0);
                ui.label(
                    egui::RichText::new("Server URL")
                        .size(12.0)
                        .color(egui::Color32::from_rgb(148, 163, 184)),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut server)
                        .desired_width(360.0)
                        .text_color(egui::Color32::WHITE),
                );
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new("API Token (CAPX_API_SECRET)")
                        .size(12.0)
                        .color(egui::Color32::from_rgb(148, 163, 184)),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut token)
                        .password(true)
                        .hint_text("Paste token here...")
                        .desired_width(360.0)
                        .text_color(egui::Color32::WHITE),
                );
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let save_btn = motion::Btn::new("Save")
                        .fg(egui::Color32::WHITE)
                        .min_size(egui::vec2(88.0, 30.0))
                        .fill(egui::Color32::from_rgb(16, 185, 129));
                    if save_btn.show(ui).clicked() {
                        cfg.server_url = server.trim().to_string();
                        cfg.api_token = if token.trim().is_empty() {
                            None
                        } else {
                            Some(token.trim().to_string())
                        };
                        let now = std::time::Instant::now();
                        saved_msg = Some(match cfg.save(&AppConfig::default_config_path()) {
                            Ok(()) => ("Saved".to_string(), false, now),
                            Err(e) => (format!("Error: {e}"), true, now),
                        });
                    }
                    // A success confirms itself and leaves; an error stays put.
                    let showing = saved_msg
                        .as_ref()
                        .is_some_and(|(_, failed, at)| *failed || at.elapsed().as_secs_f32() < 2.4);
                    let saved_t = saved_fade.tick(ctx, showing, motion::BASE);
                    if let Some((msg, failed, at)) = &saved_msg
                        && saved_fade.visible()
                    {
                        if showing && !failed {
                            ctx.request_repaint_after(std::time::Duration::from_millis(2400));
                        }
                        ui.scope(|ui| {
                            ui.multiply_opacity(saved_t);
                            ui.add_space(6.0 * (1.0 - saved_t));
                            let (icon, _) =
                                ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                            let drawn = motion::progress_since(ctx, *at, 0.0, 0.28)
                                .map_or(1.0, motion::ease_out);
                            let color = if *failed {
                                egui::Color32::from_rgb(252, 165, 165)
                            } else {
                                egui::Color32::from_rgb(134, 239, 172)
                            };
                            if *failed {
                                motion::cross(ui.painter(), icon.center(), color, drawn);
                            } else {
                                motion::check(ui.painter(), icon.center(), color, drawn);
                            }
                            ui.label(egui::RichText::new(msg).color(color));
                        });
                    }
                });
            });
    })
    .map_err(|e| anyhow::anyhow!("settings error: {e}"))
}
