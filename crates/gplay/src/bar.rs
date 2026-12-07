//! Bottom control bar: a custom-drawn child window that sits above the video window.
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::Controls::WM_MOUSELEAVE;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{fill, hi, lo, pt_in, rect, sc, text, Paint};

use crate::player::fmt_time;
use crate::playlist::Loop;
use crate::{App, Drag, BAR, DIM, HOVER, TEXT, TRACK};

/// Bar height at 96 dpi.
pub const BAR_H: i32 = 76;

#[derive(Clone, Copy, PartialEq)]
pub enum Hit {
    None,
    Seek,
    Prev,
    Play,
    Next,
    Shuffle,
    Loop,
    Mute,
    Vol,
    List,
    Full,
}

struct Lay {
    t0: RECT,
    t1: RECT,
    seek: RECT,
    prev: RECT,
    play: RECT,
    next: RECT,
    shuf: RECT,
    lp: RECT,
    rate: RECT,
    mute: RECT,
    vol: RECT,
    list: RECT,
    full: RECT,
}

fn lay(hwnd: HWND) -> Lay {
    let s = |v: i32| sc(hwnd, v);
    let w = gcore::client(hwnd).right;
    let (top, bot, b) = (s(30), s(70), s(40));
    let btn = |x: i32| rect(x, top, x + b, bot);
    let x0 = s(8);
    let full = btn(w - s(8) - b);
    let list = btn(full.left - b);
    // The volume slider gives way first when the window is narrow.
    let left_end = x0 + 5 * b + s(12);
    let vw = (list.left - s(8) - b - left_end).clamp(0, s(90));
    let vw = if vw < s(36) { 0 } else { vw };
    let vol = rect(list.left - s(8) - vw, top, list.left - s(8), bot);
    let mute = btn(vol.left - b);
    Lay {
        t0: rect(s(4), s(4), s(64), s(28)),
        t1: rect(w - s(64), s(4), w - s(4), s(28)),
        seek: rect(s(64), s(2), w - s(64), s(30)),
        prev: btn(x0),
        play: btn(x0 + b),
        next: btn(x0 + 2 * b),
        shuf: btn(x0 + 3 * b + s(8)),
        lp: btn(x0 + 4 * b + s(8)),
        rate: rect(left_end, top, (left_end + s(52)).min(mute.left), bot),
        mute,
        vol,
        list,
        full,
    }
}

/// Position 0..=1 of `x` on the track drawn inside `r` (inset by `pad`).
fn frac_at(r: &RECT, pad: i32, x: i32) -> f32 {
    let (l, w) = (r.left + pad, (r.right - r.left - 2 * pad).max(1));
    ((x - l) as f32 / w as f32).clamp(0.0, 1.0)
}

unsafe fn track(dc: HDC, hwnd: HWND, r: &RECT, pad: i32, frac: f32, knob: bool, on: COLORREF) {
    let cy = (r.top + r.bottom) / 2;
    let (l, rr) = (r.left + pad, r.right - pad);
    if rr <= l {
        return;
    }
    let x = l + ((rr - l) as f32 * frac.clamp(0.0, 1.0)) as i32;
    let h = sc(hwnd, 2).max(1);
    fill(dc, &rect(l, cy - h, rr, cy + h), TRACK);
    fill(dc, &rect(l, cy - h, x, cy + h), on);
    if knob {
        let k = sc(hwnd, 6);
        let (ob, op) = (SelectObject(dc, GetStockObject(DC_BRUSH)), SelectObject(dc, GetStockObject(DC_PEN)));
        SetDCBrushColor(dc, on);
        SetDCPenColor(dc, on);
        let _ = Ellipse(dc, x - k, cy - k, x + k, cy + k);
        SelectObject(dc, ob);
        SelectObject(dc, op);
    }
}

impl App {
    fn bar_hit(&self, x: i32, y: i32) -> Hit {
        let l = lay(self.bar);
        let all = [
            (l.seek, Hit::Seek),
            (l.prev, Hit::Prev),
            (l.play, Hit::Play),
            (l.next, Hit::Next),
            (l.shuf, Hit::Shuffle),
            (l.lp, Hit::Loop),
            (l.mute, Hit::Mute),
            (l.vol, Hit::Vol),
            (l.list, Hit::List),
            (l.full, Hit::Full),
        ];
        all.iter().find(|(r, _)| pt_in(r, x, y)).map(|(_, h)| *h).unwrap_or(Hit::None)
    }

    /// Rectangle of the time / seek row (the only part the position timer repaints).
    pub fn bar_seek_row(&self) -> RECT {
        let r = gcore::client(self.bar);
        rect(0, 0, r.right, sc(self.bar, 30))
    }

