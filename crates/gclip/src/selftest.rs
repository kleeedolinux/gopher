//! `gclip.exe --selftest`: end-to-end check of the clipboard listener, the opt-out rules and
//! the write-back, run inside a private window station.
//!
//! The clipboard belongs to the window station, so everything here happens on a clipboard of
//! its own: the user's real clipboard is neither read nor changed. The test refuses to run if
//! the switch to the private station did not take effect.
use crate::hist::{self, Data, History};
use crate::{app, clip, App};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::System::DataExchange::*;
use gcore::windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pcw, w};
use std::ffi::c_void;

extern "system" {
    fn CreateWindowStationW(name: *const u16, flags: u32, access: u32, sa: *const c_void) -> isize;
    fn SetProcessWindowStation(h: isize) -> i32;
    fn GetProcessWindowStation() -> isize;
    fn CreateDesktopW(name: *const u16, dev: *const u16, devmode: *const c_void, flags: u32, access: u32, sa: *const c_void) -> isize;
    fn SetThreadDesktop(h: isize) -> i32;
    fn GetUserObjectInformationW(h: isize, index: i32, info: *mut c_void, len: u32, needed: *mut u32) -> i32;
}

unsafe fn station_name() -> String {
    let mut buf = [0u16; 128];
    let mut need = 0u32;
    if GetUserObjectInformationW(GetProcessWindowStation(), 2 /* UOI_NAME */, buf.as_mut_ptr() as *mut c_void, 250, &mut need) == 0 {
        return String::new();
    }
    gcore::from_w(&buf)
}

unsafe fn pump() {
    let mut m = MSG::default();
    while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
        DispatchMessageW(&m);
    }
}

unsafe fn alloc(bytes: &[u8]) -> HANDLE {
    let g = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).unwrap_or_default();
    let p = GlobalLock(g) as *mut u8;
    if !p.is_null() {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(g);
    }
    HANDLE(g.0)
}

/// Act as another program: replace the clipboard with the given formats, then let the listener run.
unsafe fn foreign_copy(owner: HWND, items: &[(u32, Vec<u8>)]) -> bool {
    if OpenClipboard(Some(owner)).is_err() {
        return false;
    }
    let mut ok = EmptyClipboard().is_ok();
    for (fmt, bytes) in items {
        ok &= SetClipboardData(*fmt, Some(alloc(bytes))).is_ok();
    }
    let _ = CloseClipboard();
    pump();
    ok
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().chain(std::iter::once(0)).flat_map(|u| u.to_le_bytes()).collect()
}

unsafe fn clipboard_bytes(owner: HWND, fmt: u32) -> Option<Vec<u8>> {
    OpenClipboard(Some(owner)).ok()?;
    let r = GetClipboardData(fmt).ok().and_then(|h| {
        let g = HGLOBAL(h.0);
        let p = GlobalLock(g) as *const u8;
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p, GlobalSize(g)).to_vec();
        let _ = GlobalUnlock(g);
        Some(v)
    });
    let _ = CloseClipboard();
    r
}

fn top_text() -> Option<String> {
    match app().hist.entries().first().map(|e| &e.data) {
        Some(Data::Text(s)) => Some(s.clone()),
        _ => None,
    }
}

