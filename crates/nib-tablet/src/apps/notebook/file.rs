//! The notebook file (`*.ink`): little-endian binary,
//! `b"NIB\x04"`, `[u8 template, u8 layer count, u8 current layer, 0]`, one
//! flags byte per layer (bit 0 = visible, bit 1 = the Ask layer), the 16-byte thread id (the Ask
//! brush's conversation; zero = none yet), `u32` stroke count, then per
//! stroke `[r, g, b, layer]` (bit 7 of `layer`: a highlighter stroke; bit 6: with a halo, an Ask reply), `u32`
//! point count and that many `(f32 x, f32 y, f32 radius)`. Version 3 files
//! (`b"NIB\x03"`) have no thread id. Version 2 files
//! (`b"NIB\x02"`, `[template, 0, 0, 0]`, no layer table, the fourth colour
//! byte 0) are read as one layer; version 1 (`b"NIB\x01"`, no template word)
//! as blank pages. Points are panel pixels relative to the top-left of the
//! page (canvas origin, unscrolled), so ink stays put if the chrome changes.

use std::fs;
use std::io::{self, ErrorKind};

use crate::ink::{Layer, MAX_LAYERS, Pt, StrokeData};
use crate::pixel::Bgrx;
use crate::store::Library;

const MAGIC_V1: &[u8; 4] = b"NIB\x01";
const MAGIC_V2: &[u8; 4] = b"NIB\x02";
const MAGIC_V3: &[u8; 4] = b"NIB\x03";
const MAGIC: &[u8; 4] = b"NIB\x04";
pub const NOTEBOOK_EXT: &str = "ink";

/// A notebook's page style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Template {
    /// A4 portrait, blank.
    #[default]
    Blank,
    /// A4 portrait with 8 mm ruled lines.
    Ruled,
    /// Blank and endless: pans in every direction.
    Infinite,
}

impl Template {
    /// The id the UI uses (`notebook-template`, template picker).
    pub fn as_str(self) -> &'static str {
        match self {
            Template::Blank => "blank",
            Template::Ruled => "ruled",
            Template::Infinite => "infinite",
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id {
            "ruled" => Template::Ruled,
            "infinite" => Template::Infinite,
            _ => Template::Blank,
        }
    }

    fn to_byte(self) -> u8 {
        self as u8
    }

    fn from_byte(b: u8) -> Self {
        match b {
            1 => Template::Ruled,
            2 => Template::Infinite,
            _ => Template::Blank,
        }
    }

    /// Page height for a page `width` wide; `None` = unbounded.
    pub fn page_height(self, width: f32) -> Option<f32> {
        match self {
            Template::Infinite => None,
            Template::Blank | Template::Ruled => Some(width * std::f32::consts::SQRT_2),
        }
    }
}

/// Everything in a notebook file.
#[derive(Debug, Clone, PartialEq)]
pub struct Notebook {
    pub template: Template,
    pub strokes: Vec<StrokeData>,
    /// Bottom first; never empty.
    pub layers: Vec<Layer>,
    pub current_layer: usize,
    /// The Ask brush's conversation about this notebook (see `ask.rs`).
    pub thread: Thread,
}

/// The id of the Ask brush's conversation about a notebook or document, kept
/// in its file so it survives renames; all zero until something is asked.
pub type Thread = [u8; 16];

impl Default for Notebook {
    fn default() -> Self {
        Notebook {
            template: Template::default(),
            strokes: Vec::new(),
            layers: vec![Layer::default()],
            current_layer: 0,
            thread: [0; 16],
        }
    }
}

impl Notebook {
    pub fn new(template: Template, strokes: Vec<StrokeData>) -> Self {
        Notebook { template, strokes, ..Default::default() }
    }

    /// Strokes on visible layers (for thumbnails).
    pub fn visible_strokes(&self) -> Vec<StrokeData> {
        let shown = |l: u8| self.layers.get(l as usize).is_none_or(|l| l.visible);
        self.strokes.iter().filter(|s| shown(s.layer)).cloned().collect()
    }
}

