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
    a.drop_track(keys, pt, effect);
    if let (Some(h), Some(d)) = (&a.drop_helper, &a.drag_data) {
        let _ = h.Drop(d, &POINT { x: pt.x, y: pt.y }, DROPEFFECT(*effect));
    }
    if a.drop_pin {
        if let Some(d) = a.drag_data.clone() {
            for p in shell::hdrop_paths(&d) {
                if attrs(&p).is_some_and(|x| x & A_DIR != 0) {
                    a.pin(&p);
                }
            }
        }
    } else if let Some(t) = a.drop_tgt.take() {
        let raw = t.as_raw();
        let v = *(raw as *const *const DropVtbl);
        let _ = ((*v).drop)(raw, data, keys, pt, effect);
        a.schedule_refresh();
    } else if !effect.is_null() {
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

impl App {
    /// Folder under the cursor: (path, tree item to highlight, list row to highlight, pin instead of copy).
    unsafe fn drop_hit(&self, pt: POINTL) -> (String, HTREEITEM, i32, bool) {
        let screen = POINT { x: pt.x, y: pt.y };
        let mut r = RECT::default();
        let none = (String::new(), HTREEITEM(0), -1, false);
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
