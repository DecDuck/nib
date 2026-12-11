//! Safe wrapper over quill's e-paper framebuffer.
//!
//! quill owns a process-wide singleton (the vendor `EPFramebuffer`), so this
//! crate hands out at most one [`Quill`] handle at a time. The handle gives
//! mutable access to the BGRX32 framebuffer and pushes dirty rectangles to the
//! panel with a chosen [`Waveform`].
//!
//! Everything here is only meaningful on the reMarkable Paper Pro with
//! xochitl stopped (see quill's `scripts/takeover.sh`).

mod error;
mod rect;
mod waveform;

use std::sync::atomic::{AtomicBool, Ordering};

pub use error::Error;
pub use rect::Rect;
pub use waveform::{ContentType, Waveform};

/// Bytes per pixel of the panel buffer (`QImage::Format_RGB32`).
pub const BYTES_PER_PIXEL: usize = 4;

static TAKEN: AtomicBool = AtomicBool::new(false);

/// Exclusive handle to the quill framebuffer.
#[derive(Debug)]
pub struct Quill {
    width: u32,
    height: u32,
    stride: usize,
    buffer: *mut u8,
}

impl Quill {
    /// Initialise quill (stops nothing; xochitl must already be stopped) and
    /// take the only handle. Fails if a handle is already live.
    pub fn take() -> Result<Self, Error> {
        if TAKEN.swap(true, Ordering::AcqRel) {
            return Err(Error::AlreadyTaken);
        }
        Self::init().inspect_err(|_| TAKEN.store(false, Ordering::Release))
    }

    fn init() -> Result<Self, Error> {
        // SAFETY: quill_init is idempotent and internally synchronised.
        let code = unsafe { quill_sys::quill_init() };
        if code != 0 {
            return Err(Error::Init(code));
        }
        // SAFETY: init succeeded, so these getters return the live framebuffer.
        let (width, height, stride, format, buffer) = unsafe {
            (
                quill_sys::quill_width(),
                quill_sys::quill_height(),
                quill_sys::quill_stride(),
                quill_sys::quill_format(),
                quill_sys::quill_buffer(),
            )
        };
        if format != quill_sys::QIMAGE_FORMAT_RGB32 {
            return Err(Error::UnsupportedFormat(format));
        }
        let valid = width > 0
            && height > 0
            && !buffer.is_null()
            && stride as i64 >= width as i64 * BYTES_PER_PIXEL as i64
            && (stride as usize).is_multiple_of(BYTES_PER_PIXEL);
        if !valid {
            return Err(Error::InvalidGeometry { width, height, stride });
        }
        Ok(Self { width: width as u32, height: height as u32, stride: stride as usize, buffer })
    }

    /// Panel width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Panel height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Row stride in bytes.
    pub fn stride_bytes(&self) -> usize {
        self.stride
    }

    /// Row stride in pixels.
    pub fn stride_pixels(&self) -> usize {
        self.stride / BYTES_PER_PIXEL
    }

    /// The raw framebuffer, `stride_bytes() * height()` bytes laid out `B,G,R,X`.
    pub fn buffer_mut(&mut self) -> &mut [u8] {
        // SAFETY: init validated the pointer and geometry; `&mut self` plus the
        // TAKEN flag guarantee this is the only live Rust reference.
        unsafe { std::slice::from_raw_parts_mut(self.buffer, self.stride * self.height as usize) }
    }

    /// Push `rect` to the panel with `waveform`. Returns quill's update marker
    /// (0 when the rect was empty after clipping or the swap was rejected).
    pub fn swap(&mut self, rect: Rect, waveform: Waveform) -> u64 {
        let (mode, full, content) = waveform.raw();
        // SAFETY: quill clips the rectangle to the panel at its ABI boundary.
        let marker =
            unsafe { quill_sys::quill_swap_ex(rect.x, rect.y, rect.w, rect.h, mode, full, content) };
        marker as u64
    }

    /// Whether [`swap_regions`](Self::swap_regions) works on this firmware.
    pub fn region_swap_available(&self) -> bool {
        // SAFETY: no preconditions beyond a successful init.
        unsafe { quill_sys::quill_region_swap_available() != 0 }
    }

    /// Push several rectangles as one update, each with its waveform's
    /// screen mode (content type and full refresh are not per rectangle:
    /// use [`swap`](Self::swap) for a full refresh). Returns quill's update
    /// marker, 0 if nothing was swapped.
    pub fn swap_regions(&mut self, parts: &[(Rect, Waveform)]) -> u64 {
        let rects: Vec<quill_sys::quill_rect_mode> = parts
            .iter()
            .map(|&(r, waveform)| quill_sys::quill_rect_mode { x: r.x, y: r.y, w: r.w, h: r.h, mode: waveform.raw().0 })
            .collect();
        let count = rects.len().min(i32::MAX as usize) as i32;
        // SAFETY: `rects` holds `count` valid entries; quill clips each.
        unsafe { quill_sys::quill_swap_regions(rects.as_ptr(), count, 0) as u64 }
    }

    /// Pump quill's internal Qt event loop. Call once per frame.
    pub fn process_events(&mut self) {
        // SAFETY: no preconditions beyond a successful init.
        unsafe { quill_sys::quill_process_events() }
    }
}

impl Drop for Quill {
    fn drop(&mut self) {
        // quill has no shutdown call; the vendor singleton lives until process
        // exit. Releasing the flag lets a later `take()` reuse it.
        TAKEN.store(false, Ordering::Release);
    }
}
