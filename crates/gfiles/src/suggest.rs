//! Path autocomplete for the address box: a small themed popup listing the folders that match what is
//! being typed. (The system auto-suggest dropdown cannot be made dark.)
//!
//! Down / Up choose, Tab completes one level ("D:\go" -> "D:\gopher\"), Enter opens, Esc closes the list.
use super::*;

const ROWS: usize = 12;

impl App {
    pub unsafe fn sugg_create(&mut self) {
        self.sugg = gcore::create_window("GopherSuggest", "", WS_POPUP, WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, rect(0, 0, 10, 10), Some(self.hwnd));
        gcore::set_state(self.sugg, self as *mut App);
    }

    fn sugg_row_h(&self) -> i32 {
        self.s(24)
    }

    /// The text of the address box changed by typing: list the folders that complete it.
    pub unsafe fn sugg_update(&mut self) {
        if !self.addr_edit || self.sugg_mute || GetFocus() != self.addr {
            return;
        }
        let text = self.get_text(self.addr).replace('/', "\\");
        let text = text.trim_start().trim_matches('"');
        let mut items: Vec<String> = Vec::new();
        match text.rfind('\\') {
            // Plain UNC paths are left alone: asking a server that is not there can block for a long time.
            Some(i) if !text.starts_with("\\\\") && text.as_bytes().get(1) == Some(&b':') => {
                let (dir, prefix) = (&text[..=i], &text[i + 1..]);
                items = complete(dir, prefix, self.show_hidden, ROWS).into_iter().map(|n| join(dir, &n)).collect();
            }
            None if !text.is_empty() => {
                // No separator yet: drives, by letter or label.
                let t = text.to_lowercase();
                items = self.drives.iter().filter(|d| d.root.to_lowercase().starts_with(&t) || d.label.to_lowercase().starts_with(&t)).map(|d| d.root.clone()).collect();
            }
            _ => {}
        }
        // Nothing to offer when the only match is what is already typed.
        if items.len() == 1 && eq_ci(items[0].trim_end_matches('\\'), text.trim_end_matches('\\')) {
            items.clear();
        }
        self.sugg_items = items;
        self.sugg_sel = -1;
        self.sugg_show();
    }

    unsafe fn sugg_show(&mut self) {
        if self.sugg_items.is_empty() {
            self.sugg_hide();
            return;
        }
        let b = self.lay.addr;
        let mut pt = POINT { x: b.left, y: b.bottom };
        let _ = ClientToScreen(self.hwnd, &mut pt);
        let h = self.sugg_items.len() as i32 * self.sugg_row_h() + 2;
        // An owned popup stays above its owner by itself. Test runs keep the whole app at the bottom of the
        // z-order (nothing may pop up over what the user is doing).
        let after = if self.test { HWND_BOTTOM } else { HWND_TOP };
        let _ = SetWindowPos(self.sugg, Some(after), pt.x, pt.y - 1, b.right - b.left, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        if self.test {
            let _ = SetWindowPos(self.hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        let _ = InvalidateRect(Some(self.sugg), None, false);
    }

    pub unsafe fn sugg_hide(&mut self) {
        if !self.sugg.is_invalid() && IsWindowVisible(self.sugg).as_bool() {
            let _ = ShowWindow(self.sugg, SW_HIDE);
        }
        self.sugg_items.clear();
        self.sugg_sel = -1;
    }

    pub fn sugg_open(&self) -> bool {
        !self.sugg_items.is_empty()
    }

    /// Put a suggestion into the address box without re-triggering the list.
    unsafe fn sugg_put(&mut self, text: &str) {
        self.sugg_mute = true;
        self.set_text(self.addr, text);
        self.sugg_mute = false;
        let n = text.encode_utf16().count();
        sm(self.addr, EM_SETSEL, n, n as isize);
    }

    /// Keys of the address box while the list is open. True = consumed.
    pub unsafe fn sugg_key(&mut self, vk: VIRTUAL_KEY) -> bool {
        let n = self.sugg_items.len() as i32;
        if n == 0 {
            return false;
        }
        match vk {
            VK_DOWN | VK_UP => {
                let step = if vk == VK_DOWN { 1 } else { -1 };
                // -1 = nothing chosen (the typed text); arrows cycle through it.
                self.sugg_sel = (self.sugg_sel + 1 + step).rem_euclid(n + 1) - 1;
                if let Some(p) = self.sugg_items.get(self.sugg_sel.max(0) as usize).filter(|_| self.sugg_sel >= 0).cloned() {
                    self.sugg_put(&p);
                }
                let _ = InvalidateRect(Some(self.sugg), None, false);
                true
            }
            VK_TAB => {
                // Complete one level and keep typing.
                let i = self.sugg_sel.max(0) as usize;
                if let Some(p) = self.sugg_items.get(i).cloned() {
                    let p = if p.ends_with('\\') { p } else { format!("{p}\\") };
                    self.sugg_put(&p);
                    self.sugg_update();
                }
                true
            }
            VK_ESCAPE => {
                self.sugg_hide();
                true
            }
            _ => false,
        }
    }

    unsafe fn sugg_paint(&mut self) {
        let bp = theme::BufPaint::begin(self.sugg);
        let (dc, p) = (bp.dc, self.pal);
        let rc = gcore::client(self.sugg);
        gcore::fill(dc, &rc, p.field);
        theme::frame(dc, &rc, p.border);
        let old = SelectObject(dc, self.font.into());
        let rh = self.sugg_row_h();
        for (i, item) in self.sugg_items.iter().enumerate() {
            let r = rect(1, 1 + i as i32 * rh, rc.right - 1, 1 + (i as i32 + 1) * rh);
            if i as i32 == self.sugg_sel {
                gcore::fill(dc, &r, p.tile_sel);
            } else if i as i32 == self.sugg_hot {
                gcore::fill(dc, &r, p.tile_hot);
            }
            let x = r.left + self.s(7);
            if self.il_small != 0 {
                let n = GetSystemMetrics(SM_CXSMICON);
                let _ = ImageList_Draw(HIMAGELIST(self.il_small as _), self.folder_icon, dc, x, (r.top + r.bottom - n) / 2, ILD_TRANSPARENT);
            }
            let tx = x + GetSystemMetrics(SM_CXSMICON) + self.s(6);
            gcore::text(dc, item, &rect(tx, r.top, r.right - self.s(6), r.bottom - 1), p.text, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_PATH_ELLIPSIS);
        }
        SelectObject(dc, old);
    }

    unsafe fn sugg_msg(&mut self, hwnd: HWND, msg: u32, _wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let row = hi(lp.0) / self.sugg_row_h().max(1);
        match msg {
            WM_PAINT => self.sugg_paint(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_MOUSEACTIVATE => return Some(LRESULT(3)), // MA_NOACTIVATE: the address box keeps the focus
            WM_MOUSEMOVE => {
                if row != self.sugg_hot {
                    self.sugg_hot = row;
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut tme);
            }
            WM_MOUSELEAVE => {
                self.sugg_hot = -1;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            WM_LBUTTONUP => {
                if let Some(p) = self.sugg_items.get(row.max(0) as usize).cloned() {
                    self.sugg_hide();
                    if self.go(&p, true) {
                        let _ = SetFocus(Some(self.view_hwnd()));
                    }
                }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

pub unsafe extern "system" fn sugg_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(a) = gcore::state::<App>(hwnd) {
        if let Some(r) = a.sugg_msg(hwnd, msg, wp, lp) {
            return r;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
