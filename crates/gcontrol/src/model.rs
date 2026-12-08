//! The settings model: pages are flat lists of rows; every row knows the action behind it.
//! Pure data and pure functions (search, list editing) - no Win32 in here.
use crate::i18n::tr;

/// What activating a row (or one of its buttons / options) does. Carried out by `actions::perform`.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    None,
    /// ShellExecute a target: `ms-settings:` page, .cpl, .msc, program, URL.
    Open(&'static str),
    /// Program + arguments (e.g. `control printers`).
    OpenArgs(&'static str, &'static str),
    /// A file or folder path.
    OpenPath(String),
    /// Sibling Gopher executable with arguments; `.2` is opened instead when it is not installed.
    Sibling(&'static str, &'static str, &'static str),
    /// Show another page, scrolled to the header with this English title ("" = top).
    Goto(usize, &'static str),
    ToExplorer,
    ToGopher,
    SignIn(bool),
    ShowHelper,
    Clip(bool),
    Dnd(bool),
    AutoUpdate(bool),
    CheckUpdates,
    PinMove(usize, bool),
    PinRemove(usize),
    /// Move a tray icon (value name under HKCU\Software\Gopher\Tray) back to the overflow panel.
    TrayHide(String),
    /// Default app of a category: true = the Gopher app, false = Windows default.
    Assoc(usize, bool),
    RegisterApps,
    Volume(i32),
    Mute(bool),
    AppTheme(bool),
    SysTheme(bool),
    PickWallpaper,
    Fit(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// Section title.
    Header,
    /// The big card at the top of the Gopher page.
    Hero,
    /// Plain explanatory text.
    Note,
    /// Name on the left, read-only value on the right.
    Info,
    /// Opens something (settings page, panel, another page).
    Link,
    Toggle,
    /// A push button on the right (`value` is its label).
    Button,
    /// Dropdown (`value` = current choice, `options` = the list).
    Choice,
    /// 0..=100 slider (`level`).
    Slider,
    /// Capacity bar (`level` = used, in 1/1000).
    Bar,
    /// A list entry with small glyph buttons on the right (`btns`).
    Entry,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub kind: Kind,
    /// Segoe MDL2 glyph left of the title ('\0' = none).
    pub glyph: char,
    /// File whose shell icon is shown left of the title ("" = none).
    pub icon: String,
    pub title: String,
    /// English source string of the title ("" for names and paths).
    pub src: &'static str,
    pub desc: String,
    pub value: String,
    /// Extra search terms: the English title and keywords, whatever the UI language is.
    pub keys: String,
    pub act: Act,
    pub on: bool,
    pub level: i32,
    /// Entry rows: (glyph, action, enabled).
    pub btns: Vec<(char, Act, bool)>,
    /// Choice rows: (label, action).
    pub options: Vec<(String, Act)>,
    /// Color swatch right of an Info row (0x00BBGGRR), -1 = none.
    pub swatch: i64,
}

impl Row {
    /// A row whose title is a translatable source string.
    pub fn new(kind: Kind, title: &'static str) -> Row {
        let mut r = Row::raw(kind, tr(title).to_string());
        r.keys = title.to_string();
        r.src = title;
        r
    }
    /// A row with a literal title (names, paths).
    pub fn raw(kind: Kind, title: String) -> Row {
        Row { kind, glyph: '\0', icon: String::new(), title, src: "", desc: String::new(), value: String::new(), keys: String::new(), act: Act::None, on: false, level: 0, btns: Vec::new(), options: Vec::new(), swatch: -1 }
    }
    pub fn header(title: &'static str) -> Row {
        Row::new(Kind::Header, title)
    }
    pub fn note(text: &'static str) -> Row {
        Row::new(Kind::Note, text)
    }
    pub fn link(glyph: char, title: &'static str, desc: &'static str, act: Act) -> Row {
        Row::new(Kind::Link, title).glyph(glyph).desc(tr(desc)).act(act)
    }
    pub fn info(title: &'static str, value: String) -> Row {
        let mut r = Row::new(Kind::Info, title);
        r.value = value;
        r
    }
    /// `flip(new_state)` builds the action that changes the setting.
    pub fn toggle(title: &'static str, desc: &'static str, on: bool, flip: fn(bool) -> Act) -> Row {
        let mut r = Row::new(Kind::Toggle, title).desc(tr(desc)).act(flip(!on));
        r.on = on;
        r
    }
    pub fn button(title: &'static str, desc: &'static str, label: &'static str, act: Act) -> Row {
        let mut r = Row::new(Kind::Button, title).desc(tr(desc)).act(act);
        r.value = tr(label).to_string();
        r
    }
    pub fn choice(title: &'static str, desc: &'static str, current: usize, options: Vec<(String, Act)>) -> Row {
        let mut r = Row::new(Kind::Choice, title).desc(tr(desc));
        r.value = options.get(current).map(|o| o.0.clone()).unwrap_or_default();
        r.options = options;
        r
    }
    pub fn glyph(mut self, g: char) -> Row {
        self.glyph = g;
        self
    }
    pub fn desc(mut self, d: &str) -> Row {
        self.desc = d.to_string();
        self
    }
    pub fn act(mut self, a: Act) -> Row {
        self.act = a;
        self
    }
    pub fn keys(mut self, k: &str) -> Row {
        self.keys.push(' ');
        self.keys.push_str(k);
        self
    }

    /// Can the row take the keyboard focus / be activated?
    pub fn focusable(&self) -> bool {
        match self.kind {
            Kind::Header | Kind::Hero | Kind::Note | Kind::Info | Kind::Bar => false,
            Kind::Entry => !self.btns.is_empty(),
            Kind::Choice => !self.options.is_empty(),
            Kind::Slider => true,
            _ => self.act != Act::None,
        }
    }

    /// Does the row show up in search results?
    fn searchable(&self) -> bool {
        !matches!(self.kind, Kind::Header | Kind::Hero | Kind::Note)
    }
}

// ---------- search ----------

/// Lower-case and strip the accents of Portuguese / Western European letters, so that
/// "atualizacao" finds "Atualização".
pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            _ => c,
        })
        .collect()
}

