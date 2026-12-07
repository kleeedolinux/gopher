//! Encoding / line-ending detection and streamed load + save (EM_STREAMIN / EM_STREAMOUT).
use crate::re::{self, EditStream};
use gcore::windows::Win32::Foundation::HWND;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};

#[link(name = "kernel32")]
extern "system" {
    fn MultiByteToWideChar(cp: u32, flags: u32, src: *const u8, n: i32, dst: *mut u16, dn: i32) -> i32;
    fn WideCharToMultiByte(cp: u32, flags: u32, src: *const u16, n: i32, dst: *mut u8, dn: i32, def: *const u8, used: *mut i32) -> i32;
    fn GetLocaleInfoW(lcid: u32, lctype: u32, buf: *mut u16, n: i32) -> i32;
    fn IsDBCSLeadByteEx(cp: u32, b: u8) -> i32;
}

#[derive(Clone, Copy, PartialEq)]
pub enum Enc {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    Ansi,
}

impl Enc {
    pub fn name(self) -> &'static str {
        match self {
            Enc::Utf8 => "UTF-8",
            Enc::Utf8Bom => "UTF-8 BOM",
            Enc::Utf16Le => "UTF-16 LE",
            Enc::Utf16Be => "UTF-16 BE",
            Enc::Ansi => "ANSI",
        }
    }
    fn bom(self) -> &'static [u8] {
        match self {
            Enc::Utf8Bom => &[0xEF, 0xBB, 0xBF],
            Enc::Utf16Le => &[0xFF, 0xFE],
            Enc::Utf16Be => &[0xFE, 0xFF],
            _ => &[],
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Eol {
    Crlf,
    Lf,
    Cr,
}

impl Eol {
    pub fn name(self) -> &'static str {
        match self {
            Eol::Crlf => "CRLF",
            Eol::Lf => "LF",
            Eol::Cr => "CR",
        }
    }
}

/// The system ANSI code page. The process code page is UTF-8 (manifest), so GetACP is useless here.
fn ansi_cp() -> u32 {
    let mut v: u32 = 0;
    // LOCALE_SYSTEM_DEFAULT, LOCALE_IDEFAULTANSICODEPAGE | LOCALE_RETURN_NUMBER
    let n = unsafe { GetLocaleInfoW(0x0800, 0x1004 | 0x2000_0000, &mut v as *mut u32 as *mut u16, 2) };
    if n == 0 || v == 0 {
        1252
    } else {
        v
    }
}

const CHUNK: usize = 256 * 1024;

/// BOM sniff, else validate the whole file as UTF-8 (streamed), else ANSI.
fn detect(f: &mut File) -> io::Result<Enc> {
    let mut buf = vec![0u8; CHUNK];
    let mut carry = 0usize; // bytes of an incomplete sequence kept at the start of buf
    let mut first = true;
    loop {
        let n = f.read(&mut buf[carry..])?;
        let total = carry + n;
        if first {
            first = false;
            if total >= 3 && buf[..3] == [0xEF, 0xBB, 0xBF] {
                return Ok(Enc::Utf8Bom);
            }
            if total >= 2 && buf[..2] == [0xFF, 0xFE] {
                return Ok(Enc::Utf16Le);
            }
            if total >= 2 && buf[..2] == [0xFE, 0xFF] {
                return Ok(Enc::Utf16Be);
            }
        }
        if n == 0 {
            return Ok(if carry == 0 { Enc::Utf8 } else { Enc::Ansi });
        }
        match std::str::from_utf8(&buf[..total]) {
            Ok(_) => carry = 0,
            Err(e) => {
                if e.error_len().is_some() {
                    return Ok(Enc::Ansi);
                }
                let v = e.valid_up_to();
                buf.copy_within(v..total, 0);
                carry = total - v;
            }
        }
    }
}

struct Loader {
    f: File,
    enc: Enc,
    cp: u32,
    lead: [bool; 256],
    dbcs: bool,
    raw: Vec<u8>,
    inbuf: Vec<u8>,
    out: Vec<u16>,
    pos: usize,
    eof: bool,
    last_cr: bool,
    crlf: usize,
    lf: usize,
    cr: usize,
    err: Option<io::Error>,
}

