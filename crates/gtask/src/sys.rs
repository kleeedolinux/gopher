//! Process sampling (one NtQuerySystemInformation call per refresh) and process actions.
use crate::util::werr;
use gcore::windows::core::{BOOL, PCWSTR, PWSTR};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Security::*;
use gcore::windows::Win32::System::ProcessStatus::EmptyWorkingSet;
use gcore::windows::Win32::System::Threading::*;
use std::ffi::c_void;
use std::time::Instant;

#[link(name = "ntdll", kind = "raw-dylib")]
extern "system" {
    pub fn NtQuerySystemInformation(class: u32, buf: *mut c_void, len: u32, ret: *mut u32) -> i32;
    fn NtSuspendProcess(h: HANDLE) -> i32;
    fn NtResumeProcess(h: HANDLE) -> i32;
    fn NtSetInformationProcess(h: HANDLE, class: u32, info: *const c_void, len: u32) -> i32;
}

const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC0000004u32 as i32;

/// SYSTEM_PROCESS_INFORMATION (x64), 256 bytes, followed by the thread array.
#[repr(C)]
struct Spi {
    next: u32,
    threads: u32,
    ws_private: i64,
    hard_faults: u32,
    thr_hwm: u32,
    cycle: u64,
    create: i64,
    user: i64,
    kernel: i64,
    name_len: u16,
    name_max: u16,
    name_buf: *const u16,
    base_prio: i32,
    pid: usize,
    ppid: usize,
    handles: u32,
    session: u32,
    key: usize,
    peak_vsize: usize,
    vsize: usize,
    page_faults: u32,
    peak_ws: usize,
    ws: usize,
    quota: [usize; 4],
    pagefile: usize,
    peak_pagefile: usize,
    private: usize,
    read_ops: i64,
    write_ops: i64,
    other_ops: i64,
    read_bytes: i64,
    write_bytes: i64,
    other_bytes: i64,
}

const SPI_SIZE: usize = 256;
const THREAD_SIZE: usize = 80;
const _: () = assert!(std::mem::size_of::<Spi>() == SPI_SIZE);

#[derive(Default)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub create: i64,
    pub name: String,
    pub lname: String,
    pub path: String,
    pub user: String,
    pub cpu_time: i64,
    pub cpu: f32,
    pub mem: u64,
    pub io_total: u64,
    pub io: f64,
    pub threads: u32,
    pub suspended: bool,
    /// Windows component (session 0 / critical / pseudo process): shown under "Windows processes".
    pub system: bool,
    /// Hash of the lower-cased image path (or name): processes of one app share it.
    pub gid: u64,
}

/// FNV-1a over the lower-cased text.
pub fn group_id(s: &str) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for b in s.bytes() {
        h = (h ^ b.to_ascii_lowercase() as u64).wrapping_mul(0x100000001b3);
    }
    h
}

/// Session-0 or core session processes that live in the Windows directory count as Windows processes.
pub fn is_system(pid: u32, session: u32, critical: bool, lname: &str, path: &str, windir: &str) -> bool {
    // No image path = we may not even query it: a protected or system-owned process.
    if pid <= 4 || critical || path.is_empty() {
        return true;
    }
    let in_win = path.len() >= windir.len() && path.is_char_boundary(windir.len()) && path[..windir.len()].eq_ignore_ascii_case(windir);
    if session == 0 {
        return in_win;
    }
    in_win && matches!(lname, "dwm.exe" | "winlogon.exe" | "csrss.exe" | "sihost.exe" | "fontdrvhost.exe")
}

pub struct Sampler {
    buf: Vec<u64>,
    last: Option<Instant>,
    sids: Vec<(Vec<u8>, String)>,
    windir: String,
    pub ncpu: u32,
    /// Sorted by pid.
    pub procs: Vec<Proc>,
    pub cpu_total: f32,
    pub total_threads: u32,
    pub total_handles: u32,
}

impl Sampler {
    pub fn new() -> Sampler {
        let mut si = gcore::windows::Win32::System::SystemInformation::SYSTEM_INFO::default();
        unsafe { gcore::windows::Win32::System::SystemInformation::GetSystemInfo(&mut si) };
        Sampler {
            buf: vec![0u64; 64 * 1024],
            last: None,
            sids: Vec::new(),
            windir: std::env::var("SystemRoot").unwrap_or_else(|_| String::from(r"C:\Windows")) + r"\",
            ncpu: si.dwNumberOfProcessors.max(1),
            procs: Vec::new(),
            cpu_total: 0.0,
            total_threads: 0,
            total_handles: 0,
        }
    }

