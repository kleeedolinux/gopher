//! gtask: a light Task Manager for the Gopher shell suite.
//! Samples only while visible, one NtQuerySystemInformation call per process refresh, GDI only.
#![windows_subsystem = "windows"]

mod perf;
mod startup;
mod svc;
mod sys;
mod util;
mod view;

use gcore::windows::core::{PCSTR, PCWSTR};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use gcore::windows::Win32::System::Threading::*;
use gcore::windows::Win32::UI::Controls::SetWindowTheme;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW};
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{client, hi, lo, pcw, pt_in, rect, w};
use util::{err_text, fmt_bytes, BufPaint, Fonts, Theme};
use view::{PRow, K_GROUP, K_PROC, K_SECTION, K_WIN};

pub const T_PROC: usize = 0;
pub const T_PERF: usize = 1;
pub const T_START: usize = 2;
pub const T_SVC: usize = 3;

const WM_MOUSELEAVE_: u32 = 0x02A3;
const WM_SVC_DONE: u32 = WM_APP + 1;
const EM_SETCUEBANNER_: u32 = 0x1501;
const SPEEDS: [u32; 4] = [0, 500, 1000, 2000];

pub struct App {
    hwnd: HWND,
    view: HWND,
    edit: HWND,
    tab: usize,
    dark: bool,
    th: Theme,
    f: Fonts,
    interval: u32,
    topmost: bool,
    elevated: bool,
    /// > 0 while a menu or dialog runs its own message loop: sampling waits.
    modal: u32,
    smp: sys::Sampler,
    perf: perf::Perf,
    startup: Vec<startup::Entry>,
    services: Vec<svc::Service>,
    loaded: [bool; 4],
    /// Display rows of the Processes tab (sections, groups, processes, windows).
    prows: Vec<PRow>,
    /// Taskbar-style windows, refreshed with the process list while the grouped view shows.
    wins: Vec<sys::Win>,
    /// Keys of expanded group rows.
    expanded: Vec<u64>,
    scroll_state: (i32, i32, i32),
    ticks: u32,
    /// `--profile <file>`: cycle counts per phase [sample, windows, rebuild, paint list, paint chrome].
    profile: Option<String>,
    prof: [u64; 5],
    order: [Vec<u32>; 4],
    sort: [(usize, bool); 4],
    sel: [Option<u64>; 4],
    top: [i32; 4],
    hover: i32,
    hot: i32,
    filter: String,
    icons: view::Icons,
    edit_brush: HBRUSH,
    msg: String,
    msg_ttl: u32,
    tracking: bool,
    view_tracking: bool,
}

static mut APP: *mut App = std::ptr::null_mut();

#[link(name = "kernel32", kind = "raw-dylib")]
extern "system" {
    fn QueryThreadCycleTime(thread: HANDLE, cycles: *mut u64) -> i32;
}

/// CPU cycles spent by this thread so far (for `--profile`).
fn cycles() -> u64 {
    let mut c = 0u64;
    unsafe {
        let _ = QueryThreadCycleTime(GetCurrentThread(), &mut c);
    }
    c
}

fn app() -> Option<&'static mut App> {
    unsafe { APP.as_mut() }
}

// ---------- small wrappers ----------

fn mbox(a: &mut App, text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    a.modal += 1;
    let r = gcore::msg_box(Some(a.hwnd), text, "gtask", style);
    a.modal -= 1;
    r
}

struct Menu(HMENU);

impl Menu {
    fn new() -> Menu {
        Menu(unsafe { CreatePopupMenu() }.unwrap_or_default())
    }
    fn item(&self, id: u32, text: &str, checked: bool, enabled: bool) {
        let t = w(text);
        let mut fl = MF_STRING;
        if checked {
            fl |= MF_CHECKED;
        }
        if !enabled {
            fl |= MF_GRAYED;
        }
        unsafe {
            let _ = AppendMenuW(self.0, fl, id as usize, pcw(&t));
        }
    }
    fn sep(&self) {
        unsafe {
            let _ = AppendMenuW(self.0, MF_SEPARATOR, 0, PCWSTR::null());
        }
    }
    fn sub(&self, text: &str, sub: &Menu) {
        let t = w(text);
        unsafe {
            let _ = AppendMenuW(self.0, MF_POPUP, sub.0 .0 as usize, pcw(&t));
        }
    }
    /// Show at a screen point; returns the chosen id or 0.
    fn track(self, a: &mut App, x: i32, y: i32) -> u32 {
        unsafe {
            a.modal += 1;
            let _ = SetForegroundWindow(a.hwnd);
            let r = TrackPopupMenu(self.0, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, None, a.hwnd, None);
            let _ = DestroyMenu(self.0);
            a.modal -= 1;
            r.0 as u32
        }
    }
}

/// Force dark or light popup menus (uxtheme ordinals 135 / 136, as gcore::modern_menus does).
unsafe fn set_app_mode(dark: bool) {
    let dll = w("uxtheme.dll");
    let Ok(h) = LoadLibraryW(pcw(&dll)) else { return };
    if let Some(f) = GetProcAddress(h, PCSTR(135 as *const u8)) {
        let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
        set_mode(if dark { 2 } else { 3 });
    }
    if let Some(f) = GetProcAddress(h, PCSTR(136 as *const u8)) {
        let flush: unsafe extern "system" fn() = std::mem::transmute(f);
        flush();
    }
}

/// The stock Run dialog (shell32 ordinal 61).
unsafe fn run_dialog(owner: HWND) {
    type RunFileDlg = unsafe extern "system" fn(HWND, isize, PCWSTR, PCWSTR, PCWSTR, u32);
    let dll = w("shell32.dll");
    if let Ok(h) = LoadLibraryW(pcw(&dll)) {
        if let Some(f) = GetProcAddress(h, PCSTR(61 as *const u8)) {
            let f: RunFileDlg = std::mem::transmute(f);
            f(owner, 0, PCWSTR::null(), PCWSTR::null(), PCWSTR::null(), 0);
            return;
        }
    }
    gcore::open("cmd.exe");
}

