//! Custom-drawn list (Processes / Startup / Services) and the window chrome
//! (menu strip, tabs, filter box frame, status bar). Plain GDI, double-buffered.
use crate::sys::Proc;
use crate::util::{cell_text, fmt_bytes, fmt_rate, frame, heat_cpu, heat_io, heat_mem, line_h, txt};
use crate::{svc, App, T_PERF, T_PROC, T_START, T_SVC};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::Controls::SetScrollInfo;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use gcore::windows::Win32::UI::Shell::ExtractIconExW;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{blend, client, fill, pcw, rect, w};
use std::collections::HashMap;
use std::fmt::Write;

pub struct Col {
    pub title: &'static str,
    /// Width at 96 dpi; 0 = share the remaining space.
    pub w: i32,
    pub right: bool,
}

const fn col(title: &'static str, w: i32, right: bool) -> Col {
    Col { title, w, right }
}

static PROC_COLS: [Col; 8] = [
    col("Name", 0, false),
    col("PID", 64, true),
    col("Status", 100, false),
    col("User", 100, false),
    col("CPU", 72, true),
    col("Memory", 96, true),
    col("Disk I/O", 96, true),
    col("Threads", 70, true),
];
static START_COLS: [Col; 4] = [col("Name", 0, false), col("Status", 90, false), col("Location", 190, false), col("Command", 0, false)];
static SVC_COLS: [Col; 4] = [col("Name", 240, false), col("Description", 0, false), col("Status", 100, false), col("PID", 70, true)];

pub const MAX_COLS: usize = 8;
pub const TABS: [&str; 4] = ["Processes", "Performance", "Startup", "Services"];
pub const MENUS: [&str; 3] = ["File", "Options", "View"];
pub const TRIM_LABEL: &str = "Trim memory of all processes";
pub const SECTIONS: [&str; 3] = ["Apps", "Background processes", "Windows processes"];

pub fn cols(tab: usize) -> &'static [Col] {
    match tab {
        T_PROC => &PROC_COLS,
        T_START => &START_COLS,
        T_SVC => &SVC_COLS,
        _ => &[],
    }
}

// ----- rows of the Processes tab -----

pub const K_SECTION: u8 = 0;
pub const K_GROUP: u8 = 1;
pub const K_PROC: u8 = 2;
pub const K_WIN: u8 = 3;
const KEY_SECTION: u64 = 1 << 60;
const KEY_GROUP: u64 = 2 << 60;
const KEY_WIN: u64 = 3 << 60;
const KEY_MASK: u64 = (1 << 60) - 1;

/// One display row of the Processes tab. `ix` indexes `Sampler::procs` (group = its first
/// process, proc) or `App::wins` (window); a section stores its category in `cat`.
#[derive(Clone, Copy, Default)]
pub struct PRow {
    pub kind: u8,
    pub indent: u8,
    /// 0 apps, 1 background, 2 Windows processes.
    pub cat: u8,
    pub expandable: bool,
    pub expanded: bool,
    pub suspended: bool,
    pub key: u64,
    pub gid: u64,
    pub ix: u32,
    pub pid: u32,
    pub count: u32,
    pub cpu: f32,
    pub mem: u64,
    pub io: f64,
    pub threads: u32,
}

impl PRow {
    fn proc(p: &Proc, ix: u32, indent: u8) -> PRow {
        PRow { kind: K_PROC, indent, key: p.pid as u64, gid: p.gid, ix, pid: p.pid, count: 1, cpu: p.cpu, mem: p.mem, io: p.io, threads: p.threads, suspended: p.suspended, ..Default::default() }
    }
}

/// Icon cache as one off-screen strip: every icon is rendered once on each row background
/// (normal / hover / selected) and then painted with a plain BitBlt. Alpha-blending 25 HICONs
/// per refresh was the most expensive part of drawing the list; the HICONs are not kept.
pub struct Icons {
    map: HashMap<String, i32>,
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    cap: i32,
    n: i32,
    size: i32,
    bgs: [COLORREF; 3],
}

