//! Stroke model and rasteriser. Strokes are kept as points so they can be
//! redrawn over any UI repaint, recoloured when they dry, erased, selected
//! and transformed.
//!
//! Strokes live on layers (0 = bottom). Hidden layers are not painted. The
//! eraser and the selection only touch the current layer, and only while it
//! is visible.
//!
//! Dry strokes are anti-aliased: each is rasterised into a coverage mask
//! (a disc per step along it, the most any disc covers a pixel) and blended
//! once, so the edges are smooth and overlapping discs don't darken them.
//! Wet strokes are hard-edged: the fast waveform that shows them is 1-bit,
//! and only their newest segment is drawn as the pen moves.

use std::cell::RefCell;

use crate::geom::DirtyRect;
use crate::pixel::Bgrx;

const BLACK: Bgrx = Bgrx::new(0, 0, 0);
/// How strongly a highlighter tints what is under it (0 = not at all).
const HIGHLIGHT_ALPHA: f32 = 0.5;
/// Most layers a notebook can have.
pub const MAX_LAYERS: usize = 8;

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
    layer: u8,
    highlight: bool,
    /// Fading in (written by the app): the dither stage, 1 to
    /// [`FADE_STAGES`]; 0 = shown whole.
    fade: u8,
    /// Written by the app (the Ask brush's replies): [`HALO`] around it is
    /// cleared of dark ink and print, so it reads over anything.
    halo: bool,
}

/// How far past a haloed stroke's edge dark pixels are whitened.
pub const HALO: f32 = 3.0;
/// Pixels darker than this (luma, 0-255) are cleared by a halo; lighter ones
/// (ruled lines, highlighter tints, paper) are left.
const HALO_DARK: u32 = 160;

/// Stages a stroke fades in through, as a share of its pixels (of 16, on an
/// ordered 4x4 dither): it stays 1-bit, so the fast waveform can show it.
const FADE_LEVELS: [u8; 3] = [3, 7, 11];
pub const FADE_STAGES: u8 = FADE_LEVELS.len() as u8;

/// A stroke as stored on disk, in canvas-relative coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct StrokeData {
    pub color: Bgrx,
    pub pts: Vec<Pt>,
    /// Layer index, 0 = bottom.
    pub layer: u8,
    /// A highlighter stroke: a translucent tint over what is under it, not
    /// solid ink.
    pub highlight: bool,
    /// With a white halo (an Ask reply).
    pub halo: bool,
}

impl StrokeData {
    /// The layer byte as stored: the layer index, with bit 7 set for a
    /// highlighter stroke and bit 6 for one with a halo (older files set
    /// neither).
    pub fn layer_byte(&self) -> u8 {
        self.layer | if self.highlight { 0x80 } else { 0 } | if self.halo { 0x40 } else { 0 }
    }

    /// Split a stored layer byte into (layer, highlight, halo).
    pub fn from_layer_byte(b: u8) -> (u8, bool, bool) {
        (b & 0x3f, b & 0x80 != 0, b & 0x40 != 0)
    }
}

/// One layer's settings (its strokes carry its index).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layer {
    pub visible: bool,
    /// The Ask layer: the Ask brush's questions and the replies (one per
    /// notebook, shown with the Ask icon instead of a number).
    pub ask: bool,
}

impl Default for Layer {
    fn default() -> Self {
        Layer { visible: true, ask: false }
    }
}

impl Layer {
    /// From a file's flags byte: bit 0 visible, bit 1 the Ask layer.
    pub fn from_flags(flags: u8) -> Self {
        Layer { visible: flags & 1 != 0, ask: flags & 2 != 0 }
    }

    pub fn flags(&self) -> u8 {
        u8::from(self.visible) | u8::from(self.ask) << 1
    }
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

#[derive(Debug)]
pub struct Ink {
    strokes: Vec<Stroke>,
    layers: Vec<Layer>,
    current: usize,
    pub wet_style: WetStyle,
}

impl Default for Ink {
    fn default() -> Self {
        Self::new(WetStyle::default())
    }
}

fn bounds(p: Pt) -> DirtyRect {
    let r = p.r + 1.0;
    DirtyRect::from_bounds(p.x - r, p.y - r, p.x + r, p.y + r)
}

fn bbox_of(pts: &[Pt]) -> DirtyRect {
    pts.iter().fold(DirtyRect::default(), |a, &p| a.union(bounds(p)))
}

/// A stroke's area: its halo's too, if it has one.
fn stroke_bbox(pts: &[Pt], halo: bool) -> DirtyRect {
    if !halo {
        return bbox_of(pts);
    }
    pts.iter().fold(DirtyRect::default(), |a, &p| a.union(bounds(Pt { r: p.r + HALO, ..p })))
}

impl Ink {
    pub fn new(wet_style: WetStyle) -> Self {
        Self { strokes: Vec::new(), layers: vec![Layer::default()], current: 0, wet_style }
    }

    /// Start a stroke on the current layer that dries to `color`. Returns
    /// the area to repaint.
    #[cfg(test)]
    pub fn begin(&mut self, p: Pt, color: Bgrx) -> DirtyRect {
        self.begin_stroke(p, color, false)
    }

    /// [`begin`](Self::begin), for a highlighter stroke if `highlight`.
    pub fn begin_stroke(&mut self, p: Pt, color: Bgrx, highlight: bool) -> DirtyRect {
        let bbox = bounds(p);
        self.strokes.push(Stroke { pts: vec![p], color, wet: true, bbox, layer: self.current as u8, highlight, fade: 0, halo: false });
        bbox
    }

