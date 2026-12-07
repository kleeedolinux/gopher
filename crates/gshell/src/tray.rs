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
const OFF_VERSION: usize = 800;
const OFF_GUID: usize = 936;

fn u32_at(d: &[u8], off: usize) -> u32 {
    d.get(off..off + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).unwrap_or(0)
}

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
    let d = &all[8..];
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
                    icons.push(TrayIcon { hwnd, uid, guid, callback: 0, icon: HICON::default(), tip: String::new(), version: 0, hidden: false });
                    icons.len() - 1
                }
            };
            let ic = &mut icons[idx];
            if flags & NIF_MESSAGE != 0 {
                ic.callback = u32_at(d, OFF_CALLBACK);
            }
            if flags & NIF_ICON != 0 {
                if !ic.icon.is_invalid() {
                    let _ = DestroyIcon(ic.icon);
                }
                let src = HICON(u32_at(d, OFF_ICON) as usize as *mut _);
                ic.icon = CopyIcon(src).unwrap_or_default();
            }
            if flags & NIF_TIP != 0 {
                if let Some(t) = d.get(OFF_TIP..OFF_TIP + 256) {
                    let wide: Vec<u16> = t.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    ic.tip = gcore::from_w(&wide);
                }
            }
            if flags & NIF_STATE != 0 && u32_at(d, OFF_STATEMASK) & NIS_HIDDEN != 0 {
                ic.hidden = u32_at(d, OFF_STATE) & NIS_HIDDEN != 0;
            }
            (1, true)
        }
        NIM_DELETE => match pos {
            Some(i) => {
                let ic = icons.remove(i);
                if !ic.icon.is_invalid() {
                    let _ = DestroyIcon(ic.icon);
                }
                (1, true)
            }
            None => (0, false),
        },
        NIM_SETVERSION => match pos {
            Some(i) => {
                icons[i].version = u32_at(d, OFF_VERSION);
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

/// Forward a mouse event on an icon to its owner, in the format its version expects.
pub unsafe fn forward(ic: &TrayIcon, msg: u32, sx: i32, sy: i32) {
    if ic.callback == 0 {
        return;
    }
    let _ = AllowSetForegroundWindow(u32::MAX);
    let send = |m: u32| {
        let (wp, lp) = if ic.version >= 4 {
            (((sx as u16 as usize) | ((sy as u16 as usize) << 16)), ((m & 0xffff) | (ic.uid << 16)) as isize)
        } else {
            (ic.uid as usize, m as isize)
        };
        let _ = PostMessageW(Some(ic.hwnd), ic.callback, WPARAM(wp), LPARAM(lp));
    };
    send(msg);
    if ic.version >= 4 {
        match msg {
            WM_LBUTTONUP => send(0x400), // NIN_SELECT
            WM_RBUTTONUP => send(WM_CONTEXTMENU),
            _ => {}
        }
    }
}

// ---------- test mode: mirror explorer's tray ----------

static mut MIRROR_RAW: Vec<(usize, u32, u32, usize)> = Vec::new();

/// While explorer is still the shell it owns every tray icon. Read them out of its
/// notification toolbars so our bar shows the same icons. Returns true if the set changed.
pub unsafe fn mirror_explorer(icons: &mut Vec<TrayIcon>) -> bool {
    use gcore::windows::core::PCWSTR;
    use gcore::windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use gcore::windows::Win32::System::Memory::*;
    use gcore::windows::Win32::System::Threading::*;
    use gcore::{pcw, w};
    const TB_BUTTONCOUNT: u32 = 0x418;
    const TB_GETBUTTON: u32 = 0x417;

    let find = |parent: Option<HWND>, class: &str| -> Option<HWND> {
        let c = w(class);
        FindWindowExW(parent, None, pcw(&c), PCWSTR::null()).ok().filter(|h| !h.is_invalid())
    };
    let mut bars = Vec::new();
    if let Some(tb) = find(None, "Shell_TrayWnd").and_then(|t| find(Some(t), "TrayNotifyWnd")).and_then(|t| find(Some(t), "SysPager")).and_then(|t| find(Some(t), "ToolbarWindow32")) {
        bars.push(tb);
    }
    if let Some(tb) = find(None, "NotifyIconOverflowWindow").and_then(|t| find(Some(t), "ToolbarWindow32")) {
        bars.push(tb);
    }
    let mut raw: Vec<(usize, u32, u32, usize)> = Vec::new();
    for tb in bars {
        let mut pid = 0u32;
        GetWindowThreadProcessId(tb, Some(&mut pid));
        let Ok(proc_) = OpenProcess(PROCESS_VM_OPERATION | PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, false, pid) else { continue };
        let remote = VirtualAllocEx(proc_, None, 64, MEM_COMMIT, PAGE_READWRITE);
        if !remote.is_null() {
            let n = SendMessageW(tb, TB_BUTTONCOUNT, None, None).0;
            for i in 0..n.clamp(0, 128) {
                if SendMessageW(tb, TB_GETBUTTON, Some(WPARAM(i as usize)), Some(LPARAM(remote as isize))).0 == 0 {
                    continue;
                }
                // TBBUTTON (x64): iBitmap, idCommand, fsState, fsStyle, pad[6], dwData, iString
                let mut btn = [0u8; 32];
                if ReadProcessMemory(proc_, remote, btn.as_mut_ptr() as *mut _, 32, None).is_err() {
                    continue;
                }
                let hidden = btn[8] & 0x08 != 0;
                let data = usize::from_le_bytes(btn[16..24].try_into().unwrap_or([0; 8]));
                // TRAYDATA (x64): hwnd(8) uID(4) uCallbackMessage(4) reserved(8) hIcon(8)
                let mut td = [0u8; 32];
                if hidden || data == 0 || ReadProcessMemory(proc_, data as *const _, td.as_mut_ptr() as *mut _, 32, None).is_err() {
                    continue;
                }
                let hwnd = usize::from_le_bytes(td[0..8].try_into().unwrap_or([0; 8]));
                let icon = usize::from_le_bytes(td[24..32].try_into().unwrap_or([0; 8]));
                if hwnd != 0 && icon != 0 {
                    raw.push((hwnd, u32_at(&td, 8), u32_at(&td, 12), icon));
                }
            }
            let _ = VirtualFreeEx(proc_, remote, 0, MEM_RELEASE);
        }
        let _ = CloseHandle(proc_);
    }
    let cache = &mut *std::ptr::addr_of_mut!(MIRROR_RAW);
    if *cache == raw {
        return false;
    }
    for ic in icons.drain(..) {
        if !ic.icon.is_invalid() {
            let _ = DestroyIcon(ic.icon);
        }
    }
    for &(hwnd, uid, callback, icon) in &raw {
        let hwnd = HWND(hwnd as *mut _);
        let icon = CopyIcon(HICON(icon as *mut _)).unwrap_or_default();
        icons.push(TrayIcon { hwnd, uid, guid: [0; 16], callback, icon, tip: crate::ui::title_of(hwnd), version: 0, hidden: false });
    }
    *cache = raw;
    true
}
