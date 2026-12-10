//! Wiring between the Slint UI and the Rust side (event loop, ink).

use std::cell::Cell;
use std::rc::Rc;

use slint::{Global, Model};

use crate::geom::DirtyRect;
use crate::pixel::Bgrx;
use crate::platform::SCALE_FACTOR;

slint::include_modules!();

/// What the event loop needs from the UI.
pub struct UiHost {
    pub ui: AppWindow,
    clear: Rc<Cell<bool>>,
}

impl UiHost {
    /// Ink area in panel pixels.
    pub fn canvas(&self) -> DirtyRect {
        let s = SCALE_FACTOR;
        let (x, y) = (self.ui.get_canvas_x() * s, self.ui.get_canvas_y() * s);
        let (w, h) = (self.ui.get_canvas_width() * s, self.ui.get_canvas_height() * s);
        // Shrink to whole pixels inside the border so ink never covers it.
        DirtyRect::from_bounds(x.ceil(), y.ceil(), (x + w).floor(), (y + h).floor())
    }

    /// The selected colour, which new strokes dry to.
    pub fn ink_color(&self) -> Bgrx {
        let accents = Palette::get(&self.ui).get_accents();
        let c = accents.row_data(self.ui.get_accent_index() as usize).unwrap_or_default();
        Bgrx::new(c.red(), c.green(), c.blue())
    }

    /// True once after the user pressed Clear.
    pub fn take_clear_request(&self) -> bool {
        self.clear.replace(false)
    }
}

/// Create the main window and hook up its callbacks.
pub fn build(backend: &str) -> Result<UiHost, slint::PlatformError> {
    let ui = AppWindow::new()?;
    ui.set_backend(backend.into());
    let clear = Rc::new(Cell::new(false));
    let flag = clear.clone();
    ui.on_clear_ink(move || flag.set(true));
    Ok(UiHost { ui, clear })
}
