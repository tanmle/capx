use std::path::PathBuf;
use std::process::Command;

use capx_sync::AppConfig;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::WindowId;

#[derive(Debug)]
enum UserEvent {
    Tray(TrayIconEvent),
    Menu(MenuEvent),
    HotKey(GlobalHotKeyEvent),
}

struct TrayApp {
    _tray: TrayIcon,
    _hotkey_mgr: GlobalHotKeyManager,
    hotkey_id: u32,
    prt_hotkey_id: u32,
    capture_id: MenuId,
    open_folder_id: MenuId,
    settings_id: MenuId,
    autostart_item: CheckMenuItem,
    update_id: MenuId,
    quit_id: MenuId,
    save_root: PathBuf,
}

impl ApplicationHandler<UserEvent> for TrayApp {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}

    fn window_event(&mut self, _event_loop: &ActiveEventLoop, _id: WindowId, _event: WindowEvent) {}

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Tray(TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }) => {
                spawn_capture_process();
            }
            UserEvent::Tray(_) => {}
            UserEvent::Menu(m) => {
                if m.id == self.capture_id {
                    spawn_capture_process();
                } else if m.id == self.open_folder_id {
                    open_folder(&self.save_root);
                } else if m.id == self.settings_id {
                    spawn_subcommand("settings");
                } else if m.id == self.autostart_item.id() {
                    let target = self.autostart_item.is_checked();
                    if crate::autostart::set_enabled(target).is_err() {
                        self.autostart_item.set_checked(!target);
                    }
                } else if m.id == self.update_id {
                    spawn_subcommand("update");
                } else if m.id == self.quit_id {
                    event_loop.exit();
                }
            }
            UserEvent::HotKey(h) => {
                if h.state == HotKeyState::Pressed
                    && (h.id == self.hotkey_id || h.id == self.prt_hotkey_id)
                {
                    spawn_capture_process();
                }
            }
        }
    }
}

pub fn run_tray_daemon() -> anyhow::Result<()> {
    let _ = crate::register_url_protocol();
    let cfg = AppConfig::load_or_default(&AppConfig::default_config_path());
    let event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    event_loop.set_control_flow(ControlFlow::Wait);

    let menu = Menu::new();
    let capture_item = MenuItem::new("Capture Now (Alt+Shift+A / PrtSc)", true, None);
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
    let _ = hotkey_mgr.register(hotkey);
    let prt_hotkey = HotKey::new(None, Code::PrintScreen);
    let _ = hotkey_mgr.register(prt_hotkey);

    let proxy = event_loop.create_proxy();
    TrayIconEvent::set_event_handler(Some(move |ev| {
        let _ = proxy.send_event(UserEvent::Tray(ev));
    }));
    let proxy2 = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |ev| {
        let _ = proxy2.send_event(UserEvent::Menu(ev));
    }));
    let proxy3 = event_loop.create_proxy();
    GlobalHotKeyEvent::set_event_handler(Some(move |ev| {
        let _ = proxy3.send_event(UserEvent::HotKey(ev));
    }));

    let mut app = TrayApp {
        _tray: tray,
        _hotkey_mgr: hotkey_mgr,
        hotkey_id: hotkey.id(),
        prt_hotkey_id: prt_hotkey.id(),
        capture_id: capture_item.id().clone(),
        open_folder_id: open_folder_item.id().clone(),
        settings_id: settings_item.id().clone(),
        autostart_item,
        update_id: update_item.id().clone(),
        quit_id: quit_item.id().clone(),
        save_root: cfg.save_root,
    };

    event_loop.run_app(&mut app)?;
    Ok(())
}

fn spawn_capture_process() {
    spawn_subcommand("capture");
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
    let (rgba, size) = build_app_icon_rgba();
    Ok(Icon::from_rgba(rgba, size, size)?)
}

pub fn build_app_icon_rgba() -> (Vec<u8>, u32) {
    let size = 64u32;
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let center = (size as f32 - 1.0) * 0.5;
    let corner_r = 14.0_f32;

    for y in 0..size {
        for x in 0..size {
            let fx = x as f32;
            let fy = y as f32;
            let idx = ((y * size + x) * 4) as usize;

            let cx = fx.clamp(corner_r, size as f32 - 1.0 - corner_r);
            let cy = fy.clamp(corner_r, size as f32 - 1.0 - corner_r);
            let dist_corner = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            if dist_corner > corner_r {
                continue;
            }

            let in_pad = fx >= 13.0 && fx <= 50.0 && fy >= 13.0 && fy <= 50.0;
            let on_edge = fx <= 18.0 || fx >= 45.0 || fy <= 18.0 || fy >= 45.0;
            let in_arm = (fx <= 26.0 || fx >= 37.0) && (fy <= 26.0 || fy >= 37.0);
            let is_bracket = in_pad && on_edge && in_arm;

            let dist_center = ((fx - center).powi(2) + (fy - center).powi(2)).sqrt();
            let is_lens = dist_center <= 7.5;

            if is_bracket || is_lens {
                let t = ((fx + fy) / (size as f32 * 2.0)).clamp(0.0, 1.0);
                rgba[idx] = (129.0 + (34.0 - 129.0) * t) as u8;
                rgba[idx + 1] = (140.0 + (197.0 - 140.0) * t) as u8;
                rgba[idx + 2] = (248.0 + (94.0 - 248.0) * t) as u8;
                rgba[idx + 3] = 255;
            } else {
                rgba[idx] = 15;
                rgba[idx + 1] = 23;
                rgba[idx + 2] = 42;
                rgba[idx + 3] = 248;
            }
        }
    }
    (rgba, size)
}
