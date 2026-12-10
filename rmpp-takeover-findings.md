# reMarkable Paper Pro: Takeover UI Project — Core Findings

Context for AI agents starting a new project: a fully Rust replacement UI for the
reMarkable Paper Pro (RMPP, codename "ferrari"), plus a custom sync server and
clients. Findings come from building `dndsheet` (a QML + Rust AppLoad app) and
from community research.

Confidence tags: **[verified]** = observed in dndsheet on-device,
**[source]** = from a cited project/doc, **[unverified]** = must be tested on
hardware before relying on it. Never treat [unverified] as fact.

## 1. Goal and scope

- Replace xochitl (the stock reMarkable UI) with our own Rust app at boot.
- Own sync server + clients (web/desktop, later Android). No reMarkable cloud.
- Keep a one-tap escape back to stock xochitl at all times.

## 2. Platform facts

- SoC is aarch64; cross-compile with `--target aarch64-unknown-linux-gnu`. [verified]
- SSH over USB: `root@10.11.99.1` (requires Developer Mode). [verified]
- Developer Mode: Settings → General → Paper Tablet → Software → Advanced.
  Enabling it **factory resets** the device and shows a boot notice. [source]
- Official recovery tool `rm_recover` (uses NXP `uuu`) restores stock firmware
  and disables dev mode — this is the unbrick path. [source:
  developer.remarkable.com/documentation/recovery-for-linux-host]
- Rootfs is read-only with A/B partitions; OS updates write the inactive slot
  and **discard rootfs changes**. `/home` persists across updates. [source]
- In dev mode the rootfs can be remounted: `mount -o remount,rw /`. [unverified]
- There is **no `/dev/fb0`**; display is DRM/KMS + a proprietary waveform engine
  inside `libqsgepaper.so` (`EPFramebuffer`). [source: go-go-parc playbook]
- Only one process can own the display; lock at `/tmp/epframebuffer.lock`. [source]
- Panel geometry 1620×2160 (some buffers appear as 405×1084). [source, unverified]
- Pen digitizer is an evdev device (reported as `/dev/input/event2`); touch is
  a separate evdev device. Discover by name, never hardcode the event number. [source]
- Qt's epaper plugin does not dispatch `QTabletEvent`; read pen evdev directly. [source]
- Autosleep is active; takeover apps must hold `/sys/power/wake_lock`, else a
  resume can spawn a second xochitl that fights for the panel. [source: quill]

## 3. Display: use quill

`github.com/maximerivest/quill` (MIT, clean-room) stops xochitl and drives the
panel via `libqsgepaper`'s `EPFramebuffer`, with a C ABI usable from Rust.

- `quill_buffer()` → pixel buffer; swap calls push **dirty rects**. [source]
- Mono fast mode (`EPContentType::Mono`, mode 0) — use for live ink. [source]
- Color modes 3/4/5 (`EPContentType::Color`) for static color UI; mode 1
  collapses to grayscale. [source]
- Color buffer is RGB32 laid out `B,G,R,0xFF`. [source]
- If multiple framebuffer candidates are found, set `QUILL_AUX_BUFFER_INDEX`
  after validating on hardware. Never guess. [source]
- Build needs the reMarkable ferrari SDK and `libqsgepaper.so` pulled from the
  device. `libqsgepaper.so` is proprietary: **never commit or redistribute it**.
- `scripts/takeover.sh` pattern: stop xochitl, hold wakelock, run app, ALWAYS
  restore xochitl on exit.
- Risk: firmware updates may change `libqsgepaper` ABI. Pin a known-good firmware.

## 4. UI toolkit: Slint (not GPUI)

- GPUI is unsuitable: needs Vulkan + Wayland/X11, no software renderer, no
  public platform API, and assumes 60–120 Hz full redraws.
- Slint: implement `slint::platform::Platform` with `MinimalSoftwareWindow`
  (`RepaintBufferType::ReusedBuffer`). Own the event loop:
  read evdev → dispatch `WindowEvent`s → `update_timers_and_animations()` →
  `draw_if_needed` → renderer returns the **dirty region** → push each rect via quill.
- Pixel format: implement `TargetPixel` for BGRX32, or render to an
  intermediate buffer and convert.
- Build Slint with only the software renderer (no winit/femtovg) for the device;
  keep a winit backend behind a feature flag for the desktop simulator.
- License: Slint is GPLv3 / royalty-free / commercial. Embedded use may not be
  covered by royalty-free; GPLv3 is simplest for a personal/OSS project.

## 5. Ink pipeline (lessons from dndsheet)

- **Never route live pen input through the UI toolkit.** Rasterize stroke
  segments directly into the framebuffer and push tiny dirty rects in mono fast
  mode ("wet ink"). On pen-up, commit to the document model and let the UI
  re-render ("dry ink"). [verified pattern]
- Use a fast waveform while writing, then a sharpen/UI refresh of **only the
  written region**, delayed ~750 ms after pen-up so pauses between words don't
  flash. Full-page refreshes during writing are very distracting. [verified]
- Read only the pen device for ink → palm touches never produce ink. Treat
  touch strictly as UI/navigation input. [verified]
- Disable drag-scrolling on ink surfaces; resting palms/pen drags otherwise
  scroll the page. Use explicit page buttons/gestures. [verified]
- Pick the target region (field/page) at pen-down and keep the stroke bound to
  it until pen-up. [verified]
