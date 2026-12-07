//! Modern (WinRT) toast notifications of other applications, read through
//! `Windows.UI.Notifications.Management.UserNotificationListener`.
//!
//! The few WinRT interfaces involved are called through their raw vtables (no extra `windows`
//! crate features, no WinRT projection in the binary). Everything runs on one dedicated thread
//! that sleeps in the kernel until the shell's "toast published" / "notifications changed" WNF
//! states change (the listener's own change event needs package identity, which a plain exe
//! does not have) or the UI thread hands it a command. While a fullscreen application is in front it only notes that something
//! changed and looks once the fullscreen application is gone.
use gcore::windows::core::{GUID, HRESULT, HSTRING, PCSTR};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use gcore::windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use gcore::windows::Win32::System::Threading::{CreateEventW, SetEvent, Sleep, WaitForMultipleObjects, WaitForSingleObject, INFINITE};
use gcore::windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use gcore::{pcw, w};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::Mutex;

/// One toast as the listener describes it (text and application only).
pub struct Toast {
    pub id: u32,
    pub aumid: String,
    pub app: String,
    pub title: String,
    pub body: String,
    /// Creation time, FILETIME units (UTC).
    pub time: u64,
}

/// What the thread posts to the taskbar (boxed, in lParam of `taskbar::WM_TOASTS`).
pub struct Batch {
    /// Ids of every toast the system holds right now.
    pub ids: Vec<u32>,
    /// The ones that were not there the last time.
    pub new: Vec<Toast>,
    /// First snapshot after start: what was already there, nothing "arrived".
    pub initial: bool,
}

pub enum Cmd {
    Remove(u32),
    Clear,
}

static CMDS: Mutex<Vec<Cmd>> = Mutex::new(Vec::new());
/// Event that wakes the thread (commands, end of fullscreen).
static WAKE: AtomicIsize = AtomicIsize::new(0);
static QUIET: AtomicBool = AtomicBool::new(false);
/// 0 = not started / starting, 1 = listening, 2 = unavailable (balloons only).
static STATE: AtomicU32 = AtomicU32::new(0);

/// Is the listener delivering toasts (false: denied / API missing -> balloons only)?
pub fn available() -> bool {
    STATE.load(Ordering::Relaxed) == 1
}

fn wake() {
    let h = WAKE.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = SetEvent(HANDLE(h as *mut _));
        }
    }
}

/// Ask the thread to remove one toast / all toasts from the system's list.
pub fn send(cmd: Cmd) {
    if !available() {
        return;
    }
    if let Ok(mut q) = CMDS.lock() {
        q.push(cmd);
    }
    wake();
}

/// A fullscreen application came to the front (true) or left (false).
pub fn set_quiet(q: bool) {
    if QUIET.swap(q, Ordering::Relaxed) && !q {
        wake(); // catch up on what arrived meanwhile
    }
}

// ---------- raw WinRT ----------

/// An owned COM interface pointer.
struct Ptr(*mut c_void);

impl Drop for Ptr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let f: unsafe extern "system" fn(*mut c_void) -> u32 = slot(self.0, 2);
                f(self.0);
            }
        }
    }
}

/// Entry `idx` of the object's vtable as a function pointer of type `F`.
unsafe fn slot<F: Copy>(obj: *mut c_void, idx: usize) -> F {
    let vt = *(obj as *const *const *const c_void);
    std::mem::transmute_copy(&*vt.add(idx))
}

type GetObj = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT;
type GetStr = unsafe extern "system" fn(*mut c_void, *mut HSTRING) -> HRESULT;

/// Call a `HRESULT get_X(T** out)` style method.
unsafe fn obj(this: &Ptr, idx: usize) -> Option<Ptr> {
    let mut out = std::ptr::null_mut();
    let f: GetObj = slot(this.0, idx);
    (f(this.0, &mut out).is_ok() && !out.is_null()).then_some(Ptr(out))
}

/// Call a `HRESULT get_X(HSTRING* out)` style method.
unsafe fn string(this: &Ptr, idx: usize) -> String {
    let mut out = HSTRING::new();
    let f: GetStr = slot(this.0, idx);
    if f(this.0, &mut out).is_ok() {
        out.to_string_lossy()
    } else {
        String::new()
    }
}

