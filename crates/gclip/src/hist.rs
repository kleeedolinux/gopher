//! Pure clipboard-history logic: no Win32 types, fully unit-tested.
//!
//! The history lives in memory only. Entries are kept newest first; the list is capped by
//! entry count and by total bytes, dropping the oldest unpinned entries.

pub const MAX_ENTRIES: usize = 50;
pub const MAX_BYTES: usize = 32 << 20;
/// Largest text entry that is recorded (UTF-8 bytes).
pub const MAX_TEXT: usize = 1 << 20;

/// Standard opt-out formats set by password managers and similar programs.
pub const FMT_EXCLUDE: &str = "ExcludeClipboardContentFromMonitorProcessing";
pub const FMT_CAN_INCLUDE: &str = "CanIncludeInClipboardHistory";

/// Small preview bitmap: top-down 32-bpp BGRX rows.
#[derive(Clone, PartialEq, Debug)]
pub struct Thumb {
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImgFmt {
    Dib,
    DibV5,
    Png,
}

pub enum Data {
    Text(String),
    /// The original clipboard bytes, one blob per captured format, plus the list thumbnail.
    Image { parts: Vec<(ImgFmt, Vec<u8>)>, thumb: Option<Thumb>, w: u32, h: u32 },
}

impl Data {
    pub fn bytes(&self) -> usize {
        match self {
            Data::Text(s) => s.len(),
            Data::Image { parts, thumb, .. } => {
                parts.iter().map(|p| p.1.len()).sum::<usize>() + thumb.as_ref().map_or(0, |t| t.bgra.len())
            }
        }
    }

    fn same(&self, other: &Data) -> bool {
        match (self, other) {
            (Data::Text(a), Data::Text(b)) => a == b,
            (Data::Image { parts: a, .. }, Data::Image { parts: b, .. }) => a == b,
            _ => false,
        }
    }
}

fn wipe_bytes(b: &mut [u8]) {
    for x in b.iter_mut() {
        // volatile so the store is not optimized away before the buffer is freed
        unsafe { std::ptr::write_volatile(x, 0) };
    }
}

/// Copied content is overwritten before its memory goes back to the allocator.
impl Drop for Data {
    fn drop(&mut self) {
        match self {
            Data::Text(s) => wipe_bytes(unsafe { s.as_bytes_mut() }),
            Data::Image { parts, thumb, .. } => {
                for p in parts.iter_mut() {
                    wipe_bytes(&mut p.1);
                }
                if let Some(t) = thumb {
                    wipe_bytes(&mut t.bgra);
                }
            }
        }
    }
}

pub struct Entry {
    pub id: u64,
    pub data: Data,
    pub pinned: bool,
    /// Up to three lines of text for the card (empty for images).
    pub preview: String,
}

#[derive(PartialEq, Eq, Debug, Clone, Copy)]
pub enum Push {
    Added,
    /// Identical content was already in the history: it moved to the top.
    Moved,
    Rejected,
}

pub struct History {
    entries: Vec<Entry>,
    next_id: u64,
    max_entries: usize,
    max_bytes: usize,
}

impl History {
    pub fn new() -> Self {
        Self::with_caps(MAX_ENTRIES, MAX_BYTES)
    }

