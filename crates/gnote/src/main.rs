//! gnote: a small tabbed plain-text editor on top of the system RichEdit control.
//! No timers, no polling, nothing written to disk except the files the user saves.
#![windows_subsystem = "windows"]

mod doc;
mod find;
mod ops;
mod re;

use core::ffi::c_void;
use doc::{Enc, Eol};
use gcore::windows::core::{PCSTR, PWSTR};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::System::DataExchange::COPYDATASTRUCT;
use gcore::windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use gcore::windows::Win32::UI::Controls::Dialogs::*;
use gcore::windows::Win32::UI::Controls::{SetWindowTheme, NMHDR};
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pcw, rect, sc, w};
use re::sm;

const CLASS: &str = "GopherNote";
const APP_NAME: &str = "Notes";
const COPY_MAGIC: usize = 0x474E_4F54;
const WM_OPEN_PATH: u32 = WM_APP + 1;
const TAB_H: i32 = 30;
const STATUS_H: i32 = 24;

const ID_NEW: u32 = 101;
const ID_OPEN: u32 = 102;
const ID_SAVE: u32 = 103;
const ID_SAVEAS: u32 = 104;
const ID_CLOSETAB: u32 = 105;
const ID_NEWWIN: u32 = 106;
const ID_EXIT: u32 = 107;
const ID_NEXTTAB: u32 = 108;
const ID_PREVTAB: u32 = 109;
const ID_UNDO: u32 = 201;
const ID_REDO: u32 = 202;
const ID_CUT: u32 = 203;
const ID_COPY: u32 = 204;
const ID_PASTE: u32 = 205;
const ID_SELALL: u32 = 206;
const ID_DUP: u32 = 207;
const ID_DELLINE: u32 = 208;
const ID_UP: u32 = 209;
const ID_DOWN: u32 = 210;
const ID_UPPER: u32 = 211;
const ID_LOWER: u32 = 212;
const ID_DATE: u32 = 213;
const ID_FIND: u32 = 214;
const ID_REPLACE: u32 = 215;
const ID_FINDNEXT: u32 = 216;
const ID_FINDPREV: u32 = 217;
const ID_GOTO: u32 = 218;
const ID_ESC: u32 = 219;
const ID_DARK: u32 = 301;
const ID_WRAP: u32 = 302;
const ID_ZIN: u32 = 303;
const ID_ZOUT: u32 = 304;
const ID_ZRESET: u32 = 305;
const ID_EOL: u32 = 401; // +0 CRLF, +1 LF, +2 CR
const ID_ENC: u32 = 411; // +0..4 in ENCS order
const ENCS: [Enc; 5] = [Enc::Utf8, Enc::Utf8Bom, Enc::Utf16Le, Enc::Utf16Be, Enc::Ansi];
const EOLS: [Eol; 3] = [Eol::Crlf, Eol::Lf, Eol::Cr];

pub struct Theme {
    pub bg: COLORREF,
    pub fg: COLORREF,
    pub strip: COLORREF,
    pub dim: COLORREF,
    pub line: COLORREF,
    pub input: COLORREF,
    pub accent: COLORREF,
}

pub fn theme(dark: bool) -> Theme {
    let g = |v: u8| gcore::rgb(v, v, v);
    if dark {
        Theme { bg: g(0x1E), fg: g(0xD4), strip: g(0x2D), dim: g(0x9A), line: g(0x3F), input: g(0x3C), accent: gcore::accent() }
    } else {
        Theme { bg: g(0xFF), fg: g(0x1E), strip: g(0xF0), dim: g(0x60), line: g(0xD0), input: g(0xFF), accent: gcore::accent() }
    }
}

/// gcore::text must not be called with an empty string.
pub unsafe fn txt(dc: HDC, s: &str, r: &RECT, c: COLORREF, fmt: DRAW_TEXT_FORMAT) {
    if !s.is_empty() {
        gcore::text(dc, s, r, c, fmt);
    }
}

pub struct Tab {
    edit: HWND,
    path: String, // empty = untitled
    enc: Enc,
    eol: Eol,
    modified: bool,
}

impl Tab {
    fn name(&self) -> &str {
        if self.path.is_empty() {
            "Untitled"
        } else {
            self.path.rsplit(['\\', '/']).next().unwrap_or(&self.path)
        }
    }
}

pub struct App {
    pub hwnd: HWND,
    tabs: Vec<Tab>,
    cur: usize,
    pub dark: bool,
    wrap: bool,
    zoom: i32,
    pub font: HFONT,
    menu: HMENU,
    pub bar: HWND,
    pub bar_mode: u8,
    pub find_edit: HWND,
    pub repl_edit: HWND,
    pub goto_edit: HWND,
    pub match_case: bool,
    pub whole_word: bool,
    pub count: String,
    pub input_brush: HBRUSH,
}

impl App {
    /// Current editor (null HWND if there is no tab; all senders tolerate that).
    pub fn edit(&self) -> HWND {
        self.tabs.get(self.cur).map(|t| t.edit).unwrap_or_default()
    }

