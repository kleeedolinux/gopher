//! The window: layout, painting, input routing, menus and file handling.
//! All drawing happens in one custom-painted top-level window. Nothing runs when idle: the
//! only timers are the marching-ants animation (while a selection exists and the window is
//! active) and the 60 s autosave tick (while the document has unsaved changes).

use crate::adjust::Adjust;
use crate::dlg::{self, Field};
use crate::doc::Document;
use crate::editor::{Editor, Mods, Tool};
use crate::geom::Rect;
use crate::io::{self, Fmt};
use crate::tiles::Surface;
use crate::ui::{self, intersects, rh, rw, BackBuf, Theme, Widget};
use crate::view::{self, ViewStyle, ViewXf, ZOOM_MAX, ZOOM_MIN};
use crate::xform::Filter;
use crate::Args;
use gcore::windows::core::PWSTR;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use gcore::windows::Win32::UI::Controls::Dialogs::*;
use gcore::windows::Win32::UI::Controls::*;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pcw, pt_in, rect, sc, w};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const CLASS: &str = "GopherPaint";
pub const APP_NAME: &str = "Paint";
const T_ANTS: usize = 1;
const T_AUTOSAVE: usize = 2;
const WM_APP_START: u32 = WM_APP + 1;
const WM_UAHDRAWMENU: u32 = 0x0091;
const WM_UAHDRAWMENUITEM: u32 = 0x0092;

pub const ID_NEW: u32 = 101;
pub const ID_OPEN: u32 = 102;
pub const ID_SAVE: u32 = 103;
pub const ID_SAVEAS: u32 = 104;
pub const ID_EXIT: u32 = 105;
pub const ID_UNDO: u32 = 201;
pub const ID_REDO: u32 = 202;
pub const ID_CUT: u32 = 203;
pub const ID_COPY: u32 = 204;
pub const ID_COPYM: u32 = 205;
pub const ID_PASTE: u32 = 206;
pub const ID_PASTENEW: u32 = 207;
pub const ID_DELETE: u32 = 208;
pub const ID_SELALL: u32 = 209;
pub const ID_DESEL: u32 = 210;
pub const ID_INVSEL: u32 = 211;
pub const ID_FLIPSELH: u32 = 212;
pub const ID_FLIPSELV: u32 = 213;
pub const ID_ROTSEL: u32 = 214;
pub const ID_ZIN: u32 = 301;
pub const ID_ZOUT: u32 = 302;
pub const ID_ZFIT: u32 = 303;
pub const ID_Z100: u32 = 304;
pub const ID_GRID: u32 = 305;
pub const ID_PANELS: u32 = 306;
pub const ID_RESIZE: u32 = 401;
pub const ID_CANVAS: u32 = 402;
pub const ID_CROPSEL: u32 = 403;
pub const ID_TRIM: u32 = 404;
pub const ID_ROT90: u32 = 405;
pub const ID_ROT270: u32 = 406;
pub const ID_ROT180: u32 = 407;
pub const ID_FLIPH: u32 = 408;
pub const ID_FLIPV: u32 = 409;
pub const ID_LADD: u32 = 501;
pub const ID_LDUP: u32 = 502;
pub const ID_LDEL: u32 = 503;
pub const ID_LMERGE: u32 = 504;
pub const ID_LFLAT: u32 = 505;
pub const ID_LUP: u32 = 506;
pub const ID_LDOWN: u32 = 507;
pub const ID_LRENAME: u32 = 508;
pub const ID_LLOCK: u32 = 509;
pub const ID_ABC: u32 = 601;
pub const ID_AHS: u32 = 602;
pub const ID_ALEVELS: u32 = 603;
pub const ID_AAUTO: u32 = 604;
pub const ID_AINV: u32 = 605;
pub const ID_AGRAY: u32 = 606;
pub const ID_ABLUR: u32 = 607;
pub const ID_ASHARP: u32 = 608;
pub const ID_AC2A: u32 = 609;
pub const ID_KEYS: u32 = 701;

/// What the mouse is doing while a button is held.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cap {
    None,
    Canvas,
    Pan(i32, i32, i64, i64),
    Opt(usize),
    LayerOpacity,
    /// Layer index pressed, y at press, dragging started?
    LayerDrag(usize, i32, bool),
}

/// Things under the mouse (for hover, clicks and tooltips).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    None,
    Canvas,
    Tool(usize),
    Fg,
    Bg,
    Swap,
    Reset,
    Opt(usize),
    Palette(usize),
    Recent(usize),
    EditColors,
    LayerRow(usize),
    LayerEye(usize),
    LayerLock(usize),
    LayerBtn(usize),
    LayerOpacity,
    LayerBlend,
    Hist(usize),
}

pub struct Lay {
    pub opts: RECT,
    pub tools: RECT,
    pub canvas: RECT,
    pub panel: RECT,
    pub layers: RECT,
    pub hist: RECT,
    pub palette: RECT,
    pub status: RECT,
}

pub struct App {
    pub hwnd: HWND,
    pub ed: Editor,
    pub path: String,
    /// Name shown in the title when there is no path (e.g. "Untitled", "photo (recovered)").
    pub name: String,
    pub view: ViewXf,
    pub viewbuf: Vec<u32>,
    pub vw: i32,
    pub vh: i32,
    pub stale: Rect,
    pub stale_all: bool,
    pub back: BackBuf,
    pub th: Theme,
    pub font: HFONT,
    pub small: HFONT,
    pub icons: HFONT,
    pub dpi: i32,
    pub panels: bool,
    pub grid: bool,
    pub cap: Cap,
    pub hot: Hit,
    pub space: bool,
    pub ants_phase: i32,
    pub ants_on: bool,
    pub active: bool,
    pub palette: Vec<u32>,
    pub recent: Vec<u32>,
    pub opts: Vec<Widget>,
    pub opts_tool: Option<Tool>,
    pub layer_scroll: i32,
    pub hist_scroll: i32,
    pub hist_follow: bool,
    pub drop_at: Option<usize>,
    pub mouse: (i32, i32),
    pub cursor_r: RECT,
    pub menu: HMENU,
    pub tip: HWND,
    pub tipbuf: Vec<u16>,
    pub fonts: Vec<String>,
    pub clip_seq: u32,
    pub clip_at: (i32, i32),
    autosave_on: bool,
    autosaved_id: u64,
    autosave_busy: Arc<AtomicBool>,
    autosave_thread: Option<std::thread::JoinHandle<()>>,
    flat_notice: bool,
    flat_matte_known: bool,
    theme_forced: bool,
    args: Option<Args>,
    save_quality: i32,
    save_matte: usize,
    startlog: Option<String>,
    pub pressure: f32,
    pub icon_cache: Vec<(Tool, i32, Option<Surface>)>,
}

const PALETTE: [u32; 28] = [
    0x000000, 0x7F7F7F, 0x880015, 0xED1C24, 0xFF7F27, 0xFFF200, 0x22B14C, 0x00A2E8, 0x3F48CC, 0xA349A4, 0x8B5A2B, 0x004D40, 0x1A237E, 0x4A148C, 0xFFFFFF, 0xC3C3C3, 0xB97A57, 0xFFAEC9, 0xFFC90E, 0xEFE4B0,
    0xB5E61D, 0x99D9EA, 0x7092BE, 0xC8BFE7, 0xD7B899, 0x80CBC4, 0x9FA8DA, 0xCE93D8,
];

pub const ZOOMS: [f64; 24] = [0.05, 0.0625, 0.0833, 0.125, 0.1667, 0.25, 0.3333, 0.5, 0.6667, 1.0, 1.5, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 12.0, 16.0, 24.0, 32.0, 40.0, 48.0, 64.0];

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Modifier keys. Scripted UI tests (`ui mods ...`) override the real keyboard.
static TEST_MODS: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

fn mods() -> Mods {
    let t = TEST_MODS.load(Ordering::Relaxed);
    if t >= 0 {
        return Mods { shift: t & 1 != 0, ctrl: t & 2 != 0, alt: t & 4 != 0 };
    }
    unsafe { Mods { shift: GetKeyState(VK_SHIFT.0 as i32) < 0, ctrl: GetKeyState(VK_CONTROL.0 as i32) < 0, alt: GetKeyState(VK_MENU.0 as i32) < 0 } }
}

impl App {
    pub fn s(&self, v: i32) -> i32 {
        v * self.dpi / 96
    }

    pub fn lay(&self) -> Lay {
        let rc = gcore::client(self.hwnd);
        let status = rect(0, rc.bottom - self.s(24), rc.right, rc.bottom);
        let opts = rect(0, 0, rc.right, self.s(40));
        let (tw, pw) = if self.panels { (self.s(76), self.s(236)) } else { (0, 0) };
        let tools = rect(0, opts.bottom, tw, status.top);
        let panel = rect((rc.right - pw).max(tw), opts.bottom, rc.right, status.top);
        let palette = rect(tools.right, (status.top - self.s(48)).max(opts.bottom), panel.left, status.top);
        let canvas = rect(tools.right, opts.bottom, panel.left, palette.top);
        let split = panel.top + (rh(&panel) * 60 / 100);
        let layers = rect(panel.left, panel.top, panel.right, split);
        let hist = rect(panel.left, split, panel.right, panel.bottom);
        Lay { opts, tools, canvas, panel, layers, hist, palette, status }
    }

