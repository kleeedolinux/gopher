//! What the updater does: ask GitHub for the latest release, download + verify + extract it,
//! swap the files of the install folder, hand the shell over. Plus the small system helpers
//! (settings in the registry, SHA-256, running shells, fullscreen test).
use std::ffi::c_void;
use std::fs;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gcore::windows::core::PWSTR;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use gcore::windows::Win32::Security::Cryptography::*;
use gcore::windows::Win32::System::Diagnostics::ToolHelp::*;
use gcore::windows::Win32::System::Registry::*;
use gcore::windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use gcore::windows::Win32::System::Threading::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow, GetWindowRect};
use gcore::{pcw, w};

use crate::i18n::tr;
use crate::net::{self, NetError};
use crate::pure;

pub const API_LATEST: &str = "https://api.github.com/repos/kleeedolinux/gopher/releases/latest";
pub const DOWNLOAD_BASE: &str = "https://github.com/kleeedolinux/gopher/releases/download";
pub const ZIP_NAME: &str = "gopher-windows-x64.zip";
const REG_KEY: &str = r"Software\Gopher\Update";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// ---------- results ----------

#[derive(Debug, Clone, PartialEq)]
pub enum Fail {
    Offline(String),
    RateLimited,
    NoRelease,
    BadAnswer(String),
    Checksum(String),
    BadPackage(String),
    Install(String),
    Busy,
    Fullscreen,
    /// No `gopher.installed` marker next to gupdate.exe: a development or hand-copied folder.
    NotInstalled,
}

impl Fail {
    /// Process exit code (0 = up to date / done, 10 = update available).
    pub fn code(&self) -> i32 {
        match self {
            Fail::Offline(_) => 2,
            Fail::RateLimited => 3,
            Fail::NoRelease => 4,
            Fail::BadAnswer(_) => 5,
            Fail::Checksum(_) => 6,
            Fail::BadPackage(_) => 7,
            Fail::Install(_) => 8,
            Fail::Busy => 9,
            Fail::Fullscreen => 11,
            Fail::NotInstalled => 12,
        }
    }
    /// Sentence for the user (translated).
    pub fn message(&self) -> &'static str {
        tr(match self {
            Fail::Offline(_) => "Could not reach the update server. Check your connection.",
            Fail::RateLimited => "The update server is busy. Try again later.",
            Fail::NoRelease => "No release was found.",
            Fail::BadAnswer(_) => "The update server sent an unexpected answer.",
            Fail::Checksum(_) => "The download is damaged (checksum mismatch). Nothing was changed.",
            Fail::BadPackage(_) => "The update package is not valid. Nothing was changed.",
            Fail::Install(_) => "The update could not be installed. Nothing was changed.",
            Fail::Busy => "Another update is already running.",
            Fail::Fullscreen => "A fullscreen app is in use. Try again later.",
            Fail::NotInstalled => "This copy was not installed by the installer; automatic updates are off",
        })
    }
    /// Technical detail for the console / log line.
    pub fn detail(&self) -> &str {
        match self {
            Fail::Offline(d) | Fail::BadAnswer(d) | Fail::Checksum(d) | Fail::BadPackage(d) | Fail::Install(d) => d,
            _ => "",
        }
    }
}

