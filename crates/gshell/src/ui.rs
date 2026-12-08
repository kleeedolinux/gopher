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
/// Never waits on a hung foreground window. Returns true if `hwnd` really is foreground now.
pub unsafe fn force_foreground(hwnd: HWND) -> bool {
    if SetForegroundWindow(hwnd).as_bool() && GetForegroundWindow() == hwnd {
        return true;
    }
    let fg = GetForegroundWindow();
    let me = GetCurrentThreadId();
    let other = GetWindowThreadProcessId(fg, None);
    // Attaching to a hung thread would make the focus change below wait on it: skip it then.
    if other != 0 && other != me && !IsHungAppWindow(fg).as_bool() && AttachThreadInput(me, other, true).as_bool() {
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = AttachThreadInput(me, other, false);
    }
    GetForegroundWindow() == hwnd
}

/// Full path of the executable that owns a window (lowercase); "pid:N" if inaccessible.
pub unsafe fn exe_of(h: HWND) -> String {
    use gcore::windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
    let mut pid = 0u32;
    GetWindowThreadProcessId(h, Some(&mut pid));
    let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return format!("pid:{pid}") };
    let mut buf = [0u16; 520];
    let mut n = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, gcore::windows::core::PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
    let _ = CloseHandle(p);
    match buf.get(..n as usize) {
        Some(b) if ok => String::from_utf16_lossy(b).to_lowercase(),
        _ => format!("pid:{pid}"),
    }
}

// ---------- icons ----------

/// Shell icon (32px) for a file; a generic application icon when the shell has none, never
/// an empty handle. Caller must DestroyIcon.
pub unsafe fn icon_or_default(path: &str) -> HICON {
    use gcore::windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use gcore::windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_USEFILEATTRIBUTES};
    let i = gcore::icon_for(path, false);
    if !i.is_invalid() {
        return i;
    }
    let p = w(".exe");
    let mut fi = SHFILEINFOW::default();
    SHGetFileInfoW(pcw(&p), FILE_ATTRIBUTE_NORMAL, Some(&mut fi), std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES);
    if !fi.hIcon.is_invalid() {
        return fi.hIcon;
    }
    LoadIconW(None, IDI_APPLICATION).ok().and_then(|i| CopyIcon(i).ok()).unwrap_or_default()
}

/// AppUserModelID of a window (how a UWP frame names the app it hosts).
pub unsafe fn aumid_of(h: HWND) -> Option<String> {
    use gcore::windows::core::GUID;
    use gcore::windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
    let store: IPropertyStore = SHGetPropertyStoreForWindow(h).ok()?;
    // PKEY_AppUserModel_ID
    let key = PROPERTYKEY { fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3), pid: 5 };
    let s = store.GetValue(&key).ok()?.to_string();
    (!s.is_empty()).then_some(s)
}

/// AppUserModelID stored in a shortcut (System.AppUserModel.ID): what a pinned packaged app
/// has instead of a target executable.
pub unsafe fn lnk_aumid(path: &str) -> Option<String> {
    use gcore::windows::core::{Interface, GUID};
    use gcore::windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
    use gcore::windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    use gcore::windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
    let file: IPersistFile = link.cast().ok()?;
    let p = w(path);
    file.Load(pcw(&p), STGM_READ).ok()?;
    let store: IPropertyStore = link.cast().ok()?;
    let key = PROPERTYKEY { fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3), pid: 5 };
    let s = store.GetValue(&key).ok()?.to_string();
    (!s.is_empty()).then_some(s)
}

/// Display name of an application known by its AppUserModelID ("Calculator").
pub unsafe fn aumid_name(aumid: &str) -> Option<String> {
    use gcore::windows::Win32::System::Com::CoTaskMemFree;
    use gcore::windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY};
    if aumid.is_empty() {
        return None;
    }
    let name = w(&format!("shell:AppsFolder\\{aumid}"));
    let item: IShellItem = SHCreateItemFromParsingName(pcw(&name), None).ok()?;
    let p = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
    let s = gcore::from_pw(p.0);
    CoTaskMemFree(Some(p.0 as *const _));
    (!s.is_empty()).then_some(s)
}

