//! Thumbnail / preview image workers: IShellItemImageFactory on a small background pool.
//! The UI thread pushes jobs only for items it is actually painting; newest jobs run first.
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex};

use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::System::Com::*;
use gcore::windows::Win32::UI::Shell::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pcw, w};

pub const WM_THUMB: u32 = WM_APP + 5;
const WORKERS: usize = 3;

/// Generation of list thumbnails / of the preview image; jobs from older generations are skipped.
pub static TGEN: AtomicU32 = AtomicU32::new(0);
pub static PGEN: AtomicU32 = AtomicU32::new(0);

pub struct Job {
    pub gen: u32,
    pub key: u64,
    pub path: String,
    pub px: i32,
    pub preview: bool,
}

/// Result posted to the UI thread (lParam = Box<Res>). `bmp` is an HBITMAP owned by the receiver, 0 on failure.
pub struct Res {
    pub gen: u32,
    pub key: u64,
    pub preview: bool,
    pub bmp: isize,
    pub w: i32,
    pub h: i32,
    pub opaque: bool,
}

static QUEUE: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
static CV: Condvar = Condvar::new();
static STARTED: AtomicBool = AtomicBool::new(false);

/// Queue a job. Keeps at most `cap` jobs; returns the keys of list jobs that were dropped to make room.
pub fn push(hwnd: HWND, job: Job, cap: usize) -> Vec<u64> {
    if !STARTED.swap(true, Ordering::SeqCst) {
        let hw = hwnd.0 as isize;
        for _ in 0..WORKERS {
            std::thread::spawn(move || worker(hw));
        }
    }
    let mut dropped = Vec::new();
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    q.push_back(job);
    while q.len() > cap {
        if let Some(j) = q.pop_front() {
            if !j.preview {
                dropped.push(j.key);
            }
        }
    }
    drop(q);
    CV.notify_one();
    dropped
}

fn worker(hw: isize) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    loop {
        let job = {
            let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                // Newest first: what the user is looking at right now.
                if let Some(j) = q.pop_back() {
                    break j;
                }
                q = CV.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        let cur = if job.preview { &PGEN } else { &TGEN };
        if cur.load(Ordering::Relaxed) != job.gen {
            continue;
        }
        let (bmp, w_, h_, opaque) = unsafe { load(&job.path, job.px) };
        let res = Box::into_raw(Box::new(Res { gen: job.gen, key: job.key, preview: job.preview, bmp, w: w_, h: h_, opaque }));
        unsafe {
            if PostMessageW(Some(HWND(hw as *mut c_void)), WM_THUMB, WPARAM(0), LPARAM(res as isize)).is_err() {
                let r = Box::from_raw(res);
                free(r.bmp);
            }
        }
    }
}

pub unsafe fn free(bmp: isize) {
    if bmp != 0 {
        let _ = DeleteObject(HBITMAP(bmp as *mut c_void).into());
    }
}

/// Thumbnail if the shell has one, else the icon, at `px`. Returns (HBITMAP, width, height, no-alpha).
unsafe fn load(path: &str, px: i32) -> (isize, i32, i32, bool) {
    let wp = w(path);
    let Ok(f) = SHCreateItemFromParsingName::<_, _, IShellItemImageFactory>(pcw(&wp), None) else {
        return (0, 0, 0, false);
    };
    let sz = SIZE { cx: px, cy: px };
    // Thumbnail extraction fails below ~96px for many handlers; ask for at least that and let the UI scale down.
    let tsz = SIZE { cx: px.max(96), cy: px.max(96) };
    let hb = match f.GetImage(tsz, SIIGBF_THUMBNAILONLY) {
        Ok(h) => h,
        Err(_) => match f.GetImage(sz, SIIGBF_ICONONLY) {
            Ok(h) => h,
            Err(_) => return (0, 0, 0, false),
        },
    };
    let mut bm = BITMAP::default();
    if GetObjectW(hb.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut c_void)) == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
        let _ = DeleteObject(hb.into());
        return (0, 0, 0, false);
    }
    // Some thumbnails come back with an all-zero alpha channel; those must be blitted, not blended.
    let mut opaque = true;
    if bm.bmBitsPixel == 32 && !bm.bmBits.is_null() {
        let n = (bm.bmWidth as usize) * (bm.bmHeight as usize);
        let px_ = std::slice::from_raw_parts(bm.bmBits as *const u32, n);
        opaque = !px_.iter().any(|&p| p >> 24 != 0);
    }
    (hb.0 as isize, bm.bmWidth, bm.bmHeight, opaque)
}
