//! Playlist: building it from command-line / dropped paths, and the play order
//! (sequential or shuffled permutation, loop off / one / all).
use std::path::Path;

use gcore::windows::Win32::UI::Shell::StrCmpLogicalW;
use gcore::{pcw, w};

pub const AUDIO_EXTS: &[&str] =
    &["mp3", "m4a", "aac", "flac", "wav", "wma", "ogg", "oga", "opus", "m4b", "mka", "ac3", "aif", "aiff", "amr"];
pub const VIDEO_EXTS: &[&str] = &[
    "mp4", "m4v", "mkv", "webm", "avi", "mov", "wmv", "mpg", "mpeg", "ts", "m2ts", "mts", "3gp", "3g2", "asf", "ogv",
];

fn ext_of(path: &str) -> String {
    Path::new(path).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

pub fn is_video(path: &str) -> bool {
    VIDEO_EXTS.contains(&ext_of(path).as_str())
}

pub fn is_media(path: &str) -> bool {
    let e = ext_of(path);
    AUDIO_EXTS.contains(&e.as_str()) || VIDEO_EXTS.contains(&e.as_str())
}

pub fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Media files directly inside `dir`, in Explorer's natural order.
fn media_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<(Vec<u16>, String)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            let s = p.to_string_lossy().into_owned();
            if is_media(&s) && p.is_file() {
                v.push((w(file_name(&s)), s));
            }
        }
    }
    v.sort_by(|a, b| unsafe { StrCmpLogicalW(pcw(&a.0), pcw(&b.0)).cmp(&0) });
    v.into_iter().map(|f| f.1).collect()
}

/// Turn the given paths into (playlist, start index).
/// One file => its media siblings; folders are expanded; several files are taken as given.
pub fn build(args: &[String]) -> (Vec<String>, usize) {
    if let [one] = args {
        let p = Path::new(one);
        if p.is_file() {
            let full = std::fs::canonicalize(p).ok().map(|c| c.to_string_lossy().trim_start_matches(r"\\?\").to_string());
            let one = full.unwrap_or_else(|| one.clone());
            let mut list = Path::new(&one).parent().map(media_in).unwrap_or_default();
            let idx = match list.iter().position(|f| f.eq_ignore_ascii_case(&one)) {
                Some(i) => i,
                None => {
                    list.insert(0, one);
                    0
                }
            };
            return (list, idx);
        }
    }
    let mut list = Vec::new();
    for a in args {
        let p = Path::new(a);
        if p.is_dir() {
            list.extend(media_in(p));
        } else {
            list.push(a.clone());
        }
    }
    (list, 0)
}

#[derive(Clone, Copy, PartialEq)]
pub enum Loop {
    Off,
    One,
    All,
}

pub struct Playlist {
    pub items: Vec<String>,
    /// Play order: indices into `items`.
    order: Vec<usize>,
    /// Position inside `order`.
    pos: usize,
    pub shuffle: bool,
    pub loop_mode: Loop,
    rng: u32,
}

impl Playlist {
    pub fn new(seed: u32) -> Playlist {
        Playlist { items: Vec::new(), order: Vec::new(), pos: 0, shuffle: false, loop_mode: Loop::Off, rng: seed | 1 }
    }

    pub fn set(&mut self, items: Vec<String>, start: usize) {
        self.items = items;
        self.reorder(start);
    }

    /// Index of the current item in `items`.
    pub fn cur(&self) -> usize {
        self.order.get(self.pos).copied().unwrap_or(0)
    }

    pub fn cur_path(&self) -> Option<&str> {
        self.items.get(self.cur()).map(String::as_str)
    }

    fn rand(&mut self) -> u32 {
        // xorshift32
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 17;
        self.rng ^= self.rng << 5;
        self.rng
    }

    /// Rebuild the order with `first` as the current item.
    fn reorder(&mut self, first: usize) {
        let n = self.items.len();
        self.order = (0..n).collect();
        self.pos = first.min(n.saturating_sub(1));
        if self.shuffle && n > 1 {
            self.order.swap(0, self.pos);
            for i in (2..n).rev() {
                let j = 1 + self.rand() as usize % i;
                self.order.swap(i, j);
            }
            self.pos = 0;
        }
    }

    pub fn set_shuffle(&mut self, on: bool) {
        self.shuffle = on;
        self.reorder(self.cur());
    }

    pub fn jump(&mut self, idx: usize) {
        if let Some(p) = self.order.iter().position(|&i| i == idx) {
            self.pos = p;
        }
    }

    /// Step forward (dir = 1) or back (-1). Returns false when there is nowhere to go.
    pub fn step(&mut self, dir: i32) -> bool {
        let n = self.order.len();
        if n == 0 {
            return false;
        }
        let wrap = self.loop_mode == Loop::All;
        if dir > 0 {
            if self.pos + 1 < n {
                self.pos += 1;
            } else if wrap {
                if self.shuffle {
                    let c = self.cur();
                    self.reorder(c);
                    // start a fresh permutation, but not with the item that just played
                    if n > 1 {
                        self.order.swap(0, n - 1);
                    }
                }
                self.pos = 0;
            } else {
                return false;
            }
        } else if self.pos > 0 {
            self.pos -= 1;
        } else if wrap {
            self.pos = n - 1;
        } else {
            return false;
        }
        true
    }
}
