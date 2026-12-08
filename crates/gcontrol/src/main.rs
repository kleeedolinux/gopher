//! gcontrol - the Gopher Control Center: one searchable place for the settings of the Gopher
//! suite and of Windows, and the switch between Gopher and Windows Explorer as the shell.
//!
//!   gcontrol.exe [page]              open the window on a page: gopher, system, personalization,
//!                                    network, apps, time, accounts, devices, privacy, update, access.
//!                                    A second launch activates the first window and switches page.
//!   gcontrol.exe --explorer-helper   the "Return to Gopher" notification-area icon; exists only
//!                                    while Windows Explorer is the shell (--wait: give Explorer
//!                                    30 s to start first).
//!
//! Hidden (tests): --dry-run <log> turns every change into a line in <log>; --as-explorer draws
//! and acts as if Explorer were the shell (implies dry-run); --theme dark|light; --lang en|pt;
//! --noactivate; --size WxH; --search <text>; --scroll <px>; --focus <n>; --helper-do switch|open|hide;
//! --do <n> [--opt <k>] activates the n-th focusable row (dry-run only).
#![windows_subsystem = "windows"]

mod actions;
mod fx;
mod helper;
mod i18n;
mod model;
mod pages;
mod reg;
mod shell;
mod sys;
mod ui;

use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use gcore::windows::Win32::System::DataExchange::COPYDATASTRUCT;
use gcore::windows::Win32::System::Threading::CreateMutexW;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pcw, w};

/// Hand the page over to the window of the instance that is already running.
unsafe fn activate_running(page: &str, quiet: bool) -> bool {
    let c = w(ui::CLASS);
    let Ok(h) = FindWindowW(pcw(&c), gcore::windows::core::PCWSTR::null()) else { return false };
    if h.is_invalid() {
        return false;
    }
    // Let that process take the foreground: this one was started by the user just now.
    let mut pid = 0u32;
    GetWindowThreadProcessId(h, Some(&mut pid));
    let _ = AllowSetForegroundWindow(pid);
    let mut data = w(page);
    let cds = COPYDATASTRUCT { dwData: if quiet { ui::COPY_PAGE_QUIET } else { ui::COPY_PAGE }, cbData: (data.len() * 2) as u32, lpData: data.as_mut_ptr() as *mut _ };
    let mut r = 0usize;
    SendMessageTimeoutW(h, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 2000, Some(&mut r));
    if page.is_empty() && !quiet {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
    }
    true
}

fn main() {
    let mut o = ui::Opts::default();
    let mut page_arg = String::new();
    let mut lang: Option<String> = None;
    let (mut helper_mode, mut wait, mut as_explorer, mut dry) = (false, false, false, false);
    let mut helper_do: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--explorer-helper" => helper_mode = true,
            "--wait" => wait = true,
            "--as-explorer" => as_explorer = true,
            "--dry-run" => {
                dry = true;
                fx::set_dry(&args.next().unwrap_or_default());
            }
            "--theme" => {
                o.dark = match args.next().as_deref() {
                    Some("dark") => Some(true),
                    Some("light") => Some(false),
                    _ => None,
                }
            }
            "--lang" => lang = args.next(),
            "--noactivate" => o.noactivate = true,
            "--size" => {
                let v = args.next().unwrap_or_default();
                let mut it = v.split(['x', 'X']).map(|n| n.trim().parse::<i32>().ok());
                if let (Some(Some(cx)), Some(Some(cy))) = (it.next(), it.next()) {
                    o.size = Some((cx.clamp(200, 8000), cy.clamp(200, 8000)));
                }
            }
            "--search" => o.search = args.next().unwrap_or_default(),
            "--scroll" => o.scroll = args.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            "--focus" => o.focus = args.next().and_then(|v| v.parse().ok()),
            "--helper-do" => helper_do = args.next(),
            "--do" => o.do_row = args.next().and_then(|v| v.parse().ok()),
            "--opt" => o.opt = args.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            _ if !a.starts_with("--") && page_arg.is_empty() => page_arg = a,
            _ => {}
        }
    }
    if as_explorer {
        // Pretending must never reach the real shell: without a log file the lines are dropped.
        if !dry {
            fx::set_dry("");
        }
        shell::pretend_explorer();
    }
    i18n::init(lang.as_deref());

    if helper_mode {
        helper::run(wait, helper_do.as_deref());
        return;
    }

    unsafe {
        // Test runs (dry-run) are separate instances so they never talk to the user's window.
        if !fx::dry() {
            let m = w("Local\\GopherControlCenter");
            let _mutex = CreateMutexW(None, true, pcw(&m));
            if GetLastError() == ERROR_ALREADY_EXISTS && activate_running(&page_arg, o.noactivate) {
                return;
            }
        }
        // Core Audio and the shell icon cache are COM (single-threaded apartment).
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    o.page = pages::page_by_name(&page_arg).unwrap_or(pages::P_GOPHER);
    ui::run(o);
}
