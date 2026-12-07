//! Shell integration that works without explorer.exe: IContextMenu, properties, .lnk targets, open.
use std::cell::RefCell;
use std::ffi::c_void;

use gcore::windows::core::{Interface, PCSTR, PCWSTR, PSTR};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::System::Com::*;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
use gcore::windows::Win32::UI::Shell::Common::ITEMIDLIST;
use gcore::windows::Win32::UI::Shell::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{from_w, pcw, w};

thread_local! {
    /// Context menu currently tracked; owner-drawn / lazily filled submenus need its HandleMenuMsg.
    static CM2: RefCell<Option<IContextMenu2>> = const { RefCell::new(None) };
}

/// Forward WM_INITMENUPOPUP / WM_DRAWITEM / WM_MEASUREITEM to the active shell menu. True if forwarded.
pub unsafe fn menu_msg(msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
    let cm = CM2.with(|c| c.borrow().clone());
    match cm {
        Some(c) => {
            let _ = c.HandleMenuMsg(msg, wp, lp);
            true
        }
        None => false,
    }
}

/// IContextMenu for a set of items that share one parent folder.
unsafe fn menu_for(hwnd: HWND, paths: &[String]) -> Option<IContextMenu> {
    let mut abs: Vec<*mut ITEMIDLIST> = Vec::new();
    for p in paths {
        let wp = w(p);
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        if SHParseDisplayName(pcw(&wp), None, &mut pidl, 0, None).is_ok() && !pidl.is_null() {
            abs.push(pidl);
        }
    }
    let mut out = None;
    if let Some(&first) = abs.first() {
        if let Ok(folder) = SHBindToParent::<IShellFolder>(first, None) {
            let kids: Vec<*const ITEMIDLIST> = abs.iter().map(|&p| ILFindLastID(p) as *const ITEMIDLIST).collect();
            out = folder.GetUIObjectOf::<IContextMenu>(hwnd, &kids, None).ok();
        }
    }
    for p in abs {
        CoTaskMemFree(Some(p as *const c_void));
    }
    out
}

pub const MENU_NONE: u32 = 0;
pub const MENU_RENAME: u32 = 1;
pub const MENU_DONE: u32 = 2;

/// Show the real shell context menu for `paths` at screen (x, y) and run the chosen command.
pub unsafe fn popup(hwnd: HWND, paths: &[String], x: i32, y: i32, dir: &str) -> u32 {
    let Some(cm) = menu_for(hwnd, paths) else { return MENU_NONE };
    let Ok(menu) = CreatePopupMenu() else { return MENU_NONE };
    let mut flags = CMF_NORMAL | CMF_CANRENAME;
    if GetKeyState(VK_SHIFT.0 as i32) < 0 {
        flags |= CMF_EXTENDEDVERBS;
    }
    let mut res = MENU_NONE;
    if cm.QueryContextMenu(menu, 0, 1, 0x7fff, flags).is_ok() {
        CM2.with(|c| *c.borrow_mut() = cm.cast::<IContextMenu2>().ok());
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, Some(0), hwnd, None).0 as u32;
        CM2.with(|c| *c.borrow_mut() = None);
        if cmd > 0 {
            let id = (cmd - 1) as usize;
            let mut vb = [0u16; 64];
            let _ = cm.GetCommandString(id, GCS_VERBW, None, PSTR(vb.as_mut_ptr() as *mut u8), 63);
            if from_w(&vb).eq_ignore_ascii_case("rename") {
                res = MENU_RENAME;
            } else {
                let d = w(dir);
                let ci = CMINVOKECOMMANDINFOEX {
                    cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                    fMask: 0x4000 | 0x2000_0000, // CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE
                    hwnd,
                    lpVerb: PCSTR(id as *const u8),
                    lpVerbW: PCWSTR(id as *const u16),
                    lpDirectoryW: pcw(&d),
                    nShow: SW_SHOWNORMAL.0,
                    ptInvoke: POINT { x, y },
                    ..Default::default()
                };
                let _ = cm.InvokeCommand(&ci as *const _ as *const CMINVOKECOMMANDINFO);
                res = MENU_DONE;
            }
        }
    }
    let _ = DestroyMenu(menu);
    res
}

/// Invoke a canonical verb (e.g. "properties") on several items at once.
pub unsafe fn invoke_verb(hwnd: HWND, paths: &[String], verb: &str) {
    let Some(cm) = menu_for(hwnd, paths) else { return };
    let Ok(menu) = CreatePopupMenu() else { return };
    if cm.QueryContextMenu(menu, 0, 1, 0x7fff, CMF_NORMAL).is_ok() {
        let v: Vec<u8> = verb.bytes().chain(std::iter::once(0)).collect();
        let ci = CMINVOKECOMMANDINFO {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
            hwnd,
            lpVerb: PCSTR(v.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = cm.InvokeCommand(&ci);
    }
    let _ = DestroyMenu(menu);
}

/// Property sheet for one path.
pub unsafe fn properties(hwnd: HWND, path: &str) {
    let (v, f) = (w("properties"), w(path));
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        hwnd,
        lpVerb: pcw(&v),
        lpFile: pcw(&f),
        nShow: SW_SHOW.0,
        ..Default::default()
    };
    let _ = ShellExecuteExW(&mut sei);
}

/// Target path of a .lnk shortcut.
pub unsafe fn lnk_target(path: &str) -> Option<String> {
    let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
    let pf: IPersistFile = sl.cast().ok()?;
    let wp = w(path);
    pf.Load(pcw(&wp), STGM_READ).ok()?;
    let mut buf = [0u16; 520];
    sl.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
    let s = from_w(&buf);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Open a file with its association; falls back to the "Open with" dialog when there is none.
pub unsafe fn open(hwnd: HWND, path: &str, dir: &str) {
    let (f, d) = (w(path), w(dir));
    let r = ShellExecuteW(Some(hwnd), PCWSTR::null(), pcw(&f), PCWSTR::null(), pcw(&d), SW_SHOWNORMAL).0 as isize;
    if r == 31 {
        // SE_ERR_NOASSOC
        let v = w("openas");
        ShellExecuteW(Some(hwnd), pcw(&v), pcw(&f), PCWSTR::null(), pcw(&d), SW_SHOWNORMAL);
    }
}