    fn tab_w(&self) -> i32 {
        let rc = gcore::client(self.hwnd);
        let n = self.tabs.len().max(1) as i32;
        ((rc.right - sc(self.hwnd, 34)) / n).clamp(sc(self.hwnd, 40), sc(self.hwnd, 190))
    }

    fn tab_rect(&self, i: usize) -> RECT {
        let tw = self.tab_w();
        rect(i as i32 * tw, 0, (i as i32 + 1) * tw, sc(self.hwnd, TAB_H))
    }

    fn strip_rect(&self) -> RECT {
        rect(0, 0, gcore::client(self.hwnd).right, sc(self.hwnd, TAB_H))
    }

    fn status_rect(&self) -> RECT {
        let rc = gcore::client(self.hwnd);
        rect(0, rc.bottom - sc(self.hwnd, STATUS_H), rc.right, rc.bottom)
    }
}

fn invalidate(hwnd: HWND, r: &RECT) {
    unsafe {
        let _ = InvalidateRect(Some(hwnd), Some(r), false);
    }
}

/// Position the bar and the current editor.
pub fn layout(app: &mut App) {
    let rc = gcore::client(app.hwnd);
    let th = sc(app.hwnd, TAB_H);
    let sh = sc(app.hwnd, STATUS_H);
    let bh = find::height(app);
    unsafe {
        let _ = MoveWindow(app.bar, 0, th, rc.right, bh, true);
        let ed = app.edit();
        if !ed.0.is_null() {
            let _ = MoveWindow(ed, 0, th + bh, rc.right, (rc.bottom - th - bh - sh).max(0), true);
        }
    }
}

fn refresh(app: &mut App) {
    let title = match app.tabs.get(app.cur) {
        Some(t) => format!("{}{} - {}", if t.modified { "*" } else { "" }, t.name(), APP_NAME),
        None => APP_NAME.to_string(),
    };
    let t = w(&title);
    unsafe {
        let _ = SetWindowTextW(app.hwnd, pcw(&t));
    }
    invalidate(app.hwnd, &app.strip_rect());
    invalidate(app.hwnd, &app.status_rect());
}

// ---------- theme ----------

/// Undocumented uxtheme ordinals 135 (SetPreferredAppMode) / 136 (FlushMenuThemes): dark popup
/// menus and scroll bars on Windows 10 1903+. Silently skipped if absent.
unsafe fn app_dark_mode(dark: bool) {
    let lib = w("uxtheme.dll");
    if let Ok(h) = LoadLibraryW(pcw(&lib)) {
        if let Some(f) = GetProcAddress(h, PCSTR(135 as *const u8)) {
            let f: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            f(if dark { 2 } else { 3 });
        }
        if let Some(f) = GetProcAddress(h, PCSTR(136 as *const u8)) {
            let f: unsafe extern "system" fn() = std::mem::transmute(f);
            f();
        }
    }
}

fn style_edit(app: &App, ed: HWND) {
    let t = theme(app.dark);
    re::style(ed, t.bg, t.fg);
    let th = w(if app.dark { "DarkMode_Explorer" } else { "Explorer" });
    unsafe {
        let _ = SetWindowTheme(ed, pcw(&th), None);
    }
}

fn apply_theme(app: &mut App) {
    unsafe {
        app_dark_mode(app.dark);
        let on = gcore::windows::core::BOOL(app.dark as i32);
        let _ = DwmSetWindowAttribute(app.hwnd, DWMWINDOWATTRIBUTE(20), &on as *const _ as *const c_void, 4);
        if !app.input_brush.0.is_null() {
            let _ = DeleteObject(app.input_brush.into());
        }
        app.input_brush = CreateSolidBrush(theme(app.dark).input);
        for i in 0..app.tabs.len() {
            style_edit(app, app.tabs[i].edit);
        }
        // make the non-client area pick up the new title-bar color
        sm(app.hwnd, WM_NCACTIVATE, 0, 0);
        sm(app.hwnd, WM_NCACTIVATE, (GetForegroundWindow() == app.hwnd) as usize, 0);
        let _ = RedrawWindow(Some(app.hwnd), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_ERASE | RDW_FRAME);
    }
}

// ---------- tabs ----------

fn new_tab(app: &mut App) -> bool {
    let ed = re::create(app.hwnd);
    if ed.0.is_null() {
        gcore::msg_box(Some(app.hwnd), "Could not create the editor control (Msftedit.dll).", APP_NAME, MB_ICONERROR);
        return false;
    }
    style_edit(app, ed);
    re::set_wrap(ed, app.wrap);
    re::set_zoom(ed, app.zoom);
    sm(ed, re::EM_EMPTYUNDOBUFFER, 0, 0);
    sm(ed, re::EM_SETMODIFY, 0, 0);
    app.tabs.push(Tab { edit: ed, path: String::new(), enc: Enc::Utf8, eol: Eol::Crlf, modified: false });
    switch_to(app, app.tabs.len() - 1);
    true
}

fn switch_to(app: &mut App, i: usize) {
    if i >= app.tabs.len() {
        return;
    }
    let old = app.edit();
    app.cur = i;
    let ed = app.edit();
    layout(app);
    unsafe {
        if old != ed && !old.0.is_null() {
            let _ = ShowWindow(old, SW_HIDE);
        }
        let _ = ShowWindow(ed, SW_SHOW);
        let _ = SetFocus(Some(ed));
    }
    refresh(app);
    find::recount(app);
}

