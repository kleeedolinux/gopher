//! Start menu: left rail, alphabetical app list with type-to-search, pinned tiles.
use crate::anim::{Fade, T_FADE};
use crate::icons::Img;
use crate::taskbar;
use crate::ui::*;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::Controls::WM_MOUSELEAVE;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{fill, rect, sc, text, Paint};
use std::time::Instant;

/// A shortcut, or a program folder (non-empty `children`) like in the original Start menu.
struct Item {
    name: String,
    lname: String,
    /// Shortcut path, or the folder's directory.
    path: String,
    /// Rendered at the list's icon size, lazily, only for rows that are actually drawn.
    icon: Option<Img>,
    is_folder: bool,
    children: Vec<Item>,
    open: bool,
}

impl Item {
    fn free_icons(&mut self) {
        self.icon = None;
        self.children.iter_mut().for_each(Item::free_icons);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Row {
    Header(char),
    /// Top-level entry: an app or a folder.
    Top(usize),
    /// Shortcut inside a folder: (folder index, child index).
    Child(usize, usize),
}

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    None,
    Row(usize),
    Tile(usize),
    Rail(usize),
}

struct Tile {
    glyph: &'static str,
    label: &'static str,
}

const TILES: [Tile; 11] = [
    Tile { glyph: "\u{EC50}", label: "Files" },
    Tile { glyph: "\u{EB9F}", label: "Photos" },
    Tile { glyph: "\u{E756}", label: "Terminal" },
    Tile { glyph: "\u{E713}", label: "Settings" },
    Tile { glyph: "\u{E9D9}", label: "Task Manager" },
    Tile { glyph: "\u{E8FC}", label: "Control Panel" },
    Tile { glyph: "\u{E70F}", label: "Notepad" },
    Tile { glyph: "\u{E8EF}", label: "Calculator" },
    Tile { glyph: "\u{E790}", label: "Paint" },
    Tile { glyph: "\u{E924}", label: "Screenshot" },
    Tile { glyph: "\u{E7C4}", label: "Run..." },
];

// Rail buttons, bottom-up.
const RAIL: [(&str, &str); 5] = [("\u{E7E8}", "Power"), ("\u{E713}", "Settings"), ("\u{E91B}", "Pictures"), ("\u{E8A5}", "Documents"), ("\u{E77B}", "Home")];

pub struct Sm {
    hwnd: HWND,
    apps: Vec<Item>,
    rows: Vec<Row>,
    scroll: i32,
    sel: Option<usize>,
    hover: Hit,
    query: String,
    scanned: Option<Instant>,
    f_text: HFONT,
    f_head: HFONT,
    f_glyph: HFONT,
    f_chev: HFONT,
    f_tile: HFONT,
    tracking: bool,
    /// Click-outside watcher, installed only while the menu is open without the foreground.
    mhook: Option<HHOOK>,
    fade: Fade,
}

/// Posted by the click-outside watcher.
const WM_DISMISS: u32 = WM_APP + 2;

static mut SM: Option<Sm> = None;
fn st() -> Option<&'static mut Sm> {
    unsafe { (*std::ptr::addr_of_mut!(SM)).as_mut() }
}

// ---------- app discovery ----------

fn shortcut(p: &std::path::Path) -> Option<Item> {
    let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext != "lnk" && ext != "url" && ext != "appref-ms" {
        return None;
    }
    let name = p.file_stem().and_then(|x| x.to_str())?;
    let lname = name.to_lowercase();
    if lname.contains("uninstall") || lname.contains("desinstalar") {
        return None;
    }
    Some(Item { name: name.to_string(), lname, path: p.to_string_lossy().into_owned(), icon: None, is_folder: false, children: Vec::new(), open: false })
}

