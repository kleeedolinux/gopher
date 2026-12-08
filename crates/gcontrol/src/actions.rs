//! Carries out the action behind a row. All changes go through `fx`, so `--dry-run` logs them.
use gcore::windows::Win32::Foundation::HWND;

use crate::fx;
use crate::i18n::tr;
use crate::model::{pins_move, pins_remove, Act, ASSOC_WINDOWS, CATS};
use crate::pages::{self, K_ASSOC, K_CLIP, K_SHELL, K_TASKBAR, K_TRAY, K_UPDATE};
use crate::shell;
use crate::sys;

/// What the window should do after an action.
#[derive(Debug, PartialEq)]
pub enum After {
    Nothing,
    /// Re-read the system state and rebuild the rows.
    Refresh,
    Goto(usize, &'static str),
}

/// Image types offered by the wallpaper picker.
const PICTURES: &str = "*.jpg;*.jpeg;*.png;*.bmp;*.gif;*.tif;*.tiff;*.webp";

pub fn perform(owner: Option<HWND>, act: &Act) -> After {
    match act {
        Act::None => return After::Nothing,
        Act::Open(t) => {
            fx::open(t, "");
            return After::Nothing;
        }
        Act::OpenArgs(t, a) => {
            fx::open(t, a);
            return After::Nothing;
        }
        Act::OpenPath(p) => {
            fx::open(p, "");
            return After::Nothing;
        }
        Act::Sibling(exe, args, fallback) => {
            if !fx::sibling(exe, args) {
                fx::open(fallback, "");
            }
            return After::Nothing;
        }
        Act::Goto(p, anchor) => return After::Goto(*p, anchor),
        Act::ToExplorer => {
            shell::switch_to_explorer(owner);
        }
        Act::ToGopher => {
            shell::switch_to_gopher(owner);
        }
        Act::SignIn(on) => {
            shell::set_signin(owner, *on);
        }
        Act::ShowHelper => {
            shell::start_helper(false);
        }
        Act::Clip(on) => {
            fx::set_dword(K_CLIP, "Enabled", *on as u32);
            // The running clipboard helper applies it at once (and starts / stops listening).
            fx::sibling("gclip.exe", if *on { "--on" } else { "--off" });
        }
        Act::Dnd(on) => {
            fx::set_dword(K_SHELL, "DoNotDisturb", *on as u32);
            shell::notify_settings(2);
        }
        Act::AutoUpdate(on) => {
            fx::set_dword(K_UPDATE, "AutoUpdate", *on as u32);
        }
        Act::CheckUpdates => {
            if !fx::sibling("gupdate.exe", "--ui") {
                fx::info(owner, tr("gupdate.exe was not found next to gcontrol.exe."), tr("Control Center"));
            }
            return After::Nothing;
        }
        Act::PinMove(i, up) => {
            fx::set_multi(K_TASKBAR, "Pins", &pins_move(&pages::pins(), *i, *up));
            shell::notify_settings(1);
        }
        Act::PinRemove(i) => {
            fx::set_multi(K_TASKBAR, "Pins", &pins_remove(&pages::pins(), *i));
            shell::notify_settings(1);
        }
        Act::TrayHide(name) => {
            fx::del_value(K_TRAY, name);
            shell::notify_settings(3);
        }
        Act::Assoc(cat, gopher) => {
            let Some(c) = CATS.get(*cat) else { return After::Nothing };
            for e in c.exts {
                let name = format!(".{e}");
                if *gopher {
                    fx::del_value(K_ASSOC, &name);
                } else {
                    fx::set_sz(K_ASSOC, &name, ASSOC_WINDOWS);
                }
            }
        }
        Act::RegisterApps => {
            if !fx::sibling("gopen.exe", "--register") {
                fx::info(owner, tr("gopen.exe was not found next to gcontrol.exe."), tr("Control Center"));
            }
            return After::Nothing;
        }
        Act::Volume(l) => {
            fx::set_volume(*l);
            return After::Nothing; // the slider already shows the new level
        }
        Act::Mute(on) => fx::set_mute(*on),
        Act::AppTheme(dark) => {
            fx::set_dword(sys::PERSONALIZE, "AppsUseLightTheme", !*dark as u32);
            fx::broadcast_setting("ImmersiveColorSet");
        }
        Act::SysTheme(dark) => {
            fx::set_dword(sys::PERSONALIZE, "SystemUsesLightTheme", !*dark as u32);
            fx::broadcast_setting("ImmersiveColorSet");
        }
        Act::PickWallpaper => {
            let cur = sys::wallpaper();
            let dir = std::path::Path::new(&cur).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            if fx::dry() {
                fx::log(&format!("pick picture (gfiles --pick, filter {PICTURES}, folder {dir}); then wallpaper <chosen file>"));
                return After::Nothing;
            }
            match gcore::pick_files(owner, false, &dir, PICTURES) {
                gcore::Pick::Chosen(files) => {
                    if let Some(f) = files.first() {
                        fx::set_wallpaper(f);
                    }
                }
                gcore::Pick::Cancelled => return After::Nothing,
                gcore::Pick::Unavailable => {
                    // No Gopher file chooser installed: Windows' own background page has one.
                    fx::open("ms-settings:personalization-background", "");
                    return After::Nothing;
                }
            }
        }
        Act::Fit(i) => {
            let Some(f) = sys::FITS.get(*i) else { return After::Nothing };
            fx::set_sz(sys::DESKTOP, "WallpaperStyle", f.1);
            fx::set_sz(sys::DESKTOP, "TileWallpaper", f.2);
            // Re-apply the current picture so the new mode is used right away.
            fx::set_wallpaper(&sys::wallpaper());
        }
    }
    After::Refresh
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(a: Act) -> (After, Vec<String>) {
        fx::take_log();
        let after = perform(None, &a);
        (after, fx::take_log())
    }

    #[test]
    fn do_not_disturb_writes_the_shell_value() {
        let (after, log) = run(Act::Dnd(true));
        assert_eq!(after, After::Refresh);
        assert_eq!(log[0], "reg set HKCU\\Software\\Gopher\\Shell [DoNotDisturb] = dword:1");
        assert_eq!(run(Act::Dnd(false)).1[0], "reg set HKCU\\Software\\Gopher\\Shell [DoNotDisturb] = dword:0");
    }

    #[test]
    fn clipboard_and_updates() {
        let (_, log) = run(Act::Clip(false));
        assert_eq!(log[0], "reg set HKCU\\Software\\Gopher\\Clipboard [Enabled] = dword:0");
        assert!(log[1].contains("gclip.exe") && log[1].contains("--off"), "{log:?}");
        assert_eq!(run(Act::AutoUpdate(true)).1, ["reg set HKCU\\Software\\Gopher\\Update [AutoUpdate] = dword:1"]);
    }

    #[test]
    fn theme_writes_personalize_and_broadcasts() {
        let (_, log) = run(Act::AppTheme(true));
        assert_eq!(log, [format!("reg set HKCU\\{} [AppsUseLightTheme] = dword:0", sys::PERSONALIZE), "broadcast WM_SETTINGCHANGE ImmersiveColorSet".to_string()]);
        let (_, log) = run(Act::SysTheme(false));
        assert_eq!(log[0], format!("reg set HKCU\\{} [SystemUsesLightTheme] = dword:1", sys::PERSONALIZE));
    }

    #[test]
    fn default_app_choice_touches_every_extension_of_the_category() {
        let (_, log) = run(Act::Assoc(1, false));
        assert_eq!(log.len(), CATS[1].exts.len());
        assert_eq!(log[0], "reg set HKCU\\Software\\Gopher\\Assoc [.txt] = sz:windows");
        let (_, log) = run(Act::Assoc(1, true));
        assert_eq!(log[0], "reg delete HKCU\\Software\\Gopher\\Assoc [.txt]");
        assert_eq!(run(Act::Assoc(99, true)).0, After::Nothing);
    }

    #[test]
    fn fit_mode_writes_style_tile_and_reapplies() {
        let (_, log) = run(Act::Fit(3)); // Tile
        assert_eq!(log[0], "reg set HKCU\\Control Panel\\Desktop [WallpaperStyle] = sz:0");
        assert_eq!(log[1], "reg set HKCU\\Control Panel\\Desktop [TileWallpaper] = sz:1");
        assert!(log[2].starts_with("wallpaper "));
    }

    #[test]
    fn links_only_open_and_never_refresh() {
        let (after, log) = run(Act::Open("ms-settings:display"));
        assert_eq!((after, log), (After::Nothing, vec!["open ms-settings:display".to_string()]));
        let (_, log) = run(Act::OpenArgs("control.exe", "printers"));
        assert_eq!(log, ["open control.exe printers"]);
        // sibling not installed next to the test binary -> the fallback is opened
        let (_, log) = run(Act::Sibling("gtask.exe", "--tab 2", "ms-settings:startupapps"));
        assert_eq!(log.last().map(String::as_str), Some("open ms-settings:startupapps"));
        assert_eq!(run(Act::Goto(0, "Default apps")).0, After::Goto(0, "Default apps"));
    }

    #[test]
    fn volume_and_mute_are_logged_not_applied() {
        assert_eq!(run(Act::Volume(37)).1, ["volume 37%"]);
        assert_eq!(run(Act::Mute(true)).1, ["mute true"]);
    }

    #[test]
    fn pin_removal_writes_the_shortened_list() {
        let (_, log) = run(Act::PinRemove(usize::MAX)); // out of range: list unchanged, still written
        assert!(log[0].starts_with("reg set HKCU\\Software\\Gopher\\Taskbar [Pins] = multi:"));
    }

    #[test]
    fn fit_index_roundtrip() {
        for (i, f) in sys::FITS.iter().enumerate() {
            assert_eq!(sys::fit_index(f.1, f.2), i);
        }
        assert_eq!(sys::fit_index("99", ""), 0);
    }
}
