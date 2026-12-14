//! Documents (PDF, EPUB) as pages, rendered by MuPDF on a worker thread.
//!
//! MuPDF's context is per thread, so the worker opens the document and does
//! all the rendering; the UI thread asks for pages and gets back canvas-sized
//! RGB images with the page centred on white, plus where the page sits on
//! them (for ink, which is stored in page points). The pages either side of
//! the one showing are rendered ahead, so a page turn is usually instant.
//!
//! PDF pages are fitted to the canvas. Reflowable documents (EPUB) are laid
//! out at the panel's physical resolution, so a 12 pt font is 12 pt on the
//! glass, into pages exactly the canvas size.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use slint::{Rgb8Pixel, SharedPixelBuffer};

pub use nib_render::document::{DEFAULT_FONT_SIZE, Placement};

pub const FONT_SIZES: (f32, f32) = (7.0, 32.0);
/// Rendered pages kept: the current one and those around it.
const CACHE: usize = 5;
/// Longest wait for the worker (opening a huge file, a slow first page).
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct Rendered {
    pub image: SharedPixelBuffer<Rgb8Pixel>,
    pub place: Placement,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Info {
    pub pages: usize,
    pub reflowable: bool,
}

enum Request {
    Render { page: usize, layout: u32 },
    Layout { font_size: f32, layout: u32 },
}

enum Reply {
    Opened(Result<Info, String>),
    Page { page: usize, layout: u32, result: Result<Rendered, String> },
    Laid { layout: u32, pages: usize },
}

pub struct Book {
    tx: Sender<Request>,
    rx: Receiver<Reply>,
    info: Info,
    /// Bumped by [`Book::relayout`]: renders of an older layout are dropped.
    layout: u32,
    cache: Vec<(usize, Rendered)>,
    /// Pages asked for and not back yet (this generation).
    asked: Vec<usize>,
}

/// A preview of the document at `path`, `size` pixels with the picture
/// fitted and centred on white (`nib_render::document::thumbnail`): an
/// EPUB's cover, else `page`. Slow (it opens the document): call it off the
/// UI thread.
pub fn thumbnail(path: &Path, page: usize, size: (u32, u32)) -> Result<SharedPixelBuffer<Rgb8Pixel>, String> {
    worker::thumbnail(path, page, size)
}

impl Book {
    /// Open `path` for a canvas of `size` pixels. Blocks until the document
    /// is open (or failed).
    pub fn open(path: PathBuf, size: (u32, u32), font_size: f32) -> Result<Book, String> {
        let (tx, worker_rx) = mpsc::channel();
        let (worker_tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("nib-book".into())
            .spawn(move || worker::run(path, size, font_size, worker_rx, worker_tx))
            .map_err(|e| e.to_string())?;
        match rx.recv_timeout(TIMEOUT) {
            Ok(Reply::Opened(Ok(info))) => Ok(Book { tx, rx, info, layout: 0, cache: Vec::new(), asked: Vec::new() }),
            Ok(Reply::Opened(Err(e))) => Err(e),
            Ok(_) => Err("unexpected reply from the reader".into()),
            Err(_) => Err("the document took too long to open".into()),
        }
    }

    pub fn info(&self) -> Info {
        self.info
    }

    /// Page `page` (0-based), from the cache or rendered now (blocking).
    pub fn page(&mut self, page: usize) -> Result<Rendered, String> {
        self.poll();
        if let Some((_, r)) = self.cache.iter().find(|(p, _)| *p == page) {
            return Ok(r.clone());
        }
        self.ask(page);
        loop {
            let reply = self.rx.recv_timeout(TIMEOUT).map_err(|_| "the page took too long to render".to_string())?;
            if let Some(result) = self.take(reply, page) {
                return result;
            }
        }
    }

    /// Render the pages either side of `page` in the background.
    pub fn prefetch(&mut self, page: usize) {
        for p in [page + 1, page.wrapping_sub(1)] {
            if p < self.info.pages && !self.cache.iter().any(|(c, _)| *c == p) {
                self.ask(p);
            }
        }
    }

    /// Collect finished background renders.
    pub fn poll(&mut self) {
        while let Ok(reply) = self.rx.try_recv() {
            self.take(reply, usize::MAX);
        }
    }

    /// Lay a reflowable document out again at `font_size`. Blocks; returns
    /// the new page count.
    pub fn relayout(&mut self, font_size: f32) -> Result<usize, String> {
        self.layout += 1;
        self.cache.clear();
        self.asked.clear();
        self.tx.send(Request::Layout { font_size, layout: self.layout }).map_err(|_| "the reader stopped".to_string())?;
        loop {
            match self.rx.recv_timeout(TIMEOUT).map_err(|_| "layout took too long".to_string())? {
                Reply::Laid { layout, pages } if layout == self.layout => {
                    self.info.pages = pages;
                    return Ok(pages);
                }
                _ => {}
            }
        }
    }

    fn ask(&mut self, page: usize) {
        if !self.asked.contains(&page) && self.tx.send(Request::Render { page, layout: self.layout }).is_ok() {
            self.asked.push(page);
        }
    }

    /// File a reply; returns the result if it is page `want`.
    fn take(&mut self, reply: Reply, want: usize) -> Option<Result<Rendered, String>> {
        let Reply::Page { page, layout, result } = reply else { return None };
        if layout != self.layout {
            return None;
        }
        self.asked.retain(|&p| p != page);
        if let Ok(r) = &result {
            self.cache.retain(|(p, _)| *p != page);
            self.cache.push((page, r.clone()));
            if self.cache.len() > CACHE {
                // Drop the page farthest from the one just rendered.
                let far = (0..self.cache.len()).max_by_key(|&i| self.cache[i].0.abs_diff(page)).unwrap();
                self.cache.remove(far);
            }
        }
        (page == want).then_some(result)
    }
}

#[cfg(feature = "reader")]
mod worker {
    use super::*;
    use nib_render::document::{self, PANEL_DPI, Source, mupdf};
    use nib_render::preview::Rgb;
    use mupdf::{Context, Document};

    /// Page margins for reflowable documents (MuPDF's default is none).
    const USER_CSS: &str = "@page { margin: 1.3cm 1.2cm 1.5cm 1.2cm; }";

    pub fn run(path: PathBuf, size: (u32, u32), font_size: f32, rx: Receiver<Request>, tx: Sender<Reply>) {
        let mut ctx = Context::get();
        let _ = ctx.set_user_css(USER_CSS);
        let scale = PANEL_DPI / 72.0;
        // A reflowable page is the canvas, in points.
        let (w, h) = (size.0 as f32 / scale, size.1 as f32 / scale);
        let opened = (|| -> Result<(Document, Info), mupdf::Error> {
            let mut doc = Document::open(path.to_string_lossy().as_ref())?;
            let reflowable = doc.is_reflowable()?;
            if reflowable {
                doc.layout(w, h, font_size)?;
            }
            let pages = doc.page_count()?.max(0) as usize;
            Ok((doc, Info { pages, reflowable }))
        })();
        let (mut doc, info) = match opened {
            Ok(o) => o,
            Err(e) => {
                let _ = tx.send(Reply::Opened(Err(e.to_string())));
                return;
            }
        };
        if tx.send(Reply::Opened(Ok(info))).is_err() {
            return;
        }
        for request in rx {
            let reply = match request {
                Request::Render { page, layout } => {
                    let result = render(&doc, page, size, info.reflowable.then_some(scale)).map_err(|e| e.to_string());
                    Reply::Page { page, layout, result }
                }
                Request::Layout { font_size, layout } => {
                    let pages = doc.layout(w, h, font_size).and_then(|_| doc.page_count()).map_or(0, |n| n.max(0) as usize);
                    Reply::Laid { layout, pages }
                }
            };
            if tx.send(reply).is_err() {
                return;
            }
        }
    }

    pub fn thumbnail(path: &Path, page: usize, size: (u32, u32)) -> Result<SharedPixelBuffer<Rgb8Pixel>, String> {
        document::thumbnail(Source::Path(path), page, size).map(|image| buffer(&image))
    }

    /// Render `page` centred on a white canvas-sized image (`document::render`).
    fn render(doc: &Document, page: usize, size: (u32, u32), fixed_scale: Option<f32>) -> Result<Rendered, mupdf::Error> {
        let (image, place) = document::render(doc, page, size, fixed_scale)?;
        Ok(Rendered { image: buffer(&image), place })
    }

    fn buffer(image: &Rgb) -> SharedPixelBuffer<Rgb8Pixel> {
        let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(image.width, image.height);
        buf.make_mut_bytes().copy_from_slice(&image.data);
        buf
    }
}

#[cfg(not(feature = "reader"))]
mod worker {
    use super::*;

    const MISSING: &str = "PDF and EPUB support isn't in this build (the reader feature)";

    pub fn run(_: PathBuf, _: (u32, u32), _: f32, _: Receiver<Request>, tx: Sender<Reply>) {
        let _ = tx.send(Reply::Opened(Err(MISSING.into())));
    }

    pub fn thumbnail(_: &Path, _: usize, _: (u32, u32)) -> Result<SharedPixelBuffer<Rgb8Pixel>, String> {
        Err(MISSING.into())
    }
}

#[cfg(all(test, feature = "reader"))]
mod tests {
    use super::*;
    use nib_render::document::PANEL_DPI;

    fn sample(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../nib-render/src/testdata").join(name)
    }

    #[test]
    fn pdf_pages_are_fitted_and_centred() {
        let mut book = Book::open(sample("sample.pdf"), (810, 1080), DEFAULT_FONT_SIZE).unwrap();
        assert_eq!(book.info(), Info { pages: 5, reflowable: false });
        let page = book.page(0).unwrap();
        assert_eq!((page.image.width(), page.image.height()), (810, 1080));
        // A4 (595 x 842 pt) fitted to 810 x 1080: height-limited.
        let s = page.place.scale;
        assert!((s - 1080.0 / 842.0).abs() < 1e-3, "{s}");
        assert!(page.place.origin.0 > 0.0 && page.place.origin.1.abs() < 1.0, "centred across: {:?}", page.place);
        let px = page.image.as_bytes();
        assert_eq!(&px[..3], &[255, 255, 255], "white margin");
        assert!(px.chunks(3).any(|p| p[0] < 100), "there is text");
        book.prefetch(0);
        std::thread::sleep(Duration::from_millis(300));
        book.poll();
        assert!(book.cache.iter().any(|(p, _)| *p == 1), "page 2 rendered ahead");
        assert!(book.page(99).is_err(), "out of range");
    }

    #[test]
    fn epub_reflows_with_the_font_size() {
        let mut book = Book::open(sample("sample.epub"), (810, 1080), DEFAULT_FONT_SIZE).unwrap();
        let info = book.info();
        assert!(info.reflowable && info.pages > 1, "{info:?}");
        assert_eq!(book.page(0).unwrap().place.scale, PANEL_DPI / 72.0);
        let bigger = book.relayout(20.0).unwrap();
        assert!(bigger > info.pages, "{bigger} pages at 20 pt vs {} at 12", info.pages);
        assert!(book.page(bigger - 1).is_ok());
    }

    #[test]
    fn thumbnails_come_from_nib_render() {
        let cover = thumbnail(&sample("sample.epub"), 0, (240, 300)).unwrap();
        assert_eq!((cover.width(), cover.height()), (240, 300));
        assert!(thumbnail(&sample("missing.pdf"), 0, (240, 300)).is_err());
    }

    #[test]
    fn a_broken_file_fails_to_open() {
        let dir = std::env::temp_dir().join(format!("nib-book-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.pdf");
        std::fs::write(&bad, vec![0u8; 100]).unwrap();
        assert!(Book::open(bad, (810, 1080), DEFAULT_FONT_SIZE).is_err());
    }
}
