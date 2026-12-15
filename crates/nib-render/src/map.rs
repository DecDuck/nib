//! The world map file (`*.map`) and how it is drawn: a story map in the
//! style of an old atlas. Land is painted on the sea; its coast is drawn
//! ragged (a smooth noise added to the distance from the shore) with ripple
//! lines out to sea. Mountains, hills, trees, swamps and grass are scattered
//! over it as line drawings, each filled white so the ones in front hide the
//! ones behind; towns, cities and castles are stamped one by one. Rivers,
//! roads and names are ink on top, stored as a notebook's strokes are.
//! Everything is black on white, so it draws crisply with the fast waveform.
//!
//! A map has no edges: it is as large as it is painted. Positions are map
//! pixels (a panel pixel at 100%), from where a new map's canvas starts.
//!
//! Format, little-endian: `b"MAP\x02"`, `u32` seed (the coast's noise), `u32`
//! land chunk count and per chunk `i32` column and row then its [`CHUNK`]
//! rows of cells as `u64` (bit c: land, one bit per [`CELL`]-pixel cell),
//! `u32` symbol count and per symbol `[u8 kind, u8 variant, f32 x, f32 y, u8
//! size]`, then the ink as a notebook file (`notebook::encode`). Version 1
//! files (one screen) are read too.

use std::collections::BTreeMap;
use std::io::{self, ErrorKind};

use crate::geom::DirtyRect;
use crate::ink::{self, Ink, Layer, Pt, StrokeData};
use crate::notebook::{self, Notebook, Template};
use crate::pixel::Bgrx;
use crate::sprite;
use crate::preview::Rgb;

pub const MAP_EXT: &str = "map";
const MAGIC: &[u8; 4] = b"MAP\x03";
/// Before layers: the same, symbols without one.
const MAGIC_V2: &[u8; 4] = b"MAP\x02";
const MAGIC_V1: &[u8; 4] = b"MAP\x01";

/// The land mask's cell, panel pixels.
pub const CELL: f32 = 6.0;
/// The coast's half-width, output pixels.
const COAST: f32 = 1.6;
/// Ripple lines: their distance out from the shore, map pixels.
const RIPPLES: [f32; 3] = [12.0, 24.0, 37.0];
/// How far the noise moves the coast, map pixels.
const RAGGED: f32 = 13.0;
/// The smallest scale the ripples are drawn at: below it they would run
/// together (the three are 2.4, 4.8 and 7.4 pixels out here).
const RIPPLES_FROM: f32 = 0.2;
/// The open sea's stipple: about one dot per this many panel pixels each way.
const DOT_GAP: f32 = 11.0;
/// How far beyond a change to the land the drawing changes (ripples, noise).
pub const SHORE_REACH: f32 = 56.0;

const INK: Bgrx = Bgrx::new(0, 0, 0);
const SYMBOL_R: f32 = 1.5;
/// The narrowest a sprite's outline is drawn, map pixels.
const SPRITE_LINE: f32 = 2.0;

/// What is drawn on the land.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Mountain,
    Hill,
    Tree,
    Pine,
    Swamp,
    Grass,
    City,
    Town,
    Castle,
    Ruins,
    Tower,
    Church,
    House,
    Mill,
    Lighthouse,
    Ship,
    Tent,
    Mine,
    Bridge,
    Graveyard,
    Volcano,
    Compass,
    Lake,
    Cactus,
}

impl Kind {
    /// In the order the file numbers them: add new kinds at the end.
    const ALL: [Kind; 24] = [
        Kind::Mountain,
        Kind::Hill,
        Kind::Tree,
        Kind::Pine,
        Kind::Swamp,
        Kind::Grass,
        Kind::City,
        Kind::Town,
        Kind::Castle,
        Kind::Ruins,
        Kind::Tower,
        Kind::Church,
        Kind::House,
        Kind::Mill,
        Kind::Lighthouse,
        Kind::Ship,
        Kind::Tent,
        Kind::Mine,
        Kind::Bridge,
        Kind::Graveyard,
        Kind::Volcano,
        Kind::Compass,
        Kind::Lake,
        Kind::Cactus,
    ];

    /// Its sprites (Kenney's: `sprite.rs`), one picked by a symbol's
    /// variant; none for the kinds drawn as lines.
    fn sprites(self) -> &'static [&'static str] {
        match self {
            Kind::Mountain => &["rocksMountain", "rocksA", "rocksB", "rocksTall"],
            Kind::Pine => &["treePine", "treePineLarge"],
            Kind::City => &["castleWide"],
            Kind::Town => &["houses"],
            Kind::Castle => &["castle"],
            Kind::Ruins => &["ruins"],
            Kind::Tower => &["tower"],
            Kind::Church => &["church"],
            Kind::House => &["house", "houseChimney", "houseSmall", "houseTall"],
            Kind::Mill => &["mill"],
            Kind::Lighthouse => &["lighthouse"],
            Kind::Ship => &["ship"],
            Kind::Tent => &["tent", "tipi"],
            Kind::Mine => &["mine"],
            Kind::Bridge => &["bridge"],
            Kind::Graveyard => &["graveyard"],
            Kind::Volcano => &["vulcano"],
            Kind::Compass => &["compass"],
            Kind::Lake => &["lake", "lakeRound"],
            Kind::Cactus => &["cactus", "cactusLarge"],
            Kind::Hill | Kind::Tree | Kind::Swamp | Kind::Grass => &[],
        }
    }

    /// Scattered, so drawn either way round for variety.
    fn mirrors(self) -> bool {
        matches!(self, Kind::Mountain | Kind::Pine | Kind::Cactus | Kind::House | Kind::Tent)
    }

    fn byte(self) -> u8 {
        Self::ALL.iter().position(|&k| k == self).unwrap_or(0) as u8
    }

    fn from_byte(b: u8) -> Option<Self> {
        Self::ALL.get(b as usize).copied()
    }
}

/// A symbol: `kind`, standing on (`x`, `y`) (its base), `size` pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Symbol {
    pub kind: Kind,
    pub x: f32,
    pub y: f32,
    pub size: f32,
    /// Picks among a kind's shapes and proportions.
    pub variant: u8,
    /// The layer it is on (the ink's layers: [`Map::layers`]).
    pub layer: u8,
}

impl Symbol {
    /// What drawing it touches, map pixels.
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        let s = self.size;
        (self.x - 0.7 * s - 3.0, self.y - 1.1 * s - 3.0, self.x + 0.7 * s + 3.0, self.y + 0.2 * s + 3.0)
    }
}

/// What the pen does with the brush tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Brush {
    Land,
    Sea,
    /// Frays the coast: inlets, spits and islets.
    Rough,
    /// Smooths the coast (the rough brush's eraser; not in [`Brush::ALL`]).
    Smooth,
    Mountains,
    Hills,
    Forest,
    Swamp,
    Grass,
    City,
    Town,
    Castle,
    Ruins,
    Tower,
    /// Takes symbols away.
    Clear,
    Desert,
    Volcano,
    Lake,
    Church,
    Village,
    Mill,
    Mine,
    Tent,
    Graveyard,
    Lighthouse,
    Bridge,
    Ship,
    Compass,
}

