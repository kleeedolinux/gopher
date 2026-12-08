//! gshell - a lean Windows 10 style shell that replaces explorer.exe.
//!
//! Two modes, chosen automatically:
//! * shell mode  - no explorer taskbar exists (we are the logon shell): own the desktop, the
//!   work area, the tray (Shell_TrayWnd), the Win key and the Win+X hotkeys, run startup apps.
//! * test mode   - explorer is running: only show our taskbar + start menu on top of it.
#![windows_subsystem = "windows"]

mod anim;
mod center;
mod desktop;
mod icons;
mod notify;
mod overflow;
mod startmenu;
mod taskbar;
mod taskview;
mod thumbs;
mod toasts;
mod tray;
mod ui;

use gcore::windows::core::PCWSTR;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use gcore::windows::Win32::System::DataExchange::{GlobalAddAtomW, GlobalFindAtomW};
use gcore::windows::Win32::System::Registry::*;
use gcore::windows::Win32::System::Threading::*;
use gcore::windows::Win32::UI::Controls::{InitCommonControlsEx, ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX};
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_RWIN, VK_SHIFT};
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pcw, w};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

const WINLOGON: &str = "Software\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon";
static SHELL_MODE: AtomicBool = AtomicBool::new(false);
/// The taskbar window, readable from the keyboard hook thread.
static TASKBAR: AtomicIsize = AtomicIsize::new(0);
/// True while the thumbnail flyout is open (Esc then closes it).
static FLYOUT_OPEN: AtomicBool = AtomicBool::new(false);
/// Set when this instance leaves in order to be replaced by a fresh one (test mode -> shell
/// mode after explorer is gone): `main` starts it once the single-instance mutex is free.
static RESPAWN: AtomicBool = AtomicBool::new(false);
/// What SetTaskmanWindow / SetShellWindow answered in `become_shell`: 0 = ok, else the Win32
/// error code; u32::MAX = never called (test mode). Reported by `--shell-info`.
static TASKMAN_ERR: AtomicU32 = AtomicU32::new(u32::MAX);
static SHELL_ERR: AtomicU32 = AtomicU32::new(u32::MAX);

/// The thumbnail flyout (a no-activate popup: it never gets keys itself) opened or closed.
/// Shell mode: the keyboard hook thread reports Esc while it is open. Test mode has no hook:
/// Esc is registered as a hotkey of the taskbar for exactly as long as the flyout is open.
pub unsafe fn set_flyout_open(open: bool) {
    use gcore::windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT};
    if FLYOUT_OPEN.swap(open, Ordering::Relaxed) == open || SHELL_MODE.load(Ordering::Relaxed) {
        return;
    }
    let bar = HWND(TASKBAR.load(Ordering::Relaxed) as *mut _);
    if open {
        let _ = RegisterHotKey(Some(bar), taskbar::HK_ESC, MOD_NOREPEAT, VK_ESCAPE.0 as u32);
    } else {
        let _ = UnregisterHotKey(Some(bar), taskbar::HK_ESC);
    }
}

// ---------- keyboard hook (its own thread) ----------

static WIN_DOWN: AtomicBool = AtomicBool::new(false);
static WIN_USED: AtomicBool = AtomicBool::new(false);
/// Tick of the last Win key-down event.
static WIN_TIME: AtomicU32 = AtomicU32::new(0);
/// A Ctrl+Shift+Esc press is being swallowed (until Esc is released).
static ESC_EATEN: AtomicBool = AtomicBool::new(false);
static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);

fn post_bar(msg: u32) {
    let bar = HWND(TASKBAR.load(Ordering::Relaxed) as *mut _);
    unsafe {
        let _ = PostMessageW(Some(bar), msg, WPARAM(0), LPARAM(0));
    }
}

/// Forget a half-seen Win key press (the session was locked or unlocked meanwhile).
pub fn reset_win_key() {
    WIN_DOWN.store(false, Ordering::Relaxed);
    WIN_USED.store(false, Ordering::Relaxed);
}

