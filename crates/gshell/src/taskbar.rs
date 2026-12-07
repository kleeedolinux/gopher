//! The taskbar: Start button, running-window buttons, tray icons, clock, show-desktop.
use crate::tray::{self, TrayIcon};
use crate::ui::*;
use crate::{desktop, startmenu};
use gcore::windows::core::PCWSTR;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, DATE_LONGDATE, DATE_SHORTDATE, TIME_NOSECONDS};
use gcore::windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use gcore::windows::Win32::UI::Controls::*;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{fill, pcw, rect, sc, text, w, Paint};

pub const WM_STARTKEY: u32 = WM_APP + 1;
pub const TITLE: &str = "GopherTaskbar";

const HK_FILES: i32 = 1;
const HK_RUN: i32 = 2;
const HK_DESK: i32 = 3;
const HK_UP: i32 = 4;
const HK_DOWN: i32 = 5;
const HK_LEFT: i32 = 6;
const HK_RIGHT: i32 = 7;
const HK_SETTINGS: i32 = 8;
const HK_MIN: i32 = 9;
const HK_SNAP_FULL: i32 = 10;
const HK_SNAP_REGION: i32 = 11;
const HK_SNAP_WINDOW: i32 = 12;
const HK_WINX: i32 = 13;

struct Task {
    hwnd: HWND,
    icon: HICON,
    /// Grouping key: the owning executable's path (lowercase).
    key: String,
}

#[derive(PartialEq, Clone, Copy, Debug)]
enum Hit {
    None,
    Start,
    Task(usize),
    Tray(usize),
    Net,
    Vol,
    Clock,
    Desk,
}

pub struct Tb {
    pub hwnd: HWND,
    pub shell_mode: bool,
    tasks: Vec<Task>,
    /// Task indices grouped by application, in order of first appearance.
    groups: Vec<Vec<usize>>,
    ticks: u32,
    tray: Vec<TrayIcon>,
    hover: Hit,
    active: HWND,
    fullscreen: bool,
    clock_t: String,
    clock_d: String,
    f_text: HFONT,
    f_glyph: HFONT,
    tip: HWND,
    tipbuf: Vec<u16>,
    shellhook: u32,
    min_all: Vec<HWND>,
    tracking: bool,
}

static mut TB: Option<Tb> = None;

pub fn st() -> &'static mut Tb {
    unsafe { (*std::ptr::addr_of_mut!(TB)).as_mut().expect("taskbar state") }
}
fn try_st() -> Option<&'static mut Tb> {
    unsafe { (*std::ptr::addr_of_mut!(TB)).as_mut() }
}

struct Layout {
    start: RECT,
    tasks_x: i32,
    task_w: i32,
    tray_x: i32,
    cell: i32,
    net: RECT,
    vol: RECT,
    clock: RECT,
    desk: RECT,
}

impl Tb {
    fn visible_tray(&self) -> Vec<usize> {
        self.tray.iter().enumerate().filter(|(_, i)| !i.hidden && !i.icon.is_invalid()).map(|(i, _)| i).collect()
    }

    fn layout(&self) -> Layout {
        let rc = gcore::client(self.hwnd);
        let s = |v| sc(self.hwnd, v);
        let (h, wd) = (rc.bottom, rc.right);
        let desk = rect(wd - s(6), 0, wd, h);
        let clock = rect(desk.left - s(82), 0, desk.left, h);
        let cell = s(24);
        let vol = rect(clock.left - cell, 0, clock.left, h);
        let net = rect(vol.left - cell, 0, vol.left, h);
        let tray_x = net.left - cell * self.visible_tray().len() as i32 - s(4);
        let start = rect(0, 0, s(48), h);
        let avail = (tray_x - start.right - s(8)).max(0);
        let n = self.groups.len().max(1) as i32;
        let task_w = s(48).min(avail / n).max(1);
        Layout { start, tasks_x: start.right, task_w, tray_x, cell, net, vol, clock, desk }
    }

