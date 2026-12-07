//! Volume flyout: master volume of the default render endpoint (Core Audio).
use crate::{txt, Panel, Ui, BG_ACTIVE, BG_HOVER, FG, FG_DIM, WM_MOUSELEAVE};
use gcore::windows::core::{Interface, GUID, HRESULT};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use gcore::windows::Win32::Media::Audio::{eMultimedia, eRender, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator};
use gcore::windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_APARTMENTTHREADED};
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pt_in, rect};
use std::ffi::c_void;

const W: i32 = 360;
const H: i32 = 104;
const TIMER_POLL: usize = 2;
const STEP: f32 = 0.02;

pub struct Volume {
    vol: Option<IAudioEndpointVolume>,
    name: String,
    level: f32,
    muted: bool,
    dragging: bool,
    hot_icon: bool,
}

/// PKEY_Device_FriendlyName via raw vtable calls (IMMDevice::OpenPropertyStore needs a
/// `windows` feature that is not enabled in this workspace).
unsafe fn friendly_name(dev: &IMMDevice) -> String {
    type OpenStore = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT;
    type GetValue = unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *mut [u64; 3]) -> HRESULT;
    type Release = unsafe extern "system" fn(*mut c_void) -> u32;

    let raw = dev.as_raw();
    let vt = *(raw as *const *const usize);
    // IMMDevice: 0..2 IUnknown, 3 Activate, 4 OpenPropertyStore
    let open: OpenStore = std::mem::transmute(*vt.add(4));
    let mut store: *mut c_void = std::ptr::null_mut();
    if open(raw, 0 /* STGM_READ */, &mut store).is_err() || store.is_null() {
        return String::new();
    }
    let svt = *(store as *const *const usize);
    // IPropertyStore: 0..2 IUnknown, 3 GetCount, 4 GetAt, 5 GetValue
    let get: GetValue = std::mem::transmute(*svt.add(5));
    let release: Release = std::mem::transmute(*svt.add(2));
    let key = PROPERTYKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };
    let mut pv = [0u64; 3]; // PROPVARIANT: vt in the low 16 bits, value at offset 8
    let mut name = String::new();
    if get(store, &key, &mut pv).is_ok() && (pv[0] & 0xffff) == 31 {
        // VT_LPWSTR
        let p = pv[1] as usize as *const u16;
        if !p.is_null() {
            name = gcore::from_pw(p);
            CoTaskMemFree(Some(p as *const c_void));
        }
    }
    release(store);
    name
}

impl Volume {
    pub fn new() -> Self {
        let mut v = Volume { vol: None, name: String::new(), level: 0.0, muted: false, dragging: false, hot_icon: false };
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let en: Result<IMMDeviceEnumerator, _> = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL);
            if let Ok(en) = en {
                if let Ok(dev) = en.GetDefaultAudioEndpoint(eRender, eMultimedia) {
                    v.name = friendly_name(&dev);
                    v.vol = dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok();
                }
            }
        }
        if v.vol.is_some() && v.name.is_empty() {
            v.name = "Speakers".into();
        }
        v.read();
        v
    }

    /// Refresh level/mute from the device. Returns true if something changed.
    fn read(&mut self) -> bool {
        let Some(vol) = &self.vol else { return false };
        let (old_l, old_m) = (self.level, self.muted);
        unsafe {
            if let Ok(l) = vol.GetMasterVolumeLevelScalar() {
                self.level = l.clamp(0.0, 1.0);
            }
            if let Ok(m) = vol.GetMute() {
                self.muted = m.as_bool();
            }
        }
        (self.level - old_l).abs() > 0.004 || self.muted != old_m
    }

    fn set_level(&mut self, ui: &Ui, l: f32) {
        let Some(vol) = &self.vol else { return };
        let l = l.clamp(0.0, 1.0);
        self.level = l;
        unsafe {
            let _ = vol.SetMasterVolumeLevelScalar(l, std::ptr::null());
            // Like Windows: moving the slider above zero unmutes.
            if self.muted && l > 0.0 && vol.SetMute(false, std::ptr::null()).is_ok() {
                self.muted = false;
            }
        }
        ui.invalidate();
    }

    fn toggle_mute(&mut self, ui: &Ui) {
        let Some(vol) = &self.vol else { return };
        unsafe {
            if vol.SetMute(!self.muted, std::ptr::null()).is_ok() {
                self.muted = !self.muted;
            }
        }
        ui.invalidate();
    }

    fn percent(&self) -> i32 {
        (self.level * 100.0).round() as i32
    }

    fn icon_rect(ui: &Ui) -> RECT {
        rect(ui.s(8), ui.s(46), ui.s(56), ui.s(94))
    }

    /// Hit area of the slider (taller than the drawn track).
    fn slider_rect(ui: &Ui) -> RECT {
        rect(ui.s(66), ui.s(46), ui.s(W - 72), ui.s(94))
    }

    fn level_at(ui: &Ui, x: i32) -> f32 {
        let s = Self::slider_rect(ui);
        let half = ui.s(4);
        let span = (s.right - s.left - 2 * half).max(1);
        ((x - s.left - half) as f32 / span as f32).clamp(0.0, 1.0)
    }

    fn glyph(&self) -> &'static str {
        if self.vol.is_none() || self.muted {
            "\u{E74F}"
        } else {
            match self.percent() {
                0 => "\u{E992}",
                1..=32 => "\u{E993}",
                33..=65 => "\u{E994}",
                _ => "\u{E995}",
            }
        }
    }
}

