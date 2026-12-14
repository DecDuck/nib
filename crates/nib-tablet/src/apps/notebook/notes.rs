//! Notes on a document in the library, kept in its sidecar (`<file>.nib`,
//! see `store::sidecar`) so they move with it. The format is
//! `nib_render::notes`.

use std::fs;
use std::io::{self, ErrorKind};

use nib_render::notes::{self, decode, encode};
pub use nib_render::notes::Notes;

use crate::store::Library;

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
        let mut head = [0u8; notes::HEAD];
        let Ok(mut f) = self.resolve(&notes_path(doc)).and_then(fs::File::open) else { return 0 };
        let n = f.read(&mut head).unwrap_or(0);
        notes::page(&head[..n])
    }

    pub fn save_notes(&self, doc: &str, notes: &Notes) -> io::Result<()> {
        self.write_atomic(&notes_path(doc), &encode(notes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::temp_library;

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
