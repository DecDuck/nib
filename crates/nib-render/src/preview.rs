//! File previews. The tablet draws its file cards from these (and greys
//! them, for the panel); the server sends them to the web UI as PNG, in
//! colour.
//!
//! - A notebook: [`sheet`], its ink on transparent (the tablet's card draws
//!   the paper), or [`page`], ink on the page as it looks in the notebook;
//!   [`whole`] for all of it (the web UI's viewer).
//! - A document: `document::thumbnail`, or `document::page_image` with its
//!   notes' ink drawn on by [`ink_on`] (feature `documents`).

use std::io;

use crate::geom::DirtyRect;
use crate::ink::{Ink, Layer, StrokeData};
use crate::notebook::{Notebook, Template};
use crate::pixel::Bgrx;

/// Ruled lines (`Template::Ruled`), in panel pixels as the notebook draws
/// them (`notebook.slint`): `RULE` apart from `RULE_TOP` down, `RULE_MARGIN`
/// in from either side.
const RULE: f32 = 72.0;
const RULE_TOP: f32 = 180.0;
const RULE_MARGIN: f32 = 60.0;
/// The ruled lines' colour (`Theme.line`).
const LINE: Bgrx = Bgrx::new(0xc8, 0xc8, 0xc8);

/// An RGB image, 3 bytes a pixel, rows top first.
#[derive(Debug, Clone, PartialEq)]
pub struct Rgb {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// An RGBA image (not premultiplied), 4 bytes a pixel, rows top first.
#[derive(Debug, Clone, PartialEq)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl Rgb {
    pub fn white(width: u32, height: u32) -> Self {
        Rgb { width, height, data: vec![255; (width * height * 3) as usize] }
    }

    pub fn png(&self) -> io::Result<Vec<u8>> {
        png(self.width, self.height, png::ColorType::Rgb, &self.data)
    }
}

impl Rgba {
    pub fn png(&self) -> io::Result<Vec<u8>> {
        png(self.width, self.height, png::ColorType::Rgba, &self.data)
    }
}

fn png(width: u32, height: u32, color: png::ColorType, data: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(color);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(io::Error::other)?;
    writer.write_image_data(data).map_err(io::Error::other)?;
    writer.finish().map_err(io::Error::other)?;
    Ok(out)
}

/// Draw `strokes` (canvas-relative panel pixels) on `px` (`size`, filled by
/// `paper` first) so that a canvas `canvas_width` wide fills the width. Ink
/// above or left of the origin (an endless canvas panned that way) is
/// shifted into view, and the paper with it. `paper` gets where the canvas
/// origin lands and the scale.
fn draw(strokes: &[StrokeData], canvas_width: f32, size: (u32, u32), paper: impl FnOnce(&mut [Bgrx], (f32, f32), f32)) -> Vec<Bgrx> {
    let (w, h) = size;
    let scale = if canvas_width > 0.0 { w as f32 / canvas_width } else { 1.0 };
    let pts = || strokes.iter().flat_map(|s| s.pts.iter());
    let min_x = pts().map(|p| p.x - p.r).fold(0.0, f32::min);
    let min_y = pts().map(|p| p.y - p.r).fold(0.0, f32::min);
    let origin = (-min_x * scale, -min_y * scale);
    let mut px = vec![Bgrx::WHITE; (w * h) as usize];
    paper(&mut px, origin, scale);
    let mut ink = Ink::default();
    ink.replace(strokes, origin, scale);
    ink.paint(&mut px, w as usize, DirtyRect::new(0, 0, w, h));
    px
}

/// `strokes` on transparent, `size` pixels, a canvas `canvas_width` wide
/// filling the width (see [`draw`]): the tablet's card draws its own paper.
pub fn sheet(strokes: &[StrokeData], canvas_width: f32, size: (u32, u32)) -> Rgba {
    let px = draw(strokes, canvas_width, size, |_, _, _| {});
    // Ink is never pure white, so untouched pixels become transparent.
    let data = px.iter().flat_map(|p| if *p == Bgrx::WHITE { [0, 0, 0, 0] } else { [p.r, p.g, p.b, 255] }).collect();
    Rgba { width: size.0, height: size.1, data }
}