impl Panel for Volume {
    fn size(&self) -> (i32, i32) {
        (W, H)
    }

    fn link(&self) -> (&'static str, &'static str) {
        ("Sound settings", "ms-settings:sound")
    }

    fn created(&mut self, ui: &Ui) {
        if self.vol.is_some() {
            unsafe {
                SetTimer(Some(ui.hwnd), TIMER_POLL, 500, None);
            }
        }
    }

    unsafe fn paint(&mut self, ui: &Ui, dc: HDC, rc: &RECT) {
        let name = if self.vol.is_some() { self.name.as_str() } else { "No audio output device" };
        let nr = rect(ui.s(18), ui.s(14), rc.right - ui.s(18), ui.s(40));
        txt(dc, ui.f_text, name, &nr, FG, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);

        let ir = Self::icon_rect(ui);
        if self.hot_icon && self.vol.is_some() {
            gcore::fill(dc, &ir, BG_HOVER);
        }
        let enabled = self.vol.is_some();
        txt(dc, ui.f_icon_big, self.glyph(), &ir, if enabled { FG } else { FG_DIM }, DT_SINGLELINE | DT_VCENTER | DT_CENTER);

        // slider: 2px track, accent fill, 8x24 thumb
        let s = Self::slider_rect(ui);
        let half = ui.s(4);
        let cy = (s.top + s.bottom) / 2;
        let span = s.right - s.left - 2 * half;
        let tx = s.left + half + (span as f32 * self.level).round() as i32;
        let fillc = if !enabled || self.muted { BG_ACTIVE } else { ui.accent };
        gcore::fill(dc, &rect(s.left, cy - 1, s.right, cy + 1), gcore::rgb(134, 134, 134));
        if enabled {
            gcore::fill(dc, &rect(s.left, cy - 1, tx, cy + 1), fillc);
            let thumb = if self.dragging { gcore::rgb(204, 204, 204) } else if self.muted { FG_DIM } else { ui.accent };
            let br = CreateSolidBrush(thumb);
            let pen = CreatePen(PS_SOLID, 1, thumb);
            let (ob, op) = (SelectObject(dc, br.into()), SelectObject(dc, pen.into()));
            let _ = RoundRect(dc, tx - half, cy - ui.s(12), tx + half, cy + ui.s(12), ui.s(8), ui.s(8));
            SelectObject(dc, ob);
            SelectObject(dc, op);
            let _ = DeleteObject(br.into());
            let _ = DeleteObject(pen.into());
        }

        let pr = rect(rc.right - ui.s(64), ui.s(46), rc.right - ui.s(14), ui.s(94));
        let ptxt = if enabled { self.percent().to_string() } else { "--".into() };
        txt(dc, ui.f_big, &ptxt, &pr, if enabled { FG } else { FG_DIM }, DT_SINGLELINE | DT_VCENTER | DT_RIGHT);
    }

    unsafe fn msg(&mut self, ui: &Ui, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let (x, y) = (gcore::lo(lp.0), gcore::hi(lp.0));
        match msg {
            WM_TIMER if wp.0 == TIMER_POLL => {
                if !self.dragging && self.read() {
                    ui.invalidate();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                if self.vol.is_none() {
                    return None;
                }
                if pt_in(&Self::icon_rect(ui), x, y) {
                    self.toggle_mute(ui);
                } else if pt_in(&Self::slider_rect(ui), x, y) {
                    self.dragging = true;
                    SetCapture(ui.hwnd);
                    self.set_level(ui, Self::level_at(ui, x));
                } else {
                    return None;
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                if self.dragging {
                    self.set_level(ui, Self::level_at(ui, x));
                    return Some(LRESULT(0));
                }
                let hot = pt_in(&Self::icon_rect(ui), x, y);
                if hot != self.hot_icon {
                    self.hot_icon = hot;
                    ui.invalidate();
                }
                None
            }
            WM_MOUSELEAVE => {
                if self.hot_icon {
                    self.hot_icon = false;
                    ui.invalidate();
                }
                None
            }
            WM_LBUTTONUP | WM_CAPTURECHANGED => {
                if self.dragging {
                    self.dragging = false;
                    if msg == WM_LBUTTONUP {
                        let _ = ReleaseCapture();
                    }
                    ui.invalidate();
                    return Some(LRESULT(0));
                }
                None
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xffff) as i16 as f32 / 120.0;
                self.set_level(ui, ((self.level + delta * STEP) * 100.0).round() / 100.0);
                Some(LRESULT(0))
            }
            WM_KEYDOWN => {
                let k = wp.0 as u16;
                let snap = |v: f32| (v * 100.0).round() / 100.0;
                if k == VK_RIGHT.0 || k == VK_UP.0 {
                    self.set_level(ui, snap(self.level + STEP));
                } else if k == VK_LEFT.0 || k == VK_DOWN.0 {
                    self.set_level(ui, snap(self.level - STEP));
                } else if k == VK_HOME.0 {
                    self.set_level(ui, 0.0);
                } else if k == VK_END.0 {
                    self.set_level(ui, 1.0);
                } else if k == b'M' as u16 {
                    self.toggle_mute(ui);
                } else {
                    return None;
                }
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}
