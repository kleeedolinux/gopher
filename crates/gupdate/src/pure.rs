//! The parts of the updater that need no network and no Win32: version comparison, the little
//! JSON reader, the .sha256 file format and the file swap with rollback. All unit-tested.
use std::fs;
use std::path::{Path, PathBuf};

// ---------- versions ----------

/// "v0.10.2", "0.10.2-beta.1", "1.2" -> (major, minor, patch). A pre-release or build suffix
/// is ignored: a release tagged 0.2.0-rc1 counts as 0.2.0. None when there is no number.
pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim().trim_start_matches('\u{feff}').trim();
    let s = s.strip_prefix(['v', 'V']).unwrap_or(s);
    let core = s.split(['-', '+', ' ']).next().unwrap_or("");
    let mut out = [0u64; 3];
    let mut n = 0;
    for part in core.split('.') {
        if n == 3 {
            break; // "1.2.3.4": the fourth field is not part of the comparison
        }
        if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        out[n] = part.parse().ok()?;
        n += 1;
    }
    (n > 0).then_some((out[0], out[1], out[2]))
}

/// Is `latest` a higher version than `installed`? Unreadable versions are never "newer".
pub fn is_newer(latest: &str, installed: &str) -> bool {
    match (parse_version(latest), parse_version(installed)) {
        (Some(l), Some(i)) => l > i,
        _ => false,
    }
}

/// "v0.1.0" -> "0.1.0" for display and version.txt.
pub fn bare(tag: &str) -> &str {
    let t = tag.trim();
    t.strip_prefix(['v', 'V']).unwrap_or(t)
}

/// A tag we are willing to put into a download URL and a file.
pub fn tag_is_safe(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 64
        && tag.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
        && parse_version(tag).is_some()
}

// ---------- JSON ----------

/// Read the JSON string that starts at `b[i] == '"'`. Returns the decoded text and the index
/// after the closing quote.
fn read_string(b: &[u8], mut i: usize) -> Option<(String, usize)> {
    if b.get(i) != Some(&b'"') {
        return None;
    }
    i += 1;
    let mut units: Vec<u16> = Vec::new();
    let mut raw: Vec<u8> = Vec::new();
    // Bytes are collected as UTF-8 and escapes as UTF-16; `flush` joins both in order.
    fn flush(raw: &mut Vec<u8>, units: &mut Vec<u16>) {
        if !raw.is_empty() {
            units.extend(String::from_utf8_lossy(raw).encode_utf16());
            raw.clear();
        }
    }
    loop {
        let c = *b.get(i)?;
        i += 1;
        match c {
            b'"' => {
                flush(&mut raw, &mut units);
                return Some((String::from_utf16_lossy(&units), i));
            }
            b'\\' => {
                let e = *b.get(i)?;
                i += 1;
                let ch = match e {
                    b'n' => b'\n',
                    b't' => b'\t',
                    b'r' => b'\r',
                    b'b' => 8,
                    b'f' => 12,
                    b'u' => {
                        let hex = std::str::from_utf8(b.get(i..i + 4)?).ok()?;
                        let v = u16::from_str_radix(hex, 16).ok()?;
                        i += 4;
                        flush(&mut raw, &mut units);
                        units.push(v); // surrogate pairs join in from_utf16_lossy
                        continue;
                    }
                    other => other, // \" \\ \/
                };
                raw.push(ch);
            }
            _ => raw.push(c),
        }
    }
}