impl Brush {
    /// The brush flyout's order: the land, then places, then Clear.
    pub const ALL: [Brush; 27] = [
        Brush::Land,
        Brush::Sea,
        Brush::Rough,
        Brush::Mountains,
        Brush::Volcano,
        Brush::Hills,
        Brush::Forest,
        Brush::Desert,
        Brush::Swamp,
        Brush::Grass,
        Brush::Lake,
        Brush::City,
        Brush::Castle,
        Brush::Town,
        Brush::Village,
        Brush::Church,
        Brush::Tower,
        Brush::Ruins,
        Brush::Mill,
        Brush::Mine,
        Brush::Tent,
        Brush::Graveyard,
        Brush::Lighthouse,
        Brush::Bridge,
        Brush::Ship,
        Brush::Compass,
        Brush::Clear,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Brush::Land => "Land",
            Brush::Sea => "Sea",
            Brush::Rough => "Rough coast",
            Brush::Smooth => "Smooth coast",
            Brush::Mountains => "Mountains",
            Brush::Hills => "Hills",
            Brush::Forest => "Forest",
            Brush::Swamp => "Swamp",
            Brush::Grass => "Grass",
            Brush::City => "City",
            Brush::Town => "Town",
            Brush::Castle => "Castle",
            Brush::Ruins => "Ruins",
            Brush::Tower => "Tower",
            Brush::Clear => "Clear symbols",
            Brush::Desert => "Desert",
            Brush::Volcano => "Volcano",
            Brush::Lake => "Lake",
            Brush::Church => "Church",
            Brush::Village => "House",
            Brush::Mill => "Mill",
            Brush::Mine => "Mine",
            Brush::Tent => "Camp",
            Brush::Graveyard => "Graveyard",
            Brush::Lighthouse => "Lighthouse",
            Brush::Bridge => "Bridge",
            Brush::Ship => "Ship",
            Brush::Compass => "Compass",
        }
    }

    /// Scattered under the brush: how far apart, and the symbols' size.
    pub fn scatter(self) -> Option<(f32, f32)> {
        match self {
            Brush::Mountains => Some((58.0, 64.0)),
            Brush::Hills => Some((40.0, 40.0)),
            Brush::Forest => Some((17.0, 24.0)),
            Brush::Swamp => Some((34.0, 28.0)),
            Brush::Grass => Some((30.0, 20.0)),
            Brush::Desert => Some((44.0, 30.0)),
            _ => None,
        }
    }

    /// Stamped where the pen touches, and its size.
    pub fn stamp(self) -> Option<(Kind, f32)> {
        match self {
            Brush::City => Some((Kind::City, 62.0)),
            Brush::Town => Some((Kind::Town, 42.0)),
            Brush::Castle => Some((Kind::Castle, 50.0)),
            Brush::Ruins => Some((Kind::Ruins, 40.0)),
            Brush::Tower => Some((Kind::Tower, 44.0)),
            Brush::Church => Some((Kind::Church, 50.0)),
            Brush::Village => Some((Kind::House, 34.0)),
            Brush::Mill => Some((Kind::Mill, 46.0)),
            Brush::Mine => Some((Kind::Mine, 40.0)),
            Brush::Tent => Some((Kind::Tent, 32.0)),
            Brush::Graveyard => Some((Kind::Graveyard, 28.0)),
            Brush::Lighthouse => Some((Kind::Lighthouse, 52.0)),
            Brush::Bridge => Some((Kind::Bridge, 36.0)),
            Brush::Ship => Some((Kind::Ship, 46.0)),
            Brush::Compass => Some((Kind::Compass, 80.0)),
            Brush::Volcano => Some((Kind::Volcano, 72.0)),
            Brush::Lake => Some((Kind::Lake, 64.0)),
            _ => None,
        }
    }

    /// The symbol a scatter brush puts at a spot, from that spot's hash.
    fn kind_at(self, hash: u32) -> Kind {
        match self {
            Brush::Mountains => Kind::Mountain,
            Brush::Hills => Kind::Hill,
            Brush::Forest if hash % 3 == 0 => Kind::Pine,
            Brush::Forest => Kind::Tree,
            Brush::Swamp => Kind::Swamp,
            Brush::Desert => Kind::Cactus,
            _ => Kind::Grass,
        }
    }

    /// The kinds it scatters (to keep them apart).
    fn kinds(self) -> &'static [Kind] {
        match self {
            Brush::Mountains => &[Kind::Mountain],
            Brush::Hills => &[Kind::Hill],
            Brush::Forest => &[Kind::Tree, Kind::Pine],
            Brush::Swamp => &[Kind::Swamp],
            Brush::Grass => &[Kind::Grass],
            Brush::Desert => &[Kind::Cactus],
            _ => &[],
        }
    }
}

/// A world map, as large as it is painted: land is kept in chunks of
/// [`CHUNK`] x [`CHUNK`] cells, only where there is some.
#[derive(Debug, Clone, PartialEq)]
pub struct Map {
    pub seed: u32,
    /// Chunk (column, row) to its rows of cells, bit c of row r: land.
    land: BTreeMap<(i32, i32), Chunk>,
    /// In drawing order (top to bottom: see [`Map::add`]).
    pub symbols: Vec<Symbol>,
    pub strokes: Vec<StrokeData>,
    /// Layers, bottom first, never empty: each holds symbols and ink (the
    /// land is under them all). Hidden ones are drawn nowhere.
    pub layers: Vec<Layer>,
    pub current_layer: usize,
}

/// A land chunk's cells per side.
pub const CHUNK: i32 = 64;
type Chunk = [u64; CHUNK as usize];

/// A rectangle in map pixels: left, top, right, bottom.
pub type Bounds = (f32, f32, f32, f32);

fn union(a: Option<Bounds>, b: Bounds) -> Option<Bounds> {
    Some(match a {
        None => b,
        Some(a) => (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)),
    })
}

impl Default for Map {
    fn default() -> Self {
        Map::new(0x5eed)
    }
}

impl Map {
    /// All sea.
    pub fn new(seed: u32) -> Self {
        Map { seed, land: BTreeMap::new(), symbols: Vec::new(), strokes: Vec::new(), layers: vec![Layer::default()], current_layer: 0 }
    }

    /// Land in cell (`c`, `r`).
    fn cell(&self, c: i32, r: i32) -> bool {
        let chunk = (c.div_euclid(CHUNK), r.div_euclid(CHUNK));
        self.land.get(&chunk).is_some_and(|rows| rows[r.rem_euclid(CHUNK) as usize] >> c.rem_euclid(CHUNK) & 1 == 1)
    }

    /// Make cell (`c`, `r`) land or sea. True if it changed.
    fn set_cell(&mut self, c: i32, r: i32, land: bool) -> bool {
        if self.cell(c, r) == land {
            return false;
        }
        let chunk = (c.div_euclid(CHUNK), r.div_euclid(CHUNK));
        let rows = self.land.entry(chunk).or_insert([0; CHUNK as usize]);
        rows[r.rem_euclid(CHUNK) as usize] ^= 1 << c.rem_euclid(CHUNK);
        if rows.iter().all(|&row| row == 0) {
            self.land.remove(&chunk);
        }
        true
    }

    /// Land at map pixel (`x`, `y`) (by cell).
    pub fn is_land(&self, x: f32, y: f32) -> bool {
        self.cell((x / CELL).floor() as i32, (y / CELL).floor() as i32)
    }

    /// Paint land (or sea) in a disc. True if anything changed.
    pub fn paint_land(&mut self, x: f32, y: f32, radius: f32, land: bool) -> bool {
        let (c0, c1) = (((x - radius) / CELL).floor() as i32, ((x + radius) / CELL).ceil() as i32);
        let (r0, r1) = (((y - radius) / CELL).floor() as i32, ((y + radius) / CELL).ceil() as i32);
        let mut changed = false;
        for r in r0..r1 {
            for c in c0..c1 {
                let (cx, cy) = ((c as f32 + 0.5) * CELL, (r as f32 + 0.5) * CELL);
                if (cx - x).hypot(cy - y) <= radius {
                    changed |= self.set_cell(c, r, land);
                }
            }
        }
        changed
    }

    /// Whether things on `layer` are drawn.
    pub fn shows(&self, layer: u8) -> bool {
        self.layers.get(layer as usize).is_none_or(|l| l.visible)
    }

    /// Follow the ink's layers adding one at `at` (`Ink::add_layer`): the
    /// symbols there and above move up one.
    pub fn layer_added(&mut self, at: usize) {
        for s in self.symbols.iter_mut().filter(|s| s.layer as usize >= at) {
            s.layer += 1;
        }
    }

    /// Follow the ink's layers deleting layer `at` (`Ink::delete_layer`):
    /// its symbols go, and with `removed` (it wasn't the only layer) those
    /// above move down one.
    pub fn layer_deleted(&mut self, at: usize, removed: bool) {
        self.symbols.retain(|s| s.layer as usize != at);
        if removed {
            for s in self.symbols.iter_mut().filter(|s| s.layer as usize > at) {
                s.layer -= 1;
            }
        }
    }

