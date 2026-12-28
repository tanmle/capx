//! String values under `HKEY_CURRENT_USER`, without spawning `reg.exe`.
#![cfg(windows)]

use std::ffi::c_void;
use std::io;

const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
const REG_SZ: u32 = 1;
const RRF_RT_ANY: u32 = 0x0000_ffff;

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegSetKeyValueW(
        key: isize,
        sub_key: *const u16,
        value_name: *const u16,
        value_type: u32,
        data: *const c_void,
        data_len: u32,
    ) -> i32;
    fn RegGetValueW(
        key: isize,
        sub_key: *const u16,
        value_name: *const u16,
        flags: u32,
        value_type: *mut u32,
        data: *mut c_void,
        data_len: *mut u32,
    ) -> i32;
    fn RegDeleteKeyValueW(key: isize, sub_key: *const u16, value_name: *const u16) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// `None` addresses the key's default value.
fn wide_name(name: Option<&str>) -> Option<Vec<u16>> {
    name.map(wide)
}

fn ptr_or_null(name: &Option<Vec<u16>>) -> *const u16 {
    name.as_ref().map_or(std::ptr::null(), |n| n.as_ptr())
}

fn check(status: i32) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status))
    }
}

/// Writes a `REG_SZ` value, creating `sub_key` if needed.
pub fn set_string(sub_key: &str, name: Option<&str>, value: &str) -> io::Result<()> {
    let sub_key = wide(sub_key);
    let name = wide_name(name);
    let data = wide(value);
    check(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            sub_key.as_ptr(),
            ptr_or_null(&name),
            REG_SZ,
            data.as_ptr().cast(),
            (data.len() * 2) as u32,
        )
    })
}

pub fn has_value(sub_key: &str, name: &str) -> bool {
    let sub_key = wide(sub_key);
    let name = wide(name);
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            sub_key.as_ptr(),
            name.as_ptr(),
            RRF_RT_ANY,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    status == 0
}

pub fn delete_value(sub_key: &str, name: &str) -> io::Result<()> {
    let sub_key = wide(sub_key);
    let name = wide(name);
    check(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, sub_key.as_ptr(), name.as_ptr()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegDeleteTreeW(key: isize, sub_key: *const u16) -> i32;
    }

    #[test]
    fn string_value_round_trips() {
        let key = r"Software\CapX-SelfTest";
        assert!(!has_value(key, "probe"));
        set_string(key, Some("probe"), "hello").unwrap();
        set_string(key, None, "default").unwrap();
        assert!(has_value(key, "probe"));
        delete_value(key, "probe").unwrap();
        assert!(!has_value(key, "probe"));
        assert!(delete_value(key, "probe").is_err());
        assert_eq!(unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(key).as_ptr()) }, 0);
    }
}
