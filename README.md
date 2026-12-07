<p align="center">
  <img src="assets/banner.svg" alt="gopher - Replace the shit Windows Explorer" width="100%">
</p>

<p align="center">
  <b>A Windows 10 shell written in Rust that digs Explorer out of your session.</b><br>
  Same look. None of the weight.
</p>

---

## Why

`explorer.exe` is not a file manager. It is your taskbar, your Start menu, your desktop, your
tray, and a pile of helper processes that sit on hundreds of megabytes and wake up whenever they
feel like it, including while you are in a game.

Gopher is a replacement shell. It looks like Windows 10, it is made of small native executables,
and anything that is not on screen is not running.

Measured on the development machine (Windows 10 LTSC 21H2, release build, Gopher running next to
a live Explorer session for comparison):

| Process | Working set | Private memory |
|---|---:|---:|
| **`gshell`** - taskbar + Start menu + tray | **4.1 MB** | **1.6 MB** |
| `explorer.exe` (shell) | 162.5 MB | 327.7 MB |
| `StartMenuExperienceHost` | 86.8 MB | 57.6 MB |
| `ShellExperienceHost` | 51.1 MB | 58.0 MB |
| `SearchApp` | 184.5 MB | 161.1 MB |

The whole shell is one 451 KB executable with four threads.

## What is in the burrow

| Binary | Replaces | State |
|---|---|---|
| `gshell` | taskbar, Start menu, desktop, tray, Win-key shortcuts | works in test mode; logon-shell mode is written but not battle-tested yet |
| `gfiles` | File Explorer | works |
| `gview` | Photos | works |
| `gsnap` | Snip & Sketch / PrintScreen | works |
| `gflyout` | calendar, network and volume flyouts | in progress |
| `gnote` | Notepad | in progress |
| `gtask` | Task Manager | in progress |

<p align="center">
  <img src="assets/taskbar-start.png" alt="Start button and grouped task buttons">
  &nbsp;&nbsp;&nbsp;
  <img src="assets/taskbar-tray.png" alt="Tray, network, volume and clock">
</p>

### gshell

- Windows 10 taskbar: Start button, one button per app with windows grouped, accent underline,
  tray with small icons, network and volume, clock, show-desktop sliver.
- Start menu with the original layout: rail, alphabetical list, program folders that expand,
  type to search, tiles.
- Right-click menus everywhere, in the modern dark style: Win+X menu on Start, window and group
  actions on task buttons, cascade / stack / side by side on the bar.
- As the logon shell it also owns the desktop (wallpaper is painted by Windows itself, Gopher
  holds zero bytes of it), hosts the tray, runs your startup programs and handles
  `Win`, `Win+E`, `Win+R`, `Win+D`, `Win+I`, `Win+X`, `Win+arrows`, `PrintScreen`, `Win+Shift+S`.
- Plain GDI. No GPU surfaces, no animations, no web views. It steps behind fullscreen apps.

### gfiles

<p align="center"><img src="assets/files.png" alt="gfiles" width="760"></p>

- Virtual list: a folder with 100,000 files lists without loading 100,000 rows.
- The real shell context menu on files, real clipboard formats (copy in Gopher, paste anywhere).
- Recycle bin, rename, new folder, properties, history, filter-as-you-type, live refresh.
- `gfiles --pick` turns it into a file chooser for the other Gopher apps.

### gview

<p align="center"><img src="assets/photos.png" alt="gview" width="760"></p>

- Decodes straight to window size. A 24 MP JPEG opens in about 33 ms and costs about 14 MB.
- Full resolution is decoded only when you zoom in, and dropped again when you zoom out.
- The next photo is decoded in the background, so the arrow keys are instant.

### gsnap

Full screen, active window or a dragged region. Lands on the clipboard and in
`Pictures\Screenshots`. The process exists only while you are taking the shot.

## Build

Rust stable, target `x86_64-pc-windows-gnullvm`, linked with
[llvm-mingw](https://github.com/mstorsjo/llvm-mingw).

```sh
rustup target add x86_64-pc-windows-gnullvm
cargo build --release
```

`.cargo/config.toml` points at the linker and `dlltool` of an llvm-mingw install. Change the two
paths there to wherever yours lives. Binaries end up in
`target/x86_64-pc-windows-gnullvm/release/`.

## Try it

Run `gshell.exe` while Explorer is still running. Gopher notices, goes into test mode and draws
its taskbar over Explorer's. Nothing is changed on the system. Right-click the bar to exit.

## Make it your shell

```
gshell.exe --install     # sets the per-user Winlogon Shell value, then sign out and in
gshell.exe --uninstall   # gives the session back to Explorer
```

Per user, no admin rights, no system files touched. If something goes wrong:
`Ctrl+Shift+Esc`, then *File > Run new task > explorer.exe*.

Logon-shell mode is new code. Try test mode first.

## Layout

```
crates/
  gcore     shared Win32 helpers (strings, DPI, double-buffered paint, theme)
  gshell    the shell
  gfiles    file manager
  gview     photo viewer
  gsnap     screenshots
  gflyout   calendar / network / volume flyouts
  gnote     notepad
  gtask     task manager
```

One dependency: the [`windows`](https://crates.io/crates/windows) crate.

## Identity

<img src="assets/logo.svg" width="72" align="left" alt="logo">

**Burrow black** `#0E0F11` · **Dirt amber** `#F5A524` · **Tooth white** `#F4F1EA`<br>
The mark is a tunnel bent into a G, with two teeth. Gophers dig. This one digs Explorer out.

<br clear="left">
