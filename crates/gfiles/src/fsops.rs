//! File-system side of gfiles: enumeration thread, change watcher, clipboard, file operations, formatting.
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};

use gcore::windows::core::PCWSTR;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Globalization::*;
use gcore::windows::Win32::Storage::FileSystem::*;
use gcore::windows::Win32::System::DataExchange::*;
use gcore::windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use gcore::windows::Win32::System::Memory::*;
use gcore::windows::Win32::System::Threading::*;
use gcore::windows::Win32::System::Time::*;
use gcore::windows::Win32::UI::Shell::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{from_w, pcw, w};

pub const WM_LISTING: u32 = WM_APP + 1;
pub const WM_CHANGED: u32 = WM_APP + 2;
pub const WM_TREEKIDS: u32 = WM_APP + 6;
pub const WM_FOUND: u32 = WM_APP + 7;

/// The virtual root ("This PC"): parent of every drive and UNC share.
pub const PC: &str = "::PC";

pub const A_RO: u32 = 0x1;
pub const A_HIDDEN: u32 = 0x2;
pub const A_SYSTEM: u32 = 0x4;
pub const A_DIR: u32 = 0x10;
pub const A_REPARSE: u32 = 0x400;

pub const OP_MOVE: u32 = 1;
pub const OP_COPY: u32 = 2;
pub const OP_DELETE: u32 = 3;
pub const OP_RENAME: u32 = 4;
pub const OPF_RENAMEONCOLLISION: u32 = 0x8;
pub const OPF_ALLOWUNDO: u32 = 0x40;
pub const OPF_WANTNUKEWARNING: u32 = 0x4000;

/// Latest listing generation; enumeration threads abort when they are stale.
pub static GEN: AtomicU32 = AtomicU32::new(0);
/// Latest recursive-search generation.
pub static SGEN: AtomicU32 = AtomicU32::new(0);

/// One directory entry, 32 bytes. The name lives NUL-terminated in the shared pool.
pub struct Entry {
    pub size: u64,
    pub mtime: u64,
    pub name: u32,
    pub attr: u32,
    pub icon: i32,
    pub len: u16,
    pub ext: u16,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.attr & A_DIR != 0
    }
}

pub struct Listing {
    pub gen: u32,
    pub path: String,
    pub entries: Vec<Entry>,
    pub names: Vec<u16>,
    pub err: u32,
}

// ---------- paths ----------

/// Path as NUL-terminated UTF-16, with the \\?\ prefix when it is too long for plain Win32.
pub fn wpath(p: &str) -> Vec<u16> {
    if p.len() >= 240 && !p.starts_with("\\\\?\\") {
        if let Some(rest) = p.strip_prefix("\\\\") {
            return w(&format!("\\\\?\\UNC\\{rest}"));
        }
        return w(&format!("\\\\?\\{p}"));
    }
    w(p)
}

pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('\\') {
        format!("{dir}{name}")
    } else {
        format!("{dir}\\{name}")
    }
}

pub fn is_pc(p: &str) -> bool {
    p == PC
}

/// Parent folder. Drive roots and UNC shares hang under the virtual root; the virtual root has none.
pub fn parent(p: &str) -> Option<String> {
    if is_pc(p) || p.is_empty() {
        return None;
    }
    if p.len() <= 3 {
        return Some(PC.to_string());
    }
    if let Some(rest) = p.strip_prefix("\\\\") {
        if rest.split('\\').filter(|s| !s.is_empty()).count() <= 2 {
            return Some(PC.to_string());
        }
    }
    let i = p.rfind('\\')?;
    let par = &p[..i];
    if par.len() == 2 && par.ends_with(':') {
        Some(format!("{par}\\"))
    } else if par.is_empty() {
        None
    } else {
        Some(par.to_string())
    }
}

pub fn eq_ci(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.to_lowercase() == b.to_lowercase()
}

/// True when `path` is `base` or lies below it.
pub fn is_under(path: &str, base: &str) -> bool {
    if base.is_empty() || path.len() < base.len() || !path.is_char_boundary(base.len()) {
        return false;
    }
    if !eq_ci(&path[..base.len()], base) {
        return false;
    }
    path.len() == base.len() || base.ends_with('\\') || path[base.len()..].starts_with('\\')
}

