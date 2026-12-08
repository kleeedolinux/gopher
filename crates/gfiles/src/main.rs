//! gfiles: lean native file manager for the Gopher shell. No dependency on explorer.exe.
//!
//! Layout of the crate:
//!   main.rs    - App state, model (virtual list), navigation, file operations, window procedure
//!   chrome.rs  - everything custom-drawn in the main window: tabs, command bar, breadcrumb, search, status
//!   tree.rs    - navigation tree (Quick access, This PC, lazily loaded sub-folders)
//!   home.rs    - "This PC" tile view
//!   dnd.rs     - OLE drag and drop (drag out, drop in)
//!   fsops.rs   - worker threads (listing, tree, search, watcher), clipboard, formatting
//!   shell.rs   - shell context menu, names, icons, data objects
//!   thumbs.rs  - thumbnail workers
//!   theme.rs, i18n.rs, settings.rs
#![windows_subsystem = "windows"]

mod chrome;
mod dnd;
mod fsops;
mod home;
mod i18n;
mod settings;
mod shell;
mod suggest;
mod theme;
mod thumbs;
mod tree;

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::Ordering;

use chrome::{Crumb, Lay, Zone, Z};
use fsops::*;
use gcore::windows::core::{PCWSTR, PWSTR};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::Storage::FileSystem::*;
use gcore::windows::Win32::System::Com::IDataObject;
use gcore::windows::Win32::System::DataExchange::AddClipboardFormatListener;
use gcore::windows::Win32::System::Ole::{IDropTarget, OleFlushClipboard, OleInitialize, OleUninitialize};
use gcore::windows::Win32::System::SystemInformation::GetTickCount;
use gcore::windows::Win32::UI::Controls::*;
use gcore::windows::Win32::UI::HiDpi::GetDpiForSystem;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::Shell::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{from_pw, from_w, hi, lo, pcw, rect, w};
use i18n::{tr, tr1};
use theme::Pal;

extern "system" {
    fn SetErrorMode(mode: u32) -> u32;
}

const ID_ADDR: i32 = 10;
const ID_SEARCH: i32 = 11;
const ID_LIST: i32 = 20;
const ID_TREE: i32 = 21;
const ID_HOME: i32 = 22;
const ID_NAME: i32 = 30;

const WM_STATUS: u32 = WM_APP + 3;
const WM_RENAME: u32 = WM_APP + 4;
const WM_DRIVES: u32 = WM_APP + 8;
const WM_TREERESET: u32 = WM_APP + 9;
const WM_COLS: u32 = WM_APP + 10;
const WM_TEST: u32 = WM_APP + 11;
const WM_CLIPBOARDUPDATE_: u32 = 0x031D;

const T_REFRESH: usize = 1;
const T_DRIVES: usize = 2;
const T_THUMB: usize = 3;
const T_TIP: usize = 4;
const T_HOLD: usize = 5;
const T_BUSY: usize = 6;
const T_TREESEL: usize = 7;
const T_LOADING: usize = 8;
const T_SCRIPT: usize = 9;

const THUMB_BUDGET: usize = 48 << 20;
const ST_FOC: LIST_VIEW_ITEM_STATE_FLAGS = LIST_VIEW_ITEM_STATE_FLAGS(1);
const ST_SEL: LIST_VIEW_ITEM_STATE_FLAGS = LIST_VIEW_ITEM_STATE_FLAGS(2);
const ST_SELFOC: LIST_VIEW_ITEM_STATE_FLAGS = LIST_VIEW_ITEM_STATE_FLAGS(3);

const M_NEWFOLDER: usize = 100;
const M_PASTE: usize = 101;
const M_REFRESH: usize = 102;
const M_SELALL: usize = 103;
const M_HIDDEN: usize = 104;
const M_TERMINAL: usize = 105;
const M_PROPS: usize = 106;
const M_NEWTEXT: usize = 107;
const M_SELNONE: usize = 108;
const M_SELINV: usize = 109;
const M_VIEW: usize = 110; // +0 extra large .. +5 details (menu order)
const M_PREVIEW: usize = 116;
const M_COPYPATH: usize = 117;
const M_NEWTAB: usize = 118;
const M_NEWWIN: usize = 119;
const M_SORT: usize = 120; // +column, +4 ascending, +5 descending
const M_X_NEWTAB: u32 = shell::MENU_EXTRA;
const M_X_PIN: u32 = shell::MENU_EXTRA + 1;
const M_X_UNPIN: u32 = shell::MENU_EXTRA + 2;
const M_X_LOCATION: u32 = shell::MENU_EXTRA + 3;
const M_X_OPENWITH: u32 = shell::MENU_EXTRA + 4;
const M_X_EDIT: u32 = shell::MENU_EXTRA + 5;
/// Images gpaint can open: these get our "Edit" entry (gopen.exe --edit).
const EDIT_EXTS: [&str; 10] = [".png", ".jpg", ".jpeg", ".jpe", ".jfif", ".bmp", ".dib", ".gif", ".tif", ".tiff"];

/// View modes, smallest to largest (Ctrl+wheel order): details, list, small, medium, large, extra large.
const MODE_NAMES: [&str; 6] = ["details", "list", "small", "medium", "large", "xlarge"];
/// Thumbnail edge in 96-dpi pixels per mode; 0 = no thumbnails (system small icons).
const MODE_PX: [i32; 6] = [0, 0, 0, 48, 96, 256];
const TEXT_EXTS: [&str; 34] = [
    ".txt", ".md", ".log", ".ini", ".cfg", ".conf", ".toml", ".json", ".xml", ".yml", ".yaml", ".csv", ".rs", ".c", ".h", ".cpp", ".hpp", ".cs", ".java", ".kt", ".go", ".py", ".js",
    ".ts", ".html", ".css", ".sh", ".bat", ".cmd", ".ps1", ".sql", ".lock", ".gitignore", ".svg",
];
const IMAGE_EXTS: [&str; 9] = [".jpg", ".jpeg", ".png", ".bmp", ".gif", ".ico", ".tif", ".tiff", ".webp"];
/// Default column widths at 96 dpi: name (auto-filled), date, type, size, folder path (search results).
const COLS: [i32; 5] = [300, 130, 150, 90, 240];

fn sm(h: HWND, m: u32, wp: usize, lp: isize) -> isize {
    unsafe { SendMessageW(h, m, Some(WPARAM(wp)), Some(LPARAM(lp))).0 }
}

/// Command-line options. `--pick` turns the window into a file chooser that prints the choice to stdout.
#[derive(Default)]
struct Opts {
    pick: bool,
    save: bool,
    dir: String,
    filter: String,
    name: String,
    title: String,
    view: Option<usize>,
    preview: bool,
    // Hidden switches to reach UI states without input (used for screenshots and tests).
    lang: Option<String>,
    tabs: Vec<String>,
    expand: Vec<String>,
    select: String,
    search: String,
    find: String,
    rename: bool,
    edit_addr: bool,
    hot: String,
    /// `--do "cmd;cmd;..."`: commands run one by one after startup (see App::script_step).
    script: String,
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
            "--name" => o.name = it.next().unwrap_or_default(),
            "--title" => o.title = it.next().unwrap_or_default(),
            "--view" => o.view = it.next().and_then(|v| MODE_NAMES.iter().position(|m| *m == v)),
            "--preview" => o.preview = true,
            "--lang" => o.lang = it.next(),
            "--tab" => o.tabs.extend(it.next()),
            "--expand" => o.expand.extend(it.next()),
            "--select" => o.select = it.next().unwrap_or_default(),
            "--search" => o.search = it.next().unwrap_or_default(),
            "--find" => o.find = it.next().unwrap_or_default(),
            "--rename" => o.rename = true,
            "--edit-addr" => o.edit_addr = true,
            "--hot" => o.hot = it.next().unwrap_or_default(),
            "--do" => o.script = it.next().unwrap_or_default(),
            _ => rest.push(a),
        }
    }
    if o.dir.trim().is_empty() {
        o.dir = rest.join(" ");
    }
    o
}

/// Set while the list's scrollbar theme is switched behind the ListView's back (see apply_theme).
static THEME_HOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// ListView subclass: the column header and the rename edit talk to the ListView, not to us.
unsafe extern "system" fn list_sub(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, data: usize) -> LRESULT {
    if msg == WM_THEMECHANGED && THEME_HOLD.load(Ordering::Relaxed) {
        return DefWindowProcW(h, msg, wp, lp);
    }
    if data != 0 {
        let a = &*(data as *const App);
        if msg == WM_NOTIFY {
            let hdr = &*(lp.0 as *const NMHDR);
            if hdr.hwndFrom == a.header {
                if hdr.code == NM_CUSTOMDRAW {
                    let cd = &*(lp.0 as *const NMCUSTOMDRAW);
                    match cd.dwDrawStage.0 {
                        1 => {
                            // CDDS_PREPAINT: paint the whole strip, then ask for per-item callbacks.
                            gcore::fill(cd.hdc, &gcore::client(a.header), a.pal.bg);
                            return LRESULT(0x20);
                        }
                        0x10001 => {
                            a.draw_header(cd);
                            return LRESULT(4); // CDRF_SKIPDEFAULT
                        }
                        _ => {}
                    }
                } else if hdr.code == HDN_ENDTRACKW || hdr.code == HDN_DIVIDERDBLCLICKW {
                    let _ = PostMessageW(Some(a.hwnd), WM_COLS, WPARAM(0), LPARAM(0));
                }
            }
        } else if msg == WM_CTLCOLOREDIT {
            // Inline rename box.
            let dc = HDC(wp.0 as *mut c_void);
            SetBkColor(dc, a.pal.field);
            SetTextColor(dc, a.pal.text);
            return LRESULT(a.brush_field.0 as isize);
        }
    }
    DefSubclassProc(h, msg, wp, lp)
}

/// Dark theme wanted? Follows the Windows app theme; GFILES_THEME=dark|light overrides it.
fn theme_override() -> Option<bool> {
    match std::env::var("GFILES_THEME").as_deref() {
        Ok("dark") => Some(true),
        Ok("light") => Some(false),
        _ => None,
    }
}

