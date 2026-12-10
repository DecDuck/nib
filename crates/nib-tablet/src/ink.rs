//! Stroke model and rasteriser. Strokes are kept as points so they can be
//! redrawn over any UI repaint, recoloured when they dry, and erased.

use crate::geom::DirtyRect;
use crate::pixel::Bgrx;

const BLACK: Bgrx = Bgrx::new(0, 0, 0);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pt {
    pub x: f32,
    pub y: f32,
    /// Radius in panel pixels.
    pub r: f32,
}

#[derive(Debug, Clone)]
struct Stroke {
    pts: Vec<Pt>,
    color: Bgrx,
    wet: bool,
    bbox: DirtyRect,
}

/// How strokes look before they dry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WetStyle {
    /// Their final colour. The fast waveform shows it muted until it dries.
    #[default]
    Color,
    /// Black until dry.
    Black,
}

#[derive(Debug, Default)]
pub struct Ink {
    strokes: Vec<Stroke>,
    pub wet_style: WetStyle,
}

fn bounds(p: Pt) -> DirtyRect {
    let r = p.r + 1.0;
    DirtyRect::from_bounds(p.x - r, p.y - r, p.x + r, p.y + r)
}

impl Ink {
    pub fn new(wet_style: WetStyle) -> Self {
        Self { strokes: Vec::new(), wet_style }
    }

    /// Start a stroke that dries to `color`. Returns the area to repaint.
    pub fn begin(&mut self, p: Pt, color: Bgrx) -> DirtyRect {
        let bbox = bounds(p);
        self.strokes.push(Stroke { pts: vec![p], color, wet: true, bbox });
        bbox
    }

    /// Add a point to the current stroke. Returns the new segment's area.
    pub fn extend(&mut self, p: Pt) -> DirtyRect {
        let Some(s) = self.strokes.last_mut() else { return DirtyRect::default() };
        let seg = bounds(p).union(s.pts.last().map_or(DirtyRect::default(), |&q| bounds(q)));
        s.pts.push(p);
        s.bbox = s.bbox.union(seg);
        seg
    }

    /// Dry every wet stroke. Returns the area that changed colour.
    ///
    /// Strokes that already look final while wet (grey/black ink drawn in its
    /// own colour) are not included: the fast waveform shows them correctly,
    /// and a quality refresh would only flash.
    pub fn dry(&mut self) -> DirtyRect {
        let style = self.wet_style;
        let mut area = DirtyRect::default();
        for s in self.strokes.iter_mut().filter(|s| s.wet) {
            s.wet = false;
            let looks_final = style == WetStyle::Color && !s.color.is_chromatic();
            if !looks_final {
                area = area.union(s.bbox);
            }
        }
        area
    }

    /// Remove strokes touching the disc at `(x, y)`. Returns the area to repaint.
    pub fn erase_at(&mut self, x: f32, y: f32, radius: f32) -> DirtyRect {
        let mut area = DirtyRect::default();
        self.strokes.retain(|s| {
            let hit = s.pts.iter().any(|p| {
                let reach = radius + p.r;
                (p.x - x).powi(2) + (p.y - y).powi(2) <= reach * reach
            });
            if hit {
                area = area.union(s.bbox);
            }
            !hit
        });
        area
    }

    /// Remove everything. Returns the area to repaint.
    pub fn clear(&mut self) -> DirtyRect {
        let area = self.strokes.iter().fold(DirtyRect::default(), |a, s| a.union(s.bbox));
        self.strokes.clear();
        area
    }

    /// Draw every stroke that overlaps `clip`, clipped to it.
    pub fn paint(&self, px: &mut [Bgrx], stride: usize, clip: DirtyRect) {
        for s in self.strokes.iter().filter(|s| !s.bbox.intersect(clip).is_empty()) {
            let color = match (s.wet, self.wet_style) {
                (true, WetStyle::Black) => BLACK,
                _ => s.color,
            };
            stamp(px, stride, clip, s.pts[0], color);
            for pair in s.pts.windows(2) {
                segment(px, stride, clip, pair[0], pair[1], color);
            }
        }
    }
}

