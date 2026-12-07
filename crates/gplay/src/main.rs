#![windows_subsystem = "windows"]
//! gplay: music and video player for the Gopher shell suite.
//!
//! Decoding and rendering are done by Media Foundation (MFPlay -> EVR, DXVA hardware decode);
//! this process only draws a small GDI control bar. Timers run only while something is
//! playing *and* the bar is visible; paused or minimized, the process is idle.
mod bar;
mod meta;
mod player;
mod playlist;

use std::ffi::c_void;

use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::Media::MediaFoundation::IMFPMediaItem;
use gcore::windows::Win32::System::Com::*;
use gcore::windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED};
use gcore::windows::Win32::System::SystemInformation::GetTickCount;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::Shell::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{client, fill, hi, lo, pcw, pt_in, rect, rgb, sc, text, Paint};

use bar::{Hit, BAR_H};
use player::{Ev, Player};
use playlist::{file_name, Loop, Playlist};

const CLASS: &str = "GopherPlay";
const VIDEO_CLASS: &str = "GopherPlayVideo";
const BAR_CLASS: &str = "GopherPlayBar";
const OSD_CLASS: &str = "GopherPlayOsd";

const BG: COLORREF = rgb(18, 18, 18);
const BAR: COLORREF = rgb(31, 31, 31);
const PANEL: COLORREF = rgb(25, 25, 25);
const TEXT: COLORREF = rgb(240, 240, 240);
const DIM: COLORREF = rgb(150, 150, 150);
const HOVER: COLORREF = rgb(58, 58, 58);
const TRACK: COLORREF = rgb(85, 85, 85);

const T_POS: usize = 1; // position refresh while playing with the bar visible
const T_HIDE: usize = 2; // auto-hide of the bar over video
const T_SKIP: usize = 3; // skip an unplayable file
const T_OSD: usize = 4; // transient on-screen text

const PANEL_W: i32 = 280;
const ROW_H: i32 = 30;
const HEAD_H: i32 = 40;
const SEC: i64 = 10_000_000;

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    None,
    Seek,
    Vol,
}

struct App {
    hwnd: HWND,
    video: HWND,
    bar: HWND,
    osd: HWND,
    player: Option<Player>,
    list: Playlist,

    // loading pipeline: open (async) -> Created -> SetMediaItem -> Set -> play
    item: Option<IMFPMediaItem>,
    pending: Option<IMFPMediaItem>,
    setting: bool,
    gen: usize,
    set_gen: usize,

    loaded: bool,
    has_video: bool,
    playing: bool,
    err: bool,
    fails: usize,
    dur: i64,
    pos: i64,
    seek_to: Option<(i64, u32)>,
    volume: f32,
    muted: bool,
    rate: f32,

    meta: meta::Meta,
    info: Vec<String>,
    show_info: bool,
    osd_text: String,
    show_list: bool,
    list_scroll: i32,

    fullscreen: bool,
    saved: WINDOWPLACEMENT,
    /// 0 = not auto-sized yet, 1 = sized for audio, 2 = sized for video.
    sized: u8,
    bar_shown: bool,
    cursor_hidden: bool,
    last_mouse: POINT,
    ticking: bool,
    exec_on: bool,

    hover: Hit,
    drag: Drag,
    drag_pos: i64,
    bar_tracking: bool,

    f_ui: HFONT,
    f_small: HFONT,
    f_title: HFONT,
    f_icon: HFONT,
    f_big: HFONT,
}

unsafe fn on_player_event(hwnd: HWND, ev: Ev, playing: bool) {
    if let Some(a) = gcore::state::<App>(hwnd) {
        a.on_event(ev, playing);
    }
}

impl App {
    unsafe fn make_fonts(&mut self) {
        for f in [self.f_ui, self.f_small, self.f_title, self.f_icon, self.f_big] {
            if !f.is_invalid() {
                let _ = DeleteObject(f.into());
            }
        }
        let s = |v: i32| sc(self.hwnd, v);
        self.f_ui = gcore::font(s(15), 400, gcore::UI_FACE);
        self.f_small = gcore::font(s(13), 400, gcore::UI_FACE);
        self.f_title = gcore::font(s(22), 600, gcore::UI_FACE);
        self.f_icon = gcore::font(s(16), 400, gcore::ICON_FACE);
        self.f_big = gcore::font(s(64), 400, gcore::ICON_FACE);
    }

    fn s(&self, v: i32) -> i32 {
        sc(self.hwnd, v)
    }

    fn panel_w(&self, w: i32) -> i32 {
        if self.show_list {
            self.s(PANEL_W).min(w / 2)
        } else {
            0
        }
    }

    // ---------- layout ----------