/// Low-level keyboard hook. Runs on a thread that does nothing else, so it always answers at
/// once (a slow hook makes typing lag and is silently removed by Windows). It only posts
/// messages to the taskbar:
/// * a lone tap of the Win key          -> toggle the Start menu
/// * Ctrl+Shift+Esc (if gtask.exe is installed) -> our task manager, key swallowed
/// * Esc while the thumbnail flyout is open     -> close it (key not swallowed)
unsafe extern "system" fn kb_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        if let Some(k) = (lp.0 as *const KBDLLHOOKSTRUCT).as_ref() {
            let down = wp.0 as u32 == WM_KEYDOWN || wp.0 as u32 == WM_SYSKEYDOWN;
            if k.vkCode == VK_LWIN.0 as u32 || k.vkCode == VK_RWIN.0 as u32 {
                if down {
                    // Inside the hook GetAsyncKeyState still reports the state from before
                    // this event. An auto-repeat therefore sees the key already held, shortly
                    // after the previous down. Anything else is a fresh press and restarts
                    // the tracking - also when the key-up was never seen (Win+L delivers it
                    // to the secure desktop).
                    let held = GetAsyncKeyState(k.vkCode as i32) < 0;
                    let last = WIN_TIME.swap(k.time, Ordering::Relaxed);
                    let repeat = WIN_DOWN.load(Ordering::Relaxed) && held && k.time.wrapping_sub(last) < 1500;
                    if !repeat {
                        WIN_DOWN.store(true, Ordering::Relaxed);
                        WIN_USED.store(false, Ordering::Relaxed);
                    }
                } else if WIN_DOWN.swap(false, Ordering::Relaxed) && !WIN_USED.load(Ordering::Relaxed) {
                    post_bar(taskbar::WM_STARTKEY);
                }
            } else {
                if down && WIN_DOWN.load(Ordering::Relaxed) {
                    WIN_USED.store(true, Ordering::Relaxed);
                }
                if k.vkCode == VK_ESCAPE.0 as u32 {
                    if ESC_EATEN.load(Ordering::Relaxed) {
                        // Rest of a swallowed Ctrl+Shift+Esc: repeats and the key-up.
                        if !down {
                            ESC_EATEN.store(false, Ordering::Relaxed);
                        }
                        return LRESULT(1);
                    }
                    if down {
                        let ctrl_shift = GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 && GetAsyncKeyState(VK_SHIFT.0 as i32) < 0;
                        if ctrl_shift && std::path::Path::new(&gcore::sibling("gtask.exe")).exists() {
                            ESC_EATEN.store(true, Ordering::Relaxed);
                            post_bar(taskbar::WM_TASKMGR);
                            return LRESULT(1); // Windows must not start taskmgr.exe as well
                        }
                        if FLYOUT_OPEN.load(Ordering::Relaxed) {
                            post_bar(taskbar::WM_ESCKEY);
                        }
                    }
                }
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

/// Install the keyboard hook on a dedicated thread with its own message loop.
fn start_hook_thread() {
    let _ = std::thread::Builder::new().name("kbhook".into()).stack_size(64 * 1024).spawn(|| unsafe {
        HOOK_THREAD.store(GetCurrentThreadId(), Ordering::Relaxed);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        let Ok(hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_hook), Some(gcore::hinst()), 0) else { return };
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {}
        let _ = UnhookWindowsHookEx(hook);
    });
}

// ---------- leaving ----------

/// Leave the shell without asking. `to_explorer`: put the system back the way explorer
/// expects it and, as the logon shell, hand the session over to explorer. Without it
/// (`gshell --restart`, the switch from test mode to shell mode) another gshell takes over:
/// explorer is not started and the work area stays reserved for the next bar.
pub unsafe fn quit(to_explorer: bool) {
    let shell = SHELL_MODE.load(Ordering::Relaxed);
    startmenu::hide();
    thumbs::hide();
    overflow::hide();
    center::hide();
    taskview::hide();
    notify::hide_all();
    tray::drop_remote();
    if shell {
        if to_explorer {
            taskbar::set_work_area(gcore::rect(0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)));
        }
        // The shell window must be gone (GetShellWindow() == NULL) before explorer starts,
        // or explorer opens a folder window instead of becoming the shell. Unregistering the
        // taskman window clears the slot GetShellWindow() reads (see `become_shell`);
        // destroying the desktop releases the shell window itself.
        ui::user32_hwnd_call(b"SetTaskmanWindow\0", HWND::default());
        desktop::destroy();
    }
    // Destroys Shell_TrayWnd too (hotkeys and shell hook go with it) and ends the message loop.
    let _ = DestroyWindow(HWND(TASKBAR.load(Ordering::Relaxed) as *mut _));
    if shell && to_explorer {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        spawn(&format!("\"{root}\\explorer.exe\""));
    }
}