    /// Follow the ink's layers swapping `a` and `b` (`Ink::move_layer`).
    pub fn layers_swapped(&mut self, a: usize, b: usize) {
        for s in &mut self.symbols {
            if s.layer as usize == a {
                s.layer = b as u8;
            } else if s.layer as usize == b {
                s.layer = a as u8;
            }
        }
    }

    /// The ink as drawn: its strokes on the map's layers.
    fn ink(&self, origin: (f32, f32), scale: f32) -> Ink {
        let mut ink = Ink::default();
        ink.replace(&self.strokes, origin, scale);
        ink.set_layers(&self.layers, self.current_layer);
        ink
    }

    /// Weather the coast in a disc. With `rough`, cells near it turn to land
    /// or sea by noise fixed for the map, so it frays into inlets, spits and
    /// islets (again and again it frays a little further); otherwise each
    /// cell takes the side most of its neighbours are on, which smooths it.
    /// Cells far from the coast stay as they are. True if anything changed.
    pub fn weather(&mut self, x: f32, y: f32, radius: f32, rough: bool) -> bool {
        const NEAR: i32 = 4;
        let (c0, c1) = (((x - radius) / CELL).floor() as i32, ((x + radius) / CELL).ceil() as i32);
        let (r0, r1) = (((y - radius) / CELL).floor() as i32, ((y + radius) / CELL).ceil() as i32);
        let mut flips = Vec::new();
        for r in r0..r1 {
            for c in c0..c1 {
                let (cx, cy) = ((c as f32 + 0.5) * CELL, (r as f32 + 0.5) * CELL);
                if (cx - x).hypot(cy - y) > radius {
                    continue;
                }
                let (mut land, mut all) = (0, 0);
                for dr in -NEAR..=NEAR {
                    for dc in (-NEAR..=NEAR).filter(|dc| dc * dc + dr * dr <= NEAR * NEAR) {
                        all += 1;
                        land += self.cell(c + dc, r + dr) as i32;
                    }
                }
                if land == 0 || land == all {
                    continue;
                }
                let n = if rough { 0.6 * noise(cx, cy, 40.0, self.seed ^ 0x77) + 0.4 * noise(cx, cy, 14.0, self.seed ^ 0x99) } else { 0.0 };
                let want = land as f32 / all as f32 + 0.9 * n > 0.5;
                if want != self.cell(c, r) {
                    flips.push((c, r, want));
                }
            }
        }
        for &(c, r, land) in &flips {
            self.set_cell(c, r, land);
        }
        !flips.is_empty()
    }

    /// Everything drawn on it (land, symbols, ink), if anything is.
    pub fn bounds(&self) -> Option<Bounds> {
        let mut b = None;
        for (&(cx, cy), rows) in &self.land {
            for (r, &row) in rows.iter().enumerate().filter(|(_, row)| **row != 0) {
                let (first, last) = (row.trailing_zeros() as i32, 63 - row.leading_zeros() as i32);
                let (c0, r0) = (cx * CHUNK, cy * CHUNK + r as i32);
                b = union(b, ((c0 + first) as f32 * CELL, r0 as f32 * CELL, (c0 + last + 1) as f32 * CELL, (r0 + 1) as f32 * CELL));
            }
        }
        for s in &self.symbols {
            b = union(b, s.bounds());
        }
        for p in self.strokes.iter().flat_map(|s| &s.pts) {
            b = union(b, (p.x - p.r, p.y - p.r, p.x + p.r, p.y + p.r));
        }
        b
    }

    /// Add a symbol, keeping the list ordered by base (those further down
    /// are drawn later, in front).
    pub fn add(&mut self, s: Symbol) {
        let at = self.symbols.partition_point(|o| o.y <= s.y);
        self.symbols.insert(at, s);
    }

    /// Scatter `brush`'s symbols over the land in a disc: each lands on a
    /// spot of a jittered grid fixed for the map (its spacing the brush's
    /// gap over `density`), unless one of its kind is already near. Returns
    /// the ones added.
    pub fn scatter(&mut self, brush: Brush, x: f32, y: f32, radius: f32, density: f32, layer: u8) -> Vec<Symbol> {
        let Some((gap, size)) = brush.scatter() else { return Vec::new() };
        let gap = gap / density.max(0.1);
        let row_gap = gap * 0.87;
        let mut added = Vec::new();
        let (j0, j1) = (((y - radius) / row_gap).floor() as i32, ((y + radius) / row_gap).ceil() as i32);
        for j in j0..=j1 {
            let shift = if j.rem_euclid(2) == 0 { 0.0 } else { gap / 2.0 };
            let (i0, i1) = (((x - radius - shift) / gap).floor() as i32, ((x + radius - shift) / gap).ceil() as i32);
            for i in i0..=i1 {
                let h = hash(i, j, self.seed ^ (brush as u32).wrapping_mul(0x9e37_79b9));
                let jx = (unit(h) - 0.5) * gap * 0.7;
                let jy = (unit(h.rotate_left(11)) - 0.5) * row_gap * 0.7;
                let (sx, sy) = (i as f32 * gap + shift + jx, j as f32 * row_gap + jy);
                if (sx - x).hypot(sy - y) > radius || !self.is_land(sx, sy) {
                    continue;
                }
                let kinds = brush.kinds();
                let crowded = self.symbols.iter().any(|o| o.layer == layer && kinds.contains(&o.kind) && (o.x - sx).hypot(o.y - sy) < gap * 0.6);
                if crowded {
                    continue;
                }
                let s = Symbol {
                    kind: brush.kind_at(h >> 7),
                    x: sx,
                    y: sy,
                    // Whole pixels, as the file keeps them.
                    size: (size * (0.8 + 0.4 * unit(h.rotate_left(19)))).round(),
                    variant: (h >> 24) as u8,
                    layer,
                };
                self.add(s);
                added.push(s);
            }
        }
        added
    }

    /// Take away the symbols on `layer` standing in a disc; returns them.
    pub fn clear(&mut self, x: f32, y: f32, radius: f32, layer: u8) -> Vec<Symbol> {
        let (gone, kept) = self.symbols.iter().partition(|s| s.layer == layer && (s.x - x).hypot(s.y - y) <= radius);
        self.symbols = kept;
        gone
    }
}

// --- Noise -------------------------------------------------------------------

fn hash(x: i32, y: i32, seed: u32) -> u32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841) ^ seed.wrapping_mul(0xcb1a_b31f);
    h ^= h >> 13;
    h = h.wrapping_mul(0x5bd1_e995);
    h ^ (h >> 15)
}

/// 0..1 from a hash.
fn unit(h: u32) -> f32 {
    (h & 0xff_ffff) as f32 / 0xff_ffff as f32
}

/// Smooth value noise, -1..1, features about `scale` pixels across.
fn noise(x: f32, y: f32, scale: f32, seed: u32) -> f32 {
    let (fx, fy) = (x / scale, y / scale);
    let (x0, y0) = (fx.floor(), fy.floor());
    let (tx, ty) = (fx - x0, fy - y0);
    let (sx, sy) = (tx * tx * (3.0 - 2.0 * tx), ty * ty * (3.0 - 2.0 * ty));
    let at = |dx: i32, dy: i32| unit(hash(x0 as i32 + dx, y0 as i32 + dy, seed)) * 2.0 - 1.0;
    let top = at(0, 0) + (at(1, 0) - at(0, 0)) * sx;
    let bottom = at(0, 1) + (at(1, 1) - at(0, 1)) * sx;
    top + (bottom - top) * sy
}

fn ragged(x: f32, y: f32, seed: u32) -> f32 {
    RAGGED * (0.55 * noise(x, y, 90.0, seed) + 0.3 * noise(x, y, 30.0, seed ^ 0xabcd) + 0.15 * noise(x, y, 10.0, seed ^ 0x1234))
}

// --- The shore -------------------------------------------------------------------

/// How far cells are from the shore, map pixels (positive at sea, negative on
/// land), worked out for a window of the map: what is being drawn, and enough
/// around it for the ripples and the ragged coast.
struct Shore {
    c0: i32,
    r0: i32,
    cols: usize,
    rows: usize,
    /// None: no land anywhere near, all open sea.
    distance: Option<Vec<f32>>,
}

