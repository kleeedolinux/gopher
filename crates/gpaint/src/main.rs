//! gpaint: a small, fast paint program with layers for the Gopher suite.
//!
//! Layout of the crate: `px`, `geom`, `tiles`, `doc`, `comp`, `raster`, `fill`, `xform`,
//! `adjust`, `format`, `view` and `editor` are the pure-Rust core (no Win32 types, unit
//! tested); `io`, `textr`, `script`, `ui`, `dlg` and `app` are the Windows side.
#![windows_subsystem = "windows"]

mod adjust;
mod app;
mod chrome;
mod comp;
mod dlg;
mod doc;
mod editor;
mod fill;
mod format;
mod geom;
mod io;
mod psd;
mod px;
mod raster;
mod script;
mod textr;
mod tiles;
mod ui;
mod view;
mod xform;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests2;

/// Command line. Normal use is `gpaint.exe [file]`; the rest are hidden test switches.
#[derive(Default)]
pub struct Args {
    pub file: Option<String>,
    /// `--script <file>`: replay tool actions (see script.rs).
    pub script: Option<String>,
    /// `--export <png>`: save the flattened result and exit.
    pub export: Option<String>,
    /// `--log <file>`: where script failures and timings are written.
    pub log: Option<String>,
    /// `--hidden`: never create a window.
    pub hidden: bool,
    /// `--noactivate`: show the window without taking focus (for screenshots).
    pub noactivate: bool,
    /// `--bench <file>`: replay a long brush stroke on 4000x3000 and write timings.
    pub bench: Option<String>,
    /// `--startlog <file>`: write the time from process start to the first painted frame.
    pub startlog: Option<String>,
    /// `--ui <name>`: open a dialog right after start (for screenshots).
    pub ui: Option<String>,
    /// `--layers <n>`: with --bench / tests, start with n layers on 4000x3000.
    pub layers: Option<u32>,
    /// `--size WxH`: initial canvas size.
    pub size: Option<(i32, i32)>,
    /// `--theme dark|light`: ignore the system setting (for screenshots).
    pub theme: Option<bool>,
    /// `--offscreen`: place the window outside the visible desktop (automated tests).
    pub offscreen: bool,
}

fn parse_args() -> Args {
    let mut a = Args::default();
    let mut it = std::env::args_os().skip(1).map(|s| s.to_string_lossy().into_owned());
    while let Some(s) = it.next() {
        match s.as_str() {
            "--script" => a.script = it.next(),
            "--export" => a.export = it.next(),
            "--log" => a.log = it.next(),
            "--hidden" => a.hidden = true,
            "--noactivate" => a.noactivate = true,
            "--offscreen" => a.offscreen = true,
            "--bench" => a.bench = it.next(),
            "--startlog" => a.startlog = it.next(),
            "--ui" => a.ui = it.next(),
            "--layers" => a.layers = it.next().and_then(|v| v.parse().ok()),
            "--theme" => a.theme = it.next().map(|v| v == "dark"),
            "--size" => {
                a.size = it.next().and_then(|v| {
                    let (w, h) = v.split_once(['x', 'X'])?;
                    Some((w.parse().ok()?, h.parse().ok()?))
                })
            }
            _ if s.starts_with("--") => {}
            _ if a.file.is_none() && !s.is_empty() => a.file = Some(std::path::absolute(&s).map(|p| p.to_string_lossy().into_owned()).unwrap_or(s)),
            _ => {}
        }
    }
    a
}

fn main() {
    let args = parse_args();
    let code = if args.bench.is_some() {
        app::bench(&args)
    } else if args.hidden {
        app::headless(&args)
    } else {
        app::run(args)
    };
    std::process::exit(code);
}