    unsafe fn layout(&mut self) {
        let rc = client(self.hwnd);
        let bh = self.s(BAR_H);
        let pw = self.panel_w(rc.right);
        // Explicit z-order, bottom to top: video, bar, on-screen text. (Creation order alone
        // left the video on top, which hid the bar behind the picture.)
        let _ = SetWindowPos(self.bar, Some(HWND_TOP), 0, rc.bottom - bh, rc.right, bh, SWP_NOACTIVATE);
        let _ = SetWindowPos(self.osd, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        if self.has_video {
            // The bar overlays the bottom of the picture (it auto-hides), so the video keeps its size.
            let _ = SetWindowPos(self.video, Some(HWND_BOTTOM), 0, 0, rc.right - pw, rc.bottom, SWP_NOACTIVATE);
        }
        let _ = ShowWindow(self.video, if self.has_video { SW_SHOWNA } else { SW_HIDE });
        let _ = InvalidateRect(Some(self.hwnd), None, false);
    }

    /// Reconcile timers, display-sleep request and bar visibility with the playback state.
    unsafe fn sync(&mut self) {
        let h = Some(self.hwnd);
        let want = self.playing && self.has_video;
        if want != self.exec_on {
            self.exec_on = want;
            SetThreadExecutionState(if want { ES_CONTINUOUS | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS });
        }
        if want {
            if self.bar_shown {
                SetTimer(h, T_HIDE, 2000, None);
            }
        } else {
            let _ = KillTimer(h, T_HIDE);
            self.cursor_hidden = false;
            if !self.bar_shown {
                self.bar_shown = true;
                let _ = ShowWindow(self.bar, SW_SHOWNA);
            }
        }
        if self.bar_shown {
            self.refresh_pos();
        }
        let tick = self.playing && self.bar_shown && !IsIconic(self.hwnd).as_bool();
        if tick != self.ticking {
            self.ticking = tick;
            if tick {
                SetTimer(h, T_POS, 500, None);
            } else {
                let _ = KillTimer(h, T_POS);
            }
        }
        let _ = InvalidateRect(Some(self.bar), None, false);
    }

    unsafe fn set_bar(&mut self, show: bool) {
        if show != self.bar_shown {
            self.bar_shown = show;
            let _ = ShowWindow(self.bar, if show { SW_SHOWNA } else { SW_HIDE });
        }
        self.cursor_hidden = !show && self.fullscreen;
        if self.cursor_hidden {
            SetCursor(None);
        }
        self.sync();
    }

    unsafe fn mouse_activity(&mut self) {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        if pt == self.last_mouse {
            return; // synthetic move (a window appeared or vanished under the cursor)
        }
        self.last_mouse = pt;
        self.cursor_hidden = false;
        if !self.bar_shown {
            self.set_bar(true);
        } else if self.playing && self.has_video {
            SetTimer(Some(self.hwnd), T_HIDE, 2000, None);
        }
    }

    unsafe fn on_timer(&mut self, id: usize) {
        let h = Some(self.hwnd);
        match id {
            T_POS => {
                self.refresh_pos();
                let _ = InvalidateRect(Some(self.bar), Some(&self.bar_seek_row()), false);
            }
            T_HIDE => {
                if !(self.playing && self.has_video) {
                    let _ = KillTimer(h, T_HIDE);
                } else if self.drag == Drag::None {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    if WindowFromPoint(pt) != self.bar {
                        let _ = KillTimer(h, T_HIDE);
                        self.last_mouse = pt;
                        self.set_bar(false);
                    }
                }
            }
            T_SKIP => {
                let _ = KillTimer(h, T_SKIP);
                if self.err && self.list.step(1) {
                    self.play_current();
                }
            }
            T_OSD => {
                let _ = KillTimer(h, T_OSD);
                self.osd_text.clear();
                self.update_osd();
            }
            _ => {}
        }
    }

    // ---------- loading ----------

    unsafe fn open_paths(&mut self, paths: &[String]) {
        let (items, start) = playlist::build(paths);
        if items.is_empty() {
            return;
        }
        self.list.set(items, start);
        self.fails = 0;
        self.play_current();
    }

    unsafe fn play_current(&mut self) {
        let _ = KillTimer(Some(self.hwnd), T_SKIP);
        let Some(path) = self.list.cur_path().map(str::to_string) else { return };
        self.gen = self.gen.wrapping_add(1);
        self.err = false;
        let title = gcore::w(&format!("{} - Player", file_name(&path)));
        let _ = SetWindowTextW(self.hwnd, pcw(&title));
        self.scroll_to_current();
        let ok = match &self.player {
            Some(p) => p.open(&path, self.gen),
            None => false,
        };
        if !ok {
            self.fail();
        }
        let _ = InvalidateRect(Some(self.hwnd), None, false);
    }

    unsafe fn set_item(&mut self, item: IMFPMediaItem) {
        self.setting = true;
        self.set_gen = self.gen;
        let ok = match &self.player {
            Some(p) => p.set_item(&item),
            None => false,
        };
        if ok {
            self.item = Some(item);
        } else {
            self.setting = false;
            self.fail();
        }
    }

    unsafe fn on_event(&mut self, ev: Ev, playing: bool) {
        match ev {
            Ev::Created { item, token } => {
                if token != self.gen {
                    return; // superseded by a newer open
                }
                match item {
                    None => self.fail(),
                    Some(it) if self.setting => self.pending = Some(it),
                    Some(it) => self.set_item(it),
                }
            }
            Ev::Set { ok } => {
                self.setting = false;
                if let Some(it) = self.pending.take() {
                    self.set_item(it);
                } else if self.set_gen != self.gen {
                    // a newer file is still opening; its Created event will follow
                } else if ok {
                    self.ready();
                } else {
                    self.fail();
                }
            }
            Ev::Ended => {
                self.playing = false;
                self.pos = self.dur;
                if self.list.loop_mode == Loop::One {
                    if let Some(p) = &self.player {
                        self.playing = p.play();
                    }
                } else if self.list.step(1) {
                    self.play_current();
                }
                self.sync();
            }
            Ev::Error => {
                if !self.err && !self.setting {
                    self.fail();
                }
            }
            Ev::Other => {
                if self.loaded && self.playing != playing {
                    self.playing = playing;
                    self.sync();
                }
            }
        }
    }

    /// The current item is on the player: read what it is and start playing.
    unsafe fn ready(&mut self) {
        let (Some(item), Some(path)) = (self.item.clone(), self.list.cur_path().map(str::to_string)) else { return };
        let info = player::describe(&item);
        self.loaded = true;
        self.err = false;
        self.fails = 0;
        self.dur = info.duration;
        self.pos = 0;
        self.seek_to = None;
        self.has_video = info.has_video;
        self.info = info.lines;
        self.info.insert(0, file_name(&path).to_string());
        self.meta.clear();
        if !self.has_video {
            self.meta = meta::read(&item, &path, self.s(320));
        }
        if self.meta.title.is_empty() {
            let name = file_name(&path);
            self.meta.title = name.rsplit_once('.').map(|x| x.0).unwrap_or(name).to_string();
        }
        if let Some(p) = &self.player {
            p.set_volume(self.volume, self.muted);
            if (self.rate - 1.0).abs() > 0.01 && !p.set_rate(self.rate) {
                self.rate = 1.0;
            }
        }
        self.autosize();
        self.layout();
        if let Some(p) = &self.player {
            self.playing = p.play();
        }
        self.sync();
        self.update_osd();
    }

    /// "Can't play this file"; in a playlist, move on after a moment.
    unsafe fn fail(&mut self) {
        if let Some(p) = &self.player {
            p.stop();
        }
        self.err = true;
        self.loaded = false;
        self.playing = false;
        self.has_video = false;
        self.item = None;
        self.dur = 0;
        self.pos = 0;
        self.info.clear();
        self.meta.clear();
        self.fails += 1;
        self.layout();
        self.sync();
        self.update_osd();
        // Stop once every file of the list has failed in a row.
        if self.player.is_some() && self.fails < self.list.items.len() {
            SetTimer(Some(self.hwnd), T_SKIP, 1200, None);
        }
    }

    /// First file of a kind: compact window for music, picture-shaped window for video.
    unsafe fn autosize(&mut self) {
        let kind = if self.has_video { 2 } else { 1 };
        let h = self.hwnd;
        if kind == self.sized || self.fullscreen || IsZoomed(h).as_bool() || IsIconic(h).as_bool() {
            return;
        }
        self.sized = kind;
        let (mut cw, mut ch) = if self.has_video {
            let (vw, vh) = self.player.as_ref().and_then(|p| p.video_size()).unwrap_or((16, 9));
            let cw = self.s(960);
            (cw, (cw as i64 * vh as i64 / vw as i64) as i32)
        } else {
            (self.s(480) + self.panel_w(i32::MAX), self.s(560))
        };
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mut wr = RECT::default();
        if !GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() || GetWindowRect(h, &mut wr).is_err() {
            return;
        }
        let wa = mi.rcWork;
        let (mw, mh) = ((wa.right - wa.left) * 85 / 100, (wa.bottom - wa.top) * 85 / 100);
        if cw > mw {
            ch = ch * mw / cw;
            cw = mw;
        }
        if ch > mh {
            cw = cw * mh / ch;
            ch = mh;
        }
        let mut r = rect(0, 0, cw.max(self.s(360)), ch.max(self.s(200)));
        let _ = AdjustWindowRectEx(&mut r, WS_OVERLAPPEDWINDOW, false, WINDOW_EX_STYLE(0));
        let (w, hgt) = (r.right - r.left, r.bottom - r.top);
        let x = ((wr.left + wr.right - w) / 2).min(wa.right - w).max(wa.left);
        let y = ((wr.top + wr.bottom - hgt) / 2).min(wa.bottom - hgt).max(wa.top);
        let _ = SetWindowPos(h, None, x, y, w, hgt, SWP_NOZORDER | SWP_NOACTIVATE);
    }

    // ---------- transport ----------

    unsafe fn toggle_play(&mut self) {
        if !self.loaded {
            if self.err || self.list.items.is_empty() {
                return;
            }
            return self.play_current();
        }
        if let Some(p) = &self.player {
            if self.playing {
                if p.pause() {
                    self.playing = false;
                }
            } else {
                self.playing = p.play();
            }
        }
        self.sync();
        self.osd(if self.playing { "Play" } else { "Pause" }.into());
    }

    unsafe fn stop(&mut self) {
        if let Some(p) = &self.player {
            p.stop();
        }
        self.playing = false;
        self.pos = 0;
        self.seek_to = None;
        self.sync();
    }

    unsafe fn step(&mut self, dir: i32) {
        if self.list.step(dir) {
            self.fails = 0;
            self.play_current();
        }
    }

    unsafe fn refresh_pos(&mut self) {
        // Right after a seek the engine still reports the old position; keep the target.
        if let Some((_, at)) = self.seek_to {
            if GetTickCount().wrapping_sub(at) < 700 {
                return;
            }
            self.seek_to = None;
        }
        if !self.loaded {
            return;
        }
        if let Some(t) = self.player.as_ref().and_then(|p| p.position()) {
            self.pos = t;
        }
    }

    unsafe fn seek_abs(&mut self, t: i64) {
        if !self.loaded || self.dur <= 0 {
            return;
        }
        let t = t.clamp(0, (self.dur - SEC / 2).max(0));
        if let Some(p) = &self.player {
            if p.seek(t) {
                self.seek_to = Some((t, GetTickCount()));
                self.pos = t;
            }
        }
        let _ = InvalidateRect(Some(self.bar), Some(&self.bar_seek_row()), false);
        self.osd(format!("{} / {}", player::fmt_time(self.pos), player::fmt_time(self.dur)));
    }

    unsafe fn seek_rel(&mut self, secs: i64) {
        self.refresh_pos();
        self.seek_abs(self.pos + secs * SEC);
    }

    unsafe fn set_volume(&mut self, v: f32) {
        self.volume = v.clamp(0.0, 1.0);
        self.muted = false;
        self.apply_volume();
        self.osd(format!("Volume {}%", (self.volume * 100.0).round() as i32));
    }

    unsafe fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        self.apply_volume();
        self.osd(if self.muted { "Muted" } else { "Unmuted" }.into());
    }