    pub fn with_caps(max_entries: usize, max_bytes: usize) -> Self {
        History { entries: Vec::new(), next_id: 1, max_entries, max_bytes }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn bytes(&self) -> usize {
        self.entries.iter().map(|e| e.data.bytes()).sum()
    }

    pub fn index_of(&self, id: u64) -> Option<usize> {
        self.entries.iter().position(|e| e.id == id)
    }

    /// Record freshly copied content as the newest entry.
    pub fn push(&mut self, data: Data) -> Push {
        let size = data.bytes();
        let ok = match &data {
            Data::Text(s) => !s.is_empty() && s.len() <= MAX_TEXT,
            Data::Image { parts, .. } => !parts.is_empty(),
        };
        if !ok || size > self.max_bytes {
            return Push::Rejected;
        }
        if let Some(i) = self.entries.iter().position(|e| e.data.same(&data)) {
            let e = self.entries.remove(i);
            self.entries.insert(0, e);
            return Push::Moved;
        }
        let preview = match &data {
            Data::Text(s) => preview(s, 3, 240),
            Data::Image { .. } => String::new(),
        };
        let id = self.next_id;
        self.next_id += 1;
        self.entries.insert(0, Entry { id, data, pinned: false, preview });
        self.enforce();
        Push::Added
    }

    /// Drop the oldest unpinned entries until both caps hold. The newest entry and pinned
    /// entries are never dropped.
    fn enforce(&mut self) {
        while self.entries.len() > self.max_entries || self.bytes() > self.max_bytes {
            match self.entries.iter().rposition(|e| !e.pinned) {
                Some(i) if i > 0 => {
                    self.entries.remove(i);
                }
                _ => break,
            }
        }
    }

    pub fn move_to_top(&mut self, id: u64) {
        if let Some(i) = self.index_of(id) {
            let e = self.entries.remove(i);
            self.entries.insert(0, e);
        }
    }

    pub fn remove(&mut self, id: u64) {
        if let Some(i) = self.index_of(id) {
            self.entries.remove(i);
        }
    }

    pub fn toggle_pin(&mut self, id: u64) {
        if let Some(i) = self.index_of(id) {
            self.entries[i].pinned = !self.entries[i].pinned;
        }
    }

    /// "Clear all": pinned entries survive.
    pub fn clear(&mut self) {
        self.entries.retain(|e| e.pinned);
    }

    /// Forget everything, pinned or not (history turned off).
    pub fn wipe(&mut self) {
        self.entries.clear();
    }
}

/// True when the clipboard content must not be recorded. `formats` lists the opt-out formats
/// present on the clipboard with their DWORD value if one could be read.
pub fn excluded(formats: &[(&str, Option<u32>)]) -> bool {
    formats.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case(FMT_EXCLUDE) || (name.eq_ignore_ascii_case(FMT_CAN_INCLUDE) && *value == Some(0))
    })
}

/// Card text: at most `max_lines` non-blank lines and `max_chars` characters, with an ellipsis
/// when something was cut. Control characters become spaces.
pub fn preview(text: &str, max_lines: usize, max_chars: usize) -> String {
    let mut out = String::new();
    let (mut lines, mut chars, mut cut) = (0usize, 0usize, false);
    for line in text.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        if lines == max_lines {
            cut = true;
            break;
        }
        if lines > 0 {
            out.push('\n');
        }
        for ch in line.chars() {
            if chars == max_chars {
                cut = true;
                break;
            }
            out.push(if ch.is_control() { ' ' } else { ch });
            chars += 1;
        }
        lines += 1;
        if cut {
            break;
        }
    }
    if cut {
        out.push('\u{2026}');
    }
    out
}

/// Largest size with the aspect ratio of `w` x `h` that fits `max_w` x `max_h` (never upscales).
pub fn fit(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (w, h, mw, mh) = (w.max(1) as u64, h.max(1) as u64, max_w.max(1) as u64, max_h.max(1) as u64);
    if w <= mw && h <= mh {
        return (w as u32, h as u32);
    }
    if w * mh > h * mw {
        (mw as u32, (h * mw / w).max(1) as u32)
    } else {
        ((w * mh / h).max(1) as u32, mh as u32)
    }
}

/// Top-left corner for a `w` x `h` popup anchored at (`ax`, `ay`) (a caret or the mouse), kept
/// inside `work` = (left, top, right, bottom). Opens below the anchor, or above it when there is
/// no room below. `gap` is the anchor height plus spacing.
pub fn place(ax: i32, ay: i32, gap: i32, w: i32, h: i32, work: (i32, i32, i32, i32)) -> (i32, i32) {
    let (l, t, r, b) = work;
    let mut y = ay.saturating_add(gap);
    if y.saturating_add(h) > b {
        let above = ay.saturating_sub(h).saturating_sub(4);
        y = if above >= t { above } else { b.saturating_sub(h) };
    }
    let x = ax.min(r.saturating_sub(w)).max(l);
    (x, y.min(b.saturating_sub(h)).max(t))
}

// ---------- DIB parsing ----------

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o.checked_add(2)?)?.try_into().ok()?))
}
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o.checked_add(4)?)?.try_into().ok()?))
}

