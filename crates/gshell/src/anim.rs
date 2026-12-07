//! Small, cheap motion. Nothing here ticks at rest: every timer is created when an animation
//! starts and killed when it ends. No animation runs while a fullscreen application is in
//! front or when the user turned client-area animations off in Windows.
use gcore::windows::core::BOOL;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::System::SystemInformation::GetTickCount;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;

/// Timer id used by `Fade` on the window it animates.
pub const T_FADE: usize = 0xFADE;
/// How far a popup slides while it fades, in pixels.
const SLIDE: f32 = 12.0;

pub fn enabled() -> bool {
    let mut on = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    on.as_bool() && !crate::taskbar::is_fullscreen()
}

/// Ease-out cubic, t in 0..=1.
pub fn ease(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

/// Move `cur` towards `target` with an exponential ease-out (about 95% of the way in 3 * tau).
/// Returns true once it has arrived (within `eps`), snapping to the target.
pub fn approach(cur: &mut f32, target: f32, dt_ms: f32, tau_ms: f32, eps: f32) -> bool {
    let d = target - *cur;
    if d.abs() <= eps {
        *cur = target;
        return true;
    }
    *cur += d * (1.0 - (-dt_ms / tau_ms).exp());
    false
}

/// Fade + slide for a layered popup window (WS_EX_LAYERED): slides in (up by default) while
/// fading in, fades out on close.
pub struct Fade {
    hwnd: HWND,
    t0: u32,
    dur: u32,
    showing: bool,
    running: bool,
    /// Opacity now and at the start of the running animation (0..1).
    cur: f32,
    from: f32,
    x: i32,
    y: i32,
    /// Slide vector at 96 dpi: where the window starts relative to its final place.
    sx: f32,
    sy: f32,
}

impl Fade {
    pub unsafe fn new(hwnd: HWND) -> Fade {
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        Fade { hwnd, t0: 0, dur: 1, showing: false, running: false, cur: 1.0, from: 1.0, x: 0, y: 0, sx: 0.0, sy: SLIDE }
    }

    /// Slide in from another direction / distance than the default (12 px from below).
    pub fn slide(mut self, sx: f32, sy: f32) -> Fade {
        self.sx = sx;
        self.sy = sy;
        self
    }

    unsafe fn apply(&self) {
        let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), (self.cur * 255.0) as u8, LWA_ALPHA);
        let k = (1.0 - self.cur) * gcore::dpi(self.hwnd) as f32 / 96.0;
        let (dx, dy) = ((k * self.sx) as i32, (k * self.sy) as i32);
        let _ = SetWindowPos(self.hwnd, None, self.x + dx, self.y + dy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }

    /// Stop any running animation, leaving the window fully opaque.
    pub unsafe fn cancel(&mut self) {
        if self.running {
            let _ = KillTimer(Some(self.hwnd), T_FADE);
            self.running = false;
        }
        self.cur = 1.0;
        let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), 255, LWA_ALPHA);
    }

    /// Fading out right now?
    pub fn closing(&self) -> bool {
        self.running && !self.showing
    }

    /// Show the window at its final rectangle (never activates it). Animated only when it
    /// was hidden or on its way out; an already open window is just moved.
    pub unsafe fn show(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let open = IsWindowVisible(self.hwnd).as_bool() && !self.closing();
        self.x = x;
        self.y = y;
        if open || !enabled() {
            let rising = self.running && self.showing && open;
            if !rising {
                self.cancel();
            }
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            return;
        }
        self.from = if self.closing() { self.cur } else { 0.0 };
        self.cur = self.from;
        self.showing = true;
        self.running = true;
        self.t0 = GetTickCount();
        self.dur = 150;
        let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_NOMOVE);
        self.apply();
        let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
        SetTimer(Some(self.hwnd), T_FADE, 10, None);
    }

    /// Start hiding. Returns true when the window is hidden already (no animation), false when
    /// it fades out first: `tick` then reports the end.
    pub unsafe fn hide(&mut self) -> bool {
        if self.closing() {
            return false;
        }
        if !IsWindowVisible(self.hwnd).as_bool() || !enabled() {
            self.cancel();
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            return true;
        }
        self.from = if self.running { self.cur } else { 1.0 };
        self.showing = false;
        self.running = true;
        self.t0 = GetTickCount();
        self.dur = 100;
        SetTimer(Some(self.hwnd), T_FADE, 10, None);
        false
    }

    /// WM_TIMER / T_FADE. Returns (opacity 0..=255, true when a fade-out just finished and
    /// the window is hidden now).
    pub unsafe fn tick(&mut self) -> (u8, bool) {
        if !self.running {
            let _ = KillTimer(Some(self.hwnd), T_FADE);
            return (255, false);
        }
        let el = GetTickCount().wrapping_sub(self.t0);
        let target = if self.showing { 1.0 } else { 0.0 };
        self.cur = self.from + (target - self.from) * ease(el as f32 / self.dur.max(1) as f32);
        if el >= self.dur {
            let _ = KillTimer(Some(self.hwnd), T_FADE);
            self.running = false;
            if !self.showing {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                self.cur = 1.0;
                let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), 255, LWA_ALPHA);
                return (0, true);
            }
            self.cur = 1.0;
        }
        self.apply();
        ((self.cur * 255.0) as u8, false)
    }
}
