//! Choosing an e-paper update class for each dirty rectangle.
//!
//! Colour waveforms are much slower and flashier than mono ones, so only the
//! parts of a dirty rectangle that actually contain colour get one: [`split`]
//! cuts it into colour boxes and the mono rest. (A whole-page repaint would
//! otherwise go out in colour because of one coloured brand mark.) This runs
//! identically in the simulator and on the device.

pub use crate::geom::DirtyRect;
use crate::pixel::Bgrx;

/// Device-independent update class. Backends map this to a real waveform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    /// Live ink: lowest-latency mono partial update.
    Fast,
    /// A frame of a drag or scroll: the fastest mono update that keeps up
    /// with the finger (settled with a quality refresh when it ends).
    Scroll,
    /// Grayscale content: quality mono partial update.
    Mono,
    /// Contains colour: colour partial update.
    Color,
    /// Whole-screen cleanup (sleep screen, wake): flashes, clears ghosting.
    Full,
}

/// Rows per band and columns per cell when looking for colour: colour boxes
/// are whole cells, so a ragged coloured shape gives a few boxes, not many.
const BAND: u32 = 32;
const CELL: u32 = 32;

/// Inspect `rect` of `pixels` (row stride `stride` pixels) and pick one
/// refresh for all of it. ([`split`] is what the app uses.)
#[cfg(test)]
pub fn classify(pixels: &[Bgrx], stride: usize, rect: DirtyRect) -> Refresh {
    let (x0, w) = (rect.x as usize, rect.w as usize);
    for row in rect.y as usize..(rect.y + rect.h) as usize {
        let start = row * stride + x0;
        let Some(line) = pixels.get(start..start + w) else { break };
        if line.iter().any(|px| px.is_chromatic()) {
            return Refresh::Color;
        }
    }
    Refresh::Mono
}

/// Like [`split`], but a change wholly inside `fast` (the passcode dots: pure
/// black on white) goes out with the fast waveform, as live ink does: the
/// dot appears as the finger lifts, not a quality refresh later.
pub fn fast_inside(pixels: &[Bgrx], stride: usize, rect: DirtyRect, fast: DirtyRect) -> Vec<(DirtyRect, Refresh)> {
    if !fast.is_empty() && !rect.is_empty() && rect.intersect(fast) == rect {
        return vec![(rect, Refresh::Fast)];
    }
    split(pixels, stride, rect)
}