fn want_dark() -> bool {
    theme_override().unwrap_or_else(gcore::is_dark)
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

/// One drive of "This PC".
#[derive(Clone, Default)]
pub struct Drive {
    pub root: String,
    pub kind: u32,
    /// Display name from the shell: "Volume (D:)".
    pub label: String,
    pub icon: i32,
    pub total: u64,
    pub free: u64,
}

/// Everything that belongs to one tab. The active tab lives in `App::t`; the others wait in `App::tabs`.
#[derive(Default)]
pub struct Tab {
    /// Folder we are navigating to / showing in the address bar (`PC` = the This PC view).
    path: String,
    /// Folder the current `entries` belong to (differs from `path` while a listing is in flight).
    shown: String,
    hist: Vec<String>,
    hpos: usize,

    entries: Vec<Entry>,
    names: Vec<u16>,
    view: Vec<u32>,
    /// Instant filter (lower-cased text of the search box).
    filter_text: Vec<u16>,
    /// Text of the search box.
    query: String,
    sort_col: i32,
    sort_desc: bool,
    loading: bool,
    err: u32,
    pending_sel: Option<String>,
    pending_rename: bool,

    /// Recursive search results are shown: every entry has its own folder (`sdirs[sdir[i]]`).
    smode: bool,
    searching: bool,
    sdirs: Vec<String>,
    sdir: Vec<u32>,

    /// Localized display names of special folders, by entry index (NUL-terminated).
    disp: HashMap<u32, Vec<u16>>,
    title: String,
    icon: i32,
    /// (total, free) bytes of the drive, when cheap to know.
    space: Option<(u64, u64)>,

    // UI state parked while the tab is in the background.
    sel: Vec<u32>,
    sel_all: bool,
    focus: i32,
    top: i32,
    scroll: i32,
}

#[derive(Default)]
pub struct App {
    hwnd: HWND,
    list: HWND,
    tree: HWND,
    home: HWND,
    addr: HWND,
    search: HWND,
    header: HWND,
    tip: HWND,
    dpi: i32,
    dark: bool,
    pal: Pal,
    brush_field: HBRUSH,
    font: HFONT,
    font_b: HFONT,
    ifont: HFONT,
    ifont_s: HFONT,
    ifont_x: HFONT,
    memdc: HDC,
    last_focus: HWND,
    test: bool,
    keys_seen: bool,
    script: Vec<String>,
    test_note: String,

    // Custom-drawn chrome (see chrome.rs).
    lay: Lay,
    zones: Vec<Zone>,
    hot: Z,
    down: Z,
    open: Z,
    tip_z: Z,
    crumbs: Vec<Crumb>,
    addr_edit: bool,
    // Path autocomplete popup of the address box (see suggest.rs).
    sugg: HWND,
    sugg_items: Vec<String>,
    sugg_sel: i32,
    sugg_hot: i32,
    sugg_mute: bool,
    drag_base: i32,
    busy: bool,
    busy_pos: i32,
    status: [String; 3],
    nsel: usize,
    menu_closed: (Z, u32),

    // Tabs.
    t: Tab,
    tabs: Vec<Tab>,
    cur: usize,
    /// Paths of closed tabs, for Ctrl+Shift+T.
    closed: Vec<String>,

    // View state shared by all tabs.
    vmode: usize,
    thumb_px: i32,
    il_small: usize,
    il_large: usize,
    il_xl: usize,
    il_dummy: HIMAGELIST,
    il_row: HIMAGELIST,
    /// System icon index -> index in `il_row`.
    icon_map: HashMap<i32, i32>,
    thumbs: HashMap<u64, Thumb>,
    pending: HashSet<u64>,
    thumb_bytes: usize,
    tick: u64,
    tgen: u32,
    thumb_dirty: bool,
    show_hidden: bool,
    cols: [i32; 5],
    cols_user: bool,
    tree_w: i32,
    prev_w: i32,
    exts: Vec<ExtInfo>,
    extmap: HashMap<Vec<u16>, u16>,
    cut: HashSet<String>,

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

    // Navigation tree (see tree.rs).
    tnodes: HashMap<u32, isize>,
    tnext: u32,
    t_quick: HTREEITEM,
    t_pc: HTREEITEM,
    tree_want: bool,
    tree_key: String,
    pins: Vec<String>,
    drives: Vec<Drive>,
    known: Vec<(String, String, i32)>,
    pc_name: String,
    pc_icon: i32,
    quick_icon: i32,
    net_icon: i32,
    folder_icon: i32,

    // This PC view (see home.rs).
    tiles: Vec<home::Tile>,
    home_hot: i32,
    home_sel: i32,
    home_h: i32,

    // Drag and drop (see dnd.rs).
    drag_data: Option<IDataObject>,
    drop_tgt: Option<IDropTarget>,
    drop_path: String,
    drop_pin: bool,
    drop_vi: i32,
    drop_keys: u32,
    drop_tab: (i32, u32),
    drop_helper: Option<IDropTargetHelper>,
    dragging: bool,

    gen: u32,
    sgen: u32,
    watch: isize,
    rename_job: Option<(String, String)>,
    refresh_pending: bool,
    status_pending: bool,
    editing: bool,
    gview: Option<Option<String>>,

    // Picker mode (--pick): file-name row + Open/Cancel, result on stdout.
    pick: bool,
    save: bool,
    pats: Vec<Vec<u16>>,
    def_ext: String,
    filters: Vec<(String, String)>,
    filter_i: usize,
    name: HWND,
    auto_name: String,
    title: String,
    exit_code: i32,
}

impl App {
    /// Scale a 96-dpi value to the window's dpi.
    fn s(&self, v: i32) -> i32 {
        v * self.dpi / 96
    }

    unsafe fn child(&self, class: &str, text: &str, style: u32, ex: WINDOW_EX_STYLE, id: i32) -> HWND {
        let h = gcore::create_window(class, text, WS_CHILD | WINDOW_STYLE(style), ex, rect(0, 0, 10, 10), Some(self.hwnd));
        SetWindowLongPtrW(h, GWLP_ID, id as isize);
        h
    }

    /// Message box owned by the window. Automated test runs (GFILES_TEST) never block on one.
    fn msg(&self, text: &str, title: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
        if self.test {
            return IDCANCEL;
        }
        gcore::msg_box(Some(self.hwnd), text, title, style)
    }

    /// The window that shows the folder content: the file list, or the tile view for This PC.
    fn view_hwnd(&self) -> HWND {
        if is_pc(&self.t.path) {
            self.home
        } else {
            self.list
        }
    }

    /// Can files be created / pasted in the current location?
    fn can_write(&self) -> bool {
        !is_pc(&self.t.path) && !self.t.smode
    }

    unsafe fn init(&mut self) {
        self.dpi = gcore::dpi(self.hwnd);
        self.home_hot = -1;
        self.home_sel = -1;
        self.drop_vi = -1;
        self.sugg_sel = -1;
        self.sugg_hot = -1;
        self.load_settings();
        let vis = WS_VISIBLE.0;

        self.addr = self.child("EDIT", "", ES_AUTOHSCROLL as u32, WINDOW_EX_STYLE(0), ID_ADDR);
        self.search = self.child("EDIT", "", vis | ES_AUTOHSCROLL as u32 | WS_TABSTOP.0, WINDOW_EX_STYLE(0), ID_SEARCH);
        self.sugg_create();

        self.tree_create();
        self.list = self.child(
            "SysListView32",
            "",
            vis | LVS_REPORT | LVS_OWNERDATA | LVS_SHAREIMAGELISTS | LVS_SHOWSELALWAYS | LVS_EDITLABELS | WS_TABSTOP.0 | if self.save { LVS_SINGLESEL } else { 0 },
            WINDOW_EX_STYLE(0),
            ID_LIST,
        );
        if self.pick {
            self.name = self.child("EDIT", "", vis | ES_AUTOHSCROLL as u32 | WS_TABSTOP.0, WINDOW_EX_STYLE(0), ID_NAME);
        }
        self.home_create();
        self.tip_create();

        self.header = HWND(sm(self.list, LVM_GETHEADER, 0, 0) as *mut c_void);
        let _ = SetWindowSubclass(self.list, Some(list_sub), 1, self as *mut App as usize);
        let ex = (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_LABELTIP) as isize;
        sm(self.list, LVM_SETEXTENDEDLISTVIEWSTYLE, ex as usize, ex);
        sm(self.list, LVM_SETCALLBACKMASK, (LVIS_CUT.0 | LVIS_DROPHILITED.0) as usize, 0);

        // Extension cache: slot 0 = folder, slot 1 = file without a known extension.
        let folder: Vec<u16> = "folder".encode_utf16().collect();
        let plain: Vec<u16> = "file".encode_utf16().collect();
        self.exts.push(ext_info(&folder, true));
        self.exts.push(ext_info(&plain, false));
        self.folder_icon = self.exts[0].icon;
        // System image lists: 16px, 32px and 48px share the same icon indices.
        let root = w("C:\\");
        let mut fi = SHFILEINFOW::default();
        let fsz = std::mem::size_of::<SHFILEINFOW>() as u32;
        self.il_small = SHGetFileInfoW(pcw(&root), FILE_ATTRIBUTE_DIRECTORY, Some(&mut fi), fsz, SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES);
        self.il_large = SHGetFileInfoW(pcw(&root), FILE_ATTRIBUTE_DIRECTORY, Some(&mut fi), fsz, SHGFI_SYSICONINDEX | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES);
        if let Ok(il) = SHGetImageList::<IImageList>(2) {
            // SHIL_EXTRALARGE; the system list lives as long as the process.
            self.il_xl = gcore::windows::core::Interface::as_raw(&il) as usize;
            std::mem::forget(il);
        }
        if self.il_small != 0 {
            sm(self.tree, TVM_SETIMAGELIST, 0, self.il_small as isize);
        }
        gcore::register_class("GopherPreview", pv_proc, WNDCLASS_STYLES(0));
        self.pane = gcore::create_window("GopherPreview", "", WS_CHILD, WINDOW_EX_STYLE(0), rect(0, 0, 10, 10), Some(self.hwnd));
        gcore::set_state(self.pane, self as *mut App);

        let names = ["Name", "Date modified", "Type", "Size"];
        for (i, name) in names.into_iter().enumerate() {
            self.insert_col(i, tr(name), i == 3);
        }

        self.make_fonts();
        self.apply_theme();
        self.arrows();
        self.places_load();
        self.tree_build();
        self.layout();
        let _ = AddClipboardFormatListener(self.hwnd);
        // No dotted focus rectangles until the keyboard is used (WM_CHANGEUISTATE: UIS_SET, UISF_HIDEFOCUS).
        sm(self.hwnd, WM_CHANGEUISTATE, (UIS_SET | UISF_HIDEFOCUS << 16) as usize, 0);
        if !self.pick {
            dnd::register(self);
        }
    }

    unsafe fn insert_col(&self, i: usize, name: &str, right: bool) {
        let mut t = w(name);
        let col = LVCOLUMNW {
            mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT | LVCF_SUBITEM,
            fmt: if right { LVCFMT_RIGHT } else { LVCFMT_LEFT },
            cx: self.s(self.cols[i.min(4)]),
            pszText: PWSTR(t.as_mut_ptr()),
            iSubItem: i as i32,
            ..Default::default()
        };
        sm(self.list, LVM_INSERTCOLUMNW, i, &col as *const _ as isize);
    }

    fn load_settings(&mut self) {
        self.cols = COLS;
        let c = settings::get_ints("Cols");
        if c.len() == 5 && c.iter().all(|&v| (20..4000).contains(&v)) {
            self.cols.copy_from_slice(&c);
            self.cols_user = settings::get_u32("ColsUser") == Some(1);
        }
        self.tree_w = settings::get_u32("TreeW").map(|v| v as i32).filter(|v| (80..1200).contains(v)).unwrap_or(210);
        self.prev_w = settings::get_u32("PrevW").map(|v| v as i32).filter(|v| (120..1600).contains(v)).unwrap_or(280);
        self.show_hidden = settings::get_u32("Hidden") == Some(1);
        self.vmode = settings::get_u32("View").map(|v| v as usize).filter(|&v| v < 6).unwrap_or(0);
    }

    unsafe fn save_settings(&self) {
        if self.test || self.pick {
            return;
        }
        settings::set_ints("Cols", &self.cols);
        settings::set_u32("ColsUser", self.cols_user as u32);
        settings::set_u32("TreeW", self.tree_w as u32);
        settings::set_u32("PrevW", self.prev_w as u32);
        settings::set_u32("Hidden", self.show_hidden as u32);
        settings::set_u32("View", self.vmode as u32);
        settings::set_u32("Preview", self.pv_on as u32);
        let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        if GetWindowPlacement(self.hwnd, &mut wp).is_ok() {
            let r = wp.rcNormalPosition;
            settings::set_ints("Win", &[r.left, r.top, r.right - r.left, r.bottom - r.top, (wp.showCmd == SW_SHOWMAXIMIZED.0 as u32) as i32]);
        }
    }

    /// Apply the Windows app theme (light / dark) to the window and every control.
    unsafe fn apply_theme(&mut self) {
        self.dark = want_dark();
        self.pal = theme::pal(self.dark);
        gcore::dark_titlebar(self.hwnd, self.dark);
        let p = self.pal;
        if !self.brush_field.is_invalid() {
            let _ = DeleteObject(self.brush_field.into());
        }
        self.brush_field = CreateSolidBrush(p.field);
        for h in [self.tree, self.home] {
            theme::style(h, self.dark, "DarkMode_Explorer", "Explorer");
        }
        // Dark list: rows from the "ItemsView" theme class (what Explorer's own dark file list uses: grey
        // hover and selection), scrollbars from "DarkMode_Explorer". The ListView picks its row theme when
        // it sees WM_THEMECHANGED, so the second SetWindowTheme is hidden from it (list_sub hands that one
        // message straight to DefWindowProc, which refreshes only the non-client part, i.e. the scrollbars).
        theme::style(self.list, self.dark, "ItemsView", "Explorer");
        if self.dark {
            THEME_HOLD.store(true, Ordering::Relaxed);
            theme::style(self.list, true, "DarkMode_Explorer", "");
            THEME_HOLD.store(false, Ordering::Relaxed);
        }
        sm(self.list, LVM_SETBKCOLOR, 0, p.bg.0 as isize);
        sm(self.list, LVM_SETTEXTBKCOLOR, 0, p.bg.0 as isize);
        sm(self.list, LVM_SETTEXTCOLOR, 0, p.text.0 as isize);
        sm(self.tree, TVM_SETBKCOLOR, 0, p.bg.0 as isize);
        sm(self.tree, TVM_SETTEXTCOLOR, 0, p.text.0 as isize);
        theme::style(self.header, self.dark, "DarkMode_ItemsView", "ItemsView");
        for h in [self.addr, self.search, self.name] {
            theme::style(h, self.dark, "DarkMode_CFD", "");
        }
        theme::style(self.tip, self.dark, "DarkMode_Explorer", "");
        theme::style(HWND(sm(self.tree, TVM_GETTOOLTIPS, 0, 0) as *mut c_void), self.dark, "DarkMode_Explorer", "");
        theme::style(HWND(sm(self.list, LVM_GETTOOLTIPS, 0, 0) as *mut c_void), self.dark, "DarkMode_Explorer", "");
        let _ = RedrawWindow(Some(self.hwnd), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME);
    }

    /// Column header item: background, divider, label and sort arrow (same look in both themes).
    unsafe fn draw_header(&self, cd: &NMCUSTOMDRAW) {
        let p = self.pal;
        let (dc, rc) = (cd.hdc, cd.rc);
        let hot = cd.uItemState.0 & 0x40 != 0; // CDIS_HOT
        let pressed = cd.uItemState.0 & 0x1 != 0; // CDIS_SELECTED
        gcore::fill(dc, &rc, if pressed { p.tile_sel } else if hot { p.tile_hot } else { p.bg });
        gcore::fill(dc, &rect(rc.right - 1, rc.top + self.s(4), rc.right, rc.bottom - self.s(4)), p.line);
        let mut buf = [0u16; 64];
        let mut it = HDITEMW { mask: HDI_TEXT | HDI_FORMAT, pszText: PWSTR(buf.as_mut_ptr()), cchTextMax: 64, ..Default::default() };
        sm(self.header, HDM_GETITEMW, cd.dwItemSpec, &mut it as *mut _ as isize);
        let pad = self.s(6);
        let tr_ = rect(rc.left + pad, rc.top + self.s(3), rc.right - pad, rc.bottom);
        let align = if it.fmt.0 & 1 != 0 { DT_RIGHT } else { DT_LEFT };
        gcore::text(dc, &from_w(&buf), &tr_, if self.dark { p.text } else { gcore::rgb(76, 96, 122) }, align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        if cd.dwItemSpec as i32 == self.t.sort_col {
            // Small chevron at the top centre, like Explorer.
            let cx = (rc.left + rc.right) / 2;
            for i in 0..4 {
                let y = if self.t.sort_desc { rc.top + 5 - i } else { rc.top + 2 + i };
                gcore::fill(dc, &rect(cx - i, y, cx + i + 1, y + 1), p.dim);
            }
        }
    }

    unsafe fn set_sort(&mut self, col: i32, desc: bool) {
        self.t.sort_col = col;
        self.t.sort_desc = desc;
        self.clear_sel();
        self.build_view();
        self.apply_view(false);
        self.arrows();
        let _ = InvalidateRect(Some(self.header), None, true);
    }

    /// Switch view mode (index into MODE_NAMES). Icon modes >= medium draw shell thumbnails.
    unsafe fn set_view(&mut self, mode: usize) {
        let mode = mode.min(MODE_PX.len() - 1);
        let px = if MODE_PX[mode] > 0 { self.s(MODE_PX[mode]) } else { 0 };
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
            let (cx, cy) = (px + self.s(24), px + self.s(36));
            sm(self.list, LVM_SETICONSPACING, 0, (cx | cy << 16) as isize);
        } else {
            sm(self.list, LVM_SETVIEW, [1usize, 3, 2][mode], 0);
        }
        self.auto_cols();
        let _ = InvalidateRect(Some(self.list), None, true);
        let _ = InvalidateRect(Some(self.hwnd), Some(&self.lay.status), false);
    }

    // ---------- thumbnails ----------

    /// Cache key of an entry: name + mtime + size, so a refresh of the same folder keeps its thumbnails.
    fn tkey(&self, ei: usize) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let (mt, sz) = self.t.entries.get(ei).map(|e| (e.mtime, e.size)).unwrap_or((0, 0));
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
        let mem = CreateCompatibleDC(Some(dc));
        let old = SelectObject(mem, HBITMAP(bmp as *mut c_void).into());
        if opaque {
            SetStretchBltMode(dc, HALFTONE);
            let _ = StretchBlt(dc, x, y, dw, dh, Some(mem), 0, 0, w_, h_, SRCCOPY);
        } else {
            let bf = BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: 1 };
            let _ = AlphaBlend(dc, x, y, dw, dh, mem, 0, 0, w_, h_, bf);
        }
        SelectObject(mem, old);
        let _ = DeleteDC(mem);
    }

    /// Paint the picture of one visible item; requests it from the workers if it is not cached yet.
    unsafe fn draw_item_thumb(&mut self, dc: HDC, vi: usize) {
        let Some(&ei) = self.t.view.get(vi) else { return };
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
                    let path = self.path_of(ei);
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
        let on_list = !is_pc(&self.t.path);
        let n = if on_list { sm(self.list, LVM_GETSELECTEDCOUNT, 0, 0) } else { 0 };
        let vi = sm(self.list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
        let ei = if n == 1 && vi >= 0 { self.t.view.get(vi as usize).map(|&e| e as usize) } else { None };
        let Some(ei) = ei.filter(|&e| e < self.t.entries.len()) else {
            let msg = if n > 1 { tr1("{} items selected", &commas(n as u64)) } else { tr("Select a file to preview.").to_string() };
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
        let path = self.path_of(ei);
        let key = self.tkey(ei);
        if key == self.pv_key && path == self.pv_path {
            return;
        }
        let (dir, size, mtime) = (self.t.entries[ei].is_dir(), self.t.entries[ei].size, self.t.entries[ei].mtime);
        let x = self.ext_of(ei) as usize;
        let tname = self.exts.get(x).map(|i| String::from_utf16_lossy(&i.tname)).unwrap_or_default();
        self.pv_info.clear();
        self.pv_info.push(tname);
        if !dir {
            self.pv_info.push(tr1("Size: {}", &fmt_bytes(size)));
        }
        self.pv_info.push(tr1("Modified: {}", &Self::time_str(mtime)));
        let wp = wpath(&path);
        let mut fa = WIN32_FILE_ATTRIBUTE_DATA::default();
        if GetFileAttributesExW(pcw(&wp), GetFileExInfoStandard, &mut fa as *mut _ as *mut c_void).is_ok() {
            let ct = (fa.ftCreationTime.dwHighDateTime as u64) << 32 | fa.ftCreationTime.dwLowDateTime as u64;
            self.pv_info.push(tr1("Created: {}", &Self::time_str(ct)));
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
        let px = (gcore::client(self.pane).right - self.s(24)).clamp(64, 1024);
        let _ = thumbs::push(self.hwnd, thumbs::Job { gen: self.pv_gen, key, path, px, preview: true }, 512);
        let _ = InvalidateRect(Some(self.pane), None, false);
    }

    unsafe fn paint_preview(&mut self, hwnd: HWND) {
        let pt = gcore::Paint::begin(hwnd);
        let (dc, rc) = (pt.dc, pt.rc);
        let p = self.pal;
        gcore::fill(dc, &rc, p.bg);
        let old = SelectObject(dc, self.font.into());
        let pad = self.s(14);
        let (l, r) = (pad, rc.right - pad);
        let mut y = pad;
        if self.pv_path.is_empty() {
            gcore::text(dc, &self.pv_msg, &rect(l, rc.bottom / 3, r, rc.bottom), p.dim, DT_CENTER | DT_WORDBREAK);
        } else {
            if self.pv_img.0 != 0 {
                let has_text = !self.pv_text.is_empty();
                let ah = if has_text { self.s(72) } else { (r - l).min(rc.bottom / 2) };
                let img = self.pv_img;
                self.draw_bmp(dc, &rect(l, y, r, y + ah), img);
                y += ah + pad;
            }
            let lh = self.s(18);
            SelectObject(dc, self.font_b.into());
            gcore::text(dc, &self.pv_name, &rect(l, y, r, y + 2 * lh), p.text, DT_CENTER | DT_WORDBREAK | DT_END_ELLIPSIS | DT_EDITCONTROL);
            SelectObject(dc, self.font.into());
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
        let old = [self.font, self.font_b, self.ifont, self.ifont_s, self.ifont_x];
        self.font = gcore::font(self.s(12), 400, gcore::UI_FACE);
        self.font_b = gcore::font(self.s(12), 600, gcore::UI_FACE);
        self.ifont = theme::icon_font(self.s(16));
        self.ifont_s = theme::icon_font(self.s(12));
        self.ifont_x = theme::icon_font(self.s(8));
        for h in [self.addr, self.search, self.tree, self.list, self.name] {
            if !h.is_invalid() {
                sm(h, WM_SETFONT, self.font.0 as usize, 1);
            }
        }
        if !self.tree.is_invalid() {
            sm(self.tree, TVM_SETITEMHEIGHT, self.s(24) as usize, 0);
            // A small indent per level (Explorer's navigation pane does the same) keeps deep paths in view.
            sm(self.tree, TVM_SETINDENT, self.s(12) as usize, 0);
        }
        // Row height of the details view (22px at 96 dpi, like Explorer): a ListView row is as tall as
        // its small image list, so the list gets its own image list with taller cells and the system
        // icons are copied into it on demand (see list_icon).
        if !self.list.is_invalid() {
            let old_row = self.il_row;
            let n = GetSystemMetrics(SM_CXSMICON);
            self.il_row = ImageList_Create(n, (n + self.s(5)).max(self.s(21)), ILC_COLOR32, 64, 64);
            self.icon_map.clear();
            sm(self.list, LVM_SETIMAGELIST, 1, self.il_row.0 as isize);
            if !old_row.is_invalid() {
                let _ = ImageList_Destroy(Some(old_row));
            }
        }
        if self.memdc.is_invalid() {
            self.memdc = CreateCompatibleDC(None);
        }
        SelectObject(self.memdc, self.font.into());
        for f in old {
            if !f.is_invalid() {
                let _ = DeleteObject(f.into());
            }
        }
    }

    // ---------- model ----------

    fn name_w(&self, ei: usize) -> &[u16] {
        match self.t.entries.get(ei) {
            Some(e) => self.t.names.get(e.name as usize..e.name as usize + e.len as usize).unwrap_or(&[]),
            None => &[],
        }
    }

    /// Folder that holds entry `ei` (search results come from many folders).
    fn dir_of(&self, ei: usize) -> &str {
        if self.t.smode {
            self.t.sdir.get(ei).and_then(|&d| self.t.sdirs.get(d as usize)).map(|s| s.as_str()).unwrap_or("")
        } else {
            &self.t.shown
        }
    }

    /// Full path of entry `ei`.
    fn path_of(&self, ei: usize) -> String {
        join(self.dir_of(ei), &String::from_utf16_lossy(self.name_w(ei)))
    }

    fn vpath(&self, vi: usize) -> String {
        match self.t.view.get(vi) {
            Some(&ei) => self.path_of(ei as usize),
            None => String::new(),
        }
    }

    unsafe fn ext_of(&mut self, ei: usize) -> u16 {
        let Some(e) = self.t.entries.get(ei) else { return 1 };
        if e.ext != u16::MAX {
            return e.ext;
        }
        let (off, len, dir) = (e.name as usize, e.len as usize, e.is_dir());
        let x = if dir {
            0
        } else {
            let n = self.t.names.get(off..off + len).unwrap_or(&[]);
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
        if let Some(e) = self.t.entries.get_mut(ei) {
            e.ext = x;
        }
        x
    }

    unsafe fn icon_of(&mut self, ei: usize) -> i32 {
        let attr = match self.t.entries.get(ei) {
            Some(e) if e.icon >= 0 => return e.icon,
            None => return 0,
            Some(e) => e.attr,
        };
        let x = self.ext_of(ei) as usize;
        let (mut icon, mut real) = self.exts.get(x).map(|i| (i.icon, i.real)).unwrap_or((0, false));
        // Folders with a custom icon (Documents, Downloads...) are marked read-only or system by the shell.
        if attr & A_DIR != 0 && attr & (A_RO | A_SYSTEM) != 0 {
            real = true;
        }
        if real {
            let i = shell::icon_index(&self.path_of(ei), true);
            if i >= 0 {
                icon = i;
            }
        }
        if let Some(e) = self.t.entries.get_mut(ei) {
            e.icon = icon;
        }
        icon
    }

    /// Index in the list's own image list of a system icon, copying it there the first time.
    unsafe fn list_icon(&mut self, sys: i32) -> i32 {
        if let Some(&i) = self.icon_map.get(&sys) {
            return i;
        }
        let (mut cw, mut ch) = (16, 21);
        let _ = ImageList_GetIconSize(self.il_row, Some(&mut cw), Some(&mut ch));
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: cw, biHeight: -ch, biPlanes: 1, biBitCount: 32, ..Default::default() },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let mut idx = -1;
        if let Ok(bmp) = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            if !bits.is_null() && self.il_small != 0 {
                let px = std::slice::from_raw_parts_mut(bits as *mut u32, (cw * ch) as usize);
                px.fill(0);
                let mem = CreateCompatibleDC(None);
                let old = SelectObject(mem, bmp.into());
                let _ = ImageList_Draw(HIMAGELIST(self.il_small as _), sys, mem, 0, (ch - cw) / 2, ILD_TRANSPARENT);
                SelectObject(mem, old);
                let _ = DeleteDC(mem);
                // Icons without an alpha channel are drawn through a mask and leave alpha at 0: make them opaque.
                if px.iter().all(|&p| p >> 24 == 0) {
                    for p in px.iter_mut() {
                        if *p & 0x00ff_ffff != 0 {
                            *p |= 0xff00_0000;
                        }
                    }
                }
                idx = ImageList_Add(self.il_row, bmp, None);
            }
            let _ = DeleteObject(bmp.into());
        }
        self.icon_map.insert(sys, idx);
        idx
    }

    /// Localized display name of a folder that has one ("Usuários" for C:\Users), cached per entry.
    /// Only folders flagged read-only / system can have one (that is how the shell marks desktop.ini folders).
    unsafe fn disp_name(&mut self, ei: usize) {
        if self.t.disp.contains_key(&(ei as u32)) {
            return;
        }
        let (n, icon) = shell::name_icon(&self.path_of(ei));
        let mut v: Vec<u16> = if n.is_empty() { self.name_w(ei).to_vec() } else { n.encode_utf16().collect() };
        v.push(0);
        self.t.disp.insert(ei as u32, v);
        if icon >= 0 {
            if let Some(e) = self.t.entries.get_mut(ei) {
                e.icon = icon;
            }
        }
    }

    /// Rebuild `view` from `entries` applying hidden filter, text filter and sort order.
    unsafe fn build_view(&mut self) {
        let mut v: Vec<u32> = Vec::with_capacity(self.t.entries.len());
        for (i, e) in self.t.entries.iter().enumerate() {
            if !self.show_hidden && e.attr & A_HIDDEN != 0 {
                continue;
            }
            let n = self.t.names.get(e.name as usize..e.name as usize + e.len as usize).unwrap_or(&[]);
            if !self.t.filter_text.is_empty() && !contains_ci(n, &self.t.filter_text) {
                continue;
            }
            if !self.pats.is_empty() && !e.is_dir() && !self.pats.iter().any(|p| wild(p, n)) {
                continue;
            }
            v.push(i as u32);
        }
        let (col, desc, smode) = (self.t.sort_col, self.t.sort_desc, self.t.smode);
        if col == 2 {
            for &i in &v {
                self.ext_of(i as usize);
            }
        }
        if col != 0 || desc || smode {
            // A folder listing is already in (folders first, natural name) order, so the index is the name key.
            // Search results arrive in walk order and need a real name comparison.
            let (es, xs, names) = (&self.t.entries, &self.exts, &self.t.names);
            let empty: Vec<u16> = Vec::new();
            let tn = |e: &Entry| xs.get(e.ext as usize).map(|x| &x.tname).unwrap_or(&empty);
            let base = names.as_ptr();
            let by_name = |a: u32, b: u32| {
                if smode {
                    let (ea, eb) = (&es[a as usize], &es[b as usize]);
                    StrCmpLogicalW(PCWSTR(base.add(ea.name as usize)), PCWSTR(base.add(eb.name as usize))).cmp(&0).then(a.cmp(&b))
                } else {
                    a.cmp(&b)
                }
            };
            v.sort_unstable_by(|&a, &b| {
                let (ea, eb) = (&es[a as usize], &es[b as usize]);
                eb.is_dir().cmp(&ea.is_dir()).then_with(|| {
                    let o = match col {
                        1 => ea.mtime.cmp(&eb.mtime),
                        2 => tn(ea).cmp(tn(eb)),
                        3 => ea.size.cmp(&eb.size),
                        _ => std::cmp::Ordering::Equal,
                    }
                    .then_with(|| by_name(a, b));
                    if desc {
                        o.reverse()
                    } else {
                        o
                    }
                })
            });
        }
        self.t.view = v;
    }

    unsafe fn apply_view(&mut self, keep_scroll: bool) {
        sm(self.list, LVM_SETITEMCOUNT, self.t.view.len(), if keep_scroll { 2 } else { 0 });
        let _ = InvalidateRect(Some(self.list), None, false);
        self.auto_cols();
        self.update_status();
    }

    unsafe fn arrows(&self) {
        for c in 0..5usize {
            let mut it = HDITEMW { mask: HDI_FORMAT, ..Default::default() };
            if sm(self.header, HDM_GETITEMW, c, &mut it as *mut _ as isize) == 0 {
                continue;
            }
            it.fmt.0 &= !(HDF_SORTUP.0 | HDF_SORTDOWN.0);
            if c as i32 == self.t.sort_col {
                it.fmt.0 |= if self.t.sort_desc { HDF_SORTDOWN.0 } else { HDF_SORTUP.0 };
            }
            sm(self.header, HDM_SETITEMW, c, &it as *const _ as isize);
        }
    }

    /// Show the "Folder path" column only for search results.
    unsafe fn ensure_cols(&mut self) {
        let have = sm(self.header, HDM_GETITEMCOUNT, 0, 0);
        if self.t.smode && have == 4 {
            self.insert_col(4, tr("Folder path"), false);
        } else if !self.t.smode && have == 5 {
            sm(self.list, LVM_DELETECOLUMN, 4, 0);
        }
        self.auto_cols();
    }

    /// Details view: the Name column takes the width the other columns leave (until the user sizes columns).
    unsafe fn auto_cols(&mut self) {
        if self.vmode != 0 || self.list.is_invalid() {
            return;
        }
        let cw = gcore::client(self.list).right;
        if cw <= 0 {
            return;
        }
        let n = if self.t.smode { 5 } else { 4 };
        let mut wd: Vec<i32> = (0..n).map(|i| self.s(self.cols[i])).collect();
        if !self.cols_user {
            let rest: i32 = wd[1..].iter().sum();
            let mut name = cw - rest - self.s(14);
            if name < self.s(170) {
                // Narrow window: Type gives way first, then the name column keeps a usable minimum.
                let lack = self.s(170) - name;
                let give = lack.min(wd[2] - self.s(70)).max(0);
                wd[2] -= give;
                name += give;
            }
            wd[0] = name.max(self.s(140));
        }
        for (i, &cx) in wd.iter().enumerate() {
            if sm(self.list, LVM_GETCOLUMNWIDTH, i, 0) as i32 != cx {
                sm(self.list, LVM_SETCOLUMNWIDTH, i, cx as isize);
            }
        }
    }

    /// The user dragged a column divider: remember the widths.
    unsafe fn cols_changed(&mut self) {
        if self.vmode != 0 {
            return;
        }
        let n = sm(self.header, HDM_GETITEMCOUNT, 0, 0) as usize;
        for i in 0..n.min(5) {
            let cx = sm(self.list, LVM_GETCOLUMNWIDTH, i, 0) as i32;
            if cx > 0 {
                self.cols[i] = (cx * 96 / self.dpi.max(1)).max(20);
            }
        }
        self.cols_user = true;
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

    /// Paths of the selection (the selected tile on This PC).
    unsafe fn sel_paths(&self) -> Vec<String> {
        if is_pc(&self.t.path) {
            return self.tiles.get(self.home_sel.max(0) as usize).filter(|_| self.home_sel >= 0).map(|t| vec![t.path.clone()]).unwrap_or_default();
        }
        self.selected().into_iter().filter(|&vi| vi < self.t.view.len()).map(|vi| self.vpath(vi)).collect()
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
        self.t.view.iter().position(|&ei| {
            let n = self.name_w(ei as usize);
            n.len() == key.len() && starts_ci(n, &key)
        })
    }

    unsafe fn select_all(&self) {
        let on = LVITEMW { stateMask: ST_SEL, state: ST_SEL, ..Default::default() };
        sm(self.list, LVM_SETITEMSTATE, usize::MAX, &on as *const _ as isize);
    }

    unsafe fn invert_sel(&self) {
        let sel: HashSet<usize> = self.selected().into_iter().collect();
        self.select_all();
        let off = LVITEMW { stateMask: ST_SEL, ..Default::default() };
        for vi in sel {
            sm(self.list, LVM_SETITEMSTATE, vi, &off as *const _ as isize);
        }
    }

    // ---------- status ----------

    /// Recompute the status bar texts (item count | selection | free space) and what depends on the selection.
    unsafe fn update_status(&mut self) {
        self.status_pending = false;
        let pc = is_pc(&self.t.path);
        let mut left;
        let mut sel = String::new();
        let mut nsel = 0usize;
        if !pc && self.t.err != 0 && self.t.shown == self.t.path {
            let why = match self.t.err {
                5 => tr("Access is denied").to_string(),
                21 => tr("The device is not ready").to_string(),
                3 | 53 | 67 => tr("The path was not found").to_string(),
                e => tr1("error {}", &e.to_string()),
            };
            left = tr1("Cannot read this folder: {}", &why);
        } else if !pc && self.t.loading && self.t.shown != self.t.path {
            left = tr("Loading...").to_string();
        } else {
            let count = if pc { self.tiles.len() } else { self.t.view.len() };
            left = if count == 1 { tr("1 item").to_string() } else { tr1("{} items", &commas(count as u64)) };
            if self.t.searching {
                left = tr1("Searching... {} found", &commas(count as u64));
            }
            nsel = if pc { (self.home_sel >= 0) as usize } else { sm(self.list, LVM_GETSELECTEDCOUNT, 0, 0) as usize };
            if nsel > 0 {
                sel = if nsel == 1 { tr("1 item selected").to_string() } else { tr1("{} items selected", &commas(nsel as u64)) };
                if !pc {
                    let (mut bytes, mut files) = (0u64, 0);
                    for vi in self.selected() {
                        if let Some(e) = self.t.view.get(vi).and_then(|&ei| self.t.entries.get(ei as usize)) {
                            if !e.is_dir() {
                                bytes += e.size;
                                files += 1;
                            }
                        }
                    }
                    if files > 0 {
                        sel.push_str("   ");
                        sel.push_str(&fmt_bytes(bytes));
                    }
                }
            }
        }
        let free = match self.t.space {
            Some((_, free)) if !pc => tr1("{} free", &fmt_bytes(free)),
            _ => String::new(),
        };
        let st = [left, sel, free];
        if st != self.status {
            self.status = st;
            let _ = InvalidateRect(Some(self.hwnd), Some(&self.lay.status), false);
        }
        if (nsel > 0) != (self.nsel > 0) || (nsel == 1) != (self.nsel == 1) {
            let _ = InvalidateRect(Some(self.hwnd), Some(&self.lay.cmd), false);
        }
        self.nsel = nsel;
        self.update_preview();
        if self.pick && !pc {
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

    unsafe fn get_text(&self, h: HWND) -> String {
        let mut buf = vec![0u16; 4096];
        let n = GetWindowTextW(h, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n])
    }

    unsafe fn set_title(&mut self) {
        let text = if !self.pick {
            format!("{} - {}", self.t.title, tr("Files"))
        } else if !self.title.is_empty() {
            self.title.clone()
        } else if self.save {
            tr("Save As").to_string()
        } else {
            tr("Open").to_string()
        };
        self.set_text(self.hwnd, &text);
    }

    /// Navigate to a folder (or to the parent of a file, selecting it). Returns false if it does not exist.
    unsafe fn go(&mut self, raw: &str, record: bool) -> bool {
        let typed_pc = !self.pc_name.is_empty() && eq_ci(raw.trim(), &self.pc_name);
        let mut p = if is_pc(raw) || typed_pc { PC.to_string() } else { resolve(raw) };
        if p.is_empty() {
            return false;
        }
        let mut sel = None;
        if !is_pc(&p) {
            match attrs(&p) {
                None => {
                    self.msg(&tr1("Cannot open '{}'.\nThe location does not exist or is not accessible.", &p), tr("Files"), MB_OK | MB_ICONWARNING);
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
        }
        self.addr_end_edit();
        self.search_end(false);
        if record && (self.t.hist.is_empty() || !eq_ci(&p, &self.t.path)) {
            if !self.t.hist.is_empty() {
                self.t.hist.truncate(self.t.hpos + 1);
            }
            self.t.hist.push(p.clone());
            self.t.hpos = self.t.hist.len() - 1;
        }
        let changed = !eq_ci(&p, &self.t.path);
        self.t.path = p;
        if sel.is_some() {
            self.t.pending_sel = sel;
        }
        if changed && !self.t.query.is_empty() {
            self.t.filter_text.clear();
            self.t.query.clear();
            self.set_text(self.search, "");
        }
        let (title, icon) = self.place(&self.t.path.clone());
        self.t.title = title;
        self.t.icon = icon;
        self.t.space = self.space_of(&self.t.path.clone());
        self.set_crumbs();
        self.set_cue();
        self.set_title();
        stop_watch(self.watch);
        self.watch = 0;
        if is_pc(&self.t.path) {
            self.gen = self.gen.wrapping_add(1);
            GEN.store(self.gen, Ordering::Relaxed);
            self.t.loading = false;
            self.t.err = 0;
            self.t.entries = Vec::new();
            self.t.names = Vec::new();
            self.t.view = Vec::new();
            self.t.shown = PC.to_string();
            self.t.disp.clear();
            sm(self.list, LVM_SETITEMCOUNT, 0, 0);
            self.thumbs_clear();
            self.home_sel = -1;
            self.home_build();
            self.show_view();
            self.update_status();
        } else {
            self.show_view();
            self.reload();
            self.watch = spawn_watch(self.hwnd, &self.t.path, self.gen);
        }
        self.tree_sync();
        let _ = InvalidateRect(Some(self.hwnd), None, false);
        true
    }

    /// Free space is shown only where asking for it cannot block (local drives).
    fn space_of(&self, path: &str) -> Option<(u64, u64)> {
        let d = self.drives.iter().find(|d| is_under(path, &d.root))?;
        if drive_is_quick(&d.root, d.kind) {
            disk_space(&d.root)
        } else {
            None
        }
    }

    /// Show the list or the This PC tiles, whichever the current location needs.
    unsafe fn show_view(&mut self) {
        let pc = is_pc(&self.t.path);
        let had_focus = GetFocus() == self.list || GetFocus() == self.home;
        let _ = ShowWindow(self.home, if pc { SW_SHOWNA } else { SW_HIDE });
        let _ = ShowWindow(self.list, if pc { SW_HIDE } else { SW_SHOWNA });
        if had_focus {
            let _ = SetFocus(Some(self.view_hwnd()));
        }
    }

    unsafe fn reload(&mut self) {
        if is_pc(&self.t.path) {
            self.places_refresh();
            return;
        }
        if self.t.smode {
            self.search_start();
            return;
        }
        self.gen = self.gen.wrapping_add(1);
        GEN.store(self.gen, Ordering::Relaxed);
        self.t.loading = true;
        self.refresh_pending = false;
        let _ = KillTimer(Some(self.hwnd), T_REFRESH);
        spawn_list(self.hwnd, self.t.path.clone(), self.gen);
        SetTimer(Some(self.hwnd), T_LOADING, 250, None);
        if self.t.shown != self.t.path {
            self.update_status();
        }
    }

    unsafe fn hist_go(&mut self, i: usize) {
        if i < self.t.hist.len() && i != self.t.hpos {
            let from = self.t.path.clone();
            let back = i < self.t.hpos;
            let old = self.t.hpos;
            self.t.hpos = i;
            let p = self.t.hist[i].clone();
            if back && !is_pc(&from) {
                self.t.pending_sel = Some(leaf(&from).to_string());
            }
            if !self.go(&p, false) {
                self.t.hpos = old;
            }
        }
    }

    unsafe fn back(&mut self) {
        if self.t.hpos > 0 {
            self.hist_go(self.t.hpos - 1);
        }
    }

    unsafe fn forward(&mut self) {
        self.hist_go(self.t.hpos + 1);
    }

    unsafe fn up(&mut self) {
        if self.t.smode {
            // Leave the search results, back to the folder itself.
            self.set_text(self.search, "");
            return;
        }
        if let Some(p) = parent(&self.t.path) {
            self.t.pending_sel = Some(leaf(&self.t.path).to_string());
            self.go(&p, true);
        }
    }

    /// A finished enumeration arrived from the worker thread.
    unsafe fn on_listing(&mut self, l: Box<Listing>) {
        if l.gen != self.gen || self.t.smode || is_pc(&self.t.path) {
            return;
        }
        let l = *l;
        let same = l.path == self.t.shown;
        let mut keep: HashSet<Vec<u16>> = HashSet::new();
        let mut focus: Option<Vec<u16>> = None;
        if same && self.t.pending_sel.is_none() {
            let sel = self.selected();
            if sel.len() <= 20000 {
                for vi in sel {
                    if let Some(&ei) = self.t.view.get(vi) {
                        keep.insert(self.name_w(ei as usize).to_vec());
                    }
                }
            }
            let f = sm(self.list, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize);
            if f >= 0 {
                if let Some(&ei) = self.t.view.get(f as usize) {
                    focus = Some(self.name_w(ei as usize).to_vec());
                }
            }
        }
        if !same {
            self.thumbs_clear();
            if self.icon_map.len() > 3000 {
                // A folder full of programs fills the private image list: start over now and then.
                let _ = ImageList_Remove(self.il_row, -1);
                self.icon_map.clear();
            }
        }
        self.t.disp.clear();
        self.t.entries = l.entries;
        self.t.names = l.names;
        self.t.err = l.err;
        self.t.shown = l.path;
        self.t.loading = false;
        self.build_view();
        let off = LVITEMW { stateMask: ST_SELFOC, ..Default::default() };
        sm(self.list, LVM_SETITEMSTATE, usize::MAX, &off as *const _ as isize);
        self.apply_view(same);
        if let Some(name) = self.t.pending_sel.take() {
            if let Some(vi) = self.find_name(&name) {
                self.select(vi, true);
                sm(self.list, LVM_ENSUREVISIBLE, vi, 0);
                if self.t.pending_rename {
                    let _ = SetFocus(Some(self.list));
                    sm(self.list, LVM_EDITLABELW, vi, 0);
                }
            }
            self.t.pending_rename = false;
        } else if !keep.is_empty() || focus.is_some() {
            let mut hits = Vec::new();
            let mut fvi = None;
            for (vi, &ei) in self.t.view.iter().enumerate() {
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
        } else if !same && !self.t.view.is_empty() {
            sm(self.list, LVM_ENSUREVISIBLE, 0, 0);
            let on = LVITEMW { stateMask: ST_FOC, state: ST_FOC, ..Default::default() };
            sm(self.list, LVM_SETITEMSTATE, 0, &on as *const _ as isize);
        }
        self.t.space = self.space_of(&self.t.path.clone());
        self.update_status();
        self.tree_reconcile();
    }

    /// The text of the search box changed: filter the current folder as you type.
    unsafe fn on_filter(&mut self) {
        let text = self.get_text(self.search);
        if text == self.t.query {
            return;
        }
        self.t.query = text.clone();
        let _ = InvalidateRect(Some(self.hwnd), Some(&self.lay.nav), false);
        if is_pc(&self.t.path) {
            self.home_sel = -1;
            self.home_build();
            self.update_status();
            return;
        }
        let f: Vec<u16> = text.trim().encode_utf16().map(lower).collect();
        if self.t.smode {
            // Editing the text leaves the search results: back to the folder, filtered by the new text.
            self.t.filter_text = f;
            self.search_end(true);
            return;
        }
        if f == self.t.filter_text {
            return;
        }
        self.t.filter_text = f;
        self.clear_sel();
        self.build_view();
        self.apply_view(false);
    }

    // ---------- recursive search ----------

    /// Enter in the search box: search the whole subtree on a worker thread, results stream in.
    unsafe fn search_start(&mut self) {
        let text = self.get_text(self.search).trim().to_string();
        if text.is_empty() || is_pc(&self.t.path) {
            return;
        }
        self.t.query = self.get_text(self.search);
        stop_watch(self.watch);
        self.watch = 0;
        self.gen = self.gen.wrapping_add(1);
        GEN.store(self.gen, Ordering::Relaxed);
        self.sgen = self.sgen.wrapping_add(1);
        SGEN.store(self.sgen, Ordering::Relaxed);
        self.thumbs_clear();
        self.t.smode = true;
        self.t.searching = true;
        self.t.disp.clear();
        self.t.loading = false;
        self.t.err = 0;
        self.t.filter_text.clear();
        self.t.entries = Vec::new();
        self.t.names = Vec::new();
        self.t.view = Vec::new();
        self.t.sdirs = Vec::new();
        self.t.sdir = Vec::new();
        self.t.shown = self.t.path.clone();
        self.clear_sel();
        sm(self.list, LVM_SETITEMCOUNT, 0, 0);
        self.ensure_cols();
        self.set_crumbs();
        let q: Vec<u16> = text.encode_utf16().map(lower).collect();
        spawn_search(self.hwnd, self.t.path.clone(), q, self.show_hidden, self.sgen);
        self.busy_start();
        self.update_status();
        let _ = InvalidateRect(Some(self.hwnd), None, false);
        let _ = InvalidateRect(Some(self.list), None, false);
    }

    /// A batch of search results arrived.
    unsafe fn on_found(&mut self, f: Box<Found>) {
        if f.gen != self.sgen || !self.t.smode {
            return;
        }
        let f = *f;
        let base = self.t.sdirs.len() as u32;
        self.t.sdirs.extend(f.dirs);
        for it in &f.items {
            let Some(n) = f.names.get(it.name as usize..it.name as usize + it.len as usize + 1) else { continue };
            let off = self.t.names.len() as u32;
            self.t.names.extend_from_slice(n);
            let ei = self.t.entries.len() as u32;
            self.t.entries.push(Entry { size: it.size, mtime: it.mtime, name: off, attr: it.attr, icon: -1, len: it.len, ext: u16::MAX });
            self.t.sdir.push(base + it.dir);
            let name = &n[..it.len as usize];
            if self.pats.is_empty() || it.attr & A_DIR != 0 || self.pats.iter().any(|p| wild(p, name)) {
                self.t.view.push(ei);
            }
        }
        if f.done {
            self.t.searching = false;
            // Sort once at the end; while streaming, results stay in the order they were found.
            let keep = self.selected().into_iter().filter_map(|vi| self.t.view.get(vi).copied()).collect::<HashSet<u32>>();
            self.build_view();
            if !keep.is_empty() && keep.len() < 5000 {
                self.clear_sel();
                for (vi, ei) in self.t.view.iter().enumerate() {
                    if keep.contains(ei) {
                        self.select(vi, false);
                    }
                }
            }
            let _ = InvalidateRect(Some(self.list), None, false);
        }
        // LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL: only the new rows are painted.
        sm(self.list, LVM_SETITEMCOUNT, self.t.view.len(), 3);
        if self.t.view.is_empty() {
            let _ = InvalidateRect(Some(self.list), None, false);
        }
        self.update_status();
    }

    /// Leave search-results mode. `reload` = show the folder again.
    unsafe fn search_end(&mut self, reload: bool) {
        if !self.t.smode {
            return;
        }
        self.sgen = self.sgen.wrapping_add(1);
        SGEN.store(self.sgen, Ordering::Relaxed);
        self.t.smode = false;
        self.t.searching = false;
        self.t.disp.clear();
        self.t.sdirs = Vec::new();
        self.t.sdir = Vec::new();
        self.t.entries = Vec::new();
        self.t.names = Vec::new();
        self.t.view = Vec::new();
        self.t.shown.clear();
        self.clear_sel();
        sm(self.list, LVM_SETITEMCOUNT, 0, 0);
        self.ensure_cols();
        self.set_crumbs();
        if reload {
            self.reload();
            self.watch = spawn_watch(self.hwnd, &self.t.path, self.gen);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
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

    /// Run the sibling `gopen.exe <mode> "<path>"` (--open / --edit / --with). False when it is not installed.
    unsafe fn gopen(&self, mode: &str, path: &str) -> bool {
        let g = gcore::sibling("gopen.exe");
        let dir = parent(path).unwrap_or_default();
        attrs(&g).is_some_and(|a| a & A_DIR == 0) && gcore::shell_exec("open", &g, &format!("{mode} \"{path}\""), &dir)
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
        let dir = parent(path).unwrap_or_else(|| self.t.shown.clone());
        // The Gopher resolver decides (user's choice, Gopher default, Windows); below is the fallback without it.
        if self.gopen("--open", path) {
            return;
        }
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
                let e = self.t.entries.get(*self.t.view.get(vi)? as usize)?;
                Some((self.vpath(vi), e.is_dir()))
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
            .filter(|&vi| self.t.view.get(vi).and_then(|&ei| self.t.entries.get(ei as usize)).is_some_and(|e| !e.is_dir()))
            .take(max)
            .map(|vi| self.vpath(vi))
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

    /// File-type dropdown: one entry for the whole `--filter`, one per pattern, and "All files".
    fn pick_filters(&mut self, filter: &str) {
        let pats: Vec<&str> = filter.split(';').map(str::trim).filter(|p| !p.is_empty()).collect();
        let all = pats.iter().any(|p| p.chars().all(|c| c == '*' || c == '.'));
        let label = |p: &str| match p.strip_prefix("*.") {
            Some(ext) if !ext.is_empty() && !ext.contains(['*', '?']) => format!("{} ({p})", ext.to_uppercase()),
            _ => p.to_string(),
        };
        self.filters.clear();
        if !pats.is_empty() && !all {
            if pats.len() > 1 {
                let joined = pats.join(";");
                self.filters.push((format!("{} ({joined})", tr("Supported files")), joined));
            }
            for p in &pats {
                self.filters.push((label(p), p.to_string()));
            }
        }
        self.filters.push((format!("{} (*.*)", tr("All files")), String::new()));
        self.filter_i = 0;
        self.pick_apply_filter();
    }

    fn pick_apply_filter(&mut self) {
        let f = self.filters.get(self.filter_i).map(|f| f.1.clone()).unwrap_or_default();
        self.pats = f.split(';').map(|p| p.trim().encode_utf16().map(lower).collect::<Vec<u16>>()).filter(|p| !p.is_empty()).collect();
        // Default extension for Save: the first plain "*.ext" pattern of the first filter.
        if self.def_ext.is_empty() {
            let star = b'*' as u16;
            if let Some(first) = self.pats.first() {
                let ext = String::from_utf16_lossy(first.get(1..).unwrap_or(&[]));
                if first.first() == Some(&star) && ext.starts_with('.') && ext.len() > 1 && !ext.contains(['*', '?']) && !ext[1..].contains('.') {
                    self.def_ext = ext;
                }
            }
        }
    }

    /// OK button / Enter / double-click in picker mode.
    unsafe fn pick_accept(&mut self) {
        let text = self.get_text(self.name).trim().to_string();
        let pc = is_pc(&self.t.path);
        if !self.save && !pc {
            let files = self.sel_files(usize::MAX);
            if !files.is_empty() && (text.is_empty() || text == self.auto_name) {
                self.pick_finish(&files);
                return;
            }
        }
        if text.is_empty() {
            // Nothing typed: OK on a selected folder opens it.
            let sel = self.sel_paths();
            if sel.len() == 1 && attrs(&sel[0]).is_some_and(|a| a & A_DIR != 0) {
                self.go(&sel[0], true);
            }
            return;
        }
        let t = text.trim_matches('"');
        let abs = t.starts_with("\\\\") || t.starts_with('%') || t.as_bytes().get(1) == Some(&b':');
        if pc && !abs {
            return;
        }
        let mut p = if abs { resolve(t) } else { resolve(&join(&self.t.path, t)) };
        let title = if self.save { tr("Save As") } else { tr("Open") };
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
                    self.msg(&tr1("The folder for '{}' does not exist.", &p), title, MB_OK | MB_ICONWARNING);
                    return;
                }
                if !leaf(&p).contains('.') && !self.def_ext.is_empty() {
                    p.push_str(&self.def_ext);
                }
            }
            None => {
                self.msg(&tr1("'{}'\nFile not found.", &p), title, MB_OK | MB_ICONWARNING);
                return;
            }
        }
        if self.save && attrs(&p).is_some() {
            let q = tr1("'{}' already exists.\nDo you want to replace it?", leaf(&p));
            if self.msg(&q, title, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) != IDYES {
                return;
            }
        }
        self.pick_finish(&[p]);
    }

    unsafe fn delete(&mut self, permanent: bool) {
        if is_pc(&self.t.path) {
            return;
        }
        let p = self.sel_paths();
        if p.is_empty() {
            return;
        }
        // The shell shows its own confirmation for permanent deletes (and per user setting for the bin).
        let flags = if permanent { 0 } else { OPF_ALLOWUNDO | OPF_WANTNUKEWARNING };
        file_op(self.hwnd, OP_DELETE, &p, None, flags);
        if self.t.smode {
            self.forget(&p);
        } else {
            self.reload();
        }
    }

    /// Search results: drop the rows of paths that no longer exist (after a delete / move).
    unsafe fn forget(&mut self, paths: &[String]) {
        let gone: HashSet<String> = paths.iter().filter(|p| attrs(p).is_none()).map(|p| p.to_lowercase()).collect();
        if gone.is_empty() {
            return;
        }
        let keep: Vec<u32> = self.t.view.iter().copied().filter(|&ei| !gone.contains(&self.path_of(ei as usize).to_lowercase())).collect();
        self.t.view = keep;
        self.clear_sel();
        self.apply_view(true);
    }

    unsafe fn copy(&mut self, cut: bool) {
        let p = self.sel_paths();
        if (cut && is_pc(&self.t.path)) || p.is_empty() {
            return;
        }
        clip_set(self.hwnd, &p, cut);
    }

    unsafe fn paste(&mut self) {
        if !self.can_write() {
            return;
        }
        let Some((src, mv)) = clip_get(self.hwnd) else { return };
        if src.is_empty() {
            return;
        }
        let dest = self.t.path.clone();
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
            self.t.pending_sel = Some(leaf(&src[0]).to_string());
        }
        self.reload();
    }

    /// Create "New folder" / "New Text Document.txt" with a unique name and start renaming it.
    unsafe fn new_item(&mut self, dir: bool) {
        if !self.can_write() {
            return;
        }
        let (base, ext) = if dir { (tr("New folder"), "") } else { (tr("New Text Document"), ".txt") };
        let mut name = format!("{base}{ext}");
        let mut n = 1;
        while attrs(&join(&self.t.path, &name)).is_some() {
            n += 1;
            name = format!("{base} ({n}){ext}");
            if n > 999 {
                return;
            }
        }
        let full = join(&self.t.path, &name);
        let ok = if dir {
            let wp = wpath(&full);
            CreateDirectoryW(pcw(&wp), None).is_ok()
        } else {
            std::fs::OpenOptions::new().write(true).create_new(true).open(&full).is_ok()
        };
        if !ok {
            self.msg(tr("Cannot create a new item here."), tr("Files"), MB_OK | MB_ICONWARNING);
            return;
        }
        if !self.t.query.is_empty() {
            self.t.filter_text.clear();
            self.t.query.clear();
            self.set_text(self.search, "");
        }
        self.t.pending_sel = Some(name);
        self.t.pending_rename = true;
        self.reload();
    }

    unsafe fn rename(&mut self) {
        if is_pc(&self.t.path) {
            return;
        }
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
            if is_pc(&self.t.path) {
                return;
            }
            p.push(self.t.path.clone());
        }
        if p.len() == 1 {
            shell::properties(self.hwnd, &p[0]);
        } else {
            shell::invoke_verb(self.hwnd, &p, "properties");
        }
    }

    unsafe fn terminal(&mut self) {
        if is_pc(&self.t.path) {
            return;
        }
        let d = self.t.path.clone();
        let _ = gcore::shell_exec("open", "wt.exe", &format!("-d \"{}\"", d.trim_end_matches('\\')), &d)
            || gcore::shell_exec("open", "powershell.exe", "-NoLogo", &d)
            || gcore::shell_exec("open", "cmd.exe", "", &d);
    }

    unsafe fn copy_path(&mut self) {
        let mut p = self.sel_paths();
        if p.is_empty() && !is_pc(&self.t.path) {
            p.push(self.t.path.clone());
        }
        if !p.is_empty() {
            let text = p.iter().map(|s| format!("\"{s}\"")).collect::<Vec<_>>().join("\r\n");
            clip_set_text(self.hwnd, &text);
        }
    }

    /// Another gfiles window on `path`.
    unsafe fn new_window(&self, path: &str) {
        if let Ok(exe) = std::env::current_exe() {
            let arg = if is_pc(path) { String::new() } else { format!("\"{path}\"") };
            gcore::shell_exec("open", &exe.to_string_lossy(), &arg, "");
        }
    }

    unsafe fn refresh(&mut self) {
        self.places_refresh();
        if !is_pc(&self.t.path) {
            self.reload();
        }
    }

    unsafe fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        if is_pc(&self.t.path) {
            return;
        }
        if self.t.smode {
            self.search_start();
            return;
        }
        self.clear_sel();
        self.build_view();
        self.apply_view(false);
        self.tree_reconcile();
    }

    unsafe fn focus_edit(&self, h: HWND) {
        let _ = SetFocus(Some(h));
        sm(h, EM_SETSEL, 0, -1);
    }

    // ---------- menus ----------

    /// Context menu of the empty area of the list.
    unsafe fn bg_menu(&mut self, x: i32, y: i32) {
        let m = chrome::Menu::new();
        let pc = is_pc(&self.t.path);
        let v = m.sub(tr("View"));
        self.view_items(&v);
        let so = m.sub(tr("Sort by"));
        self.sort_items(&so);
        m.item(M_REFRESH, &format!("{}\tF5", tr("Refresh")), false, false);
        m.sep();
        m.item(M_PASTE, &format!("{}\tCtrl+V", tr("Paste")), false, !clip_has() || !self.can_write());
        m.sep();
        let nw = m.sub(tr("New"));
        nw.item(M_NEWFOLDER, &format!("{}\tCtrl+Shift+N", tr("Folder")), false, !self.can_write());
        nw.item(M_NEWTEXT, tr("Text Document"), false, !self.can_write());
        m.sep();
        m.item(M_SELALL, &format!("{}\tCtrl+A", tr("Select all")), false, pc);
        m.item(M_TERMINAL, tr("Open in Terminal"), false, pc);
        m.sep();
        m.item(M_PROPS, &format!("{}\tAlt+Enter", tr("Properties")), false, pc);
        let cmd = m.show(self.hwnd, x, y, false);
        self.menu_cmd(cmd);
    }

    unsafe fn view_items(&self, v: &chrome::Menu) {
        let names = ["Extra large icons", "Large icons", "Medium icons", "Small icons", "List", "Details"];
        for (i, name) in names.into_iter().enumerate() {
            v.radio(M_VIEW + i, &format!("{}\tCtrl+Shift+{}", tr(name), i + 1), self.vmode == 5 - i);
        }
        v.sep();
        v.item(M_PREVIEW, &format!("{}\tAlt+P", tr("Preview pane")), self.pv_on, false);
        v.item(M_HIDDEN, &format!("{}\tCtrl+H", tr("Show hidden items")), self.show_hidden, false);
    }

    unsafe fn sort_items(&self, so: &chrome::Menu) {
        for (i, name) in ["Name", "Date modified", "Type", "Size"].into_iter().enumerate() {
            so.radio(M_SORT + i, tr(name), self.t.sort_col == i as i32);
        }
        so.sep();
        so.radio(M_SORT + 4, tr("Ascending"), !self.t.sort_desc);
        so.radio(M_SORT + 5, tr("Descending"), self.t.sort_desc);
    }

    /// Run a command id of our own menus.
    unsafe fn menu_cmd(&mut self, cmd: usize) {
        match cmd {
            M_NEWFOLDER => self.new_item(true),
            M_NEWTEXT => self.new_item(false),
            M_PASTE => self.paste(),
            M_REFRESH => self.refresh(),
            M_SELALL => self.select_all(),
            M_SELNONE => self.clear_sel(),
            M_SELINV => self.invert_sel(),
            M_HIDDEN => self.toggle_hidden(),
            M_TERMINAL => self.terminal(),
            M_COPYPATH => self.copy_path(),
            M_NEWTAB => self.tab_new(PC, true),
            M_NEWWIN => self.new_window(&self.t.path.clone()),
            c if (M_VIEW..M_VIEW + 6).contains(&c) => self.set_view(5 - (c - M_VIEW)),
            M_PREVIEW => self.toggle_preview(),
            c if (M_SORT..M_SORT + 4).contains(&c) => self.set_sort((c - M_SORT) as i32, self.t.sort_desc),
            c if c == M_SORT + 4 || c == M_SORT + 5 => self.set_sort(self.t.sort_col, c == M_SORT + 5),
            M_PROPS => self.properties(),
            _ => {}
        }
    }

    /// Shell context menu for `paths` plus our own entries (new tab, pin, file location).
    unsafe fn item_menu(&mut self, paths: &[String], x: i32, y: i32, from_tree: bool) {
        let Some(first) = paths.first() else { return };
        let one_dir = paths.len() == 1 && attrs(first).is_some_and(|a| a & A_DIR != 0);
        let mut extras: Vec<(u32, String)> = Vec::new();
        if one_dir && !self.pick {
            extras.push((M_X_NEWTAB, tr("Open in new tab").to_string()));
        }
        if one_dir {
            if self.is_pinned(first) {
                extras.push((M_X_UNPIN, tr("Unpin from Quick access").to_string()));
            } else {
                extras.push((M_X_PIN, tr("Pin to Quick access").to_string()));
            }
        }
        if self.t.smode && !from_tree && paths.len() == 1 {
            extras.push((M_X_LOCATION, tr("Open file location").to_string()));
        }
        let one_file = paths.len() == 1 && attrs(first).is_some_and(|a| a & A_DIR == 0);
        if one_file && !self.pick && attrs(&gcore::sibling("gopen.exe")).is_some() {
            extras.push((M_X_OPENWITH, tr("Open with...").to_string()));
            let low = first.to_lowercase();
            if EDIT_EXTS.iter().any(|e| low.ends_with(e)) {
                extras.push((M_X_EDIT, tr("Edit").to_string()));
            }
        }
        let dir = parent(first).filter(|p| !is_pc(p)).unwrap_or_default();
        // With our entries present, the shell's own "Open with" / "Edit" go and "Open" comes back to us.
        let has = |x: u32| extras.iter().any(|(id, _)| *id == x);
        let replaced: &[&str] = match (has(M_X_OPENWITH), has(M_X_EDIT)) {
            (true, true) => &["open", "openas", "edit"],
            (true, false) => &["open", "openas"],
            _ => &[],
        };
        match shell::popup(self.hwnd, paths, x, y, &dir, &extras, replaced) {
            shell::MENU_OPEN => self.open_file(first),
            M_X_OPENWITH => {
                self.gopen("--with", first);
            }
            M_X_EDIT => {
                self.gopen("--edit", first);
            }
            shell::MENU_RENAME if !from_tree => self.rename(),
            shell::MENU_DONE => self.schedule_refresh(),
            M_X_NEWTAB => self.tab_new(first, false),
            M_X_PIN => self.pin(first),
            M_X_UNPIN => self.unpin(first),
            M_X_LOCATION => {
                self.go(first, true);
            }
            _ => {}
        }
    }

    unsafe fn context_menu(&mut self, lp: LPARAM) {
        let (mut x, mut y) = (lo(lp.0), hi(lp.0));
        let sel = self.selected();
        let on_item;
        if lp.0 == -1 {
            // Keyboard (Shift+F10 / Apps key): anchor at the first selected item.
            let mut pt = POINT { x: self.s(24), y: self.s(40) };
            if let Some(&vi) = sel.first() {
                let mut r = RECT { left: 2, ..Default::default() }; // LVIR_LABEL
                if sm(self.list, LVM_GETITEMRECT, vi, &mut r as *mut _ as isize) != 0 {
                    pt = POINT { x: r.left + self.s(16), y: r.bottom };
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
            self.item_menu(&paths, x, y, false);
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

    /// Files cut to the clipboard (by us or anyone) are shown dimmed.
    unsafe fn clip_changed(&mut self) {
        let mut cut = HashSet::new();
        if let Some((paths, true)) = clip_get(self.hwnd) {
            cut = paths.iter().map(|p| p.to_lowercase()).collect();
        }
        if cut != self.cut {
            self.cut = cut;
            let _ = InvalidateRect(Some(self.list), None, false);
        }
        let _ = InvalidateRect(Some(self.hwnd), Some(&self.lay.cmd), false);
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
        let vi = it.iItem;
        let Some(&ei) = self.t.view.get(vi as usize) else { return };
        let ei = ei as usize;
        let Some(e) = self.t.entries.get(ei) else { return };
        let (off, attr, size, mtime, dir) = (e.name as usize, e.attr, e.size, e.mtime, e.is_dir());
        if it.mask.0 & LVIF_TEXT.0 != 0 {
            match it.iSubItem {
                0 => {
                    let special = dir && attr & (A_RO | A_SYSTEM) != 0 && attr & A_REPARSE == 0 && !self.dir_of(ei).starts_with("\\\\");
                    if special {
                        self.disp_name(ei);
                    }
                    if let Some(d) = self.t.disp.get(&(ei as u32)).filter(|_| special) {
                        it.pszText = PWSTR(d.as_ptr() as *mut u16);
                    } else if off < self.t.names.len() {
                        // Names are NUL-terminated in the pool and outlive the request.
                        it.pszText = PWSTR(self.t.names.as_ptr().add(off) as *mut u16);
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
                4 => {
                    let s: Vec<u16> = self.dir_of(ei).encode_utf16().collect();
                    Self::put(it, &s);
                }
                _ => Self::put(it, &[]),
            }
        }
        if it.mask.0 & LVIF_IMAGE.0 != 0 {
            // In thumbnail modes the picture is painted by draw_item_thumb; the image list is empty.
            it.iImage = if self.thumb_px > 0 {
                -1
            } else {
                let sys = self.icon_of(ei);
                self.list_icon(sys)
            };
        }
        if it.mask.0 & LVIF_STATE.0 != 0 {
            // Hidden items and items cut to the clipboard are drawn ghosted.
            if attr & A_HIDDEN != 0 || (!self.cut.is_empty() && self.cut.contains(&self.path_of(ei).to_lowercase())) {
                it.state = LIST_VIEW_ITEM_STATE_FLAGS(it.state.0 | LVIS_CUT.0);
            }
            if vi == self.drop_vi {
                it.state = LIST_VIEW_ITEM_STATE_FLAGS(it.state.0 | LVIS_DROPHILITED.0);
            }
        }
    }

    /// Text in the middle of an empty list: empty folder, no search hits, loading, error.
    unsafe fn draw_empty(&self, dc: HDC) {
        if !self.t.view.is_empty() {
            return;
        }
        let msg = if self.t.err != 0 && self.t.shown == self.t.path {
            self.status[0].clone()
        } else if self.t.searching {
            tr("Searching...").to_string()
        } else if self.t.loading {
            if self.busy {
                tr("Loading...").to_string()
            } else {
                String::new()
            }
        } else if self.t.smode || !self.t.filter_text.is_empty() {
            tr("No items match your search.").to_string()
        } else {
            tr("This folder is empty.").to_string()
        };
        let rc = gcore::client(self.list);
        let top = if self.vmode == 0 { gcore::client(self.header).bottom } else { 0 };
        let r = rect(self.s(16), top + self.s(18), rc.right - self.s(16), rc.bottom);
        theme::text_in(dc, self.font, &msg, &r, self.pal.dim, DT_CENTER | DT_WORDBREAK);
    }

    unsafe fn on_notify(&mut self, lp: LPARAM) -> LRESULT {
        let hdr = &*(lp.0 as *const NMHDR);
        if hdr.hwndFrom == self.tree {
            return self.tree_notify(hdr.code, lp);
        }
        if hdr.hwndFrom != self.list {
            return LRESULT(0);
        }
        match hdr.code {
            NM_CUSTOMDRAW => {
                let cd = &mut *(lp.0 as *mut NMLVCUSTOMDRAW);
                return match cd.nmcd.dwDrawStage.0 {
                    // CDDS_PREPAINT -> CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT
                    1 => LRESULT(0x30),
                    // CDDS_POSTPAINT
                    2 => {
                        self.draw_empty(cd.nmcd.hdc);
                        LRESULT(0)
                    }
                    // CDDS_ITEMPREPAINT: icon views paint the thumbnail afterwards (CDRF_NOTIFYPOSTPAINT);
                    // details get per-column colors (CDRF_NOTIFYSUBITEMDRAW).
                    0x10001 => LRESULT(if self.thumb_px > 0 { 0x10 } else { 0x20 }),
                    0x10002 => {
                        self.draw_item_thumb(cd.nmcd.hdc, cd.nmcd.dwItemSpec);
                        LRESULT(0)
                    }
                    // CDDS_SUBITEM | CDDS_ITEMPREPAINT: the name in full contrast, the other columns quieter.
                    0x30001 => {
                        cd.clrText = if cd.iSubItem == 0 { self.pal.text } else { self.pal.sub };
                        LRESULT(2) // CDRF_NEWFONT
                    }
                    _ => LRESULT(0),
                };
            }
            LVN_GETDISPINFOW => self.on_dispinfo(&mut *(lp.0 as *mut NMLVDISPINFOW)),
            LVN_ODFINDITEMW => {
                let f = &*(lp.0 as *const NMLVFINDITEMW);
                let n = self.t.view.len();
                if f.lvfi.flags.0 & LVFI_STRING.0 == 0 || f.lvfi.psz.is_null() || n == 0 {
                    return LRESULT(-1);
                }
                let key: Vec<u16> = f.lvfi.psz.as_wide().iter().map(|&c| lower(c)).collect();
                let start = f.iStart.max(0) as usize;
                for k in 0..n {
                    let vi = (start + k) % n;
                    if starts_ci(self.name_w(self.t.view[vi] as usize), &key) {
                        return LRESULT(vi as isize);
                    }
                }
                return LRESULT(-1);
            }
            LVN_COLUMNCLICK => {
                let c = (*(lp.0 as *const NMLISTVIEW)).iSubItem;
                if c < 4 {
                    let desc = c == self.t.sort_col && !self.t.sort_desc;
                    self.set_sort(c, desc);
                }
            }
            LVN_ITEMACTIVATE => self.open_sel(),
            LVN_ITEMCHANGED | LVN_ODSTATECHANGED => {
                if !self.status_pending {
                    self.status_pending = true;
                    let _ = PostMessageW(Some(self.hwnd), WM_STATUS, WPARAM(0), LPARAM(0));
                }
            }
            LVN_BEGINDRAG | LVN_BEGINRDRAG => {
                let paths = self.sel_paths();
                dnd::drag_out(self, paths);
            }
            LVN_BEGINLABELEDITW => {
                let di = &*(lp.0 as *const NMLVDISPINFOW);
                let vi = di.item.iItem as usize;
                let Some(&ei) = self.t.view.get(vi) else { return LRESULT(1) };
                self.editing = true;
                let dir = self.t.entries.get(ei as usize).is_some_and(|e| e.is_dir());
                let n = self.name_w(ei as usize);
                let edit = HWND(sm(self.list, LVM_GETEDITCONTROL, 0, 0) as *mut c_void);
                theme::style(edit, self.dark, "DarkMode_CFD", "");
                if self.t.disp.contains_key(&ei) {
                    // The row shows a localized name; what gets renamed is the real one.
                    let mut real = n.to_vec();
                    real.push(0);
                    let _ = SetWindowTextW(edit, pcw(&real));
                }
                if !dir {
                    // Select the base name, not the extension.
                    if let Some(p) = n.iter().rposition(|&c| c == b'.' as u16).filter(|&p| p > 0) {
                        let _ = PostMessageW(Some(edit), EM_SETSEL, WPARAM(0), LPARAM(p as isize));
                    }
                }
            }
            LVN_ENDLABELEDITW => {
                self.editing = false;
                let di = &*(lp.0 as *const NMLVDISPINFOW);
                if !di.item.pszText.is_null() {
                    let new = from_pw(di.item.pszText.0).trim().to_string();
                    let old = self.vpath(di.item.iItem as usize);
                    if !new.is_empty() && !old.is_empty() && new != leaf(&old) {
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
        let Some((from, new)) = self.rename_job.take() else { return };
        if new.chars().any(|c| "\\/:*?\"<>|".contains(c)) {
            self.msg(tr("A file name can't contain any of these characters:\n\\ / : * ? \" < > |"), tr("Rename"), MB_OK | MB_ICONWARNING);
            return;
        }
        let Some(dir) = parent(&from) else { return };
        let to = join(&dir, &new);
        let ok = file_op(self.hwnd, OP_RENAME, &[from.clone()], Some(&to), OPF_ALLOWUNDO);
        if self.t.smode {
            if ok {
                self.forget(&[from]);
            }
            return;
        }
        if ok {
            self.t.pending_sel = Some(new);
        }
        self.reload();
    }

    // ---------- tabs ----------

    /// Park the list's selection and scroll position in the active tab.
    unsafe fn tab_save(&mut self) {
        let n = self.t.view.len();
        let count = sm(self.list, LVM_GETSELECTEDCOUNT, 0, 0) as usize;
        self.t.sel_all = n > 0 && count == n;
        self.t.sel = if self.t.sel_all { Vec::new() } else { self.selected().into_iter().map(|v| v as u32).collect() };
        self.t.focus = sm(self.list, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize) as i32;
        self.t.top = sm(self.list, LVM_GETTOPINDEX, 0, 0) as i32;
        self.t.scroll = GetScrollPos(self.list, SB_VERT);
    }

    /// Put the active tab's parked state back into the controls.
    unsafe fn tab_restore(&mut self) {
        self.thumbs_clear();
        self.set_text(self.search, &self.t.query.clone());
        self.ensure_cols();
        self.arrows();
        let _ = InvalidateRect(Some(self.header), None, true);
        self.show_view();
        let off = LVITEMW { stateMask: ST_SELFOC, ..Default::default() };
        sm(self.list, LVM_SETITEMSTATE, usize::MAX, &off as *const _ as isize);
        sm(self.list, LVM_SETITEMCOUNT, self.t.view.len(), 0);
        if self.t.sel_all {
            self.select_all();
        } else {
            for &vi in &self.t.sel {
                self.select(vi as usize, false);
            }
        }
        let n = self.t.view.len() as i32;
        if self.t.focus >= 0 && self.t.focus < n {
            let on = LVITEMW { stateMask: ST_FOC, state: ST_FOC, ..Default::default() };
            sm(self.list, LVM_SETITEMSTATE, self.t.focus as usize, &on as *const _ as isize);
        }
        if n > 0 {
            if self.vmode <= 1 {
                let per = sm(self.list, LVM_GETCOUNTPERPAGE, 0, 0) as i32;
                sm(self.list, LVM_ENSUREVISIBLE, (self.t.top + per - 1).clamp(0, n - 1) as usize, 0);
                sm(self.list, LVM_ENSUREVISIBLE, self.t.top.clamp(0, n - 1) as usize, 0);
            } else {
                sm(self.list, LVM_SCROLL, 0, self.t.scroll as isize);
            }
        }
        self.t.sel = Vec::new();
        self.set_crumbs();
        self.set_cue();
        self.set_title();
        self.home_sel = -1;
        self.gen = self.gen.wrapping_add(1);
        GEN.store(self.gen, Ordering::Relaxed);
        if is_pc(&self.t.path) {
            self.home_build();
        } else if !self.t.smode {
            // Shown at once from memory; a quiet re-read picks up what changed meanwhile.
            self.reload();
            self.watch = spawn_watch(self.hwnd, &self.t.path, self.gen);
        }
        self.tree_sync();
        self.update_status();
        let _ = InvalidateRect(Some(self.hwnd), None, false);
        let _ = InvalidateRect(Some(self.list), None, false);
    }

    unsafe fn tab_leave(&mut self) {
        if self.editing {
            sm(self.list, LVM_CANCELEDITLABEL, 0, 0);
        }
        self.addr_end_edit();
        self.tab_save();
        stop_watch(self.watch);
        self.watch = 0;
        if self.t.searching {
            // A search does not keep running behind the user's back; what was found stays.
            self.sgen = self.sgen.wrapping_add(1);
            SGEN.store(self.sgen, Ordering::Relaxed);
            self.t.searching = false;
        }
    }

    unsafe fn tab_switch(&mut self, i: usize) {
        if i == self.cur || i >= self.tabs.len() {
            return;
        }
        self.tab_leave();
        std::mem::swap(&mut self.t, &mut self.tabs[self.cur]);
        self.cur = i;
        std::mem::swap(&mut self.t, &mut self.tabs[i]);
        self.tab_restore();
    }

    /// Open `path` in a new tab. `activate` = switch to it (middle-click opens in the background).
    unsafe fn tab_new(&mut self, path: &str, activate: bool) {
        if self.pick {
            return;
        }
        let (title, icon) = self.place(path);
        let tab = Tab { path: path.to_string(), hist: vec![path.to_string()], title, icon, focus: -1, ..Default::default() };
        self.tabs.insert(self.cur + 1, tab);
        if activate {
            self.tab_leave();
            std::mem::swap(&mut self.t, &mut self.tabs[self.cur]);
            self.cur += 1;
            std::mem::swap(&mut self.t, &mut self.tabs[self.cur]);
            sm(self.list, LVM_SETITEMCOUNT, 0, 0);
            self.set_text(self.search, "");
            self.ensure_cols();
            self.arrows();
            let p = self.t.path.clone();
            self.t.path.clear();
            if !self.go(&p, false) {
                self.go(PC, false);
            }
            let _ = SetFocus(Some(self.view_hwnd()));
        }
        let _ = InvalidateRect(Some(self.hwnd), Some(&self.lay.tabs), false);
    }

    unsafe fn tab_close(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        if self.tabs.len() == 1 {
            let _ = DestroyWindow(self.hwnd);
            return;
        }
        let gone = if i == self.cur { self.t.path.clone() } else { self.tabs[i].path.clone() };
        self.closed.push(gone);
        if self.closed.len() > 20 {
            self.closed.remove(0);
        }
        if i == self.cur {
            self.tab_leave();
            let next = if i + 1 < self.tabs.len() { i + 1 } else { i - 1 };
            std::mem::swap(&mut self.t, &mut self.tabs[next]);
            self.tabs.remove(i);
            self.cur = if next > i { next - 1 } else { next };
            self.tab_restore();
        } else {
            self.tabs.remove(i);
            if i < self.cur {
                self.cur -= 1;
            }
        }
        let _ = InvalidateRect(Some(self.hwnd), Some(&self.lay.tabs), false);
    }

    /// Keyboard shortcuts and a few mouse gestures, handled before TranslateMessage. True = consumed.
    unsafe fn pretranslate(&mut self, m: &MSG) -> bool {
        let in_view = m.hwnd == self.list || m.hwnd == self.home;
        if m.message == WM_MOUSEWHEEL && m.hwnd == self.list && GetKeyState(VK_CONTROL.0 as i32) < 0 {
            // Ctrl+wheel zooms through the view modes.
            let up = hi(m.wParam.0 as isize) > 0;
            let next = if up { (self.vmode + 1).min(5) } else { self.vmode.saturating_sub(1) };
            if next != self.vmode {
                self.set_view(next);
            }
            return true;
        }
        if m.message == WM_MBUTTONDOWN && (in_view || m.hwnd == self.tree) {
            // Middle-click a folder: open it in a background tab.
            let pt = POINT { x: lo(m.lParam.0), y: hi(m.lParam.0) };
            let path = if m.hwnd == self.list {
                let mut ht = LVHITTESTINFO { pt, ..Default::default() };
                let vi = sm(self.list, LVM_HITTEST, 0, &mut ht as *mut _ as isize);
                let dir = vi >= 0 && self.t.view.get(vi as usize).and_then(|&ei| self.t.entries.get(ei as usize)).is_some_and(|e| e.is_dir());
                if dir {
                    self.vpath(vi as usize)
                } else {
                    String::new()
                }
            } else if m.hwnd == self.home {
                self.home_hit(pt.x, pt.y).and_then(|i| self.tiles.get(i)).map(|t| t.path.clone()).unwrap_or_default()
            } else {
                self.tree_path_at(pt)
            };
            if !path.is_empty() {
                self.tab_new(&path, false);
            }
            return true;
        }
        if m.message == WM_XBUTTONDOWN && IsChild(self.hwnd, m.hwnd).as_bool() {
            if (m.wParam.0 >> 16) & 0xffff == 1 {
                self.back();
            } else {
                self.forward();
            }
            return true;
        }
        if matches!(m.message, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_KEYDOWN | WM_MOUSEWHEEL) {
            self.tip_hide();
        }
        if (m.message != WM_KEYDOWN && m.message != WM_SYSKEYDOWN) || self.editing {
            return false;
        }
        let vk = VIRTUAL_KEY(m.wParam.0 as u16);
        if !self.keys_seen && matches!(vk, VK_TAB | VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_SPACE) {
            // First keyboard navigation: show focus rectangles from now on.
            self.keys_seen = true;
            sm(self.hwnd, WM_CHANGEUISTATE, (UIS_CLEAR | UISF_HIDEFOCUS << 16) as usize, 0);
        }
        let down = |k: VIRTUAL_KEY| GetKeyState(k.0 as i32) < 0;
        let (ctrl, shift, alt) = (down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU));
        let (in_addr, in_search, in_tree) = (m.hwnd == self.addr, m.hwnd == self.search, m.hwnd == self.tree);
        let in_name = self.pick && m.hwnd == self.name;
        let ours = in_view || in_addr || in_search || in_name || in_tree || m.hwnd == self.hwnd;
        if !ours {
            return false;
        }
        if in_addr && !alt && !ctrl && self.sugg_key(vk) {
            return true;
        }
        if alt && !ctrl {
            match vk {
                VK_LEFT => self.back(),
                VK_RIGHT => self.forward(),
                VK_UP => self.up(),
                VK_HOME => {
                    self.go(PC, true);
                }
                VK_D => self.addr_begin_edit(),
                VK_P => self.toggle_preview(),
                VK_RETURN if in_view => self.properties(),
                _ => return false,
            }
            return true;
        }
        if ctrl && !alt {
            match vk {
                VK_L => self.addr_begin_edit(),
                VK_F | VK_E => self.focus_edit(self.search),
                VK_T if shift => {
                    // Reopen the tab closed last.
                    if let Some(p) = self.closed.pop() {
                        self.tab_new(&p, true);
                    }
                }
                VK_T => self.tab_new(PC, true),
                VK_W if !self.pick => self.tab_close(self.cur),
                VK_TAB if self.tabs.len() > 1 => {
                    let n = self.tabs.len();
                    self.tab_switch((self.cur + if shift { n - 1 } else { 1 }) % n);
                }
                VK_N if shift => self.new_item(true),
                VK_N if !self.pick => self.new_window(&self.t.path.clone()),
                VK_C if shift => self.copy_path(),
                k if shift && (0x31..=0x38).contains(&k.0) => {
                    // Ctrl+Shift+1..6 like Explorer (7 Tiles / 8 Content do not exist here).
                    let i = (k.0 - 0x31) as usize;
                    if i < 6 {
                        self.set_view(5 - i);
                    }
                }
                k if !shift && (0x31..=0x39).contains(&k.0) && !in_addr && !in_search && !in_name => {
                    self.tab_switch((k.0 - 0x31) as usize);
                }
                VK_H => self.toggle_hidden(),
                VK_R => self.refresh(),
                VK_C if in_view => self.copy(false),
                VK_X if in_view => self.copy(true),
                VK_V if in_view => self.paste(),
                VK_A if m.hwnd == self.list => self.select_all(),
                _ => return false,
            }
            return true;
        }
        if alt || ctrl {
            return false;
        }
        match vk {
            VK_F5 => self.refresh(),
            VK_F4 => self.addr_begin_edit(),
            VK_F3 => self.focus_edit(self.search),
            VK_TAB | VK_F6 => {
                let mut order = vec![self.view_hwnd()];
                if self.pick {
                    order.push(self.name);
                }
                order.extend([self.search, self.tree]);
                let i = order.iter().position(|&h| h == m.hwnd).unwrap_or(0);
                let next = order[(i + if shift { order.len() - 1 } else { 1 }) % order.len()];
                if next == self.search || (self.pick && next == self.name) {
                    self.focus_edit(next);
                } else {
                    let _ = SetFocus(Some(next));
                }
            }
            VK_RETURN if in_addr => {
                let text = self.get_text(self.addr);
                if self.go(&text, true) {
                    let _ = SetFocus(Some(self.view_hwnd()));
                }
            }
            VK_ESCAPE if in_addr => {
                let _ = SetFocus(Some(self.view_hwnd()));
            }
            VK_RETURN if in_search => {
                self.search_start();
                let _ = SetFocus(Some(self.view_hwnd()));
            }
            VK_DOWN if in_search => {
                let _ = SetFocus(Some(self.view_hwnd()));
            }
            VK_ESCAPE if in_search || (in_view && !self.t.query.is_empty()) => {
                self.set_text(self.search, "");
                let _ = SetFocus(Some(self.view_hwnd()));
            }
            VK_RETURN if in_name => self.pick_accept(),
            VK_ESCAPE if self.pick && (in_view || in_name || in_tree) => self.pick_cancel(),
            VK_RETURN if in_tree => {
                self.tree_go_selected();
                let _ = SetFocus(Some(self.view_hwnd()));
            }
            VK_BACK if in_view => self.up(),
            VK_DELETE if m.hwnd == self.list => self.delete(shift),
            VK_F2 if m.hwnd == self.list => self.rename(),
            _ => return false,
        }
        true
    }

    /// Hidden test switches that need the window to be up (posted from main).
    unsafe fn run_test(&mut self, o: &Opts) {
        for p in &o.tabs {
            self.tab_new(&resolve(p), false);
        }
        for p in &o.expand {
            self.tree_expand_path(&resolve(p));
        }
        if !o.find.is_empty() {
            self.set_text(self.search, &o.find);
        }
        if !o.search.is_empty() {
            self.set_text(self.search, &o.search);
            self.search_start();
        }
        if o.edit_addr {
            self.addr_begin_edit();
        }
        if !o.hot.is_empty() {
            self.hot = chrome::zone_by_name(&o.hot);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
        if !o.script.is_empty() {
            self.script = o.script.split(';').rev().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            SetTimer(Some(self.hwnd), T_SCRIPT, 350, None);
        }
    }

    /// One command of a `--do` script. This is how the app is exercised without any mouse or keyboard input.
    unsafe fn script_step(&mut self) {
        let Some(cmd) = self.script.pop() else {
            let _ = KillTimer(Some(self.hwnd), T_SCRIPT);
            return;
        };
        let (name, arg) = match cmd.split_once(':') {
            Some((n, a)) => (n, a.to_string()),
            None => (cmd.as_str(), String::new()),
        };
        let num = arg.parse::<usize>().unwrap_or(0);
        match name {
            "ok" => self.pick_accept(),
            "cancel" => self.pick_cancel(),
            "quit" => {
                let _ = DestroyWindow(self.hwnd);
            }
            "tab" => self.tab_switch(num),
            "close" => self.tab_close(num),
            "newtab" => self.tab_new(PC, true),
            "dup" => self.tab_new(&self.t.path.clone(), true),
            "bgtab" => self.tab_new(&arg, false),
            "up" => self.up(),
            "back" => self.back(),
            "fwd" => self.forward(),
            "refresh" => self.refresh(),
            "go" => {
                self.go(&arg, true);
            }
            "crumb" => {
                let p = self.crumbs.get(num).map(|c| c.path.clone()).unwrap_or_default();
                self.go(&p, true);
            }
            "view" => self.set_view(num),
            "sort" => self.set_sort(num as i32, num as i32 == self.t.sort_col && !self.t.sort_desc),
            "hidden" => self.toggle_hidden(),
            "preview" => self.toggle_preview(),
            "selall" => self.select_all(),
            "invert" => self.invert_sel(),
            "sel" => {
                if let Some(vi) = self.find_name(&arg) {
                    self.select(vi, true);
                    sm(self.list, LVM_ENSUREVISIBLE, vi, 0);
                }
            }
            "open" => self.open_sel(),
            "newfolder" => self.new_item(true),
            "newtext" => self.new_item(false),
            "rename" => self.rename(),
            "renameto" => {
                // Finish an inline rename with a new name, as typing + Enter would.
                let edit = HWND(sm(self.list, LVM_GETEDITCONTROL, 0, 0) as *mut c_void);
                if !edit.is_invalid() {
                    self.set_text(edit, &arg);
                    sm(self.list, LVM_CANCELEDITLABEL, 0, 0);
                    let vi = sm(self.list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
                    if vi >= 0 {
                        self.rename_job = Some((self.vpath(vi as usize), arg.clone()));
                        self.do_rename();
                    }
                }
            }
            "search" => {
                self.set_text(self.search, &arg);
                self.search_start();
            }
            "find" => self.set_text(self.search, &arg),
            "clear" => self.set_text(self.search, ""),
            "addr" => self.addr_begin_edit(),
            "type" => {
                // Type into the address box (autocomplete reacts as it does to real typing).
                self.addr_begin_edit();
                self.set_text(self.addr, &arg);
                let n = arg.encode_utf16().count();
                sm(self.addr, EM_SETSEL, n, n as isize);
            }
            "key" => {
                // A navigation key in the focused control: down, up, tab, esc, enter.
                let vk = match arg.as_str() {
                    "down" => VK_DOWN,
                    "up" => VK_UP,
                    "tab" => VK_TAB,
                    "esc" => VK_ESCAPE,
                    _ => VK_RETURN,
                };
                let m = MSG { hwnd: GetFocus(), message: WM_KEYDOWN, wParam: WPARAM(vk.0 as usize), ..Default::default() };
                if !self.pretranslate(&m) {
                    DispatchMessageW(&m);
                }
            }
            "addrgo" => {
                self.addr_begin_edit();
                self.set_text(self.addr, &arg);
                let text = self.get_text(self.addr);
                self.go(&text, true);
            }
            "pin" => self.pin(&arg),
            "unpin" => self.unpin(&arg),
            "expand" => self.tree_expand_path(&arg),
            "treesel" => {
                // Select a tree node by path as a mouse click would.
                self.tree_click_path(&arg);
            }
            "filter" => {
                self.filter_i = num.min(self.filters.len().saturating_sub(1));
                self.pick_apply_filter();
                self.build_view();
                self.apply_view(false);
            }
            "name" => self.set_text(self.name, &arg),
            "hot" => {
                self.hot = chrome::zone_by_name(&arg);
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
            "size" => {
                // "size:W,H" resizes the window (no activation).
                let v: Vec<i32> = arg.split(',').filter_map(|s| s.parse().ok()).collect();
                if v.len() == 2 {
                    let _ = SetWindowPos(self.hwnd, None, 0, 0, v[0], v[1], SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            "dump" => self.dump(&arg),
            "dnd" => {
                let v: Vec<&str> = arg.split('|').collect();
                if v.len() == 3 {
                    let e = dnd::self_test(self, v[0], v[1], v[2].parse().unwrap_or(0));
                    self.test_note.push_str(&format!("dnd {}->{} effect={e}; ", leaf(v[0]), v[1]));
                }
            }
            _ => {}
        }
    }

    /// Write the visible state to a text file, for assertions in scripted tests.
    unsafe fn dump(&mut self, file: &str) {
        self.update_status();
        let mut s = String::new();
        let sel: Vec<String> = self.selected().into_iter().take(20).map(|vi| self.vpath(vi)).collect();
        s.push_str(&format!("path={}\nshown={}\ntitle={}\n", self.t.path, self.t.shown, self.t.title));
        s.push_str(&format!("items={}\nentries={}\nnsel={}\nsel={}\n", self.t.view.len(), self.t.entries.len(), self.nsel, sel.join("|")));
        s.push_str(&format!("smode={}\nsearching={}\nloading={}\nerr={}\n", self.t.smode, self.t.searching, self.t.loading, self.t.err));
        s.push_str(&format!("status={}|{}|{}\n", self.status[0], self.status[1], self.status[2]));
        s.push_str(&format!("hist={}\nhpos={}\n", self.t.hist.join("|"), self.t.hpos));
        let tabs: Vec<String> = (0..self.tabs.len()).map(|i| if i == self.cur { format!("*{}", self.t.path) } else { self.tabs[i].path.clone() }).collect();
        s.push_str(&format!("tabs={}\ncur={}\n", tabs.join("|"), self.cur));
        s.push_str(&format!("crumbs={}\n", self.crumbs.iter().map(|c| c.label.clone()).collect::<Vec<_>>().join(" > ")));
        s.push_str(&format!("pins={}\n", self.pins.join("|")));
        s.push_str(&format!("tree={}\ntreenodes={}\n", self.tree_selected_path(), self.tnodes.len()));
        s.push_str(&format!("tiles={}\nvmode={}\nhidden={}\npreview={}\n", self.tiles.len(), self.vmode, self.show_hidden, self.pv_on));
        s.push_str(&format!("cols={:?}\nzones={}\nthumbs={}\n", (0..5).map(|i| sm(self.list, LVM_GETCOLUMNWIDTH, i, 0)).collect::<Vec<_>>(), self.zones.len(), self.thumbs.len()));
        s.push_str(&format!("note={}\n", self.test_note));
        let first: Vec<String> = (0..self.t.view.len().min(5)).map(|vi| leaf(&self.vpath(vi)).to_string()).collect();
        s.push_str(&format!("first={}\n", first.join("|")));
        let _ = std::fs::write(file, s);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(a) = gcore::state::<App>(hwnd) else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    if let Some(r) = a.chrome_msg(msg, wp, lp) {
        return r;
    }
    match msg {
        WM_SIZE => {
            a.layout();
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_GETMINMAXINFO => {
            let mm = &mut *(lp.0 as *mut MINMAXINFO);
            mm.ptMinTrackSize = POINT { x: a.s(460), y: a.s(320) };
            LRESULT(0)
        }
        WM_COMMAND => {
            let (id, code) = ((wp.0 & 0xffff) as i32, (wp.0 >> 16) as u32 & 0xffff);
            match id {
                ID_SEARCH if code == EN_CHANGE => a.on_filter(),
                ID_SEARCH | ID_NAME if code == EN_SETFOCUS || code == EN_KILLFOCUS => {
                    let _ = InvalidateRect(Some(hwnd), Some(&a.lay.nav), false);
                    let _ = InvalidateRect(Some(hwnd), Some(&a.lay.pick), false);
                }
                ID_ADDR if code == EN_KILLFOCUS => a.addr_end_edit(),
                ID_ADDR if code == EN_CHANGE => a.sugg_update(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let dc = HDC(wp.0 as *mut c_void);
            SetBkColor(dc, a.pal.field);
            SetTextColor(dc, a.pal.text);
            LRESULT(a.brush_field.0 as isize)
        }
        WM_SETTINGCHANGE => {
            if want_dark() != a.dark {
                a.apply_theme();
            }
            DefWindowProcW(hwnd, msg, wp, lp)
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
            let from = HWND(wp.0 as *mut c_void);
            if from == a.list {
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
        WM_FOUND => {
            if lp.0 != 0 {
                a.on_found(Box::from_raw(lp.0 as *mut Found));
            }
            LRESULT(0)
        }
        WM_TREEKIDS => {
            if lp.0 != 0 {
                a.on_tree_kids(Box::from_raw(lp.0 as *mut tree::TreeKids));
            }
            LRESULT(0)
        }
        WM_TREERESET => {
            a.tree_reset(HTREEITEM(lp.0));
            LRESULT(0)
        }
        WM_DRIVES => {
            if lp.0 != 0 {
                a.on_drives(Box::from_raw(lp.0 as *mut Vec<Drive>));
            }
            LRESULT(0)
        }
        WM_COLS => {
            a.cols_changed();
            LRESULT(0)
        }
        WM_TEST => {
            if lp.0 != 0 {
                let o = Box::from_raw(lp.0 as *mut Opts);
                a.run_test(&o);
            }
            LRESULT(0)
        }
        WM_CHANGED => {
            if wp.0 as u32 == a.gen || a.t.path == a.t.shown {
                a.schedule_refresh();
            }
            LRESULT(0)
        }
        WM_CLIPBOARDUPDATE_ => {
            a.clip_changed();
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
                        a.refresh_pending = false;
                        if !a.t.smode {
                            a.reload();
                        }
                    }
                }
                T_THUMB => {
                    let _ = KillTimer(Some(hwnd), T_THUMB);
                    a.thumb_dirty = false;
                    let _ = InvalidateRect(Some(a.list), None, false);
                }
                T_DRIVES => {
                    let _ = KillTimer(Some(hwnd), T_DRIVES);
                    a.places_refresh();
                }
                T_TREESEL => {
                    let _ = KillTimer(Some(hwnd), T_TREESEL);
                    a.tree_go_selected();
                }
                T_SCRIPT => a.script_step(),
                T_LOADING => {
                    let _ = KillTimer(Some(hwnd), T_LOADING);
                    if a.t.loading {
                        a.busy_start();
                        let _ = InvalidateRect(Some(a.list), None, false);
                    }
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
                a.tip_hide();
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_SETFOCUS => {
            let ok = !a.last_focus.is_invalid() && IsWindow(Some(a.last_focus)).as_bool() && IsWindowVisible(a.last_focus).as_bool();
            let f = if ok { a.last_focus } else { a.view_hwnd() };
            let _ = SetFocus(Some(f));
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            a.dpi = (wp.0 & 0xffff) as i32;
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            a.make_fonts();
            a.layout();
            LRESULT(0)
        }
        WM_DESTROY => {
            a.save_settings();
            stop_watch(a.watch);
            a.watch = 0;
            GEN.fetch_add(1, Ordering::Relaxed);
            SGEN.fetch_add(1, Ordering::Relaxed);
            thumbs::TGEN.fetch_add(1, Ordering::Relaxed);
            thumbs::PGEN.fetch_add(1, Ordering::Relaxed);
            dnd::revoke(hwnd);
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
        let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_LISTVIEW_CLASSES | ICC_BAR_CLASSES | ICC_TREEVIEW_CLASSES };
        let _ = InitCommonControlsEx(&icc);

        let opts = parse_args();
        i18n::init(opts.lang.as_deref());
        init_locale();
        // Immersive (dark-capable) popup menus; a theme override forces them too.
        theme::app_mode(match theme_override() {
            Some(true) => 2,
            Some(false) => 3,
            None => 1,
        });
        gcore::register_class("GopherFiles", wndproc, CS_DBLCLKS);
        gcore::register_class("GopherHome", home::home_proc, CS_DBLCLKS);
        gcore::register_class("GopherSuggest", suggest::sugg_proc, CS_DROPSHADOW);
        let test = std::env::var("GFILES_TEST").is_ok();
        let d = GetDpiForSystem().max(96) as i32;
        let (mut cw, mut ch) = (1100 * d / 96, 700 * d / 96);
        if opts.pick {
            (cw, ch) = (940 * d / 96, 600 * d / 96);
        }
        let mut r = rect(CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT.wrapping_add(cw), CW_USEDEFAULT.wrapping_add(ch));
        let mut maximize = false;
        if !test && !opts.pick {
            // Last window position, if it is still on a screen.
            let win = settings::get_ints("Win");
            if win.len() == 5 && win[2] >= 300 && win[3] >= 200 {
                let probe = rect(win[0], win[1], win[0] + win[2], win[1] + win[3]);
                if !MonitorFromRect(&probe, MONITOR_DEFAULTTONULL).is_invalid() {
                    r = probe;
                    maximize = win[4] == 1;
                }
            }
        }
        let hwnd = gcore::create_window("GopherFiles", tr("Files"), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, WINDOW_EX_STYLE(0), r, None);
        if hwnd.is_invalid() {
            return;
        }
        let app: *mut App = Box::into_raw(Box::new(App { hwnd, test, ..Default::default() }));
        let a = &mut *app;
        a.t.focus = -1;
        if opts.pick {
            a.pick = true;
            a.save = opts.save;
            a.exit_code = 1;
            a.title = opts.title.clone();
            a.pick_filters(&opts.filter);
        }
        gcore::set_state(hwnd, app);
        a.init();
        a.tabs.push(Tab::default());
        if let Some(v) = opts.view {
            a.vmode = v;
        }
        if a.pick {
            a.vmode = a.vmode.min(5);
        }
        a.set_view(a.vmode);
        if opts.preview || (!a.pick && !test && settings::get_u32("Preview") == Some(1)) {
            a.toggle_preview();
        }
        if !opts.select.is_empty() {
            a.t.pending_sel = Some(opts.select.clone());
            a.t.pending_rename = opts.rename;
        }

        let start = if opts.dir.trim().is_empty() { PC.to_string() } else { opts.dir.clone() };
        if !a.go(&start, true) {
            a.go(PC, true);
        }
        if a.pick && !opts.name.is_empty() {
            a.set_text(a.name, &opts.name);
        }
        // SW_SHOWDEFAULT honours the show state requested by whoever launched us.
        // (GFILES_TEST=hide: scripted test runs never put a window on the screen.)
        if std::env::var("GFILES_TEST").as_deref() != Ok("hide") {
            let _ = ShowWindow(hwnd, SW_SHOWDEFAULT);
        }
        if maximize && IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_MAXIMIZE);
        }
        if a.save {
            a.focus_edit(a.name);
        } else {
            let _ = SetFocus(Some(a.view_hwnd()));
        }
        let o = Box::into_raw(Box::new(opts));
        if PostMessageW(Some(hwnd), WM_TEST, WPARAM(0), LPARAM(o as isize)).is_err() {
            drop(Box::from_raw(o));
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
