//! "This PC" view: known folders and drives as tiles (icon, name, capacity bar, free space),
//! shown instead of the file list for the virtual root.
use super::*;

/// One tile. `used` is the fill of the capacity bar in 1/1000, -1 = no bar (folders, drives without media).
pub struct Tile {
    pub path: String,
    pub name: String,
    pub sub: String,
    pub icon: i32,
    pub used: i32,
    pub group: u8,
    pub r: RECT,
}

const GROUPS: [&str; 2] = ["Folders", "Devices and drives"];

impl App {
    pub unsafe fn home_create(&mut self) {
        self.home = self.child("GopherHome", "", WS_TABSTOP.0 | WS_VSCROLL.0, WINDOW_EX_STYLE(0), ID_HOME);
        gcore::set_state(self.home, self as *mut App);
    }

    /// Rebuild the tiles from the known folders and drives (filtered by the search box).
    pub unsafe fn home_build(&mut self) {
        let f = self.t.query.trim().to_lowercase();
        let keep = |name: &str| f.is_empty() || name.to_lowercase().contains(&f);
        let mut v = Vec::new();
        for (p, name, icon) in &self.known {
            if keep(name) {
                v.push(Tile { path: p.clone(), name: name.clone(), sub: String::new(), icon: *icon, used: -1, group: 0, r: RECT::default() });
            }
        }
        for d in &self.drives {
            if keep(&d.label) {
                let (sub, used) = if d.total > 0 {
                    (i18n::tr2("{} free of {}", &fmt_bytes(d.free), &fmt_bytes(d.total)), ((d.total - d.free.min(d.total)) as f64 / d.total as f64 * 1000.0) as i32)
                } else {
                    (String::new(), -1)
                };
                v.push(Tile { path: d.root.clone(), name: d.label.clone(), sub, icon: d.icon, used, group: 1, r: RECT::default() });
            }
        }
        let sel = self.tiles.get(self.home_sel.max(0) as usize).filter(|_| self.home_sel >= 0).map(|t| t.path.clone());
        self.tiles = v;
        self.home_sel = sel.and_then(|p| self.tiles.iter().position(|t| t.path == p)).map(|i| i as i32).unwrap_or(-1);
        self.home_hot = -1;
        self.home_layout();
        let _ = InvalidateRect(Some(self.home), None, false);
    }

    fn tile_h(&self, group: u8) -> i32 {
        self.s(if group == 0 { 60 } else { 76 })
    }

    /// Flow the tiles into columns; positions are in content coordinates (before scrolling).
    pub unsafe fn home_layout(&mut self) {
        let cw = gcore::client(self.home).right;
        let (pad, tw, gap) = (self.s(22), self.s(252), self.s(6));
        let cols = ((cw - 2 * pad + gap) / (tw + gap)).max(1);
        let mut y = self.s(8);
        for g in 0..2u8 {
            let idx: Vec<usize> = (0..self.tiles.len()).filter(|&i| self.tiles[i].group == g).collect();
            if idx.is_empty() {
                continue;
            }
            y += self.s(34);
            let th = self.tile_h(g);
            for (k, &i) in idx.iter().enumerate() {
                let (col, row) = (k as i32 % cols, k as i32 / cols);
                let (x, ty) = (pad + col * (tw + gap), y + row * (th + gap));
                self.tiles[i].r = rect(x, ty, x + tw, ty + th);
            }
            let rows = (idx.len() as i32 + cols - 1) / cols;
            y += rows * (th + gap) + self.s(10);
        }
        self.home_h = y;
        let ch = gcore::client(self.home).bottom;
        let si = SCROLLINFO { cbSize: std::mem::size_of::<SCROLLINFO>() as u32, fMask: SIF_RANGE | SIF_PAGE, nMin: 0, nMax: (self.home_h - 1).max(0), nPage: ch.max(0) as u32, ..Default::default() };
        SetScrollInfo(self.home, SB_VERT, &si, true);
    }

    unsafe fn home_scroll(&self) -> i32 {
        let mut si = SCROLLINFO { cbSize: std::mem::size_of::<SCROLLINFO>() as u32, fMask: SIF_POS, ..Default::default() };
        let _ = GetScrollInfo(self.home, SB_VERT, &mut si);
        si.nPos
    }

    unsafe fn home_scroll_to(&mut self, pos: i32) {
        let ch = gcore::client(self.home).bottom;
        let pos = pos.clamp(0, (self.home_h - ch).max(0));
        if pos != self.home_scroll() {
            let si = SCROLLINFO { cbSize: std::mem::size_of::<SCROLLINFO>() as u32, fMask: SIF_POS, nPos: pos, ..Default::default() };
            SetScrollInfo(self.home, SB_VERT, &si, true);
            let _ = InvalidateRect(Some(self.home), None, false);
        }
    }