/// Height of `s` word-wrapped to `width` in font `f`, at most `max_lines` lines (0 if empty).
pub unsafe fn text_height(dc: gcore::windows::Win32::Graphics::Gdi::HDC, f: gcore::windows::Win32::Graphics::Gdi::HFONT, s: &str, width: i32, max_lines: i32) -> i32 {
    use gcore::windows::Win32::Graphics::Gdi::*;
    if s.is_empty() {
        return 0;
    }
    let old = SelectObject(dc, f.into());
    let mut tm = TEXTMETRICW::default();
    let _ = GetTextMetricsW(dc, &mut tm);
    let mut buf: Vec<u16> = s.encode_utf16().collect();
    let mut r = gcore::rect(0, 0, width.max(1), 0);
    DrawTextW(dc, &mut buf, &mut r, DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX);
    SelectObject(dc, old);
    r.bottom.min(tm.tmHeight * max_lines).max(tm.tmHeight)
}

/// Target, icon file and icon index of a shortcut (.lnk). Empty strings where it has none.
pub unsafe fn lnk_info(path: &str) -> Option<(String, String, i32)> {
    use gcore::windows::core::Interface;
    use gcore::windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
    use gcore::windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
    let file: IPersistFile = link.cast().ok()?;
    let p = w(path);
    file.Load(pcw(&p), STGM_READ).ok()?;
    let (mut target, mut icon, mut index) = ([0u16; 520], [0u16; 520], 0i32);
    let _ = link.GetPath(&mut target, std::ptr::null_mut(), 0);
    let _ = link.GetIconLocation(&mut icon, &mut index);
    Some((gcore::from_w(&target), expand_env(&gcore::from_w(&icon)), index))
}

/// Expand %VARIABLES% in a string.
pub fn expand_env(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let src = w(s);
    let mut out = vec![0u16; 4096];
    let n = unsafe { gcore::windows::Win32::System::Environment::ExpandEnvironmentStringsW(pcw(&src), Some(&mut out)) } as usize;
    if n == 0 || n > out.len() {
        s.to_string()
    } else {
        gcore::from_w(&out)
    }
}

#[derive(Clone, Copy)]
pub enum Vol {
    Up,
    Down,
    Mute,
}

/// Change the master volume of the default playback device (Core Audio). UI thread only.
pub unsafe fn volume(action: Vol) {
    use gcore::windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use gcore::windows::Win32::Media::Audio::{eMultimedia, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
    use gcore::windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_APARTMENTTHREADED};
    use std::sync::atomic::{AtomicBool, Ordering};
    static COM: AtomicBool = AtomicBool::new(false);
    if !COM.swap(true, Ordering::Relaxed) {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); // no-op if main already did
    }
    // Nothing is cached: the default device can change, and an idle shell holds no COM objects.
    let Ok(en) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return };
    let Ok(dev) = en.GetDefaultAudioEndpoint(eRender, eMultimedia) else { return };
    let Ok(vol) = dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) else { return };
    let ctx = std::ptr::null();
    match action {
        Vol::Up => {
            let _ = vol.VolumeStepUp(ctx);
            let _ = vol.SetMute(false, ctx);
        }
        Vol::Down => {
            let _ = vol.VolumeStepDown(ctx);
        }
        Vol::Mute => {
            let muted = vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
            let _ = vol.SetMute(!muted, ctx);
        }
    }
}

/// Suspend to RAM, never hibernate. Runs off the UI thread: SetSuspendState only returns
/// after the machine wakes up again.
unsafe fn sleep_now() {
    use gcore::windows::Win32::Security::{AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY};
    use gcore::windows::Win32::System::Power::SetSuspendState;
    use gcore::windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let _ = std::thread::Builder::new().stack_size(64 * 1024).spawn(|| unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut tok).is_ok() {
            let mut tp = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Attributes: SE_PRIVILEGE_ENABLED, ..Default::default() }] };
            if LookupPrivilegeValueW(PCWSTR::null(), SE_SHUTDOWN_NAME, &mut tp.Privileges[0].Luid).is_ok() {
                let _ = AdjustTokenPrivileges(tok, false, Some(&tp), 0, None, None);
            }
            let _ = CloseHandle(tok);
        }
        let _ = SetSuspendState(false, false, false);
    });
}

