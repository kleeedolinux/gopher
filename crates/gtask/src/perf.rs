//! Performance tab: cheap system-wide samples and GDI graphs.
use crate::sys::NtQuerySystemInformation;
use crate::util::{fmt_bytes, fmt_rate, fmt_uptime, frame, txt, Fonts, Theme};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::NetworkManagement::IpHelper::*;
use gcore::windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
use gcore::{blend, fill, rect, rgb};
use std::ffi::c_void;
use std::time::Instant;

/// Samples kept per graph.
pub const N: usize = 60;
type Hist = [f32; N];

fn push(h: &mut Hist, v: f32) {
    h.copy_within(1.., 0);
    h[N - 1] = v;
}

#[derive(Default, Clone, Copy)]
pub struct Mem {
    pub total: u64,
    pub avail: u64,
    pub commit: u64,
    pub commit_limit: u64,
    pub cache: u64,
    pub paged: u64,
    pub nonpaged: u64,
    pub handles: u32,
    pub procs: u32,
    pub threads: u32,
}

impl Mem {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.avail)
    }
    pub fn pct(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            self.used() as f32 * 100.0 / self.total as f32
        }
    }
}

pub struct Perf {
    pub cpu: f32,
    pub cores: Vec<f32>,
    prev_cores: Vec<(i64, i64)>,
    pub mem: Mem,
    pub h_cpu: Hist,
    pub h_mem: Hist,
    pub h_rd: Hist,
    pub h_wr: Hist,
    pub h_rx: Hist,
    pub h_tx: Hist,
    prev_io: Option<(u64, u64, Instant)>,
    prev_net: Option<(u64, u64, Instant)>,
}

impl Perf {
    pub fn new(ncpu: u32) -> Perf {
        Perf {
            cpu: 0.0,
            cores: vec![0.0; ncpu as usize],
            prev_cores: Vec::new(),
            mem: Mem::default(),
            h_cpu: [0.0; N],
            h_mem: [0.0; N],
            h_rd: [0.0; N],
            h_wr: [0.0; N],
            h_rx: [0.0; N],
            h_tx: [0.0; N],
            prev_io: None,
            prev_net: None,
        }
    }

    /// Per-core and total CPU from SystemProcessorPerformanceInformation (one tiny call).
    pub fn sample_cores(&mut self) {
        // { IdleTime, KernelTime (includes idle), UserTime, DpcTime, InterruptTime, InterruptCount } = 48 bytes
        let n = self.cores.len().clamp(1, 256);
        let mut buf = vec![0i64; n * 6];
        let mut ret = 0u32;
        let st = unsafe { NtQuerySystemInformation(8, buf.as_mut_ptr() as *mut c_void, (buf.len() * 8) as u32, &mut ret) };
        if st < 0 {
            return;
        }
        let got = (ret as usize / 48).min(n);
        let first = self.prev_cores.len() != got;
        if first {
            self.prev_cores = vec![(0, 0); got];
        }
        let (mut sum_busy, mut sum_total) = (0i64, 0i64);
        for i in 0..got {
            let idle = buf[i * 6];
            let total = buf[i * 6 + 1].wrapping_add(buf[i * 6 + 2]);
            let (pi, pt) = self.prev_cores[i];
            self.prev_cores[i] = (idle, total);
            if first {
                continue;
            }
            let dt = (total - pt).max(0);
            let busy = (dt - (idle - pi).max(0)).max(0);
            if i < self.cores.len() {
                self.cores[i] = if dt > 0 { busy as f32 * 100.0 / dt as f32 } else { 0.0 };
            }
            sum_busy += busy;
            sum_total += dt;
        }
        if !first && sum_total > 0 {
            self.cpu = sum_busy as f32 * 100.0 / sum_total as f32;
        }
    }