impl From<NetError> for Fail {
    fn from(e: NetError) -> Fail {
        match e {
            NetError::Offline(d) => Fail::Offline(d),
            NetError::RateLimited => Fail::RateLimited,
            NetError::NotFound => Fail::NoRelease,
            NetError::Http(c) => Fail::BadAnswer(format!("HTTP {c}")),
            NetError::Local(d) => Fail::BadAnswer(d),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Release {
    /// The tag as published ("v0.1.0").
    pub tag: String,
    /// Release notes (the release body, as plain text).
    pub notes: String,
}

impl Release {
    pub fn version(&self) -> &str {
        pure::bare(&self.tag)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Stage {
    Download,
    Install,
}

// ---------- where we are, which version ----------

/// The folder gupdate.exe is in - the only folder the updater ever writes to.
pub fn install_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

/// The file the installer (install.ps1) writes into the install folder. Without it next to
/// gupdate.exe nothing is ever replaced: a build folder or a hand-copied set of files must
/// not be overwritten by a release.
pub const MARKER: &str = "gopher.installed";

/// Was the suite in `dir` put there by the installer?
pub fn is_installed(dir: &Path) -> bool {
    dir.join(MARKER).is_file()
}

/// Version of the installed suite: version.txt next to the exe (written by an update) wins,
/// else the version this exe was built with.
pub fn installed_version(dir: &Path) -> String {
    if let Ok(t) = fs::read_to_string(dir.join("version.txt")) {
        if pure::parse_version(&t).is_some() {
            return pure::bare(t.trim_start_matches('\u{feff}')).to_string();
        }
    }
    env!("CARGO_PKG_VERSION").to_string()
}

// ---------- settings (HKCU\Software\Gopher\Update) ----------

fn reg_get(name: &str, flags: REG_ROUTINE_FLAGS, out: *mut c_void, mut size: u32) -> bool {
    let (k, n) = (w(REG_KEY), w(name));
    unsafe { RegGetValueW(HKEY_CURRENT_USER, pcw(&k), pcw(&n), flags, None, Some(out), Some(&mut size)).is_ok() }
}

fn reg_set(name: &str, kind: REG_VALUE_TYPE, data: *const c_void, size: u32) -> bool {
    let (k, n) = (w(REG_KEY), w(name));
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, pcw(&k), pcw(&n), kind.0, Some(data), size).is_ok() }
}

pub fn auto_update() -> bool {
    let mut v = 1u32;
    !reg_get("AutoUpdate", RRF_RT_REG_DWORD, &mut v as *mut u32 as *mut c_void, 4) || v != 0
}

pub fn set_auto_update(on: bool) -> bool {
    let v = on as u32;
    reg_set("AutoUpdate", REG_DWORD, &v as *const u32 as *const c_void, 4)
}

/// Unix time of the last successful automatic check (0 = never).
pub fn last_check() -> u64 {
    let mut v = 0u64;
    if reg_get("LastCheck", RRF_RT_REG_QWORD, &mut v as *mut u64 as *mut c_void, 8) {
        v
    } else {
        0
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Remember that a check happened now and what it found.
pub fn record_check(latest: &str) {
    let t = now();
    reg_set("LastCheck", REG_QWORD, &t as *const u64 as *const c_void, 8);
    let v = w(latest);
    reg_set("LatestVersion", REG_SZ, v.as_ptr() as *const c_void, (v.len() * 2) as u32);
}

// ---------- environment tests ----------

/// Is a fullscreen application in front (its window covers its whole monitor)? The desktop
/// and the shell's own windows do not count. Same rule as the shell's taskbar.
pub fn fullscreen_in_front() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        let mut name = [0u16; 64];
        let n = GetClassNameW(fg, &mut name) as usize;
        let class = String::from_utf16_lossy(&name[..n.min(64)]);
        if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd") || class.starts_with("Gopher") {
            return false;
        }
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mut r = RECT::default();
        if GetMonitorInfoW(mon, &mut mi).as_bool() && GetWindowRect(fg, &mut r).is_ok() {
            let m = mi.rcMonitor;
            return r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom;
        }
        false
    }
}

/// One updater at a time per session. The handle is kept until the process ends.
pub fn single_instance() -> Result<(), Fail> {
    let name = w("Local\\GopherUpdateRunning");
    unsafe {
        match CreateMutexW(None, true, pcw(&name)) {
            Ok(_) if GetLastError() == ERROR_ALREADY_EXISTS => Err(Fail::Busy),
            Ok(_) => Ok(()),
            Err(_) => Err(Fail::Busy),
        }
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().trim_end_matches('\\').eq_ignore_ascii_case(b.to_string_lossy().trim_end_matches('\\'))
}

/// Process ids of the gshell.exe instances started from `dir`.
pub fn shells_in(dir: &Path) -> Vec<u32> {
    procs_in(dir, "gshell.exe")
}

/// Process ids of the running `exe` (file name) instances started from `dir`.
fn procs_in(dir: &Path, exe: &str) -> Vec<u32> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..len]).eq_ignore_ascii_case(exe) {
                if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, e.th32ProcessID) {
                    let mut buf = [0u16; 1024];
                    let mut n = buf.len() as u32;
                    if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok() {
                        let path = PathBuf::from(String::from_utf16_lossy(&buf[..n as usize]));
                        if path.parent().is_some_and(|p| same_path(p, dir)) {
                            out.push(e.th32ProcessID);
                        }
                    }
                    let _ = CloseHandle(h);
                }
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// Wait until all of `pids` have exited; false when `limit` runs out first.
fn wait_exit(pids: &[u32], limit: Duration) -> bool {
    let start = std::time::Instant::now();
    for &pid in pids {
        unsafe {
            // A process we cannot open any more is gone.
            let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else { continue };
            let left = limit.saturating_sub(start.elapsed()).as_millis() as u32;
            let r = WaitForSingleObject(h, left);
            let _ = CloseHandle(h);
            if r != WAIT_OBJECT_0 {
                return false;
            }
        }
    }
    true
}

// ---------- SHA-256 (BCrypt) ----------

pub fn sha256_file(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    unsafe {
        let mut alg = BCRYPT_ALG_HANDLE::default();
        if BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_SHA256_ALGORITHM, None, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0)).is_err() {
            return None;
        }
        let mut hash = BCRYPT_HASH_HANDLE::default();
        let mut out = None;
        if BCryptCreateHash(alg, &mut hash, None, None, 0).is_ok() {
            let mut buf = vec![0u8; 256 * 1024];
            let mut good = true;
            loop {
                match file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if BCryptHashData(hash, &buf[..n], 0).is_err() {
                            good = false;
                            break;
                        }
                    }
                    Err(_) => {
                        good = false;
                        break;
                    }
                }
            }
            let mut digest = [0u8; 32];
            if good && BCryptFinishHash(hash, &mut digest, 0).is_ok() {
                out = Some(pure::hex(&digest));
            }
            let _ = BCryptDestroyHash(hash);
        }
        let _ = BCryptCloseAlgorithmProvider(alg, 0);
        out
    }
}