unsafe fn query(this: &Ptr, iid: &GUID) -> Option<Ptr> {
    let mut out = std::ptr::null_mut();
    let f: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT = slot(this.0, 0);
    (f(this.0, iid, &mut out).is_ok() && !out.is_null()).then_some(Ptr(out))
}

/// Wait for an IAsyncOperation to finish (this thread has nothing else to do). True = completed.
unsafe fn wait(op: &Ptr) -> bool {
    const IASYNCINFO: GUID = GUID::from_u128(0x00000036_0000_0000_c000_000000000046);
    let Some(info) = query(op, &IASYNCINFO) else { return false };
    let status: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT = slot(info.0, 7);
    for _ in 0..600 {
        let mut st = 0i32;
        if status(info.0, &mut st).is_err() {
            return false;
        }
        match st {
            0 => Sleep(10), // Started
            1 => return true,
            _ => return false, // Canceled / Error
        }
    }
    false
}

/// `UserNotificationListener.Current`, with access granted. None = not available.
unsafe fn open_listener() -> Option<Ptr> {
    type RoGetActivationFactory = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
    const STATICS: GUID = GUID::from_u128(0xff6123cf_4386_4aa3_b73d_b804e5b63b23);
    let dll = w("combase.dll");
    let lib = LoadLibraryW(pcw(&dll)).ok()?;
    let f = GetProcAddress(lib, PCSTR(b"RoGetActivationFactory\0".as_ptr()))?;
    let get_factory: RoGetActivationFactory = std::mem::transmute(f);
    let class = HSTRING::from("Windows.UI.Notifications.Management.UserNotificationListener");
    let mut fac = std::ptr::null_mut();
    // An HSTRING is one pointer; it is passed by value.
    if get_factory(std::mem::transmute_copy(&class), &STATICS, &mut fac).is_err() || fac.is_null() {
        return None;
    }
    let fac = Ptr(fac);
    let listener = obj(&fac, 6)?; // IUserNotificationListenerStatics::get_Current
    let access: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT = slot(listener.0, 7);
    let mut st = 0i32;
    let _ = access(listener.0, &mut st);
    if st != 1 {
        // Unspecified: ask once (a plain desktop process gets the answer without a prompt).
        let op = obj(&listener, 6)?; // RequestAccessAsync
        if !wait(&op) {
            return None;
        }
        let results: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT = slot(op.0, 8);
        if results(op.0, &mut st).is_err() || st != 1 {
            return None; // Denied
        }
    }
    Some(listener)
}

/// The toasts the system holds now. None = the call failed (keep what we know).
unsafe fn list(listener: &Ptr) -> Option<Vec<(u32, Ptr)>> {
    let mut op = std::ptr::null_mut();
    let f: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT = slot(listener.0, 10);
    if f(listener.0, 1, &mut op).is_err() || op.is_null() {
        return None; // GetNotificationsAsync(NotificationKinds::Toast)
    }
    let op = Ptr(op);
    if !wait(&op) {
        return None;
    }
    let view = obj(&op, 8)?; // GetResults -> IVectorView<UserNotification>
    let size: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT = slot(view.0, 7);
    let at: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT = slot(view.0, 6);
    let mut n = 0u32;
    if size(view.0, &mut n).is_err() {
        return None;
    }
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n.min(1000) {
        let mut un = std::ptr::null_mut();
        if at(view.0, i, &mut un).is_err() || un.is_null() {
            continue;
        }
        let un = Ptr(un);
        let id: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT = slot(un.0, 8);
        let mut v = 0u32;
        if id(un.0, &mut v).is_ok() {
            out.push((v, un));
        }
    }
    Some(out)
}

