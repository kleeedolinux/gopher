//! The desktop window: wallpaper (painted by win32k itself, zero bytes held by us) + icons.
use crate::icons::Img;
use crate::ui::*;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{rect, sc, text};

struct Item {
    name: String,
    path: String,
    /// Rendered at the exact size it is shown at.
    icon: Option<Img>,
}

pub struct Dt {
    pub hwnd: HWND,
    items: Vec<Item>,
    sel: Option<usize>,
    f_text: HFONT,
    test: bool,
}

static mut DT: Option<Dt> = None;
fn st() -> Option<&'static mut Dt> {
    unsafe { (*std::ptr::addr_of_mut!(DT)).as_mut() }
}

const CSIDL_DESKTOPDIRECTORY: u32 = 0x10;
const CSIDL_COMMON_DESKTOPDIRECTORY: u32 = 0x19;

fn list_names() -> Vec<(String, String)> {
    let mut v = Vec::new();
    for id in [CSIDL_DESKTOPDIRECTORY, CSIDL_COMMON_DESKTOPDIRECTORY] {
        let dir = gcore::special_folder(id);
        if dir.is_empty() {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Some(fname) = p.file_name().and_then(|x| x.to_str()) else { continue };
            if fname.eq_ignore_ascii_case("desktop.ini") || fname.eq_ignore_ascii_case("thumbs.db") {
                continue;
            }
            let lower = fname.to_ascii_lowercase();
            let shown = if lower.ends_with(".lnk") || lower.ends_with(".url") { p.file_stem().and_then(|x| x.to_str()).unwrap_or(fname) } else { fname };
            v.push((shown.to_string(), p.to_string_lossy().into_owned()));
        }
    }
    v.sort_by_key(|a| a.0.to_lowercase());
    v
}

/// Does opening this desktop item go through gopen (Gopher's file associations)? Only plain
/// documents do: shortcuts, programs, scripts and anything without an extension keep the
/// plain shell "open".
fn is_document(path: &str) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let Some((stem, ext)) = name.rsplit_once('.') else { return false };
    if stem.is_empty() || ext.is_empty() {
        return false;
    }
    let ext = ext.to_ascii_lowercase();
    !matches!(ext.as_str(), "lnk" | "url" | "exe" | "com" | "bat" | "cmd" | "msi" | "scr" | "pif" | "cpl" | "msc" | "appref-ms")
}

/// Open a desktop item: folders (and shortcuts to folders) in gfiles - the plain shell
/// "open" would start explorer.exe -, documents with `gopen.exe --open` when it is installed
/// next to us (it applies the user's Gopher file associations), everything else - shortcuts,
/// programs - with the shell.
fn open_item(path: &str) {
    if let Some(dir) = folder_of(path) {
        return open_files(&dir); // falls back to the shell only when gfiles.exe is missing
    }
    if is_document(path) && run_sibling("gopen.exe", &format!("--open \"{path}\"")) {
        return;
    }
    gcore::open(path);
}

/// The desktop window (null when there is none: test mode).
pub fn hwnd() -> HWND {
    st().map(|s| s.hwnd).unwrap_or_default()
}

/// Reload icons only if the set of desktop files actually changed.
unsafe fn reload(s: &mut Dt, force: bool) {
    let names = list_names();
    if !force && names.len() == s.items.len() && names.iter().zip(&s.items).all(|(a, b)| a.1 == b.path) {
        return;
    }
    let isz = sc(s.hwnd, 32);
    s.items = names.into_iter().map(|(name, path)| Item { icon: unsafe { Img::from_file(&path, isz) }, name, path }).collect();
    s.sel = None;
    let _ = InvalidateRect(Some(s.hwnd), None, true);
}

fn cell(s: &Dt) -> (i32, i32) {
    (sc(s.hwnd, 78), sc(s.hwnd, 90))
}

/// Where the icons are laid out, in client coordinates: the PRIMARY monitor's work area.
/// The window spans the whole virtual screen, whose origin is not the primary monitor's
/// when another monitor sits to the left of or above it.
fn icon_area(s: &Dt) -> RECT {
    let rc = gcore::client(s.hwnd);
    if s.test {
        return rect(0, 0, rc.right, rc.bottom - sc(s.hwnd, 48));
    }
    unsafe {
        let mut wa = RECT::default();
        if SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut wa as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_err() || wa.right <= wa.left {
            wa = rect(0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN) - sc(s.hwnd, 40));
        }
        let mut p = POINT { x: wa.left, y: wa.top };
        let _ = ScreenToClient(s.hwnd, &mut p);
        rect(p.x, p.y, p.x + wa.right - wa.left, p.y + wa.bottom - wa.top)
    }
}