pub fn leaf(p: &str) -> &str {
    match p.rfind('\\') {
        Some(i) if i + 1 < p.len() => &p[i + 1..],
        _ => p,
    }
}

pub fn attrs(p: &str) -> Option<u32> {
    let wp = wpath(p);
    let a = unsafe { GetFileAttributesW(pcw(&wp)) };
    if a == u32::MAX {
        None
    } else {
        Some(a)
    }
}

/// User input -> absolute path: trims, strips quotes, expands %VARS%, normalizes separators.
pub fn resolve(input: &str) -> String {
    let s = input.trim().trim_matches('"').trim().replace('/', "\\");
    if s.is_empty() {
        return s;
    }
    let src = w(&s);
    let mut buf = vec![0u16; 1024];
    let mut s = unsafe {
        let mut n = ExpandEnvironmentStringsW(pcw(&src), Some(&mut buf)) as usize;
        if n > buf.len() {
            buf = vec![0u16; n + 1];
            n = ExpandEnvironmentStringsW(pcw(&src), Some(&mut buf)) as usize;
        }
        if n == 0 || n > buf.len() {
            s
        } else {
            from_w(&buf)
        }
    };
    if s.len() == 2 && s.ends_with(':') {
        s.push('\\');
    }
    let src = w(&s);
    let mut buf = vec![0u16; 1024];
    unsafe {
        let mut n = GetFullPathNameW(pcw(&src), Some(&mut buf), None) as usize;
        if n > buf.len() {
            buf = vec![0u16; n + 1];
            n = GetFullPathNameW(pcw(&src), Some(&mut buf), None) as usize;
        }
        if n != 0 && n <= buf.len() {
            s = from_w(&buf);
        }
    }
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    s
}

// ---------- enumeration ----------

fn enumerate(path: &str, gen: u32) -> Option<Listing> {
    let mut pat = wpath(path);
    pat.pop();
    if pat.last() != Some(&(b'\\' as u16)) {
        pat.push(b'\\' as u16);
    }
    pat.push(b'*' as u16);
    pat.push(0);
    let mut l = Listing { gen, path: path.to_string(), entries: Vec::new(), names: Vec::new(), err: 0 };
    unsafe {
        let mut fd = WIN32_FIND_DATAW::default();
        let h = FindFirstFileExW(
            PCWSTR(pat.as_ptr()),
            FindExInfoBasic,
            &mut fd as *mut _ as *mut c_void,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        );
        let h = match h {
            Ok(h) => h,
            Err(e) => {
                let code = (e.code().0 as u32) & 0xffff;
                // 2 / 18: nothing there (root of an empty volume) - not an error.
                l.err = if code == 2 || code == 18 { 0 } else { code.max(1) };
                return Some(l);
            }
        };
        let mut n = 0u32;
        loop {
            let name = &fd.cFileName;
            let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            let dot = b'.' as u16;
            let skip = len == 0 || (len == 1 && name[0] == dot) || (len == 2 && name[0] == dot && name[1] == dot);
            if !skip {
                let off = l.names.len() as u32;
                l.names.extend_from_slice(&name[..len]);
                l.names.push(0);
                l.entries.push(Entry {
                    size: (fd.nFileSizeHigh as u64) << 32 | fd.nFileSizeLow as u64,
                    mtime: (fd.ftLastWriteTime.dwHighDateTime as u64) << 32 | fd.ftLastWriteTime.dwLowDateTime as u64,
                    name: off,
                    attr: fd.dwFileAttributes,
                    icon: -1,
                    len: len as u16,
                    ext: u16::MAX,
                });
            }
            n += 1;
            if n & 0xfff == 0 && GEN.load(Ordering::Relaxed) != gen {
                let _ = FindClose(h);
                return None;
            }
            if FindNextFileW(h, &mut fd).is_err() {
                break;
            }
        }
        let _ = FindClose(h);
        // Folders first, then Explorer's natural name order. Done here so the UI thread never sorts by name.
        let p = l.names.as_ptr();
        l.entries.sort_unstable_by(|a, b| {
            b.is_dir()
                .cmp(&a.is_dir())
                .then_with(|| StrCmpLogicalW(PCWSTR(p.add(a.name as usize)), PCWSTR(p.add(b.name as usize))).cmp(&0))
        });
    }
    l.entries.shrink_to_fit();
    l.names.shrink_to_fit();
    Some(l)
}

