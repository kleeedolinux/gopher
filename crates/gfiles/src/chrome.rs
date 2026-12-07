//! Everything custom-drawn in the main window: tab strip, command bar, navigation buttons,
//! breadcrumb address bar, search box, splitters, picker row and status bar.
//!
//! One function (`chrome`) both paints and records the clickable zones, so what is drawn and what
//! reacts to the mouse can never disagree.
use super::*;

pub const TAB_H: i32 = 34;
pub const CMD_H: i32 = 38;
pub const NAV_H: i32 = 40;
pub const ST_H: i32 = 24;
pub const SPLIT: i32 = 5;
pub const PICK_H: i32 = 88;

pub const C_NEW: u8 = 0;
pub const C_CUT: u8 = 1;
pub const C_COPY: u8 = 2;
pub const C_PASTE: u8 = 3;
pub const C_RENAME: u8 = 4;
pub const C_DELETE: u8 = 5;
pub const C_SORT: u8 = 6;
pub const C_VIEW: u8 = 7;
pub const C_MORE: u8 = 8;

const M_HIST: usize = 1000;
const M_PLACE: usize = 2000;
const M_FILTER: usize = 3000;
const M_TAB_NEW: usize = 3100;
const M_TAB_DUP: usize = 3101;
const M_TAB_CLOSE: usize = 3102;
const M_TAB_OTHERS: usize = 3103;
const M_TAB_REOPEN: usize = 3104;
const M_ADDR_COPY: usize = 3110;
const M_ADDR_EDIT: usize = 3111;

/// A clickable part of the chrome.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Z {
    #[default]
    None,
    Tab(u16),
    TabClose(u16),
    TabNew,
    Cmd(u8),
    Back,
    Fwd,
    Recent,
    Up,
    Crumb(u16),
    Chev(u16),
    CrumbMore,
    AddrBlank,
    AddrDrop,
    Refresh,
    SearchBtn,
    SplitTree,
    SplitPrev,
    ViewDetails,
    ViewIcons,
    PickType,
    PickOk,
    PickCancel,
}

pub struct Zone {
    pub r: RECT,
    pub z: Z,
    pub on: bool,
}

/// One segment of the breadcrumb. An empty path is a label only (search results).
#[derive(Default, Clone)]
pub struct Crumb {
    pub label: String,
    pub path: String,
}

/// Rectangles of the layout, in client coordinates.
#[derive(Default, Clone, Copy)]
pub struct Lay {
    pub tabs: RECT,
    pub cmd: RECT,
    pub nav: RECT,
    pub addr: RECT,
    pub search: RECT,
    pub tree: RECT,
    pub split1: RECT,
    pub list: RECT,
    pub split2: RECT,
    pub prev: RECT,
    pub pick: RECT,
    pub namebox: RECT,
    pub ptype: RECT,
    pub ok: RECT,
    pub cancel: RECT,
    pub status: RECT,
}

/// Hidden test switch `--hot <name>`: draw a zone as hovered.
pub fn zone_by_name(n: &str) -> Z {
    match n {
        "back" => Z::Back,
        "up" => Z::Up,
        "new" => Z::Cmd(C_NEW),
        "copy" => Z::Cmd(C_COPY),
        "view" => Z::Cmd(C_VIEW),
        "crumb" => Z::Crumb(1),
        "tab" => Z::Tab(1),
        "ok" => Z::PickOk,
        _ => Z::None,
    }
}

/// Small popup-menu builder.
pub struct Menu(pub HMENU);

impl Menu {
    pub unsafe fn new() -> Menu {
        Menu(CreatePopupMenu().unwrap_or_default())
    }

    pub unsafe fn item(&self, id: usize, text: &str, checked: bool, grayed: bool) {
        let t = w(text);
        let mut f = MF_STRING;
        if checked {
            f |= MF_CHECKED;
        }
        if grayed {
            f |= MF_GRAYED;
        }
        let _ = AppendMenuW(self.0, f, id, pcw(&t));
    }

    /// Item with a radio bullet when `on`.
    pub unsafe fn radio(&self, id: usize, text: &str, on: bool) {
        self.item(id, text, false, false);
        if on {
            let _ = CheckMenuRadioItem(self.0, id as u32, id as u32, id as u32, MF_BYCOMMAND.0);
        }
    }

    pub unsafe fn sep(&self) {
        let _ = AppendMenuW(self.0, MF_SEPARATOR, 0, PCWSTR::null());
    }

    pub unsafe fn sub(&self, text: &str) -> Menu {
        let s = Menu::new();
        let t = w(text);
        let _ = AppendMenuW(self.0, MF_POPUP, s.0 .0 as usize, pcw(&t));
        s
    }

    /// Track the menu at screen (x, y); returns the chosen id (0 = none).
    pub unsafe fn show(self, hwnd: HWND, x: i32, y: i32, right: bool) -> usize {
        let flags = TPM_RETURNCMD | TPM_RIGHTBUTTON | if right { TPM_RIGHTALIGN } else { TPM_LEFTALIGN };
        let cmd = TrackPopupMenu(self.0, flags, x, y, Some(0), hwnd, None).0 as usize;
        let _ = DestroyMenu(self.0);
        cmd
    }
}

impl App {
    fn ico(&self) -> i32 {
        unsafe { GetSystemMetrics(SM_CXSMICON) }
    }

    // ---------- layout ----------