/// Ask to save a modified tab. false = the user cancelled.
fn confirm(app: &mut App, i: usize) -> bool {
    if !app.tabs.get(i).map(|t| t.modified).unwrap_or(false) {
        return true;
    }
    switch_to(app, i);
    let q = format!("Save changes to {}?", app.tabs[i].name());
    match gcore::msg_box(Some(app.hwnd), &q, APP_NAME, MB_YESNOCANCEL | MB_ICONQUESTION) {
        IDYES => save(app, i, false),
        IDNO => true,
        _ => false,
    }
}

fn close_tab(app: &mut App, i: usize) {
    if i >= app.tabs.len() || !confirm(app, i) {
        return;
    }
    if app.tabs.len() == 1 {
        app.tabs[0].modified = false;
        unsafe {
            let _ = DestroyWindow(app.hwnd);
        }
        return;
    }
    let cur_edit = app.edit();
    let t = app.tabs.remove(i);
    unsafe {
        let _ = DestroyWindow(t.edit);
    }
    // keep showing the same tab unless it was the one closed
    let next = match app.tabs.iter().position(|x| x.edit == cur_edit) {
        Some(p) => p,
        None => i.min(app.tabs.len() - 1),
    };
    app.cur = next;
    switch_to(app, next);
}

// ---------- files ----------

/// Folder the chooser starts in: next to the current file, else Documents.
fn start_dir(app: &App) -> String {
    let cur = app.tabs.get(app.cur).map(|t| t.path.as_str()).unwrap_or("");
    match std::path::Path::new(cur).parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_string_lossy().into_owned(),
        _ => gcore::special_folder(5), // CSIDL_PERSONAL
    }
}

/// Gopher's own chooser; the system dialog only when gfiles.exe is not installed.
fn pick(app: &App, saving: bool, init: &str) -> Vec<String> {
    // "*.txt" only for an untitled tab, so a typed name without extension becomes .txt
    let filter = if saving && init.is_empty() { "*.txt" } else { "" };
    match gcore::pick_files(Some(app.hwnd), saving, &start_dir(app), filter) {
        gcore::Pick::Chosen(v) => v,
        gcore::Pick::Cancelled => Vec::new(),
        gcore::Pick::Unavailable => file_dialog(app, saving, init).into_iter().collect(),
    }
}

fn file_dialog(app: &App, saving: bool, init: &str) -> Option<String> {
    let mut buf = vec![0u16; 2048];
    for (i, c) in init.encode_utf16().take(2000).enumerate() {
        buf[i] = c;
    }
    let filter = w("All files\0*.*\0Text files (*.txt)\0*.txt\0");
    let ext = w("txt");
    let mut o = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: app.hwnd,
        lpstrFilter: pcw(&filter),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        Flags: OFN_EXPLORER | OFN_HIDEREADONLY | if saving { OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST } else { OFN_FILEMUSTEXIST },
        ..Default::default()
    };
    if saving {
        o.lpstrDefExt = pcw(&ext);
    }
    let ok = unsafe {
        if saving {
            GetSaveFileNameW(&mut o).as_bool()
        } else {
            GetOpenFileNameW(&mut o).as_bool()
        }
    };
    if ok {
        Some(gcore::from_w(&buf))
    } else {
        None
    }
}

fn save(app: &mut App, i: usize, save_as: bool) -> bool {
    let (ed, enc, eol, mut path) = match app.tabs.get(i) {
        Some(t) => (t.edit, t.enc, t.eol, t.path.clone()),
        None => return false,
    };
    if save_as || path.is_empty() {
        match pick(app, true, &path).into_iter().next() {
            Some(p) => path = p,
            None => return false,
        }
    }
    let res = unsafe {
        let old = SetCursor(LoadCursorW(None, IDC_WAIT).ok());
        let r = doc::save(ed, &path, enc, eol);
        SetCursor(Some(old));
        r
    };
    match res {
        Ok(()) => {
            sm(ed, re::EM_SETMODIFY, 0, 0);
            if let Some(t) = app.tabs.get_mut(i) {
                t.path = path;
                t.modified = false;
            }
            refresh(app);
            true
        }
        Err(e) => {
            gcore::msg_box(Some(app.hwnd), &format!("Could not save {path}\n\n{e}"), APP_NAME, MB_ICONERROR);
            false
        }
    }
}

