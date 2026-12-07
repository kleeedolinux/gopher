//! gcore: tiny shared Win32 helpers for the Gopher shell suite.
//! Everything is plain GDI + user32; no runtime, no allocations in hot paths.
#![allow(clippy::missing_safety_doc)]

pub use windows;

use std::ffi::c_void;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

// ---------- strings ----------

/// UTF-8 -> null-terminated UTF-16.
pub fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// UTF-16 buffer (stops at first NUL) -> String.
pub fn from_w(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// NUL-terminated UTF-16 pointer -> String.
pub unsafe fn from_pw(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
}

pub fn pcw(v: &[u16]) -> PCWSTR {
    PCWSTR(v.as_ptr())
}

// ---------- colors ----------

pub const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

/// Windows accent (colorization) color, falling back to Win10 default blue.
pub fn accent() -> COLORREF {
    let mut c = 0u32;
    let mut opaque = windows::core::BOOL(0);
    unsafe {
        if DwmGetColorizationColor(&mut c, &mut opaque).is_ok() && c != 0 {
            return rgb((c >> 16) as u8, (c >> 8) as u8, c as u8);
        }
    }
    rgb(0, 120, 215)
}

/// Linear blend of two colors, t in 0..=255 (0 = a, 255 = b).
pub fn blend(a: COLORREF, b: COLORREF, t: u32) -> COLORREF {
    let ch = |s: u32| {
        let (x, y) = ((a.0 >> s) & 255, (b.0 >> s) & 255);
        ((x * (255 - t) + y * t) / 255) << s
    };
    COLORREF(ch(0) | ch(8) | ch(16))
}

// ---------- geometry / dpi ----------

pub fn hinst() -> HINSTANCE {
    unsafe { GetModuleHandleW(None).map(|h| HINSTANCE(h.0)).unwrap_or_default() }
}

pub fn dpi(hwnd: HWND) -> i32 {
    let d = unsafe { GetDpiForWindow(hwnd) } as i32;
    if d == 0 {
        96
    } else {
        d
    }
}

/// Scale a 96-dpi pixel value for the window's monitor.
pub fn sc(hwnd: HWND, v: i32) -> i32 {
    v * dpi(hwnd) / 96
}

pub const fn rect(l: i32, t: i32, r: i32, b: i32) -> RECT {
    RECT { left: l, top: t, right: r, bottom: b }
}

pub fn pt_in(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

pub fn client(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
    }
    r
}

pub fn lo(l: isize) -> i32 {
    (l & 0xffff) as i16 as i32
}
pub fn hi(l: isize) -> i32 {
    ((l >> 16) & 0xffff) as i16 as i32
}

// ---------- fonts ----------

/// Create a font of `px` pixel height. Caller owns it (DeleteObject) or keeps it for process life.
pub fn font(px: i32, weight: i32, face: &str) -> HFONT {
    let mut lf = LOGFONTW { lfHeight: -px, lfWeight: weight, lfQuality: CLEARTYPE_QUALITY, ..Default::default() };
    for (i, c) in face.encode_utf16().take(31).enumerate() {
        lf.lfFaceName[i] = c;
    }
    unsafe { CreateFontIndirectW(&lf) }
}

pub const UI_FACE: &str = "Segoe UI";
/// Windows 10 icon font (glyph code points in the U+E700.. range).
pub const ICON_FACE: &str = "Segoe MDL2 Assets";

// ---------- drawing ----------

pub unsafe fn fill(dc: HDC, r: &RECT, c: COLORREF) {
    SetBkColor(dc, c);
    let _ = ExtTextOutW(dc, 0, 0, ETO_OPAQUE, Some(r), PCWSTR::null(), 0, None);
}

/// Draw text with the currently selected font. `fmt` is DT_* flags.
pub unsafe fn text(dc: HDC, s: &str, r: &RECT, c: COLORREF, fmt: DRAW_TEXT_FORMAT) {
    if s.is_empty() {
        return; // DrawTextW faults on an empty buffer
    }
    let mut buf: Vec<u16> = s.encode_utf16().collect();
    let mut rc = *r;
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, c);
    DrawTextW(dc, &mut buf, &mut rc, fmt | DT_NOPREFIX);
}

