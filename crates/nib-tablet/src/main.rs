//! nib tablet UI.
//!
//! - `--features device` (aarch64 only): renders to the Paper Pro via quill.
//! - default `simulator`: same pipeline, shown in a desktop window.

mod app;
mod apps;
mod clock;
// Apps call the server through it; none does yet.
#[allow(dead_code)]
mod calls;
mod cloud;
mod cloud_ui;
mod discover;
mod display;
mod drawing;
mod event_loop;
mod geom;
mod ink;
mod library_ui;
mod manage;
mod pixel;
mod platform;
mod previews;
mod refresh;
mod services;
mod select;
mod sleep;
mod store;
mod touch;
mod wifi_ui;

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
    let library = store::Library::open(store::default_root())?;
    let host = app::build(backend, open_services(), library)?;
    host.ui.show()?;
    let mut session = event_loop::Session::new(display.size());
    event_loop::run(display.as_mut(), &window, &host, &mut session);
    host.ui.hide()?;
    Ok(())
}

#[cfg(feature = "device")]
fn open_display() -> Opened {
    Ok((Box::new(device::QuillDisplay::open()?), "quill"))
}

#[cfg(feature = "device")]
fn open_services() -> services::Services {
    services::Services::device()
}

#[cfg(not(feature = "device"))]
fn open_services() -> services::Services {
    services::Services::fake()
}

#[cfg(all(feature = "simulator", not(feature = "device")))]
fn open_display() -> Opened {
    Ok((Box::new(sim::SimDisplay::open()?), "simulator"))
}