fn same_path(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn open_path(app: &mut App, path: &str) {
    if let Some(i) = app.tabs.iter().position(|t| !t.path.is_empty() && same_path(&t.path, path)) {
        return switch_to(app, i);
    }
    let pristine = app.tabs.get(app.cur).map(|t| t.path.is_empty() && !t.modified && re::len(t.edit) == 0).unwrap_or(false);
    if !pristine && !new_tab(app) {
        return;
    }
    let i = app.cur;
    let ed = app.edit();
    let res = unsafe {
        let old = SetCursor(LoadCursorW(None, IDC_WAIT).ok());
        sm(ed, WM_SETREDRAW, 0, 0);
        sm(ed, re::EM_SETEVENTMASK, 0, 0);
        let r = doc::load(ed, path);
        sm(ed, re::EM_SETMODIFY, 0, 0);
        sm(ed, re::EM_EMPTYUNDOBUFFER, 0, 0);
        re::set_sel(ed, 0, 0);
        re::set_zoom(ed, app.zoom);
        sm(ed, re::EM_SETEVENTMASK, 0, re::ENM_CHANGE | re::ENM_SELCHANGE);
        sm(ed, WM_SETREDRAW, 1, 0);
        let _ = InvalidateRect(Some(ed), None, true);
        SetCursor(Some(old));
        r
    };
    match res {
        Ok((enc, eol)) => {
            let t = &mut app.tabs[i];
            t.path = path.to_string();
            t.enc = enc;
            t.eol = eol;
            t.modified = false;
        }
        // a name that does not exist yet: start a new file with that name
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let t = &mut app.tabs[i];
            t.path = path.to_string();
            t.modified = false;
        }
        Err(e) => {
            gcore::msg_box(Some(app.hwnd), &format!("Could not open {path}\n\n{e}"), APP_NAME, MB_ICONERROR);
        }
    }
    refresh(app);
}

unsafe fn drop_files(app: &mut App, h: HDROP) {
    let n = DragQueryFileW(h, u32::MAX, None);
    let mut paths = Vec::new();
    for i in 0..n {
        let mut buf = vec![0u16; 2048];
        if DragQueryFileW(h, i, Some(&mut buf)) > 0 {
            paths.push(gcore::from_w(&buf));
        }
    }
    DragFinish(h);
    for p in paths {
        open_path(app, &p);
    }
}

// ---------- commands ----------

fn set_zoom(app: &mut App, z: i32) {
    let z = z.clamp(20, 500);
    if z == app.zoom {
        return;
    }
    app.zoom = z;
    for t in &app.tabs {
        re::set_zoom(t.edit, z);
    }
    invalidate(app.hwnd, &app.status_rect());
}

fn mark_modified(app: &mut App) {
    let ed = app.edit();
    sm(ed, re::EM_SETMODIFY, 1, 0);
    if let Some(t) = app.tabs.get_mut(app.cur) {
        t.modified = true;
    }
    refresh(app);
}

fn command(app: &mut App, id: u32) {
    let ed = app.edit();
    // clipboard-style commands go to the find bar's edit control when it has the focus
    let focus = unsafe { GetFocus() };
    let target = if [app.find_edit, app.repl_edit, app.goto_edit].contains(&focus) { focus } else { ed };
    let n = app.tabs.len();
    match id {
        ID_NEW => {
            new_tab(app);
        }
        ID_OPEN => {
            for p in pick(app, false, "") {
                open_path(app, &p);
            }
        }
        ID_SAVE => {
            save(app, app.cur, false);
        }
        ID_SAVEAS => {
            save(app, app.cur, true);
        }
        ID_CLOSETAB => close_tab(app, app.cur),
        ID_NEWWIN => {
            if let Ok(exe) = std::env::current_exe() {
                gcore::shell_exec("open", &exe.to_string_lossy(), "--new-window", "");
            }
        }
        ID_EXIT => {
            sm(app.hwnd, WM_CLOSE, 0, 0);
        }
        ID_NEXTTAB if n > 1 => switch_to(app, (app.cur + 1) % n),
        ID_PREVTAB if n > 1 => switch_to(app, (app.cur + n - 1) % n),
        ID_UNDO => {
            sm(target, re::EM_UNDO, 0, 0);
        }
        ID_REDO => {
            sm(ed, re::EM_REDO, 0, 0);
        }
        ID_CUT => {
            sm(target, WM_CUT, 0, 0);
        }
        ID_COPY => {
            sm(target, WM_COPY, 0, 0);
        }
        ID_PASTE => {
            sm(target, WM_PASTE, 0, 0);
        }
        ID_SELALL => {
            sm(target, re::EM_SETSEL, 0, -1);
        }
        ID_DUP => ops::duplicate_line(ed),
        ID_DELLINE => ops::delete_line(ed),
        ID_UP => ops::move_line(ed, true),
        ID_DOWN => ops::move_line(ed, false),
        ID_UPPER => ops::change_case(ed, true),
        ID_LOWER => ops::change_case(ed, false),
        ID_DATE => ops::insert_datetime(ed),
        ID_FIND => find::show(app, find::FIND),
        ID_REPLACE => find::show(app, find::REPLACE),
        ID_GOTO => find::show(app, find::GOTO),
        ID_FINDNEXT | ID_FINDPREV => {
            if app.bar_mode != find::FIND && app.bar_mode != find::REPLACE {
                find::show(app, find::FIND);
            } else {
                find::next(app, id == ID_FINDNEXT, false);
            }
        }
        ID_ESC => find::hide(app),
        ID_DARK => {
            app.dark = !app.dark;
            apply_theme(app);
        }
        ID_WRAP => {
            app.wrap = !app.wrap;
            for t in &app.tabs {
                re::set_wrap(t.edit, app.wrap);
            }
            invalidate(app.hwnd, &app.status_rect());
        }
        ID_ZIN => set_zoom(app, app.zoom + 10),
        ID_ZOUT => set_zoom(app, app.zoom - 10),
        ID_ZRESET => set_zoom(app, 100),
        _ if (ID_EOL..ID_EOL + 3).contains(&id) => {
            let e = EOLS[(id - ID_EOL) as usize];
            if let Some(t) = app.tabs.get_mut(app.cur) {
                if t.eol != e {
                    t.eol = e;
                    mark_modified(app);
                }
            }
        }
        _ if (ID_ENC..ID_ENC + 5).contains(&id) => {
            let e = ENCS[(id - ID_ENC) as usize];
            if let Some(t) = app.tabs.get_mut(app.cur) {
                if t.enc != e {
                    t.enc = e;
                    mark_modified(app);
                }
            }
        }
        _ => {}
    }
}