/// Bring the window of an already running single-instance app (known by its top-level
/// window class) to the front, restoring it first when it is minimized. False if there is none.
/// The shell does this itself: a second instance of the app, started by a hotkey, would not
/// have the right to take the foreground.
pub unsafe fn activate_class(class: &str) -> bool {
    let c = w(class);
    let Ok(h) = FindWindowW(pcw(&c), PCWSTR::null()) else { return false };
    if h.is_invalid() {
        return false;
    }
    if IsIconic(h).as_bool() {
        let _ = ShowWindowAsync(h, SW_RESTORE);
    }
    force_foreground(h);
    true
}

/// Launch a single-instance sibling app, or bring its window forward when it already runs.
/// False if the app is not installed next to us.
fn run_single(exe: &str, class: &str) -> bool {
    if !std::path::Path::new(&gcore::sibling(exe)).exists() {
        return false; // a stock app may own a window of that class name: not ours to raise
    }
    unsafe { activate_class(class) || run_sibling(exe, "") }
}

/// Task Manager: ours when it is installed next to us (one instance: an open one comes to the
/// front), else the stock one.
pub fn task_manager() {
    if !run_single("gtask.exe", "GTask") {
        gcore::open("taskmgr.exe");
    }
}

pub fn notepad() {
    if !run_single("gnote.exe", "GopherNote") {
        gcore::open("notepad.exe");
    }
}

pub fn calculator() {
    if !run_sibling("gcalc.exe", "") {
        gcore::open("calc.exe");
    }
}

pub fn paint_app() {
    if !run_sibling("gpaint.exe", "") {
        gcore::open("mspaint.exe");
    }
}

pub fn photos() {
    if !run_sibling("gview.exe", "") {
        gcore::open("ms-photos:");
    }
}

pub fn media_player() {
    if !run_sibling("gplay.exe", "") {
        gcore::open("wmplayer.exe");
    }
}