/// Stamp discs along `a → b`, close enough together to leave no gaps.
fn segment(px: &mut [Bgrx], stride: usize, clip: DirtyRect, a: Pt, b: Pt, color: Bgrx) {
    let len = ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt();
    let step = (a.r.min(b.r) * 0.5).max(0.5);
    let n = (len / step).ceil().max(1.0) as u32;
    for i in 1..=n {
        let t = i as f32 / n as f32;
        let p = Pt { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t, r: a.r + (b.r - a.r) * t };
        stamp(px, stride, clip, p, color);
    }
}

/// Fill an opaque disc, clipped to `clip`.
fn stamp(px: &mut [Bgrx], stride: usize, clip: DirtyRect, p: Pt, color: Bgrx) {
    let area = bounds(p).intersect(clip);
    for y in area.y..area.bottom() {
        let dy = y as f32 + 0.5 - p.y;
        let half = p.r * p.r - dy * dy;
        if half < 0.0 {
            continue;
        }
        let half = half.sqrt();
        let x0 = ((p.x - half).round().max(area.x as f32)) as u32;
        let x1 = ((p.x + half).round().min(area.right() as f32)) as u32;
        let row = y as usize * stride;
        if let Some(span) = px.get_mut(row + x0 as usize..row + x1.max(x0) as usize) {
            span.fill(color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 64;
    const ALL: DirtyRect = DirtyRect::new(0, 0, 64, 64);

    fn pt(x: f32, y: f32) -> Pt {
        Pt { x, y, r: 3.0 }
    }

    #[test]
    fn wet_ink_is_coloured_by_default() {
        let red = Bgrx::new(255, 0, 0);
        let mut ink = Ink::default();
        ink.begin(pt(10.0, 10.0), red);
        ink.extend(pt(40.0, 10.0));
        let mut px = vec![Bgrx::WHITE; W * W];
        ink.paint(&mut px, W, ALL);
        assert_eq!(px[10 * W + 25], red, "segment midpoint is inked");
        assert!(!ink.dry().is_empty());
        assert!(ink.dry().is_empty(), "drying twice changes nothing");
    }

    #[test]
    fn black_ink_dries_without_refresh() {
        let mut ink = Ink::default();
        ink.begin(pt(10.0, 10.0), BLACK);
        ink.extend(pt(40.0, 10.0));
        assert!(ink.dry().is_empty(), "black ink already looks final");
        ink.begin(pt(10.0, 40.0), Bgrx::new(0, 0, 255));
        assert!(ink.dry().contains(10.0, 40.0), "colour ink still refreshes");
    }

    #[test]
    fn black_wet_style_until_dry() {
        let red = Bgrx::new(255, 0, 0);
        let mut ink = Ink::new(WetStyle::Black);
        ink.begin(pt(10.0, 10.0), red);
        let mut px = vec![Bgrx::WHITE; W * W];
        ink.paint(&mut px, W, ALL);
        assert_eq!(px[10 * W + 10], BLACK);
        ink.dry();
        ink.paint(&mut px, W, ALL);
        assert_eq!(px[10 * W + 10], red);
    }

    #[test]
    fn paint_respects_clip() {
        let mut ink = Ink::default();
        ink.begin(pt(10.0, 10.0), BLACK);
        ink.extend(pt(50.0, 10.0));
        let mut px = vec![Bgrx::WHITE; W * W];
        ink.paint(&mut px, W, DirtyRect::new(0, 0, 30, 64));
        assert_eq!(px[10 * W + 20], BLACK);
        assert_eq!(px[10 * W + 40], Bgrx::WHITE);
    }

    #[test]
    fn erase_removes_touched_stroke_only() {
        let mut ink = Ink::default();
        ink.begin(pt(10.0, 10.0), BLACK);
        ink.begin(pt(50.0, 50.0), BLACK);
        let area = ink.erase_at(11.0, 11.0, 4.0);
        assert!(area.contains(10.0, 10.0));
        let mut px = vec![Bgrx::WHITE; W * W];
        ink.paint(&mut px, W, ALL);
        assert_eq!(px[10 * W + 10], Bgrx::WHITE);
        assert_eq!(px[50 * W + 50], BLACK);
    }
}