/// Leave the shell, asking first when the user triggered it from the UI.
pub unsafe fn exit_shell(confirm: bool) {
    let shell = SHELL_MODE.load(Ordering::Relaxed);
    let text = if shell { "Exit Gopher shell and start Windows Explorer?" } else { "Exit Gopher shell?" };
    if confirm && gcore::msg_box(None, text, "Gopher shell", MB_YESNO | MB_ICONQUESTION | MB_TOPMOST) != IDYES {
        return;
    }
    quit(true);
}

// ---------- test mode -> shell mode ----------

/// Explorer's taskbar (ours has another class while explorer runs).
unsafe fn explorer_tray() -> Option<HWND> {
    let tray = w("Shell_TrayWnd");
    FindWindowW(pcw(&tray), PCWSTR::null()).ok().filter(|h| !h.is_invalid())
}

/// Test mode: sleep on explorer's process handle (no timer, no polling). When explorer ends
/// and no other one has taken its place a moment later, tell the bar: this instance then
/// makes way for a fresh gshell, which starts as the real shell.
fn watch_explorer() {
    let _ = std::thread::Builder::new().name("explorer-watch".into()).stack_size(64 * 1024).spawn(|| unsafe {
        while let Some(tray) = explorer_tray() {
            let mut pid = 0u32;
            GetWindowThreadProcessId(tray, Some(&mut pid));
            let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else { return }; // not ours to watch
            WaitForSingleObject(process, INFINITE);
            let _ = CloseHandle(process);
            // A crashed or restarted explorer is back within moments (winlogon restarts the
            // logon shell by itself): only an explorer that stays away hands the shell to us.
            std::thread::sleep(std::time::Duration::from_secs(3));
        }
        post_bar(taskbar::WM_EXPLORER_GONE);
    });
}

/// Explorer ended while we were running on top of it (posted by `watch_explorer`): leave
/// and start again, this time as the shell. Not while the session is ending - explorer
/// exits at sign-out too.
pub unsafe fn explorer_gone() {
    if SHELL_MODE.load(Ordering::Relaxed) || GetSystemMetrics(SM_SHUTTINGDOWN) != 0 {
        return;
    }
    if explorer_tray().is_some() {
        watch_explorer(); // another explorer appeared meanwhile: keep watching that one
        return;
    }
    RESPAWN.store(true, Ordering::Relaxed);
    quit(false);
}

// ---------- talking to the running instance ----------

/// The taskbar window of the running shell, in either mode.
unsafe fn running_bar() -> Option<HWND> {
    let t = w(taskbar::TITLE);
    ["Shell_TrayWnd", "GopherTaskbar"].iter().find_map(|class| {
        let c = w(class);
        unsafe { FindWindowW(pcw(&c), pcw(&t)) }.ok().filter(|h| !h.is_invalid())
    })
}

/// Post a registered message to the running shell. Returns its taskbar window.
unsafe fn post_running(name: &str, wparam: usize) -> Option<HWND> {
    let m = w(name);
    let msg = RegisterWindowMessageW(pcw(&m));
    let bar = running_bar()?;
    if msg == 0 {
        return None;
    }
    let _ = PostMessageW(Some(bar), msg, WPARAM(wparam), LPARAM(0));
    Some(bar)
}