/// Cells beyond what is drawn whose land can still show in it.
const SHORE_MARGIN: i32 = ((RIPPLES[2] + RAGGED) / CELL) as i32 + 4;

impl Shore {
    /// For drawing the map pixels in `b`.
    fn around(map: &Map, b: Bounds) -> Self {
        let c0 = (b.0 / CELL).floor() as i32 - SHORE_MARGIN;
        let r0 = (b.1 / CELL).floor() as i32 - SHORE_MARGIN;
        let cols = ((b.2 / CELL).ceil() as i32 + SHORE_MARGIN - c0).max(1) as usize;
        let rows = ((b.3 / CELL).ceil() as i32 + SHORE_MARGIN - r0).max(1) as usize;
        let mut land = vec![false; cols * rows];
        let mut any = false;
        for r in 0..rows {
            for c in 0..cols {
                let l = map.cell(c0 + c as i32, r0 + r as i32);
                land[r * cols + c] = l;
                any |= l;
            }
        }
        if !any {
            return Shore { c0, r0, cols, rows, distance: None };
        }
        let to_land = chamfer(&land, cols, rows, true);
        let to_sea = chamfer(&land, cols, rows, false);
        let half = CELL / 2.0;
        let distance = land.iter().enumerate().map(|(i, &l)| if l { -(to_sea[i] - half) } else { to_land[i] - half }).collect();
        Shore { c0, r0, cols, rows, distance: Some(distance) }
    }

    /// The signed distance at map pixel (`x`, `y`), between cell centres.
    fn at(&self, x: f32, y: f32) -> f32 {
        let Some(distance) = &self.distance else { return f32::MAX };
        let u = (x / CELL - 0.5 - self.c0 as f32).clamp(0.0, (self.cols - 1) as f32);
        let v = (y / CELL - 0.5 - self.r0 as f32).clamp(0.0, (self.rows - 1) as f32);
        let (c, r) = (u.floor() as usize, v.floor() as usize);
        let (c1, r1) = ((c + 1).min(self.cols - 1), (r + 1).min(self.rows - 1));
        let (tu, tv) = (u - c as f32, v - r as f32);
        let d = |c: usize, r: usize| distance[r * self.cols + c];
        let top = d(c, r) + (d(c1, r) - d(c, r)) * tu;
        let bottom = d(c, r1) + (d(c1, r1) - d(c, r1)) * tu;
        top + (bottom - top) * tv
    }
}

/// Distance from each cell to the nearest cell whose land is `to_land`,
/// map pixels (two-pass chamfer); nothing beyond the window is known.
fn chamfer(land: &[bool], cols: usize, rows: usize, to_land: bool) -> Vec<f32> {
    const FAR: f32 = 1.0e6;
    let (a, b) = (CELL, CELL * std::f32::consts::SQRT_2);
    let mut d: Vec<f32> = land.iter().map(|&l| if l == to_land { 0.0 } else { FAR }).collect();
    let get = |d: &[f32], c: i64, r: i64| if c < 0 || r < 0 || c >= cols as i64 || r >= rows as i64 { FAR } else { d[r as usize * cols + c as usize] };
    for r in 0..rows as i64 {
        for c in 0..cols as i64 {
            let i = r as usize * cols + c as usize;
            let best = d[i].min(get(&d, c - 1, r) + a).min(get(&d, c, r - 1) + a).min(get(&d, c - 1, r - 1) + b).min(get(&d, c + 1, r - 1) + b);
            d[i] = best;
        }
    }
    for r in (0..rows as i64).rev() {
        for c in (0..cols as i64).rev() {
            let i = r as usize * cols + c as usize;
            let best = d[i].min(get(&d, c + 1, r) + a).min(get(&d, c, r + 1) + a).min(get(&d, c + 1, r + 1) + b).min(get(&d, c - 1, r + 1) + b);
            d[i] = best;
        }
    }
    d
}

// --- Drawing -------------------------------------------------------------------

/// How much of the map to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    /// While the pen paints: the coast and each symbol's outline, no ripples
    /// or shading. Quicker to draw, and fewer fine lines for the fast
    /// waveform to leave ghosts of.
    Sketch,
    /// Everything.
    Full,
}

/// Draw the map (not the ink) into `px` within `clip`: the map's (0, 0) at
/// `origin`, scaled by `scale`.
pub fn paint(map: &Map, px: &mut [Bgrx], stride: usize, origin: (f32, f32), scale: f32, clip: DirtyRect, detail: Detail) {
    if clip.is_empty() {
        return;
    }
    let world = |x: f32, y: f32| ((x - origin.0) / scale, (y - origin.1) / scale);
    let ((x0, y0), (x1, y1)) = (world(clip.x as f32, clip.y as f32), world(clip.right() as f32, clip.bottom() as f32));
    let shore = Shore::around(map, (x0, y0, x1, y1));
    let coast = COAST / scale;
    let ripple_w = 0.55 / scale;
    let ripples = scale >= RIPPLES_FROM && detail == Detail::Full;
    // The open sea is stippled, past the ripples, so a stretch of it zoomed
    // in doesn't look like land.
    let stipple = detail == Detail::Full;
    let open_sea = if ripples { RIPPLES[2] + 6.0 } else { (COAST + 5.0) / scale };
    let dot = |mx: f32, my: f32| {
        let gap = DOT_GAP / scale;
        let (i, j) = ((mx / gap).floor(), (my / gap).floor());
        let h = hash(i as i32, j as i32, map.seed ^ 0x5ea);
        let (dx, dy) = ((i + 0.15 + 0.7 * unit(h)) * gap, (j + 0.15 + 0.7 * unit(h.rotate_left(13))) * gap);
        (mx - dx).hypot(my - dy) * scale <= 0.8
    };
    if shore.distance.is_none() {
        for y in clip.y..clip.bottom() {
            let my = (y as f32 + 0.5 - origin.1) / scale;
            let row = y as usize * stride;
            for x in clip.x..clip.right() {
                let mx = (x as f32 + 0.5 - origin.0) / scale;
                px[row + x as usize] = if stipple && dot(mx, my) { INK } else { Bgrx::WHITE };
            }
        }
    }
    for y in (clip.y..clip.bottom()).filter(|_| shore.distance.is_some()) {
        let my = (y as f32 + 0.5 - origin.1) / scale;
        let row = y as usize * stride;
        for x in clip.x..clip.right() {
            let mx = (x as f32 + 0.5 - origin.0) / scale;
            let raw = shore.at(mx, my);
            // Far from any shore: no need for the noise.
            let d = if raw.abs() < RIPPLES[2] + RAGGED + 4.0 { raw + ragged(mx, my, map.seed) } else { raw };
            let ink = d.abs() <= coast
                || (ripples && d > 0.0 && RIPPLES.iter().any(|r| (d - r).abs() <= ripple_w))
                || (stipple && d > open_sea && dot(mx, my));
            px[row + x as usize] = if ink { INK } else { Bgrx::WHITE };
        }
    }
    let at = |(x, y): (f32, f32)| (origin.0 + x * scale, origin.1 + y * scale);
    for s in map.symbols.iter().filter(|s| map.shows(s.layer)) {
        let (x0, y0, x1, y1) = s.bounds();
        let ((ax, ay), (bx, by)) = (at((x0, y0)), at((x1, y1)));
        if DirtyRect::from_bounds(ax, ay, bx, by).intersect(clip).is_empty() {
            continue;
        }
        draw_symbol(px, stride, clip, s, &at, scale, detail);
    }
}