/// Text and application of one IUserNotification.
unsafe fn describe(id: u32, un: &Ptr) -> Toast {
    let mut t = Toast { id, aumid: String::new(), app: String::new(), title: String::new(), body: String::new(), time: 0 };
    let created: unsafe extern "system" fn(*mut c_void, *mut i64) -> HRESULT = slot(un.0, 9);
    let mut ft = 0i64;
    if created(un.0, &mut ft).is_ok() {
        t.time = ft.max(0) as u64; // DateTime.UniversalTime = FILETIME units
    }
    // IUserNotification::AppInfo -> IAppInfo::AppUserModelId / DisplayInfo -> DisplayName
    if let Some(app) = obj(un, 7) {
        t.aumid = string(&app, 7);
        if let Some(di) = obj(&app, 8) {
            t.app = string(&di, 6);
        }
    }
    // Notification -> Visual -> GetBinding("ToastGeneric") -> GetTextElements
    let texts = (|| {
        let visual = obj(&obj(un, 6)?, 8)?;
        let name = HSTRING::from("ToastGeneric");
        let mut b = std::ptr::null_mut();
        let get: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT = slot(visual.0, 9);
        if get(visual.0, std::mem::transmute_copy(&name), &mut b).is_err() || b.is_null() {
            return None;
        }
        obj(&Ptr(b), 11)
    })();
    if let Some(v) = texts {
        let size: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT = slot(v.0, 7);
        let at: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT = slot(v.0, 6);
        let mut n = 0u32;
        let _ = size(v.0, &mut n);
        for i in 0..n.min(8) {
            let mut e = std::ptr::null_mut();
            if at(v.0, i, &mut e).is_err() || e.is_null() {
                continue;
            }
            let s = string(&Ptr(e), 6); // IAdaptiveNotificationText::get_Text
            if s.is_empty() {
                continue;
            }
            if t.title.is_empty() {
                t.title = s;
            } else {
                if !t.body.is_empty() {
                    t.body.push('\n');
                }
                t.body.push_str(&s);
            }
        }
    }
    t
}

// ---------- the thread ----------

fn log(line: &str) {
    // Diagnostics: GSHELL_NOTIFY_LOG=<file> records what the listener thread does.
    if let Ok(p) = std::env::var("GSHELL_NOTIFY_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "{} {line}", unsafe { gcore::windows::Win32::System::SystemInformation::GetTickCount() });
        }
    }
}

// Windows Notification Facility states the shell family publishes (found by watching which
// well-known states change when a toast is sent and when one is dismissed):
/// WNF_SHEL_TOAST_PUBLISHED - a toast arrived.
const WNF_TOAST_PUBLISHED: u64 = 0x0D83_063E_A3BD_0035;
/// WNF_SHEL_NOTIFICATIONS - the set of notifications in the action center changed.
const WNF_NOTIFICATIONS: u64 = 0x0D83_063E_A3BC_1035;

/// Event the WNF callback sets (it runs on a system thread-pool thread).
static CHANGED: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn wnf_changed(_name: u64, _stamp: u32, _type: *const c_void, _ctx: *mut c_void, _buf: *const c_void, _len: u32) -> i32 {
    let h = CHANGED.load(Ordering::Relaxed);
    if h != 0 {
        let _ = SetEvent(HANDLE(h as *mut _));
    }
    0
}

/// Have the system call `wnf_changed` whenever a WNF state changes. False if that is not
/// possible on this system.
unsafe fn subscribe(name: u64) -> bool {
    type Callback = unsafe extern "system" fn(u64, u32, *const c_void, *mut c_void, *const c_void, u32) -> i32;
    type Subscribe = unsafe extern "system" fn(*mut *mut c_void, u64, u32, Callback, *mut c_void, *const c_void, u32, u32) -> i32;
    let dll = w("ntdll.dll");
    let Ok(lib) = LoadLibraryW(pcw(&dll)) else { return false };
    let Some(f) = GetProcAddress(lib, PCSTR(b"RtlSubscribeWnfStateChangeNotification\0".as_ptr())) else { return false };
    let f: Subscribe = std::mem::transmute(f);
    let mut sub = std::ptr::null_mut();
    f(&mut sub, name, 0, wnf_changed, std::ptr::null_mut(), std::ptr::null(), 0, 0) >= 0
}

