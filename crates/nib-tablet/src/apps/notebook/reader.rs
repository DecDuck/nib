//! A document open in the notebook: its pages (`book.rs`), the notes on it
//! (`notes.rs`) and the page showing. The event loop moves ink between the
//! notes and the drawing as pages turn (`Ctx::show_page` in `event_loop.rs`).

use slint::{Rgb8Pixel, SharedPixelBuffer};

use super::book::{Book, DEFAULT_FONT_SIZE, FONT_SIZES, Placement};
use crate::drawing::Drawing;
use super::notes::Notes;
use crate::store::Library;

/// Page turns between flashing refreshes, which clear the ghosting that
/// quality refreshes leave (as Settings > Display says).
const FLASH_EVERY: u32 = 6;

pub struct Reader {
    /// Library path of the document.
    pub path: String,
    book: Result<Book, String>,
    pub notes: Notes,
    page: usize,
    /// Where the page showing sits on the canvas.
    place: Placement,
    turns: u32,
    /// The position or font changed since the notes were last saved.
    pub dirty: bool,
}

impl Reader {
    /// Open `path` for a canvas `size` pixels big, at the page and font size
    /// its notes remember. A document that won't open is still a Reader, one
    /// that shows the error.
    pub fn open(lib: &Library, path: &str, size: (u32, u32)) -> Reader {
        let notes = lib.load_notes(path);
        let font = if notes.font_size > 0.0 { notes.font_size } else { DEFAULT_FONT_SIZE };
        let book = lib.resolve(path).map_err(|e| e.to_string()).and_then(|file| Book::open(file, size, font));
        if let Err(e) = &book {
            eprintln!("nib-tablet: could not open {path}: {e}");
        }
        let pages = book.as_ref().map_or(0, |b| b.info().pages);
        let page = notes.page.min(pages.saturating_sub(1));
        Reader { path: path.to_owned(), book, notes, page, place: Placement { origin: (0.0, 0.0), scale: 1.0 }, turns: 0, dirty: false }
    }

    pub fn error(&self) -> Option<&str> {
        self.book.as_ref().err().map(String::as_str)
    }

    /// 0-based.
    pub fn page(&self) -> usize {
        self.page
    }

    pub fn pages(&self) -> usize {
        self.book.as_ref().map_or(0, |b| b.info().pages)
    }

    pub fn reflowable(&self) -> bool {
        self.book.as_ref().is_ok_and(|b| b.info().reflowable)
    }

    pub fn font_size(&self) -> f32 {
        if self.notes.font_size > 0.0 { self.notes.font_size } else { DEFAULT_FONT_SIZE }
    }

    /// Where the page showing sits on the canvas.
    #[cfg(test)]
    pub fn place(&self) -> Placement {
        self.place
    }

    /// The page showing, as a canvas-sized image; the pages either side are
    /// then rendered ahead.
    pub fn render(&mut self) -> Result<SharedPixelBuffer<Rgb8Pixel>, String> {
        let book = self.book.as_mut().map_err(|e| e.clone())?;
        let rendered = book.page(self.page)?;
        self.place = rendered.place;
        book.prefetch(self.page);
        Ok(rendered.image)
    }

    /// Collect pages rendered ahead.
    pub fn poll(&mut self) {
        if let Ok(book) = &mut self.book {
            book.poll();
        }
    }

    /// Go to `page` if it exists. Returns whether the page changed.
    pub fn go_to(&mut self, page: usize) -> bool {
        if page >= self.pages() || page == self.page {
            return false;
        }
        self.page = page;
        self.notes.page = page;
        self.dirty = true;
        true
    }

    pub fn turn(&mut self, delta: i32) -> bool {
        self.page.checked_add_signed(delta as isize).is_some_and(|p| self.go_to(p))
    }

    /// Count a page turn; true when this one should flash.
    pub fn count_turn(&mut self) -> bool {
        self.turns += 1;
        self.turns.is_multiple_of(FLASH_EVERY)
    }

    /// Lay a reflowable document out at `delta` points bigger. Keeps the
    /// same fraction of the way through. Returns whether anything changed.
    pub fn step_font(&mut self, delta: i32) -> bool {
        let current = self.font_size();
        let size = (current + delta as f32).clamp(FONT_SIZES.0, FONT_SIZES.1);
        let Ok(book) = &mut self.book else { return false };
        if !book.info().reflowable || size == current {
            return false;
        }
        let through = self.page as f32 / book.info().pages.max(1) as f32;
        match book.relayout(size) {
            Ok(pages) => {
                self.page = ((through * pages as f32).round() as usize).min(pages.saturating_sub(1));
                self.notes.page = self.page;
                self.notes.font_size = size;
                self.dirty = true;
                true
            }
            Err(e) => {
                eprintln!("nib-tablet: relayout failed: {e}");
                false
            }
        }
    }