// ---------- menu / accelerators ----------

unsafe fn build_menu() -> HMENU {
    let bar = CreateMenu().unwrap_or_default();
    let popup = |title: &str, items: &[(u32, &str)]| -> HMENU {
        let m = CreatePopupMenu().unwrap_or_default();
        for &(id, s) in items {
            if id == 0 {
                let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
            } else {
                let t = w(s);
                let _ = AppendMenuW(m, MF_STRING, id as usize, pcw(&t));
            }
        }
        if !title.is_empty() {
            let t = w(title);
            let _ = AppendMenuW(bar, MF_POPUP, m.0 as usize, pcw(&t));
        }
        m
    };
    popup(
        "&File",
        &[
            (ID_NEW, "&New tab\tCtrl+N"),
            (ID_NEWWIN, "New &window\tCtrl+Shift+N"),
            (ID_OPEN, "&Open...\tCtrl+O"),
            (ID_SAVE, "&Save\tCtrl+S"),
            (ID_SAVEAS, "Save &as...\tCtrl+Shift+S"),
            (0, ""),
            (ID_CLOSETAB, "&Close tab\tCtrl+W"),
            (ID_EXIT, "E&xit"),
        ],
    );
    popup(
        "&Edit",
        &[
            (ID_UNDO, "&Undo\tCtrl+Z"),
            (ID_REDO, "&Redo\tCtrl+Y"),
            (0, ""),
            (ID_CUT, "Cu&t\tCtrl+X"),
            (ID_COPY, "&Copy\tCtrl+C"),
            (ID_PASTE, "&Paste\tCtrl+V"),
            (ID_SELALL, "Select &all\tCtrl+A"),
            (0, ""),
            (ID_FIND, "&Find...\tCtrl+F"),
            (ID_REPLACE, "R&eplace...\tCtrl+H"),
            (ID_FINDNEXT, "Find &next\tF3"),
            (ID_FINDPREV, "Find pre&vious\tShift+F3"),
            (ID_GOTO, "&Go to line...\tCtrl+G"),
            (0, ""),
            (ID_DUP, "&Duplicate line\tCtrl+D"),
            (ID_DELLINE, "De&lete line\tCtrl+Shift+K"),
            (ID_UP, "Move line u&p\tAlt+Up"),
            (ID_DOWN, "Move line do&wn\tAlt+Down"),
            (ID_UPPER, "UPPER &case\tCtrl+Shift+U"),
            (ID_LOWER, "l&ower case\tCtrl+U"),
            (ID_DATE, "Insert date/ti&me\tF5"),
        ],
    );
    popup(
        "&View",
        &[
            (ID_DARK, "&Dark theme"),
            (ID_WRAP, "&Word wrap\tAlt+Z"),
            (0, ""),
            (ID_ZIN, "Zoom &in\tCtrl+Plus"),
            (ID_ZOUT, "Zoom &out\tCtrl+Minus"),
            (ID_ZRESET, "&Reset zoom\tCtrl+0"),
            (0, ""),
            (ID_NEXTTAB, "&Next tab\tCtrl+Tab"),
            (ID_PREVTAB, "&Previous tab\tCtrl+Shift+Tab"),
        ],
    );
    let fmt = CreatePopupMenu().unwrap_or_default();
    let eol = popup("", &[(ID_EOL, "Windows (CRLF)"), (ID_EOL + 1, "Unix (LF)"), (ID_EOL + 2, "Classic Mac (CR)")]);
    let enc = popup(
        "",
        &[(ID_ENC, "UTF-8"), (ID_ENC + 1, "UTF-8 with BOM"), (ID_ENC + 2, "UTF-16 LE"), (ID_ENC + 3, "UTF-16 BE"), (ID_ENC + 4, "ANSI")],
    );
    for (m, s) in [(eol, "&Line endings"), (enc, "&Encoding")] {
        let t = w(s);
        let _ = AppendMenuW(fmt, MF_POPUP, m.0 as usize, pcw(&t));
    }
    let t = w("F&ormat");
    let _ = AppendMenuW(bar, MF_POPUP, fmt.0 as usize, pcw(&t));
    bar
}

