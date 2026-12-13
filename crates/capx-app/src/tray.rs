use std::path::PathBuf;
use std::process::Command;

use capx_sync::AppConfig;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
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
    let update_item = MenuItem::new("Check for Updates", true, None);
    let quit_item = MenuItem::new("Quit CapX", true, None);
    menu.append(&capture_item)?;
    menu.append(&project_item)?;
    menu.append(&open_folder_item)?;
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
    let size = 32u32;
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let idx = ((y * size + x) * 4) as usize;
            let border = x < 4 || x >= size - 4 || y < 4 || y >= size - 4;
            if border {
                rgba[idx] = 59;
                rgba[idx + 1] = 130;
                rgba[idx + 2] = 246;
                rgba[idx + 3] = 255;
            } else {
                rgba[idx] = 15;
                rgba[idx + 1] = 23;
                rgba[idx + 2] = 42;
                rgba[idx + 3] = 230;
            }
        }
    }
    Ok(Icon::from_rgba(rgba, size, size)?)
}