    /// Re-read the process list. Returns false if the system call failed (old data is kept).
    pub fn refresh(&mut self) -> bool {
        unsafe {
            let mut tries = 0;
            loop {
                let mut need = 0u32;
                let st = NtQuerySystemInformation(5, self.buf.as_mut_ptr() as *mut c_void, (self.buf.len() * 8) as u32, &mut need);
                if st == 0 {
                    break;
                }
                tries += 1;
                if st != STATUS_INFO_LENGTH_MISMATCH || tries > 8 {
                    return false;
                }
                let want = (need as usize + 128 * 1024) / 8;
                let n = want.max(self.buf.len() * 2);
                self.buf.resize(n, 0);
            }
            let now = Instant::now();
            let dt = self.last.map(|l| now.duration_since(l).as_secs_f64()).unwrap_or(0.0);
            self.last = Some(now);
            let cpu_div = dt * 1e7 * self.ncpu as f64;

            let mut old = std::mem::take(&mut self.procs);
            let mut new: Vec<Proc> = Vec::with_capacity(old.len() + 16);
            let base = self.buf.as_ptr() as *const u8;
            let limit = self.buf.len() * 8;
            let mut off = 0usize;
            let mut idle = 0.0f32;
            let (mut threads, mut handles) = (0u32, 0u32);
            loop {
                if off + SPI_SIZE > limit {
                    break;
                }
                let raw = base.add(off);
                let p = &*(raw as *const Spi);
                let pid = p.pid as u32;
                threads += p.threads;
                handles += p.handles;
                let cpu_time = p.kernel.wrapping_add(p.user);
                let io_total = (p.read_bytes as u64).wrapping_add(p.write_bytes as u64);
                let mut q = Proc {
                    pid,
                    ppid: p.ppid as u32,
                    create: p.create,
                    cpu_time,
                    mem: p.ws_private.max(0) as u64,
                    io_total,
                    threads: p.threads,
                    ..Default::default()
                };
                // Suspended = every thread is Waiting(5) with wait reason Suspended(5).
                let nthreads = p.threads as usize;
                if nthreads > 0 && off + SPI_SIZE + nthreads * THREAD_SIZE <= limit {
                    let mut all = true;
                    for t in 0..nthreads {
                        let th = raw.add(SPI_SIZE + t * THREAD_SIZE);
                        let state = *(th.add(68) as *const u32);
                        let reason = *(th.add(72) as *const u32);
                        if state != 5 || reason != 5 {
                            all = false;
                            break;
                        }
                    }
                    q.suspended = all;
                }
                let prev = old.binary_search_by_key(&pid, |o| o.pid).ok().filter(|&i| old[i].create == p.create);
                if let Some(i) = prev {
                    let o = &mut old[i];
                    q.name = std::mem::take(&mut o.name);
                    q.lname = std::mem::take(&mut o.lname);
                    q.path = std::mem::take(&mut o.path);
                    q.user = std::mem::take(&mut o.user);
                    q.system = o.system;
                    q.gid = o.gid;
                    if dt > 0.0 {
                        q.cpu = ((cpu_time - o.cpu_time).max(0) as f64 / cpu_div * 100.0) as f32;
                        q.io = io_total.saturating_sub(o.io_total) as f64 / dt;
                    }
                } else {
                    q.name = if pid == 0 {
                        "System Idle Process".to_string()
                    } else if p.name_buf.is_null() || p.name_len == 0 {
                        "System".to_string()
                    } else {
                        String::from_utf16_lossy(std::slice::from_raw_parts(p.name_buf, p.name_len as usize / 2))
                    };
                    q.lname = q.name.to_lowercase();
                    let mut critical = false;
                    if pid == 0 || pid == 4 {
                        q.user = "SYSTEM".to_string();
                    } else {
                        let (path, user, crit) = self.probe(pid);
                        q.path = path;
                        q.user = user;
                        critical = crit;
                    }
                    q.system = is_system(pid, p.session, critical, &q.lname, &q.path, &self.windir);
                    q.gid = group_id(if q.path.is_empty() { &q.name } else { &q.path });
                }
                if pid == 0 {
                    idle = q.cpu;
                }
                new.push(q);
                if p.next == 0 {
                    break;
                }
                off += p.next as usize;
            }
            new.sort_unstable_by_key(|p| p.pid);
            self.procs = new;
            self.total_threads = threads;
            self.total_handles = handles;
            if dt > 0.0 {
                self.cpu_total = (100.0 - idle).clamp(0.0, 100.0);
            }
            true
        }
    }

