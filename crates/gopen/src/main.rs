//! gopen: Gopher's file-association helper.
//!
//!   gopen --register | --unregister     per-user file associations for the Gopher apps (HKCU only)
//!   gopen --open <file>                 open with the user's Gopher choice, the Gopher default, or Windows
//!   gopen --edit <file>                 images -> gpaint, text -> gnote, else the shell "edit" verb
//!   gopen <file> | --with <file>        the "Open with" dialog
//!
//! Hidden (tests): --root <name> redirects every registry write under HKCU\Software\Gopher\Test\<name>;
//! --which / --which-edit <file> print the resolver's decision without starting anything;
//! --lang en|pt, --dark, --light, --noactivate, --sel <row>, --check, --scroll <rows> for the dialog.
#![windows_subsystem = "windows"]

mod assoc;
mod dlg;
mod i18n;
mod reg;
mod resolve;
mod types;

use gcore::windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};

fn main() {
    let mut args = std::env::args().skip(1);
    let mut cmd = String::new();
    let mut file = String::new();
    let mut lang: Option<String> = None;
    let mut o = dlg::Opts::default();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--register" | "--unregister" => cmd = a,
            "--open" | "--edit" | "--with" | "--which" | "--which-edit" => {
                cmd = a;
                file = args.next().unwrap_or_default();
            }
            "--root" => reg::set_root(&args.next().unwrap_or_default()),
            "--lang" => lang = args.next(),
            "--dark" => o.dark = Some(true),
            "--light" => o.dark = Some(false),
            "--noactivate" => o.no_activate = true,
            "--check" => o.check = true,
            "--sel" => o.sel = args.next().and_then(|v| v.parse().ok()),
            "--scroll" => o.scroll = args.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            _ if cmd.is_empty() && !a.starts_with("--") => {
                cmd = "--with".into();
                file = a;
            }
            _ => {}
        }
    }
    // Test hook: with GOPEN_LOG=<file> the request is only recorded, nothing is opened or written.
    // A copy named gopenlog.exe does the same into gopenlog.txt next to it (stands in for an app).
    let me = std::env::current_exe().unwrap_or_default();
    let stand_in = me.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("gopenlog")).then(|| me.with_extension("txt").to_string_lossy().into_owned());
    if let Some(log) = std::env::var("GOPEN_LOG").ok().or(stand_in) {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
            let _ = writeln!(f, "{cmd} {file}");
        }
        return;
    }
    i18n::init(lang.as_deref());
    match cmd.as_str() {
        "--register" => print!("{}", assoc::register()),
        "--unregister" => print!("{}", assoc::unregister(true)),
        "--which" => println!("{:?}", resolve::decide_open(&file)),
        "--which-edit" => println!("{:?}", resolve::decide_edit(&file)),
        _ if file.is_empty() => {}
        _ => unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            match cmd.as_str() {
                "--open" => resolve::open(&file),
                "--edit" => resolve::edit(&file),
                _ => dlg::show(&file, &o),
            }
        },
    }
}