    fn hit(&self, x: i32, y: i32) -> Hit {
        let l = self.layout();
        let inr = |r: &RECT| gcore::pt_in(r, x, y);
        if inr(&l.start) {
            return Hit::Start;
        }
        if inr(&l.desk) {
            return Hit::Desk;
        }
        if inr(&l.clock) {
            return Hit::Clock;
        }
        if inr(&l.vol) {
            return Hit::Vol;
        }
        if inr(&l.net) {
            return Hit::Net;
        }
        if x >= l.tray_x && x < l.net.left {
            let i = ((x - l.tray_x) / l.cell) as usize;
            let vis = self.visible_tray();
            return vis.get(i).map(|&k| Hit::Tray(k)).unwrap_or(Hit::None);
        }
        if x >= l.tasks_x {
            let i = ((x - l.tasks_x) / l.task_w) as usize;
            if i < self.groups.len() {
                return Hit::Task(i);
            }
        }
        Hit::None
    }

    fn tip_text(&self, h: Hit) -> String {
        match h {
            Hit::Start => "Start".into(),
            Hit::Task(i) => match self.groups.get(i) {
                Some(g) if g.len() == 1 => title_of(self.tasks[g[0]].hwnd),
                Some(g) => format!("{} ({} windows)", app_name(&self.tasks[g[0]].key), g.len()),
                None => String::new(),
            },
            Hit::Tray(i) => self.tray.get(i).map(|t| t.tip.clone()).unwrap_or_default(),
            Hit::Net => "Network".into(),
            Hit::Vol => "Volume (scroll to change)".into(),
            Hit::Clock => fmt_date(DATE_LONGDATE),
            Hit::Desk => "Show desktop".into(),
            Hit::None => String::new(),
        }
    }
}

fn fmt_time() -> String {
    let mut b = [0u16; 64];
    unsafe {
        GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, None, PCWSTR::null(), Some(&mut b));
    }
    gcore::from_w(&b)
}

fn fmt_date(flags: gcore::windows::Win32::Globalization::ENUM_DATE_FORMATS_FLAGS) -> String {
    let mut b = [0u16; 128];
    unsafe {
        GetDateFormatEx(PCWSTR::null(), flags, None, PCWSTR::null(), Some(&mut b), PCWSTR::null());
    }
    gcore::from_w(&b)
}

// ---------- window list ----------

unsafe fn is_task(h: HWND, me: HWND) -> bool {
    if h == me || !IsWindowVisible(h).as_bool() || GetWindowTextLengthW(h) == 0 {
        return false;
    }
    let ex = WINDOW_EX_STYLE(GetWindowLongW(h, GWL_EXSTYLE) as u32);
    let app = ex.contains(WS_EX_APPWINDOW);
    if ex.contains(WS_EX_TOOLWINDOW) || (ex.contains(WS_EX_NOACTIVATE) && !app) {
        return false;
    }
    if let Ok(owner) = GetWindow(h, GW_OWNER) {
        if !owner.is_invalid() && !app {
            return false;
        }
    }
    let mut cloaked = 0u32;
    let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4);
    if cloaked != 0 {
        return false;
    }
    !matches!(
        class_of(h).as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "GopherStart" | "GopherDesktop" | "Windows.UI.Core.CoreWindow"
    )
}

/// Full path of the executable that owns a window (lowercase); "pid:N" if inaccessible.
unsafe fn exe_of(h: HWND) -> String {
    let mut pid = 0u32;
    GetWindowThreadProcessId(h, Some(&mut pid));
    let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return format!("pid:{pid}") };
    let mut buf = [0u16; 520];
    let mut n = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, gcore::windows::core::PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
    let _ = CloseHandle(p);
    if ok {
        String::from_utf16_lossy(&buf[..n as usize]).to_lowercase()
    } else {
        format!("pid:{pid}")
    }
}

/// Executable path -> bare app name ("notepad").
fn app_name(key: &str) -> String {
    let f = key.rsplit('\\').next().unwrap_or(key);
    f.strip_suffix(".exe").unwrap_or(f).to_string()
}

unsafe fn window_icon(h: HWND) -> HICON {
    for which in [ICON_BIG, ICON_SMALL2, ICON_SMALL] {
        let mut r = 0usize;
        SendMessageTimeoutW(h, WM_GETICON, WPARAM(which as usize), LPARAM(0), SMTO_ABORTIFHUNG, 60, Some(&mut r));
        if r != 0 {
            return HICON(r as *mut _);
        }
    }
    for idx in [GCLP_HICON, GCLP_HICONSM] {
        let r = GetClassLongPtrW(h, idx);
        if r != 0 {
            return HICON(r as *mut _);
        }
    }
    LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
}

