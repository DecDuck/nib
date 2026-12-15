//! Map symbols from Kenney's Cartography Pack (CC0: `assets/kenney/License.txt`):
//! hand-drawn outlines, kept as ink and a white backing so symbols in front
//! hide what is behind them, drawn 1-bit at any size.

use std::io::Cursor;
use std::sync::OnceLock;

use crate::geom::DirtyRect;
use crate::pixel::Bgrx;

/// The sprites, by name (the pack's file names).
const FILES: &[(&str, &[u8])] = &[
    ("rocksMountain", include_bytes!("../assets/kenney/rocksMountain.png")),
    ("rocksA", include_bytes!("../assets/kenney/rocksA.png")),
    ("rocksB", include_bytes!("../assets/kenney/rocksB.png")),
    ("rocksTall", include_bytes!("../assets/kenney/rocksTall.png")),
    ("treePine", include_bytes!("../assets/kenney/treePine.png")),
    ("treePineLarge", include_bytes!("../assets/kenney/treePineLarge.png")),
    ("castleWide", include_bytes!("../assets/kenney/castleWide.png")),
    ("houses", include_bytes!("../assets/kenney/houses.png")),
    ("castle", include_bytes!("../assets/kenney/castle.png")),
    ("ruins", include_bytes!("../assets/kenney/ruins.png")),
    ("tower", include_bytes!("../assets/kenney/tower.png")),
    ("church", include_bytes!("../assets/kenney/church.png")),
    ("house", include_bytes!("../assets/kenney/house.png")),
    ("houseChimney", include_bytes!("../assets/kenney/houseChimney.png")),
    ("houseSmall", include_bytes!("../assets/kenney/houseSmall.png")),
    ("houseTall", include_bytes!("../assets/kenney/houseTall.png")),
    ("mill", include_bytes!("../assets/kenney/mill.png")),
    ("lighthouse", include_bytes!("../assets/kenney/lighthouse.png")),
    ("ship", include_bytes!("../assets/kenney/ship.png")),
    ("tent", include_bytes!("../assets/kenney/tent.png")),
    ("tipi", include_bytes!("../assets/kenney/tipi.png")),
    ("mine", include_bytes!("../assets/kenney/mine.png")),
    ("bridge", include_bytes!("../assets/kenney/bridge.png")),
    ("graveyard", include_bytes!("../assets/kenney/graveyard.png")),
    ("vulcano", include_bytes!("../assets/kenney/vulcano.png")),
    ("compass", include_bytes!("../assets/kenney/compass.png")),
    ("lake", include_bytes!("../assets/kenney/lake.png")),
    ("lakeRound", include_bytes!("../assets/kenney/lakeRound.png")),
    ("cactus", include_bytes!("../assets/kenney/cactus.png")),
    ("cactusLarge", include_bytes!("../assets/kenney/cactusLarge.png")),
];

/// The pack's outlines are about this wide, in its pixels.
const LINE: f32 = 5.0;
/// The widest a sprite is drawn, over its height (wider ones are drawn lower).
pub(crate) const ASPECT_MAX: f32 = 1.4;

/// A sprite cropped to what is drawn: summed-area tables of its ink
/// (the outline's alpha) and its backing (inside the outline), so any box of
/// it is summed at once.
pub(crate) struct Sprite {
    w: usize,
    h: usize,
    ink: Vec<f32>,
    back: Vec<f32>,
}

/// The sprite called `name` (one of [`FILES`]).
pub(crate) fn get(name: &str) -> &'static Sprite {
    static SPRITES: OnceLock<Vec<Sprite>> = OnceLock::new();
    let all = SPRITES.get_or_init(|| FILES.iter().map(|(_, png)| Sprite::decode(png)).collect());
    let i = FILES.iter().position(|(n, _)| *n == name).expect("a sprite in FILES");
    &all[i]
}

impl Sprite {
    fn decode(png: &[u8]) -> Sprite {
        let mut decoder = png::Decoder::new(Cursor::new(png));
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder.read_info().expect("an embedded PNG");
        let mut buf = vec![0; reader.output_buffer_size().expect("a small PNG")];
        let info = reader.next_frame(&mut buf).expect("an embedded PNG");
        let (w, h) = (info.width as usize, info.height as usize);
        let channels = info.color_type.samples();
        let alpha: Vec<f32> = (0..w * h)
            .map(|i| if channels == 4 || channels == 2 { buf[i * channels + channels - 1] as f32 / 255.0 } else { 1.0 })
            .collect();
        // Crop to the drawing.
        let drawn = |x: usize, y: usize| alpha[y * w + x] > 0.0;
        let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
        for y in 0..h {
            for x in (0..w).filter(|&x| drawn(x, y)) {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            }
        }
        let (cw, ch) = (x1.saturating_sub(x0).max(1), y1.saturating_sub(y0).max(1));
        let a: Vec<f32> = (0..cw * ch).map(|i| alpha.get((y0 + i / cw) * w + x0 + i % cw).copied().unwrap_or(0.0)).collect();
        // The backing: all that can't be reached from the edge without
        // crossing the outline.
        let mut outside = vec![false; cw * ch];
        let mut todo: Vec<usize> = (0..cw * ch).filter(|&i| i % cw == 0 || i % cw == cw - 1 || i / cw == 0 || i / cw == ch - 1).collect();
        while let Some(i) = todo.pop() {
            if outside[i] || a[i] >= 0.5 {
                continue;
            }
            outside[i] = true;
            let (x, y) = (i % cw, i / cw);
            if x > 0 {
                todo.push(i - 1);
            }
            if x + 1 < cw {
                todo.push(i + 1);
            }
            if y > 0 {
                todo.push(i - cw);
            }
            if y + 1 < ch {
                todo.push(i + cw);
            }
        }
        let back: Vec<f32> = outside.iter().map(|&o| if o { 0.0 } else { 1.0 }).collect();
        Sprite { w: cw, h: ch, ink: table(&a, cw, ch), back: table(&back, cw, ch) }
    }

