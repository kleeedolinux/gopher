//! gshell - a lean Windows 10 style shell that replaces explorer.exe.
//!
//! Two modes, chosen automatically:
//! * shell mode  - no explorer taskbar exists (we are the logon shell): own the desktop, the
//!   work area, the tray (Shell_TrayWnd), the Win key and the Win+X hotkeys, run startup apps.
//! * test mode   - explorer is running: only show our taskbar + start menu on top of it.
#![windows_subsystem = "windows"]

mod desktop;
mod startmenu;
mod taskbar;
mod tray;
mod ui;

use gcore::windows::core::PCWSTR;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::System::DataExchange::{GlobalAddAtomW, GlobalFindAtomW};
use gcore::windows::Win32::System::Registry::*;
use gcore::windows::Win32::System::Threading::*;
use gcore::windows::Win32::UI::Controls::{InitCommonControlsEx, ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX};
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::{VK_LWIN, VK_RWIN};
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pcw, w};

const WINLOGON: &str = "Software\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon";
static mut SHELL_MODE: bool = false;
static mut TASKBAR: HWND = HWND(std::ptr::null_mut());
static mut WIN_DOWN: bool = false;
static mut WIN_USED: bool = false;

/// Low-level keyboard hook: a lone tap of the Win key toggles the Start menu.
unsafe extern "system" fn kb_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        let down = wp.0 as u32 == WM_KEYDOWN || wp.0 as u32 == WM_SYSKEYDOWN;
        if k.vkCode == VK_LWIN.0 as u32 || k.vkCode == VK_RWIN.0 as u32 {
            if down {
                if !WIN_DOWN {
                    WIN_DOWN = true;
                    WIN_USED = false;
                }
            } else {
                WIN_DOWN = false;
                if !WIN_USED {
                    let _ = PostMessageW(Some(TASKBAR), taskbar::WM_STARTKEY, WPARAM(0), LPARAM(0));
                }
            }
        } else if down && WIN_DOWN {
            WIN_USED = true;
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

/// Leave the shell. As the logon shell, hand the session back to explorer first.
pub unsafe fn exit_shell() {
    let shell = SHELL_MODE;
    let text = if shell { "Exit Gopher shell and start Windows Explorer?" } else { "Exit Gopher shell?" };
    if gcore::msg_box(None, text, "Gopher shell", MB_YESNO | MB_ICONQUESTION | MB_TOPMOST) != IDYES {
        return;
    }
    if shell {
        taskbar::set_work_area(gcore::rect(0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)));
        gcore::open("explorer.exe");
    }
    let _ = DestroyWindow(TASKBAR);
}

// ---------- install / uninstall ----------

unsafe fn set_shell_value(value: Option<&str>) -> bool {
    let (key, name) = (w(WINLOGON), w("Shell"));
    match value {
        Some(v) => {
            let data = w(v);
            RegSetKeyValueW(HKEY_CURRENT_USER, pcw(&key), pcw(&name), REG_SZ.0, Some(data.as_ptr() as *const _), (data.len() * 2) as u32).is_ok()
        }
        None => {
            let r = RegDeleteKeyValueW(HKEY_CURRENT_USER, pcw(&key), pcw(&name));
            r.is_ok() || r == ERROR_FILE_NOT_FOUND
        }
    }
}

unsafe fn cli(arg: &str) -> bool {
    match arg {
        "--install" => {
            let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            let ok = !exe.is_empty() && set_shell_value(Some(&exe));
            let msg = if ok {
                format!("Gopher is now the shell for this user:\n{exe}\n\nSign out and back in to use it.\nTo go back: run  gshell.exe --uninstall  (or Ctrl+Shift+Esc > File > Run new task > explorer.exe).")
            } else {
                "Could not write the Winlogon Shell value.".to_string()
            };
            gcore::msg_box(None, &msg, "Gopher shell", MB_OK);
        }
        "--uninstall" => {
            let ok = set_shell_value(None);
            gcore::msg_box(None, if ok { "Explorer is the shell again (takes effect at next sign-in)." } else { "Could not remove the Winlogon Shell value." }, "Gopher shell", MB_OK);
        }
        "--exit" => {
            let t = w(taskbar::TITLE);
            for class in ["Shell_TrayWnd", "GopherTaskbar"] {
                let c = w(class);
                if let Ok(h) = FindWindowW(pcw(&c), pcw(&t)) {
                    let _ = PostMessageW(Some(h), WM_DESTROY, WPARAM(0), LPARAM(0));
                    let _ = PostMessageW(Some(h), WM_QUIT, WPARAM(0), LPARAM(0));
                }
            }
        }
        "--test-desktop" => {
            desktop::create(true);
            gcore::run_loop();
        }
        "--help" | "-h" | "/?" => {
            gcore::msg_box(
                None,
                "gshell.exe                start the shell (test mode if Explorer is running)\ngshell.exe --install      make Gopher the logon shell for this user\ngshell.exe --uninstall    restore Explorer as the shell\ngshell.exe --exit         stop a running Gopher shell\ngshell.exe --test-desktop show the desktop window in a normal window",
                "Gopher shell",
                MB_OK,
            );
        }
        _ => return false,
    }
    true
}

// ---------- shell-mode duties ----------

/// Launch a full command line (Run-key entries are command lines, not file names).
unsafe fn spawn(cmd: &str) {
    let mut buf = w(cmd);
    let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    if CreateProcessW(PCWSTR::null(), Some(gcore::windows::core::PWSTR(buf.as_mut_ptr())), None, None, false, PROCESS_CREATION_FLAGS(0), None, PCWSTR::null(), &si, &mut pi).is_ok() {
        let _ = CloseHandle(pi.hProcess);
        let _ = CloseHandle(pi.hThread);
    } else {
        gcore::open(cmd.trim_matches('"'));
    }
}