/// Every word of the query must occur somewhere in the row's title, description, value or keys.
pub fn matches(row: &Row, query: &str) -> bool {
    let hay = fold(&format!("{} {} {} {}", row.title, row.desc, row.value, row.keys));
    let q = fold(query);
    let mut words = q.split_whitespace().peekable();
    words.peek().is_some() && words.all(|w| hay.contains(w))
}

/// Search all pages. The result is a row list of its own: one header per page that has hits
/// (the page name), followed by the matching rows.
pub fn search(pages: &[(String, Vec<Row>)], query: &str) -> Vec<Row> {
    let mut out = Vec::new();
    for (name, rows) in pages {
        let hits: Vec<&Row> = rows.iter().filter(|r| r.searchable() && matches(r, query)).collect();
        // A page whose name matches lists nothing extra: its rows must match themselves.
        if hits.is_empty() {
            continue;
        }
        out.push(Row::raw(Kind::Header, name.clone()));
        out.extend(hits.into_iter().cloned());
    }
    out
}

// ---------- pinned apps list ----------

/// Move entry `i` one place up or down. Out-of-range moves leave the list unchanged.
pub fn pins_move(list: &[String], i: usize, up: bool) -> Vec<String> {
    let mut v = list.to_vec();
    if i >= v.len() {
        return v;
    }
    if up && i > 0 {
        v.swap(i, i - 1);
    } else if !up && i + 1 < v.len() {
        v.swap(i, i + 1);
    }
    v
}

pub fn pins_remove(list: &[String], i: usize) -> Vec<String> {
    let mut v = list.to_vec();
    if i < v.len() {
        v.remove(i);
    }
    v
}

