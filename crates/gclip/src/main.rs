//! gclip: clipboard history (Win+V) for the Gopher shell.
//!
//! A small background process keeps the last things the user copied (text and images) in
//! memory and shows them in a popup on Win+V; choosing one pastes it into the window that had
//! the focus. Nothing is written to disk or sent anywhere; content flagged with the standard
//! clipboard opt-out formats (password managers) is never recorded.
//!
//! `gclip.exe`            start the background instance (single instance)
//! `gclip.exe --open`     show / hide the popup of the running instance
//! `gclip.exe --on | --off | --toggle`   clipboard history setting (HKCU\Software\Gopher\Clipboard)
//! `gclip.exe --status`   print state     `gclip.exe --quit`   stop the running instance
#![windows_subsystem = "windows"]

mod clip;
mod hist;
mod i18n;
mod popup;
mod selftest;

use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::System::DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener, COPYDATASTRUCT};
use gcore::windows::Win32::System::Registry::{RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD};
use gcore::windows::Win32::System::Threading::CreateMutexW;
use gcore::windows::Win32::UI::HiDpi::GetDpiForSystem;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pcw, w};
use hist::{Data, History, ImgFmt, Push};

const WM_CLIPBOARDUPDATE: u32 = 0x031D;
/// Commands sent to the running instance: WM_CMD, wParam = command, lParam = argument.
const WM_CMD: u32 = WM_APP + 1;
const CMD_OPEN: usize = 1;
const CMD_SETTINGS: usize = 2;
const CMD_STATUS: usize = 3;
const CMD_STATUS_KB: usize = 4;
// --test only
const CMD_KEY: usize = 10;
const CMD_THEME: usize = 11;
const CMD_LANG: usize = 12;
const CMD_ADD_IMAGE: usize = 13;
const CMD_AT: usize = 14;
const CMD_HOVER: usize = 15;
const CMD_CLICK: usize = 16;
const COPY_TEXT: usize = 1;
const COPY_PNG: usize = 2;

const HOTKEY_ID: i32 = 1;
const TIMER_PASTE: usize = 1;

pub struct App {
    pub hist: History,
    pub enabled: bool,
    pub hotkey: bool,
    pub listening: bool,
    /// `--test`: separate instance names, no hotkey, no clipboard access, no paste keystroke.
    pub test: bool,
    pub hwnd: HWND,
    pub popup: HWND,
    /// Window that had the foreground when the popup opened (paste target).
    pub prev_fg: HWND,
    pub fmts: clip::Formats,
    pub chosen: u32,
    /// Test override of the theme (Some(true) = dark).
    pub theme: Option<bool>,
    /// Test override of the popup position.
    pub at: Option<(i32, i32)>,
    paste_target: HWND,
    paste_tries: u32,
}

static mut APP: *mut App = std::ptr::null_mut();

/// The single-threaded process state (valid once the instance window exists).
pub fn app() -> &'static mut App {
    unsafe { &mut *APP }
}

struct Names {
    class: &'static str,
    mutex: &'static str,
    key: &'static str,
}

fn names(test: bool) -> Names {
    if test {
        Names { class: "GopherClipTest", mutex: "Local\\GopherClipTest", key: r"Software\Gopher\ClipboardTest" }
    } else {
        Names { class: "GopherClip", mutex: "Local\\GopherClip", key: r"Software\Gopher\Clipboard" }
    }
}

// ---------- setting ----------

fn read_enabled(test: bool) -> bool {
    let (key, name) = (w(names(test).key), w("Enabled"));
    let (mut v, mut n) = (1u32, 4u32);
    unsafe {
        let r = RegGetValueW(HKEY_CURRENT_USER, pcw(&key), pcw(&name), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut n));
        r.is_err() || v != 0
    }
}

fn write_enabled(test: bool, on: bool) {
    let (key, name) = (w(names(test).key), w("Enabled"));
    let v = on as u32;
    unsafe {
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, pcw(&key), pcw(&name), REG_DWORD.0, Some(&v as *const u32 as *const _), 4);
    }
}

/// Apply the on/off state: when off the listener is removed and the history forgotten.
pub unsafe fn apply_enabled(on: bool) {
    let a = app();
    a.enabled = on;
    let want = on && !a.test;
    if want && !a.listening {
        a.listening = AddClipboardFormatListener(a.hwnd).is_ok();
    } else if !want && a.listening {
        let _ = RemoveClipboardFormatListener(a.hwnd);
        a.listening = false;
    }
    if !on {
        a.hist.wipe();
    }
    popup::refresh();
}

