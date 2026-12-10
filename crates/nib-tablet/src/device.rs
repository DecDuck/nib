//! The real panel, through quill, plus evdev input. Run only under
//! `run-nib.sh` (xochitl stopped, wakelock held).

use std::time::Duration;

use quill::{Quill, Rect, Waveform};

use crate::device_input::{self, Pen, Touch};
use crate::display::{Display, InputEvent};
use crate::evdev::{EvDev, Event};
use crate::pixel::Bgrx;
use crate::refresh::{DirtyRect, Refresh};

pub struct QuillDisplay {
    quill: Quill,
    /// The first frame replaces whatever xochitl left on the glass, so it gets
    /// a full colour refresh instead of a partial one.
    first_frame: bool,
    pen: Option<Pen>,
    touch: Option<Touch>,
    power: Option<EvDev>,
    events: Vec<Event>,
}

/// Open an input device, logging (not failing) when it is missing.
fn optional<T>(what: &str, r: std::io::Result<T>) -> Option<T> {
    r.inspect_err(|e| eprintln!("nib-tablet: no {what}: {e}")).ok()
}

impl QuillDisplay {
    pub fn open() -> Result<Self, quill::Error> {
        let quill = Quill::take()?;
        let panel = (quill.width(), quill.height());
        eprintln!("nib-tablet: quill panel {}x{} stride={}B", panel.0, panel.1, quill.stride_bytes());
        Ok(Self {
            quill,
            first_frame: true,
            pen: optional("pen", Pen::open(panel)),
            touch: optional("touch", Touch::open(panel)),
            power: optional("power key", EvDev::open_by_name("powerkey")),
            events: Vec::new(),
        })
    }

    fn fds(&self) -> Vec<libc::pollfd> {
        let fds = [self.pen.as_ref().map(Pen::fd), self.touch.as_ref().map(Touch::fd), self.power.as_ref().map(EvDev::fd)];
        fds.into_iter().flatten().map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect()
    }
}

impl Display for QuillDisplay {
    fn size(&self) -> (u32, u32) {
        (self.quill.width(), self.quill.height())
    }

    fn pixels_mut(&mut self) -> (&mut [Bgrx], usize) {
        let stride = self.quill.stride_pixels();
        // Bgrx is four u8s with alignment 1, and quill validated stride % 4 == 0.
        (bytemuck::cast_slice_mut(self.quill.buffer_mut()), stride)
    }

    fn present(&mut self, rect: DirtyRect, refresh: Refresh) {
        let waveform = match (std::mem::take(&mut self.first_frame), refresh) {
            (true, _) => Waveform::ColorFull,
            (false, Refresh::Fast) => Waveform::MonoFast,
            (false, Refresh::Color) => Waveform::Color,
            (false, Refresh::Mono) => Waveform::MonoQuality,
            (false, Refresh::Full) => Waveform::ColorFull,
        };
        let rect = Rect::new(rect.x as i32, rect.y as i32, rect.w as i32, rect.h as i32);
        self.quill.swap(rect, waveform);
    }

    fn poll_input(&mut self, out: &mut Vec<InputEvent>) {
        if let Some(pen) = &mut self.pen {
            pen.poll(&mut self.events, out);
        }
        let palm = self.pen.as_ref().is_some_and(|p| p.in_range);
        if let Some(touch) = &mut self.touch {
            touch.poll(&mut self.events, palm, out);
        }
        if let Some(power) = &mut self.power {
            device_input::poll_power(power, &mut self.events, out);
        }
        // Log contacts (not moves) so axis orientation can be checked from the log.
        for e in out.iter() {
            if matches!(e, InputEvent::PointerDown { .. } | InputEvent::PenDown { .. } | InputEvent::PowerKey { .. }) {
                eprintln!("nib-tablet: input {e:?}");
            }
        }
    }

    /// Sleep until input arrives or `timeout` passes.
    fn wait(&mut self, timeout: Duration) {
        self.quill.process_events();
        let mut fds = self.fds();
        let ms = timeout.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32;
        // SAFETY: `fds` is a valid, exclusively borrowed pollfd array.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
    }
}
