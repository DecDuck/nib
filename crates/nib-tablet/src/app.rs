//! Wiring between the Slint UI and the Rust side (event loop, ink).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use slint::{Global, Model};

use crate::clock;
use crate::drawing::{BRUSHES, LayerOp, SelectMode, Tip};
use crate::ink::Layer;
use crate::geom::DirtyRect;
use crate::library_ui::{self, LibraryUi};
use crate::pixel::Bgrx;
use crate::platform::SCALE_FACTOR;
use crate::services::{self, Services, Shared};
use crate::store::Library;
use crate::wifi_ui;

slint::include_modules!();

/// Brush size limits, percent (as `Tools.size-min` / `size-max` in
/// ui/notebook.slint).
const SIZE_LIMITS: (i32, i32) = (5, 5000);

/// A request from the reader (a document open in the notebook).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReaderOp {
    Turn(i32),
    GoTo(usize),
    FontStep(i32),
}

/// What the event loop needs from the UI.
pub struct UiHost {
    pub ui: AppWindow,
    pub services: Shared,
    pub library: Rc<LibraryUi>,
    sleep: Rc<Cell<bool>>,
    refresh: Rc<Cell<bool>>,
    layer_ops: Rc<RefCell<Vec<LayerOp>>>,
    reader_ops: Rc<RefCell<Vec<ReaderOp>>>,
    _timers: [slint::Timer; 4],
}

/// A rect in logical pixels, grown to whole panel pixels.
fn logical_rect(x: f32, y: f32, w: f32, h: f32) -> DirtyRect {
    if w <= 0.0 || h <= 0.0 {
        return DirtyRect::default();
    }
    let s = SCALE_FACTOR;
    let (x, y, w, h) = (x * s, y * s, w * s, h * s);
    DirtyRect::from_bounds(x.floor(), y.floor(), (x + w).ceil(), (y + h).ceil())
}

impl UiHost {
    /// Ink area in panel pixels; empty while the notebook is hidden or covered
    /// by the sidebar, quick panel or sleep screen.
    pub fn canvas(&self) -> DirtyRect {
        if !self.ui.get_canvas_live() {
            return DirtyRect::default();
        }
        self.canvas_geometry()
    }

    /// Top-left of the ink area in panel pixels, live or not. Saved ink is
    /// stored relative to it.
    pub fn canvas_origin(&self) -> (f32, f32) {
        let c = self.canvas_geometry();
        (c.x as f32, c.y as f32)
    }

    /// The notebook's tool strip, in panel pixels.
    pub fn ink_hole(&self) -> DirtyRect {
        let ui = &self.ui;
        logical_rect(ui.get_ink_hole_x(), ui.get_ink_hole_y(), ui.get_ink_hole_width(), ui.get_ink_hole_height())
    }

    /// The tool strip and its open flyout (empty when closed).
    pub fn ink_holes(&self) -> [DirtyRect; 2] {
        let ui = &self.ui;
        let flyout = logical_rect(ui.get_flyout_hole_x(), ui.get_flyout_hole_y(), ui.get_flyout_hole_width(), ui.get_flyout_hole_height());
        [self.ink_hole(), flyout]
    }

    /// Brush, size, colour, eraser and select tool as chosen in the
    /// notebook tools.
    pub fn tip(&self) -> Tip {
        let ui = &self.ui;
        let brush = BRUSHES.get(ui.get_brush_index() as usize).copied().unwrap_or(BRUSHES[0]);
        let size = ui.get_size_percent().clamp(SIZE_LIMITS.0, SIZE_LIMITS.1) as f32 / 100.0;
        let eraser = ui.get_eraser_tool();
        let select = match (ui.get_select_tool() && !eraser, ui.get_select_area()) {
            (false, _) => None,
            (true, false) => Some(SelectMode::Strokes),
            (true, true) => Some(SelectMode::Area),
        };
        Tip { color: self.ink_color(), brush, size, eraser, select }
    }

