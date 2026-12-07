//! Integer rectangles (half-open) and float points. No Win32 types.

pub type Pt = (f32, f32);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Rect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

/// Coordinates are clamped to this range everywhere input enters the core, so i32 math cannot overflow.
pub const COORD_MAX: f32 = 1.0e6;

pub fn clamp_pt(p: Pt) -> Pt {
    let c = |v: f32| if v.is_finite() { v.clamp(-COORD_MAX, COORD_MAX) } else { 0.0 };
    (c(p.0), c(p.1))
}

impl Rect {
    pub const EMPTY: Rect = Rect { x0: 0, y0: 0, x1: 0, y1: 0 };

    pub const fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Rect {
        Rect { x0, y0, x1, y1 }
    }

    pub fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    pub fn w(&self) -> i32 {
        self.x1.saturating_sub(self.x0).max(0)
    }

    pub fn h(&self) -> i32 {
        self.y1.saturating_sub(self.y0).max(0)
    }

    pub fn union(self, o: Rect) -> Rect {
        if self.is_empty() {
            return if o.is_empty() { Rect::EMPTY } else { o };
        }
        if o.is_empty() {
            return self;
        }
        Rect::new(self.x0.min(o.x0), self.y0.min(o.y0), self.x1.max(o.x1), self.y1.max(o.y1))
    }

    pub fn intersect(self, o: Rect) -> Rect {
        let r = Rect::new(self.x0.max(o.x0), self.y0.max(o.y0), self.x1.min(o.x1), self.y1.min(o.y1));
        if r.is_empty() {
            Rect::EMPTY
        } else {
            r
        }
    }

    pub fn inflate(self, d: i32) -> Rect {
        if self.is_empty() {
            return Rect::EMPTY;
        }
        Rect::new(self.x0.saturating_sub(d), self.y0.saturating_sub(d), self.x1.saturating_add(d), self.y1.saturating_add(d))
    }

    pub fn translate(self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.x0.saturating_add(dx), self.y0.saturating_add(dy), self.x1.saturating_add(dx), self.y1.saturating_add(dy))
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }

    /// Smallest integer rect covering the float box, grown by `pad`.
    pub fn from_f(x0: f32, y0: f32, x1: f32, y1: f32, pad: f32) -> Rect {
        let (a, b) = clamp_pt((x0.min(x1) - pad, y0.min(y1) - pad));
        let (c, d) = clamp_pt((x0.max(x1) + pad, y0.max(y1) + pad));
        Rect::new(a.floor() as i32, b.floor() as i32, c.ceil() as i32, d.ceil() as i32)
    }

    pub fn of_pts(pts: &[Pt], pad: f32) -> Rect {
        let mut it = pts.iter();
        let Some(&(mut x0, mut y0)) = it.next() else { return Rect::EMPTY };
        let (mut x1, mut y1) = (x0, y0);
        for &(x, y) in it {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
        Rect::from_f(x0, y0, x1, y1, pad)
    }
}
