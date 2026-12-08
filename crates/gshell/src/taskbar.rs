//! The taskbar: Start button, running-window buttons, tray icons, clock, show-desktop.
//!
//! Idle cost: the only standing timer is the clock, which fires once a minute on the minute
//! boundary. The window list is driven by shell-hook messages. In test mode (explorer running)
//! a 3 s poll mirrors explorer's tray; in shell mode dead tray icons are pruned every 30 s
//! while there are icons. While a fullscreen application is in front both are stopped.
use crate::anim;
use crate::icons::{self, Img};
use crate::tray::{self, TrayIcon};
use crate::ui::*;
use crate::{center, desktop, notify, overflow, startmenu, taskview, thumbs};
use gcore::windows::core::PCWSTR;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, DATE_LONGDATE, DATE_SHORTDATE, TIME_NOSECONDS};
use gcore::windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
use gcore::windows::Win32::System::SystemInformation::GetLocalTime;
use gcore::windows::Win32::UI::Controls::*;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{fill, pcw, rect, sc, text, w, Paint};
use std::rc::Rc;

/// A lone tap of the Win key (posted by the keyboard hook thread).
pub const WM_STARTKEY: u32 = WM_APP + 1;
/// Ctrl+Shift+Esc (posted by the keyboard hook thread).
pub const WM_TASKMGR: u32 = WM_APP + 2;
/// Esc while the thumbnail flyout is open (posted by the keyboard hook thread).
pub const WM_ESCKEY: u32 = WM_APP + 3;
/// The toast listener thread reports the system's toasts (lParam = boxed `toasts::Batch`).
pub const WM_TOASTS: u32 = WM_APP + 4;
/// The Run dialog was just asked for: bring it to the foreground once it exists.
pub const WM_RUNFRONT: u32 = WM_APP + 5;
/// Test mode: explorer's process ended and no other Shell_TrayWnd appeared (posted by the
/// watcher thread in main.rs).
pub const WM_EXPLORER_GONE: u32 = WM_APP + 6;
pub const TITLE: &str = "GopherTaskbar";
/// Registered message that toggles the notification center (`gshell --center`).
pub const CENTER_MSG: &str = "GopherShellCenter";
/// WM_COPYDATA dwData of `gshell --notify-test`: "title\0text\0" in UTF-16.
pub const NOTIFY_TEST: usize = 0x474E_5446;
/// Registered message that makes a running shell leave cleanly (`gshell --exit`).
pub const EXIT_MSG: &str = "GopherShellExit";
/// Registered message that makes a running shell leave WITHOUT starting explorer, so that an
/// updated gshell.exe can be started in its place (`gshell --restart`).
pub const RESTART_MSG: &str = "GopherShellRestart";
/// Registered message that opens the task view (`gshell --taskview`); wParam 1 = close it
/// again after four seconds.
pub const TASKVIEW_MSG: &str = "GopherShellTaskView";
/// WM_COPYDATA dwData of `gshell --shell-info <file>`: the file path in UTF-16.
pub const SHELL_INFO: usize = 0x4753_4849;

const HK_FILES: i32 = 1;
const HK_RUN: i32 = 2;
const HK_DESK: i32 = 3;
const HK_UP: i32 = 4;
const HK_DOWN: i32 = 5;
const HK_LEFT: i32 = 6;
const HK_RIGHT: i32 = 7;
const HK_SETTINGS: i32 = 8;
const HK_MIN: i32 = 9;
const HK_SNAP_FULL: i32 = 10;
const HK_SNAP_REGION: i32 = 11;
const HK_SNAP_WINDOW: i32 = 12;
const HK_WINX: i32 = 13;
const HK_CENTER: i32 = 14;
/// Esc, registered only while the thumbnail flyout is open in test mode (see `set_flyout_open`).
pub const HK_ESC: i32 = 15;
const HK_SEARCH: i32 = 16;
const HK_PROJECT: i32 = 17;
const HK_ABOUT: i32 = 18;
const HK_TASKVIEW: i32 = 19;
/// Win+1 .. Win+9 are HK_NUM + 1 ..= HK_NUM + 9.
const HK_NUM: i32 = 20;

/// Minute clock (re-armed after every tick, aligned to the minute boundary).
const T_CLOCK: usize = 1;
/// Test mode only: mirror explorer's tray + resync the window list, every 3 s.
const T_POLL: usize = 2;
/// Shell mode only: drop tray icons of dead owners, every 30 s while there are icons.
const T_PRUNE: usize = 3;
/// One-shot: look again for a fullscreen window shortly after an activation / mode switch.
const T_FS: usize = 4;
/// One-shot: the mouse rested on a task button -> open the thumbnail flyout.
const T_HOVER: usize = 5;
/// One-shot: the mouse left the button and the flyout -> close the flyout.
const T_LEAVE: usize = 6;
/// Animation frames; exists only while a button is in motion.
const T_ANIM: usize = 7;
/// Short-lived: the Run dialog did not exist yet when it was to be raised; look again.
const T_RUNFRONT: usize = 8;
/// One-shot, shell mode only: 60 s after the start, run the background update check.
const T_UPDATE: usize = 9;
/// Registered message the control center (gcontrol.exe) sends after it changed one of our
/// registry-backed settings. wParam: 1 = pinned apps, 2 = do not disturb, 3 = tray icons;
/// anything else = all of them.
pub const SETTINGS_MSG: &str = "GopherSettingsChanged";

// Shell hook codes (wParam of the registered "SHELLHOOK" message, high bit masked off).
const HSHELL_WINDOWCREATED: u32 = 1;
const HSHELL_WINDOWDESTROYED: u32 = 2;
const HSHELL_WINDOWACTIVATED: u32 = 4; // | 0x8000 = HSHELL_RUDEAPPACTIVATED
const HSHELL_REDRAW: u32 = 6; // | 0x8000 = HSHELL_FLASH
const HSHELL_APPCOMMAND: u32 = 12;
const HSHELL_WINDOWREPLACED: u32 = 13;
const HSHELL_WINDOWREPLACING: u32 = 14;
const HSHELL_MONITORCHANGED: u32 = 16;
const HSHELL_FULLSCREEN_ENTER: u32 = 53;
const HSHELL_FULLSCREEN_EXIT: u32 = 54;

struct Task {
    hwnd: HWND,
    /// The window's own icon handle (not owned; null if it has none): tells us when to re-render.
    raw: HICON,
    /// The button icon, rendered at the bar's icon size.
    img: Option<Rc<Img>>,
    /// Grouping key: the owning executable's path (lowercase); for a packaged (UWP) app,
    /// which lives in the shared ApplicationFrameHost, `shell:AppsFolder\<AUMID>`.
    key: String,
    /// The window's AppUserModelID (empty if it has none).
    aumid: String,
}

/// An application pinned to the bar (HKCU\Software\Gopher\Taskbar, in bar order).
struct Pin {
    /// What gets launched: an executable or a shortcut.
    path: String,
    /// Executable it stands for (lowercase), matched against running windows. May be empty.
    key: String,
    /// AppUserModelID it stands for (packaged apps have no executable to match). May be empty.
    aumid: String,
    img: Option<Rc<Img>>,
}

/// One button on the bar: a pinned app (running or not) or a group of running windows.
struct Group {
    key: String,
    /// Indices into `Tb::tasks`; empty for a pinned app that is not running.
    tasks: Vec<usize>,
    /// Index into `Tb::pins`.
    pin: Option<usize>,
}

/// What a task button looks like right now, on its way to what it should look like.
struct Vis {
    /// Identity of the button across rebuilds of the group list.
    id: String,
    /// Left edge, in client pixels (slides when buttons appear, disappear or are reordered).
    x: f32,
    /// 0 -> 1 while a new button fades in.
    grow: f32,
    /// 0 -> 1 cross-fades of the hover and active backgrounds.
    hover: f32,
    active: f32,
    /// What the button looked like at the last rebuild (for the ghost it leaves behind).
    img: Option<Rc<Img>>,
    running: bool,
}

/// What is left of a button whose application closed: it fades and shrinks away in place
/// while its neighbours close the gap.
struct Ghost {
    x: f32,
    img: Option<Rc<Img>>,
    running: bool,
    /// 1 -> 0.
    fade: f32,
}

#[derive(PartialEq, Clone, Copy, Debug)]
enum Hit {
    None,
    Start,
    Task(usize),
    Chevron,
    Tray(usize),
    Batt,
    Net,
    Vol,
    Clock,
    Bell,
    Desk,
}

pub struct Tb {
    pub hwnd: HWND,
    pub shell_mode: bool,
    tasks: Vec<Task>,
    /// The buttons: pinned apps first (saved order), then running groups (session order).
    groups: Vec<Group>,
    pins: Vec<Pin>,
    /// Keys of the unpinned running groups, in bar order (reorderable for the session).
    order: Vec<String>,
    /// Task button under a pressed left button (group index, client x): may become a drag.
    bdrag: Option<(usize, i32)>,
    bdragging: bool,
    /// Client x of the cursor while a button is dragged (the button follows it).
    bdrag_x: i32,
    /// Parallel to `groups`.
    vis: Vec<Vis>,
    ghosts: Vec<Ghost>,
    anim_on: std::cell::Cell<bool>,
    anim_t: std::cell::Cell<u32>,
    /// False until the bar is fully created (no entrance animation for the initial buttons).
    started: bool,
    /// Battery (percent, charging) when the machine has one.
    batt: Option<(u8, bool)>,
    pub tray: Vec<TrayIcon>,
    hover: Hit,
    active: HWND,
    fullscreen: bool,
    clock_t: String,
    clock_d: String,
    f_text: HFONT,
    f_glyph: HFONT,
    f_small: HFONT,
    f_badge: HFONT,
    tip: HWND,
    tipbuf: Vec<u16>,
    shellhook: u32,
    exitmsg: u32,
    centermsg: u32,
    restartmsg: u32,
    taskviewmsg: u32,
    settingsmsg: u32,
    /// The background update check came due while a fullscreen application was in front:
    /// it runs when that application leaves the foreground.
    update_due: bool,
    /// Remaining attempts of T_RUNFRONT.
    run_tries: u32,
    min_all: Vec<HWND>,
    tracking: bool,
    poll_on: bool,
    prune_on: bool,
    /// Tray icon under a pressed left button (index, screen point): may become a drag.
    drag: Option<(usize, POINT)>,
    dragging: bool,
}

static mut TB: Option<Tb> = None;

pub fn try_st() -> Option<&'static mut Tb> {
    unsafe { (*std::ptr::addr_of_mut!(TB)).as_mut() }
}

/// Is a fullscreen application in front (the bar is out of the way and must stay quiet)?
pub fn is_fullscreen() -> bool {
    try_st().is_some_and(|s| s.fullscreen)
}

/// The taskbar window (null before it exists).
pub fn bar_hwnd() -> HWND {
    try_st().map(|s| s.hwnd).unwrap_or_default()
}

struct Layout {
    start: RECT,
    tasks_x: i32,
    task_w: i32,
    chev: RECT,
    tray_x: i32,
    cell: i32,
    batt: RECT,
    net: RECT,
    vol: RECT,
    clock: RECT,
    bell: RECT,
    desk: RECT,
}

