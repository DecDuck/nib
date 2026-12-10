//! A selection of strokes and its transform (move, rotate, scale), plus the
//! frame and handles drawn around it.
//!
//! The selected strokes' original points are kept, and every change of the
//! transform recomputes them from those, so dragging back and forth never
//! drifts. Geometry is in panel pixels.
//!
//! The frame is a dashed rectangle around the selection (rotated with it).
//! A round handle above its top edge rotates; a square one on the bottom-right
//! corner scales about the centre; dragging anywhere inside moves.

use std::ops::Range;

use crate::geom::DirtyRect;
use crate::ink::{self, Pt, point_in_polygon};
use crate::pixel::Bgrx;

const INK: Bgrx = Bgrx::new(0, 0, 0);
const PAPER: Bgrx = Bgrx::WHITE;
/// Space between the ink and the frame.
const PAD: f32 = 16.0;
/// Rotate handle: distance above the frame, and radius.
const ROTATE_OFFSET: f32 = 56.0;
const HANDLE: f32 = 14.0;
/// How close (panel px) a pen must land to grab a handle.
const GRAB: f32 = 40.0;
const DASH: f32 = 14.0;
const GAP: f32 = 10.0;
/// Scale limits, so a selection can't vanish or explode.
const MIN_SCALE: f32 = 0.05;
const MAX_SCALE: f32 = 40.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub dx: f32,
    pub dy: f32,
    /// Radians, clockwise on screen.
    pub angle: f32,
    pub scale: f32,
}

impl Default for Transform {
    fn default() -> Self {
        Transform { dx: 0.0, dy: 0.0, angle: 0.0, scale: 1.0 }
    }
}

/// What a pen-down on the selection grabbed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grab {
    Move,
    Rotate,
    Scale,
}

#[derive(Debug, Clone)]
pub struct Selection {
    /// Indices of the selected strokes in the ink.
    pub range: Range<usize>,
    orig: Vec<Vec<Pt>>,
    /// Untransformed frame: (left, top, right, bottom).
    frame: (f32, f32, f32, f32),
    pub t: Transform,
}

impl Selection {
    /// Select `range`, whose points are `orig` (as now in the ink).
    pub fn new(range: Range<usize>, orig: Vec<Vec<Pt>>) -> Self {
        let mut f = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in orig.iter().flatten() {
            f = (f.0.min(p.x - p.r), f.1.min(p.y - p.r), f.2.max(p.x + p.r), f.3.max(p.y + p.r));
        }
        let frame = (f.0 - PAD, f.1 - PAD, f.2 + PAD, f.3 + PAD);
        Selection { range, orig, frame, t: Transform::default() }
    }

    fn centre(&self) -> (f32, f32) {
        ((self.frame.0 + self.frame.2) / 2.0, (self.frame.1 + self.frame.3) / 2.0)
    }

    /// Where the transform puts the untransformed point `p`.
    fn apply(&self, t: &Transform, p: (f32, f32)) -> (f32, f32) {
        let c = self.centre();
        let (sin, cos) = t.angle.sin_cos();
        let (x, y) = ((p.0 - c.0) * t.scale, (p.1 - c.1) * t.scale);
        (c.0 + x * cos - y * sin + t.dx, c.1 + x * sin + y * cos + t.dy)
    }

    /// The frame's corners, transformed: top-left, top-right, bottom-right,
    /// bottom-left.
    fn corners(&self) -> [(f32, f32); 4] {
        let (l, t, r, b) = self.frame;
        [(l, t), (r, t), (r, b), (l, b)].map(|p| self.apply(&self.t, p))
    }

    /// Top-edge midpoint and the rotate handle above it.
    fn rotate_handle(&self) -> ((f32, f32), (f32, f32)) {
        let [a, b, ..] = self.corners();
        let mid = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
        let (sin, cos) = self.t.angle.sin_cos();
        // "Up" in the selection's own frame.
        let up = (sin, -cos);
        (mid, (mid.0 + up.0 * ROTATE_OFFSET, mid.1 + up.1 * ROTATE_OFFSET))
    }

    fn scale_handle(&self) -> (f32, f32) {
        self.corners()[2]
    }

    /// What a pen at `p` would grab, if anything. Handles are generous
    /// outside the frame; inside it, only a pen on the scale handle itself
    /// scales, so a small selection can still be moved.
    pub fn grab(&self, p: (f32, f32)) -> Option<Grab> {
        let dist = |q: (f32, f32)| (q.0 - p.0).hypot(q.1 - p.1);
        let inside = point_in_polygon(p, &self.corners());
        let scale = dist(self.scale_handle());
        if dist(self.rotate_handle().1) < GRAB {
            Some(Grab::Rotate)
        } else if scale < if inside { HANDLE + 8.0 } else { GRAB } {
            Some(Grab::Scale)
        } else if inside {
            Some(Grab::Move)
        } else {
            None
        }
    }

    /// The transform after dragging `grab` from `from` to `to`, starting
    /// from `t0`.
    pub fn dragged(&self, grab: Grab, t0: Transform, from: (f32, f32), to: (f32, f32)) -> Transform {
        let c = self.centre();
        let c = (c.0 + t0.dx, c.1 + t0.dy);
        match grab {
            Grab::Move => Transform { dx: t0.dx + to.0 - from.0, dy: t0.dy + to.1 - from.1, ..t0 },
            Grab::Scale => {
                let d0 = (from.0 - c.0).hypot(from.1 - c.1).max(1.0);
                let d1 = (to.0 - c.0).hypot(to.1 - c.1);
                Transform { scale: (t0.scale * d1 / d0).clamp(MIN_SCALE, MAX_SCALE), ..t0 }
            }
            Grab::Rotate => {
                let a0 = (from.1 - c.1).atan2(from.0 - c.0);
                let a1 = (to.1 - c.1).atan2(to.0 - c.0);
                Transform { angle: t0.angle + a1 - a0, ..t0 }
            }
        }
    }