unsafe extern "system" fn enum_cb(h: HWND, lp: LPARAM) -> gcore::windows::core::BOOL {
    let (list, me) = &mut *(lp.0 as *mut (Vec<HWND>, HWND));
    if is_task(h, *me) {
        list.push(h);
    }
    true.into()
}

/// Re-sync the task list with the real windows; repaint only when something changed.
pub unsafe fn refresh() {
    let Some(s) = try_st() else { return };
    let mut data: (Vec<HWND>, HWND) = (Vec::with_capacity(32), s.hwnd);
    let _ = EnumWindows(Some(enum_cb), LPARAM(&mut data as *mut _ as isize));
    let found = data.0;
    let mut changed = false;
    let before = s.tasks.len();
    s.tasks.retain(|t| found.contains(&t.hwnd));
    changed |= before != s.tasks.len();
    for h in found.iter().rev() {
        if !s.tasks.iter().any(|t| t.hwnd == *h) {
            s.tasks.push(Task { hwnd: *h, icon: window_icon(*h), key: exe_of(*h) });
            changed = true;
        }
    }
    if changed {
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for (i, t) in s.tasks.iter().enumerate() {
            match groups.iter_mut().find(|g| s.tasks[g[0]].key == t.key) {
                Some(g) => g.push(i),
                None => groups.push(vec![i]),
            }
        }
        s.groups = groups;
    }
    if !s.shell_mode {
        // Test mode: explorer owns the tray, so mirror its icons (cheap poll every 3 s).
        s.ticks += 1;
        if s.ticks % 3 == 1 {
            changed |= tray::mirror_explorer(&mut s.tray);
        }
    }
    s.min_all.retain(|h| IsWindow(Some(*h)).as_bool());
    changed |= tray::prune(&mut s.tray);

    let fg = GetForegroundWindow();
    if fg != s.active {
        s.active = fg;
        changed = true;
    }
    // Step out of the way of fullscreen apps (games, video), like the real taskbar does.
    let mut fs = false;
    if !fg.is_invalid() && fg != s.hwnd && !matches!(class_of(fg).as_str(), "Progman" | "WorkerW" | "GopherDesktop" | "GopherStart") {
        let mon = MonitorFromWindow(s.hwnd, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mut r = RECT::default();
        if GetMonitorInfoW(mon, &mut mi).as_bool() && GetWindowRect(fg, &mut r).is_ok() {
            let m = mi.rcMonitor;
            fs = r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom;
        }
    }
    if fs != s.fullscreen {
        s.fullscreen = fs;
        let z = if fs { HWND_BOTTOM } else { HWND_TOPMOST };
        let _ = SetWindowPos(s.hwnd, Some(z), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
    if changed {
        let _ = InvalidateRect(Some(s.hwnd), None, false);
    }
}

fn tick_clock(s: &mut Tb) {
    let (t, d) = (fmt_time(), fmt_date(DATE_SHORTDATE));
    if t != s.clock_t || d != s.clock_d {
        s.clock_t = t;
        s.clock_d = d;
        unsafe {
            let _ = InvalidateRect(Some(s.hwnd), None, false);
        }
    }
}

// ---------- actions ----------

pub unsafe fn toggle_desktop() {
    let s = st();
    if s.min_all.is_empty() {
        for t in &s.tasks {
            if !IsIconic(t.hwnd).as_bool() {
                let _ = ShowWindowAsync(t.hwnd, SW_SHOWMINNOACTIVE);
                s.min_all.push(t.hwnd);
            }
        }
    } else {
        for h in s.min_all.drain(..).rev() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
    }
}

unsafe fn activate_window(s: &mut Tb, h: HWND) {
    if s.active == h && !IsIconic(h).as_bool() {
        let _ = PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(SC_MINIMIZE as usize), LPARAM(0));
    } else {
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
        force_foreground(h);
    }
}

/// Screen x of a group's button and the top of the bar, for anchoring menus.
unsafe fn group_anchor(s: &Tb, i: usize) -> (i32, i32) {
    let l = s.layout();
    let mut wr = RECT::default();
    let _ = GetWindowRect(s.hwnd, &mut wr);
    (wr.left + l.tasks_x + i as i32 * l.task_w, wr.top)
}

/// Left click: one window -> activate/minimize it; several -> pick from a list of titles.
unsafe fn activate_group(s: &mut Tb, i: usize) {
    let Some(g) = s.groups.get(i).cloned() else { return };
    if g.len() == 1 {
        return activate_window(s, s.tasks[g[0]].hwnd);
    }
    let wins: Vec<HWND> = g.iter().map(|&k| s.tasks[k].hwnd).collect();
    let titles: Vec<String> = wins.iter().map(|h| title_of(*h)).collect();
    let items: Vec<(u32, &str)> = titles.iter().enumerate().map(|(n, t)| (n as u32 + 1, t.as_str())).collect();
    let (x, y) = group_anchor(s, i);
    let id = popup(s.hwnd, &items, x, y, TPM_BOTTOMALIGN);
    if id > 0 {
        let h = wins[id as usize - 1];
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
        force_foreground(h);
    }
}

unsafe fn close_window(h: HWND) {
    let _ = PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0));
}

