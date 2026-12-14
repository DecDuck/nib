//! Documents (PDF, EPUB, and images, which MuPDF opens as one page) through MuPDF: a page rendered to fit an image,
//! and a document's thumbnail (its cover or a page). The tablet's reader
//! keeps its document open on a worker thread of its own (`book.rs`) and
//! renders pages through [`render`]; the server makes previews from a file's
//! bytes with [`thumbnail`], and the web UI's viewer pages with [`info`] and
//! [`page_image`].
//!
//! MuPDF's context is per thread: open and render a document on one thread.
//! Without the `documents` feature there is no MuPDF, and only the
//! constants and [`Placement`] are here.

use std::path::Path;

#[cfg(feature = "documents")]
pub use mupdf;
#[cfg(feature = "documents")]
use mupdf::{Colorspace, Document, Matrix};

#[cfg(feature = "documents")]
use crate::ink::{Layer, StrokeData};
#[cfg(feature = "documents")]
use crate::preview::Rgb;

/// The Paper Pro's resolution: 1620 x 2160 px on a 11.8" diagonal.
pub const PANEL_DPI: f32 = 229.0;
/// Font size (points) for reflowable documents until the reader changes it.
pub const DEFAULT_FONT_SIZE: f32 = 12.0;

/// Where a page sits on its image: page point `p` is at
/// `origin + p * scale` (image pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub origin: (f32, f32),
    pub scale: f32,
}

/// A document to open: a file, or its bytes and extension ("pdf", "epub",
/// "png", ...).
#[derive(Debug, Clone, Copy)]
pub enum Source<'a> {
    Path(&'a Path),
    Bytes(&'a [u8], &'a str),
}

#[cfg(feature = "documents")]
impl Source<'_> {
    fn open(self) -> Result<Document, mupdf::Error> {
        match self {
            Source::Path(path) => Document::open(path.to_string_lossy().as_ref()),
            Source::Bytes(bytes, ext) => Document::from_bytes(bytes, ext),
        }
    }

    fn cover(self) -> Option<(Vec<u8>, String)> {
        match self {
            Source::Path(path) => crate::epub::cover(std::fs::File::open(path).ok()?),
            Source::Bytes(bytes, _) => crate::epub::cover(std::io::Cursor::new(bytes)),
        }
    }

    fn name(self) -> String {
        match self {
            Source::Path(path) => path.display().to_string(),
            Source::Bytes(_, ext) => format!("a .{ext} file"),
        }
    }
}

/// A preview of a document, `size` pixels with the picture fitted and
/// centred on white: an EPUB's cover image (`epub.rs`) if it has one, else
/// `page` (the last page if past the end; the first for a reflowable book).
/// Slow (it opens the document): keep it off a UI thread.
#[cfg(feature = "documents")]
pub fn thumbnail(source: Source, page: usize, size: (u32, u32)) -> Result<Rgb, String> {
    if let Some((bytes, media)) = source.cover() {
        match Document::from_bytes(&bytes, &media).and_then(|doc| render(&doc, 0, size, None)) {
            Ok((image, _)) => return Ok(image),
            Err(e) => eprintln!("nib-render: cover of {}: {e}", source.name()),
        }
    }
    (|| {
        let mut doc = source.open()?;
        let page = if doc.is_reflowable()? {
            // A small page, so the first one shows a good part of the text.
            doc.layout(360.0, 450.0, DEFAULT_FONT_SIZE)?;
            0
        } else {
            page.min(doc.page_count()?.max(1) as usize - 1)
        };
        render(&doc, page, size, None).map(|(image, _)| image)
    })()
    .map_err(|e: mupdf::Error| e.to_string())
}

/// A document's pages, as the tablet's reader lays them out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Info {
    pub pages: usize,
    /// An EPUB (or other reflowable book): laid out to the panel at a font size.
    pub reflowable: bool,
    /// The first page's height over its width.
    pub aspect: f32,
}

/// Open `source` laid out as the tablet's reader lays it out: a reflowable
/// book in pages the panel's size at `font_size` points (0: the default), so
/// notes written on its pages land where they were written.
#[cfg(feature = "documents")]
fn open_as_read(source: Source, font_size: f32) -> Result<Document, mupdf::Error> {
    let mut doc = source.open()?;
    if doc.is_reflowable()? {
        let to_points = 72.0 / PANEL_DPI;
        let size = if font_size > 0.0 { font_size } else { DEFAULT_FONT_SIZE };
        doc.layout(crate::PANEL.0 as f32 * to_points, crate::PANEL.1 as f32 * to_points, size)?;
    }
    Ok(doc)
}

