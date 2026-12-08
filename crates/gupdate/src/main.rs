//! gupdate: the Gopher suite's updater. Runs on demand and exits - nothing stays in memory.
//!
//!   gupdate.exe            same as --auto
//!   gupdate.exe --auto     what the shell runs at sign-in: at most one check a day; installs the
//!                          update (or only announces it when automatic updates are off) and
//!                          shows a notification through the running shell. Does nothing while
//!                          a fullscreen app is in front. --force skips the once-a-day limit.
//!   gupdate.exe --check    print installed / latest version. Exit 0 = up to date, 10 = update
//!                          available, anything else = error.
//!   gupdate.exe --apply    download, verify and install the latest release now (--force: even
//!                          when it is not newer). --no-restart leaves the running shell alone.
//!   gupdate.exe --ui       the update window.
//!   gupdate.exe --enable | --disable | --status     automatic updates on / off / show.
//!
//! Development folders are safe: --auto and --apply refuse with exit code 12 unless the file
//! `gopher.installed` is next to gupdate.exe. The installer (install.ps1) writes it; a build
//! folder or a hand-copied set of files does not have it. --check, --status and --ui still
//! work there (--ui says so and keeps "Update now" disabled).
//!
//! Exit codes: 0 done / up to date, 1 usage, 10 update available, 2 offline, 3 rate limited,
//! 4 no release, 5 unexpected answer, 6 checksum, 7 bad package, 8 install failed, 9 another
//! update is running, 11 fullscreen app in front, 12 not installed by the installer.
//!
//! Releases come from github.com/kleeedolinux/gopher (gopher-windows-x64.zip + .sha256).
//! Only files in the folder gupdate.exe is in are ever touched. After an update the running
//! shell is handed over to the new gshell.exe (`gshell.exe --restart`) and a clipboard history
//! (gclip.exe) that was running from that folder is restarted.
//! Settings: HKCU\Software\Gopher\Update (AutoUpdate, LastCheck, LatestVersion).
#![windows_subsystem = "windows"]

mod engine;
mod i18n;
mod net;
mod pure;
mod ui;

use std::ffi::c_void;
use std::io::Write;

use engine::{Fail, Stage};
use i18n::{tr, tr1};

const EXIT_OK: i32 = 0;
const EXIT_AVAILABLE: i32 = 10;
const EXIT_USAGE: i32 = 1;
const DAY: u64 = 24 * 60 * 60;

#[link(name = "kernel32")]
extern "system" {
    fn AttachConsole(pid: u32) -> i32;
    fn GetStdHandle(which: u32) -> *mut c_void;
    fn SetStdHandle(which: u32, handle: *mut c_void) -> i32;
}

/// A GUI-subsystem program has no console. When started from one and the output is not
/// redirected, borrow the parent's console so `gupdate --check` prints something.
fn attach_console() {
    use gcore::windows::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    unsafe {
        let cur = GetStdHandle(STD_OUTPUT_HANDLE);
        if !cur.is_null() && cur as isize != -1 {
            return; // redirected to a pipe or file
        }
        if AttachConsole(u32::MAX) == 0 {
            return;
        }
        let name = gcore::w("CONOUT$");
        if let Ok(h) = CreateFileW(gcore::pcw(&name), FILE_GENERIC_WRITE.0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, None) {
            SetStdHandle(STD_OUTPUT_HANDLE, h.0);
        }
    }
}

/// Print a line; never fails (there may be nowhere to print to).
fn say(line: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn fail(e: &Fail) -> i32 {
    let detail = e.detail();
    say(&if detail.is_empty() { format!("error: {}", e.message()) } else { format!("error: {} ({detail})", e.message()) });
    e.code()
}

fn has(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

fn value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).map(String::as_str)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    i18n::init(value(&args, "--lang"));
    let code = run(&args);
    std::process::exit(code);
}