/// Shortcuts directly in `dir` become entries; each first-level sub-directory becomes a folder
/// holding every shortcut below it (deeper levels are flattened, as Windows 10 does).
fn scan_dir(dir: &std::path::Path, out: &mut Vec<Item>, top: bool, depth: u32) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if !ft.is_dir() {
            out.extend(shortcut(&p));
            continue;
        }
        if depth >= 6 {
            continue;
        }
        if !top {
            scan_dir(&p, out, false, depth + 1);
            continue;
        }
        let Some(name) = p.file_name().and_then(|x| x.to_str()) else { continue };
        let lname = name.to_lowercase();
        if lname == "startup" || lname == "inicializar" {
            continue; // Windows hides the Startup group too
        }
        let mut kids = Vec::new();
        scan_dir(&p, &mut kids, false, depth + 1);
        if !kids.is_empty() {
            out.push(Item { name: name.to_string(), lname, path: p.to_string_lossy().into_owned(), icon: None, is_folder: true, children: kids, open: false });
        }
    }
}

fn sort_dedup(v: &mut Vec<Item>) {
    v.sort_by(|a, b| a.lname.cmp(&b.lname));
    v.dedup_by(|b, a| a.lname == b.lname && !(a.is_folder && b.is_folder));
}

fn scan(s: &mut Sm) {
    s.apps.iter_mut().for_each(Item::free_icons);
    let mut apps: Vec<Item> = Vec::with_capacity(128);
    // User entries first so they win the de-duplication below.
    for var in ["APPDATA", "ProgramData"] {
        if let Ok(base) = std::env::var(var) {
            scan_dir(&std::path::Path::new(&base).join("Microsoft\\Windows\\Start Menu\\Programs"), &mut apps, true, 0);
        }
    }
    sort_dedup(&mut apps);
    // The same folder can exist for the user and for all users: merge them.
    let mut merged: Vec<Item> = Vec::with_capacity(apps.len());
    for it in apps {
        match merged.last_mut() {
            Some(last) if last.is_folder && it.is_folder && last.lname == it.lname => last.children.extend(it.children),
            _ => merged.push(it),
        }
    }
    for f in merged.iter_mut().filter(|f| f.is_folder) {
        sort_dedup(&mut f.children);
    }
    // A folder with a single shortcut is shown as that shortcut.
    for f in merged.iter_mut() {
        if f.is_folder && f.children.len() == 1 {
            if let Some(only) = f.children.pop() {
                *f = only;
            }
        }
    }
    merged.sort_by(|a, b| a.lname.cmp(&b.lname));
    s.apps = merged;
    s.scanned = Some(Instant::now());
    build_rows(s);
}

fn build_rows(s: &mut Sm) {
    s.rows.clear();
    if s.query.is_empty() {
        let mut last = '\0';
        for (i, a) in s.apps.iter().enumerate() {
            let c = a.name.chars().next().map(|c| if c.is_alphabetic() { c.to_uppercase().next().unwrap_or(c) } else { '#' }).unwrap_or('#');
            if c != last {
                s.rows.push(Row::Header(c));
                last = c;
            }
            s.rows.push(Row::Top(i));
            if a.is_folder && a.open {
                s.rows.extend((0..a.children.len()).map(|k| Row::Child(i, k)));
            }
        }
        s.sel = None;
    } else {
        let q = s.query.to_lowercase();
        // Search every shortcut, inside folders too. Prefix matches first, then substrings.
        let mut all: Vec<(Row, &str)> = Vec::new();
        for (i, a) in s.apps.iter().enumerate() {
            if a.is_folder {
                all.extend(a.children.iter().enumerate().map(|(k, c)| (Row::Child(i, k), c.lname.as_str())));
            } else {
                all.push((Row::Top(i), a.lname.as_str()));
            }
        }
        for pass in 0..2 {
            for (row, lname) in &all {
                let pre = lname.starts_with(&q) || lname.split(' ').any(|wd| wd.starts_with(&q));
                if (pass == 0 && pre) || (pass == 1 && !pre && lname.contains(&q)) {
                    s.rows.push(*row);
                }
            }
        }
        s.sel = if s.rows.is_empty() { None } else { Some(0) };
    }
    s.scroll = 0;
}