    /// Image path, user name and critical flag of a process; empty when access is denied.
    unsafe fn probe(&mut self, pid: u32) -> (String, String, bool) {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return (String::new(), String::new(), false);
        };
        let mut crit = BOOL(0);
        let _ = IsProcessCritical(h, &mut crit);
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let path = if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok() {
            String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())])
        } else {
            String::new()
        };
        let user = self.user_of(h);
        let _ = CloseHandle(h);
        (path, user, crit.as_bool())
    }

    unsafe fn user_of(&mut self, h: HANDLE) -> String {
        let mut tok = HANDLE::default();
        if OpenProcessToken(h, TOKEN_QUERY, &mut tok).is_err() {
            return String::new();
        }
        let mut buf = [0u64; 32];
        let mut ret = 0u32;
        let ok = GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr() as *mut c_void), 256, &mut ret).is_ok();
        let _ = CloseHandle(tok);
        if !ok {
            return String::new();
        }
        let sid = (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid;
        let len = GetLengthSid(sid) as usize;
        if len == 0 || len > 128 {
            return String::new();
        }
        let bytes = std::slice::from_raw_parts(sid.0 as *const u8, len);
        if let Some((_, name)) = self.sids.iter().find(|(b, _)| b.as_slice() == bytes) {
            return name.clone();
        }
        let mut name = [0u16; 256];
        let mut dom = [0u16; 256];
        let (mut nl, mut dl) = (256u32, 256u32);
        let mut use_ = SID_NAME_USE::default();
        let s = if LookupAccountSidW(PCWSTR::null(), sid, Some(PWSTR(name.as_mut_ptr())), &mut nl, Some(PWSTR(dom.as_mut_ptr())), &mut dl, &mut use_).is_ok() {
            gcore::from_w(&name)
        } else {
            String::new()
        };
        self.sids.push((bytes.to_vec(), s.clone()));
        s
    }

    pub fn find(&self, pid: u32) -> Option<&Proc> {
        self.procs.binary_search_by_key(&pid, |p| p.pid).ok().map(|i| &self.procs[i])
    }

    /// `pid` followed by all of its descendants (parent links checked against creation time).
    pub fn tree(&self, pid: u32) -> Vec<u32> {
        let mut out = vec![pid];
        let mut i = 0;
        while i < out.len() {
            let parent = out[i];
            let pcreate = self.find(parent).map(|p| p.create).unwrap_or(0);
            for p in &self.procs {
                if p.ppid == parent && p.pid != 0 && p.create >= pcreate && !out.contains(&p.pid) {
                    out.push(p.pid);
                }
            }
            i += 1;
        }
        out
    }
}

// ---------- actions ----------

fn with_proc<T>(pid: u32, access: PROCESS_ACCESS_RIGHTS, f: impl FnOnce(HANDLE) -> Result<T, u32>) -> Result<T, u32> {
    unsafe {
        let h = OpenProcess(access, false, pid).map_err(|e| werr(&e))?;
        let r = f(h);
        let _ = CloseHandle(h);
        r
    }
}

fn nt(status: i32) -> Result<(), u32> {
    if status >= 0 {
        Ok(())
    } else if status as u32 == 0xC0000022 {
        Err(5)
    } else {
        Err(31) // ERROR_GEN_FAILURE
    }
}

pub fn kill(pid: u32) -> Result<(), u32> {
    with_proc(pid, PROCESS_TERMINATE, |h| unsafe { TerminateProcess(h, 1).map_err(|e| werr(&e)) })
}

pub fn suspend(pid: u32, suspend: bool) -> Result<(), u32> {
    with_proc(pid, PROCESS_SUSPEND_RESUME, |h| unsafe { nt(if suspend { NtSuspendProcess(h) } else { NtResumeProcess(h) }) })
}

pub fn set_priority(pid: u32, class: PROCESS_CREATION_FLAGS) -> Result<(), u32> {
    with_proc(pid, PROCESS_SET_INFORMATION, |h| unsafe { SetPriorityClass(h, class).map_err(|e| werr(&e)) })
}

pub fn get_priority(pid: u32) -> u32 {
    with_proc(pid, PROCESS_QUERY_LIMITED_INFORMATION, |h| Ok(unsafe { GetPriorityClass(h) })).unwrap_or(0)
}

