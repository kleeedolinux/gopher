//! Network flyout: active adapters (IP Helper) + Wi-Fi list / connect (wlanapi).
//! All blocking OS calls run on a worker thread; results come back as posted messages.
use crate::{txt, Panel, Ui, BG_ACTIVE, BG_HOVER, BORDER, FG, FG_DIM, WM_MOUSELEAVE};
use gcore::windows::core::{GUID, PCWSTR};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::NetworkManagement::IpHelper::*;
use gcore::windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use gcore::windows::Win32::NetworkManagement::WiFi::*;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_F5, VK_RETURN};
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{from_pw, from_w, pcw, pt_in, rect, w};
use std::ffi::c_void;
use std::sync::mpsc::{channel, Receiver, Sender};

const W: i32 = 360;
const H: i32 = 476;
const ROW_H: i32 = 48;
const ADAPTER_H: i32 = 46;
const MAX_ADAPTERS: usize = 4;
const TIMER_SCAN: usize = 3;

/// lparam = Box<NetData>
const WM_NET_DATA: u32 = WM_APP + 1;
/// wparam = EV_*, lparam = WLAN reason code
const WM_NET_EVENT: u32 = WM_APP + 2;
/// lparam = Box<String> (error text)
const WM_NET_STATUS: u32 = WM_APP + 3;

const EV_SCAN_DONE: usize = 0;
const EV_CONNECT_FAILED: usize = 1;
const EV_CONNECTED: usize = 2;
const EV_DISCONNECTED: usize = 3;

struct Adapter {
    name: String,
    kind: &'static str,
    ip: String,
    wifi: bool,
}

struct Net {
    ssid: Vec<u8>,
    name: String,
    signal: u32,
    secured: bool,
    connected: bool,
    profile: String,
}

struct NetData {
    adapters: Vec<Adapter>,
    /// None = no WLAN service / adapter.
    wifi: Option<Vec<Net>>,
}

enum Cmd {
    Load,
    Scan,
    Connect(String),
    /// Create a profile (WPA2-Personal when `key` is set, open otherwise), then connect.
    ConnectNew { ssid: Vec<u8>, name: String, key: Option<String> },
    Disconnect,
    Forget(String),
}

// ---------- worker thread ----------

unsafe fn adapters() -> Vec<Adapter> {
    let mut out = Vec::new();
    let mut size = 16 * 1024u32;
    let mut buf: Vec<u64> = Vec::new();
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut r = ERROR_BUFFER_OVERFLOW.0;
    for _ in 0..4 {
        buf = vec![0u64; size as usize / 8 + 1];
        r = GetAdaptersAddresses(2 /* AF_INET */, flags, None, Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH), &mut size);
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
            continue; // down or loopback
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
            continue; // tunnel pseudo-interfaces without IPv4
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
        out.push(Adapter { name, kind, ip, wifi: a.IfType == 71 });
    }
    out
}

/// First WLAN interface GUID, if any.
unsafe fn wlan_iface(h: HANDLE) -> Option<GUID> {
    let mut il: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
    if WlanEnumInterfaces(h, None, &mut il) != 0 || il.is_null() {
        return None;
    }
    let g = if (*il).dwNumberOfItems > 0 {
        Some((*(std::ptr::addr_of!((*il).InterfaceInfo) as *const WLAN_INTERFACE_INFO)).InterfaceGuid)
    } else {
        None
    };
    WlanFreeMemory(il as *const c_void);
    g
}