impl Loader {
    /// Read and decode the next chunk into `out` (line breaks normalised to '\r').
    fn fill(&mut self) {
        self.out.clear();
        self.pos = 0;
        let n = match self.f.read(&mut self.inbuf) {
            Ok(n) => n,
            Err(e) => {
                self.err = Some(e);
                0
            }
        };
        if n == 0 {
            self.eof = true;
        }
        self.raw.extend_from_slice(&self.inbuf[..n]);
        let raw = std::mem::take(&mut self.raw);
        let mut used = raw.len();
        match self.enc {
            Enc::Utf8 | Enc::Utf8Bom => match std::str::from_utf8(&raw) {
                Ok(s) => self.out.extend(s.encode_utf16()),
                Err(e) => {
                    if e.error_len().is_none() && !self.eof {
                        used = e.valid_up_to();
                        self.out.extend(std::str::from_utf8(&raw[..used]).unwrap_or("").encode_utf16());
                    } else {
                        self.out.extend(String::from_utf8_lossy(&raw).encode_utf16());
                    }
                }
            },
            Enc::Utf16Le | Enc::Utf16Be => {
                used = raw.len() & !1;
                let le = self.enc == Enc::Utf16Le;
                self.out.extend(raw[..used].chunks_exact(2).map(|p| {
                    let a = [p[0], p[1]];
                    if le {
                        u16::from_le_bytes(a)
                    } else {
                        u16::from_be_bytes(a)
                    }
                }));
                if self.eof {
                    used = raw.len();
                }
            }
            Enc::Ansi => {
                if self.dbcs && !self.eof {
                    // do not split a double-byte character across chunks
                    let mut i = 0;
                    while i < raw.len() {
                        let step = if self.lead[raw[i] as usize] { 2 } else { 1 };
                        if i + step > raw.len() {
                            break;
                        }
                        i += step;
                    }
                    used = i;
                }
                if used > 0 {
                    self.out.resize(used, 0);
                    let k = unsafe { MultiByteToWideChar(self.cp, 0, raw.as_ptr(), used as i32, self.out.as_mut_ptr(), used as i32) };
                    self.out.truncate(k.max(0) as usize);
                }
            }
        }
        let mut raw = raw;
        raw.drain(..used.min(raw.len()));
        self.raw = raw;

        let mut wr = 0;
        for i in 0..self.out.len() {
            let c = self.out[i];
            if c == 10 {
                if self.last_cr {
                    self.last_cr = false;
                    self.cr = self.cr.saturating_sub(1);
                    self.crlf += 1;
                    continue;
                }
                self.lf += 1;
                self.out[wr] = 13;
            } else {
                if c == 13 {
                    self.cr += 1;
                }
                self.out[wr] = c;
            }
            self.last_cr = c == 13;
            wr += 1;
        }
        self.out.truncate(wr);
    }
}

unsafe extern "system" fn in_cb(cookie: usize, buf: *mut u8, cb: i32, pcb: *mut i32) -> u32 {
    let l = &mut *(cookie as *mut Loader);
    let want = (cb.max(0) as usize) / 2;
    let mut done = 0;
    while done < want {
        if l.pos >= l.out.len() {
            if l.eof {
                break;
            }
            l.fill();
            continue;
        }
        let n = (want - done).min(l.out.len() - l.pos);
        std::ptr::copy_nonoverlapping(l.out.as_ptr().add(l.pos) as *const u8, buf.add(done * 2), n * 2);
        l.pos += n;
        done += n;
    }
    *pcb = (done * 2) as i32;
    0
}

/// Stream `path` into the editor, replacing its content.
pub fn load(edit: HWND, path: &str) -> io::Result<(Enc, Eol)> {
    let mut f = File::open(path)?;
    let enc = detect(&mut f)?;
    f.seek(SeekFrom::Start(enc.bom().len() as u64))?;
    let cp = ansi_cp();
    let mut lead = [false; 256];
    if enc == Enc::Ansi {
        for (b, l) in lead.iter_mut().enumerate().skip(128) {
            *l = unsafe { IsDBCSLeadByteEx(cp, b as u8) } != 0;
        }
    }
    let mut l = Loader {
        f,
        enc,
        cp,
        lead,
        dbcs: lead.iter().any(|&b| b),
        raw: Vec::new(),
        inbuf: vec![0u8; CHUNK],
        out: Vec::new(),
        pos: 0,
        eof: false,
        last_cr: false,
        crlf: 0,
        lf: 0,
        cr: 0,
        err: None,
    };
    let mut es = EditStream { cookie: &mut l as *mut Loader as usize, err: 0, cb: in_cb };
    re::sm(edit, re::EM_STREAMIN, re::SF_TEXT_UNICODE, &mut es as *mut EditStream as isize);
    if let Some(e) = l.err.take() {
        return Err(e);
    }
    let eol = if l.lf > l.crlf && l.lf >= l.cr {
        Eol::Lf
    } else if l.cr > l.crlf {
        Eol::Cr
    } else {
        Eol::Crlf
    };
    Ok((enc, eol))
}

