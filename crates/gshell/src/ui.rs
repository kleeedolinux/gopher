//! Small UI utilities shared by the shell windows.
use gcore::windows::core::PCWSTR;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use gcore::windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pcw, w};

// Win10 dark shell palette.
pub const BG: COLORREF = gcore::rgb(31, 31, 31);
pub const BG_HOVER: COLORREF = gcore::rgb(58, 58, 58);
pub const BG_ACTIVE: COLORREF = gcore::rgb(76, 76, 76);
pub const FG: COLORREF = gcore::rgb(255, 255, 255);
pub const FG_DIM: COLORREF = gcore::rgb(170, 170, 170);

/// Show a popup menu; returns the chosen id (0 = cancelled). Items with text "-" are separators.
pub unsafe fn popup(owner: HWND, items: &[(u32, &str)], x: i32, y: i32, flags: TRACK_POPUP_MENU_FLAGS) -> u32 {
    let Ok(m) = CreatePopupMenu() else { return 0 };
    for (id, s) in items {
        if *s == "-" {
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        } else {
            let t = w(s);
            let _ = AppendMenuW(m, MF_STRING, *id as usize, pcw(&t));
        }
    }
    let _ = SetForegroundWindow(owner);
    let r = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | flags, x, y, Some(0), owner, None);
    let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(m);
    r.0 as u32
}

/// Bring a window to the foreground even when we are not the last-input process.
pub unsafe fn force_foreground(hwnd: HWND) {
    if SetForegroundWindow(hwnd).as_bool() && GetForegroundWindow() == hwnd {
        return;
    }
    let fg = GetForegroundWindow();
    let me = GetCurrentThreadId();
    let other = GetWindowThreadProcessId(fg, None);
    if other != 0 && other != me {
        let _ = AttachThreadInput(me, other, true);
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = AttachThreadInput(me, other, false);
    }
}

/// The stock Windows "Run" dialog (shell32 ordinal 61) - works without explorer.
pub unsafe fn run_dialog() {
    type RunFileDlg = unsafe extern "system" fn(HWND, isize, PCWSTR, PCWSTR, PCWSTR, u32);
    let dll = w("shell32.dll");
    if let Ok(h) = LoadLibraryW(pcw(&dll)) {
        if let Some(f) = GetProcAddress(h, gcore::windows::core::PCSTR(61 as *const u8)) {
            let f: RunFileDlg = std::mem::transmute(f);
            f(HWND::default(), 0, PCWSTR::null(), PCWSTR::null(), PCWSTR::null(), 0);
            return;
        }
    }
    gcore::open("cmd.exe");
}

/// Call an undocumented `BOOL fn(HWND)` user32 export (SetShellWindow, SetTaskmanWindow, ...).
pub unsafe fn user32_hwnd_call(name: &[u8], hwnd: HWND) -> bool {
    type F = unsafe extern "system" fn(HWND) -> i32;
    let dll = w("user32.dll");
    if let Ok(h) = LoadLibraryW(pcw(&dll)) {
        if let Some(f) = GetProcAddress(h, gcore::windows::core::PCSTR(name.as_ptr())) {
            let f: F = std::mem::transmute(f);
            return f(hwnd) != 0;
        }
    }
    false
}

pub fn class_of(hwnd: HWND) -> String {
    let mut b = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut b) } as usize;
    String::from_utf16_lossy(&b[..n.min(64)])
}

pub fn title_of(hwnd: HWND) -> String {
    let mut b = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, &mut b) } as usize;
    String::from_utf16_lossy(&b[..n.min(256)])
}

/// Launch helpers for the bundled apps.
pub fn open_files(path: &str) {
    let exe = gcore::sibling("gfiles.exe");
    if !gcore::shell_exec("open", &exe, &format!("\"{}\"", path), "") {
        gcore::open(path);
    }
}

pub fn open_terminal() {
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    if !gcore::shell_exec("open", "wt.exe", "", &home) && !gcore::shell_exec("open", "powershell.exe", "", &home) {
        gcore::shell_exec("open", "cmd.exe", "", &home);
    }
}

/// Run a bundled sibling executable if it is installed next to us. Returns false if missing.
pub fn run_sibling(exe: &str, args: &str) -> bool {
    let path = gcore::sibling(exe);
    std::path::Path::new(&path).exists() && gcore::shell_exec("open", &path, args, "")
}

/// Open one of the on-demand flyouts (separate process: costs nothing while closed).
/// (x, y) is the bottom-right anchor in screen coordinates.
pub fn flyout(kind: &str, x: i32, y: i32) -> bool {
    run_sibling("gflyout.exe", &format!("{kind} {x} {y}"))
}

/// The Win+X "power user" menu (right-click on Start).
pub unsafe fn winx_menu(owner: HWND, x: i32, y: i32) {
    let items = [
        (1, "Apps and Features"),
        (2, "Power Options"),
        (3, "Event Viewer"),
        (4, "System"),
        (5, "Device Manager"),
        (6, "Network Connections"),
        (7, "Disk Management"),
        (8, "Computer Management"),
        (9, "Terminal"),
        (10, "Terminal (Admin)"),
        (0, "-"),
        (11, "Task Manager"),
        (12, "Settings"),
        (13, "Files"),
        (14, "Run"),
        (0, "-"),
        (15, "Lock"),
        (16, "Sign out"),
        (17, "Sleep"),
        (18, "Restart"),
        (19, "Shut down"),
        (0, "-"),
        (20, "Desktop"),
        (21, "Exit Gopher shell"),
    ];
    let id = popup(owner, &items, x, y, TPM_BOTTOMALIGN);
    let run = |f: &str, a: &str| {
        gcore::shell_exec("open", f, a, "");
    };
    match id {
        1 => run("ms-settings:appsfeatures", ""),
        2 => run("ms-settings:powersleep", ""),
        3 => run("eventvwr.msc", ""),
        4 => run("ms-settings:about", ""),
        5 => run("devmgmt.msc", ""),
        6 => run("ncpa.cpl", ""),
        7 => run("diskmgmt.msc", ""),
        8 => run("compmgmt.msc", ""),
        9 => open_terminal(),
        10 => {
            if !gcore::shell_exec("runas", "wt.exe", "", "") {
                gcore::shell_exec("runas", "powershell.exe", "", "");
            }
        }
        11 => run("taskmgr.exe", ""),
        12 => run("ms-settings:", ""),
        13 => open_files(&std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into())),
        14 => run_dialog(),
        15..=19 => power_action(id - 14),
        20 => crate::taskbar::toggle_desktop(),
        21 => crate::exit_shell(),
        _ => {}
    }
}

/// 1 lock, 2 sign out, 3 sleep, 4 restart, 5 shut down.
pub unsafe fn power_action(which: u32) {
    use gcore::windows::Win32::System::Shutdown::{ExitWindowsEx, LockWorkStation, EWX_LOGOFF, SHUTDOWN_REASON};
    match which {
        1 => {
            let _ = LockWorkStation();
        }
        2 => {
            let _ = ExitWindowsEx(EWX_LOGOFF, SHUTDOWN_REASON(0));
        }
        3 => {
            gcore::shell_exec("open", "rundll32.exe", "powrprof.dll,SetSuspendState 0,1,0", "");
        }
        4 => {
            gcore::shell_exec("open", "shutdown.exe", "/r /t 0", "");
        }
        5 => {
            gcore::shell_exec("open", "shutdown.exe", "/s /t 0", "");
        }
        _ => {}
    }
}