unsafe fn wifi_list(h: HANDLE, g: &GUID) -> Vec<Net> {
    let mut out: Vec<Net> = Vec::new();
    let mut nl: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
    if WlanGetAvailableNetworkList(h, g, 0, None, &mut nl) != 0 || nl.is_null() {
        return out;
    }
    let first = std::ptr::addr_of!((*nl).Network) as *const WLAN_AVAILABLE_NETWORK;
    for i in 0..(*nl).dwNumberOfItems as usize {
        let n = &*first.add(i);
        let len = (n.dot11Ssid.uSSIDLength as usize).min(32);
        if len == 0 {
            continue; // hidden network
        }
        let ssid = n.dot11Ssid.ucSSID[..len].to_vec();
        let connected = n.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0;
        let profile = if n.dwFlags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE != 0 { from_w(&n.strProfileName) } else { String::new() };
        // dedupe by SSID: strongest signal, keep connected state and profile
        if let Some(e) = out.iter_mut().find(|e| e.ssid == ssid) {
            e.signal = e.signal.max(n.wlanSignalQuality);
            e.secured |= n.bSecurityEnabled.as_bool();
            if connected || (e.profile.is_empty() && !e.connected) {
                if !profile.is_empty() {
                    e.profile = profile;
                }
            }
            e.connected |= connected;
        } else {
            out.push(Net {
                name: String::from_utf8_lossy(&ssid).into_owned(),
                ssid,
                signal: n.wlanSignalQuality.min(100),
                secured: n.bSecurityEnabled.as_bool(),
                connected,
                profile,
            });
        }
    }
    WlanFreeMemory(nl as *const c_void);
    out.sort_by(|a, b| b.connected.cmp(&a.connected).then(b.signal.cmp(&a.signal)).then_with(|| a.name.cmp(&b.name)));
    out
}

fn reason_text(code: u32) -> String {
    let mut buf = vec![0u16; 256];
    let r = unsafe { WlanReasonCodeToString(code, buf.as_mut_slice(), None) };
    let s = from_w(&buf);
    if r != 0 || s.is_empty() {
        format!("Could not connect (reason {code}).")
    } else {
        s
    }
}

fn xml_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            _ => o.push(c),
        }
    }
    o
}

fn profile_xml(ssid: &[u8], name: &str, key: Option<&str>) -> String {
    let hex: String = ssid.iter().map(|b| format!("{b:02X}")).collect();
    let n = xml_escape(name);
    let security = match key {
        Some(k) => {
            let key_type = if k.len() == 64 { "networkKey" } else { "passPhrase" };
            format!(
                "<authEncryption><authentication>WPA2PSK</authentication><encryption>AES</encryption><useOneX>false</useOneX></authEncryption>\
                 <sharedKey><keyType>{key_type}</keyType><protected>false</protected><keyMaterial>{}</keyMaterial></sharedKey>",
                xml_escape(k)
            )
        }
        None => "<authEncryption><authentication>open</authentication><encryption>none</encryption><useOneX>false</useOneX></authEncryption>".to_string(),
    };
    format!(
        "<?xml version=\"1.0\"?><WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\">\
         <name>{n}</name><SSIDConfig><SSID><hex>{hex}</hex><name>{n}</name></SSID></SSIDConfig>\
         <connectionType>ESS</connectionType><connectionMode>auto</connectionMode>\
         <MSM><security>{security}</security></MSM></WLANProfile>"
    )
}

/// WLAN notification callback (runs on a wlanapi thread). Context = flyout HWND.
unsafe extern "system" fn wlan_notify(data: *mut L2_NOTIFICATION_DATA, ctx: *mut c_void) {
    if data.is_null() {
        return;
    }
    let d = &*data;
    if d.NotificationSource != WLAN_NOTIFICATION_SOURCE_ACM {
        return;
    }
    let code = d.NotificationCode as i32;
    let reason = || {
        if !d.pData.is_null() && d.dwDataSize as usize >= std::mem::size_of::<WLAN_CONNECTION_NOTIFICATION_DATA>() - 8 {
            (*(d.pData as *const WLAN_CONNECTION_NOTIFICATION_DATA)).wlanReasonCode
        } else {
            0
        }
    };
    let (ev, r) = if code == wlan_notification_acm_scan_complete.0 || code == wlan_notification_acm_scan_fail.0 {
        (EV_SCAN_DONE, 0)
    } else if code == wlan_notification_acm_connection_complete.0 {
        match reason() {
            0 => (EV_CONNECTED, 0),
            r => (EV_CONNECT_FAILED, r),
        }
    } else if code == wlan_notification_acm_connection_attempt_fail.0 {
        (EV_CONNECT_FAILED, reason())
    } else if code == wlan_notification_acm_disconnected.0 {
        (EV_DISCONNECTED, 0)
    } else {
        return;
    };
    let _ = PostMessageW(Some(HWND(ctx)), WM_NET_EVENT, WPARAM(ev), LPARAM(r as isize));
}