unsafe fn run_key(root: HKEY, path: &str, view: REG_SAM_FLAGS) {
    let p = w(path);
    let mut key = HKEY::default();
    if RegOpenKeyExW(root, pcw(&p), Some(0), KEY_READ | view, &mut key).is_err() {
        return;
    }
    let mut i = 0;
    loop {
        let mut name = [0u16; 512];
        let mut nlen = name.len() as u32;
        let mut data = [0u16; 2048];
        let mut dlen = (data.len() * 2) as u32;
        let mut ty = 0u32;
        let r = RegEnumValueW(key, i, Some(gcore::windows::core::PWSTR(name.as_mut_ptr())), &mut nlen, None, Some(&mut ty), Some(data.as_mut_ptr() as *mut u8), Some(&mut dlen));
        if r.is_err() {
            break;
        }
        i += 1;
        if ty == REG_SZ.0 || ty == REG_EXPAND_SZ.0 {
            let mut cmd = gcore::from_w(&data);
            if ty == REG_EXPAND_SZ.0 {
                cmd = expand_env(&cmd);
            }
            if !cmd.trim().is_empty() {
                spawn(&cmd);
            }
        }
    }
    let _ = RegCloseKey(key);
}

fn expand_env(s: &str) -> String {
    let src = w(s);
    let mut out = vec![0u16; 4096];
    let n = unsafe { gcore::windows::Win32::System::Environment::ExpandEnvironmentStringsW(pcw(&src), Some(&mut out)) } as usize;
    if n == 0 || n > out.len() {
        s.to_string()
    } else {
        gcore::from_w(&out)
    }
}

/// What explorer does at logon: Run keys + Startup folders. Once per logon session.
unsafe fn run_startup_once() {
    let marker = w("GopherShellStartupDone");
    if GlobalFindAtomW(pcw(&marker)) != 0 {
        return;
    }
    GlobalAddAtomW(pcw(&marker));
    std::thread::spawn(|| unsafe {
        const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
        run_key(HKEY_LOCAL_MACHINE, RUN, KEY_WOW64_64KEY);
        run_key(HKEY_LOCAL_MACHINE, RUN, KEY_WOW64_32KEY);
        run_key(HKEY_CURRENT_USER, RUN, REG_SAM_FLAGS(0));
        for csidl in [0x18u32, 0x07] {
            // common startup, user startup
            let dir = gcore::special_folder(csidl);
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    let name = p.file_name().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase();
                    if name != "desktop.ini" && p.is_file() {
                        gcore::shell_exec("open", &p.to_string_lossy(), "", &dir);
                    }
                }
            }
        }
    });
}

unsafe fn become_shell(taskbar: HWND, desktop: HWND) {
    ui::user32_hwnd_call(b"SetShellWindow\0", desktop);
    ui::user32_hwnd_call(b"SetTaskmanWindow\0", taskbar);

    // Without a shell, minimized windows park as little title bars on the desktop: hide them.
    let mut mm = MINIMIZEDMETRICS { cbSize: std::mem::size_of::<MINIMIZEDMETRICS>() as u32, ..Default::default() };
    if SystemParametersInfoW(SPI_GETMINIMIZEDMETRICS, mm.cbSize, Some(&mut mm as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_ok() {
        mm.iArrange = MINIMIZEDMETRICS_ARRANGE(mm.iArrange.0 | ARW_HIDE as i32);
        let _ = SystemParametersInfoW(SPI_SETMINIMIZEDMETRICS, mm.cbSize, Some(&mut mm as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }

    // Tell winlogon the shell is up (dismisses the welcome screen immediately).
    for name in ["ShellDesktopSwitchEvent", "msgina: ShellReadyEvent", "Global\\msgina: ShellReadyEvent"] {
        let n = w(name);
        if let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, pcw(&n)) {
            let _ = SetEvent(ev);
            let _ = CloseHandle(ev);
        }
    }

    // Ask already-running apps to (re)register their tray icons with us.
    let tc = w("TaskbarCreated");
    let _ = SendNotifyMessageW(HWND_BROADCAST, RegisterWindowMessageW(pcw(&tc)), WPARAM(0), LPARAM(0));
}

fn main() {
    unsafe {
        if let Some(arg) = std::env::args().nth(1) {
            if cli(&arg) {
                return;
            }
        }
        let m = w("Local\\GopherShellInstance");
        let _mutex = CreateMutexW(None, true, pcw(&m));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }
        let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_WIN95_CLASSES };
        let _ = InitCommonControlsEx(&icc);
        gcore::modern_menus(true);

        let tray = w("Shell_TrayWnd");
        let shell_mode = FindWindowW(pcw(&tray), PCWSTR::null()).map(|h| h.is_invalid()).unwrap_or(true);
        SHELL_MODE = shell_mode;

        let tb = taskbar::create(shell_mode);
        TASKBAR = tb;
        startmenu::create();
        let mut hook = None;
        if shell_mode {
            let desk = desktop::create(false);
            become_shell(tb, desk);
            hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_hook), Some(gcore::hinst()), 0).ok();
            run_startup_once();
        }
        // Trim the startup working set: the shell idles almost all of the time.
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);

        gcore::run_loop();

        if let Some(h) = hook {
            let _ = UnhookWindowsHookEx(h);
        }
    }
}
