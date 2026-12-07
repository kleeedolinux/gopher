//! gfiles: lean native file manager for the Gopher shell. No dependency on explorer.exe.
#![windows_subsystem = "windows"]

mod fsops;
mod shell;
mod thumbs;

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::Ordering;

use fsops::*;
use gcore::windows::core::{PCWSTR, PWSTR};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::Storage::FileSystem::*;
use gcore::windows::Win32::System::Com::CoTaskMemFree;
use gcore::windows::Win32::System::Ole::{OleFlushClipboard, OleInitialize, OleUninitialize};
use gcore::windows::Win32::UI::Controls::*;
use gcore::windows::Win32::UI::HiDpi::GetDpiForSystem;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::Shell::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{from_pw, from_w, hi, lo, pcw, rect, rgb, sc, w};

extern "system" {
    fn SetErrorMode(mode: u32) -> u32;
}

const ID_BACK: i32 = 1;
const ID_FWD: i32 = 2;
const ID_UP: i32 = 3;
const ID_REFRESH: i32 = 4;
const ID_ADDR: i32 = 10;
const ID_FILTER: i32 = 11;
const ID_LIST: i32 = 20;
const ID_SIDE: i32 = 21;
const ID_NAME: i32 = 30;
const ID_OK: i32 = 31;
const ID_CANCEL: i32 = 32;

const WM_STATUS: u32 = WM_APP + 3;
const WM_RENAME: u32 = WM_APP + 4;
const T_THUMB: usize = 3;
const THUMB_BUDGET: usize = 48 << 20;
const ST_FOC: LIST_VIEW_ITEM_STATE_FLAGS = LIST_VIEW_ITEM_STATE_FLAGS(1);
const ST_SEL: LIST_VIEW_ITEM_STATE_FLAGS = LIST_VIEW_ITEM_STATE_FLAGS(2);
const ST_SELFOC: LIST_VIEW_ITEM_STATE_FLAGS = LIST_VIEW_ITEM_STATE_FLAGS(3);
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;
const T_REFRESH: usize = 1;
const T_DRIVES: usize = 2;

const M_NEWFOLDER: usize = 100;
const M_PASTE: usize = 101;
const M_REFRESH: usize = 102;
const M_SELALL: usize = 103;
const M_HIDDEN: usize = 104;
const M_TERMINAL: usize = 105;
const M_PROPS: usize = 106;
const M_NEWTEXT: usize = 107;
const M_VIEW: usize = 110; // +0 extra large .. +5 details (menu order)
const M_PREVIEW: usize = 116;
const M_SORT: usize = 120; // +column, +4 ascending, +5 descending
/// View modes, smallest to largest (Ctrl+wheel order): details, list, small, medium, large, extra large.
const MODE_NAMES: [&str; 6] = ["details", "list", "small", "medium", "large", "xlarge"];
/// Thumbnail edge in 96-dpi pixels per mode; 0 = no thumbnails (system small icons).
const MODE_PX: [i32; 6] = [0, 0, 0, 48, 96, 256];
const TEXT_EXTS: [&str; 34] = [
    ".txt", ".md", ".log", ".ini", ".cfg", ".conf", ".toml", ".json", ".xml", ".yml", ".yaml", ".csv", ".rs", ".c", ".h", ".cpp", ".hpp", ".cs", ".java", ".kt", ".go", ".py", ".js",
    ".ts", ".html", ".css", ".sh", ".bat", ".cmd", ".ps1", ".sql", ".lock", ".gitignore", ".svg",
];

const IMAGE_EXTS: [&str; 9] = [".jpg", ".jpeg", ".png", ".bmp", ".gif", ".ico", ".tif", ".tiff", ".webp"];

fn sm(h: HWND, m: u32, wp: usize, lp: isize) -> isize {
    unsafe { SendMessageW(h, m, Some(WPARAM(wp)), Some(LPARAM(lp))).0 }
}

fn lower(c: u16) -> u16 {
    if c < 128 {
        if (b'A' as u16..=b'Z' as u16).contains(&c) {
            c + 32
        } else {
            c
        }
    } else {
        match char::from_u32(c as u32).and_then(|ch| ch.to_lowercase().next()) {
            Some(l) if (l as u32) < 0x10000 => l as u16,
            _ => c,
        }
    }
}

fn contains_ci(hay: &[u16], needle: &[u16]) -> bool {
    if needle.len() > hay.len() {
        return false;
    }
    (0..=hay.len() - needle.len()).any(|i| hay[i..i + needle.len()].iter().zip(needle).all(|(&a, &b)| lower(a) == b))
}

fn starts_ci(hay: &[u16], needle: &[u16]) -> bool {
    needle.len() <= hay.len() && hay.iter().zip(needle).all(|(&a, &b)| lower(a) == b)
}

/// Case-insensitive wildcard match (`*`, `?`); `pat` is already lower-cased.
fn wild(pat: &[u16], s: &[u16]) -> bool {
    let (mut p, mut i) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while i < s.len() {
        if p < pat.len() && (pat[p] == b'?' as u16 || pat[p] == lower(s[i])) {
            p += 1;
            i += 1;
        } else if p < pat.len() && pat[p] == b'*' as u16 {
            star = Some((p, i));
            p += 1;
        } else if let Some((sp, si)) = star {
            p = sp + 1;
            i = si + 1;
            star = Some((sp, si + 1));
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|&c| c == b'*' as u16)
}

/// Command-line options. `--pick` turns the window into a file chooser that prints the choice to stdout.
#[derive(Default)]
struct Opts {
    pick: bool,
    save: bool,
    dir: String,
    filter: String,
    view: Option<usize>,
    preview: bool,
}

fn parse_args() -> Opts {
    let mut o = Opts::default();
    let mut rest: Vec<String> = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--pick" => o.pick = true,
            "--save" => o.save = true,
            "--dir" => o.dir = it.next().unwrap_or_default(),
            "--filter" => o.filter = it.next().unwrap_or_default(),
            "--view" => o.view = it.next().and_then(|v| MODE_NAMES.iter().position(|m| *m == v)),
            "--preview" => o.preview = true,
            _ => rest.push(a),
        }
    }
    if o.dir.trim().is_empty() {
        o.dir = rest.join(" ");
    }
    o
}

fn eq_ci(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.to_lowercase() == b.to_lowercase()
}

/// Colors of the current theme (follows the Windows app theme).
struct Pal {
    bg: COLORREF,
    bar: COLORREF,
    text: COLORREF,
    dim: COLORREF,
    line: COLORREF,
    press: COLORREF,
}

/// ListView subclass: custom-draws the column header in dark mode (its notifications go to the ListView, not to us).
unsafe extern "system" fn list_sub(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, data: usize) -> LRESULT {
    if msg == WM_NOTIFY && data != 0 {
        let a = &*(data as *const App);
        let hdr = &*(lp.0 as *const NMHDR);
        if a.dark && hdr.code == NM_CUSTOMDRAW && hdr.hwndFrom == a.header {
            let cd = &*(lp.0 as *const NMCUSTOMDRAW);
            match cd.dwDrawStage.0 {
                1 => {
                    // CDDS_PREPAINT: paint the whole strip, then ask for per-item callbacks.
                    gcore::fill(cd.hdc, &gcore::client(a.header), a.pal().bg);
                    return LRESULT(0x20);
                }
                0x10001 => {
                    a.draw_header(cd);
                    return LRESULT(4); // CDRF_SKIPDEFAULT
                }
                _ => {}
            }
        }
    }
    DefSubclassProc(h, msg, wp, lp)
}

/// Dark theme wanted? Follows the Windows app theme; GFILES_THEME=dark|light overrides it.
fn want_dark() -> bool {
    match std::env::var("GFILES_THEME").as_deref() {
        Ok("dark") => true,
        Ok("light") => false,
        _ => gcore::is_dark(),
    }
}

/// Cached thumbnail (HBITMAP as isize, 0 = the shell has none).
struct Thumb {
    bmp: isize,
    w: i32,
    h: i32,
    opaque: bool,
    tick: u64,
}