    unsafe fn apply_volume(&mut self) {
        if let Some(p) = &self.player {
            p.set_volume(self.volume, self.muted);
        }
        let _ = InvalidateRect(Some(self.bar), None, false);
    }

    unsafe fn change_rate(&mut self, d: f32) {
        let r = (self.rate + d).clamp(0.25, 4.0);
        let ok = match &self.player {
            Some(p) if self.loaded => p.set_rate(r),
            _ => true,
        };
        if ok {
            self.rate = r;
            self.osd(format!("Speed {r:.2}x"));
        } else {
            self.osd("Speed not supported".into());
        }
        let _ = InvalidateRect(Some(self.bar), None, false);
    }

    unsafe fn cycle_loop(&mut self) {
        self.list.loop_mode = match self.list.loop_mode {
            Loop::Off => Loop::One,
            Loop::One => Loop::All,
            Loop::All => Loop::Off,
        };
        let _ = InvalidateRect(Some(self.bar), None, false);
        self.osd(
            match self.list.loop_mode {
                Loop::Off => "Loop: off",
                Loop::One => "Loop: one",
                Loop::All => "Loop: all",
            }
            .into(),
        );
    }

    unsafe fn toggle_shuffle(&mut self) {
        let on = !self.list.shuffle;
        self.list.set_shuffle(on);
        let _ = InvalidateRect(Some(self.bar), None, false);
        self.osd(if on { "Shuffle: on" } else { "Shuffle: off" }.into());
    }