/// Enumerate `path` on a worker thread; the result arrives as WM_LISTING (lParam = Box<Listing>).
pub fn spawn_list(hwnd: HWND, path: String, gen: u32) {
    let hw = hwnd.0 as isize;
    std::thread::spawn(move || {
        if let Some(l) = enumerate(&path, gen) {
            let b = Box::into_raw(Box::new(l));
            unsafe {
                if PostMessageW(Some(HWND(hw as *mut c_void)), WM_LISTING, WPARAM(gen as usize), LPARAM(b as isize)).is_err() {
                    drop(Box::from_raw(b));
                }
            }
        }
    });
}

// ---------- change watcher ----------

/// Watch `path`; posts WM_CHANGED (wParam = gen) at most every ~400 ms. Returns the stop-event handle (0 on failure).
pub fn spawn_watch(hwnd: HWND, path: &str, gen: u32) -> isize {
    let ev = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
        Ok(e) => e.0 as isize,
        Err(_) => return 0,
    };
    let (hw, wp) = (hwnd.0 as isize, wpath(path));
    std::thread::spawn(move || unsafe {
        let ev = HANDLE(ev as *mut c_void);
        let flags = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_LAST_WRITE
            | FILE_NOTIFY_CHANGE_ATTRIBUTES;
        match FindFirstChangeNotificationW(PCWSTR(wp.as_ptr()), false, flags) {
            Ok(ch) if !ch.is_invalid() => {
                loop {
                    if WaitForMultipleObjects(&[ev, ch], false, INFINITE).0 != 1 {
                        break;
                    }
                    let _ = PostMessageW(Some(HWND(hw as *mut c_void)), WM_CHANGED, WPARAM(gen as usize), LPARAM(0));
                    if WaitForSingleObject(ev, 400).0 != 258 {
                        break;
                    }
                    if FindNextChangeNotification(ch).is_err() {
                        WaitForSingleObject(ev, INFINITE);
                        break;
                    }
                }
                let _ = FindCloseChangeNotification(ch);
            }
            _ => {
                WaitForSingleObject(ev, INFINITE);
            }
        }
        let _ = CloseHandle(ev);
    });
    ev
}

/// Signal a watcher to exit. The watcher thread owns and closes the handle.
pub fn stop_watch(ev: isize) {
    if ev != 0 {
        unsafe {
            let _ = SetEvent(HANDLE(ev as *mut c_void));
        }
    }
}

// ---------- formatting ----------

/// Thousands and decimal separators of the user's locale (pt-BR: '.' and ',').
static SEP_T: AtomicU32 = AtomicU32::new(',' as u32);
static SEP_D: AtomicU32 = AtomicU32::new('.' as u32);

pub fn init_locale() {
    // LOCALE_STHOUSAND = 0xF, LOCALE_SDECIMAL = 0xE.
    for (lc, slot) in [(0xFu32, &SEP_T), (0xEu32, &SEP_D)] {
        let mut b = [0u16; 8];
        let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), lc, Some(&mut b)) };
        if n > 1 {
            // A non-breaking space (fr, pt-PT) would look odd in a narrow column: use a plain one.
            let c = if b[0] == 0xA0 || b[0] == 0x202F { ' ' as u32 } else { b[0] as u32 };
            slot.store(c, Ordering::Relaxed);
        }
    }
}

fn sep(slot: &AtomicU32) -> char {
    char::from_u32(slot.load(Ordering::Relaxed)).unwrap_or('.')
}

pub fn commas(mut n: u64) -> String {
    let t = sep(&SEP_T).to_string();
    let mut parts = Vec::new();
    loop {
        if n < 1000 {
            parts.push(format!("{n}"));
            break;
        }
        parts.push(format!("{:03}", n % 1000));
        n /= 1000;
    }
    parts.reverse();
    parts.join(&t)
}

pub fn fmt_size_kb(size: u64) -> String {
    format!("{} KB", commas(size.div_ceil(1024)))
}