    pub unsafe fn layout(&mut self) {
        let rc = gcore::client(self.hwnd);
        let (cw, chh) = (rc.right, rc.bottom);
        if cw <= 0 || chh <= 0 {
            return;
        }
        let mut l = Lay::default();
        let mut y = 0;
        l.tabs = rect(0, 0, cw, if self.pick { 0 } else { self.s(TAB_H) });
        y += l.tabs.bottom;
        l.cmd = rect(0, y, cw, y + self.s(CMD_H));
        y = l.cmd.bottom;
        l.nav = rect(0, y, cw, y + self.s(NAV_H));
        y = l.nav.bottom;
        l.status = rect(0, chh - self.s(ST_H), cw, chh);
        let ptop = if self.pick { l.status.top - self.s(PICK_H) } else { l.status.top };
        l.pick = rect(0, ptop, cw, l.status.top);
        let cb = ptop.max(y);

        // Content: tree | splitter | list (or home) | splitter | preview.
        let sp = self.s(SPLIT);
        let tw = self.s(self.tree_w).min(cw - self.s(240)).max(self.s(90)).min(cw / 2);
        l.tree = rect(0, y, tw, cb);
        l.split1 = rect(tw, y, tw + sp, cb);
        let pw = if self.pv_on { self.s(self.prev_w).min(cw - l.split1.right - self.s(180)).max(self.s(120)) } else { 0 };
        l.prev = rect(cw - pw, y, cw, cb);
        l.split2 = if self.pv_on { rect(cw - pw - sp, y, cw - pw, cb) } else { rect(cw, y, cw, cb) };
        l.list = rect(l.split1.right, y, l.split2.left.max(l.split1.right), cb);

        // Navigation row: [back][forward][recent][up] [address ...] [search].
        let cy = (l.nav.top + l.nav.bottom) / 2;
        let bh = self.s(13);
        let nx = self.s(6 + 30 + 30 + 18 + 30 + 6);
        let sw = if cw < self.s(620) { self.s(130) } else { (cw / 4).clamp(self.s(170), self.s(290)) };
        l.search = rect(cw - self.s(8) - sw, cy - bh, cw - self.s(8), cy + bh);
        l.addr = rect(nx, cy - bh, (l.search.left - self.s(8)).max(nx + self.s(60)), cy + bh);

        // Picker rows: "Name:" [name box] [type dropdown] / [Open] [Cancel].
        if self.pick {
            let top = l.pick.top + self.s(12);
            let lw = theme::text_w(self.memdc, tr("File name:")) + self.s(14 + 10);
            let tw_ = self.s(230).min(cw / 3);
            l.ptype = rect(cw - self.s(14) - tw_, top, cw - self.s(14), top + self.s(26));
            l.namebox = rect(lw, top, l.ptype.left - self.s(8), top + self.s(26));
            let (bw, bt) = (self.s(96), top + self.s(26) + self.s(10));
            l.cancel = rect(cw - self.s(14) - bw, bt, cw - self.s(14), bt + self.s(28));
            l.ok = rect(l.cancel.left - self.s(8) - bw, bt, l.cancel.left - self.s(8), bt + self.s(28));
        }
        self.lay = l;

        let mv = |h: HWND, r: &RECT| {
            let _ = MoveWindow(h, r.left, r.top, (r.right - r.left).max(0), (r.bottom - r.top).max(0), true);
        };
        mv(self.tree, &l.tree);
        mv(self.list, &l.list);
        mv(self.home, &l.list);
        if self.pv_on {
            mv(self.pane, &l.prev);
        }
        // Borderless edits sit inside the boxes we draw.
        let eh = self.s(17);
        mv(self.search, &rect(l.search.left + self.s(8), cy - eh / 2, l.search.right - self.s(28), cy - eh / 2 + eh));
        self.place_addr_edit();
        if self.pick {
            let ny = (l.namebox.top + l.namebox.bottom) / 2 - eh / 2;
            mv(self.name, &rect(l.namebox.left + self.s(8), ny, l.namebox.right - self.s(6), ny + eh));
        }
        self.auto_cols();
        self.chrome(self.memdc, false);
        let _ = InvalidateRect(Some(self.hwnd), None, false);
    }

    unsafe fn place_addr_edit(&self) {
        let b = self.lay.addr;
        let eh = self.s(17);
        let cy = (b.top + b.bottom) / 2;
        let x0 = b.left + self.s(7) + self.ico() + self.s(6);
        let _ = MoveWindow(self.addr, x0, cy - eh / 2, (b.right - self.s(54) - x0).max(10), eh, true);
    }

    // ---------- painting + zones ----------

    fn push(&mut self, r: RECT, z: Z, on: bool) {
        self.zones.push(Zone { r, z, on });
    }

    /// Hover / pressed background of a zone; returns true when it is hot or pressed.
    unsafe fn zone_bg(&self, dc: HDC, r: &RECT, z: Z, on: bool) -> bool {
        if !on {
            return false;
        }
        let p = self.pal;
        if self.open == z || (self.down == z && self.hot == z) {
            gcore::fill(dc, r, p.press);
            true
        } else if self.hot == z && (self.down == Z::None || self.down == z) {
            gcore::fill(dc, r, p.hot);
            true
        } else {
            false
        }
    }

    /// Paint the chrome into `dc` (when `draw`) and rebuild the zone list.
    pub unsafe fn chrome(&mut self, dc: HDC, draw: bool) {
        self.zones.clear();
        let old = SelectObject(dc, self.font.into());
        SetBkMode(dc, TRANSPARENT);
        if !self.pick {
            self.draw_tabs(dc, draw);
        }
        self.draw_cmd(dc, draw);
        self.draw_nav(dc, draw);
        self.draw_splits(dc, draw);
        if self.pick {
            self.draw_pick(dc, draw);
        }
        self.draw_status(dc, draw);
        SelectObject(dc, old);
    }

    unsafe fn draw_icon(&self, dc: HDC, icon: i32, x: i32, cy: i32) {
        if self.il_small != 0 && icon >= 0 {
            let n = self.ico();
            let _ = ImageList_Draw(HIMAGELIST(self.il_small as _), icon, dc, x, cy - n / 2, ILD_TRANSPARENT);
        }
    }

