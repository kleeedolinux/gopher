//! `--register` / `--unregister`: per-user file associations for the Gopher apps (HKCU only).
//!
//! Every key created and every value written is logged in HKCU\Software\Gopher\Assoc\Registered:
//!   "C|<key>"            a key that did not exist before
//!   "V|<key>|<value>"    a value we set; data "" = it did not exist, "=<old>" = the string it replaced
//! `--unregister` undoes that log (values first, then the created keys, deepest first, and only
//! if still empty), so it removes exactly what `--register` wrote.
//! UserChoice keys (hash-protected by Windows) are only ever read, never written or deleted.
use gcore::windows::Win32::UI::Shell::{AssocQueryStringW, SHChangeNotify, ASSOCF_NONE, ASSOCSTR_EXECUTABLE, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
use gcore::{from_w, pcw, w};

use crate::reg;
use crate::types::*;

pub const ASSOC: &str = "Software\\Gopher\\Assoc";
const MANIFEST: &str = "Software\\Gopher\\Assoc\\Registered";
const CLASSES: &str = "Software\\Classes";

/// The user picked a default for `.ext` in Windows (Settings / the system "Open with" dialog).
pub fn has_user_choice(ext: &str) -> bool {
    let key = format!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts\\.{ext}\\UserChoice");
    reg::real_get(&key, "ProgId").is_some_and(|p| !p.is_empty())
}

/// True when Windows has no program for `.ext`, or only Notepad / WordPad / the "Open with" stub /
/// Media Player (it claims .ts) / a Gopher app. Only consulted for source-code extensions.
pub fn stock_or_none(ext: &str) -> bool {
    let name = effective_exe(ext);
    name.is_empty() || ["notepad.exe", "openwith.exe", "wordpad.exe", "wmplayer.exe"].contains(&name.as_str()) || APPS.iter().any(|a| a.exe == name)
}

/// Lower-case file name of the program Windows starts for `.ext` right now ("" = none).
fn effective_exe(ext: &str) -> String {
    let e = w(&format!(".{ext}"));
    let mut buf = [0u16; 520];
    let mut n = buf.len() as u32;
    let hr = unsafe { AssocQueryStringW(ASSOCF_NONE, ASSOCSTR_EXECUTABLE, pcw(&e), None, Some(gcore::windows::core::PWSTR(buf.as_mut_ptr())), &mut n) };
    if hr.is_err() {
        return String::new();
    }
    let exe = from_w(&buf).to_ascii_lowercase();
    exe.rsplit('\\').next().unwrap_or("").to_string()
}

fn present(app: usize) -> Option<String> {
    let p = gcore::sibling(APPS[app].exe);
    std::path::Path::new(&p).is_file().then_some(p)
}

struct Writer {
    log: Vec<(String, String)>,
}

impl Writer {
    fn key(&mut self, path: &str) {
        for k in reg::ensure(path) {
            self.log.push((format!("C|{k}"), String::new()));
        }
    }
    fn note(&mut self, path: &str, name: &str) {
        let entry = format!("V|{path}|{name}");
        if !self.log.iter().any(|(n, _)| *n == entry) {
            let old = reg::get(path, name).map(|v| format!("={v}")).unwrap_or_default();
            self.log.push((entry, old));
        }
    }
    fn set(&mut self, path: &str, name: &str, data: &str) {
        self.key(path);
        self.note(path, name);
        reg::set(path, name, data);
    }
    fn flag(&mut self, path: &str, name: &str) {
        self.key(path);
        self.note(path, name);
        reg::set_none(path, name);
    }
    fn command(&mut self, base: &str, verb: &str, exe: &str) {
        self.set(&format!("{base}\\shell\\{verb}\\command"), "", &format!("\"{exe}\" \"%1\""));
    }
}

pub fn register() -> String {
    unregister(false);
    let exes: Vec<Option<String>> = (0..APPS.len()).map(present).collect();
    let mut wr = Writer { log: Vec::new() };
    let paint = exes[PAINT].clone();
    let mut report = String::new();

    for (i, app) in APPS.iter().enumerate() {
        let Some(exe) = &exes[i] else {
            report.push_str(&format!("skipped {} (not found next to gopen.exe)\n", app.exe));
            continue;
        };
        // ProgID
        let pid = format!("{CLASSES}\\{}", app.progid);
        wr.set(&pid, "", app.type_name);
        wr.set(&format!("{pid}\\DefaultIcon"), "", &format!("\"{exe}\",0"));
        wr.command(&pid, "open", exe);
        wr.set(&format!("{pid}\\shell\\open"), "FriendlyAppName", app.name);
        let editor = match i {
            VIEW | PAINT => paint.as_ref(),
            NOTE => Some(exe),
            _ => None,
        };
        if let Some(ed) = editor {
            wr.command(&pid, "edit", ed);
        }
        // Applications\<exe>
        let ak = format!("{CLASSES}\\Applications\\{}", app.exe);
        wr.set(&ak, "FriendlyAppName", app.name);
        wr.command(&ak, "open", exe);
        if i == PAINT || i == NOTE {
            wr.command(&ak, "edit", exe);
        }
        // Capabilities (Settings > Default apps)
        let cap = format!("Software\\Gopher\\{}\\Capabilities", app.key);
        wr.set(&cap, "ApplicationName", app.name);
        wr.set(&cap, "ApplicationDescription", app.desc);
        wr.set("Software\\RegisteredApplications", app.name, &cap);
        for ext in supported(i) {
            wr.set(&format!("{ak}\\SupportedTypes"), &format!(".{ext}"), "");
            wr.set(&format!("{cap}\\FileAssociations"), &format!(".{ext}"), app.progid);
            wr.flag(&format!("{CLASSES}\\.{ext}\\OpenWithProgids"), app.progid);
        }
        report.push_str(&format!("registered {} ({} types) -> {}\n", app.name, supported(i).len(), exe));
    }

    // The "Edit" verb of images.
    if let Some(p) = &paint {
        wr.command(&format!("{CLASSES}\\SystemFileAssociations\\image"), "edit", p);
        for ext in PAINTABLE {
            wr.command(&format!("{CLASSES}\\SystemFileAssociations\\.{ext}"), "edit", p);
        }
    }

    // Default program per extension, unless the user already chose one in Windows.
    let mut all: Vec<&str> = Vec::new();
    for i in 0..APPS.len() {
        for e in supported(i) {
            if !all.contains(&e) {
                all.push(e);
            }
        }
    }
    let (mut defaults, mut kept_choice, mut kept_other) = (Vec::new(), Vec::new(), Vec::new());
    for ext in all {
        let Some(app) = apps_for(ext).into_iter().find(|&a| exes[a].is_some()) else { continue };
        if default_app(ext).is_none() {
            continue; // .ts: ambiguous, offered but never made the default
        }
        if has_user_choice(ext) {
            kept_choice.push(ext);
        } else if CODE.contains(&ext) && !stock_or_none(ext) {
            kept_other.push(ext);
        } else {
            wr.set(&format!("{CLASSES}\\.{ext}"), "", APPS[app].progid);
            defaults.push(ext);
        }
    }

    reg::ensure(MANIFEST);
    for (n, d) in &wr.log {
        reg::set(MANIFEST, n, d);
    }
    notify();
    let list = |v: &[&str]| v.iter().map(|e| format!(".{e}")).collect::<Vec<_>>().join(" ");
    report.push_str(&format!("default set ({}): {}\n", defaults.len(), list(&defaults)));
    report.push_str(&format!("kept, Windows UserChoice present ({}): {}\n", kept_choice.len(), list(&kept_choice)));
    report.push_str(&format!("kept, another program handles it ({}): {}\n", kept_other.len(), list(&kept_other)));
    if !reg::is_test() {
        // Windows can still prefer another program (e.g. Explorer's per-user OpenWithList history).
        let lost: Vec<&str> = defaults.iter().copied().filter(|e| !APPS.iter().any(|a| a.exe == effective_exe(e))).collect();
        report.push_str(&format!("default set but Windows still starts another program ({}): {}\n", lost.len(), list(&lost)));
    }
    report.push_str(&format!("manifest entries: {}\n", wr.log.len()));
    report
}

pub fn unregister(tell: bool) -> String {
    let log = reg::values(MANIFEST);
    let mut keys: Vec<&str> = Vec::new();
    for (name, data) in log.iter().rev() {
        if let Some(k) = name.strip_prefix("C|") {
            keys.push(k);
        } else if let Some(rest) = name.strip_prefix("V|") {
            let Some((path, value)) = rest.split_once('|') else { continue };
            match data.strip_prefix('=') {
                Some(old) => {
                    reg::set(path, value, old);
                }
                None => reg::del_value(path, value),
            }
        }
    }
    for (name, _) in &log {
        reg::del_value(MANIFEST, name);
    }
    // Deepest keys first; a key that gained foreign content since is left alone.
    keys.sort_by_key(|k| std::cmp::Reverse(k.matches('\\').count()));
    let mut left = 0;
    for k in &keys {
        if !reg::del_if_empty(k) {
            left += 1;
        }
    }
    reg::del_if_empty(MANIFEST);
    if tell && !log.is_empty() {
        notify();
    }
    format!("unregistered: {} entries undone, {} keys kept (not empty)\n", log.len(), left)
}

fn notify() {
    if !reg::is_test() {
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }
}