fn update_menu(app: &App) {
    let chk = |id: u32, on: bool| unsafe {
        CheckMenuItem(app.menu, id, (MF_BYCOMMAND | if on { MF_CHECKED } else { MF_UNCHECKED }).0);
    };
    chk(ID_DARK, app.dark);
    chk(ID_WRAP, app.wrap);
    if let Some(t) = app.tabs.get(app.cur) {
        for (i, e) in EOLS.iter().enumerate() {
            chk(ID_EOL + i as u32, *e == t.eol);
        }
        for (i, e) in ENCS.iter().enumerate() {
            chk(ID_ENC + i as u32, *e == t.enc);
        }
    }
}

unsafe fn accelerators() -> HACCEL {
    let c = FCONTROL | FVIRTKEY;
    let cs = FCONTROL | FSHIFT | FVIRTKEY;
    let a = FALT | FVIRTKEY;
    let k = |f: ACCEL_VIRT_FLAGS, key: u16, cmd: u32| ACCEL { fVirt: f, key, cmd: cmd as u16 };
    let t = [
        k(c, b'N' as u16, ID_NEW),
        k(c, b'T' as u16, ID_NEW),
        k(cs, b'N' as u16, ID_NEWWIN),
        k(c, b'O' as u16, ID_OPEN),
        k(c, b'S' as u16, ID_SAVE),
        k(cs, b'S' as u16, ID_SAVEAS),
        k(c, b'W' as u16, ID_CLOSETAB),
        k(c, VK_TAB.0, ID_NEXTTAB),
        k(cs, VK_TAB.0, ID_PREVTAB),
        k(c, b'F' as u16, ID_FIND),
        k(c, b'H' as u16, ID_REPLACE),
        k(c, b'G' as u16, ID_GOTO),
        k(FVIRTKEY, VK_F3.0, ID_FINDNEXT),
        k(FSHIFT | FVIRTKEY, VK_F3.0, ID_FINDPREV),
        k(FVIRTKEY, VK_ESCAPE.0, ID_ESC),
        k(c, b'D' as u16, ID_DUP),
        k(cs, b'K' as u16, ID_DELLINE),
        k(a, VK_UP.0, ID_UP),
        k(a, VK_DOWN.0, ID_DOWN),
        k(cs, b'U' as u16, ID_UPPER),
        k(c, b'U' as u16, ID_LOWER),
        k(FVIRTKEY, VK_F5.0, ID_DATE),
        k(a, b'Z' as u16, ID_WRAP),
        k(c, VK_OEM_PLUS.0, ID_ZIN),
        k(c, VK_ADD.0, ID_ZIN),
        k(c, VK_OEM_MINUS.0, ID_ZOUT),
        k(c, VK_SUBTRACT.0, ID_ZOUT),
        k(c, b'0' as u16, ID_ZRESET),
        k(c, VK_NUMPAD0.0, ID_ZRESET),
    ];
    CreateAcceleratorTableW(&t).unwrap_or_default()
}

// ---------- painting ----------

/// Draw one strip off-screen (bitmap the size of the strip only) and blit it.
unsafe fn buffered(real: HDC, r: RECT, f: impl FnOnce(HDC, RECT)) {
    let (cx, cy) = (r.right - r.left, r.bottom - r.top);
    if cx <= 0 || cy <= 0 {
        return;
    }
    let dc = CreateCompatibleDC(Some(real));
    let bmp = CreateCompatibleBitmap(real, cx, cy);
    let old = SelectObject(dc, bmp.into());
    f(dc, rect(0, 0, cx, cy));
    let _ = BitBlt(real, r.left, r.top, cx, cy, Some(dc), 0, 0, SRCCOPY);
    SelectObject(dc, old);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(dc);
}

fn status_text(app: &App) -> (String, String) {
    let t = match app.tabs.get(app.cur) {
        Some(t) => t,
        None => return (String::new(), String::new()),
    };
    let s = re::sel(t.edit);
    let line = sm(t.edit, re::EM_EXLINEFROMCHAR, 0, s.min as isize);
    let col = s.min as isize - sm(t.edit, re::EM_LINEINDEX, line as usize, 0).max(0);
    let lines = sm(t.edit, re::EM_GETLINECOUNT, 0, 0);
    let mut left = format!("Ln {}, Col {}", line + 1, col + 1);
    if s.max > s.min {
        left.push_str(&format!("      Sel {}", s.max - s.min));
    }
    left.push_str(&format!("      {lines} lines"));
    let wrap = if app.wrap { "Wrap      " } else { "" };
    (left, format!("{wrap}{}%      {}      {}", app.zoom, t.eol.name(), t.enc.name()))
}