/// Double-buffered WM_PAINT scope: draw into `dc`, flushed to the window on drop.
pub struct Paint {
    hwnd: HWND,
    ps: PAINTSTRUCT,
    real: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    pub dc: HDC,
    pub rc: RECT,
}

impl Paint {
    pub unsafe fn begin(hwnd: HWND) -> Paint {
        let mut ps = PAINTSTRUCT::default();
        let real = BeginPaint(hwnd, &mut ps);
        let rc = client(hwnd);
        let dc = CreateCompatibleDC(Some(real));
        let bmp = CreateCompatibleBitmap(real, rc.right.max(1), rc.bottom.max(1));
        let old = SelectObject(dc, bmp.into());
        Paint { hwnd, ps, real, bmp, old, dc, rc }
    }
}

impl Drop for Paint {
    fn drop(&mut self) {
        unsafe {
            let _ = BitBlt(self.real, 0, 0, self.rc.right, self.rc.bottom, Some(self.dc), 0, 0, SRCCOPY);
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
            let _ = EndPaint(self.hwnd, &self.ps);
        }
    }
}

// ---------- window boilerplate ----------

pub type WndProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

/// Register a window class (arrow cursor, no background brush => no flicker).
pub fn register_class(name: &str, proc_: WndProc, style: WNDCLASS_STYLES) {
    let n = w(name);
    unsafe {
        // The app icon is resource id 1 of the exe (see build_common.rs). Absent -> null handle,
        // which simply leaves the class without an icon.
        let icon = |cx: SYSTEM_METRICS_INDEX, cy: SYSTEM_METRICS_INDEX| {
            LoadImageW(
                Some(hinst()),
                PCWSTR(1 as *const u16),
                IMAGE_ICON,
                GetSystemMetrics(cx),
                GetSystemMetrics(cy),
                LR_SHARED,
            )
            .map(|h| HICON(h.0))
            .unwrap_or_default()
        };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style,
            lpfnWndProc: Some(proc_),
            hInstance: hinst(),
            hIcon: icon(SM_CXICON, SM_CYICON),
            hIconSm: icon(SM_CXSMICON, SM_CYSMICON),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: pcw(&n),
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
}

pub fn create_window(
    class: &str,
    title: &str,
    style: WINDOW_STYLE,
    ex: WINDOW_EX_STYLE,
    r: RECT,
    parent: Option<HWND>,
) -> HWND {
    let (c, t) = (w(class), w(title));
    unsafe {
        CreateWindowExW(
            ex,
            pcw(&c),
            pcw(&t),
            style,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            parent,
            None,
            Some(hinst()),
            None,
        )
        .unwrap_or_default()
    }
}

/// Standard message loop; returns when WM_QUIT arrives.
pub fn run_loop() {
    unsafe {
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}

// ---------- shell helpers ----------

/// ShellExecute `open` (or another verb). Returns true on success.
pub fn shell_exec(verb: &str, file: &str, args: &str, dir: &str) -> bool {
    let (v, f, a, d) = (w(verb), w(file), w(args), w(dir));
    unsafe {
        let r = ShellExecuteW(
            None,
            pcw(&v),
            pcw(&f),
            if args.is_empty() { PCWSTR::null() } else { pcw(&a) },
            if dir.is_empty() { PCWSTR::null() } else { pcw(&d) },
            SW_SHOWNORMAL,
        );
        r.0 as isize > 32
    }
}

pub fn open(file: &str) -> bool {
    shell_exec("open", file, "", "")
}

/// Path of a sibling executable shipped next to the current one (e.g. "gfiles.exe").
pub fn sibling(exe: &str) -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(exe)))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| exe.to_string())
}

/// Shell icon for a path. `small` = 16px class icon, else 32px. Caller must DestroyIcon.
pub fn icon_for(path: &str, small: bool) -> HICON {
    let p = w(path);
    let mut fi = SHFILEINFOW::default();
    let flags = SHGFI_ICON | if small { SHGFI_SMALLICON } else { SHGFI_LARGEICON };
    unsafe {
        SHGetFileInfoW(pcw(&p), Default::default(), Some(&mut fi), std::mem::size_of::<SHFILEINFOW>() as u32, flags);
    }
    fi.hIcon
}