fn open_location(path: &str) {
    let Some(dir) = std::path::Path::new(path).parent().map(|d| d.to_string_lossy().into_owned()) else { return };
    if dir.is_empty() {
        return;
    }
    let gfiles = gcore::sibling("gfiles.exe");
    if std::path::Path::new(&gfiles).exists() {
        gcore::shell_exec("open", &gfiles, &format!("\"{}\"", dir), "");
    } else {
        gcore::open(&dir);
    }
}

unsafe fn properties(hwnd: HWND, path: &str) {
    let (verb, file) = (w("properties"), w(path));
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        hwnd,
        lpVerb: pcw(&verb),
        lpFile: pcw(&file),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    let _ = ShellExecuteExW(&mut sei);
}

// ---------- app logic ----------

unsafe fn invalidate(a: &App) {
    let _ = InvalidateRect(Some(a.hwnd), None, false);
    let _ = InvalidateRect(Some(a.view), None, false);
}

fn set_msg(a: &mut App, s: String) {
    a.msg = s;
    a.msg_ttl = 6;
    unsafe {
        let _ = InvalidateRect(Some(a.hwnd), Some(&a.status_rect()), false);
    }
}

unsafe fn apply_theme(a: &mut App) {
    a.th = Theme::new(a.dark);
    a.icons.reset();
    gcore::dark_titlebar(a.hwnd, a.dark);
    set_app_mode(a.dark);
    let name = w(if a.dark { "DarkMode_Explorer" } else { "Explorer" });
    let _ = SetWindowTheme(a.view, pcw(&name), PCWSTR::null());
    if !a.edit_brush.is_invalid() {
        let _ = DeleteObject(a.edit_brush.into());
    }
    a.edit_brush = CreateSolidBrush(a.th.bg);
    // Make the non-client area pick up the new title bar colour.
    let _ = SetWindowPos(a.hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
    let _ = RedrawWindow(Some(a.hwnd), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_FRAME);
}

unsafe fn layout(a: &mut App) {
    let cr = client(a.hwnd);
    let top = a.menu_h() + a.tabs_h() + 1;
    let _ = MoveWindow(a.view, 0, top, cr.right, (cr.bottom - a.status_h() - top).max(0), true);
    let b = a.edit_box();
    let eh = a.s(18);
    let _ = MoveWindow(a.edit, b.left + a.s(8), (b.top + b.bottom - eh) / 2, b.right - b.left - a.s(16), eh, true);
    a.update_scroll();
}

unsafe fn set_timer(a: &App) {
    let _ = KillTimer(Some(a.hwnd), 1);
    if a.interval > 0 && !IsIconic(a.hwnd).as_bool() && IsWindowVisible(a.hwnd).as_bool() {
        SetTimer(Some(a.hwnd), 1, a.interval, None);
    }
}

/// One refresh: sample what the current tab needs and repaint.
unsafe fn tick(a: &mut App) {
    if a.modal > 0 {
        return;
    }
    let c0 = cycles();
    let cpu = if a.tab == T_PROC {
        a.smp.refresh();
        let c1 = cycles();
        a.prof[0] += c1 - c0;
        if a.grouped() {
            a.wins = sys::windows();
        }
        a.prof[1] += cycles() - c1;
        a.smp.cpu_total
    } else {
        a.perf.sample_cores();
        a.perf.cpu
    };
    a.ticks = a.ticks.wrapping_add(1);
    if a.tab == T_PROC {
        // Object counts come for free with the process list.
        a.perf.sample_mem(false);
        a.perf.mem.procs = a.smp.procs.len() as u32;
        a.perf.mem.threads = a.smp.total_threads;
        a.perf.mem.handles = a.smp.total_handles;
    } else {
        a.perf.sample_mem(a.perf.mem.procs == 0 || a.ticks.is_multiple_of(5));
    }
    a.perf.push_main(cpu);
    if a.tab == T_PERF {
        a.perf.sample_io_net();
    }
    if a.tab == T_PROC {
        let c = cycles();
        a.rebuild(T_PROC);
        a.prof[2] += cycles() - c;
    }
    if a.ticks == 22 {
        if let Some(file) = a.profile.take() {
            let total = cycles();
            let p = a.prof;
            let text = format!(
                "million cycles over {} ticks\nsample {}\nwindows {}\nrebuild {}\npaint list {}\npaint chrome {}\nthread total since start {}\n",
                a.ticks,
                p[0] / 1_000_000,
                p[1] / 1_000_000,
                p[2] / 1_000_000,
                p[3] / 1_000_000,
                p[4] / 1_000_000,
                total / 1_000_000
            );
            let _ = std::fs::write(file, text);
            let _ = DestroyWindow(a.hwnd);
            return;
        }
    }
    if a.msg_ttl > 0 {
        a.msg_ttl -= 1;
        if a.msg_ttl == 0 {
            a.msg.clear();
        }
    }
    if a.tab <= T_PERF {
        let _ = InvalidateRect(Some(a.view), None, false);
    }
    let _ = InvalidateRect(Some(a.hwnd), Some(&a.status_rect()), false);
}

/// (Re)load the slow lists of the current tab.
unsafe fn reload(a: &mut App) {
    match a.tab {
        T_START => {
            a.startup = startup::load();
            a.sel[T_START] = None;
        }
        T_SVC => {
            let keep = a.sel[T_SVC].and_then(|k| a.services.get(k as usize)).map(|s| s.name.clone());
            a.services = svc::load();
            a.sel[T_SVC] = keep.and_then(|n| a.services.iter().position(|s| s.name == n)).map(|i| i as u64);
        }
        _ => {}
    }
    a.loaded[a.tab] = true;
    SetTimer(Some(a.hwnd), 3, 3000, None);
    a.rebuild(a.tab);
    let _ = InvalidateRect(Some(a.view), None, false);
}

unsafe fn set_tab(a: &mut App, t: usize) {
    a.tab = t % 4;
    if a.tab == T_PERF {
        // Cache, pool and object-count figures right away rather than at the next slow sample.
        a.perf.sample_mem(true);
    }
    a.hover = -1;
    let _ = ShowWindow(a.edit, if a.tab == T_PERF { SW_HIDE } else { SW_SHOW });
    if a.tab == T_PERF && GetFocus() == a.edit {
        let _ = SetFocus(Some(a.hwnd));
    }
    if (a.tab == T_START || a.tab == T_SVC) && !a.loaded[a.tab] {
        reload(a);
    }
    tick(a);
    a.rebuild(a.tab);
    a.update_scroll();
    invalidate(a);
}

unsafe fn refresh_now(a: &mut App) {
    if a.tab == T_START || a.tab == T_SVC {
        reload(a);
    }
    tick(a);
}

unsafe fn restart_admin(a: &mut App) {
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let args = format!("--tab {} {}", a.tab, if a.dark { "--dark" } else { "--light" });
    if !exe.is_empty() && gcore::shell_exec("runas", &exe, &args, "") {
        let _ = DestroyWindow(a.hwnd);
    }
}

/// Report a failed action; access denied offers a restart as administrator.
unsafe fn report(a: &mut App, what: &str, code: u32) {
    if code == 5 && !a.elevated {
        let text = format!("{}: access denied.\n\nThis needs administrator rights. Restart gtask as administrator?", what);
        if mbox(a, &text, MB_YESNO | MB_ICONQUESTION) == IDYES {
            restart_admin(a);
        }
    } else {
        mbox(a, &format!("{}: {}", what, err_text(code)), MB_OK | MB_ICONWARNING);
    }
}

unsafe fn trim_memory(a: &mut App) {
    if a.smp.procs.is_empty() {
        a.smp.refresh();
    }
    a.perf.sample_mem(false);
    let before = a.perf.mem.avail;
    let n = sys::trim_all(&a.smp.procs);
    a.perf.sample_mem(false);
    let freed = a.perf.mem.avail.saturating_sub(before);
    set_msg(a, format!("Trimmed {} processes, {} more available", n, fmt_bytes(freed)));
}

unsafe fn end_task(a: &mut App, pid: u32) {
    let name = a.smp.find(pid).map(|p| p.name.clone()).unwrap_or_default();
    if pid == 0 {
        return;
    }
    if sys::is_critical(pid) {
        let text = format!("{} (PID {}) is a critical system process. Ending it will crash or shut down Windows.\n\nEnd it anyway?", name, pid);
        if mbox(a, &text, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) != IDYES {
            return;
        }
    }
    match sys::kill(pid) {
        Ok(()) => tick(a),
        Err(c) => report(a, &format!("End task {} (PID {})", name, pid), c),
    }
}

unsafe fn end_tree(a: &mut App, pid: u32) {
    let name = a.smp.find(pid).map(|p| p.name.clone()).unwrap_or_default();
    let pids = a.smp.tree(pid);
    if pid == 0 || pids.iter().any(|&p| sys::is_critical(p)) {
        mbox(a, "This process tree contains a critical system process and will not be ended.", MB_OK | MB_ICONWARNING);
        return;
    }
    let text = format!("End {} (PID {}) and its {} child process(es)?", name, pid, pids.len() - 1);
    if mbox(a, &text, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) != IDYES {
        return;
    }
    let mut fail = None;
    for &p in pids.iter().rev() {
        if let Err(c) = sys::kill(p) {
            fail = Some(c);
        }
    }
    match fail {
        None => tick(a),
        Some(c) => report(a, &format!("End process tree of {}", name), c),
    }
}

const PRIOS: [(&str, PROCESS_CREATION_FLAGS); 6] = [
    ("Realtime", REALTIME_PRIORITY_CLASS),
    ("High", HIGH_PRIORITY_CLASS),
    ("Above normal", ABOVE_NORMAL_PRIORITY_CLASS),
    ("Normal", NORMAL_PRIORITY_CLASS),
    ("Below normal", BELOW_NORMAL_PRIORITY_CLASS),
    ("Low", IDLE_PRIORITY_CLASS),
];

unsafe fn toggle_expand(a: &mut App, key: u64) {
    match a.expanded.iter().position(|&k| k == key) {
        Some(i) => {
            a.expanded.swap_remove(i);
        }
        None => a.expanded.push(key),
    }
    a.rebuild(T_PROC);
    let _ = InvalidateRect(Some(a.view), None, false);
}

/// Switch to (130), bring to front (131), minimize (132) or close (133) another app's window.
unsafe fn win_action(a: &mut App, row: PRow, cmd: u32) {
    let Some(win) = a.wins.get(row.ix as usize) else { return };
    let (hwnd, hung, pid) = (HWND(win.hwnd as *mut _), win.hung, win.pid);
    if !IsWindow(Some(hwnd)).as_bool() {
        return;
    }
    match cmd {
        130 => {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindowAsync(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        131 => {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE);
            }
            let _ = SetWindowPos(hwnd, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        132 => {
            let _ = ShowWindowAsync(hwnd, SW_MINIMIZE);
        }
        133 => {
            // A responsive window is asked to close; a hung one can only be ended with its process.
            if hung {
                end_task(a, pid);
            } else {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        _ => {}
    }
}

unsafe fn win_menu(a: &mut App, row: PRow, pt: POINT) {
    let m = Menu::new();
    m.item(130, "Switch to", false, true);
    m.item(131, "Bring to front", false, true);
    m.item(132, "Minimize", false, true);
    m.sep();
    m.item(133, "End task\tDel", false, true);
    let cmd = m.track(a, pt.x, pt.y);
    // The menu ran a message loop: only act if the row still describes the same window.
    if a.sel_row().map(|r| r.key) == Some(row.key) {
        win_action(a, row, cmd);
    }
}

/// End every process of one executable (a group row).
unsafe fn end_group(a: &mut App, gid: u64) {
    let pids: Vec<u32> = a.smp.procs.iter().filter(|p| p.gid == gid && p.pid != 0).map(|p| p.pid).collect();
    let name = a.smp.procs.iter().find(|p| p.gid == gid).map(|p| p.name.clone()).unwrap_or_default();
    if pids.is_empty() {
        return;
    }
    if pids.len() == 1 {
        end_task(a, pids[0]);
        return;
    }
    if pids.iter().any(|&p| sys::is_critical(p)) {
        mbox(a, "This group contains a critical system process and will not be ended.", MB_OK | MB_ICONWARNING);
        return;
    }
    let text = format!("End all {} processes of {}?", pids.len(), name);
    if mbox(a, &text, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) != IDYES {
        return;
    }
    let mut fail = None;
    for &p in &pids {
        if let Err(c) = sys::kill(p) {
            fail = Some(c);
        }
    }
    match fail {
        None => tick(a),
        Some(c) => report(a, &format!("End task {}", name), c),
    }
}

unsafe fn group_menu(a: &mut App, row: PRow, pt: POINT) {
    let path = a.smp.procs.get(row.ix as usize).map(|p| p.path.clone()).unwrap_or_default();
    let has_path = !path.is_empty();
    let m = Menu::new();
    m.item(140, if row.expanded { "Collapse" } else { "Expand" }, false, row.expandable);
    m.sep();
    // Groups of Windows components (e.g. all service hosts) are never ended as a whole.
    m.item(141, &format!("End task (all {} processes)\tDel", row.count), false, row.cat != 2);
    m.sep();
    m.item(120, "Open file location", false, has_path);
    m.item(121, "Properties", false, has_path);
    m.item(122, "Copy path", false, has_path);
    match m.track(a, pt.x, pt.y) {
        140 => toggle_expand(a, row.key),
        141 => end_group(a, row.gid),
        120 => open_location(&path),
        121 => properties(a.hwnd, &path),
        122 => util::set_clipboard(a.hwnd, &path),
        _ => {}
    }
}

/// Delete key / "End task" on whatever kind of row is selected.
unsafe fn end_selected(a: &mut App) {
    let Some(row) = a.sel_row() else { return };
    match row.kind {
        K_PROC => end_task(a, row.pid),
        K_GROUP if row.count == 1 => end_task(a, row.pid),
        K_GROUP if row.cat != 2 => end_group(a, row.gid),
        K_WIN => win_action(a, row, 133),
        _ => {}
    }
}

/// Enter / double-click: expand or collapse a group, switch to a window.
unsafe fn activate_selected(a: &mut App) {
    let Some(row) = a.sel_row() else { return };
    match row.kind {
        K_GROUP if row.expandable => toggle_expand(a, row.key),
        K_WIN => win_action(a, row, 130),
        _ => {}
    }
}

unsafe fn proc_menu(a: &mut App, pt: POINT) {
    let Some(row) = a.sel_row() else { return };
    match row.kind {
        K_SECTION => return,
        K_WIN => return win_menu(a, row, pt),
        K_GROUP if row.count > 1 => return group_menu(a, row, pt),
        _ => {}
    }
    let pid = row.pid;
    let Some(p) = a.smp.find(pid) else { return };
    let (name, path, suspended) = (p.name.clone(), p.path.clone(), p.suspended);
    let prio = sys::get_priority(pid);
    let has_path = !path.is_empty();

    let m = Menu::new();
    if row.kind == K_GROUP && row.expandable {
        m.item(140, if row.expanded { "Collapse" } else { "Expand (show windows)" }, false, true);
        m.sep();
    }
    m.item(100, "End task\tDel", false, true);
    m.item(101, "End process tree", false, true);
    m.sep();
    m.item(if suspended { 103 } else { 102 }, if suspended { "Resume" } else { "Suspend" }, false, true);
    let pm = Menu::new();
    for (i, (label, class)) in PRIOS.iter().enumerate() {
        pm.item(110 + i as u32, label, prio == class.0, true);
    }
    m.sub("Set priority", &pm);
    m.item(116, "Lower priority (background: low CPU, I/O and memory priority)", false, true);
    m.sep();
    m.item(120, "Open file location", false, has_path);
    m.item(121, "Properties", false, has_path);
    m.item(122, "Copy path", false, has_path);
    let cmd = m.track(a, pt.x, pt.y);

    let what = |verb: &str| format!("{} {} (PID {})", verb, name, pid);
    let r = match cmd {
        100 => {
            end_task(a, pid);
            return;
        }
        101 => {
            end_tree(a, pid);
            return;
        }
        102 => sys::suspend(pid, true).map_err(|c| (what("Suspend"), c)),
        103 => sys::suspend(pid, false).map_err(|c| (what("Resume"), c)),
        110..=115 => sys::set_priority(pid, PRIOS[(cmd - 110) as usize].1).map_err(|c| (what("Set priority of"), c)),
        116 => sys::background(pid).map_err(|c| (what("Lower priority of"), c)),
        120 => {
            open_location(&path);
            return;
        }
        121 => {
            properties(a.hwnd, &path);
            return;
        }
        122 => {
            util::set_clipboard(a.hwnd, &path);
            return;
        }
        140 => {
            toggle_expand(a, row.key);
            return;
        }
        _ => return,
    };
    match r {
        Ok(()) => tick(a),
        Err((w, c)) => report(a, &w, c),
    }
}

unsafe fn startup_menu(a: &mut App, pt: POINT) {
    let Some(idx) = a.sel[T_START].map(|k| k as usize) else { return };
    let Some(e) = a.startup.get(idx) else { return };
    let (enabled, path, cmdline, name) = (e.enabled, e.path.clone(), e.cmd.clone(), e.name.clone());
    let m = Menu::new();
    m.item(200, if enabled { "Disable" } else { "Enable" }, false, true);
    m.sep();
    m.item(202, "Open file location", false, !path.is_empty());
    m.item(203, "Copy command", false, true);
    match m.track(a, pt.x, pt.y) {
        200 => {
            let r = match a.startup.get(idx) {
                Some(e) if e.name == name => startup::set_enabled(e, !enabled),
                _ => return,
            };
            match r {
                Ok(()) => reload(a),
                Err(c) => report(a, &format!("{} startup entry {}", if enabled { "Disable" } else { "Enable" }, name), c),
            }
        }
        202 => open_location(&path),
        203 => util::set_clipboard(a.hwnd, &cmdline),
        _ => {}
    }
}

unsafe fn svc_menu(a: &mut App, pt: POINT) {
    let Some(idx) = a.sel[T_SVC].map(|k| k as usize) else { return };
    let Some(s) = a.services.get(idx) else { return };
    let (name, state) = (s.name.clone(), s.state);
    let m = Menu::new();
    m.item(300, "Start", false, state == 1);
    m.item(301, "Stop", false, state == 4);
    m.item(302, "Restart", false, state == 4);
    m.sep();
    m.item(303, "Copy name", false, true);
    let cmd = m.track(a, pt.x, pt.y);
    let action = match cmd {
        300 => svc::START,
        301 => svc::STOP,
        302 => svc::RESTART,
        303 => {
            util::set_clipboard(a.hwnd, &name);
            return;
        }
        _ => return,
    };
    set_msg(a, format!("Service {}: working...", name));
    a.msg_ttl = 60;
    let target = a.hwnd.0 as isize;
    std::thread::spawn(move || {
        let code = svc::control(&name, action);
        let _ = PostMessageW(Some(HWND(target as *mut _)), WM_SVC_DONE, WPARAM(code as usize), LPARAM(0));
    });
}

unsafe fn context_menu(a: &mut App, pt: POINT) {
    match a.tab {
        T_PROC => proc_menu(a, pt),
        T_START => startup_menu(a, pt),
        T_SVC => svc_menu(a, pt),
        _ => {}
    }
}

unsafe fn top_menu(a: &mut App, i: usize) {
    let m = Menu::new();
    match i {
        0 => {
            m.item(1, "Run new task", false, true);
            if !a.elevated {
                m.item(4, "Restart as administrator", false, true);
            }
            m.sep();
            m.item(2, "Exit", false, true);
        }
        1 => {
            m.item(10, "Always on top", a.topmost, true);
            m.sep();
            m.item(3, view::TRIM_LABEL, false, true);
        }
        _ => {
            m.item(31, "Refresh now\tF5", false, true);
            let sp = Menu::new();
            for (k, label) in ["Paused", "0.5 s", "1 s", "2 s"].iter().enumerate() {
                sp.item(20 + k as u32, label, a.interval == SPEEDS[k], true);
            }
            m.sub("Refresh speed", &sp);
            m.sep();
            let groups = a.tab == T_PROC && a.grouped();
            m.item(32, "Expand all", false, groups);
            m.item(33, "Collapse all", false, groups);
            m.sep();
            m.item(30, "Dark theme", a.dark, true);
        }
    }
    let r = a.menu_rect(i);
    let mut pt = POINT { x: r.left, y: r.bottom };
    let _ = ClientToScreen(a.hwnd, &mut pt);
    let cmd = m.track(a, pt.x, pt.y);
    command(a, cmd);
}

unsafe fn command(a: &mut App, id: u32) {
    match id {
        1 => {
            a.modal += 1;
            run_dialog(a.hwnd);
            a.modal -= 1;
        }
        2 => {
            let _ = DestroyWindow(a.hwnd);
        }
        3 => trim_memory(a),
        4 => restart_admin(a),
        10 => {
            a.topmost = !a.topmost;
            let after = if a.topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
            let _ = SetWindowPos(a.hwnd, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        20..=23 => {
            a.interval = SPEEDS[(id - 20) as usize];
            set_timer(a);
            invalidate(a);
        }
        30 => {
            a.dark = !a.dark;
            apply_theme(a);
        }
        31 => refresh_now(a),
        32 | 33 => {
            a.expanded.clear();
            if id == 32 {
                a.expanded.extend(a.prows.iter().filter(|r| r.kind == K_GROUP && r.expandable).map(|r| r.key));
            }
            a.rebuild(T_PROC);
            let _ = InvalidateRect(Some(a.view), None, false);
        }
        _ => {}
    }
}

unsafe fn nav(a: &mut App, delta: i32, abs: i32) {
    let n = a.order[a.tab].len() as i32;
    if n == 0 || a.tab == T_PERF {
        return;
    }
    let cur = a.sel_pos().map(|c| c as i32);
    let new = match abs {
        1 => 0,
        2 => n - 1,
        _ => match cur {
            Some(c) => (c + delta).clamp(0, n - 1),
            None => a.top[a.tab].clamp(0, n - 1),
        },
    };
    let mut new = new;
    if a.tab == T_PROC {
        // Section headers are not selectable: step over them in the direction of travel.
        let is_section = |i: i32| a.prows.get(i as usize).map(|r| r.kind == K_SECTION).unwrap_or(false);
        let dir = if abs == 2 || (abs == 0 && delta < 0) { -1 } else { 1 };
        if is_section(new) {
            new = if (0..n).contains(&(new + dir)) && !is_section(new + dir) { new + dir } else { new - dir };
            if !(0..n).contains(&new) || is_section(new) {
                return;
            }
        }
    }
    let idx = a.order[a.tab][new as usize];
    a.sel[a.tab] = Some(a.key_of(a.tab, idx));
    let (top, vis) = (a.top[a.tab], a.visible_rows());
    if new < top {
        a.set_top(new);
    } else if new >= top + vis {
        a.set_top(new - vis + 1);
    }
    let _ = InvalidateRect(Some(a.view), None, false);
}

unsafe fn clear_filter(a: &mut App) {
    let _ = SetWindowTextW(a.edit, PCWSTR::null());
    let _ = SetFocus(Some(a.hwnd));
}

/// Keys handled before dispatch so they work whether the list or the filter box has focus.
unsafe fn prekey(m: &MSG) -> bool {
    let Some(a) = app() else { return false };
    if m.hwnd != a.hwnd && m.hwnd != a.edit && m.hwnd != a.view {
        return false;
    }
    let vk = VIRTUAL_KEY(m.wParam.0 as u16);
    let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
    let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
    let in_edit = GetFocus() == a.edit;
    match vk {
        VK_TAB if ctrl => set_tab(a, if shift { a.tab + 3 } else { a.tab + 1 }),
        VK_F if ctrl => {
            if a.tab != T_PERF {
                let _ = SetFocus(Some(a.edit));
                SendMessageW(a.edit, 0x00B1, Some(WPARAM(0)), Some(LPARAM(-1)));
            }
        }
        VK_F5 => refresh_now(a),
        VK_ESCAPE => clear_filter(a),
        VK_RETURN if in_edit => {
            let _ = SetFocus(Some(a.hwnd));
        }
        VK_RETURN if a.tab == T_PROC => activate_selected(a),
        VK_RIGHT | VK_LEFT if !in_edit && a.tab == T_PROC => {
            if let Some(row) = a.sel_row() {
                if row.kind == K_GROUP && row.expandable && row.expanded != (vk == VK_RIGHT) {
                    toggle_expand(a, row.key);
                }
            }
        }
        VK_UP => nav(a, -1, 0),
        VK_DOWN => nav(a, 1, 0),
        VK_PRIOR => nav(a, -a.visible_rows(), 0),
        VK_NEXT => nav(a, a.visible_rows(), 0),
        VK_HOME if !in_edit => nav(a, 0, 1),
        VK_END if !in_edit => nav(a, 0, 2),
        VK_DELETE if !in_edit && a.tab == T_PROC => end_selected(a),
        VK_APPS if !in_edit => {
            if let Some(pos) = a.sel_pos() {
                let row = pos as i32 - a.top[a.tab];
                let mut pt = POINT { x: a.s(40), y: a.header_h() + (row + 1) * a.row_h() };
                let _ = ClientToScreen(a.view, &mut pt);
                context_menu(a, pt);
            }
        }
        _ => return false,
    }
    true
}

fn hot_at(a: &App, x: i32, y: i32) -> i32 {
    for i in 0..3 {
        if pt_in(&a.menu_rect(i), x, y) {
            return i as i32;
        }
    }
    for i in 0..4 {
        if pt_in(&a.tab_rect(i), x, y) {
            return 10 + i as i32;
        }
    }
    if pt_in(&a.trim_rect(), x, y) {
        return 20;
    }
    -1
}

unsafe fn track_leave(hwnd: HWND) {
    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
    let _ = TrackMouseEvent(&mut t);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(a) = app() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    match msg {
        WM_PAINT => {
            let c = cycles();
            {
                let p = BufPaint::begin(hwnd);
                view::paint_chrome(a, p.dc, p.rc, p.clip);
            }
            a.prof[4] += cycles() - c;
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => {
            if wp.0 as u32 == SIZE_MINIMIZED {
                let _ = KillTimer(Some(hwnd), 1);
            } else {
                layout(a);
                set_timer(a);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        WM_SHOWWINDOW => set_timer(a),
        WM_GETMINMAXINFO => {
            let mm = lp.0 as *mut MINMAXINFO;
            if !mm.is_null() {
                (*mm).ptMinTrackSize = POINT { x: a.s(720), y: a.s(420) };
            }
        }
        WM_TIMER => {
            if wp.0 == 3 {
                // A few seconds after start-up or a tab's first load: drop pages only needed for that.
                let _ = KillTimer(Some(hwnd), 3);
                sys::trim_self();
                return LRESULT(0);
            }
            if wp.0 == 2 {
                let _ = KillTimer(Some(hwnd), 2);
            }
            if IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
                let _ = KillTimer(Some(hwnd), 1);
            } else {
                tick(a);
            }
        }
        WM_MOUSEMOVE => {
            let hot = hot_at(a, lo(lp.0), hi(lp.0));
            if hot != a.hot {
                a.hot = hot;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            if !a.tracking {
                a.tracking = true;
                track_leave(hwnd);
            }
        }
        WM_MOUSELEAVE_ => {
            a.tracking = false;
            if a.hot != -1 {
                a.hot = -1;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        WM_LBUTTONDOWN => {
            let hot = hot_at(a, lo(lp.0), hi(lp.0));
            match hot {
                0..=2 => top_menu(a, hot as usize),
                10..=13 => set_tab(a, (hot - 10) as usize),
                20 => trim_memory(a),
                _ => {
                    let _ = SetFocus(Some(hwnd));
                }
            }
        }
        WM_COMMAND => {
            let code = (wp.0 >> 16) as u32 & 0xFFFF;
            if lp.0 == a.edit.0 as isize {
                if code == EN_CHANGE {
                    let mut buf = [0u16; 128];
                    let n = GetWindowTextW(a.edit, &mut buf).max(0) as usize;
                    a.filter = String::from_utf16_lossy(&buf[..n.min(buf.len())]).trim().to_lowercase();
                    for t in [T_PROC, T_START, T_SVC] {
                        a.top[t] = 0;
                        a.rebuild(t);
                    }
                    let _ = InvalidateRect(Some(a.view), None, false);
                } else if code == EN_SETFOCUS || code == EN_KILLFOCUS {
                    let _ = InvalidateRect(Some(hwnd), Some(&a.edit_box()), false);
                }
            }
        }
        WM_CTLCOLOREDIT => {
            let dc = HDC(wp.0 as *mut _);
            SetTextColor(dc, a.th.text);
            SetBkColor(dc, a.th.bg);
            return LRESULT(a.edit_brush.0 as isize);
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as i32;
            if a.tab != T_PERF && delta != 0 {
                a.hover = -1;
                a.set_top(a.top[a.tab] - delta * 3 / 120);
            }
        }
        WM_CHAR => {
            // Type-to-filter: forward printable characters to the filter box.
            if wp.0 >= 0x20 && a.tab != T_PERF && GetKeyState(VK_CONTROL.0 as i32) >= 0 {
                let _ = SetFocus(Some(a.edit));
                SendMessageW(a.edit, WM_CHAR, Some(wp), Some(lp));
            }
        }
        WM_SYSCHAR => {
            let c = (wp.0 as u8 as char).to_ascii_lowercase();
            match c {
                'f' => top_menu(a, 0),
                'o' => top_menu(a, 1),
                'v' => top_menu(a, 2),
                _ => return DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
        WM_DPICHANGED => {
            a.f.free();
            a.f = Fonts::new(hwnd);
            a.icons.reset();
            SendMessageW(a.edit, WM_SETFONT, Some(WPARAM(a.f.ui.0 as usize)), Some(LPARAM(1)));
            let r = lp.0 as *const RECT;
            if !r.is_null() {
                let r = *r;
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            layout(a);
            invalidate(a);
        }
        WM_SVC_DONE => {
            let code = wp.0 as u32;
            a.msg.clear();
            a.msg_ttl = 0;
            if a.tab == T_SVC {
                reload(a);
            } else {
                a.loaded[T_SVC] = false;
            }
            if code == 0 {
                set_msg(a, "Service command completed".to_string());
            } else {
                report(a, "Service control", code);
            }
        }
        WM_DESTROY => PostQuitMessage(0),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

/// Display row under a client point of the list, or -1.
fn row_at(a: &App, y: i32) -> i32 {
    let hh = a.header_h();
    if y < hh {
        return -1;
    }
    let i = a.top[a.tab] + (y - hh) / a.row_h().max(1);
    if i < a.order[a.tab].len() as i32 {
        i
    } else {
        -1
    }
}

unsafe fn select_at(a: &mut App, y: i32) -> bool {
    let row = row_at(a, y);
    if row < 0 {
        return false;
    }
    let idx = a.order[a.tab][row as usize];
    if a.tab == T_PROC && a.prows.get(idx as usize).map(|r| r.kind == K_SECTION).unwrap_or(true) {
        return false;
    }
    a.sel[a.tab] = Some(a.key_of(a.tab, idx));
    let _ = InvalidateRect(Some(a.view), None, false);
    true
}

/// Sort by a column: a second click on the same column reverses the direction.
unsafe fn header_click(a: &mut App, c: usize) {
    let tab = a.tab;
    if c >= view::cols(tab).len() {
        return;
    }
    let (cur, desc) = a.sort[tab];
    // Numeric columns start descending, text columns ascending.
    a.sort[tab] = if cur == c { (c, !desc) } else { (c, view::cols(tab)[c].right) };
    a.top[tab] = 0;
    if tab == T_PROC && a.grouped() {
        a.wins = sys::windows();
    }
    a.rebuild(tab);
    let _ = InvalidateRect(Some(a.view), None, false);
}

/// Diagnostics (`--bench <file>`): time the refresh and paint paths, then exit.
unsafe fn run_bench(a: &mut App, file: &str) {
    use std::time::Instant;
    let mut out = String::new();
    let mut time = |a: &mut App, label: &str, f: &mut dyn FnMut(&mut App)| {
        let t = Instant::now();
        for _ in 0..50 {
            f(a);
        }
        out.push_str(&format!("{}: {:.3} ms\n", label, t.elapsed().as_secs_f64() * 1000.0 / 50.0));
    };
    time(a, "process list (NtQuerySystemInformation + deltas)", &mut |a| {
        a.smp.refresh();
    });
    time(a, "window enumeration", &mut |a| a.wins = sys::windows());
    time(a, "rebuild rows", &mut |a| a.rebuild(T_PROC));
    time(a, "memory info (cheap)", &mut |a| a.perf.sample_mem(false));
    time(a, "memory info (full)", &mut |a| a.perf.sample_mem(true));
    time(a, "core times", &mut |a| a.perf.sample_cores());
    time(a, "io + network", &mut |a| a.perf.sample_io_net());
    time(a, "paint list", &mut |a| {
        let _ = RedrawWindow(Some(a.view), None, None, RDW_INVALIDATE | RDW_UPDATENOW);
    });
    time(a, "paint chrome", &mut |a| {
        let _ = RedrawWindow(Some(a.hwnd), None, None, RDW_INVALIDATE | RDW_UPDATENOW);
    });
    // Self-test of the real header click path: deliver the click message to the list window.
    let xs = a.col_xs(client(a.view).right);
    let click = |a: &mut App, c: usize| {
        let x = (xs[c].0 + xs[c].1) / 2;
        SendMessageW(a.view, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(LPARAM(((8 << 16) | (x & 0xFFFF)) as isize)));
        a.sort[T_PROC]
    };
    let mut clicks = String::new();
    for c in [4usize, 4, 5, 0, 0, 4] {
        let r = click(a, c);
        clicks.push_str(&format!("header click on column {} -> sort {:?}, first row kind {}\n", c, r, a.prows.first().map(|r| r.kind).unwrap_or(9)));
    }
    time(a, "full tick, flat view", &mut |a| {
        tick(a);
        let _ = UpdateWindow(a.view);
        let _ = UpdateWindow(a.hwnd);
    });
    click(a, 0);
    time(a, "full tick, grouped view", &mut |a| {
        tick(a);
        let _ = UpdateWindow(a.view);
        let _ = UpdateWindow(a.hwnd);
    });
    out.push_str(&clicks);
    out.push_str(&format!("rows: {} processes: {} windows: {}\n", a.prows.len(), a.smp.procs.len(), a.wins.len()));
    for (i, r) in a.prows.iter().enumerate() {
        let mut s = String::new();
        a.cell(T_PROC, i, 0, &mut s);
        out.push_str(&format!("  kind {} cat {} indent {} count {} {}\n", r.kind, r.cat, r.indent, r.count, s));
    }
    let _ = std::fs::write(file, out);
    let _ = DestroyWindow(a.hwnd);
}

unsafe extern "system" fn view_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(a) = app() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    match msg {
        WM_PAINT => {
            let c = cycles();
            {
                let p = BufPaint::begin(hwnd);
                if a.tab == T_PERF {
                    a.perf.paint(hwnd, p.dc, p.rc, &a.th, &a.f);
                } else {
                    view::paint_list(a, p.dc, p.rc);
                }
            }
            a.prof[3] += cycles() - c;
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => {
            a.update_scroll();
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        WM_VSCROLL => {
            let mut si = SCROLLINFO { cbSize: std::mem::size_of::<SCROLLINFO>() as u32, fMask: SIF_ALL, ..Default::default() };
            if GetScrollInfo(hwnd, SB_VERT, &mut si).is_ok() {
                let top = a.top[a.tab];
                let page = (si.nPage as i32).max(1);
                let new = match SCROLLBAR_COMMAND((wp.0 & 0xFFFF) as i32) {
                    SB_LINEUP => top - 1,
                    SB_LINEDOWN => top + 1,
                    SB_PAGEUP => top - page,
                    SB_PAGEDOWN => top + page,
                    SB_THUMBTRACK | SB_THUMBPOSITION => si.nTrackPos,
                    SB_TOP => 0,
                    SB_BOTTOM => i32::MAX / 2,
                    _ => top,
                };
                a.hover = -1;
                a.set_top(new);
            }
        }
        WM_MOUSEMOVE => {
            let row = if a.tab == T_PERF { -1 } else { row_at(a, hi(lp.0)) };
            if row != a.hover {
                a.hover = row;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            if !a.view_tracking {
                a.view_tracking = true;
                track_leave(hwnd);
            }
        }
        WM_MOUSELEAVE_ => {
            a.view_tracking = false;
            if a.hover != -1 {
                a.hover = -1;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let _ = SetFocus(Some(a.hwnd));
            if a.tab == T_PERF {
                return LRESULT(0);
            }
            let (x, y) = (lo(lp.0), hi(lp.0));
            if y < a.header_h() {
                let xs = a.col_xs(client(hwnd).right);
                let n = view::cols(a.tab).len();
                // Anything right of the last column counts as the last column.
                let c = (0..n).find(|&c| x < xs[c].1).unwrap_or(n.saturating_sub(1));
                header_click(a, c);
            } else if select_at(a, y) {
                if a.tab == T_PROC {
                    let on_chevron = x < a.chevron_w() + a.s(8);
                    let group = a.sel_row().filter(|r| r.kind == K_GROUP && r.expandable);
                    if let (Some(r), true) = (group, on_chevron) {
                        toggle_expand(a, r.key);
                    } else if msg == WM_LBUTTONDBLCLK {
                        activate_selected(a);
                    }
                }
            } else if a.sel[a.tab].is_some() {
                a.sel[a.tab] = None;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        WM_RBUTTONUP => {
            let _ = SetFocus(Some(a.hwnd));
            if a.tab != T_PERF && select_at(a, hi(lp.0)) {
                let _ = UpdateWindow(hwnd);
                let mut pt = POINT { x: lo(lp.0), y: hi(lp.0) };
                let _ = ClientToScreen(hwnd, &mut pt);
                context_menu(a, pt);
            }
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

fn main() {
    let mut tab = T_PROC;
    let mut dark = gcore::is_dark();
    let mut restarted = false;
    // Like Windows 10: by name, split into Apps / Background processes / Windows processes.
    let mut sort = (0usize, false);
    let mut bench: Option<String> = None;
    let mut expand = false;
    let mut profile: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--tab" => {
                tab = args.next().and_then(|v| v.parse::<usize>().ok()).unwrap_or(0) % 4;
                restarted = true;
            }
            // Initial Processes sort column (0 = Name: sectioned view), e.g. `--sort 4` = CPU.
            "--sort" => {
                let c = args.next().and_then(|v| v.parse::<usize>().ok()).unwrap_or(0) % 8;
                sort = (c, view::cols(T_PROC)[c].right);
            }
            "--bench" => bench = args.next(),
            "--expand" => expand = true,
            "--profile" => profile = args.next(),
            "--dark" => dark = true,
            "--light" => dark = false,
            _ => {}
        }
    }
    unsafe {
        // One instance is enough: bring the running one forward.
        if !restarted {
            let class = w("GTask");
            if let Ok(old) = FindWindowW(pcw(&class), PCWSTR::null()) {
                if !old.is_invalid() {
                    if IsIconic(old).as_bool() {
                        let _ = ShowWindow(old, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(old);
                    return;
                }
            }
        }
        gcore::modern_menus(dark);
        gcore::register_class("GTask", wndproc, WNDCLASS_STYLES(0));
        gcore::register_class("GTaskView", view_proc, CS_DBLCLKS);

        let elevated = sys::is_elevated();
        let title = if elevated { "Task Manager (Administrator)" } else { "Task Manager" };
        let dpi = gcore::windows::Win32::UI::HiDpi::GetDpiForSystem().max(96) as i32;
        let (ww, wh) = (1000 * dpi / 96, 660 * dpi / 96);
        let hwnd = gcore::create_window("GTask", title, WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, WINDOW_EX_STYLE(0), rect(CW_USEDEFAULT, 0, CW_USEDEFAULT + ww, wh), None);
        if hwnd.is_invalid() {
            return;
        }
        let view = gcore::create_window("GTaskView", "", WS_CHILD | WS_VISIBLE | WS_VSCROLL, WINDOW_EX_STYLE(0), rect(0, 0, 10, 10), Some(hwnd));
        let edit = gcore::create_window("EDIT", "", WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32), WINDOW_EX_STYLE(0), rect(0, 0, 10, 10), Some(hwnd));

        let smp = sys::Sampler::new();
        let ncpu = smp.ncpu;
        let boxed = Box::new(App {
            hwnd,
            view,
            edit,
            tab,
            dark,
            th: Theme::new(dark),
            f: Fonts::new(hwnd),
            interval: 1000,
            topmost: false,
            elevated,
            modal: 0,
            smp,
            perf: perf::Perf::new(ncpu),
            startup: Vec::new(),
            services: Vec::new(),
            loaded: [false; 4],
            prows: Vec::new(),
            wins: Vec::new(),
            expanded: Vec::new(),
            scroll_state: (-1, -1, -1),
            ticks: 0,
            profile,
            prof: [0; 5],
            order: Default::default(),
            sort: [sort, (0, false), (0, false), (0, false)],
            sel: [None; 4],
            top: [0; 4],
            hover: -1,
            hot: -1,
            filter: String::new(),
            icons: view::Icons::new(),
            edit_brush: HBRUSH::default(),
            msg: String::new(),
            msg_ttl: 0,
            tracking: false,
            view_tracking: false,
        });
        APP = Box::into_raw(boxed);
        let Some(a) = app() else { return };

        SendMessageW(edit, WM_SETFONT, Some(WPARAM(a.f.ui.0 as usize)), Some(LPARAM(0)));
        let cue = w("Filter (Ctrl+F)");
        SendMessageW(edit, EM_SETCUEBANNER_, Some(WPARAM(1)), Some(LPARAM(cue.as_ptr() as isize)));
        apply_theme(a);
        layout(a);
        set_tab(a, tab);
        let _ = ShowWindow(hwnd, SW_SHOW);
        if expand {
            command(a, 32);
        }
        if let Some(file) = bench {
            run_bench(a, &file);
        }
        let _ = SetFocus(Some(hwnd));
        set_timer(a);
        // A quick second sample so CPU figures appear without waiting a full interval.
        SetTimer(Some(hwnd), 2, 350, None);
        SetTimer(Some(hwnd), 3, 3000, None);

        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            if m.message == WM_KEYDOWN && prekey(&m) {
                continue;
            }
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}
