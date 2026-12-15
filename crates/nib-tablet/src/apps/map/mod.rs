//! The Maps app: story maps (`*.map`) in the style of an old atlas. The pen
//! paints land on the sea (the coast and its ripples follow), scatters
//! mountains, hills, forest, swamp and grass over it, and stamps towns,
//! cities and castles; rivers, roads and names are inked on top with the
//! last brush, the pen. The eraser (the strip's cell, or the pen's end) does
//! the opposite of the brush: Sea for Land, smoothing for the rough coast,
//! Clear for the symbols, erasing ink for the pen. The format
//! and the drawing are nib-render's `map.rs`; the UI is `ui/apps/map/`
//! (`MapUi`).
//!
//! A map has no edges: the land is kept in chunks and grows wherever it is
//! painted. With the strip's Move cell on, a finger drags the map (the
//! shell's fast scroll frames, then a flash), and the zoom cell picks 25 to
//! 200 %. The map is drawn in [`TILE`]-pixel tiles at the zoom, kept until
//! something on them changes, so a drag draws only the tiles coming into
//! view. The tiles in view are copied into a canvas-sized buffer, shown by
//! Slint as horizontal bands of [`BAND`] pixels under the ink layer, which
//! pans and zooms with it (endless, scaled: `Drawing::load_scaled`). While the pen
//! paints, each loop turn draws what changed as a sketch (the coast and each
//! symbol's outline, no ripples or shading) straight into the frame Slint
//! last drew, composes the ink over it and sends it out with the fast
//! waveform (AGENTS.md rule 9). On pen-up it dries: what the stroke touched
//! is drawn in full, the bands it touched are replaced, and Slint's redraw of
//! them goes out as one flashing refresh of that area (`AppCx::flash`),
//! which clears the ghosts the fast frames left. The pen tool and the eraser are the shell's ink layer, loaded with
//! the map's strokes.

use std::collections::HashMap;
use std::fs;
use std::io::{self, ErrorKind};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use slint::{ComponentHandle as _, Global as _, Model as _};

pub use nib_render::map::{Bounds, Brush, Detail, MAP_EXT, Map, Symbol};

use crate::app::{AppWindow, BrushRow, MapUi};
use crate::apps::{App, AppCx, AppDef, Card, FileType, Launch, NewKind, PreviewCx};
use crate::display::InputEvent;
use crate::drawing::{BRUSHES, LayerOp, Tip};
use crate::geom::DirtyRect;
use crate::library_ui::LibraryUi;
use crate::pixel::Bgrx;
use crate::previews::{Preview, PreviewKey, SIZE};
use crate::refresh::Refresh;
use crate::store::{Item, Library};
use crate::touch::Surface;

pub static APP: AppDef = AppDef {
    id: "map",
    name: "Maps",
    icon: "map",
    file_types: &[FileType { ext: MAP_EXT, label: "Map", icon: "map", mode: "edit", card: Card::Page, badge: false }],
    new_kinds: &[NewKind { id: "map", label: "Map", icon: "map" }],
    preview,
    make,
    start,
};

/// The map's bands, panel pixels (`band` in map.slint).
const BAND: u32 = 72;
/// The tiles the map is drawn in, panel pixels.
const TILE: i32 = 256;
/// Tiles kept drawn (256 KiB each).
const TILES_KEPT: usize = 160;
/// The zoom levels (`MapUi.zoom`; `zooms` in map.slint).
pub const ZOOMS: [f32; 4] = [0.25, 0.5, 1.0, 2.0];
/// The zoom a map opens at: 100 %.
const ZOOM_OPEN: usize = 2;
/// The brush's radius at each size (`MapUi.size`), panel pixels.
pub const RADII: [f32; 3] = [36.0, 72.0, 130.0];
/// How thickly the scatter brushes (forest, mountains...) fill at each size:
/// a few trees with the small brush, thick forest with the large one.
const DENSITY: [f32; 3] = [0.55, 1.0, 1.6];
const INK: Bgrx = Bgrx::new(0, 0, 0);
/// The pen's line at each size.
const PEN_SIZES: [f32; 3] = [0.6, 1.0, 1.8];

