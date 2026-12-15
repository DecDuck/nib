//! Drawing nib's files, wherever they are drawn: the tablet (its ink layer,
//! file cards, reader) and the server (previews for the web UI). Nothing here
//! knows about Slint, a screen or a library folder: it takes bytes and
//! strokes and gives back pixels.
//!
//! - `pixel`, `geom`: the panel's pixel format and rectangles.
//! - `ink`: strokes and the rasteriser.
//! - `notebook`, `notes`: the notebook file (`*.ink`) and a document's notes
//!   (`<file>.nib`).
//! - `map`: the world map file (`*.map`): land, symbols and ink, drawn like an atlas;
//!   `sprite`, its symbols from Kenney's Cartography Pack (CC0, `assets/kenney`).
//! - `preview`: file previews, and the image types they come back in.
//! - `document`: PDF, EPUB and image pages through MuPDF (feature `documents`;
//!   without it, only the constants and types), and `epub`, an EPUB's cover.

pub mod document;
#[cfg(feature = "documents")]
pub mod epub;
pub mod geom;
pub mod ink;
pub mod map;
pub mod notebook;
pub mod notes;
pub mod pixel;
pub mod preview;
mod sprite;

/// The Paper Pro's panel in pixels, portrait. A notebook page is the whole
/// panel, and its strokes are stored in these pixels.
pub const PANEL: (u32, u32) = (1620, 2160);