pub fn run() -> i32 {
    unsafe {
        // 1. private window station + desktop, before any window exists in this process
        // (unnamed: only administrators may name a window station)
        let ws = CreateWindowStationW(std::ptr::null(), 0, 0x000F_037F /* WINSTA_ALL_ACCESS */, std::ptr::null());
        if ws == 0 || SetProcessWindowStation(ws) == 0 {
            println!("selftest: SKIPPED - cannot create a private window station (error {})", GetLastError().0);
            return 2;
        }
        let st = station_name();
        if st.is_empty() || st.eq_ignore_ascii_case("WinSta0") {
            println!("selftest: SKIPPED - still on the interactive window station ({st})");
            return 2;
        }
        let dname = w("selftest");
        let desk = CreateDesktopW(dname.as_ptr(), std::ptr::null(), std::ptr::null(), 0, 0x1000_0000 /* GENERIC_ALL */, std::ptr::null());
        if desk == 0 || SetThreadDesktop(desk) == 0 {
            println!("selftest: SKIPPED - cannot create a private desktop");
            return 2;
        }
        println!("selftest: window station {st} (private clipboard)");

        // 2. the real instance window + listener, and a second window playing "another program"
        gcore::register_class("GopherClipSelfTest", crate::wndproc, WNDCLASS_STYLES(0));
        let hwnd = gcore::create_window("GopherClipSelfTest", "", WINDOW_STYLE(0), WINDOW_EX_STYLE(0), gcore::rect(0, 0, 0, 0), Some(HWND_MESSAGE));
        let st_class = w("STATIC");
        let other = CreateWindowExW(WINDOW_EX_STYLE(0), pcw(&st_class), None, WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None).unwrap_or_default();
        if hwnd.is_invalid() || other.is_invalid() {
            println!("selftest: SKIPPED - cannot create windows on the private desktop");
            return 2;
        }
        crate::APP = Box::into_raw(Box::new(App {
            hist: History::new(),
            enabled: false,
            hotkey: false,
            listening: false,
            test: false,
            hwnd,
            popup: HWND::default(),
            prev_fg: HWND::default(),
            fmts: clip::Formats::register(),
            chosen: 0,
            theme: None,
            at: None,
            paste_target: HWND::default(),
            paste_tries: 0,
        }));
        crate::apply_enabled(true);
        let a = app();
        let f = clip::Formats::register();

        let mut fails = 0;
        let mut check = |name: &str, ok: bool| {
            println!("  {} {name}", if ok { "PASS" } else { "FAIL" });
            if !ok {
                fails += 1;
            }
        };
        check("listener registered", a.listening);

        check("foreign text copy accepted by the clipboard", foreign_copy(other, &[(clip::CF_UNICODETEXT, utf16("alpha çã"))]));
        check("text recorded", a.hist.len() == 1 && top_text().as_deref() == Some("alpha çã"));
        foreign_copy(other, &[(clip::CF_UNICODETEXT, utf16("alpha çã"))]);
        check("identical copy not duplicated", a.hist.len() == 1);
        foreign_copy(other, &[(clip::CF_UNICODETEXT, utf16("beta"))]);
        check("second text on top", a.hist.len() == 2 && top_text().as_deref() == Some("beta"));

        foreign_copy(other, &[(clip::CF_UNICODETEXT, utf16("secret-1")), (f.exclude, vec![0])]);
        check("ExcludeClipboardContentFromMonitorProcessing honoured", a.hist.len() == 2);
        foreign_copy(other, &[(clip::CF_UNICODETEXT, utf16("secret-2")), (f.can_include, 0u32.to_le_bytes().to_vec())]);
        check("CanIncludeInClipboardHistory=0 honoured", a.hist.len() == 2);
        foreign_copy(other, &[(clip::CF_UNICODETEXT, utf16("allowed")), (f.can_include, 1u32.to_le_bytes().to_vec())]);
        check("CanIncludeInClipboardHistory=1 recorded", a.hist.len() == 3 && top_text().as_deref() == Some("allowed"));

        let big = "x".repeat(hist::MAX_TEXT + 1);
        foreign_copy(other, &[(clip::CF_UNICODETEXT, utf16(&big))]);
        check("text over 1 MB not recorded", a.hist.len() == 3);

        let dib = hist::sample_dib(640, 400, 7);
        foreign_copy(other, &[(clip::CF_DIB, dib.clone())]);
        let img_ok = match a.hist.entries().first().map(|e| &e.data) {
            Some(Data::Image { parts, thumb: Some(t), w, h }) => {
                parts.len() == 1 && parts[0].1.starts_with(&dib) && (*w, *h) == (640, 400) && t.w <= crate::thumb_max().0 && t.h <= crate::thumb_max().1
            }
            _ => false,
        };
        check("image (CF_DIB) recorded with thumbnail", a.hist.len() == 4 && img_ok);

        foreign_copy(other, &[(15 /* CF_HDROP-like: not text, not image */, vec![0; 32])]);
        check("other content ignored", a.hist.len() == 4);

        // 3. choosing an older entry: written back with our marker, not recorded again
        let id = a.hist.entries()[3].id; // "alpha çã"
        let wrote = clip::write(hwnd, &a.fmts, &a.hist.entries()[3].data);
        a.hist.move_to_top(id);
        pump();
        check("entry written back to the clipboard", wrote && clipboard_bytes(hwnd, clip::CF_UNICODETEXT).map_or(false, |b| b.starts_with(&utf16("alpha çã"))));
        check("own write not recorded again, entry moved to top", a.hist.len() == 4 && top_text().as_deref() == Some("alpha çã"));
        let img_i = a.hist.entries().iter().position(|e| matches!(e.data, Data::Image { .. })).unwrap_or(0);
        let wrote = clip::write(hwnd, &a.fmts, &a.hist.entries()[img_i].data);
        pump();
        check("image written back byte-identical", wrote && a.hist.len() == 4 && clipboard_bytes(hwnd, clip::CF_DIB).map_or(false, |b| b.starts_with(&dib)));

        // 4. pin + clear, then off
        let pin = a.hist.entries()[0].id;
        a.hist.toggle_pin(pin);
        a.hist.clear();
        check("clear keeps only the pinned entry", a.hist.len() == 1 && a.hist.entries()[0].id == pin);
        crate::apply_enabled(false);
        check("turning off wipes the history and removes the listener", a.hist.len() == 0 && !a.listening);
        foreign_copy(other, &[(clip::CF_UNICODETEXT, utf16("while off"))]);
        check("nothing recorded while off", a.hist.len() == 0);
        crate::apply_enabled(true);
        foreign_copy(other, &[(clip::CF_UNICODETEXT, utf16("back on"))]);
        check("recording resumes when turned on", a.hist.len() == 1 && top_text().as_deref() == Some("back on"));

        // leave the private clipboard empty
        if OpenClipboard(Some(hwnd)).is_ok() {
            let _ = EmptyClipboard();
            let _ = CloseClipboard();
        }
        let _ = DestroyWindow(hwnd);
        println!("selftest: {}", if fails == 0 { "ALL PASS" } else { "FAILED" });
        (fails != 0) as i32
    }
}