    unsafe fn draw_tabs(&mut self, dc: HDC, draw: bool) {
        let p = self.pal;
        let r = self.lay.tabs;
        if r.bottom <= r.top {
            return;
        }
        if draw {
            gcore::fill(dc, &r, p.strip);
        }
        let n = self.tabs.len().max(1);
        let avail = (r.right - r.left - self.s(8 + 40)).max(self.s(40));
        let tw = (avail / n as i32).clamp(self.s(36), self.s(210));
        let (top, bot) = (r.top + self.s(6), r.bottom);
        let cy = (top + bot) / 2;
        let mut x = r.left + self.s(8);
        for i in 0..n {
            let tr_ = rect(x, top, x + tw, bot);
            let active = i == self.cur;
            let (zt, zc) = (Z::Tab(i as u16), Z::TabClose(i as u16));
            let hot = self.hot == zt || self.hot == zc;
            let cr = rect(tr_.right - self.s(26), cy - self.s(9), tr_.right - self.s(8), cy + self.s(9));
            let show_close = (active || hot) && tw >= self.s(80);
            if draw {
                let tab = if active { &self.t } else { &self.tabs[i] };
                let bg = if active {
                    p.chrome
                } else if hot {
                    gcore::blend(p.strip, p.chrome, 160)
                } else {
                    p.strip
                };
                gcore::fill(dc, &tr_, bg);
                let ix = x + self.s(10);
                let tx = if tw >= self.s(60) {
                    self.draw_icon(dc, tab.icon, ix, cy);
                    ix + self.ico() + self.s(7)
                } else {
                    x + self.s(8)
                };
                let tright = if show_close { cr.left - self.s(2) } else { tr_.right - self.s(8) };
                gcore::text(dc, &tab.title, &rect(tx, top, tright, bot), if active { p.text } else { p.dim }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                if show_close {
                    self.zone_bg(dc, &cr, zc, true);
                    theme::glyph(dc, self.ifont_x, "\u{E8BB}", &cr, if self.hot == zc { p.text } else { p.dim });
                }
                if !active && !hot && i + 1 != self.cur && i + 1 < n {
                    gcore::fill(dc, &rect(tr_.right - 1, top + self.s(8), tr_.right, bot - self.s(8)), p.line);
                }
            }
            self.push(tr_, zt, true);
            if show_close {
                self.push(cr, zc, true);
            }
            x += tw;
        }
        let nr = rect(x + self.s(4), top + self.s(1), x + self.s(4 + 30), bot - self.s(3));
        if draw {
            self.zone_bg(dc, &nr, Z::TabNew, true);
            theme::glyph(dc, self.ifont_s, "\u{E710}", &nr, p.dim);
        }
        self.push(nr, Z::TabNew, true);
    }

    fn cmd_on(&self, id: u8) -> bool {
        let pc = is_pc(&self.t.path);
        match id {
            C_NEW => self.can_write(),
            C_CUT | C_DELETE | C_RENAME => self.nsel > 0 && !pc,
            C_COPY => self.nsel > 0,
            C_PASTE => self.can_write() && clip_has(),
            _ => true,
        }
    }

    unsafe fn draw_cmd(&mut self, dc: HDC, draw: bool) {
        let p = self.pal;
        let r = self.lay.cmd;
        if draw {
            gcore::fill(dc, &r, p.chrome);
        }
        // (id, glyph, label, dropdown, separator before, keeps its label when space is short)
        let all: [(u8, &'static str, &'static str, bool, bool, bool); 8] = [
            (C_NEW, "\u{E710}", "New", true, false, true),
            (C_CUT, "\u{E8C6}", "Cut", false, true, false),
            (C_COPY, "\u{E8C8}", "Copy", false, false, false),
            (C_PASTE, "\u{E77F}", "Paste", false, false, false),
            (C_RENAME, "\u{E8AC}", "Rename", false, false, false),
            (C_DELETE, "\u{E74D}", "Delete", false, false, false),
            (C_SORT, "\u{E8CB}", "Sort", true, true, true),
            (C_VIEW, "\u{E8A9}", "View", true, false, true),
        ];
        let items: Vec<_> = all.iter().filter(|b| !self.pick || matches!(b.0, C_NEW | C_SORT | C_VIEW)).collect();
        let (pad, gl, sepw, ddw) = (self.s(10), self.s(16), self.s(13), self.s(14));
        let more_w = self.s(36);
        let avail = r.right - r.left - self.s(8) - more_w - self.s(8);
        let width = |b: &(u8, &'static str, &'static str, bool, bool, bool), level: u8, me: &App| -> i32 {
            let label = level == 0 || (level == 1 && b.5);
            let mut wd = pad + gl + pad;
            if label {
                wd += me.s(6) + theme::text_w(dc, tr(b.2));
            }
            if b.3 {
                wd += ddw;
            }
            wd
        };
        let mut level = 0u8;
        while level < 2 {
            let total: i32 = items.iter().map(|b| width(b, level, self) + if b.4 { sepw } else { 0 }).sum();
            if total <= avail {
                break;
            }
            level += 1;
        }
        let (top, bot) = (r.top + self.s(5), r.bottom - self.s(5));
        let mut x = r.left + self.s(8);
        for b in items {
            if b.4 {
                if draw {
                    gcore::fill(dc, &rect(x + sepw / 2, top + self.s(5), x + sepw / 2 + 1, bot - self.s(5)), p.line);
                }
                x += sepw;
            }
            let wd = width(b, level, self);
            let br = rect(x, top, x + wd, bot);
            if br.right > r.right - more_w - self.s(8) {
                break;
            }
            let z = Z::Cmd(b.0);
            let on = self.cmd_on(b.0);
            if draw {
                self.zone_bg(dc, &br, z, on);
                let c = if on { p.text } else { p.off };
                theme::glyph(dc, self.ifont, b.1, &rect(x + pad, top, x + pad + gl, bot), c);
                let mut tx = x + pad + gl;
                if level == 0 || (level == 1 && b.5) {
                    let lw = theme::text_w(dc, tr(b.2));
                    gcore::text(dc, tr(b.2), &rect(tx + self.s(6), top, tx + self.s(6) + lw, bot - 1), c, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                    tx += self.s(6) + lw;
                }
                if b.3 {
                    theme::glyph(dc, self.ifont_x, "\u{E70D}", &rect(tx + self.s(2), top + 1, tx + self.s(2) + ddw, bot), if on { p.dim } else { p.off });
                }
            }
            self.push(br, z, on);
            x += wd + self.s(2);
        }
        let mr = rect(r.right - self.s(8) - more_w, top, r.right - self.s(8), bot);
        if draw {
            self.zone_bg(dc, &mr, Z::Cmd(C_MORE), true);
            theme::glyph(dc, self.ifont, "\u{E712}", &mr, p.text);
        }
        self.push(mr, Z::Cmd(C_MORE), true);
    }

    unsafe fn draw_nav(&mut self, dc: HDC, draw: bool) {
        let p = self.pal;
        let r = self.lay.nav;
        if draw {
            gcore::fill(dc, &r, p.chrome);
            gcore::fill(dc, &rect(r.left, r.bottom - 1, r.right, r.bottom), p.line);
        }
        let cy = (r.top + r.bottom) / 2;
        let bh = self.s(14);
        let mut x = r.left + self.s(6);
        let can_up = parent(&self.t.path).is_some() || self.t.smode;
        let btns = [
            (Z::Back, "\u{E72B}", 30, self.t.hpos > 0),
            (Z::Fwd, "\u{E72A}", 30, self.t.hpos + 1 < self.t.hist.len()),
            (Z::Recent, "\u{E70D}", 18, self.t.hist.len() > 1),
            (Z::Up, "\u{E74A}", 30, can_up),
        ];
        for (z, g, wd, on) in btns {
            let br = rect(x, cy - bh, x + self.s(wd), cy + bh);
            if draw {
                self.zone_bg(dc, &br, z, on);
                let f = if z == Z::Recent { self.ifont_x } else { self.ifont };
                theme::glyph(dc, f, g, &br, if on { p.text } else { p.off });
            }
            self.push(br, z, on);
            x += self.s(wd);
        }
        self.draw_addr(dc, draw);
        // Search box.
        let b = self.lay.search;
        let focus = GetFocus() == self.search;
        let sr = rect(b.right - self.s(27), b.top + 1, b.right - 1, b.bottom - 1);
        let has = !self.t.query.is_empty();
        if draw {
            gcore::fill(dc, &b, p.field);
            theme::frame(dc, &b, if focus { p.accent } else { p.border });
            self.zone_bg(dc, &sr, Z::SearchBtn, true);
            theme::glyph(dc, self.ifont_s, if has { "\u{E711}" } else { "\u{E721}" }, &sr, p.dim);
        }
        self.push(sr, Z::SearchBtn, true);
        // Busy bar: a short accent segment sliding along the bottom edge while loading / searching.
        if draw && self.busy {
            let seg = self.s(140);
            let y = r.bottom - self.s(2);
            gcore::fill(dc, &rect(self.busy_pos - seg, y, self.busy_pos, r.bottom), p.accent);
        }
    }

    /// Address box: folder icon, breadcrumb segments with chevrons, history dropdown and refresh.
    unsafe fn draw_addr(&mut self, dc: HDC, draw: bool) {
        let p = self.pal;
        let b = self.lay.addr;
        let cy = (b.top + b.bottom) / 2;
        if draw {
            gcore::fill(dc, &b, p.field);
            theme::frame(dc, &b, if self.addr_edit { p.accent } else { p.border });
        }
        self.push(b, Z::AddrBlank, true);
        let (it, ib) = (b.top + 1, b.bottom - 1);
        let rr = rect(b.right - self.s(27), it, b.right - 1, ib);
        let dr = rect(rr.left - self.s(22), it, rr.left, ib);
        if draw {
            self.draw_icon(dc, self.t.icon, b.left + self.s(7), cy);
        }
        if !self.addr_edit {
            let x0 = b.left + self.s(7) + self.ico() + self.s(4);
            let xmax = dr.left - self.s(6);
            let (padx, chw, morew) = (self.s(5), self.s(15), self.s(18));
            let n = self.crumbs.len();
            let widths: Vec<i32> = self.crumbs.iter().map(|c| theme::text_w(dc, &c.label) + 2 * padx + if c.path.is_empty() { 0 } else { chw }).collect();
            let mut total: i32 = widths.iter().sum();
            let mut first = 0;
            while first + 1 < n && total + if first > 0 { morew } else { 0 } > xmax - x0 {
                total -= widths[first];
                first += 1;
            }
            let mut x = x0;
            if first > 0 {
                let mr = rect(x, it, x + morew, ib);
                if draw {
                    self.zone_bg(dc, &mr, Z::CrumbMore, true);
                    gcore::text(dc, "\u{00AB}", &mr, p.dim, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                }
                self.push(mr, Z::CrumbMore, true);
                x += morew;
            }
            for i in first..n {
                let c = self.crumbs[i].clone();
                let has_chev = !c.path.is_empty();
                let tw = widths[i] - if has_chev { chw } else { 0 };
                let sr = rect(x, it, (x + tw).min(xmax), ib);
                if sr.right - sr.left < self.s(16) {
                    break;
                }
                let z = Z::Crumb(i as u16);
                if draw {
                    self.zone_bg(dc, &sr, z, has_chev);
                    gcore::text(dc, &c.label, &rect(sr.left + padx, it, sr.right - padx.min(2), ib - 1), p.text, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                }
                if has_chev {
                    self.push(sr, z, true);
                }
                x += tw;
                if has_chev && x + chw <= xmax {
                    let cr = rect(x, it, x + chw, ib);
                    let zc = Z::Chev(i as u16);
                    if draw {
                        self.zone_bg(dc, &cr, zc, true);
                        theme::glyph(dc, self.ifont_x, if self.open == zc { "\u{E70D}" } else { "\u{E76C}" }, &cr, p.dim);
                    }
                    self.push(cr, zc, true);
                    x += chw;
                }
            }
        }
        if draw {
            self.zone_bg(dc, &dr, Z::AddrDrop, true);
            theme::glyph(dc, self.ifont_x, "\u{E70D}", &dr, p.dim);
            self.zone_bg(dc, &rr, Z::Refresh, true);
            theme::glyph(dc, self.ifont_s, "\u{E72C}", &rr, p.text);
        }
        self.push(dr, Z::AddrDrop, true);
        self.push(rr, Z::Refresh, true);
    }

    unsafe fn draw_splits(&mut self, dc: HDC, draw: bool) {
        let p = self.pal;
        let (s1, s2) = (self.lay.split1, self.lay.split2);
        if draw {
            gcore::fill(dc, &s1, p.bg);
            gcore::fill(dc, &rect(s1.right - 1, s1.top, s1.right, s1.bottom), p.line);
        }
        self.push(s1, Z::SplitTree, true);
        if s2.right > s2.left {
            if draw {
                gcore::fill(dc, &s2, p.bg);
                gcore::fill(dc, &rect(s2.left, s2.top, s2.left + 1, s2.bottom), p.line);
            }
            self.push(s2, Z::SplitPrev, true);
        }
    }

    unsafe fn draw_pick(&mut self, dc: HDC, draw: bool) {
        let p = self.pal;
        let l = self.lay;
        if draw {
            gcore::fill(dc, &l.pick, p.chrome);
            gcore::fill(dc, &rect(l.pick.left, l.pick.top, l.pick.right, l.pick.top + 1), p.line);
            gcore::text(dc, tr("File name:"), &rect(self.s(14), l.namebox.top, l.namebox.left - self.s(8), l.namebox.bottom), p.text, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            gcore::fill(dc, &l.namebox, p.field);
            theme::frame(dc, &l.namebox, if GetFocus() == self.name { p.accent } else { p.border });
            // File-type dropdown.
            gcore::fill(dc, &l.ptype, if self.hot == Z::PickType || self.open == Z::PickType { p.hot } else { p.field });
            theme::frame(dc, &l.ptype, p.border);
            let label = self.filters.get(self.filter_i).map(|f| f.0.clone()).unwrap_or_default();
            gcore::text(dc, &label, &rect(l.ptype.left + self.s(8), l.ptype.top, l.ptype.right - self.s(24), l.ptype.bottom - 1), p.text, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            theme::glyph(dc, self.ifont_x, "\u{E70D}", &rect(l.ptype.right - self.s(24), l.ptype.top, l.ptype.right - self.s(4), l.ptype.bottom), p.dim);
            // Default button in the accent color, Cancel neutral.
            let okc = if self.down == Z::PickOk && self.hot == Z::PickOk {
                gcore::blend(p.accent, p.bg, 60)
            } else if self.hot == Z::PickOk {
                gcore::blend(p.accent, p.text, 30)
            } else {
                p.accent
            };
            gcore::fill(dc, &l.ok, okc);
            theme::text_in(dc, self.font_b, if self.save { tr("Save") } else { tr("Open") }, &l.ok, p.accent_text, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            let cc = if self.down == Z::PickCancel && self.hot == Z::PickCancel {
                p.press
            } else if self.hot == Z::PickCancel {
                p.hot
            } else {
                gcore::blend(p.chrome, p.hot, 140)
            };
            gcore::fill(dc, &l.cancel, cc);
            theme::frame(dc, &l.cancel, p.border);
            gcore::text(dc, tr("Cancel"), &l.cancel, p.text, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
        self.push(l.ptype, Z::PickType, true);
        self.push(l.ok, Z::PickOk, true);
        self.push(l.cancel, Z::PickCancel, true);
    }

    unsafe fn draw_status(&mut self, dc: HDC, draw: bool) {
        let p = self.pal;
        let r = self.lay.status;
        if draw {
            gcore::fill(dc, &r, p.chrome);
            gcore::fill(dc, &rect(r.left, r.top, r.right, r.top + 1), p.line);
        }
        // View toggles at the right end.
        let bw = self.s(24);
        let mut x = r.right - self.s(6) - 2 * bw;
        let right_edge = x - self.s(10);
        for (z, g, active) in [(Z::ViewDetails, "\u{E8FD}", self.vmode == 0), (Z::ViewIcons, "\u{E8A9}", self.vmode >= 3)] {
            let br = rect(x, r.top + self.s(3), x + bw - self.s(2), r.bottom - self.s(2));
            if draw {
                if !self.zone_bg(dc, &br, z, true) && active {
                    gcore::fill(dc, &br, p.hot);
                }
                if active {
                    theme::frame(dc, &br, p.border);
                }
                theme::glyph(dc, self.ifont_s, g, &br, if active { p.text } else { p.dim });
            }
            self.push(br, z, true);
            x += bw;
        }
        if draw {
            let (t, b) = (r.top + 1, r.bottom - 1);
            let mut x = r.left + self.s(10);
            let st = self.status.clone();
            let fw = theme::text_w(dc, &st[2]);
            let limit = right_edge - if fw > 0 { fw + self.s(16) } else { 0 };
            let w0 = theme::text_w(dc, &st[0]);
            gcore::text(dc, &st[0], &rect(x, t, limit.max(x), b), p.text, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            x += w0 + self.s(10);
            if !st[1].is_empty() && x < limit {
                gcore::fill(dc, &rect(x, t + self.s(5), x + 1, b - self.s(4)), p.border);
                x += self.s(11);
                gcore::text(dc, &st[1], &rect(x, t, limit.max(x), b), p.text, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            }
            if fw > 0 && limit > r.left + self.s(120) {
                gcore::text(dc, &st[2], &rect(right_edge - fw, t, right_edge, b), p.dim, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            }
        }
    }

    // ---------- mouse ----------

    fn hit(&self, x: i32, y: i32) -> Z {
        for z in self.zones.iter().rev() {
            if gcore::pt_in(&z.r, x, y) {
                return if z.on { z.z } else { Z::None };
            }
        }
        Z::None
    }

    /// Index of the tab under a client point.
    pub fn tab_at(&self, x: i32, y: i32) -> Option<usize> {
        match self.hit(x, y) {
            Z::Tab(i) | Z::TabClose(i) => Some(i as usize),
            _ => None,
        }
    }

    /// Band of the window a zone lives in (what to repaint when its state changes).
    fn band(&self, z: Z) -> RECT {
        match z {
            Z::Tab(_) | Z::TabClose(_) | Z::TabNew => self.lay.tabs,
            Z::Cmd(_) => self.lay.cmd,
            Z::ViewDetails | Z::ViewIcons => self.lay.status,
            Z::PickType | Z::PickOk | Z::PickCancel => self.lay.pick,
            Z::None | Z::SplitTree | Z::SplitPrev => RECT::default(),
            _ => self.lay.nav,
        }
    }

    unsafe fn inval(&self, z: Z) {
        let r = self.band(z);
        if r.right > r.left {
            let _ = InvalidateRect(Some(self.hwnd), Some(&r), false);
        }
    }

    unsafe fn set_hot(&mut self, z: Z) {
        if z != self.hot {
            self.inval(self.hot);
            self.inval(z);
            self.hot = z;
            self.tip_hide();
            if !self.tip_text(z).is_empty() {
                SetTimer(Some(self.hwnd), T_TIP, 550, None);
            }
        }
    }

    /// Messages of the custom chrome. None = not handled here.
    pub unsafe fn chrome_msg(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let (x, y) = (lo(lp.0), hi(lp.0));
        match msg {
            WM_PAINT => {
                let bp = theme::BufPaint::begin(self.hwnd);
                gcore::fill(bp.dc, &bp.clip, self.pal.chrome);
                self.chrome(bp.dc, true);
            }
            WM_MOUSEMOVE => {
                match self.down {
                    Z::SplitTree => {
                        let cw = gcore::client(self.hwnd).right;
                        let px = (x - self.drag_base).clamp(self.s(90), (cw - self.s(240)).max(self.s(90)));
                        self.tree_w = px * 96 / self.dpi.max(1);
                        self.layout();
                        let _ = UpdateWindow(self.hwnd);
                    }
                    Z::SplitPrev => {
                        let cw = gcore::client(self.hwnd).right;
                        let px = (cw - x - self.drag_base).clamp(self.s(120), (cw - self.lay.split1.right - self.s(180)).max(self.s(120)));
                        self.prev_w = px * 96 / self.dpi.max(1);
                        self.layout();
                        let _ = UpdateWindow(self.hwnd);
                    }
                    _ => {
                        let z = self.hit(x, y);
                        self.set_hot(z);
                        let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
                        let _ = TrackMouseEvent(&mut tme);
                    }
                }
            }
            WM_MOUSELEAVE => {
                if self.down == Z::None {
                    self.set_hot(Z::None);
                }
            }
            WM_LBUTTONDOWN => {
                self.tip_hide();
                let z = self.hit(x, y);
                self.hot = z;
                match z {
                    Z::None => {}
                    Z::SplitTree => {
                        self.down = z;
                        self.drag_base = x - self.lay.tree.right;
                        SetCapture(self.hwnd);
                    }
                    Z::SplitPrev => {
                        self.down = z;
                        self.drag_base = self.lay.prev.left - x;
                        SetCapture(self.hwnd);
                    }
                    Z::Tab(i) => self.tab_switch(i as usize),
                    Z::Cmd(C_NEW) | Z::Cmd(C_SORT) | Z::Cmd(C_VIEW) | Z::Cmd(C_MORE) | Z::Recent | Z::Chev(_) | Z::CrumbMore | Z::AddrDrop | Z::PickType => self.menu_zone(z),
                    _ => {
                        self.down = z;
                        SetCapture(self.hwnd);
                        if z == Z::Back || z == Z::Fwd {
                            SetTimer(Some(self.hwnd), T_HOLD, 450, None);
                        }
                        self.inval(z);
                    }
                }
            }
            WM_LBUTTONUP => {
                let d = self.down;
                if d != Z::None {
                    self.down = Z::None;
                    let _ = ReleaseCapture();
                    let _ = KillTimer(Some(self.hwnd), T_HOLD);
                    self.inval(d);
                    if !matches!(d, Z::SplitTree | Z::SplitPrev) && self.hit(x, y) == d {
                        self.act(d);
                    }
                }
            }
            WM_CAPTURECHANGED => {
                if self.down != Z::None {
                    self.inval(self.down);
                    self.down = Z::None;
                }
            }
            WM_RBUTTONUP => {
                let z = self.hit(x, y);
                let mut pt = POINT { x, y };
                let _ = ClientToScreen(self.hwnd, &mut pt);
                match z {
                    Z::Back | Z::Fwd => self.hist_menu(z),
                    Z::Tab(i) => self.tab_menu(i as usize, pt),
                    Z::AddrBlank | Z::Crumb(_) => self.addr_menu(pt),
                    _ => {}
                }
            }
            WM_MBUTTONDOWN => {
                if let Some(i) = self.tab_at(x, y) {
                    self.tab_close(i);
                } else if self.hit(x, y) == Z::None && gcore::pt_in(&self.lay.tabs, x, y) {
                    self.tab_new(PC, true);
                }
            }
            WM_LBUTTONDBLCLK => {
                if self.hit(x, y) == Z::None && gcore::pt_in(&self.lay.tabs, x, y) {
                    self.tab_new(PC, true);
                } else {
                    // The second click of a fast double click is still a click (Back, Back).
                    return self.chrome_msg(WM_LBUTTONDOWN, wp, lp);
                }
            }
            WM_SETCURSOR => {
                if HWND(wp.0 as *mut c_void) == self.hwnd && (lp.0 & 0xffff) == 1 {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let _ = ScreenToClient(self.hwnd, &mut pt);
                    if matches!(self.hit(pt.x, pt.y), Z::SplitTree | Z::SplitPrev) || matches!(self.down, Z::SplitTree | Z::SplitPrev) {
                        SetCursor(LoadCursorW(None, IDC_SIZEWE).ok());
                        return Some(LRESULT(1));
                    }
                }
                return None;
            }
            WM_TIMER => match wp.0 {
                T_TIP => {
                    let _ = KillTimer(Some(self.hwnd), T_TIP);
                    if self.tip_z != Z::None {
                        self.tip_hide();
                    } else {
                        self.tip_show();
                        if self.tip_z != Z::None {
                            SetTimer(Some(self.hwnd), T_TIP, 8000, None);
                        }
                    }
                }
                T_HOLD => {
                    // Long press on Back / Forward opens the history menu.
                    let _ = KillTimer(Some(self.hwnd), T_HOLD);
                    let d = self.down;
                    if d == Z::Back || d == Z::Fwd {
                        self.down = Z::None;
                        let _ = ReleaseCapture();
                        self.hist_menu(d);
                    }
                }
                T_BUSY => {
                    let nav = self.lay.nav;
                    let strip = rect(nav.left, nav.bottom - self.s(3), nav.right, nav.bottom);
                    if self.t.loading || self.t.searching {
                        self.busy_pos += self.s(16);
                        if self.busy_pos > nav.right + self.s(140) {
                            self.busy_pos = 0;
                        }
                    } else {
                        self.busy = false;
                        let _ = KillTimer(Some(self.hwnd), T_BUSY);
                        let _ = InvalidateRect(Some(self.list), None, false);
                    }
                    let _ = InvalidateRect(Some(self.hwnd), Some(&strip), false);
                }
                _ => return None,
            },
            _ => return None,
        }
        Some(LRESULT(0))
    }

    pub unsafe fn busy_start(&mut self) {
        if !self.busy {
            self.busy = true;
            self.busy_pos = 0;
            SetTimer(Some(self.hwnd), T_BUSY, 33, None);
        }
    }

    /// A zone was clicked (pressed and released on it).
    unsafe fn act(&mut self, z: Z) {
        match z {
            Z::TabClose(i) => self.tab_close(i as usize),
            Z::TabNew => self.tab_new(PC, true),
            Z::Cmd(C_CUT) => self.copy(true),
            Z::Cmd(C_COPY) => self.copy(false),
            Z::Cmd(C_PASTE) => self.paste(),
            Z::Cmd(C_RENAME) => self.rename(),
            Z::Cmd(C_DELETE) => self.delete(GetKeyState(VK_SHIFT.0 as i32) < 0),
            Z::Back => self.back(),
            Z::Fwd => self.forward(),
            Z::Up => self.up(),
            Z::Refresh => self.refresh(),
            Z::Crumb(i) => {
                let p = self.crumbs.get(i as usize).map(|c| c.path.clone()).unwrap_or_default();
                if !p.is_empty() {
                    if self.t.smode && eq_ci(&p, &self.t.path) {
                        self.set_text(self.search, "");
                    } else {
                        self.go(&p, true);
                    }
                }
            }
            Z::AddrBlank => self.addr_begin_edit(),
            Z::SearchBtn => {
                if self.t.query.is_empty() {
                    self.focus_edit(self.search);
                } else {
                    self.set_text(self.search, "");
                }
            }
            Z::ViewDetails => self.set_view(0),
            Z::ViewIcons => self.set_view(4),
            Z::PickOk => self.pick_accept(),
            Z::PickCancel => self.pick_cancel(),
            _ => {}
        }
    }

    /// Screen position under a zone (left or right corner).
    unsafe fn below(&self, z: Z, right: bool) -> POINT {
        let r = self.zones.iter().find(|q| q.z == z).map(|q| q.r).unwrap_or_default();
        let mut pt = POINT { x: if right { r.right } else { r.left }, y: r.bottom + 1 };
        let _ = ClientToScreen(self.hwnd, &mut pt);
        pt
    }

    /// Dropdown buttons: open their menu on mouse-down.
    unsafe fn menu_zone(&mut self, z: Z) {
        // The click that dismissed this very menu must not reopen it.
        if self.menu_closed.0 == z && GetTickCount().wrapping_sub(self.menu_closed.1) < 250 {
            self.menu_closed = (Z::None, 0);
            return;
        }
        self.open = z;
        self.inval(z);
        let _ = UpdateWindow(self.hwnd);
        let right = matches!(z, Z::Cmd(C_MORE) | Z::AddrDrop | Z::PickType);
        let pt = self.below(z, right);
        let m = Menu::new();
        let mut places: Vec<String> = Vec::new();
        match z {
            Z::Cmd(C_NEW) => {
                m.item(M_NEWFOLDER, &format!("{}\tCtrl+Shift+N", tr("Folder")), false, false);
                m.item(M_NEWTEXT, tr("Text Document"), false, false);
            }
            Z::Cmd(C_SORT) => self.sort_items(&m),
            Z::Cmd(C_VIEW) => self.view_items(&m),
            Z::Cmd(C_MORE) => {
                let pc = is_pc(&self.t.path);
                if !self.pick {
                    m.item(M_NEWTAB, &format!("{}\tCtrl+T", tr("New tab")), false, false);
                    m.item(M_NEWWIN, &format!("{}\tCtrl+N", tr("New window")), false, false);
                    m.sep();
                }
                m.item(M_SELALL, &format!("{}\tCtrl+A", tr("Select all")), false, pc);
                m.item(M_SELNONE, tr("Select none"), false, pc);
                m.item(M_SELINV, tr("Invert selection"), false, pc);
                m.sep();
                m.item(M_HIDDEN, &format!("{}\tCtrl+H", tr("Show hidden items")), self.show_hidden, false);
                m.item(M_PREVIEW, &format!("{}\tAlt+P", tr("Preview pane")), self.pv_on, false);
                m.sep();
                m.item(M_COPYPATH, &format!("{}\tCtrl+Shift+C", tr("Copy as path")), false, pc && self.nsel == 0);
                m.item(M_TERMINAL, tr("Open in Terminal"), false, pc);
                m.item(M_PROPS, &format!("{}\tAlt+Enter", tr("Properties")), false, pc && self.nsel == 0);
            }
            Z::Recent => {
                for i in (0..self.t.hist.len()).rev() {
                    let (name, _) = self.place(&self.t.hist[i]);
                    m.radio(M_HIST + i, &name, i == self.t.hpos);
                }
            }
            Z::AddrDrop => {
                // Places visited in this tab, most recent first, without repeats.
                for h in self.t.hist.iter().rev() {
                    if !places.iter().any(|p| eq_ci(p, h)) && places.len() < 16 {
                        places.push(h.clone());
                    }
                }
                for (i, pth) in places.iter().enumerate() {
                    let text = if is_pc(pth) { self.pc_name.clone() } else { pth.clone() };
                    m.item(M_PLACE + i, &text, false, false);
                }
            }
            Z::Chev(i) => {
                // Sub-folders of this segment; the one on the current path is marked.
                let (base, next) = (self.crumbs.get(i as usize).cloned().unwrap_or_default(), self.crumbs.get(i as usize + 1).map(|c| c.path.clone()).unwrap_or_default());
                let kids: Vec<(String, String)> = if is_pc(&base.path) {
                    self.known.iter().map(|k| (k.1.clone(), k.0.clone())).chain(self.drives.iter().map(|d| (d.label.clone(), d.root.clone()))).collect()
                } else {
                    sub_names(&base.path, self.show_hidden, 400).into_iter().map(|n| (n.clone(), join(&base.path, &n))).collect()
                };
                for (k, (label, pth)) in kids.iter().enumerate() {
                    m.radio(M_PLACE + k, &label.replace('&', "&&"), !next.is_empty() && eq_ci(pth, &next));
                    places.push(pth.clone());
                }
                if kids.is_empty() {
                    m.item(0, tr("This folder is empty."), false, true);
                }
            }
            Z::CrumbMore => {
                for c in self.crumbs.iter().filter(|c| !c.path.is_empty()) {
                    m.item(M_PLACE + places.len(), &c.label.replace('&', "&&"), false, false);
                    places.push(c.path.clone());
                }
            }
            Z::PickType => {
                for (i, f) in self.filters.iter().enumerate() {
                    m.radio(M_FILTER + i, &f.0, i == self.filter_i);
                }
            }
            _ => {}
        }
        let cmd = m.show(self.hwnd, pt.x, pt.y, right);
        self.menu_closed = (z, GetTickCount());
        self.open = Z::None;
        self.hot = Z::None;
        self.inval(z);
        match cmd {
            0 => {}
            c if (M_HIST..M_HIST + 1000).contains(&c) => self.hist_go(c - M_HIST),
            c if (M_PLACE..M_PLACE + 1000).contains(&c) => {
                if let Some(p) = places.get(c - M_PLACE).cloned() {
                    self.go(&p, true);
                }
            }
            c if (M_FILTER..M_FILTER + 100).contains(&c) => {
                self.filter_i = c - M_FILTER;
                self.pick_apply_filter();
                if self.t.smode {
                    self.search_start();
                } else {
                    self.clear_sel();
                    self.build_view();
                    self.apply_view(false);
                }
                let _ = InvalidateRect(Some(self.hwnd), Some(&self.lay.pick), false);
            }
            c => self.menu_cmd(c),
        }
    }

    /// Right-click / long-press on Back or Forward: the places behind or ahead.
    unsafe fn hist_menu(&mut self, z: Z) {
        let m = Menu::new();
        let range: Vec<usize> = if z == Z::Back { (0..self.t.hpos).rev().collect() } else { (self.t.hpos + 1..self.t.hist.len()).collect() };
        if range.is_empty() {
            let _ = DestroyMenu(m.0);
            return;
        }
        for i in range {
            let (name, _) = self.place(&self.t.hist[i]);
            m.item(M_HIST + i, &name.replace('&', "&&"), false, false);
        }
        let pt = self.below(z, false);
        let cmd = m.show(self.hwnd, pt.x, pt.y, false);
        self.hot = Z::None;
        self.inval(z);
        if cmd >= M_HIST {
            self.hist_go(cmd - M_HIST);
        }
    }

    unsafe fn tab_menu(&mut self, i: usize, pt: POINT) {
        let m = Menu::new();
        m.item(M_TAB_NEW, &format!("{}\tCtrl+T", tr("New tab")), false, false);
        m.item(M_TAB_DUP, tr("Duplicate tab"), false, false);
        m.item(M_TAB_REOPEN, &format!("{}\tCtrl+Shift+T", tr("Reopen closed tab")), false, self.closed.is_empty());
        m.sep();
        m.item(M_TAB_CLOSE, &format!("{}\tCtrl+W", tr("Close tab")), false, false);
        m.item(M_TAB_OTHERS, tr("Close other tabs"), false, self.tabs.len() < 2);
        match m.show(self.hwnd, pt.x, pt.y, false) {
            M_TAB_NEW => self.tab_new(PC, true),
            M_TAB_DUP => {
                let p = if i == self.cur { self.t.path.clone() } else { self.tabs[i].path.clone() };
                self.tab_switch(i);
                self.tab_new(&p, true);
            }
            M_TAB_REOPEN => {
                if let Some(p) = self.closed.pop() {
                    self.tab_new(&p, true);
                }
            }
            M_TAB_CLOSE => self.tab_close(i),
            M_TAB_OTHERS => {
                self.tab_switch(i);
                while self.tabs.len() > 1 {
                    let victim = if self.cur == 0 { 1 } else { 0 };
                    self.tab_close(victim);
                }
            }
            _ => {}
        }
    }

    unsafe fn addr_menu(&mut self, pt: POINT) {
        let m = Menu::new();
        m.item(M_ADDR_COPY, tr("Copy address"), false, is_pc(&self.t.path));
        m.item(M_ADDR_EDIT, tr("Edit address"), false, false);
        match m.show(self.hwnd, pt.x, pt.y, false) {
            M_ADDR_COPY => clip_set_text(self.hwnd, &self.t.path),
            M_ADDR_EDIT => self.addr_begin_edit(),
            _ => {}
        }
    }

    // ---------- tooltips ----------

    pub unsafe fn tip_create(&mut self) {
        self.tip = gcore::create_window("tooltips_class32", "", WS_POPUP | WINDOW_STYLE(TTS_NOPREFIX | TTS_ALWAYSTIP), WS_EX_TOPMOST, rect(0, 0, 0, 0), Some(self.hwnd));
        let ti = TTTOOLINFOW { cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32, uFlags: TTF_TRACK | TTF_ABSOLUTE, hwnd: self.hwnd, uId: 1, ..Default::default() };
        sm(self.tip, TTM_ADDTOOLW, 0, &ti as *const _ as isize);
        sm(self.tip, TTM_SETMAXTIPWIDTH, 0, 480);
    }

    fn tip_text(&self, z: Z) -> String {
        let cmd = |id: u8| match id {
            C_NEW => "New folder (Ctrl+Shift+N)",
            C_CUT => "Cut (Ctrl+X)",
            C_COPY => "Copy (Ctrl+C)",
            C_PASTE => "Paste (Ctrl+V)",
            C_RENAME => "Rename (F2)",
            C_DELETE => "Delete (Del)",
            C_SORT => "Sort",
            C_VIEW => "View",
            _ => "More",
        };
        match z {
            Z::Back => tr("Back (Alt+Left)").to_string(),
            Z::Fwd => tr("Forward (Alt+Right)").to_string(),
            Z::Recent => tr("Recent locations").to_string(),
            Z::Up => tr("Up (Alt+Up)").to_string(),
            Z::Refresh => tr("Refresh (F5)").to_string(),
            Z::AddrDrop => tr("Previous locations").to_string(),
            Z::TabNew => tr("New tab (Ctrl+T)").to_string(),
            Z::TabClose(_) => tr("Close tab (Ctrl+W)").to_string(),
            Z::Tab(i) => {
                let p = if i as usize == self.cur { &self.t.path } else { self.tabs.get(i as usize).map(|t| &t.path).unwrap_or(&self.t.path) };
                if is_pc(p) {
                    self.pc_name.clone()
                } else {
                    p.clone()
                }
            }
            Z::Cmd(id) => tr(cmd(id)).to_string(),
            Z::SearchBtn => tr(if self.t.query.is_empty() { "Search" } else { "Clear" }).to_string(),
            Z::ViewDetails => tr("Details view (Ctrl+Shift+6)").to_string(),
            Z::ViewIcons => tr("Large icons view (Ctrl+Shift+2)").to_string(),
            _ => String::new(),
        }
    }

    unsafe fn tip_show(&mut self) {
        let z = self.hot;
        let text = self.tip_text(z);
        if text.is_empty() || self.down != Z::None || self.open != Z::None {
            return;
        }
        let mut t = w(&text);
        let ti = TTTOOLINFOW { cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32, uFlags: TTF_TRACK | TTF_ABSOLUTE, hwnd: self.hwnd, uId: 1, lpszText: PWSTR(t.as_mut_ptr()), ..Default::default() };
        sm(self.tip, TTM_UPDATETIPTEXTW, 0, &ti as *const _ as isize);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        sm(self.tip, TTM_TRACKPOSITION, 0, ((pt.x & 0xffff) | ((pt.y + self.s(22)) << 16)) as isize);
        sm(self.tip, TTM_TRACKACTIVATE, 1, &ti as *const _ as isize);
        self.tip_z = z;
    }

    pub unsafe fn tip_hide(&mut self) {
        let _ = KillTimer(Some(self.hwnd), T_TIP);
        if self.tip_z != Z::None {
            let ti = TTTOOLINFOW { cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32, hwnd: self.hwnd, uId: 1, ..Default::default() };
            sm(self.tip, TTM_TRACKACTIVATE, 0, &ti as *const _ as isize);
            self.tip_z = Z::None;
        }
    }

    // ---------- address bar ----------

    /// Display name and small icon of a place (This PC, a drive, a known folder, any folder).
    pub fn place(&self, path: &str) -> (String, i32) {
        if is_pc(path) {
            return (self.pc_name.clone(), self.pc_icon);
        }
        if let Some(d) = self.drives.iter().find(|d| eq_ci(&d.root, path)) {
            return (d.label.clone(), d.icon);
        }
        if let Some(k) = self.known.iter().find(|k| eq_ci(&k.0, path)) {
            return (k.1.clone(), k.2);
        }
        if path.starts_with("\\\\") && parent(path).is_some_and(|p| is_pc(&p)) {
            return (path.to_string(), self.net_icon);
        }
        // Folders with their own icon are flagged read-only / system; only those are worth a look.
        let custom = !path.starts_with("\\\\") && attrs(path).is_some_and(|a| a & (A_RO | A_SYSTEM) != 0 && a & A_REPARSE == 0);
        let (name, icon) = if custom { unsafe { shell::name_icon(path) } } else { (String::new(), -1) };
        (if name.is_empty() { leaf(path).to_string() } else { name }, if icon >= 0 { icon } else { self.folder_icon })
    }

    /// Rebuild the breadcrumb segments from the current path.
    pub unsafe fn set_crumbs(&mut self) {
        let mut v: Vec<Crumb> = Vec::new();
        let mut p = self.t.path.clone();
        loop {
            let label = if !is_pc(&p) && p.len() <= 3 && !self.drives.iter().any(|d| eq_ci(&d.root, &p)) { p.trim_end_matches('\\').to_string() } else { self.place(&p).0 };
            v.push(Crumb { label, path: p.clone() });
            match parent(&p) {
                Some(q) => p = q,
                None => break,
            }
        }
        v.reverse();
        if self.t.smode {
            v.push(Crumb { label: tr1("Search results in {}", &self.t.title), path: String::new() });
        }
        self.crumbs = v;
        let _ = InvalidateRect(Some(self.hwnd), Some(&self.lay.nav), false);
    }

    /// Placeholder of the search box: "Search <folder>".
    pub unsafe fn set_cue(&self) {
        let cue = w(&tr1("Search {}", &self.t.title));
        sm(self.search, EM_SETCUEBANNER, 1, cue.as_ptr() as isize);
    }

    /// Turn the breadcrumb into an editable path (click on its empty part, Alt+D, Ctrl+L, F4).
    pub unsafe fn addr_begin_edit(&mut self) {
        if !self.addr_edit {
            self.addr_edit = true;
            let text = if is_pc(&self.t.path) { self.pc_name.clone() } else { self.t.path.clone() };
            self.sugg_mute = true;
            self.set_text(self.addr, &text);
            self.sugg_mute = false;
            self.place_addr_edit();
            let _ = ShowWindow(self.addr, SW_SHOW);
            let _ = InvalidateRect(Some(self.hwnd), Some(&self.lay.nav), false);
        }
        self.focus_edit(self.addr);
    }

    pub unsafe fn addr_end_edit(&mut self) {
        self.sugg_hide();
        if self.addr_edit {
            self.addr_edit = false;
            let _ = ShowWindow(self.addr, SW_HIDE);
            let _ = InvalidateRect(Some(self.hwnd), Some(&self.lay.nav), false);
        }
    }
}
