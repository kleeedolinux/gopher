//! gview: a small, fast photo viewer (WIC decode with fallback decoders, GDI paint).
//!
//! Opens by decoding straight to the fit-to-window size; full resolution is decoded
//! lazily on a worker thread only when the user zooms in past what that buffer shows.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod decode;
mod fallback;

use decode::{fit_scale, Img, Wic, BG};
use gcore::windows::core::{w as wide, BOOL, PCWSTR};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::System::Com::*;
use gcore::windows::Win32::System::DataExchange::*;
use gcore::windows::Win32::System::Memory::*;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use gcore::windows::Win32::UI::Shell::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{client, fill, font, hi, lo, pcw, rgb, sc, w, Paint, UI_FACE};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::Instant;

const CLASS: &str = "GopherView";
const APP: &str = "Photos";
const WM_DECODED: u32 = WM_APP + 1;
const TIMER_QUALITY: usize = 1;
const MAX_ZOOM: f64 = 32.0;
const EXTS: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "bmp", "dib", "gif", "tif", "tiff", "ico", "webp", "heic", "heif", "avif",
    "jxr", "wdp", "hdp", "dds",
    // Fallback decoders (no WIC codec).
    "hif", "tga", "qoi", "ppm", "pgm", "pbm", "pnm", "pam", "hdr", "ff", "svg", "svgz", "jxl", "jp2", "j2k", "j2c",
    "jpf", "jpx", "psd", "psb", "pcx",
    // Camera raw (WIC raw codec).
    "dng", "cr2", "cr3", "crw", "nef", "nrw", "arw", "sr2", "srf", "orf", "rw2", "raf", "pef", "srw", "erf", "kdc",
    "mrw", "x3f", "rwl", "3fr",
];

/// Every extension the viewer lists and offers in the open dialog.
fn exts() -> impl Iterator<Item = &'static str> {
    // OpenEXR is an opt-in build feature (see Cargo.toml).
    EXTS.iter().copied().chain(cfg!(feature = "exr").then_some("exr"))
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Prefetch,
    Fit,
    Full,
}

struct Job {
    path: String,
    fit: Option<(i32, i32)>,
    rot: u8,
    /// Vector image: rasterize above the nominal size (sharp zoom).
    up: bool,
    gen: u32,
    kind: Kind,
}

struct Done {
    path: String,
    rot: u8,
    kind: Kind,
    img: Option<Img>,
}

struct App {
    hwnd: HWND,
    wic: Option<Wic>,
    dir: String,
    files: Vec<String>,
    idx: usize,
    /// Full path of the current image; empty = nothing open.
    path: String,
    fsize: u64,
    /// Fit-size buffer of the current image.
    cur: Option<Img>,
    /// Full-resolution buffer, only while zoomed in.
    full: Option<Img>,
    /// Neighbours (at most prev + next).
    cache: Vec<(String, Img)>,
    failed: bool,
    fit: bool,
    /// Screen pixels per full-resolution image pixel.
    zoom: f64,
    /// Image point (full-res coords) shown at the centre of the view.
    cx: f64,
    cy: f64,
    rot: u8,
    info: bool,
    drag: Option<(i32, i32)>,
    shown: bool,
    fullscreen: bool,
    saved: WINDOWPLACEMENT,
    tx: Sender<Job>,
    gen: Arc<AtomicU32>,
    pend_fit: bool,
    pend_full: bool,
}

fn worker(hwnd: isize, gen: Arc<AtomicU32>) -> Sender<Job> {
    let (tx, rx) = channel::<Job>();
    let _ = std::thread::Builder::new().name("decode".into()).spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let wic = Wic::new();
        while let Ok(job) = rx.recv() {
            if job.gen != gen.load(Ordering::Relaxed) {
                continue; // the user already moved on
            }
            let img = decode::open(wic.as_ref(), &job.path, job.fit, job.rot, job.up);
            let done = Box::into_raw(Box::new(Done { path: job.path, rot: job.rot, kind: job.kind, img }));
            if PostMessageW(Some(HWND(hwnd as *mut c_void)), WM_DECODED, WPARAM(0), LPARAM(done as isize)).is_err() {
                drop(Box::from_raw(done));
            }
        }
    });
    tx
}

