//! The document (canvas size + layers + selection) and its history.
//!
//! `Document` is a persistent value: cloning it copies a few pointers, because layers and
//! their tiles are `Arc`s. History is therefore just a list of documents; two neighbouring
//! states share every tile that did not change, so an undo step costs exactly the tiles the
//! operation touched and undo/redo restores the previous bytes by construction.

use crate::comp::flatten_doc;
use crate::geom::Rect;
use crate::px::{blend_pp, mul_px, premul, unpremul, Blend};
use crate::tiles::{size_ok, Layer, Mask, Surface, TILE_BYTES};
use crate::xform::{self, Filter};
use std::sync::Arc;

#[derive(Clone)]
pub struct Document {
    pub w: i32,
    pub h: i32,
    /// Bottom layer first.
    pub layers: Vec<Arc<Layer>>,
    pub active: usize,
    /// `None` = no selection (everything is editable).
    pub sel: Option<Arc<Mask>>,
}

/// What changed between two documents, for repainting.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Diff {
    /// Size or layer structure changed: recomposite everything.
    pub full: bool,
    pub rect: Rect,
    pub sel: bool,
}

impl Document {
    /// New document with one layer filled with the S pixel `bg` (0 = transparent).
    pub fn new(w: i32, h: i32, bg: u32) -> Option<Document> {
        let mut l = Layer::new(w, h, "Background")?;
        if !l.fill_all(bg) {
            return None;
        }
        Some(Document { w, h, layers: vec![Arc::new(l)], active: 0, sel: None })
    }

    /// Single-layer document from a flat S image.
    pub fn from_surface(s: &Surface) -> Option<Document> {
        let l = Layer::from_surface(s, "Background")?;
        Some(Document { w: s.w, h: s.h, layers: vec![Arc::new(l)], active: 0, sel: None })
    }

    pub fn rect(&self) -> Rect {
        Rect::new(0, 0, self.w, self.h)
    }

    pub fn active_index(&self) -> usize {
        self.active.min(self.layers.len().saturating_sub(1))
    }

    pub fn layer(&self) -> Option<&Layer> {
        self.layers.get(self.active_index()).map(|l| l.as_ref())
    }

    /// Active layer for writing (un-shares the tile table, not the tiles).
    pub fn layer_mut(&mut self) -> Option<&mut Layer> {
        let i = self.active_index();
        self.layers.get_mut(i).map(Arc::make_mut)
    }

    /// Selection bounds, or the whole canvas when nothing is selected.
    pub fn sel_bounds(&self) -> Rect {
        match &self.sel {
            Some(m) => m.bounds().unwrap_or(Rect::EMPTY),
            None => self.rect(),
        }
    }

    pub fn unique_name(&self, base: &str) -> String {
        let mut n = self.layers.len() + 1;
        loop {
            let name = format!("{base} {n}");
            if !self.layers.iter().any(|l| l.name == name) {
                return name;
            }
            n += 1;
        }
    }

    // ----- layer operations (return false and leave the document untouched on failure) -----

    pub fn add_layer(&mut self, name: &str) -> bool {
        let Some(l) = Layer::new(self.w, self.h, name) else { return false };
        let at = (self.active_index() + 1).min(self.layers.len());
        self.layers.insert(at, Arc::new(l));
        self.active = at;
        true
    }

    pub fn duplicate_layer(&mut self) -> bool {
        let i = self.active_index();
        let Some(src) = self.layers.get(i) else { return false };
        let mut l = Layer::clone(src);
        l.id = crate::tiles::next_id();
        l.name = format!("{} copy", l.name);
        self.layers.insert(i + 1, Arc::new(l));
        self.active = i + 1;
        true
    }

    pub fn delete_layer(&mut self) -> bool {
        if self.layers.len() <= 1 {
            return false;
        }
        let i = self.active_index();
        self.layers.remove(i);
        self.active = i.saturating_sub(1).min(self.layers.len() - 1);
        true
    }

