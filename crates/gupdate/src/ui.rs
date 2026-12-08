//! `gupdate --ui`: the update window. Plain GDI, drawn by hand like the rest of the suite;
//! the only child control is the read-only edit box with the release notes.
//! Network and installation run on a worker thread that reports back with posted messages.
use std::ffi::c_void;
use std::path::PathBuf;

use gcore::windows::core::PCWSTR;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::Controls::{SetWindowTheme, WM_MOUSELEAVE};
use gcore::windows::Win32::UI::HiDpi::GetDpiForSystem;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE, VK_RETURN};
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pcw, rect, rgb, sc, w};

use crate::engine::{self, Fail, Release, Stage};
use crate::i18n::tr;
use crate::pure;

const CLASS: &str = "GopherUpdate";
const MSG_CHECKED: u32 = WM_APP + 1; // lparam = Box<Result<Release, Fail>>
const MSG_PROGRESS: u32 = WM_APP + 2; // wparam = 0 download / 1 install, lparam = per mille (-1 unknown)
const MSG_APPLIED: u32 = WM_APP + 3; // lparam = Box<Result<bool, Fail>>

// Commands (also reachable as WM_COMMAND, for keyboard and automation).
const CMD_UPDATE: usize = 1;
const CMD_CLOSE: usize = 2;
const CMD_AUTO: usize = 3;

#[derive(PartialEq, Clone, Copy)]
enum Phase {
    Checking,
    UpToDate,
    Available,
    Working,
    Done,
    Failed,
}

struct Colors {
    bg: COLORREF,
    text: COLORREF,
    sub: COLORREF,
    ctl: COLORREF,
    ctl_hot: COLORREF,
    border: COLORREF,
    field: COLORREF,
    error: COLORREF,
    off: COLORREF,
}

struct Ui {
    dir: PathBuf,
    dark: bool,
    restart: bool,
    /// The folder was made by the installer (`gopher.installed` exists). Otherwise the
    /// window only informs: "Update now" stays disabled.
    managed: bool,
    c: Colors,
    installed: String,
    release: Option<Release>,
    phase: Phase,
    status: String,
    /// Progress in per mille while working (None = no bar, Some(-1) = amount unknown).
    progress: Option<i32>,
    auto: bool,
    hot: usize,
    down: usize,
    tracking: bool,
    edit: HWND,
    field_brush: HBRUSH,
    f_title: HFONT,
    f_text: HFONT,
    f_small: HFONT,
    f_icon: HFONT,
}

struct Layout {
    title: RECT,
    row1: RECT,
    row2: RECT,
    status: RECT,
    notes_label: RECT,
    notes: RECT,
    bar: RECT,
    check: RECT,
    update: RECT,
    close: RECT,
}

fn layout(hwnd: HWND) -> Layout {
    let rc = gcore::client(hwnd);
    let s = |v: i32| sc(hwnd, v);
    let (l, r, b) = (s(24), rc.right - s(24), rc.bottom);
    let by = b - s(24) - s(32);
    Layout {
        title: rect(l, s(18), r, s(54)),
        row1: rect(l, s(66), r, s(88)),
        row2: rect(l, s(90), r, s(112)),
        status: rect(l, s(122), r, s(146)),
        notes_label: rect(l, s(158), r, s(178)),
        notes: rect(l, s(182), r, by - s(34)),
        bar: rect(l, by - s(20), r, by - s(16)),
        check: rect(l, by, r - s(290), by + s(32)),
        update: rect(r - s(280), by, r - s(120), by + s(32)),
        close: rect(r - s(110), by, r, by + s(32)),
    }
}

fn hwnd_of(raw: isize) -> HWND {
    HWND(raw as *mut c_void)
}

