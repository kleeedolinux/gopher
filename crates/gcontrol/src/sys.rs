//! Read-only views of the system: sound, power, drives, this PC, network adapters, theme.
use std::ffi::c_void;

use gcore::windows::core::{Interface, GUID, HRESULT, PWSTR};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use gcore::windows::Win32::Media::Audio::{eMultimedia, eRender, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator};
use gcore::windows::Win32::NetworkManagement::IpHelper::*;
use gcore::windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use gcore::windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
use gcore::windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use gcore::windows::Win32::System::Power::{GetSystemPowerStatus, PowerGetActiveScheme, PowerReadFriendlyName, SYSTEM_POWER_STATUS};
use gcore::windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use gcore::windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
use gcore::{from_pw, from_w, pcw, w};

use crate::reg;

// ---------- sound ----------

/// Same trick as crates/gflyout/src/volume.rs: PKEY_Device_FriendlyName through raw vtable
/// calls (IMMDevice::OpenPropertyStore needs a `windows` feature this workspace does not enable).
unsafe fn friendly_name(dev: &IMMDevice) -> String {
    type OpenStore = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT;
    type GetValue = unsafe extern "system" fn(*mut c_void, *const PropKey, *mut [u64; 3]) -> HRESULT;
    type Release = unsafe extern "system" fn(*mut c_void) -> u32;
    #[repr(C)]
    struct PropKey {
        fmtid: GUID,
        pid: u32,
    }
    let raw = dev.as_raw();
    let vt = *(raw as *const *const usize);
    let open: OpenStore = std::mem::transmute(*vt.add(4));
    let mut store: *mut c_void = std::ptr::null_mut();
    if open(raw, 0, &mut store).is_err() || store.is_null() {
        return String::new();
    }
    let svt = *(store as *const *const usize);
    let get: GetValue = std::mem::transmute(*svt.add(5));
    let release: Release = std::mem::transmute(*svt.add(2));
    let key = PropKey { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };
    let mut pv = [0u64; 3];
    let mut name = String::new();
    if get(store, &key, &mut pv).is_ok() && (pv[0] & 0xffff) == 31 {
        let p = pv[1] as usize as *const u16;
        if !p.is_null() {
            name = from_pw(p);
            CoTaskMemFree(Some(p as *const c_void));
        }
    }
    release(store);
    name
}

unsafe fn default_device() -> Option<IMMDevice> {
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
    en.GetDefaultAudioEndpoint(eRender, eMultimedia).ok()
}

/// Master volume control of the default output device.
pub fn endpoint() -> Option<IAudioEndpointVolume> {
    unsafe { default_device()?.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok() }
}

pub struct Audio {
    pub name: String,
    /// 0..=100
    pub level: i32,
    pub muted: bool,
}

pub fn audio() -> Option<Audio> {
    unsafe {
        let dev = default_device()?;
        let vol = dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok()?;
        let name = friendly_name(&dev);
        let level = vol.GetMasterVolumeLevelScalar().map(|l| (l.clamp(0.0, 1.0) * 100.0).round() as i32).unwrap_or(0);
        let muted = vol.GetMute().map(|m| m.as_bool()).unwrap_or(false);
        Some(Audio { name, level, muted })
    }
}

// ---------- power ----------

/// Friendly name of the active power plan ("" when it cannot be read).
pub fn power_plan() -> String {
    unsafe {
        let mut g: *mut GUID = std::ptr::null_mut();
        if PowerGetActiveScheme(None, &mut g).is_err() || g.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 256];
        let mut size = (buf.len() * 2) as u32;
        let r = PowerReadFriendlyName(None, Some(g as *const GUID), None, None, Some(buf.as_mut_ptr() as *mut u8), &mut size);
        let _ = LocalFree(Some(HLOCAL(g as *mut c_void)));
        if r.is_err() {
            return String::new();
        }
        from_w(&buf)
    }
}

/// (percent, on AC power) when the PC has a battery.
pub fn battery() -> Option<(u8, bool)> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe {
        if GetSystemPowerStatus(&mut s).is_err() {
            return None;
        }
    }
    // BatteryFlag 128 = no system battery, 255 = unknown.
    if s.BatteryFlag & 128 != 0 || s.BatteryFlag == 255 || s.BatteryLifePercent > 100 {
        return None;
    }
    Some((s.BatteryLifePercent, s.ACLineStatus == 1))
}

// ---------- storage ----------

pub struct Drive {
    /// "C:"
    pub letter: String,
    pub label: String,
    pub total: u64,
    pub free: u64,
}

pub fn drives() -> Vec<Drive> {
    let mut out = Vec::new();
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = format!("{}:", (b'A' + i as u8) as char);
        let root = w(&format!("{letter}\\"));
        unsafe {
            // 3 = fixed, 2 = removable. Network / CD drives are skipped (slow or empty).
            let ty = GetDriveTypeW(pcw(&root));
            if ty != 3 && ty != 2 {
                continue;
            }
            let (mut total, mut free) = (0u64, 0u64);
            if GetDiskFreeSpaceExW(pcw(&root), None, Some(&mut total), Some(&mut free)).is_err() || total == 0 {
                continue;
            }
            let mut label = [0u16; 64];
            let _ = GetVolumeInformationW(pcw(&root), Some(&mut label), None, None, None, None);
            out.push(Drive { letter, label: from_w(&label), total, free });
        }
    }
    out
}