    /// A whole stroke at once on the current layer, wet (drawn by the app,
    /// not the pen: the Ask brush's reply). Returns its area.
    /// `written` (by the app, not the pen): it fades in, and has a halo.
    pub fn push_stroke(&mut self, pts: Vec<Pt>, color: Bgrx, written: bool) -> DirtyRect {
        let bbox = stroke_bbox(&pts, written);
        if !pts.is_empty() {
            let (fade, halo) = (u8::from(written), written);
            self.strokes.push(Stroke { pts, color, wet: true, bbox, layer: self.current as u8, highlight: false, fade, halo });
        }
        bbox
    }

    /// Move every fading stroke on a stage. Returns the area to repaint and
    /// whether any is still fading.
    pub fn advance_fade(&mut self) -> (DirtyRect, bool) {
        let mut area = DirtyRect::default();
        let mut more = false;
        for s in self.strokes.iter_mut().filter(|s| s.fade > 0) {
            s.fade = if s.fade >= FADE_STAGES { 0 } else { s.fade + 1 };
            more |= s.fade > 0;
            area = area.union(s.bbox);
        }
        (area, more)
    }

    /// The area of the newest stroke.
    pub fn last_area(&self) -> Option<DirtyRect> {
        self.strokes.last().map(|s| s.bbox)
    }

    /// Add a point to the current stroke. Returns the new segment's area.
    pub fn extend(&mut self, p: Pt) -> DirtyRect {
        let Some(s) = self.strokes.last_mut() else { return DirtyRect::default() };
        let seg = bounds(p).union(s.pts.last().map_or(DirtyRect::default(), |&q| bounds(q)));
        s.pts.push(p);
        s.bbox = s.bbox.union(seg);
        seg
    }

    /// Dry every wet stroke. Returns the area to repaint: dry ink is
    /// anti-aliased (and highlighters tinted), wet ink is not.
    pub fn dry(&mut self) -> DirtyRect {
        let mut area = DirtyRect::default();
        for s in self.strokes.iter_mut().filter(|s| s.wet) {
            s.wet = false;
            s.fade = 0;
            area = area.union(s.bbox);
        }
        area
    }

    /// Draw the newest segment of the stroke being drawn (wet), clipped to
    /// `clip`: what [`extend`](Self::extend) added, without repainting
    /// anything else.
    pub fn paint_tail(&self, px: &mut [Bgrx], stride: usize, clip: DirtyRect) {
        let Some(s) = self.strokes.last().filter(|s| s.wet) else { return };
        let tail = &s.pts[s.pts.len().saturating_sub(2)..];
        if s.highlight {
            // The wet stipple is on a fixed grid: drawing it again is harmless.
            highlight(px, stride, clip.intersect(bbox_of(tail)), tail, s.color, true);
        } else {
            polyline(px, stride, clip, tail, self.wet_color(s));
        }
    }

    /// Whether visible ink on a layer above the current one overlaps `area`
    /// (new ink drawn straight onto the panel would cover it).
    pub fn ink_above(&self, area: DirtyRect) -> bool {
        self.strokes.iter().any(|s| s.layer as usize > self.current && self.visible(s.layer) && !s.bbox.intersect(area).is_empty())
    }

    fn wet_color(&self, s: &Stroke) -> Bgrx {
        match self.wet_style {
            WetStyle::Black => BLACK,
            WetStyle::Color => s.color,
        }
    }

    // ---- layers ----

    pub fn layers(&self) -> &[Layer] {
        &self.layers
    }

    pub fn current_layer(&self) -> usize {
        self.current
    }

    fn visible(&self, layer: u8) -> bool {
        self.layers.get(layer as usize).is_none_or(|l| l.visible)
    }

    /// The eraser and selection may change this stroke.
    fn editable(&self, s: &Stroke) -> bool {
        s.layer as usize == self.current && self.visible(s.layer)
    }

    /// Replace the layer table (loading a notebook). Strokes on layers past
    /// its end get layers of their own.
    pub fn set_layers(&mut self, layers: &[Layer], current: usize) {
        self.layers = if layers.is_empty() { vec![Layer::default()] } else { layers.to_vec() };
        let used = self.strokes.iter().map(|s| s.layer as usize + 1).max().unwrap_or(1).min(MAX_LAYERS);
        while self.layers.len() < used {
            self.layers.push(Layer::default());
        }
        self.layers.truncate(MAX_LAYERS);
        self.current = current.min(self.layers.len() - 1);
    }

    pub fn set_current_layer(&mut self, i: usize) -> bool {
        let ok = i < self.layers.len() && i != self.current;
        if ok {
            self.current = i;
        }
        ok
    }

    /// Show or hide layer `i`. Returns the area to repaint.
    pub fn set_layer_visible(&mut self, i: usize, visible: bool) -> DirtyRect {
        match self.layers.get_mut(i) {
            Some(l) if l.visible != visible => l.visible = visible,
            _ => return DirtyRect::default(),
        }
        self.layer_area(i)
    }

    /// Show or hide every layer. Returns the area to repaint.
    pub fn set_all_visible(&mut self, visible: bool) -> DirtyRect {
        (0..self.layers.len()).fold(DirtyRect::default(), |a, i| a.union(self.set_layer_visible(i, visible)))
    }

