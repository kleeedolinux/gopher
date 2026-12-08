//! `--open` / `--edit`: decide which program gets a file, and start it.
use std::path::Path;

use gcore::windows::core::{PCWSTR, PWSTR};
use gcore::windows::Win32::Foundation::CloseHandle;
use gcore::windows::Win32::System::Com::{CoTaskMemFree, IDataObject};
use gcore::windows::Win32::System::Threading::{CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW};
use gcore::windows::Win32::UI::Shell::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{from_pw, pcw, w};

use crate::assoc;
use crate::reg;
use crate::types::*;

#[derive(Debug, PartialEq)]
pub enum Target {
    /// Start this program with the file as its argument.
    Exe(String),
    /// A handler Windows knows by this IAssocHandler name (store apps have no exe path).
    Handler(String),
    /// Leave it to ShellExecute with this verb ("" = default verb).
    Shell(&'static str),
}

fn sibling(app: usize) -> Option<String> {
    let p = gcore::sibling(APPS[app].exe);
    Path::new(&p).is_file().then_some(p)
}

/// MPEG transport streams start with the sync byte 0x47 and repeat it every 188 bytes.
fn is_mpeg_ts(path: &str) -> bool {
    use std::io::Read;
    let mut buf = [0u8; 189];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut buf)).is_ok() && buf[0] == 0x47 && buf[188] == 0x47
}

/// The Gopher app for a file by type alone (no user choice).
pub fn builtin(path: &str, ext: &str) -> Option<usize> {
    if ext == "ts" {
        return if is_mpeg_ts(path) {
            Some(PLAY)
        } else if assoc::stock_or_none(ext) {
            Some(NOTE)
        } else {
            None
        };
    }
    let app = default_app(ext)?;
    if CODE.contains(&ext) && !assoc::stock_or_none(ext) {
        return None;
    }
    Some(app)
}

/// The Gopher-level choice the user made in our "Open with" dialog.
pub fn user_choice(ext: &str) -> Option<Target> {
    let v = reg::get(assoc::ASSOC, &format!(".{ext}")).filter(|v| !v.is_empty())?;
    if v.eq_ignore_ascii_case("windows") {
        return Some(Target::Shell("")); // "use the Windows default" (set by gcontrol)
    }
    match v.strip_prefix("handler:") {
        Some(h) => Some(Target::Handler(h.to_string())),
        None => Path::new(&v).is_file().then_some(Target::Exe(v)),
    }
}

pub fn set_user_choice(ext: &str, t: &Target) {
    let data = match t {
        Target::Exe(p) => p.clone(),
        Target::Handler(h) => format!("handler:{h}"),
        Target::Shell(_) => return,
    };
    reg::ensure(assoc::ASSOC);
    reg::set(assoc::ASSOC, &format!(".{ext}"), &data);
}

fn shell_only(path: &str, ext: &str) -> bool {
    path.contains("://") || path.to_ascii_lowercase().starts_with("shell:") || !Path::new(path).is_file() || ext.is_empty() || SHELL_ONLY.contains(&ext)
}

pub fn decide_open(path: &str) -> Target {
    let ext = ext_of(path);
    if shell_only(path, &ext) {
        return Target::Shell("");
    }
    if let Some(t) = user_choice(&ext) {
        return t;
    }
    // The default app first; if that one is not installed, any other Gopher app for the type.
    if let Some(app) = builtin(path, &ext) {
        if let Some(exe) = sibling(app).or_else(|| apps_for(&ext).into_iter().filter(|_| ext != "ts").find_map(sibling)) {
            return Target::Exe(exe);
        }
    }
    Target::Shell("")
}

pub fn decide_edit(path: &str) -> Target {
    let ext = ext_of(path);
    if shell_only(path, &ext) {
        return Target::Shell("");
    }
    if PAINTABLE.contains(&ext.as_str()) {
        if let Some(p) = sibling(PAINT) {
            return Target::Exe(p);
        }
    }
    if builtin(path, &ext) == Some(NOTE) {
        if let Some(p) = sibling(NOTE) {
            return Target::Exe(p);
        }
    }
    Target::Shell("edit")
}

