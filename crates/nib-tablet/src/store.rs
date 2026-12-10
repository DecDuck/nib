//! The on-disk library: a folder tree of notebooks (`*.ink`) and documents.
//!
//! A notebook file is little-endian binary:
//! `b"NIB\x03"`, `[u8 template, u8 layer count, u8 current layer, 0]`, one
//! flags byte per layer (bit 0 = visible), `u32` stroke count, then per
//! stroke `[r, g, b, layer]`, `u32` point count and that many
//! `(f32 x, f32 y, f32 radius)`. Version 2 files (`b"NIB\x02"`,
//! `[template, 0, 0, 0]`, no layer table, the fourth colour byte 0) are read
//! as one layer; version 1 (`b"NIB\x01"`, no template word) as blank pages.
//! Points are panel pixels relative to the top-left of the page (canvas
//! origin, unscrolled), so ink stays put if the chrome changes.

use std::fs;
use std::io::{self, ErrorKind};

use crate::filetypes;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::ink::{Layer, MAX_LAYERS, Pt, StrokeData};
use crate::pixel::Bgrx;

const MAGIC_V1: &[u8; 4] = b"NIB\x01";
const MAGIC_V2: &[u8; 4] = b"NIB\x02";
const MAGIC: &[u8; 4] = b"NIB\x03";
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
}