/// How many pages `source` has as the reader shows it (see [`open_as_read`]).
/// Slow (a book is laid out whole): keep it off a UI thread.
#[cfg(feature = "documents")]
pub fn info(source: Source, font_size: f32) -> Result<Info, String> {
    (|| {
        let doc = open_as_read(source, font_size)?;
        let pages = doc.page_count()?.max(0) as usize;
        let aspect = if pages > 0 {
            let b = doc.load_page(0)?.bounds()?;
            (b.y1 - b.y0).max(1.0) / (b.x1 - b.x0).max(1.0)
        } else {
            1.0
        };
        Ok(Info { pages, reflowable: doc.is_reflowable()?, aspect })
    })()
    .map_err(|e: mupdf::Error| e.to_string())
}

/// The tallest [`page_image`], in widths (a page that is one long strip).
#[cfg(feature = "documents")]
const MAX_TALL: f32 = 8.0;

/// `page` of `source` as the reader shows it, `width` pixels wide and as
/// tall as the page is for that, with `strokes` (its notes, in page points,
/// on `layers`) drawn on.
#[cfg(feature = "documents")]
pub fn page_image(source: Source, page: usize, width: u32, font_size: f32, strokes: &[StrokeData], layers: &[Layer]) -> Result<Rgb, String> {
    (|| {
        let doc = open_as_read(source, font_size)?;
        let pages = doc.page_count()?.max(0) as usize;
        if page >= pages {
            return Ok(Err(format!("there is no page {} of {pages}", page + 1)));
        }
        let b = doc.load_page(page as i32)?.bounds()?;
        let aspect = ((b.y1 - b.y0).max(1.0) / (b.x1 - b.x0).max(1.0)).min(MAX_TALL);
        let height = ((width as f32 * aspect).round() as u32).max(1);
        let (mut image, place) = render(&doc, page, (width, height), None)?;
        crate::preview::ink_on(&mut image, strokes, layers, place.origin, place.scale);
        Ok(Ok(image))
    })()
    .map_err(|e: mupdf::Error| e.to_string())?
}

/// Render `page` centred on a white image of `size`, fitted to it, or at
/// `fixed_scale` (reflowable pages, laid out at the image's size).
#[cfg(feature = "documents")]
pub fn render(doc: &Document, page: usize, size: (u32, u32), fixed_scale: Option<f32>) -> Result<(Rgb, Placement), mupdf::Error> {
    let page = doc.load_page(page as i32)?;
    let b = page.bounds()?;
    let (bw, bh) = ((b.x1 - b.x0).max(1.0), (b.y1 - b.y0).max(1.0));
    let scale = fixed_scale.unwrap_or_else(|| (size.0 as f32 / bw).min(size.1 as f32 / bh));
    let pix = page.to_pixmap(&Matrix::new_scale(scale, scale), &Colorspace::device_rgb(), false, true)?;
    let (pw, ph, stride) = (pix.width() as usize, pix.height() as usize, pix.stride() as usize);
    let (cw, ch) = (size.0 as usize, size.1 as usize);
    let (ox, oy) = (cw.saturating_sub(pw) / 2, ch.saturating_sub(ph) / 2);
    let mut image = Rgb::white(size.0, size.1);
    let samples = pix.samples();
    let n = pix.n() as usize;
    let (w, h) = (pw.min(cw), ph.min(ch));
    for y in 0..h {
        let src = &samples[y * stride..y * stride + w * n];
        let row = &mut image.data[((oy + y) * cw + ox) * 3..][..w * 3];
        if n == 3 {
            row.copy_from_slice(src);
        } else {
            for (d, s) in row.chunks_exact_mut(3).zip(src.chunks_exact(n)) {
                d.copy_from_slice(&s[..3]);
            }
        }
    }
    let origin = (ox as f32 - b.x0 * scale, oy as f32 - b.y0 * scale);
    Ok((image, Placement { origin, scale }))
}