/// Fill a polygon (even-odd), clipped.
fn fill(px: &mut [Bgrx], stride: usize, clip: DirtyRect, pts: &[(f32, f32)], color: Bgrx) {
    if pts.len() < 3 {
        return;
    }
    let (min_y, max_y) = pts.iter().fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p.1), b.max(p.1)));
    let (y0, y1) = ((min_y.floor().max(clip.y as f32)) as u32, (max_y.ceil().min(clip.bottom() as f32)) as u32);
    let mut xs = Vec::new();
    for y in y0..y1 {
        let sy = y as f32 + 0.5;
        xs.clear();
        for (i, a) in pts.iter().enumerate() {
            let b = pts[(i + 1) % pts.len()];
            if (a.1 <= sy) != (b.1 <= sy) {
                xs.push(a.0 + (sy - a.1) / (b.1 - a.1) * (b.0 - a.0));
            }
        }
        xs.sort_by(f32::total_cmp);
        for pair in xs.chunks_exact(2) {
            let x0 = (pair[0].round().max(clip.x as f32)) as u32;
            let x1 = (pair[1].round().min(clip.right() as f32)) as u32;
            if x0 < x1 {
                let row = y as usize * stride;
                px[row + x0 as usize..row + x1 as usize].fill(color);
            }
        }
    }
}

fn arc(cx: f32, cy: f32, rx: f32, ry: f32, from: f32, to: f32, n: usize) -> Vec<(f32, f32)> {
    (0..=n).map(|i| from + (to - from) * i as f32 / n as f32).map(|a| (cx + rx * a.cos(), cy + ry * a.sin())).collect()
}

/// A symbol drawn as lines (the rest are sprites: [`Kind::sprites`]): its
/// shapes, in its size from its base, y down: what is filled
/// white (hiding what is behind) and the lines drawn over it.
fn shapes(s: &Symbol) -> (Vec<Vec<(f32, f32)>>, Vec<Vec<(f32, f32)>>) {
    use std::f32::consts::PI;
    let v = |n: u8| (s.variant.rotate_left(n as u32) as f32) / 255.0;
    match s.kind {
        Kind::Hill => {
            let w = 0.55 + 0.15 * v(1);
            let hump = arc(0.0, 0.0, w, 0.45, PI, 2.0 * PI, 14);
            let shade = arc(0.12, -0.02, w * 0.5, 0.22, 1.25 * PI, 1.9 * PI, 6);
            (vec![hump.clone()], vec![hump, shade])
        }
        Kind::Tree => {
            let r = 0.32 + 0.08 * v(2);
            let crown = arc(0.0, -0.45 - r * 0.5, r, r * 1.1, 0.0, 2.0 * PI, 16);
            (vec![crown.clone()], vec![crown, vec![(0.0, -0.45 + r * 0.55), (0.0, 0.0)]])
        }
        Kind::Swamp => {
            let tuft = |x: f32| vec![vec![(x, 0.0), (x, -0.4)], vec![(x - 0.08, 0.0), (x - 0.2, -0.3)], vec![(x + 0.08, 0.0), (x + 0.2, -0.3)]];
            let mut lines = vec![vec![(-0.6, 0.0), (0.6, 0.0)], vec![(-0.3, 0.12), (0.3, 0.12)]];
            lines.extend(tuft(-0.25 + 0.1 * v(4)));
            lines.extend(tuft(0.25));
            (Vec::new(), lines)
        }
        Kind::Grass => {
            let x = 0.2 * (v(3) - 0.5);
            (Vec::new(), vec![vec![(x - 0.25, -0.35), (x - 0.1, 0.0), (x, -0.4), (x + 0.1, 0.0), (x + 0.25, -0.35)]])
        }
        _ => (Vec::new(), Vec::new()),
    }
}

fn draw_symbol(px: &mut [Bgrx], stride: usize, clip: DirtyRect, s: &Symbol, at: &dyn Fn((f32, f32)) -> (f32, f32), scale: f32, detail: Detail) {
    let sprites = s.kind.sprites();
    if !sprites.is_empty() {
        let sprite = sprite::get(sprites[s.variant as usize % sprites.len()]);
        let mirror = s.kind.mirrors() && s.variant & 0x40 != 0;
        let line = (SPRITE_LINE * scale).max(1.2);
        sprite.draw(px, stride, clip, at((s.x, s.y)), s.size * scale, mirror, line);
        return;
    }
    let (fills, mut lines) = shapes(s);
    if detail == Detail::Sketch {
        // The outline is each shape's first line.
        lines.truncate(1);
    }
    let place = |p: &(f32, f32)| at((s.x + p.0 * s.size, s.y + p.1 * s.size));
    for f in &fills {
        let pts: Vec<(f32, f32)> = f.iter().map(place).collect();
        fill(px, stride, clip, &pts, Bgrx::WHITE);
    }
    let r = (SYMBOL_R * scale).max(0.6);
    for l in &lines {
        let pts: Vec<Pt> = l.iter().map(place).map(|(x, y)| Pt { x, y, r }).collect();
        ink::polyline(px, stride, clip, &pts, INK);
    }
}

/// A brush's icon, `size` pixels square, black on transparent (RGBA).
pub fn swatch(brush: Brush, size: u32) -> (u32, u32, Vec<u8>) {
    let n = size as f32;
    let mut px = vec![Bgrx::WHITE; (size * size) as usize];
    let clip = DirtyRect::new(0, 0, size, size);
    match brush {
        Brush::Land => {
            // A small island.
            let mut map = Map::new(7);
            map.paint_land(n / 2.0, n / 2.0, n * 0.2, true);
            paint(&map, &mut px, size as usize, (0.0, 0.0), 1.0, clip, Detail::Full);
        }
        Brush::Rough | Brush::Smooth => {
            // A frayed island, drawn small.
            let mut map = Map::new(7);
            map.paint_land(150.0, 150.0, 70.0, true);
            for _ in 0..3 {
                map.weather(150.0, 150.0, 120.0, brush == Brush::Rough);
            }
            let scale = n / 300.0;
            paint(&map, &mut px, size as usize, (0.0, 0.0), scale, clip, Detail::Sketch);
        }
        Brush::Sea => {
            // Waves.
            for (row, y) in [0.32f32, 0.52, 0.72].into_iter().enumerate() {
                let shift = if row == 1 { 0.08 } else { 0.0 };
                let pts: Vec<Pt> = (0..=24)
                    .map(|i| {
                        let t = i as f32 / 24.0;
                        Pt { x: n * (0.14 + shift + 0.64 * t), y: n * (y + 0.05 * (t * std::f32::consts::TAU * 2.0).sin()), r: 1.6 }
                    })
                    .collect();
                ink::polyline(&mut px, size as usize, clip, &pts, INK);
            }
        }
        Brush::Clear => {
            let s = Symbol { kind: Kind::Tree, x: n * 0.5, y: n * 0.8, size: n * 0.6, variant: 0, layer: 0 };
            draw_symbol(&mut px, size as usize, clip, &s, &|p| p, 1.0, Detail::Full);
            let r = 2.0;
            ink::polyline(&mut px, size as usize, clip, &[Pt { x: n * 0.2, y: n * 0.2, r }, Pt { x: n * 0.8, y: n * 0.8, r }], INK);
            ink::polyline(&mut px, size as usize, clip, &[Pt { x: n * 0.8, y: n * 0.2, r }, Pt { x: n * 0.2, y: n * 0.8, r }], INK);
        }
        _ => {
            let symbols: Vec<Symbol> = match (brush.scatter(), brush.stamp()) {
                (Some((_, sz)), _) => {
                    let s = (n / sz).min(1.6) * sz * 0.55;
                    [(0.3, 0.62, 0), (0.7, 0.66, 90), (0.5, 0.86, 200)]
                        .iter()
                        .map(|&(x, y, v)| Symbol { kind: brush.kind_at(v as u32 >> 1), x: n * x, y: n * y, size: s, variant: v, layer: 0 })
                        .collect()
                }
                (_, Some((kind, _))) => vec![Symbol { kind, x: n * 0.5, y: n * 0.85, size: n * 0.7, variant: 0, layer: 0 }],
                _ => Vec::new(),
            };
            for s in &symbols {
                draw_symbol(&mut px, size as usize, clip, s, &|p| p, 1.0, Detail::Full);
            }
        }
    }
    let data = px.iter().flat_map(|p| if *p == Bgrx::WHITE { [0, 0, 0, 0] } else { [p.r, p.g, p.b, 255] }).collect();
    (size, size, data)
}

