//! Pen session: UI layer + ink layer composited into the panel.
//!
//! Slint renders into `shadow`; the panel shows `shadow` with ink on top.
//! Live pen segments bypass Slint entirely: they are rasterised straight into
//! the panel in their colour and pushed with [`Refresh::Fast`] ("wet ink"),
//! which shows colour muted. After the pen has been up for [`DRY_DELAY`], the
//! region is refreshed with a quality/colour waveform ("dry ink").
//! `NIB_WET_INK=black` draws wet ink black instead.
//!
//! The pen has three kinds of tool:
//! - **Brushes** ink the current layer.
//! - **Eraser**: while the pen is down it only leaves a soft (stippled) trail
//!   over what it will erase, pushed fast. On pen-up everything under the trail
//!   is cut out of the current layer and the area gets one quality refresh,
//!   which also cleans up the trail.
//! - **Select**: the pen draws a lasso; on pen-up the ink inside it (whole
//!   strokes, or cut exactly at the lasso in area mode) is selected and framed
//!   (`select.rs`). Pen down inside the frame moves it, on its handles rotates
//!   or scales it; fast frames while dragging, one quality refresh after.
//!   Pen down outside drops the selection and starts a new lasso.
//!
//! Ink and overlays never cover the "holes" (the notebook's tool strip and
//! its flyout), and the page can scroll: ink is kept in panel coordinates and
//! shifted as it does.

use std::time::{Duration, Instant};

use crate::geom::DirtyRect;
use crate::ink::{self, Ink, Layer, Pt, StrokeData, WetStyle};
use crate::pixel::Bgrx;
use crate::refresh::{self, Refresh};
use crate::select::{Grab, Selection, Transform};

/// Pause after pen-up before drying, so gaps between words don't flash.
pub const DRY_DELAY: Duration = Duration::from_millis(750);
/// Between the stages a written stroke fades in through (`ink::FADE_STAGES`
/// of them, then whole): all fast, well within [`DRY_DELAY`].
pub const FADE_STEP: Duration = Duration::from_millis(70);
/// Used when the digitiser reports no pressure.
const DEFAULT_PRESSURE: f32 = 0.3;
/// Eraser disc radius at 100 % size (scaled by the size setting, within
/// [`ERASER_LIMITS`]).
const ERASER_RADIUS: f32 = 24.0;
const ERASER_LIMITS: (f32, f32) = (6.0, 240.0);
/// Pen travel (panel px) between direction samples for a nib brush.
const NIB_SAMPLE: f32 = 1.5;
/// How much each direction sample moves a nib brush's smoothed heading.
const NIB_SMOOTHING: f32 = 0.5;
/// Least time between fast frames while dragging a selection, so the panel
/// finishes one update before the next lands (collisions leave trails).
const DRAG_FRAME: Duration = Duration::from_millis(120);
/// The lasso line's radius.
const LASSO_R: f32 = 1.5;
const INK_BLACK: Bgrx = Bgrx::new(0, 0, 0);

/// How a brush turns pressure (or, for a nib, direction) into stroke radius
/// (panel pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Brush {
    pub min_radius: f32,
    pub max_radius: f32,
    /// A flat nib held at this angle (radians, screen axes, y down): strokes
    /// along it are `min_radius`, strokes across it `max_radius`. Pressure is
    /// ignored. `None` = a round tip.
    pub nib: Option<f32>,
    /// A translucent tint over the page, not solid ink.
    pub highlight: bool,
}

/// Same order as `Tools.brushes` in ui/apps/notebook/notebook.slint, then
/// `Tools.ask`.
pub const BRUSHES: [Brush; 7] = [
    // Ballpoint: pressure-sensitive.
    Brush { min_radius: 1.5, max_radius: 4.5, nib: None, highlight: false },
    // Fineliner: constant width.
    Brush { min_radius: 2.2, max_radius: 2.2, nib: None, highlight: false },
    // Marker: broad, constant.
    Brush { min_radius: 7.0, max_radius: 7.0, nib: None, highlight: false },
    // Pencil: fine and very pressure-sensitive.
    Brush { min_radius: 0.8, max_radius: 3.5, nib: None, highlight: false },
    // Calligraphy: a chisel nib at 45°, thin going up-right, broad going down-right.
    Brush { min_radius: 1.0, max_radius: 7.0, nib: Some(-std::f32::consts::FRAC_PI_4), highlight: false },
    // Highlighter: broad, constant, translucent (a line of text tall).
    Brush { min_radius: 11.0, max_radius: 11.0, nib: None, highlight: true },
    // Ask: a ballpoint whose writing is a question for a language model
    // (apps/notebook/ask.rs).
    Brush { min_radius: 1.6, max_radius: 4.0, nib: None, highlight: false },
];

/// What the select tool picks up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectMode {
    /// Whole strokes, those mostly inside the lasso.
    Strokes,
    /// Exactly the ink inside the lasso; strokes are cut at its edge.
    Area,
}

/// What the pen does right now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tip {
    pub color: Bgrx,
    pub brush: Brush,
    /// Width multiplier (1.0 = 100 %).
    pub size: f32,
    pub eraser: bool,
    /// The select tool, in this mode (wins over the brush, not the eraser).
    pub select: Option<SelectMode>,
}

impl Tip {
    #[cfg(test)]
    pub fn pen(color: Bgrx) -> Self {
        Tip { color, brush: BRUSHES[0], size: 1.0, eraser: false, select: None }
    }

    /// Radius for a round tip at `pressure`; for a nib, its thinnest line
    /// (used until the stroke has a direction).
    fn radius(&self, pressure: f32) -> f32 {
        let p = match (self.brush.nib, pressure > 0.0) {
            (Some(_), _) => 0.0,
            (None, true) => pressure.min(1.0),
            (None, false) => DEFAULT_PRESSURE,
        };
        self.lerp(p)
    }