impl Tb {
    /// Indices of the drawable tray icons that live on the bar (`false`) or in the panel (`true`).
    pub fn tray_list(&self, overflow: bool) -> Vec<usize> {
        self.tray.iter().enumerate().filter(|(_, i)| !i.hidden && !i.icon.is_invalid() && i.overflow == overflow).map(|(i, _)| i).collect()
    }

    /// The "show hidden icons" arrow exists while something is hidden (or could be dropped on it).
    fn show_chevron(&self) -> bool {
        self.dragging || self.tray.iter().any(|i| i.overflow && !i.hidden && !i.icon.is_invalid())
    }

    fn layout(&self) -> Layout {
        let rc = gcore::client(self.hwnd);
        let s = |v| sc(self.hwnd, v);
        let (h, wd) = (rc.bottom, rc.right);
        let desk = rect(wd - s(6), 0, wd, h);
        let bell = rect(desk.left - s(32), 0, desk.left, h);
        let clock = rect(bell.left - s(82), 0, bell.left, h);
        let cell = s(24);
        let vol = rect(clock.left - cell, 0, clock.left, h);
        let net = rect(vol.left - cell, 0, vol.left, h);
        let batt = rect(net.left - if self.batt.is_some() { cell } else { 0 }, 0, net.left, h);
        let tray_x = batt.left - cell * self.tray_list(false).len() as i32 - s(4);
        let chev = rect(tray_x - if self.show_chevron() { cell } else { 0 }, 0, tray_x, h);
        let start = rect(0, 0, s(48), h);
        let avail = (chev.left - start.right - s(8)).max(0);
        let n = self.groups.len().max(1) as i32;
        let task_w = s(48).min(avail / n).max(1);
        Layout { start, tasks_x: start.right, task_w, chev, tray_x, cell, batt, net, vol, clock, bell, desk }
    }

    fn hit(&self, x: i32, y: i32) -> Hit {
        let l = self.layout();
        let inr = |r: &RECT| gcore::pt_in(r, x, y);
        if inr(&l.start) {
            return Hit::Start;
        }
        if inr(&l.desk) {
            return Hit::Desk;
        }
        if inr(&l.bell) {
            return Hit::Bell;
        }
        if inr(&l.clock) {
            return Hit::Clock;
        }
        if inr(&l.vol) {
            return Hit::Vol;
        }
        if inr(&l.net) {
            return Hit::Net;
        }
        if inr(&l.batt) {
            return Hit::Batt;
        }
        if inr(&l.chev) {
            return Hit::Chevron;
        }
        if x >= l.tray_x && x < l.batt.left && y >= 0 && y < l.net.bottom {
            let i = ((x - l.tray_x) / l.cell.max(1)) as usize;
            return self.tray_list(false).get(i).map(|&k| Hit::Tray(k)).unwrap_or(Hit::None);
        }
        if x >= l.tasks_x && x < l.chev.left && y >= 0 && y < l.start.bottom {
            let i = ((x - l.tasks_x) / l.task_w.max(1)) as usize;
            if i < self.groups.len() {
                return Hit::Task(i);
            }
        }
        Hit::None
    }

    /// First task of a group (the one whose icon represents it while it runs).
    fn head(&self, g: &Group) -> Option<&Task> {
        g.tasks.first().and_then(|&k| self.tasks.get(k))
    }

    fn group_img(&self, g: &Group) -> Option<&Img> {
        match self.head(g) {
            Some(t) => t.img.as_deref(),
            None => g.pin.and_then(|p| self.pins.get(p)).and_then(|p| p.img.as_deref()),
        }
    }

    fn group_rc(&self, g: &Group) -> Option<Rc<Img>> {
        match self.head(g) {
            Some(t) => t.img.clone(),
            None => g.pin.and_then(|p| self.pins.get(p)).and_then(|p| p.img.clone()),
        }
    }

    fn group_id(&self, g: &Group) -> String {
        match g.pin.and_then(|p| self.pins.get(p)) {
            Some(p) => format!("pin:{}", p.path),
            None => g.key.clone(),
        }
    }

    /// Where button `i` should be and how lit: (x, hover, active, follows the cursor).
    fn vis_target(&self, l: &Layout, i: usize) -> (f32, f32, f32, bool) {
        let moving = self.bdragging && self.bdrag.is_some_and(|(k, _)| k == i);
        let mut x = l.tasks_x + i as i32 * l.task_w;
        if moving {
            // The dragged button follows the cursor inside its zone (pinned / not pinned).
            let (n, np) = (self.groups.len() as i32, self.pins.len() as i32);
            let (lo, hi) = if (i as i32) < np { (0, np - 1) } else { (np, n - 1) };
            x = (self.bdrag_x - l.task_w / 2).clamp(l.tasks_x + lo * l.task_w, l.tasks_x + lo.max(hi) * l.task_w);
        }
        let hover = self.hover == Hit::Task(i) || thumbs::anchor() == Some(i);
        let active = moving || self.groups.get(i).is_some_and(|g| g.tasks.iter().any(|&k| self.tasks.get(k).is_some_and(|t| t.hwnd == self.active)));
        (x as f32, hover as u8 as f32, active as u8 as f32, moving)
    }

    /// What a new instance of the group's application is started from.
    fn launch_path(&self, g: &Group) -> String {
        g.pin.and_then(|p| self.pins.get(p)).map(|p| p.path.clone()).unwrap_or_else(|| g.key.clone())
    }

    fn tip_text(&self, h: Hit) -> String {
        match h {
            Hit::Start => "Start".into(),
            // Running apps show the thumbnail flyout instead; a pinned, idle one shows its name.
            Hit::Task(i) => self.groups.get(i).filter(|g| g.tasks.is_empty()).map(|g| app_name(&self.launch_path(g))).unwrap_or_default(),
            Hit::Batt => self.batt.map(|(p, c)| format!("Battery: {p}%{}", if c { " (charging)" } else { "" })).unwrap_or_default(),
            Hit::Chevron => "Show hidden icons".into(),
            Hit::Tray(i) => self.tray.get(i).map(|t| unsafe { tray::tip_of(t) }).unwrap_or_default(),
            Hit::Net => "Network".into(),
            Hit::Vol => "Volume (scroll to change)".into(),
            Hit::Clock => fmt_date(DATE_LONGDATE),
            Hit::Bell => {
                let n = notify::unread();
                let what = match n {
                    0 => "No new notifications".to_string(),
                    1 => "1 new notification".to_string(),
                    _ => format!("{n} new notifications"),
                };
                if notify::dnd() {
                    format!("{what} (Do not disturb is on)")
                } else {
                    what
                }
            }
            Hit::Desk => "Show desktop".into(),
            Hit::None => String::new(),
        }
    }
}

fn fmt_time() -> String {
    let mut b = [0u16; 64];
    unsafe {
        GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, None, PCWSTR::null(), Some(&mut b));
    }
    gcore::from_w(&b)
}

fn fmt_date(flags: gcore::windows::Win32::Globalization::ENUM_DATE_FORMATS_FLAGS) -> String {
    let mut b = [0u16; 128];
    unsafe {
        GetDateFormatEx(PCWSTR::null(), flags, None, PCWSTR::null(), Some(&mut b), PCWSTR::null());
    }
    gcore::from_w(&b)
}

unsafe fn repaint(s: &Tb) {
    let _ = InvalidateRect(Some(s.hwnd), None, false);
    // Something changed: if a button is not where / how it should be, let it glide there.
    if !s.anim_on.get() && s.started && !vis_settled(s) && anim::enabled() {
        s.anim_on.set(true);
        s.anim_t.set(gcore::windows::Win32::System::SystemInformation::GetTickCount());
        SetTimer(Some(s.hwnd), T_ANIM, 15, None);
    }
}

fn vis_settled(s: &Tb) -> bool {
    let l = s.layout();
    s.ghosts.is_empty() && s.vis.iter().enumerate().all(|(i, v)| {
        let (x, hover, active, _) = s.vis_target(&l, i);
        v.x == x && v.grow == 1.0 && v.hover == hover && v.active == active
    })
}

/// Advance every button towards its target (`snap` = jump there). Returns true when all arrived.
fn step_vis(s: &mut Tb, dt: f32, snap: bool) -> bool {
    let l = s.layout();
    let targets: Vec<(f32, f32, f32, bool)> = (0..s.vis.len()).map(|i| s.vis_target(&l, i)).collect();
    let mut done = true;
    if snap {
        s.ghosts.clear();
    }
    for g in s.ghosts.iter_mut() {
        anim::approach(&mut g.fade, 0.0, dt, 55.0, 0.03);
    }
    s.ghosts.retain(|g| g.fade > 0.0);
    done &= s.ghosts.is_empty();
    for (v, (x, hover, active, follows)) in s.vis.iter_mut().zip(targets) {
        if snap {
            (v.x, v.grow, v.hover, v.active) = (x, 1.0, hover, active);
            continue;
        }
        if follows {
            v.x = x;
        } else {
            done &= anim::approach(&mut v.x, x, dt, 45.0, 0.5);
        }
        done &= anim::approach(&mut v.grow, 1.0, dt, 50.0, 0.02);
        done &= anim::approach(&mut v.hover, hover, dt, 35.0, 0.02);
        done &= anim::approach(&mut v.active, active, dt, 45.0, 0.02);
    }
    done
}

/// Keep `vis` parallel to `groups`: known buttons keep their state (and slide to their new
/// slot), new ones start invisible in place and fade in, and a button that is gone leaves a
/// ghost that outlives it for a moment.
fn sync_vis(s: &mut Tb) {
    let l = s.layout();
    let mut old = std::mem::take(&mut s.vis);
    let grow0 = if s.started { 0.0 } else { 1.0 };
    let ids: Vec<(String, Option<Rc<Img>>, bool)> = s.groups.iter().map(|g| (s.group_id(g), s.group_rc(g), !g.tasks.is_empty())).collect();
    s.vis = ids
        .into_iter()
        .enumerate()
        .map(|(i, (id, img, running))| {
            let mut v = match old.iter().position(|v| v.id == id) {
                Some(k) => old.swap_remove(k),
                None => Vis { id, x: (l.tasks_x + i as i32 * l.task_w) as f32, grow: grow0, hover: 0.0, active: 0.0, img: None, running },
            };
            (v.img, v.running) = (img, running);
            v
        })
        .collect();
    if s.started && anim::enabled() {
        s.ghosts.extend(old.into_iter().filter(|v| v.grow > 0.5).map(|v| Ghost { x: v.x, img: v.img, running: v.running, fade: 1.0 }));
        let n = s.ghosts.len();
        if n > 8 {
            s.ghosts.drain(..n - 8);
        }
    }
}

// ---------- window list ----------

unsafe fn is_task(h: HWND, me: HWND) -> bool {
    if h == me || !IsWindowVisible(h).as_bool() || GetWindowTextLengthW(h) == 0 {
        return false;
    }
    let ex = WINDOW_EX_STYLE(GetWindowLongW(h, GWL_EXSTYLE) as u32);
    let app = ex.contains(WS_EX_APPWINDOW);
    if ex.contains(WS_EX_TOOLWINDOW) || (ex.contains(WS_EX_NOACTIVATE) && !app) {
        return false;
    }
    if let Ok(owner) = GetWindow(h, GW_OWNER) {
        if !owner.is_invalid() && !app {
            return false;
        }
    }
    let mut cloaked = 0u32;
    let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4);
    if cloaked != 0 {
        return false;
    }
    !matches!(
        class_of(h).as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "GopherStart" | "GopherDesktop" | "GopherThumbs" | "GopherTrayOverflow" | "GopherToast" | "GopherCenter" | "GopherTaskView" | "Windows.UI.Core.CoreWindow"
    )
}

