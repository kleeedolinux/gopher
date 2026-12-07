//! OLE drag and drop.
//!
//! Drag out: the shell's own data object for the selection + SHDoDragDrop (drag image, every format
//! other programs expect). Drop in: one IDropTarget on the main window that finds the folder under the
//! cursor (list row, list background, tree node) and forwards the drag to the shell's drop target of
//! that folder, so copy / move / shortcut, the right-drag menu and non-file formats all work as in
//! Explorer. Dropping on "Quick access" pins the folders instead.
use super::*;
use gcore::windows::core::{Interface, GUID, HRESULT};
use gcore::windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use gcore::windows::Win32::System::Ole::{RegisterDragDrop, RevokeDragDrop, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};

const S_OK: HRESULT = HRESULT(0);
const E_NOINTERFACE: HRESULT = HRESULT(0x8000_4002u32 as i32);
const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
const IID_IDROPTARGET: GUID = GUID::from_u128(0x00000122_0000_0000_c000_000000000046);

/// IDropTarget vtable (declared here: the `windows` feature that exposes its methods is not enabled).
#[repr(C)]
struct DropVtbl {
    qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    enter: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, POINTL, *mut u32) -> HRESULT,
    over: unsafe extern "system" fn(*mut c_void, u32, POINTL, *mut u32) -> HRESULT,
    leave: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    drop: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, POINTL, *mut u32) -> HRESULT,
}

/// Our drop target object. It lives as long as the process; reference counting is a no-op.
#[repr(C)]
struct DropObj {
    vtbl: *const DropVtbl,
    app: *mut App,
}

static VTBL: DropVtbl = DropVtbl { qi, add_ref: refcount, release: refcount, enter, over, leave, drop };