    /// Radius for a nib brush heading along `heading`, given as the doubled
    /// angle (cos 2θ, sin 2θ), so a stroke and its reverse are the same width.
    fn nib_radius(&self, nib: f32, heading: (f32, f32)) -> f32 {
        let len = heading.0.hypot(heading.1);
        if len < 1e-3 {
            return self.lerp(0.0);
        }
        // cos 2(θ - nib), from the doubled-angle vector.
        let (c, s) = ((2.0 * nib).cos(), (2.0 * nib).sin());
        let cos2 = ((heading.0 * c + heading.1 * s) / len).clamp(-1.0, 1.0);
        // |sin(θ - nib)| = sqrt((1 - cos 2(θ - nib)) / 2).
        self.lerp(((1.0 - cos2) / 2.0).sqrt())
    }

    fn lerp(&self, t: f32) -> f32 {
        (self.brush.min_radius + (self.brush.max_radius - self.brush.min_radius) * t) * self.size
    }

    fn eraser_radius(&self) -> f32 {
        (ERASER_RADIUS * self.size).clamp(ERASER_LIMITS.0, ERASER_LIMITS.1)
    }
}

/// A change to the notebook's layers, from the layer panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerOp {
    Add,
    /// Delete the current layer.
    Delete,
    /// Move the current layer up (+1) or down (-1).
    Move(i32),
    Pick(usize),
    ToggleVisible(usize),
    /// Show (true) or hide every layer.
    ShowAll(bool),
    /// Make the Ask layer current, adding it on top if there is none.
    Ask,
}

pub type Update = (DirtyRect, Refresh);

#[derive(Debug, Clone, PartialEq)]
enum Tool {
    Pen(Tip),
    /// Erasing: the trail so far (points every half radius) and its area.
    Eraser { r: f32, trail: Vec<(f32, f32)>, area: DirtyRect },
    /// Drawing a lasso.
    Lasso { mode: SelectMode, pts: Vec<(f32, f32)>, area: DirtyRect },
    /// Dragging the selection: what was grabbed, where, the transform then,
    /// and everything repainted since (settled on pen-up).
    Drag { grab: Grab, from: (f32, f32), t0: Transform, area: DirtyRect },
}

/// Where a nib stroke is heading: the last sampled point and the smoothed
/// doubled angle (see [`Tip::nib_radius`]).
#[derive(Debug, Clone, Copy, Default)]
struct Heading {
    at: (f32, f32),
    doubled: (f32, f32),
}

pub struct Drawing {
    shadow: Vec<Bgrx>,
    width: u32,
    height: u32,
    canvas: DirtyRect,
    /// Chrome over the canvas that ink must not cover.
    holes: [DirtyRect; 2],
    ink: Ink,
    tool: Option<Tool>,
    heading: Heading,
    selection: Option<Selection>,
    /// Area to repaint fast on the next [`Self::tick`] (selection drags: many
    /// pen moves, one repaint per loop turn).
    pending: DirtyRect,
    /// When the last drag frame went out.
    drag_shown: Option<Instant>,
    dry_at: Option<Instant>,
    /// When fading strokes next move on a stage ([`Self::write_stroke`]).
    fade_at: Option<Instant>,
    /// Ink changed since the last [`Self::take_unsaved`].
    changed: bool,
    /// Layers changed (count, order, visibility, current) since the last
    /// [`Self::take_layers_changed`].
    layers_changed: bool,
    /// Ink was replaced or moved while (possibly) on screen: the whole
    /// canvas needs repainting once visible, unless Slint redraws it anyway.
    stale: bool,
    /// How far the page is scrolled (right, down), in panel pixels.
    scroll: (f32, f32),
    /// Page height in panel pixels: the page scrolls vertically within it.
    /// `None` = an endless canvas that pans in every direction.
    page_height: Option<f32>,
    pen_enabled: bool,
    /// The app whose ink this is (`AppDef.id`): apps share the one ink layer,
    /// so each saves and keeps only ink it loaded itself.
    owner: &'static str,
}

fn wet_style_from_env() -> WetStyle {
    match std::env::var("NIB_WET_INK").as_deref() {
        Ok("black") => WetStyle::Black,
        _ => WetStyle::Color,
    }
}

fn dot(p: (f32, f32), r: f32) -> DirtyRect {
    DirtyRect::from_bounds(p.0 - r - 1.0, p.1 - r - 1.0, p.0 + r + 1.0, p.1 + r + 1.0)
}