    /// Make the Ask layer current, adding it on top if there is none (and
    /// room). Returns whether the current layer is now the Ask layer.
    pub fn pick_ask_layer(&mut self) -> bool {
        let at = match self.layers.iter().position(|l| l.ask) {
            Some(at) => at,
            None if self.layers.len() < MAX_LAYERS => {
                self.layers.push(Layer { visible: true, ask: true });
                self.layers.len() - 1
            }
            None => return false,
        };
        self.current = at;
        true
    }

    /// A new empty layer above the current one, which becomes current.
    pub fn add_layer(&mut self) -> bool {
        if self.layers.len() >= MAX_LAYERS {
            return false;
        }
        let at = self.current + 1;
        for s in self.strokes.iter_mut().filter(|s| s.layer as usize >= at) {
            s.layer += 1;
        }
        self.layers.insert(at, Layer::default());
        self.current = at;
        true
    }

    /// Delete the current layer and its strokes (the last layer is only
    /// emptied). Returns the area to repaint.
    pub fn delete_layer(&mut self) -> DirtyRect {
        let at = self.current;
        let area = self.layer_area(at);
        self.strokes.retain(|s| s.layer as usize != at);
        if self.layers.len() > 1 {
            for s in self.strokes.iter_mut().filter(|s| s.layer as usize > at) {
                s.layer -= 1;
            }
            self.layers.remove(at);
            self.current = at.saturating_sub(1);
        }
        area
    }

    /// Move the current layer up (`dir` > 0) or down one place. Returns the
    /// area to repaint.
    pub fn move_layer(&mut self, dir: i32) -> DirtyRect {
        let a = self.current;
        let Some(b) = a.checked_add_signed(dir.signum() as isize).filter(|&b| b < self.layers.len()) else {
            return DirtyRect::default();
        };
        for s in &mut self.strokes {
            if s.layer as usize == a {
                s.layer = b as u8;
            } else if s.layer as usize == b {
                s.layer = a as u8;
            }
        }
        self.layers.swap(a, b);
        self.current = b;
        self.layer_area(a).union(self.layer_area(b))
    }

    fn layer_area(&self, i: usize) -> DirtyRect {
        self.strokes.iter().filter(|s| s.layer as usize == i).fold(DirtyRect::default(), |a, s| a.union(s.bbox))
    }

    // ---- erasing ----

    /// Cut a disc out of the current layer's ink at `(x, y)`, like a rubber:
    /// strokes it crosses lose the part inside it and split into the pieces
    /// either side. Returns the area to repaint (the disc, grown by the widest
    /// stroke cut).
    ///
    /// A point goes once its centre is within `radius` plus half its own
    /// radius, so thick strokes leave no sliver inside the disc.
    pub fn erase_at(&mut self, x: f32, y: f32, radius: f32) -> DirtyRect {
        let reach = |p: &Pt| (p.x - x).hypot(p.y - y) < radius + p.r * 0.5;
        let mut area = DirtyRect::default();
        let mut out = Vec::with_capacity(self.strokes.len());
        let strokes = std::mem::take(&mut self.strokes);
        for s in strokes {
            // Everything a removed point (or its joining segment) inked.
            let grow = radius + 2.0 * s.pts.iter().fold(0.0f32, |a, p| a.max(p.r)) + CUT_STEP + 1.0;
            let near = DirtyRect::from_bounds(x - grow, y - grow, x + grow, y + grow);
            if !self.editable(&s) || s.bbox.intersect(near).is_empty() {
                out.push(s);
                continue;
            }
            let pts = densify(&s.pts, |a, b| distance_to_segment((x, y), a, b) < grow);
            if !pts.iter().any(reach) {
                out.push(s);
                continue;
            }
            area = area.union(near.intersect(s.bbox));
            for run in pts.split(reach).filter(|r| !r.is_empty()) {
                out.push(Stroke { pts: run.to_vec(), bbox: stroke_bbox(run, s.halo), ..s.clone() });
            }
        }
        self.strokes = out;
        area
    }

    // ---- selection ----

    /// Select the current layer's ink inside the closed polygon `lasso`.
    /// `cut` = false: whole strokes, those with most of their points inside.
    /// `cut` = true: exactly the ink inside; strokes crossing the edge are cut
    /// there. Selected strokes are moved to the end of the list (top of their
    /// layer); returns their index range.
    pub fn select_lasso(&mut self, lasso: &[(f32, f32)], cut: bool) -> std::ops::Range<usize> {
        let edge = lasso.iter().fold(DirtyRect::default(), |a, &(x, y)| a.union(DirtyRect::from_bounds(x, y, x + 1.0, y + 1.0)));
        let inside = |p: &Pt| point_in_polygon((p.x, p.y), lasso);
        let mut kept = Vec::with_capacity(self.strokes.len());
        let mut picked = Vec::new();
        let strokes = std::mem::take(&mut self.strokes);
        for s in strokes {
            if lasso.len() < 3 || !self.editable(&s) || s.bbox.intersect(edge).is_empty() {
                kept.push(s);
                continue;
            }
            if !cut {
                let n = s.pts.iter().filter(|p| inside(p)).count();
                if n * 2 > s.pts.len() { picked.push(s) } else { kept.push(s) }
                continue;
            }
            let pts = densify(&s.pts, |_, _| true);
            let flags: Vec<bool> = pts.iter().map(inside).collect();
            if flags.iter().all(|&f| !f) {
                kept.push(s);
                continue;
            }
            if flags.iter().all(|&f| f) {
                picked.push(s);
                continue;
            }
            // Runs of points on the same side of the lasso.
            let mut start = 0;
            for i in 1..=pts.len() {
                if i == pts.len() || flags[i] != flags[start] {
                    let run = &pts[start..i];
                    let piece = Stroke { pts: run.to_vec(), bbox: stroke_bbox(run, s.halo), ..s.clone() };
                    if flags[start] { picked.push(piece) } else { kept.push(piece) }
                    start = i;
                }
            }
        }
        let from = kept.len();
        kept.extend(picked);
        self.strokes = kept;
        from..self.strokes.len()
    }