#[cfg(all(test, feature = "documents"))]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sample(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/testdata").join(name)
    }

    #[test]
    fn thumbnails_are_the_cover_or_a_page() {
        let size = (240, 300);
        let px = |b: &Rgb, x: u32, y: u32| {
            let i = ((y * size.0 + x) * 3) as usize;
            (b.data[i], b.data[i + 1], b.data[i + 2])
        };
        // The EPUB's cover is teal, fitted to the height (2:3 in 4:5).
        let cover = thumbnail(Source::Path(&sample("sample.epub")), 0, size).unwrap();
        assert_eq!((cover.width, cover.height), size);
        let (r, g, b) = px(&cover, 120, 30);
        assert!(g > r + 40 && b > r + 40, "teal cover, got {:?}", (r, g, b));
        assert_eq!(px(&cover, 2, 150), (255, 255, 255), "white beside the cover");
        // A PDF's page: page 2 has its red box, like every page.
        let page = thumbnail(Source::Path(&sample("sample.pdf")), 1, size).unwrap();
        assert!(page.data.chunks(3).any(|p| p[0] > 180 && p[1] < 100), "the red box shows");
        assert!(thumbnail(Source::Path(&sample("sample.pdf")), 99, size).is_ok(), "a page past the end is the last");
    }

    #[test]
    fn thumbnails_from_bytes_match_the_file() {
        let size = (120, 150);
        for (name, ext) in [("sample.pdf", "pdf"), ("sample.epub", "epub")] {
            let bytes = std::fs::read(sample(name)).unwrap();
            let from_bytes = thumbnail(Source::Bytes(&bytes, ext), 0, size).unwrap();
            assert_eq!(from_bytes, thumbnail(Source::Path(&sample(name)), 0, size).unwrap(), "{name}");
        }
        assert!(thumbnail(Source::Bytes(b"not a pdf", "pdf"), 0, size).is_err());
    }

    #[test]
    fn an_image_is_a_one_page_document() {
        // A red picture twice as wide as it is tall.
        let mut red = crate::preview::Rgb::white(200, 100);
        for p in red.data.chunks_mut(3) {
            p.copy_from_slice(&[220, 30, 30]);
        }
        let png = red.png().unwrap();
        let about = info(Source::Bytes(&png, "png"), 0.0).unwrap();
        assert_eq!((about.pages, about.reflowable), (1, false));
        assert!((about.aspect - 0.5).abs() < 0.01, "{}", about.aspect);
        let shown = page_image(Source::Bytes(&png, "png"), 0, 300, 0.0, &[], &[]).unwrap();
        assert_eq!((shown.width, shown.height), (300, 150));
        assert!(shown.data.chunks(3).all(|p| p[0] > 180 && p[1] < 80), "all red");
        let card = thumbnail(Source::Bytes(&png, "png"), 0, (120, 150)).unwrap();
        assert!(card.data.chunks(3).any(|p| p[0] > 180 && p[1] < 80), "on its card");
    }

    #[test]
    fn pages_at_any_width_with_their_notes() {
        let pdf = Source::Path(&sample("sample.pdf"));
        let about = info(pdf, 0.0).unwrap();
        assert!(about.pages >= 2 && !about.reflowable);
        let plain = page_image(pdf, 1, 300, 0.0, &[], &[]).unwrap();
        assert_eq!(plain.width, 300);
        assert_eq!(plain.height, (300.0 * about.aspect).round() as u32);
        // A green mark across the page's top-left, in page points.
        let green = crate::pixel::Bgrx::new(0, 160, 0);
        let pts = (0..20).map(|i| crate::ink::Pt { x: 20.0 + i as f32 * 5.0, y: 30.0, r: 4.0 }).collect();
        let mark = StrokeData { color: green, pts, layer: 0, highlight: false, halo: false };
        let inked = page_image(pdf, 1, 300, 0.0, &[mark], &[Layer::default()]).unwrap();
        let greens = |img: &Rgb| img.data.chunks(3).filter(|p| p[1] > 120 && p[0] < 60 && p[2] < 60).count();
        assert_eq!(greens(&plain), 0);
        assert!(greens(&inked) > 50, "the note is drawn");
        assert!(page_image(pdf, about.pages, 300, 0.0, &[], &[]).is_err(), "past the end");
        // A book reflows into pages; a bigger font makes more of them.
        let epub = Source::Path(&sample("sample.epub"));
        let book = info(epub, 0.0).unwrap();
        assert!(book.reflowable && book.pages >= 1);
        assert!(info(epub, 40.0).unwrap().pages >= book.pages);
    }
}