/// Display name of a pinned item: file name without ".lnk" / ".exe"; for shell app ids
/// (`shell:AppsFolder\Family!App`) the part that identifies the app.
pub fn pin_name(path: &str) -> String {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let low = name.to_ascii_lowercase();
    let cut = if low.ends_with(".lnk") || low.ends_with(".exe") { name.len() - 4 } else { name.len() };
    let n = name.get(..cut).unwrap_or(name);
    if n.is_empty() {
        path.to_string()
    } else {
        n.to_string()
    }
}

// ---------- default apps ----------

/// A default-apps category: (title, Gopher app name, its exe, extensions it stands for).
/// The extension lists mirror crates/gopen/src/types.rs.
pub struct Cat {
    pub title: &'static str,
    pub app: &'static str,
    pub exe: &'static str,
    pub exts: &'static [&'static str],
}

pub const CATS: [Cat; 4] = [
    Cat {
        title: "Photos",
        app: "Gopher Photos",
        exe: "gview.exe",
        exts: &[
            "jpg", "jpeg", "jpe", "jfif", "png", "bmp", "dib", "gif", "tif", "tiff", "ico", "webp", "heic", "heif", "avif", "jxr", "wdp", "hdp", "dds", "hif", "tga", "qoi",
            "ppm", "pgm", "pbm", "pnm", "pam", "hdr", "ff", "svg", "svgz", "jxl", "jp2", "j2k", "j2c", "jpf", "jpx", "psb", "pcx", "dng", "cr2", "cr3", "crw", "nef", "nrw", "arw",
            "sr2", "srf", "orf", "rw2", "raf", "pef", "srw", "erf", "kdc", "mrw", "x3f", "rwl", "3fr",
        ],
    },
    Cat {
        title: "Text",
        app: "Gopher Notes",
        exe: "gnote.exe",
        exts: &[
            "txt", "log", "ini", "cfg", "conf", "md", "markdown", "json", "jsonc", "xml", "yml", "yaml", "toml", "csv", "tsv", "nfo", "diz", "srt", "diff", "patch", "inf",
            "lock", "properties", "env", "gitignore", "editorconfig",
        ],
    },
    Cat {
        title: "Music & video",
        app: "Gopher Player",
        exe: "gplay.exe",
        exts: &[
            "mp3", "m4a", "aac", "flac", "wav", "wma", "ogg", "oga", "opus", "m4b", "mka", "ac3", "aif", "aiff", "amr", "mp4", "m4v", "mkv", "webm", "avi", "mov", "wmv",
            "mpg", "mpeg", "m2ts", "mts", "3gp", "3g2", "asf", "ogv",
        ],
    },
    Cat { title: "Image editor", app: "Gopher Paint", exe: "gpaint.exe", exts: &["psd", "gpaint"] },
];

/// Value stored in HKCU\Software\Gopher\Assoc\.<ext> for "let Windows decide".
pub const ASSOC_WINDOWS: &str = "windows";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Choice {
    Gopher,
    Windows,
    /// The user picked other programs for some of the types (gopen's "Open with" dialog).
    Custom,
}

