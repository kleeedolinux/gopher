//! Thin wrapper over MFPlay (IMFPMediaPlayer). Media Foundation builds the topology itself:
//! source -> decoder MFT -> EVR, and the EVR hands its Direct3D device manager to the
//! decoder, so H.264/HEVC/VP9 are decoded on the GPU (DXVA2) whenever the driver allows it.
//! Nothing here opts out of that (no software-only flags, no custom sinks).
use std::ffi::c_void;

use gcore::windows::core::{Interface, GUID, HRESULT};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Media::MediaFoundation::*;
use gcore::windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use gcore::windows::Win32::System::Variant::*;
use gcore::{pcw, w};

/// Player notifications, already reduced to what the UI needs.
pub enum Ev {
    /// Async open finished. `token` is the value passed to `Player::open`.
    Created { item: Option<IMFPMediaItem>, token: usize },
    /// The item is queued on the player and ready to play (or failed).
    Set { ok: bool },
    Ended,
    Error,
    Other,
}

pub type Handler = unsafe fn(HWND, Ev, bool);

// ---- hand-rolled IMFPMediaPlayerCallback (one static-lifetime object, no refcounting) ----

#[repr(C)]
struct CbVtbl {
    qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    on_event: unsafe extern "system" fn(*mut c_void, *const MFP_EVENT_HEADER),
}

#[repr(C)]
struct Callback {
    vtbl: &'static CbVtbl,
    owner: HWND,
    handler: Handler,
}

static VTBL: CbVtbl = CbVtbl { qi: cb_qi, add_ref: cb_ref, release: cb_ref, on_event: cb_event };