impl Icons {
    pub fn new() -> Icons {
        Icons { map: HashMap::new(), dc: HDC::default(), bmp: HBITMAP::default(), old: HGDIOBJ::default(), cap: 0, n: 0, size: 0, bgs: [COLORREF(0); 3] }
    }

    /// Drop everything (theme or DPI change); icons are extracted again on demand.
    pub unsafe fn reset(&mut self) {
        if !self.dc.is_invalid() {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
        self.dc = HDC::default();
        self.map.clear();
        self.n = 0;
        self.cap = 0;
    }

    unsafe fn new_strip(&self, cap: i32) -> HBITMAP {
        let screen = GetDC(None);
        let bmp = CreateCompatibleBitmap(screen, cap * self.size, 3 * self.size);
        ReleaseDC(None, screen);
        bmp
    }

    unsafe fn render(&mut self, icon: HICON) -> i32 {
        let slot = self.n;
        for (k, bg) in self.bgs.iter().enumerate() {
            let (x, y) = (slot * self.size, k as i32 * self.size);
            fill(self.dc, &rect(x, y, x + self.size, y + self.size), *bg);
            let _ = DrawIconEx(self.dc, x, y, icon, self.size, self.size, 0, None, DI_NORMAL);
        }
        self.n += 1;
        slot
    }

    /// Make the strip match the icon size and the three row backgrounds. Slot 0 = generic icon.
    pub unsafe fn ensure(&mut self, size: i32, bgs: [COLORREF; 3]) {
        if !self.dc.is_invalid() && self.size == size && self.bgs == bgs {
            return;
        }
        self.reset();
        self.size = size.max(1);
        self.bgs = bgs;
        self.cap = 64;
        self.dc = CreateCompatibleDC(None);
        self.bmp = self.new_strip(self.cap);
        self.old = SelectObject(self.dc, self.bmp.into());
        let generic = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        self.render(generic);
    }

    /// Strip slot for a file's small icon. `shell` uses SHGetFileInfo (shortcuts), else the exe resource.
    pub unsafe fn slot(&mut self, path: &str, shell: bool) -> i32 {
        if path.is_empty() || self.dc.is_invalid() {
            return 0;
        }
        if let Some(&i) = self.map.get(path) {
            return i;
        }
        let icon = if shell {
            gcore::icon_for(path, true)
        } else {
            let mut small = HICON::default();
            let p = w(path);
            ExtractIconExW(pcw(&p), 0, None, Some(&mut small), 1);
            small
        };
        let mut slot = 0;
        if !icon.is_invalid() {
            if self.n == self.cap {
                if self.cap >= 1024 {
                    // Very long session: start over instead of growing without bound.
                    let (size, bgs) = (self.size, self.bgs);
                    self.reset();
                    self.ensure(size, bgs);
                } else {
                    let bigger = self.new_strip(self.cap * 2);
                    let tmp = CreateCompatibleDC(None);
                    let old = SelectObject(tmp, bigger.into());
                    let _ = BitBlt(tmp, 0, 0, self.cap * self.size, 3 * self.size, Some(self.dc), 0, 0, SRCCOPY);
                    SelectObject(tmp, old);
                    let _ = DeleteDC(tmp);
                    SelectObject(self.dc, bigger.into());
                    let _ = DeleteObject(self.bmp.into());
                    self.bmp = bigger;
                    self.cap *= 2;
                }
            }
            slot = self.render(icon);
            let _ = DestroyIcon(icon);
        }
        self.map.insert(path.to_string(), slot);
        slot
    }

    /// Paint a slot; `variant` 0 = normal row, 1 = hovered, 2 = selected.
    pub unsafe fn draw(&self, dc: HDC, x: i32, y: i32, slot: i32, variant: i32) {
        let _ = BitBlt(dc, x, y, self.size, self.size, Some(self.dc), slot * self.size, variant * self.size, SRCCOPY);
    }
}

impl App {
    pub fn s(&self, v: i32) -> i32 {
        gcore::sc(self.hwnd, v)
    }
    pub fn header_h(&self) -> i32 {
        self.s(if self.tab == T_PROC { 46 } else { 30 })
    }
    pub fn row_h(&self) -> i32 {
        self.s(24)
    }
    pub fn visible_rows(&self) -> i32 {
        ((client(self.view).bottom - self.header_h()) / self.row_h().max(1)).max(1)
    }
    /// Processes tab sorted by name = sectioned / grouped view, like Windows 10.
    pub fn grouped(&self) -> bool {
        self.sort[T_PROC].0 == 0
    }

