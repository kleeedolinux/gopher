//! Shell integration that works without explorer.exe: IContextMenu, properties, .lnk targets, open,
//! localized display names, icons, data objects and drop targets.
use std::cell::RefCell;
use std::ffi::c_void;

use gcore::windows::core::{Interface, GUID, PCSTR, PCWSTR, PSTR};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_FLAGS_AND_ATTRIBUTES};
use gcore::windows::Win32::System::Com::*;
use gcore::windows::Win32::System::Ole::{IDropTarget, ReleaseStgMedium};
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
use gcore::windows::Win32::UI::Shell::Common::ITEMIDLIST;
use gcore::windows::Win32::UI::Shell::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{from_pw, from_w, pcw, w};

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

/// A shell UI object (IContextMenu, IDataObject, IDropTarget...) for a set of items that share one parent folder.
unsafe fn ui_object<T: Interface>(hwnd: HWND, paths: &[String]) -> Option<T> {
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
            out = folder.GetUIObjectOf::<T>(hwnd, &kids, None).ok();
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
/// "Open" was chosen and the caller asked to handle it (`replaced` contains "open").
pub const MENU_OPEN: u32 = 3;
/// First id of the caller's own items in `popup` (`extras`).
pub const MENU_EXTRA: u32 = 0x7000;

/// Show the real shell context menu for `paths` at screen (x, y) and run the chosen command.
/// `extras` are our own items (id >= MENU_EXTRA), inserted below the default verb; a chosen one is returned.
/// `replaced` are the shell verbs those extras stand in for (e.g. "edit"): the shell's own items are dropped;
/// "open" stays in the menu but comes back as MENU_OPEN instead of being run by the shell.
pub unsafe fn popup(hwnd: HWND, paths: &[String], x: i32, y: i32, dir: &str, extras: &[(u32, String)], replaced: &[&str]) -> u32 {
    let Some(cm) = ui_object::<IContextMenu>(hwnd, paths) else { return MENU_NONE };
    let Ok(menu) = CreatePopupMenu() else { return MENU_NONE };
    let mut flags = CMF_NORMAL | CMF_CANRENAME;
    if GetKeyState(VK_SHIFT.0 as i32) < 0 {
        flags |= CMF_EXTENDEDVERBS;
    }
    let mut res = MENU_NONE;
    if cm.QueryContextMenu(menu, 0, 1, MENU_EXTRA - 1, flags).is_ok() {
        // Explorer's own "Pin to Quick access" would pin in Explorer, not here: ours replaces it.
        let mut i = GetMenuItemCount(Some(menu)) - 1;
        while i >= 0 {
            let id = GetMenuItemID(menu, i);
            if id >= 1 && id < MENU_EXTRA {
                let mut vb = [0u16; 64];
                let _ = cm.GetCommandString((id - 1) as usize, GCS_VERBW, None, PSTR(vb.as_mut_ptr() as *mut u8), 63);
                let verb = from_w(&vb).to_ascii_lowercase();
                if verb == "pintohome" || verb == "unpinfromhome" || (verb != "open" && replaced.contains(&verb.as_str())) {
                    let _ = DeleteMenu(menu, i as u32, MF_BYPOSITION);
                }
            }
            i -= 1;
        }
        for (k, (id, text)) in extras.iter().enumerate() {
            let t = w(text);
            let _ = InsertMenuW(menu, 1 + k as u32, MF_BYPOSITION | MF_STRING, *id as usize, pcw(&t));
        }
        CM2.with(|c| *c.borrow_mut() = cm.cast::<IContextMenu2>().ok());
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, Some(0), hwnd, None).0 as u32;
        CM2.with(|c| *c.borrow_mut() = None);
        if cmd >= MENU_EXTRA {
            res = cmd;
        } else if cmd > 0 {
            let id = (cmd - 1) as usize;
            let mut vb = [0u16; 64];
            let _ = cm.GetCommandString(id, GCS_VERBW, None, PSTR(vb.as_mut_ptr() as *mut u8), 63);
            if from_w(&vb).eq_ignore_ascii_case("rename") {
                res = MENU_RENAME;
            } else if from_w(&vb).eq_ignore_ascii_case("open") && replaced.contains(&"open") {
                res = MENU_OPEN; // the caller opens it its own way (Gopher resolver)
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
    let Some(cm) = ui_object::<IContextMenu>(hwnd, paths) else { return };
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

// ---------- names and icons ----------

const FI_SIZE: u32 = std::mem::size_of::<SHFILEINFOW>() as u32;

/// Localized display name ("Documentos", "Volume (D:)") and small system icon index of a real path.
pub unsafe fn name_icon(path: &str) -> (String, i32) {
    let p = w(path);
    let mut fi = SHFILEINFOW::default();
    let ok = SHGetFileInfoW(pcw(&p), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut fi), FI_SIZE, SHGFI_DISPLAYNAME | SHGFI_SYSICONINDEX | SHGFI_SMALLICON);
    if ok == 0 {
        return (String::new(), -1);
    }
    (from_w(&fi.szDisplayName), fi.iIcon)
}

/// Small system icon index of `path`. `real` = look at the item itself (custom folder icons, .exe icons);
/// otherwise only its kind (folder) is used and the disk is not touched.
pub unsafe fn icon_index(path: &str, real: bool) -> i32 {
    let p = w(path);
    let mut fi = SHFILEINFOW::default();
    let mut flags = SHGFI_SYSICONINDEX | SHGFI_SMALLICON;
    if !real {
        flags |= SHGFI_USEFILEATTRIBUTES;
    }
    if SHGetFileInfoW(pcw(&p), FILE_ATTRIBUTE_DIRECTORY, Some(&mut fi), FI_SIZE, flags) == 0 {
        return -1;
    }
    fi.iIcon
}

/// Display name and small icon of a virtual folder given by its parsing name
/// ("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}" = This PC).
pub unsafe fn virtual_folder(parsing: &str) -> (String, i32) {
    let wp = w(parsing);
    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
    if SHParseDisplayName(pcw(&wp), None, &mut pidl, 0, None).is_err() || pidl.is_null() {
        return (String::new(), -1);
    }
    let mut fi = SHFILEINFOW::default();
    let ok = SHGetFileInfoW(PCWSTR(pidl as *const u16), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut fi), FI_SIZE, SHGFI_PIDL | SHGFI_DISPLAYNAME | SHGFI_SYSICONINDEX | SHGFI_SMALLICON);
    CoTaskMemFree(Some(pidl as *const c_void));
    if ok == 0 {
        return (String::new(), -1);
    }
    (from_w(&fi.szDisplayName), fi.iIcon)
}

/// File-system path of a known folder ("" when it does not exist).
pub unsafe fn known_folder(id: &GUID) -> String {
    match SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) {
        Ok(p) => {
            let s = from_pw(p.0);
            CoTaskMemFree(Some(p.0 as *const c_void));
            s
        }
        Err(_) => String::new(),
    }
}

// ---------- drag and drop ----------

/// The shell's data object for `paths` (CF_HDROP, Shell IDList Array, ...): what Explorer itself drags.
pub unsafe fn data_object(hwnd: HWND, paths: &[String]) -> Option<IDataObject> {
    ui_object::<IDataObject>(hwnd, paths)
}

/// The shell's drop target of a folder: handles every format and shows the usual copy / move UI.
pub unsafe fn drop_target(hwnd: HWND, folder: &str) -> Option<IDropTarget> {
    ui_object::<IDropTarget>(hwnd, &[folder.to_string()])
}

/// File paths carried by a data object (CF_HDROP), if any.
pub unsafe fn hdrop_paths(data: &IDataObject) -> Vec<String> {
    let mut out = Vec::new();
    let fmt = FORMATETC { cfFormat: 15, ptd: std::ptr::null_mut(), dwAspect: 1, lindex: -1, tymed: 1 };
    let Ok(mut med) = data.GetData(&fmt) else { return out };
    let hd = HDROP(med.u.hGlobal.0);
    let n = DragQueryFileW(hd, u32::MAX, None);
    for i in 0..n {
        let len = DragQueryFileW(hd, i, None) as usize;
        let mut b = vec![0u16; len + 1];
        DragQueryFileW(hd, i, Some(&mut b));
        let s = from_w(&b);
        if !s.is_empty() {
            out.push(s);
        }
    }
    ReleaseStgMedium(&mut med);
    out
}