unsafe extern "system" fn cb_qi(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() || iid.is_null() {
        return E_POINTER;
    }
    if *iid == gcore::windows::core::IUnknown::IID || *iid == IMFPMediaPlayerCallback::IID {
        *out = this;
        S_OK
    } else {
        *out = std::ptr::null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn cb_ref(_: *mut c_void) -> u32 {
    1
}

/// MFPlay delivers this on the thread that created the player (through its own hidden window).
unsafe extern "system" fn cb_event(this: *mut c_void, h: *const MFP_EVENT_HEADER) {
    if this.is_null() || h.is_null() {
        return;
    }
    let cb = &*(this as *const Callback);
    let hd = &*h;
    let ok = hd.hrEvent.is_ok();
    let playing = hd.eState == MFP_MEDIAPLAYER_STATE_PLAYING;
    let ev = match hd.eEventType {
        MFP_EVENT_TYPE_MEDIAITEM_CREATED => {
            let e = &*(h as *const MFP_MEDIAITEM_CREATED_EVENT);
            Ev::Created { item: if ok { (*e.pMediaItem).clone() } else { None }, token: e.dwUserData }
        }
        MFP_EVENT_TYPE_MEDIAITEM_SET => Ev::Set { ok },
        MFP_EVENT_TYPE_PLAYBACK_ENDED => Ev::Ended,
        MFP_EVENT_TYPE_ERROR => Ev::Error,
        // A failed Play/Pause (e.g. the decoder refused the stream) is a playback error too.
        MFP_EVENT_TYPE_PLAY if !ok => Ev::Error,
        _ => Ev::Other,
    };
    (cb.handler)(cb.owner, ev, playing);
}

// ---- PROPVARIANT helpers ----

fn pv_i64(v: i64) -> PROPVARIANT {
    let mut p = PROPVARIANT::default();
    unsafe {
        let a = &mut *p.Anonymous.Anonymous;
        a.vt = VT_I8;
        a.Anonymous.hVal = v;
    }
    p
}

fn pv_u64(p: &PROPVARIANT) -> Option<u64> {
    unsafe {
        let a = &p.Anonymous.Anonymous;
        match a.vt {
            VT_I8 | VT_UI8 => Some(a.Anonymous.uhVal),
            VT_UI4 | VT_I4 => Some(a.Anonymous.ulVal as u64),
            _ => None,
        }
    }
}

fn pv_guid(p: &PROPVARIANT) -> Option<GUID> {
    unsafe {
        let a = &p.Anonymous.Anonymous;
        if a.vt == VT_CLSID && !a.Anonymous.puuid.is_null() {
            Some(*a.Anonymous.puuid)
        } else {
            None
        }
    }
}

// ---- player ----

pub struct Player {
    p: IMFPMediaPlayer,
}

impl Player {
    /// `video` receives the picture; `owner` is passed back to `handler` with every event.
    pub unsafe fn new(video: HWND, owner: HWND, handler: Handler) -> Option<Player> {
        let cb: &'static mut Callback = Box::leak(Box::new(Callback { vtbl: &VTBL, owner, handler }));
        let cb = IMFPMediaPlayerCallback::from_raw(cb as *mut Callback as *mut c_void);
        let mut out: Option<IMFPMediaPlayer> = None;
        let r = MFPCreateMediaPlayer(gcore::windows::core::PCWSTR::null(), false, MFP_OPTION_NONE, &cb, Some(video), Some(&mut out));
        if r.is_err() {
            return None;
        }
        out.map(|p| Player { p })
    }

    /// Start opening `path` asynchronously; answers with `Ev::Created { token }`.
    pub unsafe fn open(&self, path: &str, token: usize) -> bool {
        let p = w(path);
        self.p.CreateMediaItemFromURL(pcw(&p), false, token, None).is_ok()
    }

    pub unsafe fn set_item(&self, item: &IMFPMediaItem) -> bool {
        self.p.SetMediaItem(item).is_ok()
    }

    pub unsafe fn play(&self) -> bool {
        self.p.Play().is_ok()
    }

    pub unsafe fn pause(&self) -> bool {
        self.p.Pause().is_ok()
    }

    pub unsafe fn stop(&self) {
        let _ = self.p.Stop();
    }

    /// Current position in 100 ns units.
    pub unsafe fn position(&self) -> Option<i64> {
        let v = self.p.GetPosition(&MFP_POSITIONTYPE_100NS).ok()?;
        pv_u64(&v).map(|x| x as i64)
    }

    pub unsafe fn seek(&self, t: i64) -> bool {
        let v = pv_i64(t.max(0));
        self.p.SetPosition(&MFP_POSITIONTYPE_100NS, &v).is_ok()
    }

    pub unsafe fn set_rate(&self, r: f32) -> bool {
        self.p.SetRate(r).is_ok()
    }

    pub unsafe fn set_volume(&self, v: f32, mute: bool) {
        let _ = self.p.SetVolume(v.clamp(0.0, 1.0));
        let _ = self.p.SetMute(mute);
    }

    /// Repaint the current frame (WM_PAINT / WM_SIZE of the video window).
    pub unsafe fn update_video(&self) {
        let _ = self.p.UpdateVideo();
    }

    /// Picture size corrected for the pixel aspect ratio.
    pub unsafe fn video_size(&self) -> Option<(i32, i32)> {
        let (mut sz, mut ar) = (SIZE::default(), SIZE::default());
        self.p.GetNativeVideoSize(Some(&mut sz), Some(&mut ar)).ok()?;
        let s = if ar.cx > 0 && ar.cy > 0 { ar } else { sz };
        (s.cx > 0 && s.cy > 0).then_some((s.cx, s.cy))
    }

    pub unsafe fn shutdown(&self) {
        let _ = self.p.Shutdown();
    }
}

// ---- stream description (info overlay) ----

pub struct Info {
    pub has_video: bool,
    /// 100 ns units, 0 when unknown.
    pub duration: i64,
    pub lines: Vec<String>,
}

pub fn fmt_time(t: i64) -> String {
    let s = (t.max(0) / 10_000_000) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// Human name of a Media Foundation subtype GUID (FOURCC or WAVE format tag in Data1).
fn codec_name(g: &GUID, audio: bool) -> String {
    let d = g.data1;
    let b = d.to_le_bytes();
    if b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b' ') {
        return String::from_utf8_lossy(&b).trim().to_uppercase();
    }
    if audio {
        return match d {
            0x0001 => "PCM".into(),
            0x0003 => "PCM float".into(),
            0x0055 => "MP3".into(),
            0x0050 => "MPEG audio".into(),
            0x00FF | 0x1610 | 0x1600 => "AAC".into(),
            0x0160..=0x0163 => "WMA".into(),
            0x2000 => "AC-3".into(),
            0xF1AC => "FLAC".into(),
            0x704F => "Opus".into(),
            0x6771 => "Vorbis".into(),
            0x6C61 => "ALAC".into(),
            0xA106 => "E-AC-3".into(),
            _ => format!("0x{d:04X}"),
        };
    }
    if d < 256 {
        "RGB".into()
    } else {
        format!("0x{d:08X}")
    }
}

pub unsafe fn describe(item: &IMFPMediaItem) -> Info {
    let mut info = Info { has_video: false, duration: 0, lines: Vec::new() };
    let mut hv = gcore::windows::core::BOOL(0);
    let mut sel = gcore::windows::core::BOOL(0);
    if item.HasVideo(Some(&mut hv), Some(&mut sel)).is_ok() {
        info.has_video = hv.as_bool() && sel.as_bool();
    }
    if let Ok(d) = item.GetDuration(&MFP_POSITIONTYPE_100NS) {
        info.duration = pv_u64(&d).unwrap_or(0) as i64;
    }
    let attr = |i: u32, k: &GUID| item.GetStreamAttribute(i, k).ok();
    let num = |i: u32, k: &GUID| attr(i, k).and_then(|v| pv_u64(&v));
    for i in 0..item.GetNumberOfStreams().unwrap_or(0).min(16) {
        let Some(major) = attr(i, &MF_MT_MAJOR_TYPE).and_then(|v| pv_guid(&v)) else { continue };
        let sub = attr(i, &MF_MT_SUBTYPE).and_then(|v| pv_guid(&v));
        if major == MFMediaType_Video {
            let mut s = format!("Video: {}", sub.map(|g| codec_name(&g, false)).unwrap_or_default());
            if let Some(fs) = num(i, &MF_MT_FRAME_SIZE) {
                s += &format!("  {}x{}", fs >> 32, fs & 0xffff_ffff);
            }
            if let Some(fr) = num(i, &MF_MT_FRAME_RATE) {
                let (n, d) = (fr >> 32, fr & 0xffff_ffff);
                if n > 0 && d > 0 {
                    let fps = n as f64 / d as f64;
                    s += &format!("  {} fps", (fps * 100.0).round() / 100.0);
                }
            }
            if let Some(br) = num(i, &MF_MT_AVG_BITRATE).filter(|b| *b > 0) {
                s += &format!("  {} kbps", br / 1000);
            }
            info.lines.push(s);
        } else if major == MFMediaType_Audio {
            let mut s = format!("Audio: {}", sub.map(|g| codec_name(&g, true)).unwrap_or_default());
            if let Some(hz) = num(i, &MF_MT_AUDIO_SAMPLES_PER_SECOND) {
                s += &format!("  {hz} Hz");
            }
            if let Some(ch) = num(i, &MF_MT_AUDIO_NUM_CHANNELS) {
                s += &format!("  {ch} ch");
            }
            let br = num(i, &MF_MT_AUDIO_AVG_BYTES_PER_SECOND).map(|b| b * 8).or_else(|| num(i, &MF_MT_AVG_BITRATE));
            if let Some(br) = br.filter(|b| *b > 0) {
                s += &format!("  {} kbps", br / 1000);
            }
            info.lines.push(s);
        }
    }
    if info.duration > 0 {
        info.lines.push(format!("Duration: {}", fmt_time(info.duration)));
    }
    info
}
