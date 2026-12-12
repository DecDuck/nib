//! Notes on a document (PDF, EPUB): ink per page, the layer table, and where
//! the reader was. Kept in the document's sidecar, `<file>.nib` (e.g.
//! `Book.pdf.nib`, see `store::sidecar`), so they move with it.
//!
//! Little-endian binary: `b"NIN\x02"`, `[u8 layer count, u8 current layer,
//! 0, 0]`, one flags byte per layer (bit 0 = visible, bit 1 = the Ask layer;
//! bottom layer first),
//! the 16-byte thread id (the Ask brush's conversation; zero = none yet),
//! `u32` page last read, `f32` font size in points (0 = the default; only
//! reflowable documents use it), `u32` stroke count, then per stroke `u32`
//! page, `[r, g, b, layer]` (bit 7 of `layer`: a highlighter stroke; bit 6: with a halo), `u32` point count and that many
//! `(f32 x, f32 y, f32 radius)` in page points (1/72 in) from the page's
//! top-left corner, so notes stay put whatever size the page is drawn at.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, ErrorKind};

use crate::ink::{Layer, MAX_LAYERS, Pt, StrokeData};
use crate::pixel::Bgrx;
use crate::store::Library;

/// Version 1: no thread id.
const MAGIC_V1: &[u8; 4] = b"NIN\x01";
const MAGIC: &[u8; 4] = b"NIN\x02";

#[derive(Debug, Clone, PartialEq)]
pub struct Notes {
    /// Bottom first; never empty. Shared by every page.
    pub layers: Vec<Layer>,
    pub current_layer: usize,
    /// The page the reader was on.
    pub page: usize,
    /// Font size in points for reflowable documents; 0 = the default.
    pub font_size: f32,
    /// Strokes by page; pages without ink are absent.
    pub pages: BTreeMap<usize, Vec<StrokeData>>,
    /// The Ask brush's conversation about this document.
    pub thread: super::file::Thread,
}

impl Default for Notes {
    fn default() -> Self {
        Notes { layers: vec![Layer::default()], current_layer: 0, page: 0, font_size: 0.0, pages: BTreeMap::new(), thread: [0; 16] }
    }
}

impl Notes {
    pub fn has_ink(&self) -> bool {
        self.pages.values().any(|s| !s.is_empty())
    }

    pub fn strokes(&self, page: usize) -> &[StrokeData] {
        self.pages.get(&page).map_or(&[], Vec::as_slice)
    }

    pub fn set_strokes(&mut self, page: usize, strokes: Vec<StrokeData>) {
        if strokes.is_empty() {
            self.pages.remove(&page);
        } else {
            self.pages.insert(page, strokes);
        }
    }
}

/// The notes on library path `doc` live in its sidecar.
fn notes_path(doc: &str) -> String {
    crate::store::sidecar(doc)
}

impl Library {
    /// The notes on `doc`; none yet (or unreadable) is empty notes.
    pub fn load_notes(&self, doc: &str) -> Notes {
        let read = self.resolve(&notes_path(doc)).and_then(fs::read);
        match read.and_then(|b| decode(&b)) {
            Ok(notes) => notes,
            Err(e) if e.kind() == ErrorKind::NotFound => Notes::default(),
            Err(e) => {
                eprintln!("nib-tablet: could not read notes on {doc}: {e}");
                Notes::default()
            }
        }
    }

    /// The page the document was last open at (0 if it has no notes). Reads
    /// only the head of the notes file.
    pub fn notes_page(&self, doc: &str) -> usize {
        use std::io::Read as _;
        let mut head = [0u8; 8 + MAX_LAYERS + 16 + 4];
        let Ok(mut f) = self.resolve(&notes_path(doc)).and_then(fs::File::open) else { return 0 };
        let n = f.read(&mut head).unwrap_or(0);
        let thread = match &head[..4] {
            m if m == MAGIC => 16,
            m if m == MAGIC_V1 => 0,
            _ => return 0,
        };
        let at = 8 + (head[4] as usize).min(MAX_LAYERS) + thread;
        if n < at + 4 {
            return 0;
        }
        u32::from_le_bytes(head[at..at + 4].try_into().unwrap()) as usize
    }

    pub fn save_notes(&self, doc: &str, notes: &Notes) -> io::Result<()> {
        self.write_atomic(&notes_path(doc), &encode(notes))
    }
}