/// Idle CPU priority plus very low I/O priority and low memory priority.
pub fn background(pid: u32) -> Result<(), u32> {
    with_proc(pid, PROCESS_SET_INFORMATION, |h| unsafe {
        SetPriorityClass(h, IDLE_PRIORITY_CLASS).map_err(|e| werr(&e))?;
        let io: u32 = 0; // IoPriorityVeryLow
        let _ = NtSetInformationProcess(h, 33, &io as *const u32 as *const c_void, 4);
        let page: u32 = 1; // MEMORY_PRIORITY_VERY_LOW
        let _ = NtSetInformationProcess(h, 39, &page as *const u32 as *const c_void, 4);
        Ok(())
    })
}

/// True when terminating the process would bring the system down.
pub fn is_critical(pid: u32) -> bool {
    if pid == 4 {
        return true;
    }
    with_proc(pid, PROCESS_QUERY_LIMITED_INFORMATION, |h| unsafe {
        let mut c = BOOL(0);
        let _ = IsProcessCritical(h, &mut c);
        Ok(c.as_bool())
    })
    .unwrap_or(false)
}

/// EmptyWorkingSet on every process we may open. Returns how many were trimmed.
pub fn trim_all(procs: &[Proc]) -> u32 {
    let mut n = 0;
    for p in procs {
        if p.pid <= 4 {
            continue;
        }
        let ok = with_proc(p.pid, PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION, |h| unsafe { EmptyWorkingSet(h).map_err(|e| werr(&e)) });
        if ok.is_ok() {
            n += 1;
        }
    }
    n
}

/// Give back our own start-up-only pages (shell and theme initialisation); what is still
/// needed faults back in cheaply. Keeps the steady working set small.
pub fn trim_self() {
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
    }
}

pub fn is_elevated() -> bool {
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut el = TOKEN_ELEVATION::default();
        let mut ret = 0u32;
        let ok = GetTokenInformation(tok, TokenElevation, Some(&mut el as *mut _ as *mut c_void), 4, &mut ret).is_ok();
        let _ = CloseHandle(tok);
        ok && el.TokenIsElevated != 0
    }
}

// ---------- top-level windows (for the "Apps" section) ----------

pub struct Win {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    pub hung: bool,
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lp: LPARAM) -> BOOL {
    use gcore::windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use gcore::windows::Win32::UI::WindowsAndMessaging::*;
    let out = &mut *(lp.0 as *mut Vec<Win>);
    // Same rule as a taskbar: visible, unowned, not a tool window, titled, not cloaked.
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    if GetWindow(hwnd, GW_OWNER).map(|o| !o.is_invalid()).unwrap_or(false) {
        return BOOL(1);
    }
    if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
        return BOOL(1);
    }
    let mut buf = [0u16; 200];
    let n = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
    if n == 0 {
        return BOOL(1);
    }
    let mut cloaked = 0u32;
    let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4);
    if cloaked != 0 {
        return BOOL(1);
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    out.push(Win { hwnd: hwnd.0 as isize, pid, title: String::from_utf16_lossy(&buf[..n.min(buf.len())]), hung: IsHungAppWindow(hwnd).as_bool() });
    BOOL(1)
}

/// Taskbar-style windows of the desktop, in z-order.
pub fn windows() -> Vec<Win> {
    let mut v: Vec<Win> = Vec::new();
    unsafe {
        let _ = gcore::windows::Win32::UI::WindowsAndMessaging::EnumWindows(Some(enum_proc), LPARAM(&mut v as *mut Vec<Win> as isize));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grouping_id_ignores_case() {
        assert_eq!(group_id(r"C:\Apps\Foo.EXE"), group_id(r"c:\apps\foo.exe"));
        assert_ne!(group_id("a.exe"), group_id("b.exe"));
    }

    #[test]
    fn system_classification() {
        let wd = r"C:\Windows\";
        assert!(is_system(4, 0, false, "system", "", wd));
        assert!(is_system(900, 0, false, "svchost.exe", r"c:\windows\System32\svchost.exe", wd));
        assert!(is_system(900, 0, false, "registry", "", wd));
        assert!(is_system(900, 1, true, "x.exe", r"D:\x.exe", wd));
        assert!(is_system(900, 1, false, "dwm.exe", r"C:\Windows\System32\dwm.exe", wd));
        assert!(!is_system(900, 0, false, "steamservice.exe", r"C:\Program Files (x86)\Steam\bin\steamservice.exe", wd));
        assert!(!is_system(900, 1, false, "notepad.exe", r"C:\Windows\System32\notepad.exe", wd));
        assert!(!is_system(900, 1, false, "dwm.exe", r"D:\fake\dwm.exe", wd));
        assert!(!is_system(900, 1, false, "é.exe", "é", wd));
        assert!(is_system(900, 1, false, "dwm.exe", "", wd));
    }
}
