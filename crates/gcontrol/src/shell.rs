//! Which shell is running, which one starts at sign-in, and switching between Gopher and
//! Windows Explorer in both directions.
use std::sync::atomic::{AtomicBool, Ordering};

use gcore::windows::core::{PCWSTR, PWSTR};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::System::Threading::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{from_w, pcw, w};

use crate::fx;
use crate::i18n::tr;
use crate::reg;

pub const WINLOGON: &str = "Software\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon";
/// Window title of the Gopher taskbar (crates/gshell/src/taskbar.rs TITLE).
const GSHELL_TITLE: &str = "GopherTaskbar";
/// Registered message that makes gshell leave through its normal exit path (taskbar.rs EXIT_MSG).
const GSHELL_EXIT: &str = "GopherShellExit";
/// Registered message posted to gshell after one of its settings was written
/// (wParam: 1 = pinned apps, 2 = do not disturb, 3 = tray icons). gshell may ignore it.
pub const SETTINGS_MSG: &str = "GopherSettingsChanged";
/// The taskbar's "Exit Explorer" command (Ctrl+Shift+right-click on the Windows 10 taskbar):
/// explorer.exe saves its state and exits without being restarted.
const WM_EXIT_EXPLORER: u32 = WM_USER + 436;

static AS_EXPLORER: AtomicBool = AtomicBool::new(false);

/// `--as-explorer`: pretend Windows Explorer is the running shell (for screenshots and dry runs).
pub fn pretend_explorer() {
    AS_EXPLORER.store(true, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Running {
    Gopher,
    Explorer,
    /// Some other program owns the taskbar window.
    Other,
    /// No shell window at all.
    None,
}

pub struct State {
    pub running: Running,
    /// Process that owns Shell_TrayWnd (0 = none).
    pub pid: u32,
    pub hwnd: HWND,
}

/// Who owns the taskbar, judged by the executable name and the window title.
pub fn classify_running(exe: &str, title: &str) -> Running {
    let name = exe.rsplit(['\\', '/']).next().unwrap_or(exe).to_ascii_lowercase();
    if title == GSHELL_TITLE || name == "gshell.exe" {
        Running::Gopher
    } else if name == "explorer.exe" {
        Running::Explorer
    } else {
        Running::Other
    }
}

fn find(class: &str, title: Option<&str>) -> Option<HWND> {
    let c = w(class);
    let t = title.map(w);
    let h = unsafe { FindWindowW(pcw(&c), t.as_ref().map(|t| pcw(t)).unwrap_or(PCWSTR::null())) }.ok()?;
    (!h.is_invalid()).then_some(h)
}

fn exe_of_pid(pid: u32) -> String {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(h);
        if ok {
            from_w(&buf)
        } else {
            String::new()
        }
    }
}

fn window_title(h: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(buf.get(..n.max(0) as usize).unwrap_or(&[]))
}

/// The shell that is running right now.
pub fn state() -> State {
    let real = match find("Shell_TrayWnd", None) {
        Some(h) => {
            let mut pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(h, Some(&mut pid));
            }
            State { running: classify_running(&exe_of_pid(pid), &window_title(h)), pid, hwnd: h }
        }
        None => State { running: Running::None, pid: 0, hwnd: HWND::default() },
    };
    if AS_EXPLORER.load(Ordering::Relaxed) {
        // Never hand out the real shell's process or window in pretend mode.
        return State { running: Running::Explorer, pid: 0, hwnd: HWND::default() };
    }
    real
}

/// A Gopher taskbar window: the shell itself (Shell_TrayWnd) or the test-mode bar on top of
/// Explorer (GopherTaskbar).
fn gshell_window() -> Option<HWND> {
    find("Shell_TrayWnd", Some(GSHELL_TITLE)).or_else(|| find("GopherTaskbar", Some(GSHELL_TITLE)))
}

fn registered(name: &str) -> u32 {
    let n = w(name);
    unsafe { RegisterWindowMessageW(pcw(&n)) }
}

/// Tell the running Gopher shell that one of its settings changed.
pub fn notify_settings(section: usize) {
    if let Some(h) = gshell_window() {
        let m = registered(SETTINGS_MSG);
        if m != 0 {
            fx::post(h, m, section, SETTINGS_MSG);
        }
    }
}

// ---------- sign-in shell ----------

#[derive(Clone, Debug, PartialEq)]
pub enum SignIn {
    Explorer,
    Gopher,
    Other(String),
}

/// The per-user Winlogon `Shell` value for an executable: Winlogon runs it as a command line,
/// so a path with spaces must be quoted (same rule as `gshell.exe --install`).
pub fn winlogon_value(exe: &str) -> String {
    if exe.contains(' ') {
        format!("\"{exe}\"")
    } else {
        exe.to_string()
    }
}