    pub fn inval(&self, r: &RECT) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), Some(r), false);
        }
    }

    pub fn inval_all(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    // ----- view -----

    /// Client point -> canvas coordinates.
    pub fn to_canvas(&self, x: i32, y: i32) -> (f32, f32) {
        let c = self.lay().canvas;
        let (cx, cy) = self.view.to_canvas((x - c.left) as f64, (y - c.top) as f64);
        (cx as f32, cy as f32)
    }

    /// Canvas point -> client coordinates.
    pub fn to_client(&self, c: &RECT, p: (f32, f32)) -> POINT {
        let (x, y) = self.view.to_screen(p.0 as f64, p.1 as f64);
        POINT { x: c.left + x.clamp(-30000.0, 30000.0).round() as i32, y: c.top + y.clamp(-30000.0, 30000.0).round() as i32 }
    }

    fn clamp_scroll(&mut self) {
        let c = self.lay().canvas;
        let (vw, vh) = (rw(&c).max(1) as f64, rh(&c).max(1) as f64);
        let (cw, ch) = (self.ed.doc.w as f64 * self.view.zoom, self.ed.doc.h as f64 * self.view.zoom);
        let fix = |s: i64, content: f64, viewport: f64| -> i64 {
            if content <= viewport {
                (-(viewport - content) / 2.0).round() as i64
            } else {
                s.clamp((-viewport / 2.0) as i64, (content - viewport / 2.0) as i64)
            }
        };
        self.view.sx = fix(self.view.sx, cw, vw);
        self.view.sy = fix(self.view.sy, ch, vh);
        self.ed.handle_r = (self.s(6) as f64 / self.view.zoom) as f32;
    }

    /// Set the zoom, keeping the canvas point under `anchor` (client coords) in place.
    pub fn set_zoom(&mut self, z: f64, anchor: Option<(i32, i32)>) {
        let c = self.lay().canvas;
        let z = if z.is_finite() { z.clamp(ZOOM_MIN, ZOOM_MAX) } else { 1.0 };
        let (ax, ay) = match anchor {
            Some((x, y)) if pt_in(&c, x, y) => ((x - c.left) as f64, (y - c.top) as f64),
            _ => (rw(&c) as f64 / 2.0, rh(&c) as f64 / 2.0),
        };
        let (px, py) = self.view.to_canvas(ax, ay);
        self.view.zoom = z;
        self.view.sx = (px * z - ax).round() as i64;
        self.view.sy = (py * z - ay).round() as i64;
        self.clamp_scroll();
        self.stale_all = true;
        self.inval(&c);
        self.inval(&self.lay().status);
    }

    pub fn zoom_step(&mut self, up: bool, anchor: Option<(i32, i32)>) {
        let z = self.view.zoom;
        let next = if up { ZOOMS.iter().copied().find(|&v| v > z * 1.001) } else { ZOOMS.iter().rev().copied().find(|&v| v < z * 0.999) };
        if let Some(n) = next {
            self.set_zoom(n, anchor);
        }
    }

    pub fn zoom_fit(&mut self, allow_upscale: bool) {
        let c = self.lay().canvas;
        let m = self.s(24) as f64;
        let z = ((rw(&c) as f64 - m).max(16.0) / self.ed.doc.w as f64).min((rh(&c) as f64 - m).max(16.0) / self.ed.doc.h as f64);
        self.view.sx = 0;
        self.view.sy = 0;
        self.set_zoom(if allow_upscale { z } else { z.min(1.0) }, None);
    }

    pub fn scroll_by(&mut self, dx: i64, dy: i64) {
        let (ox, oy) = (self.view.sx, self.view.sy);
        self.view.sx += dx;
        self.view.sy += dy;
        self.clamp_scroll();
        if (ox, oy) != (self.view.sx, self.view.sy) {
            self.stale_all = true;
            self.inval(&self.lay().canvas);
        }
    }

    // ----- state sync -----

    /// Push editor changes to the screen. Call after anything that may have touched the editor.
    pub fn sync(&mut self) {
        let lay = self.lay();
        let (full, r) = self.ed.take_dirty();
        if full {
            self.clamp_scroll();
            self.stale_all = true;
            self.inval(&lay.canvas);
        } else if !r.is_empty() {
            let sr = self.view.rect_to_screen(r).inflate(1).intersect(Rect::new(0, 0, rw(&lay.canvas), rh(&lay.canvas)));
            if !sr.is_empty() {
                self.stale = self.stale.union(sr);
                self.inval(&rect(lay.canvas.left + sr.x0, lay.canvas.top + sr.y0, lay.canvas.left + sr.x1, lay.canvas.top + sr.y1));
            }
        }
        if std::mem::take(&mut self.ed.overlay_dirty) {
            self.inval(&lay.canvas);
            self.inval(&lay.status);
        }
        if std::mem::take(&mut self.ed.ui_dirty) {
            self.inval(&lay.tools);
            self.inval(&lay.panel);
            self.inval(&lay.opts);
            self.inval(&lay.palette);
            self.inval(&lay.status);
            self.update_title();
            if self.opts_tool != Some(self.ed.tool) {
                self.build_opts();
            }
            if self.hist_follow {
                self.hist_scroll = i32::MAX;
            }
            unsafe {
                if self.ed.modified() && !self.autosave_on {
                    SetTimer(Some(self.hwnd), T_AUTOSAVE, 60_000, None);
                    self.autosave_on = true;
                }
            }
        }
        self.update_ants();
        if let Some(e) = self.ed.error.take() {
            gcore::msg_box(Some(self.hwnd), e, APP_NAME, MB_ICONWARNING);
        }
    }

    fn update_ants(&mut self) {
        let want = self.active && self.ed.doc.sel.is_some() && !self.ed.floating();
        unsafe {
            if want && !self.ants_on {
                SetTimer(Some(self.hwnd), T_ANTS, 140, None);
            } else if !want && self.ants_on {
                let _ = KillTimer(Some(self.hwnd), T_ANTS);
            }
        }
        self.ants_on = want;
    }

    pub fn title_name(&self) -> String {
        if self.path.is_empty() {
            self.name.clone()
        } else {
            file_name(&self.path).to_string()
        }
    }

    fn update_title(&self) {
        let t = w(&format!("{}{} - {}", self.title_name(), if self.ed.modified() { "*" } else { "" }, APP_NAME));
        unsafe {
            let _ = SetWindowTextW(self.hwnd, pcw(&t));
        }
    }

    pub fn add_recent(&mut self, c: u32) {
        self.recent.retain(|&x| x != c);
        self.recent.insert(0, c);
        self.recent.truncate(14);
    }

    pub fn set_color(&mut self, c: u32, bg: bool) {
        if bg {
            self.ed.bg = c;
        } else {
            self.ed.fg = c;
        }
        self.ed.refresh_pending();
    }

    pub fn pick_color(&mut self, bg: bool) {
        let cur = if bg { self.ed.bg } else { self.ed.fg };
        if let Some(c) = dlg::color_dialog(self.hwnd, if bg { "Background color" } else { "Foreground color" }, &self.th, cur) {
            self.set_color(c, bg);
            self.add_recent(c);
        }
        self.sync();
    }

    // ----- files -----

    /// Ask to save unsaved changes. false = the user cancelled.
    fn confirm_discard(&mut self) -> bool {
        if !self.ed.modified() {
            return true;
        }
        let q = format!("Save changes to {}?", self.title_name());
        match gcore::msg_box(Some(self.hwnd), &q, APP_NAME, MB_YESNOCANCEL | MB_ICONQUESTION) {
            IDYES => self.save(false),
            IDNO => true,
            _ => false,
        }
    }

    fn set_document(&mut self, doc: Document, path: String, name: String) {
        self.ed.reset(doc, if path.is_empty() { "New" } else { "Open" });
        self.path = path;
        self.name = name;
        self.layer_scroll = 0;
        self.sync();
        self.zoom_fit(false);
        self.update_title();
        self.inval_all();
    }

    fn cmd_new(&mut self) {
        if !self.confirm_discard() {
            return;
        }
        let presets: [(&str, i32, i32); 9] =
            [("Custom", 0, 0), ("800 x 600", 800, 600), ("1280 x 720 (HD)", 1280, 720), ("1920 x 1080 (Full HD)", 1920, 1080), ("2560 x 1440", 2560, 1440), ("3840 x 2160 (4K)", 3840, 2160), ("2480 x 3508 (A4, 300 dpi)", 2480, 3508), ("1024 x 1024 (square)", 1024, 1024), ("256 x 256 (icon)", 256, 256)];
        let (dw, dh) = (self.ed.doc.w, self.ed.doc.h);
        let mut f = vec![
            Field::Choice { label: "Preset".into(), opts: presets.iter().map(|p| p.0.to_string()).collect(), val: 0 },
            Field::Int { label: "Width (px)".into(), val: dw, min: 1, max: crate::tiles::MAX_DIM },
            Field::Int { label: "Height (px)".into(), val: dh, min: 1, max: crate::tiles::MAX_DIM },
            Field::Choice { label: "Background".into(), opts: vec!["White".into(), "Transparent".into(), "Background color".into()], val: 0 },
        ];
        let ok = dlg::form(self.hwnd, "New image", "Create", &self.th.clone(), &mut f, &mut |f, i| {
            if i == 0 {
                let k = f[0].int() as usize;
                if let Some(&(_, pw, ph)) = presets.get(k).filter(|p| p.1 > 0) {
                    f[1].set_int(pw);
                    f[2].set_int(ph);
                }
            } else if i == 1 || i == 2 {
                if let Field::Choice { val, .. } = &mut f[0] {
                    *val = 0;
                }
            }
        });
        if !ok {
            return;
        }
        let bg = match f[3].int() {
            1 => 0,
            2 => self.ed.bg,
            _ => 0xFFFF_FFFF,
        };
        match Document::new(f[1].int(), f[2].int(), bg) {
            Some(d) => self.set_document(d, String::new(), "Untitled".into()),
            None => {
                gcore::msg_box(Some(self.hwnd), "That image size is too large.", APP_NAME, MB_ICONWARNING);
            }
        }
    }

    fn dir_of_current(&self) -> String {
        std::path::Path::new(&self.path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// Gopher's own chooser first; the system dialog only if gfiles is not installed.
    fn choose_file(&self, save: bool, filter: &str, ext: &str) -> Option<String> {
        match gcore::pick_files(Some(self.hwnd), save, &self.dir_of_current(), filter) {
            gcore::Pick::Chosen(v) => v.into_iter().next(),
            gcore::Pick::Cancelled => None,
            gcore::Pick::Unavailable => {
                let mut buf = vec![0u16; 2048];
                let flt = w(&format!("Images\0{}\0All files\0*.*\0", if filter.is_empty() { "*.*" } else { filter }));
                let wext = w(ext);
                let mut o = OPENFILENAMEW {
                    lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
                    hwndOwner: self.hwnd,
                    lpstrFilter: pcw(&flt),
                    lpstrFile: PWSTR(buf.as_mut_ptr()),
                    nMaxFile: buf.len() as u32,
                    Flags: OFN_EXPLORER | OFN_HIDEREADONLY | if save { OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST } else { OFN_FILEMUSTEXIST },
                    ..Default::default()
                };
                if save {
                    o.lpstrDefExt = pcw(&wext);
                }
                let ok = unsafe {
                    if save {
                        GetSaveFileNameW(&mut o).as_bool()
                    } else {
                        GetOpenFileNameW(&mut o).as_bool()
                    }
                };
                ok.then(|| gcore::from_w(&buf))
            }
        }
    }

    fn cmd_open(&mut self) {
        if !self.confirm_discard() {
            return;
        }
        let filter = "*.png;*.jpg;*.jpeg;*.bmp;*.gif;*.tif;*.tiff;*.psd;*.psb;*.gpaint;*.ico;*.webp;*.heic;*.jxr;*.dds";
        if let Some(p) = self.choose_file(false, filter, "") {
            self.open_path(&p);
        }
    }

    pub fn open_path(&mut self, path: &str) {
        let res = unsafe {
            let old = SetCursor(LoadCursorW(None, IDC_WAIT).ok());
            let r = io::open_document(path);
            SetCursor(Some(old));
            r
        };
        match res {
            Ok((doc, _)) => self.set_document(doc, path.to_string(), String::new()),
            Err(e) => {
                gcore::msg_box(Some(self.hwnd), &format!("Could not open {}\n\n{e}", file_name(path)), APP_NAME, MB_ICONERROR);
            }
        }
    }

    /// Save. Returns true when the document is on disk.
    fn save(&mut self, save_as: bool) -> bool {
        self.ed.commit_pending();
        self.sync();
        let mut path = self.path.clone();
        let mut fmt = Fmt::from_path(&path);
        let layered = self.ed.doc.layers.len() > 1;
        let flat = io::flat_surface(&self.ed.doc);
        let transparent = flat.as_ref().is_some_and(io::has_transparency);
        drop(flat);
        let through_form = save_as || path.is_empty() || fmt.is_none();
        if through_form {
            // Step 1: our own small "save as" form (the file chooser has no type dropdown).
            let kinds = [Fmt::Png, Fmt::Jpeg, Fmt::Bmp, Fmt::Gif, Fmt::Tiff, Fmt::Psd, Fmt::Gpaint];
            let names = ["PNG (keeps transparency)", "JPEG (photos)", "BMP", "GIF (256 colors)", "TIFF (keeps transparency)", "Photoshop PSD (keeps the layers)", "gpaint (keeps the layers)"];
            let def = match fmt {
                Some(f) => kinds.iter().position(|k| *k == f).unwrap_or(0),
                None if layered => 6,
                None => 0,
            };
            let mut f = vec![
                Field::Choice { label: "File type".into(), opts: names.iter().map(|s| s.to_string()).collect(), val: def },
                Field::Slider { label: "JPEG quality".into(), val: self.save_quality, min: 1, max: 100, unit: "" },
                Field::Choice { label: "Transparent areas".into(), opts: vec!["become white".into(), "become black".into(), "become the background color".into()], val: self.save_matte },
                Field::Note(if transparent { "The last option is used for JPEG and BMP, which cannot\nstore transparency. PNG, TIFF, PSD and gpaint keep it.".into() } else { "This picture has no transparent areas.".into() }),
            ];
            if !dlg::form(self.hwnd, "Save as", "Choose file...", &self.th.clone(), &mut f, &mut |_, _| {}) {
                return false;
            }
            let kind = kinds[(f[0].int() as usize).min(kinds.len() - 1)];
            self.save_quality = f[1].int();
            self.save_matte = f[2].int() as usize;
            // Step 2: where.
            let Some(p) = self.choose_file(true, &format!("*.{}", kind.ext()), kind.ext()) else { return false };
            // The typed extension wins; anything unknown gets the chosen type's extension.
            path = if Fmt::from_path(&p).is_some() { p } else { format!("{p}.{}", kind.ext()) };
            fmt = Fmt::from_path(&path);
        }
        let Some(fmt) = fmt else { return false };
        if !fmt.has_alpha() && transparent {
            if !through_form && !self.flat_matte_known {
                // First plain "Save" to a format without alpha: say what happens to transparency.
                let what = ["white", "black", "the background color"][self.save_matte.min(2)];
                gcore::msg_box(Some(self.hwnd), &format!("{} files cannot store transparency.
Transparent areas are saved as {what} (change this with Save As).", fmt.ext().to_uppercase()), APP_NAME, MB_ICONINFORMATION);
            }
            self.flat_matte_known = true;
        }
        if layered && fmt != Fmt::Gpaint && fmt != Fmt::Psd && !self.flat_notice {
            self.flat_notice = true;
            gcore::msg_box(
                Some(self.hwnd),
                "This file type holds one flat picture, so a merged copy of the layers is saved.\nYour layers stay available here; save as PSD or gpaint to keep them in a file.",
                APP_NAME,
                MB_ICONINFORMATION,
            );
        }
        let matte = match self.save_matte {
            1 => 0x000000,
            2 => self.ed.bg & 0xFF_FFFF,
            _ => 0xFFFFFF,
        };
        let res = unsafe {
            let old = SetCursor(LoadCursorW(None, IDC_WAIT).ok());
            let r = io::save_document(&self.ed.doc, &path, fmt, self.save_quality.clamp(1, 100) as u8, matte);
            SetCursor(Some(old));
            r
        };
        match res {
            Ok(()) => {
                self.path = path;
                self.ed.mark_saved();
                self.sync();
                self.update_title();
                true
            }
            Err(e) => {
                gcore::msg_box(Some(self.hwnd), &format!("Could not save {}\n\n{e}", file_name(&path)), APP_NAME, MB_ICONERROR);
                false
            }
        }
    }

    // ----- autosave / recovery -----

    fn autosave_tick(&mut self) {
        if !self.ed.modified() {
            // Clean again: stop ticking and drop the recovery copy.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), T_AUTOSAVE);
            }
            self.autosave_on = false;
            if !self.autosave_busy.load(Ordering::Acquire) {
                io::delete_recovery();
                self.autosaved_id = 0;
            }
            return;
        }
        let id = self.ed.hist.cur_id();
        if id == self.autosaved_id {
            // Nothing new since the last recovery copy: stop ticking until the next change.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), T_AUTOSAVE);
            }
            self.autosave_on = false;
            return;
        }
        if self.autosave_busy.swap(true, Ordering::AcqRel) {
            return;
        }
        self.autosaved_id = id;
        // A snapshot is a few pointers; encoding and writing happen off the UI thread.
        let doc = self.ed.hist.current().clone();
        let meta = if self.path.is_empty() { self.name.clone() } else { self.path.clone() };
        let busy = self.autosave_busy.clone();
        if let Some(t) = self.autosave_thread.take() {
            let _ = t.join();
        }
        self.autosave_thread = std::thread::Builder::new()
            .name("autosave".into())
            .spawn(move || {
                io::write_recovery(&doc, &meta);
                busy.store(false, Ordering::Release);
            })
            .ok();
        if self.autosave_thread.is_none() {
            self.autosave_busy.store(false, Ordering::Release);
        }
    }

    fn offer_recovery(&mut self) {
        let found = io::orphaned_recoveries();
        let Some(newest) = found.iter().max_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok()).cloned() else { return };
        let q = "Paint was not closed properly last time.\n\nRestore the picture that was not saved?";
        if gcore::msg_box(Some(self.hwnd), q, APP_NAME, MB_YESNO | MB_ICONQUESTION) == IDYES {
            match io::open_document(&newest.to_string_lossy()) {
                Ok((doc, meta)) => {
                    let base = file_name(&meta).to_string();
                    let name = if base.is_empty() { "Recovered".to_string() } else { format!("{base} (recovered)") };
                    self.set_document(doc, String::new(), name);
                    // Recovered work is unsaved by definition.
                    self.ed.saved_id = 0;
                    self.ed.ui_dirty = true;
                    self.sync();
                }
                Err(e) => {
                    gcore::msg_box(Some(self.hwnd), &format!("The recovery file could not be read.\n\n{e}"), APP_NAME, MB_ICONERROR);
                }
            }
        }
        for p in found {
            let _ = std::fs::remove_file(p);
        }
    }

    // ----- clipboard -----

    fn copy(&mut self, cut: bool, merged: bool) {
        let got = if cut { self.ed.cut() } else { self.ed.copy(merged) };
        self.sync();
        let Some((s, x, y)) = got else { return };
        unsafe {
            let old = SetCursor(LoadCursorW(None, IDC_WAIT).ok());
            if io::clipboard_set(self.hwnd, &s) {
                self.clip_seq = io::clipboard_seq();
                self.clip_at = (x, y);
            }
            SetCursor(Some(old));
        }
    }

    fn paste(&mut self, new_image: bool) {
        let Some(s) = io::clipboard_get(self.hwnd) else {
            unsafe {
                let _ = gcore::windows::Win32::System::Diagnostics::Debug::MessageBeep(MB_ICONWARNING);
            }
            return;
        };
        if new_image {
            if !self.confirm_discard() {
                return;
            }
            match Document::from_surface(&s) {
                Some(d) => self.set_document(d, String::new(), "Untitled".into()),
                None => {
                    gcore::msg_box(Some(self.hwnd), "Not enough memory to paste this image.", APP_NAME, MB_ICONWARNING);
                }
            }
            // A pasted picture is new, unsaved work.
            self.ed.saved_id = 0;
            self.ed.ui_dirty = true;
            self.sync();
            return;
        }
        // Our own copy goes back where it came from; anything else lands in the middle of the view.
        let at = (io::clipboard_seq() == self.clip_seq && self.clip_seq != 0).then_some(self.clip_at);
        let c = self.lay().canvas;
        let center = self.to_canvas((c.left + c.right) / 2, (c.top + c.bottom) / 2);
        self.ed.paste(s, at, center);
        self.sync();
    }

    // ----- dialogs for image / adjustment commands -----

    fn cmd_resize(&mut self) {
        let (w0, h0) = (self.ed.doc.w, self.ed.doc.h);
        let mut f = vec![
            Field::Int { label: "Width (px)".into(), val: w0, min: 1, max: crate::tiles::MAX_DIM },
            Field::Int { label: "Height (px)".into(), val: h0, min: 1, max: crate::tiles::MAX_DIM },
            Field::Slider { label: "Percent".into(), val: 100, min: 1, max: 400, unit: " %" },
            Field::Check { label: "Keep aspect ratio".into(), val: true },
            Field::Choice { label: "Resampling".into(), opts: vec!["Smooth (bicubic)".into(), "Bilinear".into(), "Pixel art (nearest)".into()], val: 0 },
        ];
        let lim = crate::tiles::MAX_DIM as i64;
        let ok = dlg::form(self.hwnd, "Resize image", "Resize", &self.th.clone(), &mut f, &mut |f, i| {
            let keep = f[3].int() != 0;
            let scale = |v: i32, from: i32, to: i32| ((v as i64 * to as i64 + from as i64 / 2) / from.max(1) as i64).clamp(1, lim) as i32;
            match i {
                0 if keep => {
                    let v = scale(f[0].int(), w0, h0);
                    f[1].set_int(v);
                }
                1 if keep => {
                    let v = scale(f[1].int(), h0, w0);
                    f[0].set_int(v);
                }
                2 => {
                    let p = f[2].int();
                    f[0].set_int(scale(p, 100, w0));
                    f[1].set_int(scale(p, 100, h0));
                }
                _ => {}
            }
        });
        if ok {
            let filter = match f[4].int() {
                1 => Filter::Bilinear,
                2 => Filter::Nearest,
                _ => Filter::Bicubic,
            };
            unsafe {
                let old = SetCursor(LoadCursorW(None, IDC_WAIT).ok());
                self.ed.resize_image(f[0].int(), f[1].int(), filter);
                SetCursor(Some(old));
            }
            self.sync();
            self.zoom_fit(false);
        }
    }

    fn cmd_canvas(&mut self) {
        let mut f = vec![
            Field::Int { label: "Width (px)".into(), val: self.ed.doc.w, min: 1, max: crate::tiles::MAX_DIM },
            Field::Int { label: "Height (px)".into(), val: self.ed.doc.h, min: 1, max: crate::tiles::MAX_DIM },
            Field::Anchor { val: 4 },
            Field::Note("The picture keeps its size; the anchor is the part that stays\nin place. New area is transparent.".into()),
        ];
        if dlg::form(self.hwnd, "Canvas size", "Apply", &self.th.clone(), &mut f, &mut |_, _| {}) {
            self.ed.canvas_size(f[0].int(), f[1].int(), f[2].int() as u8);
            self.sync();
            self.zoom_fit(false);
        }
    }

    /// Run an adjustment dialog with live preview. `make` builds the adjustment from the fields.
    fn adjust_dialog(&mut self, title: &str, mut fields: Vec<Field>, make: &dyn Fn(&[Field]) -> Adjust) {
        self.ed.commit_pending();
        let first = make(&fields);
        let me: *mut App = self;
        self.ed.adjust_preview(&first);
        self.sync();
        let ok = dlg::form(self.hwnd, title, "Apply", &self.th.clone(), &mut fields, &mut |f, _| unsafe {
            // Live preview: re-apply from the committed pixels and repaint right away.
            let app = &mut *me;
            app.ed.adjust_preview(&make(f));
            app.sync();
            let _ = UpdateWindow(app.hwnd);
        });
        if ok {
            self.ed.adjust_commit(first.name());
        } else {
            self.ed.adjust_cancel();
        }
        self.sync();
    }

    fn cmd_adjust(&mut self, id: u32) {
        let sl = |label: &str, val: i32, min: i32, max: i32, unit: &'static str| Field::Slider { label: label.into(), val, min, max, unit };
        match id {
            ID_ABC => self.adjust_dialog("Brightness / Contrast", vec![sl("Brightness", 0, -100, 100, ""), sl("Contrast", 0, -100, 100, "")], &|f| Adjust::BrightnessContrast(f[0].int(), f[1].int())),
            ID_AHS => self.adjust_dialog("Hue / Saturation", vec![sl("Hue", 0, -180, 180, "\u{b0}"), sl("Saturation", 0, -100, 100, ""), sl("Lightness", 0, -100, 100, "")], &|f| Adjust::HueSat(f[0].int(), f[1].int(), f[2].int())),
            ID_ALEVELS => self.adjust_dialog("Levels", vec![sl("Black point", 0, 0, 254, ""), sl("White point", 255, 1, 255, ""), sl("Midtones", 100, 10, 300, " %")], &|f| Adjust::Levels(f[0].int(), f[1].int(), f[2].int())),
            ID_ABLUR => self.adjust_dialog("Blur", vec![sl("Radius", 4, 1, 100, " px")], &|f| Adjust::Blur(f[0].int())),
            ID_ASHARP => self.adjust_dialog("Sharpen", vec![sl("Amount", 80, 1, 300, " %")], &|f| Adjust::Sharpen(f[0].int())),
            ID_AC2A => {
                let bg = self.ed.bg & 0xFF_FFFF;
                let note = format!("Removes the background color (#{:06X}) from the layer or\nselection. Pick another one with a right-click in the palette.", bg);
                self.adjust_dialog("Color to transparent", vec![sl("Tolerance", 12, 0, 100, " %"), Field::Note(note)], &move |f| Adjust::ColorToAlpha(bg, f[0].int()))
            }
            ID_AAUTO => {
                self.ed.adjust(&Adjust::AutoContrast);
            }
            ID_AINV => {
                self.ed.adjust(&Adjust::Invert);
            }
            ID_AGRAY => {
                self.ed.adjust(&Adjust::Grayscale);
            }
            _ => {}
        }
        self.sync();
    }

    fn cmd_rename(&mut self, i: usize) {
        let Some(l) = self.ed.doc.layers.get(i) else { return };
        let mut f = vec![Field::Text { label: "Layer name".into(), val: l.name.clone() }];
        if dlg::form(self.hwnd, "Rename layer", "Rename", &self.th.clone(), &mut f, &mut |_, _| {}) {
            self.ed.rename_layer(i, f[0].text());
            self.sync();
        }
    }

    // ----- commands -----

    pub fn command(&mut self, id: u32) {
        let i = self.ed.doc.active_index();
        let n = self.ed.doc.layers.len();
        match id {
            ID_NEW => self.cmd_new(),
            ID_OPEN => self.cmd_open(),
            ID_SAVE => {
                self.save(false);
            }
            ID_SAVEAS => {
                self.save(true);
            }
            ID_EXIT => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            ID_UNDO => self.ed.undo(),
            ID_REDO => self.ed.redo(),
            ID_CUT => self.copy(true, false),
            ID_COPY => self.copy(false, false),
            ID_COPYM => self.copy(false, true),
            ID_PASTE => self.paste(false),
            ID_PASTENEW => self.paste(true),
            ID_DELETE => self.ed.delete(),
            ID_SELALL => self.ed.select_all(),
            ID_DESEL => self.ed.deselect(),
            ID_INVSEL => self.ed.invert_selection(),
            ID_FLIPSELH => self.ed.flip_selection(true),
            ID_FLIPSELV => self.ed.flip_selection(false),
            ID_ROTSEL => self.ed.rotate_selection(90.0),
            ID_ZIN => self.zoom_step(true, None),
            ID_ZOUT => self.zoom_step(false, None),
            ID_ZFIT => self.zoom_fit(true),
            ID_Z100 => self.set_zoom(1.0, None),
            ID_GRID => {
                self.grid = !self.grid;
                self.stale_all = true;
                self.inval_all();
            }
            ID_PANELS => {
                self.panels = !self.panels;
                self.relayout();
            }
            ID_RESIZE => self.cmd_resize(),
            ID_CANVAS => self.cmd_canvas(),
            ID_CROPSEL => {
                if self.ed.crop_to_selection() {
                    self.sync();
                    self.zoom_fit(false);
                }
            }
            ID_TRIM => {
                if self.ed.trim() {
                    self.sync();
                    self.zoom_fit(false);
                }
            }
            ID_ROT90 | ID_ROT270 | ID_ROT180 => {
                self.ed.rotate_image(match id {
                    ID_ROT90 => 1,
                    ID_ROT270 => 3,
                    _ => 2,
                });
                self.sync();
                self.zoom_fit(false);
            }
            ID_FLIPH => {
                self.ed.flip_image(true);
            }
            ID_FLIPV => {
                self.ed.flip_image(false);
            }
            ID_LADD => {
                self.ed.add_layer();
            }
            ID_LDUP => {
                self.ed.duplicate_layer();
            }
            ID_LDEL => {
                self.ed.delete_layer();
            }
            ID_LMERGE => {
                self.ed.merge_down();
            }
            ID_LFLAT => {
                self.ed.flatten();
            }
            ID_LUP if i + 1 < n => {
                self.ed.move_layer(i, i + 1);
            }
            ID_LDOWN if i > 0 => {
                self.ed.move_layer(i, i - 1);
            }
            ID_LRENAME => self.cmd_rename(i),
            ID_LLOCK => self.ed.toggle_lock(i),
            ID_ABC..=ID_AC2A => self.cmd_adjust(id),
            ID_KEYS => {
                let t = "Tools:  S select   Q ellipse select   A lasso   W magic wand   V move   C crop\n        P pencil   B brush   E eraser   F fill   I color picker   G gradient\n        T text   L line   R rectangle   U rounded rectangle   O ellipse   Y polygon\n\nX  swap colors      D  black / white      [ ]  brush size\nAlt+click  pick a color      Right button  paint with the background color\nShift  straight line from the last point / square, circle, 45\u{b0} / add to selection\nAlt  subtract from selection\n\nSpace+drag or middle button  pan      Ctrl+wheel  zoom      Ctrl+0  fit      Ctrl+1  100 %\nTab  hide the side panels      Ctrl+G  pixel grid\nEnter  apply shape / selection move / crop      Esc  cancel      Arrows  nudge\nText: click, type, Ctrl+Enter or click elsewhere to finish";
                gcore::msg_box(Some(self.hwnd), t, "Paint - keyboard and mouse", MB_OK);
            }
            _ => {}
        }
        self.sync();
    }

    pub fn relayout(&mut self) {
        self.clamp_scroll();
        self.build_opts();
        self.stale_all = true;
        self.inval_all();
    }

    // ----- input -----

    fn canvas_cursor(&self) -> HCURSOR {
        unsafe {
            let id = if self.space || matches!(self.cap, Cap::Pan(..)) {
                IDC_HAND
            } else {
                match self.ed.tool {
                    Tool::Move => IDC_SIZEALL,
                    Tool::Text => IDC_IBEAM,
                    _ => IDC_CROSS,
                }
            };
            LoadCursorW(None, id).unwrap_or_default()
        }
    }

    /// Screen rect of the brush outline around the mouse, for cheap invalidation.
    fn brush_cursor_rect(&self) -> RECT {
        let d = match self.ed.tool {
            Tool::Brush => self.ed.opts.brush_size,
            Tool::Eraser => self.ed.opts.eraser_size,
            Tool::Pencil => self.ed.opts.pencil_size,
            _ => return RECT::default(),
        };
        let r = ((d as f64 * self.view.zoom) / 2.0).ceil() as i32 + 3;
        rect(self.mouse.0 - r, self.mouse.1 - r, self.mouse.0 + r, self.mouse.1 + r)
    }

    pub fn move_brush_cursor(&mut self) {
        let old = self.cursor_r;
        let new = self.brush_cursor_rect();
        if old != new {
            let c = self.lay().canvas;
            for r in [old, new] {
                if rw(&r) > 0 && intersects(&r, &c) {
                    self.inval(&r);
                }
            }
            self.cursor_r = new;
        }
    }

    unsafe fn on_mouse_down(&mut self, x: i32, y: i32, right: bool, middle: bool, dbl: bool) {
        self.mouse = (x, y);
        let lay = self.lay();
        let hit = self.hit(&lay, x, y);
        if hit == Hit::Canvas {
            SetCapture(self.hwnd);
            if middle || (self.space && !right) {
                self.cap = Cap::Pan(x, y, self.view.sx, self.view.sy);
                SetCursor(Some(self.canvas_cursor()));
                return;
            }
            self.cap = Cap::Canvas;
            let p = self.to_canvas(x, y);
            if dbl {
                self.ed.double_click(p);
            } else {
                self.ed.pointer_down(p, right, mods(), self.pressure);
            }
            self.sync();
            return;
        }
        if middle {
            return;
        }
        self.click(&lay, hit, x, y, right, dbl);
        self.sync();
    }

    unsafe fn on_mouse_move(&mut self, x: i32, y: i32) {
        self.mouse = (x, y);
        match self.cap {
            Cap::Canvas => {
                let p = self.to_canvas(x, y);
                self.ed.pointer_move(p, mods(), self.pressure);
                self.move_brush_cursor();
                self.sync();
                self.inval(&self.lay().status);
            }
            Cap::Pan(x0, y0, sx, sy) => {
                let (ox, oy) = (self.view.sx, self.view.sy);
                self.view.sx = sx - (x - x0) as i64;
                self.view.sy = sy - (y - y0) as i64;
                self.clamp_scroll();
                if (ox, oy) != (self.view.sx, self.view.sy) {
                    self.stale_all = true;
                    self.inval(&self.lay().canvas);
                }
            }
            Cap::Opt(i) => {
                self.drag_opt(i, x);
                self.sync();
            }
            Cap::LayerOpacity => {
                self.drag_layer_opacity(x, false);
                self.sync();
            }
            Cap::LayerDrag(from, y0, moved) => {
                if moved || (y - y0).abs() > self.s(5) {
                    self.cap = Cap::LayerDrag(from, y0, true);
                    let lay = self.lay();
                    let at = self.layer_drop_index(&lay, y);
                    if self.drop_at != Some(at) {
                        self.drop_at = Some(at);
                        self.inval(&lay.layers);
                    }
                }
            }
            Cap::None => {
                let lay = self.lay();
                let hit = self.hit(&lay, x, y);
                if hit != self.hot {
                    let old = self.hot;
                    self.hot = hit;
                    self.inval_hit(&lay, old);
                    self.inval_hit(&lay, hit);
                    SendMessageW(self.tip, TTM_POP, Some(WPARAM(0)), Some(LPARAM(0)));
                    let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut tme);
                }
                if hit == Hit::Canvas {
                    let p = self.to_canvas(x, y);
                    self.ed.pointer_hover(p);
                    self.move_brush_cursor();
                    self.sync();
                    self.inval(&lay.status);
                } else if rw(&self.cursor_r) > 0 {
                    let r = std::mem::take(&mut self.cursor_r);
                    self.inval(&r);
                }
            }
        }
    }

    unsafe fn on_mouse_up(&mut self, x: i32, y: i32) {
        self.mouse = (x, y);
        let cap = std::mem::replace(&mut self.cap, Cap::None);
        if cap != Cap::None {
            let _ = ReleaseCapture();
        }
        match cap {
            Cap::Canvas => {
                let p = self.to_canvas(x, y);
                self.ed.pointer_up(p, mods());
            }
            Cap::LayerOpacity => self.drag_layer_opacity(x, true),
            Cap::LayerDrag(from, _, moved) => {
                if moved {
                    if let Some(to) = self.drop_at.take() {
                        // `to` is an insertion slot (0..=n); convert to the final index.
                        let to = if to > from { to - 1 } else { to };
                        if to != from {
                            self.ed.move_layer(from, to);
                        }
                    }
                    self.inval(&self.lay().layers);
                }
                self.drop_at = None;
            }
            _ => {}
        }
        self.sync();
    }

    unsafe fn on_wheel(&mut self, delta: i32, sx: i32, sy: i32) {
        let mut p = POINT { x: sx, y: sy };
        let _ = ScreenToClient(self.hwnd, &mut p);
        let lay = self.lay();
        let m = mods();
        let up = delta > 0;
        if pt_in(&lay.canvas, p.x, p.y) {
            if m.ctrl {
                self.zoom_step(up, Some((p.x, p.y)));
            } else {
                let step = self.s(80) as i64 * if up { -1 } else { 1 };
                if m.shift {
                    self.scroll_by(step, 0);
                } else {
                    self.scroll_by(0, step);
                }
            }
        } else if pt_in(&lay.layers, p.x, p.y) {
            self.layer_scroll = (self.layer_scroll + if up { -1 } else { 1 } * self.s(44)).max(0);
            self.inval(&lay.layers);
        } else if pt_in(&lay.hist, p.x, p.y) {
            self.hist_follow = false;
            self.hist_scroll = (self.hist_scroll.min(1 << 24) + if up { -1 } else { 1 } * self.s(66)).max(0);
            self.inval(&lay.hist);
        } else if pt_in(&lay.opts, p.x, p.y) {
            if let Hit::Opt(i) = self.hit(&lay, p.x, p.y) {
                self.nudge_opt(i, if up { 1 } else { -1 });
            }
        }
        self.sync();
    }

    unsafe fn on_key_down(&mut self, vk: VIRTUAL_KEY) -> bool {
        let m = mods();
        if self.ed.text_active() {
            match vk {
                VK_LEFT => self.ed.text_caret(-1, false, false),
                VK_RIGHT => self.ed.text_caret(1, false, false),
                VK_HOME => self.ed.text_caret(0, true, false),
                VK_END => self.ed.text_caret(0, false, true),
                VK_DELETE => self.ed.delete(),
                VK_ESCAPE => self.ed.cancel(),
                VK_RETURN if m.ctrl => self.ed.commit_pending(),
                _ => return false,
            }
            self.sync();
            return true;
        }
        let step = if m.shift { 10 } else { 1 };
        match vk {
            VK_SPACE => {
                if !self.space {
                    self.space = true;
                    SetCursor(Some(self.canvas_cursor()));
                }
            }
            VK_TAB if !m.ctrl && !m.alt => self.command(ID_PANELS),
            VK_DELETE | VK_BACK => self.ed.delete(),
            VK_RETURN => {
                self.ed.enter();
            }
            VK_ESCAPE => {
                self.ed.escape();
            }
            VK_LEFT => {
                if !self.ed.nudge(-step, 0) {
                    self.scroll_by(-(self.s(40) as i64), 0);
                }
            }
            VK_RIGHT => {
                if !self.ed.nudge(step, 0) {
                    self.scroll_by(self.s(40) as i64, 0);
                }
            }
            VK_UP => {
                if !self.ed.nudge(0, -step) {
                    self.scroll_by(0, -(self.s(40) as i64));
                }
            }
            VK_DOWN => {
                if !self.ed.nudge(0, step) {
                    self.scroll_by(0, self.s(40) as i64);
                }
            }
            VK_OEM_4 | VK_OEM_6 if !m.ctrl => {
                // [ and ]: brush size
                let d = if vk == VK_OEM_6 { 1 } else { -1 };
                let o = &mut self.ed.opts;
                let grow = |v: i32| (v + d * (v / 8).max(1)).clamp(1, 500);
                match self.ed.tool {
                    Tool::Eraser => o.eraser_size = grow(o.eraser_size),
                    Tool::Pencil => o.pencil_size = grow(o.pencil_size).min(64),
                    _ => o.brush_size = grow(o.brush_size),
                }
                self.build_opts();
                self.inval_all();
            }
            _ if !m.ctrl && !m.alt && (0x41..=0x5A).contains(&vk.0) => {
                let c = vk.0 as u8 as char;
                match c {
                    'X' => self.ed.swap_colors(),
                    'D' => self.ed.reset_colors(),
                    _ => {
                        if let Some(t) = crate::script::tool_by_key(c) {
                            self.ed.set_tool(t);
                        }
                    }
                }
            }
            _ => return false,
        }
        self.sync();
        true
    }

    unsafe fn on_char(&mut self, c: u32) {
        if !self.ed.text_active() {
            return;
        }
        if GetKeyState(VK_CONTROL.0 as i32) < 0 && GetKeyState(VK_MENU.0 as i32) >= 0 {
            return; // Ctrl+letter arrives as a control character
        }
        match char::from_u32(c) {
            Some('\r') => self.ed.text_input('\n'),
            Some('\u{1b}') => {}
            Some(ch) => self.ed.text_input(ch),
            None => {}
        }
        self.sync();
    }

    // ----- painting -----

    unsafe fn paint(&mut self) {
        let mut ps = PAINTSTRUCT::default();
        let wdc = BeginPaint(self.hwnd, &mut ps);
        self.draw(wdc, ps.rcPaint);
        let _ = EndPaint(self.hwnd, &ps);
        if let Some(path) = self.startlog.take() {
            // Time from process creation to the first frame on screen.
            let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
            if GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u).is_ok() {
                let now = gcore::windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime();
                let t = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
                let _ = std::fs::write(path, format!("startup_to_first_paint_ms {:.1}\n", (t(now).saturating_sub(t(c))) as f64 / 10_000.0));
            }
        }
    }

    /// Draw the part of the client area inside `clip` into the back buffer and copy it to `wdc`.
    unsafe fn draw(&mut self, wdc: HDC, clip: RECT) {
        let rc = gcore::client(self.hwnd);
        if rc.right > 0 && rc.bottom > 0 && self.back.ensure(rc.right, rc.bottom) {
            let lay = self.lay();
            let dc = self.back.dc;
            let saved = SaveDC(dc);
            IntersectClipRect(dc, clip.left, clip.top, clip.right, clip.bottom);
            if intersects(&lay.canvas, &clip) {
                self.paint_canvas(&lay, &clip);
            }
            if intersects(&lay.opts, &clip) {
                self.paint_opts(dc, &lay);
            }
            if intersects(&lay.tools, &clip) {
                self.paint_tools(dc, &lay);
            }
            if intersects(&lay.panel, &clip) {
                self.paint_layers(dc, &lay);
                self.paint_history(dc, &lay);
            }
            if intersects(&lay.palette, &clip) {
                self.paint_palette(dc, &lay);
            }
            if intersects(&lay.status, &clip) {
                self.paint_status(dc, &lay);
            }
            let _ = RestoreDC(dc, saved);
            let _ = BitBlt(wdc, clip.left, clip.top, clip.right - clip.left, clip.bottom - clip.top, Some(dc), clip.left, clip.top, SRCCOPY);
        }
    }

    unsafe fn paint_canvas(&mut self, lay: &Lay, clip: &RECT) {
        let c = lay.canvas;
        let (vw, vh) = (rw(&c), rh(&c));
        if vw <= 0 || vh <= 0 {
            return;
        }
        if self.vw != vw || self.vh != vh || self.viewbuf.len() != vw as usize * vh as usize {
            self.viewbuf = crate::tiles::try_vec(vw as usize * vh as usize, 0u32).unwrap_or_default();
            (self.vw, self.vh) = (vw, vh);
            self.stale_all = true;
        }
        if self.viewbuf.is_empty() {
            return;
        }
        let full = Rect::new(0, 0, vw, vh);
        let need = if self.stale_all { full } else { self.stale };
        if !need.is_empty() {
            let st = ViewStyle { bg: self.th.canvas_bg, chk_a: self.th.chk_a, chk_b: self.th.chk_b, grid: self.grid, grid_rgb: 0x808080 };
            view::render(&mut self.ed.comp, &self.ed.doc, &self.view, &mut self.viewbuf, vw, vh, need, &st);
        }
        self.stale_all = false;
        self.stale = Rect::EMPTY;
        // Copy the cached view into the back buffer (only the part being painted).
        let k = Rect::new(clip.left.max(c.left), clip.top.max(c.top), clip.right.min(c.right), clip.bottom.min(c.bottom));
        if k.is_empty() {
            return;
        }
        let (bw, bh) = (self.back.w, self.back.h);
        let shade = self.ed.overlays().into_iter().find_map(|o| if let crate::editor::Ov::Shade(a, b) = o { Some((a, b)) } else { None });
        let shade = shade.map(|(a, b)| {
            let (p0, p1) = (self.to_client(&c, a), self.to_client(&c, b));
            rect(p0.x, p0.y, p1.x, p1.y)
        });
        let bits = self.back.pixels();
        for y in k.y0..k.y1 {
            if y < 0 || y >= bh {
                continue;
            }
            let s0 = (y - c.top) as usize * vw as usize + (k.x0 - c.left) as usize;
            let d0 = y as usize * bw as usize + k.x0 as usize;
            let n = k.w() as usize;
            if let (Some(s), Some(d)) = (self.viewbuf.get(s0..s0 + n), bits.get_mut(d0..d0 + n)) {
                d.copy_from_slice(s);
                // Crop preview: dim what will be cut away.
                if let Some(sr) = &shade {
                    for (i, p) in d.iter_mut().enumerate() {
                        if !pt_in(sr, k.x0 + i as i32, y) {
                            *p = 0xFF00_0000 | ((*p >> 1) & 0x7F7F7F);
                        }
                    }
                }
            }
        }
        // Marching ants straight into the pixels.
        if let (Some(m), false) = (&self.ed.doc.sel, self.ed.floating()) {
            if let Some(b) = m.bounds() {
                let sr = self.view.rect_to_screen(b).inflate(2);
                let r = Rect::new(c.left + sr.x0, c.top + sr.y0, c.left + sr.x1, c.top + sr.y1).intersect(k);
                let xf = ViewXf { zoom: self.view.zoom, sx: self.view.sx - c.left as i64, sy: self.view.sy - c.top as i64 };
                view::draw_ants(m, &xf, bits, bw, bh, r, self.ants_phase);
            }
        }
        self.paint_overlays(lay);
    }
}

