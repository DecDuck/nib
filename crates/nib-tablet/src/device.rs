//! The real panel, through quill, plus evdev input. Run only under
//! `run-nib.sh` (xochitl stopped, wakelock held).

use std::time::Duration;

use quill::{ContentType, Quill, Rect, Waveform};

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
    /// `NIB_LOG_SWAPS=1`: log every swap (waveform, area, call time).
    log_swaps: bool,
    /// Screen mode for drag and scroll frames: 2 (Animation), or
    /// `NIB_SCROLL_MODE` (0 is the pen's mode, as nib used before).
    scroll_mode: i32,
    /// Several rectangles can go out as one update (quill-patches/0002).
    regions: bool,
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
        let regions = quill.region_swap_available() && std::env::var_os("NIB_NO_REGION_SWAP").is_none();
        eprintln!("nib-tablet: quill panel {}x{} stride={}B region swap={regions}", panel.0, panel.1, quill.stride_bytes());
        Ok(Self {
            quill,
            first_frame: true,
            log_swaps: std::env::var_os("NIB_LOG_SWAPS").is_some_and(|v| v != "0"),
            scroll_mode: std::env::var("NIB_SCROLL_MODE").ok().and_then(|v| v.parse().ok()).filter(|m| (0..=5).contains(m)).unwrap_or(2),
            regions,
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

    fn waveform(&mut self, refresh: Refresh) -> Waveform {
        match (std::mem::take(&mut self.first_frame), refresh) {
            (true, _) => Waveform::ColorFull,
            (false, Refresh::Fast) => Waveform::MonoFast,
            (false, Refresh::Scroll) => Waveform::Raw { mode: self.scroll_mode, full_refresh: false, content: ContentType::Mono },
            (false, Refresh::Color) => Waveform::Color,
            (false, Refresh::Mono) => Waveform::MonoQuality,
            (false, Refresh::Full) => Waveform::ColorFull,
        }
    }

    fn log(&self, what: std::fmt::Arguments, area: DirtyRect, start: std::time::Instant) {
        if self.log_swaps {
            let ms = start.elapsed().as_secs_f32() * 1000.0;
            eprintln!("nib-tablet: {} swap {what} {}x{}+{}+{} ({:.0}% of the panel) in {ms:.1} ms", crate::display::log_time(), area.w, area.h, area.x, area.y,
                100.0 * (area.w * area.h) as f32 / (self.quill.width() * self.quill.height()) as f32);
        }
    }
}

fn quill_rect(r: DirtyRect) -> Rect {
    Rect::new(r.x as i32, r.y as i32, r.w as i32, r.h as i32)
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
        let waveform = self.waveform(refresh);
        let start = std::time::Instant::now();
        self.quill.swap(quill_rect(rect), waveform);
        self.log(format_args!("{waveform:?}"), rect, start);
    }

    fn present_all(&mut self, parts: &[(DirtyRect, Refresh)]) {
        let parts: Vec<_> = parts.iter().copied().filter(|p| !p.0.is_empty()).collect();
        let together = self.regions && !self.first_frame && parts.len() > 1 && parts.iter().all(|p| p.1 != Refresh::Full);
        if !together {
            for (rect, refresh) in parts {
                self.present(rect, refresh);
            }
            return;
        }
        let swaps: Vec<(Rect, Waveform)> = parts.iter().map(|&(r, f)| (quill_rect(r), self.waveform(f))).collect();
        let start = std::time::Instant::now();
        self.quill.swap_regions(&swaps);
        if self.log_swaps {
            let area = parts.iter().fold(DirtyRect::default(), |a, p| a.union(p.0));
            let modes: Vec<String> = parts.iter().map(|p| format!("{:?} {}x{}+{}+{}", p.1, p.0.w, p.0.h, p.0.x, p.0.y)).collect();
            self.log(format_args!("region [{}]", modes.join(", ")), area, start);
        }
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
                eprintln!("nib-tablet: {} input {e:?}", crate::display::log_time());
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