    // ----- chrome geometry -----
    pub fn menu_h(&self) -> i32 {
        self.s(26)
    }
    pub fn tabs_h(&self) -> i32 {
        self.s(36)
    }
    pub fn status_h(&self) -> i32 {
        self.s(26)
    }
    pub fn menu_rect(&self, i: usize) -> RECT {
        const X: [i32; 4] = [4, 48, 114, 162];
        rect(self.s(X[i]), 0, self.s(X[i + 1]), self.menu_h())
    }
    pub fn tab_rect(&self, i: usize) -> RECT {
        let x = self.s(4 + 112 * i as i32);
        rect(x, self.menu_h(), x + self.s(112), self.menu_h() + self.tabs_h())
    }
    pub fn edit_box(&self) -> RECT {
        let cr = client(self.hwnd);
        let right = cr.right - self.s(10);
        rect(right - self.s(230), self.menu_h() + self.s(6), right, self.menu_h() + self.tabs_h() - self.s(6))
    }
    pub fn trim_rect(&self) -> RECT {
        let cr = client(self.hwnd);
        rect(cr.right - self.s(216), cr.bottom - self.status_h() + self.s(3), cr.right - self.s(6), cr.bottom - self.s(3))
    }
    pub fn status_rect(&self) -> RECT {
        let cr = client(self.hwnd);
        rect(0, cr.bottom - self.status_h(), cr.right, cr.bottom)
    }
    /// Width of the expand chevron slot in front of grouped process rows.
    pub fn chevron_w(&self) -> i32 {
        self.s(16)
    }

    // ----- list model -----
    pub fn data_len(&self, tab: usize) -> usize {
        match tab {
            T_PROC => self.prows.len(),
            T_START => self.startup.len(),
            T_SVC => self.services.len(),
            _ => 0,
        }
    }

    /// Stable identity of a row: the row key for processes, else the data index.
    pub fn key_of(&self, tab: usize, idx: u32) -> u64 {
        if tab == T_PROC {
            self.prows.get(idx as usize).map(|r| r.key).unwrap_or(u64::MAX)
        } else {
            idx as u64
        }
    }

    pub fn sel_pos(&self) -> Option<usize> {
        let key = self.sel[self.tab]?;
        self.order[self.tab].iter().position(|&i| self.key_of(self.tab, i) == key)
    }

    /// The selected row of the Processes tab.
    pub fn sel_row(&self) -> Option<PRow> {
        let key = self.sel[T_PROC]?;
        self.prows.iter().find(|r| r.key == key).copied()
    }

    /// Left/right edge of every column for a list `width` pixels wide.
    pub fn col_xs(&self, width: i32) -> [(i32, i32); MAX_COLS] {
        let cs = cols(self.tab);
        let fixed: i32 = cs.iter().map(|c| self.s(c.w)).sum();
        let nflex = cs.iter().filter(|c| c.w == 0).count().max(1) as i32;
        let flex = ((width - fixed) / nflex).max(self.s(150));
        let mut out = [(0, 0); MAX_COLS];
        let mut x = 0;
        for (i, c) in cs.iter().enumerate() {
            let cw = if c.w == 0 { flex } else { self.s(c.w) };
            out[i] = (x, x + cw);
            x += cw;
        }
        out
    }

