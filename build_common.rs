// Shared build-script helper, `include!`d by every crates/*/build.rs.
//
// Embeds two resources in the exe:
//   * the application manifest (PerMonitorV2 DPI, UTF-8 code page, Common-Controls v6), RT_MANIFEST id 1
//   * the app icon assets/icons/<app>.ico, RT_GROUP_ICON id 1 (what Explorer, the taskbar and
//     gcore::register_class pick up)
//
// Both go into ONE resource object compiled by windres, because a PE image has a single resource
// directory and the linker does not merge two COFF resource objects. The manifest XML still comes
// from the embed-manifest crate, so it stays identical to what was embedded before.
//
// windres lookup order: $GOPHER_WINDRES, then x86_64-w64-mingw32-windres / llvm-windres / windres
// on PATH, then the known llvm-mingw install. If none works (or the .ico is missing) the build
// falls back to embed-manifest alone: manifest but no icon, with a cargo warning.

use embed_manifest::manifest::{ActiveCodePage, DpiAwareness};
use embed_manifest::{embed_manifest, new_manifest};
use std::path::{Path, PathBuf};
use std::process::Command;

const KNOWN_WINDRES: &str = "D:/tools/llvm-mingw-20261104-ucrt-x86_64/bin/x86_64-w64-mingw32-windres.exe";

pub fn gopher_resources(app: &str) {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../build_common.rs");
    println!("cargo:rerun-if-env-changed=GOPHER_WINDRES");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let manifest = new_manifest("Gopher.Shell")
        .dpi_awareness(DpiAwareness::PerMonitorV2)
        .active_code_page(ActiveCodePage::Utf8);

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let ico = root.join("assets/icons").join(format!("{app}.ico"));
    println!("cargo:rerun-if-changed={}", ico.display());

    match compile_rc(&ico, &manifest.to_string()) {
        Ok(obj) => println!("cargo:rustc-link-arg-bins={}", obj.display()),
        Err(why) => {
            println!("cargo:warning={app}: building without an icon ({why})");
            embed_manifest(manifest).expect("embed manifest");
        }
    }
}

fn compile_rc(ico: &Path, manifest_xml: &str) -> Result<PathBuf, String> {
    if !ico.is_file() {
        return Err(format!("{} not found", ico.display()));
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("OUT_DIR not set")?);
    let (xml, rc, obj) = (out.join("app.manifest"), out.join("app.rc"), out.join("app_res.o"));
    std::fs::write(&xml, manifest_xml).map_err(|e| e.to_string())?;
    // 1 ICON: lowest id, so it is also the icon Explorer shows for the file. 24 = RT_MANIFEST.
    let text = format!("1 ICON \"{}\"\n1 24 \"{}\"\n", rc_path(ico), rc_path(&xml));
    std::fs::write(&rc, text).map_err(|e| e.to_string())?;

    let mut candidates: Vec<String> = Vec::new();
    if let Ok(v) = std::env::var("GOPHER_WINDRES") {
        if !v.is_empty() {
            candidates.push(v);
        }
    }
    for c in ["x86_64-w64-mingw32-windres", "llvm-windres", "windres", KNOWN_WINDRES] {
        candidates.push(c.to_string());
    }
    let mut last = String::from("no windres found");
    for c in &candidates {
        let _ = std::fs::remove_file(&obj);
        match Command::new(c).arg("-O").arg("coff").arg("-i").arg(&rc).arg("-o").arg(&obj).output() {
            Ok(o) if o.status.success() && obj.is_file() => return Ok(obj),
            Ok(o) => last = format!("{c} failed: {}", String::from_utf8_lossy(&o.stderr).trim().replace('\n', " | ")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => last = format!("{c}: {e}"),
        }
    }
    Err(format!("{last}; set GOPHER_WINDRES to a windres executable"))
}

/// Absolute path as an .rc string literal (forward slashes, no `\\?\` prefix).
fn rc_path(p: &Path) -> String {
    let p = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let s = p.to_string_lossy().replace('\\', "/");
    s.strip_prefix("//?/").unwrap_or(&s).to_string()
}