/// The AUMID in a `shell:AppsFolder\<AUMID>` path (how packaged apps are named and launched).
fn apps_folder_id(path: &str) -> Option<&str> {
    const PRE: &str = "shell:appsfolder\\";
    let head = path.get(..PRE.len())?;
    if head.eq_ignore_ascii_case(PRE) {
        path.get(PRE.len()..).filter(|id| !id.is_empty())
    } else {
        None
    }
}

/// Executable / shortcut path -> bare app name ("notepad").
fn app_name(key: &str) -> String {
    if let Some(id) = apps_folder_id(key) {
        return unsafe { aumid_name(id) }.unwrap_or_else(|| id.to_string());
    }
    let f = key.rsplit('\\').next().unwrap_or(key);
    let low = f.to_ascii_lowercase();
    match [".exe", ".lnk", ".url"].iter().find(|e| low.ends_with(*e)) {
        Some(e) => f.get(..f.len() - e.len()).unwrap_or(f).to_string(),
        None => f.to_string(),
    }
}

/// Pixel size of the icons on task buttons at the bar's DPI (24 at 100%, 30 at 125%...).
fn icon_px(hwnd: HWND) -> i32 {
    sc(hwnd, 24)
}

/// Pinned apps first, in their saved order (a running app takes over its pinned button);
/// then the other running applications in session order.
fn rebuild_groups(s: &mut Tb) {
    let mut groups: Vec<Group> = s.pins.iter().enumerate().map(|(i, p)| Group { key: p.key.clone(), tasks: Vec::new(), pin: Some(i) }).collect();
    // A window belongs to a pin by its executable or, for packaged apps and shortcuts that
    // carry one, by its AppUserModelID.
    let mut taken = vec![false; s.tasks.len()];
    for (i, t) in s.tasks.iter().enumerate() {
        let hit = groups.iter_mut().find(|g| {
            (!g.key.is_empty() && g.key == t.key) || g.pin.and_then(|p| s.pins.get(p)).is_some_and(|p| !p.aumid.is_empty() && p.aumid.eq_ignore_ascii_case(&t.aumid))
        });
        if let (Some(g), Some(tk)) = (hit, taken.get_mut(i)) {
            g.tasks.push(i);
            *tk = true;
        }
    }
    let free = |k: &String| s.tasks.iter().zip(&taken).filter(|(t, tk)| !**tk && &t.key == k).count();
    let mut order = std::mem::take(&mut s.order);
    order.retain(|k| free(k) > 0);
    for (t, tk) in s.tasks.iter().zip(&taken) {
        if !*tk && !order.contains(&t.key) {
            order.push(t.key.clone());
        }
    }
    for k in &order {
        let tasks = s.tasks.iter().enumerate().zip(&taken).filter(|((_, t), tk)| !**tk && &t.key == k).map(|((i, _), _)| i).collect();
        groups.push(Group { key: k.clone(), tasks, pin: None });
    }
    s.order = order;
    s.groups = groups;
    sync_vis(s);
}

// ---------- pinned apps ----------

const PINS_KEY: &str = "Software\\Gopher\\Taskbar";

unsafe fn make_pin(path: &str, size: i32) -> Pin {
    if let Some(id) = apps_folder_id(path) {
        // A packaged app pinned from its running window.
        let img = Img::from_aumid(id, size).or_else(|| unsafe { Img::from_file(path, size) });
        return Pin { path: path.to_string(), key: String::new(), aumid: id.to_string(), img: img.map(Rc::new) };
    }
    let low = path.to_lowercase();
    let (key, aumid) = if low.ends_with(".lnk") {
        (lnk_info(path).map(|(target, _, _)| target.to_lowercase()).unwrap_or_default(), lnk_aumid(path).unwrap_or_default())
    } else if low.ends_with(".exe") {
        (low, String::new())
    } else {
        (String::new(), String::new())
    };
    Pin { path: path.to_string(), key, aumid, img: Img::from_file(path, size).map(Rc::new) }
}

/// The saved list, or None when nothing was ever saved.
unsafe fn read_pins() -> Option<Vec<String>> {
    use gcore::windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_MULTI_SZ};
    let (k, n) = (w(PINS_KEY), w("Pins"));
    let mut len = 0u32;
    if RegGetValueW(HKEY_CURRENT_USER, pcw(&k), pcw(&n), RRF_RT_REG_MULTI_SZ, None, None, Some(&mut len)).is_err() {
        return None;
    }
    let mut buf = vec![0u16; len as usize / 2 + 2];
    let mut len = (buf.len() * 2) as u32;
    if RegGetValueW(HKEY_CURRENT_USER, pcw(&k), pcw(&n), RRF_RT_REG_MULTI_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)).is_err() {
        return None;
    }
    Some(buf.split(|&c| c == 0).filter(|p| !p.is_empty()).map(String::from_utf16_lossy).collect())
}

unsafe fn save_pins(s: &Tb) {
    use gcore::windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_MULTI_SZ};
    let (k, n) = (w(PINS_KEY), w("Pins"));
    let mut data: Vec<u16> = Vec::new();
    for p in &s.pins {
        data.extend(p.path.encode_utf16());
        data.push(0);
    }
    data.push(0);
    let _ = RegSetKeyValueW(HKEY_CURRENT_USER, pcw(&k), pcw(&n), REG_MULTI_SZ.0, Some(data.as_ptr() as *const _), (data.len() * 2) as u32);
}

/// Load the pinned apps. The very first time, start from the user's Explorer pins so the bar
/// looks familiar (their folder is only read, never changed).
unsafe fn load_pins(s: &mut Tb) {
    let saved = read_pins();
    let first_run = saved.is_none();
    let paths = saved.unwrap_or_else(|| {
        let mut v: Vec<String> = Vec::new();
        if let Ok(base) = std::env::var("APPDATA") {
            let dir = std::path::Path::new(&base).join("Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar");
            if let Ok(rd) = std::fs::read_dir(dir) {
                v = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk"))).map(|p| p.to_string_lossy().into_owned()).collect();
                v.sort_by_key(|p| p.to_lowercase());
            }
        }
        v
    });
    let size = icon_px(s.hwnd);
    s.pins = paths.iter().filter(|p| apps_folder_id(p).is_some() || std::path::Path::new(p.as_str()).exists()).map(|p| unsafe { make_pin(p, size) }).collect();
    if first_run {
        save_pins(s);
    }
}

/// Pin an executable or shortcut to the bar (no-op if that application is already pinned).
pub unsafe fn pin_path(path: &str) {
    let Some(s) = try_st() else { return };
    let pin = make_pin(path, icon_px(s.hwnd));
    if s.pins.iter().any(|p| p.path.eq_ignore_ascii_case(path) || (!pin.key.is_empty() && p.key == pin.key) || (!pin.aumid.is_empty() && p.aumid.eq_ignore_ascii_case(&pin.aumid))) {
        return;
    }
    s.pins.push(pin);
    save_pins(s);
    rebuild_groups(s);
    repaint(s);
}

unsafe fn unpin(s: &mut Tb, i: usize) {
    if i < s.pins.len() {
        s.pins.remove(i);
        save_pins(s);
        rebuild_groups(s);
        repaint(s);
    }
}

/// Start another instance of a button's application.
unsafe fn new_instance(s: &Tb, i: usize) {
    if let Some(path) = s.groups.get(i).map(|g| s.launch_path(g)) {
        if path.contains('\\') {
            open_path(&path); // a pinned folder (shortcut) opens in Files
        }
    }
}

/// Re-render every cached icon (the DPI, and with it the icon size, changed).
unsafe fn rebuild_icons(s: &mut Tb) {
    let size = icon_px(s.hwnd);
    for t in s.tasks.iter_mut() {
        let (img, raw) = Img::for_window(t.hwnd, &t.key, size);
        (t.img, t.raw) = (img.map(Rc::new), raw);
    }
    for p in s.pins.iter_mut() {
        let img = apps_folder_id(&p.path).and_then(|id| unsafe { Img::from_aumid(id, size) });
        p.img = img.or_else(|| unsafe { Img::from_file(&p.path, size) }).map(Rc::new);
    }
}

/// Battery state, None on machines without one.
unsafe fn battery() -> Option<(u8, bool)> {
    use gcore::windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut st = SYSTEM_POWER_STATUS::default();
    if GetSystemPowerStatus(&mut st).is_err() || st.BatteryFlag & 128 != 0 || st.BatteryFlag == 255 || st.BatteryLifePercent > 100 {
        return None;
    }
    Some((st.BatteryLifePercent, st.ACLineStatus == 1))
}

unsafe fn update_battery(s: &mut Tb) {
    let b = battery();
    if b != s.batt {
        s.batt = b;
        repaint(s);
    }
}

unsafe fn new_task(s: &Tb, h: HWND) -> Task {
    let exe = exe_of(h);
    let aumid = aumid_of(h).unwrap_or_default();
    let (img, raw) = Img::for_window(h, &exe, icon_px(s.hwnd));
    // Every packaged app's window belongs to ApplicationFrameHost: the AUMID tells them apart
    // (and is what starts another instance).
    let key = if !aumid.is_empty() && class_of(h) == "ApplicationFrameWindow" { format!("shell:AppsFolder\\{aumid}") } else { exe };
    Task { hwnd: h, raw, img: img.map(Rc::new), key, aumid }
}

/// Add one window to the list if it belongs there. Returns true if it was added.
unsafe fn add_task(s: &mut Tb, h: HWND) -> bool {
    if h.is_invalid() || s.tasks.iter().any(|t| t.hwnd == h) || !is_task(h, s.hwnd) {
        return false;
    }
    let t = new_task(s, h);
    s.tasks.push(t);
    rebuild_groups(s);
    true
}

unsafe fn remove_task(s: &mut Tb, h: HWND) -> bool {
    let n = s.tasks.len();
    s.tasks.retain(|t| t.hwnd != h);
    if n == s.tasks.len() {
        return false;
    }
    rebuild_groups(s);
    thumbs::remove(h);
    taskview::remove(h);
    true
}

/// HSHELL_REDRAW: title or icon of one window changed. Touches only that task.
unsafe fn redraw_task(s: &mut Tb, h: HWND) -> bool {
    let me = s.hwnd;
    let Some(i) = s.tasks.iter().position(|t| t.hwnd == h) else { return add_task(s, h) };
    if !is_task(h, me) {
        return remove_task(s, h);
    }
    // A packaged app's frame can appear before it knows which app it hosts: identify it now.
    if s.tasks.get(i).is_some_and(|t| t.aumid.is_empty()) && class_of(h) == "ApplicationFrameWindow" && aumid_of(h).is_some() {
        let t = new_task(s, h);
        if let Some(slot) = s.tasks.get_mut(i) {
            *slot = t;
        }
        rebuild_groups(s);
        return true;
    }
    let Some(t) = s.tasks.get_mut(i) else { return false };
    // Re-render only when the window now offers a different icon (this also replaces a
    // fallback picture once the window provides its own).
    if icons::window_hicon(h) == t.raw {
        return false;
    }
    let (img, raw) = Img::for_window(h, &t.key, icon_px(me));
    (t.img, t.raw) = (img.map(Rc::new), raw);
    true
}

