//! File types: which app opens a file, and in which mode, by extension.
//!
//! The library lists only files with a registered type. To hand a type to a
//! different app, change its `app` and `mode` here; the file browser and
//! Settings > File types follow. PDFs and EPUBs open in the notebook's reader
//! mode (pages turned, annotated on top).

/// One registered extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileType {
    /// Lower-case, without the dot.
    pub ext: &'static str,
    /// Short name for badges and lists ("PDF").
    pub label: &'static str,
    /// Icon for lists and file cards.
    pub icon: &'static str,
    /// Id of the app that opens it (an `Entry.id` in `ui/data.slint`).
    pub app: &'static str,
    /// What the app does with it: `edit` (a notebook's own pages) or `read`
    /// (a document shown as pages, annotated on top).
    pub mode: &'static str,
}

pub const NOTEBOOK: FileType = FileType { ext: "ink", label: "Notebook", icon: "notebook", app: "notebook", mode: "edit" };

pub const FILE_TYPES: &[FileType] = &[
    NOTEBOOK,
    FileType { ext: "pdf", label: "PDF", icon: "doc", app: "notebook", mode: "read" },
    FileType { ext: "epub", label: "EPUB", icon: "book", app: "notebook", mode: "read" },
];

/// The type registered for `ext` (any case), if any.
pub fn lookup(ext: &str) -> Option<&'static FileType> {
    FILE_TYPES.iter().find(|t| t.ext.eq_ignore_ascii_case(ext))
}

/// Whether the file at library path `path` is a document (read mode), not a
/// notebook.
pub fn is_document(path: &str) -> bool {
    let ext = path.rsplit_once('.').map_or("", |(_, e)| e);
    lookup(ext).is_some_and(|t| t.mode == "read")
}

/// Display name of an app id, for "Opens in …".
pub fn app_name(app: &str) -> &str {
    match app {
        "notebook" => "Notebook",
        "reader" => "Reader",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_ignores_case() {
        assert_eq!(lookup("PDF").map(|t| (t.app, t.mode)), Some(("notebook", "read")));
        assert_eq!(lookup("ink"), Some(&NOTEBOOK));
        assert_eq!(lookup("txt"), None);
    }
}
