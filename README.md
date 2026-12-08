<p align="center">
  <img src="assets/banner.svg" alt="gopher - Replace the shit Windows Explorer" width="100%">
</p>

<p align="center">
  <a href="https://github.com/kleeedolinux/gopher/releases/latest"><img alt="release" src="https://img.shields.io/github/v/release/kleeedolinux/gopher?color=F5A524&labelColor=0E0F11"></a>
  <a href="https://github.com/kleeedolinux/gopher/actions/workflows/release.yml"><img alt="build" src="https://img.shields.io/github/actions/workflow/status/kleeedolinux/gopher/release.yml?color=F5A524&labelColor=0E0F11"></a>
  <img alt="platform" src="https://img.shields.io/badge/Windows%2010%2F11-x64-F5A524?labelColor=0E0F11">
  <img alt="language" src="https://img.shields.io/badge/100%25-Rust-F5A524?labelColor=0E0F11">
</p>

<h3 align="center">Windows 10, minus Explorer.</h3>

<p align="center">
Gopher is a shell and a set of everyday apps written in Rust.<br>
It looks like the Windows you know. It weighs a few megabytes. It does nothing when you are not looking at it.
</p>

<p align="center">
  <img src="assets/taskbar-start.png" alt="Start button and grouped task buttons">
  &nbsp;&nbsp;&nbsp;
  <img src="assets/taskbar-tray.png" alt="Tray, network, volume and clock">
</p>

---

## Install

Open PowerShell and paste:

```powershell
irm https://raw.githubusercontent.com/kleeedolinux/gopher/main/install.ps1 | iex
```

A short menu asks what you want. The default installs everything into `%LOCALAPPDATA%\Gopher`
and makes Gopher your shell; sign out, sign in, and Explorer is no longer running.

No admin rights. Nothing outside your user profile. The download is checked against its
SHA-256 before anything is unpacked.

| I want to... | Do this |
|---|---|
| only try it, keep Explorer | pick **2** in the menu, then run `gshell.exe` |
| go back to Explorer | `gshell.exe --uninstall`, then sign out |
| remove everything | run the installer again and pick **Uninstall** |
| recover from an empty screen | `Ctrl+Shift+Esc` > *File* > *Run new task* > `explorer.exe` |

## The problem

`explorer.exe` is not a file manager. It is your taskbar, your Start menu, your desktop and
your tray, with a row of helper processes behind it. Together they hold hundreds of megabytes
and wake up whenever they like, including in the middle of a game.

This is one Windows 10 session, measured on the development machine:

| Process | Working set | Private memory |
|---|---:|---:|
| `explorer.exe` (shell) | 162.5 MB | 327.7 MB |
| `SearchApp` | 184.5 MB | 161.1 MB |
| `StartMenuExperienceHost` | 86.8 MB | 57.6 MB |
| `ShellExperienceHost` | 51.1 MB | 58.0 MB |
| **`gshell`**, doing all of their jobs | **2.7 MB** idle | **6.8 MB** |

Idle CPU of the Gopher shell over 45 seconds: **0 ms**. The only thing that ticks is a clock
that wakes once a minute.

## What you get

<table>
<tr>
  <td align="center" width="88"><img src="assets/icons/gshell.svg" width="48"><br><b>gshell</b></td>
  <td>The shell. Taskbar with grouped windows and live thumbnails, pinning and drag to reorder,
  Start menu with program folders and type-to-search, desktop, tray with overflow, notifications
  and a notification center, task view on Win+Tab, the Win-key shortcuts. Steps out of the way of fullscreen apps and
  holds notifications until you leave the game.</td>
</tr>
<tr>
  <td align="center"><img src="assets/icons/gfiles.svg" width="48"><br><b>gfiles</b></td>
  <td>File manager. Tabs, a breadcrumb you can type into, a folder tree, one row of commands
  instead of a ribbon, thumbnails and a preview pane. A folder with 100,000 files is ready in
  about 0.2 s. Also the open/save dialog of every other Gopher app.</td>
</tr>
<tr>
  <td align="center"><img src="assets/icons/gview.svg" width="48"><br><b>gview</b></td>
  <td>Photos. Decodes straight to window size: a 24 MP JPEG opens in about 33 ms and costs
  about 14 MB. Opens WebP, HEIC, JPEG XL, JPEG 2000, SVG, PSD, TGA, QOI and camera RAW out of
  the box.</td>
</tr>
<tr>
  <td align="center"><img src="assets/icons/gpaint.svg" width="48"><br><b>gpaint</b></td>
  <td>Paint, with what Paint never had: layers and blend modes, real transparency, a selection
  you can move, scale and rotate before committing, undo for everything, lossless PNG, layered
  PSD in and out.</td>
</tr>
<tr>
  <td align="center"><img src="assets/icons/gnote.svg" width="48"><br><b>gnote</b></td>
  <td>Notepad with tabs, find and replace in the window, and respect for the file's encoding
  and line endings.</td>