    /// Tile under a client point.
    pub unsafe fn home_hit(&self, x: i32, y: i32) -> Option<usize> {
        let y = y + self.home_scroll();
        self.tiles.iter().position(|t| gcore::pt_in(&t.r, x, y))
    }

    unsafe fn home_paint(&mut self) {
        let bp = theme::BufPaint::begin(self.home);
        let (dc, p) = (bp.dc, self.pal);
        gcore::fill(dc, &bp.clip, p.bg);
        let cw = gcore::client(self.home).right;
        let sy = self.home_scroll();
        let old = SelectObject(dc, self.font.into());
        let focused = GetFocus() == self.home;
        let mut seen = [false; 2];
        let big = HIMAGELIST(self.il_xl as _);
        let (mut iw, mut ih) = (48, 48);
        if self.il_xl != 0 {
            let _ = ImageList_GetIconSize(big, Some(&mut iw), Some(&mut ih));
        }
        for (i, t) in self.tiles.iter().enumerate() {
            let g = t.group as usize;
            if !seen[g] {
                // Group header above the first tile of the group: "Folders (6) ----------".
                seen[g] = true;
                let n = self.tiles.iter().filter(|q| q.group == t.group).count();
                let label = format!("{} ({n})", tr(GROUPS[g]));
                let hy = t.r.top - sy - self.s(28);
                let hr = rect(self.s(22), hy, cw - self.s(22), hy + self.s(22));
                let lw = theme::text_w(dc, &label);
                gcore::text(dc, &label, &hr, p.text, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                let ly = (hr.top + hr.bottom) / 2 + 1;
                gcore::fill(dc, &rect(hr.left + lw + self.s(10), ly, hr.right, ly + 1), p.line);
            }
            let r = rect(t.r.left, t.r.top - sy, t.r.right, t.r.bottom - sy);
            if r.bottom < bp.clip.top || r.top > bp.clip.bottom {
                continue;
            }
            let (sel, hot) = (i as i32 == self.home_sel, i as i32 == self.home_hot);
            if sel {
                gcore::fill(dc, &r, if focused { p.tile_sel } else { p.tile_hot });
                theme::frame(dc, &r, p.tile_edge);
            } else if hot {
                gcore::fill(dc, &r, p.tile_hot);
            }
            let ix = r.left + self.s(8);
            if self.il_xl != 0 && t.icon >= 0 {
                let _ = ImageList_Draw(big, t.icon, dc, ix, (r.top + r.bottom - ih) / 2, ILD_TRANSPARENT);
            }
            let tx = ix + iw + self.s(10);
            let tr_ = r.right - self.s(10);
            if t.group == 0 {
                gcore::text(dc, &t.name, &rect(tx, r.top, tr_, r.bottom), p.text, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            } else {
                gcore::text(dc, &t.name, &rect(tx, r.top + self.s(7), tr_, r.top + self.s(25)), p.text, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
                if t.used >= 0 {
                    let br = rect(tx, r.top + self.s(29), tr_, r.top + self.s(43));
                    gcore::fill(dc, &br, p.bar_bg);
                    let fill = rect(br.left, br.top, br.left + ((br.right - br.left) as i64 * t.used as i64 / 1000) as i32, br.bottom);
                    gcore::fill(dc, &fill, if t.used > 900 { p.bar_full } else { p.bar_fill });
                    gcore::text(dc, &t.sub, &rect(tx, r.top + self.s(48), tr_, r.bottom), p.dim, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
                }
            }
        }
        if self.tiles.is_empty() && !self.t.query.is_empty() {
            let r = rect(self.s(16), self.s(24), cw - self.s(16), self.s(80));
            gcore::text(dc, tr("No items match your search."), &r, p.dim, DT_CENTER | DT_SINGLELINE);
        }
        SelectObject(dc, old);
    }

    unsafe fn home_select(&mut self, i: i32) {
        if i != self.home_sel {
            self.home_sel = i;
            if let Some(t) = self.tiles.get(i.max(0) as usize).filter(|_| i >= 0) {
                // Keep the selected tile in view.
                let (sy, ch) = (self.home_scroll(), gcore::client(self.home).bottom);
                if t.r.top - self.s(34) < sy {
                    self.home_scroll_to(t.r.top - self.s(34));
                } else if t.r.bottom > sy + ch {
                    self.home_scroll_to(t.r.bottom - ch + self.s(6));
                }
            }
            let _ = InvalidateRect(Some(self.home), None, false);
            self.update_status();
        }
    }

    unsafe fn home_open(&mut self, i: i32) {
        if let Some(p) = self.tiles.get(i.max(0) as usize).filter(|_| i >= 0).map(|t| t.path.clone()) {
            self.go(&p, true);
        }
    }

    /// Arrow keys: move by geometry (nearest tile in that direction).
    unsafe fn home_move(&mut self, dx: i32, dy: i32) {
        if self.tiles.is_empty() {
            return;
        }
        if self.home_sel < 0 {
            self.home_select(0);
            return;
        }
        let Some(cur) = self.tiles.get(self.home_sel as usize).map(|t| t.r) else {
            self.home_select(0);
            return;
        };
        let (cx, cy) = ((cur.left + cur.right) / 2, (cur.top + cur.bottom) / 2);
        let mut best: Option<(i64, usize)> = None;
        for (i, t) in self.tiles.iter().enumerate() {
            let (tx, ty) = ((t.r.left + t.r.right) / 2, (t.r.top + t.r.bottom) / 2);
            let ok = (dx > 0 && tx > cx && ty == cy) || (dx < 0 && tx < cx && ty == cy) || (dy > 0 && ty > cy) || (dy < 0 && ty < cy);
            if ok {
                // Vertical moves prefer the closest row, then the closest column.
                let d = if dy != 0 { (ty - cy).abs() as i64 * 10000 + (tx - cx).abs() as i64 } else { (tx - cx).abs() as i64 };
                if best.is_none_or(|b| d < b.0) {
                    best = Some((d, i));
                }
            }
        }
        if let Some((_, i)) = best {
            self.home_select(i as i32);
        }
    }

    unsafe fn home_msg(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let (x, y) = (lo(lp.0), hi(lp.0));
        match msg {
            WM_PAINT => self.home_paint(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_SIZE => {
                self.home_layout();
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            WM_GETDLGCODE => return Some(LRESULT(0x0001 | 0x0080)), // DLGC_WANTARROWS | DLGC_WANTCHARS
            WM_SETFOCUS | WM_KILLFOCUS => {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            WM_VSCROLL => {
                let mut si = SCROLLINFO { cbSize: std::mem::size_of::<SCROLLINFO>() as u32, fMask: SIF_ALL, ..Default::default() };
                let _ = GetScrollInfo(hwnd, SB_VERT, &mut si);
                let page = si.nPage as i32;
                let pos = match (wp.0 & 0xffff) as i32 {
                    0 => si.nPos - self.s(40),
                    1 => si.nPos + self.s(40),
                    2 => si.nPos - page,
                    3 => si.nPos + page,
                    4 | 5 => si.nTrackPos,
                    6 => 0,
                    7 => self.home_h,
                    _ => si.nPos,
                };
                self.home_scroll_to(pos);
            }
            WM_MOUSEWHEEL => {
                let delta = hi(wp.0 as isize);
                let pos = self.home_scroll() - delta * self.s(60) / 120;
                self.home_scroll_to(pos);
            }
            WM_MOUSEMOVE => {
                let h = self.home_hit(x, y).map(|i| i as i32).unwrap_or(-1);
                if h != self.home_hot {
                    self.home_hot = h;
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut tme);
            }
            WM_MOUSELEAVE => {
                if self.home_hot != -1 {
                    self.home_hot = -1;
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                let _ = SetFocus(Some(hwnd));
                let h = self.home_hit(x, y).map(|i| i as i32).unwrap_or(-1);
                self.home_select(h);
            }
            WM_LBUTTONDBLCLK => {
                let h = self.home_hit(x, y).map(|i| i as i32).unwrap_or(-1);
                self.home_open(h);
            }
            WM_RBUTTONUP => {
                let mut pt = POINT { x, y };
                let _ = ClientToScreen(hwnd, &mut pt);
                match self.home_hit(x, y).and_then(|i| self.tiles.get(i)).map(|t| t.path.clone()) {
                    Some(p) => self.item_menu(&[p], pt.x, pt.y, true),
                    None => self.bg_menu(pt.x, pt.y),
                }
            }
            WM_KEYDOWN => match VIRTUAL_KEY(wp.0 as u16) {
                VK_LEFT => self.home_move(-1, 0),
                VK_RIGHT => self.home_move(1, 0),
                VK_UP => self.home_move(0, -1),
                VK_DOWN => self.home_move(0, 1),
                VK_HOME => self.home_select(if self.tiles.is_empty() { -1 } else { 0 }),
                VK_END => self.home_select(self.tiles.len() as i32 - 1),
                VK_RETURN => {
                    if self.pick && self.home_sel < 0 {
                        self.pick_accept();
                    } else {
                        self.home_open(self.home_sel);
                    }
                }
                _ => return None,
            },
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

pub unsafe extern "system" fn home_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(a) = gcore::state::<App>(hwnd) {
        if let Some(r) = a.home_msg(hwnd, msg, wp, lp) {
            return r;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