/// Notebook files in the library.
impl Library {
    /// A notebook; a missing file is an empty blank notebook.
    pub fn load_notebook(&self, path: &str) -> io::Result<Notebook> {
        match fs::read(self.resolve(path)?) {
            Ok(bytes) => decode(&bytes),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Notebook::default()),
            Err(e) => Err(e),
        }
    }

    /// Write a notebook atomically (temp file + rename), creating its folder.
    pub fn save_notebook(&self, path: &str, notebook: &Notebook) -> io::Result<()> {
        self.write_atomic(path, &encode(notebook))
    }

    /// Create an empty notebook "Notebook N" in `folder`; returns its path.
    pub fn create_notebook(&self, folder: &str, template: Template) -> io::Result<String> {
        let dir = self.resolve(folder)?;
        fs::create_dir_all(&dir)?;
        let n = (1..).find(|n| !dir.join(format!("Notebook {n}.{NOTEBOOK_EXT}")).exists()).unwrap_or(1);
        let name = format!("Notebook {n}.{NOTEBOOK_EXT}");
        let rel = if folder.is_empty() { name } else { format!("{}/{name}", folder.trim_end_matches('/')) };
        self.save_notebook(&rel, &Notebook::new(template, Vec::new()))?;
        Ok(rel)
    }
}

