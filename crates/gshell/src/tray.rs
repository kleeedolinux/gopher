//! System tray host. Applications call Shell_NotifyIcon, which sends WM_COPYDATA to the
//! window of class "Shell_TrayWnd"; when we are the shell, that window is our taskbar.
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::System::DataExchange::COPYDATASTRUCT;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;

pub struct TrayIcon {
    pub hwnd: HWND,
    pub uid: u32,
    pub guid: [u8; 16],
    pub callback: u32,
    pub icon: HICON,
    pub tip: String,
    pub version: u32,
    pub hidden: bool,
    /// Lives in the "show hidden icons" panel instead of on the bar.
    pub overflow: bool,
    /// Persistence key (shell mode): owner exe path + uID or GUID.
    pub key: String,
    /// Test mode: explorer's toolbar that really owns this icon (null in shell mode)...
    pub bar: HWND,
    /// ...and the command id of its button there.
    pub cmd: u32,
    /// `icon` rendered at the size it is shown at (built on first paint).
    pub img: Option<crate::icons::Img>,
}

/// Paint an icon 1:1 at `size` pixels (never stretched by GDI).
pub unsafe fn draw(ic: &mut TrayIcon, dc: gcore::windows::Win32::Graphics::Gdi::HDC, x: i32, y: i32, size: i32) {
    if ic.img.as_ref().map(|i| i.size) != Some(size) {
        ic.img = crate::icons::Img::from_icon(ic.icon, size);
    }
    crate::icons::draw_or_icon(dc, ic.img.as_ref(), ic.icon, x, y, size);
}

const SIG: u32 = 0x3475_3423;
const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIM_SETVERSION: u32 = 4;
const NIF_MESSAGE: u32 = 1;
const NIF_ICON: u32 = 2;
const NIF_TIP: u32 = 4;
const NIF_STATE: u32 = 8;
const NIF_INFO: u32 = 0x10;
const NIF_GUID: u32 = 0x20;
const NIS_HIDDEN: u32 = 1;

// Wire layout of NOTIFYICONDATAW inside the WM_COPYDATA payload (handles are 32-bit there).
const OFF_HWND: usize = 4;
const OFF_UID: usize = 8;
const OFF_FLAGS: usize = 12;
const OFF_CALLBACK: usize = 16;
const OFF_ICON: usize = 20;
const OFF_TIP: usize = 24; // 128 wchar
const OFF_STATE: usize = 280;
const OFF_STATEMASK: usize = 284;
const OFF_INFO: usize = 288; // 256 wchar
const OFF_VERSION: usize = 800; // union with uTimeout
const OFF_INFOTITLE: usize = 804; // 64 wchar
const OFF_INFOFLAGS: usize = 932;
const OFF_GUID: usize = 936;
const OFF_BALLOONICON: usize = 952;

fn u32_at(d: &[u8], off: usize) -> u32 {
    d.get(off..off + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).unwrap_or(0)
}

/// A fixed-size UTF-16 string field of the payload (empty when the payload is too short).
fn wstr_at(d: &[u8], off: usize, chars: usize) -> String {
    let Some(b) = d.get(off..off + chars * 2) else { return String::new() };
    let wide: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    gcore::from_w(&wide)
}

// ---------- pinned set (shell mode) ----------

const PIN_KEY: &str = "Software\\Gopher\\Tray";

/// Has the user pinned this icon to the bar (HKCU\Software\Gopher\Tray)?
unsafe fn is_pinned(key: &str) -> bool {
    use gcore::windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let (k, n) = (gcore::w(PIN_KEY), gcore::w(key));
    let (mut v, mut len) = (0u32, 4u32);
    RegGetValueW(HKEY_CURRENT_USER, gcore::pcw(&k), gcore::pcw(&n), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut len)).is_ok() && v != 0
}

