# Tablet UI: Slint on quill

## Crates

| Crate | Role |
|---|---|
| `quill-sys` | Raw FFI for quill's C ABI (`src/quill.h`). Links `libquill.so` only for `aarch64-linux` with `QUILL_LIB_DIR` set. |
| `quill` | Safe wrapper: one exclusive `Quill` handle, `buffer_mut()` (BGRX32), `swap(Rect, Waveform)`. |
| `nib-system` | Frontlight and battery (sysfs) and suspend (systemd-logind via `zbus`, `logind` feature), each behind a trait with fakes for the simulator. |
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

The `reader` feature (on by default) builds MuPDF (the `mupdf` crate, AGPL) from C, through bindgen:

- Windows: run cargo through `scripts\win-cargo.cmd` (e.g. `scripts\win-cargo.cmd test -p nib-tablet`). It loads the
  MSVC environment, points bindgen at LLVM (`LIBCLANG_PATH`, default `%ProgramFiles%\LLVM\bin`) and force-includes
  `scripts/msvc-max-align.h` (MSVC's headers lack `max_align_t`). Or build with `--no-default-features --features simulator`.
- Linux/WSL: needs `libclang-dev`; `build.sh` installs it and sets the aarch64 `CC`/`AR`/`LD` and bindgen sysroot.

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

## Shell (`ui/*.slint`)

The UI is an app-of-apps shell called nib; its mark is a small triangle rotated 20° (`brand.slint`).
The chrome is monochrome so it stays crisp in fast refreshes. Colour is used only for the mark and for ink.
The layout is tight and nearly square-cornered. The font is Inter (`ui/fonts/`, SIL OFL), embedded in the binary.
The e-ink design rules are in `AGENTS.md`.

| File | What it holds |
| --- | --- |
| `theme.slint` | Design tokens (`Theme`), ink `Palette`, the `Entry` / `FileEntry` structs, the `Page` enum |
| `icons.slint` | `Icon`: stroked 24×24 line icons, picked by name |
| `widgets.slint` | `IconButton`, `TextButton`, `Card` (outline plus hard offset shadow), `ListRow`, `LevelBar`, `Toggle`, `BatteryGlyph` |
| `statusbar.slint` | Left: menu and wordmark, which open the sidebar. Centre: clock. Right: Wi-Fi and battery, which open quick actions |
| `quick.slint` | Quick actions pull-down, narrow and stacked: a 3×2 grid of icon-only tiles (Home, Wi-Fi → Settings > Wi-Fi, Settings, Sleep, full Refresh, Rotate), the frontlight bar, then one line each for battery and Wi-Fi |
| `sidebar.slint` | Left drawer: Home, My files, Quick sheet; pinned apps; views (Recent, Starred, tags, Trash); Settings |
| `home.slint` | Date header, a sideways-scrolling row of app tiles, and the file explorer (grid or list) |
| `files.slint` | `FileBrowser` (thumbnail grid or list, scrolls vertically) and `FilesPage` |
| `settings.slint` | Two panes: categories on the left, details on the right. Only Wi-Fi, display and light, battery and About have content |
| `notebook.slint` | Full-screen sheet with ruled lines for the Ruled template. Tools are a one-cell strip in the top right. Collapsed, it is three cells: the current tool and colour, the move toggle, and the current layer's number (which opens the layer flyout). Open, its cells are: collapse, move, layer, brush, size, colour, eraser and exit. Layer, brush, size and colour open a flyout joined to the left of their cell. The brush flyout also has Select strokes and Select area. The size flyout has three presets and a button for the size dialog (log slider 5–5000 %, − / +, number pad). Exposes the canvas geometry and the two ink holes |
| `reader.slint` | Reader menu for a document: top bar (Home, title), bottom panel (page ‹ N of M ›, Go to page, Font size for EPUB, Annotate toggle), the go-to-page dialog and the font-size warning |
| `templates.slint` | The "New notebook" picker: Blank (A4), Ruled (A4, 8 mm) and Infinite |
| `data.slint` | `Shell` global: placeholder apps, pinned items and views; file lists filled from the library |
| `app.slint` | `AppWindow`: page routing (`open(Entry)`, `open-file(FileEntry)`), overlays, sleep screen |

- Shell pages (home, files, settings) have the status bar. Apps (notebook, placeholders) are full screen.
  A swipe down from the top edge opens quick actions anywhere, and its Home tile leaves the app.
- The notebook page is always instantiated (and only hidden), so the canvas geometry is always valid.
  `canvas-live` is true only when the notebook is showing with no sidebar, quick panel, picker, size dialog or sleep screen.
  The tool strip and any open flyout are the ink holes (two rects): the pen never inks there.
  Otherwise Rust treats the canvas as empty, so the pen does not ink.
- Live today: battery, frontlight, the clock (device local time, UTC in the simulator), Sleep, and full Refresh.
  Wi-Fi is live too (see System services).
- Design review: `cargo test -p nib-tablet -- --ignored screenshots` renders every state to
  `target/screenshots/*.png` at half size.

## Library (notebooks on disk)

- The root is `NIB_DATA`, else `/home/root/nib/data` on the device. The simulator uses `<temp>/nib-data`.
- Folders are directories. Files are listed only if their extension is registered in `filetypes.rs`, which says which app
  opens each type and in which mode (`edit` or `read`): `.ink` → Notebook (edit), `.pdf` / `.epub` → Notebook (read,
  i.e. reader mode, below). Settings > File types lists the table.
  Other files are ignored. Code: `store.rs` (disk), `library_ui.rs` (lists and navigation), `thumb.rs` (previews).
- `.ink` format v3, little-endian: `NIB\x03`, then `[u8 template, u8 layer count, u8 current layer, 0]`
  (template 0 blank, 1 ruled, 2 infinite). Then one flags byte per layer (bit 0 visible, bottom layer first), a `u32`
  stroke count, and for each stroke `[r, g, b, layer]`, a `u32` point count and `(f32 x, f32 y, f32 radius)`
  per point. Points are panel pixels relative to the canvas's top-left, so changes to the chrome don't move ink
  (scrolling is undone before saving). Version 2 files (`NIB\x02`, `[template, 0, 0, 0]`, no layer table) load
  as one layer; version 1 files (`NIB\x01`, no template byte) load as Blank. Thumbnails show visible layers only. Files are written to a temporary file and then renamed into place.
- Saves happen once the pen is up and the ink has dried, and also when switching notebooks, leaving the
  notebook page, sleeping or quitting. Thumbnails and lists refresh when you leave the notebook page.
- Sidebar "Quick sheet" and pinned notebooks open `<name>.ink` in the root folder. The file is only created once it has ink.
  The ＋ button asks for a template, then makes "Notebook N" in the current folder.
- Blank and Ruled pages are A4 (height = width × √2), and scroll vertically, stopping at the bottom. Infinite pans in every direction,
  including up and left of where it started (negative coordinates; thumbnails shift that ink into view).

## Reader mode (PDF, EPUB)

- A document opens in the notebook page with `reader` set (`reader.rs`, `book.rs`, `notes.rs`; UI in
  `notebook.slint` and `reader.slint`). Pages flip; nothing scrolls.
- Reading: the strip is hidden and the pen does nothing. A tap on the left third goes back, the right third
  goes on, a sideways swipe turns too, and a tap in the middle opens the menu. Every 6th turn is a flashing
  full refresh to clear ghosting; the others are quality refreshes of the page.
- Annotate (in the menu) brings back the pen and the strip. In reader mode the strip's move cell is a tick
  that ends annotating (pages don't scroll), and the open strip has no Home cell (the menu has one).
- Rendering: MuPDF runs on its own thread (its context is per thread) and renders canvas-sized RGB images.
  PDF pages are fitted to the canvas and centred. EPUB is laid out at the panel's 229 dpi into canvas-sized
  pages with 1.2–1.5 cm margins, at a font size of 7–32 pt (12 by default). The pages either side are rendered
  ahead (a cache of 5). A font change lays the book out again and keeps the same fraction of the way through.
- Notes: `<document>.nib` next to the document (not listed in the library). Ink is stored per page in page
  points, so it stays put whatever the canvas size. Format, little-endian: `NIN\x01`, `[u8 layer count,
  u8 current layer, 0, 0]`, one flags byte per layer, `u32` last page, `f32` font size, `u32` stroke count,
  then per stroke `u32` page, `[r, g, b, layer]`, `u32` point count and `(f32 x, f32 y, f32 radius)` points.
  Ink is saved as for notebooks and before every page turn; the page and font size on leaving.
- An EPUB's page breaks move with the font size, so a book with notes asks before changing it.
- A document that won't open shows MuPDF's error, and the menu still works.

## Input and ink

- Devices are found by name: `Elan marker input` (pen, 0..11180 × 0..15340), `Elan touch input`
  (multitouch, 0..2064 × 0..2832), `snvs-powerkey` (sleep/wake, hold to quit). Both digitisers map straight to
  the panel with no swap or flip (checked on device 2026-12-10). Override with `NIB_PEN_AXES` /
  `NIB_TOUCH_AXES` = `swap,flipx,flipy`.
- Touch drives Slint as one pointer and is ignored while the pen is in range (palm rejection).
  `touch.rs` turns each contact into a gesture. A tap reaches Slint as press, release and exit on finger-up,
  so no pressed state is ever drawn. A drag over a Slint control (Flickable) goes to Slint. On the notebook
  canvas a finger is a palm and does nothing, unless the strip's move tool is on; then a drag scrolls the page.
  A notebook always opens with move off. A swipe down from the top edge opens quick actions (also over the canvas). While dragging, updates
  use the fast waveform. When the finger lifts, one refresh settles the area: quality for lists, and a flashing
  full refresh after the notebook page scrolled or panned, which clears the ghosting.
  The pen only ever inks, and only inside the canvas.
- Wet ink: segments are rasterised straight into the panel in black and pushed with `MonoFast`
  (mode 0), merged into one rect per loop turn. Dry ink: 750 ms after pen-up, strokes take the selected
  colour and their area is refreshed with a quality/colour waveform.
- Strokes live in an ink layer composited over Slint's own buffer (`drawing.rs`), so UI repaints
  and the eraser never lose or corrupt ink.
- Default colour is black. Brushes: ballpoint, fineliner, marker, pencil and calligraphy. Calligraphy is a
  chisel nib at 45°: its width follows the direction of travel (smoothed), not pressure.
- The eraser (strip cell or the pen's back end) works on the current layer. While the pen is down it only leaves
  a stippled trail (fast waveform) over what it will erase. The trail is a disc of 24 px radius at 100 %, scaled
  by the size (6–240 px). On pen-up everything under the trail is cut out, and the area gets one quality refresh
  that also removes the trail. Strokes it crosses split into the pieces either side (segments near it are
  resampled first, so a long straight line can be cut mid-way).
- Select (brush flyout): the pen draws a lasso. Strokes mode picks whole strokes that are mostly inside it.
  Area mode cuts strokes at the lasso and picks exactly the ink inside. The selection gets a dashed frame,
  with a round rotate handle above it and a square scale handle on the bottom-right corner. Pen down inside
  the frame moves it. Drags repaint fast, at most every 120 ms so the panel finishes each update, and settle
  with a flashing refresh of the dragged area on pen-up (fast frames of moving ink ghost badly).
  Pen down outside the frame drops the selection and starts a new lasso. Scrolling, a layer change and
  leaving the tool also drop it (`select.rs`, `drawing.rs`).
- Layers: up to 8 per notebook, bottom first. New ink, the eraser and select work on the current layer only,
  and hidden layers aren't drawn. The layer flyout lists them top first: the eye shows or hides a layer, and
  tapping the row picks it and closes the flyout. It opens from the collapsed strip too, which stays collapsed. The footer adds a layer (above the current one), moves the current one up or down,
  or deletes it with its ink. Inking on a hidden current layer shows it again.
- Brush size is a percent of the brush's own width: presets 60 / 100 / 180 %, and 5–5000 % in the dialog.
- Simulator: left mouse = touch, right mouse = pen, Shift + right = eraser.

## System services

- Quick actions and Settings: frontlight − / + (10 % steps) or tap the bar to set it. The level uses a
  square curve over raw 0..2047. The status bar shows battery % and charging state. The battery is re-read
  every 30 s, and the cable is checked every 2 s.
- Power key: short press = sleep/wake, hold 2 s = quit. The Sleep quick action does the same as a short press.
  Simulator: P = power key.
- Sleep: draw the sleep screen, full refresh, frontlight off, then logind `Suspend` once the e-paper
  power chip allows it (blocks until `PrepareForSleep(false)`), then restore the light and do a full refresh.
  The chip (`g2194-regulator`, i2c `1-0048`) keeps VPDD up for 30 s after every refresh and fails a suspend
  until then ("Can't suspend, vpdd timer running", -EAGAIN). logind still reports a wake-up, so nib checks
  `/sys/power/suspend_stats/success` to tell a refused suspend from a real one, waits for the chip's
  `vpdd_timeout_ms` to reach 0, and retries (up to 5 times). Nothing is drawn while asleep, since that would
  restart the chip's timer. The power key wakes at any point. Going through logind
  runs reMarkable's systemd sleep hooks: the sleep wake sources are power key, cover, charger and RTC
  (not pen/touch); they also force charger mode and swallow the waking power press.
- Wi-Fi (`nib-system` `NmWifi`, UI glue in `wifi_ui.rs`, state in the `Net` global): radio toggle, scan, networks in range
  (signal, lock, saved), join with a password typed on the on-screen keyboard (`keyboard.slint`), disconnect and forget.
  Saved connections are NetworkManager's, shared with xochitl. A new network that fails to join is deleted again, and
  the reason ("Wrong password") is shown with an "Enter password" button. State is polled every 2 s; the list only
  while Settings > Wi-Fi is open. Simulator: a fake whose secure networks all use the password `password`.
  Read-only check on the device: `cargo build -p nib-system --features networkmanager --example wifi-status`.
  Careful when deploying over Wi-Fi: switching the radio off or joining another network drops the SSH link.
- See `docs/system-apis.md` for the full device survey (Wi-Fi, sensors, pen battery, …).

## Open items / unverified on hardware

- Pressure curve: real writing pressure sits around 0.03–0.35, so strokes stay thin.
- Notebooks have one page each.
- Reader: MuPDF page render times on the device are unmeasured. There are no PDF/EPUB thumbnails yet, and the
  home screen's Reader tile is still a placeholder (documents open from the file browser).
- Wi-Fi join, disconnect and forget have only run against the fake; state and the network list are checked on
  the device (2026-12-10).
- Sleep: the early wake-up (refused suspend) is diagnosed from the device journal (2026-12-10); the fix (wait for
  the chip, retry) has not run on the device yet. Check too that xochitl does not come back after resume.
- Panel orientation versus Slint's coordinate system; whether a `RenderingRotation` is needed.
- Scale factor 2.0 (≈229 dpi) and font availability through fontconfig (dlopen'd at runtime).
- The chroma threshold and mode choices (3 vs 4 vs 5) need on-device visual review.
- Coalescing many small dirty rects into fewer swaps.