pub fn encode(notebook: &Notebook) -> Vec<u8> {
    let strokes = &notebook.strokes;
    let points: usize = strokes.iter().map(|s| s.pts.len()).sum();
    let mut out = Vec::with_capacity(12 + strokes.len() * 8 + points * 12);
    let layers = &notebook.layers[..notebook.layers.len().clamp(1, MAX_LAYERS)];
    let current = notebook.current_layer.min(layers.len() - 1) as u8;
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&[notebook.template.to_byte(), layers.len() as u8, current, 0]);
    out.extend(layers.iter().map(Layer::flags));
    out.extend_from_slice(&notebook.thread);
    out.extend_from_slice(&(strokes.len() as u32).to_le_bytes());
    for s in strokes {
        out.extend_from_slice(&[s.color.r, s.color.g, s.color.b, s.layer_byte()]);
        out.extend_from_slice(&(s.pts.len() as u32).to_le_bytes());
        for p in &s.pts {
            for v in [p.x, p.y, p.r] {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    out
}

pub fn decode(bytes: &[u8]) -> io::Result<Notebook> {
    let bad = || io::Error::new(ErrorKind::InvalidData, "truncated or corrupt notebook");
    let mut at = 0usize;
    let mut take = |n: usize| -> io::Result<&[u8]> {
        let s = bytes.get(at..at + n).ok_or_else(bad)?;
        at += n;
        Ok(s)
    };
    let mut nb = Notebook::default();
    let version: [u8; 4] = take(4)?.try_into().unwrap();
    match &version {
        m if m == MAGIC || m == MAGIC_V3 => {
            let head = take(4)?.to_vec();
            nb.template = Template::from_byte(head[0]);
            let flags = take(head[1] as usize)?;
            nb.layers = flags.iter().take(MAX_LAYERS).map(|&f| Layer::from_flags(f)).collect();
            if nb.layers.is_empty() {
                nb.layers.push(Layer::default());
            }
            nb.current_layer = (head[2] as usize).min(nb.layers.len() - 1);
            if m == MAGIC {
                nb.thread = take(16)?.try_into().unwrap();
            }
        }
        m if m == MAGIC_V2 => nb.template = Template::from_byte(take(4)?[0]),
        m if m == MAGIC_V1 => {}
        _ => return Err(io::Error::new(ErrorKind::InvalidData, "not a nib notebook")),
    }
    let layered = &version == MAGIC || &version == MAGIC_V3;
    let top = nb.layers.len() as u8 - 1;
    let u32_at = |s: &[u8]| u32::from_le_bytes(s.try_into().unwrap());
    let f32_at = |s: &[u8]| f32::from_le_bytes(s.try_into().unwrap());
    let count = u32_at(take(4)?) as usize;
    let mut strokes = Vec::with_capacity(count.min(1 << 16));
    for _ in 0..count {
        let c = take(4)?;
        let color = Bgrx::new(c[0], c[1], c[2]);
        let (layer, highlight, halo) = StrokeData::from_layer_byte(c[3]);
        let layer = if layered { layer.min(top) } else { 0 };
        let n = u32_at(take(4)?) as usize;
        let raw = take(n.checked_mul(12).ok_or_else(bad)?)?;
        let pts = raw.as_chunks::<12>().0.iter().map(|p| Pt { x: f32_at(&p[0..4]), y: f32_at(&p[4..8]), r: f32_at(&p[8..12]) }).collect();
        strokes.push(StrokeData { color, pts, layer, highlight, halo });
    }
    nb.strokes = strokes;
    Ok(nb)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::store::tests::temp_library;

    fn stroke(color: Bgrx, n: usize) -> StrokeData {
        StrokeData { color, pts: (0..n).map(|i| Pt { x: i as f32, y: 2.0 * i as f32, r: 1.5 }).collect(), layer: 0, highlight: false, halo: false }
    }

    fn notebook(strokes: Vec<StrokeData>) -> Notebook {
        Notebook::new(Template::Ruled, strokes)
    }

    #[test]
    fn round_trip() {
        let nb = notebook(vec![stroke(Bgrx::new(200, 10, 20), 3), stroke(Bgrx::new(0, 0, 0), 1)]);
        assert_eq!(decode(&encode(&nb)).unwrap(), nb);
    }

    #[test]
    fn layers_round_trip() {
        let mut nb = notebook(vec![
            stroke(Bgrx::new(1, 2, 3), 2),
            StrokeData { layer: 2, ..stroke(Bgrx::new(0, 0, 0), 1) },
            StrokeData { layer: 1, highlight: true, ..stroke(Bgrx::new(255, 220, 0), 3) },
        ]);
        nb.layers = vec![Layer::default(), Layer { visible: false, ask: false }, Layer { visible: true, ask: true }];
        nb.current_layer = 2;
        assert_eq!(decode(&encode(&nb)).unwrap(), nb);
        assert_eq!(nb.visible_strokes().len(), 2);
    }

    /// A version 3 file: no thread id.
    fn v3_bytes(nb: &Notebook) -> Vec<u8> {
        let v4 = encode(nb);
        let n = nb.layers.len();
        let mut v3 = MAGIC_V3.to_vec();
        v3.extend_from_slice(&v4[4..8 + n]);
        v3.extend_from_slice(&v4[8 + n + 16..]);
        v3
    }

    /// A version 2 file: no layer table, the fourth colour byte 0.
    fn v2_bytes(nb: &Notebook) -> Vec<u8> {
        let v4 = encode(nb);
        let n = nb.layers.len();
        let mut v2 = MAGIC_V2.to_vec();
        v2.extend_from_slice(&[v4[4], 0, 0, 0]);
        v2.extend_from_slice(&v4[8 + n + 16..]);
        v2
    }

    #[test]
    fn threads_round_trip_and_version_3_files_have_none() {
        let mut nb = notebook(vec![stroke(Bgrx::new(1, 2, 3), 2)]);
        nb.layers = vec![Layer::default(), Layer { visible: false, ask: false }];
        nb.thread = [7; 16];
        assert_eq!(decode(&encode(&nb)).unwrap(), nb);
        let old = decode(&v3_bytes(&nb)).unwrap();
        assert_eq!(old, Notebook { thread: [0; 16], ..nb });
    }

    #[test]
    fn reads_version_2_files_as_one_layer() {
        let nb = notebook(vec![stroke(Bgrx::new(1, 2, 3), 2)]);
        assert_eq!(decode(&v2_bytes(&nb)).unwrap(), nb);
    }

    #[test]
    fn reads_version_1_files_as_blank() {
        let v2 = v2_bytes(&notebook(vec![stroke(Bgrx::new(1, 2, 3), 2)]));
        let mut v1 = MAGIC_V1.to_vec();
        v1.extend_from_slice(&v2[8..]);
        let nb = decode(&v1).unwrap();
        assert_eq!((nb.template, nb.strokes.len()), (Template::Blank, 1));
    }

    #[test]
    fn corrupt_files_are_errors() {
        let mut bytes = encode(&notebook(vec![stroke(Bgrx::WHITE, 4)]));
        bytes.truncate(bytes.len() - 1);
        assert!(decode(&bytes).is_err());
        assert!(decode(b"PNG\x01\0\0\0\0").is_err());
        // A huge declared point count must not allocate or panic.
        let mut huge = encode(&notebook(vec![stroke(Bgrx::WHITE, 0)]));
        huge[33..37].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode(&huge).is_err());
    }

    #[test]
    fn create_save_and_load() {
        let lib = temp_library("notebook-file");
        let a = lib.create_notebook("", Template::Blank).unwrap();
        let b = lib.create_notebook("", Template::Infinite).unwrap();
        assert_eq!((a.as_str(), b.as_str()), ("Notebook 1.ink", "Notebook 2.ink"));
        let c = lib.create_notebook("Work", Template::Ruled).unwrap();
        assert_eq!(c, "Work/Notebook 1.ink");
        assert_eq!(lib.load_notebook(&b).unwrap().template, Template::Infinite);
        lib.save_notebook(&c, &notebook(vec![stroke(Bgrx::new(1, 2, 3), 5)])).unwrap();
        assert_eq!(lib.load_notebook(&c).unwrap().strokes[0].pts.len(), 5);
        assert_eq!(lib.load_notebook("Missing.ink").unwrap(), Notebook::default());
        assert!(lib.load_notebook("../x.ink").is_err());
        assert!(lib.save_notebook("a/../../x.ink", &Notebook::default()).is_err());
    }
}