pub fn fmt_bytes(size: u64) -> String {
    if size < 1024 {
        return format!("{size} bytes");
    }
    let units = ["KB", "MB", "GB", "TB", "PB"];
    let mut v = size as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    let s = if v < 10.0 {
        format!("{v:.2} {}", units[u])
    } else if v < 100.0 {
        format!("{v:.1} {}", units[u])
    } else {
        format!("{v:.0} {}", units[u])
    };
    let d = sep(&SEP_D);
    if d == '.' {
        s
    } else {
        s.replace('.', &d.to_string())
    }
}

// ---------- text matching (UTF-16, case-insensitive) ----------

pub fn lower(c: u16) -> u16 {
    if c < 128 {
        if (b'A' as u16..=b'Z' as u16).contains(&c) {
            c + 32
        } else {
            c
        }
    } else {
        match char::from_u32(c as u32).and_then(|ch| ch.to_lowercase().next()) {
            Some(l) if (l as u32) < 0x10000 => l as u16,
            _ => c,
        }
    }
}

/// `needle` is already lower-cased.
pub fn contains_ci(hay: &[u16], needle: &[u16]) -> bool {
    if needle.len() > hay.len() {
        return false;
    }
    (0..=hay.len() - needle.len()).any(|i| hay[i..i + needle.len()].iter().zip(needle).all(|(&a, &b)| lower(a) == b))
}

pub fn starts_ci(hay: &[u16], needle: &[u16]) -> bool {
    needle.len() <= hay.len() && hay.iter().zip(needle).all(|(&a, &b)| lower(a) == b)
}

