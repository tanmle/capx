use std::process::Command;
use std::time::Duration;

use capx_sync::AppConfig;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, TrayIconBuilder};

pub fn run_tray_daemon() -> anyhow::Result<()> {
    let cfg = AppConfig::load_or_default(&AppConfig::default_config_path());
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
    let _tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("CapX — Alt+Shift+A to capture")
        .with_icon(icon)
        .build()?;

    let manager = GlobalHotKeyManager::new()?;
    let hotkey = HotKey::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::KeyA);
    let _ = manager.register(hotkey);

    let prt_hotkey = HotKey::new(None, Code::PrintScreen);
    let _ = manager.register(prt_hotkey);

    println!("CapX tray daemon running. Press Alt+Shift+A or PrintScreen to capture.");

    let menu_rx = MenuEvent::receiver();
    let hotkey_rx = GlobalHotKeyEvent::receiver();

    loop {
        if let Ok(event) = menu_rx.try_recv() {
            if event.id == capture_item.id() {
                spawn_capture_process();
            } else if event.id == open_folder_item.id() {
                open_folder(&cfg.save_root);
            } else if event.id == update_item.id() {
                spawn_subcommand("update");
            } else if event.id == quit_item.id() {
                break;
            }
        }

        if let Ok(event) = hotkey_rx.try_recv()
            && event.state == HotKeyState::Pressed
            && (event.id == hotkey.id() || event.id == prt_hotkey.id())
        {
            spawn_capture_process();
        }

        std::thread::sleep(Duration::from_millis(30));
    }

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