fn row_item(s: &mut Sm, row: Row) -> Option<&mut Item> {
    match row {
        Row::Top(i) => s.apps.get_mut(i),
        Row::Child(i, k) => s.apps.get_mut(i).and_then(|f| f.children.get_mut(k)),
        Row::Header(_) => None,
    }
}

// ---------- geometry ----------

struct Geo {
    rail_w: i32,
    list: RECT,
    row_h: i32,
    tiles_x: i32,
    tiles_y: i32,
    tile: i32,
    tile_gap: i32,
    search: RECT,
}

fn geo(s: &Sm) -> Geo {
    let rc = gcore::client(s.hwnd);
    let x = |v| sc(s.hwnd, v);
    let rail_w = x(48);
    let search = rect(rail_w, 0, rail_w + x(280), if s.query.is_empty() { x(8) } else { x(44) });
    Geo {
        rail_w,
        list: rect(rail_w, search.bottom, rail_w + x(280), rc.bottom - x(8)),
        row_h: x(36),
        tiles_x: rail_w + x(280) + x(16),
        tiles_y: x(48),
        tile: x(100),
        tile_gap: x(4),
        search,
    }
}

fn tile_rect(g: &Geo, i: usize) -> RECT {
    let (c, r) = ((i % 3) as i32, (i / 3) as i32);
    let x = g.tiles_x + c * (g.tile + g.tile_gap);
    let y = g.tiles_y + r * (g.tile + g.tile_gap);
    rect(x, y, x + g.tile, y + g.tile)
}

fn rail_rect(s: &Sm, g: &Geo, i: usize) -> RECT {
    let b = gcore::client(s.hwnd).bottom - i as i32 * g.rail_w;
    rect(0, b - g.rail_w, g.rail_w, b)
}

fn hit(s: &Sm, x: i32, y: i32) -> Hit {
    let g = geo(s);
    if x < g.rail_w {
        for i in 0..RAIL.len() {
            if gcore::pt_in(&rail_rect(s, &g, i), x, y) {
                return Hit::Rail(i);
            }
        }
        return Hit::None;
    }
    if gcore::pt_in(&g.list, x, y) {
        let i = (y - g.list.top + s.scroll) / g.row_h;
        if i >= 0 && (i as usize) < s.rows.len() {
            return Hit::Row(i as usize);
        }
        return Hit::None;
    }
    for i in 0..TILES.len() {
        if gcore::pt_in(&tile_rect(&g, i), x, y) {
            return Hit::Tile(i);
        }
    }
    Hit::None
}

fn clamp_scroll(s: &mut Sm) {
    let g = geo(s);
    let max = (s.rows.len() as i32 * g.row_h - (g.list.bottom - g.list.top)).max(0);
    s.scroll = s.scroll.clamp(0, max);
}

fn ensure_visible(s: &mut Sm) {
    let Some(i) = s.sel else { return };
    let g = geo(s);
    let (top, view) = (i as i32 * g.row_h, g.list.bottom - g.list.top);
    if top < s.scroll {
        s.scroll = top - if i > 0 && matches!(s.rows.get(i - 1), Some(Row::Header(_))) { g.row_h } else { 0 };
    } else if top + g.row_h > s.scroll + view {
        s.scroll = top + g.row_h - view;
    }
    clamp_scroll(s);
}

fn move_sel(s: &mut Sm, dir: i32) {
    let n = s.rows.len() as i32;
    let mut i = s.sel.map(|v| v as i32).unwrap_or(if dir > 0 { -1 } else { n });
    loop {
        i += dir;
        if i < 0 || i >= n {
            return;
        }
        if !matches!(s.rows.get(i as usize), Some(Row::Header(_)) | None) {
            s.sel = Some(i as usize);
            ensure_visible(s);
            return;
        }
    }
}

// ---------- actions ----------