fn worker(hwnd_raw: isize, rx: Receiver<Cmd>) {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    let fail = |s: String| unsafe {
        let _ = PostMessageW(Some(hwnd), WM_NET_STATUS, WPARAM(0), LPARAM(Box::into_raw(Box::new(s)) as isize));
    };
    unsafe {
        let mut h = HANDLE::default();
        let mut ver = 0u32;
        let have_wlan = WlanOpenHandle(2, None, &mut ver, &mut h) == 0;
        if have_wlan {
            WlanRegisterNotification(h, WLAN_NOTIFICATION_SOURCE_ACM, true, Some(wlan_notify), Some(hwnd_raw as *const c_void), None, None);
        }
        let mut iface: Option<GUID> = if have_wlan { wlan_iface(h) } else { None };

        while let Ok(cmd) = rx.recv() {
            match cmd {
                Cmd::Load => {
                    if have_wlan {
                        iface = wlan_iface(h);
                    }
                    let data = NetData { adapters: adapters(), wifi: iface.as_ref().map(|g| wifi_list(h, g)) };
                    let _ = PostMessageW(Some(hwnd), WM_NET_DATA, WPARAM(0), LPARAM(Box::into_raw(Box::new(data)) as isize));
                }
                Cmd::Scan => {
                    if let Some(g) = &iface {
                        let r = WlanScan(h, g, None, None, None);
                        if r != 0 {
                            fail(format!("Scan failed (error {r})."));
                        }
                    }
                }
                Cmd::Connect(profile) => {
                    if let Some(g) = &iface {
                        let r = connect(h, g, &profile);
                        if r != 0 {
                            fail(format!("Could not connect (error {r})."));
                        }
                    }
                }
                Cmd::ConnectNew { ssid, name, key } => {
                    if let Some(g) = &iface {
                        let xml = w(&profile_xml(&ssid, &name, key.as_deref()));
                        let mut reason = 0u32;
                        let r = WlanSetProfile(h, g, 0, pcw(&xml), PCWSTR::null(), true, None, &mut reason);
                        if r != 0 {
                            fail(if reason != 0 { reason_text(reason) } else { format!("Could not save the network profile (error {r}).") });
                        } else {
                            let r = connect(h, g, &name);
                            if r != 0 {
                                let pn = w(&name);
                                WlanDeleteProfile(h, g, pcw(&pn), None);
                                fail(format!("Could not connect (error {r})."));
                            }
                        }
                    }
                }
                Cmd::Disconnect => {
                    if let Some(g) = &iface {
                        let r = WlanDisconnect(h, g, None);
                        if r != 0 {
                            fail(format!("Could not disconnect (error {r})."));
                        }
                    }
                }
                Cmd::Forget(name) => {
                    if let Some(g) = &iface {
                        let pn = w(&name);
                        WlanDeleteProfile(h, g, pcw(&pn), None);
                    }
                }
            }
        }
        if have_wlan {
            WlanCloseHandle(h, None);
        }
    }
}

unsafe fn connect(h: HANDLE, g: &GUID, profile: &str) -> u32 {
    let p = w(profile);
    let params = WLAN_CONNECTION_PARAMETERS {
        wlanConnectionMode: wlan_connection_mode_profile,
        strProfile: pcw(&p),
        pDot11Ssid: std::ptr::null_mut(),
        pDesiredBssidList: std::ptr::null_mut(),
        dot11BssType: dot11_BSS_type_infrastructure,
        dwFlags: 0,
    };
    WlanConnect(h, g, &params, None)
}

// ---------- UI ----------

#[derive(Clone, Copy, PartialEq)]
enum Hot {
    None,
    Refresh,
    Row(usize),
    Button,
}

struct Lay {
    adapters_top: i32,
    head: RECT,
    refresh: RECT,
    list: RECT,
}