</tr>
<tr>
  <td align="center"><img src="assets/icons/gtask.svg" width="48"><br><b>gtask</b></td>
  <td>Task Manager. Apps, background and Windows processes like the original, every column
  sortable, suspend and resume, startup apps, services, live graphs. About 1% of one core while
  open, nothing when minimized.</td>
</tr>
<tr>
  <td align="center"><img src="assets/icons/gcalc.svg" width="48"><br><b>gcalc</b></td>
  <td>Calculator that opens in a tenth of a second and uses 7 MB. Type a whole expression
  (<code>2+3*4</code>, <code>sqrt(2)</code>, <code>0xFF &amp; 0b1010</code>, <code>15% of 80</code>)
  and watch the result as you type. <code>0.1+0.2</code> is <code>0.3</code>. Standard,
  scientific and programmer modes.</td>
</tr>
<tr>
  <td align="center"><img src="assets/icons/gplay.svg" width="48"><br><b>gplay</b></td>
  <td>Music and video. Hardware decoding through Media Foundation, playlists from the folder,
  31 MB for music, zero CPU when paused.</td>
</tr>
<tr>
  <td align="center"><img src="assets/icons/gsnap.svg" width="48"><br><b>gsnap</b></td>
  <td>Screenshots. Full screen, a window or a dragged region, to the clipboard and to
  <code>Pictures\Screenshots</code>. Exists only while you take the shot.</td>
</tr>
<tr>
  <td align="center"><img src="assets/icons/gclip.svg" width="48"><br><b>gclip</b></td>
  <td>Clipboard history on Win+V. Kept in memory only, never on disk, never sent anywhere,
  and it skips whatever a password manager marks as private. One switch turns it off.</td>
</tr>
<tr>
  <td align="center"><img src="assets/icons/gcontrol.svg" width="48"><br><b>gcontrol</b></td>
  <td>Control Center. One searchable place for every setting: Gopher's own (pinned apps, tray,
  clipboard, updates, default apps) and the system's. It also switches the running shell between
  Gopher and Explorer in one click, in both directions.</td>
</tr>
<tr>
  <td align="center"><img src="assets/icons/gflyout.svg" width="48"><br><b>gflyout</b></td>
  <td>The calendar, Wi-Fi/Ethernet and volume panels of the taskbar. Each is a tiny program
  that runs while it is open and not a second longer.</td>
</tr>
<tr>
  <td align="center"><img src="assets/icons/gopen.svg" width="48"><br><b>gopen</b></td>
  <td>"Open with" and file associations. Images go to gview, text to gnote, media to gplay,
  "Edit" on a picture opens gpaint.</td>
</tr>
<tr>
  <td align="center"><img src="assets/icons/gupdate.svg" width="48"><br><b>gupdate</b></td>
  <td>Updater. Once a day it checks the latest release, verifies its checksum, swaps the files
  and rolls back if anything fails. Never runs while a fullscreen app is in front, and only
  touches a folder the installer created. One switch turns it off.</td>
</tr>
</table>

### What each one costs

Memory of the release builds, measured on the development machine (Windows 10 LTSC 21H2,
1366x768). Working set is what Task Manager shows; private is what the app itself allocated.

| App | State when measured | Working set | Private |
|---|---|---:|---:|
| `gshell` | idle, as the shell | 2.7 MB | 6.8 MB |
| `gcalc` | open | 6.6 MB | 1.7 MB |
| `gclip` | running, empty history | 5.8 MB | 1.2 MB |
| `gtask` | Processes tab, about 317 processes | 5 - 8 MB | 3.5 MB |
| `gflyout` | calendar, network or volume open | 12 MB | 2.2 MB |
| `gcontrol` | window open | 15.5 MB | 4.4 MB |
| `gview` | 24 MP JPEG open | 14.3 MB | 5.0 MB |
| `gnote` | four tabs | 14.5 MB | 3.0 MB |
| `gpaint` | blank 1280x720 image | 17.9 MB | not measured |
| `gfiles` | ordinary folder | 18.3 MB | 4.9 MB |
| `gfiles` | folder with 100,000 files | 27.0 MB | 13.0 MB |
| `gplay` | MP3 playing | 31.4 MB | 7.2 MB |
| `gplay` | 720p H.264 video playing | 183.7 MB | 204.4 MB |

Everything except the shell and the clipboard history is at **0 MB** when its window is closed,
because the process is gone. Video is the one heavy case: that memory is the system's hardware
decoder and video renderer. `gsnap`, `gopen` and `gupdate` live for a few seconds and were not
measured.


<p align="center"><img src="assets/files-dark.png" alt="gfiles" width="800"></p>
<p align="center"><img src="assets/paint.png" alt="gpaint" width="800"></p>
<p align="center"><img src="assets/photos.png" alt="gview" width="800"></p>

## How it stays small