unsafe extern "system" fn enum_cb(h: HWND, lp: LPARAM) -> gcore::windows::core::BOOL {
    if let Some((list, me)) = (lp.0 as *mut (Vec<HWND>, HWND)).as_mut() {
        if is_task(h, *me) {
            list.push(h);
        }
    }
    true.into()
}

/// Full re-sync of the task list with the real windows (startup, test-mode poll, resume...).
/// Returns true if the list changed.
unsafe fn sync_all(s: &mut Tb) -> bool {
    let mut data: (Vec<HWND>, HWND) = (Vec::with_capacity(32), s.hwnd);
    let _ = EnumWindows(Some(enum_cb), LPARAM(&mut data as *mut _ as isize));
    let found = data.0;
    let before = s.tasks.len();
    let gone: Vec<HWND> = s.tasks.iter().filter(|t| !found.contains(&t.hwnd)).map(|t| t.hwnd).collect();
    s.tasks.retain(|t| found.contains(&t.hwnd));
    let mut changed = before != s.tasks.len();
    for h in found.iter().rev() {
        if !s.tasks.iter().any(|t| t.hwnd == *h) {
            let t = new_task(s, *h);
            s.tasks.push(t);
            changed = true;
        }
    }
    if changed {
        rebuild_groups(s);
        for h in gone {
            thumbs::remove(h);
            taskview::remove(h);
        }
    }
    changed
}

/// Every window that has a button on the bar, front to back (Z order), with the key of its
/// application (what its icon is taken from).
pub unsafe fn task_windows() -> Vec<(HWND, String)> {
    let Some(s) = try_st() else { return Vec::new() };
    let mut data: (Vec<HWND>, HWND) = (Vec::with_capacity(32), s.hwnd);
    let _ = EnumWindows(Some(enum_cb), LPARAM(&mut data as *mut _ as isize));
    data.0.into_iter().map(|h| (h, s.tasks.iter().find(|t| t.hwnd == h).map(|t| t.key.clone()).unwrap_or_else(|| unsafe { exe_of(h) }))).collect()
}

/// Is a fullscreen application (game, video) in front on our monitor?
unsafe fn fullscreen_now(s: &Tb, fg: HWND) -> bool {
    if fg.is_invalid() || fg == s.hwnd || matches!(class_of(fg).as_str(), "Progman" | "WorkerW" | "GopherDesktop" | "GopherStart" | "GopherThumbs" | "GopherTrayOverflow" | "GopherToast" | "GopherCenter" | "GopherTaskView") {
        return false;
    }
    let mon = MonitorFromWindow(s.hwnd, MONITOR_DEFAULTTOPRIMARY);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let mut r = RECT::default();
    if GetMonitorInfoW(mon, &mut mi).as_bool() && GetWindowRect(fg, &mut r).is_ok() {
        let m = mi.rcMonitor;
        return r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom;
    }
    false
}

/// Track the foreground window and step out of the way of fullscreen apps, like the real
/// taskbar does. Runs on activation changes, never on a periodic timer.
unsafe fn check_fullscreen(s: &mut Tb) {
    let fg = GetForegroundWindow();
    if fg != s.active {
        s.active = fg;
        repaint(s);
    }
    let fs = fullscreen_now(s, fg);
    if fs == s.fullscreen {
        return;
    }
    s.fullscreen = fs;
    notify::on_fullscreen(fs); // no popups over a game; the toast listener stops looking
    if fs {
        center::hide();
    }
    let z = if fs { HWND_BOTTOM } else { HWND_TOPMOST };
    let _ = SetWindowPos(s.hwnd, Some(z), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    if fs {
        let _ = KillTimer(Some(s.hwnd), T_FS);
        let _ = KillTimer(Some(s.hwnd), T_HOVER);
        let _ = KillTimer(Some(s.hwnd), T_ANIM);
        s.anim_on.set(false);
        thumbs::hide();
    } else {
        if s.shell_mode && tray::prune(&mut s.tray) {
            // Catch up on what the stopped timer would have done.
            overflow::sync();
            repaint(s);
        }
        if std::mem::take(&mut s.update_due) {
            auto_update(); // came due behind the fullscreen application
        }
    }
    update_timers(s);
}

/// The control center changed settings of ours in the registry: read them again.
/// `what`: 1 = pinned apps, 2 = do not disturb, 3 = tray icons, anything else = everything.
unsafe fn reload_settings(s: &mut Tb, what: usize) {
    if !matches!(what, 2 | 3) {
        // HKCU\Software\Gopher\Taskbar. Running windows keep their buttons; only the pinned
        // part of the bar is rebuilt.
        load_pins(s);
        rebuild_groups(s);
    }
    if !matches!(what, 1 | 2) && tray::reload_pinned(&mut s.tray) {
        overflow::sync(); // HKCU\Software\Gopher\Tray
        update_timers(s);
    }
    if !matches!(what, 1 | 3) {
        notify::reload_dnd(); // HKCU\Software\Gopher\Shell
    }
    repaint(s);
}

/// Start/stop the periodic timers so that none runs when it has nothing to do.
unsafe fn update_timers(s: &mut Tb) {
    let poll = !s.shell_mode && !s.fullscreen;
    if poll != s.poll_on {
        s.poll_on = poll;
        if poll {
            SetTimer(Some(s.hwnd), T_POLL, 3000, None);
        } else {
            let _ = KillTimer(Some(s.hwnd), T_POLL);
        }
    }
    let prune = s.shell_mode && !s.fullscreen && !s.tray.is_empty();
    if prune != s.prune_on {
        s.prune_on = prune;
        if prune {
            SetTimer(Some(s.hwnd), T_PRUNE, 30_000, None);
        } else {
            let _ = KillTimer(Some(s.hwnd), T_PRUNE);
        }
    }
}

/// The set of tray icons (or their bar/panel split) changed.
pub unsafe fn tray_changed(s: &mut Tb) {
    overflow::sync();
    update_timers(s);
    repaint(s);
}

fn tick_clock(s: &mut Tb) {
    let (t, d) = (fmt_time(), fmt_date(DATE_SHORTDATE));
    if t != s.clock_t || d != s.clock_d {
        s.clock_t = t;
        s.clock_d = d;
        unsafe { repaint(s) };
    }
}

/// Arm the clock timer to fire just after the next minute boundary.
unsafe fn arm_clock(s: &Tb) {
    let now = GetLocalTime();
    let ms = (60 - (now.wSecond as u32).min(59)) * 1000 - (now.wMilliseconds as u32).min(999) + 20;
    SetTimer(Some(s.hwnd), T_CLOCK, ms, None);
}

// ---------- actions ----------

pub unsafe fn toggle_desktop() {
    let Some(s) = try_st() else { return };
    s.min_all.retain(|h| IsWindow(Some(*h)).as_bool());
    if s.min_all.is_empty() {
        for t in &s.tasks {
            if !IsIconic(t.hwnd).as_bool() {
                let _ = ShowWindowAsync(t.hwnd, SW_SHOWMINNOACTIVE);
                s.min_all.push(t.hwnd);
            }
        }
    } else {
        for h in s.min_all.drain(..).rev() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
    }
}

/// Bring a task window to the front (restoring it first if minimized).
pub unsafe fn show_window(h: HWND) {
    if IsIconic(h).as_bool() {
        let _ = ShowWindowAsync(h, SW_RESTORE);
    }
    force_foreground(h);
}

unsafe fn activate_window(s: &mut Tb, h: HWND) {
    if s.active == h && !IsIconic(h).as_bool() {
        let _ = PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(SC_MINIMIZE as usize), LPARAM(0));
    } else {
        show_window(h);
    }
}

/// Bring a running application (known by its AppUserModelID) to the front. False if it has no
/// window on the bar.
pub unsafe fn show_app(aumid: &str) -> bool {
    let Some(s) = try_st() else { return false };
    let Some(h) = s.tasks.iter().find(|t| !t.aumid.is_empty() && t.aumid.eq_ignore_ascii_case(aumid)).map(|t| t.hwnd) else { return false };
    show_window(h);
    true
}

/// Where a flyout ("calendar", "volume", "network") anchors: the right edge of its item on
/// the bar and the bar's top edge, in screen coordinates.
pub unsafe fn flyout_anchor(kind: &str) -> (i32, i32) {
    let Some(s) = try_st() else { return (0, 0) };
    let l = s.layout();
    let mut wr = RECT::default();
    let _ = GetWindowRect(s.hwnd, &mut wr);
    let r = match kind {
        "calendar" => l.desk,
        "volume" => l.vol,
        _ => l.net,
    };
    ((wr.left + r.right).min(wr.right), wr.top)
}

/// Right click on the notification button.
unsafe fn bell_menu(s: &mut Tb) {
    let mut wr = RECT::default();
    let _ = GetWindowRect(s.hwnd, &mut wr);
    let dnd = notify::dnd();
    let items = [(1, if dnd { "Turn off Do not disturb" } else { "Turn on Do not disturb" }), (2, "Clear all notifications"), (0, "-"), (3, "Notification settings")];
    match popup(s.hwnd, &items, wr.left + s.layout().bell.left, wr.top, TPM_BOTTOMALIGN) {
        1 => notify::set_dnd(!dnd),
        2 => notify::clear_all(),
        3 => {
            gcore::open("ms-settings:notifications");
        }
        _ => {}
    }
}

/// Screen x of a group's button and the top of the bar, for anchoring menus and flyouts.
unsafe fn group_anchor(s: &Tb, i: usize) -> (i32, i32, i32) {
    let l = s.layout();
    let mut wr = RECT::default();
    let _ = GetWindowRect(s.hwnd, &mut wr);
    (wr.left + l.tasks_x + i as i32 * l.task_w, wr.top, l.task_w)
}

/// Open the thumbnail flyout for a task button (one card per window of the group).
unsafe fn open_thumbs(s: &mut Tb, i: usize) {
    let Some(g) = s.groups.get(i) else { return };
    let cards: Vec<(HWND, String, String)> = g.tasks.iter().filter_map(|&k| s.tasks.get(k)).map(|t| (t.hwnd, t.key.clone(), title_of(t.hwnd))).collect();
    if cards.is_empty() || s.fullscreen {
        return;
    }
    let (x, y, bw) = group_anchor(s, i);
    thumbs::show(i, x + bw / 2, y, cards);
}

/// Left click: not running -> launch; one window -> activate/minimize it; several -> the
/// thumbnail flyout. With Shift: always a new instance.
unsafe fn click_group(s: &mut Tb, i: usize, shift: bool) {
    let _ = KillTimer(Some(s.hwnd), T_HOVER);
    let Some(g) = s.groups.get(i) else { return };
    if shift || g.tasks.is_empty() {
        thumbs::hide();
        new_instance(s, i);
    } else if g.tasks.len() == 1 {
        let Some(h) = s.head(g).map(|t| t.hwnd) else { return };
        thumbs::hide();
        activate_window(s, h);
    } else if thumbs::anchor() != Some(i) {
        open_thumbs(s, i);
    }
}