/// What a brush's eraser does.
fn undo(brush: Brush) -> Brush {
    match brush {
        Brush::Land => Brush::Sea,
        Brush::Sea => Brush::Land,
        Brush::Rough => Brush::Smooth,
        Brush::Smooth => Brush::Rough,
        _ => Brush::Clear,
    }
}

/// The pen's row in the brush flyout: a wavy line.
fn pen_swatch(size: u32) -> slint::Image {
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(size, size);
    let s = size as f32;
    let px = buf.make_mut_slice();
    for x in 0..size {
        let fx = x as f32;
        if fx < s * 0.1 || fx > s * 0.9 {
            continue;
        }
        let cy = s / 2.0 + (fx / s * std::f32::consts::TAU * 1.5).sin() * s * 0.18;
        for y in 0..size {
            if (y as f32 - cy).abs() <= s * 0.04 {
                px[(y * size + x) as usize] = slint::Rgba8Pixel::new(0, 0, 0, 255);
            }
        }
    }
    slint::Image::from_rgba8(buf)
}

// --- Files -------------------------------------------------------------------

/// Map files in the library.
impl Library {
    /// A map; a missing file is a new, empty one.
    pub fn load_map(&self, path: &str) -> io::Result<Map> {
        match fs::read(self.resolve(path)?) {
            Ok(bytes) => nib_render::map::decode(&bytes),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Map::default()),
            Err(e) => Err(e),
        }
    }

    pub fn save_map(&self, path: &str, map: &Map) -> io::Result<()> {
        self.write_atomic(path, &nib_render::map::encode(map))
    }

    /// Create an empty map "Map N" in `folder`, all sea, its coast's noise
    /// its own; returns its path.
    pub fn create_map(&self, folder: &str) -> io::Result<String> {
        let dir = self.resolve(folder)?;
        fs::create_dir_all(&dir)?;
        let n = (1..).find(|n| !dir.join(format!("Map {n}.{MAP_EXT}")).exists()).unwrap_or(1);
        let name = format!("Map {n}.{MAP_EXT}");
        let rel = if folder.is_empty() { name } else { format!("{}/{name}", folder.trim_end_matches('/')) };
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(n, |d| d.subsec_nanos() ^ n);
        self.save_map(&rel, &Map::new(seed))?;
        Ok(rel)
    }
}

/// The whole map with its ink, on white.
fn preview(_: &PreviewCx, item: &Item) -> Preview {
    let path = item.path.clone();
    Preview::Kept {
        key: PreviewKey { modified: item.modified, variant: item.size },
        render: Box::new(move |lib| {
            let image = nib_render::map::preview(&lib.load_map(&path).unwrap_or_default(), SIZE);
            let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(image.width, image.height);
            for (out, p) in buf.make_mut_slice().iter_mut().zip(image.data.chunks_exact(3)) {
                *out = slint::Rgba8Pixel::new(p[0], p[1], p[2], 255);
            }
            buf
        }),
    }
}

/// New map: made and opened straight away (through the UI, which has the
/// library).
fn make(ui: &AppWindow, _kind: &str, folder: &str) {
    MapUi::get(ui).invoke_new_map(folder.into());
}