/// The pinned set was changed from outside (the control center): split the icons between the
/// bar and the overflow panel again. Returns true if any icon moved. Mirrored icons (test
/// mode) have no key and keep explorer's split.
pub unsafe fn reload_pinned(icons: &mut [TrayIcon]) -> bool {
    let mut moved = false;
    for ic in icons.iter_mut().filter(|ic| !ic.key.is_empty()) {
        let overflow = !is_pinned(&ic.key);
        moved |= overflow != ic.overflow;
        ic.overflow = overflow;
    }
    moved
}

/// Move an icon between the bar and the overflow panel and remember the choice.
pub unsafe fn set_pinned(ic: &mut TrayIcon, pinned: bool) {
    use gcore::windows::Win32::System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD};
    ic.overflow = !pinned;
    if ic.key.is_empty() {
        return;
    }
    let (k, n) = (gcore::w(PIN_KEY), gcore::w(&ic.key));
    if pinned {
        let v = 1u32;
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, gcore::pcw(&k), gcore::pcw(&n), REG_DWORD.0, Some(&v as *const u32 as *const _), 4);
    } else {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, gcore::pcw(&k), gcore::pcw(&n));
    }
}

// ---------- Shell_NotifyIcon ----------

/// Handle a WM_COPYDATA sent to Shell_TrayWnd. Returns (result, changed).
pub unsafe fn on_copydata(icons: &mut Vec<TrayIcon>, lparam: LPARAM) -> (isize, bool) {
    let Some(cds) = (lparam.0 as *const COPYDATASTRUCT).as_ref() else { return (0, false) };
    if cds.dwData != 1 || cds.lpData.is_null() || (cds.cbData as usize) < 8 + OFF_TIP {
        return (0, false); // appbar (0) / identifier (3) requests: not supported
    }
    let all = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
    if u32_at(all, 0) != SIG {
        return (0, false);
    }
    let msg = u32_at(all, 4);
    let Some(d) = all.get(8..) else { return (0, false) };
    let hwnd = HWND(u32_at(d, OFF_HWND) as usize as *mut _);
    let uid = u32_at(d, OFF_UID);
    let flags = u32_at(d, OFF_FLAGS);
    let mut guid = [0u8; 16];
    if flags & NIF_GUID != 0 {
        if let Some(g) = d.get(OFF_GUID..OFF_GUID + 16) {
            guid.copy_from_slice(g);
        }
    }
    let by_guid = guid != [0u8; 16];
    let pos = icons.iter().position(|i| if by_guid { i.guid == guid } else { i.hwnd == hwnd && i.uid == uid && i.guid == [0u8; 16] });

    match msg {
        NIM_ADD | NIM_MODIFY => {
            let idx = match (msg, pos) {
                (NIM_ADD, Some(_)) => return (0, false),
                (NIM_MODIFY, None) => return (0, false),
                (_, Some(i)) => i,
                (_, None) => {
                    // New icons start in the overflow panel unless the user pinned them before.
                    let id = if by_guid { guid.iter().map(|b| format!("{b:02x}")).collect::<String>() } else { uid.to_string() };
                    let key = format!("{}|{}", crate::ui::exe_of(hwnd), id);
                    let overflow = !is_pinned(&key);
                    icons.push(TrayIcon { hwnd, uid, guid, callback: 0, icon: HICON::default(), tip: String::new(), version: 0, hidden: false, overflow, key, bar: HWND::default(), cmd: 0, img: None });
                    icons.len() - 1
                }
            };
            let Some(ic) = icons.get_mut(idx) else { return (0, false) };
            if flags & NIF_MESSAGE != 0 {
                ic.callback = u32_at(d, OFF_CALLBACK);
            }
            if flags & NIF_ICON != 0 {
                if !ic.icon.is_invalid() {
                    let _ = DestroyIcon(ic.icon);
                }
                let src = HICON(u32_at(d, OFF_ICON) as usize as *mut _);
                ic.icon = CopyIcon(src).unwrap_or_default();
                ic.img = None;
            }
            if flags & NIF_TIP != 0 {
                ic.tip = wstr_at(d, OFF_TIP, 128);
            }
            if flags & NIF_STATE != 0 && u32_at(d, OFF_STATEMASK) & NIS_HIDDEN != 0 {
                ic.hidden = u32_at(d, OFF_STATE) & NIS_HIDDEN != 0;
            }
            if flags & NIF_INFO != 0 {
                // A balloon: shown as a notification. Empty text withdraws the current one.
                let body = wstr_at(d, OFF_INFO, 256);
                if body.is_empty() {
                    crate::notify::balloon_remove(ic.hwnd, ic.uid, true);
                } else {
                    let user_icon = HICON(u32_at(d, OFF_BALLOONICON) as usize as *mut _);
                    crate::notify::balloon(ic, &wstr_at(d, OFF_INFOTITLE, 64), &body, u32_at(d, OFF_INFOFLAGS), user_icon);
                }
            }
            (1, true)
        }
        NIM_DELETE => match pos {
            Some(i) => {
                let ic = icons.remove(i);
                crate::notify::balloon_remove(ic.hwnd, ic.uid, false); // its balloon goes with it
                if !ic.icon.is_invalid() {
                    let _ = DestroyIcon(ic.icon);
                }
                (1, true)
            }
            None => (0, false),
        },
        NIM_SETVERSION => match pos.and_then(|i| icons.get_mut(i)) {
            Some(ic) => {
                ic.version = u32_at(d, OFF_VERSION);
                (1, false)
            }
            None => (0, false),
        },
        _ => (1, false), // NIM_SETFOCUS etc.
    }
}