    /// Put the drawing's ink (the page showing) and layers into the notes.
    /// `canvas` is the canvas's top-left on the panel.
    pub fn capture(&mut self, drawing: &Drawing, canvas: (f32, f32)) {
        if self.book.is_err() {
            return;
        }
        let p = self.place;
        let strokes = drawing.export_scaled((canvas.0 + p.origin.0, canvas.1 + p.origin.1), p.scale);
        self.notes.set_strokes(self.page, strokes);
        let (layers, current) = drawing.layers();
        self.notes.layers = layers.to_vec();
        self.notes.current_layer = current;
    }

    /// Load the page showing's ink from the notes into the drawing.
    pub fn load_ink(&self, drawing: &mut Drawing, canvas: (f32, f32), canvas_height: f32) {
        let p = self.place;
        let origin = (canvas.0 + p.origin.0, canvas.1 + p.origin.1);
        let n = &self.notes;
        drawing.load_scaled(n.strokes(self.page), &n.layers, n.current_layer, origin, p.scale, Some(canvas_height));
    }
}

#[cfg(all(test, feature = "reader"))]
mod tests {
    use super::*;
    use crate::ink::{Pt, StrokeData};
    use crate::pixel::Bgrx;
    use crate::store::tests::temp_library;

    fn library_with(name: &str) -> Library {
        let lib = temp_library(&format!("reader-{name}"));
        let data = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../nib-render/src/testdata").join(name)).unwrap();
        std::fs::write(lib.resolve(name).unwrap(), data).unwrap();
        lib
    }

    #[test]
    fn ink_follows_its_page_and_comes_back() {
        let lib = library_with("sample.pdf");
        let mut r = Reader::open(&lib, "sample.pdf", (810, 1080));
        assert_eq!((r.pages(), r.page(), r.error()), (5, 0, None));
        r.render().unwrap();
        let mut d = Drawing::new(810, 1080);
        d.set_canvas(crate::geom::DirtyRect::new(0, 0, 810, 1080));
        r.load_ink(&mut d, (0.0, 0.0), 1080.0);
        // A stroke on page 1, in page points.
        r.notes.set_strokes(0, vec![StrokeData { color: Bgrx::new(0, 0, 0), pts: vec![Pt { x: 100.0, y: 100.0, r: 1.0 }], layer: 0, highlight: false, halo: false }]);
        r.load_ink(&mut d, (0.0, 0.0), 1080.0);
        let shown = d.export((0.0, 0.0))[0].pts[0];
        let p = r.place();
        assert!((shown.x - (p.origin.0 + 100.0 * p.scale)).abs() < 0.01, "drawn where the page puts it");
        r.capture(&d, (0.0, 0.0));
        assert!((r.notes.strokes(0)[0].pts[0].x - 100.0).abs() < 0.01, "captured back in page points");

        assert!(r.turn(1) && r.page() == 1);
        assert!(!r.turn(-2), "no page before the first");
        assert!(r.go_to(4) && !r.turn(1), "nor after the last");
        assert!(r.dirty && r.notes.page == 4);
        assert_eq!((1..=6).filter(|_| r.count_turn()).count(), 1, "one flash in six turns");
    }

    #[test]
    fn reopening_remembers_the_page_and_font() {
        let lib = library_with("sample.epub");
        let mut r = Reader::open(&lib, "sample.epub", (810, 1080));
        assert!(r.reflowable());
        let pages = r.pages();
        assert!(r.step_font(4) && r.pages() > pages && r.font_size() == DEFAULT_FONT_SIZE + 4.0);
        assert!(r.go_to(3));
        lib.save_notes("sample.epub", &r.notes).unwrap();
        let again = Reader::open(&lib, "sample.epub", (810, 1080));
        assert_eq!((again.page(), again.font_size()), (3, DEFAULT_FONT_SIZE + 4.0));
    }

    #[test]
    fn a_broken_document_is_an_error_not_a_crash() {
        let lib = temp_library("reader-broken");
        std::fs::write(lib.resolve("bad.pdf").unwrap(), b"not a pdf").unwrap();
        let mut r = Reader::open(&lib, "bad.pdf", (810, 1080));
        assert!(r.error().is_some() && r.pages() == 0 && r.render().is_err());
        assert!(!r.turn(1));
    }
}