/// Case-insensitive wildcard match (`*`, `?`); `pat` is already lower-cased.
pub fn wild(pat: &[u16], s: &[u16]) -> bool {
    let (mut p, mut i) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while i < s.len() {
        if p < pat.len() && (pat[p] == b'?' as u16 || pat[p] == lower(s[i])) {
            p += 1;
            i += 1;
        } else if p < pat.len() && pat[p] == b'*' as u16 {
            star = Some((p, i));
            p += 1;
        } else if let Some((sp, si)) = star {
            p = sp + 1;
            i = si + 1;
            star = Some((sp, si + 1));
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|&c| c == b'*' as u16)
}

// ---------- folder tree (directories only) ----------

/// One sub-folder for the navigation tree.
pub struct Kid {
    pub name: String,
    pub attr: u32,
    /// Has (or may have) sub-folders of its own: show an expand arrow.
    pub kids: bool,
}

unsafe fn find_first(dir: &str, fd: &mut WIN32_FIND_DATAW, large: bool) -> Result<HANDLE, u32> {
    let mut pat = wpath(dir);
    pat.pop();
    if pat.last() != Some(&(b'\\' as u16)) {
        pat.push(b'\\' as u16);
    }
    pat.push(b'*' as u16);
    pat.push(0);
    let flags = if large { FIND_FIRST_EX_LARGE_FETCH } else { FIND_FIRST_EX_FLAGS(0) };
    FindFirstFileExW(PCWSTR(pat.as_ptr()), FindExInfoBasic, fd as *mut _ as *mut c_void, FindExSearchNameMatch, None, flags).map_err(|e| ((e.code().0 as u32) & 0xffff).max(1))
}

fn dots(name: &[u16]) -> bool {
    let dot = b'.' as u16;
    name.is_empty() || (name.len() == 1 && name[0] == dot) || (name.len() == 2 && name[0] == dot && name[1] == dot)
}

/// Does `path` contain a sub-folder? Looks at the first entries only; a huge folder of files counts as "maybe".
pub fn has_subdir(path: &str, hidden: bool) -> bool {
    unsafe {
        let mut fd = WIN32_FIND_DATAW::default();
        let Ok(h) = find_first(path, &mut fd, false) else { return false };
        let mut n = 0;
        let found = loop {
            let len = fd.cFileName.iter().position(|&c| c == 0).unwrap_or(fd.cFileName.len());
            if fd.dwFileAttributes & A_DIR != 0 && !dots(&fd.cFileName[..len]) && (hidden || fd.dwFileAttributes & A_HIDDEN == 0) {
                break true;
            }
            n += 1;
            if n >= 256 {
                break true;
            }
            if FindNextFileW(h, &mut fd).is_err() {
                break false;
            }
        };
        let _ = FindClose(h);
        found
    }
}

/// Sub-folders of `path` in Explorer's name order, each with its "has sub-folders" flag.
pub fn list_dirs(path: &str, hidden: bool) -> Vec<Kid> {
    let mut names: Vec<(Vec<u16>, u32)> = Vec::new();
    unsafe {
        let mut fd = WIN32_FIND_DATAW::default();
        let Ok(h) = find_first(path, &mut fd, true) else { return Vec::new() };
        loop {
            let len = fd.cFileName.iter().position(|&c| c == 0).unwrap_or(fd.cFileName.len());
            if fd.dwFileAttributes & A_DIR != 0 && !dots(&fd.cFileName[..len]) && (hidden || fd.dwFileAttributes & A_HIDDEN == 0) {
                let mut n = fd.cFileName[..len].to_vec();
                n.push(0);
                names.push((n, fd.dwFileAttributes));
            }
            if FindNextFileW(h, &mut fd).is_err() {
                break;
            }
        }
        let _ = FindClose(h);
        names.sort_unstable_by(|a, b| StrCmpLogicalW(PCWSTR(a.0.as_ptr()), PCWSTR(b.0.as_ptr())).cmp(&0));
    }
    names
        .into_iter()
        .map(|(n, attr)| {
            let name = from_w(&n);
            // Junctions and symlinks are not probed (they may point anywhere, including slow places).
            let kids = attr & A_REPARSE != 0 || has_subdir(&join(path, &name), hidden);
            Kid { name, attr, kids }
        })
        .collect()
}

/// Sub-folders of `dir` whose name starts with `prefix` (path autocomplete), at most `cap`.
/// The file system does the matching, so this is quick even in huge folders.
pub fn complete(dir: &str, prefix: &str, hidden: bool, cap: usize) -> Vec<String> {
    if prefix.contains(['*', '?', '"', '<', '>', '|']) {
        return Vec::new();
    }
    let mut pat = wpath(&join(dir, prefix));
    pat.pop();
    pat.push(b'*' as u16);
    pat.push(0);
    let mut names: Vec<Vec<u16>> = Vec::new();
    unsafe {
        let mut fd = WIN32_FIND_DATAW::default();
        let Ok(h) = FindFirstFileExW(PCWSTR(pat.as_ptr()), FindExInfoBasic, &mut fd as *mut _ as *mut c_void, FindExSearchNameMatch, None, FIND_FIRST_EX_LARGE_FETCH) else {
            return Vec::new();
        };
        let key: Vec<u16> = prefix.encode_utf16().map(lower).collect();
        loop {
            let len = fd.cFileName.iter().position(|&c| c == 0).unwrap_or(fd.cFileName.len());
            let name = &fd.cFileName[..len];
            // The pattern also matches short (8.3) names: keep real prefix matches only.
            if fd.dwFileAttributes & A_DIR != 0 && !dots(name) && (hidden || fd.dwFileAttributes & A_HIDDEN == 0) && starts_ci(name, &key) {
                let mut n = name.to_vec();
                n.push(0);
                names.push(n);
            }
            if names.len() >= 400 || FindNextFileW(h, &mut fd).is_err() {
                break;
            }
        }
        let _ = FindClose(h);
        names.sort_unstable_by(|a, b| StrCmpLogicalW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr())).cmp(&0));
    }
    names.truncate(cap);
    names.iter().map(|n| from_w(n)).collect()
}

/// Names of the sub-folders of `path` in Explorer's order, at most `cap` (breadcrumb dropdowns).
pub fn sub_names(path: &str, hidden: bool, cap: usize) -> Vec<String> {
    let mut names: Vec<Vec<u16>> = Vec::new();
    unsafe {
        let mut fd = WIN32_FIND_DATAW::default();
        let Ok(h) = find_first(path, &mut fd, true) else { return Vec::new() };
        loop {
            let len = fd.cFileName.iter().position(|&c| c == 0).unwrap_or(fd.cFileName.len());
            if fd.dwFileAttributes & A_DIR != 0 && !dots(&fd.cFileName[..len]) && (hidden || fd.dwFileAttributes & A_HIDDEN == 0) {
                let mut n = fd.cFileName[..len].to_vec();
                n.push(0);
                names.push(n);
            }
            if names.len() >= cap * 8 || FindNextFileW(h, &mut fd).is_err() {
                break;
            }
        }
        let _ = FindClose(h);
        names.sort_unstable_by(|a, b| StrCmpLogicalW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr())).cmp(&0));
    }
    names.truncate(cap);
    names.iter().map(|n| from_w(n)).collect()
}