/// What a Winlogon `Shell` value means (None = the value does not exist).
pub fn classify_signin(value: Option<&str>) -> SignIn {
    let v = value.unwrap_or("").trim();
    if v.is_empty() {
        return SignIn::Explorer;
    }
    // The program is the first token; it may be quoted.
    let prog = match v.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or(rest),
        None if std::path::Path::new(v).extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) => v,
        None => v.split(' ').next().unwrap_or(v),
    };
    let name = prog.rsplit(['\\', '/']).next().unwrap_or(prog).to_ascii_lowercase();
    match name.as_str() {
        "explorer.exe" | "explorer" => SignIn::Explorer,
        "gshell.exe" | "gshell" => SignIn::Gopher,
        _ => SignIn::Other(v.to_string()),
    }
}

pub fn signin() -> SignIn {
    classify_signin(reg::string(reg::HKCU, WINLOGON, "Shell").as_deref())
}

/// "Use Gopher at sign-in": write / remove the per-user Winlogon Shell value.
pub fn set_signin(owner: Option<HWND>, gopher: bool) -> bool {
    if !gopher {
        return fx::del_value(WINLOGON, "Shell");
    }
    let exe = gcore::sibling("gshell.exe");
    if !fx::dry() && !std::path::Path::new(&exe).is_file() {
        fx::info(owner, tr("gshell.exe was not found next to gcontrol.exe."), tr("Control Center"));
        return false;
    }
    fx::set_sz(WINLOGON, "Shell", &winlogon_value(&exe))
}

// ---------- switching ----------

fn wait_until(ms: u32, done: impl Fn() -> bool) -> bool {
    if fx::dry() {
        return true;
    }
    let mut left = ms as i64;
    while left > 0 {
        if done() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        left -= 50;
    }
    done()
}

fn ask_gshell_exit(h: HWND) {
    let m = registered(GSHELL_EXIT);
    if m != 0 {
        fx::post(h, m, 0, GSHELL_EXIT);
    }
}

/// Start the "Return to Gopher" tray helper. `wait` = Explorer is about to start: the helper
/// waits for its taskbar before adding the icon.
pub fn start_helper(wait: bool) -> bool {
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    if exe.is_empty() {
        return false;
    }
    fx::spawn(&format!("\"{exe}\" --explorer-helper{}", if wait { " --wait" } else { "" })) != 0
}

/// Gopher -> Explorer: the running gshell leaves through its own exit path, which restores the
/// work area and starts explorer.exe. Returns true when the switch was started.
pub fn switch_to_explorer(owner: Option<HWND>) -> bool {
    let st = state();
    let bar = gshell_window();
    if st.running != Running::Gopher && !AS_EXPLORER.load(Ordering::Relaxed) && bar.is_none() {
        return false;
    }
    if !fx::confirm(owner, tr("Close Gopher and start Windows Explorer?\n\nA Gopher icon stays next to the clock so you can come back with one click."), tr("Control Center")) {
        return false;
    }
    // The way back first, so it exists even if something goes wrong afterwards.
    start_helper(true);
    if !fx::sibling("gshell.exe", "--exit") {
        if let Some(h) = bar {
            ask_gshell_exit(h);
        }
    }
    true
}

/// Explorer -> Gopher: close the Explorer shell process (only the one that owns the taskbar),
/// then start gshell.exe, which becomes the shell because no shell window exists any more.
pub fn switch_to_gopher(owner: Option<HWND>) -> bool {
    let gshell = gcore::sibling("gshell.exe");
    if !fx::dry() && !std::path::Path::new(&gshell).is_file() {
        fx::info(owner, tr("gshell.exe was not found next to gcontrol.exe."), tr("Control Center"));
        return false;
    }
    let st = state();
    match st.running {
        Running::Gopher => return false,
        Running::Explorer => {
            if !fx::confirm(owner, tr("Close Windows Explorer and start Gopher?\n\nOpen File Explorer windows will be closed."), tr("Control Center")) {
                return false;
            }
            // A test-mode Gopher bar on top of Explorer holds the single-instance lock: it has
            // to leave first (in test mode its exit path does not start Explorer).
            if let Some(h) = find("GopherTaskbar", Some(GSHELL_TITLE)) {
                ask_gshell_exit(h);
                wait_until(3000, || find("GopherTaskbar", Some(GSHELL_TITLE)).is_none());
            }
            close_explorer(&st);
        }
        Running::Other => {
            fx::info(owner, tr("Another program is running as the shell. Close it first."), tr("Control Center"));
            return false;
        }
        Running::None => {}
    }
    fx::spawn(&format!("\"{gshell}\"")) != 0
}