    /// The selected strokes' points under the current transform.
    pub fn points(&self) -> Vec<Vec<Pt>> {
        let t = self.t;
        self.orig
            .iter()
            .map(|s| {
                s.iter()
                    .map(|p| {
                        let (x, y) = self.apply(&t, (p.x, p.y));
                        Pt { x, y, r: (p.r * t.scale).max(0.4) }
                    })
                    .collect()
            })
            .collect()
    }

    /// Everything the frame and handles cover.
    pub fn overlay_area(&self) -> DirtyRect {
        let (_, handle) = self.rotate_handle();
        let m = HANDLE + 4.0;
        self.corners()
            .iter()
            .chain([handle].iter())
            .fold(DirtyRect::default(), |a, &(x, y)| a.union(DirtyRect::from_bounds(x - m, y - m, x + m, y + m)))
    }

    /// Draw the frame and handles, clipped to `clip`.
    pub fn paint(&self, px: &mut [Bgrx], stride: usize, clip: DirtyRect) {
        let c = self.corners();
        for i in 0..4 {
            dashed(px, stride, clip, c[i], c[(i + 1) % 4]);
        }
        let (mid, handle) = self.rotate_handle();
        let line = |p: (f32, f32)| Pt { x: p.0, y: p.1, r: 1.5 };
        ink::segment(px, stride, clip, line(mid), line(handle), INK);
        // Rotate: a ring. Scale: a filled square.
        ink::stamp(px, stride, clip, Pt { x: handle.0, y: handle.1, r: HANDLE }, INK);
        ink::stamp(px, stride, clip, Pt { x: handle.0, y: handle.1, r: HANDLE - 4.0 }, PAPER);
        let s = self.scale_handle();
        let sq = DirtyRect::from_bounds(s.0 - HANDLE, s.1 - HANDLE, s.0 + HANDLE, s.1 + HANDLE).intersect(clip);
        for y in sq.y..sq.bottom() {
            let row = y as usize * stride;
            if let Some(span) = px.get_mut(row + sq.x as usize..row + sq.right() as usize) {
                span.fill(INK);
            }
        }
    }
}

/// A dashed 3 px line from `a` to `b`.
fn dashed(px: &mut [Bgrx], stride: usize, clip: DirtyRect, a: (f32, f32), b: (f32, f32)) {
    let len = (b.0 - a.0).hypot(b.1 - a.1);
    if len < 1.0 {
        return;
    }
    let dir = ((b.0 - a.0) / len, (b.1 - a.1) / len);
    let at = |d: f32| Pt { x: a.0 + dir.0 * d, y: a.1 + dir.1 * d, r: 1.5 };
    let mut d = 0.0;
    while d < len {
        ink::segment(px, stride, clip, at(d), at((d + DASH).min(len)), INK);
        d += DASH + GAP;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square() -> Selection {
        // One stroke from (100, 100) to (200, 200), radius 0 for easy maths.
        let pts = vec![Pt { x: 100.0, y: 100.0, r: 0.0 }, Pt { x: 200.0, y: 200.0, r: 0.0 }];
        Selection::new(0..1, vec![pts])
    }

    #[test]
    fn grabs_handles_and_body() {
        let s = square();
        assert_eq!(s.grab((150.0, 150.0)), Some(Grab::Move));
        assert_eq!(s.grab((150.0, 100.0 - PAD - ROTATE_OFFSET)), Some(Grab::Rotate));
        assert_eq!(s.grab((200.0 + PAD, 200.0 + PAD)), Some(Grab::Scale));
        assert_eq!(s.grab((500.0, 500.0)), None);
        assert_eq!(s.grab((200.0 - 10.0, 200.0 - 10.0)), Some(Grab::Move), "inside, near the handle, moves");
        assert_eq!(s.grab((200.0 + PAD + 30.0, 200.0 + PAD)), Some(Grab::Scale), "outside, the handle is generous");
    }

    #[test]
    fn move_rotate_scale() {
        let mut s = square();
        s.t = s.dragged(Grab::Move, s.t, (150.0, 150.0), (160.0, 130.0));
        let p = s.points()[0][0];
        assert_eq!((p.x, p.y), (110.0, 80.0));

        let mut s = square();
        // Scale handle dragged twice as far from the centre (150, 150).
        s.t = s.dragged(Grab::Scale, s.t, (216.0, 216.0), (282.0, 282.0));
        let p = s.points()[0][1];
        assert!((p.x - 250.0).abs() < 0.01 && (p.y - 250.0).abs() < 0.01, "{p:?}");

        let mut s = square();
        // A quarter turn clockwise: from straight above the centre to its right.
        s.t = s.dragged(Grab::Rotate, s.t, (150.0, 0.0), (300.0, 150.0));
        let p = s.points()[0][0];
        assert!((p.x - 200.0).abs() < 0.01 && (p.y - 100.0).abs() < 0.01, "top-left goes to top-right: {p:?}");
        assert_eq!(s.grab((150.0 + PAD + 50.0 + ROTATE_OFFSET, 150.0)), Some(Grab::Rotate), "handle turned with it");
    }
}