/// Cut `rect` into rectangles that together cover it exactly, each `Color`
/// (it holds colour) or `Mono`. Rows are taken in bands; consecutive bands
/// with colour form a run whose coloured cells (in any of its bands) become
/// colour boxes, with mono between and beside them.
pub fn split(pixels: &[Bgrx], stride: usize, rect: DirtyRect) -> Vec<(DirtyRect, Refresh)> {
    let mut out = Vec::new();
    if rect.is_empty() {
        return out;
    }
    let cells = rect.w.div_ceil(CELL) as usize;
    // Coloured cells of each band (empty: no colour).
    let band_cells = |y: u32, h: u32| -> Vec<bool> {
        let mut hit = vec![false; cells];
        for row in y..y + h {
            let start = row as usize * stride + rect.x as usize;
            let Some(line) = pixels.get(start..start + rect.w as usize) else { break };
            for (c, chunk) in line.chunks(CELL as usize).enumerate() {
                if !hit[c] && chunk.iter().any(|px| px.is_chromatic()) {
                    hit[c] = true;
                }
            }
        }
        hit
    };
    // Emit one run: `hit` (or nothing) across rows y..y+h.
    let mut emit = |y: u32, h: u32, hit: &[bool]| {
        if h == 0 {
            return;
        }
        let mut c = 0;
        while c < cells {
            let colour = hit.get(c).copied().unwrap_or(false);
            let start = c;
            while c < cells && hit.get(c).copied().unwrap_or(false) == colour {
                c += 1;
            }
            let x = rect.x + start as u32 * CELL;
            let end = (rect.x + c as u32 * CELL).min(rect.x + rect.w);
            let kind = if colour { Refresh::Color } else { Refresh::Mono };
            out.push((DirtyRect::new(x, y, end - x, h), kind));
        }
    };
    let mut run_y = rect.y;
    let mut run: Option<Vec<bool>> = None;
    let mut y = rect.y;
    let bottom = rect.y + rect.h;
    while y < bottom {
        let h = BAND.min(bottom - y);
        let hit = band_cells(y, h);
        let colour = hit.iter().any(|&b| b);
        match (&mut run, colour) {
            // Still mono, or still colour: grow the run.
            (None, false) => {}
            (Some(cells), true) => cells.iter_mut().zip(&hit).for_each(|(a, b)| *a |= b),
            // Switching: close the run so far.
            (None, true) => {
                emit(run_y, y - run_y, &[]);
                run_y = y;
                run = Some(hit);
            }
            (Some(cells), false) => {
                let cells = std::mem::take(cells);
                emit(run_y, y - run_y, &cells);
                run_y = y;
                run = None;
            }
        }
        y += h;
    }
    emit(run_y, bottom - run_y, run.as_deref().unwrap_or(&[]));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 8;

    fn canvas() -> Vec<Bgrx> {
        vec![Bgrx::WHITE; W * W]
    }

    #[test]
    fn white_is_mono() {
        let px = canvas();
        let rect = DirtyRect { x: 0, y: 0, w: 8, h: 8 };
        assert_eq!(classify(&px, W, rect), Refresh::Mono);
    }

    #[test]
    fn colour_inside_rect_is_colour() {
        let mut px = canvas();
        px[5 * W + 5] = Bgrx::new(255, 0, 0);
        let rect = DirtyRect { x: 4, y: 4, w: 2, h: 2 };
        assert_eq!(classify(&px, W, rect), Refresh::Color);
    }

    #[test]
    fn colour_outside_rect_is_ignored() {
        let mut px = canvas();
        px[0] = Bgrx::new(0, 0, 255);
        let rect = DirtyRect { x: 4, y: 4, w: 2, h: 2 };
        assert_eq!(classify(&px, W, rect), Refresh::Mono);
    }

    /// The pieces cover `rect` exactly once.
    fn covers(rect: DirtyRect, parts: &[(DirtyRect, Refresh)]) -> bool {
        let area: u64 = parts.iter().map(|(r, _)| r.w as u64 * r.h as u64).sum();
        let inside = parts.iter().all(|(r, _)| r.x >= rect.x && r.y >= rect.y && r.x + r.w <= rect.x + rect.w && r.y + r.h <= rect.y + rect.h);
        let disjoint = parts.iter().enumerate().all(|(i, (a, _))| parts[i + 1..].iter().all(|(b, _)| a.intersect(*b).is_empty()));
        area == rect.w as u64 * rect.h as u64 && inside && disjoint
    }

    #[test]
    fn a_page_with_one_coloured_mark_is_mostly_mono() {
        // A 400 x 300 page with a coloured 10 x 10 mark near the top left.
        let (w, h) = (400usize, 300usize);
        let mut px = vec![Bgrx::WHITE; w * h];
        for y in 40..50 {
            for x in 40..50 {
                px[y * w + x] = Bgrx::new(0xd8, 0x43, 0x15);
            }
        }
        let rect = DirtyRect::new(0, 0, w as u32, h as u32);
        let parts = split(&px, w, rect);
        assert!(covers(rect, &parts), "{parts:?}");
        let colour: Vec<_> = parts.iter().filter(|p| p.1 == Refresh::Color).collect();
        assert_eq!(colour.len(), 1);
        assert_eq!(colour[0].0, DirtyRect::new(32, 32, 32, 32), "one cell of one band");
        assert!(parts.len() <= 5, "few swaps: {parts:?}");
    }

    #[test]
    fn mono_and_colour_rects_split_cleanly() {
        let (w, h) = (100usize, 100usize);
        let mut px = vec![Bgrx::WHITE; w * h];
        let rect = DirtyRect::new(3, 5, 90, 90);
        assert_eq!(split(&px, w, rect), vec![(rect, Refresh::Mono)], "no colour: one mono rect");
        // Two coloured spots in the same band, far apart: two boxes.
        px[10 * w + 10] = Bgrx::new(255, 0, 0);
        px[12 * w + 90] = Bgrx::new(0, 0, 255);
        let parts = split(&px, w, rect);
        assert!(covers(rect, &parts), "{parts:?}");
        assert_eq!(parts.iter().filter(|p| p.1 == Refresh::Color).count(), 2);
        assert!(split(&px, w, DirtyRect::default()).is_empty());
    }
}