/// Drop icons whose owner window died without NIM_DELETE. Returns true if any were removed.
pub unsafe fn prune(icons: &mut Vec<TrayIcon>) -> bool {
    let n = icons.len();
    icons.retain(|i| {
        let alive = IsWindow(Some(i.hwnd)).as_bool();
        if !alive && !i.icon.is_invalid() {
            let _ = DestroyIcon(i.icon);
        }
        alive
    });
    n != icons.len()
}

/// Post one notification (mouse message, NIN_*) to an icon's owner through its callback
/// message, packed the way the icon's version expects. (sx, sy) = anchor in screen coordinates.
pub unsafe fn post_cb(hwnd: HWND, callback: u32, version: u32, uid: u32, m: u32, sx: i32, sy: i32) {
    if callback == 0 {
        return;
    }
    // NOTIFYICON_VERSION_4 packs the anchor point and the icon id; older versions do not.
    let (wp, lp) = if version >= 4 {
        (((sx as u16 as usize) | ((sy as u16 as usize) << 16)), ((m & 0xffff) | (uid << 16)) as isize)
    } else {
        (uid as usize, m as isize)
    };
    let _ = PostMessageW(Some(hwnd), callback, WPARAM(wp), LPARAM(lp));
}

/// Forward a mouse event on an icon to its owner. (sx, sy) = cursor in screen coordinates.
pub unsafe fn forward(ic: &TrayIcon, msg: u32, sx: i32, sy: i32) {
    // The owner usually answers with a popup and needs the right to take the foreground.
    let _ = AllowSetForegroundWindow(u32::MAX);
    if !ic.bar.is_invalid() {
        // Test mode: explorer owns the icon. Let explorer deliver the event exactly as it
        // would for its own tray, by replaying it on the icon's button in explorer's toolbar.
        return forward_explorer(ic, msg);
    }
    if ic.callback == 0 {
        return;
    }
    let send = |m: u32| unsafe { post_cb(ic.hwnd, ic.callback, ic.version, ic.uid, m, sx, sy) };
    send(msg);
    // Version 3 and later also get the "semantic" notifications after the raw mouse message.
    if ic.version >= 3 {
        match msg {
            WM_LBUTTONUP => send(0x400), // NIN_SELECT
            WM_RBUTTONUP => send(WM_CONTEXTMENU),
            _ => {}
        }
    }
}

/// Tooltip text of an icon. Mirrored icons ask explorer on demand (only while hovering).
pub unsafe fn tip_of(ic: &TrayIcon) -> String {
    if ic.bar.is_invalid() {
        return ic.tip.clone();
    }
    remote_text(ic).filter(|t| !t.is_empty()).unwrap_or_else(|| ic.tip.clone())
}