struct Saver {
    w: BufWriter<File>,
    enc: Enc,
    eol: Eol,
    cp: u32,
    odd: Option<u8>,
    hi: Option<u16>,
    last_cr: bool,
    first: bool,
    units: Vec<u16>,
    bytes: Vec<u8>,
    err: Option<io::Error>,
}

impl Saver {
    fn push_eol(&mut self) {
        match self.eol {
            Eol::Crlf => self.units.extend_from_slice(&[13, 10]),
            Eol::Lf => self.units.push(10),
            Eol::Cr => self.units.push(13),
        }
    }

    fn chunk(&mut self, data: &[u8]) -> io::Result<()> {
        self.units.clear();
        self.bytes.clear();
        if let Some(h) = self.hi.take() {
            self.units.push(h);
        }
        let mut it = data.iter().copied();
        loop {
            let a = match self.odd.take().or_else(|| it.next()) {
                Some(a) => a,
                None => break,
            };
            let b = match it.next() {
                Some(b) => b,
                None => {
                    self.odd = Some(a);
                    break;
                }
            };
            let c = u16::from_le_bytes([a, b]);
            let first = std::mem::replace(&mut self.first, false);
            if first && c == 0xFEFF {
                continue;
            }
            if c == 13 {
                self.push_eol();
            } else if c == 10 {
                if !self.last_cr {
                    self.push_eol();
                }
            } else {
                self.units.push(c);
            }
            self.last_cr = c == 13;
        }
        // keep a trailing high surrogate for the next chunk
        if let Some(&l) = self.units.last() {
            if (0xD800..0xDC00).contains(&l) {
                self.hi = self.units.pop();
            }
        }
        self.encode()
    }

    fn encode(&mut self) -> io::Result<()> {
        match self.enc {
            Enc::Utf8 | Enc::Utf8Bom => {
                let mut tmp = [0u8; 4];
                for c in char::decode_utf16(self.units.iter().copied()) {
                    let c = c.unwrap_or('\u{FFFD}');
                    self.bytes.extend_from_slice(c.encode_utf8(&mut tmp).as_bytes());
                }
            }
            Enc::Utf16Le => self.units.iter().for_each(|u| self.bytes.extend_from_slice(&u.to_le_bytes())),
            Enc::Utf16Be => self.units.iter().for_each(|u| self.bytes.extend_from_slice(&u.to_be_bytes())),
            Enc::Ansi => {
                if !self.units.is_empty() {
                    self.bytes.resize(self.units.len() * 4, 0);
                    let k = unsafe {
                        WideCharToMultiByte(
                            self.cp,
                            0,
                            self.units.as_ptr(),
                            self.units.len() as i32,
                            self.bytes.as_mut_ptr(),
                            self.bytes.len() as i32,
                            std::ptr::null(),
                            std::ptr::null_mut(),
                        )
                    };
                    self.bytes.truncate(k.max(0) as usize);
                }
            }
        }
        self.w.write_all(&self.bytes)
    }
}

unsafe extern "system" fn out_cb(cookie: usize, buf: *mut u8, cb: i32, pcb: *mut i32) -> u32 {
    let s = &mut *(cookie as *mut Saver);
    let data = std::slice::from_raw_parts(buf, cb.max(0) as usize);
    *pcb = cb;
    match s.chunk(data) {
        Ok(()) => 0,
        Err(e) => {
            s.err = Some(e);
            1
        }
    }
}

/// Stream the editor content to `path` in the given encoding and line ending.
pub fn save(edit: HWND, path: &str, enc: Enc, eol: Eol) -> io::Result<()> {
    let mut f = File::create(path)?;
    f.write_all(enc.bom())?;
    let mut s = Saver {
        w: BufWriter::with_capacity(CHUNK, f),
        enc,
        eol,
        cp: ansi_cp(),
        odd: None,
        hi: None,
        last_cr: false,
        first: true,
        units: Vec::new(),
        bytes: Vec::new(),
        err: None,
    };
    let mut es = EditStream { cookie: &mut s as *mut Saver as usize, err: 0, cb: out_cb };
    re::sm(edit, re::EM_STREAMOUT, re::SF_TEXT_UNICODE, &mut es as *mut EditStream as isize);
    if let Some(e) = s.err.take() {
        return Err(e);
    }
    if s.hi.take().is_some() {
        s.units.clear();
        s.bytes.clear();
        s.units.push(0xFFFD);
        s.encode()?;
    }
    s.w.flush()
}