/// `gshell --shell-info <file>` (runs inside the shell): who the system thinks the shell is.
pub unsafe fn write_shell_info(path: &str) {
    use std::fmt::Write;
    let describe = |h: HWND| if h.is_invalid() { "0x0 (none)".to_string() } else { format!("{:#x} class={:?} title={:?}", h.0 as usize, ui::class_of(h), ui::title_of(h)) };
    let outcome = |e: u32| match e {
        0 => "ok".to_string(),
        u32::MAX => "not called (test mode)".to_string(),
        e => format!("FAILED, error {e}"),
    };
    let (shell, desk, bar) = (GetShellWindow(), desktop::hwnd(), HWND(TASKBAR.load(Ordering::Relaxed) as *mut _));
    let mut wa = RECT::default();
    let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut wa as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    let mut o = String::new();
    let _ = writeln!(o, "mode={}", if SHELL_MODE.load(Ordering::Relaxed) { "shell" } else { "test" });
    let _ = writeln!(o, "pid={}", GetCurrentProcessId());
    let _ = writeln!(o, "GetShellWindow={}", describe(shell));
    let _ = writeln!(o, "GetTaskmanWindow={}", describe(ui::user32_hwnd_get(b"GetTaskmanWindow\0")));
    let _ = writeln!(o, "GetProgmanWindow={}", describe(ui::user32_hwnd_get(b"GetProgmanWindow\0")));
    let _ = writeln!(o, "desktop={}", describe(desk));
    let _ = writeln!(o, "taskbar={}", describe(bar));
    let _ = writeln!(o, "shell_window_is_desktop={}", !desk.is_invalid() && shell == desk);
    let _ = writeln!(o, "SetTaskmanWindow={}", outcome(TASKMAN_ERR.load(Ordering::Relaxed)));
    let _ = writeln!(o, "SetShellWindow={}", outcome(SHELL_ERR.load(Ordering::Relaxed)));
    let _ = writeln!(o, "work_area={},{},{},{}", wa.left, wa.top, wa.right, wa.bottom);
    let _ = writeln!(o, "screen={}x{}", GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
    let _ = std::fs::write(path, o);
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
            // Winlogon runs the value as a command line: a path with spaces must be quoted.
            let value = if exe.contains(' ') { format!("\"{exe}\"") } else { exe.clone() };
            let ok = !exe.is_empty() && set_shell_value(Some(&value));
            if ok {
                // File types for the Gopher apps (per user), as the PowerShell installer does.
                ui::run_sibling("gopen.exe", "--register");
            }
            let msg = if ok {
                format!("Gopher is now the shell for this user:\n{exe}\n\nSign out and back in to use it.\nTo go back: run  gshell.exe --uninstall  (or Ctrl+Shift+Esc > File > Run new task > explorer.exe).")
            } else {
                "Could not write the Winlogon Shell value.".to_string()
            };
            gcore::msg_box(None, &msg, "Gopher shell", MB_OK);
        }
        "--uninstall" => {
            let ok = set_shell_value(None);
            ui::run_sibling("gopen.exe", "--unregister"); // give the file types back, too
            gcore::msg_box(None, if ok { "Explorer is the shell again (takes effect at next sign-in)." } else { "Could not remove the Winlogon Shell value." }, "Gopher shell", MB_OK);
        }
        "--exit" => {
            // Ask the running shell to leave through its real exit path (work area restored,
            // explorer started in shell mode) instead of tearing its window down from outside.
            post_running(taskbar::EXIT_MSG, 0);
        }
        "--restart" => {
            // For updates: the running shell leaves WITHOUT starting explorer, and this
            // command returns once it is really gone, so `gshell --restart` followed by
            // starting the new gshell.exe just works (the single-instance mutex is free).
            if let Some(bar) = running_bar() {
                let mut pid = 0u32;
                GetWindowThreadProcessId(bar, Some(&mut pid));
                let process = OpenProcess(PROCESS_SYNCHRONIZE, false, pid);
                post_running(taskbar::RESTART_MSG, 0);
                if let Ok(p) = process {
                    WaitForSingleObject(p, 10_000);
                    let _ = CloseHandle(p);
                }
            }
        }
        "--taskview" => {
            // Open the task view of the running shell; it closes by itself after 4 seconds.
            if let Some(bar) = running_bar() {
                let mut pid = 0u32;
                GetWindowThreadProcessId(bar, Some(&mut pid));
                let _ = AllowSetForegroundWindow(pid); // it needs the keyboard
                post_running(taskbar::TASKVIEW_MSG, 1);
            }
        }
        "--shell-info" => {
            // Diagnostics: the running shell writes GetShellWindow(), its desktop and taskbar
            // windows and the work area to the given file.
            if let (Some(file), Some(bar)) = (std::env::args().nth(2), running_bar()) {
                let abs = std::path::absolute(&file).map(|p| p.to_string_lossy().into_owned()).unwrap_or(file);
                let mut data = w(&abs);
                let cds = gcore::windows::Win32::System::DataExchange::COPYDATASTRUCT { dwData: taskbar::SHELL_INFO, cbData: (data.len() * 2) as u32, lpData: data.as_mut_ptr() as *mut _ };
                let mut r = 0usize;
                SendMessageTimeoutW(bar, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 5000, Some(&mut r));
            }
        }
        "--notify-test" => {
            // Hidden: make the running shell raise a notification (title, text).
            let mut data: Vec<u16> = Vec::new();
            for a in std::env::args().skip(2).take(2) {
                data.extend(a.encode_utf16());
                data.push(0);
            }
            let cds = gcore::windows::Win32::System::DataExchange::COPYDATASTRUCT { dwData: taskbar::NOTIFY_TEST, cbData: (data.len() * 2) as u32, lpData: data.as_mut_ptr() as *mut _ };
            if let Some(bar) = running_bar() {
                let mut r = 0usize;
                SendMessageTimeoutW(bar, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 2000, Some(&mut r));
            }
        }
        "--center" => {
            // Hidden: toggle the notification center of the running shell.
            post_running(taskbar::CENTER_MSG, 0);
        }
        "--tray-dump" => {
            // Diagnostics: list explorer's tray icons and what the mirror keeps of them.
            if let Some(file) = std::env::args().nth(2) {
                tray::dump_explorer(&file);
            }
        }
        "--test-desktop" => {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            desktop::create(true);
            gcore::run_loop();
        }
        "--help" | "-h" | "/?" => {
            gcore::msg_box(
                None,
                "gshell.exe                start the shell (test mode if Explorer is running)\ngshell.exe --install      make Gopher the logon shell for this user\ngshell.exe --uninstall    restore Explorer as the shell\ngshell.exe --exit         stop a running Gopher shell (starts Explorer if Gopher was the shell)\ngshell.exe --restart      stop a running Gopher shell without starting Explorer (to start an updated gshell.exe)\ngshell.exe --taskview     show the task view of the running shell for 4 seconds\ngshell.exe --shell-info <file>  write the running shell's window handles and work area to a file\ngshell.exe --test-desktop show the desktop window in a normal window",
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
        ui::open_path(cmd.trim_matches('"')); // a folder opens in Files, not in explorer.exe
    }
}

const CURVER: &str = "Software\\Microsoft\\Windows\\CurrentVersion";

/// Did the user disable this startup entry (Task Manager > Startup / Settings > Startup)?
/// `Explorer\StartupApproved\<kind>` holds a binary value per entry; an odd first byte
/// (03, 07...) means disabled. Machine-wide entries can be recorded under either hive.
unsafe fn startup_disabled(kind: &str, name: &str) -> bool {
    let path = w(&format!("{CURVER}\\Explorer\\StartupApproved\\{kind}"));
    let n = w(name);
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let mut buf = [0u8; 64];
        let mut len = buf.len() as u32;
        if RegGetValueW(root, pcw(&path), pcw(&n), RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)).is_ok() && len >= 1 && buf[0] & 1 == 1 {
            return true;
        }
    }
    false
}