// ---------- test mode: mirror explorer's tray ----------

const TB_GETBUTTON: u32 = 0x417;
const TB_BUTTONCOUNT: u32 = 0x418;
const TB_COMMANDTOINDEX: u32 = 0x419;
const TB_GETITEMRECT: u32 = 0x41D;
const TB_GETBUTTONTEXTW: u32 = 0x44B;
const REMOTE_SIZE: usize = 1024;

/// (owner hwnd, uID, callback message, hIcon, in overflow panel, toolbar, command id)
type Raw = (usize, u32, u32, usize, bool, usize, u32);
static mut MIRROR_RAW: Vec<Raw> = Vec::new();

/// Explorer process handle + a small buffer inside it, kept between polls.
struct Remote {
    pid: u32,
    proc_: HANDLE,
    buf: *mut core::ffi::c_void,
}
static mut REMOTE: Option<Remote> = None;

pub unsafe fn drop_remote() {
    use gcore::windows::Win32::System::Memory::{VirtualFreeEx, MEM_RELEASE};
    if let Some(r) = (*std::ptr::addr_of_mut!(REMOTE)).take() {
        let _ = VirtualFreeEx(r.proc_, r.buf, 0, MEM_RELEASE);
        let _ = CloseHandle(r.proc_);
    }
}