    pub fn points(&self, i: usize) -> &[Pt] {
        &self.strokes[i].pts
    }

    /// Replace stroke `i`'s points (moving a selection). Returns the area
    /// covered before and after.
    pub fn set_points(&mut self, i: usize, pts: Vec<Pt>) -> DirtyRect {
        let s = &mut self.strokes[i];
        let old = s.bbox;
        s.bbox = bbox_of(&pts);
        s.pts = pts;
        old.union(s.bbox)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.strokes.len()
    }

    /// The area strokes `range` cover.
    pub fn area(&self, range: std::ops::Range<usize>) -> DirtyRect {
        self.strokes[range].iter().fold(DirtyRect::default(), |a, s| a.union(s.bbox))
    }

    // ---- whole notebook ----

    /// Remove everything (layers stay). Returns the area to repaint.
    pub fn clear(&mut self) -> DirtyRect {
        let area = self.strokes.iter().fold(DirtyRect::default(), |a, s| a.union(s.bbox));
        self.strokes.clear();
        area
    }

    /// Every stroke, shifted by `-origin` (panel → canvas coordinates).
    pub fn export(&self, origin: (f32, f32)) -> Vec<StrokeData> {
        let shift = |p: &Pt| Pt { x: p.x - origin.0, y: p.y - origin.1, r: p.r };
        self.strokes
            .iter()
            .map(|s| StrokeData { color: s.color, pts: s.pts.iter().map(shift).collect(), layer: s.layer, highlight: s.highlight, halo: s.halo })
            .collect()
    }

    /// Replace all strokes with `strokes` (dry), shifted by `+origin` and
    /// scaled by `scale` (for thumbnails). Returns the area that changed.
    pub fn replace(&mut self, strokes: &[StrokeData], origin: (f32, f32), scale: f32) -> DirtyRect {
        let old = self.clear();
        let place = |p: &Pt| Pt { x: origin.0 + p.x * scale, y: origin.1 + p.y * scale, r: (p.r * scale).max(0.6) };
        for s in strokes.iter().filter(|s| !s.pts.is_empty()) {
            let pts: Vec<Pt> = s.pts.iter().map(place).collect();
            let layer = s.layer.min(MAX_LAYERS as u8 - 1);
            self.strokes.push(Stroke { bbox: stroke_bbox(&pts, s.halo), pts, color: s.color, wet: false, layer, highlight: s.highlight, fade: 0, halo: s.halo });
        }
        let current = self.current;
        let layers = self.layers.clone();
        self.set_layers(&layers, current);
        self.strokes.iter().fold(old, |a, s| a.union(s.bbox))
    }

    /// Move every stroke by (`dx`, `dy`) (page scrolling).
    pub fn translate(&mut self, dx: f32, dy: f32) {
        for s in &mut self.strokes {
            for p in &mut s.pts {
                p.x += dx;
                p.y += dy;
            }
            s.bbox = stroke_bbox(&s.pts, s.halo);
        }
    }

    /// Draw every visible stroke that overlaps `clip`, clipped to it, bottom
    /// layer first. Meant for pixels without ink on them yet (the UI under
    /// it): anti-aliased edges blend with what is there.
    pub fn paint(&self, px: &mut [Bgrx], stride: usize, clip: DirtyRect) {
        let mut hits: Vec<&Stroke> =
            self.strokes.iter().filter(|s| self.visible(s.layer) && !s.bbox.intersect(clip).is_empty()).collect();
        // Stable: strokes keep their order within a layer, haloed ones last.
        hits.sort_by_key(|s| (s.layer, s.halo));
        let mut i = 0;
        while i < hits.len() {
            let s = hits[i];
            if !s.halo {
                self.paint_stroke(px, stride, clip, s);
                i += 1;
                continue;
            }
            // A layer's haloed strokes: all the halos, then the strokes, so
            // they don't cut into each other.
            let group = hits[i..].iter().take_while(|t| t.layer == s.layer).count();
            for t in &hits[i..i + group] {
                trace(&t.pts, clip, |p| knock_out(px, stride, clip, Pt { r: p.r + HALO, ..p }));
            }
            for t in &hits[i..i + group] {
                self.paint_stroke(px, stride, clip, t);
            }
            i += group;
        }
    }

    fn paint_stroke(&self, px: &mut [Bgrx], stride: usize, clip: DirtyRect, s: &Stroke) {
        {
            let area = clip.intersect(s.bbox);
            if s.highlight {
                highlight(px, stride, area, &s.pts, s.color, s.wet);
            } else if s.wet && s.fade > 0 {
                let level = FADE_LEVELS[s.fade as usize - 1];
                trace(&s.pts, clip, |p| dither(px, stride, clip, p, self.wet_color(s), level));
            } else if s.wet {
                polyline(px, stride, clip, &s.pts, self.wet_color(s));
            } else {
                smooth(px, stride, area, &s.pts, s.color);
            }
        }
    }
}

/// Point spacing (panel px) along strokes where the eraser or a lasso cuts them.
const CUT_STEP: f32 = 1.5;

/// `pts` with extra points every [`CUT_STEP`] on segments for which `near`
/// holds, so a cut can fall mid-segment.
fn densify(pts: &[Pt], near: impl Fn(Pt, Pt) -> bool) -> Vec<Pt> {
    let mut out = Vec::with_capacity(pts.len());
    out.extend(pts.first().copied());
    for pair in pts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let len = (b.x - a.x).hypot(b.y - a.y);
        if len > CUT_STEP && near(a, b) {
            let n = (len / CUT_STEP).ceil() as u32;
            for i in 1..n {
                let t = i as f32 / n as f32;
                out.push(Pt { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t, r: a.r + (b.r - a.r) * t });
            }
        }
        out.push(b);
    }
    out
}

