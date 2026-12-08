//! `gcontrol.exe --explorer-helper`: the "Return to Gopher" notification-area icon.
//!
//! It exists only while Windows Explorer is the shell. Left click (or the menu) switches back
//! to Gopher. When Gopher is the shell the helper exits at once. No timers: after the icon is
//! added the process sleeps in GetMessage until the icon is used or the taskbar is recreated.
use gcore::windows::core::PCWSTR;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::System::Threading::CreateMutexW;
use gcore::windows::Win32::UI::Shell::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pcw, w};

use crate::fx;
use crate::i18n::tr;
use crate::shell::{self, Running};

const CLASS: &str = "GopherControlHelper";
const WM_TRAY: u32 = WM_APP + 1;
const ICON_ID: u32 = 1;
const CMD_SWITCH: usize = 1;
const CMD_OPEN: usize = 2;
const CMD_HIDE: usize = 3;
// Notifications of a NOTIFYICON_VERSION_4 icon (low word of lParam).
const NIN_SELECT: u32 = WM_USER;
const NIN_KEYSELECT: u32 = WM_USER + 1;

static mut TASKBAR_CREATED: u32 = 0;

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut d = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: ICON_ID, ..Default::default() };
    d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    d.uCallbackMessage = WM_TRAY;
    unsafe {
        // The app icon is resource 1 of the exe (build_common.rs), at the small-icon size.
        d.hIcon = LoadImageW(Some(gcore::hinst()), PCWSTR(1 as *const u16), IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), LR_SHARED)
            .map(|h| HICON(h.0))
            .unwrap_or_default();
        if d.hIcon.is_invalid() {
            d.hIcon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        }
    }
    for (i, c) in tr("Return to Gopher").encode_utf16().take(127).enumerate() {
        d.szTip[i] = c;
    }
    d
}

/// Add the icon and opt in to the version-4 behaviour. False = no taskbar to add it to.
unsafe fn add_icon(hwnd: HWND) -> bool {
    let mut d = icon_data(hwnd);
    if !Shell_NotifyIconW(NIM_ADD, &d).as_bool() {
        // Left over from a taskbar that died without us noticing: replace it.
        let _ = Shell_NotifyIconW(NIM_DELETE, &d);
        if !Shell_NotifyIconW(NIM_ADD, &d).as_bool() {
            return false;
        }
    }
    d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    let _ = Shell_NotifyIconW(NIM_SETVERSION, &d);
    true
}

unsafe fn remove_icon(hwnd: HWND) {
    let d = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: ICON_ID, ..Default::default() };
    let _ = Shell_NotifyIconW(NIM_DELETE, &d);
}

/// Carry out a menu command. Returns true when the helper should end.
fn command(hwnd: Option<HWND>, cmd: usize) -> bool {
    match cmd {
        CMD_SWITCH => shell::switch_to_gopher(hwnd),
        CMD_OPEN => {
            let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            fx::spawn(&format!("\"{exe}\" gopher"));
            false
        }
        CMD_HIDE => true,
        _ => false,
    }
}

unsafe fn menu(hwnd: HWND, x: i32, y: i32) {
    let Ok(m) = CreatePopupMenu() else { return };
    for (id, text) in [(CMD_SWITCH, "Switch to Gopher"), (CMD_OPEN, "Open Control Center"), (0, ""), (CMD_HIDE, "Hide this icon")] {
        if id == 0 {
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        } else {
            let t = w(tr(text));
            let _ = AppendMenuW(m, MF_STRING, id, pcw(&t));
        }
    }
    let _ = SetMenuDefaultItem(m, CMD_SWITCH as u32, 0);
    // Required for a tray menu: otherwise it does not close when the user clicks elsewhere.
    let _ = SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, x, y, None, hwnd, None).0 as usize;
    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(m);
    if command(Some(hwnd), cmd) {
        let _ = DestroyWindow(hwnd);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let created = *std::ptr::addr_of!(TASKBAR_CREATED);
    if msg == created && created != 0 {
        // A taskbar (re)started. Explorer's: put the icon back. Gopher's: our job is done.
        if shell::state().running == Running::Explorer {
            add_icon(hwnd);
        } else {
            let _ = DestroyWindow(hwnd);
        }
        return LRESULT(0);
    }
    match msg {
        WM_TRAY => {
            // Version 4: event in the low word of lParam, anchor point in wParam.
            let (x, y) = (gcore::lo(wp.0 as isize), gcore::hi(wp.0 as isize));
            match lp.0 as u32 & 0xffff {
                NIN_SELECT | NIN_KEYSELECT => {
                    if command(Some(hwnd), CMD_SWITCH) {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                WM_CONTEXTMENU => menu(hwnd, x, y),
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            remove_icon(hwnd);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Entry point. `wait` = started just before Explorer takes over: give its taskbar up to
/// 30 seconds to appear. `test_cmd` (dry-run only) runs one menu command and returns.
pub fn run(wait: bool, test_cmd: Option<&str>) {
    unsafe {
        let m = w("Local\\GopherControlHelper");
        let _mutex = CreateMutexW(None, true, pcw(&m));
        if GetLastError() == ERROR_ALREADY_EXISTS && !fx::dry() {
            return;
        }
        let mut running = shell::state().running;
        if wait && !fx::dry() {
            for _ in 0..60 {
                if running == Running::Explorer {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
                running = shell::state().running;
            }
        }
        if running != Running::Explorer {
            fx::log(&format!("helper: the running shell is {running:?}, not Explorer - exiting without an icon"));
            return;
        }
        if fx::dry() {
            // Nothing may be shown or changed: say what would happen and leave.
            fx::log(&format!("helper: add tray icon \"{}\" (NIM_ADD + NIM_SETVERSION 4), re-add on TaskbarCreated", tr("Return to Gopher")));
            fx::log(&format!("helper: left click = {0}; menu = {0} | {1} | {2}", tr("Switch to Gopher"), tr("Open Control Center"), tr("Hide this icon")));
            if let Some(c) = test_cmd {
                let cmd = match c {
                    "switch" => CMD_SWITCH,
                    "open" => CMD_OPEN,
                    "hide" => CMD_HIDE,
                    _ => 0,
                };
                let end = command(None, cmd);
                fx::log(&format!("helper: command {c} done, helper {}", if end { "exits (icon removed)" } else { "keeps running" }));
            }
            return;
        }
        let tc = w("TaskbarCreated");
        *std::ptr::addr_of_mut!(TASKBAR_CREATED) = RegisterWindowMessageW(pcw(&tc));
        gcore::modern_menus(false);
        gcore::register_class(CLASS, wndproc, WNDCLASS_STYLES(0));
        // A hidden top-level window (not message-only): only those receive the TaskbarCreated broadcast.
        let hwnd = gcore::create_window(CLASS, "Gopher", WS_POPUP, WS_EX_TOOLWINDOW, gcore::rect(0, 0, 0, 0), None);
        if hwnd.is_invalid() {
            return;
        }
        // The taskbar may still be starting: without it the icon is added on TaskbarCreated.
        add_icon(hwnd);
        gcore::run_loop();
    }
}
