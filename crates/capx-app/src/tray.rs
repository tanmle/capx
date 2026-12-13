use std::process::Command;
use std::time::Duration;

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, TrayIconBuilder};

pub fn run_tray_daemon() -> anyhow::Result<()> {
    let menu = Menu::new();
    let capture_item = MenuItem::new("Capture Now (Alt+Shift+A)", true, None);
    let update_item = MenuItem::new("Check for Updates", true, None);
    let quit_item = MenuItem::new("Quit CapX", true, None);
    menu.append(&capture_item)?;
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
        let _ = Command::new(exe).arg(arg).spawn();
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