    /// Move layer `from` so that it ends up at index `to`.
    pub fn move_layer(&mut self, from: usize, to: usize) -> bool {
        let n = self.layers.len();
        if from >= n || to >= n || from == to {
            return false;
        }
        let l = self.layers.remove(from);
        self.layers.insert(to, l);
        self.active = to;
        true
    }

    /// Merge the active layer into the one below it.
    pub fn merge_down(&mut self) -> bool {
        let i = self.active_index();
        if i == 0 || i >= self.layers.len() {
            return false;
        }
        let (up, low) = (self.layers[i].clone(), self.layers[i - 1].clone());
        let (ou, ol) = (op255(up.opacity), op255(low.opacity));
        let mode = up.blend;
        let mut out = Layer::clone(&low);
        out.opacity = 100;
        let mut ok = true;
        for (ti, slot) in out.tiles.iter_mut().enumerate() {
            let ut = up.tiles.get(ti).and_then(|t| t.as_ref());
            let lt = low.tiles.get(ti).and_then(|t| t.as_ref());
            match (lt, ut) {
                (None, None) => {}
                (Some(_), None) if ol == 255 => {}
                (None, Some(u)) if ou == 255 => *slot = Some(u.clone()),
                _ => {
                    let Some(mut buf) = crate::tiles::try_vec(crate::tiles::TLEN, 0u32) else {
                        ok = false;
                        break;
                    };
                    for (k, d) in buf.iter_mut().enumerate() {
                        let l = lt.and_then(|t| t.get(k)).copied().unwrap_or(0);
                        let u = ut.and_then(|t| t.get(k)).copied().unwrap_or(0);
                        *d = merge_px(l, ol, u, ou, mode);
                    }
                    *slot = Some(Arc::new(buf));
                }
            }
        }
        if !ok {
            return false;
        }
        self.layers[i - 1] = Arc::new(out);
        self.layers.remove(i);
        self.active = i - 1;
        true
    }

    /// Replace all layers by their composite.
    pub fn flatten(&mut self) -> bool {
        let Some(mut s) = flatten_doc(self) else { return false };
        s.unpremultiply();
        let Some(l) = Layer::from_surface(&s, "Background") else { return false };
        self.layers = vec![Arc::new(l)];
        self.active = 0;
        true
    }

    // ----- image operations (return a new document; `None` = failed, nothing changed) -----

    fn map_layers(&self, nw: i32, nh: i32, mut f: impl FnMut(&Layer) -> Option<Layer>) -> Option<Document> {
        if !size_ok(nw, nh) {
            return None;
        }
        let mut layers = Vec::new();
        layers.try_reserve_exact(self.layers.len()).ok()?;
        for l in &self.layers {
            let mut n = f(l)?;
            if n.w != nw || n.h != nh {
                return None;
            }
            n.id = l.id;
            n.name = l.name.clone();
            n.visible = l.visible;
            n.opacity = l.opacity;
            n.blend = l.blend;
            n.lock_alpha = l.lock_alpha;
            layers.push(Arc::new(n));
        }
        Some(Document { w: nw, h: nh, layers, active: self.active_index(), sel: None })
    }

    /// Resample every layer to nw x nh (interpolation runs on premultiplied pixels).
    pub fn resize(&self, nw: i32, nh: i32, filter: Filter) -> Option<Document> {
        self.map_layers(nw, nh, |l| {
            if l.tile_count() == 0 {
                return Layer::new(nw, nh, "");
            }
            let mut s = l.to_surface()?;
            let out = if filter == Filter::Nearest {
                xform::resample(&s, nw, nh, filter)?
            } else {
                s.premultiply();
                let mut o = xform::resample(&s, nw, nh, filter)?;
                o.unpremultiply();
                o
            };
            Layer::from_surface(&out, "")
        })
    }

