//! HKCU registry helpers. Every path is relative to HKEY_CURRENT_USER; nothing here can reach HKLM.
//! `set_root` (the hidden `--root <name>` option) redirects all access of the non-`real_*`
//! functions under HKCU\Software\Gopher\Test\<name>\ so a registration can be inspected safely.
use std::sync::OnceLock;

use gcore::windows::core::PWSTR;
use gcore::windows::Win32::Foundation::ERROR_SUCCESS;
use gcore::windows::Win32::System::Registry::*;
use gcore::{from_w, pcw, w};

static ROOT: OnceLock<String> = OnceLock::new();

pub fn set_root(name: &str) {
    let _ = ROOT.set(format!("Software\\Gopher\\Test\\{name}\\"));
}
pub fn is_test() -> bool {
    ROOT.get().is_some()
}
fn full(path: &str) -> String {
    format!("{}{}", ROOT.get().map(String::as_str).unwrap_or(""), path)
}

struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn open_abs(path: &str, sam: REG_SAM_FLAGS) -> Option<Key> {
    let p = w(path);
    let mut h = HKEY::default();
    unsafe { (RegOpenKeyExW(HKEY_CURRENT_USER, pcw(&p), None, sam, &mut h) == ERROR_SUCCESS).then_some(Key(h)) }
}

fn create_abs(path: &str) -> Option<Key> {
    let p = w(path);
    let mut h = HKEY::default();
    unsafe {
        let r = RegCreateKeyExW(HKEY_CURRENT_USER, pcw(&p), None, None, REG_OPTION_NON_VOLATILE, KEY_READ | KEY_WRITE, None, &mut h, None);
        (r == ERROR_SUCCESS).then_some(Key(h))
    }
}

fn get_abs(path: &str, name: &str) -> Option<String> {
    let (p, n) = (w(path), w(name));
    let mut buf = vec![0u16; 2048];
    let mut cb = (buf.len() * 2) as u32;
    unsafe {
        let r = RegGetValueW(HKEY_CURRENT_USER, pcw(&p), pcw(&n), RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut cb));
        (r == ERROR_SUCCESS).then(|| from_w(&buf))
    }
}

/// String value straight from the real HKCU (ignores `--root`). Read-only.
pub fn real_get(path: &str, name: &str) -> Option<String> {
    get_abs(path, name)
}

pub fn get(path: &str, name: &str) -> Option<String> {
    get_abs(&full(path), name)
}

/// Create `path` (and missing parents). Returns the keys that did not exist before, parents first.
pub fn ensure(path: &str) -> Vec<String> {
    let mut made = Vec::new();
    if open_abs(&full(path), KEY_READ).is_some() {
        return made;
    }
    if let Some(root) = ROOT.get() {
        let _ = create_abs(root.trim_end_matches('\\'));
    }
    let mut cur = String::new();
    for part in path.split('\\') {
        if !cur.is_empty() {
            cur.push('\\');
        }
        cur.push_str(part);
        if open_abs(&full(&cur), KEY_READ).is_none() && create_abs(&full(&cur)).is_some() {
            made.push(cur.clone());
        }
    }
    made
}

/// Set a REG_SZ value (`name` "" = the default value). The key must exist.
pub fn set(path: &str, name: &str, data: &str) -> bool {
    let Some(k) = open_abs(&full(path), KEY_SET_VALUE) else { return false };
    let (n, d) = (w(name), w(data));
    let bytes = unsafe { std::slice::from_raw_parts(d.as_ptr() as *const u8, d.len() * 2) };
    unsafe { RegSetValueExW(k.0, pcw(&n), None, REG_SZ, Some(bytes)) == ERROR_SUCCESS }
}

/// Set an empty REG_NONE value (what OpenWithProgids entries are).
pub fn set_none(path: &str, name: &str) -> bool {
    let Some(k) = open_abs(&full(path), KEY_SET_VALUE) else { return false };
    let n = w(name);
    unsafe { RegSetValueExW(k.0, pcw(&n), None, REG_NONE, None) == ERROR_SUCCESS }
}

pub fn del_value(path: &str, name: &str) {
    if let Some(k) = open_abs(&full(path), KEY_SET_VALUE) {
        let n = w(name);
        unsafe {
            let _ = RegDeleteValueW(k.0, pcw(&n));
        }
    }
}

/// Delete `path` only when it has neither values nor subkeys.
pub fn del_if_empty(path: &str) -> bool {
    let fp = full(path);
    {
        let Some(k) = open_abs(&fp, KEY_READ) else { return false };
        let (mut subs, mut vals) = (0u32, 0u32);
        unsafe {
            if RegQueryInfoKeyW(k.0, None, None, None, Some(&mut subs), None, None, Some(&mut vals), None, None, None, None) != ERROR_SUCCESS {
                return false;
            }
        }
        if subs != 0 || vals != 0 {
            return false;
        }
    }
    let p = w(&fp);
    unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, pcw(&p)) == ERROR_SUCCESS }
}

/// (name, string data) of every value of a key.
pub fn values(path: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Some(k) = open_abs(&full(path), KEY_READ) else { return out };
    let mut name = vec![0u16; 16384];
    let mut data = vec![0u16; 4096];
    let mut i = 0;
    loop {
        let mut cn = name.len() as u32;
        let mut cb = (data.len() * 2) as u32;
        data.fill(0);
        let r = unsafe { RegEnumValueW(k.0, i, Some(PWSTR(name.as_mut_ptr())), &mut cn, None, None, Some(data.as_mut_ptr() as *mut u8), Some(&mut cb)) };
        if r != ERROR_SUCCESS {
            break;
        }
        out.push((String::from_utf16_lossy(&name[..cn as usize]), from_w(&data)));
        i += 1;
    }
    out
}