impl Default for Notebook {
    fn default() -> Self {
        Notebook { template: Template::default(), strokes: Vec::new(), layers: vec![Layer::default()], current_layer: 0 }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Folder,
    Notebook,
    /// Any other file with a registered type (`filetypes.rs`).
    Document,
}

impl Kind {
    /// The name the UI uses (`FileEntry.kind`).
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Folder => "folder",
            Kind::Notebook => "notebook",
            Kind::Document => "document",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Item {
    /// Shown name (file stem for notebooks and documents).
    pub name: String,
    /// Relative to the library root, `/`-separated.
    pub path: String,
    pub kind: Kind,
    /// Lower-case extension ("" for folders).
    pub ext: String,
    pub modified: SystemTime,
    /// Children for folders, bytes for documents, strokes for notebooks.
    pub size: u64,
}

pub struct Library {
    root: PathBuf,
}

/// Where the library lives: `NIB_DATA`, else a per-target default.
pub fn default_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("NIB_DATA") {
        return dir.into();
    }
    if cfg!(feature = "device") { "/home/root/nib/data".into() } else { std::env::temp_dir().join("nib-data") }
}

impl Library {
    pub fn open(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    /// Resolve a library path, refusing anything that would leave the root.
    pub fn resolve(&self, rel: &str) -> io::Result<PathBuf> {
        let mut out = self.root.clone();
        for part in rel.split('/').filter(|p| !p.is_empty()) {
            if part == "." || part == ".." || part.contains('\\') {
                return Err(io::Error::new(ErrorKind::InvalidInput, format!("bad library path {rel:?}")));
            }
            out.push(part);
        }
        Ok(out)
    }

    /// One folder's contents: folders first, then by name (case-insensitive).
    /// Hidden files and unknown types are skipped.
    pub fn list(&self, folder: &str) -> io::Result<Vec<Item>> {
        let dir = self.resolve(folder)?;
        let mut items = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if file_name.starts_with('.') {
                continue;
            }
            let meta = entry.metadata()?;
            let path = Path::new(&file_name);
            let (kind, name, ext) = if meta.is_dir() {
                (Kind::Folder, file_name.clone(), String::new())
            } else {
                // Only files some app can open are listed.
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
                let kind = match filetypes::lookup(&ext) {
                    Some(_) if ext == NOTEBOOK_EXT => Kind::Notebook,
                    Some(_) => Kind::Document,
                    None => continue,
                };
                (kind, path.file_stem().unwrap_or_default().to_string_lossy().into_owned(), ext)
            };
            let size = match kind {
                Kind::Folder => fs::read_dir(entry.path()).map_or(0, |d| d.count() as u64),
                Kind::Notebook => stroke_count(&entry.path()).unwrap_or(0),
                _ => meta.len(),
            };
            let rel = if folder.is_empty() { file_name } else { format!("{}/{file_name}", folder.trim_end_matches('/')) };
            items.push(Item { name, path: rel, kind, ext, modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), size });
        }
        items.sort_by(|a, b| {
            (a.kind != Kind::Folder).cmp(&(b.kind != Kind::Folder)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(items)
    }

    /// Notebooks anywhere in the library, most recently changed first.
    pub fn recent(&self, limit: usize) -> Vec<Item> {
        let mut out = Vec::new();
        let mut folders = vec![String::new()];
        while let Some(folder) = folders.pop() {
            for item in self.list(&folder).unwrap_or_default() {
                match item.kind {
                    Kind::Folder => folders.push(item.path),
                    Kind::Notebook => out.push(item),
                    _ => {}
                }
            }
        }
        out.sort_by_key(|i| std::cmp::Reverse(i.modified));
        out.truncate(limit);
        out
    }

    /// A notebook; a missing file is an empty blank notebook.
    pub fn load(&self, path: &str) -> io::Result<Notebook> {
        match fs::read(self.resolve(path)?) {
            Ok(bytes) => decode(&bytes),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Notebook::default()),
            Err(e) => Err(e),
        }
    }

    /// Write a notebook atomically (temp file + rename), creating its folder.
    pub fn save(&self, path: &str, notebook: &Notebook) -> io::Result<()> {
        self.write_atomic(path, &encode(notebook))
    }

    /// Write `bytes` to a library path via a temp file and rename, so a
    /// crash never leaves half a file. Creates the folder.
    pub fn write_atomic(&self, path: &str, bytes: &[u8]) -> io::Result<()> {
        let file = self.resolve(path)?;
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut tmp = file.clone().into_os_string();
        tmp.push(".tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &file)
    }

    /// Create an empty notebook "Notebook N" in `folder`; returns its path.
    pub fn create_notebook(&self, folder: &str, template: Template) -> io::Result<String> {
        let dir = self.resolve(folder)?;
        fs::create_dir_all(&dir)?;
        let n = (1..).find(|n| !dir.join(format!("Notebook {n}.{NOTEBOOK_EXT}")).exists()).unwrap_or(1);
        let name = format!("Notebook {n}.{NOTEBOOK_EXT}");
        let rel = if folder.is_empty() { name } else { format!("{}/{name}", folder.trim_end_matches('/')) };
        self.save(&rel, &Notebook::new(template, Vec::new()))?;
        Ok(rel)
    }
}

/// Parent folder of a library path ("" for the root).
pub fn parent(path: &str) -> &str {
    path.trim_end_matches('/').rsplit_once('/').map_or("", |(p, _)| p)
}

fn stroke_count(file: &Path) -> io::Result<u64> {
    let mut head = [0u8; 12 + MAX_LAYERS];
    let mut f = fs::File::open(file)?;
    let n = io::Read::read(&mut f, &mut head)?;
    let layers = head[5] as usize;
    let count = match &head[..4] {
        m if m == MAGIC && layers <= MAX_LAYERS && n >= 12 + layers => &head[8 + layers..12 + layers],
        m if m == MAGIC_V2 && n >= 12 => &head[8..12],
        m if m == MAGIC_V1 && n >= 8 => &head[4..8],
        _ => return Err(io::Error::new(ErrorKind::InvalidData, "not a nib notebook")),
    };
    Ok(u32::from_le_bytes(count.try_into().unwrap()).into())
}

pub fn encode(notebook: &Notebook) -> Vec<u8> {
    let strokes = &notebook.strokes;
    let points: usize = strokes.iter().map(|s| s.pts.len()).sum();
    let mut out = Vec::with_capacity(12 + strokes.len() * 8 + points * 12);
    let layers = &notebook.layers[..notebook.layers.len().clamp(1, MAX_LAYERS)];
    let current = notebook.current_layer.min(layers.len() - 1) as u8;
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&[notebook.template.to_byte(), layers.len() as u8, current, 0]);
    out.extend(layers.iter().map(|l| u8::from(l.visible)));
    out.extend_from_slice(&(strokes.len() as u32).to_le_bytes());
    for s in strokes {
        out.extend_from_slice(&[s.color.r, s.color.g, s.color.b, s.layer]);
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
        m if m == MAGIC => {
            let head = take(4)?.to_vec();
            nb.template = Template::from_byte(head[0]);
            let flags = take(head[1] as usize)?;
            nb.layers = flags.iter().take(MAX_LAYERS).map(|f| Layer { visible: f & 1 != 0 }).collect();
            if nb.layers.is_empty() {
                nb.layers.push(Layer::default());
            }
            nb.current_layer = (head[2] as usize).min(nb.layers.len() - 1);
        }
        m if m == MAGIC_V2 => nb.template = Template::from_byte(take(4)?[0]),
        m if m == MAGIC_V1 => {}
        _ => return Err(io::Error::new(ErrorKind::InvalidData, "not a nib notebook")),
    }
    let layered = &version == MAGIC;
    let top = nb.layers.len() as u8 - 1;
    let u32_at = |s: &[u8]| u32::from_le_bytes(s.try_into().unwrap());
    let f32_at = |s: &[u8]| f32::from_le_bytes(s.try_into().unwrap());
    let count = u32_at(take(4)?) as usize;
    let mut strokes = Vec::with_capacity(count.min(1 << 16));
    for _ in 0..count {
        let c = take(4)?;
        let color = Bgrx::new(c[0], c[1], c[2]);
        let layer = if layered { c[3].min(top) } else { 0 };
        let n = u32_at(take(4)?) as usize;
        let raw = take(n.checked_mul(12).ok_or_else(bad)?)?;
        let pts = raw.as_chunks::<12>().0.iter().map(|p| Pt { x: f32_at(&p[0..4]), y: f32_at(&p[4..8]), r: f32_at(&p[8..12]) }).collect();
        strokes.push(StrokeData { color, pts, layer });
    }
    nb.strokes = strokes;
    Ok(nb)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A fresh, empty library under the system temp dir.
    pub fn temp_library(tag: &str) -> Library {
        let dir = std::env::temp_dir().join(format!("nib-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Library::open(dir).unwrap()
    }

    fn stroke(color: Bgrx, n: usize) -> StrokeData {
        StrokeData { color, pts: (0..n).map(|i| Pt { x: i as f32, y: 2.0 * i as f32, r: 1.5 }).collect(), layer: 0 }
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
        let mut nb = notebook(vec![stroke(Bgrx::new(1, 2, 3), 2), StrokeData { layer: 2, ..stroke(Bgrx::new(0, 0, 0), 1) }]);
        nb.layers = vec![Layer { visible: true }, Layer { visible: false }, Layer { visible: true }];
        nb.current_layer = 2;
        assert_eq!(decode(&encode(&nb)).unwrap(), nb);
        assert_eq!(nb.visible_strokes().len(), 2);
    }

    /// A version 2 file: no layer table, the fourth colour byte 0.
    fn v2_bytes(nb: &Notebook) -> Vec<u8> {
        let v3 = encode(nb);
        let n = nb.layers.len();
        let mut v2 = MAGIC_V2.to_vec();
        v2.extend_from_slice(&[v3[4], 0, 0, 0]);
        v2.extend_from_slice(&v3[8 + n..]);
        v2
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
        huge[17..21].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode(&huge).is_err());
    }

    #[test]
    fn list_create_save_and_recent() {
        let lib = temp_library("list");
        fs::create_dir_all(lib.root.join("Work")).unwrap();
        fs::write(lib.root.join("manual.pdf"), b"%PDF").unwrap();
        fs::write(lib.root.join("notes.txt"), b"skip").unwrap();
        let a = lib.create_notebook("", Template::Blank).unwrap();
        let b = lib.create_notebook("", Template::Infinite).unwrap();
        assert_eq!((a.as_str(), b.as_str()), ("Notebook 1.ink", "Notebook 2.ink"));
        let c = lib.create_notebook("Work", Template::Ruled).unwrap();
        assert_eq!(c, "Work/Notebook 1.ink");
        assert_eq!(lib.load(&b).unwrap().template, Template::Infinite);
        lib.save(&c, &notebook(vec![stroke(Bgrx::new(1, 2, 3), 5)])).unwrap();

        let root = lib.list("").unwrap();
        let names: Vec<_> = root.iter().map(|i| (i.name.as_str(), i.kind)).collect();
        assert_eq!(names, [("Work", Kind::Folder), ("manual", Kind::Document), ("Notebook 1", Kind::Notebook), ("Notebook 2", Kind::Notebook)]);
        let work = lib.list("Work").unwrap();
        assert_eq!((work[0].path.as_str(), work[0].size), ("Work/Notebook 1.ink", 1));
        assert_eq!(lib.load(&c).unwrap().strokes[0].pts.len(), 5);
        assert_eq!(lib.load("Missing.ink").unwrap(), Notebook::default());
        assert_eq!(lib.recent(10).len(), 3);
        assert_eq!(lib.recent(10)[0].path, c, "last saved is most recent");
    }

    #[test]
    fn paths_cannot_escape_the_root() {
        let lib = temp_library("escape");
        assert!(lib.load("../x.ink").is_err());
        assert!(lib.save("a/../../x.ink", &Notebook::default()).is_err());
        assert_eq!(parent("Work/Sub/a.ink"), "Work/Sub");
        assert_eq!(parent("a.ink"), "");
    }
}