unsafe fn task_menu(s: &mut Tb, i: usize) {
    let Some(g) = s.groups.get(i).cloned() else { return };
    let wins: Vec<HWND> = g.iter().map(|&k| s.tasks[k].hwnd).collect();
    let exe = s.tasks[g[0]].key.clone();
    let (x, y) = group_anchor(s, i);
    let h = wins[0];
    let zoomed = IsZoomed(h).as_bool();
    let name = app_name(&exe);
    let mut items: Vec<(u32, &str)> = vec![(10, name.as_str()), (0, "-")];
    if wins.len() == 1 {
        items.extend([(1, if zoomed { "Restore" } else { "Maximize" }), (2, "Minimize"), (0, "-"), (3, "Close window")]);
    } else {
        items.extend([(2, "Minimize all"), (0, "-"), (3, "Close all windows")]);
    }
    match popup(s.hwnd, &items, x, y, TPM_BOTTOMALIGN) {
        1 => {
            let _ = ShowWindowAsync(h, if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
            force_foreground(h);
        }
        2 => wins.iter().for_each(|w| {
            let _ = ShowWindowAsync(*w, SW_MINIMIZE);
        }),
        3 => wins.iter().for_each(|w| close_window(*w)),
        10 if exe.contains('\\') => {
            gcore::open(&exe); // new instance
        }
        _ => {}
    }
}

unsafe fn bar_menu(s: &mut Tb) {
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let mut wr = RECT::default();
    let _ = GetWindowRect(s.hwnd, &mut wr);
    let items = [
        (5, "Cascade windows"),
        (6, "Show windows stacked"),
        (7, "Show windows side by side"),
        (2, "Show the desktop"),
        (0, "-"),
        (1, "Task Manager"),
        (0, "-"),
        (8, "Adjust date/time"),
        (3, "Taskbar settings"),
        (4, "Exit Gopher shell"),
    ];
    match popup(s.hwnd, &items, p.x, wr.top, TPM_BOTTOMALIGN) {
        1 => {
            gcore::open("taskmgr.exe");
        }
        2 => toggle_desktop(),
        3 => {
            gcore::open("ms-settings:taskbar");
        }
        4 => crate::exit_shell(),
        5 => {
            CascadeWindows(None, CASCADE_WINDOWS_HOW(0), None, None);
        }
        6 => {
            TileWindows(None, MDITILE_HORIZONTAL, None, None);
        }
        7 => {
            TileWindows(None, MDITILE_VERTICAL, None, None);
        }
        8 => {
            gcore::open("ms-settings:dateandtime");
        }
        _ => {}
    }
}

/// Window the Win+arrow keys act on.
unsafe fn snap_target(s: &Tb) -> Option<HWND> {
    let fg = GetForegroundWindow();
    s.tasks.iter().find(|t| t.hwnd == fg).map(|t| t.hwnd)
}

unsafe fn snap_half(h: HWND, left: bool) {
    let mut wa = RECT::default();
    let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut wa as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    let _ = ShowWindow(h, SW_RESTORE);
    // Compensate for the invisible resize borders so the visible frame touches the edges.
    let (mut wr, mut fr) = (RECT::default(), RECT::default());
    let _ = GetWindowRect(h, &mut wr);
    let ok = DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut fr as *mut _ as *mut _, 16).is_ok();
    let (bl, br, bb) = if ok { (fr.left - wr.left, wr.right - fr.right, wr.bottom - fr.bottom) } else { (0, 0, 0) };
    let mid = (wa.left + wa.right) / 2;
    let (x0, x1) = if left { (wa.left, mid) } else { (mid, wa.right) };
    let _ = SetWindowPos(h, None, x0 - bl, wa.top, x1 - x0 + bl + br, wa.bottom - wa.top + bb, SWP_NOZORDER | SWP_NOACTIVATE);
}