/// Cached (process handle, remote buffer) for the process that owns `tb`.
unsafe fn remote_for(tb: HWND) -> Option<(HANDLE, *mut core::ffi::c_void)> {
    use gcore::windows::Win32::System::Memory::*;
    use gcore::windows::Win32::System::Threading::*;
    let mut pid = 0u32;
    GetWindowThreadProcessId(tb, Some(&mut pid));
    if pid == 0 {
        return None;
    }
    if let Some(r) = (*std::ptr::addr_of!(REMOTE)).as_ref() {
        // Still the same, still running explorer?
        if r.pid == pid && WaitForSingleObject(r.proc_, 0) == WAIT_TIMEOUT {
            return Some((r.proc_, r.buf));
        }
        drop_remote();
    }
    let proc_ = OpenProcess(PROCESS_VM_OPERATION | PROCESS_VM_READ | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid).ok()?;
    let buf = VirtualAllocEx(proc_, None, REMOTE_SIZE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    if buf.is_null() {
        let _ = CloseHandle(proc_);
        return None;
    }
    *std::ptr::addr_of_mut!(REMOTE) = Some(Remote { pid, proc_, buf });
    Some((proc_, buf))
}

/// Send to explorer without ever blocking on it: short timeout, give up at once if it is hung.
unsafe fn ask(tb: HWND, m: u32, wp: usize, lp: isize) -> Option<usize> {
    let mut r = 0usize;
    (SendMessageTimeoutW(tb, m, WPARAM(wp), LPARAM(lp), SMTO_ABORTIFHUNG, 100, Some(&mut r)).0 != 0).then_some(r)
}

unsafe fn read_remote(proc_: HANDLE, at: *const core::ffi::c_void, out: &mut [u8]) -> bool {
    use gcore::windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    let ok = ReadProcessMemory(proc_, at, out.as_mut_ptr() as *mut _, out.len(), None).is_ok();
    ok
}

/// Client rectangle of the icon's button inside explorer's toolbar.
unsafe fn remote_rect(ic: &TrayIcon) -> Option<RECT> {
    // A burst of mouse moves over one icon asks explorer only once per second.
    static mut LAST: (usize, u32, RECT, u32) = (0, 0, RECT { left: 0, top: 0, right: 0, bottom: 0 }, 0);
    let now = gcore::windows::Win32::System::SystemInformation::GetTickCount();
    let last = &mut *std::ptr::addr_of_mut!(LAST);
    if last.0 == ic.bar.0 as usize && last.1 == ic.cmd && now.wrapping_sub(last.3) < 1000 {
        return Some(last.2);
    }
    let (proc_, buf) = remote_for(ic.bar)?;
    let idx = ask(ic.bar, TB_COMMANDTOINDEX, ic.cmd as usize, 0)? as isize;
    if idx < 0 || ask(ic.bar, TB_GETITEMRECT, idx as usize, buf as isize)? == 0 {
        return None;
    }
    let mut b = [0u8; 16];
    if !read_remote(proc_, buf, &mut b) {
        drop_remote();
        return None;
    }
    let r = RECT { left: u32_at(&b, 0) as i32, top: u32_at(&b, 4) as i32, right: u32_at(&b, 8) as i32, bottom: u32_at(&b, 12) as i32 };
    if r.right <= r.left || r.bottom <= r.top {
        return None;
    }
    *last = (ic.bar.0 as usize, ic.cmd, r, now);
    Some(r)
}

unsafe fn forward_explorer(ic: &TrayIcon, msg: u32) {
    let Some(r) = remote_rect(ic) else { return };
    let (x, y) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    // MK_LBUTTON / MK_RBUTTON / MK_MBUTTON while the button is down.
    let keys = match msg {
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => 0x1,
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => 0x2,
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => 0x10,
        _ => 0usize,
    };
    let lp = ((x as u16 as u32) | ((y as u16 as u32) << 16)) as i32 as isize;
    let _ = PostMessageW(Some(ic.bar), msg, WPARAM(keys), LPARAM(lp));
}

/// The tooltip explorer holds for the icon (the toolbar button's text).
unsafe fn remote_text(ic: &TrayIcon) -> Option<String> {
    let (proc_, buf) = remote_for(ic.bar)?;
    // Icon tips are at most 128 characters, far below the remote buffer size.
    let n = ask(ic.bar, TB_GETBUTTONTEXTW, ic.cmd as usize, buf as isize)? as isize;
    if n <= 0 {
        return None;
    }
    let mut b = [0u8; 512];
    let bytes = (n as usize * 2).min(b.len());
    let out = b.get_mut(..bytes)?;
    if !read_remote(proc_, buf, out) {
        drop_remote();
        return None;
    }
    let wide: Vec<u16> = out.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(gcore::from_w(&wide))
}

/// Explorer's two notification toolbars: (toolbar, is the overflow panel).
unsafe fn explorer_bars() -> Vec<(HWND, bool)> {
    use gcore::windows::core::PCWSTR;
    use gcore::{pcw, w};
    let find = |parent: Option<HWND>, class: &str| -> Option<HWND> {
        let c = w(class);
        unsafe { FindWindowExW(parent, None, pcw(&c), PCWSTR::null()).ok().filter(|h| !h.is_invalid()) }
    };
    let mut bars = Vec::new();
    if let Some(tb) = find(None, "Shell_TrayWnd").and_then(|t| find(Some(t), "TrayNotifyWnd")).and_then(|t| find(Some(t), "SysPager")).and_then(|t| find(Some(t), "ToolbarWindow32")) {
        bars.push((tb, false));
    }
    if let Some(tb) = find(None, "NotifyIconOverflowWindow").and_then(|t| find(Some(t), "ToolbarWindow32")) {
        bars.push((tb, true));
    }
    bars
}

/// Read every icon out of explorer's notification toolbars. None on any failure (explorer
/// busy or restarting). `log` receives one line per toolbar and per button (diagnostics).
unsafe fn scan_explorer(mut log: Option<&mut String>, use_cache: bool) -> Option<Vec<Raw>> {
    use std::fmt::Write;
    // Per toolbar: (toolbar, button count, which buttons are known to be stale). Explorer can
    // carry hundreds of buttons of dead owners; while the count is unchanged they are not
    // read again, so a poll costs a few calls per LIVE icon only.
    static mut STALE: Vec<(usize, usize, Vec<bool>)> = Vec::new();
    let cache = &mut *std::ptr::addr_of_mut!(STALE);
    let rd = |b: &[u8; 32], off: usize| b.get(off..off + 8).and_then(|x| <[u8; 8]>::try_from(x).ok()).map(usize::from_le_bytes).unwrap_or(0);
    let mut raw: Vec<Raw> = Vec::new();
    for (tb, overflow) in explorer_bars() {
        let (proc_, remote) = remote_for(tb)?;
        let mut explorer = 0u32;
        GetWindowThreadProcessId(tb, Some(&mut explorer));
        let n = ask(tb, TB_BUTTONCOUNT, 0, 0)?;
        if let Some(l) = log.as_deref_mut() {
            let _ = writeln!(l, "toolbar {:?} overflow={} TB_BUTTONCOUNT={} explorer_pid={}", tb.0, overflow, n, explorer);
        }
        let n = n.min(4096);
        let slot = match cache.iter().position(|c| c.0 == tb.0 as usize) {
            Some(k) => k,
            None => {
                cache.push((tb.0 as usize, n, vec![false; n]));
                cache.len() - 1
            }
        };
        let Some(entry) = cache.get_mut(slot) else { return None };
        if !use_cache || entry.1 != n || entry.2.len() != n {
            *entry = (tb.0 as usize, n, vec![false; n]);
        }
        let stale = &mut entry.2;
        for i in 0..n {
            if stale.get(i).copied().unwrap_or(false) {
                continue;
            }
            let mut note = |why: &str, hwnd: usize, icon: usize, owner: u32| {
                if let Some(l) = log.as_deref_mut() {
                    let title = crate::ui::title_of(HWND(hwnd as *mut _));
                    let class = crate::ui::class_of(HWND(hwnd as *mut _));
                    let _ = writeln!(l, "  #{i}: {why} hwnd={hwnd:#x} class={class:?} title={title:?} hIcon={icon:#x} owner_pid={owner}");
                }
            };
            match ask(tb, TB_GETBUTTON, i, remote as isize) {
                None => return None,
                Some(0) => {
                    note("SKIP TB_GETBUTTON failed", 0, 0, 0);
                    continue;
                }
                Some(_) => {}
            }
            // TBBUTTON (x64): iBitmap, idCommand, fsState, fsStyle, pad[6], dwData, iString
            let mut btn = [0u8; 32];
            if !read_remote(proc_, remote, &mut btn) {
                drop_remote();
                return None;
            }
            let data = rd(&btn, 16);
            // TRAYDATA (x64): hwnd(8) uID(4) uCallbackMessage(4) reserved(8) hIcon(8)
            let mut td = [0u8; 32];
            if data == 0 || !read_remote(proc_, data as *const _, &mut td) {
                note("SKIP no TRAYDATA", 0, 0, 0);
                continue;
            }
            let (hwnd, icon) = (rd(&td, 0), rd(&td, 24));
            let mut owner = 0u32;
            GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut owner));
            if btn[8] & 0x08 != 0 {
                // TBSTATE_HIDDEN: explorer itself does not show it (e.g. NIS_HIDDEN icons,
                // system icons the user turned off).
                note("SKIP hidden by explorer (TBSTATE_HIDDEN)", hwnd, icon, owner);
                continue;
            }
            if owner == 0 {
                // The owner died without removing its icon. Explorer keeps such buttons until
                // the mouse passes over them (there can be hundreds); they are not real icons.
                note("SKIP owner window is gone (stale)", hwnd, icon, owner);
                if let Some(f) = stale.get_mut(i) {
                    *f = true;
                }
                continue;
            }
            if owner == explorer {
                // Explorer's own system icons (network, volume, power...) are left out: the
                // bar has its own network, volume and battery indicators, each exactly once.
                note("SKIP explorer-owned system icon", hwnd, icon, owner);
                continue;
            }
            if hwnd == 0 || icon == 0 {
                note("SKIP no window / no icon", hwnd, icon, owner);
                continue;
            }
            note("SHOW", hwnd, icon, owner);
            raw.push((hwnd, u32_at(&td, 8), u32_at(&td, 12), icon, overflow, tb.0 as usize, u32_at(&btn, 4)));
        }
    }
    Some(raw)
}