- Width from pressure: `min + (max - min) * pressure`; fall back to a fixed
  width when pressure is 0. Tap = draw a tiny segment so dots appear. [verified]
- Eraser end arrives as `BTN_TOOL_RUBBER`; erase by radius hit-test against
  strokes. Pen also reports tilt (`ABS_TILT_X/Y`) for future brushes. [verified/source]
- Color e-ink is slow: draw strokes mono-fast first, recolor after pen-up. [unverified]
- Debounced auto-save ~2 s after the last stroke, plus save on exit/navigation. [verified]
- Periodic full refresh (e.g. on view change) to clear ghosting.

## 6. Boot into our app (no custom OS needed)

Override `xochitl.service` instead of masking it, so everything that restarts
"xochitl" restarts our app:

```sh
systemctl cat xochitl.service   # check Type=, WatchdogSec=, Environment= first
mount -o remount,rw /
mkdir -p /etc/systemd/system/xochitl.service.d
cat > /etc/systemd/system/xochitl.service.d/zz-app.conf <<'EOF'
[Service]
ExecStart=
ExecStart=/home/root/app/launch.sh
Type=simple
WatchdogSec=0
EOF
mount -o remount,ro /
systemctl daemon-reload
```

`/home/root/app/launch.sh` (persists across updates) must fall back to
`exec /usr/bin/xochitl` when: the binary is missing, a `USE_XOCHITL` flag file
exists, or a crash counter in `/run` reaches 3. The app resets the counter
after a successful start. Keep an `install-override.sh` in `/home` to re-apply
after OS updates. Verify SSH-over-USB still works without xochitl.

Once xochitl is gone we own: power button/suspend, wakelock, battery UI, Wi-Fi
setup, sleep screen, file transfer.

## 7. Feature replication reality check

| Area | Difficulty | Approach |
|---|---|---|
| Notebooks, pages, templates, library UI | Medium | Slint screens, simple to spec |
| Brushes (ballpoint, fineliner, marker, highlighter, pencil, calligraphy, paintbrush) | Medium–High | Pressure + tilt; texture tuning needs on-device visual review |
| Eraser, undo/redo, lasso/move | Medium | Stroke model + spatial index |
| Zoom/pan/layers | Medium–High | Tile cache; partial refresh discipline |
| PDF annotation | High | MuPDF or PDFium bindings |
| EPUB | High | Reflow + fonts; defer |
| Handwriting recognition | Medium | Open-source HTR model on **our server**; below MyScript quality |
| Existing `.rm` notebooks import | Medium | Reverse-engineered format; see `rmscene` (Python), possibly `lines-are-rusty` (Rust) — verify v6 support |
| reMarkable cloud/Connect/screen share | Not feasible | Replace with own server |

## 8. Architecture

- Cargo workspace with a shared **core** crate: document model, stroke format,
  renderer (e.g. tiny-skia), sync logic. Used by tablet, server, desktop.
- `tablet` crate: quill FFI, Slint platform, evdev input, ink pipeline.
- `server` crate: axum + SQLite/Postgres + blob storage. Versioned history,
  soft deletes, automatic backups from day one.
- Sync: use an existing CRDT (Automerge or Yrs). **Do not invent a merge
  algorithm.** Strokes are append-mostly, which suits CRDTs.
- Clients: web viewer (WASM or SVG render from core), desktop (Slint/winit),
  Android later.

## 9. Rules for AI agents on this project

- Keep source files under ~200 lines, one clear concern each; split modules early.
- Write a short spec before implementing each feature; keep specs in `docs/`.
- All logic must run in the **desktop simulator** (simulated e-ink, recorded
  pen-event replay, screenshot tests). Hardware-only code stays behind a thin
  `Display`/`PenInput`/`TouchInput` trait boundary.
- Anything touching refresh modes, latency, sleep, or power is unverified until
  tested on the device; say so explicitly and ask for a hardware check.
- Never discard user ink silently: no destructive migrations, no hard deletes
  in sync, keep backups.
- Log to **stderr** (unbuffered) so output reaches `journalctl`; stdout through
  pipes may never flush. [verified]
- Storage: prefer `/home/root/.local/share/<app>`; verify writability and fall
  back to the app dir — `$HOME` may be unset under systemd. [verified]
- One-command deploy script: cross-compile → scp → `systemctl restart xochitl`.
- Never commit `libqsgepaper.so`, SDKs, or device-extracted binaries.

## 10. Suggested phases

1. quill + Slint "hello" + touch button + evdev pen wet ink, on device.
2. Desktop simulator, document model, notebooks/pages, eraser, undo.
3. Boot override + launcher fallback + power/sleep/battery handling.
4. Server, CRDT sync, web viewer.
5. Brushes, color, selection, zoom, PDF annotation.
6. Handwriting recognition, search, EPUB, Android client.

## References

- quill: https://github.com/maximerivest/quill
- RMPP drawing-app playbook: https://github.com/go-go-golems/go-go-parc (Projects/2026/04/07)
- Recovery: https://developer.remarkable.com/documentation/recovery-for-linux-host
- Developer mode notes: https://github.com/draguraman/remagic-dr/blob/main/docs/DEVELOPER-MODE.md
- Slint platform docs: https://docs.slint.dev (search "platform", "MinimalSoftwareWindow")
