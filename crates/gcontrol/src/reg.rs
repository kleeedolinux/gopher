//! Registry reads. Writes live in `fx` (they are effects and honour `--dry-run`).
use gcore::windows::core::PWSTR;
use gcore::windows::Win32::Foundation::ERROR_MORE_DATA;
use gcore::windows::Win32::System::Registry::*;
use gcore::{from_w, pcw, w};

pub const HKCU: HKEY = HKEY_CURRENT_USER;
pub const HKLM: HKEY = HKEY_LOCAL_MACHINE;

pub fn dword(root: HKEY, key: &str, name: &str) -> Option<u32> {
    let (k, n) = (w(key), w(name));
    let (mut v, mut len) = (0u32, 4u32);
    let r = unsafe { RegGetValueW(root, pcw(&k), pcw(&n), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut len)) };
    r.is_ok().then_some(v)
}

/// REG_SZ / REG_EXPAND_SZ (expanded by the system).
pub fn string(root: HKEY, key: &str, name: &str) -> Option<String> {
    let (k, n) = (w(key), w(name));
    let mut len = 0u32;
    unsafe {
        if RegGetValueW(root, pcw(&k), pcw(&n), RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ, None, None, Some(&mut len)).is_err() {
            return None;
        }
        let mut buf = vec![0u16; len as usize / 2 + 2];
        let mut len = (buf.len() * 2) as u32;
        if RegGetValueW(root, pcw(&k), pcw(&n), RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)).is_err() {
            return None;
        }
        Some(from_w(&buf))
    }
}

/// REG_MULTI_SZ as a list (None when the value does not exist).
pub fn multi(root: HKEY, key: &str, name: &str) -> Option<Vec<String>> {
    let (k, n) = (w(key), w(name));
    let mut len = 0u32;
    unsafe {
        if RegGetValueW(root, pcw(&k), pcw(&n), RRF_RT_REG_MULTI_SZ, None, None, Some(&mut len)).is_err() {
            return None;
        }
        let mut buf = vec![0u16; len as usize / 2 + 2];
        let mut len = (buf.len() * 2) as u32;
        if RegGetValueW(root, pcw(&k), pcw(&n), RRF_RT_REG_MULTI_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)).is_err() {
            return None;
        }
        Some(buf.split(|&c| c == 0).filter(|p| !p.is_empty()).map(String::from_utf16_lossy).collect())
    }
}

/// Names of all values of a key.
pub fn value_names(root: HKEY, key: &str) -> Vec<String> {
    let k = w(key);
    let mut out = Vec::new();
    unsafe {
        let mut h = HKEY::default();
        if RegOpenKeyExW(root, pcw(&k), Some(0), KEY_READ, &mut h).is_err() {
            return out;
        }
        for i in 0..4096u32 {
            let mut name = [0u16; 512];
            let mut nlen = name.len() as u32;
            let r = RegEnumValueW(h, i, Some(PWSTR(name.as_mut_ptr())), &mut nlen, None, None, None, None);
            if r == ERROR_MORE_DATA {
                continue;
            }
            if r.is_err() {
                break;
            }
            out.push(from_w(&name));
        }
        let _ = RegCloseKey(h);
    }
    out
}