    fn proc_cell(&self, r: &PRow, c: usize, out: &mut String) {
        match r.kind {
            K_SECTION => {
                if c == 0 {
                    let _ = write!(out, "{} ({})", SECTIONS[(r.cat as usize).min(2)], r.count);
                }
            }
            K_WIN => {
                let Some(win) = self.wins.get(r.ix as usize) else { return };
                match c {
                    0 => out.push_str(&win.title),
                    2 if win.hung => out.push_str("Not responding"),
                    _ => {}
                }
            }
            _ => {
                let Some(p) = self.smp.procs.get(r.ix as usize) else { return };
                match c {
                    0 => {
                        out.push_str(&p.name);
                        if r.count > 1 {
                            let _ = write!(out, " ({})", r.count);
                        }
                    }
                    1 => {
                        if r.count == 1 {
                            let _ = write!(out, "{}", p.pid);
                        }
                    }
                    2 => {
                        if r.suspended {
                            out.push_str("Suspended")
                        }
                    }
                    3 => out.push_str(&p.user),
                    4 => {
                        if r.cpu < 0.05 {
                            out.push_str("0%")
                        } else {
                            let _ = write!(out, "{:.1}%", r.cpu);
                        }
                    }
                    5 => out.push_str(&fmt_bytes(r.mem)),
                    6 => out.push_str(&fmt_rate(r.io)),
                    _ => {
                        let _ = write!(out, "{}", r.threads);
                    }
                }
            }
        }
    }