unsafe fn paint(app: &App) {
    let mut ps = PAINTSTRUCT::default();
    let real = BeginPaint(app.hwnd, &mut ps);
    let t = theme(app.dark);
    let s = |v: i32| sc(app.hwnd, v);
    let vc = DT_SINGLELINE | DT_VCENTER;
    let strip = app.strip_rect();
    if ps.rcPaint.top < strip.bottom {
        buffered(real, strip, |dc, r| {
            gcore::fill(dc, &r, t.strip);
            let old = SelectObject(dc, app.font.into());
            for (i, tab) in app.tabs.iter().enumerate() {
                let tr = app.tab_rect(i);
                let active = i == app.cur;
                if active {
                    gcore::fill(dc, &tr, t.bg);
                    gcore::fill(dc, &rect(tr.left, 0, tr.right, s(2)), t.accent);
                } else {
                    gcore::fill(dc, &rect(tr.right - 1, s(7), tr.right, tr.bottom - s(7)), t.line);
                }
                let label = format!("{}{}", if tab.modified { "*" } else { "" }, tab.name());
                let lr = rect(tr.left + s(10), 0, tr.right - s(24), tr.bottom);
                txt(dc, &label, &lr, if active { t.fg } else { t.dim }, vc | DT_END_ELLIPSIS);
                txt(dc, "\u{00D7}", &rect(tr.right - s(24), 0, tr.right - s(4), tr.bottom), t.dim, vc | DT_CENTER);
            }
            let x = app.tabs.len() as i32 * app.tab_w();
            txt(dc, "+", &rect(x, 0, x + s(30), r.bottom), t.fg, vc | DT_CENTER);
            SelectObject(dc, old);
        });
    }
    let status = app.status_rect();
    if ps.rcPaint.bottom > status.top {
        buffered(real, status, |dc, r| {
            gcore::fill(dc, &r, t.strip);
            gcore::fill(dc, &rect(0, 0, r.right, 1), t.line);
            let old = SelectObject(dc, app.font.into());
            let (left, right) = status_text(app);
            let inner = rect(s(10), 0, r.right - s(10), r.bottom);
            txt(dc, &left, &inner, t.dim, vc);
            txt(dc, &right, &inner, t.dim, vc | DT_RIGHT);
            SelectObject(dc, old);
        });
    }
    let _ = EndPaint(app.hwnd, &ps);
}

/// Click in the tab strip. `close` = middle button.
fn strip_click(app: &mut App, x: i32, y: i32, close: bool) {
    if y >= sc(app.hwnd, TAB_H) {
        return;
    }
    let tw = app.tab_w();
    let i = (x / tw.max(1)) as usize;
    if i < app.tabs.len() {
        let on_x = x >= app.tab_rect(i).right - sc(app.hwnd, 24);
        if close || on_x {
            close_tab(app, i);
        } else {
            switch_to(app, i);
        }
    } else if !close && x < app.tabs.len() as i32 * tw + sc(app.hwnd, 30) {
        new_tab(app);
    }
}