fn parent(path: &str) -> String {
    Path::new(path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Start `exe "file"` in the file's folder.
pub fn launch(exe: &str, file: &str) -> bool {
    let mut cmd = w(&format!("\"{exe}\" \"{file}\""));
    let dir = w(&parent(file));
    let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        let cwd = if dir.len() > 1 { pcw(&dir) } else { PCWSTR::null() };
        if CreateProcessW(PCWSTR::null(), Some(PWSTR(cmd.as_mut_ptr())), None, None, false, PROCESS_CREATION_FLAGS(0), None, cwd, &si, &mut pi).is_ok() {
            let _ = CloseHandle(pi.hProcess);
            let _ = CloseHandle(pi.hThread);
            return true;
        }
    }
    // Needs elevation, or is not a plain executable: let the shell start it.
    gcore::shell_exec("open", exe, &format!("\"{file}\""), &parent(file))
}

/// ShellExecute return code (> 32 = started; 31 = no association).
fn shell(verb: &str, file: &str) -> isize {
    let (v, f, d) = (w(verb), w(file), w(&parent(file)));
    unsafe {
        let verb = if verb.is_empty() { PCWSTR::null() } else { pcw(&v) };
        let dir = if d.len() > 1 { pcw(&d) } else { PCWSTR::null() };
        ShellExecuteW(None, verb, pcw(&f), PCWSTR::null(), dir, SW_SHOWNORMAL).0 as isize
    }
}

pub unsafe fn handler_name(h: &IAssocHandler) -> String {
    match h.GetName() {
        Ok(p) => {
            let s = from_pw(p.0);
            CoTaskMemFree(Some(p.0 as *const _));
            s
        }
        Err(_) => String::new(),
    }
}

/// Every handler Windows lists for the file's extension.
pub unsafe fn handlers(ext: &str, filter: ASSOC_FILTER) -> Vec<IAssocHandler> {
    let mut out = Vec::new();
    let e = w(&format!(".{ext}"));
    let Ok(en) = SHAssocEnumHandlers(pcw(&e), filter) else { return out };
    loop {
        let mut one = [None];
        let mut got = 0u32;
        if en.Next(&mut one, Some(&mut got)).is_err() || got == 0 {
            break;
        }
        match one[0].take() {
            Some(h) => out.push(h),
            None => break,
        }
    }
    out
}

/// Open the file with a system handler; pumps messages briefly so an asynchronous start completes.
pub unsafe fn invoke(h: &IAssocHandler, file: &str) -> bool {
    let f = w(file);
    let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(pcw(&f), None) else { return false };
    let Ok(data) = item.BindToHandler::<_, IDataObject>(None, &BHID_DataObject) else { return false };
    if h.Invoke(&data).is_err() {
        return false;
    }
    let until = std::time::Instant::now() + std::time::Duration::from_millis(300);
    while std::time::Instant::now() < until {
        let mut m = MSG::default();
        while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        MsgWaitForMultipleObjects(None, false, 30, QS_ALLINPUT);
    }
    true
}

/// Carry out a decision. Returns false when nothing could be started.
pub unsafe fn run(t: &Target, file: &str) -> bool {
    match t {
        Target::Exe(exe) => launch(exe, file),
        Target::Handler(name) => {
            let all = handlers(&ext_of(file), ASSOC_FILTER_NONE);
            match all.iter().find(|h| handler_name(h).eq_ignore_ascii_case(name)) {
                Some(h) => invoke(h, file),
                None => false,
            }
        }
        Target::Shell(verb) => shell(verb, file) > 32,
    }
}

/// `--open`. Falls back to our chooser when Windows has no program for the type.
pub unsafe fn open(file: &str) {
    let t = decide_open(file);
    if run(&t, file) {
        return;
    }
    if t != Target::Shell("") {
        // A stale choice (program removed): the shell's own association is next.
        if shell("", file) > 32 {
            return;
        }
    }
    let ext = ext_of(file);
    if Path::new(file).is_file() && !SHELL_ONLY.contains(&ext.as_str()) {
        crate::dlg::show(file, &crate::dlg::Opts::default());
    }
}

/// `--edit`: images -> gpaint, text -> gnote, else the shell "edit" verb, else open.
pub unsafe fn edit(file: &str) {
    let t = decide_edit(file);
    if !run(&t, file) {
        open(file);
    }
}
