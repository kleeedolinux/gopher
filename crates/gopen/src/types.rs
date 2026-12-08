//! Which Gopher app handles which extension. The lists mirror the apps' own sources:
//! gview EXTS (crates/gview/src/main.rs), gplay AUDIO_EXTS / VIDEO_EXTS (crates/gplay/src/playlist.rs),
//! gpaint Fmt::from_path (crates/gpaint/src/io.rs). gnote opens any text file.

pub struct App {
    pub exe: &'static str,
    /// Name shown in lists and in Settings > Default apps.
    pub name: &'static str,
    /// Key name under HKCU\Software\Gopher (…\<key>\Capabilities).
    pub key: &'static str,
    pub progid: &'static str,
    /// Type description of the ProgID.
    pub type_name: &'static str,
    pub desc: &'static str,
}

pub const VIEW: usize = 0;
pub const NOTE: usize = 1;
pub const PLAY: usize = 2;
pub const PAINT: usize = 3;

pub const APPS: [App; 4] = [
    App { exe: "gview.exe", name: "Gopher Photos", key: "Photos", progid: "Gopher.Image", type_name: "Image", desc: "Fast image viewer" },
    App { exe: "gnote.exe", name: "Gopher Notes", key: "Notes", progid: "Gopher.Text", type_name: "Text Document", desc: "Plain text editor" },
    App { exe: "gplay.exe", name: "Gopher Player", key: "Player", progid: "Gopher.Media", type_name: "Media File", desc: "Music and video player" },
    App { exe: "gpaint.exe", name: "Gopher Paint", key: "Paint", progid: "Gopher.Paint", type_name: "Gopher Paint Image", desc: "Image editor" },
];

pub const IMAGE: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "bmp", "dib", "gif", "tif", "tiff", "ico", "webp", "heic", "heif", "avif",
    "jxr", "wdp", "hdp", "dds", "hif", "tga", "qoi", "ppm", "pgm", "pbm", "pnm", "pam", "hdr", "ff", "svg", "svgz",
    "jxl", "jp2", "j2k", "j2c", "jpf", "jpx", "psd", "psb", "pcx", "dng", "cr2", "cr3", "crw", "nef", "nrw", "arw",
    "sr2", "srf", "orf", "rw2", "raf", "pef", "srw", "erf", "kdc", "mrw", "x3f", "rwl", "3fr",
];

/// What gpaint can open.
pub const PAINTABLE: &[&str] =
    &["png", "jpg", "jpeg", "jpe", "jfif", "bmp", "dib", "gif", "tif", "tiff", "psd", "gpaint"];
/// Of those, the ones gpaint (not gview) opens by default.
pub const PAINT_FIRST: &[&str] = &["gpaint", "psd"];

pub const AUDIO: &[&str] =
    &["mp3", "m4a", "aac", "flac", "wav", "wma", "ogg", "oga", "opus", "m4b", "mka", "ac3", "aif", "aiff", "amr"];
pub const VIDEO: &[&str] = &[
    "mp4", "m4v", "mkv", "webm", "avi", "mov", "wmv", "mpg", "mpeg", "ts", "m2ts", "mts", "3gp", "3g2", "asf", "ogv",
];

/// Plain text: gnote is the default.
pub const TEXT: &[&str] = &[
    "txt", "log", "ini", "cfg", "conf", "md", "markdown", "json", "jsonc", "xml", "yml", "yaml", "toml", "csv",
    "tsv", "nfo", "diz", "srt", "diff", "patch", "inf", "lock", "properties", "env", "gitignore", "editorconfig",
];
/// Source code: gnote is the default only while Windows has nothing better than Notepad for it
/// (so an installed IDE, the Python launcher etc. keep their types).
pub const CODE: &[&str] = &[
    "rs", "py", "js", "jsx", "ts", "tsx", "c", "h", "cpp", "hpp", "cc", "cxx", "cs", "java", "kt", "go", "lua", "sh",
    "ps1", "psm1", "sql", "css", "scss", "rb", "php", "pl", "swift", "asm", "cmake", "mk", "gradle", "tex", "vue",
];

/// Things that are run or resolved by the shell, never by a Gopher app or the chooser.
pub const SHELL_ONLY: &[&str] =
    &["exe", "lnk", "url", "bat", "cmd", "com", "msi", "msp", "scr", "cpl", "msc", "appref-ms", "pif", "reg", "vbs", "wsf"];

/// Lower-case extension without the dot ("" when there is none).
pub fn ext_of(path: &str) -> String {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => name[i + 1..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

pub fn is_image(e: &str) -> bool {
    IMAGE.contains(&e)
}
pub fn is_media(e: &str) -> bool {
    AUDIO.contains(&e) || VIDEO.contains(&e)
}
pub fn is_text(e: &str) -> bool {
    TEXT.contains(&e) || CODE.contains(&e)
}

/// Every extension `app` is offered for.
pub fn supported(app: usize) -> Vec<&'static str> {
    match app {
        VIEW => IMAGE.to_vec(),
        NOTE => TEXT.iter().chain(CODE).copied().collect(),
        PLAY => AUDIO.iter().chain(VIDEO).copied().collect(),
        _ => PAINTABLE.to_vec(),
    }
}

/// Apps that can open extension `e`, the default one first.
pub fn apps_for(e: &str) -> Vec<usize> {
    let mut v = Vec::new();
    if let Some(d) = default_app(e) {
        v.push(d);
    }
    for a in [VIEW, PAINT, PLAY, NOTE] {
        if !v.contains(&a) && supported(a).contains(&e) {
            v.push(a);
        }
    }
    v
}

/// The built-in Gopher default for an extension, by name only (`.ts` and CODE are refined by the caller).
pub fn default_app(e: &str) -> Option<usize> {
    if e.is_empty() {
        None
    } else if PAINT_FIRST.contains(&e) {
        Some(PAINT)
    } else if is_image(e) {
        Some(VIEW)
    } else if e == "ts" {
        None // MPEG transport stream or TypeScript: decided by content (resolve.rs), never registered as default
    } else if is_media(e) {
        Some(PLAY)
    } else if is_text(e) {
        Some(NOTE)
    } else {
        None
    }
}