unsafe fn on_hotkey(s: &mut Tb, id: i32) {
    match id {
        HK_FILES => open_files(&std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into())),
        HK_RUN => run_dialog(),
        HK_DESK | HK_MIN => toggle_desktop(),
        HK_SETTINGS => {
            gcore::open("ms-settings:");
        }
        HK_WINX => {
            let mut wr = RECT::default();
            let _ = GetWindowRect(s.hwnd, &mut wr);
            winx_menu(s.hwnd, wr.left, wr.top);
        }
        HK_SNAP_FULL => {
            run_sibling("gsnap.exe", "full");
        }
        HK_SNAP_REGION => {
            run_sibling("gsnap.exe", "region");
        }
        HK_SNAP_WINDOW => {
            run_sibling("gsnap.exe", "window");
        }
        HK_UP => {
            if let Some(h) = snap_target(s) {
                let _ = ShowWindowAsync(h, SW_MAXIMIZE);
            }
        }
        HK_DOWN => {
            if let Some(h) = snap_target(s) {
                let _ = ShowWindowAsync(h, if IsZoomed(h).as_bool() { SW_RESTORE } else { SW_MINIMIZE });
            }
        }
        HK_LEFT | HK_RIGHT => {
            if let Some(h) = snap_target(s) {
                snap_half(h, id == HK_LEFT);
            }
        }
        _ => {}
    }
}

fn key_tap(vk: VIRTUAL_KEY) {
    let mk = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: flags, ..Default::default() } },
    };
    unsafe {
        SendInput(&[mk(KEYBD_EVENT_FLAGS(0)), mk(KEYEVENTF_KEYUP)], std::mem::size_of::<INPUT>() as i32);
    }
}

// ---------- painting ----------