/// gcore::text, minus empty strings (DrawTextW faults on a zero-length buffer).
unsafe fn text(dc: HDC, s: &str, r: &RECT, c: COLORREF, fmt: DRAW_TEXT_FORMAT) {
    if !s.is_empty() {
        gcore::text(dc, s, r, c, fmt);
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

fn human_size(n: u64) -> String {
    if n < 1024 {
        format!("{n} bytes")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / 1048576.0)
    }
}

impl App {
    // ---------- geometry ----------

    fn strip(&self) -> i32 {
        if self.fullscreen {
            0
        } else {
            sc(self.hwnd, 24)
        }
    }

    /// Size of the image area (client minus the status strip).
    fn view(&self) -> (i32, i32) {
        let r = client(self.hwnd);
        (r.right.max(1), (r.bottom - self.strip()).max(1))
    }

    fn dims(&self) -> Option<(f64, f64)> {
        self.cur.as_ref().or(self.full.as_ref()).map(|i| (i.fw as f64, i.fh as f64))
    }

    fn fit_zoom(&self) -> f64 {
        let (vw, vh) = self.view();
        match self.dims() {
            Some((fw, fh)) => fit_scale(fw, fh, vw as f64, vh as f64),
            None => 1.0,
        }
    }

    fn set_fit(&mut self) {
        self.fit = true;
        self.zoom = self.fit_zoom();
        if let Some((fw, fh)) = self.dims() {
            self.cx = fw / 2.0;
            self.cy = fh / 2.0;
        }
    }

    /// Keep the image covering the view where it is larger, centred where it is smaller.
    fn clamp(&mut self) {
        let Some((fw, fh)) = self.dims() else { return };
        let (vw, vh) = self.view();
        let lim = |c: f64, full: f64, v: f64, z: f64| {
            let half = v / 2.0 / z;
            if full * z <= v {
                full / 2.0
            } else {
                c.clamp(half, full - half)
            }
        };
        self.cx = lim(self.cx, fw, vw as f64, self.zoom);
        self.cy = lim(self.cy, fh, vh as f64, self.zoom);
    }

    /// Set zoom keeping the image point under view position (mx, my) fixed.
    fn zoom_to(&mut self, z: f64, mx: i32, my: i32) {
        if self.dims().is_none() {
            return;
        }
        let fz = self.fit_zoom();
        let z = z.min(MAX_ZOOM);
        if z <= fz * 1.0001 {
            self.set_fit();
            self.full = None; // back to fit: the window-size buffer is enough again
        } else {
            let (vw, vh) = self.view();
            let (ox, oy) = (mx as f64 - vw as f64 / 2.0, my as f64 - vh as f64 / 2.0);
            self.cx += ox / self.zoom - ox / z;
            self.cy += oy / self.zoom - oy / z;
            self.zoom = z;
            self.fit = false;
            self.clamp();
        }
        self.redraw();
        self.ensure_quality();
    }

    fn zoom_center(&mut self, z: f64) {
        let (vw, vh) = self.view();
        self.zoom_to(z, vw / 2, vh / 2);
    }

    fn toggle_fit(&mut self, mx: i32, my: i32) {
        if self.fit {
            self.zoom_to(1.0, mx, my);
        } else {
            self.set_fit();
            self.full = None;
            self.redraw();
        }
    }

    fn redraw(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    // ---------- loading ----------

    fn send(&mut self, path: String, fit: Option<(i32, i32)>, rot: u8, up: bool, kind: Kind) {
        let gen = self.gen.load(Ordering::Relaxed);
        let _ = self.tx.send(Job { path, fit, rot, up, gen, kind });
    }

    /// Ask the worker for a sharper buffer when the current one is being magnified.
    fn ensure_quality(&mut self) {
        let Some(cur) = &self.cur else { return };
        if cur.vec {
            // Vector: re-rasterize at the zoomed size instead of decoding "full resolution".
            let (fw, fh) = (cur.fw as f64, cur.fh as f64);
            let s = fallback::vec_scale(fw, fh, self.zoom);
            if !self.pend_fit && (cur.w as f64) < fw * s * 0.98 {
                self.pend_fit = true;
                let bx = ((fw * s).ceil() as i32, (fh * s).ceil() as i32);
                let (path, rot) = (self.path.clone(), self.rot);
                self.send(path, Some(bx), rot, true, Kind::Fit);
            }
            return;
        }
        if self.full.is_some() || cur.w >= cur.fw {
            return;
        }
        if self.zoom <= cur.w as f64 / cur.fw as f64 * 1.02 {
            return;
        }
        let (path, rot) = (self.path.clone(), self.rot);
        if self.fit {
            if !self.pend_fit {
                self.pend_fit = true;
                let v = self.view();
                self.send(path, Some(v), rot, false, Kind::Fit);
            }
        } else if !self.pend_full {
            self.pend_full = true;
            self.send(path, None, rot, false, Kind::Full);
        }
    }

    fn title(&self) {
        let t = if self.path.is_empty() { APP.to_string() } else { format!("{} - {APP}", file_name(&self.path)) };
        unsafe {
            let _ = SetWindowTextW(self.hwnd, pcw(&w(&t)));
        }
    }

    /// Make `path` the current image (from cache, else decoded now at fit size).
    fn load(&mut self, path: String) {
        self.gen.fetch_add(1, Ordering::Relaxed);
        self.pend_fit = false;
        self.pend_full = false;
        self.full = None;
        self.rot = 0;
        self.fsize = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        self.cur = match self.cache.iter().position(|c| c.0 == path) {
            Some(i) => Some(self.cache.swap_remove(i).1),
            None => {
                let v = self.view();
                decode::open(self.wic.as_ref(), &path, Some(v), 0, false)
            }
        };
        self.failed = self.cur.is_none();
        self.path = path;
        self.set_fit();
        self.title();
        self.redraw();
        self.ensure_quality();
    }

    fn clear(&mut self) {
        self.gen.fetch_add(1, Ordering::Relaxed);
        self.cur = None;
        self.full = None;
        self.cache.clear();
        self.files.clear();
        self.path.clear();
        self.failed = false;
        self.idx = 0;
        self.title();
        self.redraw();
    }

    fn path_at(&self, i: usize) -> String {
        format!("{}\\{}", self.dir.trim_end_matches(['\\', '/']), self.files[i])
    }

    /// Open a file given by the user (argument, dialog, drop).
    fn open(&mut self, path: &str) {
        let abs = std::path::absolute(path).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| path.into());
        self.cache.clear();
        self.load(abs);
        unsafe {
            if !self.shown {
                self.shown = true;
                let _ = ShowWindow(self.hwnd, SW_SHOW);
            }
            let _ = UpdateWindow(self.hwnd); // picture first, folder scan after
        }
        self.list_folder();
        self.redraw();
        self.prefetch(1);
    }

    fn list_folder(&mut self) {
        let name = file_name(&self.path).to_string();
        self.dir = self.path[..self.path.len() - name.len()].to_string();
        let mut v: Vec<(Vec<u16>, String)> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                if e.file_type().map(|t| t.is_dir()).unwrap_or(true) {
                    continue;
                }
                let n = e.file_name().to_string_lossy().into_owned();
                let ext = n.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
                if exts().any(|e| e == ext) || n.eq_ignore_ascii_case(&name) {
                    v.push((w(&n), n));
                }
            }
        }
        if !v.iter().any(|f| f.1.eq_ignore_ascii_case(&name)) {
            v.push((w(&name), name.clone()));
        }
        v.sort_by(|a, b| unsafe { StrCmpLogicalW(pcw(&a.0), pcw(&b.0)).cmp(&0) });
        self.idx = v.iter().position(|f| f.1.eq_ignore_ascii_case(&name)).unwrap_or(0);
        self.files = v.into_iter().map(|f| f.1).collect();
    }

    fn prefetch(&mut self, dir: i32) {
        let j = self.idx as i64 + dir as i64;
        if j < 0 || j >= self.files.len() as i64 {
            return;
        }
        let p = self.path_at(j as usize);
        if !self.cache.iter().any(|c| c.0 == p) {
            let v = self.view();
            self.send(p, Some(v), 0, false, Kind::Prefetch);
        }
    }

    fn is_neighbour(&self, p: &str) -> bool {
        let i = self.idx;
        (i > 0 && self.path_at(i - 1) == p) || (i + 1 < self.files.len() && self.path_at(i + 1) == p)
    }

    fn go(&mut self, i: i64) {
        if self.files.is_empty() {
            return;
        }
        let i = i.clamp(0, self.files.len() as i64 - 1) as usize;
        if i == self.idx && !self.path.is_empty() {
            return;
        }
        let dir = if i >= self.idx { 1 } else { -1 };
        if self.rot == 0 {
            if let Some(c) = self.cur.take() {
                self.cache.push((std::mem::take(&mut self.path), c));
            }
        }
        self.idx = i;
        self.load(self.path_at(i));
        let mut cache = std::mem::take(&mut self.cache);
        cache.retain(|c| self.is_neighbour(&c.0));
        self.cache = cache;
        unsafe {
            let _ = UpdateWindow(self.hwnd);
        }
        self.prefetch(dir);
    }

    fn step(&mut self, d: i64) {
        self.go(self.idx as i64 + d);
    }

    fn on_decoded(&mut self, d: Done) {
        match d.kind {
            Kind::Prefetch => {
                if let Some(img) = d.img {
                    if d.path != self.path && self.is_neighbour(&d.path) && !self.cache.iter().any(|c| c.0 == d.path) {
                        self.cache.push((d.path, img));
                    }
                }
            }
            Kind::Fit | Kind::Full => {
                if d.path != self.path || d.rot != self.rot {
                    return;
                }
                if d.kind == Kind::Fit {
                    self.pend_fit = false;
                    if let Some(img) = d.img {
                        if self.cur.as_ref().is_none_or(|c| img.w > c.w) {
                            self.cur = Some(img);
                        }
                    }
                } else {
                    self.pend_full = false;
                    if d.img.is_some() && !self.fit {
                        self.full = d.img;
                    }
                }
                self.redraw();
            }
        }
    }

    // ---------- commands ----------

    fn rotate(&mut self, cw: bool) {
        let Some(r) = self.cur.as_ref().and_then(|c| c.rotated(cw)) else { return };
        self.cur = Some(r);
        self.full = None;
        self.pend_fit = false;
        self.pend_full = false;
        self.rot = (self.rot + if cw { 1 } else { 3 }) & 3;
        self.set_fit();
        self.redraw();
        self.ensure_quality();
    }

    unsafe fn toggle_fullscreen(&mut self) {
        let h = self.hwnd;
        let style = GetWindowLongPtrW(h, GWL_STYLE);
        let frame = WS_OVERLAPPEDWINDOW.0 as isize;
        if !self.fullscreen {
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            self.saved.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
            if GetWindowPlacement(h, &mut self.saved).is_err()
                || !GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool()
            {
                return;
            }
            self.fullscreen = true;
            SetWindowLongPtrW(h, GWL_STYLE, style & !frame);
            let m = mi.rcMonitor;
            let _ = SetWindowPos(
                h,
                Some(HWND_TOP),
                m.left,
                m.top,
                m.right - m.left,
                m.bottom - m.top,
                SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
            );
        } else {
            self.fullscreen = false;
            SetWindowLongPtrW(h, GWL_STYLE, style | frame);
            let _ = SetWindowPlacement(h, &self.saved);
            let _ = SetWindowPos(
                h,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
            );
        }
    }

    unsafe fn open_dialog(&mut self) {
        let filter = exts().map(|e| format!("*.{e}")).collect::<Vec<_>>().join(";");
        // Gopher's own chooser, starting in the current image's folder.
        match gcore::pick_files(Some(self.hwnd), false, &self.dir, &filter) {
            gcore::Pick::Chosen(paths) => {
                if let Some(p) = paths.first() {
                    self.open(p);
                }
                return;
            }
            gcore::Pick::Cancelled => return,
            gcore::Pick::Unavailable => {} // no gfiles.exe next to us: system dialog
        }
        let Ok(dlg) = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) else {
            return;
        };
        let spec = w(&filter);
        let types = [
            COMDLG_FILTERSPEC { pszName: wide!("Images"), pszSpec: pcw(&spec) },
            COMDLG_FILTERSPEC { pszName: wide!("All files"), pszSpec: wide!("*.*") },
        ];
        let _ = dlg.SetFileTypes(&types);
        if dlg.Show(Some(self.hwnd)).is_err() {
            return; // cancelled
        }
        let Ok(item) = dlg.GetResult() else { return };
        let Ok(p) = item.GetDisplayName(SIGDN_FILESYSPATH) else { return };
        let path = gcore::from_pw(p.0);
        CoTaskMemFree(Some(p.0 as *const c_void));
        if !path.is_empty() {
            self.open(&path);
        }
    }

    unsafe fn delete(&mut self) {
        if self.path.is_empty() {
            return;
        }
        let q = format!("Move \"{}\" to the Recycle Bin?", file_name(&self.path));
        if gcore::msg_box(Some(self.hwnd), &q, APP, MB_YESNO | MB_ICONQUESTION) != IDYES {
            return;
        }
        let mut from = w(&self.path);
        from.push(0); // double-NUL terminated list
        let mut op = SHFILEOPSTRUCTW {
            hwnd: self.hwnd,
            wFunc: 3, // FO_DELETE
            pFrom: PCWSTR(from.as_ptr()),
            // FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI
            fFlags: 0x40 | 0x10 | 0x4 | 0x400,
            ..Default::default()
        };
        let r = SHFileOperationW(&mut op);
        if r != 0 || op.fAnyOperationsAborted.as_bool() || std::path::Path::new(&self.path).exists() {
            gcore::msg_box(Some(self.hwnd), "Couldn't delete this file.", APP, MB_OK | MB_ICONWARNING);
            return;
        }
        if self.idx < self.files.len() {
            self.files.remove(self.idx);
        }
        if self.files.is_empty() {
            self.clear();
            return;
        }
        self.cur = None;
        self.path.clear();
        self.go(self.idx as i64); // same index = the next file; clamps at the end
    }

    /// Copy the full-resolution image to the clipboard as a 24-bit CF_DIB.
    unsafe fn copy(&mut self) {
        if self.full.is_none() && self.cur.as_ref().is_some_and(|c| c.w < c.fw) {
            let old = SetCursor(LoadCursorW(None, IDC_WAIT).ok());
            self.full = decode::open(self.wic.as_ref(), &self.path, None, self.rot, false);
            SetCursor(Some(old));
        }
        let Some(img) = self.full.as_ref().or(self.cur.as_ref()) else { return };
        let (iw, ih) = (img.w as usize, img.h as usize);
        let stride = (iw * 3 + 3) & !3;
        let hdr = std::mem::size_of::<BITMAPINFOHEADER>();
        let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, hdr + stride * ih) else { return };
        let p = GlobalLock(mem) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(mem));
            return;
        }
        let bi = BITMAPINFOHEADER {
            biSize: hdr as u32,
            biWidth: iw as i32,
            biHeight: ih as i32,
            biPlanes: 1,
            biBitCount: 24,
            biSizeImage: (stride * ih) as u32,
            ..Default::default()
        };
        std::ptr::copy_nonoverlapping(&bi as *const _ as *const u8, p, hdr);
        let out = std::slice::from_raw_parts_mut(p.add(hdr), stride * ih);
        for (y, row) in out.chunks_exact_mut(stride).enumerate() {
            let src = &img.px[(ih - 1 - y) * iw..(ih - y) * iw]; // DIBs are bottom-up
            for (d, s) in row.chunks_exact_mut(3).zip(src) {
                d.copy_from_slice(&s.to_le_bytes()[..3]);
            }
        }
        let _ = GlobalUnlock(mem);
        if OpenClipboard(Some(self.hwnd)).is_ok() {
            let _ = EmptyClipboard();
            let ok = SetClipboardData(8 /* CF_DIB */, Some(HANDLE(mem.0))).is_ok();
            let _ = CloseClipboard();
            if ok {
                return; // the clipboard owns the memory now
            }
        }
        let _ = GlobalFree(Some(mem));
    }

    // ---------- painting ----------

    unsafe fn draw_image(&self, dc: HDC, vw: i32, vh: i32) {
        // Full-res buffer only when the fit buffer would be magnified.
        let img = match (&self.cur, &self.full) {
            (Some(c), Some(f)) => {
                if self.zoom > c.w as f64 / c.fw as f64 * 1.001 {
                    f
                } else {
                    c
                }
            }
            (Some(c), None) => c,
            (None, Some(f)) => f,
            (None, None) => return,
        };
        // k = screen pixels per buffer pixel.
        let mut k = self.zoom * img.fw as f64 / img.w as f64;
        if (k - 1.0).abs() < 0.004 {
            k = 1.0; // decoded for exactly this size: blit 1:1, no resampling
        }
        let (dwf, dhf) = (img.w as f64 * k, img.h as f64 * k);
        let x0 = (vw as f64 / 2.0 - self.cx / img.fw as f64 * dwf).round();
        let y0 = (vh as f64 / 2.0 - self.cy / img.fh as f64 * dhf).round();
        // Visible part of the buffer, in whole buffer pixels.
        let bx0 = ((-x0 / k).floor().max(0.0)) as i32;
        let by0 = ((-y0 / k).floor().max(0.0)) as i32;
        let bx1 = (((vw as f64 - x0) / k).ceil() as i32).min(img.w);
        let by1 = (((vh as f64 - y0) / k).ceil() as i32).min(img.h);
        if bx1 <= bx0 || by1 <= by0 {
            return;
        }
        let dx0 = (x0 + bx0 as f64 * k).round() as i32;
        let dy0 = (y0 + by0 as f64 * k).round() as i32;
        let dx1 = (x0 + bx1 as f64 * k).round() as i32;
        let dy1 = (y0 + by1 as f64 * k).round() as i32;
        if dx1 <= dx0 || dy1 <= dy0 {
            return;
        }
        // Describe only the visible rows as a top-down DIB: no ySrc ambiguity.
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: img.w,
                biHeight: -(by1 - by0),
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        if k < 1.0 {
            SetStretchBltMode(dc, HALFTONE);
            let _ = SetBrushOrgEx(dc, 0, 0, None);
        } else {
            SetStretchBltMode(dc, COLORONCOLOR);
        }
        let bits = img.px.as_ptr().add(by0 as usize * img.w as usize) as *const c_void;
        StretchDIBits(
            dc,
            dx0,
            dy0,
            dx1 - dx0,
            dy1 - dy0,
            bx0,
            0,
            bx1 - bx0,
            by1 - by0,
            Some(bits),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }

    unsafe fn paint(&self) {
        let p = Paint::begin(self.hwnd);
        let h = self.hwnd;
        let bg = rgb((BG >> 16) as u8, (BG >> 8) as u8, BG as u8);
        fill(p.dc, &p.rc, bg);
        let (vw, vh) = self.view();
        let f = font(sc(h, 13), 400, UI_FACE);
        let big = font(sc(h, 16), 400, UI_FACE);
        let old = SelectObject(p.dc, big.into());
        let area = gcore::rect(0, 0, vw, vh);
        let center = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
        if self.path.is_empty() {
            text(p.dc, "Open an image: Ctrl+O or drop a file", &area, rgb(150, 150, 150), center);
        } else if self.failed {
            text(p.dc, "Can't open this file", &area, rgb(190, 190, 190), center);
        } else {
            self.draw_image(p.dc, vw, vh);
        }
        SelectObject(p.dc, f.into());
        let pos = if self.files.is_empty() { String::new() } else { format!("{} / {}", self.idx + 1, self.files.len()) };
        let dims = self.dims().map(|(a, b)| format!("{a} x {b}")).unwrap_or_default();
        let zoom = if self.dims().is_some() { format!("{:.0}%", self.zoom * 100.0) } else { String::new() };

        let s = self.strip();
        if s > 0 {
            let pad = sc(h, 10);
            let bar = gcore::rect(0, p.rc.bottom - s, p.rc.right, p.rc.bottom);
            fill(p.dc, &bar, rgb(24, 24, 24));
            let inner = gcore::rect(pad, bar.top, bar.right - pad, bar.bottom);
            let c = rgb(160, 160, 160);
            let one = DT_VCENTER | DT_SINGLELINE;
            text(p.dc, &pos, &inner, c, one | DT_LEFT);
            text(p.dc, &dims, &inner, c, one | DT_CENTER);
            text(p.dc, &zoom, &inner, c, one | DT_RIGHT);
        }
        if self.info && !self.path.is_empty() {
            let lines = [file_name(&self.path).to_string(), format!("{dims} px"), human_size(self.fsize), format!("Zoom {zoom}"), pos];
            let (pad, lh) = (sc(h, 10), sc(h, 19));
            let bw = sc(h, 280).min(vw - 2 * pad);
            let bx = gcore::rect(pad, pad, pad + bw, pad + 2 * pad + lh * lines.len() as i32);
            fill(p.dc, &bx, rgb(16, 16, 16));
            for (i, l) in lines.iter().enumerate() {
                let y = bx.top + pad + lh * i as i32;
                let r = gcore::rect(bx.left + pad, y, bx.right - pad, y + lh);
                let c = if i == 0 { rgb(240, 240, 240) } else { rgb(170, 170, 170) };
                text(p.dc, l, &r, c, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
            }
        }
        SelectObject(p.dc, old);
        let _ = DeleteObject(f.into());
        let _ = DeleteObject(big.into());
    }

    // ---------- input ----------

    unsafe fn key(&mut self, vk: u32) {
        let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
        let k = VIRTUAL_KEY(vk as u16);
        match k {
            VK_LEFT | VK_PRIOR => self.step(-1),
            VK_RIGHT | VK_NEXT => self.step(1),
            VK_HOME => self.go(0),
            VK_END => self.go(i64::MAX),
            VK_ADD | VK_OEM_PLUS => self.zoom_center(self.zoom * 1.25),
            VK_SUBTRACT | VK_OEM_MINUS => self.zoom_center(self.zoom / 1.25),
            VK_0 | VK_NUMPAD0 => {
                let (vw, vh) = self.view();
                self.toggle_fit(vw / 2, vh / 2);
            }
            VK_1 | VK_NUMPAD1 => self.zoom_center(1.0),
            VK_R => self.rotate(true),
            VK_L => self.rotate(false),
            VK_F | VK_F11 => self.toggle_fullscreen(),
            VK_ESCAPE => {
                if self.fullscreen {
                    self.toggle_fullscreen();
                } else {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
            VK_DELETE => self.delete(),
            VK_C if ctrl => self.copy(),
            VK_O if ctrl => self.open_dialog(),
            VK_I => {
                self.info = !self.info;
                self.redraw();
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(a) = gcore::state::<App>(hwnd) else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    match msg {
        WM_PAINT => a.paint(),
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => {
            if a.fit {
                a.set_fit();
            } else {
                // Zoomed: keep the zoom unless the window grew past it.
                if a.zoom < a.fit_zoom() {
                    a.set_fit();
                }
                a.clamp();
            }
            a.redraw();
            SetTimer(Some(hwnd), TIMER_QUALITY, 120, None); // re-decode once resizing settles
        }
        WM_TIMER => {
            let _ = KillTimer(Some(hwnd), TIMER_QUALITY);
            a.ensure_quality();
        }
        WM_DECODED => a.on_decoded(*Box::from_raw(lp.0 as *mut Done)),
        WM_KEYDOWN => a.key(wp.0 as u32),
        WM_MOUSEWHEEL => {
            let mut pt = POINT { x: lo(lp.0), y: hi(lp.0) };
            let _ = ScreenToClient(hwnd, &mut pt);
            let notches = hi(wp.0 as isize) as f64 / 120.0;
            a.zoom_to(a.zoom * 1.2f64.powf(notches), pt.x, pt.y);
        }
        WM_LBUTTONDOWN => {
            a.drag = Some((lo(lp.0), hi(lp.0)));
            SetCapture(hwnd);
        }
        WM_MOUSEMOVE => {
            if let Some((px, py)) = a.drag {
                let (x, y) = (lo(lp.0), hi(lp.0));
                a.cx -= (x - px) as f64 / a.zoom;
                a.cy -= (y - py) as f64 / a.zoom;
                a.drag = Some((x, y));
                a.clamp();
                a.redraw();
            }
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            if a.drag.take().is_some() && msg == WM_LBUTTONUP {
                let _ = ReleaseCapture();
            }
        }
        WM_LBUTTONDBLCLK => a.toggle_fit(lo(lp.0), hi(lp.0)),
        WM_XBUTTONDOWN => {
            a.step(if hi(wp.0 as isize) == 1 { -1 } else { 1 });
            return LRESULT(1);
        }
        WM_DROPFILES => {
            let drop = HDROP(wp.0 as *mut c_void);
            let mut buf = [0u16; 1024];
            let n = DragQueryFileW(drop, 0, Some(&mut buf));
            DragFinish(drop);
            if n > 0 {
                let _ = SetForegroundWindow(hwnd);
                a.open(&gcore::from_w(&buf));
            }
        }
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        WM_DESTROY => PostQuitMessage(0),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

/// Hidden: `gview --bench <image> [out.txt]` prints decode timings.
fn bench(file: &str, out: Option<&String>) {
    let t0 = Instant::now();
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    let mut s = format!("file: {file}\n");
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let (bx, by) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        match Wic::new() {
            None => s += "WIC factory failed\n",
            Some(wic) => {
                s += &format!("com+wic init: {:.1} ms\n", ms(t0));
                let mut run = |label: &str, fit: Option<(i32, i32)>| {
                    let t = Instant::now();
                    match decode::open(Some(&wic), file, fit, 0, false) {
                        Some(i) => {
                            s += &format!(
                                "{label}: {:.1} ms -> {}x{} of {}x{} ({:.1} MB)\n",
                                ms(t),
                                i.w,
                                i.h,
                                i.fw,
                                i.fh,
                                i.px.len() as f64 * 4.0 / 1048576.0
                            )
                        }
                        None => s += &format!("{label}: FAILED after {:.1} ms\n", ms(t)),
                    }
                };
                run(&format!("fit {bx}x{by} (cold)"), Some((bx, by)));
                run(&format!("fit {bx}x{by} (warm)"), Some((bx, by)));
                run("full", None);
            }
        }
    }
    match out {
        Some(o) => {
            let _ = std::fs::write(o, s);
        }
        None => print!("{s}"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    if args.first().map(String::as_str) == Some("--bench") {
        if let Some(f) = args.get(1) {
            bench(f, args.get(2));
        }
        return;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        gcore::register_class(CLASS, wndproc, CS_DBLCLKS);

        // 70% of the work area of the monitor under the cursor, centred.
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY), &mut mi);
        let wa = if mi.rcWork.right > mi.rcWork.left { mi.rcWork } else { gcore::rect(0, 0, 1280, 800) };
        let (ww, wh) = ((wa.right - wa.left) * 7 / 10, (wa.bottom - wa.top) * 3 / 4);
        let (x, y) = (wa.left + (wa.right - wa.left - ww) / 2, wa.top + (wa.bottom - wa.top - wh) / 2);
        let hwnd = gcore::create_window(
            CLASS,
            APP,
            WS_OVERLAPPEDWINDOW,
            WINDOW_EX_STYLE(0),
            gcore::rect(x, y, x + ww, y + wh),
            None,
        );
        if hwnd.is_invalid() {
            return;
        }
        let dark = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(20), &dark as *const _ as *const c_void, 4);
        DragAcceptFiles(hwnd, true);

        let gen = Arc::new(AtomicU32::new(0));
        let app = Box::into_raw(Box::new(App {
            hwnd,
            wic: Wic::new(),
            dir: String::new(),
            files: Vec::new(),
            idx: 0,
            path: String::new(),
            fsize: 0,
            cur: None,
            full: None,
            cache: Vec::new(),
            failed: false,
            fit: true,
            zoom: 1.0,
            cx: 0.0,
            cy: 0.0,
            rot: 0,
            info: false,
            drag: None,
            shown: false,
            fullscreen: false,
            saved: WINDOWPLACEMENT::default(),
            tx: worker(hwnd.0 as isize, gen.clone()),
            gen,
            pend_fit: false,
            pend_full: false,
        }));
        gcore::set_state(hwnd, app);
        match args.first() {
            Some(p) => (*app).open(p), // decodes, then shows the window with the picture in it
            None => {
                (*app).shown = true;
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
        }
        gcore::run_loop();
    }
}