    // ---------- window modes ----------

    unsafe fn toggle_list(&mut self) {
        self.show_list = !self.show_list;
        let h = self.hwnd;
        let mut r = RECT::default();
        // A normal window grows/shrinks by the panel width so the content keeps its size.
        if !self.fullscreen && !IsZoomed(h).as_bool() && GetWindowRect(h, &mut r).is_ok() {
            let d = if self.show_list { self.s(PANEL_W) } else { -self.s(PANEL_W) };
            let w = (r.right - r.left + d).max(self.s(360));
            let _ = SetWindowPos(h, None, 0, 0, w, r.bottom - r.top, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        self.scroll_to_current();
        self.layout();
        let _ = InvalidateRect(Some(self.bar), None, false);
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
            let _ = SetWindowPos(h, Some(HWND_TOP), m.left, m.top, m.right - m.left, m.bottom - m.top, SWP_FRAMECHANGED | SWP_NOOWNERZORDER);
        } else {
            self.fullscreen = false;
            SetWindowLongPtrW(h, GWL_STYLE, style | frame);
            let _ = SetWindowPlacement(h, &self.saved);
            let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOOWNERZORDER);
        }
        self.set_bar(true);
    }

    /// Gopher's own chooser; the system dialog only when gfiles.exe is not installed.
    unsafe fn open_dialog(&mut self) {
        let exts = playlist::AUDIO_EXTS.iter().chain(playlist::VIDEO_EXTS).map(|e| format!("*.{e}")).collect::<Vec<_>>();
        let dir = self
            .list
            .cur_path()
            .and_then(|p| std::path::Path::new(p).parent())
            .map(|d| d.to_string_lossy().into_owned())
            .unwrap_or_default();
        match gcore::pick_files(Some(self.hwnd), false, &dir, &exts.join(";")) {
            gcore::Pick::Chosen(paths) => self.open_paths(&paths),
            gcore::Pick::Cancelled => {}
            gcore::Pick::Unavailable => self.system_open_dialog(),
        }
    }

