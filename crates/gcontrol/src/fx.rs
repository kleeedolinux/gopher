//! Effects: every state-changing operation of the app goes through one of these functions.
//! With `--dry-run <log>` (and always under `cargo test`) nothing is changed: each call only
//! appends one line describing what it would have done.
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use gcore::windows::core::{PCWSTR, PWSTR};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::System::Registry::*;
use gcore::windows::Win32::System::Threading::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pcw, w};

static DRY: AtomicBool = AtomicBool::new(false);
static LOG: Mutex<Option<String>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    static MEM: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Turn dry-run on; lines go to `file`.
pub fn set_dry(file: &str) {
    DRY.store(true, Ordering::Relaxed);
    if let Ok(mut g) = LOG.lock() {
        *g = Some(file.to_string());
    }
}

pub fn dry() -> bool {
    cfg!(test) || DRY.load(Ordering::Relaxed)
}

/// Record a line in the dry-run log (no-op in a normal run).
pub fn log(line: &str) {
    if !dry() {
        return;
    }
    #[cfg(test)]
    MEM.with(|m| m.borrow_mut().push(line.to_string()));
    let file = LOG.lock().ok().and_then(|g| g.clone());
    if let Some(f) = file {
        if let Ok(mut fh) = std::fs::OpenOptions::new().create(true).append(true).open(f) {
            let _ = writeln!(fh, "{line}");
        }
    }
}

/// Lines logged by the current test thread so far (and forget them).
#[cfg(test)]
pub fn take_log() -> Vec<String> {
    MEM.with(|m| std::mem::take(&mut *m.borrow_mut()))
}

// ---------- registry (HKCU only: this app never writes anywhere else) ----------

pub fn set_dword(key: &str, name: &str, v: u32) -> bool {
    if dry() {
        log(&format!("reg set HKCU\\{key} [{name}] = dword:{v}"));
        return true;
    }
    let (k, n) = (w(key), w(name));
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, pcw(&k), pcw(&n), REG_DWORD.0, Some(&v as *const u32 as *const _), 4).is_ok() }
}

pub fn set_sz(key: &str, name: &str, v: &str) -> bool {
    if dry() {
        log(&format!("reg set HKCU\\{key} [{name}] = sz:{v}"));
        return true;
    }
    let (k, n, d) = (w(key), w(name), w(v));
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, pcw(&k), pcw(&n), REG_SZ.0, Some(d.as_ptr() as *const _), (d.len() * 2) as u32).is_ok() }
}

pub fn set_multi(key: &str, name: &str, list: &[String]) -> bool {
    if dry() {
        log(&format!("reg set HKCU\\{key} [{name}] = multi:{}", list.join("|")));
        return true;
    }
    let (k, n) = (w(key), w(name));
    let mut d: Vec<u16> = Vec::new();
    for s in list {
        d.extend(s.encode_utf16());
        d.push(0);
    }
    d.push(0);
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, pcw(&k), pcw(&n), REG_MULTI_SZ.0, Some(d.as_ptr() as *const _), (d.len() * 2) as u32).is_ok() }
}

/// Delete a value; a value that is already absent counts as success.
pub fn del_value(key: &str, name: &str) -> bool {
    if dry() {
        log(&format!("reg delete HKCU\\{key} [{name}]"));
        return true;
    }
    let (k, n) = (w(key), w(name));
    let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, pcw(&k), pcw(&n)) };
    r.is_ok() || r == ERROR_FILE_NOT_FOUND || r == ERROR_PATH_NOT_FOUND
}

// ---------- processes ----------

/// Start a full command line (hidden console, if it has one). Returns the process id (0 = failed;
/// dry-run returns 1).
pub fn spawn(cmd: &str) -> u32 {
    if dry() {
        log(&format!("run {cmd}"));
        return 1;
    }
    let mut buf = w(cmd);
    let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        if CreateProcessW(PCWSTR::null(), Some(PWSTR(buf.as_mut_ptr())), None, None, false, CREATE_NO_WINDOW, None, PCWSTR::null(), &si, &mut pi).is_ok() {
            let _ = CloseHandle(pi.hProcess);
            let _ = CloseHandle(pi.hThread);
            return pi.dwProcessId;
        }
    }
    0
}