/// Change the setting from the popup menu: persist and apply.
pub unsafe fn set_enabled(on: bool) {
    write_enabled(app().test, on);
    apply_enabled(on);
}

// ---------- capture / paste ----------

pub fn thumb_max() -> (u32, u32) {
    let dpi = unsafe { GetDpiForSystem() }.max(96);
    (popup::THUMB_W as u32 * dpi / 96, popup::THUMB_H as u32 * dpi / 96)
}

pub unsafe fn capture() {
    let a = app();
    if !a.enabled {
        return;
    }
    if let Some(d) = clip::read(a.hwnd, &a.fmts, thumb_max()) {
        if a.hist.push(d) != Push::Rejected {
            popup::refresh();
        }
    }
}

/// Give the foreground back to `target` and paste there (Ctrl+V) once it really has it.
pub unsafe fn paste_into(target: HWND) {
    let a = app();
    if a.test || target.is_invalid() || !IsWindow(Some(target)).as_bool() {
        return;
    }
    let _ = SetForegroundWindow(target);
    a.paste_target = target;
    a.paste_tries = 0;
    SetTimer(Some(a.hwnd), TIMER_PASTE, 25, None);
}

unsafe fn send_ctrl_v() {
    let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, time: 0, dwExtraInfo: 0 },
        },
    };
    let seq = [key(VK_CONTROL, false), key(VK_V, false), key(VK_V, true), key(VK_CONTROL, true)];
    SendInput(&seq, std::mem::size_of::<INPUT>() as i32);
}