/// All of the map with its ink, fitted into `size` on white: file cards.
pub fn preview(map: &Map, size: (u32, u32)) -> Rgb {
    let (w, h) = size;
    let mut px = vec![Bgrx::WHITE; (w * h) as usize];
    if let Some(b) = map.bounds() {
        let pad = RIPPLES[2] + RAGGED;
        let (bx, by, bw, bh) = (b.0 - pad, b.1 - pad, b.2 - b.0 + 2.0 * pad, b.3 - b.1 + 2.0 * pad);
        let scale = (w as f32 / bw).min(h as f32 / bh).min(1.0);
        let origin = ((w as f32 - bw * scale) / 2.0 - bx * scale, (h as f32 - bh * scale) / 2.0 - by * scale);
        let clip = DirtyRect::new(0, 0, w, h);
        paint(map, &mut px, w as usize, origin, scale, clip, Detail::Full);
        map.ink(origin, scale).paint(&mut px, w as usize, clip);
    }
    Rgb { width: w, height: h, data: px.iter().flat_map(|p| [p.r, p.g, p.b]).collect() }
}

// --- Pictures of the whole map -------------------------------------------------

/// The longest side an export may have, in pixels: as big as most image
/// software opens (a 4x export of a map 16 000 map pixels across).
pub const EXPORT_MAX: u32 = 65_535;
/// Rows drawn at a time for an export.
const STRIP: u32 = 256;

/// The map's extent to draw: everything on it and room for its coast's
/// ripples; a blank square for an empty map.
fn extent(map: &Map) -> Bounds {
    let pad = RIPPLES[2] + RAGGED + 8.0;
    map.bounds().map_or((0.0, 0.0, 512.0, 512.0), |b| (b.0 - pad, b.1 - pad, b.2 + pad, b.3 + pad))
}

/// The size of the whole map drawn at `scale`.
pub fn picture_size(map: &Map, scale: f32) -> (u32, u32) {
    let e = extent(map);
    (((e.2 - e.0) * scale).ceil().max(1.0) as u32, ((e.3 - e.1) * scale).ceil().max(1.0) as u32)
}

/// Rows `y0..y0 + rows` of the whole map at `scale`, `w` wide, with its ink,
/// in full detail.
fn strip(map: &Map, e: Bounds, scale: f32, w: u32, y0: u32, rows: u32) -> Vec<Bgrx> {
    let mut px = vec![Bgrx::WHITE; (w * rows) as usize];
    let origin = (-e.0 * scale, -e.1 * scale - y0 as f32);
    let clip = DirtyRect::new(0, 0, w, rows);
    paint(map, &mut px, w as usize, origin, scale, clip, Detail::Full);
    map.ink(origin, scale).paint(&mut px, w as usize, clip);
    px
}

/// The whole map with its ink, `width` pixels wide: the web viewer.
pub fn picture(map: &Map, width: u32) -> Rgb {
    let e = extent(map);
    let scale = width as f32 / (e.2 - e.0);
    let (w, h) = picture_size(map, scale);
    let px = strip(map, e, scale, w, 0, h);
    Rgb { width: w, height: h, data: px.iter().flat_map(|p| [p.r, p.g, p.b]).collect() }
}

/// Write the whole map with its ink as a PNG at `scale` (1: a map pixel to
/// a pixel, as the tablet shows it at 100 %), drawn a strip at a time so a
/// large map needs no picture of it all in memory. Returns its size.
pub fn export_png(map: &Map, scale: f32, out: impl io::Write) -> io::Result<(u32, u32)> {
    let e = extent(map);
    let (w, h) = picture_size(map, scale);
    if w.max(h) > EXPORT_MAX {
        return Err(io::Error::new(ErrorKind::InvalidInput, format!("{w} x {h} pixels is more than {EXPORT_MAX} across")));
    }
    let mut encoder = png::Encoder::new(out, w, h);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(io::Error::other)?;
    let mut stream = writer.stream_writer().map_err(io::Error::other)?;
    let mut row = Vec::with_capacity(w as usize * 3 * STRIP as usize);
    for y0 in (0..h).step_by(STRIP as usize) {
        let rows = STRIP.min(h - y0);
        row.clear();
        row.extend(strip(map, e, scale, w, y0, rows).iter().flat_map(|p| [p.r, p.g, p.b]));
        io::Write::write_all(&mut stream, &row)?;
    }
    stream.finish().map_err(io::Error::other)?;
    Ok((w, h))
}

// --- The file -------------------------------------------------------------------

pub fn encode(map: &Map) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&map.seed.to_le_bytes());
    out.extend_from_slice(&(map.land.len() as u32).to_le_bytes());
    for (&(cx, cy), rows) in &map.land {
        out.extend_from_slice(&cx.to_le_bytes());
        out.extend_from_slice(&cy.to_le_bytes());
        for row in rows {
            out.extend_from_slice(&row.to_le_bytes());
        }
    }
    out.extend_from_slice(&(map.symbols.len() as u32).to_le_bytes());
    for s in &map.symbols {
        out.push(s.kind.byte());
        out.push(s.variant);
        out.extend_from_slice(&s.x.to_le_bytes());
        out.extend_from_slice(&s.y.to_le_bytes());
        out.push(s.size.clamp(1.0, 255.0) as u8);
        out.push(s.layer);
    }
    let ink = Notebook { strokes: map.strokes.clone(), layers: map.layers.clone(), current_layer: map.current_layer, ..Notebook::new(Template::Blank, Vec::new()) };
    out.extend(notebook::encode(&ink));
    out
}