unsafe extern "system" fn qi(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() || iid.is_null() {
        return E_NOINTERFACE;
    }
    if *iid == IID_IUNKNOWN || *iid == IID_IDROPTARGET {
        *out = this;
        S_OK
    } else {
        *out = std::ptr::null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn refcount(_this: *mut c_void) -> u32 {
    1
}

unsafe fn app<'a>(this: *mut c_void) -> Option<&'a mut App> {
    (*(this as *mut DropObj)).app.as_mut()
}

unsafe extern "system" fn enter(this: *mut c_void, data: *mut c_void, keys: u32, pt: POINTL, effect: *mut u32) -> HRESULT {
    let Some(a) = app(this) else { return S_OK };
    a.drag_data = IDataObject::from_raw_borrowed(&data).cloned();
    a.drop_path.clear();
    a.drop_pin = false;
    a.drop_tgt = None;
    a.drop_track(keys, pt, effect);
    if a.drop_helper.is_none() {
        a.drop_helper = CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok();
    }
    if let (Some(h), Some(d)) = (&a.drop_helper, &a.drag_data) {
        let _ = h.DragEnter(a.hwnd, d, &POINT { x: pt.x, y: pt.y }, DROPEFFECT(*effect));
    }
    S_OK
}

unsafe extern "system" fn over(this: *mut c_void, keys: u32, pt: POINTL, effect: *mut u32) -> HRESULT {
    if let Some(a) = app(this) {
        a.drop_track(keys, pt, effect);
        if let Some(h) = &a.drop_helper {
            let _ = h.DragOver(&POINT { x: pt.x, y: pt.y }, DROPEFFECT(*effect));
        }
    }
    S_OK
}

unsafe extern "system" fn leave(this: *mut c_void) -> HRESULT {
    if let Some(a) = app(this) {
        if let Some(h) = &a.drop_helper {
            let _ = h.DragLeave();
        }
        a.drop_end();
    }
    S_OK
}

unsafe extern "system" fn drop(this: *mut c_void, data: *mut c_void, keys: u32, pt: POINTL, effect: *mut u32) -> HRESULT {
    let Some(a) = app(this) else { return S_OK };
    if effect.is_null() {
        a.drop_end();
        return S_OK;
    }
    let allowed = *effect;
    // The buttons are released by now. The shell target tells a left drag from a right drag (which gets
    // the "Copy here / Move here" menu) by the last key state it saw while dragging, so a last-moment
    // retarget passes that state on - never the key state of the drop itself.
    let mut chosen = allowed;
    a.drop_track(a.drop_keys, pt, &mut chosen);
    if let (Some(h), Some(d)) = (&a.drop_helper, &a.drag_data) {
        let _ = h.Drop(d, &POINT { x: pt.x, y: pt.y }, DROPEFFECT(chosen));
    }
    if a.drop_pin {
        *effect = 0;
        if let Some(d) = a.drag_data.clone() {
            for p in shell::hdrop_paths(&d) {
                if attrs(&p).is_some_and(|x| x & A_DIR != 0) {
                    a.pin(&p);
                    *effect = DROPEFFECT_LINK.0 & allowed;
                }
            }
        }
    } else if let Some(t) = a.drop_tgt.take() {
        let raw = t.as_raw();
        let v = *(raw as *const *const DropVtbl);
        let _ = ((*v).drop)(raw, data, keys, pt, effect);
        a.schedule_refresh();
    } else {
        *effect = 0;
    }
    a.drop_end();
    S_OK
}

pub unsafe fn register(a: &mut App) {
    let obj = Box::into_raw(Box::new(DropObj { vtbl: &VTBL, app: a as *mut App }));
    let target = IDropTarget::from_raw(obj as *mut c_void);
    let _ = RegisterDragDrop(a.hwnd, &target);
    std::mem::forget(target);
}

pub unsafe fn revoke(hwnd: HWND) {
    let _ = RevokeDragDrop(hwnd);
}

/// Start dragging `paths` out of the window (to another folder here, or to any other program).
pub unsafe fn drag_out(a: &mut App, paths: Vec<String>) {
    if paths.is_empty() || paths.len() > 20000 {
        return;
    }
    let Some(data) = shell::data_object(a.hwnd, &paths) else { return };
    a.dragging = true;
    let _ = SHDoDragDrop(Some(a.hwnd), &data, None::<&gcore::windows::Win32::System::Ole::IDropSource>, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK);
    a.dragging = false;
    a.drop_end();
    a.schedule_refresh();
}

/// Test hook (`--do dnd:<source path>|<row name or @quick>|<key state>`): run a whole drag - enter, over,
/// drop - through the IDropTarget entry points above, exactly as OLE calls them, and return the effect.
pub unsafe fn self_test(a: &mut App, src: &str, row: &str, keys: u32) -> u32 {
    let Some(data) = shell::data_object(a.hwnd, &[src.to_string()]) else { return 99 };
    let mut pt;
    if row == "@quick" {
        let mut r = RECT::default();
        sm(a.tree, TVM_ENSUREVISIBLE, 0, a.t_quick.0);
        *(&mut r as *mut RECT as *mut isize) = a.t_quick.0;
        sm(a.tree, TVM_GETITEMRECT, 1, &mut r as *mut _ as isize);
        pt = POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
        let _ = ClientToScreen(a.tree, &mut pt);
    } else if let Some(vi) = a.find_name(row) {
        let mut r = RECT { left: 2, ..Default::default() }; // LVIR_LABEL
        sm(a.list, LVM_GETITEMRECT, vi, &mut r as *mut _ as isize);
        pt = POINT { x: r.left + 4, y: (r.top + r.bottom) / 2 };
        let _ = ClientToScreen(a.list, &mut pt);
    } else {
        // No such row: the empty area at the bottom of the list.
        let rc = gcore::client(a.list);
        pt = POINT { x: rc.right / 2, y: rc.bottom - 6 };
        let _ = ClientToScreen(a.list, &mut pt);
    }
    let obj = DropObj { vtbl: &VTBL, app: a as *mut App };
    let this = &obj as *const DropObj as *mut c_void;
    let p = POINTL { x: pt.x, y: pt.y };
    let files = shell::hdrop_paths(&data).len() as u32;
    let mut e1 = 7u32;
    // While dragging, the left button is down (MK_LBUTTON); at the drop it has been released.
    let _ = enter(this, data.as_raw(), keys | 1, p, &mut e1);
    let hit = !a.drop_path.is_empty() || a.drop_pin;
    let mut e2 = 7u32;
    let _ = over(this, keys | 1, p, &mut e2);
    let mut e3 = 7u32;
    let _ = drop(this, data.as_raw(), keys, p, &mut e3);
    // files | target found | effects of enter, over, drop
    files * 10000 + (hit as u32) * 1000 + e1 * 100 + e2 * 10 + e3
}

impl App {
    /// Folder under the cursor: (path, tree item to highlight, list row to highlight, pin instead of copy).
    unsafe fn drop_hit(&self, pt: POINTL) -> (String, HTREEITEM, i32, bool) {
        let screen = POINT { x: pt.x, y: pt.y };
        let mut r = RECT::default();
        let none = (String::new(), HTREEITEM(0), -1, false);
        let mut c = screen;
        let _ = ScreenToClient(self.hwnd, &mut c);
        if gcore::pt_in(&self.lay.tabs, c.x, c.y) {
            return none;
        }
        let _ = GetWindowRect(self.tree, &mut r);
        if gcore::pt_in(&r, pt.x, pt.y) {
            let (item, path, pin) = self.tree_drop_at(screen);
            return (path, item, -1, pin);
        }
        let _ = GetWindowRect(self.list, &mut r);
        if IsWindowVisible(self.list).as_bool() && gcore::pt_in(&r, pt.x, pt.y) {
            let mut c = screen;
            let _ = ScreenToClient(self.list, &mut c);
            let mut ht = LVHITTESTINFO { pt: c, ..Default::default() };
            let vi = sm(self.list, LVM_HITTEST, 0, &mut ht as *mut _ as isize);
            if vi >= 0 && self.t.view.get(vi as usize).and_then(|&ei| self.t.entries.get(ei as usize)).is_some_and(|e| e.is_dir()) {
                return (self.vpath(vi as usize), HTREEITEM(0), vi as i32, false);
            }
            // Empty area: into the folder shown - unless that is where the drag started.
            if self.can_write() && !self.dragging {
                return (self.t.path.clone(), HTREEITEM(0), -1, false);
            }
            return none;
        }
        if IsWindowVisible(self.home).as_bool() {
            let _ = GetWindowRect(self.home, &mut r);
            if gcore::pt_in(&r, pt.x, pt.y) {
                let mut c = screen;
                let _ = ScreenToClient(self.home, &mut c);
                if let Some(t) = self.home_hit(c.x, c.y).and_then(|i| self.tiles.get(i)) {
                    return (t.path.clone(), HTREEITEM(0), -1, false);
                }
            }
        }
        none
    }

    /// DragEnter / DragOver: retarget when the folder under the cursor changes, then ask the shell target.
    unsafe fn drop_track(&mut self, keys: u32, pt: POINTL, effect: *mut u32) {
        if effect.is_null() {
            return;
        }
        let allowed = *effect;
        self.drop_keys = keys;
        self.drop_tab_hover(pt);
        let (path, item, vi, pin) = self.drop_hit(pt);
        let data_raw = self.drag_data.as_ref().map(|d| d.as_raw()).unwrap_or(std::ptr::null_mut());
        if path != self.drop_path || pin != self.drop_pin {
            self.drop_leave_target();
            self.drop_path = path.clone();
            self.drop_pin = pin;
            self.tree_hilite(item);
            self.set_drop_row(vi);
            if !path.is_empty() && !data_raw.is_null() {
                if let Some(t) = shell::drop_target(self.hwnd, &path) {
                    let raw = t.as_raw();
                    let v = *(raw as *const *const DropVtbl);
                    let mut e = allowed;
                    if ((*v).enter)(raw, data_raw, keys, pt, &mut e).is_ok() {
                        self.drop_tgt = Some(t);
                        *effect = e;
                        return;
                    }
                }
            }
        } else if let Some(t) = &self.drop_tgt {
            let raw = t.as_raw();
            let v = *(raw as *const *const DropVtbl);
            let mut e = allowed;
            let _ = ((*v).over)(raw, keys, pt, &mut e);
            *effect = e;
            return;
        }
        *effect = if self.drop_pin && self.drag_data.as_ref().is_some_and(|d| !shell::hdrop_paths(d).is_empty()) { DROPEFFECT_LINK.0 & allowed } else { 0 };
    }

    /// Holding the drag over another tab for a moment switches to it, so files can be dropped there.
    unsafe fn drop_tab_hover(&mut self, pt: POINTL) {
        let mut c = POINT { x: pt.x, y: pt.y };
        let _ = ScreenToClient(self.hwnd, &mut c);
        let over = match self.tab_at(c.x, c.y) {
            Some(i) if i != self.cur => i as i32,
            _ => -1,
        };
        let now = GetTickCount();
        if over != self.drop_tab.0 {
            self.drop_tab = (over, now);
        } else if over >= 0 && now.wrapping_sub(self.drop_tab.1) > 650 {
            self.drop_tab = (-1, now);
            self.drop_leave_target();
            self.drop_path.clear();
            self.tab_switch(over as usize);
            let _ = UpdateWindow(self.hwnd);
        }
    }

    unsafe fn drop_leave_target(&mut self) {
        if let Some(t) = self.drop_tgt.take() {
            let raw = t.as_raw();
            let v = *(raw as *const *const DropVtbl);
            let _ = ((*v).leave)(raw);
        }
    }

    unsafe fn set_drop_row(&mut self, vi: i32) {
        if vi != self.drop_vi {
            let old = self.drop_vi;
            self.drop_vi = vi;
            for i in [old, vi] {
                if i >= 0 {
                    sm(self.list, LVM_REDRAWITEMS, i as usize, i as isize);
                }
            }
        }
    }

    /// The drag left the window or finished: drop every highlight and reference.
    pub unsafe fn drop_end(&mut self) {
        self.drop_leave_target();
        self.drag_data = None;
        self.drop_path.clear();
        self.drop_pin = false;
        self.tree_hilite(HTREEITEM(0));
        self.set_drop_row(-1);
    }
}