    /// Physical memory and commit charge from GlobalMemoryStatusEx (cheap, every refresh).
    /// `full` adds GetPerformanceInfo (cache, pools, object counts), which walks every process
    /// and costs milliseconds, so callers ask for it rarely.
    pub fn sample_mem(&mut self, full: bool) {
        use gcore::windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut ms = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        if unsafe { GlobalMemoryStatusEx(&mut ms) }.is_ok() {
            self.mem.total = ms.ullTotalPhys;
            self.mem.avail = ms.ullAvailPhys;
            self.mem.commit_limit = ms.ullTotalPageFile;
            self.mem.commit = ms.ullTotalPageFile.saturating_sub(ms.ullAvailPageFile);
        }
        if !full {
            return;
        }
        let mut pi = PERFORMANCE_INFORMATION::default();
        let cb = std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32;
        if unsafe { GetPerformanceInfo(&mut pi, cb) }.is_err() {
            return;
        }
        let pg = pi.PageSize as u64;
        self.mem.cache = pi.SystemCache as u64 * pg;
        self.mem.paged = pi.KernelPaged as u64 * pg;
        self.mem.nonpaged = pi.KernelNonpaged as u64 * pg;
        self.mem.handles = pi.HandleCount;
        self.mem.procs = pi.ProcessCount;
        self.mem.threads = pi.ThreadCount;
    }

    /// Append the current CPU and memory values to the graphs.
    pub fn push_main(&mut self, cpu: f32) {
        self.cpu = cpu;
        push(&mut self.h_cpu, cpu);
        push(&mut self.h_mem, self.mem.pct());
    }

    /// System-wide I/O transfer counters and network octets (only while the tab is shown).
    pub fn sample_io_net(&mut self) {
        let now = Instant::now();
        // SYSTEM_PERFORMANCE_INFORMATION: IdleProcessTime, IoReadTransferCount, IoWriteTransferCount, ...
        let mut buf = [0u64; 96];
        let mut ret = 0u32;
        let mut st = unsafe { NtQuerySystemInformation(2, buf.as_mut_ptr() as *mut c_void, 768, &mut ret) };
        if st < 0 && ret > 0 && ret <= 768 {
            st = unsafe { NtQuerySystemInformation(2, buf.as_mut_ptr() as *mut c_void, ret, &mut ret) };
        }
        if st >= 0 {
            let (r, w) = (buf[1], buf[2]);
            let (mut rd, mut wr) = (0.0, 0.0);
            if let Some((pr, pw, t)) = self.prev_io {
                let dt = now.duration_since(t).as_secs_f32();
                if dt > 0.0 {
                    rd = r.saturating_sub(pr) as f32 / dt;
                    wr = w.saturating_sub(pw) as f32 / dt;
                }
            }
            self.prev_io = Some((r, w, now));
            push(&mut self.h_rd, rd);
            push(&mut self.h_wr, wr);
        }

        let (mut rx_total, mut tx_total) = (0u64, 0u64);
        let mut ok = false;
        unsafe {
            let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
            if GetIfTable2(&mut table).is_ok() && !table.is_null() {
                ok = true;
                let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
                for row in rows {
                    // Hardware interfaces only: filter and virtual layers repeat the same octets.
                    let hardware = row.InterfaceAndOperStatusFlags._bitfield & 1 != 0;
                    if hardware && row.Type != 24 {
                        rx_total = rx_total.wrapping_add(row.InOctets);
                        tx_total = tx_total.wrapping_add(row.OutOctets);
                    }
                }
                FreeMibTable(table as *const c_void);
            }
        }
        if ok {
            let (mut rx, mut tx) = (0.0, 0.0);
            if let Some((pr, pt, t)) = self.prev_net {
                let dt = now.duration_since(t).as_secs_f32();
                if dt > 0.0 {
                    rx = rx_total.saturating_sub(pr) as f32 / dt;
                    tx = tx_total.saturating_sub(pt) as f32 / dt;
                }
            }
            self.prev_net = Some((rx_total, tx_total, now));
            push(&mut self.h_rx, rx);
            push(&mut self.h_tx, tx);
        }
    }

