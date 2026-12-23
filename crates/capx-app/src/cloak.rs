//! Instant hide for the resident overlay window.
//!
//! Hiding a full-screen window through the normal path keeps it on screen for
//! tens of milliseconds after the user dismisses it. A DWM cloak drops it from
//! the very next composed frame; the regular hide then follows, and the cloak
//! is lifted again before the window is next shown.

pub const OVERLAY_TITLE: &str = "CapX Overlay";

#[cfg(windows)]
pub fn set_overlay_cloaked(cloaked: bool) {
    const DWMWA_CLOAK: u32 = 13;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn FindWindowW(class: *const u16, title: *const u16) -> isize;
        fn GetWindowThreadProcessId(hwnd: isize, process_id: *mut u32) -> u32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcessId() -> u32;
    }
    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(hwnd: isize, attr: u32, value: *const i32, size: u32) -> i32;
    }

    let title: Vec<u16> = OVERLAY_TITLE.encode_utf16().chain([0]).collect();
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        let mut owner = 0u32;
        if hwnd == 0
            || GetWindowThreadProcessId(hwnd, &mut owner) == 0
            || owner != GetCurrentProcessId()
        {
            return;
        }
        let value = i32::from(cloaked);
        DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, &value, size_of::<i32>() as u32);
    }
}

#[cfg(not(windows))]
pub fn set_overlay_cloaked(_cloaked: bool) {}
