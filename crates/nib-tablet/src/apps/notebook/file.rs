//! Notebook files in the library. The format itself (`*.ink`) is
//! `nib_render::notebook`, which the server reads too.

use std::fs;
use std::io::{self, ErrorKind};

pub use nib_render::notebook::{NOTEBOOK_EXT, Notebook, Template, Thread, decode, encode};

use crate::store::Library;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ink::{Pt, StrokeData};
    use crate::pixel::Bgrx;
    use crate::store::tests::temp_library;

    fn notebook(strokes: Vec<StrokeData>) -> Notebook {
        Notebook::new(Template::Ruled, strokes)
    }

    fn stroke(color: Bgrx, n: usize) -> StrokeData {
        StrokeData { color, pts: (0..n).map(|i| Pt { x: i as f32, y: 2.0 * i as f32, r: 1.5 }).collect(), layer: 0, highlight: false, halo: false }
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