fn launch_row(s: &mut Sm, i: usize, admin: bool) {
    let Some(row) = s.rows.get(i).copied() else { return };
    let Some(item) = row_item(s, row) else { return };
    if item.is_folder {
        // Expand / collapse in place, keeping the scroll position.
        item.open = !item.open;
        let (scroll, query_empty) = (s.scroll, s.query.is_empty());
        build_rows(s);
        if query_empty {
            s.scroll = scroll;
            s.sel = Some(i);
            clamp_scroll(s);
        }
        return;
    }
    let path = item.path.clone();
    hide();
    if admin {
        gcore::shell_exec("runas", &path, "", "");
    } else {
        open_path(&path); // a shortcut to a folder opens in Files, not in explorer.exe
    }
}

fn home() -> String {
    std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into())
}

unsafe fn launch_tile(i: usize) {
    hide();
    // By label, so the tiles can be reordered without touching this.
    match TILES.get(i).map(|t| t.label).unwrap_or("") {
        "Files" => open_files(&home()),
        "Photos" => photos(),
        "Terminal" => open_terminal(),
        "Settings" => open_settings("", "ms-settings:"), // gcontrol.exe next to us, else Windows Settings
        "Task Manager" => task_manager(),
        "Control Panel" => {
            gcore::open("control.exe");
        }
        "Notepad" => notepad(),
        "Calculator" => calculator(), // gcalc.exe next to us, else calc.exe
        "Paint" => paint_app(),       // gpaint.exe next to us, else mspaint.exe
        "Screenshot" => {
            run_sibling("gsnap.exe", "region");
        }
        "Run..." => run_dialog(),
        _ => {}
    }
}

unsafe fn rail_click(s: &mut Sm, i: usize) {
    match i {
        0 => {
            let g = geo(s);
            let r = rail_rect(s, &g, 0);
            let mut p = POINT { x: r.right, y: r.bottom };
            let _ = ClientToScreen(s.hwnd, &mut p);
            let items = [(1, "Lock"), (2, "Sign out"), (0, "-"), (3, "Sleep"), (4, "Restart"), (5, "Shut down"), (0, "-"), (6, "Exit Gopher shell")];
            let id = popup(s.hwnd, &items, p.x, p.y, TPM_BOTTOMALIGN);
            if id != 0 {
                hide();
            }
            match id {
                1..=5 => power_action(id),
                6 => crate::exit_shell(true),
                _ => {}
            }
        }
        1 => {
            hide();
            open_settings("", "ms-settings:");
        }
        2 => {
            hide();
            open_files(&format!("{}\\Pictures", home()));
        }
        3 => {
            hide();
            open_files(&format!("{}\\Documents", home()));
        }
        _ => {
            hide();
            open_files(&home());
        }
    }
}

// ---------- painting ----------