pub fn encode(notes: &Notes) -> Vec<u8> {
    let layers = &notes.layers[..notes.layers.len().clamp(1, MAX_LAYERS)];
    let current = notes.current_layer.min(layers.len() - 1) as u8;
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&[layers.len() as u8, current, 0, 0]);
    out.extend(layers.iter().map(Layer::flags));
    out.extend_from_slice(&notes.thread);
    out.extend_from_slice(&(notes.page as u32).to_le_bytes());
    out.extend_from_slice(&notes.font_size.to_le_bytes());
    let count: usize = notes.pages.values().map(Vec::len).sum();
    out.extend_from_slice(&(count as u32).to_le_bytes());
    for (&page, strokes) in &notes.pages {
        for s in strokes {
            out.extend_from_slice(&(page as u32).to_le_bytes());
            out.extend_from_slice(&[s.color.r, s.color.g, s.color.b, s.layer_byte()]);
            out.extend_from_slice(&(s.pts.len() as u32).to_le_bytes());
            for p in &s.pts {
                for v in [p.x, p.y, p.r] {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
    }
    out
}

pub fn decode(bytes: &[u8]) -> io::Result<Notes> {
    let bad = || io::Error::new(ErrorKind::InvalidData, "truncated or corrupt notes");
    let mut at = 0usize;
    let mut take = |n: usize| -> io::Result<&[u8]> {
        let s = bytes.get(at..at + n).ok_or_else(bad)?;
        at += n;
        Ok(s)
    };
    let version: [u8; 4] = take(4)?.try_into().unwrap();
    if &version != MAGIC && &version != MAGIC_V1 {
        return Err(io::Error::new(ErrorKind::InvalidData, "not nib notes"));
    }
    let u32_at = |s: &[u8]| u32::from_le_bytes(s.try_into().unwrap());
    let f32_at = |s: &[u8]| f32::from_le_bytes(s.try_into().unwrap());
    let head = take(4)?.to_vec();
    let mut notes = Notes::default();
    let flags = take(head[0] as usize)?;
    notes.layers = flags.iter().take(MAX_LAYERS).map(|&f| Layer::from_flags(f)).collect();
    if notes.layers.is_empty() {
        notes.layers.push(Layer::default());
    }
    notes.current_layer = (head[1] as usize).min(notes.layers.len() - 1);
    if &version == MAGIC {
        notes.thread = take(16)?.try_into().unwrap();
    }
    notes.page = u32_at(take(4)?) as usize;
    notes.font_size = f32_at(take(4)?);
    let top = notes.layers.len() as u8 - 1;
    let count = u32_at(take(4)?);
    for _ in 0..count {
        let page = u32_at(take(4)?) as usize;
        let c = take(4)?;
        let n = u32_at(take(4)?) as usize;
        let raw = take(n.checked_mul(12).ok_or_else(bad)?)?;
        let pts = raw.as_chunks::<12>().0.iter().map(|p| Pt { x: f32_at(&p[0..4]), y: f32_at(&p[4..8]), r: f32_at(&p[8..12]) }).collect();
        let (layer, highlight, halo) = StrokeData::from_layer_byte(c[3]);
        let stroke = StrokeData { color: Bgrx::new(c[0], c[1], c[2]), pts, layer: layer.min(top), highlight, halo };
        notes.pages.entry(page).or_default().push(stroke);
    }
    Ok(notes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::temp_library;

    fn stroke(layer: u8) -> StrokeData {
        StrokeData { color: Bgrx::new(1, 2, 3), pts: vec![Pt { x: 10.5, y: 20.0, r: 0.8 }, Pt { x: 11.0, y: 21.0, r: 0.9 }], layer, highlight: layer == 1, halo: layer == 2 }
    }

    #[test]
    fn round_trip() {
        let mut notes = Notes { page: 41, font_size: 13.0, current_layer: 1, ..Notes::default() };
        notes.layers.push(Layer { visible: false, ask: true });
        notes.set_strokes(3, vec![stroke(0), stroke(1)]);
        notes.set_strokes(40, vec![stroke(1)]);
        notes.set_strokes(7, vec![]);
        assert_eq!(decode(&encode(&notes)).unwrap(), notes);
        assert!(notes.has_ink() && notes.strokes(7).is_empty() && notes.strokes(3).len() == 2);
        assert!(decode(&encode(&notes)[..20]).is_err(), "truncated");
    }

    #[test]
    fn version_1_notes_have_no_thread() {
        let mut notes = Notes { page: 9, thread: [3; 16], ..Notes::default() };
        notes.set_strokes(2, vec![stroke(0)]);
        let v2 = encode(&notes);
        assert_eq!(decode(&v2).unwrap(), notes);
        let mut v1 = MAGIC_V1.to_vec();
        v1.extend_from_slice(&v2[4..9]);
        v1.extend_from_slice(&v2[9 + 16..]);
        assert_eq!(decode(&v1).unwrap(), Notes { thread: [0; 16], ..notes });
    }

    #[test]
    fn kept_next_to_the_document_and_not_listed() {
        let lib = temp_library("notes");
        std::fs::write(lib.resolve("Book.pdf").unwrap(), b"%PDF").unwrap();
        assert_eq!(lib.load_notes("Book.pdf"), Notes::default(), "no notes yet");
        let notes = Notes { page: 5, ..Notes::default() };
        lib.save_notes("Book.pdf", &notes).unwrap();
        assert_eq!(lib.notes_page("Book.pdf"), 5);
        assert!(lib.resolve("Book.pdf.nib").unwrap().exists());
        assert_eq!(lib.load_notes("Book.pdf"), notes);
        let names: Vec<String> = lib.list("").unwrap().into_iter().map(|i| i.path).collect();
        assert_eq!(names, ["Book.pdf"], "the notes file isn't listed");
    }
}
