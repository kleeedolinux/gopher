//! Persistent settings in HKCU\Software\Gopher\Files (pins, pane widths, columns, view).
use std::ffi::c_void;

use gcore::windows::Win32::System::Registry::*;
use gcore::{from_w, pcw, w};

const KEY: &str = r"Software\Gopher\Files";

pub fn get_str(name: &str) -> Option<String> {
    let (k, n) = (w(KEY), w(name));
    unsafe {
        let mut bytes = 0u32;
        if RegGetValueW(HKEY_CURRENT_USER, pcw(&k), pcw(&n), RRF_RT_REG_SZ, None, None, Some(&mut bytes)).is_err() || bytes == 0 {
            return None;
        }
        let mut buf = vec![0u16; bytes as usize / 2 + 2];
        let mut cb = (buf.len() * 2) as u32;
        if RegGetValueW(HKEY_CURRENT_USER, pcw(&k), pcw(&n), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut c_void), Some(&mut cb)).is_err() {
            return None;
        }
        Some(from_w(&buf))
    }
}

pub fn set_str(name: &str, val: &str) {
    let (k, n, v) = (w(KEY), w(name), w(val));
    unsafe {
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, pcw(&k), pcw(&n), REG_SZ.0, Some(v.as_ptr() as *const c_void), (v.len() * 2) as u32);
    }
}

pub fn get_u32(name: &str) -> Option<u32> {
    let (k, n) = (w(KEY), w(name));
    let mut v = 0u32;
    let mut cb = 4u32;
    unsafe {
        if RegGetValueW(HKEY_CURRENT_USER, pcw(&k), pcw(&n), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut c_void), Some(&mut cb)).is_err() {
            return None;
        }
    }
    Some(v)
}

pub fn set_u32(name: &str, v: u32) {
    let (k, n) = (w(KEY), w(name));
    unsafe {
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, pcw(&k), pcw(&n), REG_DWORD.0, Some(&v as *const u32 as *const c_void), 4);
    }
}

/// Comma-separated integers ("320,140,160").
pub fn get_ints(name: &str) -> Vec<i32> {
    get_str(name).map(|s| s.split(',').filter_map(|p| p.trim().parse().ok()).collect()).unwrap_or_default()
}

pub fn set_ints(name: &str, v: &[i32]) {
    set_str(name, &v.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(","));
}

/// WSL distribution names from the registry (no network access).
pub fn wsl_distros() -> Vec<String> {
    let mut out = Vec::new();
    let k = w(r"Software\Microsoft\Windows\CurrentVersion\Lxss");
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, pcw(&k), None, KEY_READ, &mut key).is_err() {
            return out;
        }
        let val = w("DistributionName");
        for i in 0..64u32 {
            let mut name = [0u16; 128];
            let mut len = name.len() as u32;
            if RegEnumKeyExW(key, i, Some(gcore::windows::core::PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None).is_err() {
                break;
            }
            let mut buf = [0u16; 128];
            let mut cb = (buf.len() * 2) as u32;
            if RegGetValueW(key, pcw(&name), pcw(&val), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut c_void), Some(&mut cb)).is_ok() {
                let s = from_w(&buf);
                if !s.is_empty() {
                    out.push(s);
                }
            }
        }
        let _ = RegCloseKey(key);
    }
    out
}
