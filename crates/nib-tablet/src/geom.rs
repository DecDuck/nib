//! Integer rectangles in panel pixels.

/// A rectangle in panel pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirtyRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl DirtyRect {
    pub const fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }

    /// Rectangle covering `[x0, x1) x [y0, y1)` after clamping to non-negative.
    pub fn from_bounds(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        let (x0, y0) = (x0.max(0.0).floor() as u32, y0.max(0.0).floor() as u32);
        let (x1, y1) = (x1.max(0.0).ceil() as u32, y1.max(0.0).ceil() as u32);
        Self::new(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
    }

    pub const fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    pub fn right(&self) -> u32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> u32 {
        self.y + self.h
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x as f32 && y >= self.y as f32 && x < self.right() as f32 && y < self.bottom() as f32
    }

    /// Overlap of both rectangles; empty if they do not touch.
    pub fn intersect(self, o: DirtyRect) -> DirtyRect {
        let (x0, y0) = (self.x.max(o.x), self.y.max(o.y));
        let (x1, y1) = (self.right().min(o.right()), self.bottom().min(o.bottom()));
        if x1 <= x0 || y1 <= y0 {
            return DirtyRect::default();
        }
        DirtyRect::new(x0, y0, x1 - x0, y1 - y0)
    }

    /// Smallest rectangle covering both. Empty sides are ignored.
    pub fn union(self, o: DirtyRect) -> DirtyRect {
        if self.is_empty() {
            return o;
        }
        if o.is_empty() {
            return self;
        }
        let (x0, y0) = (self.x.min(o.x), self.y.min(o.y));
        let (x1, y1) = (self.right().max(o.right()), self.bottom().max(o.bottom()));
        DirtyRect::new(x0, y0, x1 - x0, y1 - y0)
    }

    /// `self` minus `hole`, as up to four non-overlapping pieces (above,
    /// below, left, right of the hole). Empty pieces are left empty.
    pub fn subtract(self, hole: DirtyRect) -> [DirtyRect; 4] {
        let cut = self.intersect(hole);
        if cut.is_empty() {
            return [self, DirtyRect::default(), DirtyRect::default(), DirtyRect::default()];
        }
        [
            DirtyRect::new(self.x, self.y, self.w, cut.y - self.y),
            DirtyRect::new(self.x, cut.bottom(), self.w, self.bottom() - cut.bottom()),
            DirtyRect::new(self.x, cut.y, cut.x - self.x, cut.h),
            DirtyRect::new(cut.right(), cut.y, self.right() - cut.right(), cut.h),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::DirtyRect;

    #[test]
    fn subtract_leaves_a_frame() {
        let a = DirtyRect::new(0, 0, 100, 100);
        let pieces = a.subtract(DirtyRect::new(80, 0, 40, 30));
        let area: u32 = pieces.iter().map(|p| p.w * p.h).sum();
        assert_eq!(area, 100 * 100 - 20 * 30);
        assert!(pieces.iter().all(|p| p.intersect(DirtyRect::new(80, 0, 20, 30)).is_empty()));
        assert_eq!(a.subtract(DirtyRect::new(200, 200, 5, 5))[0], a);
    }

    #[test]
    fn intersect_and_union() {
        let a = DirtyRect::new(0, 0, 10, 10);
        let b = DirtyRect::new(5, 5, 10, 10);
        assert_eq!(a.intersect(b), DirtyRect::new(5, 5, 5, 5));
        assert_eq!(a.union(b), DirtyRect::new(0, 0, 15, 15));
        assert!(a.intersect(DirtyRect::new(20, 20, 1, 1)).is_empty());
        assert_eq!(DirtyRect::default().union(b), b);
    }

    #[test]
    fn from_bounds_clamps_negative() {
        assert_eq!(DirtyRect::from_bounds(-3.0, 2.5, 4.2, 6.0), DirtyRect::new(0, 2, 5, 4));
    }
}