fn start(ui: &AppWindow, library: &Rc<LibraryUi>) -> Box<dyn App> {
    let g = MapUi::get(ui);
    let rows: Vec<BrushRow> = Brush::ALL
        .iter()
        .map(|&b| {
            let (w, h, data) = nib_render::map::swatch(b, 80);
            let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(w, h);
            buf.make_mut_bytes().copy_from_slice(&data);
            BrushRow { name: b.name().into(), image: slint::Image::from_rgba8(buf) }
        })
        .chain([BrushRow { name: "Pen".into(), image: pen_swatch(80) }])
        .collect();
    g.set_brushes(Rc::new(slint::VecModel::from(rows)).into());
    let (weak, lib) = (ui.as_weak(), library.clone());
    g.on_new_map(move |folder| {
        let Some(ui) = weak.upgrade() else { return };
        match lib.library().create_map(&folder) {
            Ok(path) => {
                lib.refresh(&ui);
                lib.launch(&ui, APP.id, Launch::File(path));
            }
            Err(e) => eprintln!("nib-tablet: could not create a map in {folder:?}: {e}"),
        }
    });
    let layer_ops: Rc<RefCell<Vec<LayerOp>>> = Rc::default();
    let q = layer_ops.clone();
    g.on_layer_op(move |op, i| {
        if let Some(op) = crate::apps::layer_op(&op, i) {
            q.borrow_mut().push(op);
        }
    });
    Box::new(MapApp { layer_ops, ..MapApp::default() })
}

// --- The running app -----------------------------------------------------------

/// The map drawn at one zoom, tile by tile: tile (`tx`, `ty`) is the map's
/// (`tx`, `ty`) * [`TILE`] / scale onwards.
#[derive(Default)]
struct Tiles {
    drawn: HashMap<(i32, i32), (Vec<Bgrx>, u64)>,
    clock: u64,
}

impl Tiles {
    /// Tile `t`, drawn if it isn't; the least recently used goes when there
    /// are too many.
    fn get(&mut self, map: &Map, scale: f32, t: (i32, i32)) -> &[Bgrx] {
        self.clock += 1;
        if !self.drawn.contains_key(&t) {
            if self.drawn.len() >= TILES_KEPT
                && let Some(old) = self.drawn.iter().min_by_key(|(_, v)| v.1).map(|(k, _)| *k)
            {
                self.drawn.remove(&old);
            }
            let mut px = vec![Bgrx::WHITE; (TILE * TILE) as usize];
            let origin = (-(t.0 * TILE) as f32, -(t.1 * TILE) as f32);
            nib_render::map::paint(map, &mut px, TILE as usize, origin, scale, DirtyRect::new(0, 0, TILE as u32, TILE as u32), Detail::Full);
            self.drawn.insert(t, (px, 0));
        }
        let tile = self.drawn.get_mut(&t).expect("drawn above");
        tile.1 = self.clock;
        &tile.0
    }

    /// Drop the tiles over `b` (map units): drawn again when next in view.
    fn forget(&mut self, b: Bounds, scale: f32) {
        let tiles = |lo: f32, hi: f32| (lo * scale).div_euclid(TILE as f32) as i32..=(hi * scale).div_euclid(TILE as f32) as i32;
        let (xs, ys) = (tiles(b.0, b.2), tiles(b.1, b.3));
        self.drawn.retain(|t, _| !(xs.contains(&t.0) && ys.contains(&t.1)));
    }
}

/// The map open.
struct Open {
    path: String,
    map: Map,
    /// An index into [`ZOOMS`].
    zoom: usize,
    /// Where the map's (0, 0) was on the panel when the ink was loaded,
    /// unscrolled; it has since moved with the ink (`Drawing::page_offset`).
    anchor: (f32, f32),
    tiles: Tiles,
    /// The map in view (no ink), canvas pixels.
    view: Vec<Bgrx>,
    w: u32,
    h: u32,
    /// Where the map's (0, 0) is in `view`; `None` = `view` needs building.
    at: Option<(i32, i32)>,
    bands: Rc<slint::VecModel<slint::Image>>,
    /// Changed, not drawn yet (map units).
    changed: Option<Bounds>,
    /// Sketched since it was last drawn in full (map units).
    pending: Option<Bounds>,
    /// The pen lifted: draw what was sketched in full.
    settle: bool,
    /// Changed since the last save.
    unsaved: bool,
}

#[derive(Default)]
pub struct MapApp {
    open: Option<Open>,
    /// Painting: with what, and where the pen last was (map units).
    painting: Option<(Brush, f32, f32)>,
    /// The pen is down on the ink layer (pen or eraser).
    inking: bool,
    /// From the layer flyout, applied on the next frame.
    layer_ops: Rc<RefCell<Vec<LayerOp>>>,
}