/// `gshell --tray-dump <file>`: what explorer's tray holds and what we would show of it.
pub unsafe fn dump_explorer(path: &str) {
    let mut log = String::new();
    let shown = scan_explorer(Some(&mut log), false);
    log.push_str(&match shown {
        Some(v) => format!("mirrored: {} on the bar, {} in the overflow panel\n", v.iter().filter(|r| !r.4).count(), v.iter().filter(|r| r.4).count()),
        None => "scan failed (explorer not reachable)\n".to_string(),
    });
    drop_remote();
    let _ = std::fs::write(path, log);
}

/// While explorer is still the shell it owns every tray icon. Mirror its notification
/// toolbars so our bar shows the same icons, split the same way (bar / overflow panel).
/// Returns true if the set changed. Any failure leaves the current icons untouched.
pub unsafe fn mirror_explorer(icons: &mut Vec<TrayIcon>) -> bool {
    // Every 20th poll (once a minute) re-reads everything, in case explorer reshuffled its
    // buttons without changing their number.
    static mut POLLS: u32 = 0;
    let polls = &mut *std::ptr::addr_of_mut!(POLLS);
    *polls = polls.wrapping_add(1);
    let Some(raw) = scan_explorer(None, *polls % 20 != 1) else { return false };
    let cache = &mut *std::ptr::addr_of_mut!(MIRROR_RAW);
    if *cache == raw {
        return false;
    }
    for ic in icons.drain(..) {
        if !ic.icon.is_invalid() {
            let _ = DestroyIcon(ic.icon);
        }
    }
    for &(hwnd, uid, callback, icon, overflow, bar, cmd) in &raw {
        let hwnd = HWND(hwnd as *mut _);
        let icon = CopyIcon(HICON(icon as *mut _)).unwrap_or_default();
        icons.push(TrayIcon {
            hwnd,
            uid,
            guid: [0; 16],
            callback,
            icon,
            tip: crate::ui::title_of(hwnd),
            version: 0,
            hidden: false,
            overflow,
            key: String::new(),
            bar: HWND(bar as *mut _),
            cmd,
            img: None,
        });
    }
    *cache = raw;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The balloon fields sit where the 32-bit-handle wire layout of NOTIFYICONDATAW puts them.
    #[test]
    fn balloon_fields() {
        let mut d = vec![0u8; 956];
        let put = |d: &mut Vec<u8>, off: usize, s: &str| {
            for (i, c) in s.encode_utf16().enumerate() {
                d[off + i * 2..off + i * 2 + 2].copy_from_slice(&c.to_le_bytes());
            }
        };
        put(&mut d, OFF_INFO, "body text");
        put(&mut d, OFF_INFOTITLE, "Title");
        d[OFF_INFOFLAGS..OFF_INFOFLAGS + 4].copy_from_slice(&0x14u32.to_le_bytes());
        d[OFF_BALLOONICON..OFF_BALLOONICON + 4].copy_from_slice(&0x1234u32.to_le_bytes());
        assert_eq!(wstr_at(&d, OFF_INFO, 256), "body text");
        assert_eq!(wstr_at(&d, OFF_INFOTITLE, 64), "Title");
        assert_eq!(u32_at(&d, OFF_INFOFLAGS) & 0xf, 4);
        assert_eq!(u32_at(&d, OFF_BALLOONICON), 0x1234);
        // Layout: tip ends where the state begins, info where the timeout begins, and so on.
        assert_eq!(OFF_TIP + 256, OFF_STATE);
        assert_eq!(OFF_INFO + 512, OFF_VERSION);
        assert_eq!(OFF_INFOTITLE + 128, OFF_INFOFLAGS);
        assert_eq!(OFF_GUID + 16, OFF_BALLOONICON);
        // A short (old) payload yields empty fields instead of reading past its end.
        assert_eq!(wstr_at(&d[..500], OFF_INFO, 256), "");
        assert_eq!(u32_at(&d[..500], OFF_BALLOONICON), 0);
    }
}
