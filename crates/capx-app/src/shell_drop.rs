//! "Drop to CapX" in Explorer's right-click menu.
//!
//! Explorer starts `capx drop-file <path>` once per selected file. Each of
//! those processes only hands its path to the running daemon over a named
//! pipe, so uploads queue up in one place and share one toast.
#![cfg(windows)]

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::registry;

const MENU_KEY: &str = r"Software\Classes\*\shell\CapXDrop";

/// Adds the menu entry for every file type, for the current user.
pub fn register_menu() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let exe = exe.display();
    registry::set_string(MENU_KEY, None, "Drop to CapX")?;
    registry::set_string(MENU_KEY, Some("Icon"), &format!("\"{exe}\",0"))?;
    registry::set_string(
        &format!(r"{MENU_KEY}\command"),
        None,
        &format!("\"{exe}\" drop-file \"%1\""),
    )
}

/// Pipe names are machine-wide, so each user gets their own.
fn pipe_name() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    format!(r"\\.\pipe\CapX_Drop_{user}")
}

/// Passes `path` to the daemon, starting it first if it is not running.
pub fn send_to_daemon(path: &Path) -> anyhow::Result<()> {
    let path = std::path::absolute(path)?;
    let mut started = false;
    send(&pipe_name(), &path, Duration::from_secs(15), || {
        // A second daemon exits by itself, so a lost race here is harmless.
        if !started {
            started = true;
            std::process::Command::new(std::env::current_exe()?)
                .arg("tray")
                .spawn()?;
        }
        Ok(())
    })?;
    Ok(())
}

fn send(
    pipe: &str,
    path: &Path,
    patience: Duration,
    mut on_missing: impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    const ERROR_PIPE_BUSY: i32 = 231;
    let deadline = Instant::now() + patience;
    let mut stream = loop {
        match OpenOptions::new().write(true).open(pipe) {
            Ok(f) => break f,
            Err(e) if Instant::now() >= deadline => return Err(e),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => on_missing()?,
            Err(e) => return Err(e),
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    let bytes: Vec<u8> = path
        .as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect();
    stream.write_all(&bytes)
}

/// Calls `on_path` for every path sent to this user's daemon.
pub fn listen(on_path: impl FnMut(PathBuf) + Send + 'static) {
    std::thread::spawn(move || {
        if let Err(e) = serve(&pipe_name(), on_path) {
            tracing::warn!("Explorer drops unavailable: {e}");
        }
    });
}

fn serve(pipe: &str, mut on_path: impl FnMut(PathBuf)) -> io::Result<()> {
    const PIPE_ACCESS_INBOUND: u32 = 0x1;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x8;
    const INVALID_HANDLE: isize = -1;
    // The client got in (or came and went) before the wait began.
    const ERROR_PIPE_CONNECTED: i32 = 535;
    const ERROR_NO_DATA: i32 = 232;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateNamedPipeW(
            name: *const u16,
            open_mode: u32,
            pipe_mode: u32,
            max_instances: u32,
            out_buffer: u32,
            in_buffer: u32,
            default_timeout: u32,
            security: *const std::ffi::c_void,
        ) -> isize;
        fn ConnectNamedPipe(pipe: RawHandle, overlapped: *mut std::ffi::c_void) -> i32;
        fn DisconnectNamedPipe(pipe: RawHandle) -> i32;
    }

    let name: Vec<u16> = pipe.encode_utf16().chain([0]).collect();
    let handle = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            64 * 1024,
            0,
            std::ptr::null(),
        )
    };
    if handle == INVALID_HANDLE {
        return Err(io::Error::last_os_error());
    }
    let mut stream = unsafe { File::from_raw_handle(handle as RawHandle) };
    loop {
        if unsafe { ConnectNamedPipe(stream.as_raw_handle(), std::ptr::null_mut()) } == 0 {
            let e = io::Error::last_os_error();
            if !matches!(e.raw_os_error(), Some(ERROR_PIPE_CONNECTED | ERROR_NO_DATA)) {
                return Err(e);
            }
        }
        let mut bytes = Vec::new();
        let read = stream.read_to_end(&mut bytes);
        unsafe { DisconnectNamedPipe(stream.as_raw_handle()) };
        if read.is_ok() && !bytes.is_empty() {
            let wide: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect();
            on_path(PathBuf::from(std::ffi::OsString::from_wide(&wide)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn every_selected_file_reaches_the_daemon() {
        let pipe = format!(r"\\.\pipe\CapX_Test_{}", std::process::id());
        let paths: Vec<PathBuf> = (0..15)
            .map(|i| PathBuf::from(format!(r"C:\Ảnh chụp\báo cáo {i:02}.pdf")))
            .collect();
        // Clients start before the pipe exists, like a daemon still booting.
        let clients: Vec<_> = paths
            .iter()
            .cloned()
            .map(|p| {
                let pipe = pipe.clone();
                std::thread::spawn(move || {
                    send(&pipe, &p, Duration::from_secs(10), || Ok(())).unwrap();
                })
            })
            .collect();
        std::thread::sleep(Duration::from_millis(100));
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            serve(&pipe, move |p| {
                let _ = tx.send(p);
            })
        });
        for c in clients {
            c.join().unwrap();
        }
        let mut got: Vec<PathBuf> = (0..paths.len())
            .map(|_| rx.recv_timeout(Duration::from_secs(5)).unwrap())
            .collect();
        got.sort();
        assert_eq!(got, paths);
    }

    #[test]
    fn gives_up_when_no_daemon_answers() {
        let pipe = format!(r"\\.\pipe\CapX_Missing_{}", std::process::id());
        let res = send(&pipe, Path::new("x"), Duration::from_millis(80), || Ok(()));
        assert_eq!(res.unwrap_err().kind(), io::ErrorKind::NotFound);
    }
}
