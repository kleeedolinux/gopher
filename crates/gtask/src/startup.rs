//! Startup tab: Run keys (both registry views) and Startup folders, with the
//! Explorer\StartupApproved enable/disable mechanism Windows itself uses.
use gcore::windows::core::PWSTR;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::System::Registry::*;
use gcore::{pcw, w};
use std::ffi::c_void;

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN32: &str = r"Software\Wow6432Node\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";

pub struct Entry {
    pub name: String,
    pub cmd: String,
    /// File to show an icon for / open the location of.
    pub path: String,
    pub loc: &'static str,
    pub enabled: bool,
    pub hklm: bool,
    approved: &'static str,
}

/// StartupApproved value: even first byte (02, 06, 00) = enabled, odd (03) = disabled.
pub fn approved_enabled(data: &[u8]) -> bool {
    data.first().map(|b| b & 1 == 0).unwrap_or(true)
}

/// Executable part of a Run command line.
pub fn exe_of(cmd: &str) -> String {
    let c = cmd.trim();
    if let Some(rest) = c.strip_prefix('"') {
        return rest.split('"').next().unwrap_or("").to_string();
    }
    let lower = c.to_ascii_lowercase();
    if let Some(i) = lower.find(".exe") {
        return c[..i + 4].to_string();
    }
    c.split_whitespace().next().unwrap_or("").to_string()
}

fn expand(s: &str) -> String {
    use gcore::windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    if !s.contains('%') {
        return s.to_string();
    }
    let src = w(s);
    let mut buf = [0u16; 1024];
    let n = unsafe { ExpandEnvironmentStringsW(pcw(&src), Some(&mut buf)) } as usize;
    if n == 0 || n > buf.len() {
        s.to_string()
    } else {
        gcore::from_w(&buf)
    }
}

fn root(hklm: bool) -> HKEY {
    if hklm {
        HKEY_LOCAL_MACHINE
    } else {
        HKEY_CURRENT_USER
    }
}

fn is_enabled(hklm: bool, sub: &str, name: &str) -> bool {
    let key = w(&format!("{}\\{}", APPROVED, sub));
    let val = w(name);
    let mut buf = [0u8; 64];
    let mut n = buf.len() as u32;
    let r = unsafe { RegGetValueW(root(hklm), pcw(&key), pcw(&val), RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr() as *mut c_void), Some(&mut n)) };
    if r.is_ok() {
        approved_enabled(&buf[..(n as usize).min(buf.len())])
    } else {
        true
    }
}

fn read_run(out: &mut Vec<Entry>, hklm: bool, path: &str, view: REG_SAM_FLAGS, loc: &'static str, approved: &'static str) {
    let key = w(path);
    let mut hk = HKEY::default();
    unsafe {
        if RegOpenKeyExW(root(hklm), pcw(&key), Some(0), KEY_READ | view, &mut hk).is_err() {
            return;
        }
        let mut name = vec![0u16; 1024];
        let mut data = vec![0u16; 8192];
        let mut i = 0u32;
        loop {
            let mut nl = name.len() as u32;
            let mut dl = (data.len() * 2) as u32;
            let mut ty = REG_VALUE_TYPE(0);
            let r = RegEnumValueW(hk, i, Some(PWSTR(name.as_mut_ptr())), &mut nl, None, Some(&mut ty.0), Some(data.as_mut_ptr() as *mut u8), Some(&mut dl));
            i += 1;
            if r == ERROR_NO_MORE_ITEMS || i > 4096 {
                break;
            }
            if r.is_err() || (ty != REG_SZ && ty != REG_EXPAND_SZ) {
                continue;
            }
            let n = String::from_utf16_lossy(&name[..(nl as usize).min(name.len())]);
            let cmd = gcore::from_w(&data[..(dl as usize / 2).min(data.len())]);
            if n.is_empty() || cmd.is_empty() {
                continue;
            }
            out.push(Entry { enabled: is_enabled(hklm, approved, &n), path: expand(&exe_of(&cmd)), name: n, cmd, loc, hklm, approved });
        }
        let _ = RegCloseKey(hk);
    }
}

fn read_folder(out: &mut Vec<Entry>, csidl: u32, hklm: bool, loc: &'static str) {
    let dir = gcore::special_folder(csidl);
    if dir.is_empty() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.eq_ignore_ascii_case("desktop.ini") {
            continue;
        }
        let full = e.path().to_string_lossy().into_owned();
        out.push(Entry { enabled: is_enabled(hklm, "StartupFolder", &name), name, cmd: full.clone(), path: full, loc, hklm, approved: "StartupFolder" });
    }
}

pub fn load() -> Vec<Entry> {
    let mut v = Vec::new();
    read_run(&mut v, false, RUN, KEY_WOW64_64KEY, "HKCU Run", "Run");
    read_run(&mut v, false, RUN32, KEY_WOW64_64KEY, "HKCU Run (32-bit)", "Run32");
    read_run(&mut v, true, RUN, KEY_WOW64_64KEY, "HKLM Run", "Run");
    read_run(&mut v, true, RUN, KEY_WOW64_32KEY, "HKLM Run (32-bit)", "Run32");
    read_folder(&mut v, 7, false, "Startup folder");
    read_folder(&mut v, 24, true, "Startup folder (all users)");
    v
}

/// Write the StartupApproved value. Err = Win32 error code (5 = needs elevation).
pub fn set_enabled(e: &Entry, on: bool) -> Result<(), u32> {
    let key = w(&format!("{}\\{}", APPROVED, e.approved));
    let val = w(&e.name);
    let mut data = [0u8; 12];
    data[0] = if on { 2 } else { 3 };
    if !on {
        let ft = unsafe { gcore::windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
        data[4..8].copy_from_slice(&ft.dwLowDateTime.to_le_bytes());
        data[8..12].copy_from_slice(&ft.dwHighDateTime.to_le_bytes());
    }
    unsafe {
        let mut hk = HKEY::default();
        let r = RegCreateKeyExW(root(e.hklm), pcw(&key), Some(0), None, REG_OPTION_NON_VOLATILE, KEY_SET_VALUE | KEY_WOW64_64KEY, None, &mut hk, None);
        if r.is_err() {
            return Err(r.0);
        }
        let r = RegSetValueExW(hk, pcw(&val), Some(0), REG_BINARY, Some(&data));
        let _ = RegCloseKey(hk);
        if r.is_err() {
            Err(r.0)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approved_state() {
        assert!(approved_enabled(&[]));
        assert!(approved_enabled(&[2, 0, 0, 0]));
        assert!(approved_enabled(&[6, 0, 0, 0]));
        assert!(!approved_enabled(&[3, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]));
        assert!(!approved_enabled(&[7]));
    }

    #[test]
    fn exe_parsing() {
        assert_eq!(exe_of(r#""C:\Program Files\A B\app.exe" --min"#), r"C:\Program Files\A B\app.exe");
        assert_eq!(exe_of(r"C:\Program Files\A B\App.EXE /tray"), r"C:\Program Files\A B\App.EXE");
        assert_eq!(exe_of("rundll32 foo.dll,Bar"), "rundll32");
        assert_eq!(exe_of("  "), "");
    }
}