/// A notebook's first page as it looks in the notebook, `size` pixels: its
/// visible ink in colour on white paper (ruled if it is), the page's width
/// filling the image, from the top.
pub fn page(notebook: &Notebook, size: (u32, u32)) -> Rgb {
    paper(notebook, &notebook.visible_strokes(), crate::PANEL.0 as f32, size)
}

/// The tallest [`whole`] notebook, in widths: an endless canvas written far
/// down is cut there.
const MAX_TALL: u32 = 12;

/// All of a notebook, `width` pixels wide: the whole page (A4), or for an
/// endless one everything written on it, from the canvas origin or the ink
/// furthest up and left, whichever is further.
pub fn whole(notebook: &Notebook, width: u32) -> Rgb {
    let strokes = notebook.visible_strokes();
    let (panel_w, panel_h) = (crate::PANEL.0 as f32, crate::PANEL.1 as f32);
    let pts = || strokes.iter().flat_map(|s| s.pts.iter());
    let min_x = pts().map(|p| p.x - p.r).fold(0.0, f32::min);
    let min_y = pts().map(|p| p.y - p.r).fold(0.0, f32::min);
    let max_x = pts().map(|p| p.x + p.r).fold(panel_w, f32::max);
    let bottom = notebook.template.page_height(panel_w).unwrap_or(panel_h);
    let max_y = pts().map(|p| p.y + p.r).fold(bottom, f32::max);
    let canvas_w = if notebook.template == Template::Infinite { max_x - min_x } else { panel_w };
    let scale = width as f32 / canvas_w;
    let height = (((max_y - min_y) * scale).ceil() as u32).clamp(1, width * MAX_TALL);
    paper(notebook, &strokes, canvas_w, (width, height))
}

/// `strokes` on the notebook's paper, a canvas `canvas_width` wide filling
/// `size`'s width.
fn paper(notebook: &Notebook, strokes: &[StrokeData], canvas_width: f32, size: (u32, u32)) -> Rgb {
    let (w, h) = size;
    let ruled = notebook.template == Template::Ruled;
    let px = draw(strokes, canvas_width, size, |px, (ox, oy), scale| {
        if !ruled {
            return;
        }
        let x0 = (ox + RULE_MARGIN * scale).max(0.0) as usize;
        let x1 = ((ox + (canvas_width - RULE_MARGIN) * scale) as usize).min(w as usize);
        let mut y = oy + RULE_TOP * scale;
        while y < h as f32 {
            if y >= 0.0 && x0 < x1 {
                let row = y as usize * w as usize;
                px[row + x0..row + x1].fill(LINE);
            }
            y += RULE * scale;
        }
    });
    Rgb { width: w, height: h, data: px.iter().flat_map(|p| [p.r, p.g, p.b]).collect() }
}