- **One process per job, alive only while it has a job.** The shell is the only thing that
  stays. A flyout, the screenshot tool, the updater: each starts in a few milliseconds and
  exits when it is done.
- **Events, not polling.** The window list follows shell notifications. Toasts arrive through
  a system wake-up, not a timer. The clock sleeps until the next minute.
- **Plain GDI.** No GPU surfaces, no web views, no XAML. Live window thumbnails are drawn by
  the desktop compositor, not by Gopher.
- **Work only for what is on screen.** Lists are virtual. Thumbnails, icons and photo pixels
  are produced for visible items and dropped afterwards.
- **Small programs.** The shell is under 700 KB. Most apps are between 300 KB and 1 MB.

## Keys

| Key | What it does |
|---|---|
| `Win` | Start menu; type to search |
| `Win+E` / `Win+R` / `Win+I` | Files / Run / Control Center |
| `Win+V` | clipboard history |
| `Win+Tab` | task view |
| `Win+1..9` | launch or switch to the Nth taskbar button |
| `Win+D` / `Win+arrows` | show desktop / snap, maximize, minimize |
| `Win+A` / `Win+X` | notification center / power-user menu |
| `Win+Shift+S` / `PrintScreen` | screenshot of a region / of the screen |
| `Ctrl+Shift+Esc` | Task Manager |

These belong to Gopher only when it is your shell.

## Where it stands

Gopher is young. Read this before you make it your shell.

| | |
|---|---|
| Runs as the real shell | Yes, on the development machine, every day since 0.1. |
| Tested by clicking through every menu | No. Most paths were verified by driving the apps with messages and reading screenshots. |
| In the latest release | Whatever the [releases page](https://github.com/kleeedolinux/gopher/releases) lists. Newer apps on `main` ship with the next tag. |
| Languages | English and Portuguese (Brazil) in the newer apps; the shell is still English. |
| Not supported | AVIF images, replacing a default app that Windows already locked to another program, Windows 7/8. |
| Known rough edges | Classic tray balloons, the clipboard paste, the shell switch in the Control Center and some keyboard shortcuts have had little real-world use. |
| Updates | Automatic for installs made by the installer. A hand-unzipped copy never updates itself. |

If something breaks, `Ctrl+Shift+Esc` always gets you a task manager, and Explorer is one
command away.

## Two ways to run it

**As your shell.** Gopher owns the taskbar, the desktop, the tray, the Win key and your startup
programs. `explorer.exe` is not started at all. This is what the installer sets up.

**On top of Explorer.** Run `gshell.exe` while Explorer is running. Gopher notices and only
draws its taskbar over Explorer's; nothing on the system changes. In this mode the Win key
still belongs to Explorer.

```
gshell.exe --install     make Gopher the shell for this user (sign out and in)
gshell.exe --uninstall   give the session back to Explorer
gshell.exe --exit        stop a running Gopher
```

## Build from source

Rust stable, target `x86_64-pc-windows-gnullvm`, linked with
[llvm-mingw](https://github.com/mstorsjo/llvm-mingw).

```sh
rustup target add x86_64-pc-windows-gnullvm
cargo build --release
```

`.cargo/config.toml` points at the linker and `dlltool` of an llvm-mingw install. Change the
two paths there, or override them with the environment variables that
[`release.yml`](.github/workflows/release.yml) uses. Binaries land in
`target/x86_64-pc-windows-gnullvm/release/`. Keep them in one folder: the apps find each other
as siblings.

`main` moves fast. If an app listed as "being built" does not compile, build the rest by name:
`cargo build --release -p gshell -p gfiles -p gview`.

## Releases

Pushing a tag like `v0.1.0` runs the release workflow: it builds and tests every app on a clean
Windows runner and publishes `gopher-windows-x64.zip` with its checksum.

## Layout

```
crates/
  gcore     shared Win32 helpers: strings, DPI, paint, theme, file chooser
  gshell    taskbar, Start, desktop, tray, notifications
  gfiles    file manager and file chooser
  gview     photo viewer            gpaint    paint
  gnote     notepad                 gtask     task manager
  gcalc     calculator              gplay     music and video
  gsnap     screenshots             gclip     clipboard history
  gflyout   calendar / network / volume panels
  gopen     file associations and "Open with"
  gupdate   updater                 gcontrol  control center
install.ps1                         the installer
.github/workflows/release.yml       builds and publishes releases
```

Almost everything depends on a single crate, [`windows`](https://crates.io/crates/windows).
`gview` adds pure-Rust decoders for the formats Windows lacks.

## Identity

<img src="assets/logo.svg" width="72" align="left" alt="logo">

**Burrow black** `#0E0F11` · **Dirt amber** `#F5A524` · **Tooth white** `#F4F1EA`<br>
The mark is a tunnel bent into a G, with two teeth. Gophers dig. This one digs Explorer out.

<br clear="left">

<p align="center"><img src="assets/icons-sheet.png" alt="Gopher app icons" width="760"></p>