unsafe fn paint(s: &mut Sm) {
    let p = Paint::begin(s.hwnd);
    let dc = p.dc;
    let g = geo(s);
    let hw = s.hwnd;
    let x = |v| sc(hw, v);
    fill(dc, &p.rc, BG);
    let accent = gcore::accent();

    // App list (clipped to its area).
    let old = SelectObject(dc, s.f_text.into());
    let saved = SaveDC(dc);
    IntersectClipRect(dc, g.list.left, g.list.top, g.list.right, g.list.bottom);
    let first = (s.scroll / g.row_h).max(0) as usize;
    let isz = x(24);
    for i in first..s.rows.len() {
        let top = g.list.top + i as i32 * g.row_h - s.scroll;
        if top >= g.list.bottom {
            break;
        }
        let r = rect(g.list.left, top, g.list.right, top + g.row_h);
        let Some(row) = s.rows.get(i).copied() else { break };
        match row {
            Row::Header(c) => {
                SelectObject(dc, s.f_head.into());
                text(dc, &c.to_string(), &rect(r.left + x(16), r.top, r.right, r.bottom), FG_DIM, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                SelectObject(dc, s.f_text.into());
            }
            row => {
                if s.sel == Some(i) {
                    fill(dc, &r, BG_ACTIVE);
                } else if s.hover == Hit::Row(i) {
                    fill(dc, &r, BG_HOVER);
                }
                // Shortcuts inside an expanded folder are indented, like the original.
                let indent = if matches!(row, Row::Child(..)) && s.query.is_empty() { x(28) } else { 0 };
                let Some(item) = row_item(s, row) else { continue };
                if item.icon.as_ref().map(|i| i.size) != Some(isz) {
                    item.icon = Img::from_file(&item.path, isz); // exact size: painted 1:1
                }
                if let Some(img) = &item.icon {
                    img.draw(dc, r.left + x(12) + indent, r.top + (g.row_h - isz) / 2);
                }
                let (name, folder, open) = (item.name.clone(), item.is_folder, item.open);
                let right = r.right - if folder { x(36) } else { x(8) };
                text(dc, &name, &rect(r.left + x(48) + indent, r.top, right, r.bottom), FG, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                if folder {
                    SelectObject(dc, s.f_chev.into());
                    text(dc, if open { "\u{E70E}" } else { "\u{E70D}" }, &rect(r.right - x(36), r.top, r.right - x(8), r.bottom), FG_DIM, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                    SelectObject(dc, s.f_text.into());
                }
            }
        }
    }
    let _ = RestoreDC(dc, saved);

    if !s.query.is_empty() {
        fill(dc, &rect(g.search.left + x(8), x(8), g.search.right - x(8), x(38)), gcore::rgb(255, 255, 255));
        text(dc, &s.query, &rect(g.search.left + x(16), x(8), g.search.right - x(12), x(38)), gcore::rgb(0, 0, 0), DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        if s.rows.is_empty() {
            text(dc, "No apps found. Enter runs it as a command.", &rect(g.list.left + x(16), g.list.top + x(8), g.list.right, g.list.top + x(40)), FG_DIM, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
        }
    }

    // Tiles.
    text(dc, "Gopher", &rect(g.tiles_x, x(12), p.rc.right, x(44)), FG, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    for (i, t) in TILES.iter().enumerate() {
        let r = tile_rect(&g, i);
        fill(dc, &r, if s.hover == Hit::Tile(i) { gcore::blend(accent, FG, 50) } else { accent });
        SelectObject(dc, s.f_tile.into());
        text(dc, t.glyph, &rect(r.left, r.top, r.right, r.bottom - x(14)), FG, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        SelectObject(dc, s.f_text.into());
        text(dc, t.label, &rect(r.left + x(8), r.bottom - x(26), r.right - x(4), r.bottom - x(4)), FG, DT_LEFT | DT_BOTTOM | DT_SINGLELINE | DT_END_ELLIPSIS);
    }

    // Rail.
    SelectObject(dc, s.f_glyph.into());
    for (i, (glyph, _)) in RAIL.iter().enumerate() {
        let r = rail_rect(s, &g, i);
        if s.hover == Hit::Rail(i) {
            fill(dc, &r, BG_HOVER);
        }
        text(dc, glyph, &r, FG, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
    text(dc, "\u{E700}", &rect(0, 0, g.rail_w, g.rail_w), FG, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    SelectObject(dc, old);
}

// ---------- window proc ----------

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(s) = st() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    let (x, y) = (gcore::lo(lp.0), gcore::hi(lp.0));
    let redraw = || {
        let _ = InvalidateRect(Some(hwnd), None, false);
    };
    match msg {
        WM_PAINT => {
            paint(s);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER if wp.0 == T_FADE => {
            if s.fade.tick().1 {
                after_hide(s);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if wp.0 & 0xffff == 0 {
                hide();
            }
            LRESULT(0)
        }
        WM_DISMISS => {
            // A click outside while we never got the foreground. Ignore it while one of our
            // own popup menus is up (its items lie outside the window).
            let mut gi = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
            let in_menu = GetGUIThreadInfo(0, &mut gi).is_ok() && gi.flags.0 & (GUI_INMENUMODE.0 | GUI_POPUPMENUMODE.0) != 0;
            if !in_menu {
                hide();
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !s.tracking {
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut tme);
                s.tracking = true;
            }
            let h = hit(s, x, y);
            if h != s.hover {
                s.hover = h;
                redraw();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            s.tracking = false;
            s.hover = Hit::None;
            redraw();
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = (wp.0 >> 16) as i16 as i32;
            s.scroll -= delta * geo(s).row_h * 3 / 120;
            clamp_scroll(s);
            redraw();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            match hit(s, x, y) {
                Hit::Row(i) => launch_row(s, i, false),
                Hit::Tile(i) => launch_tile(i),
                Hit::Rail(i) => rail_click(s, i),
                Hit::None => {}
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Hit::Row(i) = hit(s, x, y) {
                let Some(row) = s.rows.get(i).copied() else { return LRESULT(0) };
                if let Some((path, folder)) = row_item(s, row).map(|it| (it.path.clone(), it.is_folder)) {
                    s.sel = Some(i);
                    redraw();
                    let mut p = POINT { x, y };
                    let _ = ClientToScreen(hwnd, &mut p);
                    if folder {
                        match popup(hwnd, &[(1, "Expand / collapse"), (3, "Open folder location")], p.x, p.y, TRACK_POPUP_MENU_FLAGS(0)) {
                            1 => launch_row(s, i, false),
                            3 => {
                                hide();
                                open_files(&path);
                            }
                            _ => {}
                        }
                    } else {
                        match popup(hwnd, &[(1, "Open"), (2, "Run as administrator"), (0, "-"), (5, "Pin to taskbar"), (3, "Open file location"), (4, "Properties")], p.x, p.y, TRACK_POPUP_MENU_FLAGS(0)) {
                            1 => launch_row(s, i, false),
                            2 => launch_row(s, i, true),
                            5 => taskbar::pin_path(&path),
                            3 => {
                                hide();
                                open_files(&path);
                            }
                            4 => {
                                hide();
                                gcore::shell_exec("properties", &path, "", "");
                            }
                            _ => {}
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            match VIRTUAL_KEY(wp.0 as u16) {
                VK_ESCAPE => {
                    if s.query.is_empty() {
                        hide();
                    } else {
                        s.query.clear();
                        build_rows(s);
                    }
                }
                VK_DOWN => move_sel(s, 1),
                VK_UP => move_sel(s, -1),
                VK_NEXT => (0..8).for_each(|_| move_sel(s, 1)),
                VK_PRIOR => (0..8).for_each(|_| move_sel(s, -1)),
                VK_RETURN => {
                    let admin = GetKeyState(VK_CONTROL.0 as i32) < 0 && GetKeyState(VK_SHIFT.0 as i32) < 0;
                    match s.sel {
                        Some(i) => launch_row(s, i, admin),
                        None if !s.query.is_empty() => {
                            // Nothing matched: treat the text as a command / path / URL.
                            let q = s.query.clone();
                            hide();
                            open_path(&q); // a typed folder opens in Files
                        }
                        None => {}
                    }
                }
                _ => {}
            }
            redraw();
            LRESULT(0)
        }
        WM_CHAR => {
            let c = char::from_u32(wp.0 as u32).unwrap_or('\0');
            if c == '\u{8}' {
                s.query.pop();
                build_rows(s);
            } else if !c.is_control() {
                s.query.push(c);
                build_rows(s);
            }
            redraw();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub fn is_open() -> bool {
    st().map(|s| unsafe { IsWindowVisible(s.hwnd).as_bool() } && !s.fade.closing()).unwrap_or(false)
}

/// The menu is hidden now: an idle shell holds no icons for it (they reload lazily).
fn after_hide(s: &mut Sm) {
    s.apps.iter_mut().for_each(Item::free_icons);
    want_trim();
}

pub fn hide() {
    if let Some(s) = st() {
        unsafe {
            if let Some(h) = s.mhook.take() {
                let _ = UnhookWindowsHookEx(h);
            }
            if IsWindowVisible(s.hwnd).as_bool() && !s.fade.closing() {
                if s.fade.hide() {
                    after_hide(s); // no animation: hidden at once
                }
                taskbar::refresh_bar();
            }
        }
    }
}

/// Fallback dismissal: a low-level mouse hook that only exists while the menu is open
/// without being the foreground window. A button press outside the menu and the bar closes it.
unsafe extern "system" fn outside_click(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 && matches!(wp.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN) {
        if let (Some(s), Some(m)) = (st(), (lp.0 as *const MSLLHOOKSTRUCT).as_ref()) {
            let inside = |h: HWND| {
                let mut r = RECT::default();
                unsafe { GetWindowRect(h, &mut r).is_ok() && gcore::pt_in(&r, m.pt.x, m.pt.y) }
            };
            if !inside(s.hwnd) && !inside(taskbar::bar_hwnd()) {
                let _ = PostMessageW(Some(s.hwnd), WM_DISMISS, WPARAM(0), LPARAM(0));
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

pub unsafe fn toggle() {
    let Some(s) = st() else { return };
    if IsWindowVisible(s.hwnd).as_bool() && !s.fade.closing() {
        hide();
        return;
    }
    // Rescan lazily: first open, then at most once a minute.
    if s.scanned.map(|t| t.elapsed().as_secs() > 60).unwrap_or(true) {
        scan(s);
    }
    s.query.clear();
    build_rows(s);
    s.hover = Hit::None;
    let tb = taskbar::bar_hwnd();
    let mut tr = RECT::default();
    let _ = GetWindowRect(tb, &mut tr);
    let wd = sc(tb, 48 + 280 + 16 + 3 * 104 + 12);
    let ht = sc(tb, 620).min(tr.top - sc(tb, 40));
    s.fade.show(tr.left, tr.top - ht, wd, ht); // slides up while fading in
    let _ = InvalidateRect(Some(s.hwnd), None, false);
    if force_foreground(s.hwnd) {
        let _ = SetFocus(Some(s.hwnd));
    } else if s.mhook.is_none() {
        // Opened by the Win key while another application keeps the foreground: without
        // activation there is no deactivation to close us, so watch for a click elsewhere.
        s.mhook = SetWindowsHookExW(WH_MOUSE_LL, Some(outside_click), Some(gcore::hinst()), 0).ok();
    }
    taskbar::refresh_bar();
}

pub unsafe fn create() {
    gcore::register_class("GopherStart", wndproc, CS_DROPSHADOW);
    let hwnd = gcore::create_window("GopherStart", "Start", WS_POPUP, WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED, rect(0, 0, 10, 10), None);
    *std::ptr::addr_of_mut!(SM) = Some(Sm {
        hwnd,
        apps: Vec::new(),
        rows: Vec::new(),
        scroll: 0,
        sel: None,
        hover: Hit::None,
        query: String::new(),
        scanned: None,
        f_text: gcore::font(sc(hwnd, 15), 400, gcore::UI_FACE),
        f_head: gcore::font(sc(hwnd, 15), 600, gcore::UI_FACE),
        f_glyph: gcore::font(sc(hwnd, 16), 400, gcore::ICON_FACE),
        f_chev: gcore::font(sc(hwnd, 10), 400, gcore::ICON_FACE),
        f_tile: gcore::font(sc(hwnd, 32), 400, gcore::ICON_FACE),
        tracking: false,
        mhook: None,
        fade: Fade::new(hwnd),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_are_unique_and_include_the_gopher_apps() {
        let labels: Vec<&str> = TILES.iter().map(|t| t.label).collect();
        for l in ["Files", "Task Manager", "Notepad", "Calculator", "Paint", "Run..."] {
            assert_eq!(labels.iter().filter(|x| **x == l).count(), 1, "{l}");
        }
        let mut sorted = labels.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), labels.len());
    }
}
