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
mod display;
mod drawing;
mod event_loop;
mod library_ui;
mod manage;
mod passcode_ui;
mod platform;
mod previews;
mod refresh;
mod services;
mod select;
mod sleep;
mod store;
mod storage_ui;
mod sync_ui;
mod touch;
mod unlock;
mod update;
mod update_ui;
mod wake_lock;
mod wifi_ui;

// Shared with the server (nib-render), kept at their old paths.
use nib_render::{geom, ink, pixel};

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
    // The exit code for run-nib.sh, if not 0: chosen inside, used once the
    // display is closed.
    let exit = 'run: {
        let (mut display, backend) = open_display()?;
        let window = platform::NibPlatform::install(display.size())?;
        // Started at boot, before the encrypted /home: the passcode first.
        if unlock::needed() {
            match unlock::run(display.as_mut(), &window, open_lock())? {
                unlock::Outcome::Unlocked => wait_for_services(),
                unlock::Outcome::Xochitl => break 'run Some(unlock::XOCHITL),
                unlock::Outcome::Quit => break 'run None,
            }
        }
        let library = store::Library::open(store::default_root())?;
        let host = app::build(backend, open_services(), library)?;
        host.ui.show()?;
        let mut session = event_loop::Session::new(display.size());
        event_loop::run(display.as_mut(), &window, &host, &mut session);
        host.ui.hide()?;
        session.restart.then_some(update::RESTART)
    };
    // The display is closed by now: run-nib.sh starts the new nib, or
    // xochitl, on it.
    if let Some(code) = exit {
        std::process::exit(code);
    }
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

#[cfg(feature = "device")]
fn open_lock() -> unlock::Lock {
    unlock::device_lock()
}

#[cfg(feature = "device")]
fn wait_for_services() {
    unlock::wait_for_services()
}

#[cfg(not(feature = "device"))]
fn open_lock() -> unlock::Lock {
    unlock::fake_lock()
}

#[cfg(not(feature = "device"))]
fn wait_for_services() {}

#[cfg(not(feature = "device"))]
fn open_services() -> services::Services {
    services::Services::fake()
}

#[cfg(all(feature = "simulator", not(feature = "device")))]
fn open_display() -> Opened {
    Ok((Box::new(sim::SimDisplay::open()?), "simulator"))
}