/// Layout of a packed DIB (CF_DIB / CF_DIBV5 memory block), validated against its length.
#[derive(Debug, PartialEq)]
pub struct DibInfo {
    pub w: u32,
    pub h: u32,
    pub top_down: bool,
    pub bpp: u16,
    /// Offset of the pixel rows.
    pub off: usize,
    pub stride: usize,
    /// Offset of the colour table (meaningful for bpp <= 8).
    pub pal_off: usize,
    pub colors: usize,
    /// r, g, b masks for 16/32 bpp.
    pub masks: [u32; 3],
}

/// Parse and validate a packed DIB header. `None` for anything truncated, corrupt or in a
/// compression we do not decode (RLE, JPEG, PNG).
pub fn dib_info(b: &[u8]) -> Option<DibInfo> {
    let hdr = u32_at(b, 0)? as usize;
    if !(40..=1024).contains(&hdr) || hdr > b.len() {
        return None;
    }
    let w = u32_at(b, 4)? as i32;
    let hraw = u32_at(b, 8)? as i32;
    let planes = u16_at(b, 12)?;
    let bpp = u16_at(b, 14)?;
    let comp = u32_at(b, 16)?;
    let used = u32_at(b, 32)? as usize;
    if w <= 0 || hraw == 0 || hraw == i32::MIN || w > 32768 || hraw.unsigned_abs() > 32768 || planes != 1 {
        return None;
    }
    if !matches!(bpp, 1 | 4 | 8 | 16 | 24 | 32) {
        return None;
    }
    let bitfields = comp == 3 && (bpp == 16 || bpp == 32);
    if comp != 0 && !bitfields {
        return None;
    }
    let (w, h) = (w as u32, hraw.unsigned_abs());
    let colors = if bpp <= 8 {
        let full = 1usize << bpp;
        if used == 0 || used > full {
            full
        } else {
            used
        }
    } else if used <= 256 {
        used
    } else {
        return None;
    };
    let masks = if bitfields {
        [u32_at(b, 40)?, u32_at(b, 44)?, u32_at(b, 48)?]
    } else if bpp == 16 {
        [0x7C00, 0x03E0, 0x001F]
    } else {
        [0x00FF_0000, 0x0000_FF00, 0x0000_00FF]
    };
    let pal_off = hdr + if bitfields && hdr == 40 { 12 } else { 0 };
    let mut off = pal_off.checked_add(colors.checked_mul(4)?)?;
    let stride = ((w as usize).checked_mul(bpp as usize)?.checked_add(31)? / 32).checked_mul(4)?;
    let need = stride.checked_mul(h as usize)?;
    // Some programs write V4/V5 headers followed by three more mask DWORDs before the pixels.
    if bitfields && hdr > 40 && b.len() >= off.checked_add(need)?.checked_add(12)? {
        off += 12;
    }
    if b.len() < off.checked_add(need)? {
        return None;
    }
    Some(DibInfo { w, h, top_down: hraw < 0, bpp, off, stride, pal_off, colors, masks })
}

fn channel(px: u32, mask: u32) -> u32 {
    if mask == 0 {
        return 0;
    }
    let v = (px & mask) >> mask.trailing_zeros();
    let bits = mask.count_ones();
    let max = (mask >> mask.trailing_zeros()) as u64;
    if bits == 8 && max == 255 {
        v
    } else {
        (v as u64 * 255 / max.max(1)) as u32
    }
}

/// (b, g, r) of the pixel at column `x` of the row starting at byte `row`.
fn pixel(b: &[u8], d: &DibInfo, row: usize, x: usize) -> (u32, u32, u32) {
    let at = |o: usize| b.get(o).copied().unwrap_or(0) as u32;
    match d.bpp {
        32 => {
            let o = row + x * 4;
            let px = at(o) | at(o + 1) << 8 | at(o + 2) << 16 | at(o + 3) << 24;
            (channel(px, d.masks[2]), channel(px, d.masks[1]), channel(px, d.masks[0]))
        }
        24 => {
            let o = row + x * 3;
            (at(o), at(o + 1), at(o + 2))
        }
        16 => {
            let o = row + x * 2;
            let px = at(o) | at(o + 1) << 8;
            (channel(px, d.masks[2]), channel(px, d.masks[1]), channel(px, d.masks[0]))
        }
        _ => {
            let bpp = d.bpp as usize;
            let byte = at(row + x * bpp / 8);
            let shift = 8 - bpp - (x * bpp) % 8;
            let idx = ((byte >> shift) & ((1 << bpp) - 1)) as usize;
            if idx >= d.colors {
                return (0, 0, 0);
            }
            let o = d.pal_off + idx * 4;
            (at(o), at(o + 1), at(o + 2))
        }
    }
}