/// All string values of an open key as (name, command line). A value that does not fit the
/// buffers is skipped; it never ends the enumeration.
unsafe fn string_values(key: HKEY) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for i in 0..4096u32 {
        let mut name = [0u16; 512];
        let mut nlen = name.len() as u32;
        let mut data = [0u16; 2048];
        let mut dlen = (data.len() * 2) as u32;
        let mut ty = 0u32;
        let r = RegEnumValueW(key, i, Some(gcore::windows::core::PWSTR(name.as_mut_ptr())), &mut nlen, None, Some(&mut ty), Some(data.as_mut_ptr() as *mut u8), Some(&mut dlen));
        if r == ERROR_MORE_DATA {
            continue; // oversized name or data: skip just this value
        }
        if r.is_err() {
            break; // ERROR_NO_MORE_ITEMS (or the key went away)
        }
        if ty != REG_SZ.0 && ty != REG_EXPAND_SZ.0 {
            continue;
        }
        let mut cmd = gcore::from_w(data.get(..dlen as usize / 2).unwrap_or(&data));
        if ty == REG_EXPAND_SZ.0 {
            cmd = ui::expand_env(&cmd);
        }
        if !cmd.trim().is_empty() {
            out.push((gcore::from_w(&name), cmd));
        }
    }
    out
}

