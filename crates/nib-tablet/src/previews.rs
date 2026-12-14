//! File card previews. Each app renders its own (`AppDef::preview`): cheap
//! ones right away ([`Preview::Now`]), slow ones (a PDF page through MuPDF)
//! as a job for the preview thread ([`Preview::Later`]), so the file list
//! never waits for them. Either way the shell makes them grey: a coloured
//! pixel on a card would send it through the slow, flashing colour waveform
//! every time a list repaints.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, SystemTime};

use slint::{Image, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};

/// Preview size in pixels: 4:5, like the file cards, and roughly their size
/// on the panel so Slint barely has to scale.
pub const SIZE: (u32, u32) = (240, 300);

/// Renders a slow preview, on the preview thread.
pub type Render = Box<dyn FnOnce() -> Result<SharedPixelBuffer<Rgb8Pixel>, String> + Send>;

/// A file card's preview, as an app answers for one of its files.
pub enum Preview {
    /// None: the card shows the type's icon.
    None,
    /// Ready now (transparent where the card's own paper should show).
    Now(SharedPixelBuffer<Rgba8Pixel>),
    /// Rendered on the preview thread; the card shows the icon (or the last
    /// preview) until it arrives. The same `key` is not rendered twice.
    Later { key: PreviewKey, render: Render },
    /// Like `Now`, but rendered only when `key` changes: the lists are
    /// refilled on every navigation, and a notebook's preview means loading
    /// the whole file.
    Kept { key: PreviewKey, render: Box<dyn FnOnce(&crate::store::Library) -> SharedPixelBuffer<Rgba8Pixel>> },
}

/// What a slow preview shows: a new modified time or `variant` (e.g. the
/// page it shows) makes a new one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreviewKey {
    pub modified: SystemTime,
    pub variant: u64,
}

fn grey(r: u8, g: u8, b: u8) -> u8 {
    ((r as u32 * 77 + g as u32 * 150 + b as u32 * 29) >> 8) as u8
}

/// A [`Preview::Now`] buffer as a grey image.
pub fn now(mut buffer: SharedPixelBuffer<Rgba8Pixel>) -> Image {
    for p in buffer.make_mut_slice() {
        let v = grey(p.r, p.g, p.b);
        (p.r, p.g, p.b) = (v, v, v);
    }
    Image::from_rgba8(buffer)
}

fn greyscale(buffer: &mut SharedPixelBuffer<Rgb8Pixel>) {
    for p in buffer.make_mut_slice() {
        let v = grey(p.r, p.g, p.b);
        *p = Rgb8Pixel::new(v, v, v);
    }
}

struct Job {
    path: String,
    key: PreviewKey,
    render: Render,
}

type Done = (String, PreviewKey, Option<SharedPixelBuffer<Rgb8Pixel>>);

/// Slow previews by library path. A missing one is asked for; the worker
/// answers a whole batch at once, so the list repaints once.
#[derive(Default)]
pub struct Previews {
    /// `None`: the file couldn't be previewed (not asked again).
    cache: HashMap<String, (PreviewKey, Option<Image>)>,
    /// [`Preview::Kept`] ones, as shown.
    kept: HashMap<String, (PreviewKey, Image)>,
    asked: HashMap<String, PreviewKey>,
    batch: Vec<Job>,
    worker: Option<(Sender<Vec<Job>>, Receiver<Vec<Done>>)>,
}

impl Previews {
    /// The preview of `path` for `key`, or what is held for it (or an empty
    /// image) while `render` runs.
    pub fn get(&mut self, path: &str, key: PreviewKey, render: Render) -> Image {
        let cached = self.cache.get(path);
        if let Some((k, image)) = cached
            && *k == key
        {
            return image.clone().unwrap_or_default();
        }
        if self.asked.get(path) != Some(&key) {
            self.asked.insert(path.to_owned(), key);
            self.batch.push(Job { path: path.to_owned(), key, render });
        }
        cached.and_then(|(_, image)| image.clone()).unwrap_or_default()
    }

    /// A [`Preview::Kept`]: the one made for `key`, or a new one. The same
    /// image each time, so a list refilled with it doesn't repaint it.
    pub fn kept(&mut self, path: &str, key: PreviewKey, render: impl FnOnce() -> SharedPixelBuffer<Rgba8Pixel>) -> Image {
        if let Some((k, image)) = self.kept.get(path)
            && *k == key
        {
            return image.clone();
        }
        let image = now(render());
        self.kept.insert(path.to_owned(), (key, image.clone()));
        image
    }