/// "118 GB", "1.8 TB", "512 MB".
pub fn size_text(bytes: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v >= 100.0 || i == 0 {
        format!("{v:.0} {}", U[i])
    } else if v >= 10.0 {
        format!("{v:.1} {}", U[i])
    } else {
        format!("{v:.2} {}", U[i])
    }
}

// ---------- this PC ----------

pub struct Pc {
    pub name: String,
    pub edition: String,
    pub version: String,
    pub cpu: String,
    pub ram: String,
}

pub fn pc() -> Pc {
    const NT: &str = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
    let s = |n: &str| reg::string(reg::HKLM, NT, n).unwrap_or_default();
    let build = s("CurrentBuild");
    let ubr = reg::dword(reg::HKLM, NT, "UBR").map(|u| format!(".{u}")).unwrap_or_default();
    let display = s("DisplayVersion");
    let version = if display.is_empty() { format!("{build}{ubr}") } else { format!("{display} ({build}{ubr})") };
    let cpu = reg::string(reg::HKLM, "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0", "ProcessorNameString").unwrap_or_default();
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    let ram = unsafe {
        if GlobalMemoryStatusEx(&mut m).is_ok() {
            size_text(m.ullTotalPhys)
        } else {
            String::new()
        }
    };
    Pc { name: std::env::var("COMPUTERNAME").unwrap_or_default(), edition: s("ProductName"), version, cpu: cpu.split_whitespace().collect::<Vec<_>>().join(" "), ram }
}

/// Primary display resolution, e.g. "1920 × 1080".
pub fn display() -> String {
    let (x, y) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    format!("{x} × {y}")
}

// ---------- network ----------

pub struct Adapter {
    pub name: String,
    pub kind: &'static str,
    pub ip: String,
}

/// Connected adapters with their IPv4 address (pattern from crates/gflyout/src/network.rs).
pub fn adapters() -> Vec<Adapter> {
    let mut out = Vec::new();
    let mut size = 16 * 1024u32;
    let mut buf: Vec<u64> = Vec::new();
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut r = ERROR_BUFFER_OVERFLOW.0;
    unsafe {
        for _ in 0..4 {
            buf = vec![0u64; size as usize / 8 + 1];
            r = GetAdaptersAddresses(2, flags, None, Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH), &mut size);
            if r != ERROR_BUFFER_OVERFLOW.0 {
                break;
            }
        }
        if r != 0 {
            return out;
        }
        let mut p = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !p.is_null() {
            let a = &*p;
            p = a.Next;
            if a.OperStatus != IfOperStatusUp || a.IfType == 24 {
                continue;
            }
            let mut ip = String::new();
            let mut u = a.FirstUnicastAddress;
            while !u.is_null() {
                let sa = (*u).Address.lpSockaddr as *const u8;
                if !sa.is_null() && (*u).Address.iSockaddrLength >= 8 && (sa as *const u16).read_unaligned() == 2 {
                    let b = std::slice::from_raw_parts(sa.add(4), 4);
                    ip = format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3]);
                    break;
                }
                u = (*u).Next;
            }
            if ip.is_empty() && a.IfType == 131 {
                continue;
            }
            let kind = match a.IfType {
                6 => "Ethernet",
                71 => "Wi-Fi",
                23 => "PPP",
                131 => "Tunnel",
                243 | 244 => "Mobile",
                _ => "Network",
            };
            let mut name = from_pw(a.FriendlyName.0);
            if name.is_empty() {
                name = from_pw(a.Description.0);
            }
            out.push(Adapter { name, kind, ip });
        }
    }
    out
}

// ---------- personalization ----------

pub const PERSONALIZE: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";
pub const DESKTOP: &str = "Control Panel\\Desktop";

/// (apps use dark, Windows uses dark)
pub fn theme() -> (bool, bool) {
    let d = |n: &str| reg::dword(reg::HKCU, PERSONALIZE, n) == Some(0);
    (d("AppsUseLightTheme"), d("SystemUsesLightTheme"))
}

/// Path of the current desktop picture ("" = none / solid color).
pub fn wallpaper() -> String {
    reg::string(reg::HKCU, DESKTOP, "WallPaper").unwrap_or_default()
}

/// Wallpaper fit modes in menu order: (name, WallpaperStyle, TileWallpaper).
pub const FITS: [(&str, &str, &str); 6] =
    [("Fill", "10", "0"), ("Fit", "6", "0"), ("Stretch", "2", "0"), ("Tile", "0", "1"), ("Center", "0", "0"), ("Span", "22", "0")];

/// Index into FITS for a WallpaperStyle / TileWallpaper pair (unknown -> Fill).
pub fn fit_index(style: &str, tile: &str) -> usize {
    let tile = if tile.trim() == "1" { "1" } else { "0" };
    FITS.iter().position(|f| f.1 == style.trim() && f.2 == tile).unwrap_or(0)
}

pub fn fit() -> usize {
    let s = |n: &str| reg::string(reg::HKCU, DESKTOP, n).unwrap_or_default();
    fit_index(&s("WallpaperStyle"), &s("TileWallpaper"))
}

#[allow(dead_code)]
fn _unused(_: PWSTR) {}