/// Band `i` of the map as an image.
fn band(px: &[Bgrx], w: u32, h: u32, i: u32) -> slint::Image {
    let y0 = i * BAND;
    let bh = BAND.min(h - y0);
    let mut buf = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(w, bh);
    let rows = &px[(y0 * w) as usize..((y0 + bh) * w) as usize];
    for (out, p) in buf.make_mut_slice().iter_mut().zip(rows) {
        *out = slint::Rgb8Pixel::new(p.r, p.g, p.b);
    }
    slint::Image::from_rgb8(buf)
}

/// The brush the strip has (`None`: the pen), whether the eraser is on, and
/// the size (0 to 2).
fn tool(ui: &AppWindow) -> (Option<Brush>, bool, usize) {
    let g = MapUi::get(ui);
    let brush = Brush::ALL.get(g.get_brush().max(0) as usize).copied();
    (brush, g.get_erasing(), (g.get_size().max(0) as usize).min(RADII.len() - 1))
}

/// `a` grown to take in `b`.
fn union(a: Option<Bounds>, b: Bounds) -> Bounds {
    a.map_or(b, |a| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
}

/// A disc as bounds.
fn disc(x: f32, y: f32, r: f32) -> Bounds {
    (x - r, y - r, x + r, y + r)
}

impl Open {
    fn scale(&self) -> f32 {
        ZOOMS[self.zoom]
    }

    /// Panel (`x`, `y`) on the map.
    fn to_map(&self, cx: &AppCx, x: f32, y: f32) -> (f32, f32) {
        let (px, py) = cx.ink.page_offset(self.anchor);
        ((x - px) / self.scale(), (y - py) / self.scale())
    }

    /// Where the map's (0, 0) is in the canvas now, to the pixel.
    fn offset(&self, cx: &AppCx) -> (i32, i32) {
        let (px, py) = cx.ink.page_offset(self.anchor);
        let (ox, oy) = cx.host.canvas_origin();
        ((px - ox).round() as i32, (py - oy).round() as i32)
    }

    /// Map bounds `b` in the canvas (within it).
    fn on_canvas(&self, b: Bounds) -> DirtyRect {
        let Some((ax, ay)) = self.at else { return DirtyRect::default() };
        let s = self.scale();
        let r = DirtyRect::from_bounds(ax as f32 + b.0 * s - 1.0, ay as f32 + b.1 * s - 1.0, ax as f32 + b.2 * s + 1.0, ay as f32 + b.3 * s + 1.0);
        r.intersect(DirtyRect::new(0, 0, self.w, self.h))
    }

    /// One dab of `brush` at map (`x`, `y`), at strip size `size` (0 to 2)
    /// and zoom `scale`: note what it changed.
    fn dab(&mut self, brush: Brush, x: f32, y: f32, size: usize, scale: f32, layer: u8) {
        let radius = RADII[size] / scale;
        let symbols = |list: Vec<Symbol>| list.iter().map(Symbol::bounds).reduce(|a, b| union(Some(a), b));
        let changed = match brush {
            Brush::Land | Brush::Sea => self.map.paint_land(x, y, radius, brush == Brush::Land).then(|| disc(x, y, radius + nib_render::map::SHORE_REACH)),
            Brush::Rough | Brush::Smooth => self.map.weather(x, y, radius, brush == Brush::Rough).then(|| disc(x, y, radius + nib_render::map::SHORE_REACH)),
            Brush::Clear => symbols(self.map.clear(x, y, radius, layer)),
            b if b.scatter().is_some() => symbols(self.map.scatter(b, x, y, radius, DENSITY[size], layer)),
            b => b.stamp().map(|(kind, size)| {
                let s = Symbol { kind, x, y, size, variant: (x as i32 ^ y as i32) as u8, layer };
                self.map.add(s);
                s.bounds()
            }),
        };
        if let Some(b) = changed {
            self.unsaved = true;
            self.changed = Some(union(self.changed, b));
        }
    }

    /// `rect` (canvas pixels) of `view` from the tiles.
    fn fill(&mut self, rect: DirtyRect) {
        let Some((ax, ay)) = self.at else { return };
        if rect.is_empty() {
            return;
        }
        let scale = self.scale();
        let tiles = |lo: u32, hi: u32, a: i32| (lo as i32 - a).div_euclid(TILE)..=(hi as i32 - 1 - a).div_euclid(TILE);
        for ty in tiles(rect.y, rect.bottom(), ay) {
            for tx in tiles(rect.x, rect.right(), ax) {
                let (x0, y0) = (ax + tx * TILE, ay + ty * TILE);
                let (l, r) = ((rect.x as i32).max(x0), (rect.right() as i32).min(x0 + TILE));
                let (t, b) = ((rect.y as i32).max(y0), (rect.bottom() as i32).min(y0 + TILE));
                let tile = self.tiles.get(&self.map, scale, (tx, ty));
                for y in t..b {
                    let src = ((y - y0) * TILE + (l - x0)) as usize;
                    let dst = (y as u32 * self.w) as usize + l as usize;
                    self.view[dst..dst + (r - l) as usize].copy_from_slice(&tile[src..src + (r - l) as usize]);
                }
            }
        }
    }

    /// Replace the bands over canvas rows `rows` (from `view`); returns the
    /// canvas rows they cover.
    fn replace_bands(&self, top: u32, bottom: u32) -> (u32, u32) {
        let last_band = self.bands.row_count() as u32 - 1;
        let (first, last) = (top / BAND, (bottom.saturating_sub(1) / BAND).min(last_band));
        for i in first..=last {
            self.bands.set_row_data(i as usize, band(&self.view, self.w, self.h, i));
        }
        (first * BAND, ((last + 1) * BAND).min(self.h))
    }

    /// Follow a drag or zoom; sketch what changed and show it fast; once
    /// the pen has lifted, dry it: draw it in full and replace its bands.
    fn draw(&mut self, cx: &mut AppCx) {
        let at = self.offset(cx);
        if self.at != Some(at) {
            // Moved (or new): Slint redraws the bands, the shell refreshes.
            self.at = Some(at);
            let all = DirtyRect::new(0, 0, self.w, self.h);
            self.fill(all);
            self.replace_bands(0, self.h);
        }
        if let Some(b) = self.changed.take() {
            let rect = self.on_canvas(b);
            if !rect.is_empty() {
                let scale = self.scale();
                nib_render::map::paint(&self.map, &mut self.view, self.w as usize, (at.0 as f32, at.1 as f32), scale, rect, Detail::Sketch);
                self.show_fast(cx, rect);
            }
            self.pending = Some(union(self.pending, b));
        }
        if std::mem::take(&mut self.settle)
            && let Some(b) = self.pending.take()
        {
            self.tiles.forget(b, self.scale());
            let rect = self.on_canvas(b);
            if rect.is_empty() {
                return;
            }
            self.fill(rect);
            let (top, bottom) = self.replace_bands(rect.y, rect.bottom());
            // Slint redraws those bands; only `rect` changed on the glass,
            // and it goes out with a flash that clears the fast frames' ghosts.
            let (ox, oy) = cx.host.canvas_origin();
            let (ox, oy) = (ox as u32, oy as u32);
            let area = DirtyRect::new(rect.x + ox, rect.y + oy, rect.w, rect.h);
            cx.flash(area, DirtyRect::new(ox, top + oy, self.w, bottom - top));
        }
    }

    /// `rect` (canvas pixels) into the frame Slint drew (its bands catch up
    /// on pen-up), around the strip and flyout, the ink composed over it,
    /// out fast.
    fn show_fast(&self, cx: &mut AppCx, rect: DirtyRect) {
        let (ox, oy) = cx.host.canvas_origin();
        let (ox, oy) = (ox as u32, oy as u32);
        let on_panel = DirtyRect::new(rect.x + ox, rect.y + oy, rect.w, rect.h).intersect(cx.ink.canvas());
        let mut pieces = vec![on_panel];
        for hole in cx.host.ink_holes().into_iter().filter(|h| !h.is_empty()) {
            pieces = pieces.iter().flat_map(|p| p.subtract(hole)).filter(|p| !p.is_empty()).collect();
        }
        pieces.retain(|p| !p.is_empty());
        let (shadow, stride) = cx.ink.shadow_mut();
        for p in &pieces {
            for y in p.y..p.bottom() {
                let src = ((y - oy) * self.w + (p.x - ox)) as usize;
                let dst = y as usize * stride + p.x as usize;
                shadow[dst..dst + p.w as usize].copy_from_slice(&self.view[src..src + p.w as usize]);
            }
        }
        for p in pieces {
            cx.ink.compose(cx.panel, cx.stride, p);
            cx.updates.push((p, Refresh::Fast));
        }
    }

    /// The ink and its layers from the ink layer into the map.
    fn keep_ink(&mut self, cx: &AppCx) {
        self.map.strokes = cx.ink.export_scaled(self.anchor, self.scale());
        let (layers, current) = cx.ink.layers();
        self.map.layers = layers.to_vec();
        self.map.current_layer = current;
    }

    /// A change from the layer flyout: made to the ink's layers, and
    /// followed by the symbols on them. If that shows or hides any symbol,
    /// the map is drawn again and the page flashes.
    fn layer_op(&mut self, cx: &mut AppCx, op: LayerOp) {
        let shown = |m: &Map| m.symbols.iter().filter(|s| m.shows(s.layer)).map(|s| (s.x.to_bits(), s.y.to_bits(), s.variant)).collect::<Vec<_>>();
        let was = shown(&self.map);
        let (before, before_current) = (cx.ink.layers().0.len(), cx.ink.layers().1);
        cx.ink.layer_op(op, cx.panel, cx.stride, cx.updates);
        let (layers, current) = cx.ink.layers();
        let (layers, current) = (layers.to_vec(), current);
        match op {
            LayerOp::Add if layers.len() > before => self.map.layer_added(current),
            LayerOp::Delete => self.map.layer_deleted(before_current, layers.len() < before),
            LayerOp::Move(_) if current != before_current => self.map.layers_swapped(before_current, current),
            _ => {}
        }
        self.map.layers = layers;
        self.map.current_layer = current;
        self.unsaved = true;
        if shown(&self.map) != was {
            self.tiles = Tiles::default();
            self.at = None;
            cx.page_turned(true);
        }
    }

    /// Zoom to `ZOOMS[zoom]` about the middle of the screen: the ink is
    /// loaded again at the new scale, and the whole page flashes.
    fn set_zoom(&mut self, cx: &mut AppCx, zoom: usize) {
        let (ox, oy) = cx.host.canvas_origin();
        let (w, h) = cx.host.canvas_size();
        let middle = (ox + w as f32 / 2.0, oy + h as f32 / 2.0);
        let (mx, my) = self.to_map(cx, middle.0, middle.1);
        if cx.ink.take_unsaved(true) {
            self.unsaved = true;
        }
        self.keep_ink(cx);
        self.zoom = zoom;
        let s = self.scale();
        self.anchor = (middle.0 - mx * s, middle.1 - my * s);
        cx.ink.load_scaled(&self.map.strokes, &self.map.layers, self.map.current_layer, self.anchor, s, None);
        self.tiles = Tiles::default();
        self.at = None;
        self.changed = None;
        self.pending = None;
        cx.page_turned(true);
    }
}

impl MapApp {
    fn load(&mut self, cx: &mut AppCx, path: String) {
        let map = cx.library().library().load_map(&path).unwrap_or_else(|e| {
            eprintln!("nib-tablet: could not read {path}: {e}");
            Map::default()
        });
        let (w, h) = cx.host.canvas_size();
        let view = vec![Bgrx::WHITE; (w * h) as usize];
        let images: Vec<slint::Image> = (0..h.div_ceil(BAND)).map(|i| band(&view, w, h, i)).collect();
        let bands = Rc::new(slint::VecModel::from(images));
        let g = MapUi::get(cx.ui());
        g.set_bands(bands.clone().into());
        g.set_zoom(ZOOM_OPEN as i32);
        // The map's (0, 0) at the canvas's top left, as maps were before
        // they were endless.
        let anchor = cx.host.canvas_origin();
        let scale = ZOOMS[ZOOM_OPEN];
        cx.ink.load_scaled(&map.strokes, &map.layers, map.current_layer, anchor, scale, None);
        cx.ink.set_owner(APP.id);
        let mut open = Open {
            path,
            map,
            zoom: ZOOM_OPEN,
            anchor,
            tiles: Tiles::default(),
            view,
            w,
            h,
            at: None,
            bands,
            changed: None,
            pending: None,
            settle: false,
            unsaved: false,
        };
        open.draw(cx);
        self.open = Some(open);
    }
}

impl App for MapApp {
    /// A map file, or from the launcher the most recent map (a new one if
    /// there is none).
    fn open(&mut self, cx: &mut AppCx, launch: Launch) {
        let lib = cx.library().library();
        let path = match launch {
            Launch::File(path) => Some(path),
            Launch::Entry(_) => lib.recent(500).into_iter().find(|i| i.ext == MAP_EXT).map(|i| i.path).or_else(|| lib.create_map("").ok()),
        };
        let Some(path) = path else { return };
        MapUi::get(cx.ui()).set_menu("".into());
        let same = self.open.as_ref().is_some_and(|o| o.path == path);
        if same && cx.ink.owner() == APP.id {
            return;
        }
        self.save(cx, true);
        self.load(cx, path);
    }

    /// Layer changes, a new zoom, a drag and what the brush did since the
    /// last turn, drawn once.
    fn frame(&mut self, cx: &mut AppCx) {
        let Some(open) = &mut self.open else { return };
        let ops = std::mem::take(&mut *self.layer_ops.borrow_mut());
        for op in ops.into_iter().filter(|_| self.painting.is_none() && !self.inking) {
            open.layer_op(cx, op);
        }
        // Before the frame is drawn: the flyout's height follows the rows,
        // and the ink holes are read from it.
        if cx.ink.take_layers_changed() {
            let (layers, current) = cx.ink.layers();
            let g = MapUi::get(cx.ui());
            g.set_layers(crate::apps::layer_rows(layers));
            g.set_current_layer(current as i32);
            g.set_all_layers_visible(layers.iter().all(|l| l.visible));
        }
        let zoom = (MapUi::get(cx.ui()).get_zoom().max(0) as usize).min(ZOOMS.len() - 1);
        if zoom != open.zoom && self.painting.is_none() && !self.inking {
            open.set_zoom(cx, zoom);
        }
        open.draw(cx);
    }

    /// Saved once the pen is up (ink once it has dried).
    fn save(&mut self, cx: &mut AppCx, force: bool) {
        if cx.ink.owner() != APP.id || (self.painting.is_some() && !force) {
            return;
        }
        let Some(open) = &mut self.open else { return };
        let ink = cx.ink.take_unsaved(force);
        if !ink && !open.unsaved {
            return;
        }
        if ink {
            open.keep_ink(cx);
        }
        open.unsaved = false;
        if let Err(e) = cx.host.library.library().save_map(&open.path, &open.map) {
            eprintln!("nib-tablet: could not save {}: {e}", open.path);
        }
    }

    fn follow_move(&mut self, from: &str, to: Option<&str>) {
        let Some(open) = &mut self.open else { return };
        let Some(new) = crate::manage::remap(&open.path, from, to.unwrap_or_default()) else { return };
        match to {
            Some(_) => open.path = new,
            None => self.open = None,
        }
    }

    fn open_files(&self) -> Vec<String> {
        self.open.iter().map(|o| o.path.clone()).collect()
    }

    fn changed_on_disk(&mut self, path: &str) {
        if self.open.as_ref().is_some_and(|o| o.path == path) {
            self.open = None;
        }
    }

    /// On the map the pen paints with the brush, or inks; with the eraser
    /// (or its end) it undoes; on the strip it is a finger.
    fn pen(&mut self, cx: &mut AppCx, event: InputEvent) -> bool {
        let Some(open) = &mut self.open else { return false };
        match event {
            InputEvent::PenDown { x, y, pressure, eraser } => {
                if !cx.ink.scrollable_at(x, y) {
                    return false;
                }
                let (brush, erasing, size) = tool(cx.ui());
                let erasing = erasing || eraser;
                match brush {
                    Some(brush) => {
                        let brush = if erasing { undo(brush) } else { brush };
                        let (mx, my) = open.to_map(cx, x, y);
                        self.painting = Some((brush, mx, my));
                        open.dab(brush, mx, my, size, open.scale(), cx.ink.layers().1 as u8);
                    }
                    None => {
                        let tip = Tip { color: INK, brush: BRUSHES[1], size: PEN_SIZES[size], eraser: erasing, select: None };
                        cx.ink.pen_down((x, y, pressure), tip, eraser, cx.panel, cx.stride, cx.updates);
                        self.inking = true;
                    }
                }
            }
            InputEvent::PenMove { x, y, pressure } => {
                if let Some((brush, lx, ly)) = self.painting {
                    let last = (lx, ly);
                    // A stamp goes down once; the other brushes follow the
                    // pen, however fast it moves.
                    if brush.stamp().is_none() {
                        let size = tool(cx.ui()).2;
                        let radius = RADII[size] / open.scale();
                        let (x, y) = open.to_map(cx, x, y);
                        let steps = ((x - last.0).hypot(y - last.1) / (radius / 3.0)).floor() as usize;
                        for i in 1..=steps {
                            let t = i as f32 / steps as f32;
                            open.dab(brush, last.0 + (x - last.0) * t, last.1 + (y - last.1) * t, size, open.scale(), cx.ink.layers().1 as u8);
                        }
                        if steps > 0 {
                            self.painting = Some((brush, x, y));
                        }
                    }
                } else if self.inking {
                    cx.ink.pen_move((x, y, pressure), cx.panel, cx.stride, cx.updates);
                }
            }
            InputEvent::PenUp => {
                if self.painting.take().is_some() {
                    open.settle = true;
                } else if std::mem::take(&mut self.inking) {
                    cx.ink.pen_up(Instant::now(), cx.panel, cx.stride, cx.updates);
                }
            }
            _ => return false,
        }
        true
    }

    /// Fingers on the map drag it with the Move cell on, and are palms
    /// otherwise; the strip is UI.
    fn surface(&self, cx: &AppCx, x: f32, y: f32) -> Surface {
        match cx.ink.scrollable_at(x, y) {
            false => Surface::Ui,
            true if MapUi::get(cx.ui()).get_move_tool() => Surface::Scroll,
            true => Surface::Palm,
        }
    }

    /// The ink moves now; the map follows on the next frame.
    fn scroll(&mut self, cx: &mut AppCx, dx: f32, dy: f32) -> bool {
        self.open.is_some() && cx.ink.scroll_by(dx, dy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::temp_library;

    #[test]
    fn create_save_and_load() {
        let lib = temp_library("map-file");
        let a = lib.create_map("").unwrap();
        let b = lib.create_map("Campaign").unwrap();
        assert_eq!((a.as_str(), b.as_str()), ("Map 1.map", "Campaign/Map 1.map"));
        let mut map = lib.load_map(&a).unwrap();
        assert!(map.paint_land(300.0, 300.0, 100.0, true));
        lib.save_map(&a, &map).unwrap();
        assert!(lib.load_map(&a).unwrap().is_land(300.0, 300.0));
        assert_eq!(lib.load_map("Missing.map").unwrap(), Map::default());
        assert!(lib.list("").unwrap().iter().any(|i| i.path == a), "listed");
    }
}