// ---------- recursive search ----------

pub struct FoundItem {
    /// Index into `Found::dirs`.
    pub dir: u32,
    /// Offset of the NUL-terminated name in `Found::names`.
    pub name: u32,
    pub len: u16,
    pub attr: u32,
    pub size: u64,
    pub mtime: u64,
}

/// One batch of search results.
pub struct Found {
    pub gen: u32,
    pub dirs: Vec<String>,
    pub names: Vec<u16>,
    pub items: Vec<FoundItem>,
    pub done: bool,
}

const SEARCH_CAP: usize = 200_000;

unsafe fn post_found(hw: isize, f: Found) {
    let b = Box::into_raw(Box::new(f));
    if PostMessageW(Some(HWND(hw as *mut c_void)), WM_FOUND, WPARAM(0), LPARAM(b as isize)).is_err() {
        drop(Box::from_raw(b));
    }
}

/// Walk the tree under `root` (breadth first, so near results come first) and stream every entry whose name
/// matches `query` (lower-cased; substring, or a `*`/`?` pattern) as WM_FOUND batches. Stops when SGEN moves on.
pub fn spawn_search(hwnd: HWND, root: String, query: Vec<u16>, hidden: bool, gen: u32) {
    let hw = hwnd.0 as isize;
    std::thread::spawn(move || unsafe {
        let wildcard = query.iter().any(|&c| c == b'*' as u16 || c == b'?' as u16);
        let fresh = || Found { gen, dirs: Vec::new(), names: Vec::new(), items: Vec::new(), done: false };
        let mut batch = fresh();
        let mut queue = std::collections::VecDeque::new();
        queue.push_back(root);
        let mut last = std::time::Instant::now();
        let (mut total, mut seen) = (0usize, 0u32);
        'walk: while let Some(dir) = queue.pop_front() {
            let mut fd = WIN32_FIND_DATAW::default();
            let Ok(h) = find_first(&dir, &mut fd, true) else { continue };
            let mut slot: Option<u32> = None;
            loop {
                let len = fd.cFileName.iter().position(|&c| c == 0).unwrap_or(fd.cFileName.len());
                let name = &fd.cFileName[..len];
                let attr = fd.dwFileAttributes;
                if !dots(name) && (hidden || attr & A_HIDDEN == 0) {
                    if if wildcard { wild(&query, name) } else { contains_ci(name, &query) } {
                        let d = match slot {
                            Some(d) => d,
                            None => {
                                batch.dirs.push(dir.clone());
                                let d = (batch.dirs.len() - 1) as u32;
                                slot = Some(d);
                                d
                            }
                        };
                        let off = batch.names.len() as u32;
                        batch.names.extend_from_slice(name);
                        batch.names.push(0);
                        batch.items.push(FoundItem {
                            dir: d,
                            name: off,
                            len: len as u16,
                            attr,
                            size: (fd.nFileSizeHigh as u64) << 32 | fd.nFileSizeLow as u64,
                            mtime: (fd.ftLastWriteTime.dwHighDateTime as u64) << 32 | fd.ftLastWriteTime.dwLowDateTime as u64,
                        });
                        total += 1;
                    }
                    if attr & A_DIR != 0 && attr & A_REPARSE == 0 {
                        queue.push_back(join(&dir, &String::from_utf16_lossy(name)));
                    }
                }
                seen = seen.wrapping_add(1);
                if seen & 0xff == 0 {
                    if SGEN.load(Ordering::Relaxed) != gen {
                        let _ = FindClose(h);
                        return;
                    }
                    if !batch.items.is_empty() && last.elapsed().as_millis() >= 150 {
                        post_found(hw, std::mem::replace(&mut batch, fresh()));
                        slot = None;
                        last = std::time::Instant::now();
                    }
                }
                if total >= SEARCH_CAP || FindNextFileW(h, &mut fd).is_err() {
                    break;
                }
            }
            let _ = FindClose(h);
            if total >= SEARCH_CAP || SGEN.load(Ordering::Relaxed) != gen {
                break 'walk;
            }
        }
        if SGEN.load(Ordering::Relaxed) == gen {
            batch.done = true;
            post_found(hw, batch);
        }
    });
}

