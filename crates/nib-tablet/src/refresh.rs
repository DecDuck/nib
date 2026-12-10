//! Choosing an e-paper update class for each dirty rectangle.
//!
//! Colour waveforms are slower and flashier than mono ones, so only regions
//! that actually contain colour get them. This runs identically in the
//! simulator and on the device.

pub use crate::geom::DirtyRect;
use crate::pixel::Bgrx;

/// Device-independent update class. Backends map this to a real waveform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    /// Live ink: lowest-latency mono partial update.
    Fast,
    /// Grayscale content: quality mono partial update.
    Mono,
    /// Contains colour: colour partial update.
    Color,
    /// Whole-screen cleanup (sleep screen, wake): flashes, clears ghosting.
    Full,
}

/// Inspect `rect` of `pixels` (row stride `stride` pixels) and pick a refresh.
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
}