fn item_rect(s: &Dt, area: &RECT, i: usize) -> RECT {
    let (cw, ch) = cell(s);
    let rows = ((area.bottom - area.top - sc(s.hwnd, 8)) / ch).max(1) as usize;
    let (c, r) = ((i / rows) as i32, (i % rows) as i32);
    let (x, y) = (area.left + c * cw, area.top + r * ch + sc(s.hwnd, 4));
    rect(x, y, x + cw, y + ch)
}

fn hit(s: &Dt, x: i32, y: i32) -> Option<usize> {
    let area = icon_area(s);
    (0..s.items.len()).find(|&i| gcore::pt_in(&item_rect(s, &area, i), x, y))
}

unsafe fn paint(s: &mut Dt) {
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(s.hwnd, &mut ps);
    if !PaintDesktop(dc).as_bool() {
        gcore::fill(dc, &ps.rcPaint, gcore::rgb(0, 99, 177));
    }
    let old = SelectObject(dc, s.f_text.into());
    let isz = sc(s.hwnd, 32);
    let area = icon_area(s);
    for (i, it) in s.items.iter().enumerate() {
        let r = item_rect(s, &area, i);
        if s.sel == Some(i) {
            // Translucent-looking selection: a light frame + tint, like Win10.
            let b = CreateSolidBrush(gcore::rgb(120, 170, 220));
            FrameRect(dc, &r, b);
            let _ = DeleteObject(b.into());
        }
        if let Some(img) = &it.icon {
            img.draw_fit(dc, r.left + (r.right - r.left - isz) / 2, r.top + sc(s.hwnd, 6), isz);
        }
        let tr = rect(r.left + 2, r.top + isz + sc(s.hwnd, 10), r.right - 2, r.bottom);
        let fmt = DT_CENTER | DT_WORDBREAK | DT_END_ELLIPSIS | DT_EDITCONTROL;
        text(dc, &it.name, &rect(tr.left + 1, tr.top + 1, tr.right + 1, tr.bottom + 1), gcore::rgb(0, 0, 0), fmt);
        text(dc, &it.name, &tr, FG, fmt);
    }
    SelectObject(dc, old);
    let _ = EndPaint(s.hwnd, &ps);
}