fn set_notes(s: &Ui, text: &str) {
    // The edit control wants CR LF line ends.
    let t = w(&text.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n"));
    unsafe {
        let _ = SetWindowTextW(s.edit, pcw(&t));
    }
}

fn start_check(hwnd: HWND) {
    let raw = hwnd.0 as isize;
    std::thread::spawn(move || {
        let result = Box::new(engine::check());
        unsafe {
            if PostMessageW(Some(hwnd_of(raw)), MSG_CHECKED, WPARAM(0), LPARAM(Box::into_raw(result) as isize)).is_err() {
                // window already gone: the box is leaked for the last instants of the process
            }
        }
    });
}

fn start_apply(hwnd: HWND, s: &mut Ui) {
    let Some(rel) = s.release.clone() else { return };
    if !s.managed || (s.phase != Phase::Available && s.phase != Phase::Failed) {
        return;
    }
    s.phase = Phase::Working;
    s.status = tr("Downloading...").to_string();
    s.progress = Some(-1);
    let (raw, dir, restart) = (hwnd.0 as isize, s.dir.clone(), s.restart);
    std::thread::spawn(move || {
        let mut last = (Stage::Download, -2i32);
        let mut report = |stage: Stage, got: u64, total: u64| {
            let pm = if total > 0 { (got.min(total) * 1000 / total) as i32 } else { -1 };
            if (stage, pm) != last {
                last = (stage, pm);
                unsafe {
                    let _ = PostMessageW(Some(hwnd_of(raw)), MSG_PROGRESS, WPARAM((stage == Stage::Install) as usize), LPARAM(pm as isize));
                }
            }
        };
        let result = Box::new(engine::apply(&dir, &rel, restart, &mut report));
        unsafe {
            let _ = PostMessageW(Some(hwnd_of(raw)), MSG_APPLIED, WPARAM(0), LPARAM(Box::into_raw(result) as isize));
        }
    });
}

fn can_update(s: &Ui) -> bool {
    s.managed && s.release.is_some() && matches!(s.phase, Phase::Available | Phase::Failed) && s.release.as_ref().is_some_and(|r| pure::is_newer(&r.tag, &s.installed))
}

fn hit(hwnd: HWND, s: &Ui, x: i32, y: i32) -> usize {
    let l = layout(hwnd);
    if gcore::pt_in(&l.update, x, y) && can_update(s) {
        CMD_UPDATE
    } else if gcore::pt_in(&l.close, x, y) {
        CMD_CLOSE
    } else if gcore::pt_in(&l.check, x, y) {
        CMD_AUTO
    } else {
        0
    }
}

unsafe fn command(hwnd: HWND, s: &mut Ui, cmd: usize) {
    match cmd {
        CMD_UPDATE => {
            if can_update(s) {
                start_apply(hwnd, s);
            }
        }
        CMD_CLOSE => {
            // Closing in the middle of the file swap is not offered.
            if s.phase != Phase::Working {
                let _ = DestroyWindow(hwnd);
            }
        }
        CMD_AUTO => {
            if engine::set_auto_update(!s.auto) {
                s.auto = !s.auto;
            }
        }
        _ => {}
    }
    let _ = InvalidateRect(Some(hwnd), None, false);
}

unsafe fn button(dc: HDC, s: &Ui, r: &RECT, label: &str, id: usize, primary: bool, enabled: bool) {
    let hot = s.hot == id && enabled;
    let (bg, fg) = if !enabled {
        (s.c.off, s.c.sub)
    } else if primary {
        let a = gcore::accent();
        (if hot { gcore::blend(a, rgb(255, 255, 255), 40) } else { a }, rgb(255, 255, 255))
    } else {
        (if hot { s.c.ctl_hot } else { s.c.ctl }, s.c.text)
    };
    gcore::fill(dc, r, bg);
    gcore::text(dc, label, r, fg, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
}

unsafe fn frame(dc: HDC, r: &RECT, c: COLORREF) {
    gcore::fill(dc, &rect(r.left, r.top, r.right, r.top + 1), c);
    gcore::fill(dc, &rect(r.left, r.bottom - 1, r.right, r.bottom), c);
    gcore::fill(dc, &rect(r.left, r.top, r.left + 1, r.bottom), c);
    gcore::fill(dc, &rect(r.right - 1, r.top, r.right, r.bottom), c);
}

unsafe fn paint(hwnd: HWND, s: &Ui) {
    let p = gcore::Paint::begin(hwnd);
    let dc = p.dc;
    let l = layout(hwnd);
    let left = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
    gcore::fill(dc, &p.rc, s.c.bg);

    SelectObject(dc, s.f_title.into());
    gcore::text(dc, tr("Gopher Update"), &l.title, s.c.text, left);

    SelectObject(dc, s.f_text.into());
    let col = sc(hwnd, 200);
    let latest = s.release.as_ref().map(|r| r.version().to_string()).unwrap_or_else(|| "-".into());
    for (r, label, value) in [(&l.row1, tr("Installed version"), s.installed.as_str()), (&l.row2, tr("Latest version"), latest.as_str())] {
        gcore::text(dc, label, r, s.c.sub, left);
        gcore::text(dc, value, &rect(r.left + col, r.top, r.right, r.bottom), s.c.text, left);
    }
    let status_color = if s.phase == Phase::Failed { s.c.error } else { s.c.text };
    gcore::text(dc, &s.status, &l.status, status_color, left);

    SelectObject(dc, s.f_small.into());
    gcore::text(dc, tr("Release notes"), &l.notes_label, s.c.sub, left);
    gcore::fill(dc, &l.notes, s.c.field);
    frame(dc, &l.notes, s.c.border);

    if let Some(pm) = s.progress {
        gcore::fill(dc, &l.bar, s.c.ctl);
        if pm >= 0 {
            let wd = (l.bar.right - l.bar.left) as i64 * pm as i64 / 1000;
            gcore::fill(dc, &rect(l.bar.left, l.bar.top, l.bar.left + wd as i32, l.bar.bottom), gcore::accent());
        }
    }

    // checkbox
    SelectObject(dc, s.f_text.into());
    let box_ = sc(hwnd, 20);
    let top = l.check.top + (l.check.bottom - l.check.top - box_) / 2;
    let b = rect(l.check.left, top, l.check.left + box_, top + box_);
    if s.auto {
        gcore::fill(dc, &b, gcore::accent());
        SelectObject(dc, s.f_icon.into());
        gcore::text(dc, "\u{E73E}", &b, rgb(255, 255, 255), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        SelectObject(dc, s.f_text.into());
    } else {
        let edge = if s.hot == CMD_AUTO { s.c.text } else { s.c.sub };
        frame(dc, &b, edge);
        frame(dc, &rect(b.left + 1, b.top + 1, b.right - 1, b.bottom - 1), edge);
    }
    gcore::text(dc, tr("Update automatically"), &rect(b.right + sc(hwnd, 10), l.check.top, l.check.right, l.check.bottom), s.c.text, left);

    button(dc, s, &l.update, tr("Update now"), CMD_UPDATE, true, can_update(s));
    button(dc, s, &l.close, tr("Close"), CMD_CLOSE, false, s.phase != Phase::Working);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(s) = gcore::state::<Ui>(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
    match msg {
        WM_PAINT => {
            paint(hwnd, s);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            let l = layout(hwnd);
            let pad = sc(hwnd, 8);
            let _ = MoveWindow(s.edit, l.notes.left + pad, l.notes.top + pad, l.notes.right - l.notes.left - pad - 1, l.notes.bottom - l.notes.top - 2 * pad, true);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            let dc = HDC(wp.0 as *mut c_void);
            SetTextColor(dc, s.c.text);
            SetBkColor(dc, s.c.field);
            LRESULT(s.field_brush.0 as isize)
        }
        WM_MOUSEMOVE => {
            let h = hit(hwnd, s, gcore::lo(lp.0), gcore::hi(lp.0));
            if h != s.hot {
                s.hot = h;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            if !s.tracking {
                let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                s.tracking = TrackMouseEvent(&mut t).is_ok();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            s.tracking = false;
            if s.hot != 0 {
                s.hot = 0;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            s.down = hit(hwnd, s, gcore::lo(lp.0), gcore::hi(lp.0));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let h = hit(hwnd, s, gcore::lo(lp.0), gcore::hi(lp.0));
            let down = std::mem::take(&mut s.down);
            if h != 0 && h == down {
                command(hwnd, s, h);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            // Notifications of the edit box have a control handle in lparam; ours have none.
            if lp.0 == 0 {
                command(hwnd, s, wp.0 & 0xffff);
            }
            LRESULT(0)
        }
        MSG_CHECKED => {
            let result = *Box::from_raw(lp.0 as *mut Result<Release, Fail>);
            match result {
                Ok(rel) => {
                    let newer = pure::is_newer(&rel.tag, &s.installed);
                    s.phase = if newer { Phase::Available } else { Phase::UpToDate };
                    // A copy the installer did not make is never updated: say that instead.
                    s.status = if s.managed { tr(if newer { "An update is available." } else { "Gopher is up to date." }).to_string() } else { Fail::NotInstalled.message().to_string() };
                    set_notes(s, &rel.notes);
                    s.release = Some(rel);
                }
                Err(e) => {
                    s.phase = Phase::Failed;
                    s.status = e.message().to_string();
                }
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        MSG_PROGRESS => {
            if s.phase == Phase::Working {
                let pm = lp.0 as i32;
                if wp.0 == 1 {
                    s.status = tr("Installing...").to_string();
                    s.progress = Some(1000);
                } else {
                    s.status = if pm >= 0 { format!("{} {}%", tr("Downloading..."), pm / 10) } else { tr("Downloading...").to_string() };
                    s.progress = Some(pm);
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        MSG_APPLIED => {
            let result = *Box::from_raw(lp.0 as *mut Result<bool, Fail>);
            s.progress = None;
            match result {
                Ok(_) => {
                    s.phase = Phase::Done;
                    s.installed = engine::installed_version(&s.dir);
                    s.status = tr("Update installed.").to_string();
                }
                Err(e) => {
                    s.phase = Phase::Failed;
                    s.status = e.message().to_string();
                }
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_CLOSE => {
            command(hwnd, s, CMD_CLOSE);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Show the window and run until it is closed. Returns the process exit code.
pub fn run(dir: PathBuf, dark: bool, restart: bool, activate: bool) -> i32 {
    gcore::register_class(CLASS, wndproc, CS_HREDRAW | CS_VREDRAW);
    let c = if dark {
        Colors { bg: rgb(32, 32, 32), text: rgb(255, 255, 255), sub: rgb(166, 166, 166), ctl: rgb(51, 51, 51), ctl_hot: rgb(70, 70, 70), border: rgb(60, 60, 60), field: rgb(43, 43, 43), error: rgb(255, 120, 100), off: rgb(45, 45, 45) }
    } else {
        Colors { bg: rgb(242, 242, 242), text: rgb(0, 0, 0), sub: rgb(96, 96, 96), ctl: rgb(204, 204, 204), ctl_hot: rgb(184, 184, 184), border: rgb(204, 204, 204), field: rgb(255, 255, 255), error: rgb(196, 43, 28), off: rgb(225, 225, 225) }
    };
    unsafe {
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let dpi = GetDpiForSystem().max(96) as i32;
        let mut r = rect(0, 0, 560 * dpi / 96, 500 * dpi / 96);
        let _ = AdjustWindowRectEx(&mut r, style, false, WINDOW_EX_STYLE(0));
        let (wd, ht) = (r.right - r.left, r.bottom - r.top);
        let (x, y) = ((GetSystemMetrics(SM_CXSCREEN) - wd) / 2, (GetSystemMetrics(SM_CYSCREEN) - ht) / 2);
        let hwnd = gcore::create_window(CLASS, tr("Gopher Update"), style, WINDOW_EX_STYLE(0), rect(x.max(0), y.max(0), x.max(0) + wd, y.max(0) + ht), None);
        if hwnd.is_invalid() {
            return 1;
        }
        gcore::dark_titlebar(hwnd, dark);

        let px = |v: i32| sc(hwnd, v);
        let (edit_class, empty) = (w("EDIT"), w(""));
        let edit_style = WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32);
        let edit = CreateWindowExW(WINDOW_EX_STYLE(0), pcw(&edit_class), pcw(&empty), edit_style, 0, 0, 10, 10, Some(hwnd), None, Some(gcore::hinst()), None).unwrap_or_default();
        if dark {
            let theme = w("DarkMode_Explorer");
            let _ = SetWindowTheme(edit, pcw(&theme), PCWSTR::null());
        }
        let managed = engine::is_installed(&dir);
        let ui = Box::new(Ui {
            installed: engine::installed_version(&dir),
            managed,
            dir,
            dark,
            restart,
            field_brush: CreateSolidBrush(c.field),
            c,
            release: None,
            phase: Phase::Checking,
            status: if managed { tr("Checking for updates...") } else { Fail::NotInstalled.message() }.to_string(),
            progress: None,
            auto: engine::auto_update(),
            hot: 0,
            down: 0,
            tracking: false,
            edit,
            f_title: gcore::font(px(26), 300, "Segoe UI Light"),
            f_text: gcore::font(px(15), 400, gcore::UI_FACE),
            f_small: gcore::font(px(13), 400, gcore::UI_FACE),
            f_icon: gcore::font(px(14), 400, gcore::ICON_FACE),
        });
        let _ = ui.dark;
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(ui.f_small.0 as usize)), Some(LPARAM(1)));
        gcore::set_state(hwnd, Box::into_raw(ui));
        // Lay the edit box out now that the state exists.
        let rc = gcore::client(hwnd);
        SendMessageW(hwnd, WM_SIZE, Some(WPARAM(0)), Some(LPARAM(((rc.bottom as isize) << 16) | rc.right as isize)));

        let _ = ShowWindow(hwnd, if activate { SW_SHOWNORMAL } else { SW_SHOWNOACTIVATE });
        start_check(hwnd);

        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            // Enter / Esc work wherever the focus is (the notes box would swallow them).
            if m.message == WM_KEYDOWN && (m.wParam.0 == VK_RETURN.0 as usize || m.wParam.0 == VK_ESCAPE.0 as usize) {
                let cmd = if m.wParam.0 == VK_RETURN.0 as usize { CMD_UPDATE } else { CMD_CLOSE };
                let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(cmd), LPARAM(0));
                continue;
            }
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
    0
}
