<p align="center">
  <img src="assets/banner.svg" alt="gopher - Replace the shit Windows Explorer" width="100%">
</p>

<p align="center">
  <b>A Windows 10 shell written in Rust that digs Explorer out of your session.</b><br>
  Same look. None of the weight.
</p>

<p align="center">
  <a href="https://github.com/kleeedolinux/gopher/releases/latest"><img alt="release" src="https://img.shields.io/github/v/release/kleeedolinux/gopher?color=F5A524&labelColor=0E0F11"></a>
  <a href="https://github.com/kleeedolinux/gopher/actions/workflows/release.yml"><img alt="build" src="https://img.shields.io/github/actions/workflow/status/kleeedolinux/gopher/release.yml?color=F5A524&labelColor=0E0F11"></a>
  <img alt="platform" src="https://img.shields.io/badge/Windows%2010%2F11-x64-F5A524?labelColor=0E0F11">
</p>

## Install

Open PowerShell and paste:

```powershell
irm https://raw.githubusercontent.com/kleeedolinux/gopher/main/install.ps1 | iex
```

It downloads the latest release, checks its SHA-256, puts everything in `%LOCALAPPDATA%\Gopher`,
adds the apps to your Start menu and makes Gopher your shell. Sign out and back in, and Explorer
is gone. No admin rights, nothing outside your user profile.

| I want to... | Run |
|---|---|
| keep Explorer and only try the apps and the bar | `& ([scriptblock]::Create((irm https://raw.githubusercontent.com/kleeedolinux/gopher/main/install.ps1))) -NoShell` |
| go back to Explorer | `gshell.exe --uninstall`, then sign out |
| remove everything | the same line as above with `-Uninstall` |
| recover from an empty screen | `Ctrl+Shift+Esc` > *File* > *Run new task* > `explorer.exe` |

---

## Why

`explorer.exe` is not a file manager. It is your taskbar, your Start menu, your desktop, your
tray, and a pile of helper processes that sit on hundreds of megabytes and wake up whenever they
feel like it, including while you are in a game.

Gopher is a replacement shell plus the apps you actually open every day. It looks like
Windows 10, it is made of small native executables, and anything that is not on screen is not
running.

Measured on the development machine (Windows 10 LTSC 21H2, release builds, Gopher running next to
a live Explorer session):

| Process | Working set | Private memory |
|---|---:|---:|
| **`gshell`** - taskbar, Start, tray, notifications | **2.7 MB** idle | **6.8 MB** |
| `explorer.exe` (shell) | 162.5 MB | 327.7 MB |
| `StartMenuExperienceHost` | 86.8 MB | 57.6 MB |
| `ShellExperienceHost` | 51.1 MB | 58.0 MB |
| `SearchApp` | 184.5 MB | 161.1 MB |

Idle CPU of the shell: 0 ms over 45 seconds. Nothing ticks except a clock that wakes once a
minute.

<p align="center">
  <img src="assets/taskbar-start.png" alt="Start button and grouped task buttons">
  &nbsp;&nbsp;&nbsp;
  <img src="assets/taskbar-tray.png" alt="Tray, network, volume and clock">
</p>

## What is in the burrow

<p align="center"><img src="assets/icons-sheet.png" alt="Gopher app icons" width="760"></p>

| App | Replaces | State |
|---|---|---|
| `gshell` | taskbar, Start menu, desktop, tray, notifications, Win-key shortcuts | runs as the real shell on the development machine; young, expect bugs |
| `gfiles` | File Explorer | works |
| `gview` | Photos | works |
| `gnote` | Notepad | works |
| `gtask` | Task Manager | works |
| `gplay` | Movies & TV / Groove | works |
| `gsnap` | Snip & Sketch / PrintScreen | works |
| `gflyout` | calendar, network and volume flyouts | works |
| `gpaint` | Paint | works (new) |

"Works" means it builds, runs and was checked on screen. Most interactive paths were verified by
driving the apps with posted messages and screenshots, not by a human clicking through every
menu. Expect rough edges.

## What Windows does not do

**Shell**
- The whole shell is one process of a few megabytes instead of five processes of hundreds.
- Flyouts (calendar, Wi-Fi, volume) are separate tiny programs that exist only while open.
- It steps behind fullscreen apps and holds notifications until you are out of the game.
- Notifications from both worlds in one center: classic tray balloons and modern toasts.
- Start menu is a launcher: type and press Enter. No ads, no tiles you did not ask for.