    pub unsafe fn paint(&self, hwnd: HWND, dc: HDC, rc: RECT, th: &Theme, f: &Fonts) {
        let s = |v| gcore::sc(hwnd, v);
        fill(dc, &rc, th.bg);
        let m = s(12);
        let m_ = self.mem;
        let stats: [(&str, String); 11] = [
            ("Up time", fmt_uptime(gcore::windows::Win32::System::SystemInformation::GetTickCount64())),
            ("Processes", m_.procs.to_string()),
            ("Threads", m_.threads.to_string()),
            ("Handles", m_.handles.to_string()),
            ("Logical processors", self.cores.len().to_string()),
            ("In use", fmt_bytes(m_.used())),
            ("Available", fmt_bytes(m_.avail)),
            ("Committed", format!("{} / {}", fmt_bytes(m_.commit), fmt_bytes(m_.commit_limit))),
            ("Cached", fmt_bytes(m_.cache)),
            ("Paged pool", fmt_bytes(m_.paged)),
            ("Non-paged pool", fmt_bytes(m_.nonpaged)),
        ];
        let (cw, ch) = (s(150), s(42));
        let per_row = (((rc.right - 2 * m) / cw).max(1)) as usize;
        let stat_rows = stats.len().div_ceil(per_row) as i32;
        let stats_h = stat_rows * ch + m;
        let gtop = rc.top + m;
        let gbot = (rc.bottom - stats_h - m).max(gtop + s(80));
        let midx = (rc.left + rc.right) / 2;
        let midy = (gtop + gbot) / 2;
        let (g2, g1) = (m / 2, m);

        let (c_cpu, c_mem, c_disk, c_net) = if th.dark {
            (rgb(64, 170, 235), rgb(190, 100, 230), rgb(120, 200, 60), rgb(240, 150, 50))
        } else {
            (rgb(17, 125, 187), rgb(139, 18, 174), rgb(77, 166, 12), rgb(167, 79, 1))
        };

        let r = rect(rc.left + g1, gtop, midx - g2, midy - g2);
        self.panel(hwnd, dc, r, th, f, "CPU", &format!("{:.0}%", self.cpu), "", &[(&self.h_cpu, c_cpu)], 100.0, Some(&self.cores));

        let r = rect(midx + g2, gtop, rc.right - g1, midy - g2);
        let val = format!("{} / {} ({:.0}%)", fmt_bytes(m_.used()), fmt_bytes(m_.total), m_.pct());
        self.panel(hwnd, dc, r, th, f, "Memory", &val, "", &[(&self.h_mem, c_mem)], 100.0, None);

        let r = rect(rc.left + g1, midy + g2, midx - g2, gbot);
        let val = format!("Read {}   Write {}", fmt_rate(self.h_rd[N - 1] as f64), fmt_rate(self.h_wr[N - 1] as f64));
        self.panel(hwnd, dc, r, th, f, "Disk I/O (all file I/O)", &val, "", &[(&self.h_rd, c_disk), (&self.h_wr, blend(c_disk, th.text, 120))], 0.0, None);

        let r = rect(midx + g2, midy + g2, rc.right - g1, gbot);
        let val = format!("Receive {}   Send {}", fmt_rate(self.h_rx[N - 1] as f64), fmt_rate(self.h_tx[N - 1] as f64));
        self.panel(hwnd, dc, r, th, f, "Network", &val, "", &[(&self.h_rx, c_net), (&self.h_tx, blend(c_net, th.text, 120))], 0.0, None);

        let top = gbot + m;
        for (i, (label, value)) in stats.iter().enumerate() {
            let x = rc.left + m + (i % per_row) as i32 * cw;
            let y = top + (i / per_row) as i32 * ch;
            SelectObject(dc, f.small.into());
            txt(dc, label, &rect(x, y, x + cw - s(8), y + s(16)), th.dim, DT_SINGLELINE | DT_END_ELLIPSIS);
            SelectObject(dc, f.bold.into());
            txt(dc, value, &rect(x, y + s(16), x + cw - s(8), y + ch), th.text, DT_SINGLELINE | DT_END_ELLIPSIS);
        }
    }