/// State of a category from the stored per-extension values (`get(".ext")`).
/// No value = gopen's built-in default, i.e. the Gopher app.
pub fn cat_state(exts: &[&str], get: &dyn Fn(&str) -> Option<String>) -> Choice {
    let (mut win, mut other) = (0, 0);
    for e in exts {
        match get(&format!(".{e}")) {
            Some(v) if v.eq_ignore_ascii_case(ASSOC_WINDOWS) => win += 1,
            Some(v) if !v.is_empty() => other += 1,
            _ => {}
        }
    }
    if win == exts.len() && win > 0 {
        Choice::Windows
    } else if win == 0 && other == 0 {
        Choice::Gopher
    } else {
        Choice::Custom
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<(String, Vec<Row>)> {
        vec![
            ("Gopher".to_string(), vec![Row::header("Taskbar"), Row::toggle("Do not disturb", "", false, Act::Dnd), Row::toggle("Clipboard history", "Win+V", true, Act::Clip)]),
            (
                "System".to_string(),
                vec![Row::header("Sound"), Row::link('\0', "Sound settings", "", Act::Open("ms-settings:sound")).keys("audio speakers"), Row::raw(Kind::Info, "Atualização".into())],
            ),
        ]
    }

    #[test]
    fn fold_strips_accents_and_case() {
        assert_eq!(fold("Atualização ÁÉÍÓÚ Ç"), "atualizacao aeiou c");
    }

    #[test]
    fn search_finds_by_title_keys_and_groups_by_page() {
        let r = search(&rows(), "sound");
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].kind, r[0].title.as_str()), (Kind::Header, "System"));
        assert_eq!(r[1].act, Act::Open("ms-settings:sound"));
        // keyword only
        assert_eq!(search(&rows(), "speakers").len(), 2);
        // description
        assert_eq!(search(&rows(), "win+v")[1].title, "Clipboard history");
        // accent-insensitive
        assert_eq!(search(&rows(), "ATUALIZACAO").len(), 2);
    }

    #[test]
    fn search_needs_every_word_and_skips_headers() {
        assert!(search(&rows(), "sound zzz").is_empty());
        assert!(search(&rows(), "taskbar").is_empty()); // only a header has it
        assert!(search(&rows(), "   ").is_empty());
        assert_eq!(search(&rows(), "not disturb").len(), 2);
    }

    #[test]
    fn toggle_action_is_the_opposite_state() {
        assert_eq!(Row::toggle("Do not disturb", "", false, Act::Dnd).act, Act::Dnd(true));
        assert_eq!(Row::toggle("Do not disturb", "", true, Act::Dnd).act, Act::Dnd(false));
    }

    #[test]
    fn focusable_rows() {
        assert!(!Row::header("Sound").focusable());
        assert!(!Row::info("Version", "1".into()).focusable());
        assert!(Row::link('\0', "Sound settings", "", Act::Open("x")).focusable());
        assert!(!Row::choice("Fit", "", 0, vec![]).focusable());
    }

    #[test]
    fn pins_editing() {
        let l: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        assert_eq!(pins_move(&l, 1, true), ["b", "a", "c"]);
        assert_eq!(pins_move(&l, 1, false), ["a", "c", "b"]);
        assert_eq!(pins_move(&l, 0, true), ["a", "b", "c"]);
        assert_eq!(pins_move(&l, 2, false), ["a", "b", "c"]);
        assert_eq!(pins_move(&l, 9, true), ["a", "b", "c"]);
        assert_eq!(pins_remove(&l, 0), ["b", "c"]);
        assert_eq!(pins_remove(&l, 3), ["a", "b", "c"]);
    }

    #[test]
    fn pin_names() {
        assert_eq!(pin_name(r"C:\Users\x\Pinned\Firefox.lnk"), "Firefox");
        assert_eq!(pin_name(r"D:\apps\tool.EXE"), "tool");
        assert_eq!(pin_name(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App");
        assert_eq!(pin_name(".lnk"), ".lnk");
    }

    #[test]
    fn category_state() {
        let exts = ["a", "b"];
        assert_eq!(cat_state(&exts, &|_| None), Choice::Gopher);
        assert_eq!(cat_state(&exts, &|_| Some("windows".into())), Choice::Windows);
        assert_eq!(cat_state(&exts, &|e| (e == ".a").then(|| "Windows".to_string())), Choice::Custom);
        assert_eq!(cat_state(&exts, &|e| (e == ".b").then(|| r"C:\x\y.exe".to_string())), Choice::Custom);
        assert_eq!(cat_state(&[], &|_| None), Choice::Gopher);
    }

    #[test]
    fn categories_have_no_duplicate_extensions() {
        for c in &CATS {
            for (i, e) in c.exts.iter().enumerate() {
                assert!(!c.exts[..i].contains(e), "{e} twice in {}", c.title);
            }
        }
    }
}
