//! Notebook thumbnails: the strokes, scaled down onto a transparent image so
//! the file card's own paper (ruled lines) shows through.

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

use crate::geom::DirtyRect;
use crate::ink::{Ink, StrokeData};
use crate::pixel::Bgrx;

/// Thumbnail size in pixels: 4:5, like the file cards, and roughly their size
/// on the panel so Slint barely has to scale.
pub const SIZE: (u32, u32) = (240, 300);

/// Render `strokes` (canvas-relative panel pixels) so that a canvas
/// `canvas_width` wide fills the thumbnail's width. Ink above or left of the
/// origin (an endless canvas panned that way) is shifted into view.
pub fn render(strokes: &[StrokeData], canvas_width: f32) -> Image {
    let (w, h) = SIZE;
    let scale = if canvas_width > 0.0 { w as f32 / canvas_width } else { 1.0 };
    let pts = || strokes.iter().flat_map(|s| s.pts.iter());
    let min_x = pts().map(|p| p.x - p.r).fold(0.0, f32::min);
    let min_y = pts().map(|p| p.y - p.r).fold(0.0, f32::min);
    let mut ink = Ink::default();
    ink.replace(strokes, (-min_x * scale, -min_y * scale), scale);
    let mut px = vec![Bgrx::WHITE; (w * h) as usize];
    ink.paint(&mut px, w as usize, DirtyRect::new(0, 0, w, h));

    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    for (out, p) in buf.make_mut_slice().iter_mut().zip(&px) {
        // Ink is never pure white, so untouched pixels become transparent.
        *out = if *p == Bgrx::WHITE { Rgba8Pixel::new(0, 0, 0, 0) } else { Rgba8Pixel::new(p.r, p.g, p.b, 255) };
    }
    Image::from_rgba8(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ink::Pt;

    #[test]
    fn scales_strokes_into_the_thumbnail() {
        let red = Bgrx::new(200, 0, 0);
        // A horizontal line across the middle of a 1200 px wide canvas.
        let pts = (0..=12).map(|i| Pt { x: i as f32 * 100.0, y: 600.0, r: 4.0 }).collect();
        let img = render(&[StrokeData { color: red, pts, layer: 0 }], 1200.0);
        let buf = img.to_rgba8().unwrap();
        assert_eq!((buf.width(), buf.height()), SIZE);
        let at = |x: u32, y: u32| buf.as_slice()[(y * SIZE.0 + x) as usize];
        assert_eq!(at(120, 120), Rgba8Pixel::new(200, 0, 0, 255), "line lands at 600 * 0.2 = 120");
        assert_eq!(at(120, 40).a, 0, "paper is transparent");
    }

    #[test]
    fn ink_left_of_the_origin_is_shifted_into_view() {
        let red = Bgrx::new(200, 0, 0);
        let pts = (0..=6).map(|i| Pt { x: -600.0 + i as f32 * 100.0, y: -100.0, r: 4.0 }).collect();
        let img = render(&[StrokeData { color: red, pts, layer: 0 }], 1200.0);
        let buf = img.to_rgba8().unwrap();
        let at = |x: u32, y: u32| buf.as_slice()[(y * SIZE.0 + x) as usize];
        assert_eq!(at(60, 1).a, 255, "the stroke now starts at the top-left");
    }
}