/// Decode a packed DIB into a thumbnail no larger than `max_w` x `max_h`. Never panics on bad
/// input: anything that does not validate returns `None`.
pub fn thumb_from_dib(b: &[u8], max_w: u32, max_h: u32) -> Option<(Thumb, u32, u32)> {
    let d = dib_info(b)?;
    let (tw, th) = fit(d.w, d.h, max_w.clamp(1, 2048), max_h.clamp(1, 2048));
    let (sw, sh) = (d.w as usize, d.h as usize);
    let mut out = Vec::with_capacity(tw as usize * th as usize * 4);
    for dy in 0..th as usize {
        let y0 = dy * sh / th as usize;
        let y1 = ((dy + 1) * sh / th as usize).max(y0 + 1).min(sh);
        let ystep = ((y1 - y0) / 4).max(1);
        for dx in 0..tw as usize {
            let x0 = dx * sw / tw as usize;
            let x1 = ((dx + 1) * sw / tw as usize).max(x0 + 1).min(sw);
            let xstep = ((x1 - x0) / 4).max(1);
            let (mut sb, mut sg, mut sr, mut n) = (0u32, 0u32, 0u32, 0u32);
            let mut y = y0;
            while y < y1 {
                let file_row = if d.top_down { y } else { sh - 1 - y };
                let row = d.off + file_row * d.stride;
                let mut x = x0;
                while x < x1 {
                    let (pb, pg, pr) = pixel(b, &d, row, x);
                    sb += pb;
                    sg += pg;
                    sr += pr;
                    n += 1;
                    x += xstep;
                }
                y += ystep;
            }
            let n = n.max(1);
            out.extend_from_slice(&[(sb / n) as u8, (sg / n) as u8, (sr / n) as u8, 255]);
        }
    }
    Some((Thumb { w: tw, h: th, bgra: out }, d.w, d.h))
}

