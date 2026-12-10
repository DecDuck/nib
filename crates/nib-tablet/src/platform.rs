//! Slint platform glue: one `MinimalSoftwareWindow` covering the whole panel.

use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{PhysicalSize, PlatformError};

/// Logical-to-physical scale: the 1620x2160 panel is laid out as 810x1080
/// logical pixels. (1.5 was used while the layout was loose and looked small
/// once it was tightened.)
pub const SCALE_FACTOR: f32 = 2.0;

pub struct NibPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl NibPlatform {
    /// Install the platform and return the window the event loop drives.
    pub fn install(panel: (u32, u32)) -> Result<Rc<MinimalSoftwareWindow>, PlatformError> {
        // ReusedBuffer: the panel buffer persists, so Slint only repaints and
        // reports the regions that changed.
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: SCALE_FACTOR });
        window.set_size(PhysicalSize::new(panel.0, panel.1));
        let platform = NibPlatform { window: window.clone(), start: Instant::now() };
        slint::platform::set_platform(Box::new(platform))
            .map_err(|e| PlatformError::Other(e.to_string()))?;
        Ok(window)
    }
}

impl Platform for NibPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
}