/// End the Explorer process that owns the taskbar: ask it to exit, and end it like Task
/// Manager does (exit code 1, which Winlogon does not treat as a crash) if it does not.
fn close_explorer(st: &State) {
    if fx::dry() {
        fx::post(st.hwnd, WM_EXIT_EXPLORER, 0, "exit-explorer to Shell_TrayWnd");
        fx::log(&format!("wait up to 5 s for explorer.exe (pid {}) to exit, else:", st.pid));
        fx::terminate(st.pid);
        return;
    }
    if st.pid == 0 {
        return;
    }
    unsafe {
        let proc_ = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, st.pid).ok();
        fx::post(st.hwnd, WM_EXIT_EXPLORER, 0, "exit-explorer");
        match proc_ {
            Some(h) => {
                if WaitForSingleObject(h, 5000) != WAIT_OBJECT_0 {
                    let _ = TerminateProcess(h, 1);
                    let _ = WaitForSingleObject(h, 3000);
                }
                let _ = CloseHandle(h);
            }
            None => {
                wait_until(5000, || find("Shell_TrayWnd", None).is_none());
            }
        }
    }
    // gshell decides "I am the shell" by the absence of this window.
    wait_until(3000, || find("Shell_TrayWnd", None).is_none());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winlogon_value_is_quoted_only_with_spaces() {
        assert_eq!(winlogon_value(r"D:\gopher\gshell.exe"), r"D:\gopher\gshell.exe");
        assert_eq!(winlogon_value(r"C:\Program Files\Gopher\gshell.exe"), "\"C:\\Program Files\\Gopher\\gshell.exe\"");
    }

    #[test]
    fn signin_value_meaning() {
        assert_eq!(classify_signin(None), SignIn::Explorer);
        assert_eq!(classify_signin(Some("  ")), SignIn::Explorer);
        assert_eq!(classify_signin(Some("explorer.exe")), SignIn::Explorer);
        assert_eq!(classify_signin(Some(r"C:\Windows\explorer.exe")), SignIn::Explorer);
        assert_eq!(classify_signin(Some(r"D:\gopher\target\live\gshell.exe")), SignIn::Gopher);
        assert_eq!(classify_signin(Some("\"C:\\Program Files\\Gopher\\gshell.exe\"")), SignIn::Gopher);
        assert_eq!(classify_signin(Some(r"C:\Program Files\Gopher\gshell.exe")), SignIn::Gopher);
        assert_eq!(classify_signin(Some(r"C:\x\GSHELL.EXE --flag")), SignIn::Gopher);
        assert_eq!(classify_signin(Some(r"C:\other\shell.exe")), SignIn::Other(r"C:\other\shell.exe".into()));
    }

    #[test]
    fn roundtrip_install_value() {
        for p in [r"D:\gopher\gshell.exe", r"C:\Program Files\Gopher\gshell.exe"] {
            assert_eq!(classify_signin(Some(&winlogon_value(p))), SignIn::Gopher);
        }
    }

    #[test]
    fn running_shell_by_owner() {
        assert_eq!(classify_running(r"C:\Windows\explorer.exe", ""), Running::Explorer);
        assert_eq!(classify_running(r"C:\Windows\Explorer.EXE", ""), Running::Explorer);
        assert_eq!(classify_running(r"D:\gopher\target\live\gshell.exe", "GopherTaskbar"), Running::Gopher);
        assert_eq!(classify_running("", "GopherTaskbar"), Running::Gopher);
        assert_eq!(classify_running(r"C:\x\other.exe", ""), Running::Other);
    }

    #[test]
    fn sign_in_toggle_writes_the_winlogon_value_only_in_the_log() {
        fx::take_log();
        assert!(set_signin(None, true));
        assert!(set_signin(None, false));
        let log = fx::take_log();
        assert_eq!(log.len(), 2);
        assert!(log[0].starts_with(&format!("reg set HKCU\\{WINLOGON} [Shell] = sz:")) && log[0].contains("gshell.exe"), "{}", log[0]);
        assert_eq!(log[1], format!("reg delete HKCU\\{WINLOGON} [Shell]"));
    }

    #[test]
    fn switch_to_gopher_from_explorer_closes_explorer_then_starts_gshell() {
        pretend_explorer();
        fx::take_log();
        assert!(switch_to_gopher(None));
        let log = fx::take_log();
        let pos = |needle: &str| log.iter().position(|l| l.contains(needle)).unwrap_or(usize::MAX);
        assert!(pos("confirm") < pos("exit-explorer"), "{log:?}");
        assert!(pos("exit-explorer") < pos("terminate pid 0"), "{log:?}");
        assert!(pos("terminate pid 0") < pos("gshell.exe\""), "{log:?}");
        assert!(log.last().is_some_and(|l| l.starts_with("run ") && l.ends_with("gshell.exe\"")), "{log:?}");
    }

    #[test]
    fn switch_to_explorer_starts_the_helper_before_asking_gshell_to_exit() {
        pretend_explorer(); // makes the function proceed without a running Gopher shell
        fx::take_log();
        assert!(switch_to_explorer(None));
        let log = fx::take_log();
        assert!(log[0].starts_with("confirm"), "{log:?}");
        assert!(log[1].starts_with("run ") && log[1].ends_with("--explorer-helper --wait"), "{log:?}");
        assert!(log.len() >= 3, "{log:?}");
    }
}