    unsafe fn bar_paint(&mut self) {
        let hwnd = self.bar;
        let p = Paint::begin(hwnd);
        let dc = p.dc;
        let l = lay(hwnd);
        let acc = gcore::accent();
        let center = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
        fill(dc, &p.rc, BAR);

        // time + seek row
        let shown = if self.drag == Drag::Seek { self.drag_pos } else { self.pos };
        let old = SelectObject(dc, self.f_small.into());
        if self.dur > 0 {
            text(dc, &fmt_time(shown), &l.t0, TEXT, center);
            text(dc, &fmt_time(self.dur), &l.t1, DIM, center);
        }
        let frac = if self.dur > 0 { shown as f32 / self.dur as f32 } else { 0.0 };
        let hot = self.dur > 0 && (self.hover == Hit::Seek || self.drag == Drag::Seek);
        track(dc, hwnd, &l.seek, sc(hwnd, 8), frac, hot, acc);
        if (self.rate - 1.0).abs() > 0.01 && l.rate.right - l.rate.left >= sc(hwnd, 40) {
            text(dc, &format!("{:.2}x", self.rate), &l.rate, DIM, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        }

        // buttons
        SelectObject(dc, self.f_icon.into());
        let have = !self.list.items.is_empty();
        let base = if have { TEXT } else { DIM };
        let hover = self.hover;
        let icon = |r: &RECT, g: &str, c: COLORREF, h: Hit| {
            if hover == h {
                fill(dc, r, HOVER);
            }
            text(dc, g, r, c, center);
        };
        icon(&l.prev, "\u{E892}", base, Hit::Prev);
        icon(&l.play, if self.playing { "\u{E769}" } else { "\u{E768}" }, base, Hit::Play);
        icon(&l.next, "\u{E893}", base, Hit::Next);
        icon(&l.shuf, "\u{E8B1}", if self.list.shuffle { acc } else { DIM }, Hit::Shuffle);
        let (lg, lc) = match self.list.loop_mode {
            Loop::Off => ("\u{E8EE}", DIM),
            Loop::All => ("\u{E8EE}", acc),
            Loop::One => ("\u{E8ED}", acc),
        };
        icon(&l.lp, lg, lc, Hit::Loop);
        let silent = self.muted || self.volume <= 0.0;
        icon(&l.mute, if silent { "\u{E74F}" } else { "\u{E767}" }, TEXT, Hit::Mute);
        icon(&l.list, "\u{E8FD}", if self.show_list { acc } else { TEXT }, Hit::List);
        icon(&l.full, if self.fullscreen { "\u{E73F}" } else { "\u{E740}" }, TEXT, Hit::Full);
        let vhot = self.hover == Hit::Vol || self.drag == Drag::Vol;
        if l.vol.right > l.vol.left {
            track(dc, hwnd, &l.vol, sc(hwnd, 6), if self.muted { 0.0 } else { self.volume }, vhot, if vhot { acc } else { TEXT });
        }
        SelectObject(dc, old);
    }

    unsafe fn bar_mouse(&mut self, msg: u32, x: i32, y: i32) {
        let l = lay(self.bar);
        match msg {
            WM_MOUSEMOVE => {
                match self.drag {
                    Drag::Seek => {
                        self.drag_pos = (frac_at(&l.seek, sc(self.bar, 8), x) as f64 * self.dur as f64) as i64;
                        let _ = InvalidateRect(Some(self.bar), Some(&self.bar_seek_row()), false);
                    }
                    Drag::Vol => self.set_volume(frac_at(&l.vol, sc(self.bar, 6), x)),
                    Drag::None => {
                        let h = self.bar_hit(x, y);
                        if h != self.hover {
                            self.hover = h;
                            let _ = InvalidateRect(Some(self.bar), None, false);
                        }
                        if !self.bar_tracking {
                            let mut t = TRACKMOUSEEVENT {
                                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                                dwFlags: TME_LEAVE,
                                hwndTrack: self.bar,
                                dwHoverTime: 0,
                            };
                            self.bar_tracking = TrackMouseEvent(&mut t).is_ok();
                        }
                    }
                }
                self.mouse_activity();
            }
            WM_LBUTTONDOWN => match self.bar_hit(x, y) {
                Hit::Seek if self.dur > 0 => {
                    self.drag = Drag::Seek;
                    self.drag_pos = (frac_at(&l.seek, sc(self.bar, 8), x) as f64 * self.dur as f64) as i64;
                    SetCapture(self.bar);
                    let _ = InvalidateRect(Some(self.bar), None, false);
                }
                Hit::Vol => {
                    self.drag = Drag::Vol;
                    SetCapture(self.bar);
                    self.set_volume(frac_at(&l.vol, sc(self.bar, 6), x));
                }
                Hit::Prev => self.step(-1),
                Hit::Play => self.toggle_play(),
                Hit::Next => self.step(1),
                Hit::Shuffle => self.toggle_shuffle(),
                Hit::Loop => self.cycle_loop(),
                Hit::Mute => self.toggle_mute(),
                Hit::List => self.toggle_list(),
                Hit::Full => self.toggle_fullscreen(),
                _ => {}
            },
            WM_LBUTTONUP => {
                let d = self.drag;
                if d != Drag::None {
                    // ReleaseCapture sends WM_CAPTURECHANGED, which clears `drag`.
                    let _ = ReleaseCapture();
                    self.drag = Drag::None;
                    if d == Drag::Seek {
                        self.seek_abs(self.drag_pos);
                    }
                }
            }
            _ => {}
        }
    }
}

pub unsafe extern "system" fn bar_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(a) = gcore::state::<App>(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
    match msg {
        WM_PAINT => a.bar_paint(),
        WM_ERASEBKGND => return LRESULT(1),
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => a.bar_mouse(msg, lo(lp.0), hi(lp.0)),
        WM_MOUSELEAVE => {
            a.bar_tracking = false;
            if a.hover != Hit::None {
                a.hover = Hit::None;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        WM_CAPTURECHANGED => {
            if a.drag != Drag::None {
                a.drag = Drag::None;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}
