//! nib tablet UI.
//!
//! - `--features device` (aarch64 only): renders to the Paper Pro via quill.
//! - default `simulator`: same pipeline, shown in a desktop window.

mod app;
mod display;
mod drawing;
mod event_loop;
mod geom;
mod ink;
mod pixel;
mod platform;
mod refresh;

#[cfg(feature = "device")]
mod device;
#[cfg(feature = "device")]
mod device_input;
#[cfg(feature = "device")]
mod evdev;
#[cfg(feature = "simulator")]
mod sim;
#[cfg(test)]
mod tests;

#[cfg(not(any(feature = "device", feature = "simulator")))]
compile_error!("enable the `device` or `simulator` feature");

use std::error::Error;

use display::Display;
use slint::ComponentHandle;

type Opened = Result<(Box<dyn Display>, &'static str), Box<dyn Error>>;

fn main() -> Result<(), Box<dyn Error>> {
    let (mut display, backend) = open_display()?;
    let window = platform::NibPlatform::install(display.size())?;
    let host = app::build(backend)?;
    host.ui.show()?;
    event_loop::run(display.as_mut(), &window, &host);
    host.ui.hide()?;
    Ok(())
}

#[cfg(feature = "device")]
fn open_display() -> Opened {
    Ok((Box::new(device::QuillDisplay::open()?), "quill"))
}

#[cfg(all(feature = "simulator", not(feature = "device")))]
fn open_display() -> Opened {
    Ok((Box::new(sim::SimDisplay::open()?), "simulator"))
}