unsafe fn paint(s: &mut Tb) {
    let p = Paint::begin(s.hwnd);
    let dc = p.dc;
    let l = s.layout();
    let sx = |v| sc(s.hwnd, v);
    let h = p.rc.bottom;
    fill(dc, &p.rc, BG);
    let accent = gcore::accent();
    let accent_hi = gcore::blend(accent, FG, 110);

    // Start button: the four-pane Windows logo.
    let start_open = startmenu::is_open();
    if s.hover == Hit::Start || start_open {
        fill(dc, &l.start, BG_HOVER);
    }
    let pane = sx(7);
    let gap = sx(1).max(1);
    let (cx, cy) = ((l.start.left + l.start.right) / 2, h / 2);
    let logo = if s.hover == Hit::Start || start_open { accent_hi } else { FG };
    for (dx, dy) in [(-1, -1), (0, -1), (-1, 0), (0, 0)] {
        let x = cx + dx * (pane + gap) + if dx == 0 { gap } else { 0 };
        let y = cy + dy * (pane + gap) + if dy == 0 { gap } else { 0 };
        fill(dc, &rect(x, y, x + pane, y + pane), logo);
    }

    // Task buttons.
    let isz = sx(24).min(l.task_w - sx(4)).max(8);
    for (i, g) in s.groups.iter().enumerate() {
        let x = l.tasks_x + i as i32 * l.task_w;
        let many = g.len() > 1;
        // Grouped apps get the Win10 "stack" edge on the right.
        let body = rect(x, 0, x + l.task_w - if many { sx(3) } else { 0 }, h);
        let active = g.iter().any(|&k| s.tasks[k].hwnd == s.active);
        let hover = s.hover == Hit::Task(i);
        if active {
            fill(dc, &rect(x, 0, x + l.task_w, h), gcore::rgb(52, 52, 52));
            fill(dc, &body, BG_ACTIVE);
        } else if hover {
            fill(dc, &rect(x, 0, x + l.task_w, h), gcore::rgb(44, 44, 44));
            fill(dc, &body, BG_HOVER);
        }
        let _ = DrawIconEx(dc, x + (l.task_w - isz) / 2, (h - isz) / 2 - sx(1), s.tasks[g[0]].icon, isz, isz, 0, None, DI_NORMAL);
        let inset = if active || hover { 0 } else { sx(4) };
        let right = x + l.task_w - inset;
        if many {
            fill(dc, &rect(x + inset, h - sx(2), right - sx(4), h), accent_hi);
            fill(dc, &rect(right - sx(3), h - sx(2), right, h), gcore::blend(accent_hi, BG, 120));
        } else {
            fill(dc, &rect(x + inset, h - sx(2), right, h), accent_hi);
        }
    }

    // Tray icons.
    let tsz = sx(16);
    for (n, &k) in s.visible_tray().iter().enumerate() {
        let x = l.tray_x + n as i32 * l.cell;
        if s.hover == Hit::Tray(k) {
            fill(dc, &rect(x, 0, x + l.cell, h), BG_HOVER);
        }
        let _ = DrawIconEx(dc, x + (l.cell - tsz) / 2, (h - tsz) / 2, s.tray[k].icon, tsz, tsz, 0, None, DI_NORMAL);
    }

    // Network + volume glyphs (Segoe MDL2 Assets).
    let old = SelectObject(dc, s.f_glyph.into());
    for (r, hit, glyph) in [(&l.net, Hit::Net, "\u{E774}"), (&l.vol, Hit::Vol, "\u{E767}")] {
        if s.hover == hit {
            fill(dc, r, BG_HOVER);
        }
        text(dc, glyph, r, FG, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }

    // Clock: time over date.
    SelectObject(dc, s.f_text.into());
    if s.hover == Hit::Clock {
        fill(dc, &l.clock, BG_HOVER);
    }
    let mid = h / 2;
    text(dc, &s.clock_t, &rect(l.clock.left, 0, l.clock.right, mid + sx(1)), FG, DT_CENTER | DT_BOTTOM | DT_SINGLELINE);
    text(dc, &s.clock_d, &rect(l.clock.left, mid, l.clock.right, h), FG, DT_CENTER | DT_TOP | DT_SINGLELINE);
    SelectObject(dc, old);

    // Show-desktop sliver.
    fill(dc, &rect(l.desk.left, 0, l.desk.left + 1, h), gcore::rgb(110, 110, 110));
    if s.hover == Hit::Desk {
        fill(dc, &rect(l.desk.left + 1, 0, l.desk.right, h), BG_HOVER);
    }
}

// ---------- window proc ----------

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(s) = try_st() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    if msg == s.shellhook && msg != 0 {
        let code = wp.0 as u32 & 0x7fff;
        if code == 6 {
            // HSHELL_REDRAW: title/icon changed
            let h = HWND(lp.0 as *mut _);
            if let Some(t) = s.tasks.iter_mut().find(|t| t.hwnd == h) {
                t.icon = window_icon(h);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        refresh();
        return LRESULT(0);
    }
    let (x, y) = (gcore::lo(lp.0), gcore::hi(lp.0));
    match msg {
        WM_PAINT => {
            paint(s);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER => {
            tick_clock(s);
            refresh();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !s.tracking {
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut tme);
                s.tracking = true;
            }
            let hit = s.hit(x, y);
            if hit != s.hover {
                s.hover = hit;
                SendMessageW(s.tip, TTM_POP, Some(WPARAM(0)), Some(LPARAM(0)));
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            if let Hit::Tray(i) = hit {
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                tray::forward(&s.tray[i], WM_MOUSEMOVE, p.x, p.y);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            s.tracking = false;
            if s.hover != Hit::None {
                s.hover = Hit::None;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONUP => {
            let hit = s.hit(x, y);
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            if hit != Hit::Start && matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN) {
                startmenu::hide();
            }
            match (hit, msg) {
                (Hit::Tray(i), _) => tray::forward(&s.tray[i], msg, p.x, p.y),
                (Hit::Start, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK) => startmenu::toggle(),
                (Hit::Start, WM_RBUTTONUP) => {
                    let mut wr = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut wr);
                    winx_menu(hwnd, wr.left, wr.top);
                }
                (Hit::Task(i), WM_LBUTTONUP) => activate_group(s, i),
                (Hit::Task(i), WM_RBUTTONUP) => task_menu(s, i),
                (Hit::Task(i), WM_MBUTTONUP) => {
                    // Middle click: new instance of the app.
                    if let Some(g) = s.groups.get(i) {
                        let exe = s.tasks[g[0]].key.clone();
                        if exe.contains('\\') {
                            gcore::open(&exe);
                        }
                    }
                }
                (Hit::Desk, WM_LBUTTONUP) => toggle_desktop(),
                (Hit::Clock | Hit::Vol | Hit::Net, WM_LBUTTONUP) => {
                    // Flyouts anchor to the right edge of the clicked item, on top of the bar.
                    let l = s.layout();
                    let mut wr = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut wr);
                    let (kind, r) = match hit {
                        Hit::Clock => ("calendar", l.desk),
                        Hit::Vol => ("volume", l.vol),
                        _ => ("network", l.net),
                    };
                    let ax = (wr.left + r.right).min(wr.right);
                    if !flyout(kind, ax, wr.top) {
                        match hit {
                            Hit::Clock => gcore::shell_exec("open", "control.exe", "timedate.cpl", ""),
                            Hit::Vol => gcore::shell_exec("open", "sndvol.exe", &format!("-f {}", (p.x as u16 as u32) | ((p.y as u16 as u32) << 16)), ""),
                            _ => gcore::open("ms-settings:network"),
                        };
                    }
                }
                (Hit::Vol, WM_RBUTTONUP) => {
                    gcore::open("ms-settings:sound");
                }
                (Hit::Net, WM_RBUTTONUP) => {
                    gcore::open("ms-settings:network");
                }
                (Hit::None | Hit::Clock | Hit::Desk, WM_RBUTTONUP) => bar_menu(s),
                _ => {}
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            // Wheel over the volume glyph changes the master volume.
            let mut p = POINT { x, y };
            let _ = ScreenToClient(hwnd, &mut p);
            if s.hit(p.x, p.y) == Hit::Vol {
                let up = ((wp.0 >> 16) as i16) > 0;
                key_tap(if up { VK_VOLUME_UP } else { VK_VOLUME_DOWN });
            }
            LRESULT(0)
        }
        WM_NOTIFY => {
            let hdr = &*(lp.0 as *const NMHDR);
            if hdr.code == TTN_GETDISPINFOW {
                let di = &mut *(lp.0 as *mut NMTTDISPINFOW);
                s.tipbuf = w(&s.tip_text(s.hover));
                di.lpszText = gcore::windows::core::PWSTR(s.tipbuf.as_mut_ptr());
            }
            LRESULT(0)
        }
        WM_COPYDATA => {
            let (r, changed) = tray::on_copydata(&mut s.tray, lp);
            if changed {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(r)
        }
        WM_HOTKEY => {
            on_hotkey(s, wp.0 as i32);
            LRESULT(0)
        }
        WM_STARTKEY => {
            startmenu::toggle();
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            place(s);
            desktop::on_display_change();
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_CLOSE => {
            crate::exit_shell();
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Position the bar at the bottom of the primary monitor and (as the shell) reserve its space.
unsafe fn place(s: &mut Tb) {
    let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
    let h = sc(s.hwnd, 40);
    let _ = SetWindowPos(s.hwnd, Some(HWND_TOPMOST), 0, sh - h, sw, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    if s.shell_mode {
        set_work_area(rect(0, 0, sw, sh - h));
    }
    let mut ti = TTTOOLINFOW { cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32, hwnd: s.hwnd, uId: 1, rect: rect(0, 0, sw, h), ..Default::default() };
    SendMessageW(s.tip, TTM_NEWTOOLRECTW, Some(WPARAM(0)), Some(LPARAM(&mut ti as *mut _ as isize)));
}

pub unsafe fn set_work_area(mut r: RECT) {
    let _ = SystemParametersInfoW(SPI_SETWORKAREA, 0, Some(&mut r as *mut _ as *mut _), SPIF_SENDCHANGE);
}

pub unsafe fn create(shell_mode: bool) -> HWND {
    // As the shell we must be "Shell_TrayWnd": that is where Shell_NotifyIcon delivers tray icons.
    let class = if shell_mode { "Shell_TrayWnd" } else { "GopherTaskbar" };
    gcore::register_class(class, wndproc, CS_DBLCLKS);
    let hwnd = gcore::create_window(class, TITLE, WS_POPUP | WS_CLIPCHILDREN, WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, rect(0, 0, 100, 40), None);

    let tip = CreateWindowExW(
        WS_EX_TOPMOST,
        TOOLTIPS_CLASSW,
        PCWSTR::null(),
        WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
        0,
        0,
        0,
        0,
        Some(hwnd),
        None,
        Some(gcore::hinst()),
        None,
    )
    .unwrap_or_default();
    let mut ti = TTTOOLINFOW {
        cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
        uFlags: TTF_SUBCLASS,
        hwnd,
        uId: 1,
        rect: rect(0, 0, 10000, 200),
        lpszText: gcore::windows::core::PWSTR(-1isize as *mut u16),
        ..Default::default()
    };
    SendMessageW(tip, TTM_ADDTOOLW, Some(WPARAM(0)), Some(LPARAM(&mut ti as *mut _ as isize)));

    let hook = w("SHELLHOOK");
    *std::ptr::addr_of_mut!(TB) = Some(Tb {
        hwnd,
        shell_mode,
        tasks: Vec::new(),
        groups: Vec::new(),
        ticks: 0,
        tray: Vec::new(),
        hover: Hit::None,
        active: HWND::default(),
        fullscreen: false,
        clock_t: String::new(),
        clock_d: String::new(),
        f_text: gcore::font(sc(hwnd, 12), 400, gcore::UI_FACE),
        f_glyph: gcore::font(sc(hwnd, 16), 400, gcore::ICON_FACE),
        tip,
        tipbuf: Vec::new(),
        shellhook: RegisterWindowMessageW(pcw(&hook)),
        min_all: Vec::new(),
        tracking: false,
    });
    let s = st();
    place(s);
    tick_clock(s);
    let _ = RegisterShellHookWindow(hwnd);
    SetTimer(Some(hwnd), 1, 1000, None);
    refresh();

    if shell_mode {
        // Explorer normally owns these; with no explorer they are free for us.
        let keys = [
            (HK_FILES, b'E' as u32),
            (HK_RUN, b'R' as u32),
            (HK_DESK, b'D' as u32),
            (HK_MIN, b'M' as u32),
            (HK_SETTINGS, b'I' as u32),
            (HK_WINX, b'X' as u32),
            (HK_UP, VK_UP.0 as u32),
            (HK_DOWN, VK_DOWN.0 as u32),
            (HK_LEFT, VK_LEFT.0 as u32),
            (HK_RIGHT, VK_RIGHT.0 as u32),
        ];
        for (id, vk) in keys {
            let _ = RegisterHotKey(Some(hwnd), id, MOD_WIN, vk);
        }
        // Screenshots: PrintScreen, Alt+PrintScreen, Win+Shift+S (gsnap runs only during capture).
        let _ = RegisterHotKey(Some(hwnd), HK_SNAP_FULL, MOD_NOREPEAT, VK_SNAPSHOT.0 as u32);
        let _ = RegisterHotKey(Some(hwnd), HK_SNAP_WINDOW, MOD_ALT | MOD_NOREPEAT, VK_SNAPSHOT.0 as u32);
        let _ = RegisterHotKey(Some(hwnd), HK_SNAP_REGION, MOD_WIN | MOD_SHIFT | MOD_NOREPEAT, b'S' as u32);
    }
    hwnd
}