impl Drawing {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            shadow: vec![Bgrx::WHITE; (width * height) as usize],
            width,
            height,
            canvas: DirtyRect::default(),
            holes: [DirtyRect::default(); 2],
            ink: Ink::new(wet_style_from_env()),
            tool: None,
            heading: Heading::default(),
            selection: None,
            pending: DirtyRect::default(),
            drag_shown: None,
            dry_at: None,
            fade_at: None,
            changed: false,
            layers_changed: false,
            stale: false,
            scroll: (0.0, 0.0),
            page_height: None,
            pen_enabled: true,
            owner: "",
        }
    }

    /// The app whose ink is loaded ("" for none yet).
    pub fn owner(&self) -> &'static str {
        self.owner
    }

    /// Mark the ink just loaded as `app`'s.
    pub fn set_owner(&mut self, app: &'static str) {
        self.owner = app;
    }

    /// Replace the ink with a notebook's strokes (page-relative) and layers,
    /// scrolled to the origin. `page_height` bounds vertical scrolling;
    /// `None` = endless in every direction.
    pub fn load(&mut self, strokes: &[StrokeData], layers: &[Layer], current: usize, origin: (f32, f32), page_height: Option<f32>) {
        self.load_scaled(strokes, layers, current, origin, 1.0, page_height);
    }

    /// [`Self::load`] for strokes in other units (a document's page points):
    /// each is placed at `origin + p * scale`.
    pub fn load_scaled(
        &mut self,
        strokes: &[StrokeData],
        layers: &[Layer],
        current: usize,
        origin: (f32, f32),
        scale: f32,
        page_height: Option<f32>,
    ) {
        self.ink.replace(strokes, origin, scale);
        self.ink.set_layers(layers, current);
        self.tool = None;
        self.selection = None;
        self.pending = DirtyRect::default();
        self.dry_at = None;
        self.changed = false;
        self.layers_changed = true;
        self.stale = true;
        self.scroll = (0.0, 0.0);
        self.page_height = page_height;
        // On for whoever loads it: the reader turns it off while reading, and
        // the next app to load ink (the map) must not inherit that.
        self.pen_enabled = true;
    }

    /// The ink as page-relative strokes, for saving.
    pub fn export(&self, origin: (f32, f32)) -> Vec<StrokeData> {
        self.ink.export((origin.0 - self.scroll.0, origin.1 - self.scroll.1))
    }

    /// The ink in the units [`Self::load_scaled`] took.
    pub fn export_scaled(&self, origin: (f32, f32), scale: f32) -> Vec<StrokeData> {
        let mut strokes = self.export(origin);
        for p in strokes.iter_mut().flat_map(|s| s.pts.iter_mut()) {
            *p = Pt { x: p.x / scale, y: p.y / scale, r: p.r / scale };
        }
        strokes
    }

    /// Whether the pen inks. Off while a document is being read (annotating
    /// is a mode); ink already there is still shown. Loading ink turns it on.
    pub fn set_pen_enabled(&mut self, enabled: bool) {
        self.pen_enabled = enabled;
    }

    pub fn layers(&self) -> (&[Layer], usize) {
        (self.ink.layers(), self.ink.current_layer())
    }

    /// True once after the layers changed, so the UI can be told.
    pub fn take_layers_changed(&mut self) -> bool {
        std::mem::take(&mut self.layers_changed)
    }

    /// Apply a change from the layer panel.
    pub fn layer_op(&mut self, op: LayerOp, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        self.drop_selection(panel, stride, out);
        let area = match op {
            LayerOp::Add => {
                self.ink.add_layer();
                DirtyRect::default()
            }
            LayerOp::Delete => self.ink.delete_layer(),
            LayerOp::Move(dir) => self.ink.move_layer(dir),
            LayerOp::Pick(i) => {
                self.ink.set_current_layer(i);
                DirtyRect::default()
            }
            LayerOp::ToggleVisible(i) => {
                let visible = self.ink.layers().get(i).is_some_and(|l| l.visible);
                self.ink.set_layer_visible(i, !visible)
            }
            LayerOp::ShowAll(visible) => self.ink.set_all_visible(visible),
            LayerOp::Ask => {
                self.ink.pick_ask_layer();
                DirtyRect::default()
            }
        };
        self.changed = true;
        self.layers_changed = true;
        self.repaint(area, panel, stride, out);
    }

    /// Where ink may go, in panel pixels.
    pub fn canvas(&self) -> DirtyRect {
        self.canvas
    }

    /// The panel position of page point (0, 0), the page's `origin` there
    /// when unscrolled: page coordinates are [`Self::export`]'s.
    pub fn page_offset(&self, origin: (f32, f32)) -> (f32, f32) {
        (origin.0 - self.scroll.0, origin.1 - self.scroll.1)
    }

    /// The pen is down (drawing, erasing, selecting).
    pub fn pen_busy(&self) -> bool {
        self.tool.is_some()
    }

    /// The panel area of the newest stroke (the one just written).
    pub fn last_stroke_area(&self) -> Option<DirtyRect> {
        self.ink.last_area()
    }

    /// Write a whole stroke in page coordinates (see [`Self::page_offset`])
    /// on the current layer, as the pen would: wet and fast now, dried with
    /// the rest of the ink once nothing has been written for [`DRY_DELAY`].
    /// For the Ask brush's reply; never while the pen is down.
    pub fn write_stroke(&mut self, pts: &[Pt], color: Bgrx, origin: (f32, f32), now: Instant, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        if self.tool.is_some() || pts.is_empty() {
            return;
        }
        let (dx, dy) = self.page_offset(origin);
        let pts = pts.iter().map(|p| Pt { x: p.x + dx, y: p.y + dy, r: p.r }).collect();
        let area = self.ink.push_stroke(pts, color, true);
        self.changed = true;
        self.dry_at = Some(now + DRY_DELAY);
        self.fade_at.get_or_insert(now + FADE_STEP);
        self.wet(area, panel, stride, out);
    }

    /// A finger here drags the page rather than the UI.
    pub fn scrollable_at(&self, x: f32, y: f32) -> bool {
        self.canvas.contains(x, y) && !self.in_hole(x, y)
    }

    /// (right, down) in panel pixels.
    pub fn scroll(&self) -> (f32, f32) {
        self.scroll
    }

    /// Scroll by (`dx`, `dy`) panel pixels (positive = content moves left /
    /// up). A page scrolls only vertically and stays within its height; an
    /// endless canvas pans freely. Returns whether anything moved; the canvas
    /// is then repainted on the next [`Self::refresh_if_stale`]. Scrolling
    /// drops the selection.
    pub fn scroll_by(&mut self, dx: f32, dy: f32) -> bool {
        let next = match self.page_height {
            Some(h) => (0.0, (self.scroll.1 + dy).clamp(0.0, (h - self.canvas.h as f32).max(0.0))),
            None => (self.scroll.0 + dx, self.scroll.1 + dy),
        };
        let moved = (next.0 - self.scroll.0, next.1 - self.scroll.1);
        if moved.0.abs() < 0.5 && moved.1.abs() < 0.5 {
            return false;
        }
        self.scroll = next;
        self.selection = None;
        self.ink.translate(-moved.0, -moved.1);
        self.stale = true;
        true
    }

    /// True once when ink has changed and the pen is done with it (up and
    /// dried), i.e. a good moment to save; with `force`, whenever it changed.
    pub fn take_unsaved(&mut self, force: bool) -> bool {
        let ready = self.changed && (force || (self.tool.is_none() && self.dry_at.is_none()));
        if ready {
            self.changed = false;
        }
        ready
    }

    /// Slint just redrew `rect`; if that covers the canvas, ink is current.
    pub fn redrawn(&mut self, rect: DirtyRect) {
        if self.stale && !self.canvas.is_empty() && rect.intersect(self.canvas) == self.canvas {
            self.stale = false;
        }
    }

    /// Repaint the whole canvas if loaded or scrolled ink has not been shown.
    pub fn refresh_if_stale(&mut self, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        if self.stale && !self.canvas.is_empty() {
            self.stale = false;
            self.repaint(self.canvas, panel, stride, out);
        }
    }

    /// Slint's render target (row stride = panel width).
    pub fn shadow_mut(&mut self) -> (&mut [Bgrx], usize) {
        (&mut self.shadow, self.width as usize)
    }

    /// Where ink may go, in panel pixels. Ink is clipped to it.
    pub fn set_canvas(&mut self, canvas: DirtyRect) {
        self.canvas = canvas.intersect(DirtyRect::new(0, 0, self.width, self.height));
    }

    /// Chrome drawn over the canvas (the tool strip and its flyout): no ink
    /// there. An empty rect is no hole.
    pub fn set_holes(&mut self, holes: [DirtyRect; 2]) {
        self.holes = holes;
    }

    /// The select tool is (`Some`) or isn't chosen. Leaving it drops the
    /// selection and repaints its frame away.
    pub fn set_select_tool(&mut self, mode: Option<SelectMode>, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        if mode.is_none() && self.tool.is_none() {
            self.drop_selection(panel, stride, out);
        }
    }

    #[cfg(test)]
    pub fn has_selection(&self) -> bool {
        self.selection.is_some()
    }

    fn drop_selection(&mut self, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        if let Some(sel) = self.selection.take() {
            self.repaint(sel.overlay_area().union(self.ink.area(sel.range)), panel, stride, out);
        }
    }

    fn in_hole(&self, x: f32, y: f32) -> bool {
        self.holes.iter().any(|h| h.contains(x, y))
    }

    /// `area` clipped to the canvas, minus the holes.
    fn inkable(&self, area: DirtyRect) -> Vec<DirtyRect> {
        let mut pieces = vec![area.intersect(self.canvas)];
        for hole in self.holes.iter().filter(|h| !h.is_empty()) {
            pieces = pieces.iter().flat_map(|p| p.subtract(*hole)).filter(|p| !p.is_empty()).collect();
        }
        pieces.retain(|p| !p.is_empty());
        pieces
    }

    /// Paint ink and the tool overlays into `area`, clipped to the canvas and
    /// around the holes.
    fn paint_ink(&self, panel: &mut [Bgrx], stride: usize, area: DirtyRect) {
        for piece in self.inkable(area) {
            self.ink.paint(panel, stride, piece);
            self.paint_overlay(panel, stride, piece);
        }
    }

    /// The eraser's trail, the lasso and the selection frame.
    fn paint_overlay(&self, panel: &mut [Bgrx], stride: usize, clip: DirtyRect) {
        match &self.tool {
            Some(Tool::Eraser { r, trail, .. }) => {
                for &(x, y) in trail {
                    ink::stipple(panel, stride, clip, Pt { x, y, r: *r }, INK_BLACK);
                }
            }
            Some(Tool::Lasso { pts, .. }) => {
                let line: Vec<Pt> = pts.iter().map(|&(x, y)| Pt { x, y, r: LASSO_R }).collect();
                ink::polyline(panel, stride, clip, &line, INK_BLACK);
            }
            _ => {}
        }
        if let Some(sel) = &self.selection {
            sel.paint(panel, stride, clip);
        }
    }

    /// Copy UI pixels for `rect` into the panel and draw ink over them.
    pub fn compose(&self, panel: &mut [Bgrx], stride: usize, rect: DirtyRect) {
        let rect = rect.intersect(DirtyRect::new(0, 0, self.width, self.height));
        let (x0, x1) = (rect.x as usize, rect.right() as usize);
        for y in rect.y as usize..rect.bottom() as usize {
            let src = &self.shadow[y * self.width as usize..][x0..x1];
            panel[y * stride..][x0..x1].copy_from_slice(src);
        }
        self.paint_ink(panel, stride, rect);
    }

    /// Pen touched the glass. Ignored outside the canvas and on chrome.
    /// `eraser_end` is the pen's back end; the eraser tool works the same.
    pub fn pen_down(&mut self, p: (f32, f32, f32), tip: Tip, eraser_end: bool, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        if !self.pen_enabled || !self.canvas.contains(p.0, p.1) || self.in_hole(p.0, p.1) {
            return;
        }
        let at = (p.0, p.1);
        self.dry_at = None;
        let select = if eraser_end || tip.eraser { None } else { tip.select };
        // Grabbing the selection?
        if select.is_some()
            && let Some(sel) = &self.selection
            && let Some(grab) = sel.grab(at)
        {
            self.tool = Some(Tool::Drag { grab, from: at, t0: sel.t, area: DirtyRect::default() });
            self.drag_shown = None;
            return;
        }
        self.drop_selection(panel, stride, out);
        if select.is_none() {
            self.show_current_layer(panel, stride, out);
        }
        if let Some(mode) = select {
            self.tool = Some(Tool::Lasso { mode, pts: vec![at], area: dot(at, LASSO_R) });
            self.wet(dot(at, LASSO_R), panel, stride, out);
        } else if eraser_end || tip.eraser {
            let r = tip.eraser_radius();
            self.tool = Some(Tool::Eraser { r, trail: vec![at], area: dot(at, r) });
            self.wet(dot(at, r), panel, stride, out);
        } else {
            self.changed = true;
            self.tool = Some(Tool::Pen(tip));
            self.heading = Heading { at, doubled: (0.0, 0.0) };
            let area = self.ink.begin_stroke(Pt { x: p.0, y: p.1, r: tip.radius(p.2) }, tip.color, tip.brush.highlight);
            self.wet_tail(area, panel, stride, out);
        }
    }

    /// Inking (or erasing) a hidden layer would do nothing visible: show it.
    fn show_current_layer(&mut self, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        let current = self.ink.current_layer();
        if !self.ink.layers()[current].visible {
            let area = self.ink.set_layer_visible(current, true);
            self.layers_changed = true;
            self.changed = true;
            self.repaint(area, panel, stride, out);
        }
    }

    pub fn pen_move(&mut self, p: (f32, f32, f32), panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        let at = (p.0, p.1);
        if let Some(Tool::Pen(tip)) = &self.tool {
            let tip = *tip;
            let r = match tip.brush.nib {
                Some(nib) => tip.nib_radius(nib, self.steer(p.0, p.1)),
                None => tip.radius(p.2),
            };
            let area = self.ink.extend(Pt { x: p.0, y: p.1, r });
            return self.wet_tail(area, panel, stride, out);
        }
        if matches!(self.tool, Some(Tool::Drag { .. })) {
            return self.drag(at);
        }
        // Overlay tools: grow the trail or lasso, then draw the new bit.
        let fresh = match &mut self.tool {
            Some(Tool::Eraser { r, trail, area }) => {
                // Trail points every half radius, so the cut is continuous.
                let r = *r;
                let last = *trail.last().unwrap_or(&at);
                let len = (at.0 - last.0).hypot(at.1 - last.1);
                let n = (len / (r * 0.5)).ceil() as usize;
                let mut fresh = DirtyRect::default();
                for i in 1..=n {
                    let t = i as f32 / n as f32;
                    let q = (last.0 + (at.0 - last.0) * t, last.1 + (at.1 - last.1) * t);
                    trail.push(q);
                    fresh = fresh.union(dot(q, r));
                }
                *area = area.union(fresh);
                fresh
            }
            Some(Tool::Lasso { pts, area, .. }) => {
                let last = *pts.last().unwrap_or(&at);
                pts.push(at);
                let seg = dot(last, LASSO_R).union(dot(at, LASSO_R));
                *area = area.union(seg);
                seg
            }
            _ => return,
        };
        if !fresh.is_empty() {
            self.wet(fresh, panel, stride, out);
        }
    }

    /// Move the grabbed selection with the pen at `at`. The repaint waits
    /// for [`Self::tick`], so a burst of pen moves costs one frame.
    fn drag(&mut self, at: (f32, f32)) {
        let (Some(Tool::Drag { grab, from, t0, area }), Some(sel)) = (&mut self.tool, &mut self.selection) else { return };
        let before = sel.overlay_area().union(self.ink.area(sel.range.clone()));
        sel.t = sel.dragged(*grab, *t0, *from, at);
        let mut moved = before;
        for (i, pts) in sel.range.clone().zip(sel.points()) {
            moved = moved.union(self.ink.set_points(i, pts));
        }
        moved = moved.union(sel.overlay_area());
        *area = area.union(moved);
        self.pending = self.pending.union(moved);
        self.changed = true;
    }

    /// Update the nib heading with the pen now at (`x`, `y`) and return it.
    /// Tiny moves are skipped, so digitiser jitter doesn't flip the width.
    fn steer(&mut self, x: f32, y: f32) -> (f32, f32) {
        let h = &mut self.heading;
        let (dx, dy) = (x - h.at.0, y - h.at.1);
        let len = dx.hypot(dy);
        if len >= NIB_SAMPLE {
            let (c, s) = (dx / len, dy / len);
            // Doubled angle: (cos 2θ, sin 2θ).
            let d = (c * c - s * s, 2.0 * c * s);
            h.doubled = if h.doubled == (0.0, 0.0) {
                d
            } else {
                (h.doubled.0 + (d.0 - h.doubled.0) * NIB_SMOOTHING, h.doubled.1 + (d.1 - h.doubled.1) * NIB_SMOOTHING)
            };
            h.at = (x, y);
        }
        h.doubled
    }

    pub fn pen_up(&mut self, now: Instant, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        match self.tool.take() {
            Some(Tool::Pen(_)) => self.dry_at = Some(now + DRY_DELAY),
            Some(Tool::Eraser { r, trail, area }) => {
                // Cut everything under the trail, then one quality refresh
                // that also wipes the trail itself.
                let mut cut = area;
                for (x, y) in trail {
                    cut = cut.union(self.ink.erase_at(x, y, r));
                }
                self.changed = true;
                self.repaint(cut, panel, stride, out);
            }
            Some(Tool::Lasso { mode, pts, area }) => {
                let range = self.ink.select_lasso(&pts, mode == SelectMode::Area);
                let mut shown = area;
                if !range.is_empty() {
                    let orig = range.clone().map(|i| self.ink.points(i).to_vec()).collect();
                    let sel = Selection::new(range, orig);
                    shown = shown.union(sel.overlay_area());
                    self.selection = Some(sel);
                    // Cutting splits strokes: the ink changed even unmoved.
                    self.changed |= mode == SelectMode::Area;
                }
                self.repaint(shown, panel, stride, out);
            }
            Some(Tool::Drag { area, .. }) => {
                // Fast frames of moving ink ghost badly; a flashing refresh
                // of just the dragged area clears them (as after a scroll).
                self.pending = DirtyRect::default();
                let area = area.intersect(self.canvas);
                if !area.is_empty() {
                    self.compose(panel, stride, area);
                    out.push((area, Refresh::Full));
                }
            }
            None => {}
        }
    }

    /// When [`Self::tick`] next has work to do.
    pub fn deadline(&self) -> Option<Instant> {
        let frame = self.drag_shown.filter(|_| !self.pending.is_empty()).map(|t| t + DRAG_FRAME);
        [self.dry_at, frame, self.fade_at].into_iter().flatten().min()
    }

    /// Once per loop turn: repaint a dragged selection (fast), and dry wet
    /// ink once its delay has passed.
    pub fn tick(&mut self, now: Instant, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        let due = self.drag_shown.is_none_or(|t| now >= t + DRAG_FRAME);
        if due && !self.pending.is_empty() {
            let pending = std::mem::take(&mut self.pending).intersect(self.canvas);
            self.drag_shown = Some(now);
            if !pending.is_empty() {
                self.compose(panel, stride, pending);
                out.push((pending, Refresh::Fast));
            }
        }
        if self.fade_at.is_some_and(|t| t <= now) {
            let (area, more) = self.ink.advance_fade();
            self.fade_at = more.then_some(now + FADE_STEP);
            self.wet(area, panel, stride, out);
        }
        if self.dry_at.is_some_and(|t| t <= now) {
            self.dry_at = None;
            self.fade_at = None;
            let area = self.ink.dry();
            self.repaint(area, panel, stride, out);
        }
    }

    /// Redraw `area` (ink and overlays over the UI) and push it fast: an
    /// overlay tool's trail or lasso grew.
    fn wet(&self, area: DirtyRect, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        for piece in self.inkable(area) {
            self.compose(panel, stride, piece);
            out.push((piece, Refresh::Fast));
        }
    }

    /// The pen stroke grew by `area`: draw just its new segment onto the
    /// panel and push it fast. The cost stays the same however much ink the
    /// page has. Where a higher layer's ink is in the way, the area is
    /// redrawn whole instead, so the new ink goes under it.
    fn wet_tail(&self, area: DirtyRect, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        if self.ink.ink_above(area) {
            return self.wet(area, panel, stride, out);
        }
        for piece in self.inkable(area) {
            self.ink.paint_tail(panel, stride, piece);
            out.push((piece, Refresh::Fast));
        }
    }

    fn repaint(&self, area: DirtyRect, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        let area = area.intersect(self.canvas);
        if !area.is_empty() {
            self.compose(panel, stride, area);
            // Colour waveforms only where there is colour.
            out.extend(refresh::split(panel, stride, area));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: usize = 100;

    fn setup() -> (Drawing, Vec<Bgrx>) {
        let mut d = Drawing::new(S as u32, S as u32);
        d.set_canvas(DirtyRect::new(10, 10, 80, 80));
        (d, vec![Bgrx::WHITE; S * S])
    }

    /// A full panel-sized page of handwriting: 40 lines of 12 cursive words,
    /// each a 200-point stroke.
    fn full_page() -> (Drawing, Vec<Bgrx>) {
        let (w, h) = (1620usize, 2160usize);
        let mut d = Drawing::new(w as u32, h as u32);
        d.set_canvas(DirtyRect::new(0, 0, w as u32, h as u32));
        let mut strokes = Vec::new();
        for line in 0..40 {
            for word in 0..12 {
                let (x0, y0) = (60.0 + word as f32 * 125.0, 80.0 + line as f32 * 50.0);
                let pts = (0..200)
                    .map(|i| {
                        let t = i as f32 / 200.0;
                        Pt { x: x0 + t * 110.0 + 8.0 * (t * 40.0).cos(), y: y0 + 14.0 * (t * 40.0).sin(), r: 2.5 }
                    })
                    .collect();
                strokes.push(StrokeData { color: INK_BLACK, pts, layer: 0, highlight: false, halo: false });
            }
        }
        d.load(&strokes, &[Layer::default()], 0, (0.0, 0.0), None);
        (d, vec![Bgrx::WHITE; w * h])
    }

    /// Time a long stroke written across a full page (run with --ignored
    /// --nocapture; build with --release to judge the device, ~5x slower).
    #[test]
    #[ignore]
    fn bench_writing_on_a_full_page() {
        let (mut d, mut px) = full_page();
        // NIB_BENCH_INK=<file.ink>: a real notebook instead.
        if let Ok(path) = std::env::var("NIB_BENCH_INK") {
            let nb = crate::apps::notebook::decode(&std::fs::read(path).unwrap()).unwrap();
            let pts: usize = nb.strokes.iter().map(|s| s.pts.len()).sum();
            eprintln!("{} strokes, {pts} points", nb.strokes.len());
            d.load(&nb.strokes, &nb.layers, nb.current_layer, (0.0, 0.0), None);
        }
        let mut out = Vec::new();
        let n = 600;
        let t = Instant::now();
        d.pen_down((100.0, 1000.0, 0.5), Tip::pen(INK_BLACK), false, &mut px, 1620, &mut out);
        for i in 1..n {
            let t = i as f32 / n as f32;
            d.pen_move((100.0 + t * 1400.0 + 10.0 * (t * 120.0).cos(), 1000.0 + 20.0 * (t * 120.0).sin(), 0.5), &mut px, 1620, &mut out);
        }
        let el = t.elapsed();
        eprintln!("{n} pen moves: {el:?} ({:?} each)", el / n);
        let t = Instant::now();
        d.compose(&mut px, 1620, DirtyRect::new(0, 0, 1620, 2160));
        eprintln!("full repaint: {:?}", t.elapsed());
    }

    #[test]
    fn stroke_is_fast_then_dries_in_colour() {
        let (mut d, mut px) = setup();
        let mut out = Vec::new();
        let red = Bgrx::new(255, 0, 0);
        d.pen_down((20.0, 50.0, 0.5), Tip::pen(red), false, &mut px, S, &mut out);
        d.pen_move((60.0, 50.0, 0.5), &mut px, S, &mut out);
        assert!(out.iter().all(|&(_, r)| r == Refresh::Fast));
        assert_eq!(px[50 * S + 40], red, "wet ink is drawn in its colour");

        let t = Instant::now();
        d.pen_up(t, &mut px, S, &mut out);
        out.clear();
        d.tick(t, &mut px, S, &mut out);
        assert!(out.is_empty(), "not dry before the delay");
        d.tick(t + DRY_DELAY, &mut px, S, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].1, Refresh::Color);
        assert_eq!(px[50 * S + 40], red);
    }

    #[test]
    fn writing_over_a_highlight_does_not_darken_it() {
        let (mut d, mut px) = setup();
        let mut out = Vec::new();
        let yellow = Bgrx::new(255, 220, 0);
        let marker = Tip { brush: BRUSHES[5], ..Tip::pen(yellow) };
        // A highlighter stroke that doubles back, dried.
        d.pen_down((20.0, 50.0, 0.5), marker, false, &mut px, S, &mut out);
        for x in [70.0, 25.0, 65.0] {
            d.pen_move((x, 50.0, 0.5), &mut px, S, &mut out);
        }
        let t = Instant::now();
        d.pen_up(t, &mut px, S, &mut out);
        d.tick(t + DRY_DELAY, &mut px, S, &mut out);
        let tint = px[50 * S + 45];
        assert!(tint != Bgrx::WHITE && tint.r == 255, "dry highlight is a tint: {tint:?}");
        // A pen line through it: the highlight beside the line keeps its tint.
        d.pen_down((45.0, 30.0, 0.5), Tip::pen(Bgrx::new(0, 0, 0)), false, &mut px, S, &mut out);
        d.pen_move((46.0, 70.0, 0.5), &mut px, S, &mut out);
        assert_eq!(px[52 * S + 52], tint, "not multiplied again by the wet pen");
        assert_eq!(px[50 * S + 45], Bgrx::new(0, 0, 0), "the pen line is on top");
    }

    #[test]
    fn pen_outside_canvas_is_ignored() {
        let (mut d, mut px) = setup();
        let mut out = Vec::new();
        d.pen_down((5.0, 5.0, 0.5), Tip::pen(Bgrx::WHITE), false, &mut px, S, &mut out);
        d.pen_move((50.0, 50.0, 0.5), &mut px, S, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn ink_never_covers_the_hole() {
        let (mut d, mut px) = setup();
        let mut out = Vec::new();
        d.set_holes([DirtyRect::new(40, 40, 20, 20), DirtyRect::default()]);
        let black = Bgrx::new(0, 0, 0);
        d.pen_down((45.0, 45.0, 1.0), Tip::pen(black), false, &mut px, S, &mut out);
        assert!(out.is_empty(), "pen down on chrome does nothing");
        d.pen_down((20.0, 50.0, 1.0), Tip::pen(black), false, &mut px, S, &mut out);
        d.pen_move((80.0, 50.0, 1.0), &mut px, S, &mut out);
        assert_eq!(px[50 * S + 30], black);
        assert_eq!(px[50 * S + 50], Bgrx::WHITE, "stroke passes under the hole");
        assert_eq!(px[50 * S + 70], black);
    }

    #[test]
    fn brushes_and_sizes_change_width() {
        let thin = Tip { size: 0.6, ..Tip::pen(Bgrx::WHITE) };
        let marker = Tip { brush: BRUSHES[2], ..Tip::pen(Bgrx::WHITE) };
        assert!(thin.radius(0.5) < Tip::pen(Bgrx::WHITE).radius(0.5));
        assert_eq!(marker.radius(0.1), marker.radius(0.9), "marker ignores pressure");
    }

    #[test]
    fn scrolling_moves_ink_and_round_trips() {
        let (mut d, mut px) = setup();
        let mut out = Vec::new();
        d.load(&[], &[Layer::default()], 0, (10.0, 10.0), Some(100.0));
        d.pen_down((20.0, 80.0, 0.5), Tip::pen(Bgrx::new(0, 0, 0)), false, &mut px, S, &mut out);
        d.pen_up(Instant::now(), &mut px, S, &mut out);
        assert!(d.scroll_by(30.0, 50.0), "page is 100 tall, canvas 80: can scroll 20");
        assert_eq!(d.scroll(), (0.0, 20.0), "pages never scroll sideways");
        assert!(!d.scroll_by(0.0, 5.0), "already at the bottom");
        let saved = d.export((10.0, 10.0));
        assert_eq!(saved[0].pts[0].y, 70.0, "saved in page coordinates, unaffected by scroll");
        assert!(d.scroll_by(0.0, -100.0));
        assert_eq!(d.scroll(), (0.0, 0.0));
    }

    #[test]
    fn scaled_ink_round_trips_and_the_pen_can_be_off() {
        let (mut d, mut px) = setup();
        let mut out = Vec::new();
        let page = [StrokeData { color: Bgrx::new(0, 0, 0), pts: vec![Pt { x: 10.0, y: 20.0, r: 1.0 }], layer: 0, highlight: false, halo: false }];
        d.load_scaled(&page, &[Layer::default()], 0, (10.0, 10.0), 2.0, Some(80.0));
        let back = d.export_scaled((10.0, 10.0), 2.0);
        assert_eq!(back[0].pts[0], Pt { x: 10.0, y: 20.0, r: 1.0 }, "page units in, page units out");
        d.set_pen_enabled(false);
        d.pen_down((50.0, 50.0, 0.5), Tip::pen(Bgrx::new(0, 0, 0)), false, &mut px, S, &mut out);
        assert!(out.is_empty() && d.export((0.0, 0.0)).len() == 1, "the pen does nothing while off");
        // Ink loaded next (another app's) has the pen on again.
        d.load(&[], &[Layer::default()], 0, (10.0, 10.0), None);
        d.pen_down((50.0, 50.0, 0.5), Tip::pen(Bgrx::new(0, 0, 0)), false, &mut px, S, &mut out);
        assert!(!out.is_empty(), "loading ink turns the pen back on");
    }

    #[test]
    fn endless_canvas_pans_every_way() {
        let (mut d, mut px) = setup();
        let mut out = Vec::new();
        d.load(&[], &[Layer::default()], 0, (10.0, 10.0), None);
        assert!(d.scroll_by(-40.0, -30.0), "up and left of the start");
        assert_eq!(d.scroll(), (-40.0, -30.0));
        // Drawn on screen at (20, 20): page position (10 - 40, 10 - 30).
        d.pen_down((20.0, 20.0, 0.5), Tip::pen(Bgrx::new(0, 0, 0)), false, &mut px, S, &mut out);
        d.pen_up(Instant::now(), &mut px, S, &mut out);
        let p = d.export((10.0, 10.0))[0].pts[0];
        assert_eq!((p.x, p.y), (-30.0, -20.0));
        assert!(d.scroll_by(500.0, 0.0));
        assert_eq!(d.export((10.0, 10.0))[0].pts[0].x, -30.0, "panning never moves saved ink");
    }

    #[test]
    fn eraser_cuts_a_disc_and_restores_ui_pixels() {
        let (mut d, mut px) = setup();
        let mut out = Vec::new();
        let blue = Bgrx::new(0, 0, 255);
        d.pen_down((15.0, 50.0, 1.0), Tip::pen(blue), false, &mut px, S, &mut out);
        d.pen_move((85.0, 50.0, 1.0), &mut px, S, &mut out);
        d.pen_up(Instant::now(), &mut px, S, &mut out);
        out.clear();
        let eraser = Tip { eraser: true, size: 0.5, ..Tip::pen(blue) };
        d.pen_down((50.0, 50.0, 1.0), eraser, false, &mut px, S, &mut out);
        assert_eq!(d.export((0.0, 0.0)).len(), 1, "nothing is erased while the pen is down");
        assert!(out.iter().all(|&(_, r)| r == Refresh::Fast), "the trail is pushed fast");
        assert_ne!(px[50 * S + 50], blue, "the trail shows over the ink");
        d.pen_up(Instant::now(), &mut px, S, &mut out);
        assert_eq!(px[50 * S + 50], Bgrx::WHITE, "erased under the eraser");
        assert_eq!(px[50 * S + 20], blue, "kept outside it");
        assert_eq!(out.last().unwrap().1, Refresh::Color, "the colour ink beside the hole is redrawn");
        assert_eq!(d.export((0.0, 0.0)).len(), 2, "the stroke was split, not deleted");
    }

    #[test]
    fn calligraphy_width_follows_direction() {
        let nib = Tip { brush: BRUSHES[4], ..Tip::pen(Bgrx::WHITE) };
        let (mut d, mut px) = setup();
        let mut out = Vec::new();
        let mut last_radius = |dx: f32, dy: f32| {
            d.pen_down((40.0, 40.0, 0.5), nib, false, &mut px, S, &mut out);
            for i in 1..=6 {
                d.pen_move((40.0 + dx * i as f32, 40.0 + dy * i as f32, 0.5), &mut px, S, &mut out);
            }
            d.pen_up(Instant::now(), &mut px, S, &mut out);
            d.export((0.0, 0.0)).last().unwrap().pts.last().unwrap().r
        };
        let along = last_radius(3.0, -3.0);
        let across = last_radius(3.0, 3.0);
        let reverse = last_radius(-3.0, -3.0);
        assert!((along - BRUSHES[4].min_radius).abs() < 0.2, "along the nib is thin: {along}");
        assert!((across - BRUSHES[4].max_radius).abs() < 0.2, "across it is broad: {across}");
        assert!((reverse - across).abs() < 0.2, "direction, not sense: {reverse} vs {across}");
    }

    fn line(d: &mut Drawing, px: &mut [Bgrx], from: (f32, f32), to: (f32, f32)) {
        let mut out = Vec::new();
        d.pen_down((from.0, from.1, 0.5), Tip::pen(Bgrx::new(0, 0, 0)), false, px, S, &mut out);
        d.pen_move((to.0, to.1, 0.5), px, S, &mut out);
        d.pen_up(Instant::now(), px, S, &mut out);
    }

    fn lasso(d: &mut Drawing, px: &mut [Bgrx], mode: SelectMode, pts: &[(f32, f32)]) -> Vec<Update> {
        let mut out = Vec::new();
        let tip = Tip { select: Some(mode), ..Tip::pen(Bgrx::WHITE) };
        d.pen_down((pts[0].0, pts[0].1, 0.5), tip, false, px, S, &mut out);
        for p in &pts[1..] {
            d.pen_move((p.0, p.1, 0.5), px, S, &mut out);
        }
        d.pen_up(Instant::now(), px, S, &mut out);
        out
    }

    #[test]
    fn lasso_selects_and_drag_moves() {
        let (mut d, mut px) = setup();
        d.set_canvas(DirtyRect::new(0, 0, 100, 100));
        line(&mut d, &mut px, (20.0, 20.0), (30.0, 20.0));
        line(&mut d, &mut px, (20.0, 80.0), (30.0, 80.0));
        let out = lasso(&mut d, &mut px, SelectMode::Strokes, &[(10.0, 10.0), (40.0, 10.0), (40.0, 30.0), (10.0, 30.0)]);
        assert!(d.has_selection());
        assert!(out.last().is_some_and(|&(_, r)| r != Refresh::Fast), "the frame settles");

        let tip = Tip { select: Some(SelectMode::Strokes), ..Tip::pen(Bgrx::WHITE) };
        let mut out = Vec::new();
        d.pen_down((25.0, 20.0, 0.5), tip, false, &mut px, S, &mut out);
        d.pen_move((25.0, 50.0, 0.5), &mut px, S, &mut out);
        assert!(out.is_empty(), "drag repaints wait for the tick");
        let t = Instant::now();
        d.tick(t, &mut px, S, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].1, Refresh::Fast);
        d.pen_move((25.0, 52.0, 0.5), &mut px, S, &mut out);
        d.tick(t, &mut px, S, &mut out);
        assert_eq!(out.len(), 1, "at most one drag frame per DRAG_FRAME");
        assert_eq!(d.deadline(), Some(t + DRAG_FRAME), "the loop wakes for the next one");
        d.pen_move((25.0, 50.0, 0.5), &mut px, S, &mut out);
        d.pen_up(Instant::now(), &mut px, S, &mut out);
        assert_eq!(out.last().unwrap().1, Refresh::Full, "a drag settles with a flash");
        assert_eq!(d.deadline(), None);
        let ys: Vec<f32> = d.export((0.0, 0.0)).iter().map(|s| s.pts[0].y).collect();
        assert!(ys.contains(&50.0) && ys.contains(&80.0), "only the selected stroke moved: {ys:?}");
        assert_eq!(px[50 * S + 25], Bgrx::new(0, 0, 0));

        // Pen down away from it drops the selection.
        lasso(&mut d, &mut px, SelectMode::Strokes, &[(90.0, 90.0), (95.0, 95.0)]);
        assert!(!d.has_selection());
    }

    #[test]
    fn layers_hide_and_only_the_current_one_is_inked() {
        let (mut d, mut px) = setup();
        let mut out = Vec::new();
        line(&mut d, &mut px, (20.0, 30.0), (60.0, 30.0));
        d.layer_op(LayerOp::Add, &mut px, S, &mut out);
        assert_eq!(d.layers().1, 1, "a new layer becomes current");
        line(&mut d, &mut px, (20.0, 60.0), (60.0, 60.0));
        assert_eq!(d.export((0.0, 0.0)).iter().map(|s| s.layer).collect::<Vec<_>>(), vec![0, 1]);

        d.layer_op(LayerOp::ToggleVisible(0), &mut px, S, &mut out);
        assert_eq!(px[30 * S + 40], Bgrx::WHITE, "hidden layer is gone from the page");
        assert_eq!(px[60 * S + 40], Bgrx::new(0, 0, 0));
        assert!(d.take_layers_changed());

        // Drawing on a hidden layer shows it again.
        d.layer_op(LayerOp::Pick(0), &mut px, S, &mut out);
        line(&mut d, &mut px, (20.0, 45.0), (60.0, 45.0));
        assert!(d.layers().0[0].visible);
        assert_eq!(px[30 * S + 40], Bgrx::new(0, 0, 0));
    }
}