    pub fn cell(&self, tab: usize, idx: usize, c: usize, out: &mut String) {
        match tab {
            T_PROC => {
                if let Some(r) = self.prows.get(idx) {
                    self.proc_cell(r, c, out);
                }
            }
            T_START => {
                let Some(e) = self.startup.get(idx) else { return };
                match c {
                    0 => out.push_str(&e.name),
                    1 => out.push_str(if e.enabled { "Enabled" } else { "Disabled" }),
                    2 => out.push_str(e.loc),
                    _ => out.push_str(&e.cmd),
                }
            }
            T_SVC => {
                let Some(v) = self.services.get(idx) else { return };
                match c {
                    0 => out.push_str(&v.name),
                    1 => out.push_str(&v.display),
                    2 => out.push_str(svc::state_name(v.state)),
                    _ => {
                        if v.pid != 0 {
                            let _ = write!(out, "{}", v.pid);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Build the Processes rows: flat when sorted by a value column, sectioned and grouped by name.
    fn rebuild_procs(&mut self) {
        let (scol, desc) = self.sort[T_PROC];
        let f = self.filter.as_str();
        let ps = &self.smp.procs;
        let mut pidbuf = String::new();
        let mut v: Vec<u32> = (0..ps.len() as u32)
            .filter(|&i| {
                let p = &ps[i as usize];
                if p.pid == 0 {
                    return false;
                }
                if f.is_empty() || p.lname.contains(f) {
                    return true;
                }
                pidbuf.clear();
                let _ = write!(pidbuf, "{}", p.pid);
                pidbuf == f
            })
            .collect();
        let mut rows: Vec<PRow> = Vec::with_capacity(v.len() + 8);
        if scol != 0 {
            v.sort_unstable_by(|&x, &y| {
                let (a, b) = (&ps[x as usize], &ps[y as usize]);
                let o = match scol {
                    1 => a.pid.cmp(&b.pid),
                    2 => a.suspended.cmp(&b.suspended),
                    3 => a.user.cmp(&b.user),
                    4 => a.cpu.partial_cmp(&b.cpu).unwrap_or(std::cmp::Ordering::Equal),
                    5 => a.mem.cmp(&b.mem),
                    6 => a.io.partial_cmp(&b.io).unwrap_or(std::cmp::Ordering::Equal),
                    _ => a.threads.cmp(&b.threads),
                };
                let o = if desc { o.reverse() } else { o };
                o.then(a.pid.cmp(&b.pid))
            });
            rows.extend(v.iter().map(|&i| PRow::proc(&ps[i as usize], i, 0)));
        } else {
            // Processes of the same executable are adjacent after this sort.
            v.sort_unstable_by_key(|&i| (ps[i as usize].gid, ps[i as usize].pid));
            let owns_window = |pid: u32| self.wins.iter().any(|w| w.pid == pid);
            let mut groups: Vec<(usize, usize, PRow)> = Vec::new();
            let mut i = 0;
            while i < v.len() {
                let first = &ps[v[i] as usize];
                let mut r = PRow { kind: K_GROUP, key: KEY_GROUP | (first.gid & KEY_MASK), gid: first.gid, ix: v[i], pid: first.pid, suspended: true, cat: 1, ..Default::default() };
                let mut has_win = false;
                let mut j = i;
                while j < v.len() && ps[v[j] as usize].gid == first.gid {
                    let p = &ps[v[j] as usize];
                    r.cpu += p.cpu;
                    r.mem += p.mem;
                    r.io += p.io;
                    r.threads += p.threads;
                    r.suspended &= p.suspended;
                    has_win |= owns_window(p.pid);
                    j += 1;
                }
                r.count = (j - i) as u32;
                r.cat = if has_win {
                    0
                } else if first.system {
                    2
                } else {
                    1
                };
                groups.push((i, j, r));
                i = j;
            }
            groups.sort_by(|a, b| {
                let (pa, pb) = (&ps[a.2.ix as usize], &ps[b.2.ix as usize]);
                let o = pa.lname.cmp(&pb.lname);
                let o = if desc { o.reverse() } else { o };
                a.2.cat.cmp(&b.2.cat).then(o).then(a.2.gid.cmp(&b.2.gid))
            });
            let mut cat = u8::MAX;
            for (start, end, row) in &groups {
                if row.cat != cat {
                    cat = row.cat;
                    let n = groups.iter().filter(|g| g.2.cat == cat).count() as u32;
                    rows.push(PRow { kind: K_SECTION, cat, count: n, key: KEY_SECTION | cat as u64, ..Default::default() });
                }
                let members = &v[*start..*end];
                let is_member = |pid: u32| members.iter().any(|&m| ps[m as usize].pid == pid);
                if cat != 0 && members.len() == 1 {
                    rows.push(PRow::proc(&ps[members[0] as usize], members[0], 0));
                    continue;
                }
                let mut r = *row;
                r.expandable = members.len() > 1 || self.wins.iter().any(|w| is_member(w.pid));
                r.expanded = r.expandable && self.expanded.contains(&r.key);
                rows.push(r);
                if r.expanded {
                    for (wi, win) in self.wins.iter().enumerate() {
                        if is_member(win.pid) {
                            rows.push(PRow { kind: K_WIN, indent: 1, cat, key: KEY_WIN | (win.hwnd as u64 & KEY_MASK), gid: r.gid, ix: wi as u32, pid: win.pid, ..Default::default() });
                        }
                    }
                    if members.len() > 1 {
                        rows.extend(members.iter().map(|&m| PRow::proc(&ps[m as usize], m, 1)));
                    }
                }
            }
        }
        self.order[T_PROC].clear();
        self.order[T_PROC].extend(0..rows.len() as u32);
        self.prows = rows;
    }

    /// Re-apply filter and sort for a tab, then fix selection and scroll range.
    pub fn rebuild(&mut self, tab: usize) {
        if tab == T_PERF {
            return;
        }
        if tab == T_PROC {
            self.rebuild_procs();
        } else {
            let (scol, desc) = self.sort[tab];
            let f = self.filter.as_str();
            let n = self.data_len(tab);
            let other = if tab == T_START { 3 } else { 1 };
            let mut keys: Vec<(String, u32, u32)> = Vec::with_capacity(n);
            let mut s = String::new();
            for i in 0..n {
                if !f.is_empty() {
                    s.clear();
                    self.cell(tab, i, 0, &mut s);
                    s.push('\n');
                    self.cell(tab, i, other, &mut s);
                    if !s.to_lowercase().contains(f) {
                        continue;
                    }
                }
                s.clear();
                self.cell(tab, i, scol, &mut s);
                let num = if tab == T_SVC && scol == 3 { self.services[i].pid } else { 0 };
                keys.push((s.to_lowercase(), num, i as u32));
            }
            keys.sort_by(|a, b| {
                let o = a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0));
                let o = if desc { o.reverse() } else { o };
                o.then(a.2.cmp(&b.2))
            });
            self.order[tab] = keys.into_iter().map(|k| k.2).collect();
        }
        if let Some(key) = self.sel[tab] {
            if !self.order[tab].iter().any(|&i| self.key_of(tab, i) == key) {
                self.sel[tab] = None;
            }
        }
        if tab == self.tab {
            self.update_scroll();
        }
    }

    pub fn update_scroll(&mut self) {
        let tab = self.tab;
        let n = if tab == T_PERF { 0 } else { self.order[tab].len() as i32 };
        let vis = self.visible_rows();
        let top = self.top[tab].clamp(0, (n - vis).max(0));
        self.top[tab] = top;
        // Touch the scroll bar only when something changed (it repaints the non-client area).
        if self.scroll_state == (n, vis, top) {
            return;
        }
        self.scroll_state = (n, vis, top);
        let si = SCROLLINFO {
            cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMin: 0,
            nMax: (n - 1).max(0),
            nPage: vis as u32,
            nPos: top,
            nTrackPos: 0,
        };
        unsafe {
            SetScrollInfo(self.view, SB_VERT, &si, true);
        }
    }

    pub fn set_top(&mut self, top: i32) {
        let old = self.top[self.tab];
        self.top[self.tab] = top;
        self.update_scroll();
        if self.top[self.tab] != old {
            unsafe {
                let _ = InvalidateRect(Some(self.view), None, false);
            }
        }
    }
}

const CELL: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_SINGLELINE.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0);
const GLYPH: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_SINGLELINE.0 | DT_VCENTER.0 | DT_CENTER.0);

pub unsafe fn paint_list(a: &mut App, dc: HDC, rc: RECT) {
    let th = a.th;
    let tab = a.tab;
    fill(dc, &rc, th.bg);
    let (hh, rh) = (a.header_h(), a.row_h());
    let cs = cols(tab);
    let xs = a.col_xs(rc.right);
    let pad = a.s(8);
    let isz = a.s(16);
    let chev = if tab == T_PROC && a.grouped() { a.chevron_w() } else { 0 };
    let total_mem = a.perf.mem.total;
    let n = a.order[tab].len() as i32;
    let top = a.top[tab];
    let sel = a.sel[tab];
    let section_fg = blend(th.text, th.accent, 150);
    let mut s = String::with_capacity(64);
    SelectObject(dc, a.f.bold.into());
    let lh_bold = line_h(dc);
    SelectObject(dc, a.f.ui.into());
    let lh_ui = line_h(dc);
    let cw = a.s(9);
    let mut cur_font = a.f.ui;
    a.icons.ensure(isz, [th.bg, th.hover, th.sel]);

    let mut vi = 0;
    loop {
        let i = top + vi;
        let y = hh + vi * rh;
        if i >= n || y >= rc.bottom {
            break;
        }
        vi += 1;
        let idx = a.order[tab][i as usize];
        let selected = sel == Some(a.key_of(tab, idx));
        let (row_bg, variant) = if selected {
            (th.sel, 2)
        } else if a.hover == i {
            (th.hover, 1)
        } else {
            (th.bg, 0)
        };
        if variant != 0 {
            fill(dc, &rect(0, y, rc.right, y + rh), row_bg);
        }
        let mut fg = th.text;
        let mut icon = 0i32;
        let mut has_icon = tab != T_SVC;
        let mut indent = 0;
        let mut font = a.f.ui;
        let mut prow = PRow::default();
        match tab {
            T_PROC => {
                prow = a.prows.get(idx as usize).copied().unwrap_or_default();
                indent = chev + prow.indent as i32 * a.s(20);
                match prow.kind {
                    K_SECTION => {
                        fg = section_fg;
                        font = a.f.bold;
                        has_icon = false;
                        indent = 0;
                    }
                    _ => {
                        if prow.suspended {
                            fg = th.dim;
                        }
                        if prow.kind != K_WIN {
                            let heat = [heat_cpu(prow.cpu), heat_mem(prow.mem, total_mem), heat_io(prow.io)];
                            for (k, t) in heat.iter().enumerate() {
                                let (x0, x1) = xs[4 + k];
                                fill(dc, &rect(x0, y, x1 - 1, y + rh - 1), blend(row_bg, th.heat, *t));
                            }
                        }
                        // A window row shows the icon of the process that owns it.
                        let owner = if prow.kind == K_WIN { a.smp.find(prow.pid) } else { a.smp.procs.get(prow.ix as usize) };
                        if let Some(p) = owner {
                            icon = a.icons.slot(&p.path, false);
                        }
                    }
                }
            }
            T_START => {
                if let Some(e) = a.startup.get(idx as usize) {
                    if !e.enabled {
                        fg = th.dim;
                    }
                    icon = a.icons.slot(&e.path, true);
                }
            }
            _ => {
                if a.services.get(idx as usize).map(|v| v.state != 4).unwrap_or(false) {
                    fg = th.dim;
                }
            }
        }
        for (c, cdef) in cs.iter().enumerate() {
            let (mut x0, x1) = xs[c];
            if c == 0 {
                if prow.kind == K_GROUP && prow.expandable {
                    SelectObject(dc, a.f.icon.into());
                    cur_font = a.f.icon;
                    let glyph = if prow.expanded { "\u{E70D}" } else { "\u{E76C}" };
                    txt(dc, glyph, &rect(x0 + a.s(4), y, x0 + a.s(4) + chev, y + rh), th.dim, GLYPH);
                }
                x0 += indent;
                if has_icon {
                    a.icons.draw(dc, x0 + pad, y + (rh - isz) / 2, icon, variant);
                    x0 += isz + pad;
                }
            }
            s.clear();
            a.cell(tab, idx as usize, c, &mut s);
            if s.is_empty() {
                continue;
            }
            if cur_font != font {
                cur_font = font;
                SelectObject(dc, font.into());
            }
            let right = if c == 0 && prow.kind == K_SECTION { rc.right } else { x1 };
            let lh = if font == a.f.bold { lh_bold } else { lh_ui };
            cell_text(dc, &s, &rect(x0 + pad, y, right - pad, y + rh), fg, cdef.right, lh, cw);
        }
    }

    // Header (drawn last so it covers a partially scrolled row).
    fill(dc, &rect(0, 0, rc.right, hh), th.panel);
    let (scol, desc) = a.sort[tab];
    let title_top = if tab == T_PROC { hh - a.s(22) } else { 0 };
    for (c, cdef) in cs.iter().enumerate() {
        let (x0, x1) = xs[c];
        let active = c == scol;
        if active {
            // The sorted column: lighter cell, accent underline, accent arrow, bright bold title.
            fill(dc, &rect(x0, 0, x1, hh), blend(th.panel, th.text, 26));
            fill(dc, &rect(x0, hh - a.s(3), x1, hh), th.accent);
        }
        if c > 0 {
            fill(dc, &rect(x0 - 1, a.s(6), x0, hh - a.s(6)), th.line);
        }
        SelectObject(dc, if active { a.f.bold.into() } else { a.f.ui.into() });
        let fmt = if cdef.right { CELL | DT_RIGHT } else { CELL };
        txt(dc, cdef.title, &rect(x0 + pad, title_top, x1 - pad, hh - a.s(2)), if active { th.text } else { th.dim }, fmt);
        if tab == T_PROC && (c == 4 || c == 5) {
            s.clear();
            let v = if c == 4 { a.perf.cpu } else { a.perf.mem.pct() };
            let _ = write!(s, "{:.0}%", v);
            SelectObject(dc, a.f.big.into());
            txt(dc, &s, &rect(x0 + pad, a.s(2), x1 - pad, title_top + a.s(2)), th.text, CELL | DT_RIGHT);
        }
        if active {
            SelectObject(dc, a.f.icon.into());
            let glyph = if desc { "\u{E70D}" } else { "\u{E70E}" };
            // Top centre like Windows 10; beside the big total on the CPU / Memory columns.
            let ar = if tab == T_PROC && (c == 4 || c == 5) { rect(x0 + a.s(4), a.s(3), x0 + a.s(20), a.s(17)) } else { rect(x0, a.s(1), x1, a.s(13)) };
            txt(dc, glyph, &ar, th.accent, GLYPH);
        }
    }
    fill(dc, &rect(0, hh - 1, rc.right, hh), if scol < cs.len() { blend(th.line, th.accent, 60) } else { th.line });
}

/// `clip` = the invalid rectangle: a status-bar refresh skips the menu and tab strips.
pub unsafe fn paint_chrome(a: &App, dc: HDC, rc: RECT, clip: RECT) {
    let th = a.th;
    fill(dc, &clip, th.panel);
    if clip.top >= a.status_rect().top {
        return paint_status(a, dc, rc);
    }

    SelectObject(dc, a.f.ui.into());
    for (i, name) in MENUS.iter().enumerate() {
        let r = a.menu_rect(i);
        if a.hot == i as i32 {
            fill(dc, &r, th.hover);
        }
        txt(dc, name, &r, th.text, GLYPH);
    }

    for (i, name) in TABS.iter().enumerate() {
        let r = a.tab_rect(i);
        let active = i == a.tab;
        if a.hot == 10 + i as i32 && !active {
            fill(dc, &r, th.hover);
        }
        SelectObject(dc, if active { a.f.bold.into() } else { a.f.ui.into() });
        txt(dc, name, &r, if active { th.text } else { th.dim }, GLYPH);
        if active {
            fill(dc, &rect(r.left + a.s(12), r.bottom - a.s(3), r.right - a.s(12), r.bottom), th.accent);
        }
    }
    let y = a.menu_h() + a.tabs_h();
    fill(dc, &rect(0, y, rc.right, y + 1), th.line);

    if a.tab != T_PERF {
        let b = a.edit_box();
        fill(dc, &b, th.bg);
        frame(dc, &b, if GetFocus() == a.edit { th.accent } else { th.line });
    }
    paint_status(a, dc, rc);
}

unsafe fn paint_status(a: &App, dc: HDC, rc: RECT) {
    let th = a.th;
    let sr = a.status_rect();
    fill(dc, &rect(0, sr.top, rc.right, sr.top + 1), th.line);
    let m = &a.perf.mem;
    let mut s = format!("Processes: {}      CPU: {:.0}%      Memory: {:.0}% ({} / {})", m.procs, a.perf.cpu, m.pct(), fmt_bytes(m.used()), fmt_bytes(m.total));
    if a.interval == 0 {
        s.push_str("      Paused");
    }
    if !a.msg.is_empty() {
        s.push_str("      ");
        s.push_str(&a.msg);
    }
    let tr = a.trim_rect();
    SelectObject(dc, a.f.ui.into());
    txt(dc, &s, &rect(a.s(10), sr.top + 1, tr.left - a.s(10), sr.bottom), th.dim, CELL);
    if a.hot == 20 {
        fill(dc, &tr, th.hover);
    }
    frame(dc, &tr, th.line);
    SelectObject(dc, a.f.small.into());
    txt(dc, TRIM_LABEL, &tr, th.text, GLYPH);
}