unsafe fn background_menu(s: &mut Dt, x: i32, y: i32) {
    let items = [(1, "Refresh"), (0, "-"), (6, "New folder"), (7, "New text document"), (0, "-"), (2, "Open in Files"), (3, "Open in Terminal"), (0, "-"), (4, "Display settings"), (5, "Personalize")];
    let id = popup(s.hwnd, &items, x, y, TRACK_POPUP_MENU_FLAGS(0));
    match id {
        1 => reload(s, true),
        2 => open_files(&gcore::special_folder(CSIDL_DESKTOPDIRECTORY)),
        3 => open_terminal(),
        4 => {
            gcore::open("ms-settings:display");
        }
        5 => {
            gcore::open("ms-settings:personalization");
        }
        6 | 7 => {
            // Create "New folder" / "New text document.txt", numbered if the name is taken.
            let dir = gcore::special_folder(CSIDL_DESKTOPDIRECTORY);
            for n in 1..100 {
                let suffix = if n == 1 { String::new() } else { format!(" ({n})") };
                let (path, made) = if id == 6 {
                    let p = format!("{dir}\\New folder{suffix}");
                    let ok = !std::path::Path::new(&p).exists() && std::fs::create_dir(&p).is_ok();
                    (p, ok)
                } else {
                    let p = format!("{dir}\\New text document{suffix}.txt");
                    let ok = std::fs::OpenOptions::new().write(true).create_new(true).open(&p).is_ok();
                    (p, ok)
                };
                let _ = path;
                if made {
                    break;
                }
            }
            reload(s, true);
        }
        _ => {}
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(s) = st() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    let (x, y) = (gcore::lo(lp.0), gcore::hi(lp.0));
    match msg {
        WM_PAINT => {
            paint(s);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_WINDOWPOSCHANGING if !s.test => {
            // The desktop always stays underneath every other window.
            let p = &mut *(lp.0 as *mut WINDOWPOS);
            p.hwndInsertAfter = HWND_BOTTOM;
            p.flags &= !SWP_NOZORDER;
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if wp.0 & 0xffff != 0 {
                // Take the keyboard focus (F5, Enter); returning without it left the keys dead.
                let _ = SetFocus(Some(hwnd));
                reload(s, false);
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            let _ = InvalidateRect(Some(hwnd), None, true); // wallpaper may have changed
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            crate::startmenu::hide();
            let h = hit(s, x, y);
            if h != s.sel {
                s.sel = h;
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if let Some(it) = hit(s, x, y).and_then(|i| s.items.get(i)) {
                open_item(&it.path);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let mut p = POINT { x, y };
            let _ = ClientToScreen(hwnd, &mut p);
            match hit(s, x, y) {
                Some(i) => {
                    s.sel = Some(i);
                    let _ = InvalidateRect(Some(hwnd), None, true);
                    let Some(path) = s.items.get(i).map(|it| it.path.clone()) else { return LRESULT(0) };
                    match popup(hwnd, &[(1, "Open"), (2, "Run as administrator"), (3, "Show in Files"), (0, "-"), (4, "Properties")], p.x, p.y, TRACK_POPUP_MENU_FLAGS(0)) {
                        1 => open_item(&path),
                        2 => {
                            gcore::shell_exec("runas", &path, "", "");
                        }
                        3 => open_files(&path),
                        4 => {
                            gcore::shell_exec("properties", &path, "", "");
                        }
                        _ => {}
                    }
                }
                None => background_menu(s, p.x, p.y),
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            match VIRTUAL_KEY(wp.0 as u16) {
                VK_F5 => reload(s, true),
                VK_RETURN => {
                    if let Some(it) = s.sel.and_then(|i| s.items.get(i)) {
                        open_item(&it.path);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => LRESULT(0), // Alt+F4 on the desktop does nothing
        WM_DESTROY if s.test => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Destroy the desktop window (leaving the shell): GetShellWindow() is NULL afterwards.
pub unsafe fn destroy() {
    if let Some(s) = (*std::ptr::addr_of_mut!(DT)).take() {
        let _ = DestroyWindow(s.hwnd);
    }
}

pub fn on_display_change() {
    if let Some(s) = st() {
        if !s.test {
            unsafe {
                let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
                let (cx, cy) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
                let _ = SetWindowPos(s.hwnd, Some(HWND_BOTTOM), x, y, cx, cy, SWP_NOACTIVATE);
                let _ = InvalidateRect(Some(s.hwnd), None, true);
            }
        }
    }
}

/// `test` = a normal resizable window (for trying the desktop while explorer is still running).
pub unsafe fn create(test: bool) -> HWND {
    gcore::register_class("GopherDesktop", wndproc, CS_DBLCLKS);
    let hwnd = if test {
        gcore::create_window("GopherDesktop", "Gopher desktop (test)", WS_OVERLAPPEDWINDOW, WINDOW_EX_STYLE(0), rect(80, 80, 1040, 720), None)
    } else {
        gcore::create_window("GopherDesktop", "Program Manager", WS_POPUP | WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, rect(0, 0, 10, 10), None)
    };
    *std::ptr::addr_of_mut!(DT) = Some(Dt { hwnd, items: Vec::new(), sel: None, f_text: gcore::font(sc(hwnd, 12), 400, gcore::UI_FACE), test });
    if let Some(s) = st() {
        reload(s, true);
    }
    if test {
        let _ = ShowWindow(hwnd, SW_SHOW);
    } else {
        on_display_change();
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    hwnd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_documents_go_through_gopen() {
        assert!(is_document(r"C:\Users\x\Desktop\photo.PNG"));
        assert!(is_document(r"C:\Users\x\Desktop\notes.v2.txt"));
        assert!(!is_document(r"C:\Users\x\Desktop\Game.lnk"));
        assert!(!is_document(r"C:\Users\x\Desktop\site.URL"));
        assert!(!is_document(r"C:\Users\x\Desktop\setup.exe"));
        assert!(!is_document(r"C:\Users\x\Desktop\run.bat"));
        assert!(!is_document(r"C:\Users\x\Desktop\New folder"));
        assert!(!is_document(r"C:\Users\x.y\Desktop\New folder"));
        assert!(!is_document(r"C:\Users\x\Desktop\.hidden"));
        assert!(!is_document(""));
    }
}