// ---------- window procedure ----------

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let app = match gcore::state::<App>(hwnd) {
        Some(a) => a,
        None => return DefWindowProcW(hwnd, msg, wp, lp),
    };
    match msg {
        WM_SIZE => {
            layout(app);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        WM_PAINT => paint(app),
        WM_ERASEBKGND => return LRESULT(1),
        WM_SETFOCUS => {
            let _ = SetFocus(Some(app.edit()));
        }
        WM_COMMAND => {
            if lp.0 != 0 {
                if (wp.0 >> 16) & 0xffff == re::EN_CHANGE {
                    if let Some(i) = app.tabs.iter().position(|t| t.edit.0 as isize == lp.0) {
                        let m = sm(app.tabs[i].edit, re::EM_GETMODIFY, 0, 0) != 0;
                        if m != app.tabs[i].modified {
                            app.tabs[i].modified = m;
                            refresh(app);
                        }
                    }
                }
            } else {
                command(app, (wp.0 & 0xffff) as u32);
            }
        }
        WM_NOTIFY => {
            let h = &*(lp.0 as *const NMHDR);
            if h.code == re::EN_SELCHANGE && h.hwndFrom == app.edit() {
                invalidate(hwnd, &app.status_rect());
            }
        }
        WM_LBUTTONDOWN => strip_click(app, gcore::lo(lp.0), gcore::hi(lp.0), false),
        WM_MBUTTONDOWN => strip_click(app, gcore::lo(lp.0), gcore::hi(lp.0), true),
        WM_INITMENUPOPUP => update_menu(app),
        WM_COPYDATA => {
            let c = &*(lp.0 as *const COPYDATASTRUCT);
            if c.dwData != COPY_MAGIC {
                return LRESULT(0);
            }
            let n = (c.cbData / 2) as usize;
            let p = c.lpData as *const u16;
            let v: Vec<u16> = if p.is_null() { Vec::new() } else { (0..n).map(|i| p.add(i).read_unaligned()).collect() };
            // open after returning, so the sending process is not blocked by a load or a prompt
            let b = Box::into_raw(Box::new(String::from_utf16_lossy(&v)));
            if PostMessageW(Some(hwnd), WM_OPEN_PATH, WPARAM(0), LPARAM(b as isize)).is_err() {
                drop(Box::from_raw(b));
            }
            return LRESULT(1);
        }
        WM_OPEN_PATH => {
            if lp.0 != 0 {
                let path = Box::from_raw(lp.0 as *mut String);
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
                if path.is_empty() {
                    new_tab(app);
                } else {
                    open_path(app, &path);
                }
            }
        }
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            let _ = DeleteObject(app.font.into());
            app.font = gcore::font(sc(hwnd, 13), 400, gcore::UI_FACE);
            find::set_fonts(app);
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            find::arrange(app);
        }
        WM_CLOSE => {
            for i in 0..app.tabs.len() {
                if !confirm(app, i) {
                    return LRESULT(0);
                }
            }
            let _ = DestroyWindow(hwnd);
        }
        WM_DESTROY => PostQuitMessage(0),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

/// Messages handled before normal dispatch. true = consumed.
unsafe fn pre_translate(app: &mut App, m: &MSG) -> bool {
    let down = |k: VIRTUAL_KEY| GetKeyState(k.0 as i32) < 0;
    match m.message {
        WM_DROPFILES => {
            drop_files(app, HDROP(m.wParam.0 as *mut c_void));
            true
        }
        WM_MOUSEWHEEL if down(VK_CONTROL) => {
            let delta = ((m.wParam.0 >> 16) & 0xffff) as u16 as i16;
            set_zoom(app, app.zoom + if delta > 0 { 10 } else { -10 });
            true
        }
        WM_KEYDOWN => {
            let vk = VIRTUAL_KEY(m.wParam.0 as u16);
            let ctrl = down(VK_CONTROL);
            if vk == VK_RETURN && !ctrl {
                if m.hwnd == app.find_edit {
                    find::next(app, !down(VK_SHIFT), false);
                    return true;
                } else if m.hwnd == app.repl_edit {
                    find::replace_one(app);
                    return true;
                } else if m.hwnd == app.goto_edit {
                    find::goto_line(app);
                    return true;
                }
            }
            if vk == VK_TAB && !ctrl && app.bar_mode == find::REPLACE {
                if m.hwnd == app.find_edit || m.hwnd == app.repl_edit {
                    let other = if m.hwnd == app.find_edit { app.repl_edit } else { app.find_edit };
                    let _ = SetFocus(Some(other));
                    sm(other, re::EM_SETSEL, 0, -1);
                    return true;
                }
            }
            // RichEdit's built-in paragraph formatting shortcuts make no sense for plain text
            if ctrl && !down(VK_MENU) && m.hwnd == app.edit() {
                return matches!(vk.0 as u8, b'E' | b'R' | b'L' | b'J' | b'1' | b'2' | b'5') && vk.0 < 128;
            }
            false
        }
        _ => false,
    }
}

fn send_to_existing(target: HWND, path: &str) {
    let data: Vec<u16> = path.encode_utf16().collect();
    let cds = COPYDATASTRUCT { dwData: COPY_MAGIC, cbData: (data.len() * 2) as u32, lpData: data.as_ptr() as *mut c_void };
    sm(target, WM_COPYDATA, 0, &cds as *const COPYDATASTRUCT as isize);
}

fn main() {
    let mut files: Vec<String> = Vec::new();
    let mut new_window = false;
    for a in std::env::args_os().skip(1) {
        let s = a.to_string_lossy().into_owned();
        if s == "--new-window" {
            new_window = true;
        } else if !s.is_empty() {
            files.push(std::path::absolute(&s).map(|p| p.to_string_lossy().into_owned()).unwrap_or(s));
        }
    }
    unsafe {
        let class = w(CLASS);
        if !new_window {
            if let Ok(h) = FindWindowW(pcw(&class), None) {
                if !h.0.is_null() {
                    if files.is_empty() {
                        send_to_existing(h, "");
                    }
                    for f in &files {
                        send_to_existing(h, f);
                    }
                    let _ = SetForegroundWindow(h);
                    return;
                }
            }
        }
        let lib = w("Msftedit.dll");
        let _ = LoadLibraryW(pcw(&lib));
        gcore::register_class(CLASS, wnd_proc, WNDCLASS_STYLES(0));
        gcore::register_class(find::BAR_CLASS, find::bar_proc, WNDCLASS_STYLES(0));
        app_dark_mode(true);
        let hwnd = gcore::create_window(
            CLASS,
            APP_NAME,
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            WINDOW_EX_STYLE(0),
            rect(CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT + 1000, CW_USEDEFAULT + 700),
            None,
        );
        if hwnd.0.is_null() {
            return;
        }
        let app = Box::into_raw(Box::new(App {
            hwnd,
            tabs: Vec::new(),
            cur: 0,
            dark: true,
            wrap: false,
            zoom: 100,
            font: gcore::font(sc(hwnd, 13), 400, gcore::UI_FACE),
            menu: build_menu(),
            bar: HWND::default(),
            bar_mode: find::HIDDEN,
            find_edit: HWND::default(),
            repl_edit: HWND::default(),
            goto_edit: HWND::default(),
            match_case: false,
            whole_word: false,
            count: String::new(),
            input_brush: HBRUSH::default(),
        }));
        let a = &mut *app;
        let _ = SetMenu(hwnd, Some(a.menu));
        find::create(a);
        gcore::set_state(hwnd, app);
        let _ = SetWindowPos(hwnd, None, 0, 0, sc(hwnd, 1000), sc(hwnd, 700), SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        DragAcceptFiles(hwnd, true);
        apply_theme(a);
        if !new_tab(a) {
            return;
        }
        // show first: a big file then loads behind a visible window instead of a missing one
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
        for f in &files {
            open_path(a, f);
        }
        let _ = SetFocus(Some(a.edit()));

        let acc = accelerators();
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            if pre_translate(&mut *app, &m) {
                continue;
            }
            if TranslateAcceleratorW(hwnd, acc, &m) != 0 {
                continue;
            }
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}