unsafe fn run(bar: isize, shell_mode: bool) {
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    let Some(listener) = open_listener() else {
        STATE.store(2, Ordering::Relaxed);
        log("listener unavailable (access denied or API missing): balloons only");
        return;
    };
    let (Ok(wake_ev), Ok(changed_ev)) = (CreateEventW(None, false, false, None), CreateEventW(None, false, false, None)) else {
        STATE.store(2, Ordering::Relaxed);
        return;
    };
    WAKE.store(wake_ev.0 as isize, Ordering::Relaxed);
    CHANGED.store(changed_ev.0 as isize, Ordering::Relaxed);
    // The listener's own change event needs package identity. The shell publishes WNF states
    // when a toast arrives and when the list changes: sleep on those instead.
    let force_poll = std::env::var("GSHELL_NOTIFY_POLL").is_ok(); // diagnostics
    let subscribed = !force_poll && subscribe(WNF_TOAST_PUBLISHED) && subscribe(WNF_NOTIFICATIONS);
    // With explorer running the states are known to fire. As the logon shell that is not
    // certain (explorer may be what publishes them): look every 2 s as well until a toast
    // has been announced by the trigger; from then on only the trigger wakes this thread.
    let mut proven = subscribed && !shell_mode;
    log(&format!("listening: WNF subscription = {subscribed}, polling = {}", !proven));
    STATE.store(1, Ordering::Relaxed);

    let mut known: Vec<u32> = Vec::new();
    let (mut initial, mut dirty, mut by_trigger) = (true, true, false);
    loop {
        let cmds: Vec<Cmd> = CMDS.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default();
        for c in cmds {
            match c {
                Cmd::Remove(id) => {
                    let f: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT = slot(listener.0, 13);
                    let _ = f(listener.0, id);
                    known.retain(|k| *k != id);
                }
                Cmd::Clear => {
                    let f: unsafe extern "system" fn(*mut c_void) -> HRESULT = slot(listener.0, 12);
                    let _ = f(listener.0);
                    known.clear();
                }
            }
        }
        let quiet = QUIET.load(Ordering::Relaxed);
        if dirty && !quiet {
            dirty = false;
            if let Some(all) = list(&listener) {
                let ids: Vec<u32> = all.iter().map(|(id, _)| *id).collect();
                let new: Vec<Toast> = all.iter().filter(|(id, _)| !known.contains(id)).map(|(id, un)| unsafe { describe(*id, un) }).collect();
                if initial || !new.is_empty() || ids.len() != known.len() {
                    log(&format!("query: {} toasts, {} new (woken by {})", ids.len(), new.len(), if by_trigger { "WNF" } else { "start/poll" }));
                    if by_trigger && !new.is_empty() && !initial && !proven {
                        proven = true;
                        log("the WNF trigger announces toasts here: polling stopped");
                    }
                    known = ids.clone();
                    let b = Box::into_raw(Box::new(Batch { ids, new, initial }));
                    if PostMessageW(Some(HWND(bar as *mut _)), crate::taskbar::WM_TOASTS, WPARAM(0), LPARAM(b as isize)).is_err() {
                        drop(Box::from_raw(b));
                    }
                }
                initial = false;
            } else {
                log("query failed");
            }
        }
        by_trigger = false;
        // Sleep until something happens. Polling (see above) never runs while a fullscreen
        // application is in front.
        let timeout = if proven || quiet { INFINITE } else { 2000 };
        let r = WaitForMultipleObjects(&[wake_ev, changed_ev], false, timeout);
        if r == WAIT_TIMEOUT {
            dirty = true;
        } else if r.0 == WAIT_OBJECT_0.0 + 1 {
            // A toast is published in several steps: let them finish, then look once.
            Sleep(250);
            let _ = WaitForSingleObject(changed_ev, 0);
            (dirty, by_trigger) = (true, true);
        } else if r == WAIT_FAILED {
            Sleep(2000);
        }
        // Woken by `wake_ev`: commands to run, or the fullscreen application left (`dirty`
        // then still says whether anything changed meanwhile).
    }
}

/// Start the listener thread. `bar` receives `taskbar::WM_TOASTS`.
pub fn start(bar: HWND, shell_mode: bool) {
    let bar = bar.0 as isize;
    let _ = std::thread::Builder::new().name("toasts".into()).stack_size(256 * 1024).spawn(move || unsafe { run(bar, shell_mode) });
}