// ---------- drives ----------

pub const DRIVE_REMOVABLE: u32 = 2;
pub const DRIVE_FIXED: u32 = 3;
pub const DRIVE_REMOTE: u32 = 4;
pub const DRIVE_CDROM: u32 = 5;
pub const DRIVE_RAMDISK: u32 = 6;

/// Drive roots ("C:\") with their type. No disk access.
pub fn drive_roots() -> Vec<(String, u32)> {
    let mut v = Vec::new();
    unsafe {
        let mask = GetLogicalDrives();
        for i in 0..26u32 {
            if mask & (1 << i) != 0 {
                let root = format!("{}:\\", (b'A' + i as u8) as char);
                let wr = w(&root);
                v.push((root, GetDriveTypeW(pcw(&wr))));
            }
        }
    }
    v
}

/// (total, free) bytes of the volume holding `path`.
pub fn disk_space(path: &str) -> Option<(u64, u64)> {
    let wp = wpath(path);
    let (mut free, mut total) = (0u64, 0u64);
    unsafe { GetDiskFreeSpaceExW(pcw(&wp), Some(&mut free), Some(&mut total), None).ok()? };
    Some((total, free))
}

/// Is it safe to ask this drive for its label / free space on the UI thread? (No floppies, CDs or network.)
pub fn drive_is_quick(root: &str, kind: u32) -> bool {
    kind == DRIVE_FIXED || kind == DRIVE_RAMDISK || (kind == DRIVE_REMOVABLE && !root.starts_with('A') && !root.starts_with('B'))
}

/// FILETIME (UTC) -> "short date time" in the user's locale. Writes UTF-16 into `out`, returns length.
pub fn fmt_time(t: u64, out: &mut [u16; 64]) -> usize {
    if t == 0 {
        return 0;
    }
    let ft = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
    let (mut st, mut lt) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        if FileTimeToSystemTime(&ft, &mut st).is_err() {
            return 0;
        }
        if SystemTimeToTzSpecificLocalTime(None, &st, &mut lt).is_err() {
            lt = st;
        }
        let n = GetDateFormatW(LOCALE_USER_DEFAULT, DATE_SHORTDATE.0, Some(&lt), PCWSTR::null(), Some(&mut out[..40]));
        if n <= 0 {
            return 0;
        }
        let mut pos = n as usize - 1;
        out[pos] = b' ' as u16;
        pos += 1;
        let m = GetTimeFormatW(LOCALE_USER_DEFAULT, TIME_NOSECONDS.0, Some(&lt), PCWSTR::null(), Some(&mut out[pos..]));
        if m <= 0 {
            return pos - 1;
        }
        pos + m as usize - 1
    }
}

// ---------- file operations ----------

/// SHFileOperationW wrapper (system progress / confirmation UI). Returns true if fully completed.
pub unsafe fn file_op(hwnd: HWND, func: u32, from: &[String], to: Option<&str>, flags: u32) -> bool {
    let mut f: Vec<u16> = Vec::new();
    for p in from {
        f.extend(p.encode_utf16());
        f.push(0);
    }
    f.push(0);
    let t = to.map(|t| {
        let mut v = w(t);
        v.push(0);
        v
    });
    let mut op = SHFILEOPSTRUCTW {
        hwnd,
        wFunc: func as _,
        pFrom: PCWSTR(f.as_ptr()),
        pTo: t.as_ref().map(|t| PCWSTR(t.as_ptr())).unwrap_or(PCWSTR::null()),
        fFlags: flags as _,
        ..Default::default()
    };
    let r = SHFileOperationW(&mut op);
    let aborted = op.fAnyOperationsAborted;
    r == 0 && !aborted.as_bool()
}