    /// Hand what [`get`](Self::get) asked for to the worker.
    pub fn send(&mut self) {
        if self.batch.is_empty() {
            return;
        }
        let (tx, _) = self.worker.get_or_insert_with(|| {
            let (job_tx, job_rx) = mpsc::channel::<Vec<Job>>();
            let (done_tx, done_rx) = mpsc::channel();
            let spawned = std::thread::Builder::new().name("previews".into()).spawn(move || {
                for jobs in job_rx {
                    let done = jobs
                        .into_iter()
                        .map(|j| {
                            let image = (j.render)()
                                .inspect_err(|e| eprintln!("nib-tablet: no preview of {}: {e}", j.path))
                                .ok()
                                .map(|mut b| {
                                    greyscale(&mut b);
                                    b
                                });
                            (j.path, j.key, image)
                        })
                        .collect();
                    if done_tx.send(done).is_err() {
                        return;
                    }
                }
            });
            if let Err(e) = spawned {
                eprintln!("nib-tablet: no preview thread: {e}");
            }
            (job_tx, done_rx)
        });
        let _ = tx.send(std::mem::take(&mut self.batch));
    }

    /// Take finished previews: the paths whose preview changed.
    pub fn poll(&mut self) -> Vec<String> {
        let mut changed = Vec::new();
        self.take(Duration::ZERO, &mut changed);
        changed
    }

    /// The preview held for `path`, whatever it was rendered for.
    pub fn cached(&self, path: &str) -> Option<Image> {
        self.cache.get(path).and_then(|(_, image)| image.clone())
    }

    /// Wait up to `timeout` for everything asked for (tests).
    #[cfg(test)]
    pub fn wait(&mut self, timeout: Duration) -> bool {
        let end = std::time::Instant::now() + timeout;
        let mut changed = Vec::new();
        while !self.asked.is_empty() && std::time::Instant::now() < end {
            self.take(Duration::from_millis(50), &mut changed);
        }
        !changed.is_empty()
    }

    fn take(&mut self, timeout: Duration, changed: &mut Vec<String>) {
        let Some((_, rx)) = &self.worker else { return };
        let mut next = if timeout.is_zero() { rx.try_recv().ok() } else { rx.recv_timeout(timeout).ok() };
        while let Some(done) = next {
            for (path, key, buffer) in done {
                if self.asked.get(&path) == Some(&key) {
                    self.asked.remove(&path);
                }
                if buffer.is_some() {
                    changed.push(path.clone());
                }
                self.cache.insert(path, (key, buffer.map(Image::from_rgb8)));
            }
            next = rx.try_recv().ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_are_grey() {
        let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(2, 1);
        buf.make_mut_slice()[0] = Rgba8Pixel::new(200, 0, 0, 255);
        let img = now(buf).to_rgba8().unwrap();
        let p = img.as_slice()[0];
        assert!(p.r == p.g && p.g == p.b && p.r < 200 && p.a == 255, "{p:?}");
        assert_eq!(img.as_slice()[1].a, 0, "transparency is kept");
    }

    #[test]
    fn slow_previews_render_once_per_key_and_come_back_grey() {
        let mut previews = Previews::default();
        let key = PreviewKey { modified: SystemTime::UNIX_EPOCH, variant: 3 };
        let red = || -> Render {
            Box::new(|| {
                let mut b = SharedPixelBuffer::<Rgb8Pixel>::new(1, 1);
                b.make_mut_slice()[0] = Rgb8Pixel::new(255, 0, 0);
                Ok(b)
            })
        };
        assert_eq!(previews.get("a.pdf", key, red()).size().width, 0, "nothing until it renders");
        previews.get("a.pdf", key, red());
        assert_eq!(previews.batch.len(), 1, "asked once");
        previews.send();
        assert!(previews.wait(Duration::from_secs(5)));
        let image = previews.get("a.pdf", key, red()).to_rgb8().unwrap();
        let p = image.as_slice()[0];
        assert!(p.r == p.g && p.g == p.b, "grey: {p:?}");
        assert!(previews.batch.is_empty(), "cached, not asked again");
    }
}