struct RowGeo {
    idx: usize,
    row: RECT,
    edit: Option<(RECT, RECT)>, // password box, connect button
    status: Option<RECT>,
}

pub struct Network {
    tx: Option<Sender<Cmd>>,
    data: Option<NetData>,
    scroll: i32,
    hot: Hot,
    /// SSID of the row that shows the status line / password box.
    sel: Option<Vec<u8>>,
    ask: bool,
    status: String,
    status_err: bool,
    /// Profile created by us whose connection result is still pending (name, secured).
    pending_new: Option<(String, bool)>,
    scanning: bool,
    edit: HWND,
    edit_brush: HBRUSH,
}

const EM_SETLIMITTEXT: u32 = 0x00C5;
const EDIT_BG: COLORREF = gcore::rgb(43, 43, 43);

impl Network {
    pub fn new() -> Self {
        Network {
            tx: None,
            data: None,
            scroll: 0,
            hot: Hot::None,
            sel: None,
            ask: false,
            status: String::new(),
            status_err: false,
            pending_new: None,
            scanning: false,
            edit: HWND::default(),
            edit_brush: HBRUSH::default(),
        }
    }

    fn send(&self, c: Cmd) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(c);
        }
    }

    fn nets(&self) -> &[Net] {
        self.data.as_ref().and_then(|d| d.wifi.as_deref()).unwrap_or(&[])
    }

    fn set_status(&mut self, s: &str, err: bool) {
        self.status = s.to_string();
        self.status_err = err;
    }

    fn lay(&self, ui: &Ui) -> Lay {
        let n = self.data.as_ref().map_or(1, |d| d.adapters.len().clamp(1, MAX_ADAPTERS)) as i32;
        let adapters_top = ui.s(36);
        let sep = adapters_top + n * ui.s(ADAPTER_H) + ui.s(6);
        let right = ui.s(W) - 1;
        let head = rect(1, sep + 1, right, sep + 1 + ui.s(38));
        let refresh = rect(right - ui.s(112), head.top + ui.s(4), right - ui.s(8), head.bottom - ui.s(4));
        let bottom = crate::link_rect(ui).top;
        Lay { adapters_top, head, refresh, list: rect(1, head.bottom, right, bottom.max(head.bottom)) }
    }

    /// Geometry of the Wi-Fi rows (scroll applied) and the total content height.
    fn rows(&self, ui: &Ui, lay: &Lay) -> (Vec<RowGeo>, i32) {
        let mut v = Vec::new();
        let mut y = lay.list.top - self.scroll;
        let (l, r) = (lay.list.left, lay.list.right);
        for (idx, n) in self.nets().iter().enumerate() {
            let row = rect(l, y, r, y + ui.s(ROW_H));
            y = row.bottom;
            let (mut edit, mut status) = (None, None);
            if self.sel.as_deref() == Some(n.ssid.as_slice()) {
                if self.ask {
                    let e = rect(l + ui.s(52), y + ui.s(4), r - ui.s(110), y + ui.s(36));
                    let b = rect(r - ui.s(102), y + ui.s(4), r - ui.s(12), y + ui.s(36));
                    edit = Some((e, b));
                    y += ui.s(44);
                }
                if !self.status.is_empty() {
                    status = Some(rect(l + ui.s(52), y, r - ui.s(12), y + ui.s(38)));
                    y += ui.s(42);
                }
            }
            v.push(RowGeo { idx, row, edit, status });
        }
        (v, y + self.scroll - lay.list.top)
    }

    /// Clamp the scroll offset and place / hide the password box.
    unsafe fn layout(&mut self, ui: &Ui) {
        let lay = self.lay(ui);
        let (_, total) = self.rows(ui, &lay);
        let max = (total - (lay.list.bottom - lay.list.top)).max(0);
        self.scroll = self.scroll.clamp(0, max);
        let (rows, _) = self.rows(ui, &lay);
        let mut shown = false;
        if !self.edit.is_invalid() {
            if let Some((e, _)) = rows.iter().find_map(|g| g.edit) {
                if e.top >= lay.list.top && e.bottom <= lay.list.bottom {
                    let pad = ui.s(6);
                    let _ = SetWindowPos(
                        self.edit,
                        None,
                        e.left + pad,
                        e.top + pad,
                        e.right - e.left - 2 * pad,
                        e.bottom - e.top - 2 * pad,
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                    shown = true;
                }
            }
            if !shown && IsWindowVisible(self.edit).as_bool() {
                let _ = ShowWindow(self.edit, SW_HIDE);
                let _ = SetFocus(Some(ui.hwnd));
            }
        }
        ui.invalidate();
    }

    unsafe fn ensure_edit(&mut self, ui: &Ui) {
        if !self.edit.is_invalid() {
            return;
        }
        let cls = w("EDIT");
        let style = WINDOW_STYLE(WS_CHILD.0 | ES_PASSWORD as u32 | ES_AUTOHSCROLL as u32);
        self.edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            pcw(&cls),
            PCWSTR::null(),
            style,
            0,
            0,
            10,
            10,
            Some(ui.hwnd),
            None,
            Some(gcore::hinst()),
            None,
        )
        .unwrap_or_default();
        if !self.edit.is_invalid() {
            SendMessageW(self.edit, WM_SETFONT, Some(WPARAM(ui.f_text.0 as usize)), Some(LPARAM(1)));
            SendMessageW(self.edit, EM_SETLIMITTEXT, Some(WPARAM(64)), None);
            self.edit_brush = CreateSolidBrush(EDIT_BG);
        }
    }

    unsafe fn hit(&self, ui: &Ui, x: i32, y: i32) -> Hot {
        let lay = self.lay(ui);
        if pt_in(&lay.refresh, x, y) && self.data.as_ref().is_some_and(|d| d.wifi.is_some()) {
            return Hot::Refresh;
        }
        if !pt_in(&lay.list, x, y) {
            return Hot::None;
        }
        for g in self.rows(ui, &lay).0 {
            if pt_in(&g.row, x, y) {
                return Hot::Row(g.idx);
            }
            if let Some((_, b)) = g.edit {
                if pt_in(&b, x, y) {
                    return Hot::Button;
                }
            }
        }
        Hot::None
    }

    unsafe fn refresh(&mut self, ui: &Ui) {
        if self.scanning || self.data.as_ref().is_none_or(|d| d.wifi.is_none()) {
            self.send(Cmd::Load);
            return;
        }
        self.scanning = true;
        self.send(Cmd::Scan);
        SetTimer(Some(ui.hwnd), TIMER_SCAN, 4000, None);
        ui.invalidate();
    }

    unsafe fn click_row(&mut self, ui: &Ui, idx: usize) {
        let Some(n) = self.nets().get(idx) else { return };
        let (ssid, name, secured, connected, profile) = (n.ssid.clone(), n.name.clone(), n.secured, n.connected, n.profile.clone());
        let same = self.sel.as_deref() == Some(ssid.as_slice());
        self.sel = Some(ssid.clone());
        self.ask = false;
        if connected {
            self.set_status("Disconnecting...", false);
            self.send(Cmd::Disconnect);
        } else if !profile.is_empty() {
            self.set_status("Connecting...", false);
            self.send(Cmd::Connect(profile));
        } else if secured {
            if same && !self.status_err {
                self.set_status("", false);
            } else if !same {
                self.set_status("", false);
            }
            self.ask = true;
            self.ensure_edit(ui);
            if !self.edit.is_invalid() {
                if !same {
                    let _ = SetWindowTextW(self.edit, PCWSTR::null());
                }
                self.layout(ui);
                let _ = SetFocus(Some(self.edit));
                return;
            }
        } else {
            self.set_status("Connecting...", false);
            self.pending_new = Some((name.clone(), false));
            self.send(Cmd::ConnectNew { ssid, name, key: None });
        }
        self.layout(ui);
    }

    /// Connect with the password typed in the inline box.
    unsafe fn submit(&mut self, ui: &Ui) {
        if !self.ask || self.edit.is_invalid() {
            return;
        }
        let Some(ssid) = self.sel.clone() else { return };
        let Some(name) = self.nets().iter().find(|n| n.ssid == ssid).map(|n| n.name.clone()) else { return };
        let mut buf = [0u16; 80];
        let len = GetWindowTextW(self.edit, &mut buf).clamp(0, 80) as usize;
        let key = String::from_utf16_lossy(&buf[..len]);
        let chars = key.chars().count();
        let valid = (8..=63).contains(&chars) || (chars == 64 && key.chars().all(|c| c.is_ascii_hexdigit()));
        if !valid {
            self.set_status("The password must have 8 to 63 characters.", true);
            self.layout(ui);
            return;
        }
        self.ask = false;
        self.set_status("Connecting...", false);
        self.pending_new = Some((name.clone(), true));
        self.send(Cmd::ConnectNew { ssid, name, key: Some(key) });
        self.layout(ui);
    }
}

