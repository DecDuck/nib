//! Raw FFI bindings to the quill C ABI (`src/quill.h` in
//! <https://github.com/MaximeRivest/quill>).
//!
//! quill drives the reMarkable Paper Pro panel through the proprietary
//! `libqsgepaper.so` waveform engine. Everything here is `unsafe` and mirrors
//! the C header one-to-one; use the `quill` crate for a safe API.
//!
//! Linking only happens when building for `aarch64-unknown-linux-gnu` with
//! `QUILL_LIB_DIR` set (see `build.rs`). On any other target the declarations
//! compile but must not be called.

#![no_std]

use core::ffi::{c_int, c_uchar, c_ulong};

/// `QUILL_CONTENT_MONO`: grayscale/mono content, regardless of mode.
pub const QUILL_CONTENT_MONO: c_int = 0;
/// `QUILL_CONTENT_COLOR`: colour content (needs mode 3, 4 or 5 to render colour).
pub const QUILL_CONTENT_COLOR: c_int = 1;

/// Low-latency mono ink.
pub const QUILL_MODE_FASTEST: c_int = 0;
/// Grayscale/mono; collapses colour to gray even with `QUILL_CONTENT_COLOR`.
pub const QUILL_MODE_FAST: c_int = 1;
/// Colour-capable.
pub const QUILL_MODE_COLOR3: c_int = 3;
/// Colour-capable; quill's default colour mode.
pub const QUILL_MODE_COLOR4: c_int = 4;
/// Colour-capable.
pub const QUILL_MODE_COLOR5: c_int = 5;

/// `QImage::Format_RGB32`: the only format quill accepts. Bytes are `B,G,R,0xFF`.
pub const QIMAGE_FORMAT_RGB32: c_int = 4;

/// One rectangle of [`quill_swap_regions`] and the screen mode it gets.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct quill_rect_mode {
    pub x: c_int,
    pub y: c_int,
    pub w: c_int,
    pub h: c_int,
    pub mode: c_int,
}

unsafe extern "C" {
    /// Initialise quill. Returns 0 on success, a non-zero error code otherwise.
    /// Idempotent; a failed init is sticky and returns the same error again.
    pub fn quill_init() -> c_int;
    /// Panel width in pixels, or 0 before a successful init.
    pub fn quill_width() -> c_int;
    /// Panel height in pixels, or 0 before a successful init.
    pub fn quill_height() -> c_int;
    /// Row stride in bytes, or 0 before a successful init.
    pub fn quill_stride() -> c_int;
    /// `QImage::Format` of the buffer, or -1 before a successful init.
    pub fn quill_format() -> c_int;
    /// Pointer to the framebuffer (`stride * height` bytes), or null before init.
    pub fn quill_buffer() -> *mut c_uchar;

    /// Raw swap. Rectangles are clipped to the panel. `full_refresh` may be
    /// promoted to a panel-wide refresh by the vendor backend.
    pub fn quill_swap_ex(
        x: c_int,
        y: c_int,
        w: c_int,
        h: c_int,
        mode: c_int,
        full_refresh: c_int,
        content_type: c_int,
    ) -> c_ulong;
    /// Mono swap (compatibility wrapper).
    pub fn quill_swap(x: c_int, y: c_int, w: c_int, h: c_int, mode: c_int, full_refresh: c_int)
    -> c_ulong;
    /// Mono, mode 0, partial: live ink.
    pub fn quill_swap_mono_fast(x: c_int, y: c_int, w: c_int, h: c_int) -> c_ulong;
    /// Mono, mode 3, partial.
    pub fn quill_swap_mono_quality(x: c_int, y: c_int, w: c_int, h: c_int) -> c_ulong;
    /// Colour, mode 4, partial: normal colour UI.
    pub fn quill_swap_color(x: c_int, y: c_int, w: c_int, h: c_int) -> c_ulong;
    /// Colour, mode 4, full refresh: cleanup / full reveal.
    pub fn quill_swap_color_full(x: c_int, y: c_int, w: c_int, h: c_int) -> c_ulong;

    /// 1 if [`quill_swap_regions`] can be used on this firmware (nib's
    /// `quill-patches/0002`), else 0.
    pub fn quill_region_swap_available() -> c_int;
    /// One update for `count` rectangles, each with its own screen mode.
    /// Returns 0 if nothing was swapped.
    pub fn quill_swap_regions(rects: *const quill_rect_mode, count: c_int, full_refresh: c_int) -> c_ulong;

    /// Pump the Qt event loop quill keeps alive for the vendor engine.
    pub fn quill_process_events();
}