/// Draw `strokes` (on `layers`; hidden ones aren't drawn) onto `image`, point
/// `p` landing at `origin + p * scale`: a document's notes on its page.
pub fn ink_on(image: &mut Rgb, strokes: &[StrokeData], layers: &[Layer], origin: (f32, f32), scale: f32) {
    if strokes.is_empty() {
        return;
    }
    let (w, h) = (image.width, image.height);
    let mut px: Vec<Bgrx> = image.data.chunks_exact(3).map(|p| Bgrx::new(p[0], p[1], p[2])).collect();
    let mut ink = Ink::default();
    if !layers.is_empty() {
        ink.set_layers(layers, 0);
    }
    ink.replace(strokes, origin, scale);
    ink.paint(&mut px, w as usize, DirtyRect::new(0, 0, w, h));
    image.data = px.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ink::Pt;

    const SIZE: (u32, u32) = (240, 300);

    fn line(color: Bgrx, from: (f32, f32), n: usize) -> StrokeData {
        let pts = (0..=n).map(|i| Pt { x: from.0 + i as f32 * 100.0, y: from.1, r: 4.0 }).collect();
        StrokeData { color, pts, layer: 0, highlight: false, halo: false }
    }

    #[test]
    fn scales_strokes_into_the_preview() {
        // A horizontal line across the middle of a 1200 px wide canvas.
        let buf = sheet(&[line(Bgrx::new(200, 0, 0), (0.0, 600.0), 12)], 1200.0, SIZE);
        assert_eq!((buf.width, buf.height), SIZE);
        let alpha = |x: u32, y: u32| buf.data[((y * SIZE.0 + x) * 4 + 3) as usize];
        assert_eq!(alpha(120, 120), 255, "line lands at 600 * 0.2 = 120");
        assert_eq!(alpha(120, 40), 0, "paper is transparent");
    }

    #[test]
    fn ink_left_of_the_origin_is_shifted_into_view() {
        let buf = sheet(&[line(Bgrx::new(200, 0, 0), (-600.0, -100.0), 6)], 1200.0, SIZE);
        assert_eq!(buf.data[((SIZE.0 + 60) * 4 + 3) as usize], 255, "the stroke now starts at the top-left");
    }

    #[test]
    fn a_page_is_ruled_paper_with_ink_in_colour() {
        let red = Bgrx::new(200, 0, 0);
        // Thick enough to stay several pixels wide at 240 / 1620.
        let thick = StrokeData { pts: line(red, (0.0, 1080.0), 16).pts.iter().map(|p| Pt { r: 20.0, ..*p }).collect(), ..line(red, (0.0, 0.0), 0) };
        let mut nb = Notebook::new(Template::Ruled, vec![thick]);
        let at = |img: &Rgb, x: u32, y: u32| {
            let i = ((y * img.width + x) * 3) as usize;
            (img.data[i], img.data[i + 1], img.data[i + 2])
        };
        let img = page(&nb, SIZE);
        // 240 / 1620 of a panel pixel each: the line at 1080 is at y = 160,
        // the first rule at 180 at y = 26.
        assert_eq!(at(&img, 120, 160), (200, 0, 0), "ink keeps its colour");
        assert_eq!(at(&img, 120, 26), (0xc8, 0xc8, 0xc8), "a ruled line");
        assert_eq!(at(&img, 3, 26), (255, 255, 255), "the margin isn't ruled");
        assert_eq!(at(&img, 120, 20), (255, 255, 255), "paper");
        nb.template = Template::Blank;
        assert_eq!(at(&page(&nb, SIZE), 120, 26), (255, 255, 255), "blank paper");
        assert!(page(&nb, SIZE).png().unwrap().starts_with(b"\x89PNG"));
    }

    #[test]
    fn whole_notebooks_are_the_page_or_all_the_ink() {
        let red = Bgrx::new(200, 0, 0);
        let a4 = whole(&Notebook::new(Template::Ruled, vec![]), 400);
        assert_eq!((a4.width, a4.height), (400, 566), "A4: 400 * sqrt 2");
        // Endless: from the ink up and left of the origin to the ink far
        // right, at that width.
        let far = vec![line(red, (-810.0, -500.0), 0), line(red, (2430.0, 4000.0), 0)];
        let endless = whole(&Notebook::new(Template::Infinite, far), 400);
        assert_eq!(endless.width, 400);
        let span = 2430.0 + 4.0 + 810.0 + 4.0;
        assert_eq!(endless.height, ((4504.0 + 4.0) * 400.0 / span as f32).ceil() as u32);
        let tall = whole(&Notebook::new(Template::Infinite, vec![line(red, (0.0, 1e6), 0)]), 100);
        assert_eq!(tall.height, 100 * MAX_TALL, "cut, not huge");
    }

    #[test]
    fn notes_are_drawn_where_their_points_land() {
        let mut img = Rgb::white(100, 100);
        let red = Bgrx::new(200, 0, 0);
        let mark = StrokeData { pts: vec![Pt { x: 10.0, y: 10.0, r: 3.0 }, Pt { x: 20.0, y: 10.0, r: 3.0 }], ..line(red, (0.0, 0.0), 0) };
        ink_on(&mut img, std::slice::from_ref(&mark), &[], (20.0, 30.0), 2.0);
        let at = |img: &Rgb, x: u32, y: u32| img.data[((y * 100 + x) * 3) as usize];
        assert_eq!(at(&img, 50, 50), 200, "(15, 10) * 2 + (20, 30)");
        assert_eq!(at(&img, 50, 80), 255);
        let mut hidden = Rgb::white(100, 100);
        ink_on(&mut hidden, &[mark], &[Layer { visible: false, ..Layer::default() }], (20.0, 30.0), 2.0);
        assert_eq!(at(&hidden, 50, 50), 255, "a hidden layer isn't drawn");
    }
}