/// Preview pane window: all state lives in App.
unsafe extern "system" fn pv_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match (msg, gcore::state::<App>(hwnd)) {
        (WM_PAINT, Some(a)) => {
            a.paint_preview(hwnd);
            LRESULT(0)
        }
        (WM_ERASEBKGND, _) => LRESULT(1),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

struct ExtInfo {
    icon: i32,
    tname: Vec<u16>,
    /// Icon differs per file (.exe/.lnk/.ico): resolved lazily from the real file.
    real: bool,
}

/// Icon index + type name for an extension, without touching any file.
unsafe fn ext_info(name: &[u16], dir: bool) -> ExtInfo {
    let mut n: Vec<u16> = name.to_vec();
    n.push(0);
    let mut fi = SHFILEINFOW::default();
    SHGetFileInfoW(
        pcw(&n),
        if dir { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL },
        Some(&mut fi),
        std::mem::size_of::<SHFILEINFOW>() as u32,
        SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES | SHGFI_TYPENAME,
    );
    let len = fi.szTypeName.iter().position(|&c| c == 0).unwrap_or(0);
    ExtInfo { icon: fi.iIcon, tname: fi.szTypeName[..len].to_vec(), real: false }
}

/// System small image list handle and the real icon index of `path` (0 handle on failure).
unsafe fn sys_icon(path: &str, use_attr: bool) -> (usize, i32) {
    let p = wpath(path);
    let mut fi = SHFILEINFOW::default();
    let mut flags = SHGFI_SYSICONINDEX | SHGFI_SMALLICON;
    if use_attr {
        flags |= SHGFI_USEFILEATTRIBUTES;
    }
    let h = SHGetFileInfoW(pcw(&p), FILE_ATTRIBUTE_DIRECTORY, Some(&mut fi), std::mem::size_of::<SHFILEINFOW>() as u32, flags);
    (h, fi.iIcon)
}

struct App {
    hwnd: HWND,
    list: HWND,
    side: HWND,
    addr: HWND,
    filter: HWND,
    header: HWND,
    dark: bool,
    brush: HBRUSH,
    bar_brush: HBRUSH,
    status_text: String,
    vmode: usize,
    thumb_px: i32,
    il_large: usize,
    il_dummy: HIMAGELIST,
    memdc: HDC,
    thumbs: HashMap<u64, Thumb>,
    pending: HashSet<u64>,
    thumb_bytes: usize,
    tick: u64,
    tgen: u32,
    thumb_dirty: bool,

    // Preview pane (Alt+P).
    pane: HWND,
    pv_on: bool,
    pv_gen: u32,
    pv_key: u64,
    pv_path: String,
    pv_name: String,
    pv_info: Vec<String>,
    pv_text: String,
    pv_msg: String,
    pv_img: (isize, i32, i32, bool),
    btn: [HWND; 4],
    font: HFONT,
    ifont: HFONT,
    last_focus: HWND,

    /// Folder we are navigating to / showing in the address bar.
    path: String,
    /// Folder the current `entries` belong to (differs from `path` while a listing is in flight).
    shown: String,
    hist: Vec<String>,
    hpos: usize,

    entries: Vec<Entry>,
    names: Vec<u16>,
    view: Vec<u32>,
    exts: Vec<ExtInfo>,
    extmap: HashMap<Vec<u16>, u16>,
    filter_text: Vec<u16>,
    sort_col: i32,
    sort_desc: bool,
    show_hidden: bool,

    gen: u32,
    loading: bool,
    err: u32,
    pending_sel: Option<String>,
    pending_rename: bool,
    rename_job: Option<(String, String)>,
    watch: isize,
    places: Vec<String>,
    refresh_pending: bool,
    status_pending: bool,
    editing: bool,
    gview: Option<Option<String>>,

    // Picker mode (--pick): file-name row + OK/Cancel, result on stdout.
    pick: bool,
    save: bool,
    pats: Vec<Vec<u16>>,
    def_ext: String,
    name_lbl: HWND,
    name: HWND,
    ok: HWND,
    cancel: HWND,
    auto_name: String,
    exit_code: i32,
}

impl App {
    fn new(hwnd: HWND) -> App {
        App {
            hwnd,
            list: HWND::default(),
            side: HWND::default(),
            addr: HWND::default(),
            filter: HWND::default(),
            header: HWND::default(),
            dark: false,
            brush: HBRUSH::default(),
            bar_brush: HBRUSH::default(),
            status_text: String::new(),
            vmode: 0,
            thumb_px: 0,
            il_large: 0,
            il_dummy: HIMAGELIST::default(),
            memdc: HDC::default(),
            thumbs: HashMap::new(),
            pending: HashSet::new(),
            thumb_bytes: 0,
            tick: 0,
            tgen: 0,
            thumb_dirty: false,
            pane: HWND::default(),
            pv_on: false,
            pv_gen: 0,
            pv_key: 0,
            pv_path: String::new(),
            pv_name: String::new(),
            pv_info: Vec::new(),
            pv_text: String::new(),
            pv_msg: String::new(),
            pv_img: (0, 0, 0, false),
            btn: [HWND::default(); 4],
            font: HFONT::default(),
            ifont: HFONT::default(),
            last_focus: HWND::default(),
            path: String::new(),
            shown: String::new(),
            hist: Vec::new(),
            hpos: 0,
            entries: Vec::new(),
            names: Vec::new(),
            view: Vec::new(),
            exts: Vec::new(),
            extmap: HashMap::new(),
            filter_text: Vec::new(),
            sort_col: 0,
            sort_desc: false,
            show_hidden: false,
            gen: 0,
            loading: false,
            err: 0,
            pending_sel: None,
            pending_rename: false,
            rename_job: None,
            watch: 0,
            places: Vec::new(),
            refresh_pending: false,
            status_pending: false,
            editing: false,
            gview: None,
            pick: false,
            save: false,
            pats: Vec::new(),
            def_ext: String::new(),
            name_lbl: HWND::default(),
            name: HWND::default(),
            ok: HWND::default(),
            cancel: HWND::default(),
            auto_name: String::new(),
            exit_code: 0,
        }
    }

    unsafe fn child(&self, class: &str, text: &str, style: u32, ex: WINDOW_EX_STYLE, id: i32) -> HWND {
        let h = gcore::create_window(class, text, WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style), ex, rect(0, 0, 10, 10), Some(self.hwnd));
        SetWindowLongPtrW(h, GWLP_ID, id as isize);
        h
    }

    unsafe fn init(&mut self) {
        for (i, id) in [ID_BACK, ID_FWD, ID_UP, ID_REFRESH].into_iter().enumerate() {
            self.btn[i] = self.child("BUTTON", "", BS_OWNERDRAW as u32, WINDOW_EX_STYLE(0), id);
        }
        self.addr = self.child("EDIT", "", ES_AUTOHSCROLL as u32 | WS_TABSTOP.0, WS_EX_CLIENTEDGE, ID_ADDR);
        self.filter = self.child("EDIT", "", ES_AUTOHSCROLL as u32 | WS_TABSTOP.0, WS_EX_CLIENTEDGE, ID_FILTER);
        let cue = w("Filter");
        sm(self.filter, EM_SETCUEBANNER, 1, cue.as_ptr() as isize);
        let _ = SHAutoComplete(self.addr, SHACF_FILESYS_DIRS | SHACF_AUTOSUGGEST_FORCE_ON);

        self.side = self.child(
            "SysListView32",
            "",
            LVS_REPORT | LVS_NOCOLUMNHEADER | LVS_SINGLESEL | LVS_SHAREIMAGELISTS | LVS_SHOWSELALWAYS | WS_TABSTOP.0,
            WINDOW_EX_STYLE(0),
            ID_SIDE,
        );
        self.list = self.child(
            "SysListView32",
            "",
            LVS_REPORT | LVS_OWNERDATA | LVS_SHAREIMAGELISTS | LVS_SHOWSELALWAYS | LVS_EDITLABELS | WS_TABSTOP.0 | if self.save { LVS_SINGLESEL } else { 0 },
            WINDOW_EX_STYLE(0),
            ID_LIST,
        );
        if self.pick {
            self.name_lbl = self.child("STATIC", "File name:", 0, WINDOW_EX_STYLE(0), -1);
            self.name = self.child("EDIT", "", ES_AUTOHSCROLL as u32 | WS_TABSTOP.0, WS_EX_CLIENTEDGE, ID_NAME);
            self.ok = self.child("BUTTON", if self.save { "Save" } else { "Open" }, BS_DEFPUSHBUTTON as u32 | WS_TABSTOP.0, WINDOW_EX_STYLE(0), ID_OK);
            self.cancel = self.child("BUTTON", "Cancel", WS_TABSTOP.0, WINDOW_EX_STYLE(0), ID_CANCEL);
        }

        self.header = HWND(sm(self.list, LVM_GETHEADER, 0, 0) as *mut c_void);
        let _ = SetWindowSubclass(self.list, Some(list_sub), 1, self as *mut App as usize);
        for h in [self.side, self.list] {
            let ex = (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_LABELTIP) as isize;
            sm(h, LVM_SETEXTENDEDLISTVIEWSTYLE, ex as usize, ex);
        }
        sm(self.list, LVM_SETCALLBACKMASK, LVIS_CUT.0 as usize, 0);

        // Extension cache: slot 0 = folder, slot 1 = file without a known extension.
        let folder: Vec<u16> = "folder".encode_utf16().collect();
        let plain: Vec<u16> = "file".encode_utf16().collect();
        self.exts.push(ext_info(&folder, true));
        self.exts.push(ext_info(&plain, false));
        let (il, _) = sys_icon("C:\\", true);
        if il != 0 {
            sm(self.list, LVM_SETIMAGELIST, 1, il as isize);
            sm(self.side, LVM_SETIMAGELIST, 1, il as isize);
        }
        // Same indices, 32px variant, for the icon view.
        let root = w("C:\\");
        let mut fi = SHFILEINFOW::default();
        let big = SHGetFileInfoW(pcw(&root), FILE_ATTRIBUTE_DIRECTORY, Some(&mut fi), std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_SYSICONINDEX | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES);
        self.il_large = big;
        gcore::register_class("GopherPreview", pv_proc, WNDCLASS_STYLES(0));
        self.pane = gcore::create_window("GopherPreview", "", WS_CHILD, WINDOW_EX_STYLE(0), rect(0, 0, 10, 10), Some(self.hwnd));
        gcore::set_state(self.pane, self as *mut App);

        let cols: [(&str, i32, bool); 4] = [("Name", 320, false), ("Date modified", 140, false), ("Type", 160, false), ("Size", 100, true)];
        for (i, (name, cx, right)) in cols.into_iter().enumerate() {
            let mut t = w(name);
            let col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT | LVCF_SUBITEM,
                fmt: if right { LVCFMT_RIGHT } else { LVCFMT_LEFT },
                cx: sc(self.hwnd, cx),
                pszText: PWSTR(t.as_mut_ptr()),
                iSubItem: i as i32,
                ..Default::default()
            };
            sm(self.list, LVM_INSERTCOLUMNW, i, &col as *const _ as isize);
        }
        let col = LVCOLUMNW { mask: LVCF_WIDTH, cx: sc(self.hwnd, 180), ..Default::default() };
        sm(self.side, LVM_INSERTCOLUMNW, 0, &col as *const _ as isize);

        self.make_fonts();
        self.apply_theme();
        self.arrows();
        self.build_side();
        self.layout();
    }

    fn pal(&self) -> Pal {
        if self.dark {
            Pal { bg: rgb(32, 32, 32), bar: rgb(43, 43, 43), text: rgb(240, 240, 240), dim: rgb(110, 110, 110), line: rgb(64, 64, 64), press: rgb(70, 70, 70) }
        } else {
            Pal { bg: rgb(255, 255, 255), bar: rgb(240, 240, 240), text: rgb(30, 30, 30), dim: rgb(190, 190, 190), line: rgb(229, 229, 229), press: rgb(204, 228, 247) }
        }
    }

    /// Apply the Windows app theme (light / dark) to the window and every control.
    unsafe fn apply_theme(&mut self) {
        self.dark = want_dark();
        gcore::dark_titlebar(self.hwnd, self.dark);
        let p = self.pal();
        if !self.brush.is_invalid() {
            let _ = DeleteObject(self.brush.into());
            let _ = DeleteObject(self.bar_brush.into());
        }
        self.brush = CreateSolidBrush(p.bg);
        self.bar_brush = CreateSolidBrush(p.bar);
        let set = |h: HWND, dark_name: &str, light_name: &str| {
            if h.is_invalid() {
                return;
            }
            let name = if self.dark { dark_name } else { light_name };
            let n = w(name);
            let _ = SetWindowTheme(h, if name.is_empty() { PCWSTR::null() } else { pcw(&n) }, PCWSTR::null());
        };
        for h in [self.side, self.list] {
            set(h, "DarkMode_Explorer", "Explorer");
            sm(h, LVM_SETBKCOLOR, 0, p.bg.0 as isize);
            sm(h, LVM_SETTEXTBKCOLOR, 0, p.bg.0 as isize);
            sm(h, LVM_SETTEXTCOLOR, 0, p.text.0 as isize);
        }
        set(self.header, "DarkMode_ItemsView", "");
        for h in [self.addr, self.filter, self.name] {
            set(h, "DarkMode_CFD", "");
        }
        for h in [self.ok, self.cancel] {
            set(h, "DarkMode_Explorer", "");
        }
        let _ = RedrawWindow(Some(self.hwnd), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME);
    }

    /// Dark-mode column header item: background, divider, label and sort arrow.
    unsafe fn draw_header(&self, cd: &NMCUSTOMDRAW) {
        let p = self.pal();
        let (dc, rc) = (cd.hdc, cd.rc);
        let hot = cd.uItemState.0 & 0x40 != 0; // CDIS_HOT
        gcore::fill(dc, &rc, if hot { p.press } else { p.bg });
        gcore::fill(dc, &rect(rc.right - 1, rc.top, rc.right, rc.bottom), p.line);
        let mut buf = [0u16; 64];
        let mut it = HDITEMW { mask: HDI_TEXT | HDI_FORMAT, pszText: PWSTR(buf.as_mut_ptr()), cchTextMax: 64, ..Default::default() };
        sm(self.header, HDM_GETITEMW, cd.dwItemSpec, &mut it as *mut _ as isize);
        let pad = sc(self.hwnd, 6);
        let tr = rect(rc.left + pad, rc.top, rc.right - pad, rc.bottom);
        let align = if it.fmt.0 & 1 != 0 { DT_RIGHT } else { DT_LEFT };
        gcore::text(dc, &from_w(&buf), &tr, p.text, align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        if cd.dwItemSpec as i32 == self.sort_col {
            // Small triangle at the top centre, like Explorer.
            let cx = (rc.left + rc.right) / 2;
            for i in 0..4 {
                let y = if self.sort_desc { rc.top + 5 - i } else { rc.top + 2 + i };
                gcore::fill(dc, &rect(cx - i, y, cx + i + 1, y + 1), p.dim);
            }
        }
    }

    unsafe fn status_rect(&self) -> RECT {
        let rc = gcore::client(self.hwnd);
        rect(0, rc.bottom - sc(self.hwnd, 24), rc.right, rc.bottom)
    }

    unsafe fn set_sort(&mut self, col: i32, desc: bool) {
        self.sort_col = col;
        self.sort_desc = desc;
        self.clear_sel();
        self.build_view();
        self.apply_view(false);
        self.arrows();
        let _ = InvalidateRect(Some(self.header), None, true);
    }

    /// Switch view mode (index into MODE_NAMES). Icon modes >= medium draw shell thumbnails.
    unsafe fn set_view(&mut self, mode: usize) {
        let mode = mode.min(MODE_PX.len() - 1);
        let px = if MODE_PX[mode] > 0 { sc(self.hwnd, MODE_PX[mode]) } else { 0 };
        if px != self.thumb_px {
            self.thumbs_clear();
        }
        self.vmode = mode;
        self.thumb_px = px;
        if px > 0 {
            // An empty image list of the right size makes the ListView reserve the cell; we paint the picture.
            let old = self.il_dummy;
            self.il_dummy = ImageList_Create(px, px, ILC_COLOR32, 0, 1);
            sm(self.list, LVM_SETIMAGELIST, 0, self.il_dummy.0 as isize);
            if !old.is_invalid() {
                let _ = ImageList_Destroy(Some(old));
            }
            sm(self.list, LVM_SETVIEW, 0, 0);
            let (cx, cy) = (px + sc(self.hwnd, 24), px + sc(self.hwnd, 36));
            sm(self.list, LVM_SETICONSPACING, 0, (cx | cy << 16) as isize);
        } else {
            sm(self.list, LVM_SETVIEW, [1usize, 3, 2][mode], 0);
        }
        let _ = InvalidateRect(Some(self.list), None, true);
    }

    // ---------- thumbnails ----------

    /// Cache key of an entry: name + mtime + size, so a refresh of the same folder keeps its thumbnails.
    fn tkey(&self, ei: usize) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let (mt, sz) = self.entries.get(ei).map(|e| (e.mtime, e.size)).unwrap_or((0, 0));
        for v in self.name_w(ei).iter().map(|&c| c as u64).chain([mt, sz]) {
            h ^= v;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    /// Drop every cached / queued thumbnail (folder or size changed).
    unsafe fn thumbs_clear(&mut self) {
        for (_, t) in self.thumbs.drain() {
            thumbs::free(t.bmp);
        }
        self.pending.clear();
        self.thumb_bytes = 0;
        self.tgen = self.tgen.wrapping_add(1);
        thumbs::TGEN.store(self.tgen, Ordering::Relaxed);
    }

    /// Draw a bitmap centred in `r`, scaled down to fit if needed.
    unsafe fn draw_bmp(&mut self, dc: HDC, r: &RECT, img: (isize, i32, i32, bool)) {
        let (bmp, w_, h_, opaque) = img;
        let (rw, rh) = (r.right - r.left, r.bottom - r.top);
        if bmp == 0 || w_ <= 0 || h_ <= 0 || rw <= 0 || rh <= 0 {
            return;
        }
        let (mut dw, mut dh) = (w_, h_);
        if dw > rw || dh > rh {
            let k = f64::min(rw as f64 / w_ as f64, rh as f64 / h_ as f64);
            dw = ((w_ as f64 * k) as i32).max(1);
            dh = ((h_ as f64 * k) as i32).max(1);
        }
        let (x, y) = (r.left + (rw - dw) / 2, r.top + (rh - dh) / 2);
        if self.memdc.is_invalid() {
            self.memdc = CreateCompatibleDC(None);
        }
        let old = SelectObject(self.memdc, HBITMAP(bmp as *mut c_void).into());
        if opaque {
            SetStretchBltMode(dc, HALFTONE);
            let _ = StretchBlt(dc, x, y, dw, dh, Some(self.memdc), 0, 0, w_, h_, SRCCOPY);
        } else {
            let bf = BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: 1 };
            let _ = AlphaBlend(dc, x, y, dw, dh, self.memdc, 0, 0, w_, h_, bf);
        }
        SelectObject(self.memdc, old);
    }

    /// Paint the picture of one visible item; requests it from the workers if it is not cached yet.
    unsafe fn draw_item_thumb(&mut self, dc: HDC, vi: usize) {
        let Some(&ei) = self.view.get(vi) else { return };
        let ei = ei as usize;
        let mut r = RECT { left: 1, ..Default::default() }; // LVIR_ICON
        if sm(self.list, LVM_GETITEMRECT, vi, &mut r as *mut _ as isize) == 0 {
            return;
        }
        let key = self.tkey(ei);
        self.tick += 1;
        let tick = self.tick;
        let hit = self.thumbs.get_mut(&key).map(|t| {
            t.tick = tick;
            (t.bmp, t.w, t.h, t.opaque)
        });
        match hit {
            Some(img) if img.0 != 0 => {
                self.draw_bmp(dc, &r, img);
                return;
            }
            Some(_) => {}
            None => {
                if self.pending.insert(key) {
                    let path = join(&self.shown, &String::from_utf16_lossy(self.name_w(ei)));
                    let job = thumbs::Job { gen: self.tgen, key, path, px: self.thumb_px, preview: false };
                    for d in thumbs::push(self.hwnd, job, 512) {
                        self.pending.remove(&d);
                    }
                }
            }
        }
        // Placeholder: the ordinary 32px icon.
        if self.il_large != 0 {
            let icon = self.icon_of(ei);
            let n = GetSystemMetrics(SM_CXICON);
            let (x, y) = ((r.left + r.right - n) / 2, (r.top + r.bottom - n) / 2);
            let _ = ImageList_Draw(HIMAGELIST(self.il_large as _), icon, dc, x, y, ILD_TRANSPARENT);
        }
    }

    /// A worker finished an image.
    unsafe fn on_thumb(&mut self, r: Box<thumbs::Res>) {
        if r.preview {
            if r.gen == self.pv_gen {
                thumbs::free(self.pv_img.0);
                self.pv_img = (r.bmp, r.w, r.h, r.opaque);
                let _ = InvalidateRect(Some(self.pane), None, false);
            } else {
                thumbs::free(r.bmp);
            }
            return;
        }
        if r.gen != self.tgen {
            thumbs::free(r.bmp);
            return;
        }
        self.pending.remove(&r.key);
        self.tick += 1;
        let bytes = |t: &Thumb| if t.bmp == 0 { 0 } else { (t.w as usize) * (t.h as usize) * 4 };
        let t = Thumb { bmp: r.bmp, w: r.w, h: r.h, opaque: r.opaque, tick: self.tick };
        self.thumb_bytes += bytes(&t);
        if let Some(old) = self.thumbs.insert(r.key, t) {
            self.thumb_bytes -= bytes(&old).min(self.thumb_bytes);
            thumbs::free(old.bmp);
        }
        // LRU bound.
        while self.thumb_bytes > THUMB_BUDGET {
            let Some(k) = self.thumbs.iter().filter(|(k, t)| **k != r.key && t.bmp != 0).min_by_key(|(_, t)| t.tick).map(|(k, _)| *k) else { break };
            if let Some(old) = self.thumbs.remove(&k) {
                self.thumb_bytes -= bytes(&old).min(self.thumb_bytes);
                thumbs::free(old.bmp);
            }
        }
        if !self.thumb_dirty {
            self.thumb_dirty = true;
            SetTimer(Some(self.hwnd), T_THUMB, 40, None);
        }
    }

    // ---------- preview pane ----------

    unsafe fn toggle_preview(&mut self) {
        self.pv_on = !self.pv_on;
        let _ = ShowWindow(self.pane, if self.pv_on { SW_SHOWNA } else { SW_HIDE });
        self.layout();
        self.pv_key = 0;
        self.pv_path.clear();
        self.update_preview();
    }

    fn time_str(t: u64) -> String {
        let mut b = [0u16; 64];
        let n = fmt_time(t, &mut b);
        String::from_utf16_lossy(&b[..n])
    }

    /// Recompute what the preview pane shows from the current selection.
    unsafe fn update_preview(&mut self) {
        if !self.pv_on {
            return;
        }
        let n = sm(self.list, LVM_GETSELECTEDCOUNT, 0, 0);
        let vi = sm(self.list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
        let ei = if n == 1 && vi >= 0 { self.view.get(vi as usize).map(|&e| e as usize) } else { None };
        let Some(ei) = ei.filter(|&e| e < self.entries.len()) else {
            let msg = if n > 1 { format!("{} items selected", commas(n as u64)) } else { "Select a file to preview.".to_string() };
            if !self.pv_path.is_empty() || msg != self.pv_msg {
                self.pv_path.clear();
                self.pv_key = 0;
                self.pv_msg = msg;
                self.pv_text.clear();
                thumbs::free(self.pv_img.0);
                self.pv_img = (0, 0, 0, false);
                self.pv_gen = self.pv_gen.wrapping_add(1);
                thumbs::PGEN.store(self.pv_gen, Ordering::Relaxed);
                let _ = InvalidateRect(Some(self.pane), None, false);
            }
            return;
        };
        let name = String::from_utf16_lossy(self.name_w(ei));
        let path = join(&self.shown, &name);
        let key = self.tkey(ei);
        if key == self.pv_key && path == self.pv_path {
            return;
        }
        let (dir, size, mtime) = (self.entries[ei].is_dir(), self.entries[ei].size, self.entries[ei].mtime);
        let x = self.ext_of(ei) as usize;
        let tname = self.exts.get(x).map(|i| String::from_utf16_lossy(&i.tname)).unwrap_or_default();
        self.pv_info.clear();
        self.pv_info.push(tname);
        if !dir {
            self.pv_info.push(format!("Size: {}", fmt_bytes(size)));
        }
        self.pv_info.push(format!("Modified: {}", Self::time_str(mtime)));
        let wp = wpath(&path);
        let mut fa = WIN32_FILE_ATTRIBUTE_DATA::default();
        if GetFileAttributesExW(pcw(&wp), GetFileExInfoStandard, &mut fa as *mut _ as *mut c_void).is_ok() {
            let ct = (fa.ftCreationTime.dwHighDateTime as u64) << 32 | fa.ftCreationTime.dwLowDateTime as u64;
            self.pv_info.push(format!("Created: {}", Self::time_str(ct)));
        }
        self.pv_text.clear();
        let lowp = name.to_lowercase();
        if !dir && TEXT_EXTS.iter().any(|e| lowp.ends_with(e)) {
            use std::io::Read;
            let mut buf = vec![0u8; 4096];
            let got = std::fs::File::open(&path).and_then(|mut f| f.read(&mut buf)).unwrap_or(0);
            buf.truncate(got);
            if buf.starts_with(&[0xff, 0xfe]) {
                let u: Vec<u16> = buf[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                self.pv_text = String::from_utf16_lossy(&u);
            } else if !buf.contains(&0) {
                let b = buf.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&buf);
                self.pv_text = String::from_utf8_lossy(b).into_owned();
            }
        }
        self.pv_key = key;
        self.pv_path = path.clone();
        self.pv_name = name;
        thumbs::free(self.pv_img.0);
        self.pv_img = (0, 0, 0, false);
        self.pv_gen = self.pv_gen.wrapping_add(1);
        thumbs::PGEN.store(self.pv_gen, Ordering::Relaxed);
        let px = (gcore::client(self.pane).right - sc(self.hwnd, 24)).clamp(64, 1024);
        let _ = thumbs::push(self.hwnd, thumbs::Job { gen: self.pv_gen, key, path, px, preview: true }, 512);
        let _ = InvalidateRect(Some(self.pane), None, false);
    }

    unsafe fn paint_preview(&mut self, hwnd: HWND) {
        let pt = gcore::Paint::begin(hwnd);
        let (dc, rc) = (pt.dc, pt.rc);
        let p = self.pal();
        gcore::fill(dc, &rc, p.bg);
        gcore::fill(dc, &rect(0, 0, 1, rc.bottom), p.line);
        let old = SelectObject(dc, self.font.into());
        let pad = sc(self.hwnd, 12);
        let (l, r) = (pad, rc.right - pad);
        let mut y = pad;
        if self.pv_path.is_empty() {
            gcore::text(dc, &self.pv_msg, &rect(l, rc.bottom / 3, r, rc.bottom), p.dim, DT_CENTER | DT_WORDBREAK);
        } else {
            if self.pv_img.0 != 0 {
                let has_text = !self.pv_text.is_empty();
                let ah = if has_text { sc(self.hwnd, 72) } else { (r - l).min(rc.bottom / 2) };
                let img = self.pv_img;
                self.draw_bmp(dc, &rect(l, y, r, y + ah), img);
                y += ah + pad;
            }
            let lh = sc(self.hwnd, 18);
            gcore::text(dc, &self.pv_name, &rect(l, y, r, y + 2 * lh), p.text, DT_CENTER | DT_WORDBREAK | DT_END_ELLIPSIS | DT_EDITCONTROL);
            y += 2 * lh + pad / 2;
            for line in &self.pv_info {
                gcore::text(dc, line, &rect(l, y, r, y + lh), p.dim, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
                y += lh;
            }
            if !self.pv_text.is_empty() && y + pad < rc.bottom {
                y += pad / 2;
                gcore::fill(dc, &rect(l, y, r, y + 1), p.line);
                y += pad / 2;
                gcore::text(dc, &self.pv_text, &rect(l, y, r, rc.bottom - pad), p.text, DT_LEFT | DT_WORDBREAK | DT_EXPANDTABS | DT_EDITCONTROL);
            }
        }
        SelectObject(dc, old);
    }

    unsafe fn make_fonts(&mut self) {
        let (old, oldi) = (self.font, self.ifont);
        self.font = gcore::font(sc(self.hwnd, 12), 400, gcore::UI_FACE);
        self.ifont = gcore::font(sc(self.hwnd, 14), 400, gcore::ICON_FACE);
        for h in [self.addr, self.filter, self.side, self.list, self.name_lbl, self.name, self.ok, self.cancel] {
            if !h.is_invalid() {
                sm(h, WM_SETFONT, self.font.0 as usize, 1);
            }
        }
        if !old.is_invalid() {
            let _ = DeleteObject(old.into());
            let _ = DeleteObject(oldi.into());
        }
    }

    unsafe fn layout(&mut self) {
        let rc = gcore::client(self.hwnd);
        let s = |v: i32| sc(self.hwnd, v);
        let st_h = s(24);
        let tb = s(40);
        let bw = s(32);
        for (i, &b) in self.btn.iter().enumerate() {
            let _ = MoveWindow(b, s(4) + i as i32 * (bw + s(2)), s(4), bw, bw, true);
        }
        let x = s(4) + 4 * (bw + s(2)) + s(4);
        let eh = s(24);
        let fw = s(220).min(rc.right / 3);
        let aw = (rc.right - x - fw - s(12)).max(s(40));
        let _ = MoveWindow(self.addr, x, (tb - eh) / 2, aw, eh, true);
        let _ = MoveWindow(self.filter, x + aw + s(6), (tb - eh) / 2, fw, eh, true);
        let sw = s(200).min(rc.right / 2);
        let ph = if self.pick { s(44) } else { 0 };
        let h = (rc.bottom - tb - st_h - ph).max(0);
        if self.pick {
            let (y, bwid, bh) = (tb + h + (ph - s(26)) / 2 + 1, s(88), s(26));
            let cx = rc.right - s(12) - bwid;
            let ox = cx - s(8) - bwid;
            let _ = MoveWindow(self.name_lbl, s(12), y + s(4), s(70), s(18), true);
            let _ = MoveWindow(self.name, s(86), y + s(1), (ox - s(12) - s(86)).max(s(40)), s(24), true);
            let _ = MoveWindow(self.ok, ox, y, bwid, bh, true);
            let _ = MoveWindow(self.cancel, cx, y, bwid, bh, true);
        }
        let _ = MoveWindow(self.side, 0, tb, sw, h, true);
        let pw = if self.pv_on { s(280).min(rc.right / 3) } else { 0 };
        let _ = MoveWindow(self.list, sw + 1, tb, (rc.right - sw - 1 - pw).max(0), h, true);
        if self.pv_on {
            let _ = MoveWindow(self.pane, rc.right - pw, tb, pw, h, true);
        }
        let cw = gcore::client(self.side).right;
        sm(self.side, LVM_SETCOLUMNWIDTH, 0, cw as isize);
    }

    // ---------- sidebar ----------

    unsafe fn side_add(&mut self, label: &str, path: &str, icon: i32) {
        let mut t = w(label);
        let it = LVITEMW {
            mask: LVIF_TEXT | LVIF_IMAGE | LVIF_INDENT,
            // Group headers ("Quick access", "This PC") have no path and no icon; their children are indented.
            iIndent: if path.is_empty() { 0 } else { 1 },
            iItem: self.places.len() as i32,
            pszText: PWSTR(t.as_mut_ptr()),
            iImage: icon,
            ..Default::default()
        };
        sm(self.side, LVM_INSERTITEMW, 0, &it as *const _ as isize);
        self.places.push(path.to_string());
    }

    unsafe fn build_side(&mut self) {
        sm(self.side, WM_SETREDRAW, 0, 0);
        sm(self.side, LVM_DELETEALLITEMS, 0, 0);
        self.places.clear();
        self.side_add("Quick access", "", -2);
        let profile = gcore::special_folder(CSIDL_PROFILE);
        let mut downloads = match SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None) {
            Ok(p) => {
                let s = from_pw(p.0);
                CoTaskMemFree(Some(p.0 as *const c_void));
                s
            }
            Err(_) => String::new(),
        };
        if downloads.is_empty() && !profile.is_empty() {
            downloads = join(&profile, "Downloads");
        }
        let places = [
            ("Desktop", gcore::special_folder(CSIDL_DESKTOPDIRECTORY)),
            ("Documents", gcore::special_folder(CSIDL_PERSONAL)),
            ("Downloads", downloads),
            ("Pictures", gcore::special_folder(CSIDL_MYPICTURES)),
            ("Music", gcore::special_folder(CSIDL_MYMUSIC)),
            ("Videos", gcore::special_folder(CSIDL_MYVIDEO)),
            (leaf(&profile), profile.clone()),
        ];
        for (label, path) in places.iter() {
            if path.is_empty() || attrs(path).is_none() {
                continue;
            }
            let (_, icon) = sys_icon(path, false);
            self.side_add(label, path, icon);
        }
        self.side_add("", "", -2);
        self.side_add("This PC", "", -2);
        let mask = GetLogicalDrives();
        for i in 0..26u32 {
            if mask & (1 << i) == 0 {
                continue;
            }
            let letter = (b'A' + i as u8) as char;
            let root = format!("{letter}:\\");
            let wr = w(&root);
            let kind = GetDriveTypeW(pcw(&wr));
            let query = kind == DRIVE_FIXED || kind == DRIVE_RAMDISK || (kind == DRIVE_REMOVABLE && i > 1);
            let mut label = String::new();
            let mut free = None;
            if query {
                let mut vol = [0u16; 64];
                if GetVolumeInformationW(pcw(&wr), Some(&mut vol), None, None, None, None).is_ok() {
                    label = from_w(&vol);
                    let mut f = 0u64;
                    if GetDiskFreeSpaceExW(pcw(&wr), Some(&mut f), None, None).is_ok() {
                        free = Some(f);
                    }
                }
            }
            if label.is_empty() {
                label = match kind {
                    DRIVE_REMOVABLE => "Removable Disk",
                    DRIVE_REMOTE => "Network Drive",
                    DRIVE_CDROM => "CD Drive",
                    _ => "Local Disk",
                }
                .to_string();
            }
            let text = match free {
                Some(f) => format!("{label} ({letter}:)  {} free", fmt_bytes(f)),
                None => format!("{label} ({letter}:)"),
            };
            let (_, icon) = sys_icon(&root, kind != DRIVE_FIXED);
            self.side_add(&text, &root, icon);
        }
        sm(self.side, WM_SETREDRAW, 1, 0);
        self.side_mark();
    }

    /// Highlight the sidebar entry of the current folder.
    unsafe fn side_mark(&self) {
        let off = LVITEMW { stateMask: ST_SELFOC, ..Default::default() };
        sm(self.side, LVM_SETITEMSTATE, usize::MAX, &off as *const _ as isize);
        if let Some(i) = self.places.iter().position(|p| !p.is_empty() && eq_ci(p, &self.path)) {
            let on = LVITEMW { stateMask: ST_SEL, state: ST_SEL, ..Default::default() };
            sm(self.side, LVM_SETITEMSTATE, i, &on as *const _ as isize);
        }
    }

    // ---------- model ----------

    fn name_w(&self, ei: usize) -> &[u16] {
        match self.entries.get(ei) {
            Some(e) => self.names.get(e.name as usize..e.name as usize + e.len as usize).unwrap_or(&[]),
            None => &[],
        }
    }

    fn vname(&self, vi: usize) -> String {
        match self.view.get(vi) {
            Some(&ei) => String::from_utf16_lossy(self.name_w(ei as usize)),
            None => String::new(),
        }
    }

    unsafe fn ext_of(&mut self, ei: usize) -> u16 {
        let Some(e) = self.entries.get(ei) else { return 1 };
        if e.ext != u16::MAX {
            return e.ext;
        }
        let (off, len, dir) = (e.name as usize, e.len as usize, e.is_dir());
        let x = if dir {
            0
        } else {
            let n = self.names.get(off..off + len).unwrap_or(&[]);
            match n.iter().rposition(|&c| c == b'.' as u16) {
                Some(p) if p > 0 && p + 1 < n.len() && n.len() - p <= 16 => {
                    let key: Vec<u16> = n[p..].iter().map(|&c| lower(c)).collect();
                    if let Some(&x) = self.extmap.get(&key) {
                        x
                    } else if self.exts.len() >= 60000 {
                        1
                    } else {
                        let mut info = ext_info(&key, false);
                        let ks = String::from_utf16_lossy(&key);
                        info.real = ks == ".exe" || ks == ".lnk" || ks == ".ico";
                        self.exts.push(info);
                        let x = (self.exts.len() - 1) as u16;
                        self.extmap.insert(key, x);
                        x
                    }
                }
                _ => 1,
            }
        };
        if let Some(e) = self.entries.get_mut(ei) {
            e.ext = x;
        }
        x
    }

    unsafe fn icon_of(&mut self, ei: usize) -> i32 {
        match self.entries.get(ei) {
            Some(e) if e.icon >= 0 => return e.icon,
            None => return 0,
            _ => {}
        }
        let x = self.ext_of(ei) as usize;
        let (mut icon, real) = self.exts.get(x).map(|i| (i.icon, i.real)).unwrap_or((0, false));
        if real {
            let path = join(&self.shown, &String::from_utf16_lossy(self.name_w(ei)));
            let (h, i) = sys_icon(&path, false);
            if h != 0 {
                icon = i;
            }
        }
        if let Some(e) = self.entries.get_mut(ei) {
            e.icon = icon;
        }
        icon
    }

    /// Rebuild `view` from `entries` applying hidden filter, text filter and sort order.
    unsafe fn build_view(&mut self) {
        let mut v: Vec<u32> = Vec::with_capacity(self.entries.len());
        for (i, e) in self.entries.iter().enumerate() {
            if !self.show_hidden && e.attr & A_HIDDEN != 0 {
                continue;
            }
            let n = self.names.get(e.name as usize..e.name as usize + e.len as usize).unwrap_or(&[]);
            if !self.filter_text.is_empty() && !contains_ci(n, &self.filter_text) {
                continue;
            }
            if !self.pats.is_empty() && !e.is_dir() && !self.pats.iter().any(|p| wild(p, n)) {
                continue;
            }
            v.push(i as u32);
        }
        let (col, desc) = (self.sort_col, self.sort_desc);
        if col == 2 {
            for &i in &v {
                self.ext_of(i as usize);
            }
        }
        if col != 0 || desc {
            // Entries are already in (folders first, natural name) order, so the index is the name key.
            let (es, xs) = (&self.entries, &self.exts);
            let empty: Vec<u16> = Vec::new();
            let tn = |e: &Entry| xs.get(e.ext as usize).map(|x| &x.tname).unwrap_or(&empty);
            v.sort_unstable_by(|&a, &b| {
                let (ea, eb) = (&es[a as usize], &es[b as usize]);
                eb.is_dir().cmp(&ea.is_dir()).then_with(|| {
                    let o = match col {
                        1 => ea.mtime.cmp(&eb.mtime),
                        2 => tn(ea).cmp(tn(eb)),
                        3 => ea.size.cmp(&eb.size),
                        _ => std::cmp::Ordering::Equal,
                    }
                    .then(a.cmp(&b));
                    if desc {
                        o.reverse()
                    } else {
                        o
                    }
                })
            });
        }
        self.view = v;
    }

    unsafe fn apply_view(&mut self, keep_scroll: bool) {
        sm(self.list, LVM_SETITEMCOUNT, self.view.len(), if keep_scroll { 2 } else { 0 });
        let _ = InvalidateRect(Some(self.list), None, false);
        self.update_status();
    }

    unsafe fn arrows(&self) {
        let h = HWND(sm(self.list, LVM_GETHEADER, 0, 0) as *mut c_void);
        for c in 0..4usize {
            let mut it = HDITEMW { mask: HDI_FORMAT, ..Default::default() };
            sm(h, HDM_GETITEMW, c, &mut it as *mut _ as isize);
            it.fmt.0 &= !(HDF_SORTUP.0 | HDF_SORTDOWN.0);
            if c as i32 == self.sort_col {
                it.fmt.0 |= if self.sort_desc { HDF_SORTDOWN.0 } else { HDF_SORTUP.0 };
            }
            sm(h, HDM_SETITEMW, c, &it as *const _ as isize);
        }
    }

    // ---------- selection ----------

    unsafe fn selected(&self) -> Vec<usize> {
        let mut v = Vec::new();
        let mut i: isize = -1;
        loop {
            i = sm(self.list, LVM_GETNEXTITEM, i as usize, LVNI_SELECTED as isize);
            if i < 0 {
                break;
            }
            v.push(i as usize);
        }
        v
    }

    unsafe fn sel_paths(&self) -> Vec<String> {
        self.selected().into_iter().filter(|&vi| vi < self.view.len()).map(|vi| join(&self.shown, &self.vname(vi))).collect()
    }

    unsafe fn clear_sel(&self) {
        let off = LVITEMW { stateMask: ST_SEL, ..Default::default() };
        sm(self.list, LVM_SETITEMSTATE, usize::MAX, &off as *const _ as isize);
    }

    unsafe fn select(&self, vi: usize, focus: bool) {
        let st = if focus { ST_SELFOC } else { ST_SEL };
        let on = LVITEMW { stateMask: st, state: st, ..Default::default() };
        sm(self.list, LVM_SETITEMSTATE, vi, &on as *const _ as isize);
    }

    fn find_name(&self, name: &str) -> Option<usize> {
        let key: Vec<u16> = name.encode_utf16().map(lower).collect();
        self.view.iter().position(|&ei| {
            let n = self.name_w(ei as usize);
            n.len() == key.len() && starts_ci(n, &key)
        })
    }

    // ---------- status ----------

    unsafe fn update_status(&mut self) {
        self.status_pending = false;
        let text = if self.err != 0 && self.shown == self.path {
            let why = match self.err {
                5 => "Access is denied".to_string(),
                21 => "The device is not ready".to_string(),
                3 | 53 | 67 => "The path was not found".to_string(),
                e => format!("error {e}"),
            };
            format!("Cannot read this folder: {why}")
        } else if self.loading && self.shown != self.path {
            "Loading...".to_string()
        } else {
            let mut t = if self.filter_text.is_empty() {
                format!("{} items", commas(self.view.len() as u64))
            } else {
                format!("{} items match the filter", commas(self.view.len() as u64))
            };
            let n = sm(self.list, LVM_GETSELECTEDCOUNT, 0, 0);
            if n > 0 {
                let mut bytes = 0u64;
                let mut files = 0;
                for vi in self.selected() {
                    if let Some(e) = self.view.get(vi).and_then(|&ei| self.entries.get(ei as usize)) {
                        if !e.is_dir() {
                            bytes += e.size;
                            files += 1;
                        }
                    }
                }
                t.push_str(&format!("     {} selected", commas(n as u64)));
                if files > 0 {
                    t.push_str(&format!("     {}", fmt_bytes(bytes)));
                }
            }
            t
        };
        if text != self.status_text {
            self.status_text = text;
            let _ = InvalidateRect(Some(self.hwnd), Some(&self.status_rect()), true);
        }
        self.update_preview();
        if self.pick {
            let files = self.sel_files(64);
            if !files.is_empty() {
                let t = if files.len() == 1 {
                    leaf(&files[0]).to_string()
                } else {
                    files.iter().map(|f| format!("\"{}\"", leaf(f))).collect::<Vec<_>>().join(" ")
                };
                if t != self.auto_name {
                    self.set_text(self.name, &t);
                    self.auto_name = t;
                }
            }
        }
    }

    // ---------- navigation ----------

    unsafe fn set_text(&self, h: HWND, s: &str) {
        let t = w(s);
        let _ = SetWindowTextW(h, pcw(&t));
    }

    unsafe fn update_buttons(&self) {
        let _ = EnableWindow(self.btn[0], self.hpos > 0);
        let _ = EnableWindow(self.btn[1], self.hpos + 1 < self.hist.len());
        let _ = EnableWindow(self.btn[2], parent(&self.path).is_some());
    }

    /// Navigate to a folder (or to the parent of a file, selecting it). Returns false if it does not exist.
    unsafe fn go(&mut self, raw: &str, record: bool) -> bool {
        let mut p = resolve(raw);
        if p.is_empty() {
            return false;
        }
        let mut sel = None;
        match attrs(&p) {
            None => {
                gcore::msg_box(Some(self.hwnd), &format!("Cannot open '{p}'.\nThe location does not exist or is not accessible."), "Files", MB_OK | MB_ICONWARNING);
                self.set_text(self.addr, &self.path);
                return false;
            }
            Some(a) if a & A_DIR == 0 => {
                if let Some(par) = parent(&p) {
                    sel = Some(leaf(&p).to_string());
                    p = par;
                }
            }
            _ => {}
        }
        if record && (self.hist.is_empty() || !eq_ci(&p, &self.path)) {
            if !self.hist.is_empty() {
                self.hist.truncate(self.hpos + 1);
            }
            self.hist.push(p.clone());
            self.hpos = self.hist.len() - 1;
        }
        let changed = !eq_ci(&p, &self.path);
        self.path = p;
        if sel.is_some() {
            self.pending_sel = sel;
        }
        if changed && !self.filter_text.is_empty() {
            self.filter_text.clear();
            self.set_text(self.filter, "");
        }
        self.set_text(self.addr, &self.path);
        let title = if self.path.len() <= 3 { self.path.clone() } else { leaf(&self.path).to_string() };
        let app = if !self.pick {
            "Files"
        } else if self.save {
            "Save As"
        } else {
            "Open"
        };
        self.set_text(self.hwnd, &format!("{title} - {app}"));
        self.update_buttons();
        self.side_mark();
        stop_watch(self.watch);
        self.watch = 0;
        self.reload();
        self.watch = spawn_watch(self.hwnd, &self.path, self.gen);
        true
    }

    unsafe fn reload(&mut self) {
        self.gen = self.gen.wrapping_add(1);
        GEN.store(self.gen, Ordering::Relaxed);
        self.loading = true;
        self.refresh_pending = false;
        let _ = KillTimer(Some(self.hwnd), T_REFRESH);
        spawn_list(self.hwnd, self.path.clone(), self.gen);
        if self.shown != self.path {
            self.update_status();
        }
    }

    unsafe fn back(&mut self) {
        if self.hpos > 0 {
            self.hpos -= 1;
            let p = self.hist[self.hpos].clone();
            self.pending_sel = Some(leaf(&self.path).to_string());
            self.go(&p, false);
        }
    }

    unsafe fn forward(&mut self) {
        if self.hpos + 1 < self.hist.len() {
            self.hpos += 1;
            let p = self.hist[self.hpos].clone();
            self.go(&p, false);
        }
    }

    unsafe fn up(&mut self) {
        if let Some(p) = parent(&self.path) {
            self.pending_sel = Some(leaf(&self.path).to_string());
            self.go(&p, true);
        }
    }

    /// A finished enumeration arrived from the worker thread.
    unsafe fn on_listing(&mut self, l: Box<Listing>) {
        if l.gen != self.gen {
            return;
        }
        let l = *l;
        let same = l.path == self.shown;
        let mut keep: HashSet<Vec<u16>> = HashSet::new();
        let mut focus: Option<Vec<u16>> = None;
        if same && self.pending_sel.is_none() {
            let sel = self.selected();
            if sel.len() <= 20000 {
                for vi in sel {
                    if let Some(&ei) = self.view.get(vi) {
                        keep.insert(self.name_w(ei as usize).to_vec());
                    }
                }
            }
            let f = sm(self.list, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize);
            if f >= 0 {
                if let Some(&ei) = self.view.get(f as usize) {
                    focus = Some(self.name_w(ei as usize).to_vec());
                }
            }
        }
        if !same {
            self.thumbs_clear();
        }
        self.entries = l.entries;
        self.names = l.names;
        self.err = l.err;
        self.shown = l.path;
        self.loading = false;
        self.build_view();
        let off = LVITEMW { stateMask: ST_SELFOC, ..Default::default() };
        sm(self.list, LVM_SETITEMSTATE, usize::MAX, &off as *const _ as isize);
        self.apply_view(same);
        if let Some(name) = self.pending_sel.take() {
            if let Some(vi) = self.find_name(&name) {
                self.select(vi, true);
                sm(self.list, LVM_ENSUREVISIBLE, vi, 0);
                if self.pending_rename {
                    let _ = SetFocus(Some(self.list));
                    sm(self.list, LVM_EDITLABELW, vi, 0);
                }
            }
            self.pending_rename = false;
        } else if !keep.is_empty() || focus.is_some() {
            let mut hits = Vec::new();
            let mut fvi = None;
            for (vi, &ei) in self.view.iter().enumerate() {
                let n = self.name_w(ei as usize);
                if keep.contains(n) {
                    hits.push(vi);
                }
                if focus.as_deref() == Some(n) {
                    fvi = Some(vi);
                }
            }
            for vi in hits {
                self.select(vi, false);
            }
            if let Some(vi) = fvi {
                let on = LVITEMW { stateMask: ST_FOC, state: ST_FOC, ..Default::default() };
                sm(self.list, LVM_SETITEMSTATE, vi, &on as *const _ as isize);
            }
        } else if !same && !self.view.is_empty() {
            sm(self.list, LVM_ENSUREVISIBLE, 0, 0);
            let on = LVITEMW { stateMask: ST_FOC, state: ST_FOC, ..Default::default() };
            sm(self.list, LVM_SETITEMSTATE, 0, &on as *const _ as isize);
        }
        self.update_status();
    }

    unsafe fn on_filter(&mut self) {
        let mut buf = [0u16; 260];
        let n = GetWindowTextW(self.filter, &mut buf).max(0) as usize;
        let f: Vec<u16> = buf[..n].iter().map(|&c| lower(c)).collect();
        if f == self.filter_text {
            return;
        }
        self.filter_text = f;
        self.clear_sel();
        self.build_view();
        self.apply_view(false);
    }

    // ---------- operations ----------

    fn gview(&mut self) -> Option<String> {
        if self.gview.is_none() {
            let g = gcore::sibling("gview.exe");
            self.gview = Some(match attrs(&g) {
                Some(a) if a & A_DIR == 0 => Some(g),
                _ => None,
            });
        }
        self.gview.clone().flatten()
    }

    unsafe fn open_file(&mut self, path: &str) {
        let lowp = path.to_lowercase();
        if lowp.ends_with(".lnk") {
            if let Some(t) = shell::lnk_target(path) {
                if attrs(&t).is_some_and(|a| a & A_DIR != 0) {
                    self.go(&t, true);
                    return;
                }
            }
        }
        let dir = self.shown.clone();
        if IMAGE_EXTS.iter().any(|e| lowp.ends_with(e)) {
            if let Some(g) = self.gview() {
                if gcore::shell_exec("open", &g, &format!("\"{path}\""), &dir) {
                    return;
                }
            }
        }
        shell::open(self.hwnd, path, &dir);
    }

    unsafe fn open_sel(&mut self) {
        let sel = self.selected();
        let items: Vec<(String, bool)> = sel
            .iter()
            .take(16)
            .filter_map(|&vi| {
                let e = self.entries.get(*self.view.get(vi)? as usize)?;
                Some((join(&self.shown, &self.vname(vi)), e.is_dir()))
            })
            .collect();
        if items.len() == 1 && items[0].1 {
            self.go(&items[0].0, true);
            return;
        }
        if self.pick {
            self.update_status();
            self.pick_accept();
            return;
        }
        for (p, dir) in items {
            if !dir {
                self.open_file(&p);
            }
        }
    }

    // ---------- picker mode ----------

    /// Full paths of the selected files (folders excluded), at most `max`.
    unsafe fn sel_files(&self, max: usize) -> Vec<String> {
        self.selected()
            .into_iter()
            .filter(|&vi| self.view.get(vi).and_then(|&ei| self.entries.get(ei as usize)).is_some_and(|e| !e.is_dir()))
            .take(max)
            .map(|vi| join(&self.shown, &self.vname(vi)))
            .collect()
    }

    unsafe fn pick_finish(&mut self, paths: &[String]) {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        for p in paths {
            let _ = out.write_all(p.as_bytes());
            let _ = out.write_all(b"\n");
        }
        let _ = out.flush();
        drop(out);
        self.exit_code = 0;
        let _ = DestroyWindow(self.hwnd);
    }

    unsafe fn pick_cancel(&mut self) {
        self.exit_code = 1;
        let _ = DestroyWindow(self.hwnd);
    }

    /// OK button / Enter / double-click in picker mode.
    unsafe fn pick_accept(&mut self) {
        let mut buf = vec![0u16; 4096];
        let n = GetWindowTextW(self.name, &mut buf).max(0) as usize;
        let text = String::from_utf16_lossy(&buf[..n]).trim().to_string();
        if !self.save {
            let files = self.sel_files(usize::MAX);
            if !files.is_empty() && (text.is_empty() || text == self.auto_name) {
                self.pick_finish(&files);
                return;
            }
        }
        if text.is_empty() {
            // Nothing typed: OK on a selected folder opens it.
            let sel = self.selected();
            if sel.len() == 1 {
                let p = join(&self.shown, &self.vname(sel[0]));
                if attrs(&p).is_some_and(|a| a & A_DIR != 0) {
                    self.go(&p, true);
                }
            }
            return;
        }
        let t = text.trim_matches('"');
        let abs = t.starts_with("\\\\") || t.starts_with('%') || t.as_bytes().get(1) == Some(&b':');
        let mut p = if abs { resolve(t) } else { resolve(&join(&self.path, t)) };
        match attrs(&p) {
            Some(a) if a & A_DIR != 0 => {
                if self.go(&p, true) {
                    self.set_text(self.name, "");
                    self.auto_name.clear();
                }
                return;
            }
            Some(_) => {}
            None if self.save => {
                if !parent(&p).is_some_and(|d| attrs(&d).is_some_and(|a| a & A_DIR != 0)) {
                    gcore::msg_box(Some(self.hwnd), &format!("The folder for '{p}' does not exist."), "Save As", MB_OK | MB_ICONWARNING);
                    return;
                }
                if !leaf(&p).contains('.') && !self.def_ext.is_empty() {
                    p.push_str(&self.def_ext);
                }
            }
            None => {
                gcore::msg_box(Some(self.hwnd), &format!("'{p}'\nFile not found."), "Open", MB_OK | MB_ICONWARNING);
                return;
            }
        }
        if self.save && attrs(&p).is_some() {
            let q = format!("'{}' already exists.\nDo you want to replace it?", leaf(&p));
            if gcore::msg_box(Some(self.hwnd), &q, "Save As", MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) != IDYES {
                return;
            }
        }
        self.pick_finish(&[p]);
    }

    unsafe fn delete(&mut self, permanent: bool) {
        let p = self.sel_paths();
        if p.is_empty() {
            return;
        }
        // The shell shows its own confirmation for permanent deletes (and per user setting for the bin).
        let flags = if permanent { 0 } else { OPF_ALLOWUNDO | OPF_WANTNUKEWARNING };
        file_op(self.hwnd, OP_DELETE, &p, None, flags);
        self.reload();
    }

    unsafe fn copy(&mut self, cut: bool) {
        let p = self.sel_paths();
        clip_set(self.hwnd, &p, cut);
    }

    unsafe fn paste(&mut self) {
        let Some((src, mv)) = clip_get(self.hwnd) else { return };
        if src.is_empty() {
            return;
        }
        let dest = self.path.clone();
        let same = parent(&src[0]).is_some_and(|p| eq_ci(&p, &dest));
        if mv && same {
            return;
        }
        let flags = OPF_ALLOWUNDO | if same { OPF_RENAMEONCOLLISION } else { 0 };
        let ok = file_op(self.hwnd, if mv { OP_MOVE } else { OP_COPY }, &src, Some(&dest), flags);
        if mv && ok {
            clip_clear(self.hwnd);
        }
        if src.len() == 1 && !same {
            self.pending_sel = Some(leaf(&src[0]).to_string());
        }
        self.reload();
    }

    unsafe fn new_folder(&mut self) {
        self.new_item(true);
    }

    /// Create "New folder" / "New Text Document.txt" with a unique name and start renaming it.
    unsafe fn new_item(&mut self, dir: bool) {
        let (base, ext) = if dir { ("New folder", "") } else { ("New Text Document", ".txt") };
        let mut name = format!("{base}{ext}");
        let mut n = 1;
        while attrs(&join(&self.path, &name)).is_some() {
            n += 1;
            name = format!("{base} ({n}){ext}");
            if n > 999 {
                return;
            }
        }
        let full = join(&self.path, &name);
        let ok = if dir {
            let wp = wpath(&full);
            CreateDirectoryW(pcw(&wp), None).is_ok()
        } else {
            std::fs::OpenOptions::new().write(true).create_new(true).open(&full).is_ok()
        };
        if !ok {
            gcore::msg_box(Some(self.hwnd), "Cannot create a new item here.", "Files", MB_OK | MB_ICONWARNING);
            return;
        }
        if !self.filter_text.is_empty() {
            self.filter_text.clear();
            self.set_text(self.filter, "");
        }
        self.pending_sel = Some(name);
        self.pending_rename = true;
        self.reload();
    }

    unsafe fn rename(&mut self) {
        let f = sm(self.list, LVM_GETNEXTITEM, usize::MAX, (LVNI_SELECTED | LVNI_FOCUSED) as isize);
        let f = if f >= 0 { f } else { sm(self.list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize) };
        if f >= 0 {
            let _ = SetFocus(Some(self.list));
            sm(self.list, LVM_EDITLABELW, f as usize, 0);
        }
    }

    unsafe fn properties(&mut self) {
        let mut p = self.sel_paths();
        if p.is_empty() {
            p.push(self.path.clone());
        }
        if p.len() == 1 {
            shell::properties(self.hwnd, &p[0]);
        } else {
            shell::invoke_verb(self.hwnd, &p, "properties");
        }
    }

    unsafe fn terminal(&mut self) {
        let d = self.path.clone();
        let _ = gcore::shell_exec("open", "wt.exe", &format!("-d \"{}\"", d.trim_end_matches('\\')), &d)
            || gcore::shell_exec("open", "powershell.exe", "-NoLogo", &d)
            || gcore::shell_exec("open", "cmd.exe", "", &d);
    }

    unsafe fn refresh(&mut self) {
        self.build_side();
        self.reload();
    }

    unsafe fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        self.clear_sel();
        self.build_view();
        self.apply_view(false);
    }

    unsafe fn focus_edit(&self, h: HWND) {
        let _ = SetFocus(Some(h));
        sm(h, EM_SETSEL, 0, -1);
    }

    // ---------- menus ----------

    unsafe fn bg_menu(&mut self, x: i32, y: i32) {
        let Ok(m) = CreatePopupMenu() else { return };
        let none = MENU_ITEM_FLAGS(0);
        let chk = |b: bool| if b { MF_CHECKED } else { MENU_ITEM_FLAGS(0) };
        let add = |menu: HMENU, id: usize, text: &str, flags: MENU_ITEM_FLAGS| {
            let t = w(text);
            let _ = AppendMenuW(menu, MF_STRING | flags, id, pcw(&t));
        };
        let sep = |menu: HMENU| {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        };
        let sub = |text: &str| -> HMENU {
            let sm_ = CreatePopupMenu().unwrap_or_default();
            let t = w(text);
            let _ = AppendMenuW(m, MF_POPUP, sm_.0 as usize, pcw(&t));
            sm_
        };
        let v = sub("View");
        let names = ["Extra large icons", "Large icons", "Medium icons", "Small icons", "List", "Details"];
        for (i, name) in names.into_iter().enumerate() {
            add(v, M_VIEW + i, &format!("{name}\tCtrl+Shift+{}", i + 1), chk(self.vmode == 5 - i));
        }
        sep(v);
        add(v, M_PREVIEW, "Preview pane\tAlt+P", chk(self.pv_on));
        add(v, M_HIDDEN, "Show hidden items\tCtrl+H", chk(self.show_hidden));
        let so = sub("Sort by");
        for (i, name) in ["Name", "Date modified", "Type", "Size"].into_iter().enumerate() {
            add(so, M_SORT + i, name, chk(self.sort_col == i as i32));
        }
        sep(so);
        add(so, M_SORT + 4, "Ascending", chk(!self.sort_desc));
        add(so, M_SORT + 5, "Descending", chk(self.sort_desc));
        add(m, M_REFRESH, "Refresh\tF5", none);
        sep(m);
        add(m, M_PASTE, "Paste\tCtrl+V", if clip_has() { none } else { MF_GRAYED });
        sep(m);
        let nw = sub("New");
        add(nw, M_NEWFOLDER, "Folder\tCtrl+Shift+N", none);
        add(nw, M_NEWTEXT, "Text Document", none);
        sep(m);
        add(m, M_SELALL, "Select all\tCtrl+A", none);
        add(m, M_TERMINAL, "Open in Terminal", none);
        sep(m);
        add(m, M_PROPS, "Properties\tAlt+Enter", none);
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, Some(0), self.hwnd, None).0 as usize;
        let _ = DestroyMenu(m);
        match cmd {
            M_NEWFOLDER => self.new_item(true),
            M_NEWTEXT => self.new_item(false),
            M_PASTE => self.paste(),
            M_REFRESH => self.refresh(),
            M_SELALL => self.select_all(),
            M_HIDDEN => self.toggle_hidden(),
            M_TERMINAL => self.terminal(),
            c if (M_VIEW..M_VIEW + 6).contains(&c) => self.set_view(5 - (c - M_VIEW)),
            M_PREVIEW => self.toggle_preview(),
            c if (M_SORT..M_SORT + 4).contains(&c) => self.set_sort((c - M_SORT) as i32, self.sort_desc),
            c if c == M_SORT + 4 || c == M_SORT + 5 => self.set_sort(self.sort_col, c == M_SORT + 5),
            M_PROPS => shell::properties(self.hwnd, &self.path),
            _ => {}
        }
    }

    unsafe fn select_all(&self) {
        let on = LVITEMW { stateMask: ST_SEL, state: ST_SEL, ..Default::default() };
        sm(self.list, LVM_SETITEMSTATE, usize::MAX, &on as *const _ as isize);
    }

    unsafe fn context_menu(&mut self, lp: LPARAM) {
        let (mut x, mut y) = (lo(lp.0), hi(lp.0));
        let sel = self.selected();
        let on_item;
        if lp.0 == -1 {
            // Keyboard (Shift+F10 / Apps key): anchor at the first selected item.
            let mut pt = POINT { x: sc(self.hwnd, 24), y: sc(self.hwnd, 40) };
            if let Some(&vi) = sel.first() {
                let mut r = RECT { left: 2, ..Default::default() }; // LVIR_LABEL
                if sm(self.list, LVM_GETITEMRECT, vi, &mut r as *mut _ as isize) != 0 {
                    pt = POINT { x: r.left + sc(self.hwnd, 16), y: r.bottom };
                }
            }
            let _ = ClientToScreen(self.list, &mut pt);
            (x, y) = (pt.x, pt.y);
            on_item = !sel.is_empty();
        } else {
            let mut pt = POINT { x, y };
            let _ = ScreenToClient(self.list, &mut pt);
            let mut ht = LVHITTESTINFO { pt, ..Default::default() };
            on_item = sm(self.list, LVM_HITTEST, 0, &mut ht as *mut _ as isize) >= 0 && !sel.is_empty();
        }
        if on_item {
            let paths = self.sel_paths();
            let dir = self.shown.clone();
            match shell::popup(self.hwnd, &paths, x, y, &dir) {
                shell::MENU_RENAME => self.rename(),
                shell::MENU_DONE => self.schedule_refresh(),
                _ => {}
            }
        } else {
            self.bg_menu(x, y);
        }
    }

    unsafe fn schedule_refresh(&mut self) {
        if !self.refresh_pending {
            self.refresh_pending = true;
            SetTimer(Some(self.hwnd), T_REFRESH, 300, None);
        }
    }

    // ---------- notifications ----------

    unsafe fn put(it: &mut LVITEMW, s: &[u16]) {
        if it.pszText.is_null() || it.cchTextMax <= 0 {
            return;
        }
        let n = s.len().min(it.cchTextMax as usize - 1);
        std::ptr::copy_nonoverlapping(s.as_ptr(), it.pszText.0, n);
        *it.pszText.0.add(n) = 0;
    }

    unsafe fn on_dispinfo(&mut self, di: &mut NMLVDISPINFOW) {
        let it = &mut di.item;
        let Some(&ei) = self.view.get(it.iItem as usize) else { return };
        let ei = ei as usize;
        let Some(e) = self.entries.get(ei) else { return };
        let (off, attr, size, mtime, dir) = (e.name as usize, e.attr, e.size, e.mtime, e.is_dir());
        if it.mask.0 & LVIF_TEXT.0 != 0 {
            match it.iSubItem {
                0 => {
                    if off < self.names.len() {
                        // Names are NUL-terminated in the pool and outlive the request.
                        it.pszText = PWSTR(self.names.as_ptr().add(off) as *mut u16);
                    }
                }
                1 => {
                    let mut b = [0u16; 64];
                    let n = fmt_time(mtime, &mut b);
                    Self::put(it, &b[..n]);
                }
                2 => {
                    let x = self.ext_of(ei) as usize;
                    match self.exts.get(x) {
                        Some(info) => Self::put(it, &info.tname),
                        None => Self::put(it, &[]),
                    }
                }
                3 if !dir => {
                    let s: Vec<u16> = fmt_size_kb(size).encode_utf16().collect();
                    Self::put(it, &s);
                }
                _ => Self::put(it, &[]),
            }
        }
        if it.mask.0 & LVIF_IMAGE.0 != 0 {
            // In thumbnail modes the picture is painted by draw_item_thumb; the image list is empty.
            it.iImage = if self.thumb_px > 0 { -1 } else { self.icon_of(ei) };
        }
        if it.mask.0 & LVIF_STATE.0 != 0 && attr & A_HIDDEN != 0 {
            it.state = LIST_VIEW_ITEM_STATE_FLAGS(it.state.0 | 4);
        }
    }

    unsafe fn on_notify(&mut self, lp: LPARAM) -> LRESULT {
        let hdr = &*(lp.0 as *const NMHDR);
        if hdr.hwndFrom == self.side {
            if hdr.code == NM_CLICK || hdr.code == NM_RETURN {
                let i = if hdr.code == NM_CLICK {
                    (*(lp.0 as *const NMITEMACTIVATE)).iItem as isize
                } else {
                    sm(self.side, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize)
                };
                let p = if i >= 0 { self.places.get(i as usize).cloned().unwrap_or_default() } else { String::new() };
                if p.is_empty() {
                    self.side_mark();
                } else {
                    if !self.go(&p, true) {
                        self.side_mark();
                    }
                    let _ = SetFocus(Some(self.list));
                }
            }
            return LRESULT(0);
        }
        if hdr.hwndFrom != self.list {
            return LRESULT(0);
        }
        match hdr.code {
            NM_CUSTOMDRAW => {
                if self.thumb_px == 0 {
                    return LRESULT(0);
                }
                let cd = &*(lp.0 as *const NMCUSTOMDRAW);
                return match cd.dwDrawStage.0 {
                    1 => LRESULT(0x20),       // CDDS_PREPAINT -> CDRF_NOTIFYITEMDRAW
                    0x10001 => LRESULT(0x10), // CDDS_ITEMPREPAINT -> CDRF_NOTIFYPOSTPAINT
                    0x10002 => {
                        self.draw_item_thumb(cd.hdc, cd.dwItemSpec);
                        LRESULT(0)
                    }
                    _ => LRESULT(0),
                };
            }
            LVN_GETDISPINFOW => self.on_dispinfo(&mut *(lp.0 as *mut NMLVDISPINFOW)),
            LVN_ODFINDITEMW => {
                let f = &*(lp.0 as *const NMLVFINDITEMW);
                let n = self.view.len();
                if f.lvfi.flags.0 & LVFI_STRING.0 == 0 || f.lvfi.psz.is_null() || n == 0 {
                    return LRESULT(-1);
                }
                let key: Vec<u16> = f.lvfi.psz.as_wide().iter().map(|&c| lower(c)).collect();
                let start = f.iStart.max(0) as usize;
                for k in 0..n {
                    let vi = (start + k) % n;
                    if starts_ci(self.name_w(self.view[vi] as usize), &key) {
                        return LRESULT(vi as isize);
                    }
                }
                return LRESULT(-1);
            }
            LVN_COLUMNCLICK => {
                let c = (*(lp.0 as *const NMLISTVIEW)).iSubItem;
                let desc = c == self.sort_col && !self.sort_desc;
                self.set_sort(c, desc);
            }
            LVN_ITEMACTIVATE => self.open_sel(),
            LVN_ITEMCHANGED | LVN_ODSTATECHANGED => {
                if !self.status_pending {
                    self.status_pending = true;
                    let _ = PostMessageW(Some(self.hwnd), WM_STATUS, WPARAM(0), LPARAM(0));
                }
            }
            LVN_BEGINLABELEDITW => {
                let di = &*(lp.0 as *const NMLVDISPINFOW);
                let vi = di.item.iItem as usize;
                let Some(&ei) = self.view.get(vi) else { return LRESULT(1) };
                self.editing = true;
                let dir = self.entries.get(ei as usize).is_some_and(|e| e.is_dir());
                let n = self.name_w(ei as usize);
                if !dir {
                    if let Some(p) = n.iter().rposition(|&c| c == b'.' as u16).filter(|&p| p > 0) {
                        let edit = HWND(sm(self.list, LVM_GETEDITCONTROL, 0, 0) as *mut c_void);
                        let _ = PostMessageW(Some(edit), EM_SETSEL, WPARAM(0), LPARAM(p as isize));
                    }
                }
            }
            LVN_ENDLABELEDITW => {
                self.editing = false;
                let di = &*(lp.0 as *const NMLVDISPINFOW);
                if !di.item.pszText.is_null() {
                    let new = from_pw(di.item.pszText.0).trim().to_string();
                    let old = self.vname(di.item.iItem as usize);
                    if !new.is_empty() && !old.is_empty() && new != old {
                        // Deferred: SHFileOperation may show UI, which must not run inside this notification.
                        self.rename_job = Some((old, new));
                        let _ = PostMessageW(Some(self.hwnd), WM_RENAME, WPARAM(0), LPARAM(0));
                    }
                }
                if self.refresh_pending {
                    SetTimer(Some(self.hwnd), T_REFRESH, 300, None);
                }
            }
            _ => {}
        }
        LRESULT(0)
    }

    unsafe fn do_rename(&mut self) {
        let Some((old, new)) = self.rename_job.take() else { return };
        if new.chars().any(|c| "\\/:*?\"<>|".contains(c)) {
            gcore::msg_box(Some(self.hwnd), "A file name can't contain any of these characters:\n\\ / : * ? \" < > |", "Rename", MB_OK | MB_ICONWARNING);
            return;
        }
        let from = join(&self.shown, &old);
        let to = join(&self.shown, &new);
        if file_op(self.hwnd, OP_RENAME, &[from], Some(&to), OPF_ALLOWUNDO) {
            self.pending_sel = Some(new);
        }
        self.reload();
    }

    unsafe fn draw_button(&self, d: &DRAWITEMSTRUCT) {
        let glyph = match d.CtlID as i32 {
            ID_BACK => "\u{E72B}",
            ID_FWD => "\u{E72A}",
            ID_UP => "\u{E74A}",
            _ => "\u{E72C}",
        };
        let pressed = d.itemState.0 & ODS_SELECTED.0 != 0;
        let disabled = d.itemState.0 & ODS_DISABLED.0 != 0;
        let p = self.pal();
        gcore::fill(d.hDC, &d.rcItem, if pressed { p.press } else { p.bg });
        let old = SelectObject(d.hDC, self.ifont.into());
        let color = if disabled { p.dim } else { p.text };
        gcore::text(d.hDC, glyph, &d.rcItem, color, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        SelectObject(d.hDC, old);
    }

    /// Keyboard shortcuts, handled before TranslateMessage. Returns true if the key was consumed.
    unsafe fn pretranslate(&mut self, m: &MSG) -> bool {
        if m.message == WM_MOUSEWHEEL && m.hwnd == self.list && GetKeyState(VK_CONTROL.0 as i32) < 0 {
            // Ctrl+wheel zooms through the view modes.
            let up = hi(m.wParam.0 as isize) > 0;
            let next = if up { (self.vmode + 1).min(5) } else { self.vmode.saturating_sub(1) };
            if next != self.vmode {
                self.set_view(next);
            }
            return true;
        }
        if (m.message != WM_KEYDOWN && m.message != WM_SYSKEYDOWN) || self.editing {
            return false;
        }
        let vk = VIRTUAL_KEY(m.wParam.0 as u16);
        let down = |k: VIRTUAL_KEY| GetKeyState(k.0 as i32) < 0;
        let (ctrl, shift, alt) = (down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU));
        let (in_list, in_addr, in_filter) = (m.hwnd == self.list, m.hwnd == self.addr, m.hwnd == self.filter);
        let in_name = self.pick && m.hwnd == self.name;
        let ours = in_list || in_addr || in_filter || in_name || m.hwnd == self.side || m.hwnd == self.hwnd || self.btn.contains(&m.hwnd);
        if !ours {
            return false;
        }
        if alt && !ctrl {
            match vk {
                VK_LEFT => self.back(),
                VK_RIGHT => self.forward(),
                VK_UP => self.up(),
                VK_D => self.focus_edit(self.addr),
                VK_P => self.toggle_preview(),
                VK_RETURN if in_list => self.properties(),
                _ => return false,
            }
            return true;
        }
        if ctrl && !alt {
            match vk {
                VK_L => self.focus_edit(self.addr),
                VK_F => self.focus_edit(self.filter),
                VK_N if shift => self.new_folder(),
                k if shift && (0x31..=0x38).contains(&k.0) => {
                    // Ctrl+Shift+1..6 like Explorer (7 Tiles / 8 Content do not exist here).
                    let i = (k.0 - 0x31) as usize;
                    if i < 6 {
                        self.set_view(5 - i);
                    }
                }
                VK_H => self.toggle_hidden(),
                VK_R => self.refresh(),
                VK_C if in_list => self.copy(false),
                VK_X if in_list => self.copy(true),
                VK_V if in_list => self.paste(),
                VK_A if in_list => self.select_all(),
                _ => return false,
            }
            return true;
        }
        if alt || ctrl {
            return false;
        }
        match vk {
            VK_F5 => self.refresh(),
            VK_TAB => {
                let mut order = vec![self.list];
                if self.pick {
                    order.push(self.name);
                }
                order.extend([self.addr, self.filter, self.side]);
                let i = order.iter().position(|&h| h == m.hwnd).unwrap_or(0);
                let next = order[(i + if shift { order.len() - 1 } else { 1 }) % order.len()];
                if next == self.addr || next == self.filter || (self.pick && next == self.name) {
                    self.focus_edit(next);
                } else {
                    let _ = SetFocus(Some(next));
                }
            }
            VK_RETURN if in_addr => {
                let mut buf = vec![0u16; 4096];
                let n = GetWindowTextW(self.addr, &mut buf).max(0) as usize;
                let text = String::from_utf16_lossy(&buf[..n]);
                if self.go(&text, true) {
                    let _ = SetFocus(Some(self.list));
                }
            }
            VK_ESCAPE if in_addr => {
                self.set_text(self.addr, &self.path);
                let _ = SetFocus(Some(self.list));
            }
            VK_RETURN | VK_DOWN if in_filter => {
                let _ = SetFocus(Some(self.list));
            }
            VK_ESCAPE if in_filter || (in_list && !self.filter_text.is_empty()) => {
                self.set_text(self.filter, "");
                let _ = SetFocus(Some(self.list));
            }
            VK_RETURN if in_name => self.pick_accept(),
            VK_ESCAPE if self.pick && (in_list || in_name) => self.pick_cancel(),
            VK_BACK if in_list => self.up(),
            VK_DELETE if in_list => self.delete(shift),
            VK_F2 if in_list => self.rename(),
            _ => return false,
        }
        true
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(a) = gcore::state::<App>(hwnd) else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    match msg {
        WM_SIZE => {
            a.layout();
            LRESULT(0)
        }
        WM_ERASEBKGND => {
            let dc = HDC(wp.0 as *mut c_void);
            let rc = gcore::client(hwnd);
            let p = a.pal();
            gcore::fill(dc, &rc, p.bg);
            let tb = sc(hwnd, 40);
            gcore::fill(dc, &rect(0, tb - 1, rc.right, tb), p.line);
            let sw = sc(hwnd, 200).min(rc.right / 2);
            gcore::fill(dc, &rect(sw, tb, sw + 1, rc.bottom), p.line);
            // Bottom band: optional picker row, then the status line.
            let st = a.status_rect();
            let top = if a.pick { st.top - sc(hwnd, 44) } else { st.top };
            gcore::fill(dc, &rect(0, top, rc.right, rc.bottom), p.bar);
            gcore::fill(dc, &rect(0, top, rc.right, top + 1), p.line);
            let old = SelectObject(dc, a.font.into());
            let tr = rect(sc(hwnd, 8), st.top, rc.right - sc(hwnd, 8), st.bottom);
            gcore::text(dc, &a.status_text, &tr, p.text, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            SelectObject(dc, old);
            LRESULT(1)
        }
        WM_COMMAND => {
            let (id, code) = ((wp.0 & 0xffff) as i32, (wp.0 >> 16) as u32 & 0xffff);
            match id {
                ID_FILTER if code == EN_CHANGE => a.on_filter(),
                ID_OK if code == BN_CLICKED => a.pick_accept(),
                ID_CANCEL if code == BN_CLICKED => a.pick_cancel(),
                ID_BACK | ID_FWD | ID_UP | ID_REFRESH if code == BN_CLICKED => {
                    let _ = SetFocus(Some(a.list));
                    match id {
                        ID_BACK => a.back(),
                        ID_FWD => a.forward(),
                        ID_UP => a.up(),
                        _ => a.refresh(),
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            let dc = HDC(wp.0 as *mut c_void);
            let p = a.pal();
            SetBkColor(dc, p.bar);
            SetTextColor(dc, p.text);
            LRESULT(a.bar_brush.0 as isize)
        }
        WM_CTLCOLOREDIT if a.dark => {
            let dc = HDC(wp.0 as *mut c_void);
            let p = a.pal();
            SetBkColor(dc, p.bg);
            SetTextColor(dc, p.text);
            LRESULT(a.brush.0 as isize)
        }
        WM_SETTINGCHANGE => {
            if want_dark() != a.dark {
                a.apply_theme();
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_DRAWITEM if wp.0 != 0 => {
            a.draw_button(&*(lp.0 as *const DRAWITEMSTRUCT));
            LRESULT(1)
        }
        WM_DRAWITEM | WM_MEASUREITEM | WM_INITMENUPOPUP => {
            if shell::menu_msg(msg, wp, lp) {
                LRESULT(if msg == WM_INITMENUPOPUP { 0 } else { 1 })
            } else {
                DefWindowProcW(hwnd, msg, wp, lp)
            }
        }
        WM_NOTIFY => a.on_notify(lp),
        WM_CONTEXTMENU => {
            if HWND(wp.0 as *mut c_void) == a.list {
                a.context_menu(lp);
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, wp, lp)
            }
        }
        WM_LISTING => {
            if lp.0 != 0 {
                a.on_listing(Box::from_raw(lp.0 as *mut Listing));
            }
            LRESULT(0)
        }
        WM_CHANGED => {
            if wp.0 as u32 == a.gen || a.path == a.shown {
                a.schedule_refresh();
            }
            LRESULT(0)
        }
        thumbs::WM_THUMB => {
            if lp.0 != 0 {
                a.on_thumb(Box::from_raw(lp.0 as *mut thumbs::Res));
            }
            LRESULT(0)
        }
        WM_STATUS => {
            a.update_status();
            LRESULT(0)
        }
        WM_RENAME => {
            a.do_rename();
            LRESULT(0)
        }
        WM_TIMER => {
            match wp.0 {
                T_REFRESH => {
                    let _ = KillTimer(Some(hwnd), T_REFRESH);
                    // While a label is being edited the refresh waits (see LVN_ENDLABELEDIT).
                    if !a.editing && a.refresh_pending {
                        a.reload();
                    }
                }
                T_THUMB => {
                    let _ = KillTimer(Some(hwnd), T_THUMB);
                    a.thumb_dirty = false;
                    let _ = InvalidateRect(Some(a.list), None, false);
                }
                T_DRIVES => {
                    let _ = KillTimer(Some(hwnd), T_DRIVES);
                    a.build_side();
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DEVICECHANGE => {
            SetTimer(Some(hwnd), T_DRIVES, 800, None);
            LRESULT(1)
        }
        WM_APPCOMMAND => match (lp.0 >> 16) & 0xfff {
            1 => {
                a.back();
                LRESULT(1)
            }
            2 => {
                a.forward();
                LRESULT(1)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        },
        WM_ACTIVATE => {
            if wp.0 & 0xffff == 0 {
                let f = GetFocus();
                if !f.is_invalid() && IsChild(hwnd, f).as_bool() {
                    a.last_focus = f;
                }
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_SETFOCUS => {
            let f = if !a.last_focus.is_invalid() && IsWindow(Some(a.last_focus)).as_bool() { a.last_focus } else { a.list };
            let _ = SetFocus(Some(f));
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            a.make_fonts();
            a.layout();
            LRESULT(0)
        }
        WM_DESTROY => {
            stop_watch(a.watch);
            a.watch = 0;
            GEN.fetch_add(1, Ordering::Relaxed);
            thumbs::TGEN.fetch_add(1, Ordering::Relaxed);
            thumbs::PGEN.fetch_add(1, Ordering::Relaxed);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn main() {
    unsafe {
        let _ = OleInitialize(None);
        SetErrorMode(1); // SEM_FAILCRITICALERRORS: no "insert disk" popups for empty drives
        let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_LISTVIEW_CLASSES | ICC_BAR_CLASSES };
        let _ = InitCommonControlsEx(&icc);

        gcore::modern_menus(false);
        gcore::register_class("GopherFiles", wndproc, WNDCLASS_STYLES(0));
        let d = GetDpiForSystem().max(96) as i32;
        let (cw, ch) = (1080 * d / 96, 680 * d / 96);
        let r = rect(CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT.wrapping_add(cw), CW_USEDEFAULT.wrapping_add(ch));
        let hwnd = gcore::create_window("GopherFiles", "Files", WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, WINDOW_EX_STYLE(0), r, None);
        if hwnd.is_invalid() {
            return;
        }
        let opts = parse_args();
        let app: *mut App = Box::into_raw(Box::new(App::new(hwnd)));
        let a = &mut *app;
        if opts.pick {
            a.pick = true;
            a.save = opts.save;
            a.exit_code = 1;
            a.pats = opts.filter.split(';').map(|p| p.trim().encode_utf16().map(lower).collect::<Vec<u16>>()).filter(|p| !p.is_empty()).collect();
            let star = b'*' as u16;
            if a.pats.iter().any(|p| p.iter().all(|&c| c == star || c == b'.' as u16)) {
                a.pats.clear();
            }
            if let Some(first) = a.pats.first() {
                let ext = String::from_utf16_lossy(first.get(1..).unwrap_or(&[]));
                if first.first() == Some(&star) && ext.starts_with('.') && ext.len() > 1 && !ext.contains(['*', '?']) && !ext[1..].contains('.') {
                    a.def_ext = ext;
                }
            }
        }
        gcore::set_state(hwnd, app);
        a.init();
        if let Some(v) = opts.view {
            a.set_view(v);
        }
        if opts.preview {
            a.toggle_preview();
        }

        let profile = gcore::special_folder(CSIDL_PROFILE);
        let start = if opts.dir.trim().is_empty() { profile.clone() } else { opts.dir.clone() };
        if !a.go(&start, true) && !a.go(&profile, true) {
            a.go("C:\\", true);
        }
        for (big, small) in [(1usize, false), (0usize, true)] {
            let ic = gcore::icon_for(&profile, small);
            if !ic.is_invalid() {
                sm(hwnd, WM_SETICON, big, ic.0 as isize);
            }
        }
        // SW_SHOWDEFAULT honours the show state requested by whoever launched us.
        let _ = ShowWindow(hwnd, SW_SHOWDEFAULT);
        if a.save {
            a.focus_edit(a.name);
        } else {
            let _ = SetFocus(Some(a.list));
        }

        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            if !(*app).pretranslate(&m) {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        let _ = OleFlushClipboard();
        OleUninitialize();
        std::process::exit((*app).exit_code);
    }
}