    /// Change the canvas size, keeping the content at the given anchor (0..9, row * 3 + column).
    pub fn canvas_size(&self, nw: i32, nh: i32, anchor: u8) -> Option<Document> {
        let (ax, ay) = ((anchor % 3) as i32, (anchor.min(8) / 3) as i32);
        let dx = (nw - self.w) * ax / 2;
        let dy = (nh - self.h) * ay / 2;
        self.crop(Rect::new(-dx, -dy, nw - dx, nh - dy))
    }

    /// New canvas = region `r` of the old one (may extend past it: new area is transparent).
    pub fn crop(&self, r: Rect) -> Option<Document> {
        let (nw, nh) = (r.w(), r.h());
        self.map_layers(nw, nh, |l| {
            if l.tile_count() == 0 {
                return Layer::new(nw, nh, "");
            }
            let s = l.read_rect(r)?;
            Layer::from_surface(&s, "")
        })
    }

    /// Rotate the image by quarter turns clockwise.
    pub fn rotate(&self, turns: u32) -> Option<Document> {
        let (nw, nh) = if turns % 2 == 1 { (self.h, self.w) } else { (self.w, self.h) };
        self.map_layers(nw, nh, |l| {
            if l.tile_count() == 0 {
                return Layer::new(nw, nh, "");
            }
            let s = l.to_surface()?;
            Layer::from_surface(&xform::rotate_quarter(&s, turns)?, "")
        })
    }

    pub fn flip(&self, horizontal: bool) -> Option<Document> {
        self.map_layers(self.w, self.h, |l| {
            if l.tile_count() == 0 {
                return Layer::new(l.w, l.h, "");
            }
            let s = l.to_surface()?;
            Layer::from_surface(&xform::flip(&s, horizontal)?, "")
        })
    }

    /// Union of the visible content of all layers (for "trim transparent borders").
    pub fn content_bounds(&self) -> Rect {
        self.layers.iter().filter(|l| l.visible).fold(Rect::EMPTY, |a, l| a.union(l.bounds()))
    }

    /// What must be repainted when going from `a` to `b`.
    pub fn diff(a: &Document, b: &Document) -> Diff {
        let sel = match (&a.sel, &b.sel) {
            (None, None) => false,
            (Some(x), Some(y)) => !Arc::ptr_eq(x, y),
            _ => true,
        };
        let full = Diff { full: true, rect: Rect::new(0, 0, b.w, b.h), sel };
        if a.w != b.w || a.h != b.h || a.layers.len() != b.layers.len() {
            return full;
        }
        let mut rect = Rect::EMPTY;
        for (la, lb) in a.layers.iter().zip(b.layers.iter()) {
            if Arc::ptr_eq(la, lb) {
                continue;
            }
            if la.id != lb.id || la.visible != lb.visible || la.opacity != lb.opacity || la.blend != lb.blend || la.tiles.len() != lb.tiles.len() {
                return full;
            }
            for (i, (ta, tb)) in la.tiles.iter().zip(lb.tiles.iter()).enumerate() {
                let same = match (ta, tb) {
                    (None, None) => true,
                    (Some(x), Some(y)) => Arc::ptr_eq(x, y),
                    _ => false,
                };
                if !same {
                    let (tx, ty) = (i as i32 % la.tw.max(1), i as i32 / la.tw.max(1));
                    rect = rect.union(Rect::new(tx << 8, ty << 8, (tx + 1) << 8, (ty + 1) << 8));
                }
            }
        }
        Diff { full: false, rect: rect.intersect(Rect::new(0, 0, b.w, b.h)), sel }
    }

    /// Bytes this document keeps alive that `next` does not share (the price of one undo step).
    pub fn retained_vs(&self, next: &Document) -> usize {
        let mut bytes = 0usize;
        for l in &self.layers {
            match next.layers.iter().find(|n| n.id == l.id) {
                Some(n) if Arc::ptr_eq(l, n) => {}
                Some(n) if n.tiles.len() == l.tiles.len() => {
                    bytes += 64 + l.tiles.len() * 8;
                    for (a, b) in l.tiles.iter().zip(n.tiles.iter()) {
                        if let Some(a) = a {
                            if !b.as_ref().is_some_and(|b| Arc::ptr_eq(a, b)) {
                                bytes += TILE_BYTES;
                            }
                        }
                    }
                }
                _ => bytes += 64 + l.tiles.len() * 8 + l.tile_count() * TILE_BYTES,
            }
        }
        if let Some(m) = &self.sel {
            if !next.sel.as_ref().is_some_and(|n| Arc::ptr_eq(m, n)) {
                bytes += m.bytes();
            }
        }
        bytes
    }
}