/// Index after the JSON value starting at `i` (strings, nested objects/arrays, literals).
fn skip_value(b: &[u8], mut i: usize) -> Option<usize> {
    match *b.get(i)? {
        b'"' => read_string(b, i).map(|(_, n)| n),
        b'{' | b'[' => {
            let mut depth = 0usize;
            loop {
                match *b.get(i)? {
                    b'"' => {
                        i = read_string(b, i)?.1;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i + 1);
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
        }
        _ => {
            while let Some(&c) = b.get(i) {
                if matches!(c, b',' | b'}' | b']') {
                    break;
                }
                i += 1;
            }
            Some(i)
        }
    }
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while b.get(i).is_some_and(|c| c.is_ascii_whitespace()) {
        i += 1;
    }
    i
}

/// The string value of `key` in the TOP-LEVEL object of `json` (nested objects such as
/// "author" or "assets" and text inside other strings are not searched).
pub fn json_str(json: &str, key: &str) -> Option<String> {
    let b = json.as_bytes();
    let mut i = skip_ws(b, 0);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;
    loop {
        i = skip_ws(b, i);
        match *b.get(i)? {
            b'}' => return None,
            b',' => {
                i += 1;
                continue;
            }
            _ => {}
        }
        let (name, n) = read_string(b, i)?;
        i = skip_ws(b, n);
        if b.get(i) != Some(&b':') {
            return None;
        }
        i = skip_ws(b, i + 1);
        if name == key {
            return read_string(b, i).map(|(v, _)| v);
        }
        i = skip_value(b, i)?;
    }
}

// ---------- .sha256 file ----------

/// "<64 hex>  gopher-windows-x64.zip" -> lowercase hex. Anything else is refused.
pub fn parse_sha256(text: &str) -> Option<String> {
    let t = text.trim_start_matches('\u{feff}');
    let hex = t.split_whitespace().next()?.trim_start_matches('*');
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hex.to_ascii_lowercase())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------- swap with rollback ----------

/// Every regular file under `root`, as paths relative to it (sorted, for a stable order).
pub fn list_files(root: &Path) -> Vec<PathBuf> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => walk(root, &p, out),
                Ok(t) if t.is_file() => {
                    if let Ok(rel) = p.strip_prefix(root) {
                        out.push(rel.to_path_buf());
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// Is `name` one of our set-aside files ("x.exe.old", "x.exe.old3")?
pub fn is_old_name(name: &str) -> bool {
    match name.rfind(".old") {
        Some(i) => i > 0 && name[i + 4..].bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

/// A free "<file>.old" name. A stale one is deleted; when it cannot be (an old exe that is
/// still running from a previous update) the next numbered name is used.
fn free_old_name(target: &Path) -> Option<PathBuf> {
    for n in 0..10 {
        let cand = with_suffix(target, &if n == 0 { ".old".to_string() } else { format!(".old{n}") });
        if !cand.exists() || fs::remove_file(&cand).is_ok() {
            return Some(cand);
        }
    }
    None
}

struct Step {
    src: PathBuf,
    dst: PathBuf,
    /// Where the previous file went (None = there was none).
    old: Option<PathBuf>,
    /// Folders created for this file, outermost first.
    made_dirs: Vec<PathBuf>,
}

fn undo(done: &[Step]) {
    for st in done.iter().rev() {
        let _ = fs::rename(&st.dst, &st.src);
        if let Some(old) = &st.old {
            let _ = fs::rename(old, &st.dst);
        }
        for d in st.made_dirs.iter().rev() {
            let _ = fs::remove_dir(d);
        }
    }
}

/// Move every `files` entry (relative paths) from `src` into `dst`. An existing file is first
/// renamed to "<name>.old" - which Windows allows even for a running exe. All or nothing: on
/// the first failure everything already done is put back and the error is returned.
/// On success returns the (relative path, set-aside path) pairs of the files that were replaced.
pub fn swap_files(src: &Path, dst: &Path, files: &[PathBuf]) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let mut done: Vec<Step> = Vec::new();
    for rel in files {
        let mut st = Step { src: src.join(rel), dst: dst.join(rel), old: None, made_dirs: Vec::new() };
        let r = (|| -> Result<(), String> {
            if !st.src.is_file() {
                return Err(format!("{}: missing in the update", rel.display()));
            }
            // Parent folders (only for files in subfolders).
            let mut need = Vec::new();
            let mut cur = st.dst.parent();
            while let Some(d) = cur {
                if d == dst || d.exists() {
                    break;
                }
                need.push(d.to_path_buf());
                cur = d.parent();
            }
            for d in need.into_iter().rev() {
                fs::create_dir(&d).map_err(|e| format!("{}: {e}", d.display()))?;
                st.made_dirs.push(d);
            }
            if st.dst.exists() {
                let old = free_old_name(&st.dst).ok_or_else(|| format!("{}: no free .old name", rel.display()))?;
                fs::rename(&st.dst, &old).map_err(|e| format!("{}: cannot set aside: {e}", rel.display()))?;
                st.old = Some(old);
            }
            Ok(())
        })();
        let r = r.and_then(|_| fs::rename(&st.src, &st.dst).map_err(|e| format!("{}: cannot install: {e}", rel.display())));
        if let Err(e) = r {
            // Undo this half-done step, then all the complete ones.
            if let Some(old) = &st.old {
                let _ = fs::rename(old, &st.dst);
            }
            for d in st.made_dirs.iter().rev() {
                let _ = fs::remove_dir(d);
            }
            undo(&done);
            return Err(e);
        }
        done.push(st);
    }
    Ok(done.into_iter().filter_map(|s| s.old.map(|o| (s.dst.strip_prefix(dst).map(Path::to_path_buf).unwrap_or_default(), o))).collect())
}

/// Delete set-aside "*.old" files in `dir` (and its subfolders) that are no longer in use.
/// Returns how many are still there (running programs keep theirs until they exit).
pub fn clean_old(dir: &Path, skip: &Path) -> usize {
    let mut left = 0;
    for rel in list_files(dir) {
        let p = dir.join(&rel);
        if p.starts_with(skip) {
            continue;
        }
        let name = rel.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if is_old_name(name) && fs::remove_file(&p).is_err() {
            left += 1;
        }
    }
    left
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn versions() {
        assert_eq!(parse_version("v0.1.0"), Some((0, 1, 0)));
        assert_eq!(parse_version("0.10.2"), Some((0, 10, 2)));
        assert_eq!(parse_version(" V1.2\r\n"), Some((1, 2, 0)));
        assert_eq!(parse_version("3"), Some((3, 0, 0)));
        assert_eq!(parse_version("1.2.3-beta.4+build7"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2.3.4"), Some((1, 2, 3)));
        assert_eq!(parse_version("\u{feff}0.0.1\n"), Some((0, 0, 1)));
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("latest"), None);
        assert_eq!(parse_version("1..2"), None);
        assert_eq!(parse_version("1.x"), None);
        assert_eq!(parse_version("99999999999999999999.0"), None);
    }

    #[test]
    fn compare() {
        assert!(is_newer("0.10.2", "0.9.9"));
        assert!(!is_newer("0.9.9", "0.10.2"));
        assert!(is_newer("v0.1.0", "0.0.1"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(is_newer("0.1.1", "v0.1.0"));
        // suffix ignored: same numbers = not newer, either way round
        assert!(!is_newer("0.2.0-rc1", "0.2.0"));
        assert!(!is_newer("0.2.0", "0.2.0-rc1"));
        assert!(is_newer("0.2.0-rc1", "0.1.9"));
        // garbage never triggers an update
        assert!(!is_newer("garbage", "0.1.0"));
        assert!(!is_newer("9.9.9", "garbage"));
        assert_eq!(bare("v0.1.0"), "0.1.0");
        assert_eq!(bare("0.1.0"), "0.1.0");
    }

    #[test]
    fn safe_tags() {
        assert!(tag_is_safe("v0.1.0"));
        assert!(tag_is_safe("0.2.0-rc.1"));
        assert!(!tag_is_safe("v0.1.0/../../x"));
        assert!(!tag_is_safe("v0.1.0?x=1"));
        assert!(!tag_is_safe(""));
        assert!(!tag_is_safe("nightly"));
    }

    const SAMPLE: &str = r###"{
  "url": "https://api.github.com/repos/kleeedolinux/gopher/releases/1",
  "author": { "login": "someone", "tag_name": "v9.9.9", "name": "inner \"name\"" },
  "assets": [ { "name": "gopher-windows-x64.zip", "tag_name": "v8.8.8", "size": 123 }, [1, 2, {"body": "x"}] ],
  "prerelease": false, "id": 42, "nothing": null,
  "name": "Gopher \"v0.1.0\" — café 😀 {not: a brace]",
  "tag_name" : "v0.1.0",
  "body": "## What's Changed\r\n* line \"quoted\" \\ back\/slash\n\ttab \"tag_name\": \"v7.7.7\"\nação"
}"###;

    #[test]
    fn json() {
        assert_eq!(json_str(SAMPLE, "tag_name").as_deref(), Some("v0.1.0"));
        assert_eq!(json_str(SAMPLE, "name").as_deref(), Some("Gopher \"v0.1.0\" \u{2014} caf\u{e9} \u{1F600} {not: a brace]"));
        assert_eq!(
            json_str(SAMPLE, "body").as_deref(),
            Some("## What's Changed\r\n* line \"quoted\" \\ back/slash\n\ttab \"tag_name\": \"v7.7.7\"\nação")
        );
        assert_eq!(json_str(SAMPLE, "login"), None); // nested only
        assert_eq!(json_str(SAMPLE, "missing"), None);
        assert_eq!(json_str(SAMPLE, "id"), None); // not a string
        assert_eq!(json_str(SAMPLE, "nothing"), None);
        // broken input: no panic, no value
        assert_eq!(json_str("", "tag_name"), None);
        assert_eq!(json_str("[1,2]", "tag_name"), None);
        assert_eq!(json_str(r#"{"tag_name": "v1"#, "tag_name"), None);
        assert_eq!(json_str(r#"{"a": {"b": [ "tag_name": "v1""#, "tag_name"), None);
        assert_eq!(json_str(r#"{"a": "\u12"#, "a"), None);
        assert_eq!(json_str(r#"{"a":"1","tag_name":"v2"}"#, "tag_name").as_deref(), Some("v2"));
    }

    #[test]
    fn sha_file() {
        let h = "9f86d081884c7d659a2feae0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
        assert_eq!(parse_sha256(&format!("{h}  gopher-windows-x64.zip\r\n")).as_deref(), Some(h));
        assert_eq!(parse_sha256(&format!("{}  x.zip", h.to_uppercase())).as_deref(), Some(h));
        assert_eq!(parse_sha256(&format!("\u{feff}{h} *x.zip")).as_deref(), Some(h));
        assert_eq!(parse_sha256(h).as_deref(), Some(h));
        assert_eq!(parse_sha256(""), None);
        assert_eq!(parse_sha256("Not Found"), None);
        assert_eq!(parse_sha256(&h[..63]), None);
        assert_eq!(parse_sha256(&format!("{}g  x.zip", &h[..63])), None);
        assert_eq!(hex(&[0, 0x9f, 0xff]), "009fff");
    }

    #[test]
    fn old_names() {
        assert!(is_old_name("gshell.exe.old"));
        assert!(is_old_name("gshell.exe.old2"));
        assert!(!is_old_name("gshell.exe"));
        assert!(!is_old_name(".old"));
        assert!(!is_old_name("my.older.txt"));
    }

    // ---- swap ----

    fn scratch(name: &str) -> PathBuf {
        // Never C: - the tests run with TMP on D:, and GUPDATE_TEST_DIR overrides.
        let base = std::env::var_os("GUPDATE_TEST_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let d = base.join(format!("gupdate-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        list_files(dir).into_iter().map(|rel| (rel.clone(), fs::read(dir.join(&rel)).unwrap())).collect()
    }

    fn put(dir: &Path, rel: &str, data: &[u8]) {
        let p = dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }

    #[test]
    fn swap_replaces_and_adds() {
        let root = scratch("ok");
        let (inst, new) = (root.join("inst"), root.join("inst").join(".update"));
        put(&inst, "gshell.exe", b"old shell");
        put(&inst, "gfiles.exe", b"old files");
        put(&inst, "keep.txt", b"user file");
        put(&new, "gshell.exe", b"NEW shell");
        put(&new, "gfiles.exe", b"NEW files");
        put(&new, "gnew.exe", b"NEW app");
        put(&new, "docs/readme.md", b"NEW doc");
        let files = list_files(&new);
        assert_eq!(files.len(), 4);
        let replaced = swap_files(&new, &inst, &files).unwrap();
        assert_eq!(replaced.len(), 2);
        assert_eq!(fs::read(inst.join("gshell.exe")).unwrap(), b"NEW shell");
        assert_eq!(fs::read(inst.join("gfiles.exe")).unwrap(), b"NEW files");
        assert_eq!(fs::read(inst.join("gnew.exe")).unwrap(), b"NEW app");
        assert_eq!(fs::read(inst.join("docs/readme.md")).unwrap(), b"NEW doc");
        assert_eq!(fs::read(inst.join("keep.txt")).unwrap(), b"user file");
        assert_eq!(fs::read(inst.join("gshell.exe.old")).unwrap(), b"old shell");
        assert!(list_files(&new).is_empty());
        assert_eq!(clean_old(&inst, &new), 0);
        assert!(!inst.join("gshell.exe.old").exists());
        assert!(!inst.join("gfiles.exe.old").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn swap_failure_restores_everything() {
        let root = scratch("fail");
        let (inst, new) = (root.join("inst"), root.join("new"));
        put(&inst, "a.exe", b"old a");
        put(&inst, "b.exe", b"old b");
        put(&inst, "c.exe", b"old c");
        put(&inst, "sub/d.dll", b"old d");
        put(&inst, "version.txt", b"0.0.1");
        put(&new, "a.exe", b"NEW a");
        put(&new, "added.exe", b"NEW added");
        put(&new, "b.exe", b"NEW b");
        put(&new, "newdir/deep/e.dll", b"NEW e");
        put(&new, "sub/d.dll", b"NEW d");
        put(&new, "zz.exe", b"NEW zz");
        let before = snapshot(&inst);
        let new_before = snapshot(&new);

        // Failure midway: the 5th of 7 entries does not exist in the update folder.
        let mut files = list_files(&new);
        files.insert(4, PathBuf::from("c.exe"));
        assert_eq!(files[3], PathBuf::from("newdir/deep/e.dll"));
        let err = swap_files(&new, &inst, &files).unwrap_err();
        assert!(err.contains("c.exe"), "{err}");
        assert_eq!(snapshot(&inst), before, "install dir must be restored byte for byte");
        assert_eq!(snapshot(&new), new_before, "update folder must be intact too");
        assert!(!inst.join("newdir").exists(), "folders created for the update must be gone");

        // Failure midway of another kind: the target name is taken by a folder that is not empty
        // and cannot be replaced by a file... it can be set aside, so block the move instead:
        // the source of the last entry is a folder.
        fs::remove_file(new.join("zz.exe")).unwrap();
        put(&new, "zz.exe/inner", b"x");
        let files: Vec<PathBuf> = ["a.exe", "added.exe", "b.exe", "sub/d.dll", "zz.exe"].iter().map(PathBuf::from).collect();
        assert!(swap_files(&new, &inst, &files).is_err());
        assert_eq!(snapshot(&inst), before);

        // A locked .old from an earlier update does not block a new one.
        fs::remove_dir_all(new.join("zz.exe")).unwrap();
        put(&inst, "a.exe.old", b"stale");
        use std::os::windows::fs::OpenOptionsExt;
        let _lock = fs::OpenOptions::new().read(true).share_mode(0).open(inst.join("a.exe.old")).unwrap();
        let files: Vec<PathBuf> = ["a.exe", "b.exe"].iter().map(PathBuf::from).collect();
        let replaced = swap_files(&new, &inst, &files).unwrap();
        assert_eq!(fs::read(inst.join("a.exe")).unwrap(), b"NEW a");
        assert!(replaced.iter().any(|(rel, old)| rel == Path::new("a.exe") && old.ends_with("a.exe.old1")), "{replaced:?}");
        assert_eq!(fs::read(inst.join("a.exe.old1")).unwrap(), b"old a");
        assert_eq!(clean_old(&inst, &new), 1); // only the locked one stays
        drop(_lock);
        assert_eq!(clean_old(&inst, &new), 0);
        let _ = fs::remove_dir_all(&root);
    }
}