**gfiles**
- Tabs, a one-row command bar instead of the ribbon, and a breadcrumb you can type into.
- A folder with 100,000 files opens without building 100,000 rows.
- Thumbnails and previews are generated only for what is on screen.
- It is also the file chooser for every other Gopher app, so Ctrl+O never opens Explorer.

**gview**
- Decodes straight to window size: a 24 MP JPEG opens in about 33 ms and costs about 14 MB.
- Full resolution is decoded only when you zoom in, and dropped again when you zoom out.
- Opens what Photos on a clean Windows 10 will not: WebP, HEIC, JPEG XL, JPEG 2000, SVG, PSD,
  TGA, QOI, PCX, HDR and camera RAW. AVIF is not supported yet.

**gnote**
- Tabs. Find and replace inside the window. Keeps the file's encoding and line endings as they
  were. 14 MB with four tabs open.

**gtask**
- Apps, background and Windows processes in sections, like the original, with every column
  sortable, at about 1% of one core while open and nothing when minimized.
- Suspend and resume a process, lower its priority, trim memory of everything in one click.

**gplay**
- Hardware-decoded video through Media Foundation, 31 MB for music, zero CPU when paused.

**gpaint**
- As simple as Paint, with what Paint lacks: layers with blend modes, real transparency on a
  checkerboard, a floating selection you can move, scale and rotate before committing, and
  undo for everything.
- PNG round trips are lossless, including the alpha channel. Copy and paste keep transparency.
- Opens and saves layered PSD.

**gsnap**
- Full screen, window or region to the clipboard and `Pictures\Screenshots`. The process exists
  only while you take the shot.

<p align="center"><img src="assets/files-dark.png" alt="gfiles" width="760"></p>
<p align="center"><img src="assets/photos.png" alt="gview" width="760"></p>

## Build

Rust stable, target `x86_64-pc-windows-gnullvm`, linked with
[llvm-mingw](https://github.com/mstorsjo/llvm-mingw).

```sh
rustup target add x86_64-pc-windows-gnullvm
cargo build --release
```

`.cargo/config.toml` points at the linker and `dlltool` of an llvm-mingw install. Change the two
paths there to wherever yours lives, or override them with the environment variables the release
workflow uses. Binaries end up in
`target/x86_64-pc-windows-gnullvm/release/`. Keep them in one folder: the apps find each other
as siblings.

`main` moves fast. If a crate that is marked "in progress" above does not compile, build the
others with `cargo build --release -p gshell -p gview ...`.

## Two ways to run it

**As your shell** (what the installer sets up): Gopher owns the taskbar, the desktop, the tray,
the Win key and your startup programs. `explorer.exe` is not started at all.

**On top of Explorer** (test mode): run `gshell.exe` while Explorer is running. Gopher notices
and only draws its taskbar over Explorer's; nothing on the system changes. `gshell.exe --exit`
stops it. A Gopher started this way does not take the Win key; that needs shell mode.

```
gshell.exe --install     # make Gopher the shell for this user, then sign out and in
gshell.exe --uninstall   # give the session back to Explorer
gshell.exe --exit        # stop a running Gopher
```

## Releases

Pushing a tag like `v0.1.0` runs `.github/workflows/release.yml`: it builds and tests every
app on a clean Windows runner and publishes `gopher-windows-x64.zip` with its checksum.

## Layout

```
crates/
  gcore     shared Win32 helpers (strings, DPI, paint, theme, file chooser)
  gshell    the shell
  gfiles    file manager and file chooser
  gview     photo viewer
  gnote     notepad
  gtask     task manager
  gplay     music and video player
  gsnap     screenshots
  gflyout   calendar / network / volume flyouts
  gpaint    paint
```

The shell and most apps depend on one crate: [`windows`](https://crates.io/crates/windows).
`gview` adds pure-Rust decoders for the formats Windows lacks.

## Identity

<img src="assets/logo.svg" width="72" align="left" alt="logo">

**Burrow black** `#0E0F11` · **Dirt amber** `#F5A524` · **Tooth white** `#F4F1EA`<br>
The mark is a tunnel bent into a G, with two teeth. Gophers dig. This one digs Explorer out.

<br clear="left">
