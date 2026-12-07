//! Services tab: enumerate via the SCM, start / stop / restart.
use crate::util::werr;
use gcore::windows::core::PCWSTR;
use gcore::windows::Win32::Foundation::ERROR_MORE_DATA;
use gcore::windows::Win32::System::Services::*;
use gcore::{pcw, w};

pub struct Service {
    pub name: String,
    pub display: String,
    pub state: u32,
    pub pid: u32,
}

pub fn state_name(s: u32) -> &'static str {
    match s {
        1 => "Stopped",
        2 => "Starting",
        3 => "Stopping",
        4 => "Running",
        5 => "Resuming",
        6 => "Pausing",
        7 => "Paused",
        _ => "",
    }
}

pub fn load() -> Vec<Service> {
    let mut out = Vec::new();
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ENUMERATE_SERVICE) else {
            return out;
        };
        let mut buf = vec![0u64; 32 * 1024]; // 256 KB, the per-call maximum
        let mut resume = 0u32;
        for _ in 0..64 {
            let (mut need, mut count) = (0u32, 0u32);
            let bytes = std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8);
            let r = EnumServicesStatusExW(scm, SC_ENUM_PROCESS_INFO, SERVICE_WIN32, SERVICE_STATE_ALL, Some(bytes), &mut need, &mut count, Some(&mut resume), PCWSTR::null());
            let more = match &r {
                Ok(()) => false,
                Err(e) if werr(e) == ERROR_MORE_DATA.0 => true,
                Err(_) => break,
            };
            let items = std::slice::from_raw_parts(buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW, count as usize);
            for it in items {
                out.push(Service {
                    name: gcore::from_pw(it.lpServiceName.0),
                    display: gcore::from_pw(it.lpDisplayName.0),
                    state: it.ServiceStatusProcess.dwCurrentState.0,
                    pid: it.ServiceStatusProcess.dwProcessId,
                });
            }
            if !more {
                break;
            }
        }
        let _ = CloseServiceHandle(scm);
    }
    out
}

pub const START: u8 = 0;
pub const STOP: u8 = 1;
pub const RESTART: u8 = 2;

/// Blocking service control; run it off the UI thread. Returns 0 or a Win32 error code.
pub fn control(name: &str, action: u8) -> u32 {
    unsafe {
        let scm = match OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) {
            Ok(h) => h,
            Err(e) => return werr(&e),
        };
        let n = w(name);
        let svc = match OpenServiceW(scm, pcw(&n), SERVICE_START | SERVICE_STOP | SERVICE_QUERY_STATUS) {
            Ok(h) => h,
            Err(e) => {
                let _ = CloseServiceHandle(scm);
                return werr(&e);
            }
        };
        let mut code = 0u32;
        let mut st = SERVICE_STATUS::default();
        if action == STOP || action == RESTART {
            if let Err(e) = ControlService(svc, SERVICE_CONTROL_STOP, &mut st) {
                let c = werr(&e);
                // 1062 = not started: fine for a restart.
                if !(action == RESTART && c == 1062) {
                    code = c;
                }
            }
            if code == 0 && action == RESTART {
                for _ in 0..75 {
                    if QueryServiceStatus(svc, &mut st).is_err() || st.dwCurrentState == SERVICE_STOPPED {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
        }
        if code == 0 && (action == START || action == RESTART) {
            if let Err(e) = StartServiceW(svc, None) {
                code = werr(&e);
            }
        }
        let _ = CloseServiceHandle(svc);
        let _ = CloseServiceHandle(scm);
        code
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn states() {
        assert_eq!(super::state_name(4), "Running");
        assert_eq!(super::state_name(1), "Stopped");
        assert_eq!(super::state_name(99), "");
    }
}