fn op255(opacity: u8) -> u32 {
    (opacity.min(100) as u32 * 255 + 50) / 100
}

/// One pixel of "merge down": lower S pixel at opacity `ol`, upper S pixel at `ou` with `mode`.
fn merge_px(l: u32, ol: u32, u: u32, ou: u32, mode: Blend) -> u32 {
    if u >> 24 == 0 || ou == 0 {
        return if ol == 255 { l } else { crate::px::erase_s(l, 255 - ol) };
    }
    if (l >> 24 == 0 || ol == 0) && ou == 255 {
        return u;
    }
    unpremul(blend_pp(mode, mul_px(premul(l), ol), mul_px(premul(u), ou)))
}

// ---------- history ----------

pub struct State {
    pub name: String,
    pub doc: Document,
    pub id: u64,
    /// Bytes kept alive by this state that the next one does not share.
    cost: usize,
}

pub struct History {
    pub states: Vec<State>,
    pub cur: usize,
    next_id: u64,
    pub budget: usize,
    total: usize,
}

pub const DEFAULT_BUDGET: usize = 512 << 20;

impl History {
    pub fn new(doc: Document, name: &str) -> History {
        History { states: vec![State { name: name.to_string(), doc, id: 1, cost: 0 }], cur: 0, next_id: 2, budget: DEFAULT_BUDGET, total: 0 }
    }

    pub fn current(&self) -> &Document {
        // `states` is never empty and `cur` is always in range.
        &self.states[self.cur.min(self.states.len() - 1)].doc
    }

    pub fn cur_id(&self) -> u64 {
        self.states[self.cur.min(self.states.len() - 1)].id
    }

    pub fn can_undo(&self) -> bool {
        self.cur > 0
    }

    pub fn can_redo(&self) -> bool {
        self.cur + 1 < self.states.len()
    }

    /// Record a new state after the current one (dropping any redo states).
    pub fn push(&mut self, name: &str, doc: Document) {
        while self.states.len() > self.cur + 1 {
            if let Some(s) = self.states.pop() {
                self.total = self.total.saturating_sub(s.cost);
            }
        }
        if let Some(last) = self.states.last_mut() {
            self.total = self.total.saturating_sub(last.cost);
            last.cost = last.doc.retained_vs(&doc);
            self.total += last.cost;
        }
        self.states.push(State { name: name.to_string(), doc, id: self.next_id, cost: 0 });
        self.next_id += 1;
        self.cur = self.states.len() - 1;
        self.trim();
    }

    /// Drop the oldest states while over budget (the current state always stays).
    fn trim(&mut self) {
        let mut drop = 0;
        let mut total = self.total;
        while total > self.budget && drop < self.cur {
            total = total.saturating_sub(self.states[drop].cost);
            drop += 1;
        }
        if drop > 0 {
            self.states.drain(..drop);
            self.cur -= drop;
            self.total = total;
        }
    }

    pub fn undo(&mut self) -> Option<&Document> {
        if self.cur == 0 {
            return None;
        }
        self.cur -= 1;
        Some(self.current())
    }

    pub fn redo(&mut self) -> Option<&Document> {
        if self.cur + 1 >= self.states.len() {
            return None;
        }
        self.cur += 1;
        Some(self.current())
    }

    pub fn jump(&mut self, i: usize) -> Option<&Document> {
        if i >= self.states.len() || i == self.cur {
            return None;
        }
        self.cur = i;
        Some(self.current())
    }

    /// Estimated bytes held only by history.
    pub fn mem(&self) -> usize {
        self.total
    }
}