    /// A document is open and being read (not annotated): fingers turn
    /// pages and the pen does nothing.
    pub fn reading(&self) -> bool {
        self.ui.get_reader() && !self.ui.get_annotate()
    }

    /// Reader requests since the last call.
    pub fn take_reader_ops(&self) -> Vec<ReaderOp> {
        std::mem::take(&mut self.reader_ops.borrow_mut())
    }

    /// The canvas size in panel pixels.
    pub fn canvas_size(&self) -> (u32, u32) {
        let c = self.canvas_geometry();
        (c.w, c.h)
    }

    /// Layer panel actions since the last call.
    pub fn take_layer_ops(&self) -> Vec<LayerOp> {
        std::mem::take(&mut self.layer_ops.borrow_mut())
    }

    /// Show the notebook's layers (bottom first) in the layer panel.
    pub fn show_layers(&self, layers: &[Layer], current: usize) {
        let rows: Vec<LayerRow> =
            layers.iter().enumerate().rev().map(|(i, l)| LayerRow { index: i as i32, visible: l.visible }).collect();
        self.ui.set_layers(Rc::new(slint::VecModel::from(rows)).into());
        self.ui.set_current_layer(current as i32);
    }

    /// The notebook's move tool is on: a finger on the canvas scrolls it.
    pub fn move_tool(&self) -> bool {
        self.ui.get_move_tool()
    }

    fn canvas_geometry(&self) -> DirtyRect {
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

    /// True once after the user tapped Sleep.
    pub fn take_sleep_request(&self) -> bool {
        self.sleep.replace(false)
    }

    /// True once after the user asked for a full-screen refresh.
    pub fn take_refresh_request(&self) -> bool {
        self.refresh.replace(false)
    }

    /// Re-read battery and light into the status bar.
    pub fn refresh_status(&self) {
        services::refresh_status(&self.ui, &self.services.borrow());
    }
}

/// Create the main window and hook up its callbacks.
pub fn build(backend: &str, services: Services, library: Library) -> Result<UiHost, slint::PlatformError> {
    let ui = AppWindow::new()?;
    ui.set_backend(backend.into());
    let flag = || Rc::new(Cell::new(false));
    let (sleep, refresh) = (flag(), flag());
    let f = sleep.clone();
    ui.on_sleep_now(move || f.set(true));
    let f = refresh.clone();
    ui.on_full_refresh(move || f.set(true));
    let layer_ops: Rc<RefCell<Vec<LayerOp>>> = Rc::default();
    let q = layer_ops.clone();
    ui.on_layer_op(move |op, i| {
        let op = match op.as_str() {
            "add" => LayerOp::Add,
            "delete" => LayerOp::Delete,
            "up" => LayerOp::Move(1),
            "down" => LayerOp::Move(-1),
            "pick" => LayerOp::Pick(i.max(0) as usize),
            "toggle" => LayerOp::ToggleVisible(i.max(0) as usize),
            _ => return,
        };
        q.borrow_mut().push(op);
    });
    let reader_ops: Rc<RefCell<Vec<ReaderOp>>> = Rc::default();
    let q = reader_ops.clone();
    ui.on_reader_turn(move |d| q.borrow_mut().push(ReaderOp::Turn(d)));
    let q = reader_ops.clone();
    ui.on_reader_go_to(move |p| q.borrow_mut().push(ReaderOp::GoTo(p.max(0) as usize)));
    let q = reader_ops.clone();
    ui.on_reader_font_step(move |d| q.borrow_mut().push(ReaderOp::FontStep(d)));
    let services = Rc::new(RefCell::new(services));
    let [full, cable] = services::attach(&ui, &services);
    let clock = clock::attach(&ui);
    let wifi = wifi_ui::attach(&ui, &services);
    let library = library_ui::attach(&ui, library);
    Ok(UiHost { ui, services, library, sleep, refresh, layer_ops, reader_ops, _timers: [full, cable, clock, wifi] })
}