    unsafe fn system_open_dialog(&mut self) {
        let Ok(dlg) = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) else { return };
        let exts = playlist::AUDIO_EXTS.iter().chain(playlist::VIDEO_EXTS).map(|e| format!("*.{e}")).collect::<Vec<_>>();
        let spec = gcore::w(&exts.join(";"));
        let types = [
            Common::COMDLG_FILTERSPEC { pszName: gcore::windows::core::w!("Media files"), pszSpec: pcw(&spec) },
            Common::COMDLG_FILTERSPEC { pszName: gcore::windows::core::w!("All files"), pszSpec: gcore::windows::core::w!("*.*") },
        ];
        let _ = dlg.SetFileTypes(&types);
        if let Ok(o) = dlg.GetOptions() {
            let _ = dlg.SetOptions(o | FOS_ALLOWMULTISELECT | FOS_FILEMUSTEXIST);
        }
        if dlg.Show(Some(self.hwnd)).is_err() {
            return; // cancelled
        }
        let Ok(res) = dlg.GetResults() else { return };
        let mut paths = Vec::new();
        for i in 0..res.GetCount().unwrap_or(0) {
            let Ok(it) = res.GetItemAt(i) else { continue };
            if let Ok(p) = it.GetDisplayName(SIGDN_FILESYSPATH) {
                paths.push(gcore::from_pw(p.0));
                CoTaskMemFree(Some(p.0 as *const c_void));
            }
        }
        self.open_paths(&paths);
    }

    // ---------- on-screen text ----------

    /// Transient text over the picture (the bar already shows it for music).
    unsafe fn osd(&mut self, s: String) {
        if !self.has_video {
            return;
        }
        self.osd_text = s;
        SetTimer(Some(self.hwnd), T_OSD, 1500, None);
        self.update_osd();
    }

    fn osd_lines(&self) -> Vec<&str> {
        let mut v: Vec<&str> = Vec::new();
        if self.show_info {
            v.extend(self.info.iter().map(String::as_str));
        }
        if !self.osd_text.is_empty() {
            v.push(&self.osd_text);
        }
        v
    }

    unsafe fn update_osd(&mut self) {
        let lines = self.osd_lines();
        if lines.is_empty() {
            let _ = ShowWindow(self.osd, SW_HIDE);
            return;
        }
        let dc = GetDC(Some(self.osd));
        let old = SelectObject(dc, self.f_ui.into());
        let mut w = 0;
        for l in &lines {
            let u: Vec<u16> = l.encode_utf16().collect();
            let mut sz = SIZE::default();
            if !u.is_empty() && GetTextExtentPoint32W(dc, &u, &mut sz).as_bool() {
                w = w.max(sz.cx);
            }
        }
        SelectObject(dc, old);
        ReleaseDC(Some(self.osd), dc);
        let m = self.s(12);
        let max_w = (client(self.hwnd).right - 2 * m).max(self.s(80));
        let (w, h) = ((w + self.s(20)).min(max_w), lines.len() as i32 * self.s(22) + self.s(12));
        let _ = SetWindowPos(self.osd, Some(HWND_TOP), m, m, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let _ = InvalidateRect(Some(self.osd), None, false);
    }

    unsafe fn paint_osd(&self) {
        let p = Paint::begin(self.osd);
        fill(p.dc, &p.rc, rgb(28, 28, 28));
        let old = SelectObject(p.dc, self.f_ui.into());
        let (lh, pad) = (self.s(22), self.s(10));
        for (i, l) in self.osd_lines().iter().enumerate() {
            let y = self.s(6) + i as i32 * lh;
            let r = rect(pad, y, p.rc.right - pad, y + lh);
            text(p.dc, l, &r, if i == 0 { TEXT } else { rgb(200, 200, 200) }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        }
        SelectObject(p.dc, old);
    }

    // ---------- painting ----------

    unsafe fn paint(&self) {
        let p = Paint::begin(self.hwnd);
        let dc = p.dc;
        fill(dc, &p.rc, BG);
        let pw = self.panel_w(p.rc.right);
        let bh = self.s(BAR_H);
        if !self.has_video {
            self.paint_content(dc, rect(0, 0, p.rc.right - pw, p.rc.bottom - bh));
        }
        if pw > 0 {
            self.paint_list(dc, rect(p.rc.right - pw, 0, p.rc.right, p.rc.bottom - bh));
        }
    }

    unsafe fn paint_content(&self, dc: HDC, r: RECT) {
        let center = DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let pad = self.s(16);
        let line = |y: i32, hh: i32| rect(r.left + pad, y, r.right - pad, y + hh);
        let old = SelectObject(dc, self.f_ui.into());
        if !self.loaded {
            // empty window, error, or the short moment while a file opens
            let (glyph, l1, l2) = if self.err {
                ("\u{E783}", "Can't play this file", self.list.cur_path().map(file_name).unwrap_or(""))
            } else if self.list.items.is_empty() {
                ("\u{E8D6}", "Drop a file here or press Ctrl+O", "")
            } else {
                ("\u{E8D6}", self.list.cur_path().map(file_name).unwrap_or(""), "")
            };
            let top = r.top + (h - self.s(150)) / 2;
            SelectObject(dc, self.f_big.into());
            text(dc, glyph, &line(top, self.s(80)), TRACK, center);
            SelectObject(dc, self.f_ui.into());
            text(dc, l1, &line(top + self.s(96), self.s(24)), TEXT, center);
            text(dc, l2, &line(top + self.s(122), self.s(24)), DIM, center);
        } else {
            let text_h = self.s(96);
            let cover = (w - 2 * self.s(32)).min(h - text_h - 2 * self.s(16)).min(self.s(320));
            let show_cover = cover >= self.s(64);
            let total = text_h + if show_cover { cover + self.s(16) } else { 0 };
            let mut y = r.top + (h - total) / 2;
            if show_cover {
                let x = r.left + (w - cover) / 2;
                let cr = rect(x, y, x + cover, y + cover);
                if self.meta.cover.is_invalid() || !meta::draw_cover(dc, self.meta.cover, &cr) {
                    fill(dc, &cr, rgb(34, 34, 34));
                    SelectObject(dc, self.f_big.into());
                    text(dc, "\u{E8D6}", &cr, TRACK, center);
                }
                y += cover + self.s(16);
            }
            SelectObject(dc, self.f_title.into());
            text(dc, &self.meta.title, &line(y, self.s(36)), TEXT, center);
            SelectObject(dc, self.f_ui.into());
            text(dc, &self.meta.artist, &line(y + self.s(40), self.s(24)), DIM, center);
            text(dc, &self.meta.album, &line(y + self.s(64), self.s(24)), DIM, center);
        }
        SelectObject(dc, old);
    }

    fn list_rows(&self) -> i32 {
        let h = client(self.hwnd).bottom - self.s(BAR_H) - self.s(HEAD_H);
        (h / self.s(ROW_H)).max(1)
    }

    fn scroll_to_current(&mut self) {
        let (cur, rows) = (self.list.cur() as i32, self.list_rows());
        if cur < self.list_scroll {
            self.list_scroll = cur;
        } else if cur >= self.list_scroll + rows {
            self.list_scroll = cur - rows + 1;
        }
        self.clamp_scroll();
    }

    fn clamp_scroll(&mut self) {
        let max = (self.list.items.len() as i32 - self.list_rows()).max(0);
        self.list_scroll = self.list_scroll.clamp(0, max);
    }

    unsafe fn paint_list(&self, dc: HDC, r: RECT) {
        let fmt = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
        fill(dc, &rect(r.left, r.top, r.right, client(self.hwnd).bottom), PANEL);
        let old = SelectObject(dc, self.f_ui.into());
        let pad = self.s(14);
        let head = rect(r.left + pad, r.top, r.right - pad, r.top + self.s(HEAD_H));
        text(dc, &format!("Playlist  ({})", self.list.items.len()), &head, DIM, fmt);
        let acc = gcore::accent();
        let (rh, cur) = (self.s(ROW_H), self.list.cur());
        let mut y = head.bottom;
        for (i, path) in self.list.items.iter().enumerate().skip(self.list_scroll.max(0) as usize) {
            if y + rh > r.bottom {
                break;
            }
            let row = rect(r.left, y, r.right, y + rh);
            let is_cur = i == cur && (self.loaded || self.err || self.gen > 0);
            if is_cur {
                fill(dc, &row, gcore::blend(PANEL, acc, 70));
                fill(dc, &rect(r.left, y, r.left + self.s(3), y + rh), acc);
            }
            let tr = rect(r.left + pad, y, r.right - self.s(8), y + rh);
            text(dc, file_name(path), &tr, if is_cur { TEXT } else { rgb(200, 200, 200) }, fmt);
            y += rh;
        }
        SelectObject(dc, old);
    }

    /// Playlist row under a client point, if any.
    fn list_row_at(&self, x: i32, y: i32) -> Option<usize> {
        let rc = client(self.hwnd);
        let pw = self.panel_w(rc.right);
        let top = self.s(HEAD_H);
        if pw == 0 || x < rc.right - pw || y < top || y >= rc.bottom - self.s(BAR_H) {
            return None;
        }
        let i = (y - top) / self.s(ROW_H) + self.list_scroll;
        (i >= 0 && (i as usize) < self.list.items.len()).then_some(i as usize)
    }

    fn in_panel(&self, x: i32) -> bool {
        let rc = client(self.hwnd);
        let pw = self.panel_w(rc.right);
        pw > 0 && x >= rc.right - pw
    }

    // ---------- input ----------

    unsafe fn on_key(&mut self, vk: u32) {
        let down = |k: VIRTUAL_KEY| GetKeyState(k.0 as i32) < 0;
        let (shift, ctrl) = (down(VK_SHIFT), down(VK_CONTROL));
        let k = VIRTUAL_KEY(vk as u16);
        let big = if shift { 30 } else { 5 };
        match k {
            VK_SPACE => self.toggle_play(),
            VK_LEFT => self.seek_rel(-big),
            VK_RIGHT => self.seek_rel(big),
            VK_UP => self.set_volume(self.volume + 0.05),
            VK_DOWN => self.set_volume(self.volume - 0.05),
            VK_NEXT => self.step(1),
            VK_PRIOR => self.step(-1),
            VK_HOME => self.seek_abs(0),
            VK_OEM_4 => self.change_rate(-0.25),
            VK_OEM_6 => self.change_rate(0.25),
            VK_F11 => self.toggle_fullscreen(),
            VK_ESCAPE => {
                if self.fullscreen {
                    self.toggle_fullscreen();
                }
            }
            VK_TAB => self.toggle_list(),
            _ if ctrl => {
                if vk == 'O' as u32 {
                    self.open_dialog();
                }
            }
            _ => match vk as u8 {
                b'M' => self.toggle_mute(),
                b'N' => self.step(1),
                b'P' => self.step(-1),
                b'L' => self.cycle_loop(),
                b'S' => self.toggle_shuffle(),
                b'F' => self.toggle_fullscreen(),
                b'I' => {
                    self.show_info = !self.show_info;
                    self.update_osd();
                }
                _ => {}
            },
        }
    }

    /// WM_APPCOMMAND media keys. Returns true when handled.
    unsafe fn on_appcommand(&mut self, cmd: u32) -> bool {
        // APPCOMMAND_* values (winuser.h); the typed constants live in a feature we don't enable.
        match cmd {
            14 => self.toggle_play(), // MEDIA_PLAY_PAUSE
            46 => {
                if !self.playing {
                    self.toggle_play(); // MEDIA_PLAY
                }
            }
            47 => {
                if self.playing {
                    self.toggle_play(); // MEDIA_PAUSE
                }
            }
            13 => self.stop(),   // MEDIA_STOP
            11 => self.step(1),  // MEDIA_NEXTTRACK
            12 => self.step(-1), // MEDIA_PREVIOUSTRACK
            30 => self.open_dialog(), // OPEN
            _ => return false,
        }
        true
    }

    unsafe fn on_wheel(&mut self, delta: i32, sx: i32, sy: i32) {
        let mut pt = POINT { x: sx, y: sy };
        let _ = ScreenToClient(self.hwnd, &mut pt);
        if self.in_panel(pt.x) && pt_in(&client(self.hwnd), pt.x, pt.y) {
            self.list_scroll -= delta.signum() * 3;
            self.clamp_scroll();
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        } else {
            self.set_volume(self.volume + 0.05 * delta.signum() as f32);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(a) = gcore::state::<App>(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
    match msg {
        WM_PAINT => a.paint(),
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => {
            if wp.0 as u32 != SIZE_MINIMIZED {
                a.clamp_scroll();
                a.layout();
                if !a.osd_lines().is_empty() {
                    a.update_osd();
                }
            }
            a.sync();
        }
        WM_GETMINMAXINFO => {
            let m = &mut *(lp.0 as *mut MINMAXINFO);
            m.ptMinTrackSize = POINT { x: sc(hwnd, 360), y: sc(hwnd, 240) };
        }
        WM_KEYDOWN => a.on_key(wp.0 as u32),
        WM_MOUSEMOVE => a.mouse_activity(),
        WM_MOUSEWHEEL => a.on_wheel(hi(wp.0 as isize), lo(lp.0), hi(lp.0)),
        WM_LBUTTONDBLCLK => {
            let (x, y) = (lo(lp.0), hi(lp.0));
            if let Some(i) = a.list_row_at(x, y) {
                a.list.jump(i);
                a.fails = 0;
                a.play_current();
            } else if !a.in_panel(x) {
                a.toggle_fullscreen();
            }
        }
        WM_TIMER => a.on_timer(wp.0),
        WM_APPCOMMAND => {
            if a.on_appcommand(((lp.0 >> 16) & 0xfff) as u32) {
                return LRESULT(1);
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_DROPFILES => {
            let drop = HDROP(wp.0 as *mut c_void);
            let n = DragQueryFileW(drop, u32::MAX, None);
            let mut paths = Vec::new();
            for i in 0..n {
                let mut buf = [0u16; 1024];
                if DragQueryFileW(drop, i, Some(&mut buf)) > 0 {
                    paths.push(gcore::from_w(&buf));
                }
            }
            DragFinish(drop);
            let _ = SetForegroundWindow(hwnd);
            a.open_paths(&paths);
        }
        WM_DPICHANGED => {
            a.make_fonts();
            let r = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        WM_DESTROY => {
            for t in [T_POS, T_HIDE, T_SKIP, T_OSD] {
                let _ = KillTimer(Some(hwnd), t);
            }
            for h in [a.video, a.bar, a.osd, hwnd] {
                gcore::set_state::<App>(h, std::ptr::null_mut());
            }
            let app = Box::from_raw(a as *mut App);
            if let Some(p) = &app.player {
                p.shutdown();
            }
            SetThreadExecutionState(ES_CONTINUOUS);
            let mut app = app;
            app.meta.clear();
            drop(app);
            PostQuitMessage(0);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

/// The window Media Foundation renders into. All repainting goes through the engine.
unsafe extern "system" fn video_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(a) = gcore::state::<App>(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            match &a.player {
                Some(p) if a.loaded && a.has_video => p.update_video(),
                _ => fill(dc, &ps.rcPaint, rgb(0, 0, 0)),
            }
            let _ = EndPaint(hwnd, &ps);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => {
            if let Some(p) = &a.player {
                p.update_video();
            }
        }
        WM_MOUSEMOVE => a.mouse_activity(),
        WM_LBUTTONDBLCLK => a.toggle_fullscreen(),
        WM_SETCURSOR if a.cursor_hidden => {
            SetCursor(None);
            return LRESULT(1);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe extern "system" fn osd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(a) = gcore::state::<App>(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
    match msg {
        WM_PAINT => a.paint_osd(),
        WM_ERASEBKGND => return LRESULT(1),
        // clicks and moves go to the video underneath
        WM_NCHITTEST => return LRESULT(HTTRANSPARENT as isize),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

fn main() {
    let (mut mute, mut info, mut list) = (false, false, false);
    let mut args: Vec<String> = Vec::new();
    for a in std::env::args_os().skip(1) {
        let a = a.to_string_lossy().into_owned();
        // hidden switches, used by tests: start silent / with the info overlay / with the playlist
        if a == "--mute" {
            mute = true;
        } else if a == "--info" {
            info = true;
        } else if a == "--list" {
            list = true;
        } else {
            args.push(a);
        }
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        gcore::register_class(CLASS, wndproc, CS_DBLCLKS);
        gcore::register_class(VIDEO_CLASS, video_proc, CS_DBLCLKS);
        gcore::register_class(BAR_CLASS, bar::bar_proc, WNDCLASS_STYLES(0));
        gcore::register_class(OSD_CLASS, osd_proc, WNDCLASS_STYLES(0));

        // Centre on the monitor under the cursor; guess the shape from the first file.
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let wa = if GetMonitorInfoW(mon, &mut mi).as_bool() { mi.rcWork } else { rect(0, 0, 1280, 720) };
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = gcore::windows::Win32::UI::HiDpi::GetDpiForMonitor(mon, gcore::windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let k = |v: i32| v * dx.max(96) as i32 / 96;
        let video = args.first().map(|a| playlist::is_video(a)).unwrap_or(false);
        let (w, h) = if video { (k(976), k(580)) } else { (k(496), k(600)) };
        let (w, h) = (w.min(wa.right - wa.left), h.min(wa.bottom - wa.top));
        let x = wa.left + (wa.right - wa.left - w) / 2;
        let y = wa.top + (wa.bottom - wa.top - h) / 2;

        let hwnd = gcore::create_window(CLASS, "Player", WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, WS_EX_ACCEPTFILES, rect(x, y, x + w, y + h), None);
        if hwnd.is_invalid() {
            return;
        }
        gcore::dark_titlebar(hwnd, true);
        let child = |class: &str, style: WINDOW_STYLE| {
            gcore::create_window(class, "", WS_CHILD | WS_CLIPSIBLINGS | style, WINDOW_EX_STYLE(0), rect(0, 0, 0, 0), Some(hwnd))
        };
        let video = child(VIDEO_CLASS, WINDOW_STYLE(0));
        let bar = child(BAR_CLASS, WS_VISIBLE);
        let osd = child(OSD_CLASS, WINDOW_STYLE(0));

        let app = Box::into_raw(Box::new(App {
            hwnd,
            video,
            bar,
            osd,
            player: None,
            list: Playlist::new(GetTickCount()),
            item: None,
            pending: None,
            setting: false,
            gen: 0,
            set_gen: 0,
            loaded: false,
            has_video: false,
            playing: false,
            err: false,
            fails: 0,
            dur: 0,
            pos: 0,
            seek_to: None,
            volume: if mute { 0.0 } else { 1.0 },
            muted: mute,
            rate: 1.0,
            meta: meta::Meta::default(),
            info: Vec::new(),
            show_info: info,
            osd_text: String::new(),
            show_list: false,
            list_scroll: 0,
            fullscreen: false,
            saved: WINDOWPLACEMENT::default(),
            sized: 0,
            bar_shown: true,
            cursor_hidden: false,
            last_mouse: pt,
            ticking: false,
            exec_on: false,
            hover: Hit::None,
            drag: Drag::None,
            drag_pos: 0,
            bar_tracking: false,
            f_ui: HFONT::default(),
            f_small: HFONT::default(),
            f_title: HFONT::default(),
            f_icon: HFONT::default(),
            f_big: HFONT::default(),
        }));
        let a = &mut *app;
        a.make_fonts();
        for h in [hwnd, video, bar, osd] {
            gcore::set_state(h, app);
        }
        a.layout();
        if list {
            a.toggle_list();
        }
        // Window first, engine second: Media Foundation's DLLs load after the first paint.
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
        a.player = Player::new(video, hwnd, on_player_event);
        if let Some(p) = &a.player {
            p.set_volume(a.volume, a.muted);
        }
        if !args.is_empty() {
            a.open_paths(&args);
        }
        gcore::run_loop();
        CoUninitialize();
    }
}