// ---------- instance window ----------

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if APP.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let a = app();
    match msg {
        WM_CLIPBOARDUPDATE => {
            capture();
            LRESULT(0)
        }
        WM_HOTKEY if wp.0 as i32 == HOTKEY_ID => {
            popup::toggle();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_PASTE => {
            a.paste_tries += 1;
            if GetForegroundWindow() == a.paste_target {
                let _ = KillTimer(Some(hwnd), TIMER_PASTE);
                send_ctrl_v();
            } else if a.paste_tries >= 12 {
                // The target never came back to the foreground: do not type into something else.
                let _ = KillTimer(Some(hwnd), TIMER_PASTE);
            }
            LRESULT(0)
        }
        WM_CMD => LRESULT(command(wp.0, lp.0)),
        WM_COPYDATA => {
            let cd = lp.0 as *const COPYDATASTRUCT;
            if !a.test || cd.is_null() || (*cd).lpData.is_null() {
                return LRESULT(0);
            }
            let bytes = std::slice::from_raw_parts((*cd).lpData as *const u8, (*cd).cbData as usize);
            let s = String::from_utf8_lossy(bytes).into_owned();
            let data = match (*cd).dwData {
                COPY_TEXT => Some(Data::Text(s)),
                COPY_PNG => std::fs::read(&s).ok().map(|png| {
                    let (mx, my) = thumb_max();
                    let (thumb, iw, ih) = match clip::png_thumb(&png, mx, my) {
                        Some((t, iw, ih)) => (Some(t), iw, ih),
                        None => (None, 0, 0),
                    };
                    Data::Image { parts: vec![(ImgFmt::Png, png)], thumb, w: iw, h: ih }
                }),
                _ => None,
            };
            let mut r = 0;
            if let (Some(d), true) = (data, a.enabled) {
                r = (a.hist.push(d) != Push::Rejected) as isize;
                popup::refresh();
            }
            LRESULT(r)
        }
        WM_DESTROY => {
            if a.listening {
                let _ = RemoveClipboardFormatListener(hwnd);
            }
            if a.hotkey {
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
            }
            a.hist.wipe();
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn command(cmd: usize, arg: isize) -> isize {
    let a = app();
    match cmd {
        CMD_OPEN => popup::toggle(),
        CMD_SETTINGS => apply_enabled(read_enabled(a.test)),
        CMD_STATUS => {
            let open = !a.popup.is_invalid();
            return 0x1000_0000
                | a.enabled as isize
                | (a.hotkey as isize) << 1
                | (a.listening as isize) << 2
                | (open as isize) << 3
                | ((a.hist.len() as isize) & 0xff) << 8
                | ((a.chosen as isize) & 0xff) << 16;
        }
        CMD_STATUS_KB => return (a.hist.bytes() / 1024) as isize,
        _ if !a.test => {}
        CMD_KEY => {
            if !a.popup.is_invalid() {
                SendMessageW(a.popup, WM_KEYDOWN, Some(WPARAM(arg as usize)), Some(LPARAM(0)));
            }
        }
        CMD_THEME => a.theme = Some(arg != 0),
        CMD_LANG => i18n::init(Some(if arg != 0 { "pt" } else { "en" })),
        CMD_ADD_IMAGE => {
            let (iw, ih) = ((arg & 0xffff) as u32, ((arg >> 16) & 0xffff) as u32);
            let dib = hist::sample_dib(iw, ih, (iw % 200) as u8);
            let (mx, my) = thumb_max();
            let (thumb, iw, ih) = match hist::thumb_from_dib(&dib, mx, my) {
                Some((t, iw, ih)) => (Some(t), iw, ih),
                None => (None, 0, 0),
            };
            if a.enabled {
                a.hist.push(Data::Image { parts: vec![(ImgFmt::Dib, dib)], thumb, w: iw, h: ih });
                popup::refresh();
            }
        }
        CMD_AT => a.at = Some((gcore::lo(arg), gcore::hi(arg))),
        CMD_HOVER => popup::test_hover(arg as usize),
        CMD_CLICK => {
            // A click delivered to our own popup only (client coordinates); no system input.
            if !a.popup.is_invalid() {
                let popup = a.popup;
                SendMessageW(popup, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(LPARAM(arg)));
                if a.popup == popup {
                    SendMessageW(popup, WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM(arg)));
                }
            }
        }
        _ => {}
    }
    0
}

unsafe fn run_instance(test: bool) {
    let n = names(test);
    let mutex = CreateMutexW(None, false, pcw(&w(n.mutex)));
    if mutex.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
        say("gclip: already running");
        return;
    }
    i18n::init(None);
    gcore::register_class(n.class, wndproc, WNDCLASS_STYLES(0));
    let hwnd = gcore::create_window(n.class, "gclip", WINDOW_STYLE(0), WINDOW_EX_STYLE(0), gcore::rect(0, 0, 0, 0), Some(HWND_MESSAGE));
    if hwnd.is_invalid() {
        return;
    }
    APP = Box::into_raw(Box::new(App {
        hist: History::new(),
        enabled: false,
        hotkey: false,
        listening: false,
        test,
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
    apply_enabled(read_enabled(test));
    if !test {
        // Free when explorer.exe is not the shell; otherwise explorer owns Win+V.
        app().hotkey = RegisterHotKey(Some(hwnd), HOTKEY_ID, MOD_WIN | MOD_NOREPEAT, b'V' as u32).is_ok();
    }
    gcore::run_loop();
}

// ---------- command line client ----------

extern "system" {
    fn GetStdHandle(n: u32) -> isize;
    fn AttachConsole(pid: u32) -> i32;
}

/// Print a line: to stdout when it is redirected, else to the console that started us.
fn say(s: &str) {
    use std::io::Write;
    unsafe {
        let h = GetStdHandle(-11i32 as u32);
        if h != 0 && h != -1 {
            println!("{s}");
            return;
        }
        if AttachConsole(u32::MAX) != 0 {
            if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open("CONOUT$") {
                let _ = writeln!(f, "\r\n{s}");
            }
        }
    }
}

fn find_instance(test: bool) -> Option<HWND> {
    let c = w(names(test).class);
    unsafe { FindWindowExW(Some(HWND_MESSAGE), None, pcw(&c), None).ok().filter(|h| !h.is_invalid()) }
}

fn send(h: HWND, cmd: usize, arg: isize) -> isize {
    unsafe { SendMessageW(h, WM_CMD, Some(WPARAM(cmd)), Some(LPARAM(arg))).0 }
}

fn send_data(h: HWND, kind: usize, bytes: &[u8]) -> isize {
    let cd = COPYDATASTRUCT { dwData: kind, cbData: bytes.len() as u32, lpData: bytes.as_ptr() as *mut _ };
    unsafe { SendMessageW(h, WM_COPYDATA, Some(WPARAM(0)), Some(LPARAM(&cd as *const _ as isize))).0 }
}

fn status(test: bool) {
    let on = read_enabled(test);
    let Some(h) = find_instance(test) else {
        say(&format!("gclip: not running\nhistory: {}", if on { "on" } else { "off" }));
        return;
    };
    let s = send(h, CMD_STATUS, 0);
    let kb = send(h, CMD_STATUS_KB, 0);
    let hotkey = if test {
        "not used (--test)"
    } else if s & 2 != 0 {
        "registered"
    } else {
        "NOT registered - another program owns it (explorer.exe when it is the shell); use gclip.exe --open"
    };
    say(&format!(
        "gclip: running\nhistory: {}\nlistening: {}\nhotkey Win+V: {}\nentries: {} ({} KB, memory only)\npopup: {}\nchosen: {}",
        if s & 1 != 0 { "on" } else { "off" },
        if s & 4 != 0 { "yes" } else { "no" },
        hotkey,
        (s >> 8) & 0xff,
        kb,
        if s & 8 != 0 { "open" } else { "closed" },
        (s >> 16) & 0xff,
    ));
}

const USAGE: &str = "gclip - clipboard history (Win+V) for Gopher\n\
  gclip.exe            start the background instance\n\
  gclip.exe --open     show or hide the history popup\n\
  gclip.exe --on | --off | --toggle   turn clipboard history on or off\n\
  gclip.exe --status   show the current state\n\
  gclip.exe --quit     stop the background instance (forgets the history)\n\
The history is kept in memory only. Content marked by password managers is never recorded.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    let val = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let test = has("--test");

    if has("--selftest") {
        std::process::exit(selftest::run());
    }
    if has("--help") || has("-h") || has("/?") {
        say(USAGE);
        return;
    }
    if has("--status") {
        return status(test);
    }
    if has("--on") || has("--off") || has("--toggle") {
        let on = if has("--toggle") { !read_enabled(test) } else { has("--on") };
        write_enabled(test, on);
        if let Some(h) = find_instance(test) {
            send(h, CMD_SETTINGS, 0);
        }
        say(&format!("clipboard history: {}", if on { "on" } else { "off" }));
        return;
    }
    let inst = find_instance(test);
    if has("--quit") {
        if let Some(h) = inst {
            unsafe {
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        return;
    }
    if has("--open") {
        match inst {
            Some(h) => unsafe {
                // Let the instance take the foreground on our behalf.
                let mut pid = 0u32;
                GetWindowThreadProcessId(h, Some(&mut pid));
                let _ = AllowSetForegroundWindow(pid);
                let _ = PostMessageW(Some(h), WM_CMD, WPARAM(CMD_OPEN), LPARAM(0));
            },
            None => say("gclip: not running"),
        }
        return;
    }
    // Switches for the test instance only (the real instance ignores them).
    if test {
        let num = |s: Option<String>| s.and_then(|v| v.trim().parse::<i32>().ok());
        let pair = |s: String, sep: char| -> Option<(i32, i32)> {
            let (a, b) = s.split_once(sep)?;
            Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
        };
        let mut handled = true;
        if let (Some(h), true) = (inst, true) {
            if let Some(t) = val("--add-text") {
                send_data(h, COPY_TEXT, t.replace("\\n", "\n").as_bytes());
            } else if let Some((iw, ih)) = val("--add-image").and_then(|s| pair(s, 'x')) {
                send(h, CMD_ADD_IMAGE, ((iw & 0xffff) | (ih & 0xffff) << 16) as isize);
            } else if let Some(p) = val("--add-png") {
                send_data(h, COPY_PNG, p.as_bytes());
            } else if let Some(k) = val("--key") {
                let vk = match k.to_ascii_lowercase().as_str() {
                    "up" => VK_UP.0,
                    "down" => VK_DOWN.0,
                    "home" => VK_HOME.0,
                    "end" => VK_END.0,
                    "enter" => VK_RETURN.0,
                    "delete" => VK_DELETE.0,
                    "esc" => VK_ESCAPE.0,
                    "p" => b'P' as u16,
                    _ => 0,
                };
                send(h, CMD_KEY, vk as isize);
            } else if let Some(t) = val("--theme") {
                send(h, CMD_THEME, (t == "dark") as isize);
            } else if let Some(l) = val("--lang") {
                send(h, CMD_LANG, (l == "pt") as isize);
            } else if let Some((x, y)) = val("--at").and_then(|s| pair(s, ',')) {
                send(h, CMD_AT, ((x & 0xffff) | (y & 0xffff) << 16) as isize);
            } else if let Some(i) = num(val("--hover")) {
                send(h, CMD_HOVER, i as isize);
            } else if let Some((x, y)) = val("--click").and_then(|s| pair(s, ',')) {
                send(h, CMD_CLICK, ((x & 0xffff) | (y & 0xffff) << 16) as isize);
            } else {
                handled = false;
            }
        } else {
            handled = false;
        }
        if handled {
            return;
        }
    }
    unsafe { run_instance(test) }
}