// ---------- helper programs ----------

fn system_dir() -> PathBuf {
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        return PathBuf::from(r"C:\Windows\System32");
    }
    PathBuf::from(String::from_utf16_lossy(&buf[..n]))
}

fn run_hidden(exe: &Path, args: &[&str]) -> bool {
    Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Unpack `zip` into the (empty) folder `dest`: Windows' own tar.exe, else PowerShell.
fn extract(zip: &Path, dest: &Path) -> bool {
    let sys = system_dir();
    let (z, d) = (zip.to_string_lossy(), dest.to_string_lossy());
    if run_hidden(&sys.join("tar.exe"), &["-xf", &z, "-C", &d]) {
        return true;
    }
    // A failed tar may have left part of the archive behind.
    let _ = fs::remove_dir_all(dest);
    if fs::create_dir_all(dest).is_err() {
        return false;
    }
    let quote = |s: &str| format!("'{}'", s.replace('\'', "''"));
    let cmd = format!("Expand-Archive -LiteralPath {} -DestinationPath {} -Force", quote(&z), quote(&d));
    run_hidden(&sys.join(r"WindowsPowerShell\v1.0\powershell.exe"), &["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &cmd])
}

fn spawn_detached(exe: &Path, args: &[&str]) -> bool {
    Command::new(exe).args(args).current_dir(exe.parent().unwrap_or(Path::new("."))).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok()
}

fn file_contains(path: &Path, needle: &[u8]) -> bool {
    fs::read(path).map(|data| data.windows(needle.len()).any(|win| win == needle)).unwrap_or(false)
}

/// Show a notification through the shell running from `dir` (nothing happens without one).
pub fn notify(dir: &Path, title: &str, text: &str) {
    if !shells_in(dir).is_empty() {
        spawn_detached(&dir.join("gshell.exe"), &["--notify-test", title, text]);
    }
}

/// After gclip.exe was replaced: restart the clipboard history that was running from `dir`
/// (`pids`). The new `gclip.exe --quit` asks the running instance to leave; once it is gone
/// the new one is started. An instance that does not leave in time is left alone (the new
/// one would refuse to start next to it anyway): it is replaced at the next sign-in.
fn restart_clip(dir: &Path, pids: &[u32]) -> bool {
    let new = dir.join("gclip.exe");
    if pids.is_empty() || !new.is_file() {
        return false;
    }
    if !spawn_detached(&new, &["--quit"]) || !wait_exit(pids, Duration::from_secs(5)) {
        return false;
    }
    spawn_detached(&new, &[])
}

/// After gshell.exe was replaced: ask the running shell (`pids`, now running from `old`) to
/// hand over and start the new one. Both versions must know `--restart`; otherwise the running
/// shell is left alone and the new one starts at the next sign-in. Returns true on a hand-over.
///
/// The contract with gshell (crates/gshell/src/main.rs `cli`, taskbar.rs `RESTART_MSG`):
/// `gshell.exe --restart` posts the registered message "GopherShellRestart" to the running
/// shell, which leaves WITHOUT starting explorer, and returns once that process has exited
/// (at most 10 s). It never starts a shell itself - that is done here.
fn restart_shell(dir: &Path, pids: &[u32], old: &Path) -> bool {
    let new = dir.join("gshell.exe");
    if pids.is_empty() || !file_contains(old, b"--restart") || !file_contains(&new, b"--restart") {
        return false;
    }
    if !spawn_detached(&new, &["--restart"]) || !wait_exit(pids, Duration::from_secs(10)) {
        return false;
    }
    // The shell is gone. Start the new one unless `--restart` already did.
    if shells_in(dir).is_empty() {
        spawn_detached(&new, &[]);
    }
    true
}

// ---------- check ----------

/// Ask GitHub for the latest published release.
pub fn check() -> Result<Release, Fail> {
    let json = net::get_text(API_LATEST)?;
    let tag = pure::json_str(&json, "tag_name").ok_or_else(|| Fail::BadAnswer("no tag_name".into()))?;
    if !pure::tag_is_safe(&tag) {
        return Err(Fail::BadAnswer(format!("unusable tag {tag:?}")));
    }
    let notes = pure::json_str(&json, "body").unwrap_or_default();
    Ok(Release { tag, notes })
}

// ---------- apply ----------

/// Remove what an earlier run left behind: the download folder and unused "*.old" files.
pub fn cleanup(dir: &Path) -> usize {
    let tmp = dir.join(".update");
    if tmp.exists() {
        let _ = fs::remove_dir_all(&tmp);
    }
    pure::clean_old(dir, &tmp)
}

/// Download, verify and install `rel` into `dir`. Either everything is replaced or nothing.
/// Ok(true) = the running shell was also handed over to the new version.
pub fn apply(dir: &Path, rel: &Release, restart: bool, progress: &mut dyn FnMut(Stage, u64, u64)) -> Result<bool, Fail> {
    // Only a folder the installer made is ever written to (never a build folder).
    if !is_installed(dir) {
        return Err(Fail::NotInstalled);
    }
    single_instance()?;
    let tmp = dir.join(".update");
    let result = apply_in(dir, &tmp, rel, restart, progress);
    let _ = fs::remove_dir_all(&tmp);
    pure::clean_old(dir, &tmp);
    result
}

fn apply_in(dir: &Path, tmp: &Path, rel: &Release, restart: bool, progress: &mut dyn FnMut(Stage, u64, u64)) -> Result<bool, Fail> {
    if !pure::tag_is_safe(&rel.tag) {
        return Err(Fail::BadAnswer(format!("unusable tag {:?}", rel.tag)));
    }
    let _ = fs::remove_dir_all(tmp);
    let unpack = tmp.join("files");
    fs::create_dir_all(&unpack).map_err(|e| Fail::Install(format!("{}: {e}", tmp.display())))?;

    // 1. checksum file, then the package itself
    progress(Stage::Download, 0, 0);
    let base = format!("{DOWNLOAD_BASE}/{}/{ZIP_NAME}", rel.tag);
    let sha_text = net::get_text(&format!("{base}.sha256"))?;
    let want = pure::parse_sha256(&sha_text).ok_or_else(|| Fail::BadAnswer("unreadable .sha256 file".into()))?;
    let zip = tmp.join(ZIP_NAME);
    {
        let mut file = fs::File::create(&zip).map_err(|e| Fail::Install(format!("{}: {e}", zip.display())))?;
        // The package is several megabytes: 15 minutes at most, each read still times out after 30 s.
        net::get(&base, Duration::from_secs(900), 512 << 20, &mut file, &mut |got, total| progress(Stage::Download, got, total))?;
        file.sync_all().map_err(|e| Fail::Install(format!("{}: {e}", zip.display())))?;
    }

    // 2. verify
    let have = sha256_file(&zip).ok_or_else(|| Fail::Install("cannot hash the download".into()))?;
    if have != want {
        return Err(Fail::Checksum(format!("expected {want}, got {have}")));
    }

    // 3. unpack and look at what we got
    progress(Stage::Install, 0, 0);
    if !extract(&zip, &unpack) {
        return Err(Fail::BadPackage("cannot unpack".into()));
    }
    let mut root = unpack.clone();
    if !root.join("gshell.exe").is_file() {
        // Tolerate a package with everything inside one folder.
        let subs: Vec<PathBuf> = fs::read_dir(&unpack).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
        match subs.as_slice() {
            [one] if one.join("gshell.exe").is_file() => root = one.clone(),
            _ => return Err(Fail::BadPackage("gshell.exe is not in the package".into())),
        }
    }
    fs::write(root.join("version.txt"), format!("{}\r\n", rel.version())).map_err(|e| Fail::Install(format!("version.txt: {e}")))?;
    let files: Vec<PathBuf> = pure::list_files(&root)
        .into_iter()
        .filter(|rel| !rel.file_name().and_then(|n| n.to_str()).is_some_and(pure::is_old_name) && !rel.starts_with(".update"))
        .collect();

    // 4. swap (all or nothing)
    // (Who is running is looked up before the swap: afterwards those processes run from
    // their set-aside "*.old" files.)
    let (shells, clips) = if restart { (shells_in(dir), procs_in(dir, "gclip.exe")) } else { (Vec::new(), Vec::new()) };
    let replaced = pure::swap_files(&root, dir, &files).map_err(Fail::Install)?;
    let was_replaced = |name: &str| replaced.iter().find(|(rel, _)| rel.to_string_lossy().eq_ignore_ascii_case(name)).map(|(_, old)| old.clone());

    // 5. restart the clipboard history, hand the shell over to the new version
    if was_replaced("gclip.exe").is_some() {
        restart_clip(dir, &clips);
    }
    if let Some(old) = was_replaced("gshell.exe") {
        return Ok(restart_shell(dir, &shells, &old));
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        // Never C: - the tests run with TMP on D:, and GUPDATE_TEST_DIR overrides.
        let base = std::env::var_os("GUPDATE_TEST_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let d = base.join(format!("gupdate-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn marker_decides_installed() {
        let d = scratch("marker");
        assert!(!is_installed(&d));
        // A folder of that name is not the installer's file.
        fs::create_dir(d.join(MARKER)).unwrap();
        assert!(!is_installed(&d));
        fs::remove_dir(d.join(MARKER)).unwrap();
        fs::write(d.join(MARKER), b"installed=2026-01-01T00:00:00\r\nsource=test\r\n").unwrap();
        assert!(is_installed(&d));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn apply_refuses_without_marker() {
        // Refused before anything is downloaded or written: no network, no ".update" folder.
        let d = scratch("refuse");
        fs::write(d.join("gshell.exe"), b"dev build").unwrap();
        let rel = Release { tag: "v99.0.0".into(), notes: String::new() };
        let mut calls = 0;
        let r = apply(&d, &rel, false, &mut |_, _, _| calls += 1);
        assert_eq!(r, Err(Fail::NotInstalled));
        assert_eq!(calls, 0);
        assert!(!d.join(".update").exists());
        assert_eq!(fs::read(d.join("gshell.exe")).unwrap(), b"dev build");
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn exit_codes_are_distinct() {
        let all = [
            Fail::Offline(String::new()),
            Fail::RateLimited,
            Fail::NoRelease,
            Fail::BadAnswer(String::new()),
            Fail::Checksum(String::new()),
            Fail::BadPackage(String::new()),
            Fail::Install(String::new()),
            Fail::Busy,
            Fail::Fullscreen,
            Fail::NotInstalled,
        ];
        let mut codes: Vec<i32> = all.iter().map(Fail::code).collect();
        // 0 = up to date / done, 1 = usage, 10 = update available: never a failure's code.
        assert!(codes.iter().all(|c| ![0, 1, 10].contains(c)));
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), all.len());
        assert_eq!(Fail::NotInstalled.code(), 12);
        assert!(!Fail::NotInstalled.message().is_empty());
    }
}