fn run(args: &[String]) -> i32 {
    let Some(dir) = engine::install_dir() else { return EXIT_USAGE };
    let restart = !has(args, "--no-restart");
    let force = has(args, "--force");

    // Every run starts by removing what an earlier update left behind - only where updates
    // can have happened: "*.old" files in a build folder are not ours to delete.
    if engine::is_installed(&dir) {
        engine::cleanup(&dir);
    }

    if has(args, "--ui") {
        let dark = if has(args, "--dark") { true } else if has(args, "--light") { false } else { gcore::is_dark() };
        return ui::run(dir, dark, restart, !has(args, "--no-activate"));
    }
    attach_console();
    if has(args, "--enable") || has(args, "--disable") {
        let on = has(args, "--enable");
        if !engine::set_auto_update(on) {
            say("error: cannot write HKCU\\Software\\Gopher\\Update");
            return EXIT_USAGE;
        }
        say(if on { "automatic updates: on" } else { "automatic updates: off" });
        return EXIT_OK;
    }
    if has(args, "--status") {
        say(&format!("installed: {}", engine::installed_version(&dir)));
        say(&format!("automatic updates: {}", if engine::auto_update() { "on" } else { "off" }));
        if !engine::is_installed(&dir) {
            say("not installed by the installer (no gopher.installed here): updates are never applied");
        }
        match engine::last_check() {
            0 => say("last check: never"),
            t => say(&format!("last check: {} hours ago", engine::now().saturating_sub(t) / 3600)),
        }
        return EXIT_OK;
    }
    if has(args, "--help") || has(args, "-h") || has(args, "/?") {
        say("gupdate [--auto [--force]] | --check | --apply [--force] [--no-restart] | --ui | --enable | --disable | --status");
        say("--auto and --apply only work in a folder made by the installer (the file gopher.installed");
        say("next to gupdate.exe); elsewhere they change nothing and exit with code 12. --check works anywhere.");
        say("exit codes: 0 ok / up to date, 10 update available, 12 not installed by the installer, other = error");
        return EXIT_OK;
    }

    let installed = engine::installed_version(&dir);
    // Nothing is ever replaced in a folder the installer did not make (a build folder).
    let managed = engine::is_installed(&dir);

    if has(args, "--check") {
        return match engine::check() {
            Ok(rel) => {
                say(&format!("installed: {installed}"));
                say(&format!("latest: {}", rel.version()));
                if pure::is_newer(&rel.tag, &installed) {
                    say("update available");
                    EXIT_AVAILABLE
                } else {
                    say("up to date");
                    EXIT_OK
                }
            }
            Err(e) => fail(&e),
        };
    }

    let mut quiet = |_: Stage, _: u64, _: u64| {};
    if has(args, "--apply") {
        if !managed {
            return fail(&Fail::NotInstalled);
        }
        let rel = match engine::check() {
            Ok(r) => r,
            Err(e) => return fail(&e),
        };
        if !force && !pure::is_newer(&rel.tag, &installed) {
            say(&format!("up to date ({installed})"));
            return EXIT_OK;
        }
        return match engine::apply(&dir, &rel, restart, &mut quiet) {
            Ok(_) => {
                say(&format!("updated: {installed} -> {}", rel.version()));
                EXIT_OK
            }
            Err(e) => fail(&e),
        };
    }

    // ---- automatic mode ----
    if let Some(other) = args.iter().find(|a| a.starts_with('-') && !matches!(a.as_str(), "--auto" | "--force" | "--no-restart" | "--lang")) {
        say(&format!("error: unknown option {other}"));
        return EXIT_USAGE;
    }
    if !managed {
        return fail(&Fail::NotInstalled); // before any network use; nothing is recorded
    }
    if engine::fullscreen_in_front() {
        return fail(&Fail::Fullscreen); // the next trigger tries again
    }
    if !force && engine::now().saturating_sub(engine::last_check()) < DAY {
        say("checked less than a day ago");
        return EXIT_OK;
    }
    let rel = match engine::check() {
        Ok(r) => r,
        Err(e) => return fail(&e), // not recorded: the next sign-in tries again
    };
    if !pure::is_newer(&rel.tag, &installed) {
        engine::record_check(rel.version());
        say(&format!("up to date ({installed})"));
        return EXIT_OK;
    }
    if !engine::auto_update() {
        engine::record_check(rel.version());
        engine::notify(&dir, tr("Gopher update available"), &tr1("Version {} is available. Open Gopher Update to install it.", rel.version()));
        say(&format!("update available: {}", rel.version()));
        return EXIT_AVAILABLE;
    }
    match engine::apply(&dir, &rel, restart, &mut quiet) {
        Ok(restarted) => {
            engine::record_check(rel.version());
            if restarted {
                // Give the new shell a moment to come up before asking it to show the notice.
                std::thread::sleep(std::time::Duration::from_secs(4));
            }
            engine::notify(&dir, tr("Gopher updated"), &tr1("Version {} was installed.", rel.version()));
            say(&format!("updated: {installed} -> {}", rel.version()));
            EXIT_OK
        }
        Err(e) => fail(&e), // not recorded: retried at the next trigger
    }
}