/// Run the entries of a Run key that the user has not disabled.
unsafe fn run_key(root: HKEY, view: REG_SAM_FLAGS, approved: &str) {
    let p = w(&format!("{CURVER}\\Run"));
    let mut key = HKEY::default();
    if RegOpenKeyExW(root, pcw(&p), Some(0), KEY_READ | view, &mut key).is_err() {
        return;
    }
    let values = string_values(key);
    let _ = RegCloseKey(key);
    for (name, cmd) in values {
        if !startup_disabled(approved, &name) {
            spawn(&cmd);
        }
    }
}

/// Run and remove the entries of a RunOnce key. Nothing is run from a key we may not write
/// to (HKLM as a standard user): it could not be removed and would run at every logon.
unsafe fn run_once(root: HKEY, view: REG_SAM_FLAGS) {
    let p = w(&format!("{CURVER}\\RunOnce"));
    let mut key = HKEY::default();
    if RegOpenKeyExW(root, pcw(&p), Some(0), KEY_READ | KEY_SET_VALUE | view, &mut key).is_err() {
        return;
    }
    for (name, cmd) in string_values(key) {
        let n = w(&name);
        if name.starts_with('!') {
            // "!" = keep the entry until the command was started.
            spawn(&cmd);
            let _ = RegDeleteValueW(key, pcw(&n));
        } else if RegDeleteValueW(key, pcw(&n)).is_ok() {
            spawn(&cmd);
        }
    }
    let _ = RegCloseKey(key);
}

/// What explorer does at logon: RunOnce, Run keys, Startup folders. Once per logon session.
/// Remember, for the rest of the logon session, that the startup programs have been run.
/// Returns false when that was recorded before.
unsafe fn mark_startup_done() -> bool {
    let marker = w("GopherShellStartupDone");
    if GlobalFindAtomW(pcw(&marker)) != 0 {
        return false;
    }
    GlobalAddAtomW(pcw(&marker));
    true
}