pub unsafe fn close_window(h: HWND) {
    let _ = PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0));
}

unsafe fn task_menu(s: &mut Tb, i: usize) {
    let Some(g) = s.groups.get(i) else { return };
    let wins: Vec<HWND> = g.tasks.iter().filter_map(|&k| s.tasks.get(k)).map(|t| t.hwnd).collect();
    let (pin, key, launch) = (g.pin, g.key.clone(), s.launch_path(g));
    let (x, y, _) = group_anchor(s, i);
    let zoomed = wins.first().is_some_and(|h| unsafe { IsZoomed(*h).as_bool() });
    let name = app_name(&launch);
    let mut items: Vec<(u32, &str)> = vec![(10, name.as_str())];
    if pin.is_some() {
        items.push((20, "Unpin from taskbar"));
    } else if key.contains('\\') {
        items.push((21, "Pin to taskbar"));
    }
    match wins.len() {
        0 => {}
        1 => items.extend([(0, "-"), (1, if zoomed { "Restore" } else { "Maximize" }), (2, "Minimize"), (0, "-"), (3, "Close window")]),
        _ => items.extend([(0, "-"), (2, "Minimize all"), (0, "-"), (3, "Close all windows")]),
    }
    match popup(s.hwnd, &items, x, y, TPM_BOTTOMALIGN) {
        1 => {
            if let Some(&h) = wins.first() {
                let _ = ShowWindowAsync(h, if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
                force_foreground(h);
            }
        }
        2 => wins.iter().for_each(|w| {
            let _ = ShowWindowAsync(*w, SW_MINIMIZE);
        }),
        3 => wins.iter().for_each(|w| close_window(*w)),
        10 if launch.contains('\\') => {
            open_path(&launch); // new instance
        }
        20 => {
            if let Some(p) = pin {
                unpin(s, p);
            }
        }
        21 => pin_path(&key),
        _ => {}
    }
}

unsafe fn bar_menu(s: &mut Tb) {
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let mut wr = RECT::default();
    let _ = GetWindowRect(s.hwnd, &mut wr);
    let clip_on = clipboard_enabled();
    let mut items = vec![
        (5, "Cascade windows", false),
        (6, "Show windows stacked", false),
        (7, "Show windows side by side", false),
        (2, "Show the desktop", false),
        (0, "-", false),
        (1, "Task Manager", false),
        (0, "-", false),
    ];
    // Only what is installed next to us.
    if has_sibling("gclip.exe") {
        items.push((9, "Clipboard history", clip_on));
    }
    if has_sibling("gupdate.exe") {
        items.push((10, "Check for updates", false));
    }
    items.extend([(8, "Adjust date/time", false), (3, "Taskbar settings", false), (4, "Exit Gopher shell", false)]);
    match popup_checked(s.hwnd, &items, p.x, wr.top, TPM_BOTTOMALIGN) {
        1 => task_manager(),
        2 => toggle_desktop(),
        3 => open_settings("gopher", "ms-settings:taskbar"),
        9 => set_clipboard(!clip_on),
        10 => check_updates(),
        4 => crate::exit_shell(true),
        5 => {
            CascadeWindows(None, CASCADE_WINDOWS_HOW(0), None, None);
        }
        6 => {
            TileWindows(None, MDITILE_HORIZONTAL, None, None);
        }
        7 => {
            TileWindows(None, MDITILE_VERTICAL, None, None);
        }
        8 => {
            gcore::open("ms-settings:dateandtime");
        }
        _ => {}
    }
}

/// Win+1..9: the Nth button of the bar. Not running -> launch it; one window -> bring it to
/// the front (or minimize it when it already is); several -> the next one of them.
unsafe fn num_key(s: &mut Tb, i: usize) {
    let Some(g) = s.groups.get(i) else { return };
    let wins: Vec<HWND> = g.tasks.iter().filter_map(|&k| s.tasks.get(k)).map(|t| t.hwnd).collect();
    let _ = KillTimer(Some(s.hwnd), T_HOVER);
    thumbs::hide();
    startmenu::hide();
    let fg = GetForegroundWindow();
    match (wins.first().copied(), wins.len()) {
        (None, _) => new_instance(s, i),
        (Some(h), 1) => {
            if fg == h && !IsIconic(h).as_bool() {
                let _ = PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(SC_MINIMIZE as usize), LPARAM(0));
            } else {
                show_window(h);
            }
        }
        (Some(first), n) => {
            let next = wins.iter().position(|h| *h == fg).and_then(|p| wins.get((p + 1) % n)).copied().unwrap_or(first);
            show_window(next);
        }
    }
}

/// Window the Win+arrow keys act on.
unsafe fn snap_target(s: &Tb) -> Option<HWND> {
    let fg = GetForegroundWindow();
    s.tasks.iter().find(|t| t.hwnd == fg).map(|t| t.hwnd)
}

unsafe fn snap_half(h: HWND, left: bool) {
    let mut wa = RECT::default();
    let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut wa as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    let _ = ShowWindow(h, SW_RESTORE);
    // Compensate for the invisible resize borders so the visible frame touches the edges.
    let (mut wr, mut fr) = (RECT::default(), RECT::default());
    let _ = GetWindowRect(h, &mut wr);
    let ok = DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut fr as *mut _ as *mut _, 16).is_ok();
    let (bl, br, bb) = if ok { (fr.left - wr.left, wr.right - fr.right, wr.bottom - fr.bottom) } else { (0, 0, 0) };
    let mid = (wa.left + wa.right) / 2;
    let (x0, x1) = if left { (wa.left, mid) } else { (mid, wa.right) };
    let _ = SetWindowPos(h, None, x0 - bl, wa.top, x1 - x0 + bl + br, wa.bottom - wa.top + bb, SWP_NOZORDER | SWP_NOACTIVATE);
}

unsafe fn on_hotkey(s: &mut Tb, id: i32) {
    match id {
        HK_FILES => open_files(&std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into())),
        HK_RUN => run_dialog(),
        HK_DESK | HK_MIN => toggle_desktop(),
        HK_SETTINGS => open_settings("", "ms-settings:"),
        HK_CENTER => center::toggle(),
        HK_TASKVIEW => taskview::toggle(false),
        HK_SEARCH => {
            // Start with the keyboard in it: typing searches the apps.
            thumbs::hide();
            if !startmenu::is_open() {
                startmenu::toggle();
            }
        }
        HK_PROJECT => {
            gcore::open("displayswitch.exe");
        }
        HK_ABOUT => {
            gcore::open("ms-settings:about");
        }
        n if (HK_NUM + 1..=HK_NUM + 9).contains(&n) => num_key(s, (n - HK_NUM - 1) as usize),
        HK_ESC => {
            let _ = PostMessageW(Some(s.hwnd), WM_ESCKEY, WPARAM(0), LPARAM(0));
        }
        HK_WINX => {
            let mut wr = RECT::default();
            let _ = GetWindowRect(s.hwnd, &mut wr);
            winx_menu(s.hwnd, wr.left, wr.top);
        }
        HK_SNAP_FULL => {
            run_sibling("gsnap.exe", "full");
        }
        HK_SNAP_REGION => {
            run_sibling("gsnap.exe", "region");
        }
        HK_SNAP_WINDOW => {
            run_sibling("gsnap.exe", "window");
        }
        HK_UP => {
            if let Some(h) = snap_target(s) {
                let _ = ShowWindowAsync(h, SW_MAXIMIZE);
            }
        }
        HK_DOWN => {
            if let Some(h) = snap_target(s) {
                let _ = ShowWindowAsync(h, if IsZoomed(h).as_bool() { SW_RESTORE } else { SW_MINIMIZE });
            }
        }
        HK_LEFT | HK_RIGHT => {
            if let Some(h) = snap_target(s) {
                snap_half(h, id == HK_LEFT);
            }
        }
        _ => {}
    }
}

/// HSHELL_APPCOMMAND: a multimedia key nobody else handled. With no explorer it is our job.
unsafe fn on_appcommand(lp: LPARAM) {
    // GET_APPCOMMAND_LPARAM: HIWORD(lParam) without the device bits.
    match ((lp.0 as usize >> 16) & 0x0fff) as u32 {
        8 => volume(Vol::Mute),  // APPCOMMAND_VOLUME_MUTE
        9 => volume(Vol::Down),  // APPCOMMAND_VOLUME_DOWN
        10 => volume(Vol::Up),   // APPCOMMAND_VOLUME_UP
        16 => media_player(),    // APPCOMMAND_LAUNCH_MEDIA_SELECT
        17 => open_files(&std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into())), // APPCOMMAND_LAUNCH_APP1
        18 => calculator(), // APPCOMMAND_LAUNCH_APP2
        _ => {}
    }
}

unsafe fn on_shellhook(s: &mut Tb, code: u32, lp: LPARAM) {
    let h = HWND(lp.0 as *mut _);
    let changed = match code {
        HSHELL_WINDOWCREATED => add_task(s, h),
        HSHELL_WINDOWDESTROYED => remove_task(s, h),
        HSHELL_REDRAW => redraw_task(s, h),
        HSHELL_WINDOWACTIVATED | HSHELL_FULLSCREEN_ENTER | HSHELL_FULLSCREEN_EXIT | HSHELL_MONITORCHANGED => {
            // Cheap self-healing: forget windows that died without a DESTROYED notification.
            let n = s.tasks.len();
            let gone: Vec<HWND> = s.tasks.iter().filter(|t| !IsWindow(Some(t.hwnd)).as_bool()).map(|t| t.hwnd).collect();
            s.tasks.retain(|t| !gone.contains(&t.hwnd));
            let mut ch = n != s.tasks.len();
            if ch {
                rebuild_groups(s);
                for g in gone {
                    thumbs::remove(g);
                    taskview::remove(g);
                }
            }
            if code == HSHELL_WINDOWACTIVATED {
                ch |= add_task(s, h);
            }
            check_fullscreen(s);
            if !s.fullscreen {
                // A game often goes fullscreen a moment after it was activated: look once more.
                SetTimer(Some(s.hwnd), T_FS, 1500, None);
            }
            ch
        }
        HSHELL_APPCOMMAND => {
            // In test mode explorer handles these; doing it too would step the volume twice.
            if s.shell_mode {
                on_appcommand(lp);
            }
            false
        }
        HSHELL_WINDOWREPLACED | HSHELL_WINDOWREPLACING => sync_all(s),
        _ => false,
    };
    if changed {
        repaint(s);
    }
}

// ---------- painting ----------