/// Run a sibling executable with arguments if it is installed. Returns false when it is not.
pub fn sibling(exe: &str, args: &str) -> bool {
    let p = gcore::sibling(exe);
    if !std::path::Path::new(&p).is_file() {
        log(&format!("skip {exe} {args} (not installed)"));
        return false;
    }
    let cmd = if args.is_empty() { format!("\"{p}\"") } else { format!("\"{p}\" {args}") };
    spawn(&cmd) != 0
}

/// ShellExecute "open": documents, folders, URLs, `ms-settings:` pages, .cpl / .msc.
pub fn open(target: &str, args: &str) -> bool {
    if dry() {
        log(&format!("open {target} {args}").trim_end().to_string());
        return true;
    }
    gcore::shell_exec("open", target, args, "")
}

/// End one process (exit code 1, as Task Manager's "End task" does).
pub fn terminate(pid: u32) -> bool {
    if dry() {
        log(&format!("terminate pid {pid}"));
        return true;
    }
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) else { return false };
        let ok = TerminateProcess(h, 1).is_ok();
        let _ = CloseHandle(h);
        ok
    }
}

// ---------- messages ----------

pub fn post(hwnd: HWND, msg: u32, wp: usize, what: &str) -> bool {
    if dry() {
        log(&format!("post {what} wparam={wp}"));
        return true;
    }
    unsafe { PostMessageW(Some(hwnd), msg, WPARAM(wp), LPARAM(0)).is_ok() }
}

/// Broadcast WM_SETTINGCHANGE with a section name ("ImmersiveColorSet", ...). Does not wait.
pub fn broadcast_setting(section: &str) {
    if dry() {
        log(&format!("broadcast WM_SETTINGCHANGE {section}"));
        return;
    }
    let s = w(section);
    unsafe {
        let mut r = 0usize;
        // Send (not post): the string must stay valid while it is marshalled to each window.
        SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(s.as_ptr() as isize), SMTO_ABORTIFHUNG | SMTO_NORMAL, 200, Some(&mut r));
    }
}

/// Yes/No question. Dry-run: logged and answered "yes" so the path behind it can be tested.
pub fn confirm(owner: Option<HWND>, text: &str, title: &str) -> bool {
    if dry() {
        log(&format!("confirm \"{}\" -> yes", text.replace('\n', " ")));
        return true;
    }
    gcore::msg_box(owner, text, title, MB_YESNO | MB_ICONQUESTION) == IDYES
}

pub fn info(owner: Option<HWND>, text: &str, title: &str) {
    if dry() {
        log(&format!("message \"{}\"", text.replace('\n', " ")));
        return;
    }
    gcore::msg_box(owner, text, title, MB_OK | MB_ICONINFORMATION);
}

// ---------- system settings ----------

pub fn set_volume(level: i32) {
    if dry() {
        log(&format!("volume {level}%"));
        return;
    }
    if let Some(v) = crate::sys::endpoint() {
        unsafe {
            let _ = v.SetMasterVolumeLevelScalar(level.clamp(0, 100) as f32 / 100.0, std::ptr::null());
        }
    }
}

pub fn set_mute(on: bool) {
    if dry() {
        log(&format!("mute {on}"));
        return;
    }
    if let Some(v) = crate::sys::endpoint() {
        unsafe {
            let _ = v.SetMute(on, std::ptr::null());
        }
    }
}

/// Set the desktop picture (persisted, announced to every window).
pub fn set_wallpaper(path: &str) -> bool {
    if dry() {
        log(&format!("wallpaper {path}"));
        return true;
    }
    let mut p = w(path);
    unsafe { SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, Some(p.as_mut_ptr() as *mut _), SPIF_UPDATEINIFILE | SPIF_SENDCHANGE).is_ok() }
}