unsafe fn run_startup_once() {
    if !mark_startup_done() {
        return;
    }
    let _ = std::thread::Builder::new().name("startup".into()).spawn(|| unsafe {
        // Shell links are COM: a Startup shortcut to a folder is resolved to open it in Files.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        run_once(HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY);
        run_once(HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY);
        run_key(HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY, "Run");
        run_key(HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY, "Run32");
        run_key(HKEY_CURRENT_USER, REG_SAM_FLAGS(0), "Run");
        for csidl in [0x18u32, 0x07] {
            // common startup, user startup
            let dir = gcore::special_folder(csidl);
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    let name = p.file_name().and_then(|x| x.to_str()).unwrap_or("").to_string();
                    if !name.eq_ignore_ascii_case("desktop.ini") && p.is_file() && !startup_disabled("StartupFolder", &name) {
                        let path = p.to_string_lossy();
                        match ui::folder_of(&path) {
                            // A shortcut to a folder: Files, not explorer.exe.
                            Some(folder) if ui::has_sibling("gfiles.exe") => ui::open_files(&folder),
                            _ => {
                                gcore::shell_exec("open", &path, "", &dir);
                            }
                        }
                    }
                }
            }
        }
        run_once(HKEY_CURRENT_USER, REG_SAM_FLAGS(0));
    });
}

unsafe fn become_shell(taskbar: HWND, desktop: HWND) {
    // The order matters. On Windows 10 (seen in win32kfull.sys of 19044) `_SetTaskmanWindow`
    // does not only record the taskman window: it also writes that window into the slot of
    // the shared desktop info that user32!GetShellWindow reads (offset 0x18, the very slot
    // `xxxSetShellWindow` fills; GetTaskmanWindow's own slot, 0x20, is never written).
    // Called after SetShellWindow it therefore made GetShellWindow() return the taskbar.
    // So: taskman first, the shell window last - its handle is the one that stays.
    TASKMAN_ERR.store(ui::user32_hwnd_call(b"SetTaskmanWindow\0", taskbar), Ordering::Relaxed);
    SHELL_ERR.store(ui::user32_hwnd_call(b"SetShellWindow\0", desktop), Ordering::Relaxed);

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
        // Shell links, window property stores and Core Audio are COM (single-threaded apartment).
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_WIN95_CLASSES };
        let _ = InitCommonControlsEx(&icc);
        gcore::modern_menus(true);

        let tray = w("Shell_TrayWnd");
        let shell_mode = FindWindowW(pcw(&tray), PCWSTR::null()).map(|h| h.is_invalid()).unwrap_or(true);
        SHELL_MODE.store(shell_mode, Ordering::Relaxed);

        thumbs::create();
        overflow::create();
        notify::create();
        center::create();
        taskview::create();
        let tb = taskbar::create(shell_mode);
        TASKBAR.store(tb.0 as isize, Ordering::Relaxed);
        // Other applications' toasts, on a thread of their own that sleeps until one arrives.
        toasts::start(tb, shell_mode);
        startmenu::create();
        if shell_mode {
            let desk = desktop::create(false);
            become_shell(tb, desk);
            start_hook_thread();
            run_startup_once();
            // The clipboard history (Win+V) lives in its own small process, gclip.exe: start
            // it unless the user turned it off. It is single-instance and outlives us - a
            // shell that exits or restarts leaves it running. (The update check follows a
            // minute later: `taskbar::T_UPDATE`.)
            ui::start_clipboard();
        } else {
            // Explorer is the shell of this session and has run the startup programs: a
            // gshell that takes over later (below) must not run them a second time.
            mark_startup_done();
            watch_explorer();
        }
        // Trim the startup working set: the shell idles almost all of the time.
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);

        gcore::run_loop();

        // Let the hook thread unhook and end (process exit would remove the hook anyway).
        let hook_thread = HOOK_THREAD.load(Ordering::Relaxed);
        if hook_thread != 0 {
            let _ = PostThreadMessageW(hook_thread, WM_QUIT, WPARAM(0), LPARAM(0));
        }

        // Explorer is gone for good: hand over to a fresh gshell, which finds no
        // Shell_TrayWnd and becomes the shell. The single-instance mutex must be free first.
        if RESPAWN.load(Ordering::Relaxed) {
            if let Ok(m) = _mutex {
                let _ = ReleaseMutex(m);
                let _ = CloseHandle(m);
            }
            if let Ok(exe) = std::env::current_exe() {
                spawn(&format!("\"{}\"", exe.to_string_lossy()));
            }
        }
    }
}