// ---------- window procedure ----------

#[repr(C)]
struct UahMenu {
    hmenu: HMENU,
    hdc: HDC,
    flags: u32,
}

#[repr(C)]
struct UahMenuItem {
    pos: i32,
    metrics: [u32; 8],
    popup: [u32; 5],
}

#[repr(C)]
struct UahDrawMenuItem {
    dis: DRAWITEMSTRUCT,
    um: UahMenu,
    umi: UahMenuItem,
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(app) = gcore::state::<App>(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
    let (x, y) = (gcore::lo(lp.0), gcore::hi(lp.0));
    match msg {
        WM_PAINT => app.paint(),
        WM_PRINTCLIENT => {
            // PrintWindow / WM_PRINT: render the whole client area into the given DC.
            let rc = gcore::client(hwnd);
            app.draw(HDC(wp.0 as *mut _), rc);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => app.relayout(),
        WM_GETMINMAXINFO => {
            let mm = &mut *(lp.0 as *mut MINMAXINFO);
            mm.ptMinTrackSize = POINT { x: app.s(640), y: app.s(420) };
        }
        WM_LBUTTONDOWN => app.on_mouse_down(x, y, false, false, false),
        WM_LBUTTONDBLCLK => app.on_mouse_down(x, y, false, false, true),
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => app.on_mouse_down(x, y, true, false, false),
        WM_MBUTTONDOWN => app.on_mouse_down(x, y, false, true, false),
        WM_MOUSEMOVE => app.on_mouse_move(x, y),
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => app.on_mouse_up(x, y),
        WM_CAPTURECHANGED => {
            // Lost the mouse (Alt+Tab, a dialog): finish whatever was being dragged.
            if app.cap != Cap::None && HWND(lp.0 as *mut _) != hwnd {
                let (mx, my) = app.mouse;
                app.on_mouse_up(mx, my);
            }
        }
        WM_MOUSELEAVE => {
            let lay = app.lay();
            let old = std::mem::replace(&mut app.hot, Hit::None);
            app.inval_hit(&lay, old);
            if rw(&app.cursor_r) > 0 {
                let r = std::mem::take(&mut app.cursor_r);
                app.inval(&r);
            }
            app.mouse = (-10000, -10000);
        }
        WM_MOUSEWHEEL => app.on_wheel((wp.0 >> 16) as i16 as i32, x, y),
        WM_SETCURSOR => {
            if (lp.0 & 0xffff) as u32 == HTCLIENT {
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                let _ = ScreenToClient(hwnd, &mut p);
                if pt_in(&app.lay().canvas, p.x, p.y) {
                    SetCursor(Some(app.canvas_cursor()));
                    return LRESULT(1);
                }
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_KEYDOWN => {
            if !app.on_key_down(VIRTUAL_KEY(wp.0 as u16)) {
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
        }
        WM_KEYUP => {
            if VIRTUAL_KEY(wp.0 as u16) == VK_SPACE && app.space {
                app.space = false;
                SetCursor(Some(app.canvas_cursor()));
            }
        }
        WM_CHAR => app.on_char(wp.0 as u32),
        WM_COMMAND => {
            if lp.0 == 0 || (wp.0 >> 16) == 1 {
                app.command((wp.0 & 0xffff) as u32);
            }
        }
        WM_INITMENUPOPUP => app.update_menu(),
        WM_TIMER => match wp.0 {
            T_ANTS => {
                app.ants_phase = (app.ants_phase + 1) & 7;
                if let Some(b) = app.ed.doc.sel.as_ref().and_then(|m| m.bounds()) {
                    let c = app.lay().canvas;
                    let sr = app.view.rect_to_screen(b).inflate(2).intersect(Rect::new(0, 0, rw(&c), rh(&c)));
                    if !sr.is_empty() {
                        app.inval(&rect(c.left + sr.x0, c.top + sr.y0, c.left + sr.x1, c.top + sr.y1));
                    }
                }
            }
            T_AUTOSAVE => app.autosave_tick(),
            _ => {}
        },
        WM_ACTIVATE => {
            app.active = (wp.0 & 0xffff) as u32 != WA_INACTIVE;
            if !app.active {
                app.space = false;
            }
            app.update_ants();
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_NOTIFY => {
            let hdr = &*(lp.0 as *const NMHDR);
            if hdr.code == TTN_GETDISPINFOW {
                let di = &mut *(lp.0 as *mut NMTTDISPINFOW);
                app.tipbuf = w(&app.tip_text());
                di.lpszText = PWSTR(app.tipbuf.as_mut_ptr());
            }
        }
        WM_DROPFILES => {
            let h = HDROP(wp.0 as *mut _);
            let mut buf = vec![0u16; 2048];
            let got = DragQueryFileW(h, 0, Some(&mut buf)) > 0;
            DragFinish(h);
            if got && app.confirm_discard() {
                app.open_path(&gcore::from_w(&buf));
            }
        }
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE if !app.theme_forced => {
            let dark = gcore::is_dark();
            if dark != app.th.dark {
                app.th = ui::theme(dark);
                gcore::modern_menus(false);
                gcore::dark_titlebar(hwnd, dark);
                app.stale_all = true;
                let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_FRAME);
            }
        }
        WM_DPICHANGED => {
            app.dpi = ((wp.0 >> 16) & 0xffff) as i32;
            app.make_fonts();
            let r = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            app.relayout();
        }
        WM_UAHDRAWMENU if app.th.dark => {
            let um = &*(lp.0 as *const UahMenu);
            let mut mbi = MENUBARINFO { cbSize: std::mem::size_of::<MENUBARINFO>() as u32, ..Default::default() };
            if GetMenuBarInfo(hwnd, OBJID_MENU, 0, &mut mbi).is_ok() {
                let mut wr = RECT::default();
                let _ = GetWindowRect(hwnd, &mut wr);
                let mut rc = mbi.rcBar;
                let _ = OffsetRect(&mut rc, -wr.left, -wr.top);
                gcore::fill(um.hdc, &rc, app.th.panel);
            }
            return LRESULT(1);
        }
        WM_UAHDRAWMENUITEM if app.th.dark => {
            let d = &*(lp.0 as *const UahDrawMenuItem);
            let mut buf = [0u16; 128];
            let mut mii = MENUITEMINFOW { cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32, fMask: MIIM_STRING, dwTypeData: PWSTR(buf.as_mut_ptr()), cch: 127, ..Default::default() };
            let _ = GetMenuItemInfoW(d.um.hmenu, d.umi.pos as u32, true, &mut mii);
            let st = d.dis.itemState;
            let hot = st.0 & (ODS_HOTLIGHT.0 | ODS_SELECTED.0) != 0;
            gcore::fill(d.um.hdc, &d.dis.rcItem, if hot { app.th.hover } else { app.th.panel });
            let n = (mii.cch as usize).min(127);
            let mut rc = d.dis.rcItem;
            let old = SelectObject(d.um.hdc, app.font.into());
            SetBkMode(d.um.hdc, TRANSPARENT);
            SetTextColor(d.um.hdc, if st.0 & ODS_INACTIVE.0 != 0 { app.th.dim } else { app.th.fg });
            let fmt = DT_CENTER | DT_SINGLELINE | DT_VCENTER | if st.0 & ODS_NOACCEL.0 != 0 { DT_HIDEPREFIX } else { DRAW_TEXT_FORMAT(0) };
            if n > 0 {
                DrawTextW(d.um.hdc, &mut buf[..n], &mut rc, fmt);
            }
            SelectObject(d.um.hdc, old);
            return LRESULT(1);
        }
        WM_NCPAINT | WM_NCACTIVATE if app.th.dark => {
            let r = DefWindowProcW(hwnd, msg, wp, lp);
            // The light line Windows draws under the menu bar.
            let mut cr = gcore::client(hwnd);
            let mut pts = [POINT { x: cr.left, y: cr.top }, POINT { x: cr.right, y: cr.bottom }];
            MapWindowPoints(Some(hwnd), None, &mut pts);
            let mut wr = RECT::default();
            let _ = GetWindowRect(hwnd, &mut wr);
            cr = rect(pts[0].x - wr.left, pts[0].y - wr.top - 1, pts[1].x - wr.left, pts[0].y - wr.top);
            let dc = GetWindowDC(Some(hwnd));
            gcore::fill(dc, &cr, app.th.panel);
            ReleaseDC(Some(hwnd), dc);
            return r;
        }
        WM_APP_START => app.started(wp.0),
        WM_CLOSE => {
            if app.confirm_discard() {
                // Clean exit: nothing to recover next time.
                if let Some(t) = app.autosave_thread.take() {
                    let _ = t.join();
                }
                io::delete_recovery();
                let _ = DestroyWindow(hwnd);
            }
        }
        WM_DESTROY => {
            gcore::set_state::<App>(hwnd, std::ptr::null_mut());
            PostQuitMessage(0);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

impl App {
    pub fn make_fonts(&mut self) {
        unsafe {
            for f in [self.font, self.small, self.icons] {
                if !f.0.is_null() {
                    let _ = DeleteObject(f.into());
                }
            }
        }
        self.font = gcore::font(self.s(13), 400, gcore::UI_FACE);
        self.small = gcore::font(self.s(11), 400, gcore::UI_FACE);
        // Grayscale anti-aliasing for the icon font: ClearType would tint thin glyph strokes.
        let mut lf = LOGFONTW { lfHeight: -self.s(16), lfWeight: 400, lfQuality: ANTIALIASED_QUALITY, ..Default::default() };
        for (i, c) in gcore::ICON_FACE.encode_utf16().take(31).enumerate() {
            lf.lfFaceName[i] = c;
        }
        self.icons = unsafe { CreateFontIndirectW(&lf) };
        self.icon_cache.clear();
    }

    fn update_menu(&self) {
        unsafe {
            let chk = |id: u32, on: bool| {
                CheckMenuItem(self.menu, id, (MF_BYCOMMAND | if on { MF_CHECKED } else { MF_UNCHECKED }).0);
            };
            let en = |id: u32, on: bool| {
                let _ = EnableMenuItem(self.menu, id, MF_BYCOMMAND | if on { MF_ENABLED } else { MF_GRAYED });
            };
            let d = &self.ed.doc;
            chk(ID_GRID, self.grid);
            chk(ID_PANELS, self.panels);
            chk(ID_LLOCK, d.layer().is_some_and(|l| l.lock_alpha));
            en(ID_UNDO, self.ed.hist.can_undo() || self.ed.busy());
            en(ID_REDO, self.ed.hist.can_redo() && !self.ed.busy());
            en(ID_PASTE, io::clipboard_has_image());
            en(ID_PASTENEW, io::clipboard_has_image());
            let sel = d.sel.is_some() || self.ed.floating();
            en(ID_DESEL, sel);
            en(ID_CROPSEL, d.sel.is_some());
            en(ID_DELETE, sel);
            en(ID_LDEL, d.layers.len() > 1);
            en(ID_LMERGE, d.active_index() > 0);
            en(ID_LFLAT, d.layers.len() > 1);
            en(ID_LUP, d.active_index() + 1 < d.layers.len());
            en(ID_LDOWN, d.active_index() > 0);
        }
    }

    /// One scripted UI event, delivered straight to this window's handlers (no real input):
    /// `down X Y [right|middle|dbl]`, `move X Y`, `up X Y`, `wheel DELTA X Y`, `key NAME`,
    /// `char C`, `cmd ID`, `mods [shift] [ctrl] [alt]`, `zoom PERCENT`, `canvas X Y` style
    /// coordinates are client pixels; `cdown/cmove/cup X Y` take canvas coordinates instead.
    unsafe fn ui_step(&mut self, line: &str) -> Result<(), String> {
        let a: Vec<&str> = line.split_whitespace().collect();
        let n = |i: usize| a.get(i).and_then(|v| v.parse::<i32>().ok()).ok_or_else(|| "bad arguments".to_string());
        let has = |k: &str| a.iter().any(|v| *v == k);
        let cpt = |app: &App| -> Result<(i32, i32), String> {
            let c = app.lay().canvas;
            // Middle of the canvas pixel, in client coordinates.
            let (x, y) = app.view.to_screen(n(1)? as f64 + 0.5, n(2)? as f64 + 0.5);
            Ok((c.left + x.floor() as i32, c.top + y.floor() as i32))
        };
        match a.first().copied().unwrap_or("") {
            "down" => self.on_mouse_down(n(1)?, n(2)?, has("right"), has("middle"), has("dbl")),
            "move" => self.on_mouse_move(n(1)?, n(2)?),
            "up" => self.on_mouse_up(n(1)?, n(2)?),
            "cdown" => {
                let (x, y) = cpt(self)?;
                self.on_mouse_down(x, y, has("right"), has("middle"), has("dbl"));
            }
            "cmove" => {
                let (x, y) = cpt(self)?;
                self.on_mouse_move(x, y);
            }
            "cup" => {
                let (x, y) = cpt(self)?;
                self.on_mouse_up(x, y);
            }
            "wheel" => {
                let mut p = POINT { x: n(2)?, y: n(3)? };
                let _ = ClientToScreen(self.hwnd, &mut p);
                self.on_wheel(n(1)?, p.x, p.y);
            }
            "key" => {
                let k = a.get(1).copied().unwrap_or("");
                let vk = match k {
                    "enter" => VK_RETURN,
                    "esc" => VK_ESCAPE,
                    "delete" => VK_DELETE,
                    "tab" => VK_TAB,
                    "left" => VK_LEFT,
                    "right" => VK_RIGHT,
                    "up" => VK_UP,
                    "down" => VK_DOWN,
                    "space" => VK_SPACE,
                    "[" => VK_OEM_4,
                    "]" => VK_OEM_6,
                    _ if k.len() == 1 => VIRTUAL_KEY(k.to_ascii_uppercase().as_bytes()[0] as u16),
                    _ => return Err("unknown key".into()),
                };
                self.on_key_down(vk);
                if vk == VK_SPACE && has("release") {
                    self.space = false;
                }
            }
            "char" => {
                for c in line[4..].trim().chars() {
                    self.on_char(c as u32);
                }
            }
            "cmd" => self.command(n(1)? as u32),
            "mods" => TEST_MODS.store(has("shift") as i32 | (has("ctrl") as i32) << 1 | (has("alt") as i32) << 2, Ordering::Relaxed),
            "zoom" => self.set_zoom(n(1)? as f64 / 100.0, None),
            "expect_tool" => {
                let want = a.get(1).copied().unwrap_or("");
                let got = crate::editor::TOOLS.iter().find(|t| t.0 == self.ed.tool).map(|t| t.3).unwrap_or("");
                if got != want {
                    return Err(format!("tool is {got}"));
                }
            }
            "expect_zoom" => {
                let got = (self.view.zoom * 100.0).round() as i32;
                if got != n(1)? {
                    return Err(format!("zoom is {got}"));
                }
            }
            "expect_title" => {
                let want = line[12..].trim();
                let got = format!("{}{}", self.title_name(), if self.ed.modified() { "*" } else { "" });
                if got != want {
                    return Err(format!("title is {got}"));
                }
            }
            _ => return Err("unknown ui command".into()),
        }
        Ok(())
    }

    /// Things to do once the window is up: open the file, offer recovery, run test switches.
    fn started(&mut self, _wp: usize) {
        let args = self.args.take().unwrap_or_default();
        if let Some(f) = &args.file {
            self.open_path(f);
        } else if args.script.is_none() && args.ui.is_none() {
            self.offer_recovery();
        }
        if let Some(sp) = &args.script {
            let mut log = Vec::new();
            match std::fs::read_to_string(sp) {
                Ok(text) => {
                    // Lines starting with "ui" go through the window's own input handlers
                    // (hit testing, view transform, capture); the rest drive the editor.
                    let mut fails = 0;
                    for (n, line) in text.lines().enumerate() {
                        let t = line.trim();
                        if let Some(rest) = t.strip_prefix("ui ") {
                            if let Err(e) = unsafe { self.ui_step(rest) } {
                                fails += 1;
                                log.push(format!("FAIL line {}: {t}: {e}", n + 1));
                            }
                        } else {
                            let before = log.len();
                            fails += crate::script::run(&mut self.ed, line, &mut log);
                            for l in log.iter_mut().skip(before) {
                                *l = l.replace("line 1:", &format!("line {}:", n + 1));
                            }
                        }
                        self.sync();
                    }
                    TEST_MODS.store(-1, Ordering::Relaxed);
                    log.push(format!("script finished, {fails} failure(s)"));
                }
                Err(e) => log.push(format!("FAIL cannot read script: {e}")),
            }
            if let Some(lp) = &args.log {
                let _ = std::fs::write(lp, log.join("\n") + "\n");
            }
            self.sync();
            self.zoom_fit(false);
        }
        if let Some(p) = &args.export {
            self.ed.commit_pending();
            if let Some(s) = io::flat_surface(&self.ed.doc) {
                let _ = io::save_image(&s, p, Fmt::Png, 0);
            }
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            return;
        }
        if let Some(name) = &args.ui {
            match name.as_str() {
                "color" => self.pick_color(false),
                "new" => self.cmd_new(),
                "resize" => self.cmd_resize(),
                "canvas" => self.cmd_canvas(),
                "saveas" => {
                    self.save(true);
                }
                "brightness" => self.cmd_adjust(ID_ABC),
                "huesat" => self.cmd_adjust(ID_AHS),
                "blur" => self.cmd_adjust(ID_ABLUR),
                "color2alpha" => self.cmd_adjust(ID_AC2A),
                "rename" => self.cmd_rename(self.ed.doc.active_index()),
                "nopanels" => self.command(ID_PANELS),
                z if z.starts_with("zoom=") => {
                    if let Ok(v) = z[5..].parse::<f64>() {
                        self.set_zoom(v / 100.0, None);
                    }
                }
                _ => {}
            }
        }
    }
}

fn build_menu() -> HMENU {
    unsafe {
        let bar = CreateMenu().unwrap_or_default();
        let add = |title: &str, items: &[(&str, u32)]| {
            let m = CreatePopupMenu().unwrap_or_default();
            for &(label, id) in items {
                if label == "-" {
                    let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
                } else {
                    let t = w(label);
                    let _ = AppendMenuW(m, MF_STRING, id as usize, pcw(&t));
                }
            }
            let t = w(title);
            let _ = AppendMenuW(bar, MF_POPUP, m.0 as usize, pcw(&t));
        };
        add("&File", &[("&New...\tCtrl+N", ID_NEW), ("&Open...\tCtrl+O", ID_OPEN), ("-", 0), ("&Save\tCtrl+S", ID_SAVE), ("Save &as...\tCtrl+Shift+S", ID_SAVEAS), ("-", 0), ("E&xit\tAlt+F4", ID_EXIT)]);
        add(
            "&Edit",
            &[
                ("&Undo\tCtrl+Z", ID_UNDO),
                ("&Redo\tCtrl+Y", ID_REDO),
                ("-", 0),
                ("Cu&t\tCtrl+X", ID_CUT),
                ("&Copy\tCtrl+C", ID_COPY),
                ("Copy &merged (all layers)\tCtrl+Shift+C", ID_COPYM),
                ("&Paste as new layer\tCtrl+V", ID_PASTE),
                ("Paste into &new image\tCtrl+Alt+V", ID_PASTENEW),
                ("-", 0),
                ("&Delete selection (make transparent)\tDel", ID_DELETE),
                ("Select &all\tCtrl+A", ID_SELALL),
                ("D&eselect\tCtrl+D", ID_DESEL),
                ("&Invert selection\tCtrl+I", ID_INVSEL),
                ("-", 0),
                ("Flip selection &horizontally", ID_FLIPSELH),
                ("Flip selection &vertically", ID_FLIPSELV),
                ("R&otate selection 90\u{b0}", ID_ROTSEL),
            ],
        );
        add("&View", &[("Zoom &in\tCtrl++", ID_ZIN), ("Zoom &out\tCtrl+-", ID_ZOUT), ("&Fit to window\tCtrl+0", ID_ZFIT), ("&Actual size (100 %)\tCtrl+1", ID_Z100), ("-", 0), ("Pixel &grid (at 800 % and above)\tCtrl+G", ID_GRID), ("Side &panels\tTab", ID_PANELS)]);
        add(
            "&Image",
            &[
                ("&Resize image...\tCtrl+R", ID_RESIZE),
                ("&Canvas size...", ID_CANVAS),
                ("-", 0),
                ("Crop to &selection\tCtrl+Shift+X", ID_CROPSEL),
                ("&Trim transparent borders", ID_TRIM),
                ("-", 0),
                ("Rotate 90\u{b0} &right", ID_ROT90),
                ("Rotate 90\u{b0} &left", ID_ROT270),
                ("Rotate &180\u{b0}", ID_ROT180),
                ("Flip &horizontal", ID_FLIPH),
                ("Flip &vertical", ID_FLIPV),
            ],
        );
        add(
            "&Layer",
            &[
                ("&New layer\tCtrl+Shift+N", ID_LADD),
                ("&Duplicate layer\tCtrl+J", ID_LDUP),
                ("D&elete layer", ID_LDEL),
                ("-", 0),
                ("&Merge down\tCtrl+E", ID_LMERGE),
                ("&Flatten image", ID_LFLAT),
                ("-", 0),
                ("Move &up", ID_LUP),
                ("Move d&own", ID_LDOWN),
                ("-", 0),
                ("&Rename...", ID_LRENAME),
                ("Lock &transparency", ID_LLOCK),
            ],
        );
        add(
            "&Adjust",
            &[
                ("&Brightness / Contrast...", ID_ABC),
                ("&Hue / Saturation...", ID_AHS),
                ("&Levels...", ID_ALEVELS),
                ("&Auto contrast", ID_AAUTO),
                ("-", 0),
                ("&Invert colors\tCtrl+Shift+I", ID_AINV),
                ("&Grayscale", ID_AGRAY),
                ("-", 0),
                ("Bl&ur...", ID_ABLUR),
                ("&Sharpen...", ID_ASHARP),
                ("-", 0),
                ("&Color to transparent...", ID_AC2A),
            ],
        );
        add("&Help", &[("&Keyboard and mouse", ID_KEYS)]);
        bar
    }
}

unsafe fn accelerators() -> HACCEL {
    let c = FCONTROL | FVIRTKEY;
    let cs = FCONTROL | FSHIFT | FVIRTKEY;
    let ca = FCONTROL | FALT | FVIRTKEY;
    let k = |f: ACCEL_VIRT_FLAGS, key: u16, cmd: u32| ACCEL { fVirt: f, key, cmd: cmd as u16 };
    let t = [
        k(c, b'N' as u16, ID_NEW),
        k(c, b'O' as u16, ID_OPEN),
        k(c, b'S' as u16, ID_SAVE),
        k(cs, b'S' as u16, ID_SAVEAS),
        k(c, b'Z' as u16, ID_UNDO),
        k(c, b'Y' as u16, ID_REDO),
        k(cs, b'Z' as u16, ID_REDO),
        k(c, b'X' as u16, ID_CUT),
        k(c, b'C' as u16, ID_COPY),
        k(cs, b'C' as u16, ID_COPYM),
        k(c, b'V' as u16, ID_PASTE),
        k(ca, b'V' as u16, ID_PASTENEW),
        k(c, b'A' as u16, ID_SELALL),
        k(c, b'D' as u16, ID_DESEL),
        k(c, b'I' as u16, ID_INVSEL),
        k(cs, b'I' as u16, ID_AINV),
        k(c, VK_OEM_PLUS.0, ID_ZIN),
        k(c, VK_ADD.0, ID_ZIN),
        k(c, VK_OEM_MINUS.0, ID_ZOUT),
        k(c, VK_SUBTRACT.0, ID_ZOUT),
        k(c, b'0' as u16, ID_ZFIT),
        k(c, VK_NUMPAD0.0, ID_ZFIT),
        k(c, b'1' as u16, ID_Z100),
        k(c, VK_NUMPAD1.0, ID_Z100),
        k(c, b'G' as u16, ID_GRID),
        k(c, b'R' as u16, ID_RESIZE),
        k(cs, b'X' as u16, ID_CROPSEL),
        k(cs, b'N' as u16, ID_LADD),
        k(c, b'J' as u16, ID_LDUP),
        k(c, b'E' as u16, ID_LMERGE),
    ];
    CreateAcceleratorTableW(&t).unwrap_or_default()
}

fn initial_doc(args: &Args) -> Document {
    let (w, h) = args.size.unwrap_or((1280, 720));
    let mut doc = Document::new(w, h, 0xFFFF_FFFF).or_else(|| Document::new(800, 600, 0xFFFF_FFFF)).or_else(|| Document::new(64, 64, 0));
    if let (Some(d), Some(n)) = (doc.as_mut(), args.layers) {
        for i in 1..n.min(64) {
            d.add_layer(&format!("Layer {}", i + 1));
        }
    }
    match doc {
        Some(d) => d,
        // Not even 64x64 could be allocated: nothing sensible is left to do.
        None => std::process::exit(3),
    }
}

/// The normal, windowed application.
pub fn run(args: Args) -> i32 {
    unsafe {
        gcore::modern_menus(false);
        gcore::register_class(CLASS, wnd_proc, CS_DBLCLKS);
        let hwnd = gcore::create_window(CLASS, APP_NAME, WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, WINDOW_EX_STYLE(0), rect(CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT + 1280, CW_USEDEFAULT + 800), None);
        if hwnd.0.is_null() {
            return 1;
        }
        let dark = args.theme.unwrap_or_else(gcore::is_dark);
        let mut ed = Editor::new(initial_doc(&args));
        ed.text_raster = Some(Box::new(crate::textr::GdiText));
        dlg::NOACTIVATE.store(args.noactivate, Ordering::Relaxed);
        let app = Box::into_raw(Box::new(App {
            hwnd,
            ed,
            path: String::new(),
            name: "Untitled".into(),
            view: ViewXf { zoom: 1.0, sx: 0, sy: 0 },
            viewbuf: Vec::new(),
            vw: 0,
            vh: 0,
            stale: Rect::EMPTY,
            stale_all: true,
            back: BackBuf::empty(),
            th: ui::theme(dark),
            font: HFONT::default(),
            small: HFONT::default(),
            icons: HFONT::default(),
            dpi: gcore::dpi(hwnd),
            panels: true,
            grid: true,
            cap: Cap::None,
            hot: Hit::None,
            space: false,
            ants_phase: 0,
            ants_on: false,
            active: false,
            palette: PALETTE.iter().map(|c| 0xFF00_0000 | c).collect(),
            recent: Vec::new(),
            opts: Vec::new(),
            opts_tool: None,
            layer_scroll: 0,
            hist_scroll: i32::MAX,
            hist_follow: true,
            drop_at: None,
            mouse: (-10000, -10000),
            cursor_r: RECT::default(),
            menu: build_menu(),
            tip: HWND::default(),
            tipbuf: Vec::new(),
            fonts: Vec::new(),
            clip_seq: 0,
            clip_at: (0, 0),
            autosave_on: false,
            autosaved_id: 0,
            autosave_busy: Arc::new(AtomicBool::new(false)),
            autosave_thread: None,
            flat_notice: false,
            flat_matte_known: false,
            theme_forced: args.theme.is_some(),
            args: None,
            save_quality: 90,
            save_matte: 0,
            startlog: args.startlog.clone(),
            pressure: 1.0,
            icon_cache: Vec::new(),
        }));
        let a = &mut *app;
        a.make_fonts();
        let _ = SetMenu(hwnd, Some(a.menu));
        gcore::dark_titlebar(hwnd, dark);
        a.tip = make_tooltip(hwnd, dark);
        gcore::set_state(hwnd, app);
        // Size the window for the monitor it opened on: roomy, but always fully on screen.
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
            let wa = mi.rcWork;
            let (ww, wh) = ((wa.right - wa.left).max(200), (wa.bottom - wa.top).max(200));
            let (w, h) = (sc(hwnd, 1400).min(ww * 92 / 100), sc(hwnd, 900).min(wh * 94 / 100));
            let _ = SetWindowPos(hwnd, None, wa.left + (ww - w) / 2, wa.top + (wh - h) / 2, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        } else {
            let _ = SetWindowPos(hwnd, None, 0, 0, sc(hwnd, 1280), sc(hwnd, 800), SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        DragAcceptFiles(hwnd, true);
        a.build_opts();
        a.zoom_fit(false);
        a.update_title();
        if args.offscreen {
            // Test runs: keep the window off the visible desktop so it cannot get in the way.
            let _ = SetWindowPos(hwnd, None, -30000, -30000, sc(hwnd, 1256), sc(hwnd, 684), SWP_NOZORDER | SWP_NOACTIVATE);
        }
        let noact = args.noactivate;
        a.args = Some(args);
        // Show first, then do anything slow (opening a big file) behind a visible window.
        let _ = ShowWindow(hwnd, if noact { SW_SHOWNOACTIVATE } else { SW_SHOW });
        let _ = PostMessageW(Some(hwnd), WM_APP_START, WPARAM(0), LPARAM(0));
        let acc = accelerators();
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            if m.hwnd == hwnd && TranslateAcceleratorW(hwnd, acc, &m) != 0 {
                continue;
            }
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        m.wParam.0 as i32
    }
}

unsafe fn make_tooltip(owner: HWND, dark: bool) -> HWND {
    use gcore::windows::core::PCWSTR;
    let tip = CreateWindowExW(WS_EX_TOPMOST, TOOLTIPS_CLASSW, PCWSTR::null(), WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX), 0, 0, 0, 0, Some(owner), None, Some(gcore::hinst()), None).unwrap_or_default();
    let mut ti = TTTOOLINFOW {
        cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
        uFlags: TTF_SUBCLASS,
        hwnd: owner,
        uId: 1,
        rect: rect(0, 0, 20000, 20000),
        lpszText: PWSTR(-1isize as *mut u16), // LPSTR_TEXTCALLBACK
        ..Default::default()
    };
    SendMessageW(tip, TTM_ADDTOOLW, Some(WPARAM(0)), Some(LPARAM(&mut ti as *mut _ as isize)));
    if dark {
        let t = w("DarkMode_Explorer");
        let _ = SetWindowTheme(tip, pcw(&t), None);
    }
    tip
}

// ---------- headless modes ----------

/// `--hidden`: run a script and/or export without ever creating a window.
pub fn headless(args: &Args) -> i32 {
    let mut ed = Editor::new(initial_doc(args));
    ed.text_raster = Some(Box::new(crate::textr::GdiText));
    let mut log = Vec::new();
    let mut fails = 0;
    if let Some(f) = &args.file {
        match io::open_document(f) {
            Ok((doc, _)) => ed.reset(doc, "Open"),
            Err(e) => {
                fails += 1;
                log.push(format!("FAIL open {f}: {e}"));
            }
        }
    }
    if let Some(sp) = &args.script {
        match std::fs::read_to_string(sp) {
            Ok(text) => fails += crate::script::run(&mut ed, &text, &mut log),
            Err(e) => {
                fails += 1;
                log.push(format!("FAIL cannot read script: {e}"));
            }
        }
    }
    if let Some(p) = &args.export {
        ed.commit_pending();
        let ok = io::flat_surface(&ed.doc).is_some_and(|s| io::save_image(&s, p, Fmt::Png, 0).is_ok());
        if !ok {
            fails += 1;
            log.push(format!("FAIL export {p}"));
        }
    }
    log.push(format!("{fails} failure(s)"));
    if let Some(lp) = &args.log {
        let _ = std::fs::write(lp, log.join("\n") + "\n");
    }
    fails.min(100) as i32
}

fn now_ms() -> f64 {
    use gcore::windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut c, mut f) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    c as f64 * 1000.0 / f.max(1) as f64
}

/// `--bench <file>`: replay a long brush stroke on a 4000x3000 canvas with 10 painted layers
/// and report the cost per pointer sample of (a) the editor update and (b) recompositing and
/// re-rendering the dirty part of a 1600x900 viewport, at fit zoom and at 100 %.
pub fn bench(args: &Args) -> i32 {
    let Some(out) = &args.bench else { return 2 };
    let layers = args.layers.unwrap_or(10).clamp(1, 64);
    let (w, h) = args.size.unwrap_or((4000, 3000));
    let Some(doc) = Document::new(w, h, 0xFFFF_FFFF) else { return 2 };
    let mut ed = Editor::new(doc);
    let mut rep = String::new();
    // Give every extra layer real content so each tile has several contributors.
    for i in 1..layers {
        ed.add_layer();
        ed.set_tool(Tool::Ellipse);
        ed.opts.shape_mode = 1;
        ed.fg = 0x6000_0000 | (0x1F3F7F * i);
        let k = i as f32 / layers as f32;
        ed.pointer_down((w as f32 * 0.1 * k, h as f32 * 0.1 * k), false, Mods::default(), 1.0);
        ed.pointer_move((w as f32 * (0.6 + 0.4 * k), h as f32 * (0.6 + 0.4 * k)), Mods::default(), 1.0);
        ed.pointer_up((0.0, 0.0), Mods::default());
        ed.commit_pending();
    }
    ed.set_tool(Tool::Brush);
    ed.opts.brush_size = 30;
    ed.opts.brush_hard = 60;
    ed.fg = 0xFF10_60C0;
    let (vw, vh) = (1600, 900);
    let mut viewbuf = vec![0u32; (vw * vh) as usize];
    let st = ViewStyle { bg: 0x202020, chk_a: 0xFFFFFF, chk_b: 0xD0D0D0, grid: false, grid_rgb: 0 };
    for (label, zoom) in [("fit", (vw as f64 / w as f64).min(vh as f64 / h as f64)), ("100%", 1.0)] {
        let xf = ViewXf { zoom, sx: 0, sy: 0 };
        // First full render (cold compositor cache).
        ed.take_dirty();
        let t0 = now_ms();
        view::render(&mut ed.comp, &ed.doc, &xf, &mut viewbuf, vw, vh, Rect::new(0, 0, vw, vh), &st);
        let cold = now_ms() - t0;
        let t0 = now_ms();
        view::render(&mut ed.comp, &ed.doc, &xf, &mut viewbuf, vw, vh, Rect::new(0, 0, vw, vh), &st);
        let warm = now_ms() - t0;
        // A long looping stroke: 1500 samples, about 6 px apart.
        let n = 1500;
        let pt = |i: i32| {
            let t = i as f32 / n as f32;
            let (cx, cy) = (w as f32 * (0.1 + 0.8 * t), h as f32 * 0.5);
            (cx + (t * 60.0).cos() * h as f32 * 0.08, cy + (t * 47.0).sin() * h as f32 * 0.35)
        };
        let (mut s_sum, mut s_max, mut r_sum, mut r_max) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        ed.pointer_down(pt(0), false, Mods::default(), 1.0);
        for i in 1..n {
            let t0 = now_ms();
            ed.pointer_move(pt(i), Mods::default(), 1.0);
            let t1 = now_ms();
            let (full, r) = ed.take_dirty();
            let sr = if full { Rect::new(0, 0, vw, vh) } else { xf.rect_to_screen(r).inflate(1) };
            view::render(&mut ed.comp, &ed.doc, &xf, &mut viewbuf, vw, vh, sr, &st);
            let t2 = now_ms();
            s_sum += t1 - t0;
            s_max = s_max.max(t1 - t0);
            r_sum += t2 - t1;
            r_max = r_max.max(t2 - t1);
        }
        let t0 = now_ms();
        ed.pointer_up(pt(n - 1), Mods::default());
        let commit = now_ms() - t0;
        rep += &format!(
            "canvas {w}x{h}, {layers} layers, brush 30 px, view {vw}x{vh} at {label} ({:.1} %)\n  full view render: cold {cold:.2} ms, warm {warm:.2} ms\n  stroke segment:   avg {:.3} ms, max {:.3} ms\n  repaint (recomposite + view render of the dirty rect): avg {:.3} ms, max {:.3} ms\n  commit (push undo state): {commit:.3} ms, undo memory {:.1} MB\n",
            zoom * 100.0,
            s_sum / (n - 1) as f64,
            s_max,
            r_sum / (n - 1) as f64,
            r_max,
            ed.hist.mem() as f64 / 1048576.0
        );
        let t0 = now_ms();
        ed.undo();
        ed.take_dirty();
        rep += &format!("  undo: {:.3} ms\n", now_ms() - t0);
    }
    match std::fs::write(out, rep) {
        Ok(()) => 0,
        Err(_) => 2,
    }
}
