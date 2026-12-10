# Tablet UI: Slint on quill

## Crates

| Crate | Role |
|---|---|
| `quill-sys` | Raw FFI for quill's C ABI (`src/quill.h`). Links `libquill.so` only for `aarch64-linux` with `QUILL_LIB_DIR` set. |
| `quill` | Safe wrapper: one exclusive `Quill` handle, `buffer_mut()` (BGRX32), `swap(Rect, Waveform)`. |
| `nib-tablet` | Slint app. `simulator` feature (default) shows a desktop window; `device` feature drives the panel via quill. |

## Pipeline (identical in simulator and on device)

1. `Display::poll_input` gives `InputEvent`s in panel pixels → Slint `WindowEvent`s (÷ scale factor 2).
2. `update_timers_and_animations()`.
3. `MinimalSoftwareWindow` (`ReusedBuffer`) renders straight into the panel buffer as `Bgrx` pixels.
4. Each dirty rect goes through `refresh::classify`: any pixel whose channel spread is over 24 → `Refresh::Color`, otherwise `Refresh::Mono`.
5. `Display::present`: on the device, `Color` → `Waveform::Color` (mode 4), `Mono` → `Waveform::MonoQuality` (mode 3).
   The first frame uses `Waveform::ColorFull` to clear what xochitl left on the panel.

Everything below `Display` is hardware-specific. Everything above it must run in the simulator.

## Running

```sh
cargo run -p nib-tablet            # simulator; Esc or close the window to quit
cargo test -p nib-tablet -p quill  # includes a headless full-pipeline render test
```

Device build (Linux/WSL; see the header of each script for its env vars):

```sh
RMPP_HOST=root@<tablet-ip> scripts/tablet/pull-libs.sh   # device libs -> ~/rmpp-libs (never commit)
scripts/tablet/build.sh      # clones quill at the pinned rev, applies quill-patches/, builds libquill.so
                             # and nib-tablet (release, Cortex-A53) into target/tablet-dist
RMPP_HOST=root@<tablet-ip> scripts/tablet/deploy.sh --run 30   # upload (gzip over ssh) + 30 s takeover
```

`run-nib.sh` on the device stops xochitl, holds a wakelock, runs the app, and always restores xochitl.
The log is written to `/home/root/nib/nib-tablet.log`.

### Compiler settings

- `.cargo/config.toml`: `target-cpu=cortex-a53`, plus workarounds for A53 r0p4 errata 835769 (codegen)
  and 843419 (linker). rustc warns once per workspace crate that the 835769 feature is unstable.
- `[profile.release]`: fat LTO, `codegen-units = 1`, `opt-level = 3`, stripped.
- `libquill.so`: `-mcpu=cortex-a53` with both errata fixes.

### Firmware notes

- Tested on Codex Linux 6.0.112 (glibc 2.43, Qt 6.10.3). This firmware's `libqsgepaper.so` has
  `EPFramebuffer::swapBuffers(QRect, EPScreenMode, flags)`, with no `EPContentType` parameter.
  `quill-patches/0001` falls back to it. How colour vs mono is selected there is still unknown.

## Input and ink

- Devices are found by name: `Elan marker input` (pen, 0..11180 × 0..15340), `Elan touch input`
  (multitouch, 0..2064 × 0..2832), `snvs-powerkey` (press = quit). Both digitisers map straight to
  the panel with no swap or flip (checked on device 2026-12-10). Override with `NIB_PEN_AXES` /
  `NIB_TOUCH_AXES` = `swap,flipx,flipy`.
- Touch drives Slint as one pointer and is ignored while the pen is in range (palm rejection).
  The pen only ever inks, and only inside the canvas.
- Wet ink: segments are rasterised straight into the panel in black and pushed with `MonoFast`
  (mode 0), merged into one rect per loop turn. Dry ink: 750 ms after pen-up, strokes take the selected
  colour and their area is refreshed with a quality/colour waveform.
- Strokes live in an ink layer composited over Slint's own buffer (`drawing.rs`), so UI repaints,
  Clear and the eraser end never lose or corrupt ink.
- Simulator: left mouse = touch, right mouse = pen, Shift + right = eraser.

## Open items / unverified on hardware

- Pressure curve: real writing pressure sits around 0.03–0.35, so strokes stay thin.
- Ink is not saved anywhere yet.
- Panel orientation versus Slint's coordinate system; whether a `RenderingRotation` is needed.
- Scale factor 2.0 (≈229 dpi) and font availability through fontconfig (dlopen'd at runtime).
- The chroma threshold and mode choices (3 vs 4 vs 5) need on-device visual review.
- Coalescing many small dirty rects into fewer swaps.