// ---------- clipboard (CF_HDROP + Preferred DropEffect) ----------

const CF_HDROP: u32 = 15;

fn effect_format() -> u32 {
    let n = w("Preferred DropEffect");
    unsafe { RegisterClipboardFormatW(pcw(&n)) }
}

unsafe fn global_from(bytes: &[u8]) -> Option<HGLOBAL> {
    let hg = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).ok()?;
    let p = GlobalLock(hg) as *mut u8;
    if p.is_null() {
        let _ = GlobalFree(Some(hg));
        return None;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
    let _ = GlobalUnlock(hg);
    Some(hg)
}

pub unsafe fn clip_set(hwnd: HWND, paths: &[String], cut: bool) -> bool {
    if paths.is_empty() {
        return false;
    }
    // DROPFILES { pFiles = 20, pt, fNC, fWide = 1 } followed by a double-NUL-terminated list.
    let mut data = vec![0u8; 20];
    data[0] = 20;
    data[16] = 1;
    for p in paths {
        for c in p.encode_utf16().chain(std::iter::once(0)) {
            data.extend_from_slice(&c.to_le_bytes());
        }
    }
    data.extend_from_slice(&[0, 0]);
    let effect: u32 = if cut { 2 } else { 5 };
    let (Some(hd), Some(he)) = (global_from(&data), global_from(&effect.to_le_bytes())) else {
        return false;
    };
    if OpenClipboard(Some(hwnd)).is_err() {
        let _ = GlobalFree(Some(hd));
        let _ = GlobalFree(Some(he));
        return false;
    }
    let _ = EmptyClipboard();
    let ok = SetClipboardData(CF_HDROP, Some(HANDLE(hd.0))).is_ok();
    if !ok {
        let _ = GlobalFree(Some(hd));
    }
    if SetClipboardData(effect_format(), Some(HANDLE(he.0))).is_err() {
        let _ = GlobalFree(Some(he));
    }
    let _ = CloseClipboard();
    ok
}

pub fn clip_has() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_HDROP).is_ok() }
}

/// Files on the clipboard and whether they were cut (move) rather than copied.
pub unsafe fn clip_get(hwnd: HWND) -> Option<(Vec<String>, bool)> {
    if !clip_has() || OpenClipboard(Some(hwnd)).is_err() {
        return None;
    }
    let mut out = Vec::new();
    let mut mv = false;
    if let Ok(h) = GetClipboardData(CF_HDROP) {
        let hd = HDROP(h.0);
        let n = DragQueryFileW(hd, u32::MAX, None);
        for i in 0..n {
            let len = DragQueryFileW(hd, i, None) as usize;
            let mut b = vec![0u16; len + 1];
            DragQueryFileW(hd, i, Some(&mut b));
            let s = from_w(&b);
            if !s.is_empty() {
                out.push(s);
            }
        }
    }
    if let Ok(h) = GetClipboardData(effect_format()) {
        let hg = HGLOBAL(h.0);
        let p = GlobalLock(hg) as *const u32;
        if !p.is_null() {
            let e = p.read_unaligned();
            mv = e & 2 != 0 && e & 1 == 0;
            let _ = GlobalUnlock(hg);
        }
    }
    let _ = CloseClipboard();
    Some((out, mv))
}

/// Put plain text on the clipboard (CF_UNICODETEXT).
pub unsafe fn clip_set_text(hwnd: HWND, text: &str) {
    let bytes: Vec<u8> = text.encode_utf16().chain(std::iter::once(0)).flat_map(|c| c.to_le_bytes()).collect();
    let Some(hg) = global_from(&bytes) else { return };
    if OpenClipboard(Some(hwnd)).is_err() {
        let _ = GlobalFree(Some(hg));
        return;
    }
    let _ = EmptyClipboard();
    if SetClipboardData(13, Some(HANDLE(hg.0))).is_err() {
        let _ = GlobalFree(Some(hg));
    }
    let _ = CloseClipboard();
}

pub unsafe fn clip_clear(hwnd: HWND) {
    if OpenClipboard(Some(hwnd)).is_ok() {
        let _ = EmptyClipboard();
        let _ = CloseClipboard();
    }
}