/// Reads this version, version 2 (symbols without a layer: all on the
/// first) and version 1 (one screen: `u16` width and height, the seed, the
/// mask as bits row by row, symbols at `u16` positions).
pub fn decode(bytes: &[u8]) -> io::Result<Map> {
    let bad = || io::Error::new(ErrorKind::InvalidData, "truncated or corrupt map");
    let (v1, layered) = match bytes.get(..4) {
        Some(m) if m == MAGIC => (false, true),
        Some(m) if m == MAGIC_V2 => (false, false),
        Some(m) if m == MAGIC_V1 => (true, false),
        _ => return Err(io::Error::new(ErrorKind::InvalidData, "not a nib map")),
    };
    let mut at = 4usize;
    let mut take = |n: usize| -> io::Result<&[u8]> {
        let s = bytes.get(at..at + n).ok_or_else(bad)?;
        at += n;
        Ok(s)
    };
    let u16_of = |s: &[u8]| u16::from_le_bytes([s[0], s[1]]);
    let u32_of = |s: &[u8]| u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
    let f32_of = |s: &[u8]| f32::from_le_bytes([s[0], s[1], s[2], s[3]]);
    let mut map;
    if v1 {
        let (width, height) = (u16_of(take(2)?), u16_of(take(2)?));
        map = Map::new(u32_of(take(4)?));
        let (cols, rows) = ((width as f32 / CELL).ceil() as usize, (height as f32 / CELL).ceil() as usize);
        for r in 0..rows {
            let row = take(cols.div_ceil(8))?;
            for c in (0..cols).filter(|c| row[c / 8] >> (c % 8) & 1 == 1) {
                map.set_cell(c as i32, r as i32, true);
            }
        }
    } else {
        map = Map::new(u32_of(take(4)?));
        let chunks = u32_of(take(4)?) as usize;
        for _ in 0..chunks {
            let key = (u32_of(take(4)?) as i32, u32_of(take(4)?) as i32);
            let raw = take(CHUNK as usize * 8)?;
            let mut rows = [0u64; CHUNK as usize];
            for (row, b) in rows.iter_mut().zip(raw.chunks_exact(8)) {
                *row = u64::from_le_bytes(b.try_into().unwrap());
            }
            if rows.iter().any(|&r| r != 0) {
                map.land.insert(key, rows);
            }
        }
    }
    let count = u32_of(take(4)?) as usize;
    for _ in 0..count {
        let s = take(if v1 { 7 } else if layered { 12 } else { 11 })?;
        let Some(kind) = Kind::from_byte(s[0]) else { continue };
        let (x, y, size) = if v1 { (u16_of(&s[2..4]) as f32, u16_of(&s[4..6]) as f32, s[6]) } else { (f32_of(&s[2..6]), f32_of(&s[6..10]), s[10]) };
        let layer = if layered { s[11] } else { 0 };
        map.symbols.push(Symbol { kind, variant: s[1], x, y, size: size as f32, layer });
    }
    map.symbols.sort_by(|a, b| a.y.total_cmp(&b.y));
    let ink = notebook::decode(&bytes[at..])?;
    map.strokes = ink.strokes;
    // Enough layers for every symbol and stroke on one.
    let used = map.symbols.iter().map(|s| s.layer).chain(map.strokes.iter().map(|s| s.layer)).max().map_or(1, |l| l as usize + 1);
    map.layers = ink.layers;
    map.layers.resize(map.layers.len().max(used).max(1), Layer::default());
    map.current_layer = ink.current_layer.min(map.layers.len() - 1);
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn island() -> Map {
        let mut map = Map::new(1);
        map.paint_land(200.0, 150.0, 90.0, true);
        map
    }

    #[test]
    fn round_trip() {
        let mut map = island();
        // Land on the far side of the origin too: the map has no edges.
        assert!(map.paint_land(-900.0, -40.0, 60.0, true));
        assert!(map.is_land(-900.0, -40.0) && !map.is_land(-700.0, -40.0));
        assert!(!map.scatter(Brush::Mountains, 200.0, 150.0, 60.0, 1.0, 0).is_empty());
        map.add(Symbol { kind: Kind::City, x: -880.0, y: -30.0, size: 60.0, variant: 3, layer: 0 });
        map.strokes.push(StrokeData { color: INK, pts: vec![Pt { x: 1.0, y: 2.0, r: 3.0 }], layer: 0, highlight: false, halo: false });
        let back = decode(&encode(&map)).unwrap();
        assert_eq!(back, map);
        assert!(decode(b"MAP\x02\x04\x00").is_err(), "truncated");
        assert!(decode(b"NIB\x04").is_err(), "not a map");
        // Sea painted over all of a chunk's land drops the chunk.
        let mut gone = island();
        gone.paint_land(200.0, 150.0, 200.0, false);
        assert_eq!(gone.land.len(), 0);
        assert_eq!(gone.bounds(), None);
    }

    #[test]
    fn layers_hold_symbols_and_ink() {
        let mut map = island();
        map.layers = vec![Layer::default(), Layer::default()];
        map.current_layer = 1;
        let base = map.scatter(Brush::Forest, 200.0, 150.0, 60.0, 1.0, 0).len();
        // The second layer fills the same spots: layers don't crowd each other.
        let top = map.scatter(Brush::Forest, 200.0, 150.0, 60.0, 1.0, 1).len();
        assert!(base > 3 && top == base, "{base} and {top}");
        map.add(Symbol { kind: Kind::Town, x: 200.0, y: 150.0, size: 42.0, variant: 0, layer: 1 });
        map.strokes.push(StrokeData { color: INK, pts: vec![Pt { x: 150.0, y: 120.0, r: 4.0 }, Pt { x: 250.0, y: 120.0, r: 4.0 }], layer: 1, highlight: false, halo: false });
        let back = decode(&encode(&map)).unwrap();
        assert_eq!(back, map, "layers and the symbols on them are kept");
        // Clear takes only the given layer's.
        let mut cleared = map.clone();
        assert_eq!(cleared.clear(200.0, 150.0, 300.0, 1).len(), top + 1);
        assert_eq!(cleared.symbols.len(), base);
        // A hidden layer's symbols and ink aren't drawn, here or exported.
        let inked = |m: &Map| picture(m, 300).data.chunks(3).filter(|p| p[0] < 50).count();
        let shown = inked(&map);
        map.layers[1].visible = false;
        let hidden = inked(&map);
        let mut flat = map.clone();
        flat.symbols.retain(|s| s.layer == 0);
        flat.strokes.clear();
        assert!(hidden < shown, "{hidden} of {shown}");
        assert_eq!(hidden, inked(&flat), "as if the layer weren't there");
        // Following the ink's layer ops.
        let mut m = map.clone();
        m.layer_added(1);
        assert!(m.symbols.iter().all(|s| s.layer == 0 || s.layer == 2));
        m.layers_swapped(0, 2);
        assert_eq!(m.symbols.iter().filter(|s| s.layer == 0).count(), top + 1);
        m.layer_deleted(0, true);
        assert_eq!(m.symbols.len(), base);
        assert!(m.symbols.iter().all(|s| s.layer == 1));
        m.layer_deleted(1, false);
        assert!(m.symbols.is_empty());
    }

    #[test]
    fn reads_version_2_maps() {
        let mut map = island();
        map.scatter(Brush::Hills, 200.0, 150.0, 60.0, 1.0, 0);
        let mut v2 = encode(&map);
        // Version 2: the same less each symbol's layer byte.
        v2[..4].copy_from_slice(MAGIC_V2);
        let start = 4 + 4 + 4 + map.land.len() * (8 + CHUNK as usize * 8) + 4;
        for i in (0..map.symbols.len()).rev() {
            v2.remove(start + i * 12 + 11);
        }
        assert_eq!(decode(&v2).unwrap(), map);
    }

    #[test]
    fn reads_version_1_maps() {
        // 12 x 12 pixels: 2 x 2 cells, the top-left one land; one town.
        let mut v1 = MAGIC_V1.to_vec();
        v1.extend_from_slice(&12u16.to_le_bytes());
        v1.extend_from_slice(&12u16.to_le_bytes());
        v1.extend_from_slice(&9u32.to_le_bytes());
        v1.extend_from_slice(&[0b01, 0b00]);
        v1.extend_from_slice(&1u32.to_le_bytes());
        v1.extend_from_slice(&[Kind::Town.byte(), 2, 5, 0, 6, 0, 40]);
        v1.extend(notebook::encode(&Notebook::new(Template::Blank, Vec::new())));
        let map = decode(&v1).unwrap();
        assert_eq!(map.seed, 9);
        assert!(map.is_land(1.0, 1.0) && !map.is_land(7.0, 1.0) && !map.is_land(1.0, 7.0));
        assert_eq!((map.symbols[0].kind, map.symbols[0].x, map.symbols[0].size), (Kind::Town, 5.0, 40.0));
    }

    #[test]
    fn symbols_scatter_on_land_only_and_not_twice() {
        let mut map = island();
        let first = map.scatter(Brush::Forest, 200.0, 150.0, 200.0, 1.0, 0);
        assert!(first.len() > 20, "a forest: {}", first.len());
        assert!(first.iter().all(|s| map.is_land(s.x, s.y)), "on land");
        assert!(map.scatter(Brush::Forest, 200.0, 150.0, 200.0, 1.0, 0).is_empty(), "the same spots aren't filled twice");
        let (mut sparse, mut dense) = (island(), island());
        let few = sparse.scatter(Brush::Forest, 200.0, 150.0, 80.0, 0.5, 0).len();
        let many = dense.scatter(Brush::Forest, 200.0, 150.0, 80.0, 1.6, 0).len();
        assert!(few * 4 < many, "denser: {few} then {many}");
        assert!(map.symbols.windows(2).all(|w| w[0].y <= w[1].y), "drawn top to bottom");
        let gone = map.clear(200.0, 150.0, 30.0, 0);
        assert!(!gone.is_empty() && gone.len() < first.len());
    }

    #[test]
    fn exports_the_whole_map_in_strips() {
        let mut map = island();
        map.strokes.push(StrokeData { color: INK, pts: vec![Pt { x: 200.0, y: 150.0, r: 3.0 }, Pt { x: 230.0, y: 150.0, r: 3.0 }], layer: 0, highlight: false, halo: false });
        let mut png = Vec::new();
        let (w, h) = export_png(&map, 2.0, &mut png).unwrap();
        assert_eq!((w, h), picture_size(&map, 2.0));
        assert!(h > STRIP, "more than one strip: {h}");
        // The island (180 across) and its ripples, twice the size.
        assert!(w > 360 && w < 600, "{w}");
        let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (w, h));
        // In strips, the same as the viewer's picture of it all at once.
        let whole = picture(&map, w);
        assert_eq!((whole.width, whole.height), (w, h));
        assert_eq!(&buf[..whole.data.len()], &whole.data[..]);
        assert!(whole.data.chunks(3).filter(|p| p[0] < 50).count() > 1000, "drawn, ink and all");
        let blank = picture_size(&Map::default(), 1.0);
        assert_eq!(blank, (512, 512));
        assert!(export_png(&map, 300.0, Vec::new()).is_err(), "too big");
    }

    #[test]
    fn the_coast_weathers_and_smooths() {
        let mut map = island();
        let before = map.clone();
        assert!(map.weather(90.0, 150.0, 60.0, true), "frayed");
        assert!(map.is_land(200.0, 150.0) && !map.is_land(-200.0, 150.0), "far from the coast nothing changes");
        let frayed = map.clone();
        assert!(!map.weather(400.0, 900.0, 60.0, true), "open sea stays open");
        assert_eq!(map, frayed);
        map.weather(90.0, 150.0, 60.0, false);
        assert_ne!(map, frayed, "smoothed");
        assert_ne!(before, frayed);
    }

    #[test]
    fn the_coast_is_drawn_and_the_sea_rippled() {
        let mut map = island();
        let (w, h) = (400u32, 300u32);
        let all = DirtyRect::new(0, 0, w, h);
        let mut px = vec![Bgrx::new(1, 2, 3); (w * h) as usize];
        paint(&map, &mut px, w as usize, (0.0, 0.0), 1.0, all, Detail::Full);
        let black = |px: &[Bgrx], x0: u32, x1: u32, y: u32| (x0..x1).filter(|&x| px[(y * w + x) as usize] == INK).count();
        // The longest run of ink along a row: the coast is 3 pixels across,
        // a ripple or a stipple dot less.
        let longest = |px: &[Bgrx], x0: u32, x1: u32, y: u32| {
            (x0..x1).fold((0, 0), |(run, best), x| if px[(y * w + x) as usize] == INK { (run + 1, best.max(run + 1)) } else { (0, best) }).1
        };
        assert!(black(&px, 0, 200, 150) >= 3, "the west coast and its ripples");
        assert_eq!(black(&px, 170, 230, 150), 0, "inland is white");
        let open: usize = (0..30).map(|y| black(&px, 0, 30, y)).sum();
        assert!((2..90).contains(&open), "the open sea is stippled: {open}");
        // Drawn in two halves, the same as in one (the shore is worked out
        // for each, with enough around it).
        let mut halves = vec![Bgrx::new(1, 2, 3); (w * h) as usize];
        paint(&map, &mut halves, w as usize, (0.0, 0.0), 1.0, DirtyRect::new(0, 0, 200, h), Detail::Full);
        paint(&map, &mut halves, w as usize, (0.0, 0.0), 1.0, DirtyRect::new(200, 0, 200, h), Detail::Full);
        assert_eq!(halves, px);
        // Scrolled and zoomed out: the island lands where the origin says.
        let mut far = vec![Bgrx::WHITE; (w * h) as usize];
        paint(&map, &mut far, w as usize, (50.0, 0.0), 0.5, all, Detail::Full);
        assert!(black(&far, 0, 80, 75) < 8, "open sea west of it, a stipple dot or two");
        assert!(longest(&far, 100, 110, 75) >= 2, "its west coast at 50 + (200 - 90) / 2");
        // Fitted small, as a big map is in the web viewer: still rippled.
        let mut small = vec![Bgrx::WHITE; (w * h) as usize];
        paint(&map, &mut small, w as usize, (0.0, 0.0), 0.25, all, Detail::Full);
        let row: Vec<bool> = (0..60).map(|x| small[(37 * w + x) as usize] == INK).collect();
        let lines = row.windows(2).filter(|p| !p[0] && p[1]).count();
        assert!(lines >= 3, "the coast and ripples at 25 %: {row:?}");
        map.add(Symbol { kind: Kind::Mountain, x: 200.0, y: 160.0, size: 58.0, variant: 0, layer: 0 });
        paint(&map, &mut px, w as usize, (0.0, 0.0), 1.0, DirtyRect::new(150, 80, 100, 100), Detail::Full);
        assert!(black(&px, 170, 230, 150) > 0, "the mountain is drawn");
        assert_eq!(preview(&map, (120, 160)).data.len(), 120 * 160 * 3);
        // A sketch: the coast but no ripples, the mountain's outline but not its shading.
        let ink_in = |px: &[Bgrx]| px.iter().filter(|&&p| p == INK).count();
        let full = ink_in(&px);
        paint(&map, &mut px, w as usize, (0.0, 0.0), 1.0, all, Detail::Sketch);
        let sketch = ink_in(&px);
        assert!(sketch > 0 && sketch < full * 2 / 3, "fewer lines: {sketch} of {full}");
        for b in Brush::ALL {
            let (_, _, data) = swatch(b, 64);
            assert!(data.chunks(4).any(|p| p[3] == 255), "{b:?} has an icon");
        }
    }

    /// Every symbol and brush icon at the tablet's zooms, for a look:
    /// `target/screenshots/map-symbols.png`.
    #[test]
    #[ignore]
    fn symbols_sheet() {
        let mut map = Map::new(3);
        map.paint_land(0.0, 0.0, 4000.0, true);
        let (cols, cell) = (8usize, 120.0f32);
        for (i, kind) in Kind::ALL.iter().enumerate() {
            let size = Brush::ALL.iter().find_map(|b| b.stamp().filter(|s| s.0 == *kind).map(|s| s.1)).unwrap_or(match kind {
                Kind::Mountain => 64.0,
                Kind::Hill => 40.0,
                Kind::Tree | Kind::Pine => 24.0,
                Kind::Cactus => 30.0,
                _ => 28.0,
            });
            let (x, y) = ((i % cols) as f32 * cell + cell / 2.0, (i / cols) as f32 * cell + cell * 0.8);
            map.add(Symbol { kind: *kind, x, y, size, variant: i as u8, layer: 0 });
        }
        let forest = 4.0 * cell;
        map.scatter(Brush::Forest, 2.0 * cell, forest, 100.0, 1.0, 0);
        map.scatter(Brush::Mountains, 5.5 * cell, forest, 140.0, 1.0, 0);
        map.scatter(Brush::Desert, 2.0 * cell, forest + 2.0 * cell, 100.0, 1.0, 0);
        let (w, h) = ((cols as f32 * cell) as u32, (7.0 * cell) as u32);
        let mut sheet = Vec::new();
        for scale in [0.5f32, 1.0, 2.0] {
            let (sw, sh) = ((w as f32 * scale) as u32, (h as f32 * scale) as u32);
            let mut px = vec![Bgrx::WHITE; (sw * sh) as usize];
            paint(&map, &mut px, sw as usize, (0.0, 0.0), scale, DirtyRect::new(0, 0, sw, sh), Detail::Full);
            sheet.push((sw, sh, px));
        }
        let icons: Vec<_> = Brush::ALL.iter().map(|&b| swatch(b, 80)).collect();
        let width = sheet.iter().map(|s| s.0).max().unwrap();
        let height = sheet.iter().map(|s| s.1 + 8).sum::<u32>() + 90;
        let mut out = vec![200u8; (width * height * 3) as usize];
        let mut top = 0;
        for (sw, sh, px) in &sheet {
            for y in 0..*sh {
                for x in 0..*sw {
                    let p = px[(y * sw + x) as usize];
                    let o = (((top + y) * width + x) * 3) as usize;
                    out[o..o + 3].copy_from_slice(&[p.r, p.g, p.b]);
                }
            }
            top += sh + 8;
        }
        for (i, (w, h, data)) in icons.iter().enumerate() {
            for y in 0..*h {
                for x in 0..*w {
                    let a = data[((y * w + x) * 4 + 3) as usize];
                    let o = (((top + y) * width + i as u32 * 84 + x) * 3) as usize;
                    if o + 3 <= out.len() && i as u32 * 84 + x < width {
                        let v = if a > 0 { 0 } else { 255 };
                        out[o..o + 3].copy_from_slice(&[v, v, v]);
                    }
                }
            }
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/screenshots");
        std::fs::create_dir_all(&dir).unwrap();
        let png = Rgb { width, height, data: out }.png().unwrap();
        std::fs::write(dir.join("map-symbols.png"), png).unwrap();
    }
}