    /// Draw it `height` pixels high (narrower, if it is wider than
    /// [`ASPECT_MAX`]), standing on `base`, mirrored or not; its outline at
    /// least `line` pixels wide.
    pub(crate) fn draw(&self, px: &mut [Bgrx], stride: usize, clip: DirtyRect, base: (f32, f32), height: f32, mirror: bool, line: f32) {
        let k = (height / self.h as f32).min(height * ASPECT_MAX / self.w as f32);
        if k <= 0.0 {
            return;
        }
        let (dw, dh) = (self.w as f32 * k, self.h as f32 * k);
        let (left, top) = (base.0 - dw / 2.0, base.1 - dh);
        let area = DirtyRect::from_bounds(left, top, left + dw, top + dh).intersect(clip);
        // Sprite pixels per drawn pixel, and the box summed for each drawn
        // pixel: wide enough to keep the outline `line` wide.
        let f = 1.0 / k;
        let b = f.max(line * f);
        let ink_at = |u: f32, v: f32| {
            if b <= 1.0 {
                sample(&self.ink, self.w, u, v) >= 0.3
            } else {
                // A third of a line crossing the box: the fainter, thinner
                // detail lines (windows, doors) hold together too.
                box_sum(&self.ink, self.w, self.h, u, v, b) >= 0.3 * LINE.min(b) * b
            }
        };
        let back_at = |u: f32, v: f32| {
            if f <= 1.0 {
                sample(&self.back, self.w, u, v) >= 0.5
            } else {
                box_sum(&self.back, self.w, self.h, u, v, f) >= 0.5 * f * f
            }
        };
        for y in area.y..area.bottom() {
            let v = (y as f32 + 0.5 - top) * f;
            let row = y as usize * stride;
            for x in area.x..area.right() {
                let u = (x as f32 + 0.5 - left) * f;
                let u = if mirror { self.w as f32 - u } else { u };
                if ink_at(u, v) {
                    px[row + x as usize] = Bgrx::new(0, 0, 0);
                } else if back_at(u, v) {
                    px[row + x as usize] = Bgrx::WHITE;
                }
            }
        }
    }
}

/// The summed-area table of `w` x `h` values: (w + 1) x (h + 1).
fn table(values: &[f32], w: usize, h: usize) -> Vec<f32> {
    let mut t = vec![0.0; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0.0;
        for x in 0..w {
            row += values[y * w + x];
            t[(y + 1) * (w + 1) + x + 1] = t[y * (w + 1) + x + 1] + row;
        }
    }
    t
}

/// The table at a point between its entries (the sum over [0, x] x [0, y]).
fn at(t: &[f32], w: usize, h: usize, x: f32, y: f32) -> f32 {
    let (x, y) = (x.clamp(0.0, w as f32), y.clamp(0.0, h as f32));
    let (i, j) = ((x.floor() as usize).min(w.saturating_sub(1)), (y.floor() as usize).min(h.saturating_sub(1)));
    let (fx, fy) = (x - i as f32, y - j as f32);
    let s = w + 1;
    let top = t[j * s + i] * (1.0 - fx) + t[j * s + i + 1] * fx;
    let bottom = t[(j + 1) * s + i] * (1.0 - fx) + t[(j + 1) * s + i + 1] * fx;
    top * (1.0 - fy) + bottom * fy
}

/// The sum over a `side` square centred on (`u`, `v`).
fn box_sum(t: &[f32], w: usize, h: usize, u: f32, v: f32, side: f32) -> f32 {
    let r = side / 2.0;
    at(t, w, h, u + r, v + r) - at(t, w, h, u - r, v + r) - at(t, w, h, u + r, v - r) + at(t, w, h, u - r, v - r)
}

/// The value around (`u`, `v`): a unit box's sum.
fn sample(t: &[f32], w: usize, u: f32, v: f32) -> f32 {
    let h = t.len() / (w + 1) - 1;
    box_sum(t, w, h, u, v, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sprite_decodes_with_a_backing() {
        for (name, _) in FILES {
            let s = get(name);
            assert!(s.w > 10 && s.h > 10, "{name}: {}x{}", s.w, s.h);
            let inked = s.ink[s.ink.len() - 1];
            let backed = s.back[s.back.len() - 1];
            assert!(inked > 100.0, "{name}: ink {inked}");
            assert!(backed > inked, "{name}: the backing covers the outline and what it holds");
        }
    }

    #[test]
    fn small_sprites_keep_their_outline() {
        let s = get("treePine");
        for height in [16.0f32, 40.0, 200.0] {
            let n = (height * 1.6) as u32;
            let mut px = vec![Bgrx::WHITE; (n * n) as usize];
            s.draw(&mut px, n as usize, DirtyRect::new(0, 0, n, n), (n as f32 / 2.0, n as f32 - 2.0), height, false, 2.0);
            let black = px.iter().filter(|p| **p != Bgrx::WHITE).count();
            assert!(black as f32 > height * 2.0, "{height}: {black} inked");
            assert!((black as f32) < height * height * 0.6, "{height}: not a blob ({black})");
        }
    }
}