    /// One titled graph. `max` 0 = auto scale (rates); `bars` = optional per-core strip.
    #[allow(clippy::too_many_arguments)]
    unsafe fn panel(&self, hwnd: HWND, dc: HDC, r: RECT, th: &Theme, f: &Fonts, title: &str, value: &str, _sub: &str, series: &[(&Hist, COLORREF)], max: f32, bars: Option<&[f32]>) {
        let s = |v| gcore::sc(hwnd, v);
        if r.right - r.left < s(40) || r.bottom - r.top < s(40) {
            return;
        }
        let color = series.first().map(|x| x.1).unwrap_or(th.accent);
        let head = s(22);
        SelectObject(dc, f.bold.into());
        txt(dc, title, &rect(r.left, r.top, r.right, r.top + head), th.text, DT_SINGLELINE | DT_VCENTER);
        SelectObject(dc, f.ui.into());
        let tw = s(8) * title.len() as i32 + s(12);
        txt(dc, value, &rect(r.left + tw, r.top, r.right, r.top + head), th.dim, DT_SINGLELINE | DT_VCENTER | DT_RIGHT | DT_END_ELLIPSIS);

        let bars_h = if bars.is_some() { s(30) } else { 0 };
        let g = rect(r.left, r.top + head, r.right, r.bottom - bars_h);
        fill(dc, &g, blend(th.bg, color, 14));
        let (gw, gh) = (g.right - g.left - 2, g.bottom - g.top - 2);
        if gw < 4 || gh < 4 {
            return;
        }
        let grid = blend(th.bg, color, 46);
        for i in 1..4 {
            let y = g.top + (g.bottom - g.top) * i / 4;
            fill(dc, &rect(g.left, y, g.right, y + 1), grid);
        }
        for i in 1..6 {
            let x = g.left + (g.right - g.left) * i / 6;
            fill(dc, &rect(x, g.top, x + 1, g.bottom), grid);
        }

        let mut top = max;
        if top <= 0.0 {
            let peak = series.iter().flat_map(|x| x.0.iter()).fold(0.0f32, |a, &b| a.max(b));
            top = 100.0 * 1024.0;
            while top < peak {
                top *= 2.0;
            }
            SelectObject(dc, f.small.into());
            txt(dc, &fmt_rate(top as f64), &rect(g.left, g.top + 2, g.right - s(4), g.top + s(16)), th.dim, DT_SINGLELINE | DT_RIGHT);
        }

        let mut pts = [POINT::default(); N + 2];
        for (si, (h, c)) in series.iter().enumerate() {
            for (i, v) in h.iter().enumerate() {
                let frac = (v / top).clamp(0.0, 1.0);
                pts[i] = POINT { x: g.left + 1 + gw * i as i32 / (N as i32 - 1), y: g.bottom - 1 - (frac * gh as f32) as i32 };
            }
            if si == 0 {
                pts[N] = POINT { x: g.right - 1, y: g.bottom - 1 };
                pts[N + 1] = POINT { x: g.left + 1, y: g.bottom - 1 };
                let brush = CreateSolidBrush(blend(th.bg, *c, 70));
                let ob = SelectObject(dc, brush.into());
                let op = SelectObject(dc, GetStockObject(NULL_PEN));
                let _ = Polygon(dc, &pts);
                SelectObject(dc, ob);
                SelectObject(dc, op);
                let _ = DeleteObject(brush.into());
            }
            let pen = CreatePen(PS_SOLID, s(1).max(1), *c);
            let op = SelectObject(dc, pen.into());
            let _ = Polyline(dc, &pts[..N]);
            SelectObject(dc, op);
            let _ = DeleteObject(pen.into());
        }
        frame(dc, &g, color);

        if let Some(cores) = bars {
            let n = cores.len().max(1) as i32;
            let y0 = g.bottom + s(6);
            let y1 = r.bottom;
            let w = r.right - r.left;
            for (i, v) in cores.iter().enumerate() {
                let x0 = r.left + w * i as i32 / n;
                let x1 = (r.left + w * (i as i32 + 1) / n - s(2)).max(x0 + 1);
                let b = rect(x0, y0, x1, y1);
                fill(dc, &b, blend(th.bg, color, 30));
                let h = ((y1 - y0) as f32 * (v / 100.0).clamp(0.0, 1.0)) as i32;
                if h > 0 {
                    fill(dc, &rect(x0, y1 - h, x1, y1), color);
                }
            }
        }
    }
}