/// A synthetic bottom-up 32-bpp DIB (colour gradient) for tests and the `--test` switches.
pub fn sample_dib(w: u32, h: u32, seed: u8) -> Vec<u8> {
    let (w, h) = (w.clamp(1, 2048), h.clamp(1, 2048));
    let mut b = Vec::with_capacity(40 + (w * h * 4) as usize);
    b.extend_from_slice(&40u32.to_le_bytes());
    b.extend_from_slice(&(w as i32).to_le_bytes());
    b.extend_from_slice(&(h as i32).to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&32u16.to_le_bytes());
    b.extend_from_slice(&[0u8; 24]);
    for y in 0..h {
        for x in 0..w {
            let r = (x * 255 / w) as u8;
            let g = (y * 255 / h) as u8;
            let checker = ((x / 16 + y / 16) % 2) as u8 * 40;
            b.extend_from_slice(&[seed.wrapping_add(checker), g, r, 255]);
        }
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Data {
        Data::Text(s.to_string())
    }
    fn texts(h: &History) -> Vec<String> {
        h.entries()
            .iter()
            .map(|e| match &e.data {
                Data::Text(s) => s.clone(),
                Data::Image { .. } => "<img>".into(),
            })
            .collect()
    }

    #[test]
    fn newest_first_and_count_cap() {
        let mut h = History::with_caps(3, 1 << 20);
        for i in 0..5 {
            assert_eq!(h.push(text(&format!("t{i}"))), Push::Added);
        }
        assert_eq!(texts(&h), ["t4", "t3", "t2"]);
    }

    #[test]
    fn default_caps() {
        let mut h = History::new();
        for i in 0..80 {
            h.push(text(&format!("entry {i}")));
        }
        assert_eq!(h.len(), MAX_ENTRIES);
        assert_eq!(texts(&h)[0], "entry 79");
    }

    #[test]
    fn byte_cap_drops_oldest() {
        let mut h = History::with_caps(50, 100);
        h.push(text(&"a".repeat(40)));
        h.push(text(&"b".repeat(40)));
        h.push(text(&"c".repeat(40)));
        assert_eq!(h.len(), 2);
        assert!(h.bytes() <= 100);
        assert!(texts(&h)[0].starts_with('c'));
        // larger than the whole cap: not recorded, history untouched
        assert_eq!(h.push(text(&"d".repeat(101))), Push::Rejected);
        assert_eq!(h.len(), 2);
    }

    #[test]
    fn text_cap_and_empty() {
        let mut h = History::new();
        assert_eq!(h.push(text("")), Push::Rejected);
        assert_eq!(h.push(text(&"x".repeat(MAX_TEXT + 1))), Push::Rejected);
        assert_eq!(h.push(text(&"x".repeat(MAX_TEXT))), Push::Added);
        assert_eq!(h.len(), 1);
    }

    #[test]
    fn dedup() {
        let mut h = History::new();
        h.push(text("a"));
        assert_eq!(h.push(text("a")), Push::Moved);
        assert_eq!(h.len(), 1);
        h.push(text("b"));
        assert_eq!(h.push(text("a")), Push::Moved);
        assert_eq!(texts(&h), ["a", "b"]);
        let img = |seed| Data::Image { parts: vec![(ImgFmt::Dib, sample_dib(4, 4, seed))], thumb: None, w: 4, h: 4 };
        assert_eq!(h.push(img(1)), Push::Added);
        assert_eq!(h.push(img(1)), Push::Moved);
        assert_eq!(h.push(img(2)), Push::Added);
        assert_eq!(h.len(), 4);
    }

    #[test]
    fn pin_survives_clear_and_caps() {
        let mut h = History::with_caps(3, 1 << 20);
        h.push(text("keep"));
        let id = h.entries()[0].id;
        h.toggle_pin(id);
        for i in 0..5 {
            h.push(text(&format!("t{i}")));
        }
        assert_eq!(texts(&h), ["t4", "t3", "keep"]);
        h.clear();
        assert_eq!(texts(&h), ["keep"]);
        assert!(h.entries()[0].pinned);
        h.toggle_pin(id);
        h.clear();
        assert_eq!(h.len(), 0);
    }

    #[test]
    fn wipe_remove_move() {
        let mut h = History::new();
        h.push(text("a"));
        h.push(text("b"));
        h.push(text("c"));
        let a = h.entries()[2].id;
        h.move_to_top(a);
        assert_eq!(texts(&h), ["a", "c", "b"]);
        h.remove(a);
        h.remove(9999);
        assert_eq!(texts(&h), ["c", "b"]);
        h.toggle_pin(h.entries()[0].id);
        h.wipe();
        assert_eq!(h.len(), 0);
    }

    #[test]
    fn opt_out() {
        assert!(!excluded(&[]));
        assert!(excluded(&[(FMT_EXCLUDE, None)]));
        assert!(excluded(&[("excludeclipboardcontentfrommonitorprocessing", Some(1))]));
        assert!(excluded(&[(FMT_CAN_INCLUDE, Some(0))]));
        assert!(!excluded(&[(FMT_CAN_INCLUDE, Some(1))]));
        assert!(!excluded(&[(FMT_CAN_INCLUDE, None)]));
        assert!(!excluded(&[("CanUploadToCloudClipboard", Some(0)), ("HTML Format", None)]));
        assert!(excluded(&[("HTML Format", None), (FMT_CAN_INCLUDE, Some(1)), (FMT_EXCLUDE, None)]));
    }

    #[test]
    fn preview_truncation() {
        assert_eq!(preview("hello", 3, 240), "hello");
        assert_eq!(preview("a\r\nb\r\nc", 3, 240), "a\nb\nc");
        assert_eq!(preview("a\nb\nc\nd", 3, 240), "a\nb\nc\u{2026}");
        assert_eq!(preview("\n\n  \nfirst\n\nsecond\n", 3, 240), "first\nsecond");
        assert_eq!(preview("abcdef", 3, 4), "abcd\u{2026}");
        assert_eq!(preview("a\tb\u{7}c", 3, 240), "a b c");
        assert_eq!(preview("", 3, 240), "");
        assert_eq!(preview("   \n\t", 3, 240), "");
        // multi-byte characters are counted as characters, never split
        assert_eq!(preview("áéíóú", 3, 3), "áéí\u{2026}");
        assert_eq!(preview(&"x".repeat(MAX_TEXT), 3, 240).chars().count(), 241);
    }

    #[test]
    fn fit_and_place() {
        assert_eq!(fit(100, 50, 300, 120), (100, 50));
        assert_eq!(fit(1920, 1080, 320, 120), (213, 120));
        assert_eq!(fit(4000, 100, 320, 120), (320, 8));
        assert_eq!(fit(1, 100000, 320, 120), (1, 120));
        assert_eq!(fit(0, 0, 0, 0), (1, 1));
        let work = (0, 0, 1920, 1040);
        assert_eq!(place(100, 100, 20, 360, 400, work), (100, 120));
        assert_eq!(place(1900, 100, 20, 360, 400, work), (1560, 120)); // right edge
        assert_eq!(place(100, 1000, 20, 360, 400, work), (100, 596)); // flips above
        assert_eq!(place(-50, -50, 20, 360, 400, work), (0, 0));
        assert_eq!(place(100, 300, 20, 360, 2000, work), (100, 0)); // taller than the screen
        assert_eq!(place(i32::MAX, i32::MAX, i32::MAX, 360, 400, work), (1560, 640));
    }

    #[test]
    fn dib_good() {
        let b = sample_dib(64, 48, 10);
        let d = dib_info(&b).unwrap();
        assert_eq!((d.w, d.h, d.bpp, d.off, d.stride, d.top_down), (64, 48, 32, 40, 256, false));
        let (t, w, h) = thumb_from_dib(&b, 32, 32).unwrap();
        assert_eq!((w, h, t.w, t.h), (64, 48, 32, 24));
        assert_eq!(t.bgra.len(), 32 * 24 * 4);
        // bottom-up source: the first thumbnail row is the last file row (g near max)
        assert!(t.bgra[1] > 200, "g = {}", t.bgra[1]);
        // red grows left to right
        assert!(t.bgra[2] < 20 && t.bgra[31 * 4 + 2] > 200);
        // no upscale
        let (t, ..) = thumb_from_dib(&b, 500, 500).unwrap();
        assert_eq!((t.w, t.h), (64, 48));
    }

    #[test]
    fn dib_formats() {
        // 24 bpp top-down 3x2, rows padded to 12 bytes
        let mut b = Vec::new();
        b.extend_from_slice(&40u32.to_le_bytes());
        b.extend_from_slice(&3i32.to_le_bytes());
        b.extend_from_slice(&(-2i32).to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&24u16.to_le_bytes());
        b.extend_from_slice(&[0u8; 24]);
        b.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 0, 0]);
        b.extend_from_slice(&[11, 12, 13, 14, 15, 16, 17, 18, 19, 0, 0, 0]);
        let (t, ..) = thumb_from_dib(&b, 10, 10).unwrap();
        assert_eq!(&t.bgra[..8], &[1, 2, 3, 255, 4, 5, 6, 255]);
        assert_eq!(&t.bgra[12..16], &[11, 12, 13, 255]);

        // 8 bpp with a 2-colour table
        let mut p = Vec::new();
        p.extend_from_slice(&40u32.to_le_bytes());
        p.extend_from_slice(&2i32.to_le_bytes());
        p.extend_from_slice(&1i32.to_le_bytes());
        p.extend_from_slice(&1u16.to_le_bytes());
        p.extend_from_slice(&8u16.to_le_bytes());
        p.extend_from_slice(&[0u8; 16]);
        p.extend_from_slice(&2u32.to_le_bytes());
        p.extend_from_slice(&0u32.to_le_bytes());
        p.extend_from_slice(&[10, 20, 30, 0, 40, 50, 60, 0]); // palette
        p.extend_from_slice(&[1, 0, 0, 0]); // pixels: idx 1, idx 0
        let (t, ..) = thumb_from_dib(&p, 10, 10).unwrap();
        assert_eq!(&t.bgra[..], &[40, 50, 60, 255, 10, 20, 30, 255]);
        // palette index beyond the table: black, no panic
        let n = p.len();
        p[n - 4] = 200;
        let (t, ..) = thumb_from_dib(&p, 10, 10).unwrap();
        assert_eq!(&t.bgra[..4], &[0, 0, 0, 255]);

        // 16 bpp 5-6-5 bitfields, one white pixel
        let mut q = Vec::new();
        q.extend_from_slice(&40u32.to_le_bytes());
        q.extend_from_slice(&1i32.to_le_bytes());
        q.extend_from_slice(&1i32.to_le_bytes());
        q.extend_from_slice(&1u16.to_le_bytes());
        q.extend_from_slice(&16u16.to_le_bytes());
        q.extend_from_slice(&3u32.to_le_bytes());
        q.extend_from_slice(&[0u8; 20]);
        for m in [0xF800u32, 0x07E0, 0x001F] {
            q.extend_from_slice(&m.to_le_bytes());
        }
        q.extend_from_slice(&[0xFF, 0xFF, 0, 0]);
        let (t, ..) = thumb_from_dib(&q, 10, 10).unwrap();
        assert_eq!(&t.bgra[..], &[255, 255, 255, 255]);

        // V5 header (124 bytes) with bitfields
        let mut v = vec![0u8; 124];
        v[0..4].copy_from_slice(&124u32.to_le_bytes());
        v[4..8].copy_from_slice(&1i32.to_le_bytes());
        v[8..12].copy_from_slice(&1i32.to_le_bytes());
        v[12..14].copy_from_slice(&1u16.to_le_bytes());
        v[14..16].copy_from_slice(&32u16.to_le_bytes());
        v[16..20].copy_from_slice(&3u32.to_le_bytes());
        v[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
        v[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
        v[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
        v.extend_from_slice(&[7, 8, 9, 255]);
        assert_eq!(dib_info(&v).unwrap().off, 124);
        let (t, ..) = thumb_from_dib(&v, 10, 10).unwrap();
        assert_eq!(&t.bgra[..], &[7, 8, 9, 255]);
        // same with the three redundant mask DWORDs before the pixels
        let mut v2 = v[..124].to_vec();
        v2.extend_from_slice(&[0u8; 12]);
        v2.extend_from_slice(&[7, 8, 9, 255]);
        assert_eq!(dib_info(&v2).unwrap().off, 136);
    }

    #[test]
    fn dib_corrupt_never_panics() {
        let good = sample_dib(40, 30, 3);
        // every truncation
        for n in 0..good.len() {
            assert!(thumb_from_dib(&good[..n], 32, 32).is_none(), "len {n}");
        }
        assert!(thumb_from_dib(&[], 32, 32).is_none());
        // every single-field corruption of the header with hostile values
        for off in (0..40).step_by(2) {
            for v in [0u8, 1, 0x7F, 0x80, 0xFF] {
                let mut b = good.clone();
                b[off] = v;
                b[off + 1] = v;
                let _ = thumb_from_dib(&b, 32, 32);
                let _ = dib_info(&b);
            }
        }
        // hostile explicit cases
        let mut b = good.clone();
        b[4..8].copy_from_slice(&i32::MAX.to_le_bytes());
        assert!(dib_info(&b).is_none());
        b[4..8].copy_from_slice(&(-5i32).to_le_bytes());
        assert!(dib_info(&b).is_none());
        let mut b = good.clone();
        b[8..12].copy_from_slice(&i32::MIN.to_le_bytes());
        assert!(dib_info(&b).is_none());
        let mut b = good.clone();
        b[16..20].copy_from_slice(&1u32.to_le_bytes()); // RLE8
        assert!(dib_info(&b).is_none());
        let mut b = good.clone();
        b[32..36].copy_from_slice(&u32::MAX.to_le_bytes()); // absurd colour count
        assert!(dib_info(&b).is_none());
        let mut b = good.clone();
        b[0..4].copy_from_slice(&12u32.to_le_bytes()); // BITMAPCOREHEADER
        assert!(dib_info(&b).is_none());
        // pseudo-random garbage
        let mut s = 0x1234_5678u32;
        for _ in 0..2000 {
            let len = (s % 200) as usize;
            let mut g = Vec::with_capacity(len);
            for _ in 0..len {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                g.push((s >> 24) as u8);
            }
            if g.len() >= 4 {
                g[0] = 40;
                g[1] = 0;
                g[2] = 0;
                g[3] = 0;
            }
            let _ = thumb_from_dib(&g, 16, 16);
        }
    }

    #[test]
    fn zero_mask_channel() {
        assert_eq!(channel(0xFFFF_FFFF, 0), 0);
        assert_eq!(channel(0x0000_F800, 0xF800), 255);
        assert_eq!(channel(0x1234_5678, 0xFFFF_FFFF), (0x1234_5678u64 * 255 / 0xFFFF_FFFF) as u32);
    }
}