fn signal_glyph(q: u32) -> &'static str {
    match q {
        0..=25 => "\u{E872}",
        26..=50 => "\u{E873}",
        51..=75 => "\u{E874}",
        _ => "\u{E701}",
    }
}

impl Panel for Network {
    fn size(&self) -> (i32, i32) {
        (W, H)
    }

    fn link(&self) -> (&'static str, &'static str) {
        ("Network & Internet settings", "ms-settings:network")
    }

    fn created(&mut self, ui: &Ui) {
        let (tx, rx) = channel();
        let hwnd_raw = ui.hwnd.0 as isize;
        if std::thread::Builder::new().stack_size(256 * 1024).spawn(move || worker(hwnd_raw, rx)).is_ok() {
            let _ = tx.send(Cmd::Load);
            self.tx = Some(tx);
        } else {
            self.data = Some(NetData { adapters: Vec::new(), wifi: None });
        }
    }

    unsafe fn paint(&mut self, ui: &Ui, dc: HDC, rc: &RECT) {
        let lay = self.lay(ui);
        let one = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;
        let light = gcore::blend(ui.accent, FG, 150);
        txt(dc, ui.f_small, "Connections", &rect(ui.s(18), ui.s(10), rc.right, ui.s(34)), FG_DIM, one);

        // adapters
        let ah = ui.s(ADAPTER_H);
        let icon_r = |top: i32, h: i32| rect(ui.s(8), top, ui.s(52), top + h);
        let text_l = ui.s(56);
        match &self.data {
            None => txt(dc, ui.f_text, "Loading...", &rect(text_l, lay.adapters_top, rc.right, lay.adapters_top + ah), FG_DIM, one),
            Some(d) if d.adapters.is_empty() => {
                let top = lay.adapters_top;
                txt(dc, ui.f_icon_big, "\u{E774}", &icon_r(top, ah), FG_DIM, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                txt(dc, ui.f_text, "Not connected", &rect(text_l, top, rc.right, top + ah), FG, one);
            }
            Some(d) => {
                for (i, a) in d.adapters.iter().take(MAX_ADAPTERS).enumerate() {
                    let top = lay.adapters_top + i as i32 * ah;
                    let glyph = if a.wifi { "\u{E701}" } else { "\u{E839}" };
                    txt(dc, ui.f_icon_big, glyph, &icon_r(top, ah), FG, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                    let mid = top + ah / 2;
                    txt(dc, ui.f_text, &a.name, &rect(text_l, top + ui.s(3), rc.right - ui.s(12), mid + ui.s(1)), FG, one);
                    let sub = if a.ip.is_empty() { format!("{} \u{00B7} no IPv4 address", a.kind) } else { format!("{} \u{00B7} {}", a.kind, a.ip) };
                    txt(dc, ui.f_small, &sub, &rect(text_l, mid, rc.right - ui.s(12), top + ah - ui.s(3)), FG_DIM, one);
                }
            }
        }

        // Wi-Fi header
        gcore::fill(dc, &rect(rc.left, lay.head.top - 1, rc.right, lay.head.top), BORDER);
        let wifi = self.data.as_ref().map(|d| d.wifi.is_some());
        txt(dc, ui.f_small, "Wi-Fi", &rect(ui.s(18), lay.head.top, ui.s(70), lay.head.bottom), FG_DIM, one);
        if self.sel.is_none() && !self.status.is_empty() {
            let c = if self.status_err { gcore::rgb(255, 153, 164) } else { FG_DIM };
            txt(dc, ui.f_small, &self.status, &rect(ui.s(70), lay.head.top, lay.refresh.left - ui.s(4), lay.head.bottom), c, one);
        }
        if wifi == Some(true) {
            if self.hot == Hot::Refresh && !self.scanning {
                gcore::fill(dc, &lay.refresh, BG_HOVER);
            }
            let rr = lay.refresh;
            if self.scanning {
                txt(dc, ui.f_small, "Scanning...", &rr, FG_DIM, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
            } else {
                txt(dc, ui.f_icon, "\u{E72C}", &rect(rr.left + ui.s(6), rr.top, rr.left + ui.s(30), rr.bottom), FG, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                txt(dc, ui.f_small, "Refresh", &rect(rr.left + ui.s(34), rr.top, rr.right, rr.bottom), FG, one);
            }
        }

        // Wi-Fi list (clipped to its area)
        let saved = SaveDC(dc);
        IntersectClipRect(dc, lay.list.left, lay.list.top, lay.list.right, lay.list.bottom);
        let msg_r = rect(ui.s(18), lay.list.top + ui.s(4), rc.right - ui.s(18), lay.list.top + ui.s(40));
        match wifi {
            None => {}
            Some(false) => txt(dc, ui.f_text, "No Wi-Fi adapter", &msg_r, FG_DIM, one),
            Some(true) if self.nets().is_empty() => txt(dc, ui.f_text, "No networks found", &msg_r, FG_DIM, one),
            Some(true) => {
                let (rows, total) = self.rows(ui, &lay);
                for g in &rows {
                    if g.row.top > lay.list.bottom {
                        break;
                    }
                    let n = &self.nets()[g.idx];
                    let selected = self.sel.as_deref() == Some(n.ssid.as_slice());
                    if selected {
                        let bottom = g.status.map(|s| s.bottom).or(g.edit.map(|e| e.0.bottom + ui.s(8))).unwrap_or(g.row.bottom);
                        gcore::fill(dc, &rect(g.row.left, g.row.top, g.row.right, bottom), gcore::rgb(43, 43, 43));
                    }
                    if self.hot == Hot::Row(g.idx) {
                        gcore::fill(dc, &g.row, BG_HOVER);
                    }
                    let (top, h) = (g.row.top, g.row.bottom - g.row.top);
                    txt(dc, ui.f_icon_big, signal_glyph(n.signal), &icon_r(top, h), FG, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                    let mid = top + h / 2;
                    let tr = g.row.right - ui.s(40);
                    txt(dc, ui.f_text, &n.name, &rect(text_l, top + ui.s(4), tr, mid + ui.s(1)), FG, one);
                    let (sub, c) = match (n.connected, n.secured) {
                        (true, true) => ("Connected, secured", light),
                        (true, false) => ("Connected, open", light),
                        (false, true) if !n.profile.is_empty() => ("Secured, saved", FG_DIM),
                        (false, true) => ("Secured", FG_DIM),
                        (false, false) => ("Open", FG_DIM),
                    };
                    txt(dc, ui.f_small, sub, &rect(text_l, mid, tr, g.row.bottom - ui.s(4)), c, one);
                    if n.secured {
                        let lr = rect(g.row.right - ui.s(40), top, g.row.right - ui.s(8), g.row.bottom);
                        txt(dc, ui.f_icon, "\u{E72E}", &lr, FG_DIM, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                    }
                    if let Some((e, b)) = g.edit {
                        gcore::fill(dc, &e, ui.accent);
                        gcore::fill(dc, &rect(e.left + 1, e.top + 1, e.right - 1, e.bottom - 1), EDIT_BG);
                        gcore::fill(dc, &b, if self.hot == Hot::Button { gcore::blend(ui.accent, FG, 40) } else { ui.accent });
                        txt(dc, ui.f_text, "Connect", &b, FG, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                    }
                    if let Some(s) = g.status {
                        let c = if self.status_err { gcore::rgb(255, 153, 164) } else { FG_DIM };
                        txt(dc, ui.f_small, &self.status, &s, c, DT_WORDBREAK | DT_END_ELLIPSIS);
                    }
                }
                // scroll indicator
                let view = lay.list.bottom - lay.list.top;
                if total > view && view > 0 {
                    let th = (view * view / total).max(ui.s(24));
                    let ty = lay.list.top + (view - th) * self.scroll / (total - view).max(1);
                    gcore::fill(dc, &rect(lay.list.right - ui.s(3), ty, lay.list.right - 1, ty + th), BG_ACTIVE);
                }
            }
        }
        let _ = RestoreDC(dc, saved);
    }

    unsafe fn msg(&mut self, ui: &Ui, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let (x, y) = (gcore::lo(lp.0), gcore::hi(lp.0));
        match msg {
            WM_NET_DATA => {
                if lp.0 != 0 {
                    self.data = Some(*Box::from_raw(lp.0 as *mut NetData));
                }
                if let Some(s) = &self.sel {
                    if !self.nets().iter().any(|n| &n.ssid == s) {
                        self.sel = None;
                        self.ask = false;
                    }
                }
                self.layout(ui);
                Some(LRESULT(0))
            }
            WM_NET_EVENT => {
                match wp.0 {
                    EV_SCAN_DONE => {
                        self.scanning = false;
                        let _ = KillTimer(Some(ui.hwnd), TIMER_SCAN);
                    }
                    EV_CONNECTED => {
                        self.pending_new = None;
                        self.sel = None;
                        self.ask = false;
                        self.set_status("", false);
                    }
                    EV_CONNECT_FAILED => {
                        let text = reason_text(lp.0 as u32);
                        self.set_status(&text, true);
                        if let Some((name, secured)) = self.pending_new.take() {
                            // Do not keep a profile with a wrong password around.
                            self.send(Cmd::Forget(name));
                            if secured && self.sel.is_some() {
                                self.ask = true;
                            }
                        }
                    }
                    _ => {
                        if !self.status_err && self.pending_new.is_none() && self.status.starts_with("Disconnecting") {
                            self.set_status("", false);
                            self.sel = None;
                        }
                    }
                }
                self.send(Cmd::Load);
                self.layout(ui);
                Some(LRESULT(0))
            }
            WM_NET_STATUS => {
                if lp.0 != 0 {
                    let s = *Box::from_raw(lp.0 as *mut String);
                    self.set_status(&s, true);
                    if let Some((_, secured)) = self.pending_new.take() {
                        self.ask = secured && self.sel.is_some();
                    }
                    self.scanning = false;
                    self.send(Cmd::Load);
                    self.layout(ui);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == TIMER_SCAN => {
                let _ = KillTimer(Some(ui.hwnd), TIMER_SCAN);
                self.scanning = false;
                self.send(Cmd::Load);
                ui.invalidate();
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE | WM_MOUSELEAVE => {
                let hot = if msg == WM_MOUSELEAVE { Hot::None } else { self.hit(ui, x, y) };
                if hot != self.hot {
                    self.hot = hot;
                    ui.invalidate();
                }
                None
            }
            WM_LBUTTONDOWN => {
                match self.hit(ui, x, y) {
                    Hot::Refresh => self.refresh(ui),
                    Hot::Row(i) => self.click_row(ui, i),
                    Hot::Button => self.submit(ui),
                    Hot::None => return None,
                }
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xffff) as i16 as i32;
                self.scroll -= delta * ui.s(ROW_H) / 120;
                self.layout(ui);
                Some(LRESULT(0))
            }
            WM_KEYDOWN => {
                let k = wp.0 as u16;
                if k == VK_RETURN.0 {
                    self.submit(ui);
                } else if k == VK_F5.0 {
                    self.refresh(ui);
                } else {
                    return None;
                }
                Some(LRESULT(0))
            }
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wp.0 as *mut c_void);
                SetTextColor(hdc, FG);
                SetBkColor(hdc, EDIT_BG);
                Some(LRESULT(self.edit_brush.0 as isize))
            }
            _ => None,
        }
    }
}