static TRIM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A flyout / menu was closed: its icons and helper DLL pages are no longer needed. Ask for
/// the working set to be trimmed at the next minute tick (not now: reopening must stay fast).
pub fn want_trim() {
    TRIM.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub unsafe fn trim_if_wanted() {
    use gcore::windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    if TRIM.swap(false, std::sync::atomic::Ordering::Relaxed) {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// A tooltip control covering all of `owner`; the owner answers TTN_GETDISPINFOW with the
/// text for whatever is under the mouse.
pub unsafe fn make_tooltip(owner: HWND) -> HWND {
    use gcore::windows::Win32::UI::Controls::{TOOLTIPS_CLASSW, TTF_SUBCLASS, TTM_ADDTOOLW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW};
    let tip = CreateWindowExW(WS_EX_TOPMOST, TOOLTIPS_CLASSW, PCWSTR::null(), WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX), 0, 0, 0, 0, Some(owner), None, Some(gcore::hinst()), None).unwrap_or_default();
    let mut ti = TTTOOLINFOW {
        cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
        uFlags: TTF_SUBCLASS,
        hwnd: owner,
        uId: 1,
        rect: gcore::rect(0, 0, 10000, 10000),
        lpszText: gcore::windows::core::PWSTR(-1isize as *mut u16), // LPSTR_TEXTCALLBACK
        ..Default::default()
    };
    SendMessageW(tip, TTM_ADDTOOLW, Some(WPARAM(0)), Some(LPARAM(&mut ti as *mut _ as isize)));
    tip
}

/// True while the Run dialog is open (it is modal on the UI thread, which keeps dispatching).
static RUN_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe extern "system" fn find_dialog(h: HWND, lp: LPARAM) -> gcore::windows::core::BOOL {
    if IsWindowVisible(h).as_bool() && class_of(h) == "#32770" {
        if let Some(out) = (lp.0 as *mut HWND).as_mut() {
            *out = h;
        }
        return false.into();
    }
    true.into()
}

/// Bring the open Run dialog to the foreground. False while it does not exist (yet).
pub unsafe fn run_dialog_front() -> bool {
    if !RUN_OPEN.load(std::sync::atomic::Ordering::Relaxed) {
        return true; // closed meanwhile: nothing left to do
    }
    let mut dlg = HWND::default();
    let _ = EnumThreadWindows(GetCurrentThreadId(), Some(find_dialog), LPARAM(&mut dlg as *mut HWND as isize));
    if dlg.is_invalid() {
        return false;
    }
    force_foreground(dlg);
    true
}

/// The stock Windows "Run" dialog (shell32 ordinal 61) - works without explorer.
/// A dialog created by a process that is not in the foreground opens behind the other
/// windows, so the bar is asked to raise it as soon as it exists (`taskbar::WM_RUNFRONT`,
/// handled from inside the dialog's own message loop).
pub unsafe fn run_dialog() {
    use std::sync::atomic::Ordering;
    type RunFileDlg = unsafe extern "system" fn(HWND, isize, PCWSTR, PCWSTR, PCWSTR, u32);
    if RUN_OPEN.load(Ordering::Relaxed) {
        run_dialog_front(); // Win+R again: the open dialog, not a second one
        return;
    }
    let dll = w("shell32.dll");
    if let Ok(h) = LoadLibraryW(pcw(&dll)) {
        if let Some(f) = GetProcAddress(h, gcore::windows::core::PCSTR(61 as *const u8)) {
            let f: RunFileDlg = std::mem::transmute(f);
            RUN_OPEN.store(true, Ordering::Relaxed);
            let _ = PostMessageW(Some(crate::taskbar::bar_hwnd()), crate::taskbar::WM_RUNFRONT, WPARAM(0), LPARAM(0));
            f(HWND::default(), 0, PCWSTR::null(), PCWSTR::null(), PCWSTR::null(), 0);
            RUN_OPEN.store(false, Ordering::Relaxed);
            return;
        }
    }
    gcore::open("cmd.exe");
}

/// Call an undocumented `BOOL fn(HWND)` user32 export (SetShellWindow, SetTaskmanWindow, ...).
/// Returns 0 on success, else the Win32 error code (1 when the export does not exist).
pub unsafe fn user32_hwnd_call(name: &[u8], hwnd: HWND) -> u32 {
    type F = unsafe extern "system" fn(HWND) -> i32;
    let dll = w("user32.dll");
    if let Ok(h) = LoadLibraryW(pcw(&dll)) {
        if let Some(f) = GetProcAddress(h, gcore::windows::core::PCSTR(name.as_ptr())) {
            let f: F = std::mem::transmute(f);
            SetLastError(WIN32_ERROR(0));
            if f(hwnd) != 0 {
                return 0;
            }
            return GetLastError().0.max(1);
        }
    }
    1
}

/// Call an undocumented `HWND fn()` user32 export (GetTaskmanWindow, GetProgmanWindow).
pub unsafe fn user32_hwnd_get(name: &[u8]) -> HWND {
    type F = unsafe extern "system" fn() -> HWND;
    let dll = w("user32.dll");
    if let Ok(h) = LoadLibraryW(pcw(&dll)) {
        if let Some(f) = GetProcAddress(h, gcore::windows::core::PCSTR(name.as_ptr())) {
            let f: F = std::mem::transmute(f);
            return f();
        }
    }
    HWND::default()
}

pub fn class_of(hwnd: HWND) -> String {
    let mut b = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut b) } as usize;
    String::from_utf16_lossy(b.get(..n).unwrap_or(&b))
}

pub fn title_of(hwnd: HWND) -> String {
    let mut b = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, &mut b) } as usize;
    String::from_utf16_lossy(b.get(..n).unwrap_or(&b))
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
        11 => task_manager(),
        12 => run("ms-settings:", ""),
        13 => open_files(&std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into())),
        14 => run_dialog(),
        15..=19 => power_action(id - 14),
        20 => crate::taskbar::toggle_desktop(),
        21 => crate::exit_shell(true),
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
            sleep_now();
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