fn distance_to_segment(c: (f32, f32), a: Pt, b: Pt) -> f32 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 { (((c.0 - a.x) * dx + (c.1 - a.y) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    (a.x + dx * t - c.0).hypot(a.y + dy * t - c.1)
}

/// Even-odd rule; `poly` is closed implicitly.
pub fn point_in_polygon(p: (f32, f32), poly: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = poly.len().wrapping_sub(1);
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[j]);
        if (a.1 > p.1) != (b.1 > p.1) && p.0 < (b.0 - a.0) * (p.1 - a.1) / (b.1 - a.1) + a.0 {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// A stroke: a disc at the first point, then [`segment`]s. Hard-edged.
pub fn polyline(px: &mut [Bgrx], stride: usize, clip: DirtyRect, pts: &[Pt], color: Bgrx) {
    trace(pts, clip, |p| stamp(px, stride, clip, p, color));
}

thread_local! {
    /// Coverage mask reused by [`smooth`].
    static COVERAGE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// An anti-aliased stroke in `area`: each pixel takes the most any of its
/// discs covers it (a pixel-wide ramp at the edge), then is blended toward
/// `color` once.
fn smooth(px: &mut [Bgrx], stride: usize, area: DirtyRect, pts: &[Pt], color: Bgrx) {
    if area.is_empty() {
        return;
    }
    let (w, h) = (area.w as usize, area.h as usize);
    COVERAGE.with_borrow_mut(|cover| {
        cover.clear();
        cover.resize(w * h, 0);
        trace(pts, area, |p| {
            let outer = p.r + 0.5;
            // Within this, a pixel is fully covered.
            let inner = (p.r - 0.5).max(0.0);
            let b = bounds(p).intersect(area);
            for y in b.y..b.bottom() {
                let dy = y as f32 + 0.5 - p.y;
                let reach = outer * outer - dy * dy;
                if reach <= 0.0 {
                    continue;
                }
                let half = reach.sqrt();
                // Clamped before the cast: ink left of x = 0 goes negative.
                let span = |v: f32| (v as i64).clamp(b.x as i64, b.right() as i64) as u32;
                let (x0, x1) = (span((p.x - half).floor()), span((p.x + half).ceil()));
                let row = (y - area.y) as usize * w;
                for x in x0..x1 {
                    let dx = x as f32 + 0.5 - p.x;
                    let d2 = dx * dx + dy * dy;
                    let c = if d2 <= inner * inner { 255 } else { ((outer - d2.sqrt()).clamp(0.0, 1.0) * 255.0) as u8 };
                    let cell = &mut cover[row + (x - area.x) as usize];
                    *cell = (*cell).max(c);
                }
            }
        });
        let mix = |d: u8, c: u8, a: u32| ((d as u32 * (255 - a) + c as u32 * a + 127) / 255) as u8;
        for dy in 0..h {
            let y = area.y as usize + dy;
            let row = &cover[dy * w..][..w];
            for (dx, &a) in row.iter().enumerate().filter(|(_, a)| **a > 0) {
                let Some(d) = px.get_mut(y * stride + area.x as usize + dx) else { continue };
                *d = if a == 255 {
                    color
                } else {
                    let a = a as u32;
                    Bgrx::new(mix(d.r, color.r, a), mix(d.g, color.g, a), mix(d.b, color.b, a))
                };
            }
        }
    });
}

/// One segment of a line, `a → b` (overlays: the selection frame).
pub fn segment(px: &mut [Bgrx], stride: usize, clip: DirtyRect, a: Pt, b: Pt, color: Bgrx) {
    polyline(px, stride, clip, &[a, b], color);
}

/// Every disc a stroke is made of that may touch `clip`: discs evenly
/// spaced along it (a third of the radius apart, so the edge doesn't
/// scallop), from the first point to the last. The pen samples far closer
/// than that, so this is not one disc per point. Segments clear of `clip`
/// are skipped.
fn trace(pts: &[Pt], clip: DirtyRect, mut disc: impl FnMut(Pt)) {
    let Some(&first) = pts.first() else { return };
    disc(first);
    // Distance travelled since the last disc; `None` after skipped segments
    // (the next one starts with a disc of its own).
    let mut carry = Some(0.0f32);
    for pair in pts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if bounds(a).union(bounds(b)).intersect(clip).is_empty() {
            carry = None;
            continue;
        }
        let since = carry.unwrap_or_else(|| {
            disc(a);
            0.0
        });
        let len = (b.x - a.x).hypot(b.y - a.y);
        let step = (a.r.min(b.r) * 0.35).max(0.5);
        let mut at = step - since;
        while at <= len {
            let t = at / len;
            disc(Pt { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t, r: a.r + (b.r - a.r) * t });
            at += step;
        }
        carry = Some(len - (at - step));
    }
    if pts.len() > 1 && carry.is_some_and(|c| c > 0.0) {
        disc(pts[pts.len() - 1]);
    }
}

/// A highlighter stroke in `area`: everything it covers is tinted once
/// (multiplied by `color` lightened to [`HIGHLIGHT_ALPHA`]), so ink under it
/// stays dark and the stroke doesn't darken where it crosses itself. Wet, it
/// is a black stipple instead: the 1-bit fast refresh would show a light tint
/// as white.
fn highlight(px: &mut [Bgrx], stride: usize, area: DirtyRect, pts: &[Pt], color: Bgrx, wet: bool) {
    if area.is_empty() {
        return;
    }
    let (w, h) = (area.w as usize, area.h as usize);
    let mut covered = vec![false; w * h];
    trace(pts, area, |p| {
        disc_rows(area, p, |y, x0, x1| {
            let row = (y - area.y) as usize * w;
            covered[row + (x0 - area.x) as usize..row + (x1 - area.x) as usize].fill(true);
        })
    });
    let tint = |c: u8| 255.0 - (255.0 - c as f32) * HIGHLIGHT_ALPHA;
    let (tr, tg, tb) = (tint(color.r), tint(color.g), tint(color.b));
    let mul = |d: u8, t: f32| (d as f32 * t / 255.0).round() as u8;
    for dy in 0..h {
        let y = area.y as usize + dy;
        for dx in (0..w).filter(|&dx| covered[dy * w + dx]) {
            let x = area.x as usize + dx;
            let Some(d) = px.get_mut(y * stride + x) else { continue };
            if wet {
                if x % 2 == 0 && y % 2 == 0 {
                    *d = BLACK;
                }
            } else {
                *d = Bgrx::new(mul(d.r, tr), mul(d.g, tg), mul(d.b, tb));
            }
        }
    }
}

/// Fill an opaque disc, clipped to `clip`.
pub fn stamp(px: &mut [Bgrx], stride: usize, clip: DirtyRect, p: Pt, color: Bgrx) {
    disc_rows(clip, p, |y, x0, x1| {
        let row = y as usize * stride;
        if let Some(span) = px.get_mut(row + x0 as usize..row + x1 as usize) {
            span.fill(color);
        }
    });
}

/// A halo's disc: dark pixels in it turn white.
fn knock_out(px: &mut [Bgrx], stride: usize, clip: DirtyRect, p: Pt) {
    disc_rows(clip, p, |y, x0, x1| {
        let row = y as usize * stride;
        if let Some(span) = px.get_mut(row + x0 as usize..row + x1 as usize) {
            for c in span {
                if (c.r as u32 * 77 + c.g as u32 * 150 + c.b as u32 * 29) >> 8 < HALO_DARK {
                    *c = Bgrx::WHITE;
                }
            }
        }
    });
}

/// A disc with `level` of every 16 pixels set to `color`, on a fixed 4x4
/// ordered dither, so overlapping discs don't darken it: a stroke fading in.
fn dither(px: &mut [Bgrx], stride: usize, clip: DirtyRect, p: Pt, color: Bgrx, level: u8) {
    const BAYER: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    disc_rows(clip, p, |y, x0, x1| {
        let row = y as usize * stride;
        for x in x0..x1 {
            if BAYER[y as usize & 3][x as usize & 3] < level
                && let Some(c) = px.get_mut(row + x as usize)
            {
                *c = color;
            }
        }
    });
}

/// A "soft" disc: one pixel in four set to `color`, on a fixed grid so
/// overlapping discs don't thicken it. Stays readable as a light grey in a
/// 1-bit fast refresh (the eraser's trail).
pub fn stipple(px: &mut [Bgrx], stride: usize, clip: DirtyRect, p: Pt, color: Bgrx) {
    disc_rows(clip, p, |y, x0, x1| {
        if y % 2 != 0 {
            return;
        }
        let row = y as usize * stride;
        for x in (x0 + (x0 & 1))..x1 {
            if x % 2 == 0
                && let Some(c) = px.get_mut(row + x as usize)
            {
                *c = color;
            }
        }
    });
}

/// Call `row(y, x0, x1)` for each pixel row of the disc `p` inside `clip`.
fn disc_rows(clip: DirtyRect, p: Pt, mut row: impl FnMut(u32, u32, u32)) {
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
        if x1 > x0 {
            row(y, x0, x1);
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
    fn dry_ink_past_the_left_edge_is_clipped() {
        // An endless page panned right: strokes start left of x = 0.
        let mut ink = Ink::default();
        ink.begin(pt(-4.0, 10.0), BLACK);
        ink.extend(pt(-2.0, 30.0));
        ink.extend(pt(20.0, 40.0));
        ink.dry();
        let mut px = vec![Bgrx::WHITE; W * W];
        ink.paint(&mut px, W, ALL);
        assert_eq!(px[35 * W + 10], BLACK, "on the line from (-2, 30) to (20, 40)");
    }

    #[test]
    fn ink_dries_smooth() {
        let mut ink = Ink::default();
        // A shallow diagonal: hard-edged, its edge is a staircase.
        ink.begin(pt(5.0, 20.0), BLACK);
        ink.extend(pt(58.0, 31.0));
        let mut wet = vec![Bgrx::WHITE; W * W];
        ink.paint(&mut wet, W, ALL);
        assert!(wet.iter().all(|&p| p == BLACK || p == Bgrx::WHITE), "wet ink is hard-edged (1-bit)");
        let area = ink.dry();
        assert!(area.contains(5.0, 20.0) && area.contains(58.0, 31.0), "drying repaints the stroke, black or not");
        let mut dry = vec![Bgrx::WHITE; W * W];
        ink.paint(&mut dry, W, ALL);
        let grey = dry.iter().filter(|&&p| p != BLACK && p != Bgrx::WHITE).count();
        assert!(grey > 50, "dry ink has anti-aliased edges ({grey} grey pixels)");
        assert_eq!(dry[25 * W + 30], BLACK, "and a solid middle");
        // Overlapping discs don't darken the edge: painting is one blend.
        let edge = (0..W).map(|y| dry[y * W + 30]).find(|&p| p != Bgrx::WHITE).unwrap();
        assert!(edge.r > 40, "the outermost edge pixel stays light: {edge:?}");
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
    fn export_and_replace_round_trip() {
        let mut ink = Ink::default();
        ink.begin(pt(20.0, 30.0), BLACK);
        ink.extend(pt(25.0, 30.0));
        let saved = ink.export((10.0, 10.0));
        assert_eq!(saved[0].pts[0], pt(10.0, 20.0));
        let mut other = Ink::default();
        let area = other.replace(&saved, (10.0, 10.0), 1.0);
        assert!(area.contains(20.0, 30.0));
        assert_eq!(other.export((0.0, 0.0))[0].pts, vec![pt(20.0, 30.0), pt(25.0, 30.0)]);
        assert!(other.dry().is_empty(), "loaded ink is already dry");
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

    #[test]
    fn erase_cuts_a_hole_and_keeps_both_ends() {
        // One long segment (two points), cut in the middle.
        let mut ink = Ink::default();
        ink.begin(pt(4.0, 30.0), BLACK);
        ink.extend(pt(60.0, 30.0));
        let area = ink.erase_at(32.0, 30.0, 8.0);
        assert!(area.contains(32.0, 30.0));
        assert!(area.w < 40, "repaints around the eraser, not the whole stroke: {area:?}");
        let mut px = vec![Bgrx::WHITE; W * W];
        ink.paint(&mut px, W, ALL);
        assert_eq!(px[30 * W + 32], Bgrx::WHITE, "centre erased");
        assert_eq!(px[30 * W + 27], Bgrx::WHITE, "the whole disc, not just the centre");
        assert_eq!(px[30 * W + 8], BLACK, "left end kept");
        assert_eq!(px[30 * W + 56], BLACK, "right end kept");
        let saved = ink.export((0.0, 0.0));
        assert_eq!(saved.len(), 2, "split into two strokes");
        assert!(saved.iter().all(|s| s.pts.iter().all(|p| (p.x - 32.0).abs() >= 8.0)));
    }

    #[test]
    fn written_strokes_clear_dark_pixels_around_them() {
        let grey = Bgrx::new(200, 200, 200);
        let mut ink = Ink::default();
        // Pen ink across the page, then a written stroke down through it.
        ink.begin(Pt { x: 5.0, y: 30.0, r: 3.0 }, BLACK);
        ink.extend(Pt { x: 60.0, y: 30.0, r: 3.0 });
        ink.dry();
        ink.push_stroke(vec![Pt { x: 30.0, y: 5.0, r: 1.5 }, Pt { x: 30.0, y: 60.0, r: 1.5 }], BLACK, true);
        ink.dry();
        // A light ruled line under it all.
        let mut px = vec![Bgrx::WHITE; W * W];
        for x in 0..W {
            px[40 * W + x] = grey;
        }
        ink.paint(&mut px, W, ALL);
        assert_eq!(px[30 * W + 33], Bgrx::WHITE, "the pen ink is cleared beside the written stroke");
        assert_eq!(px[30 * W + 45], BLACK, "and kept further off");
        assert_ne!(px[30 * W + 30], Bgrx::WHITE, "the written stroke is drawn");
        assert_eq!(px[40 * W + 33], grey, "light lines stay");
        let saved = ink.export((0.0, 0.0));
        assert!(saved[saved.len() - 1].halo && !saved[0].halo);
        let byte = saved[saved.len() - 1].layer_byte();
        assert_eq!(StrokeData::from_layer_byte(byte), (0, false, true));
    }

    #[test]
    fn written_strokes_fade_in_through_dithered_stages() {
        let mut ink = Ink::new(WetStyle::Black);
        let pts: Vec<Pt> = (0..40).map(|i| Pt { x: 10.0 + i as f32, y: 30.0, r: 4.0 }).collect();
        ink.push_stroke(pts, BLACK, true);
        let inked = |ink: &Ink| {
            let mut px = vec![Bgrx::WHITE; W * W];
            ink.paint(&mut px, W, ALL);
            assert!(px.iter().all(|&p| p == BLACK || p == Bgrx::WHITE), "1-bit while fading");
            px.iter().filter(|&&p| p == BLACK).count()
        };
        let mut counts = vec![inked(&ink)];
        loop {
            let (area, more) = ink.advance_fade();
            assert!(!area.is_empty());
            counts.push(inked(&ink));
            if !more {
                break;
            }
        }
        assert_eq!(counts.len(), FADE_STAGES as usize + 1);
        assert!(counts.windows(2).all(|w| w[0] < w[1]), "darker each stage: {counts:?}");
        assert_eq!(ink.advance_fade(), (DirtyRect::default(), false), "done");
    }

    #[test]
    fn the_ask_layer_is_added_once_on_top_and_all_layers_hide() {
        let mut ink = Ink::default();
        ink.begin(pt(20.0, 20.0), BLACK);
        assert!(ink.add_layer());
        ink.set_current_layer(0);
        assert!(ink.pick_ask_layer());
        assert_eq!((ink.current_layer(), ink.layers().len()), (2, 3), "added on top");
        assert!(ink.layers()[2].ask && !ink.layers()[0].ask);
        ink.set_current_layer(0);
        assert!(ink.pick_ask_layer());
        assert_eq!((ink.current_layer(), ink.layers().len()), (2, 3), "picked, not added again");
        assert!(!ink.set_all_visible(false).is_empty());
        assert!(ink.layers().iter().all(|l| !l.visible));
        ink.set_all_visible(true);
        assert!(ink.layers().iter().all(|l| l.visible));
        assert_eq!(Layer::from_flags(Layer { visible: false, ask: true }.flags()), Layer { visible: false, ask: true });

        let mut full = Ink::default();
        while full.add_layer() {}
        assert!(!full.pick_ask_layer(), "no room: asking stays where it is");
    }

    #[test]
    fn layers_order_hide_and_limit_editing() {
        let red = Bgrx::new(255, 0, 0);
        let mut ink = Ink::default();
        ink.begin(pt(20.0, 20.0), BLACK);
        assert!(ink.add_layer());
        assert_eq!(ink.current_layer(), 1);
        ink.begin(pt(20.0, 20.0), red);
        let mut px = vec![Bgrx::WHITE; W * W];
        ink.paint(&mut px, W, ALL);
        assert_eq!(px[20 * W + 20], red, "upper layer on top");
        assert!(!ink.set_layer_visible(1, false).is_empty());
        let mut px = vec![Bgrx::WHITE; W * W];
        ink.paint(&mut px, W, ALL);
        assert_eq!(px[20 * W + 20], BLACK, "hidden layer is not painted");
        assert!(ink.erase_at(20.0, 20.0, 5.0).is_empty(), "hidden current layer can't be erased");
        ink.set_layer_visible(1, true);
        ink.set_current_layer(0);
        ink.erase_at(20.0, 20.0, 5.0);
        assert_eq!(ink.export((0.0, 0.0)).iter().map(|s| s.layer).collect::<Vec<_>>(), [1], "only layer 0 was erased");
        // Move the remaining (layer 1) stroke's layer down: it becomes layer 0.
        ink.set_current_layer(1);
        ink.move_layer(-1);
        assert_eq!((ink.current_layer(), ink.export((0.0, 0.0))[0].layer), (0, 0));
        ink.delete_layer();
        assert_eq!((ink.layers().len(), ink.len()), (1, 0));
    }

    #[test]
    fn highlighter_tints_once_and_keeps_ink_under_it() {
        let yellow = Bgrx::new(255, 220, 0);
        let mut ink = Ink::default();
        // Black ink, then a highlighter that doubles back over itself.
        ink.begin(Pt { x: 30.0, y: 10.0, r: 1.5 }, BLACK);
        ink.extend(Pt { x: 30.0, y: 50.0, r: 1.5 });
        let r = 6.0;
        ink.begin_stroke(Pt { x: 5.0, y: 30.0, r }, yellow, true);
        ink.extend(Pt { x: 55.0, y: 30.0, r });
        ink.extend(Pt { x: 10.0, y: 31.0, r });
        let mut px = vec![Bgrx::WHITE; W * W];
        ink.paint(&mut px, W, ALL);
        assert_eq!(px[30 * W + 20], BLACK, "wet: stipple on the even grid");
        assert_eq!(px[31 * W + 21], Bgrx::WHITE, "wet: paper between the dots");
        assert!(!ink.dry().is_empty(), "drying shows the real tint");
        let mut px = vec![Bgrx::WHITE; W * W];
        ink.paint(&mut px, W, ALL);
        let once = px[30 * W + 20];
        assert!(once != Bgrx::WHITE && once.b < 255 && once.r == 255, "tinted yellow: {once:?}");
        assert_eq!(px[30 * W + 40], once, "the doubled-back part is no darker");
        assert_eq!(px[30 * W + 30], BLACK, "ink under the highlighter stays black");
        assert_eq!(px[5 * W + 20], Bgrx::WHITE, "paper outside is untouched");
        // Saved and loaded, it is still a highlighter.
        let saved = ink.export((0.0, 0.0));
        assert!(saved[1].highlight && !saved[0].highlight);
        assert_eq!(StrokeData::from_layer_byte(saved[1].layer_byte()), (0, true, false));
    }

    #[test]
    fn lasso_selects_whole_strokes_or_cuts_them() {
        let square = [(10.0, 10.0), (40.0, 10.0), (40.0, 50.0), (10.0, 50.0)];
        let mut ink = Ink::default();
        ink.begin(pt(20.0, 20.0), BLACK);
        ink.extend(pt(30.0, 20.0));
        ink.begin(pt(20.0, 30.0), BLACK);
        ink.extend(pt(60.0, 30.0));
        let picked = ink.select_lasso(&square, false);
        assert_eq!(picked, 1..2, "only the stroke mostly inside");
        assert_eq!(ink.points(1)[0], pt(20.0, 20.0));

        let mut ink = Ink::default();
        ink.begin(pt(20.0, 30.0), BLACK);
        ink.extend(pt(60.0, 30.0));
        let picked = ink.select_lasso(&square, true);
        assert_eq!(picked.len(), 1);
        assert_eq!(ink.len(), 2, "cut in two at the lasso edge");
        assert!(ink.points(picked.start).iter().all(|p| p.x <= 40.0));
        assert!(ink.points(0).iter().all(|p| p.x > 40.0));
    }
}