unsafe fn paint(s: &mut Tb) {
    let p = Paint::begin(s.hwnd);
    let dc = p.dc;
    let l = s.layout();
    let hw = s.hwnd;
    let sx = |v| sc(hw, v);
    let h = p.rc.bottom;
    fill(dc, &p.rc, BG);
    let accent = gcore::accent();
    let accent_hi = gcore::blend(accent, FG, 110);

    // Start button: the four-pane Windows logo.
    let start_open = startmenu::is_open();
    if s.hover == Hit::Start || start_open {
        fill(dc, &l.start, BG_HOVER);
    }
    let pane = sx(7);
    let gap = sx(1).max(1);
    let (cx, cy) = ((l.start.left + l.start.right) / 2, h / 2);
    let logo = if s.hover == Hit::Start || start_open { accent_hi } else { FG };
    for (dx, dy) in [(-1, -1), (0, -1), (-1, 0), (0, 0)] {
        let x = cx + dx * (pane + gap) + if dx == 0 { gap } else { 0 };
        let y = cy + dy * (pane + gap) + if dy == 0 { gap } else { 0 };
        fill(dc, &rect(x, y, x + pane, y + pane), logo);
    }

    // Task buttons. Icons are pre-rendered at exactly `isz` pixels and blended 1:1.
    // While the animation timer is not running every button is exactly at its target.
    if !s.anim_on.get() {
        step_vis(s, 0.0, true);
    }
    let isz = icon_px(hw).min(l.task_w - sx(4)).max(8);
    let saved = SaveDC(dc);
    IntersectClipRect(dc, l.tasks_x, 0, l.chev.left, h);
    // Ghosts of closed applications, under the live buttons.
    for g in &s.ghosts {
        let k = g.fade.clamp(0.0, 1.0);
        let x = g.x.round() as i32;
        let sz = ((isz as f32) * (0.5 + 0.5 * k)).round() as i32;
        if let Some(img) = &g.img {
            img.draw_alpha(dc, x + (l.task_w - sz) / 2, (h - sz) / 2 - sx(1), sz, (k * 255.0) as u8);
        }
        if g.running {
            // Its underline collapses towards the centre.
            let half = ((l.task_w / 2 - sx(6)) as f32 * k) as i32;
            let c = x + l.task_w / 2;
            fill(dc, &rect(c - half, h - sx(2), c + half, h), gcore::blend(BG, accent_hi, (k * 255.0) as u32));
        }
    }
    let dragged = if s.bdragging { s.bdrag.map(|(k, _)| k) } else { None };
    let pressed = if s.bdragging { None } else { s.bdrag.map(|(k, _)| k) };
    // The dragged button is painted last, on top of the ones it passes over.
    let order = (0..s.groups.len()).filter(|i| Some(*i) != dragged).chain(dragged);
    for i in order {
        let (Some(g), Some(v)) = (s.groups.get(i), s.vis.get(i)) else { continue };
        let x = v.x.round() as i32;
        let many = g.tasks.len() > 1;
        let lit = v.hover.max(v.active);
        let t = |f: f32| (f.clamp(0.0, 1.0) * 255.0) as u32;
        // Hover and active backgrounds cross-fade instead of snapping.
        if lit > 0.0 {
            let mut edge = gcore::blend(gcore::blend(BG, gcore::rgb(44, 44, 44), t(v.hover)), gcore::rgb(52, 52, 52), t(v.active));
            let mut body = gcore::blend(gcore::blend(BG, BG_HOVER, t(v.hover)), BG_ACTIVE, t(v.active));
            if pressed == Some(i) {
                (edge, body) = (gcore::blend(edge, gcore::rgb(0, 0, 0), 60), gcore::blend(body, gcore::rgb(0, 0, 0), 60));
            }
            // Grouped apps get the Win10 "stack" edge on the right.
            fill(dc, &rect(x, 0, x + l.task_w, h), edge);
            fill(dc, &rect(x, 0, x + l.task_w - if many { sx(3) } else { 0 }, h), body);
        }
        // Pressed: the icon sinks one pixel.
        let sink = if pressed == Some(i) { 1 } else { 0 };
        let (ix, iy) = (x + (l.task_w - isz) / 2 + sink, (h - isz) / 2 - sx(1) + sink);
        match s.group_img(g) {
            Some(img) => img.draw_alpha(dc, ix, iy, isz, t(v.grow) as u8),
            None => icons::draw_or_icon(dc, None, s.head(g).map(|t| t.raw).unwrap_or_default(), ix, iy, isz),
        }
        if g.tasks.is_empty() {
            continue; // pinned, not running: no underline
        }
        // The underline grows from the centre to the full width as the button lights up.
        let inset = (sx(6) as f32 * (1.0 - lit)).round() as i32;
        let right = x + l.task_w - inset;
        if many {
            fill(dc, &rect(x + inset, h - sx(2), right - sx(4), h), accent_hi);
            fill(dc, &rect(right - sx(3), h - sx(2), right, h), gcore::blend(accent_hi, BG, 120));
        } else {
            fill(dc, &rect(x + inset, h - sx(2), right, h), accent_hi);
        }
    }
    let _ = RestoreDC(dc, saved);

    // "Show hidden icons" arrow.
    let old = SelectObject(dc, s.f_small.into());
    if l.chev.right > l.chev.left {
        if s.hover == Hit::Chevron || overflow::is_open() || s.dragging {
            fill(dc, &l.chev, BG_HOVER);
        }
        text(dc, "\u{E70E}", &l.chev, FG, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }

    // Tray icons.
    let tsz = sx(16);
    for (n, &k) in s.tray_list(false).iter().enumerate() {
        let x = l.tray_x + n as i32 * l.cell;
        if s.hover == Hit::Tray(k) {
            fill(dc, &rect(x, 0, x + l.cell, h), BG_HOVER);
        }
        if let Some(ic) = s.tray.get_mut(k) {
            tray::draw(ic, dc, x + (l.cell - tsz) / 2, (h - tsz) / 2, tsz);
        }
    }

    // Network + volume glyphs (Segoe MDL2 Assets), battery when there is one.
    SelectObject(dc, s.f_glyph.into());
    if let Some((pct, charging)) = s.batt {
        if s.hover == Hit::Batt {
            fill(dc, &l.batt, BG_HOVER);
        }
        // Battery0..9 = E850.., BatteryCharging0..9 = E85A.., full = E83F / E83E.
        let step = (pct as u32 + 5) / 10;
        let cp = match (step >= 10, charging) {
            (true, false) => 0xE83F,
            (true, true) => 0xE83E,
            (false, false) => 0xE850 + step,
            (false, true) => 0xE85A + step,
        };
        let g = char::from_u32(cp).unwrap_or('\u{E850}').to_string();
        text(dc, &g, &l.batt, FG, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
    for (r, hit, glyph) in [(&l.net, Hit::Net, "\u{E774}"), (&l.vol, Hit::Vol, "\u{E767}")] {
        if s.hover == hit {
            fill(dc, r, BG_HOVER);
        }
        text(dc, glyph, r, FG, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }

    // Clock: time over date.
    SelectObject(dc, s.f_text.into());
    if s.hover == Hit::Clock {
        fill(dc, &l.clock, BG_HOVER);
    }
    let mid = h / 2;
    text(dc, &s.clock_t, &rect(l.clock.left, 0, l.clock.right, mid + sx(1)), FG, DT_CENTER | DT_BOTTOM | DT_SINGLELINE);
    text(dc, &s.clock_d, &rect(l.clock.left, mid, l.clock.right, h), FG, DT_CENTER | DT_TOP | DT_SINGLELINE);

    // Notification center button: a count badge while there is something new.
    SelectObject(dc, s.f_glyph.into());
    if s.hover == Hit::Bell || center::is_open() {
        fill(dc, &l.bell, BG_HOVER);
    }
    let unread = notify::unread();
    let glyph = if unread > 0 { "\u{E7E7}" } else { "\u{E91C}" };
    text(dc, glyph, &l.bell, if notify::dnd() && unread == 0 { FG_DIM } else { FG }, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    if unread > 0 {
        let d = sx(13);
        let b = rect(l.bell.right - d - sx(2), h / 2, l.bell.right - sx(2), h / 2 + d);
        SelectObject(dc, GetStockObject(DC_BRUSH));
        let pen = SelectObject(dc, GetStockObject(NULL_PEN));
        SetDCBrushColor(dc, accent);
        let _ = Ellipse(dc, b.left, b.top, b.right + 1, b.bottom + 1);
        SelectObject(dc, pen);
        SelectObject(dc, s.f_badge.into());
        let n = if unread > 9 { "9+".to_string() } else { unread.to_string() };
        text(dc, &n, &b, FG, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
    SelectObject(dc, old);

    // Show-desktop sliver.
    fill(dc, &rect(l.desk.left, 0, l.desk.left + 1, h), gcore::rgb(110, 110, 110));
    if s.hover == Hit::Desk {
        fill(dc, &rect(l.desk.left + 1, 0, l.desk.right, h), BG_HOVER);
    }
}

// ---------- flyout / overflow glue ----------

/// Start or cancel the "mouse left the flyout" countdown (called by the flyout window too).
pub unsafe fn leave_timer(on: bool) {
    let Some(s) = try_st() else { return };
    if on {
        SetTimer(Some(s.hwnd), T_LEAVE, 300, None);
    } else {
        let _ = KillTimer(Some(s.hwnd), T_LEAVE);
    }
}

/// Repaint the bar (button highlight follows the flyout / panel state).
pub unsafe fn refresh_bar() {
    if let Some(s) = try_st() {
        repaint(s);
    }
}

/// Screen rectangle of the "show hidden icons" arrow (empty when it is not shown).
pub unsafe fn chevron_rect() -> RECT {
    let Some(s) = try_st() else { return RECT::default() };
    let mut r = s.layout().chev;
    let mut wr = RECT::default();
    let _ = GetWindowRect(s.hwnd, &mut wr);
    r.left += wr.left;
    r.right += wr.left;
    r.top += wr.top;
    r.bottom += wr.top;
    r
}

/// An icon was dragged out of the overflow panel and dropped at screen point `p`:
/// dropped on the bar (not on the arrow) it becomes a pinned, always visible icon.
pub unsafe fn drop_from_panel(i: usize, p: POINT) {
    let Some(s) = try_st() else { return };
    let mut wr = RECT::default();
    let _ = GetWindowRect(s.hwnd, &mut wr);
    let chev = chevron_rect();
    if s.shell_mode && gcore::pt_in(&wr, p.x, p.y) && !gcore::pt_in(&chev, p.x, p.y) {
        if let Some(ic) = s.tray.get_mut(i) {
            tray::set_pinned(ic, true);
            tray_changed(s);
        }
    }
}

// ---------- window proc ----------

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(s) = try_st() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    if msg == s.shellhook && msg != 0 {
        on_shellhook(s, wp.0 as u32 & 0x7fff, lp);
        return LRESULT(0);
    }
    if msg == s.centermsg && msg != 0 {
        center::toggle();
        return LRESULT(0);
    }
    if msg == s.exitmsg && msg != 0 {
        crate::quit(true);
        return LRESULT(0);
    }
    if msg == s.restartmsg && msg != 0 {
        crate::quit(false); // an updated gshell takes over: explorer must not start
        return LRESULT(0);
    }
    if msg == s.taskviewmsg && msg != 0 {
        taskview::toggle(wp.0 == 1);
        return LRESULT(0);
    }
    if msg == s.settingsmsg && msg != 0 {
        reload_settings(s, wp.0);
        return LRESULT(0);
    }
    let (x, y) = (gcore::lo(lp.0), gcore::hi(lp.0));
    match msg {
        WM_PAINT => {
            paint(s);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER => {
            match wp.0 {
                T_CLOCK => {
                    tick_clock(s);
                    arm_clock(s);
                    update_battery(s);
                    trim_if_wanted();
                }
                T_POLL => {
                    let mut changed = sync_all(s);
                    if tray::mirror_explorer(&mut s.tray) {
                        overflow::sync();
                        changed = true;
                    }
                    if changed {
                        repaint(s);
                    }
                    check_fullscreen(s);
                }
                T_PRUNE => {
                    if tray::prune(&mut s.tray) {
                        tray_changed(s);
                    }
                }
                T_FS => {
                    let _ = KillTimer(Some(hwnd), T_FS);
                    check_fullscreen(s);
                }
                T_ANIM => {
                    let now = gcore::windows::Win32::System::SystemInformation::GetTickCount();
                    let dt = now.wrapping_sub(s.anim_t.replace(now)).min(100) as f32;
                    if step_vis(s, dt, false) || !anim::enabled() {
                        // Arrived: nothing ticks at rest.
                        let _ = KillTimer(Some(hwnd), T_ANIM);
                        s.anim_on.set(false);
                    }
                    // Only the strip of task buttons changes.
                    let l = s.layout();
                    let strip = rect(l.tasks_x, 0, l.chev.left, l.start.bottom);
                    let _ = InvalidateRect(Some(hwnd), Some(&strip), false);
                }
                T_HOVER => {
                    let _ = KillTimer(Some(hwnd), T_HOVER);
                    if let Hit::Task(i) = s.hover {
                        if !startmenu::is_open() && !s.dragging {
                            open_thumbs(s, i);
                        }
                    }
                }
                T_RUNFRONT => {
                    s.run_tries = s.run_tries.saturating_sub(1);
                    if run_dialog_front() || s.run_tries == 0 {
                        let _ = KillTimer(Some(hwnd), T_RUNFRONT);
                    }
                }
                T_UPDATE => {
                    // One shot. gupdate limits itself to one check a day and exits.
                    let _ = KillTimer(Some(hwnd), T_UPDATE);
                    if s.fullscreen {
                        s.update_due = true; // never over a game: when it leaves the foreground
                    } else {
                        auto_update();
                    }
                }
                T_LEAVE => {
                    let _ = KillTimer(Some(hwnd), T_LEAVE);
                    let mut p = POINT::default();
                    let _ = GetCursorPos(&mut p);
                    let on_button = matches!(s.hover, Hit::Task(i) if thumbs::anchor() == Some(i));
                    if !on_button && !thumbs::contains(p) {
                        thumbs::hide();
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !s.tracking {
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut tme);
                s.tracking = true;
            }
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            if let Some((gi, from_x)) = s.bdrag {
                // A pressed task button that moves past the drag threshold is being reordered.
                if !s.bdragging && (x - from_x).abs() > GetSystemMetrics(SM_CXDRAG).max(4) {
                    s.bdragging = true;
                    let _ = KillTimer(Some(hwnd), T_HOVER);
                    thumbs::hide();
                    repaint(s);
                }
                if s.bdragging {
                    // The button follows the cursor; its neighbours slide out of the way as it
                    // crosses their slots. It stays inside its own zone (pinned apps first).
                    s.bdrag_x = x;
                    repaint(s);
                    let (n, np) = (s.groups.len(), s.pins.len());
                    if gi < n {
                        let l = s.layout();
                        let (lo, hi) = if gi < np { (0, np - 1) } else { (np, n - 1) };
                        let slot = (((x - l.tasks_x) / l.task_w.max(1)).max(0) as usize).clamp(lo, hi);
                        if slot != gi {
                            if gi < np {
                                let pin = s.pins.remove(gi);
                                s.pins.insert(slot.min(s.pins.len()), pin);
                            } else if gi - np < s.order.len() {
                                let k = s.order.remove(gi - np);
                                s.order.insert((slot - np).min(s.order.len()), k);
                            }
                            rebuild_groups(s);
                            s.bdrag = Some((slot, from_x));
                            repaint(s);
                        }
                    }
                    return LRESULT(0);
                }
            }
            if let Some((_, from)) = s.drag {
                // A pressed tray icon that moves far enough is being dragged (to the arrow = hide).
                if !s.dragging && ((p.x - from.x).abs() > sc(hwnd, 6) || (p.y - from.y).abs() > sc(hwnd, 6)) {
                    s.dragging = true;
                    SetCursor(LoadCursorW(None, IDC_SIZEALL).ok());
                    repaint(s);
                }
            }
            let hit = s.hit(x, y);
            if hit != s.hover {
                s.hover = hit;
                SendMessageW(s.tip, TTM_POP, Some(WPARAM(0)), Some(LPARAM(0)));
                repaint(s);
                let _ = KillTimer(Some(hwnd), T_HOVER);
                match hit {
                    Hit::Task(i) if !s.dragging => {
                        if thumbs::is_open() {
                            // Sliding along the buttons switches the flyout at once, like Win10.
                            let _ = KillTimer(Some(hwnd), T_LEAVE);
                            if thumbs::anchor() != Some(i) {
                                open_thumbs(s, i);
                            }
                        } else if !startmenu::is_open() {
                            SetTimer(Some(hwnd), T_HOVER, 400, None);
                        }
                    }
                    _ => {
                        if thumbs::is_open() {
                            SetTimer(Some(hwnd), T_LEAVE, 300, None);
                        }
                    }
                }
            }
            if let (Hit::Tray(i), false) = (hit, s.dragging) {
                if let Some(ic) = s.tray.get(i) {
                    tray::forward(ic, WM_MOUSEMOVE, p.x, p.y);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            s.tracking = false;
            let _ = KillTimer(Some(hwnd), T_HOVER);
            if thumbs::is_open() {
                SetTimer(Some(hwnd), T_LEAVE, 300, None);
            }
            if s.hover != Hit::None {
                s.hover = Hit::None;
                repaint(s);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            // Whatever ended the capture (button up, Esc, another window): no drag survives it.
            s.drag = None;
            if s.dragging {
                s.dragging = false;
                repaint(s);
            }
            if s.bdrag.take().is_some() && s.bdragging {
                s.bdragging = false;
                save_pins(s);
                repaint(s);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP => {
            let hit = s.hit(x, y);
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            if hit != Hit::Start && matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN) {
                startmenu::hide();
            }
            if msg == WM_RBUTTONDOWN || !matches!(hit, Hit::Task(_)) {
                let _ = KillTimer(Some(hwnd), T_HOVER);
                thumbs::hide();
            }
            if msg == WM_LBUTTONUP {
                if let Some((gi, _)) = s.bdrag.take() {
                    // End of a press on a task button: a finished move, or a plain click.
                    let was_drag = s.bdragging;
                    s.bdragging = false;
                    let _ = ReleaseCapture();
                    repaint(s); // released: back from the pressed look / settle into the slot
                    if was_drag {
                        if gi < s.pins.len() {
                            save_pins(s); // the order of pinned apps persists
                        }
                        return LRESULT(0);
                    }
                }
                if let Some((i, _)) = s.drag.take() {
                    // End of a press on a tray icon: a drop if it was dragged, else a click.
                    let over_arrow = gcore::pt_in(&s.layout().chev, x, y) || overflow::contains(p);
                    let was_drag = s.dragging;
                    s.dragging = false;
                    let _ = ReleaseCapture();
                    if was_drag {
                        if over_arrow {
                            if let Some(ic) = s.tray.get_mut(i) {
                                tray::set_pinned(ic, false);
                            }
                        }
                        tray_changed(s);
                        return LRESULT(0);
                    }
                }
            }
            match (hit, msg) {
                (Hit::Tray(i), _) => {
                    if msg == WM_LBUTTONDOWN && s.shell_mode {
                        s.drag = Some((i, p));
                        SetCapture(hwnd);
                    }
                    if let Some(ic) = s.tray.get(i) {
                        tray::forward(ic, msg, p.x, p.y);
                    }
                }
                (Hit::Chevron, WM_LBUTTONUP) => overflow::toggle(),
                (Hit::Start, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK) => startmenu::toggle(),
                (Hit::Start, WM_RBUTTONUP) => {
                    let mut wr = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut wr);
                    winx_menu(hwnd, wr.left, wr.top);
                }
                (Hit::Task(i), WM_LBUTTONDOWN) => {
                    s.bdrag = Some((i, x));
                    s.bdrag_x = x;
                    SetCapture(hwnd);
                    repaint(s); // pressed look
                }
                (Hit::Task(i), WM_LBUTTONUP) => click_group(s, i, wp.0 & 0x4 != 0), // MK_SHIFT
                (Hit::Task(i), WM_RBUTTONUP) => task_menu(s, i),
                (Hit::Task(i), WM_MBUTTONUP) => new_instance(s, i), // middle click: new instance
                (Hit::Batt, WM_LBUTTONUP | WM_RBUTTONUP) => {
                    gcore::open("ms-settings:batterysaver");
                }
                (Hit::Desk, WM_LBUTTONUP) => toggle_desktop(),
                (Hit::Bell, WM_LBUTTONUP) => center::toggle(),
                (Hit::Bell, WM_RBUTTONUP) => bell_menu(s),
                (Hit::Clock | Hit::Vol | Hit::Net, WM_LBUTTONUP) => {
                    // Flyouts anchor to the right edge of the clicked item, on top of the bar.
                    let kind = match hit {
                        Hit::Clock => "calendar",
                        Hit::Vol => "volume",
                        _ => "network",
                    };
                    let (ax, ay) = flyout_anchor(kind);
                    if !flyout(kind, ax, ay) {
                        match hit {
                            Hit::Clock => gcore::shell_exec("open", "control.exe", "timedate.cpl", ""),
                            Hit::Vol => gcore::shell_exec("open", "sndvol.exe", &format!("-f {}", (p.x as u16 as u32) | ((p.y as u16 as u32) << 16)), ""),
                            _ => gcore::open("ms-settings:network"),
                        };
                    }
                }
                (Hit::Vol, WM_RBUTTONUP) => {
                    gcore::open("ms-settings:sound");
                }
                (Hit::Net, WM_RBUTTONUP) => {
                    gcore::open("ms-settings:network");
                }
                (Hit::None | Hit::Clock | Hit::Desk | Hit::Chevron, WM_RBUTTONUP) => bar_menu(s),
                _ => {}
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            // Wheel over the volume glyph changes the master volume.
            let mut p = POINT { x, y };
            let _ = ScreenToClient(hwnd, &mut p);
            if s.hit(p.x, p.y) == Hit::Vol {
                let up = ((wp.0 >> 16) as i16) > 0;
                volume(if up { Vol::Up } else { Vol::Down });
            }
            LRESULT(0)
        }
        WM_NOTIFY => {
            if let Some(hdr) = (lp.0 as *const NMHDR).as_ref() {
                if hdr.code == TTN_GETDISPINFOW {
                    let di = &mut *(lp.0 as *mut NMTTDISPINFOW);
                    s.tipbuf = w(&s.tip_text(s.hover));
                    di.lpszText = gcore::windows::core::PWSTR(s.tipbuf.as_mut_ptr());
                }
            }
            LRESULT(0)
        }
        WM_TOASTS => {
            notify::on_toasts(lp, s.shell_mode);
            LRESULT(0)
        }
        WM_COPYDATA => {
            if let Some(cds) = (lp.0 as *const gcore::windows::Win32::System::DataExchange::COPYDATASTRUCT).as_ref() {
                if cds.dwData == NOTIFY_TEST {
                    // `gshell --notify-test`: "title\0text\0" in UTF-16.
                    if !cds.lpData.is_null() && (2..=8192).contains(&cds.cbData) && cds.lpData as usize % 2 == 0 {
                        let wide = std::slice::from_raw_parts(cds.lpData as *const u16, cds.cbData as usize / 2);
                        let mut parts = wide.split(|c| *c == 0).map(String::from_utf16_lossy);
                        let (title, body) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
                        notify::test(&title, &body);
                    }
                    return LRESULT(1);
                }
                if cds.dwData == SHELL_INFO {
                    // `gshell --shell-info <file>`: the path in UTF-16.
                    if !cds.lpData.is_null() && (4..=2048).contains(&cds.cbData) && cds.lpData as usize % 2 == 0 {
                        let wide = std::slice::from_raw_parts(cds.lpData as *const u16, cds.cbData as usize / 2);
                        crate::write_shell_info(&gcore::from_w(wide));
                    }
                    return LRESULT(1);
                }
            }
            let (r, changed) = tray::on_copydata(&mut s.tray, lp);
            if changed {
                tray_changed(s);
            }
            LRESULT(r)
        }
        WM_HOTKEY => {
            on_hotkey(s, wp.0 as i32);
            LRESULT(0)
        }
        WM_STARTKEY => {
            thumbs::hide();
            startmenu::toggle();
            LRESULT(0)
        }
        WM_TASKMGR => {
            task_manager();
            LRESULT(0)
        }
        WM_RUNFRONT => {
            // Usually the dialog exists by the time this is dispatched (from its own message
            // loop); if not, look again a few times.
            if !run_dialog_front() {
                s.run_tries = 20;
                SetTimer(Some(hwnd), T_RUNFRONT, 50, None);
            }
            LRESULT(0)
        }
        WM_EXPLORER_GONE => {
            if !s.shell_mode {
                crate::explorer_gone();
            }
            LRESULT(0)
        }
        WM_ESCKEY => {
            thumbs::hide();
            if s.bdrag.is_some() || s.drag.is_some() {
                let _ = ReleaseCapture(); // WM_CAPTURECHANGED clears the drag state
            }
            LRESULT(0)
        }
        WM_SYSCOMMAND if (wp.0 & 0xfff0) == SC_TASKLIST as usize => {
            // Ctrl+Esc: the system posts this to the taskman window.
            thumbs::hide();
            startmenu::toggle();
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            if msg == WM_DPICHANGED {
                rebuild_icons(s);
            }
            place(s);
            desktop::on_display_change();
            thumbs::hide();
            overflow::hide();
            center::hide();
            taskview::hide();
            notify::hide_all();
            // A game switching resolution is resized a moment later: never decide "not
            // fullscreen any more" right now (that would raise the bar over the game).
            if !s.fullscreen {
                check_fullscreen(s);
            }
            SetTimer(Some(hwnd), T_FS, 1500, None);
            LRESULT(0)
        }
        WM_TIMECHANGE => {
            tick_clock(s);
            arm_clock(s);
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            tick_clock(s); // the time/date format may have changed
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_POWERBROADCAST => {
            update_battery(s); // AC/battery changes arrive here (PBT_APMPOWERSTATUSCHANGE)
            // PBT_APMRESUMESUSPEND (7) / PBT_APMRESUMEAUTOMATIC (0x12): timers slept with us.
            if wp.0 == 7 || wp.0 == 0x12 {
                tick_clock(s);
                arm_clock(s);
                if sync_all(s) {
                    repaint(s);
                }
                check_fullscreen(s);
            }
            LRESULT(1)
        }
        WM_WTSSESSION_CHANGE => {
            // WTS_SESSION_LOCK (7) / WTS_SESSION_UNLOCK (8): the Win key-up of Win+L went to
            // the secure desktop, so forget any half-seen Win key press.
            if wp.0 == 7 || wp.0 == 8 {
                crate::reset_win_key();
            }
            if wp.0 == 8 {
                tick_clock(s);
                arm_clock(s);
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_CLOSE => {
            crate::exit_shell(true);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = WTSUnRegisterSessionNotification(hwnd);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Position the bar at the bottom of the primary monitor and (as the shell) reserve its space.
unsafe fn place(s: &mut Tb) {
    let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
    let h = sc(s.hwnd, 40);
    // Behind a fullscreen application the bar keeps its place in the Z order: raising it
    // here would put it on top of a game that just switched the display mode.
    let (after, keep_z) = if s.fullscreen { (None, SWP_NOZORDER) } else { (Some(HWND_TOPMOST), SET_WINDOW_POS_FLAGS(0)) };
    let _ = SetWindowPos(s.hwnd, after, 0, sh - h, sw, h, SWP_NOACTIVATE | SWP_SHOWWINDOW | keep_z);
    if s.shell_mode {
        set_work_area(rect(0, 0, sw, sh - h));
    }
    let mut ti = TTTOOLINFOW { cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32, hwnd: s.hwnd, uId: 1, rect: rect(0, 0, sw, h), ..Default::default() };
    SendMessageW(s.tip, TTM_NEWTOOLRECTW, Some(WPARAM(0)), Some(LPARAM(&mut ti as *mut _ as isize)));
}

/// Set the primary work area (no broadcast when it already has that value).
pub unsafe fn set_work_area(mut r: RECT) {
    let mut cur = RECT::default();
    let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut cur as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    if cur != r {
        let _ = SystemParametersInfoW(SPI_SETWORKAREA, 0, Some(&mut r as *mut _ as *mut _), SPIF_SENDCHANGE);
    }
}

pub unsafe fn create(shell_mode: bool) -> HWND {
    // As the shell we must be "Shell_TrayWnd": that is where Shell_NotifyIcon delivers tray icons.
    let class = if shell_mode { "Shell_TrayWnd" } else { "GopherTaskbar" };
    gcore::register_class(class, wndproc, CS_DBLCLKS);
    let hwnd = gcore::create_window(class, TITLE, WS_POPUP | WS_CLIPCHILDREN, WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, rect(0, 0, 100, 40), None);

    let tip = make_tooltip(hwnd);
    let (hook, exit, cmsg, rmsg, tvmsg, smsg) = (w("SHELLHOOK"), w(EXIT_MSG), w(CENTER_MSG), w(RESTART_MSG), w(TASKVIEW_MSG), w(SETTINGS_MSG));
    *std::ptr::addr_of_mut!(TB) = Some(Tb {
        hwnd,
        shell_mode,
        tasks: Vec::new(),
        groups: Vec::new(),
        pins: Vec::new(),
        order: Vec::new(),
        bdrag: None,
        bdragging: false,
        bdrag_x: 0,
        vis: Vec::new(),
        ghosts: Vec::new(),
        anim_on: std::cell::Cell::new(false),
        anim_t: std::cell::Cell::new(0),
        started: false,
        batt: battery(),
        tray: Vec::new(),
        hover: Hit::None,
        active: HWND::default(),
        fullscreen: false,
        clock_t: String::new(),
        clock_d: String::new(),
        f_text: gcore::font(sc(hwnd, 12), 400, gcore::UI_FACE),
        f_glyph: gcore::font(sc(hwnd, 16), 400, gcore::ICON_FACE),
        f_small: gcore::font(sc(hwnd, 10), 400, gcore::ICON_FACE),
        f_badge: gcore::font(sc(hwnd, 10), 700, gcore::UI_FACE),
        tip,
        tipbuf: Vec::new(),
        shellhook: RegisterWindowMessageW(pcw(&hook)),
        exitmsg: RegisterWindowMessageW(pcw(&exit)),
        centermsg: RegisterWindowMessageW(pcw(&cmsg)),
        restartmsg: RegisterWindowMessageW(pcw(&rmsg)),
        taskviewmsg: RegisterWindowMessageW(pcw(&tvmsg)),
        settingsmsg: RegisterWindowMessageW(pcw(&smsg)),
        update_due: false,
        run_tries: 0,
        min_all: Vec::new(),
        tracking: false,
        poll_on: false,
        prune_on: false,
        drag: None,
        dragging: false,
    });
    let Some(s) = try_st() else { return hwnd };
    place(s);
    tick_clock(s);
    arm_clock(s);
    let _ = RegisterShellHookWindow(hwnd);
    // Lock/unlock notifications (WM_WTSSESSION_CHANGE).
    let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
    load_pins(s);
    if !sync_all(s) {
        rebuild_groups(s); // no windows yet: still show the pinned apps
    }
    if !shell_mode {
        tray::mirror_explorer(&mut s.tray);
    }
    check_fullscreen(s);
    update_timers(s);
    s.started = true;

    if shell_mode {
        // Explorer normally owns these; with no explorer they are free for us.
        let keys = [
            (HK_FILES, b'E' as u32),
            (HK_RUN, b'R' as u32),
            (HK_DESK, b'D' as u32),
            (HK_MIN, b'M' as u32),
            (HK_SETTINGS, b'I' as u32),
            (HK_WINX, b'X' as u32),
            (HK_CENTER, b'A' as u32),
            (HK_SEARCH, b'S' as u32),
            (HK_PROJECT, b'P' as u32),
            (HK_ABOUT, VK_PAUSE.0 as u32),
            (HK_TASKVIEW, VK_TAB.0 as u32),
            (HK_UP, VK_UP.0 as u32),
            (HK_DOWN, VK_DOWN.0 as u32),
            (HK_LEFT, VK_LEFT.0 as u32),
            (HK_RIGHT, VK_RIGHT.0 as u32),
        ];
        for (id, vk) in keys {
            let _ = RegisterHotKey(Some(hwnd), id, MOD_WIN | MOD_NOREPEAT, vk);
        }
        // Win+1..9: the buttons of the bar, by position.
        for n in 1..=9 {
            let _ = RegisterHotKey(Some(hwnd), HK_NUM + n, MOD_WIN | MOD_NOREPEAT, b'0' as u32 + n as u32);
        }
        // Screenshots: PrintScreen, Alt+PrintScreen, Win+Shift+S (gsnap runs only during capture).
        let _ = RegisterHotKey(Some(hwnd), HK_SNAP_FULL, MOD_NOREPEAT, VK_SNAPSHOT.0 as u32);
        let _ = RegisterHotKey(Some(hwnd), HK_SNAP_WINDOW, MOD_ALT | MOD_NOREPEAT, VK_SNAPSHOT.0 as u32);
        let _ = RegisterHotKey(Some(hwnd), HK_SNAP_REGION, MOD_WIN | MOD_SHIFT | MOD_NOREPEAT, b'S' as u32);
        // The background update check, once, a minute after the start (when the updater is
        // installed next to us).
        if has_sibling("gupdate.exe") {
            SetTimer(Some(hwnd), T_UPDATE, 60_000, None);
        }
    }
    hwnd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_folder_paths() {
        assert_eq!(apps_folder_id(r"shell:AppsFolder\Contoso.App_abc!App"), Some("Contoso.App_abc!App"));
        assert_eq!(apps_folder_id(r"SHELL:appsfolder\x"), Some("x"));
        assert_eq!(apps_folder_id(r"shell:AppsFolder\"), None);
        assert_eq!(apps_folder_id(r"c:\windows\notepad.exe"), None);
        assert_eq!(apps_folder_id(""), None);
    }
}