/// Known folder path by CSIDL (e.g. CSIDL_DESKTOP).
pub fn special_folder(csidl: u32) -> String {
    let mut buf = [0u16; 260];
    unsafe {
        let _ = SHGetFolderPathW(None, csidl as i32, None, 0, &mut buf);
    }
    from_w(&buf)
}

pub fn msg_box(owner: Option<HWND>, text: &str, title: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let (t, c) = (w(text), w(title));
    unsafe { MessageBoxW(owner, pcw(&t), pcw(&c), style) }
}

/// Per-window state pointer stored in GWLP_USERDATA.
pub unsafe fn set_state<T>(hwnd: HWND, s: *mut T) {
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, s as isize);
}
pub unsafe fn state<'a, T>(hwnd: HWND) -> Option<&'a mut T> {
    (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut T).as_mut()
}

#[allow(dead_code)]
fn _unused(_: *mut c_void, _: PWSTR) {}

/// Modern (immersive) popup menus, as File Explorer has on Windows 10 1903+.
/// `force_dark` = always dark (the shell); otherwise follow the system app theme.
/// Uses the uxtheme ordinals 135 (SetPreferredAppMode) and 136 (FlushMenuThemes).
pub fn modern_menus(force_dark: bool) {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    unsafe {
        let dll = w("uxtheme.dll");
        let Ok(h) = LoadLibraryW(pcw(&dll)) else { return };
        if let Some(f) = GetProcAddress(h, windows::core::PCSTR(135 as *const u8)) {
            let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set_mode(if force_dark { 2 } else { 1 });
        }
        if let Some(f) = GetProcAddress(h, windows::core::PCSTR(136 as *const u8)) {
            let flush: unsafe extern "system" fn() = std::mem::transmute(f);
            flush();
        }
    }
}

/// True when Windows is set to the dark app theme (Settings > Personalization > Colors).
pub fn is_dark() -> bool {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let key = w(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = w("AppsUseLightTheme");
    let mut v = 1u32;
    let mut n = 4u32;
    unsafe {
        let r = RegGetValueW(HKEY_CURRENT_USER, pcw(&key), pcw(&name), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut n));
        r.is_ok() && v == 0
    }
}

/// Dark title bar for a top-level window (DWMWA_USE_IMMERSIVE_DARK_MODE).
pub fn dark_titlebar(hwnd: HWND, dark: bool) {
    let v: i32 = dark as i32;
    unsafe {
        use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(20), &v as *const i32 as *const _, 4);
    }
}

// ---------- Gopher's own file chooser ----------

pub enum Pick {
    /// Full paths chosen by the user.
    Chosen(Vec<String>),
    Cancelled,
    /// gfiles.exe is not installed next to this app: fall back to the system dialog.
    Unavailable,
}

/// Open the Gopher file chooser (`gfiles.exe --pick`) instead of the Explorer dialog.
/// `filter` looks like "*.png;*.jpg" (empty = all files). The owner window is disabled and
/// keeps repainting while the chooser is open.
pub fn pick_files(owner: Option<HWND>, save: bool, dir: &str, filter: &str) -> Pick {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    let exe = sibling("gfiles.exe");
    if !std::path::Path::new(&exe).exists() {
        return Pick::Unavailable;
    }
    let mut cmd = Command::new(&exe);
    cmd.arg("--pick");
    if save {
        cmd.arg("--save");
    }
    if !dir.is_empty() {
        cmd.arg("--dir").arg(dir);
    }
    if !filter.is_empty() {
        cmd.arg("--filter").arg(filter);
    }
    let Ok(mut child) = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else {
        return Pick::Unavailable;
    };
    let reader = child.stdout.take().map(|mut out| {
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = out.read_to_string(&mut s);
            s
        })
    });
    unsafe {
        if let Some(h) = owner {
            let _ = EnableWindow(h, false);
        }
        let status = loop {
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) => {}
                Err(_) => break None,
            }
            MsgWaitForMultipleObjects(None, false, 50, QS_ALLINPUT);
        };
        if let Some(h) = owner {
            let _ = EnableWindow(h, true);
            let _ = SetForegroundWindow(h);
        }
        let text = reader.and_then(|t| t.join().ok()).unwrap_or_default();
        let files: Vec<String> = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
        match status {
            Some(st) if st.success() && !files.is_empty() => Pick::Chosen(files),
            Some(_) => Pick::Cancelled,
            None => Pick::Unavailable,
        }
    }
}
